//! Moves inbounds and customers over from a 3x-ui database, the file its "Back up" button gives.
//!
//! UUIDs, keys, ports and subscription ids stay the same, so customers do not have to change
//! anything. Both layouts are understood: older versions keep clients inside each inbound's
//! JSON, newer ones in tables of their own.

use super::{
    customers::{self, CustomerInput, DAY, ResetPeriod, valid_sub_token},
    db::write_private,
    error::{ApiResult, bad},
    exits::{self, Line, Socks},
    inbounds::{self, FINGERPRINTS, InboundInput, VISION},
    settings::{Settings, valid_path},
};
use crate::util::now;
use anyhow::{Context, Result};
use chrono::{Datelike, Days, FixedOffset, NaiveDate, NaiveTime, TimeZone};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Debug, Default, Serialize)]
pub struct Preview {
    pub inbounds: Vec<Found>,
    /// Those who use at least one inbound that can be taken over.
    pub customers: usize,
    /// SOCKS5 servers that some of them leave through.
    pub exits: usize,
    /// Time of the latest change or connection. An old one gives away a stale copy.
    pub newest: Option<i64>,
    /// Port and path of the old subscription addresses.
    pub sub_port: Option<u16>,
    pub sub_path: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Found {
    pub id: i64,
    pub remark: String,
    pub port: i64,
    pub clients: usize,
    /// Why this inbound cannot be taken over.
    pub problem: Option<&'static str>,
    /// Its links make apps imitate a browser that current Xray servers refuse.
    #[serde(skip)]
    pub outdated: bool,
    /// It has an end date or a quota of its own, which does not exist here.
    #[serde(skip)]
    pub limited: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub id: String,
    pub node_id: i64,
    pub inbound_ids: Vec<i64>,
    /// Inbounds the server already has on the same ports get the keys and settings from 3x-ui.
    #[serde(default)]
    pub replace: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    pub inbounds: usize,
    pub customers: usize,
    pub exits: usize,
    /// Things the admin should know, as a code for the interface and the names concerned.
    pub notes: BTreeMap<&'static str, Vec<String>>,
}

struct Source {
    inbounds: Vec<(Found, InboundInput)>,
    clients: Vec<Client>,
    ways: Ways,
}

/// Where 3x-ui lets customers leave, from its Xray settings.
#[derive(Default)]
struct Ways {
    /// By the name of the outbound.
    outbounds: HashMap<String, Out>,
    /// For whom no rule fits.
    default: String,
    /// The first one that fits counts.
    rules: Vec<Rule>,
    /// Names of the inbounds in the rules.
    tags: HashMap<i64, String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Out {
    Server,
    Socks(Socks),
    /// Something that does not exist here, such as another proxy protocol.
    Other,
}

/// Empty lists mean anyone, and any inbound.
struct Rule {
    users: Vec<String>,
    inbounds: Vec<String>,
    outbound: String,
}

impl Ways {
    fn read(db: &Connection) -> Result<Self> {
        let mut ways = Self::default();
        // Not there unless the admin has ever changed something.
        let config: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key = 'xrayTemplateConfig'", [], |r| {
                r.get(0)
            })
            .optional()
            .unwrap_or_default();
        let config: Value =
            config.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        for outbound in config["outbounds"].as_array().into_iter().flatten() {
            let tag = text(&outbound["tag"]);
            if ways.outbounds.is_empty() {
                ways.default = tag.clone();
            }
            ways.outbounds.insert(tag, Out::read(outbound));
        }
        let rules = config["routing"]["rules"].as_array();
        ways.rules = rules.into_iter().flatten().filter_map(Rule::read).collect();
        if let Ok(mut q) = db.prepare("SELECT id, tag FROM inbounds") {
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?)))?;
            for row in rows {
                let (id, tag) = row?;
                ways.tags.insert(id, tag.unwrap_or_default());
            }
        }
        Ok(ways)
    }

    /// Where a customer leaves who came in by this inbound, and what that is called.
    fn of(&self, name: &str, inbound: i64) -> (&str, Out) {
        let tag = self.tags.get(&inbound).map_or("", String::as_str);
        let has = |list: &[String], text: &str| {
            list.is_empty() || list.iter().any(|t| t.eq_ignore_ascii_case(text))
        };
        let rule = self.rules.iter().find(|r| has(&r.users, name) && has(&r.inbounds, tag));
        let way = rule.map_or(&self.default, |r| &r.outbound);
        (way, self.outbounds.get(way).cloned().unwrap_or(Out::Server))
    }
}

impl Out {
    fn read(outbound: &Value) -> Self {
        let settings = &outbound["settings"];
        match outbound["protocol"].as_str().unwrap_or_default() {
            "freedom" | "direct" | "blackhole" | "block" => Self::Server,
            "socks" => {
                let server = settings["servers"].get(0).unwrap_or(settings);
                let login = server["users"].get(0).unwrap_or(server);
                let port = int(&server["port"]).try_into().unwrap_or(0);
                let (user, password) = (text(&login["user"]), text(&login["pass"]));
                Socks::new(text(&server["address"]), port, (&user, &password))
                    .check()
                    .map_or(Self::Other, Self::Socks)
            }
            _ => Self::Other,
        }
    }
}

