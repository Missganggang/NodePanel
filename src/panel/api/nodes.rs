//! Servers.

use super::{DONE, Json, Path, Query, Shared, Who};
use crate::{
    panel::{
        App, addresses, deploy,
        desired::user_key,
        error::{ApiResult, bad},
        inbounds::{self, InboundInput},
        live::lock,
        nodes::{self, NodeInput},
        updates,
    },
    shared::{Action, RoutingSpec, customer_in_log},
    util::now,
};
use anyhow::Context;
use axum::{
    Router,
    http::StatusCode,
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/nodes", get(list).post(create))
        .route("/nodes/{id}", put(update).delete(remove))
        .route("/nodes/{id}/join", post(join))
        .route("/nodes/{id}/place", post(place))
        .route("/nodes/{id}/retire", post(retire))
        .route("/nodes/{id}/restart", post(restart))
        .route("/nodes/{id}/logs", get(logs))
        .route("/nodes/{id}/upgrade", post(upgrade))
        .route("/nodes/{id}/check-target", post(check_target))
        .route("/nodes/{id}/deploy", post(start_deploy))
        .route("/deploys/{id}", get(deploy_progress))
}

async fn list(axum::extract::State(app): Shared) -> ApiResult<Json<Vec<Value>>> {
    let settings = app.settings();
    let nodes = app.db.call(move |db| nodes::list(db, &settings, now())).await?;
    let places = lock(&app.places);
    let own_ip = *lock(&app.own_ip);
    let with_place = |node: nodes::Node| {
        let mut value = serde_json::to_value(&node)?;
        value["place"] = serde_json::to_value(places.get(&node.id))?;
        // Only the server next to a panel with a name has none by itself.
        if let Some(ip) = own_ip.filter(|_| node.ip.is_empty() && node.state != "new") {
            value["ip"] = ip.to_string().into();
        }
        Ok(value)
    };
    Ok(Json(nodes.into_iter().map(with_place).collect::<anyhow::Result<_>>()?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewNode {
    node: NodeInput,
    /// Its listeners; without a word about them the usual ones.
    inbounds: Option<Vec<InboundInput>>,
}

async fn create(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(new): Json<NewNode>,
) -> ApiResult<Json<Value>> {
    let name = new.node.name.trim().to_string();
    let id = app
        .db
        .call(move |db| {
            let tx = db.transaction()?;
            let id = nodes::save(&tx, None, &new.node, now())?;
            for mut inbound in new.inbounds.unwrap_or_else(|| inbounds::defaults(id).into()) {
                inbound.node_id = id;
                inbounds::save(&tx, None, &inbound, now())?;
            }
            tx.commit()?;
            Ok(id)
        })
        .await?;
    addresses::check_soon(&app);
    app.audit(&who, "node.create", name);
    Ok(Json(json!({ "id": id })))
}

async fn update(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(input): Json<NodeInput>,
) -> ApiResult<StatusCode> {
    let settings = app.settings();
    let before = app.db.call(move |db| Ok(nodes::get(db, &settings, id, now())?)).await?;
    let outbounds = Value::from(input.custom_outbounds.clone());
    let rules = Value::from(input.custom_rules.clone());
    let routing_changed = outbounds != before.custom_outbounds || rules != before.custom_rules;
    if routing_changed && before.state == "online" {
        // The server's own Xray decides whether it can work with this, before it is saved.
        let routing = RoutingSpec {
            block_private: input.block_private,
            block_bittorrent: input.block_bittorrent,
            blocked_ips: vec![],
            custom_outbounds: input.custom_outbounds.clone(),
            custom_rules: input.custom_rules.clone(),
            shut_out: vec![],
        };
        app.command(id, Action::TestRouting { routing }, Duration::from_secs(20)).await.map_err(
            |e| if e.code == "node_failed" { bad("routing_invalid", e.message) } else { e },
        )?;
    }
    let name = input.name.trim().to_string();
    app.db.call(move |db| Ok(nodes::save(db, Some(id), &input, now())?)).await?;
    app.changed();
    addresses::check_soon(&app);
    app.audit(&who, "node.update", name);
    DONE
}

/// Removes a server. If it is online it stops serving customers first.
async fn remove(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let settings = app.settings();
    let node = app.db.call(move |db| Ok(nodes::get(db, &settings, id, now())?)).await?;
    let stopped = node.state == "online"
        && app.command(id, Action::Leave, Duration::from_secs(10)).await.is_ok();
    app.db.call(move |db| nodes::remove(db, id, stopped, now())).await?;
    app.down.lock().unwrap().remove(&id);
    app.audit(&who, "node.delete", node.name);
    Ok(Json(json!({ "stopped": stopped || node.state == "new" })))
}

#[derive(Deserialize)]
struct JoinOptions {
    #[serde(default = "yes")]
    bbr: bool,
    /// Another command instead of the one so far, which then no longer works.
    #[serde(default)]
    renew: bool,
}

fn yes() -> bool {
    true
}

/// The install command, always the same for the same server.
async fn join(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(options): Json<JoinOptions>,
) -> ApiResult<Json<Value>> {
    let token = app.db.call(move |db| Ok(nodes::install_token(db, id, options.renew)?)).await?;
    if options.renew {
        app.audit(&who, "node.install_command", nodes::name(&app, id).await?);
    }
    Ok(Json(json!({ "command": nodes::install_command(&app, &token, options.bbr) })))
}

/// Looks again where the server's domain leads.
async fn place(axum::extract::State(app): Shared, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let place = addresses::check_one(&app, id).await?;
    Ok(Json(json!({ "place": place })))
}

/// Stops the machine that was this server before.
async fn retire(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    app.db.call(move |db| nodes::retire(db, id, now())).await?;
    app.changed();
    app.audit(&who, "node.retire", nodes::name(&app, id).await?);
    DONE
}

async fn restart(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    app.command(id, Action::RestartXray, Duration::from_secs(30)).await?;
    app.audit(&who, "node.restart_xray", nodes::name(&app, id).await?);
    DONE
}

#[derive(Deserialize)]
struct LogQuery {
    #[serde(default = "lines")]
    lines: usize,
    #[serde(default)]
    find: String,
}

fn lines() -> usize {
    300
}

async fn logs(
    axum::extract::State(app): Shared,
    Path(id): Path<i64>,
    Query(query): Query<LogQuery>,
) -> ApiResult<Json<Value>> {
    let names: HashMap<String, String> = app
        .db
        .call(|db| {
            let mut q = db.prepare_cached("SELECT id, name FROM users")?;
            let rows = q.query_map([], |r| Ok((user_key(r.get(0)?), r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await?;
    // Xray knows customers by number only, people look for a name.
    let find = query.find.trim().to_lowercase();
    let users = names
        .iter()
        .filter(|(_, name)| !find.is_empty() && name.to_lowercase().contains(&find))
        .map(|(key, _)| key.clone())
        .collect();
    let action = Action::Logs { lines: query.lines, find, users };
    let found = app.command(id, action, Duration::from_secs(15)).await?;
    let lines: Vec<String> = serde_json::from_value(found).context("reading a server's log")?;
    let named = |line: String| match customer_in_log(&line) {
        Some((rest, key)) if names.contains_key(key) => {
            format!("{rest} customer: {} ({key})", names[key])
        }
        _ => line,
    };
    Ok(Json(lines.into_iter().map(named).collect::<Vec<_>>().into()))
}

async fn upgrade(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let name = updates::update(&app, id).await?;
    app.audit(&who, "node.upgrade", name);
    DONE
}

#[derive(Deserialize)]
struct Target {
    dest: String,
}

/// Checks a destination from the server that will use it: what matters is that server's network.
async fn check_target(
    axum::extract::State(app): Shared,
    Path(id): Path<i64>,
    Json(target): Json<Target>,
) -> ApiResult<Json<Value>> {
    let host = if target.dest.trim().is_empty() {
        crate::target::DEFAULT_DEST.to_string()
    } else {
        target.dest
    };
    if nodes::is_online(&app, id).await? {
        let action = Action::CheckTarget { host };
        return Ok(Json(app.command(id, action, Duration::from_secs(15)).await?));
    }
    // Before the server is installed, the panel's own view is a good first answer.
    let mut result =
        serde_json::to_value(crate::target::check(&host).await).map_err(anyhow::Error::from)?;
    result["from_panel"] = true.into();
    Ok(Json(result))
}

async fn start_deploy(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(login): Json<deploy::Login>,
) -> ApiResult<Json<Value>> {
    let detail = format!("{}@{}:{}", login.user, login.host.trim(), login.port);
    let job = deploy::start(&app, id, login).await?;
    app.audit(&who, "node.install_ssh", detail);
    Ok(Json(json!({ "id": job })))
}

async fn deploy_progress(
    axum::extract::State(app): Shared,
    Path(id): Path<String>,
) -> ApiResult<Json<deploy::Progress>> {
    Ok(Json(app.deploys.progress(&id)?))
}
