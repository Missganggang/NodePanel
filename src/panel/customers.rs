//! Customers: what they may use, for how long, and what happens on renewal.

use super::{
    db::{is_duplicate, stored_as_text},
    error::{ApiResult, bad, not_found},
    exits::{self, Line},
};
use crate::util::random_code;
use anyhow::Result;
use chrono::{DateTime, FixedOffset, Months, TimeZone};
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const DAY: i64 = 86400;

/// May connect right now. Expects the users table as `u` and a `:now` parameter.
pub const MAY_CONNECT: &str = "(u.enabled = 1
    AND (u.expires_at IS NULL OR u.expires_at > :now)
    AND (u.quota_bytes = 0 OR u.used_bytes < u.quota_bytes))";

pub const STATUS: &str = "(CASE
    WHEN u.enabled = 0 THEN 'disabled'
    WHEN u.expires_at IS NOT NULL AND u.expires_at <= :now THEN 'expired'
    WHEN u.quota_bytes > 0 AND u.used_bytes >= u.quota_bytes THEN 'depleted'
    WHEN u.expires_at IS NULL AND u.start_days IS NOT NULL THEN 'waiting'
    ELSE 'active' END)";

/// May use the inbound `i`. A plan is looked up each time, so adding a server to a plan reaches
/// everyone on it.
pub const HAS_ACCESS: &str = "(u.access = 'all'
    OR (u.access = 'custom' AND EXISTS (
        SELECT 1 FROM user_inbounds x WHERE x.user_id = u.id AND x.inbound_id = i.id))
    OR (u.access = 'plan' AND EXISTS (
        SELECT 1 FROM plans p WHERE p.id = u.plan_id AND (p.all_inbounds = 1 OR EXISTS (
            SELECT 1 FROM plan_inbounds y WHERE y.plan_id = p.id AND y.inbound_id = i.id)))))";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetPeriod {
    #[default]
    Never,
    Daily,
    Weekly,
    Monthly,
}

impl ResetPeriod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text {
            "daily" => Self::Daily,
            "weekly" => Self::Weekly,
            "monthly" => Self::Monthly,
            _ => Self::Never,
        }
    }

    /// The first reset after `now`, counted from the day the customer's period began. Monthly
    /// resets fall on the same day of each month, or on its last day where the month is shorter.
    pub fn next(self, anchor: i64, now: i64, offset: FixedOffset) -> Option<i64> {
        let step = match self {
            Self::Never => return None,
            Self::Daily => DAY,
            Self::Weekly => 7 * DAY,
            Self::Monthly => {
                let start: DateTime<FixedOffset> = offset.timestamp_opt(anchor, 0).single()?;
                let mut months = ((now - anchor).max(0) / (31 * DAY)) as u32;
                loop {
                    months += 1;
                    // Always from the start date, so a period begun on the 31st returns to the
                    // 31st after a short month.
                    let next = start.checked_add_months(Months::new(months))?.timestamp();
                    if next > now {
                        return Some(next);
                    }
                }
            }
        };
        Some(anchor + ((now - anchor).max(0) / step + 1) * step)
    }
}

/// Which traffic uses up a quota.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CountMode {
    #[default]
    Both,
    /// What the customer receives.
    Down,
    /// What the customer sends.
    Up,
}

stored_as_text!(CountMode { Both = "both", Down = "down", Up = "up" });