impl Rule {
    /// Only rules about customers and inbounds. All others are about certain sites.
    fn read(rule: &Value) -> Option<Self> {
        const HARMLESS: [&str; 8] = [
            "type",
            "user",
            "inboundTag",
            "outboundTag",
            "network",
            "ruleTag",
            "enabled",
            "remark",
        ];
        let fields = rule.as_object()?;
        let empty = |v: &Value| match v {
            Value::Null => true,
            Value::String(s) => s.is_empty(),
            Value::Array(a) => a.is_empty(),
            _ => false,
        };
        if rule["enabled"] == false
            || fields.iter().any(|(key, v)| !HARMLESS.contains(&key.as_str()) && !empty(v))
        {
            return None;
        }
        // Xray takes lists, and text with commas.
        let list = |value: &Value| -> Vec<String> {
            let one = |v: &Value| text(v).split(',').map(|t| t.trim().into()).collect::<Vec<_>>();
            let all =
                value.as_array().map_or_else(|| one(value), |a| a.iter().flat_map(one).collect());
            all.into_iter().filter(|t: &String| !t.is_empty()).collect()
        };
        // Websites are visited over TCP.
        let networks = list(&rule["network"]);
        if !networks.is_empty() && !networks.iter().any(|n| n.eq_ignore_ascii_case("tcp")) {
            return None;
        }
        Some(Self {
            users: list(&rule["user"]),
            inbounds: list(&rule["inboundTag"]),
            outbound: Some(text(&rule["outboundTag"])).filter(|t| !t.is_empty())?,
        })
    }
}

struct Client {
    input: CustomerInput,
    inbounds: Vec<i64>,
    used: i64,
    up: i64,
    down: i64,
    online_at: Option<i64>,
    flow: String,
    /// When 3x-ui would have renewed this client by itself.
    renews_at: Option<i64>,
    /// Day of the month on which its traffic starts again.
    reset_day: i64,
    /// It renews or resets at an interval that does not exist here.
    unknown_interval: bool,
}

fn upload_path(dir: &Path, id: &str) -> Option<PathBuf> {
    // The id comes back from the browser; only accept what this module handed out.
    uuid::Uuid::parse_str(id).ok().map(|id| dir.join(format!("import-{id}.db")))
}

/// Keeps the uploaded file until the admin has decided what to take over.
pub fn accept(dir: &Path, data: &[u8]) -> ApiResult<(String, Preview)> {
    let id = uuid::Uuid::new_v4().to_string();
    let path = upload_path(dir, &id).expect("a fresh id is valid");
    write_private(&path, data)?;
    let empty = || open(&path).is_ok_and(|db| has_table(&db, "inbounds").is_ok_and(|found| !found));
    let error = match preview(&path) {
        Ok(preview) => return Ok((id, preview)),
        // 3x-ui writes to a second file first, which a copy of the first one leaves behind.
        Err(_) if empty() => {
            bad("import_empty", "This file is empty. Use the one that “Back Up” in 3x-ui gives you")
        }
        Err(e) => {
            tracing::info!("not a 3x-ui database: {e:#}");
            bad("import_unreadable", "This file is not a 3x-ui database")
        }
    };
    discard(&path);
    Err(error)
}

/// Reading leaves two more files next to a database that was in use when it was copied.
fn discard(path: &Path) {
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
    }
}

/// Removes uploads nobody finished.
pub fn clean_up(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age.as_secs() > 3600));
        if old && name.to_string_lossy().starts_with("import-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn open(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
}

fn preview(path: &Path) -> Result<Preview> {
    let db = open(path)?;
    let source = read(&db)?;
    let setting = |key: &str| -> Option<String> {
        db.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).ok()
    };
    let path = setting("subPath").unwrap_or_else(|| "/sub/".into()).trim_matches('/').to_string();
    let uses_subscriptions = setting("subEnable").is_none_or(|v| v == "true");
    let mut newest = 0;
    for (table, column) in
        [("clients", "updated_at"), ("clients", "created_at"), ("client_traffics", "last_online")]
    {
        // Older versions lack some of these.
        let sql = format!("SELECT COALESCE(MAX({column}), 0) / 1000 FROM {table}");
        newest = newest.max(db.query_row(&sql, [], |r| r.get(0)).unwrap_or(0));
    }
    let usable: Vec<i64> =
        source.inbounds.iter().filter(|(f, _)| f.problem.is_none()).map(|(f, _)| f.id).collect();
    let mut exits = HashSet::new();
    for client in &source.clients {
        for id in client.inbounds.iter().filter(|id| usable.contains(id)) {
            if let Out::Socks(socks) = source.ways.of(&client.input.name, *id).1 {
                exits.insert(socks);
            }
        }
    }
    Ok(Preview {
        customers: source
            .clients
            .iter()
            .filter(|c| c.inbounds.iter().any(|id| usable.contains(id)))
            .count(),
        exits: exits.len(),
        newest: (newest > 0).then_some(newest),
        inbounds: source.inbounds.into_iter().map(|(found, _)| found).collect(),
        sub_port: uses_subscriptions
            .then(|| setting("subPort").map_or(Some(2096), |p| p.parse().ok()))
            .flatten(),
        sub_path: (uses_subscriptions && valid_path(&path)).then_some(path),
    })
}

fn has_table(db: &Connection, name: &str) -> Result<bool> {
    Ok(db
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [name], |_| {
            Ok(())
        })
        .optional()?
        .is_some())
}

/// Numbers are sometimes stored as text, depending on the version that wrote them.
fn int(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|f| f as i64))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0)
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().trim().to_string()
}

/// Id, remark, enabled, listen, port, protocol, settings and stream settings.
type InboundRow = (i64, String, bool, String, i64, String, String, String);

