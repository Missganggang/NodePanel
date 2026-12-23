//! Figures for the start page.

use super::{Json, Query, Shared};
use crate::{
    panel::{
        App,
        customers::{CUSTOMER_COLUMNS, Customer, DAY, STATUS},
        error::ApiResult,
        live::lock,
        settings::Settings,
    },
    util::now,
};
use anyhow::Result;
use axum::{Router, routing::get};
use rusqlite::{Connection, named_params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

pub fn router() -> Router<Arc<App>> {
    Router::new().route("/overview", get(overview)).route("/usage", get(usage))
}

async fn overview(axum::extract::State(app): Shared) -> ApiResult<Json<Value>> {
    let settings = app.settings();
    let online = lock(&app.live.devices).online_users().count();
    let mut result = app.db.call(move |db| figures(db, &settings, now())).await?;
    result["online"] = online.into();
    Ok(Json(result))
}

fn figures(db: &Connection, settings: &Settings, now: i64) -> Result<Value> {
    let mut by_status: HashMap<String, i64> = HashMap::new();
    let mut q = db.prepare_cached(&format!(
        "SELECT {STATUS} AS status, COUNT(*) FROM users u GROUP BY status"
    ))?;
    let mut rows = q.query(named_params! { ":now": now })?;
    while let Some(r) = rows.next()? {
        by_status.insert(r.get(0)?, r.get(1)?);
    }
    let day = settings.day(now);
    let traffic = |from: i64, to: i64| -> Result<Value> {
        Ok(db.query_row(
            "SELECT COALESCE(SUM(up), 0), COALESCE(SUM(down), 0) FROM usage_hourly WHERE hour >= ?1 AND hour < ?2",
            [from * 24, to * 24],
            |r| Ok(json!({ "up": r.get::<_, i64>(0)?, "down": r.get::<_, i64>(1)? })),
        )?)
    };
    let income = |from: i64, to: i64| -> Result<i64> {
        Ok(db.query_row(
            "SELECT COALESCE(SUM(amount_cents), 0) FROM payments WHERE created_at >= ?1 AND created_at < ?2",
            [settings.day_start(from), settings.day_start(to)],
            |r| r.get(0),
        )?)
    };
    let soon: Vec<Customer> = db
        .prepare_cached(&format!(
            "SELECT {CUSTOMER_COLUMNS}, {STATUS} AS status FROM users u
             WHERE u.enabled = 1 AND u.expires_at > :now AND u.expires_at <= :until
             ORDER BY u.expires_at LIMIT 8"
        ))?
        .query_map(named_params! { ":now": now, ":until": now + 7 * DAY }, Customer::from_row)?
        .collect::<rusqlite::Result<_>>()?;
    let top: Vec<Value> = db
        .prepare_cached(
            "SELECT u.id, u.name, SUM(d.up + d.down) AS total FROM usage_daily d JOIN users u ON u.id = d.user_id
             WHERE d.day > ?1 GROUP BY u.id ORDER BY total DESC LIMIT 8",
        )?
        .query_map([day - 7], |r| {
            Ok(json!({ "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "bytes": r.get::<_, i64>(2)? }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({
        "customers": by_status,
        "today": traffic(day, day + 1)?,
        "yesterday": traffic(day - 1, day)?,
        "last_30_days": traffic(day - 29, day + 1)?,
        "income_30_days": income(day - 29, day + 1)?,
        "income_before": income(day - 59, day - 29)?,
        "ending_soon": soon,
        "top_week": top,
    }))
}

#[derive(Deserialize)]
struct UsageQuery {
    /// Number of days including today; one day is shown by the hour.
    #[serde(default = "month")]
    days: i64,
    node_id: Option<i64>,
}

fn month() -> i64 {
    30
}

/// Traffic over time, one entry per hour or day, without gaps.
async fn usage(
    axum::extract::State(app): Shared,
    Query(query): Query<UsageQuery>,
) -> ApiResult<Json<Value>> {
    let settings = app.settings();
    let days = query.days.clamp(1, 90);
    let result = app
        .db
        .call(move |db| {
            let hourly = days <= 2;
            let current = settings.hour(now());
            let (step, first, last) = if hourly {
                (1, current - days * 24 + 1, current)
            } else {
                (24, settings.day(now()) - days + 1, settings.day(now()))
            };
            let mut q = db.prepare_cached(
                "SELECT hour / ?1, SUM(up), SUM(down) FROM usage_hourly
                 WHERE hour >= ?2 AND (?3 IS NULL OR node_id = ?3) GROUP BY 1",
            )?;
            let found: HashMap<i64, (i64, i64)> = q
                .query_map(rusqlite::params![step, first * step, query.node_id], |r| {
                    Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let shift = i64::from(settings.utc_offset_minutes) * 60;
            let points: Vec<Value> = (first..=last)
                .map(|slot| {
                    let (up, down) = found.get(&slot).copied().unwrap_or_default();
                    json!({ "at": slot * step * 3600 - shift, "up": up, "down": down })
                })
                .collect();
            Ok(json!({ "hourly": hourly, "points": points }))
        })
        .await?;
    Ok(Json(result))
}
