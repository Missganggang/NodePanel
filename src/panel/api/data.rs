//! Backup, restore, import and the activity log.

use super::{Json, Query, Shared, Who, download};
use crate::{
    panel::{
        App, backup,
        error::{ApiError, ApiResult, bad},
        import,
    },
    util::now,
};
use axum::{
    Router,
    body::Bytes,
    extract::DefaultBodyLimit,
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/backup", get(create))
        .route("/restore", post(restore))
        .route("/import/preview", post(preview))
        .route("/import/apply", post(apply))
        .layer(DefaultBodyLimit::max(512 * 1024 * 1024))
        .route("/audit", get(audit))
}

/// A backup contains every key, which is more than a read-only token may see.
async fn create(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<Response> {
    if who.read_only {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "read_only",
            "This API token can only read",
        ));
    }
    let data = backup::create(&app).await?;
    app.audit(&who, "backup.download", "");
    let name = backup::file_name(&app.settings(), now());
    Ok(download(&name, "application/vnd.sqlite3", data))
}

async fn restore(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    if who.admin_id.is_none() {
        return Err(bad(
            "session_needed",
            "This is only possible when signed in, not with an API token",
        ));
    }
    let dir = app.dir.clone();
    let settings = tokio::task::spawn_blocking(move || backup::prepare_restore(&dir, &body))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(|e| bad("backup_invalid", format!("{e:#}")))?;
    app.restart_soon();
    Ok(Json(json!({ "admin_url": settings.admin_url() })))
}

async fn preview(axum::extract::State(app): Shared, body: Bytes) -> ApiResult<Json<Value>> {
    let dir = app.dir.clone();
    let (id, preview) = tokio::task::spawn_blocking(move || import::accept(&dir, &body))
        .await
        .map_err(anyhow::Error::from)??;
    Ok(Json(json!({ "id": id, "found": preview })))
}

async fn apply(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(choice): Json<import::Choice>,
) -> ApiResult<Json<import::Outcome>> {
    let (dir, settings) = (app.dir.clone(), app.settings());
    let outcome = app.db.call(move |db| Ok(import::apply(db, &dir, &choice, &settings)?)).await?;
    app.changed();
    app.audit(&who, "import.3x-ui", format!("{} + {}", outcome.inbounds, outcome.customers));
    Ok(Json(outcome))
}

#[derive(Deserialize)]
struct Before {
    /// Entries older than this one, for loading more.
    #[serde(default = "newest")]
    before: i64,
}

fn newest() -> i64 {
    i64::MAX
}

async fn audit(
    axum::extract::State(app): Shared,
    Query(query): Query<Before>,
) -> ApiResult<Json<Value>> {
    let list: Vec<Value> = app
        .db
        .call(move |db| {
            let mut q = db.prepare_cached(
                "SELECT id, at, actor, ip, action, detail FROM audit WHERE id < ?1 ORDER BY id DESC LIMIT 100",
            )?;
            let rows = q.query_map([query.before], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?, "at": r.get::<_, i64>(1)?, "actor": r.get::<_, String>(2)?,
                    "ip": r.get::<_, String>(3)?, "action": r.get::<_, String>(4)?,
                    "detail": r.get::<_, String>(5)?,
                }))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await?;
    Ok(Json(list.into()))
}