fn read(db: &Connection) -> Result<Source> {
    let rows: Vec<InboundRow> = db
        .prepare(
            "SELECT id, COALESCE(remark, ''), COALESCE(enable, 1), COALESCE(listen, ''), port, protocol,
                    COALESCE(settings, '{}'), COALESCE(stream_settings, '{}')
             FROM inbounds ORDER BY id",
        )
        .context("reading inbounds")?
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut inbounds = vec![];
    let mut embedded: Vec<(i64, Value)> = vec![];
    for (id, remark, enabled, listen, port, protocol, settings, stream) in rows {
        let settings: Value = serde_json::from_str(&settings).unwrap_or_default();
        let stream: Value = serde_json::from_str(&stream).unwrap_or_default();
        let reality = &stream["realitySettings"];
        let network = stream["network"].as_str().unwrap_or("tcp");
        let problem = if protocol != "vless" {
            Some("not_vless")
        } else if !["tcp", "raw"].contains(&network) {
            Some("not_tcp")
        } else if stream["security"] != "reality" {
            Some("not_reality")
        } else if text(&reality["privateKey"]).is_empty() || !(1..=65535).contains(&port) {
            Some("incomplete")
        } else {
            None
        };
        let strings = |value: &Value| -> Vec<String> {
            value.as_array().into_iter().flatten().map(text).filter(|s| !s.is_empty()).collect()
        };
        let dest =
            [&reality["target"], &reality["dest"]].into_iter().map(text).find(|d| !d.is_empty());
        let fingerprint = text(&reality["settings"]["fingerprint"]);
        let outdated = !fingerprint.is_empty() && !FINGERPRINTS.contains(&fingerprint.as_str());
        let clients = settings["clients"].as_array().cloned().unwrap_or_default();
        inbounds.push((
            Found {
                id,
                remark: remark.clone(),
                port,
                clients: 0,
                problem,
                outdated,
                limited: false,
            },
            InboundInput {
                remark,
                enabled,
                // Listening on one address of the old server makes no sense on another.
                listen: if listen == "127.0.0.1" || listen == "::1" {
                    listen
                } else {
                    String::new()
                },
                port: port.try_into().unwrap_or(0),
                dest: dest.unwrap_or_default(),
                server_names: strings(&reality["serverNames"]),
                private_key: text(&reality["privateKey"]),
                short_ids: strings(&reality["shortIds"]),
                fingerprint: if outdated || fingerprint.is_empty() {
                    "chrome".into()
                } else {
                    fingerprint
                },
                ..Default::default()
            },
        ));
        embedded.extend(clients.into_iter().map(|c| (id, c)));
    }
    let supported: HashSet<i64> =
        inbounds.iter().filter(|(f, _)| f.problem.is_none()).map(|(f, _)| f.id).collect();

    let clients = if has_table(db, "clients")? && has_table(db, "client_inbounds")? {
        from_tables(db, &supported)?
    } else {
        // Whoever has the same id on several inbounds goes by the entry that is taken over.
        embedded.sort_by_key(|(inbound, _)| !supported.contains(inbound));
        from_json(embedded)
    };
    let mut clients = with_usage(db, clients)?;
    let schedules = inbound_schedules(db, &mut inbounds)?;
    for c in &mut clients {
        // 3x-ui switches off whoever runs out of time or traffic. Here the numbers alone say so,
        // and only those switched off by hand stay off after a renewal.
        let over = c.input.expires_at.is_some_and(|end| end <= now())
            || (c.input.quota_bytes > 0 && c.used >= c.input.quota_bytes);
        if over {
            c.input.enabled = Some(true);
        }
        let of_inbound = c.inbounds.iter().find_map(|id| schedules.get(id));
        if let Some((period, day)) =
            of_inbound.filter(|_| c.input.reset_period == ResetPeriod::Never)
        {
            set_interval(c, period, *day);
        }
    }
    for (found, input) in &mut inbounds {
        let here: Vec<&Client> =
            clients.iter().filter(|c| c.inbounds.contains(&found.id)).collect();
        found.clients = here.len();
        let vision = here.iter().filter(|c| c.flow == VISION).count();
        input.flow =
            if here.is_empty() || vision * 2 >= here.len() { VISION.into() } else { String::new() };
    }
    Ok(Source { inbounds, clients, ways: Ways::read(db)? })
}

/// Inbounds can clear the traffic of everyone on them. Also marks those with limits of their own.
fn inbound_schedules(
    db: &Connection,
    inbounds: &mut [(Found, InboundInput)],
) -> Result<HashMap<i64, (String, i64)>> {
    let mut schedules = HashMap::new();
    let mut q = db.prepare("SELECT * FROM inbounds")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        // Not every version has all of these columns.
        let number = |name: &str| r.get::<_, Option<i64>>(name).ok().flatten().unwrap_or_default();
        let period = r.get::<_, Option<String>>("traffic_reset").ok().flatten().unwrap_or_default();
        let id = r.get("id")?;
        if !["", "never"].contains(&period.as_str()) && number("preserve_client_traffic") == 0 {
            schedules.insert(id, (period, number("traffic_reset_day")));
        }
        if let Some((found, _)) = inbounds.iter_mut().find(|(f, _)| f.id == id) {
            found.limited = number("total") > 0 || number("expiry_time") > 0;
        }
    }
    Ok(schedules)
}

fn set_interval(client: &mut Client, period: &str, day: i64) {
    client.input.reset_period = ResetPeriod::parse(period);
    client.reset_day = day;
    client.unknown_interval |=
        client.input.reset_period == ResetPeriod::Never && !["", "never"].contains(&period);
}

/// The 3x-ui calendar: traffic starts again at midnight, on Sundays or on a day of the month.
/// Returns a day in the past to count from, and the next time.
fn calendar(period: ResetPeriod, day: i64, now: i64, offset: FixedOffset) -> Option<(i64, i64)> {
    let today = offset.timestamp_opt(now, 0).single()?.date_naive();
    let start = match period {
        // January has every day a month can have.
        ResetPeriod::Monthly => {
            NaiveDate::from_ymd_opt(today.year() - 1, 1, day.clamp(1, 31) as u32)?
        }
        _ => today - Days::new(today.weekday().num_days_from_sunday().into()),
    };
    let anchor = start.and_time(NaiveTime::MIN).and_local_timezone(offset).single()?.timestamp();
    Some((anchor, period.next(anchor, now, offset)?))
}

