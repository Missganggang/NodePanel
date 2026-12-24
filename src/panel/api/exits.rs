//! Exit IPs.

use super::{DONE, Json, Path, Shared, Who, csv};
use crate::{
    panel::{
        App,
        error::{ApiResult, bad},
        exits::{
            self, Exit, ExitInput, Socks,
            checks::{self, Found},
            parse,
        },
        live::lock,
        subscription::size,
    },
    util::now,
};
use axum::{
    Router,
    http::StatusCode,
    response::Response,
    routing::{get, post, put},
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/exits", get(list).post(add))
        .route("/exits.csv", get(export))
        .route("/exits/figures", get(figures))
        .route("/exits/parse", post(read_list))
        .route("/exits/check", post(check))
        .route("/exits/replace", post(replace))
        .route("/exits/delete", post(remove))
        .route("/exits/assign", post(assign))
        .route("/exits/{id}", put(update))
        .route("/exits/{id}/move", post(move_customers))
}

/// An exit with everything that is known about it.
#[derive(Serialize)]
struct Known {
    #[serde(flatten)]
    exit: Exit,
    state: &'static str,
    /// What each server found out the last time.
    checks: Vec<Found>,
    checking: bool,
    customers: Vec<Value>,
}

async fn everything(app: &App) -> ApiResult<Vec<Known>> {
    let (list, mut latest, mut customers) = app
        .db
        .call(|db| Ok((exits::list(db)?, checks::latest(db, now())?, exits::customers(db)?)))
        .await?;
    let checking = lock(&app.live.checking);
    Ok(list
        .into_iter()
        .map(|exit| {
            let checks = latest.remove(&exit.id).unwrap_or_default();
            let customers = customers.remove(&exit.id).unwrap_or_default();
            Known {
                state: checks::state(&exit, &checks),
                checking: checking.contains_key(&exit.id),
                checks,
                customers: customers
                    .into_iter()
                    .map(|(id, name)| json!({ "id": id, "name": name }))
                    .collect(),
                exit,
            }
        })
        .collect())
}

