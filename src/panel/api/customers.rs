//! Customers.

use super::{DONE, Json, Path, Query, Shared, Who, csv};
use crate::{
    panel::{
        App,
        customers::{self, CUSTOMER_COLUMNS, Customer, CustomerInput, Renewal, STATUS},
        error::{ApiResult, bad},
        exits::{self, Line},
        inbounds::Kind,
        links::{self, Link},
        live::lock,
        settings::Settings,
        subscription::size,
    },
    util::now,
};
use anyhow::Result;
use axum::{
    Router,
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use chrono::DateTime;
use rusqlite::{Connection, ToSql, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/customers", get(list).post(create))
        .route("/customers/bulk", post(bulk))
        .route("/customers/addresses", post(addresses))
        .route("/customers/addresses.csv", post(addresses_csv))
        .route("/customers.csv", get(export))
        .route("/customers/{id}", get(detail).put(update).delete(remove))
        .route("/customers/{id}/renew", post(renew))
        .route("/customers/{id}/reset", post(reset))
        .route("/customers/{id}/rotate", post(rotate))
}

#[derive(Deserialize)]
#[serde(default)]
struct Filter {
    search: String,
    /// One of the states a customer can be in, or `online`.
    status: String,
    group: Option<String>,
    plan_id: Option<i64>,
    sort: String,
    desc: bool,
    page: i64,
    size: i64,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            search: String::new(),
            status: String::new(),
            group: None,
            plan_id: None,
            sort: "id".into(),
            desc: true,
            page: 1,
            size: 50,
        }
    }
}

fn select(
    db: &Connection,
    filter: &Filter,
    online: &[i64],
    now: i64,
) -> Result<(i64, Vec<Customer>)> {
    let mut conditions = vec!["1 = 1"];
    let online = serde_json::to_string(online)?;
    let mut values: Vec<(&str, &dyn ToSql)> = vec![(":now", &now)];
    let search = filter.search.trim().to_lowercase();
    if !search.is_empty() {
        conditions.push(
            "(instr(lower(u.name), :search) OR instr(lower(u.contact), :search)
              OR instr(lower(u.note), :search) OR u.uuid = :search OR u.sub_token = :search
              OR u.id IN (SELECT x.user_id FROM user_exits x JOIN exits e ON e.id = x.exit_id
                WHERE instr(lower(e.name || ' ' || e.ip || ' ' || e.host), :search)))",
        );
        values.push((":search", &search));
    }
    if filter.status == "online" {
        conditions.push("u.id IN (SELECT value FROM json_each(:online))");
        values.push((":online", &online));
    } else if !filter.status.is_empty() {
        conditions.push("status = :status");
        values.push((":status", &filter.status));
    }
    if let Some(group) = &filter.group {
        conditions.push("u.group_name = :group");
        values.push((":group", group));
    }
    if let Some(plan) = &filter.plan_id {
        conditions.push("u.plan_id = :plan");
        values.push((":plan", plan));
    }
    let order = match filter.sort.as_str() {
        "name" => "u.name COLLATE NOCASE",
        "used_bytes" => "u.used_bytes",
        // Without an end date means later than any date.
        "expires_at" => "COALESCE(u.expires_at, 1 << 62)",
        "online_at" => "COALESCE(u.online_at, 0)",
        _ => "u.id",
    };
    let direction = if filter.desc { "DESC" } else { "ASC" };
    let from = format!(
        "FROM (SELECT u.*, {STATUS} AS status FROM users u) u WHERE {}",
        conditions.join(" AND ")
    );
    let total =
        db.query_row(&format!("SELECT COUNT(*) {from}"), values.as_slice(), |r| r.get(0))?;
    let size = filter.size.clamp(1, 100_000);
    let offset = (filter.page.max(1) - 1) * size;
    values.extend([(":size", &size as &dyn ToSql), (":offset", &offset)]);
    let items = db
        .prepare(&format!(
            "SELECT {CUSTOMER_COLUMNS}, u.status {from} ORDER BY {order} {direction}, u.id LIMIT :size OFFSET :offset"
        ))?
        .query_map(values.as_slice(), Customer::from_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok((total, items))
}

