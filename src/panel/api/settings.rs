//! Panel settings and Xray versions.

use super::{Json, Shared, Who};
use crate::{
    panel::{
        App, certs,
        error::{ApiResult, bad},
        live::lock,
        nodes::valid_host,
        settings::{Settings, TlsMode, valid_path},
    },
    util::now,
    xray::release,
};
use axum::{Router, routing::get};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};

pub fn router() -> Router<Arc<App>> {
    Router::new().route("/settings", get(read).put(write)).route("/xray/versions", get(versions))
}

async fn read(axum::extract::State(app): Shared) -> ApiResult<Json<Value>> {
    let settings = app.settings();
    let mut value = serde_json::to_value(&*settings).map_err(anyhow::Error::from)?;
    // Whoever has the token controls the bot, so it goes in but never comes out.
    value["telegram_token"] = Value::Null;
    value["telegram_token_set"] = (!settings.telegram_token.is_empty()).into();
    let bot = lock(&app.bot.state).clone();
    value["telegram_bot"] = json!(bot.as_ref().and_then(|b| b.as_ref().ok()));
    value["telegram_error"] = json!(bot.as_ref().and_then(|b| b.as_ref().err()));
    value["certificate"] = json!(app.certificate());
    value["admin_url"] = settings.admin_url().into();
    Ok(Json(value))
}

pub fn check(s: &Settings) -> ApiResult<()> {
    if !valid_host(&s.public_host) {
        return Err(bad("address_invalid", "Enter the panel's domain or IP address, without port"));
    }
    if s.port == 0 {
        return Err(bad("port_invalid", "The port must be between 1 and 65535"));
    }
    let paths = [&s.admin_path, &s.agent_path, &s.sub_path];
    if !paths.iter().all(|p| valid_path(p)) || HashSet::from(paths).len() != paths.len() {
        return Err(bad(
            "path_invalid",
            "Paths need 3 to 64 letters, digits, - or _, and must all differ",
        ));
    }
    if s.brand.trim().is_empty()
        || s.brand.chars().count() > 40
        || s.brand.chars().any(char::is_control)
    {
        return Err(bad("name_invalid", "The name must have 1 to 40 characters"));
    }
    if !s.support_url.is_empty()
        && !["https://", "http://", "tg://", "mailto:"].iter().any(|p| s.support_url.starts_with(p))
    {
        return Err(bad(
            "url_invalid",
            "The support address must be a complete link, such as https://t.me/name",
        ));
    }
    if !(-720..=840).contains(&s.utc_offset_minutes) {
        return Err(bad("value_invalid", "Unknown time zone"));
    }
    if !release::valid_version(&s.xray_version) {
        return Err(bad("version_invalid", "Unknown Xray version"));
    }
    if release::is_older(&s.xray_version, release::OLDEST_VERSION) {
        let oldest = release::OLDEST_VERSION;
        return Err(bad(
            "version_too_old",
            format!("This panel works with Xray {oldest} and later"),
        ));
    }
    if !(1..=8).contains(&s.currency.len()) || !["en", "zh"].contains(&s.language.as_str()) {
        return Err(bad("value_invalid", "Unknown currency or language"));
    }
    if !s.telegram_api.starts_with("https://") && !s.telegram_api.starts_with("http://127.0.0.1") {
        return Err(bad("url_invalid", "The Telegram address must start with https://"));
    }
    if s.sub_direct.iter().any(|c| c.len() != 2 || !c.bytes().all(|b| b.is_ascii_lowercase())) {
        return Err(bad("value_invalid", "Countries are written with two letters"));
    }
    Ok(())
}

/// True when the panel has to open its ports and addresses anew.
fn needs_restart(old: &Settings, new: &Settings) -> bool {
    let place = |s: &Settings| {
        (
            (s.public_host.clone(), s.port, s.public_port, s.sub_port, s.tls),
            (s.admin_path.clone(), s.agent_path.clone(), s.sub_path.clone()),
            (s.cert_file.clone(), s.key_file.clone()),
        )
    };
    place(old) != place(new)
}

