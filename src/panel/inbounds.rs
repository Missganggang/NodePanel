//! VLESS + TCP + REALITY listeners.

use super::{
    db::is_duplicate,
    error::{ApiError, ApiResult, bad, not_found},
    nodes::valid_host,
};
use crate::{
    target::{DEFAULT_DEST, split_dest},
    xray::keys,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

pub const VISION: &str = "xtls-rprx-vision";
/// Browsers a client can imitate in its first message. The others Xray knows, such as `ios` or
/// `edge`, lack a key exchange that its servers insist on since version 26.9.9.
pub const FINGERPRINTS: &[&str] = &["chrome", "firefox", "safari", "random"];

#[derive(Debug, Clone, Serialize)]
pub struct Inbound {
    pub id: i64,
    pub node_id: i64,
    pub node_name: String,
    pub remark: String,
    pub enabled: bool,
    pub listen: String,
    pub port: u16,
    pub dest: String,
    pub server_names: Vec<String>,
    pub private_key: String,
    pub public_key: String,
    pub short_ids: Vec<String>,
    pub fingerprint: String,
    pub flow: String,
    pub public_host: String,
    pub public_port: Option<u16>,
    pub up: i64,
    pub down: i64,
}

fn from_row(r: &Row) -> rusqlite::Result<Inbound> {
    let list = |name: &str| -> rusqlite::Result<Vec<String>> {
        Ok(serde_json::from_str(&r.get::<_, String>(name)?).unwrap_or_default())
    };
    Ok(Inbound {
        id: r.get("id")?,
        node_id: r.get("node_id")?,
        node_name: r.get("node_name")?,
        remark: r.get("remark")?,
        enabled: r.get("enabled")?,
        listen: r.get("listen")?,
        port: r.get("port")?,
        dest: r.get("dest")?,
        server_names: list("server_names")?,
        private_key: r.get("private_key")?,
        public_key: r.get("public_key")?,
        short_ids: list("short_ids")?,
        fingerprint: r.get("fingerprint")?,
        flow: r.get("flow")?,
        public_host: r.get("public_host")?,
        public_port: r.get("public_port")?,
        up: r.get("up")?,
        down: r.get("down")?,
    })
}

const SELECT: &str =
    "SELECT i.*, n.name AS node_name FROM inbounds i JOIN nodes n ON n.id = i.node_id";

pub fn list(db: &Connection) -> Result<Vec<Inbound>> {
    let mut q = db.prepare_cached(&format!("{SELECT} ORDER BY n.sort, n.id, i.port"))?;
    Ok(q.query_map([], from_row)?.collect::<rusqlite::Result<_>>()?)
}

pub fn get(db: &Connection, id: i64) -> ApiResult<Inbound> {
    db.query_row(&format!("{SELECT} WHERE i.id = ?1"), [id], from_row)
        .optional()?
        .ok_or_else(|| not_found("inbound"))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InboundInput {
    pub node_id: i64,
    pub remark: String,
    pub enabled: bool,
    pub listen: String,
    pub port: u16,
    /// REALITY destination site; empty means [`DEFAULT_DEST`].
    pub dest: String,
    /// Empty means the destination's own name.
    pub server_names: Vec<String>,
    /// Empty means a new key.
    pub private_key: String,
    pub short_ids: Vec<String>,
    pub fingerprint: String,
    pub flow: String,
    /// What customers connect to when it differs from the server itself, e.g. a relay in front.
    pub public_host: String,
    pub public_port: Option<u16>,
}

impl Default for InboundInput {
    fn default() -> Self {
        Self {
            node_id: 0,
            remark: String::new(),
            enabled: true,
            listen: String::new(),
            port: 443,
            dest: String::new(),
            server_names: vec![],
            private_key: String::new(),
            short_ids: vec![],
            fingerprint: "chrome".into(),
            flow: VISION.into(),
            public_host: String::new(),
            public_port: None,
        }
    }
}

fn clean(list: &[String]) -> Vec<String> {
    let mut result: Vec<String> = vec![];
    for item in list {
        let item = item.trim().to_lowercase();
        if !item.is_empty() && !result.contains(&item) {
            result.push(item);
        }
    }
    result
}

/// Saves a new inbound (`id` is none) or changes one.
pub fn save(db: &Connection, id: Option<i64>, input: &InboundInput, now: i64) -> ApiResult<i64> {
    let invalid = |message: &str| bad("inbound_invalid", message);
    if input.port == 0 || input.public_port == Some(0) {
        return Err(invalid("The port must be between 1 and 65535"));
    }
    let listen = input.listen.trim();
    if !listen.is_empty() && listen.parse::<std::net::IpAddr>().is_err() {
        return Err(invalid("The listen address must be an IP address, or empty for all"));
    }
    let public_host = input.public_host.trim().trim_matches(['[', ']']);
    if !public_host.is_empty() && !valid_host(public_host) {
        return Err(invalid("The public address must be a domain or IP address without port"));
    }
    let dest = if input.dest.trim().is_empty() { DEFAULT_DEST } else { &input.dest };
    let (host, port) = split_dest(dest)
        .map_err(|e| bad("dest_invalid", format!("The destination site is not usable: {e}")))?;
    let mut server_names = clean(&input.server_names);
    if server_names.is_empty() {
        server_names.push(host.trim_matches(['[', ']']).to_string());
    }
    if let Some(name) = server_names.iter().find(|n| !valid_host(n)) {
        return Err(invalid(&format!("{name:?} is not a valid server name")));
    }
    let mut short_ids = clean(&input.short_ids);
    if short_ids.is_empty() {
        short_ids.push(keys::short_id());
    }
    if let Some(short) = short_ids.iter().find(|s| !keys::valid_short_id(s)) {
        return Err(invalid(&format!(
            "The short id {short:?} must be up to 16 hexadecimal digits, and an even number of them"
        )));
    }
    if !FINGERPRINTS.contains(&input.fingerprint.as_str()) {
        return Err(invalid("Unknown browser fingerprint"));
    }
    if !["", VISION].contains(&input.flow.as_str()) {
        return Err(invalid("Unknown flow"));
    }
    let pair = if input.private_key.trim().is_empty() {
        keys::generate()
    } else {
        keys::from_private(&input.private_key).map_err(|e| bad("key_invalid", e.to_string()))?
    };

    let id = match id {
        Some(id) => id,
        None => {
            db.execute(
                "INSERT INTO inbounds (node_id, port, dest, server_names, private_key, public_key, short_ids, created_at)
                 SELECT id, ?2, '', '', '', '', '', ?3 FROM nodes WHERE id = ?1",
                params![input.node_id, input.port, now],
            )
            .map_err(duplicate)?
            .eq(&1)
            .then(|| db.last_insert_rowid())
            .ok_or_else(|| not_found("server"))?
        }
    };
    let changed = db
        .execute(
            "UPDATE inbounds SET remark = ?2, enabled = ?3, listen = ?4, port = ?5, dest = ?6,
                server_names = ?7, private_key = ?8, public_key = ?9, short_ids = ?10,
                fingerprint = ?11, flow = ?12, public_host = ?13, public_port = ?14
             WHERE id = ?1",
            params![
                id,
                input.remark.trim(),
                input.enabled,
                listen,
                input.port,
                format!("{host}:{port}"),
                serde_json::to_string(&server_names).map_err(anyhow::Error::from)?,
                pair.private,
                pair.public,
                serde_json::to_string(&short_ids).map_err(anyhow::Error::from)?,
                input.fingerprint,
                input.flow,
                public_host,
                input.public_port,
            ],
        )
        .map_err(duplicate)?;
    if changed == 0 {
        return Err(not_found("inbound"));
    }
    Ok(id)
}

fn duplicate(error: rusqlite::Error) -> ApiError {
    if is_duplicate(&error) {
        return bad("port_taken", "This server already has an inbound on this port");
    }
    error.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::db::in_memory;

    #[test]
    fn a_blank_form_becomes_a_working_inbound_with_apple_as_destination() {
        let db = in_memory();
        db.execute("INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0)", []).unwrap();
        let input = InboundInput { node_id: 1, ..Default::default() };
        let id = save(&db, None, &input, 0).unwrap();
        let i = get(&db, id).unwrap();
        assert_eq!((i.port, i.dest.as_str()), (443, "www.apple.com:443"));
        assert_eq!(i.server_names, ["www.apple.com"]);
        assert_eq!((i.short_ids.len(), i.flow.as_str()), (1, VISION));
        assert_eq!(keys::from_private(&i.private_key).unwrap().public, i.public_key);

        assert_eq!(save(&db, None, &input, 0).unwrap_err().code, "port_taken");
        let elsewhere = InboundInput { node_id: 9, ..Default::default() };
        assert_eq!(save(&db, None, &elsewhere, 0).unwrap_err().code, "not_found");
    }

    #[test]
    fn names_follow_the_destination_and_the_key_survives_an_edit() {
        let db = in_memory();
        db.execute("INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0)", []).unwrap();
        let input =
            InboundInput { node_id: 1, dest: "Example.com:8443".into(), ..Default::default() };
        let id = save(&db, None, &input, 0).unwrap();
        let before = get(&db, id).unwrap();
        assert_eq!(
            (before.dest.as_str(), before.server_names[0].as_str()),
            ("example.com:8443", "example.com")
        );
        let edit = InboundInput { port: 8443, private_key: before.private_key.clone(), ..input };
        save(&db, Some(id), &edit, 0).unwrap();
        assert_eq!(get(&db, id).unwrap().public_key, before.public_key);
    }

    #[test]
    fn values_xray_would_choke_on_are_refused() {
        let db = in_memory();
        db.execute("INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0)", []).unwrap();
        let ok = || InboundInput { node_id: 1, ..Default::default() };
        for (input, code) in [
            (InboundInput { port: 0, ..ok() }, "inbound_invalid"),
            (InboundInput { dest: "https://x.com/".into(), ..ok() }, "dest_invalid"),
            (InboundInput { short_ids: vec!["abc".into()], ..ok() }, "inbound_invalid"),
            (InboundInput { private_key: "nope".into(), ..ok() }, "key_invalid"),
            (InboundInput { flow: "other".into(), ..ok() }, "inbound_invalid"),
            (InboundInput { listen: "eth0".into(), ..ok() }, "inbound_invalid"),
        ] {
            assert_eq!(save(&db, None, &input, 0).unwrap_err().code, code);
        }
    }
}