impl CountMode {
    pub fn of(self, up: i64, down: i64) -> i64 {
        match self {
            Self::Both => up + down,
            Self::Down => down,
            Self::Up => up,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Customer {
    pub id: i64,
    pub name: String,
    pub uuid: String,
    pub sub_token: String,
    pub status: String,
    pub enabled: bool,
    pub quota_bytes: i64,
    pub used_bytes: i64,
    /// None means as in the settings.
    pub count_mode: Option<CountMode>,
    pub total_up: i64,
    pub total_down: i64,
    pub expires_at: Option<i64>,
    pub start_days: Option<i64>,
    pub reset_period: ResetPeriod,
    pub next_reset_at: Option<i64>,
    pub ip_limit: i64,
    pub plan_id: Option<i64>,
    pub plan_name: Option<String>,
    pub access: String,
    pub group_name: String,
    pub contact: String,
    pub note: String,
    pub telegram_id: Option<i64>,
    pub online_at: Option<i64>,
    pub created_at: i64,
}

pub const CUSTOMER_COLUMNS: &str = "u.id, u.name, u.uuid, u.sub_token, u.enabled, u.quota_bytes,
    u.used_bytes, u.count_mode, u.total_up, u.total_down, u.expires_at, u.start_days, u.reset_period,
    u.next_reset_at, u.ip_limit, u.plan_id, (SELECT name FROM plans WHERE id = u.plan_id) AS plan_name,
    u.access, u.group_name, u.contact, u.note, u.telegram_id, u.online_at, u.created_at";

impl Customer {
    /// Expects [`CUSTOMER_COLUMNS`] and [`STATUS`] as `status`.
    pub fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            name: r.get("name")?,
            uuid: r.get("uuid")?,
            sub_token: r.get("sub_token")?,
            status: r.get("status")?,
            enabled: r.get("enabled")?,
            quota_bytes: r.get("quota_bytes")?,
            used_bytes: r.get("used_bytes")?,
            count_mode: r.get("count_mode")?,
            total_up: r.get("total_up")?,
            total_down: r.get("total_down")?,
            expires_at: r.get("expires_at")?,
            start_days: r.get("start_days")?,
            reset_period: ResetPeriod::parse(&r.get::<_, String>("reset_period")?),
            next_reset_at: r.get("next_reset_at")?,
            ip_limit: r.get("ip_limit")?,
            plan_id: r.get("plan_id")?,
            plan_name: r.get("plan_name")?,
            access: r.get("access")?,
            group_name: r.get("group_name")?,
            contact: r.get("contact")?,
            note: r.get("note")?,
            telegram_id: r.get("telegram_id")?,
            online_at: r.get("online_at")?,
            created_at: r.get("created_at")?,
        })
    }
}

/// Finds one customer by a condition such as `u.id = :key`.
pub fn find(
    db: &Connection,
    condition: &str,
    key: impl rusqlite::ToSql,
    now: i64,
) -> Result<Option<Customer>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT {CUSTOMER_COLUMNS}, {STATUS} AS status FROM users u WHERE {condition}"
            ),
            named_params! { ":key": key, ":now": now },
            Customer::from_row,
        )
        .optional()?)
}

pub fn get(db: &Connection, id: i64, now: i64) -> ApiResult<Customer> {
    find(db, "u.id = :key", id, now)?.ok_or_else(|| not_found("customer"))
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub id: i64,
    pub name: String,
    pub price_cents: i64,
    pub quota_bytes: i64,
    pub duration_days: i64,
    pub reset_period: ResetPeriod,
    pub count_mode: Option<CountMode>,
    pub ip_limit: i64,
    pub all_inbounds: bool,
    pub enabled: bool,
    pub note: String,
}

pub fn plan(db: &Connection, id: i64) -> ApiResult<Plan> {
    db.query_row("SELECT * FROM plans WHERE id = ?1", [id], plan_from_row)
        .optional()?
        .ok_or_else(|| not_found("plan"))
}

pub fn plan_from_row(r: &Row) -> rusqlite::Result<Plan> {
    Ok(Plan {
        id: r.get("id")?,
        name: r.get("name")?,
        price_cents: r.get("price_cents")?,
        quota_bytes: r.get("quota_bytes")?,
        duration_days: r.get("duration_days")?,
        reset_period: ResetPeriod::parse(&r.get::<_, String>("reset_period")?),
        count_mode: r.get("count_mode")?,
        ip_limit: r.get("ip_limit")?,
        all_inbounds: r.get("all_inbounds")?,
        enabled: r.get("enabled")?,
        note: r.get("note")?,
    })
}

