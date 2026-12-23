//! Inbounds.

use super::{DONE, Json, Path, Shared, Who};
use crate::{
    panel::{
        App,
        error::ApiResult,
        inbounds::{self, Inbound, InboundInput},
    },
    target,
    util::now,
    xray::keys,
};
use axum::{
    Router,
    http::StatusCode,
    routing::{get, post, put},
};
use rusqlite::named_params;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/inbounds", get(list).post(create))
        .route("/inbounds/{id}", put(update).delete(remove))
        .route("/inbounds/{id}/reset", post(reset))
        .route("/inbounds/{id}/check", post(check))
        .route("/keys", post(new_keys))
}

async fn list(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<Json<Value>> {
    let list = app
        .db
        .call(move |db| {
            let mut q = db.prepare_cached(&format!(
                "SELECT COUNT(*) FROM users u, inbounds i WHERE i.id = :id AND {}",
                crate::panel::customers::HAS_ACCESS
            ))?;
            inbounds::list(db)?
                .into_iter()
                .map(|mut inbound| {
                    let customers: i64 =
                        q.query_row(named_params! { ":id": inbound.id }, |r| r.get(0))?;
                    if who.read_only {
                        inbound.private_key.clear();
                    }
                    let mut value = serde_json::to_value(&inbound)?;
                    value["customers"] = customers.into();
                    let host = target::split_dest(&inbound.dest).map(|(host, _)| host);
                    value["discouraged"] = host.is_ok_and(|h| target::discouraged(&h)).into();
                    Ok(value)
                })
                .collect::<anyhow::Result<Vec<Value>>>()
        })
        .await?;
    Ok(Json(list.into()))
}

fn describe(inbound: &Inbound) -> String {
    format!("{}:{} {}", inbound.node_name, inbound.port, inbound.remark).trim().to_string()
}

async fn save(app: &Arc<App>, id: Option<i64>, input: InboundInput) -> ApiResult<Inbound> {
    let saved = app
        .db
        .call(move |db| {
            let id = inbounds::save(db, id, &input, now())?;
            Ok(inbounds::get(db, id)?)
        })
        .await?;
    app.changed();
    Ok(saved)
}

async fn create(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(input): Json<InboundInput>,
) -> ApiResult<Json<Inbound>> {
    let saved = save(&app, None, input).await?;
    app.audit(&who, "inbound.create", describe(&saved));
    Ok(Json(saved))
}

async fn update(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(input): Json<InboundInput>,
) -> ApiResult<Json<Inbound>> {
    let saved = save(&app, Some(id), input).await?;
    app.audit(&who, "inbound.update", describe(&saved));
    Ok(Json(saved))
}

async fn remove(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let removed = app
        .db
        .call(move |db| {
            let inbound = inbounds::get(db, id)?;
            db.execute("DELETE FROM inbounds WHERE id = ?1", [id])?;
            Ok(inbound)
        })
        .await?;
    app.changed();
    app.audit(&who, "inbound.delete", describe(&removed));
    DONE
}

async fn reset(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let inbound = app
        .db
        .call(move |db| {
            db.execute("UPDATE inbounds SET up = 0, down = 0 WHERE id = ?1", [id])?;
            Ok(inbounds::get(db, id)?)
        })
        .await?;
    app.audit(&who, "inbound.reset", describe(&inbound));
    DONE
}

/// Connects from the panel the way a stranger would. If the destination's certificate comes back,
/// the port is open, Xray runs and the server reaches the destination.
async fn check(axum::extract::State(app): Shared, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let settings = app.settings();
    let (inbound, hosts) = app
        .db
        .call(move |db| {
            let inbound = inbounds::get(db, id)?;
            let node = crate::panel::nodes::get(db, &settings, inbound.node_id, now())?;
            let hosts = [inbound.public_host.clone(), node.address, node.detected_ip];
            Ok((inbound, hosts))
        })
        .await?;
    let port = inbound.public_port.unwrap_or(inbound.port);
    let name = inbound.server_names.first().cloned().unwrap_or_default();
    let host = hosts.into_iter().find(|h| !h.is_empty());
    let mut result = match &host {
        Some(host) => target::check_at(host, port, &name).await,
        None => target::check_at(&app.settings().public_host, port, &name).await,
    };
    let mut local = false;
    if host.is_none() && result.error.is_some() {
        // The panel's own server. Many providers do not let a server reach its public address.
        result = target::check_at("127.0.0.1", inbound.port, &name).await;
        local = true;
    }
    Ok(Json(json!({
        "ok": result.error.is_none(),
        "local": local,
        "error": result.error,
        "latency_ms": result.latency_ms,
        "certificate_names": result.certificate_names,
    })))
}

async fn new_keys() -> Json<Value> {
    let pair = keys::generate();
    Json(json!({
        "private_key": pair.private,
        "public_key": pair.public,
        "short_id": keys::short_id(),
    }))
}