async fn write(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(mut changes): Json<Value>,
) -> ApiResult<Json<Value>> {
    let old = app.settings();
    // Whatever the request leaves out stays as it is.
    let mut merged = serde_json::to_value(&*old).map_err(anyhow::Error::from)?;
    if changes["telegram_token"].is_null()
        && let Some(map) = changes.as_object_mut()
    {
        map.remove("telegram_token");
    }
    for (key, value) in changes.as_object().into_iter().flatten() {
        if let Some(field) = merged.get_mut(key) {
            *field = value.clone();
        }
    }
    let mut new: Settings =
        serde_json::from_value(merged).map_err(|e| bad("request_invalid", e.to_string()))?;
    new.public_host = new.public_host.trim().trim_matches(['[', ']']).to_lowercase();
    new.telegram_api = new.telegram_api.trim().trim_end_matches('/').to_string();
    new.telegram_token = new.telegram_token.trim().to_string();
    new.brand = new.brand.trim().to_string();
    check(&new)?;

    let mut opened: Vec<u16> = vec![old.port, old.sub_port];
    for port in [new.port, new.sub_port] {
        if port != 0 && !opened.contains(&port) {
            crate::panel::listen(port).await.map_err(|e| {
                bad("port_taken", format!("The panel cannot open port {port}: {e}"))
            })?;
            opened.push(port);
        }
    }
    match new.tls {
        TlsMode::Files => {
            certs::from_files(&new).map_err(|e| bad("certificate_invalid", format!("{e:#}")))?;
        }
        TlsMode::LetsEncrypt => {
            // The certificate first: a panel that cannot get one stays reachable as it was.
            let ready = app
                .certificate()
                .is_some_and(|c| !certs::needs_renewal(&c, &new.public_host, now()));
            if !ready {
                certs::Acme::lets_encrypt()?
                    .obtain(&app.db, &new.public_host)
                    .await
                    .map_err(|e| bad("acme_failed", format!("{e:#}")))?;
            }
        }
        TlsMode::SelfSigned | TlsMode::Off => {}
    }

    let restart = needs_restart(&old, &new);
    let new = app.save_settings(new).await?;
    if restart {
        // Servers recognise the panel by its key, so they hear of another one before it is in use.
        let settings = new.clone();
        let next = app.db.call(move |db| certs::load(db, &settings)).await?;
        *app.certificate.lock().unwrap() = next.map(|c| c.info);
    }
    app.changed();
    app.audit(&who, "settings.update", "");
    if restart {
        app.restart_soon();
    }
    Ok(Json(json!({ "restart": restart, "admin_url": new.admin_url() })))
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    prerelease: bool,
    published_at: String,
}

async fn versions(axum::extract::State(app): Shared) -> ApiResult<Json<Value>> {
    let request = app
        .http
        .get("https://api.github.com/repos/XTLS/Xray-core/releases?per_page=30")
        .timeout(Duration::from_secs(15))
        .send();
    let fetch = async {
        let reply = request.await?.error_for_status()?;
        reply.json::<Vec<Release>>().await
    };
    let list = fetch.await.map_err(|e| {
        tracing::info!("cannot list Xray versions: {e:#}");
        bad(
            "github_unreachable",
            "GitHub does not answer right now. Try again later, or type a version.",
        )
    })?;
    let list: Vec<Value> = list
        .iter()
        .filter_map(|r| {
            let version = r.tag_name.trim_start_matches('v');
            let usable = release::valid_version(version)
                && !release::is_older(version, release::OLDEST_VERSION);
            usable.then(|| {
                json!({ "version": version, "prerelease": r.prerelease, "published_at": r.published_at })
            })
        })
        .collect();
    Ok(Json(json!({ "tested": release::DEFAULT_VERSION, "releases": list })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_that_would_lock_everyone_out_are_refused() {
        let ok = Settings { public_host: "203.0.113.5".into(), ..Default::default() };
        check(&ok).unwrap();
        for (broken, code) in [
            (Settings { public_host: "https://x.com".into(), ..ok.clone() }, "address_invalid"),
            (Settings { port: 0, ..ok.clone() }, "port_invalid"),
            (Settings { admin_path: "a/b".into(), ..ok.clone() }, "path_invalid"),
            (Settings { admin_path: ok.sub_path.clone(), ..ok.clone() }, "path_invalid"),
            (Settings { support_url: "javascript:alert(1)".into(), ..ok.clone() }, "url_invalid"),
            (Settings { telegram_api: "http://example.com".into(), ..ok.clone() }, "url_invalid"),
            (Settings { xray_version: "latest".into(), ..ok.clone() }, "version_invalid"),
            (Settings { xray_version: "26.2.6".into(), ..ok.clone() }, "version_too_old"),
        ] {
            assert_eq!(check(&broken).unwrap_err().code, code);
        }
        assert!(!needs_restart(&ok, &Settings { brand: "x".into(), ..ok.clone() }));
        assert!(needs_restart(&ok, &Settings { sub_port: 2096, ..ok.clone() }));
    }
}