/// Everything about a customer an admin can set. Used for both creating and editing.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CustomerInput {
    pub name: String,
    pub uuid: Option<String>,
    pub sub_token: Option<String>,
    pub enabled: Option<bool>,
    pub quota_bytes: i64,
    pub expires_at: Option<i64>,
    /// Start counting at first use instead of now.
    pub start_days: Option<i64>,
    pub reset_period: ResetPeriod,
    pub count_mode: Option<CountMode>,
    pub ip_limit: i64,
    pub plan_id: Option<i64>,
    pub access: Option<String>,
    pub inbound_ids: Vec<i64>,
    /// Where the customer's links leave; without it, that stays as it is.
    pub lines: Option<Vec<Line>>,
    pub group_name: String,
    pub contact: String,
    pub note: String,
    pub telegram_id: Option<i64>,
}

fn check(input: &CustomerInput) -> ApiResult<()> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(bad("name_invalid", "Enter a name of up to 64 characters"));
    }
    if name.chars().any(char::is_control) {
        return Err(bad("name_invalid", "The name contains unusable characters"));
    }
    if input.quota_bytes < 0 || input.ip_limit < 0 || input.start_days.is_some_and(|d| d < 1) {
        return Err(bad("value_invalid", "Limits cannot be negative"));
    }
    if let Some(uuid) = &input.uuid
        && uuid::Uuid::parse_str(uuid).is_err()
    {
        return Err(bad("uuid_invalid", "This is not a valid UUID"));
    }
    if let Some(token) = &input.sub_token
        && !valid_sub_token(token)
    {
        return Err(bad(
            "sub_token_invalid",
            "The subscription id must be 8 to 64 letters or digits",
        ));
    }
    if let Some(access) = &input.access {
        match access.as_str() {
            "all" | "custom" => {}
            "plan" if input.plan_id.is_some() => {}
            _ => return Err(bad("access_invalid", "Choose which servers this customer may use")),
        }
    }
    Ok(())
}

/// Tokens end up in addresses. Eight characters is what older panels generate at the least.
pub fn valid_sub_token(token: &str) -> bool {
    (8..=64).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn new_sub_token() -> String {
    random_code(24)
}

fn duplicate(error: rusqlite::Error) -> super::error::ApiError {
    if is_duplicate(&error) {
        let text = error.to_string();
        if text.contains("users.uuid") {
            return bad("uuid_taken", "Another customer already uses this UUID");
        }
        if text.contains("users.sub_token") {
            return bad("sub_token_taken", "Another customer already uses this subscription id");
        }
        return bad("name_taken", "A customer with this name already exists");
    }
    error.into()
}

/// An id chosen by the admin. Servers do not look at its third group to recognise a customer, so
/// two that differ only there would be one and the same.
fn chosen_uuid(db: &Connection, text: &str, own: Option<i64>) -> ApiResult<String> {
    let id = Uuid::parse_str(text).map_err(anyhow::Error::from)?.to_string();
    let taken: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM users WHERE id IS NOT ?1
            AND substr(uuid, 1, 14) = substr(?2, 1, 14) AND substr(uuid, 19) = substr(?2, 19))",
        params![own, id],
        |r| r.get(0),
    )?;
    if taken {
        return Err(bad("uuid_taken", "Another customer already uses this UUID"));
    }
    Ok(id)
}

pub fn create(
    db: &Connection,
    input: &CustomerInput,
    now: i64,
    offset: FixedOffset,
) -> ApiResult<i64> {
    check(input)?;
    let uuid = match &input.uuid {
        Some(text) => chosen_uuid(db, text, None)?,
        None => exits::new_uuid().to_string(),
    };
    let access = input.access.as_deref().unwrap_or("all");
    db.execute(
        "INSERT INTO users (name, uuid, sub_token, enabled, quota_bytes, expires_at, start_days,
            reset_period, reset_anchor, next_reset_at, ip_limit, plan_id, access, group_name,
            contact, note, telegram_id, count_mode, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?9)",
        params![
            input.name.trim(),
            uuid,
            input.sub_token.clone().unwrap_or_else(new_sub_token),
            input.enabled.unwrap_or(true),
            input.quota_bytes,
            // Counting from first use and a fixed end date exclude each other.
            input.expires_at.filter(|_| input.start_days.is_none()),
            input.start_days,
            input.reset_period.as_str(),
            now,
            input.reset_period.next(now, now, offset),
            input.ip_limit,
            input.plan_id,
            access,
            input.group_name.trim(),
            input.contact.trim(),
            input.note.trim(),
            input.telegram_id,
            input.count_mode,
        ],
    )
    .map_err(duplicate)?;
    let id = db.last_insert_rowid();
    set_access(db, id, access, &input.inbound_ids)?;
    if let Some(lines) = &input.lines {
        exits::set_lines(db, id, lines)?;
    }
    Ok(id)
}