fn from_json(entries: Vec<(i64, Value)>) -> Vec<Client> {
    let mut clients: Vec<Client> = vec![];
    for (inbound, value) in entries {
        let uuid = text(&value["id"]).to_lowercase();
        // One person on several inbounds, entered with the same id everywhere.
        if let Some(known) = clients.iter_mut().find(|c| c.input.uuid.as_deref() == Some(&uuid))
            && !uuid.is_empty()
        {
            known.inbounds.push(inbound);
            continue;
        }
        clients.push(client(&value, uuid, vec![inbound]));
    }
    clients
}

fn from_tables(db: &Connection, supported: &HashSet<i64>) -> Result<Vec<Client>> {
    let mut places: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut flows: HashMap<i64, String> = HashMap::new();
    let mut q = db.prepare("SELECT * FROM client_inbounds ORDER BY inbound_id")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (client, inbound): (i64, i64) = (r.get("client_id")?, r.get("inbound_id")?);
        places.entry(client).or_default().push(inbound);
        if supported.contains(&inbound) {
            let flow: Option<String> = r.get("flow_override").unwrap_or_default();
            if let Some(flow) = flow.filter(|f| !f.is_empty()) {
                flows.insert(client, flow);
            }
        }
    }
    // As JSON with the names the older layout uses, so both take the same path from here.
    let mut q = db.prepare("SELECT * FROM clients ORDER BY id")?;
    let mut rows = q.query([])?;
    let mut clients = vec![];
    while let Some(r) = rows.next()? {
        let inbounds = places.remove(&r.get::<_, i64>("id")?).unwrap_or_default();
        let string =
            |name: &str| r.get::<_, Option<String>>(name).ok().flatten().unwrap_or_default();
        let number = |name: &str| r.get::<_, Option<i64>>(name).ok().flatten().unwrap_or_default();
        let flow = flows.remove(&r.get::<_, i64>("id")?).unwrap_or_else(|| string("flow"));
        let value = serde_json::json!({
            "email": string("email"), "subId": string("sub_id"), "flow": flow,
            "limitIp": number("limit_ip"), "totalGB": number("total_gb"),
            "expiryTime": number("expiry_time"), "enable": number("enable") != 0,
            "tgId": number("tg_id"), "group": string("group_name"), "comment": string("comment"),
            "reset": number("reset"), "resetDay": number("reset_day"),
            "resetWeekday": number("reset_weekday"), "trafficReset": string("traffic_reset"),
            "trafficResetDay": number("traffic_reset_day"),
        });
        clients.push(client(&value, string("uuid").to_lowercase(), inbounds));
    }
    Ok(clients)
}

fn client(value: &Value, uuid: String, inbounds: Vec<i64>) -> Client {
    let mut input = CustomerInput {
        name: text(&value["email"]),
        uuid: Some(uuid),
        sub_token: Some(text(&value["subId"])),
        enabled: Some(value["enable"].as_bool().unwrap_or(true)),
        // The name is misleading: 3x-ui stores bytes here.
        quota_bytes: int(&value["totalGB"]).max(0),
        ip_limit: int(&value["limitIp"]).max(0),
        group_name: text(&value["group"]),
        note: text(&value["comment"]),
        telegram_id: Some(int(&value["tgId"])).filter(|id| *id > 0),
        ..Default::default()
    };
    match int(&value["expiryTime"]) {
        0 => {}
        // Negative: a duration that starts with the first connection.
        ms if ms < 0 => input.start_days = Some(((-ms - 1) / (DAY * 1000) + 1).max(1)),
        ms => input.expires_at = Some(ms / 1000),
    }
    // Automatic renewal: 3x-ui moves the end date and clears the traffic, again and again. The
    // equivalent here is no end date and a traffic reset at the same interval.
    let period = match (int(&value["reset"]), int(&value["resetDay"]), int(&value["resetWeekday"]))
    {
        (28..=31, ..) | (_, 1.., _) => Some(ResetPeriod::Monthly),
        (7, ..) | (_, _, 1..) => Some(ResetPeriod::Weekly),
        (1, ..) => Some(ResetPeriod::Daily),
        _ => None,
    };
    let renews_at = input.expires_at.filter(|end| period.is_some() && *end > now());
    let mut client = Client {
        input,
        inbounds,
        used: 0,
        up: 0,
        down: 0,
        online_at: None,
        flow: text(&value["flow"]),
        renews_at,
        reset_day: 1,
        unknown_interval: int(&value["reset"]) > 0 && period.is_none(),
    };
    set_interval(&mut client, &text(&value["trafficReset"]), int(&value["trafficResetDay"]));
    if let (Some(period), Some(_)) = (period, renews_at) {
        client.input.reset_period = period;
        client.input.expires_at = None;
    }
    client
}

fn with_usage(db: &Connection, mut clients: Vec<Client>) -> Result<Vec<Client>> {
    let mut usage: HashMap<String, (i64, i64, Option<i64>)> = HashMap::new();
    if has_table(db, "client_traffics")? {
        let mut q = db.prepare("SELECT * FROM client_traffics")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let last: Option<i64> = r.get("last_online").unwrap_or_default();
            usage.insert(
                r.get("email")?,
                (r.get("up")?, r.get("down")?, last.filter(|ms| *ms > 0).map(|ms| ms / 1000)),
            );
        }
    }
    for c in &mut clients {
        if let Some((up, down, last)) = usage.get(&c.input.name) {
            (c.up, c.down) = ((*up).max(0), (*down).max(0));
            c.used = c.up + c.down;
            c.online_at = *last;
        }
    }
    Ok(clients)
}

/// Takes over the chosen inbounds and everyone on them, completely or not at all.
pub fn apply(
    db: &mut Connection,
    dir: &Path,
    choice: &Choice,
    settings: &Settings,
) -> ApiResult<Outcome> {
    let path = upload_path(dir, &choice.id)
        .filter(|p| p.is_file())
        .ok_or_else(|| bad("import_gone", "Please upload the file again"))?;
    let source = read(&open(&path)?)?;
    let tx = db.transaction()?;
    let outcome = take_over(&tx, &source, choice, settings, now())?;
    tx.commit()?;
    discard(&path);
    Ok(outcome)
}

