//! Servers: how they join, whether they are online, and what is known about them.

use super::{
    App,
    db::is_duplicate,
    error::{ApiResult, bad, not_found},
    settings::{Settings, secret, set_secret},
};
use crate::{
    shared::{REPORT_INTERVAL_SECS, Report},
    util::{hash_token, now, random_token},
    xray::config,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A node counts as offline after missing three reports.
pub const OFFLINE_AFTER: i64 = REPORT_INTERVAL_SECS as i64 * 3 + 5;
/// Long enough to rent a server and come back, short enough that a leaked command is worthless.
const JOIN_VALID: i64 = 24 * 3600;
/// Where the secrets of servers are kept that do not know yet that they were deleted.
const REMOVED: &str = "removed_node:";

#[derive(Debug, Serialize)]
pub struct Node {
    pub id: i64,
    pub name: String,
    /// Where customers connect; empty means the address the agent reports from.
    pub address: String,
    #[serde(skip)]
    pub detected_ip: String,
    /// The address customers actually use, once it is known.
    pub host: String,
    pub enabled: bool,
    pub sort: i64,
    pub traffic_rate: f64,
    pub block_private: bool,
    pub block_bittorrent: bool,
    pub log_connections: bool,
    pub custom_outbounds: Value,
    pub custom_rules: Value,
    pub note: String,
    /// `new` until an agent has joined, then `online` or `offline`.
    pub state: &'static str,
    pub seen_at: Option<i64>,
    pub join_expires_at: Option<i64>,
    pub status: Option<Report>,
    pub inbounds: i64,
    pub traffic_today: i64,
    pub traffic_month: i64,
}

fn from_row(r: &Row, settings: &Settings, now: i64) -> rusqlite::Result<Node> {
    let json = |name: &str| -> rusqlite::Result<Value> {
        Ok(serde_json::from_str(&r.get::<_, String>(name)?).unwrap_or_default())
    };
    let seen_at: Option<i64> = r.get("seen_at")?;
    let joined: bool = r.get("joined")?;
    let (address, detected_ip): (String, String) = (r.get("address")?, r.get("detected_ip")?);
    // An agent without a detected address sits next to the panel.
    let own = if joined { settings.public_host.as_str() } else { "" };
    let host = [address.as_str(), &detected_ip, own].into_iter().find(|h| !h.is_empty());
    Ok(Node {
        id: r.get("id")?,
        name: r.get("name")?,
        host: host.unwrap_or_default().to_string(),
        address,
        detected_ip,
        enabled: r.get("enabled")?,
        sort: r.get("sort")?,
        traffic_rate: r.get("traffic_rate")?,
        block_private: r.get("block_private")?,
        block_bittorrent: r.get("block_bittorrent")?,
        log_connections: r.get("log_connections")?,
        custom_outbounds: json("custom_outbounds")?,
        custom_rules: json("custom_rules")?,
        note: r.get("note")?,
        state: match (joined, seen_at) {
            (false, _) => "new",
            (true, Some(at)) if now - at < OFFLINE_AFTER => "online",
            _ => "offline",
        },
        seen_at,
        join_expires_at: r.get("join_expires_at")?,
        status: r
            .get::<_, Option<String>>("status")?
            .and_then(|text| serde_json::from_str(&text).ok()),
        inbounds: r.get("inbounds")?,
        traffic_today: r.get("traffic_today")?,
        traffic_month: r.get("traffic_month")?,
    })
}

const SELECT: &str = "SELECT n.*, n.secret_hash IS NOT NULL AS joined,
    (SELECT COUNT(*) FROM inbounds WHERE node_id = n.id) AS inbounds,
    (SELECT COALESCE(SUM(up + down), 0) FROM usage_hourly WHERE node_id = n.id AND hour >= :today) AS traffic_today,
    (SELECT COALESCE(SUM(up + down), 0) FROM usage_hourly WHERE node_id = n.id AND hour >= :month) AS traffic_month
    FROM nodes n";

/// First hour of today, and of the last 30 days, as numbered in the usage table.
fn hours(settings: &Settings, now: i64) -> (i64, i64) {
    let day = settings.day(now);
    (day * 24, (day - 29) * 24)
}

pub fn list(db: &Connection, settings: &Settings, now: i64) -> Result<Vec<Node>> {
    let (today, month) = hours(settings, now);
    let mut q = db.prepare_cached(&format!("{SELECT} ORDER BY n.sort, n.id"))?;
    let rows = q.query_map(named_params! { ":today": today, ":month": month }, |r| {
        from_row(r, settings, now)
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn get(db: &Connection, settings: &Settings, id: i64, now: i64) -> ApiResult<Node> {
    let (today, month) = hours(settings, now);
    db.query_row(
        &format!("{SELECT} WHERE n.id = :id"),
        named_params! { ":today": today, ":month": month, ":id": id },
        |r| from_row(r, settings, now),
    )
    .optional()?
    .ok_or_else(|| not_found("server"))
}

pub async fn name(app: &App, id: i64) -> ApiResult<String> {
    let name = app
        .db
        .call(move |db| {
            Ok(db
                .query_row("SELECT name FROM nodes WHERE id = ?1", [id], |r| r.get(0))
                .optional()?)
        })
        .await?;
    name.ok_or_else(|| not_found("server"))
}

pub async fn is_online(app: &App, id: i64) -> Result<bool> {
    app.db
        .call(move |db| {
            Ok(db
                .query_row(
                    "SELECT 1 FROM nodes WHERE id = ?1 AND secret_hash IS NOT NULL AND seen_at > ?2",
                    params![id, now() - OFFLINE_AFTER],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        })
        .await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NodeInput {
    pub name: String,
    pub address: String,
    pub enabled: bool,
    pub sort: i64,
    pub traffic_rate: f64,
    pub block_private: bool,
    pub block_bittorrent: bool,
    pub log_connections: bool,
    pub custom_outbounds: Vec<Value>,
    pub custom_rules: Vec<Value>,
    pub note: String,
}

impl Default for NodeInput {
    fn default() -> Self {
        Self {
            name: String::new(),
            address: String::new(),
            enabled: true,
            sort: 0,
            traffic_rate: 1.0,
            block_private: true,
            block_bittorrent: true,
            log_connections: false,
            custom_outbounds: vec![],
            custom_rules: vec![],
            note: String::new(),
        }
    }
}

/// A host name or IP address, without scheme, port or brackets.
pub fn valid_host(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
        || (host.len() <= 253
            && host.contains('.')
            && host.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            // 1.2.3.999 is a mistyped address, not a name.
            && !host.rsplit('.').next().is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit())))
}

/// Names in rules have to exist: Xray accepts any and later drops the traffic without a word.
fn check_routing(input: &NodeInput) -> ApiResult<()> {
    let invalid = |message: String| Err(bad("routing_invalid", message));
    let mut names = vec![config::DIRECT, config::BLOCK];
    for outbound in &input.custom_outbounds {
        match outbound["tag"].as_str().unwrap_or_default() {
            "" => return invalid("Every outbound needs a \"tag\"".into()),
            // Xray's own API has this name. Customers must never be sent there.
            tag if tag == "api" || names.contains(&tag) => {
                return invalid(format!("The tag \"{tag}\" is already in use"));
            }
            tag => names.push(tag),
        }
    }
    for tag in input.custom_rules.iter().filter_map(|r| r["outboundTag"].as_str()) {
        if !names.contains(&tag) {
            return invalid(format!("There is no outbound with the tag \"{tag}\""));
        }
    }
    Ok(())
}

/// Saves a new node (`id` is none) or changes one.
pub fn save(db: &Connection, id: Option<i64>, input: &NodeInput, now: i64) -> ApiResult<i64> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(bad("name_invalid", "Enter a name of up to 64 characters"));
    }
    let address = input.address.trim().trim_matches(['[', ']']);
    if !address.is_empty() && !valid_host(address) {
        return Err(bad(
            "address_invalid",
            "Enter a domain or IP address without port, or leave it empty",
        ));
    }
    if !(0.0..=100.0).contains(&input.traffic_rate) {
        return Err(bad("rate_invalid", "The traffic rate must be between 0 and 100"));
    }
    check_routing(input)?;
    let id = match id {
        Some(id) => id,
        None => {
            db.execute("INSERT INTO nodes (name, created_at) VALUES (?1, ?2)", params![name, now])
                .map_err(duplicate)?;
            db.last_insert_rowid()
        }
    };
    let changed = db
        .execute(
            "UPDATE nodes SET name = ?2, address = ?3, enabled = ?4, sort = ?5, traffic_rate = ?6,
                block_private = ?7, block_bittorrent = ?8, custom_outbounds = ?9, custom_rules = ?10,
                note = ?11, log_connections = ?12
             WHERE id = ?1",
            params![
                id,
                name,
                address,
                input.enabled,
                input.sort,
                input.traffic_rate,
                input.block_private,
                input.block_bittorrent,
                Value::from(input.custom_outbounds.clone()).to_string(),
                Value::from(input.custom_rules.clone()).to_string(),
                input.note.trim(),
                input.log_connections,
            ],
        )
        .map_err(duplicate)?;
    if changed == 0 {
        return Err(not_found("server"));
    }
    Ok(id)
}

fn duplicate(error: rusqlite::Error) -> super::error::ApiError {
    if is_duplicate(&error) {
        return bad("name_taken", "A server with this name already exists");
    }
    error.into()
}

/// Creates a token that lets one server take this node's place. An agent that is already
/// connected keeps working until the token is used.
/// Deletes a server. If it could not be told, it is told when it comes back.
pub fn remove(db: &Connection, id: i64, told: bool, now: i64) -> Result<()> {
    let secret_hash: Option<Option<String>> = db
        .query_row("DELETE FROM nodes WHERE id = ?1 RETURNING secret_hash", [id], |r| r.get(0))
        .optional()?;
    if let Some(Some(hash)) = secret_hash
        && !told
    {
        set_secret(db, &format!("{REMOVED}{hash}"), &now.to_string())?;
    }
    Ok(())
}

pub fn was_removed(db: &Connection, secret_hash: &str) -> Result<bool> {
    Ok(secret(db, &format!("{REMOVED}{secret_hash}"))?.is_some())
}

pub fn new_join_token(db: &Connection, id: i64, now: i64) -> ApiResult<(String, i64)> {
    let token = random_token(24);
    let expires_at = now + JOIN_VALID;
    let changed = db.execute(
        "UPDATE nodes SET join_hash = ?2, join_expires_at = ?3 WHERE id = ?1",
        params![id, hash_token(&token), expires_at],
    )?;
    if changed == 0 {
        return Err(not_found("server"));
    }
    Ok((token, expires_at))
}

/// Safe inside a shell command, whatever the text contains.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The line an admin pastes on a new server.
pub fn install_command(app: &App, token: &str, bbr: bool) -> String {
    let url = format!(
        "{}/install/{token}{}",
        app.settings().agent_url(),
        if bbr { "" } else { "?bbr=0" }
    );
    let trust = match app.certificate() {
        // -k only skips the question who signed the certificate; the pinned key is still checked.
        Some(c) if !c.trusted => {
            format!("k --pinnedpubkey {}", quote(&format!("sha256//{}", c.pin)))
        }
        _ => String::new(),
    };
    format!("curl -fsSL{trust} {} | sh", quote(&url))
}

/// The script behind [`install_command`]. A wrong token yields a script that says so: the shell
/// would only show a bare HTTP error otherwise. `local` is for the panel's own server, which
/// talks to the panel directly.
pub async fn install_script(app: &App, token: &str, bbr: bool, local: bool) -> Result<String> {
    let hash = hash_token(token);
    let ports: Option<Vec<u16>> = app
        .db
        .call(move |db| {
            let id: Option<i64> = db
                .query_row(
                    "SELECT id FROM nodes WHERE join_hash = ?1 AND join_expires_at > ?2",
                    params![hash, now()],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(id) = id else { return Ok(None) };
            let mut q = db.prepare("SELECT port FROM inbounds WHERE node_id = ?1")?;
            Ok(Some(q.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?))
        })
        .await?;
    let Some(ports) = ports else {
        return Ok("echo 'This install command has expired or was already used. \
                   Create a new one in the panel.' >&2; exit 1\n"
            .into());
    };
    let sum = async |arch| match app.programs.read("linux", arch).await {
        Ok((_, sha256)) => sha256,
        Err(_) => String::new(),
    };
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    let (settings, certificate) = (app.settings(), app.certificate());
    // No certificate names 127.0.0.1, so there the key has to identify the panel.
    let trusted = certificate.as_ref().is_none_or(|c| c.trusted && !local);
    let mut script = include_str!("install-node.sh").to_string();
    for (name, value) in [
        ("@URL@", if local { settings.local_agent_url() } else { settings.agent_url() }),
        ("@TOKEN@", token.to_string()),
        ("@PIN@", certificate.map(|c| c.pin).unwrap_or_default()),
        ("@TRUSTED@", trusted.to_string()),
        ("@PORTS@", ports.join(" ")),
        ("@BBR@", bbr.to_string()),
        ("@SUM_X86_64@", sum("x86_64").await),
        ("@SUM_AARCH64@", sum("aarch64").await),
    ] {
        script = script.replace(name, &quote(&value));
    }
    Ok(script)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::db::in_memory;
    use serde_json::json;

    #[test]
    fn hosts_are_names_or_addresses_and_nothing_else() {
        for good in ["203.0.113.5", "2001:db8::1", "node-1.example.com"] {
            assert!(valid_host(good), "{good}");
        }
        for bad in
            ["", "1.2.3.999", "a b.com", "x.com:443", "https://x.com", "-a.com", "x'.com", "host"]
        {
            assert!(!valid_host(bad), "{bad}");
        }
    }

    #[test]
    fn a_node_goes_from_new_to_online_to_offline() {
        let db = in_memory();
        let settings = Settings::default();
        let input = NodeInput { name: "Tokyo".into(), ..Default::default() };
        let id = save(&db, None, &input, 0).unwrap();
        let state = |now| get(&db, &settings, id, now).unwrap().state;
        assert_eq!(state(0), "new");
        db.execute("UPDATE nodes SET secret_hash = 'x', seen_at = 100", []).unwrap();
        assert_eq!((state(110), state(100 + OFFLINE_AFTER)), ("online", "offline"));
        assert_eq!(save(&db, None, &input, 0).unwrap_err().code, "name_taken");
        assert_eq!(save(&db, Some(99), &input, 0).unwrap_err().code, "not_found");
    }

    #[test]
    fn rules_can_only_use_outbounds_that_exist() {
        let input = |outbounds: &[&str], target: &str| NodeInput {
            custom_outbounds: outbounds.iter().map(|t| json!({ "tag": t })).collect(),
            custom_rules: vec![json!({ "domain": ["x.com"], "outboundTag": target })],
            ..Default::default()
        };
        assert!(check_routing(&input(&["warp"], "warp")).is_ok());
        assert!(check_routing(&input(&[], "block")).is_ok());
        for (outbounds, target) in [
            (&["warp"][..], "wrap"),
            (&["direct"], "direct"),
            (&["x", "x"], "x"),
            (&[""], "direct"),
            (&[], "api"),
        ] {
            assert!(check_routing(&input(outbounds, target)).is_err(), "{outbounds:?} {target}");
        }
    }

    #[test]
    fn shell_quoting_survives_quotes() {
        assert_eq!(quote("it's $HOME `x`"), r"'it'\''s $HOME `x`'");
    }
}