fn online(app: &App) -> Vec<i64> {
    lock(&app.live.devices).online_users().collect()
}

async fn list(
    axum::extract::State(app): Shared,
    Query(filter): Query<Filter>,
) -> ApiResult<Json<Value>> {
    let ids = online(&app);
    let (total, items, mut exits, groups) = app
        .db
        .call(move |db| {
            let (total, items) = select(db, &filter, &ids, now())?;
            let exits = exits::of_customers(db)?;
            let groups: Vec<String> = db
                .prepare_cached(
                    "SELECT DISTINCT group_name FROM users WHERE group_name <> '' ORDER BY 1",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok((total, items, exits, groups))
        })
        .await?;
    let devices = lock(&app.live.devices);
    let items: Vec<Value> = items
        .iter()
        .map(|c| {
            let mut value = serde_json::to_value(c).unwrap_or_default();
            value["devices"] = devices.active(c.id).len().into();
            value["refused"] = devices.refused(c.id).len().into();
            value["exits"] = exits.remove(&c.id).unwrap_or_default().into();
            value
        })
        .collect();
    Ok(Json(json!({ "total": total, "items": items, "groups": groups })))
}

async fn export(
    axum::extract::State(app): Shared,
    Query(filter): Query<Filter>,
) -> ApiResult<Response> {
    let filter = Filter { page: 1, size: 100_000, ..filter };
    let (ids, settings) = (online(&app), app.settings());
    let (items, exits) = app
        .db
        .call(move |db| Ok((select(db, &filter, &ids, now())?.1, exits::of_customers(db)?)))
        .await?;
    let date = |at: Option<i64>| {
        at.and_then(|at| DateTime::from_timestamp(at, 0))
            .map(|d| d.with_timezone(&settings.offset()).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default()
    };
    let head = [
        "Name",
        "Status",
        "Plan",
        "Group",
        "Used",
        "Quota",
        "Ends",
        "Last online",
        "Exits",
        "Contact",
        "Note",
        "Subscription",
    ];
    let rows = items.iter().map(|c| {
        vec![
            c.name.clone(),
            c.status.clone(),
            c.plan_name.clone().unwrap_or_default(),
            c.group_name.clone(),
            size(c.used_bytes),
            if c.quota_bytes > 0 { size(c.quota_bytes) } else { String::new() },
            date(c.expires_at),
            date(c.online_at),
            exits.get(&c.id).map(|e| e.join(", ")).unwrap_or_default(),
            c.contact.clone(),
            c.note.clone(),
            settings.sub_url(&c.sub_token),
        ]
    });
    Ok(csv("customers.csv", std::iter::once(head.map(String::from).to_vec()).chain(rows)))
}

#[derive(Deserialize)]
struct Chosen {
    ids: Vec<i64>,
}

/// Everything to hand to a customer.
#[derive(Serialize)]
struct Addresses {
    id: i64,
    name: String,
    sub_url: String,
    links: Vec<Link>,
}

async fn addresses_of(app: &App, Chosen { ids }: Chosen) -> ApiResult<Vec<Addresses>> {
    let settings = app.settings();
    let one = move |db: &Connection, id: i64| -> ApiResult<Addresses> {
        let customer = customers::get(db, id, now())?;
        Ok(Addresses {
            id,
            name: customer.name,
            sub_url: settings.sub_url(&customer.sub_token),
            links: links::for_customer(db, &settings, id)?,
        })
    };
    let all = app
        .db
        .call(move |db| Ok(ids.into_iter().map(|id| one(db, id)).collect::<ApiResult<_>>()?))
        .await?;
    Ok(all)
}

async fn addresses(
    axum::extract::State(app): Shared,
    Json(chosen): Json<Chosen>,
) -> ApiResult<Json<Vec<Addresses>>> {
    Ok(Json(addresses_of(&app, chosen).await?))
}

async fn addresses_csv(
    axum::extract::State(app): Shared,
    Json(chosen): Json<Chosen>,
) -> ApiResult<Response> {
    let rows = addresses_of(&app, chosen).await?.into_iter().map(|c| {
        let of = |kind| {
            let urls: Vec<&str> =
                c.links.iter().filter(|l| l.protocol == kind).map(|l| l.url.as_str()).collect();
            urls.join("\n")
        };
        vec![c.name.clone(), of(Kind::Vless), of(Kind::Hysteria2), c.sub_url.clone()]
    });
    let head = ["Name", "VLESS", "Hysteria2", "Subscription"].map(String::from).to_vec();
    Ok(csv("addresses.csv", std::iter::once(head).chain(rows)))
}

async fn detail(axum::extract::State(app): Shared, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let settings = app.settings();
    let mut result = app.db.call(move |db| everything(db, &settings, id, now())).await?;
    let devices = lock(&app.live.devices);
    let list = |devices: &[crate::panel::devices::Device]| -> Vec<Value> {
        devices
            .iter()
            .map(|d| json!({ "ip": d.ip, "node_id": d.node_id, "since": d.since }))
            .collect()
    };
    result["active_devices"] = list(devices.active(id)).into();
    result["refused_devices"] = list(devices.refused(id)).into();
    Ok(Json(result))
}

fn everything(db: &Connection, settings: &Settings, id: i64, now: i64) -> Result<Value> {
    let customer = customers::get(db, id, now)?;
    let day = settings.day(now);
    let usage: Vec<Value> = {
        let mut q = db.prepare_cached(
            "SELECT day, SUM(up), SUM(down) FROM usage_daily WHERE user_id = ?1 AND day > ?2 GROUP BY day",
        )?;
        let found: std::collections::HashMap<i64, (i64, i64)> = q
            .query_map([id, day - 30], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?;
        (day - 29..=day)
            .map(|d| {
                let (up, down) = found.get(&d).copied().unwrap_or_default();
                json!({ "at": settings.day_start(d), "up": up, "down": down })
            })
            .collect()
    };
    let addresses: Vec<Value> = db
        .prepare_cached(
            "SELECT ip, (SELECT name FROM nodes WHERE id = node_id), first_at, last_at FROM user_ips
             WHERE user_id = ?1 ORDER BY last_at DESC LIMIT 50",
        )?
        .query_map([id], |r| {
            Ok(json!({
                "ip": r.get::<_, String>(0)?, "node": r.get::<_, Option<String>>(1)?,
                "first_at": r.get::<_, i64>(2)?, "last_at": r.get::<_, i64>(3)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let payments: Vec<Value> = db
        .prepare_cached(
            "SELECT id, plan_name, amount_cents, note, created_at FROM payments
             WHERE user_id = ?1 ORDER BY created_at DESC, id DESC LIMIT 50",
        )?
        .query_map([id], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "plan_name": r.get::<_, String>(1)?,
                "amount_cents": r.get::<_, i64>(2)?, "note": r.get::<_, String>(3)?,
                "created_at": r.get::<_, i64>(4)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut value = serde_json::to_value(&customer)?;
    value["sub_url"] = settings.sub_url(&customer.sub_token).into();
    value["inbound_ids"] = customers::inbound_ids(db, id)?.into();
    value["lines"] = serde_json::to_value(exits::lines(db, id)?)?;
    value["links"] = serde_json::to_value(links::for_customer(db, settings, id)?)?;
    value["usage"] = usage.into();
    value["addresses"] = addresses.into();
    value["payments"] = payments.into();
    Ok(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCustomers {
    customer: CustomerInput,
    /// More than one creates `name-1`, `name-2` and so on.
    #[serde(default = "one")]
    count: usize,
    /// One customer for each of these instead, with an exit of their own.
    #[serde(default)]
    each: Vec<OwnExit>,
    /// Take quota, duration and limits from the chosen plan.
    #[serde(default)]
    use_plan: bool,
    amount_cents: Option<i64>,
    #[serde(default)]
    payment_note: String,
}

fn one() -> usize {
    1
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnExit {
    name: String,
    exit_id: i64,
}

async fn create(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(new): Json<NewCustomers>,
) -> ApiResult<Json<Value>> {
    let count = if new.each.is_empty() { new.count } else { new.each.len() };
    if !(1..=10_000).contains(&count) {
        return Err(bad("value_invalid", "Create between 1 and 10000 customers at a time"));
    }
    let offset = app.settings().offset();
    let (ids, name) = app
        .db
        .call(move |db| {
            let at = now();
            let tx = db.transaction()?;
            let mut input = new.customer;
            let mut plan_name = String::new();
            if let Some(id) = input.plan_id {
                let plan = customers::plan(&tx, id)?;
                if new.use_plan {
                    customers::apply_plan(&mut input, &plan, at);
                }
                plan_name = plan.name;
            }
            let mut base = input.name.trim().to_string();
            let mut ids = vec![];
            for i in 0..count {
                if let Some(own) = new.each.get(i) {
                    input.name = own.name.clone();
                    input.lines = Some(vec![Line { slot: None, exit_id: Some(own.exit_id) }]);
                    base = new.each[0].name.trim().to_string();
                } else if count > 1 {
                    input.name = format!("{base}-{}", i + 1);
                }
                let id = customers::create(&tx, &input, at, offset)
                    .map_err(|e| bad(e.code, format!("{}: {}", input.name, e.message)))?;
                if let Some(amount) = new.amount_cents {
                    customers::record_payment(&tx, id, &plan_name, amount, &new.payment_note, at)?;
                }
                ids.push(id);
            }
            tx.commit()?;
            Ok((ids, base))
        })
        .await?;
    app.changed();
    let detail = if ids.len() > 1 { format!("{name} ×{}", ids.len()) } else { name };
    app.audit(&who, "customer.create", detail);
    Ok(Json(json!({ "ids": ids })))
}

async fn update(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(input): Json<CustomerInput>,
) -> ApiResult<StatusCode> {
    let offset = app.settings().offset();
    let name = input.name.trim().to_string();
    app.db
        .call(move |db| {
            let tx = db.transaction()?;
            customers::update(&tx, id, &input, now(), offset)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    app.enforce_device_limits(now()).await?;
    app.changed();
    app.audit(&who, "customer.update", name);
    DONE
}

async fn remove(state: Shared, who: Who, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    bulk(state, who, Json(BulkRequest { ids: vec![id], action: BulkAction::Delete })).await
}

async fn renew(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(renewal): Json<Renewal>,
) -> ApiResult<Json<Customer>> {
    let offset = app.settings().offset();
    let customer = app
        .db
        .call(move |db| {
            let tx = db.transaction()?;
            let customer = customers::renew(&tx, id, &renewal, now(), offset)?;
            tx.commit()?;
            Ok(customer)
        })
        .await?;
    app.changed();
    app.audit(&who, "customer.renew", customer.name.clone());
    Ok(Json(customer))
}

async fn reset(state: Shared, who: Who, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    bulk(state, who, Json(BulkRequest { ids: vec![id], action: BulkAction::ResetUsage })).await
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
struct Rotate {
    uuid: bool,
    subscription: bool,
}

/// New credentials, for when a customer has passed theirs on.
async fn rotate(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(what): Json<Rotate>,
) -> ApiResult<StatusCode> {
    let name = app
        .db
        .call(move |db| {
            let name = customers::get(db, id, now())?.name;
            if what.uuid {
                let uuid = exits::new_uuid().to_string();
                db.execute("UPDATE users SET uuid = ?2 WHERE id = ?1", params![id, uuid])?;
            }
            if what.subscription {
                let token = customers::new_sub_token();
                db.execute("UPDATE users SET sub_token = ?2 WHERE id = ?1", params![id, token])?;
            }
            Ok(name)
        })
        .await?;
    app.changed();
    app.audit(&who, "customer.rotate", name);
    DONE
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkRequest {
    ids: Vec<i64>,
    action: BulkAction,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BulkAction {
    Enable,
    Disable,
    Delete,
    ResetUsage,
    Renew(Renewal),
    AddQuota { bytes: i64 },
    SetGroup { group: String },
}

async fn bulk(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(request): Json<BulkRequest>,
) -> ApiResult<StatusCode> {
    let offset = app.settings().offset();
    let kind = match request.action {
        BulkAction::Enable => "customer.enable",
        BulkAction::Disable => "customer.disable",
        BulkAction::Delete => "customer.delete",
        BulkAction::ResetUsage => "customer.reset",
        BulkAction::Renew(_) => "customer.renew",
        BulkAction::AddQuota { .. } => "customer.add_quota",
        BulkAction::SetGroup { .. } => "customer.group",
    };
    let ids = request.ids.clone();
    let names = app
        .db
        .call(move |db| {
            let at = now();
            let tx = db.transaction()?;
            let mut names = vec![];
            for id in &request.ids {
                let customer = customers::get(&tx, *id, at)?;
                match &request.action {
                    BulkAction::Enable => {
                        tx.execute("UPDATE users SET enabled = 1 WHERE id = ?1", [id])?;
                    }
                    BulkAction::Disable => {
                        tx.execute("UPDATE users SET enabled = 0 WHERE id = ?1", [id])?;
                    }
                    BulkAction::Delete => {
                        tx.execute("DELETE FROM users WHERE id = ?1", [id])?;
                    }
                    BulkAction::ResetUsage => customers::reset_usage(&tx, *id, at, offset)?,
                    BulkAction::Renew(renewal) => {
                        customers::renew(&tx, *id, renewal, at, offset)?;
                    }
                    BulkAction::AddQuota { bytes } => {
                        // Someone without a limit must not get one by receiving extra traffic.
                        tx.execute(
                            "UPDATE users SET quota_bytes = MAX(quota_bytes + ?2, 1) WHERE id = ?1 AND quota_bytes > 0",
                            params![id, bytes],
                        )?;
                    }
                    BulkAction::SetGroup { group } => {
                        tx.execute("UPDATE users SET group_name = ?2 WHERE id = ?1", params![id, group.trim()])?;
                    }
                }
                names.push(customer.name);
            }
            tx.commit()?;
            Ok(names)
        })
        .await?;
    if kind == "customer.delete" {
        let mut devices = lock(&app.live.devices);
        ids.iter().for_each(|id| devices.forget(*id));
    }
    app.changed();
    let mut detail = names.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > 10 {
        detail += &format!(" … ({})", names.len());
    }
    app.audit(&who, kind, detail);
    DONE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::db::in_memory;
    use chrono::FixedOffset;

    #[test]
    fn filters_and_sorting_work_together() {
        let db = in_memory();
        let utc = FixedOffset::east_opt(0).unwrap();
        let add = |name: &str, group: &str, expires_at, enabled| {
            let input = CustomerInput {
                name: name.into(),
                group_name: group.into(),
                expires_at,
                enabled: Some(enabled),
                ..Default::default()
            };
            customers::create(&db, &input, 0, utc).unwrap()
        };
        let anna = add("Anna", "vip", Some(500), true);
        add("Bernd", "", Some(5000), true);
        let clara = add("clara 小明", "vip", None, true);
        add("Dora", "vip", None, false);
        let names = |filter: Filter, online: &[i64]| -> Vec<String> {
            select(&db, &filter, online, 1000).unwrap().1.into_iter().map(|c| c.name).collect()
        };
        let base = || Filter { sort: "name".into(), desc: false, ..Default::default() };
        assert_eq!(names(base(), &[]), ["Anna", "Bernd", "clara 小明", "Dora"]);
        assert_eq!(names(Filter { search: "小明".into(), ..base() }, &[]), ["clara 小明"]);
        assert_eq!(names(Filter { status: "expired".into(), ..base() }, &[]), ["Anna"]);
        assert_eq!(
            names(Filter { status: "online".into(), ..base() }, &[clara, anna]),
            ["Anna", "clara 小明"]
        );
        let vip = Filter { group: Some("vip".into()), status: "active".into(), ..base() };
        assert_eq!(names(vip, &[]), ["clara 小明"]);
        let by_end =
            Filter { sort: "expires_at".into(), desc: false, size: 2, ..Default::default() };
        assert_eq!(names(by_end, &[]), ["Anna", "Bernd"]);
        let page = Filter { page: 2, size: 3, ..base() };
        let (total, items) = select(&db, &page, &[], 1000).unwrap();
        assert_eq!((total, items.len()), (4, 1));
    }
}