fn take_over(
    db: &Connection,
    source: &Source,
    choice: &Choice,
    settings: &Settings,
    now: i64,
) -> ApiResult<Outcome> {
    let mut outcome = Outcome::default();
    let mut new_ids: HashMap<i64, i64> = HashMap::new();
    let mut flows: HashMap<i64, &str> = HashMap::new();
    for (found, input) in &source.inbounds {
        if found.problem.is_some() || !choice.inbound_ids.contains(&found.id) {
            continue;
        }
        flows.insert(found.id, &input.flow);
        let input = InboundInput { node_id: choice.node_id, ..input.clone() };
        // Changed in place, it stays part of plans and open to those who have it already.
        let here: Option<i64> = db
            .query_row(
                "SELECT id FROM inbounds WHERE node_id = ?1 AND port = ?2 AND protocol = 'vless'",
                params![choice.node_id, input.port],
                |r| r.get(0),
            )
            .optional()?
            .filter(|id| choice.replace && !new_ids.values().any(|new| new == id));
        let id = inbounds::save(db, here, &input, now).map_err(|e| {
            bad(e.code, format!("Inbound {} (port {}): {}", found.remark, found.port, e.message))
        })?;
        new_ids.insert(found.id, id);
        outcome.inbounds += 1;
        let name =
            if found.remark.is_empty() { found.port.to_string() } else { found.remark.clone() };
        for (concerned, code) in
            [(found.outdated, "fingerprint_changed"), (found.limited, "inbound_limits")]
        {
            if concerned {
                outcome.notes.entry(code).or_default().push(name.clone());
            }
        }
    }
    let taken = |sql: &str, value: &str| -> ApiResult<bool> {
        Ok(db.query_row(sql, [value], |_| Ok(())).optional()?.is_some())
    };
    let mut note = |code: &'static str, name: &str| {
        outcome.notes.entry(code).or_default().push(name.to_string());
    };
    // The server's Hysteria2 inbounds are a second way in, which they did not have until now.
    let beside: Vec<i64> = db
        .prepare("SELECT id FROM inbounds WHERE node_id = ?1 AND protocol = 'hysteria2'")?
        .query_map([choice.node_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut count = 0;
    let mut used_exits = HashSet::new();
    for client in &source.clients {
        let mut inbound_ids: Vec<i64> =
            client.inbounds.iter().filter_map(|id| new_ids.get(id).copied()).collect();
        if inbound_ids.is_empty() {
            note("left_out", &client.input.name);
            continue;
        }
        let uuid = client.input.uuid.as_deref().and_then(|id| uuid::Uuid::parse_str(id).ok());
        // Whoever is here already, perhaps from the 3x-ui of another server, keeps everything and
        // goes on using this one.
        if let Some(uuid) = &uuid
            && let Some(id) = db
                .query_row("SELECT id FROM users WHERE uuid = ?1", [uuid.to_string()], |r| {
                    r.get::<_, i64>(0)
                })
                .optional()?
        {
            let everywhere = customers::allow(db, id, &inbound_ids)?;
            customers::allow(db, id, &beside)?;
            note(if everywhere { "skipped" } else { "plan_without" }, &client.input.name);
            continue;
        }
        let mut input = client.input.clone();
        let wanted: String = input.name.chars().filter(|c| !c.is_control()).take(56).collect();
        input.name =
            if wanted.trim().is_empty() { "client".into() } else { wanted.trim().to_string() };
        let base = input.name.clone();
        for i in 2.. {
            if !taken("SELECT 1 FROM users WHERE name = ?1", &input.name)? {
                break;
            }
            input.name = format!("{base} ({i})");
        }
        if input.name != client.input.name {
            note("renamed", &format!("{} → {}", client.input.name, input.name));
        }
        if uuid.is_none() {
            input.uuid = None;
            note("new_uuid", &input.name);
        }
        let token = input.sub_token.clone().unwrap_or_default();
        if !valid_sub_token(&token) || taken("SELECT 1 FROM users WHERE sub_token = ?1", &token)? {
            input.sub_token = None;
            note("new_subscription", &input.name);
        }
        if client.inbounds.iter().any(|id| flows.get(id).is_some_and(|f| *f != client.flow)) {
            note("flow_changed", &input.name);
        }
        if client.renews_at.is_some() {
            note("renews_forever", &input.name);
        }
        if client.unknown_interval {
            note("unknown_interval", &input.name);
        }
        // Here a customer's way out does not depend on the inbound, but there can be several.
        let mut lines: Vec<Line> = vec![];
        for inbound in client.inbounds.iter().filter(|id| new_ids.contains_key(id)) {
            let exit_id = match source.ways.of(&client.input.name, *inbound) {
                (_, Out::Server) => None,
                (tag, Out::Socks(socks)) => {
                    let note = format!("3x-ui: {tag}");
                    exits::add(db, &[(socks, String::new())], None, &note, now)?.pop()
                }
                (tag, Out::Other) => {
                    note("other_exit", &format!("{} ({tag})", input.name));
                    None
                }
            };
            if !lines.iter().any(|l| l.exit_id == exit_id) {
                lines.push(Line { slot: None, exit_id });
            }
            used_exits.extend(exit_id);
        }
        if lines.len() > 1 {
            note("several_exits", &input.name);
        }
        input.lines = Some(lines);
        input.access = Some("custom".into());
        inbound_ids.extend(&beside);
        input.inbound_ids = inbound_ids;
        let id = customers::create(db, &input, now, settings.offset())
            .map_err(|e| bad(e.code, format!("{}: {}", input.name, e.message)))?;
        db.execute(
            "UPDATE users SET used_bytes = ?2, total_up = ?3, total_down = ?4, online_at = ?5 WHERE id = ?1",
            params![id, client.used, client.up, client.down, client.online_at],
        )?;
        let schedule = match client.renews_at {
            Some(end) => Some((end, end)),
            None => calendar(input.reset_period, client.reset_day, now, settings.offset()),
        };
        if let Some((anchor, next)) = schedule {
            db.execute(
                "UPDATE users SET reset_anchor = ?2, next_reset_at = ?3 WHERE id = ?1",
                params![id, anchor, next],
            )?;
        }
        count += 1;
    }
    outcome.customers = count;
    outcome.exits = used_exits.len();
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::{db::in_memory, inbounds::Kind};
    use serde_json::json;

    const KEY: &str = "UEYvuZTfad-Jq4O7OM-SQk0Blr64Xi5JNm2azTi9CU8";

    fn reality(dest_key: &str) -> String {
        json!({
            "network": "tcp", "security": "reality",
            "realitySettings": {
                dest_key: "www.example.com:443", "serverNames": ["www.example.com", ""],
                "privateKey": KEY, "shortIds": ["ab12", ""],
                "settings": { "publicKey": "x", "fingerprint": "firefox" },
            },
        })
        .to_string()
    }

    fn old_layout() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE inbounds (id INTEGER PRIMARY KEY, up, down, total, remark, enable, expiry_time,
                listen, port, protocol, settings, stream_settings, tag, sniffing);
             CREATE TABLE client_traffics (id INTEGER PRIMARY KEY, inbound_id, enable, email, up, down,
                expiry_time, total, reset);
             CREATE TABLE settings (id INTEGER PRIMARY KEY, key, value);
             INSERT INTO settings (key, value) VALUES ('subPort', '2096'), ('subPath', '/sub/');
             INSERT INTO client_traffics (email, up, down) VALUES ('anna', 100, 200), ('ben', 5, 6);",
        )
        .unwrap();
        let in_30_days = (now() + 30 * DAY) * 1000;
        let clients = json!({ "clients": [
            { "id": "b831381d-6324-4d53-ad4f-8cda48b30811", "email": "anna", "flow": VISION,
              "limitIp": 2, "totalGB": 1000, "expiryTime": in_30_days, "enable": true, "tgId": "", "subId": "annas-sub-id" },
            { "id": "b831381d-6324-4d53-ad4f-8cda48b30812", "email": "ben", "flow": VISION,
              "limitIp": 0, "totalGB": 0, "expiryTime": -7 * DAY * 1000, "enable": false, "tgId": 77, "subId": "annas-sub-id" },
            { "id": "b831381d-6324-4d53-ad4f-8cda48b30813", "email": "carl", "flow": "",
              "expiryTime": in_30_days, "reset": 30, "enable": true, "subId": "short" },
        ]})
        .to_string();
        let add = "INSERT INTO inbounds (id, remark, enable, listen, port, protocol, settings, stream_settings)
                   VALUES (?1, ?2, 1, '', ?3, ?4, ?5, ?6)";
        db.execute(add, params![1, "main", 443, "vless", clients, reality("dest")]).unwrap();
        let other = json!({ "clients": [{ "id": "b831381d-6324-4d53-ad4f-8cda48b30811", "email": "anna-2", "enable": true }] });
        db.execute(add, params![2, "second", 8443, "vless", other.to_string(), reality("target")])
            .unwrap();
        // One is anna again, the others have no id at all.
        let vmess = json!({ "clients": [{ "id": "b831381d-6324-4d53-ad4f-8cda48b30811", "email": "anna-3" }] });
        db.execute(add, params![0, "old", 8080, "vmess", vmess.to_string(), "{}"]).unwrap();
        let trojan = json!({ "clients": [{ "password": "x", "email": "tim" }, { "password": "y", "email": "tom" }] });
        db.execute(add, params![5, "trojan", 8082, "trojan", trojan.to_string(), "{}"]).unwrap();
        let ws = json!({ "network": "ws", "security": "tls" }).to_string();
        db.execute(add, params![4, "ws", 8081, "vless", "{}", ws]).unwrap();
        db
    }

    fn target() -> Connection {
        let db = in_memory();
        db.execute("INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0)", []).unwrap();
        db
    }

    fn choose(ids: &[i64]) -> Choice {
        Choice { id: String::new(), node_id: 1, inbound_ids: ids.to_vec(), replace: false }
    }

    #[test]
    fn the_older_layout_moves_over_without_customers_noticing() {
        let source = read(&old_layout()).unwrap();
        let found: Vec<_> =
            source.inbounds.iter().map(|(f, _)| (f.id, f.clients, f.problem)).collect();
        let not_vless = Some("not_vless");
        assert_eq!(
            found,
            [
                (0, 1, not_vless),
                (1, 3, None),
                (2, 1, None),
                (4, 0, Some("not_tcp")),
                (5, 2, not_vless)
            ]
        );
        let db = target();
        let outcome =
            take_over(&db, &source, &choose(&[1, 2]), &Settings::default(), now()).unwrap();
        assert_eq!((outcome.inbounds, outcome.customers), (2, 3));
        assert_eq!(outcome.notes["left_out"], ["tim", "tom"]);

        let list = inbounds::list(&db).unwrap();
        assert_eq!((list[0].port, list[0].dest.as_str()), (443, "www.example.com:443"));
        assert_eq!((list[0].private_key.as_str(), list[0].fingerprint.as_str()), (KEY, "firefox"));
        assert_eq!(
            (list[0].short_ids.as_slice(), list[0].flow.as_str()),
            (&["ab12".to_string()][..], VISION)
        );

        let find =
            |name: &str| customers::find(&db, "u.name = :key", name, now()).unwrap().unwrap();
        let anna = find("anna");
        assert_eq!((anna.quota_bytes, anna.used_bytes, anna.ip_limit), (1000, 300, 2));
        assert_eq!((anna.sub_token.as_str(), anna.status.as_str()), ("annas-sub-id", "active"));
        assert_eq!(
            customers::inbound_ids(&db, anna.id).unwrap().len(),
            2,
            "same id on both inbounds"
        );
        let ben = find("ben");
        assert_eq!((ben.start_days, ben.enabled, ben.telegram_id), (Some(7), false, Some(77)));
        assert_ne!(ben.sub_token, "annas-sub-id");
        let carl = find("carl");
        assert_eq!((carl.expires_at, carl.reset_period), (None, ResetPeriod::Monthly));
        assert_eq!(outcome.notes["new_subscription"], ["ben", "carl"]);
        assert_eq!(
            (&outcome.notes["renews_forever"], &outcome.notes["flow_changed"]),
            (&vec!["carl".to_string()], &vec!["carl".to_string()])
        );
        let reset_in = carl.next_reset_at.unwrap() - now();
        assert!(
            (29 * DAY..=30 * DAY).contains(&reset_in),
            "resets when 3x-ui would have renewed: {reset_in}"
        );
    }

    #[test]
    fn the_newer_layout_is_read_from_its_tables_and_a_second_run_adds_nobody() {
        let old = old_layout();
        old.execute_batch(
            "UPDATE inbounds SET stream_settings = replace(stream_settings, 'firefox', 'ios');
             CREATE TABLE clients (id INTEGER PRIMARY KEY, email, sub_id, uuid, flow, limit_ip, total_gb,
                expiry_time, enable, tg_id, group_name, comment, reset, reset_day, reset_weekday, traffic_reset);
             CREATE TABLE client_inbounds (client_id, inbound_id, flow_override);
             ALTER TABLE inbounds ADD COLUMN traffic_reset;
             ALTER TABLE inbounds ADD COLUMN traffic_reset_day;
             UPDATE inbounds SET traffic_reset = 'weekly', traffic_reset_day = 1, total = 5 WHERE id = 1;
             INSERT INTO client_traffics (email, up, down) VALUES ('dora', 100, 50);
             INSERT INTO clients VALUES
                (3, 'dora', 'doras-sub-id', 'b831381d-6324-4d53-ad4f-8cda48b30815', 'xtls-rprx-vision', 0, 100, 0, 0, 0, '', '', 0, 0, 0, 'never'),
                (1, 'anna', 'annas-sub-id', 'b831381d-6324-4d53-ad4f-8cda48b30811', 'xtls-rprx-vision', 3, 5000, 0, 1, 0, 'vip', 'hello', 0, 0, 0, 'monthly'),
                (2, 'emil', 'x', 'b831381d-6324-4d53-ad4f-8cda48b30899', '', 0, 0, 0, 1, 0, '', '', 0, 0, 0, 'never');
             INSERT INTO client_inbounds VALUES (1, 1, ''), (1, 2, ''), (2, 5, ''), (3, 1, ''), (3, 5, 'x');",
        )
        .unwrap();
        let source = read(&old).unwrap();
        let db = target();
        let outcome = take_over(&db, &source, &choose(&[1]), &Settings::default(), now()).unwrap();
        assert_eq!(inbounds::list(&db).unwrap()[0].fingerprint, "chrome");
        assert_eq!((outcome.customers, &outcome.notes["left_out"]), (2, &vec!["emil".to_string()]));
        assert!(
            !outcome.notes.contains_key("flow_changed"),
            "the flow of another protocol does not matter"
        );
        assert_eq!(
            (outcome.notes["fingerprint_changed"].len(), outcome.notes["inbound_limits"].len()),
            (1, 1)
        );
        let dora = customers::find(&db, "u.name = :key", "dora", now()).unwrap().unwrap();
        assert_eq!(
            dora.status, "depleted",
            "3x-ui switched her off, so the next reset brings her back"
        );
        assert_eq!(dora.reset_period, ResetPeriod::Weekly, "the inbound clears everyone's traffic");
        let anna = customers::find(&db, "u.name = :key", "anna", now()).unwrap().unwrap();
        assert_eq!(
            (anna.quota_bytes, anna.ip_limit, anna.reset_period),
            (5000, 3, ResetPeriod::Monthly)
        );
        assert_eq!((anna.group_name.as_str(), anna.note.as_str()), ("vip", "hello"));

        // The 3x-ui of another server with the same people: they must not lose that server.
        // Only a plan decides for itself what it includes.
        db.execute_batch(
            "INSERT INTO nodes (id, name, created_at) VALUES (2, 'B', 0);
             INSERT INTO plans (id, name, all_inbounds, created_at) VALUES (1, 'only A', 0, 0);
             UPDATE users SET access = 'plan', plan_id = 1 WHERE name = 'dora';",
        )
        .unwrap();
        let again = Choice { node_id: 2, ..choose(&[1]) };
        let outcome = take_over(&db, &source, &again, &Settings::default(), now()).unwrap();
        assert_eq!(outcome.customers, 0);
        assert_eq!(
            (&outcome.notes["skipped"], &outcome.notes["plan_without"]),
            (&vec!["anna".to_string()], &vec!["dora".to_string()])
        );
        let everywhere: Vec<i64> = inbounds::list(&db).unwrap().iter().map(|i| i.id).collect();
        assert_eq!(
            (everywhere.len(), customers::inbound_ids(&db, anna.id).unwrap()),
            (2, everywhere)
        );
    }

    #[test]
    fn customers_keep_leaving_through_their_socks_servers() {
        let old = old_layout();
        let socks = |address: &str| json!({ "address": address, "port": 1080, "users": [{ "user": "u", "pass": "p" }] });
        let config = json!({
            "outbounds": [
                { "tag": "direct", "protocol": "freedom", "settings": {} },
                { "tag": "us", "protocol": "socks", "settings": { "servers": [socks("203.0.113.7")] } },
                { "tag": "jp", "protocol": "socks",
                  "settings": { "address": "jp.example.com", "port": 1081, "user": "u", "pass": "p" } },
                { "tag": "warp", "protocol": "wireguard", "settings": {} },
            ],
            "routing": { "rules": [
                { "type": "field", "domain": ["geosite:openai"], "outboundTag": "warp" },
                { "type": "field", "user": ["ben"], "outboundTag": "warp" },
                { "type": "field", "user": "Carl", "network": "tcp,udp", "outboundTag": "direct" },
                { "type": "field", "inboundTag": ["in-443-tcp"], "network": "udp", "outboundTag": "direct" },
                { "type": "field", "inboundTag": ["in-443-tcp"], "outboundTag": "us" },
                { "type": "field", "inboundTag": ["in-8443-tcp"], "outboundTag": "jp" },
            ]},
        });
        old.execute(
            "INSERT INTO settings (key, value) VALUES ('xrayTemplateConfig', ?1)",
            [config.to_string()],
        )
        .unwrap();
        old.execute("UPDATE inbounds SET tag = 'in-' || port || '-tcp'", []).unwrap();

        let source = read(&old).unwrap();
        let db = target();
        let outcome =
            take_over(&db, &source, &choose(&[1, 2]), &Settings::default(), now()).unwrap();
        assert_eq!(outcome.exits, 2);
        let pool = exits::list(&db).unwrap();
        let hosts: Vec<_> = pool.iter().map(|e| (e.id, e.socks.host.as_str(), &e.note)).collect();
        let notes = ["3x-ui: us".to_string(), "3x-ui: jp".to_string()];
        assert_eq!(hosts, [(2, "jp.example.com", &notes[1]), (1, "203.0.113.7", &notes[0])]);
        let lines = |name: &str| {
            let customer = customers::find(&db, "u.name = :key", name, now()).unwrap().unwrap();
            exits::lines(&db, customer.id).unwrap().iter().map(|l| l.exit_id).collect::<Vec<_>>()
        };
        // Anna's old links have the same id everywhere, so the first of her exits is behind them.
        assert_eq!(lines("anna"), [Some(1), Some(2)]);
        assert_eq!(outcome.notes["several_exits"], ["anna"]);
        assert_eq!(outcome.notes["other_exit"], ["ben (warp)"]);
        assert!(lines("ben").is_empty() && lines("carl").is_empty());
    }

    #[test]
    fn an_inbound_on_the_same_port_is_only_replaced_when_asked_and_keeps_its_customers() {
        let old = old_layout();
        let source = read(&old).unwrap();
        let db = target();
        let settings = Settings::default();
        // What "Add a server" creates, with a customer who may use only the first inbound.
        let [own, beside] = [Kind::Vless, Kind::Hysteria2].map(|protocol| {
            let input = InboundInput { node_id: 1, protocol, ..Default::default() };
            inbounds::save(&db, None, &input, 0).unwrap()
        });
        let zoe = CustomerInput {
            name: "zoe".into(),
            access: Some("custom".into()),
            inbound_ids: vec![own],
            ..Default::default()
        };
        let zoe = customers::create(&db, &zoe, 0, settings.offset()).unwrap();

        let refused = take_over(&db, &source, &choose(&[1, 2]), &settings, now()).unwrap_err();
        assert_eq!(refused.code, "port_taken");
        let replace = Choice { replace: true, ..choose(&[1, 2]) };
        let outcome = take_over(&db, &source, &replace, &settings, now()).unwrap();
        assert_eq!((outcome.inbounds, outcome.customers), (2, 3));
        let list = inbounds::list(&db).unwrap();
        assert_eq!((list.len(), list[0].id, list[0].private_key.as_str()), (3, own, KEY));
        assert_eq!(customers::inbound_ids(&db, zoe).unwrap(), [own]);
        let carl = customers::find(&db, "u.name = :key", "carl", now()).unwrap().unwrap();
        assert_eq!(customers::inbound_ids(&db, carl.id).unwrap(), [own, beside]);

        // A later file adds those who are new since then.
        let again = take_over(&db, &source, &replace, &settings, now()).unwrap();
        assert_eq!(
            (again.customers, &again.notes["skipped"][..]),
            (0, &["anna", "ben", "carl"].map(String::from)[..])
        );
        assert!(!again.notes.contains_key("renamed"), "nobody got another name");
        assert_eq!(inbounds::list(&db).unwrap().len(), 3);

        // 3x-ui allows the same port on two addresses. One must not overwrite the other.
        old.execute("UPDATE inbounds SET port = 443 WHERE id = 2", []).unwrap();
        let twice = take_over(&target(), &read(&old).unwrap(), &replace, &settings, now());
        assert_eq!(twice.unwrap_err().code, "port_taken");
    }

    #[test]
    fn traffic_starts_again_on_the_days_3x_ui_chose() {
        let at = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp();
        let offset = FixedOffset::east_opt(8 * 3600).unwrap();
        let tuesday = at("2026-12-22T19:30:00+08:00");
        for (period, day, next) in [
            (ResetPeriod::Daily, 1, "2026-12-23T00:00:00+08:00"),
            (ResetPeriod::Weekly, 1, "2026-12-27T00:00:00+08:00"),
            (ResetPeriod::Monthly, 5, "2027-01-05T00:00:00+08:00"),
            (ResetPeriod::Monthly, 31, "2026-12-31T00:00:00+08:00"),
        ] {
            assert_eq!(
                calendar(period, day, tuesday, offset).unwrap().1,
                at(next),
                "{period:?} {day}"
            );
        }
        let (anchor, _) = calendar(ResetPeriod::Monthly, 31, tuesday, offset).unwrap();
        let february = ResetPeriod::Monthly.next(anchor, at("2027-02-01T00:00:00+08:00"), offset);
        assert_eq!(february, Some(at("2027-02-28T00:00:00+08:00")));
    }
}
