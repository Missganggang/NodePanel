//! What agents talk to.

use super::{
    App, addresses,
    auth::{bearer, client_ip},
    desired::{self, parse_id},
    error::{ApiError, ApiResult, bad},
    live::lock,
    nodes, telegram, traffic,
};
use crate::{
    shared::{
        CommandResult, EnrollReply, EnrollRequest, NODE_REMOVED, PanelAddress, Report,
        WATCH_HOLD_SECS, WatchReply,
    },
    util::{hash_token, now, random_token},
};
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, FromRef, FromRequestParts, Path, Query, State},
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/enroll", post(enroll))
        .route("/report", post(report))
        .route("/watch", get(watch))
        .route("/result/{id}", post(result))
        .route("/bin/{os}/{arch}", get(binary))
        .route("/xray/{version}/{platform}", get(xray))
        .route("/install/{token}", get(install_script))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
}

/// An enrolled node, identified by its secret.
struct Node {
    id: i64,
    /// Another machine has taken its place, but it still serves customers for a while.
    previous: bool,
    /// Where its agent comes from; none if that is the panel's own server.
    ip: Option<IpAddr>,
}

impl<S: Send + Sync> FromRequestParts<S> for Node
where
    Arc<App>: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> ApiResult<Self> {
        let app = Arc::<App>::from_ref(state);
        let refuse = || ApiError::new(StatusCode::UNAUTHORIZED, "unknown_node", "Unknown node");
        let hash = hash_token(bearer(&parts.headers).ok_or_else(refuse)?);
        let (node, removed): (Option<(i64, bool)>, bool) = app
            .db
            .call(move |db| {
                let node = db
                    .prepare_cached(
                        "SELECT id, secret_hash IS NOT ?1 FROM nodes
                         WHERE secret_hash = ?1 OR prev_secret_hash = ?1",
                    )?
                    .query_row([&hash], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                Ok((node, node.is_none() && nodes::was_removed(db, &hash)?))
            })
            .await?;
        if removed {
            return Err(ApiError::new(
                StatusCode::GONE,
                NODE_REMOVED,
                "This server was removed from the panel",
            ));
        }
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
        let ip = peer.map(|p| client_ip(&app, p, &parts.headers)).filter(|ip| !ip.is_loopback());
        let (id, previous) = node.ok_or_else(refuse)?;
        Ok(Self { id, previous, ip })
    }
}

async fn enroll(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(request): Json<EnrollRequest>,
) -> ApiResult<Json<EnrollReply>> {
    let ip = client_ip(&app, peer, &headers);
    let secret = random_token(32);
    let secret_hash = hash_token(&secret);
    // The panel's own server goes by the panel's address, also if its agent does not come through
    // the back door. Its links would change otherwise.
    let own = addresses::is_beside_us(&app, ip).await;
    let detected = if own { String::new() } else { ip.to_string() };
    let machine = nodes::Machine { secret_hash, before: request.before, ip: detected };
    let joined =
        app.db.call(move |db| nodes::join(db, &request.token, &machine, now())).await?.ok_or_else(
            || {
                bad(
                    "join_token",
                    "This install command is no longer valid. Copy the current one from the panel.",
                )
            },
        )?;
    let nodes::Joined { id, name, instead_of } = joined;
    app.audit_as("node", ip, "node.join", format!("{name} ({})", request.hostname));
    if let Some(before) = instead_of {
        // Worth knowing in any case, and all the more if it was not the admin who did this.
        let settings = app.settings();
        let before = if before.is_empty() { settings.public_host.clone() } else { before };
        app.notify(if settings.chinese() {
            format!("🔁 {name} 已换到新机器 {ip}。旧机器 {before} 还会继续服务 7 天。")
        } else {
            format!("🔁 {name} now runs on a new machine, {ip}. The one before, {before}, goes on for 7 days.")
        });
    }
    lock(&app.down).remove(&id);
    app.changed();
    addresses::check_soon(&app);
    Ok(Json(EnrollReply { node_id: id, secret }))
}

