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
    xray::{config, exits},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::IpAddr;

/// A node counts as offline after missing three reports.
pub const OFFLINE_AFTER: i64 = REPORT_INTERVAL_SECS as i64 * 3 + 5;
/// How long a machine goes on after another one has taken its place. Customers whose apps still
/// know the old address need some time to find the new one.
const PREVIOUS_GOES_ON: i64 = 7 * 86400;
/// Where the secrets of machines are kept that do not know yet that they are no longer needed.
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
    /// The address a domain of this server has to lead to; empty while nobody knows it.
    pub ip: String,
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
    pub status: Option<Report>,
    pub inbounds: i64,
    pub traffic_today: i64,
    pub traffic_month: i64,
    pub previous: Option<Previous>,
}

/// The machine that was this server before and still serves customers.
#[derive(Debug, Serialize)]
pub struct Previous {
    pub ip: String,
    pub until: i64,
    pub seen_at: Option<i64>,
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
    let is_ip = |text: &&str| text.parse::<IpAddr>().is_ok();
    let ip = [detected_ip.as_str(), own].into_iter().find(is_ip).unwrap_or_default().to_string();
    Ok(Node {
        ip,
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
        status: r
            .get::<_, Option<String>>("status")?
            .and_then(|text| serde_json::from_str(&text).ok()),
        inbounds: r.get("inbounds")?,
        traffic_today: r.get("traffic_today")?,
        traffic_month: r.get("traffic_month")?,
        previous: match r.get("prev_until")? {
            Some(until) => {
                let ip: String = r.get("prev_ip")?;
                let ip = if ip.is_empty() { settings.public_host.clone() } else { ip };
                Some(Previous { ip, until, seen_at: r.get("prev_seen_at")? })
            }
            None => None,
        },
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
            tag if tag.starts_with(exits::PREFIX) => {
                return invalid(format!("Tags that begin with \"{}\" are reserved", exits::PREFIX));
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

/// Deletes a server. A machine that could not be told is told when it comes back.
pub fn remove(db: &Connection, id: i64, told: bool, now: i64) -> Result<()> {
    retire(db, id, now)?;
    let secret_hash: Option<Option<String>> = db
        .query_row("DELETE FROM nodes WHERE id = ?1 RETURNING secret_hash", [id], |r| r.get(0))
        .optional()?;
    match secret_hash.flatten() {
        Some(hash) if !told => dismiss(db, &hash, now),
        _ => Ok(()),
    }
}

/// From now on a machine hears that it is no longer needed, stops and forgets the panel.
fn dismiss(db: &Connection, secret_hash: &str, now: i64) -> Result<()> {
    set_secret(db, &format!("{REMOVED}{secret_hash}"), &now.to_string())
}

pub fn was_removed(db: &Connection, secret_hash: &str) -> Result<bool> {
    Ok(secret(db, &format!("{REMOVED}{secret_hash}"))?.is_some())
}

/// Ends the time of the machine that was this server before.
pub fn retire(db: &Connection, id: i64, now: i64) -> Result<()> {
    let hash: Option<Option<String>> = db
        .query_row("SELECT prev_secret_hash FROM nodes WHERE id = ?1", [id], |r| r.get(0))
        .optional()?;
    if let Some(hash) = hash.flatten() {
        dismiss(db, &hash, now)?;
    }
    db.execute(
        "UPDATE nodes SET prev_secret_hash = NULL, prev_until = NULL, prev_ip = '', prev_batch = NULL,
            prev_seen_at = NULL
         WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// The same for all whose time is up. A machine that the domain in customers' links still leads to
/// gets another day each time: without it nobody would reach the server.
pub fn retire_due(db: &Connection, needed: &[i64], now: i64) -> Result<()> {
    let ids: Vec<i64> = db
        .prepare_cached("SELECT id FROM nodes WHERE prev_until <= ?1")?
        .query_map([now], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        if needed.contains(&id) {
            db.execute("UPDATE nodes SET prev_until = ?2 WHERE id = ?1", [id, now + 86400])?;
        } else {
            retire(db, id, now)?;
        }
    }
    Ok(())
}

/// The token in a server's install command. It stays the same until an admin wants another one, so
/// the command also works on the machine that takes over some day.
pub fn install_token(db: &Connection, id: i64, renew: bool) -> ApiResult<String> {
    let known: Option<String> = db
        .query_row("SELECT install_token FROM nodes WHERE id = ?1", [id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| not_found("server"))?;
    if let Some(token) = known.filter(|_| !renew) {
        return Ok(token);
    }
    let token = random_token(24);
    db.execute(
        "UPDATE nodes SET install_token = ?2, join_hash = ?3, join_expires_at = NULL WHERE id = ?1",
        params![id, token, hash_token(&token)],
    )?;
    Ok(token)
}

/// The server a token is for. Those from the first version of the panel work once, for a day.
fn invited(db: &Connection, token: &str, now: i64) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT id FROM nodes WHERE join_hash = ?1 AND (join_expires_at IS NULL OR join_expires_at > ?2)",
            params![hash_token(token), now],
            |r| r.get(0),
        )
        .optional()?)
}

/// A machine on which somebody ran an install command.
#[derive(Debug, Clone, Default)]
pub struct Machine {
    pub secret_hash: String,
    /// The hash of the secret it had until now, if it was a server already.
    pub before: Option<String>,
    pub ip: String,
}

/// A machine that has become a server of the panel.
#[derive(Debug, PartialEq)]
pub struct Joined {
    pub id: i64,
    pub name: String,
    /// The address of the machine whose place it took.
    pub instead_of: Option<String>,
}

/// Makes a machine the server that a token is for. If there is one already, that goes on beside it
/// for a while, unless it is the same.
pub fn join(
    db: &mut Connection,
    token: &str,
    machine: &Machine,
    now: i64,
) -> Result<Option<Joined>> {
    let tx = db.transaction()?;
    let Some(id) = invited(&tx, token, now)? else { return Ok(None) };
    let (name, before, before_ip, seen_at): (String, Option<String>, String, Option<i64>) = tx
        .query_row(
            "SELECT name, secret_hash, detected_ip, seen_at FROM nodes WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    // The same machine may show up with another address, for example its IPv6 one. It may also have
    // lost its secret, after its system was installed anew, but then nobody has heard from it for
    // a while. Otherwise there are two machines behind one address.
    let silent = seen_at.is_none_or(|at| now - at >= OFFLINE_AFTER);
    let other = before != machine.before && (before_ip != machine.ip || !silent);
    if let Some(before) = &before {
        retire(&tx, id, now)?;
        if other {
            tx.execute(
                "UPDATE nodes SET prev_secret_hash = secret_hash, prev_until = ?2, prev_ip = detected_ip,
                    prev_batch = last_batch, prev_seen_at = seen_at
                 WHERE id = ?1",
                params![id, now + PREVIOUS_GOES_ON],
            )?;
        } else {
            dismiss(&tx, before, now)?;
        }
    }
    tx.execute(
        "UPDATE nodes SET secret_hash = ?2, detected_ip = ?3, last_batch = NULL, seen_at = NULL,
            status = NULL, join_hash = CASE WHEN join_expires_at IS NULL THEN join_hash END,
            join_expires_at = NULL
         WHERE id = ?1",
        params![id, machine.secret_hash, machine.ip],
    )?;
    tx.commit()?;
    Ok(Some(Joined { id, name, instead_of: before.filter(|_| other).map(|_| before_ip) }))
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
    let given = token.to_string();
    let ports: Option<Vec<String>> = app
        .db
        .call(move |db| {
            let Some(id) = invited(db, &given, now())? else { return Ok(None) };
            let mut q = db.prepare(
                "SELECT port || CASE protocol WHEN 'hysteria2' THEN '/udp' ELSE '/tcp' END
                 FROM inbounds WHERE node_id = ?1 ORDER BY 1",
            )?;
            Ok(Some(q.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?))
        })
        .await?;
    let Some(ports) = ports else {
        return Ok("echo 'This install command is no longer valid. \
                   Copy the current one from the panel.' >&2; exit 1\n"
            .into());
    };
    let sum = async |arch| match app.programs.read("linux", arch).await {
        Ok((_, sha256)) => sha256,
        Err(_) => String::new(),
    };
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

    fn machine(secret_hash: &str, ip: &str) -> Machine {
        Machine { secret_hash: secret_hash.into(), before: None, ip: ip.into() }
    }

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
    fn the_same_command_brings_in_the_next_machine_while_the_last_one_goes_on() {
        let mut db = in_memory();
        let settings = Settings::default();
        let input = NodeInput { name: "Tokyo".into(), ..Default::default() };
        let id = save(&db, None, &input, 0).unwrap();
        let token = install_token(&db, id, false).unwrap();
        assert_eq!(install_token(&db, id, false).unwrap(), token);
        assert_eq!(join(&mut db, "wrong", &machine("x", "1.1.1.1"), 0).unwrap(), None);

        let joined = |instead_of: Option<&str>| {
            Some(Joined { id, name: "Tokyo".into(), instead_of: instead_of.map(String::from) })
        };
        assert_eq!(join(&mut db, &token, &machine("first", "1.1.1.1"), 0).unwrap(), joined(None));
        assert!(get(&db, &settings, id, 0).unwrap().previous.is_none());
        // Installed again on the same machine: the secret from before is worth nothing any more.
        assert_eq!(join(&mut db, &token, &machine("again", "1.1.1.1"), 10).unwrap(), joined(None));
        assert!(was_removed(&db, "first").unwrap());
        // It may also come back with another address.
        for (before, secret, ip) in [("again", "v6", "2001:db8::1"), ("v6", "v4", "1.1.1.1")] {
            let known = Machine { before: Some(before.into()), ..machine(secret, ip) };
            assert_eq!(join(&mut db, &token, &known, 15).unwrap(), joined(None));
        }

        // A new machine takes over, then yet another one.
        let first_move = join(&mut db, &token, &machine("second", "2.2.2.2"), 20).unwrap();
        assert_eq!(first_move, joined(Some("1.1.1.1")));
        assert!(!was_removed(&db, "v4").unwrap());
        assert_eq!(get(&db, &settings, id, 20).unwrap().previous.unwrap().ip, "1.1.1.1");
        let second_move = join(&mut db, &token, &machine("third", "3.3.3.3"), 30).unwrap();
        assert_eq!(second_move, joined(Some("2.2.2.2")));
        assert!(was_removed(&db, "v4").unwrap() && !was_removed(&db, "second").unwrap());
        let end = 30 + PREVIOUS_GOES_ON;
        retire_due(&db, &[], end - 1).unwrap();
        // The domain still leads to the old machine.
        retire_due(&db, &[id], end).unwrap();
        retire_due(&db, &[], end + 1).unwrap();
        assert!(!was_removed(&db, "second").unwrap());
        retire_due(&db, &[], end + 86400).unwrap();
        assert!(was_removed(&db, "second").unwrap());
        assert!(get(&db, &settings, id, 0).unwrap().previous.is_none());

        // An admin can put an end to a command that got into the wrong hands.
        let renewed = install_token(&db, id, true).unwrap();
        assert_eq!(join(&mut db, &token, &machine("x", "4.4.4.4"), 40).unwrap(), None);
        assert!(join(&mut db, &renewed, &machine("y", "5.5.5.5"), 40).unwrap().is_some());
        remove(&db, id, false, 50).unwrap();
        assert!(was_removed(&db, "third").unwrap() && was_removed(&db, "y").unwrap());
    }

    #[test]
    fn two_machines_behind_one_address_are_told_apart() {
        let mut db = in_memory();
        let input = NodeInput { name: "Tokyo".into(), ..Default::default() };
        let id = save(&db, None, &input, 0).unwrap();
        let token = install_token(&db, id, false).unwrap();
        join(&mut db, &token, &machine("first", "1.1.1.1"), 0).unwrap().unwrap();
        db.execute("UPDATE nodes SET seen_at = 100", []).unwrap();
        let moved = join(&mut db, &token, &machine("second", "1.1.1.1"), 110).unwrap().unwrap();
        assert_eq!(moved.instead_of.as_deref(), Some("1.1.1.1"));
        assert!(!was_removed(&db, "first").unwrap(), "customers are still there");

        // One that has been silent was installed anew.
        db.execute("UPDATE nodes SET seen_at = 120", []).unwrap();
        let at = 120 + OFFLINE_AFTER;
        let again = join(&mut db, &token, &machine("third", "1.1.1.1"), at).unwrap().unwrap();
        assert_eq!(again.instead_of, None);
        assert!(was_removed(&db, "second").unwrap());
    }

    #[test]
    fn commands_from_the_first_version_still_work_once() {
        let mut db = in_memory();
        db.execute(
            "INSERT INTO nodes (id, name, join_hash, join_expires_at, created_at) VALUES (1, 'A', ?1, 100, 0)",
            [hash_token("old")],
        )
        .unwrap();
        assert_eq!(join(&mut db, "old", &machine("a", ""), 100).unwrap(), None);
        assert!(join(&mut db, "old", &machine("a", ""), 99).unwrap().is_some());
        assert_eq!(join(&mut db, "old", &machine("b", ""), 99).unwrap(), None);
        assert!(!install_token(&db, 1, false).unwrap().is_empty());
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
            (&["exit-1"], "exit-1"),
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