async fn list(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<Json<Vec<Known>>> {
    let mut list = everything(&app).await?;
    if who.read_only {
        list.iter_mut().for_each(|known| known.exit.socks.password.clear());
    }
    Ok(Json(list))
}

/// The state of the pool in short.
async fn figures(axum::extract::State(app): Shared) -> ApiResult<Json<Value>> {
    let (mut free, mut trouble) = (0, 0);
    let list = everything(&app).await?;
    for known in &list {
        match known.state {
            "broken" | "partly" if !known.customers.is_empty() => trouble += 1,
            "unchecked" | "works" if known.customers.is_empty() => free += 1,
            _ => {}
        }
    }
    Ok(Json(json!({ "total": list.len(), "free": free, "trouble": trouble })))
}

async fn export(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<Response> {
    let settings = app.settings();
    let date = |at: Option<i64>| {
        at.and_then(|at| DateTime::from_timestamp(at, 0))
            .map(|d| d.with_timezone(&settings.offset()).format("%Y-%m-%d").to_string())
            .unwrap_or_default()
    };
    let head = [
        "Exit",
        "IP",
        "Country",
        "Host",
        "Port",
        "User",
        "Password",
        "State",
        "Customers",
        "Upload",
        "Download",
        "Rented until",
        "Note",
    ];
    let rows =
        everything(&app).await?.into_iter().map(|Known { exit: e, state, customers, .. }| {
            let names: Vec<&str> = customers.iter().filter_map(|c| c["name"].as_str()).collect();
            vec![
                e.title.clone(),
                e.ip.clone(),
                e.country.clone(),
                e.socks.host.clone(),
                e.socks.port.to_string(),
                e.socks.username.clone(),
                if who.read_only { String::new() } else { e.socks.password.clone() },
                state.into(),
                names.join(", "),
                size(e.up),
                size(e.down),
                date(e.expires_at),
                e.note.clone(),
            ]
        });
    Ok(csv("exits.csv", std::iter::once(head.map(String::from).to_vec()).chain(rows)))
}

#[derive(Deserialize)]
struct Text {
    text: String,
}

/// Reads a list the way providers send it, without changing anything.
async fn read_list(
    axum::extract::State(app): Shared,
    Json(Text { text }): Json<Text>,
) -> ApiResult<Json<Vec<Value>>> {
    let lines = app
        .db
        .call(move |db| {
            let mut seen = HashSet::new();
            let mut lines = vec![];
            for parsed in parse::parse(&text) {
                lines.push(match parsed.result {
                    Ok((server, name)) => json!({
                        "line": parsed.line,
                        "known": exits::known(db, &server)?,
                        "twice": !seen.insert(server.clone()),
                        "server": server,
                        "name": name,
                    }),
                    Err(problem) => json!({ "line": parsed.line, "problem": problem }),
                });
            }
            Ok(lines)
        })
        .await?;
    Ok(Json(lines))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    server: Socks,
    #[serde(default)]
    name: String,
}

fn pairs(list: Vec<Named>) -> Vec<(Socks, String)> {
    list.into_iter().map(|n| (n.server, n.name)).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewExits {
    servers: Vec<Named>,
    #[serde(default)]
    note: String,
    expires_at: Option<i64>,
}

/// Has servers look at some exits, if there are any that can. Tells whether there are.
async fn look(app: &Arc<App>, ids: Vec<i64>) -> ApiResult<bool> {
    let nodes = checks::able(app).await?;
    if nodes.is_empty() {
        return Ok(false);
    }
    let jobs = app.db.call(move |db| checks::all_of(db, &ids, &nodes, now())).await?;
    checks::start(app, jobs);
    Ok(true)
}

async fn add(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(new): Json<NewExits>,
) -> ApiResult<Json<Value>> {
    if !(1..=2000).contains(&new.servers.len()) {
        return Err(bad("value_invalid", "Add between 1 and 2000 exits at a time"));
    }
    let count = new.servers.len();
    let ids = app
        .db
        .call(move |db| {
            let tx = db.transaction()?;
            let ids = exits::add(&tx, &pairs(new.servers), new.expires_at, &new.note, now())?;
            tx.commit()?;
            Ok(ids)
        })
        .await?;
    look(&app, ids.clone()).await?;
    app.audit(&who, "exit.create", format!("×{count}"));
    Ok(Json(json!({ "ids": ids })))
}

async fn update(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(input): Json<ExitInput>,
) -> ApiResult<StatusCode> {
    let (before, after) = app
        .db
        .call(move |db| {
            let tx = db.transaction()?;
            let before = exits::get(&tx, id)?;
            exits::update(&tx, id, &input)?;
            let after = exits::get(&tx, id)?;
            tx.commit()?;
            Ok((before, after))
        })
        .await?;
    app.changed();
    if after.enabled && (after.socks != before.socks || !before.enabled) {
        look(&app, vec![id]).await?;
    }
    app.audit(&who, "exit.update", before.title);
    DONE
}

#[derive(Deserialize)]
struct Chosen {
    ids: Vec<i64>,
}

async fn check(
    axum::extract::State(app): Shared,
    Json(Chosen { ids }): Json<Chosen>,
) -> ApiResult<StatusCode> {
    if !look(&app, ids).await? {
        return Err(bad(
            "no_checker",
            "No connected server can check exits right now. Install a server, or update its agent, first.",
        ));
    }
    DONE
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    ids: Vec<i64>,
    servers: Vec<Named>,
    expires_at: Option<i64>,
}

async fn replace(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(new): Json<Replacement>,
) -> ApiResult<StatusCode> {
    let ids = new.ids.clone();
    app.db
        .call(move |db| {
            let tx = db.transaction()?;
            exits::replace(&tx, &new.ids, &pairs(new.servers), new.expires_at)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    app.changed();
    app.audit(&who, "exit.replace", format!("×{}", ids.len()));
    look(&app, ids).await?;
    DONE
}

/// Deletes those that nobody uses. The others stay.
async fn remove(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(Chosen { ids }): Json<Chosen>,
) -> ApiResult<Json<Value>> {
    let asked = ids.len();
    let deleted = app
        .db
        .call(move |db| {
            let tx = db.transaction()?;
            let deleted = exits::remove(&tx, &ids)?;
            tx.commit()?;
            Ok(deleted)
        })
        .await?;
    if deleted > 0 {
        app.audit(&who, "exit.delete", format!("×{deleted}"));
    }
    Ok(Json(json!({ "deleted": deleted, "in_use": asked - deleted })))
}

#[derive(Deserialize)]
struct Pair {
    exit_id: i64,
    customer_id: i64,
}

#[derive(Deserialize)]
struct Pairs {
    pairs: Vec<Pair>,
}

/// Gives exits to customers who are here already.
async fn assign(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(Pairs { pairs }): Json<Pairs>,
) -> ApiResult<StatusCode> {
    let count = pairs.len();
    app.db
        .call(move |db| {
            let tx = db.transaction()?;
            for pair in pairs {
                exits::give(&tx, pair.customer_id, pair.exit_id)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
    app.changed();
    app.audit(&who, "exit.assign", format!("×{count}"));
    DONE
}

#[derive(Deserialize)]
struct Destination {
    to: i64,
}

async fn move_customers(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(Destination { to }): Json<Destination>,
) -> ApiResult<Json<Value>> {
    let (from, new, moved) = app
        .db
        .call(move |db| {
            let tx = db.transaction()?;
            let titles = (exits::get(&tx, id)?.title, exits::get(&tx, to)?.title);
            let moved = exits::move_customers(&tx, id, to)?;
            tx.commit()?;
            Ok((titles.0, titles.1, moved))
        })
        .await?;
    app.changed();
    app.audit(&who, "exit.move", format!("{from} → {new} ×{moved}"));
    Ok(Json(json!({ "moved": moved })))
}
