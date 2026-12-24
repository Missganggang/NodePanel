//! Inbounds.

use super::{DONE, Json, Path, Shared, Who};
use crate::{
    panel::{
        App,
        addresses::{self, Place},
        error::ApiResult,
        inbounds::{self, Inbound, InboundInput, Kind},
        nodes,
    },
    quic, target,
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
use std::{net::IpAddr, sync::Arc};

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/inbounds", get(list).post(create))
        .route("/inbounds/{id}", put(update).delete(remove))
        .route("/inbounds/{id}/reset", post(reset))
        .route("/inbounds/{id}/check", post(check))
        .route("/keys", post(new_keys))
        .route("/targets", get(targets))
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
                    // Hysteria2 passes itself off differently, and any site will do.
                    let host = target::split_dest(&inbound.dest).map(|(host, _)| host);
                    value["discouraged"] = (inbound.protocol == Kind::Vless
                        && host.is_ok_and(|h| target::discouraged(&h)))
                    .into();
                    Ok(value)
                })
                .collect::<anyhow::Result<Vec<Value>>>()
        })
        .await?;
    Ok(Json(list.into()))
}

fn describe(inbound: &Inbound) -> String {
    format!("{} :{}", inbound.title(), inbound.port)
}

async fn save(app: &Arc<App>, id: Option<i64>, input: InboundInput) -> ApiResult<Inbound> {
    let saved = app
        .db
        .call(move |db| {
            let tx = db.transaction()?;
            let saved =
                inbounds::save(&tx, id, &input, now()).and_then(|id| inbounds::get(&tx, id))?;
            tx.commit()?;
            Ok(saved)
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

/// Knocks from the panel the way a stranger would. With VLESS the destination's certificate has to
/// come back: then the port is open, Xray runs and the server reaches the destination.
async fn check(axum::extract::State(app): Shared, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let settings = app.settings();
    let (inbound, node) = app
        .db
        .call(move |db| {
            let inbound = inbounds::get(db, id)?;
            let node = nodes::get(db, &settings, inbound.node_id, now())?;
            Ok((inbound, node))
        })
        .await?;
    // An agent without an address of its own sits next to the panel.
    let beside_us = node.state != "new" && node.detected_ip.is_empty();
    let own = if beside_us { app.settings().public_host.clone() } else { node.detected_ip };
    // Whether a port is open is a question to this machine. A domain that leads to another one, or
    // nowhere yet, has no say in that, and there is a notice about it anyway.
    let is_name = |host: &str| !host.is_empty() && host.parse::<IpAddr>().is_err();
    let relayed = !inbound.public_host.is_empty();
    let astray = !relayed
        && is_name(&node.address)
        && !own.is_empty()
        && addresses::check_one(&app, node.id).await? != Some(Place::Here);
    let host = match (relayed, astray || node.address.is_empty()) {
        (true, _) => inbound.public_host.clone(),
        (false, true) => own,
        (false, false) => node.address,
    };

    let found = addresses::resolve(&host).await;
    let nowhere = found.as_ref().is_some_and(|ips| ips.is_empty());
    let mut result = knock(&inbound, &host, inbound.public_port.unwrap_or(inbound.port)).await;
    // What goes to an address of the same machine never leaves it.
    let mut local = beside_us
        && !relayed
        && found.is_some_and(|ips| ips.iter().any(|ip| addresses::is_ours(*ip)));
    if beside_us && !relayed && result.error.is_some() {
        // Many providers do not let a server reach its public address.
        result = knock(&inbound, "127.0.0.1", inbound.port).await;
        local = true;
    }
    Ok(Json(json!({
        "ok": result.error.is_none(),
        "local": local,
        // What was tested, and why it is not the domain.
        "host": host,
        "astray": astray,
        "nowhere": nowhere && !local,
        "error": result.error,
        "latency_ms": result.latency_ms,
        "certificate_names": result.certificate_names,
    })))
}

async fn knock(inbound: &Inbound, host: &str, port: u16) -> target::TargetCheck {
    match inbound.protocol {
        Kind::Vless => target::check_at(host, port, inbound.site()).await,
        Kind::Hysteria2 => {
            let mut result = target::TargetCheck::default();
            match quic::knock(host, port, &inbound.obfs).await {
                Ok(latency) => result.latency_ms = latency,
                Err(e) => result.error = Some(format!("{e:#}")),
            }
            result
        }
    }
}

/// Sites that suit a server without a site of its own.
async fn targets() -> Json<Value> {
    Json(json!({ "default": target::DEFAULT_DEST, "recommended": target::RECOMMENDED }))
}

async fn new_keys() -> Json<Value> {
    let pair = keys::generate();
    Json(json!({
        "private_key": pair.private,
        "public_key": pair.public,
        "short_id": keys::short_id(),
    }))
}
