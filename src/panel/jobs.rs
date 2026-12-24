//! Everything that happens by itself: resets, expiry, device limits, monitoring, backups,
//! certificate renewal and cleaning up.

use super::{
    App, addresses, backup, certs, customers,
    exits::checks,
    import,
    live::lock,
    nodes::{self, OFFLINE_AFTER},
    settings::{TlsMode, secret, set_secret},
    telegram, updates,
};
use crate::util::now;
use anyhow::Result;
use rusqlite::params;
use std::{sync::Arc, time::Duration};
use tokio::time::MissedTickBehavior;
use tracing::{error, info, warn};

const LAST_CHECK: &str = "last_check";
const LAST_BACKUP: &str = "last_backup_day";
const LAST_REPORT: &str = "last_report_day";

pub async fn run(app: Arc<App>) {
    tokio::join!(every(5, &app, quick), every(60, &app, minutely), every(600, &app, housekeeping));
}

async fn every(seconds: u64, app: &Arc<App>, job: impl AsyncFn(&Arc<App>) -> Result<()>) {
    let mut tick = tokio::time::interval(Duration::from_secs(seconds));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        // One failure must not end the job for good.
        if let Err(e) = job(app).await {
            error!("a background job failed: {e:#}");
        }
    }
}

async fn quick(app: &Arc<App>) -> Result<()> {
    let at = now();
    let offset = app.settings().offset();
    let (resets, expired) = app
        .db
        .call(move |db| {
            let resets = customers::run_due_resets(db, at, offset)?;
            // Kept on disk, so nobody is missed while the panel is off. After a long time away
            // only the last day counts.
            let last = secret(db, LAST_CHECK)?.and_then(|t| t.parse().ok()).unwrap_or(at);
            let mut q = db.prepare_cached(
                "SELECT id, name FROM users WHERE enabled = 1 AND expires_at > ?1 AND expires_at <= ?2",
            )?;
            let expired: Vec<(i64, String)> = q
                .query_map([last.max(at - 86400), at], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if !expired.is_empty() || at - last >= 60 || at == last {
                set_secret(db, LAST_CHECK, &at.to_string())?;
            }
            Ok((resets, expired))
        })
        .await?;
    if resets > 0 || !expired.is_empty() {
        app.changed();
    }
    if !expired.is_empty() {
        telegram::customers_expired(app, expired).await;
    }
    app.enforce_device_limits(at).await?;
    find_lost_nodes(app, at).await
}

async fn find_lost_nodes(app: &Arc<App>, at: i64) -> Result<()> {
    let nodes: Vec<(i64, String, i64)> = app
        .db
        .call(|db| {
            let mut q = db.prepare_cached(
                "SELECT id, name, seen_at FROM nodes
                 WHERE secret_hash IS NOT NULL AND seen_at IS NOT NULL AND enabled = 1",
            )?;
            Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await?;
    let settings = app.settings();
    for (id, name, seen_at) in nodes {
        // Nodes get the usual time to report after the panel itself was off, and a bit more
        // than that before anyone is alarmed: a restart is not an outage.
        let since = seen_at.max(app.started_at);
        if at - since > OFFLINE_AFTER + 30 && lock(&app.down).insert(id, seen_at).is_none() {
            app.notify(format!("🔴 {name} {}", settings.t("is offline.", "已离线。")));
        }
    }
    Ok(())
}

async fn minutely(app: &Arc<App>) -> Result<()> {
    // Which addresses each customer used, for support and against account sharing.
    let at = now();
    let seen: Vec<(i64, String, i64)> = lock(&app.live.devices).recent(at - 90);
    if !seen.is_empty() {
        app.db
            .call(move |db| {
                let tx = db.transaction()?;
                {
                    let mut q = tx.prepare_cached(
                        "INSERT INTO user_ips (user_id, ip, node_id, first_at, last_at)
                         SELECT id, ?2, ?3, ?4, ?4 FROM users WHERE id = ?1
                         ON CONFLICT (user_id, ip) DO UPDATE SET last_at = excluded.last_at, node_id = excluded.node_id",
                    )?;
                    for (user, ip, node) in &seen {
                        q.execute(params![user, ip, node, at])?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
    }
    look_after_exits(app).await?;
    updates::update_all(app).await?;
    follow_certificate_files(app).await?;
    daily(app).await
}

/// Has servers check the exits their customers leave through, and tells the admins what changed.
async fn look_after_exits(app: &Arc<App>) -> Result<()> {
    let able = checks::able(app).await?;
    let (mut jobs, news) = app
        .db
        .call(move |db| Ok((checks::due(db, &able, now())?, checks::news(db, now())?)))
        .await?;
    {
        // A dead exit takes its time. Nobody asks again before the answer is there.
        let checking = lock(&app.live.checking);
        for job in &mut jobs {
            job.exits.retain(|e| !checking.contains_key(&e.id));
        }
    }
    jobs.retain(|j| !j.exits.is_empty());
    checks::start(app, jobs);
    telegram::exits_changed(app, &news);
    Ok(())
}

async fn daily(app: &Arc<App>) -> Result<()> {
    let settings = app.settings();
    let day = settings.day(now());
    let hour = settings.hour(now()) - day * 24;
    // Marked as done first: a job that fails every time must not repeat every minute.
    let due = async |key: &'static str, from: i64| -> Result<bool> {
        if hour < from {
            return Ok(false);
        }
        app.db
            .call(move |db| {
                let done = secret(db, key)?.is_some_and(|d| d == day.to_string());
                if !done {
                    set_secret(db, key, &day.to_string())?;
                }
                Ok(!done)
            })
            .await
    };
    if due(LAST_BACKUP, 3).await?
        && let Err(e) = backup::create_daily(app, now()).await
    {
        error!("the daily backup failed: {e:#}");
        app.notify(format!("⚠️ {}: {e:#}", settings.t("The daily backup failed", "每日备份失败")));
    }
    if due(LAST_REPORT, 9).await? {
        telegram::daily_report(app).await?;
    }
    if (9..21).contains(&hour) {
        telegram::remind(app).await?;
        telegram::exits_ending(app).await?;
    }
    Ok(())
}

async fn housekeeping(app: &Arc<App>) -> Result<()> {
    import::clean_up(&app.dir);
    addresses::check(app).await?;
    let needed: Vec<i64> = lock(&app.places)
        .iter()
        .filter(|(_, place)| place.keeps_previous())
        .map(|(id, _)| *id)
        .collect();
    let settings = app.settings();
    let (at, day, hour) = (now(), settings.day(now()), settings.hour(now()));
    app.db
        .call(move |db| {
            nodes::retire_due(db, &needed, at)?;
            db.execute("DELETE FROM exit_checks WHERE checked_at < ?1", [at - 7 * 86400])?;
            db.execute("DELETE FROM usage_daily WHERE day < ?1", [day - 400])?;
            db.execute("DELETE FROM usage_hourly WHERE hour < ?1", [hour - 90 * 24])?;
            db.execute("DELETE FROM user_ips WHERE last_at < ?1", [at - 30 * 86400])?;
            db.execute("DELETE FROM audit WHERE at < ?1", [at - 180 * 86400])?;
            db.execute("DELETE FROM sessions WHERE seen_at < ?1", [at - 30 * 86400])?;
            Ok(())
        })
        .await?;
    renew_certificate(app).await
}

/// Picks up certificate files that another program has renewed.
async fn follow_certificate_files(app: &Arc<App>) -> Result<()> {
    let settings = app.settings();
    if settings.tls != TlsMode::Files {
        return Ok(());
    }
    let read = tokio::task::spawn_blocking(move || certs::from_files(&settings)).await?;
    match read {
        Ok(new)
            if app
                .certificate()
                .is_none_or(|c| c.pin != new.info.pin || c.expires_at != new.info.expires_at) =>
        {
            info!("using the renewed certificate");
            app.use_certificate(new).await;
        }
        Ok(_) => {}
        // Possibly caught in the middle of being replaced; the current one stays in use.
        Err(e) => warn!("cannot use the certificate files: {e:#}"),
    }
    Ok(())
}

async fn renew_certificate(app: &Arc<App>) -> Result<()> {
    let settings = app.settings();
    if settings.tls != TlsMode::LetsEncrypt {
        return Ok(());
    }
    let Some(current) = app.certificate() else { return Ok(()) };
    let at = now();
    if !certs::needs_renewal(&current, &settings.public_host, at) {
        return Ok(());
    }
    // Let's Encrypt locks out those who fail too often; six tries a day are safe.
    let allowed = app
        .db
        .call(move |db| {
            let last: i64 = secret(db, "acme_tried_at")?.and_then(|t| t.parse().ok()).unwrap_or(0);
            let allowed = at - last > 4 * 3600;
            if allowed {
                set_secret(db, "acme_tried_at", &at.to_string())?;
            }
            Ok(allowed)
        })
        .await?;
    if !allowed {
        return Ok(());
    }
    match certs::Acme::lets_encrypt()?.obtain(&app.db, &settings.public_host).await {
        Ok(new) => {
            info!("the panel's certificate was renewed");
            app.use_certificate(new).await;
        }
        Err(e) => {
            warn!("renewing the certificate failed: {e:#}");
            app.notify(format!(
                "⚠️ {}: {e:#}",
                settings.t("Renewing the panel's certificate failed", "面板证书续期失败")
            ));
        }
    }
    Ok(())
}