pub fn update(
    db: &Connection,
    id: i64,
    input: &CustomerInput,
    now: i64,
    offset: FixedOffset,
) -> ApiResult<()> {
    check(input)?;
    let before = get(db, id, now)?;
    let access = input.access.as_deref().unwrap_or(&before.access);
    let uuid = match &input.uuid {
        Some(text) => chosen_uuid(db, text, Some(id))?,
        None => before.uuid,
    };
    // Keep the running period unless its length changes.
    let anchor: i64 = if input.reset_period == before.reset_period {
        db.query_row(
            "SELECT COALESCE(reset_anchor, created_at) FROM users WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?
    } else {
        now
    };
    db.execute(
        "UPDATE users SET name = ?2, uuid = ?3, sub_token = ?4, enabled = ?5, quota_bytes = ?6,
            expires_at = ?7, start_days = ?8, reset_period = ?9, reset_anchor = ?10,
            next_reset_at = ?11, ip_limit = ?12, plan_id = ?13, access = ?14, group_name = ?15,
            contact = ?16, note = ?17, telegram_id = ?18, count_mode = ?19
         WHERE id = ?1",
        params![
            id,
            input.name.trim(),
            uuid,
            input.sub_token.clone().unwrap_or(before.sub_token),
            input.enabled.unwrap_or(before.enabled),
            input.quota_bytes,
            input.expires_at.filter(|_| input.start_days.is_none()),
            input.start_days,
            input.reset_period.as_str(),
            anchor,
            input.reset_period.next(anchor, now, offset),
            input.ip_limit,
            input.plan_id,
            access,
            input.group_name.trim(),
            input.contact.trim(),
            input.note.trim(),
            input.telegram_id,
            input.count_mode,
        ],
    )
    .map_err(duplicate)?;
    set_access(db, id, access, &input.inbound_ids)?;
    // Also without a change: the links have to go together with a new UUID.
    let lines = match &input.lines {
        Some(lines) => lines.clone(),
        None => exits::lines(db, id)?,
    };
    exits::set_lines(db, id, &lines)
}

fn set_access(db: &Connection, id: i64, access: &str, inbound_ids: &[i64]) -> ApiResult<()> {
    db.execute("DELETE FROM user_inbounds WHERE user_id = ?1", [id])?;
    if access == "custom" {
        let mut insert = db.prepare_cached(
            "INSERT OR IGNORE INTO user_inbounds SELECT ?1, id FROM inbounds WHERE id = ?2",
        )?;
        for inbound in inbound_ids {
            insert.execute(params![id, inbound])?;
        }
    }
    Ok(())
}

/// Adds inbounds for a customer whose inbounds were chosen one by one. Tells whether they may use
/// all of them now, which otherwise their plan decides.
pub fn allow(db: &Connection, id: i64, inbound_ids: &[i64]) -> Result<bool> {
    let mut insert = db.prepare_cached(
        "INSERT OR IGNORE INTO user_inbounds SELECT id, ?2 FROM users WHERE id = ?1 AND access = 'custom'",
    )?;
    let mut check = db.prepare_cached(&format!(
        "SELECT 1 FROM users u, inbounds i WHERE u.id = ?1 AND i.id = ?2 AND {HAS_ACCESS}"
    ))?;
    let mut all = true;
    for inbound in inbound_ids {
        insert.execute(params![id, inbound])?;
        all &= check.exists(params![id, inbound])?;
    }
    Ok(all)
}

pub fn inbound_ids(db: &Connection, id: i64) -> Result<Vec<i64>> {
    let mut q = db.prepare_cached("SELECT inbound_id FROM user_inbounds WHERE user_id = ?1")?;
    Ok(q.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

/// Fills in what a plan decides, for a new customer or on the day one switches plans.
pub fn apply_plan(input: &mut CustomerInput, plan: &Plan, now: i64) {
    input.plan_id = Some(plan.id);
    input.access = Some("plan".into());
    input.quota_bytes = plan.quota_bytes;
    input.reset_period = plan.reset_period;
    input.count_mode = plan.count_mode;
    input.ip_limit = plan.ip_limit;
    if input.start_days.is_some() {
        input.start_days = (plan.duration_days > 0).then_some(plan.duration_days);
        input.expires_at = None;
    } else {
        input.expires_at = (plan.duration_days > 0).then_some(now + plan.duration_days * DAY);
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Renewal {
    /// Renew on this plan; without one, `days` extends the current terms.
    pub plan_id: Option<i64>,
    #[serde(default)]
    pub days: i64,
    pub amount_cents: Option<i64>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub reset_usage: bool,
}

/// Extends a customer. Time that is still left is kept: renewing early never costs days.
pub fn renew(
    db: &Connection,
    id: i64,
    renewal: &Renewal,
    now: i64,
    offset: FixedOffset,
) -> ApiResult<Customer> {
    let customer = get(db, id, now)?;
    let plan = renewal.plan_id.map(|p| plan(db, p)).transpose()?;
    if !(0..=36500).contains(&renewal.days) {
        return Err(bad("value_invalid", "Enter a number of days between 0 and 36500"));
    }
    let days = plan.as_ref().map_or(renewal.days, |p| p.duration_days);
    let unlimited = plan.as_ref().is_some_and(|p| p.duration_days == 0);
    let (expires_at, start_days) = match (customer.expires_at, customer.start_days) {
        _ if unlimited => (None, None),
        // Not started yet: the extra time is added to what they will get.
        (None, Some(waiting)) => (None, Some(waiting + days)),
        // An account without an end date stays that way when only adding days...
        (None, None) if plan.is_none() => (None, None),
        // ...and gets one when it moves to a plan that has a duration.
        (until, _) => (Some(until.unwrap_or(now).max(now) + days * DAY), None),
    };
    db.execute(
        "UPDATE users SET expires_at = ?2, start_days = ?3, enabled = 1, reminded_for = NULL WHERE id = ?1",
        params![id, expires_at, start_days],
    )?;
    if let Some(plan) = &plan {
        db.execute(
            "UPDATE users SET plan_id = ?2, access = 'plan', quota_bytes = ?3, ip_limit = ?4,
                count_mode = ?5
             WHERE id = ?1",
            params![id, plan.id, plan.quota_bytes, plan.ip_limit, plan.count_mode],
        )?;
        db.execute("DELETE FROM user_inbounds WHERE user_id = ?1", [id])?;
        if plan.reset_period != customer.reset_period {
            set_reset(db, id, plan.reset_period, now, offset)?;
        }
    }
    if renewal.reset_usage {
        reset_usage(db, id, now, offset)?;
    }
    if let Some(amount) = renewal.amount_cents {
        let plan_name = plan.as_ref().map(|p| p.name.clone()).or(customer.plan_name);
        record_payment(db, id, &plan_name.unwrap_or_default(), amount, &renewal.note, now)?;
    }
    get(db, id, now)
}

pub fn record_payment(
    db: &Connection,
    user_id: i64,
    plan_name: &str,
    amount_cents: i64,
    note: &str,
    now: i64,
) -> Result<()> {
    // The name is stored too: the books stay complete after a customer is deleted.
    db.execute(
        "INSERT INTO payments (user_id, user_name, plan_name, amount_cents, note, expires_at, created_at)
         SELECT id, name, ?2, ?3, ?4, expires_at, ?5 FROM users WHERE id = ?1",
        params![user_id, plan_name, amount_cents, note.trim(), now],
    )?;
    Ok(())
}

fn set_reset(
    db: &Connection,
    id: i64,
    period: ResetPeriod,
    anchor: i64,
    offset: FixedOffset,
) -> Result<()> {
    db.execute(
        "UPDATE users SET reset_period = ?2, reset_anchor = ?3, next_reset_at = ?4 WHERE id = ?1",
        params![id, period.as_str(), anchor, period.next(anchor, anchor, offset)],
    )?;
    Ok(())
}

/// Zeroes the usage and starts a fresh reset period.
pub fn reset_usage(db: &Connection, id: i64, now: i64, offset: FixedOffset) -> Result<()> {
    let period: String =
        db.query_row("SELECT reset_period FROM users WHERE id = ?1", [id], |r| r.get(0))?;
    db.execute("UPDATE users SET used_bytes = 0 WHERE id = ?1", [id])?;
    set_reset(db, id, ResetPeriod::parse(&period), now, offset)
}

/// Resets everyone whose period has ended. Returns how many that were.
pub fn run_due_resets(db: &mut Connection, now: i64, offset: FixedOffset) -> Result<usize> {
    let due: Vec<(i64, String, i64)> = db
        .prepare_cached(
            "SELECT id, reset_period, COALESCE(reset_anchor, created_at) FROM users
             WHERE next_reset_at IS NOT NULL AND next_reset_at <= ?1",
        )?
        .query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if due.is_empty() {
        return Ok(0);
    }
    let tx = db.transaction()?;
    for (id, period, anchor) in &due {
        tx.execute(
            "UPDATE users SET used_bytes = 0, next_reset_at = ?2 WHERE id = ?1",
            params![id, ResetPeriod::parse(period).next(*anchor, now, offset)],
        )?;
    }
    tx.commit()?;
    Ok(due.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::db::in_memory;

    const UTC: fn() -> FixedOffset = || FixedOffset::east_opt(0).unwrap();

    fn at(text: &str) -> i64 {
        DateTime::parse_from_rfc3339(text).unwrap().timestamp()
    }

    fn add_plan(db: &Connection, days: i64, quota: i64, reset: &str) -> i64 {
        db.execute(
            "INSERT INTO plans (name, price_cents, quota_bytes, duration_days, reset_period, ip_limit, created_at)
             VALUES (?1, 3000, ?2, ?3, ?4, 3, 0)",
            params![format!("p{days}-{quota}-{reset}"), quota, days, reset],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    fn renewal(plan_id: Option<i64>, days: i64) -> Renewal {
        Renewal { plan_id, days, amount_cents: Some(3000), note: String::new(), reset_usage: true }
    }

    #[test]
    fn monthly_resets_keep_their_day_through_short_months() {
        let start = at("2027-01-31T08:00:00Z");
        let mut now = start;
        let mut seen = vec![];
        for _ in 0..4 {
            now = ResetPeriod::Monthly.next(start, now, UTC()).unwrap();
            seen.push(DateTime::from_timestamp(now, 0).unwrap().format("%m-%d").to_string());
        }
        assert_eq!(seen, ["02-28", "03-31", "04-30", "05-31"]);
        // A panel that was off for a year resets once and lands on the next proper date.
        let late = at("2028-02-10T00:00:00Z");
        assert_eq!(ResetPeriod::Monthly.next(start, late, UTC()), Some(at("2028-02-29T08:00:00Z")));
        assert_eq!(ResetPeriod::Never.next(start, late, UTC()), None);
        assert_eq!(ResetPeriod::Daily.next(100, 100, UTC()), Some(100 + DAY));
    }

    #[test]
    fn renewing_early_keeps_the_remaining_days_and_late_starts_from_today() {
        let db = in_memory();
        let now = 1_000_000_000;
        let monthly = add_plan(&db, 30, 100, "monthly");
        let mut input = CustomerInput { name: "Anna".into(), ..Default::default() };
        apply_plan(&mut input, &plan(&db, monthly).unwrap(), now);
        let id = create(&db, &input, now, UTC()).unwrap();

        let early = now + 20 * DAY;
        let c = renew(&db, id, &renewal(Some(monthly), 0), early, UTC()).unwrap();
        assert_eq!(c.expires_at, Some(now + 60 * DAY));

        let late = now + 100 * DAY;
        assert_eq!(get(&db, id, late).unwrap().status, "expired");
        let c = renew(&db, id, &renewal(Some(monthly), 0), late, UTC()).unwrap();
        assert_eq!(c.expires_at, Some(late + 30 * DAY));
        assert_eq!(c.status, "active");

        let paid: i64 =
            db.query_row("SELECT SUM(amount_cents) FROM payments", [], |r| r.get(0)).unwrap();
        assert_eq!(paid, 6000);
    }

    #[test]
    fn renewal_covers_accounts_that_have_not_started_or_never_end() {
        let db = in_memory();
        let now = 1_000_000_000;
        let waiting =
            CustomerInput { name: "a".into(), start_days: Some(30), ..Default::default() };
        let id = create(&db, &waiting, now, UTC()).unwrap();
        assert_eq!(get(&db, id, now).unwrap().status, "waiting");
        assert_eq!(renew(&db, id, &renewal(None, 10), now, UTC()).unwrap().start_days, Some(40));

        let forever = CustomerInput { name: "b".into(), ..Default::default() };
        let id = create(&db, &forever, now, UTC()).unwrap();
        assert_eq!(renew(&db, id, &renewal(None, 10), now, UTC()).unwrap().expires_at, None);
        let plan = add_plan(&db, 30, 0, "never");
        let c = renew(&db, id, &renewal(Some(plan), 0), now, UTC()).unwrap();
        assert_eq!(c.expires_at, Some(now + 30 * DAY));
    }

    #[test]
    fn usage_resets_once_per_period_even_after_downtime() {
        let mut db = in_memory();
        let now = 1_000_000_000;
        let input = CustomerInput {
            name: "a".into(),
            quota_bytes: 100,
            reset_period: ResetPeriod::Weekly,
            ..Default::default()
        };
        let id = create(&db, &input, now, UTC()).unwrap();
        db.execute("UPDATE users SET used_bytes = 500", []).unwrap();
        assert_eq!(get(&db, id, now).unwrap().status, "depleted");
        assert_eq!(run_due_resets(&mut db, now + 6 * DAY, UTC()).unwrap(), 0);
        assert_eq!(run_due_resets(&mut db, now + 15 * DAY, UTC()).unwrap(), 1);
        let c = get(&db, id, now).unwrap();
        assert_eq!((c.used_bytes, c.next_reset_at), (0, Some(now + 21 * DAY)));
        assert_eq!(run_due_resets(&mut db, now + 15 * DAY, UTC()).unwrap(), 0);
    }

    #[test]
    fn names_uuids_and_subscription_ids_must_be_unique() {
        let db = in_memory();
        let input = |name: &str| CustomerInput {
            name: name.into(),
            uuid: Some("b831381d-6324-4d53-ad4f-8cda48b30811".into()),
            sub_token: Some("abcdefgh".into()),
            ..Default::default()
        };
        create(&db, &input("Anna"), 0, UTC()).unwrap();
        for (other, code) in [
            (CustomerInput { uuid: None, sub_token: None, ..input("anna") }, "name_taken"),
            (CustomerInput { sub_token: None, ..input("Ben") }, "uuid_taken"),
            (CustomerInput { uuid: None, ..input("Ben") }, "sub_token_taken"),
        ] {
            assert_eq!(create(&db, &other, 0, UTC()).unwrap_err().code, code);
        }
        // For a server this is Anna as well.
        let twin = Some("b831381d-6324-4002-ad4f-8cda48b30811".into());
        let ben = CustomerInput { uuid: twin.clone(), sub_token: None, ..input("Ben") };
        assert_eq!(create(&db, &ben, 0, UTC()).unwrap_err().code, "uuid_taken");
        update(&db, 1, &CustomerInput { uuid: twin, ..input("Anna") }, 0, UTC()).unwrap();
    }
}