async fn report(
    State(app): State<Arc<App>>,
    node: Node,
    Json(mut report): Json<Report>,
) -> ApiResult<StatusCode> {
    let at = now();
    let settings = app.settings();
    let batch = report.batch.take();
    let online = std::mem::take(&mut report.online);
    let status = serde_json::to_string(&report).map_err(anyhow::Error::from)?;
    let (id, name, depleted) = app
        .db
        .call(move |db| {
            let depleted = match batch {
                Some(batch) => traffic::ingest(db, &settings, node.id, node.previous, &batch, at)?,
                None => vec![],
            };
            let name: String = if node.previous {
                // Of one that used to sit next to the panel no address is known. It shows once the
                // panel has moved away from there.
                let ip = node.ip.map(|ip| ip.to_string()).unwrap_or_default();
                db.query_row(
                    "UPDATE nodes SET prev_seen_at = ?2,
                        prev_ip = CASE prev_ip WHEN '' THEN ?3 ELSE prev_ip END
                     WHERE id = ?1 RETURNING name",
                    params![node.id, at, ip],
                    |r| r.get(0),
                )?
            } else {
                db.query_row(
                    "UPDATE nodes SET seen_at = ?2, status = ?3 WHERE id = ?1 RETURNING name",
                    params![node.id, at, status],
                    |r| r.get(0),
                )?
            };
            Ok((node.id, name, depleted))
        })
        .await?;
    if !depleted.is_empty() {
        app.changed();
        telegram::customers_depleted(&app, depleted);
    }
    {
        let mut devices = lock(&app.live.devices);
        for user in &online {
            if let Some(user_id) = parse_id(&user.key, "u") {
                for ip in &user.ips {
                    devices.seen(user_id, id, ip, at);
                }
            }
        }
    }
    app.enforce_device_limits(at).await?;
    if node.previous {
        return Ok(StatusCode::NO_CONTENT);
    }
    if let Some(since) = lock(&app.down).remove(&id) {
        let text = app.settings().t("is back online. Minutes away:", "已恢复在线，离线分钟数：");
        app.notify(format!("🟢 {name} {text} {}", (at - since) / 60 + 1));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct WatchQuery {
    #[serde(default)]
    rev: String,
    /// What the agent understands. The first ones do not tell.
    #[serde(default, rename = "v")]
    level: u32,
}

/// Answers as soon as the node has something to do or the panel moves, else after a while.
async fn watch(
    State(app): State<Arc<App>>,
    node: Node,
    Query(query): Query<WatchQuery>,
) -> ApiResult<Json<WatchReply>> {
    let mut changes = app.changes.subscribe();
    let wake = app.live.wake(node.id);
    if !node.previous {
        app.live.set_level(node.id, query.level);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WATCH_HOLD_SECS);
    let mut told = None;
    let local = node.ip.is_none();
    loop {
        changes.borrow_and_update();
        // Listen before looking, so that a command queued in between is not missed.
        let mut command = std::pin::pin!(wake.notified());
        command.as_mut().enable();
        let settings = app.settings();
        let panel = PanelAddress {
            url: if local { settings.local_agent_url() } else { settings.agent_url() },
            pins: app.pins(),
            from_outside: local.then(|| settings.agent_url()),
        };
        let state = app.desired_state(node.id, query.level).await?;
        let rev = desired::revision(&state)?;
        let commands = if node.previous { vec![] } else { app.live.take_commands(node.id) };
        let state = (rev != query.rev).then_some(state);
        let moved = told.replace(panel.clone()).is_some_and(|before| before != panel);
        let late = tokio::time::Instant::now() >= deadline;
        if state.is_some() || !commands.is_empty() || moved || late {
            return Ok(Json(WatchReply { rev, state, commands, panel: Some(panel) }));
        }
        tokio::select! {
            // Several changes in a row become one update.
            _ = changes.changed() => tokio::time::sleep(Duration::from_millis(50)).await,
            () = command => {}
            () = tokio::time::sleep_until(deadline) => {}
            () = app.stopping.cancelled() => {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "restarting",
                    "The panel is restarting",
                ));
            }
        }
    }
}

async fn result(
    State(app): State<Arc<App>>,
    node: Node,
    Path(id): Path<String>,
    Json(result): Json<CommandResult>,
) -> StatusCode {
    if !node.previous {
        app.live.answer(node.id, &id, result);
    }
    StatusCode::NO_CONTENT
}

fn file(data: Vec<u8>, sha256: &str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::HeaderName::from_static("x-sha256"), sha256),
        ],
        Body::from(data),
    )
        .into_response()
}

/// The agent program. It is not secret, and new servers need it before they are enrolled.
async fn binary(
    State(app): State<Arc<App>>,
    Path((os, arch)): Path<(String, String)>,
) -> ApiResult<Response> {
    let (data, sha256) = app.programs.read(&os, &arch).await?;
    Ok(file(data, &sha256))
}

async fn xray(
    State(app): State<Arc<App>>,
    _node: Node,
    Path((version, platform)): Path<(String, String)>,
) -> ApiResult<Response> {
    let (data, sha256) = app.xray_cache.get(&version, &platform).await?;
    Ok(file(data, &sha256))
}

#[derive(Deserialize)]
struct InstallOptions {
    #[serde(default = "yes")]
    bbr: u8,
}

fn yes() -> u8 {
    1
}

async fn install_script(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(token): Path<String>,
    Query(options): Query<InstallOptions>,
) -> ApiResult<Response> {
    let local = addresses::is_ours(client_ip(&app, peer, &headers));
    let script = nodes::install_script(&app, &token, options.bbr != 0, local).await?;
    Ok(([(header::CONTENT_TYPE, "text/x-shellscript; charset=utf-8")], script).into_response())
}
