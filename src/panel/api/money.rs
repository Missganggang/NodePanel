//! Plans and payments.

use super::{DONE, Json, Path, Query, Shared, Who, csv};
use crate::{
    panel::{
        App,
        customers::{self, CountMode, ResetPeriod, plan_from_row},
        db::is_duplicate,
        error::{ApiError, ApiResult, bad, not_found},
        settings::Settings,
    },
    util::now,
};
use anyhow::Result;
use axum::{
    Router,
    http::StatusCode,
    response::Response,
    routing::{delete, get, put},
};
use chrono::{DateTime, Datelike, Months, TimeZone};
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/plans", get(plans).post(create_plan))
        .route("/plans/{id}", put(update_plan).delete(remove_plan))
        .route("/payments", get(payments).post(add_payment))
        .route("/payments/{id}", delete(remove_payment))
        .route("/payments.csv", get(export))
}

async fn plans(axum::extract::State(app): Shared) -> ApiResult<Json<Value>> {
    let list = app
        .db
        .call(|db| {
            let mut inbounds =
                db.prepare_cached("SELECT inbound_id FROM plan_inbounds WHERE plan_id = ?1")?;
            let mut count = db.prepare_cached("SELECT COUNT(*) FROM users WHERE plan_id = ?1")?;
            let mut q = db.prepare_cached("SELECT * FROM plans ORDER BY price_cents, id")?;
            let plans: Vec<_> = q.query_map([], plan_from_row)?.collect::<rusqlite::Result<_>>()?;
            plans
                .iter()
                .map(|plan| {
                    let ids: Vec<i64> = inbounds
                        .query_map([plan.id], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    let mut value = serde_json::to_value(plan)?;
                    value["inbound_ids"] = ids.into();
                    value["customers"] = count.query_row([plan.id], |r| r.get::<_, i64>(0))?.into();
                    Ok(value)
                })
                .collect::<Result<Vec<Value>>>()
        })
        .await?;
    Ok(Json(list.into()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanInput {
    name: String,
    #[serde(default)]
    price_cents: i64,
    #[serde(default)]
    quota_bytes: i64,
    #[serde(default)]
    duration_days: i64,
    #[serde(default)]
    reset_period: ResetPeriod,
    /// Which traffic counts; none means as in the settings.
    count_mode: Option<CountMode>,
    #[serde(default)]
    ip_limit: i64,
    all_inbounds: bool,
    #[serde(default)]
    inbound_ids: Vec<i64>,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    note: String,
}

fn yes() -> bool {
    true
}

fn save_plan(db: &mut Connection, id: Option<i64>, input: &PlanInput) -> ApiResult<i64> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(bad("name_invalid", "Enter a name of up to 64 characters"));
    }
    let limits = [input.price_cents, input.quota_bytes, input.duration_days, input.ip_limit];
    if limits.iter().any(|v| *v < 0) || input.duration_days > 36500 {
        return Err(bad("value_invalid", "Price and limits cannot be negative"));
    }
    let duplicate = |e: rusqlite::Error| -> ApiError {
        if is_duplicate(&e) {
            bad("name_taken", "A plan with this name already exists")
        } else {
            e.into()
        }
    };
    let tx = db.transaction()?;
    let id = match id {
        Some(id) => id,
        None => {
            tx.execute(
                "INSERT INTO plans (name, created_at) VALUES (?1, ?2)",
                params![name, now()],
            )
            .map_err(duplicate)?;
            tx.last_insert_rowid()
        }
    };
    let changed = tx
        .execute(
            "UPDATE plans SET name = ?2, price_cents = ?3, quota_bytes = ?4, duration_days = ?5,
                reset_period = ?6, ip_limit = ?7, all_inbounds = ?8, enabled = ?9, note = ?10,
                count_mode = ?11
             WHERE id = ?1",
            params![
                id,
                name,
                input.price_cents,
                input.quota_bytes,
                input.duration_days,
                input.reset_period.as_str(),
                input.ip_limit,
                input.all_inbounds,
                input.enabled,
                input.note.trim(),
                input.count_mode,
            ],
        )
        .map_err(duplicate)?;
    if changed == 0 {
        return Err(not_found("plan"));
    }
    tx.execute("DELETE FROM plan_inbounds WHERE plan_id = ?1", [id])?;
    if !input.all_inbounds {
        for inbound in &input.inbound_ids {
            tx.execute(
                "INSERT OR IGNORE INTO plan_inbounds SELECT ?1, id FROM inbounds WHERE id = ?2",
                params![id, inbound],
            )?;
        }
    }
    tx.commit()?;
    Ok(id)
}

async fn create_plan(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(input): Json<PlanInput>,
) -> ApiResult<Json<Value>> {
    let name = input.name.trim().to_string();
    let id = app.db.call(move |db| Ok(save_plan(db, None, &input)?)).await?;
    app.audit(&who, "plan.create", name);
    Ok(Json(json!({ "id": id })))
}

/// Which servers a plan includes changes for everyone on it at once. Quota, duration and limits
/// apply from the next renewal: what someone has paid for does not change under them.
async fn update_plan(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
    Json(input): Json<PlanInput>,
) -> ApiResult<StatusCode> {
    let name = input.name.trim().to_string();
    app.db.call(move |db| Ok(save_plan(db, Some(id), &input)?)).await?;
    app.changed();
    app.audit(&who, "plan.update", name);
    DONE
}

/// Deletes a plan. Its customers keep the servers they have.
fn delete_plan(db: &mut Connection, id: i64) -> ApiResult<String> {
    let tx = db.transaction()?;
    let plan = customers::plan(&tx, id)?;
    if plan.all_inbounds {
        tx.execute("UPDATE users SET access = 'all' WHERE plan_id = ?1 AND access = 'plan'", [id])?;
    } else {
        tx.execute(
            "INSERT OR IGNORE INTO user_inbounds SELECT u.id, p.inbound_id FROM users u, plan_inbounds p
             WHERE u.plan_id = ?1 AND u.access = 'plan' AND p.plan_id = ?1",
            [id],
        )?;
        tx.execute(
            "UPDATE users SET access = 'custom' WHERE plan_id = ?1 AND access = 'plan'",
            [id],
        )?;
    }
    tx.execute("DELETE FROM plans WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(plan.name)
}

async fn remove_plan(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let name = app.db.call(move |db| Ok(delete_plan(db, id)?)).await?;
    app.changed();
    app.audit(&who, "plan.delete", name);
    DONE
}

#[derive(Serialize)]
struct Payment {
    id: i64,
    user_id: Option<i64>,
    user_name: String,
    plan_name: String,
    amount_cents: i64,
    note: String,
    created_at: i64,
}

#[derive(Deserialize)]
#[serde(default)]
struct Period {
    from: i64,
    to: i64,
    search: String,
    page: i64,
    size: i64,
}

impl Default for Period {
    fn default() -> Self {
        Self { from: 0, to: i64::MAX, search: String::new(), page: 1, size: 50 }
    }
}

fn find_payments(db: &Connection, period: &Period) -> Result<(i64, i64, Vec<Payment>)> {
    let search = period.search.trim().to_lowercase();
    let size = period.size.clamp(1, 1_000_000);
    let condition = "created_at >= :from AND created_at < :to
        AND (instr(lower(user_name), :search) OR instr(lower(note), :search) OR instr(lower(plan_name), :search))";
    let (count, sum) = db.query_row(
        &format!("SELECT COUNT(*), COALESCE(SUM(amount_cents), 0) FROM payments WHERE {condition}"),
        named_params! { ":from": period.from, ":to": period.to, ":search": search },
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let items = db
        .prepare_cached(&format!(
            "SELECT id, user_id, user_name, plan_name, amount_cents, note, created_at FROM payments
             WHERE {condition} ORDER BY created_at DESC, id DESC LIMIT :size OFFSET :offset"
        ))?
        .query_map(
            named_params! {
                ":from": period.from, ":to": period.to, ":search": search,
                ":size": size, ":offset": (period.page.max(1) - 1) * size,
            },
            |r| {
                Ok(Payment {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    user_name: r.get(2)?,
                    plan_name: r.get(3)?,
                    amount_cents: r.get(4)?,
                    note: r.get(5)?,
                    created_at: r.get(6)?,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok((count, sum, items))
}

/// Income of the last twelve calendar months, in the panel's time zone.
fn by_month(db: &Connection, settings: &Settings, now: i64) -> Result<Vec<Value>> {
    let offset = settings.offset();
    let today = DateTime::from_timestamp(now, 0).unwrap_or_default().with_timezone(&offset);
    let Some(this_month) =
        offset.with_ymd_and_hms(today.year(), today.month(), 1, 0, 0, 0).single()
    else {
        return Ok(vec![]);
    };
    let mut q = db.prepare_cached(
        "SELECT COALESCE(SUM(amount_cents), 0), COUNT(*) FROM payments WHERE created_at >= ?1 AND created_at < ?2",
    )?;
    (0..12)
        .rev()
        .filter_map(|back| {
            let from = this_month.checked_sub_months(Months::new(back))?;
            Some((from, from.checked_add_months(Months::new(1))?))
        })
        .map(|(from, to)| {
            let (sum, count): (i64, i64) =
                q.query_row([from.timestamp(), to.timestamp()], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(json!({ "month": from.format("%Y-%m").to_string(), "amount_cents": sum, "count": count }))
        })
        .collect()
}

async fn payments(
    axum::extract::State(app): Shared,
    Query(period): Query<Period>,
) -> ApiResult<Json<Value>> {
    let settings = app.settings();
    let result = app
        .db
        .call(move |db| {
            let (total, sum, items) = find_payments(db, &period)?;
            let months = by_month(db, &settings, now())?;
            Ok(json!({ "total": total, "sum_cents": sum, "items": items, "months": months }))
        })
        .await?;
    Ok(Json(result))
}

async fn export(
    axum::extract::State(app): Shared,
    Query(period): Query<Period>,
) -> ApiResult<Response> {
    let period = Period { page: 1, size: 1_000_000, ..period };
    let (_, _, items) = app.db.call(move |db| find_payments(db, &period)).await?;
    let settings = app.settings();
    let head = ["Date", "Customer", "Plan", "Amount", "Currency", "Note"];
    let rows = items.iter().map(|p| {
        let date = DateTime::from_timestamp(p.created_at, 0).unwrap_or_default();
        vec![
            date.with_timezone(&settings.offset()).format("%Y-%m-%d %H:%M").to_string(),
            p.user_name.clone(),
            p.plan_name.clone(),
            format!("{:.2}", p.amount_cents as f64 / 100.0),
            settings.currency.clone(),
            p.note.clone(),
        ]
    });
    Ok(csv("payments.csv", std::iter::once(head.map(String::from).to_vec()).chain(rows)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewPayment {
    user_id: i64,
    amount_cents: i64,
    #[serde(default)]
    note: String,
}

async fn add_payment(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(new): Json<NewPayment>,
) -> ApiResult<StatusCode> {
    let detail = app
        .db
        .call(move |db| {
            let customer = customers::get(db, new.user_id, now())?;
            let plan = customer.plan_name.unwrap_or_default();
            customers::record_payment(db, new.user_id, &plan, new.amount_cents, &new.note, now())?;
            Ok(format!("{}: {:.2}", customer.name, new.amount_cents as f64 / 100.0))
        })
        .await?;
    app.audit(&who, "payment.create", detail);
    DONE
}

async fn remove_payment(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let removed: Option<(String, i64)> = app
        .db
        .call(move |db| {
            Ok(db
                .query_row(
                    "DELETE FROM payments WHERE id = ?1 RETURNING user_name, amount_cents",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
        })
        .await?;
    let (name, amount) = removed.ok_or_else(|| not_found("payment"))?;
    app.audit(&who, "payment.delete", format!("{name}: {:.2}", amount as f64 / 100.0));
    DONE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::{
        customers::{CustomerInput, Renewal},
        db::in_memory,
    };
    use chrono::FixedOffset;

    #[test]
    fn customers_keep_their_servers_when_their_plan_is_deleted() {
        let mut db = in_memory();
        db.execute_batch(
            "INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0);
             INSERT INTO inbounds (id, node_id, port, dest, server_names, private_key, public_key, short_ids, created_at)
             VALUES (1, 1, 443, '', '[]', '', '', '[]', 0), (2, 1, 444, '', '[]', '', '', '[]', 0);",
        )
        .unwrap();
        let input = PlanInput {
            name: "Basic".into(),
            price_cents: 500,
            quota_bytes: 0,
            duration_days: 30,
            reset_period: ResetPeriod::Monthly,
            count_mode: Some(CountMode::Down),
            ip_limit: 0,
            all_inbounds: false,
            inbound_ids: vec![2, 99],
            enabled: true,
            note: String::new(),
        };
        let plan = save_plan(&mut db, None, &input).unwrap();
        assert_eq!(save_plan(&mut db, None, &input).unwrap_err().code, "name_taken");
        let utc = FixedOffset::east_opt(0).unwrap();
        let customer = CustomerInput { name: "Anna".into(), ..Default::default() };
        let id = customers::create(&db, &customer, 0, utc).unwrap();
        let renewal = Renewal {
            plan_id: Some(plan),
            days: 0,
            amount_cents: Some(500),
            note: String::new(),
            reset_usage: true,
        };
        customers::renew(&db, id, &renewal, now(), utc).unwrap();

        delete_plan(&mut db, plan).unwrap();
        let anna = customers::get(&db, id, now()).unwrap();
        assert_eq!((anna.access.as_str(), anna.plan_id), ("custom", None));
        assert_eq!(customers::inbound_ids(&db, id).unwrap(), [2]);

        let (count, sum, items) = find_payments(&db, &Period::default()).unwrap();
        assert_eq!((count, sum, items[0].plan_name.as_str()), (1, 500, "Basic"));
        let months = by_month(&db, &Settings::default(), now()).unwrap();
        assert_eq!((months.len(), &months[11]["amount_cents"]), (12, &json!(500)));
    }
}
