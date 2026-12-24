//! The listeners customers connect to: VLESS + TCP + REALITY, and Hysteria2 over UDP.

use super::{
    db::{is_duplicate, stored_as_text},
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
use std::net::IpAddr;

pub const VISION: &str = "xtls-rprx-vision";
/// Browsers a client can imitate in its first message. The others Xray knows, such as `ios` or
/// `edge`, lack a key exchange that its servers insist on since version 26.9.9.
pub const FINGERPRINTS: &[&str] = &["chrome", "firefox", "safari", "random"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Vless,
    Hysteria2,
}

stored_as_text!(Kind { Vless = "vless", Hysteria2 = "hysteria2" });

#[derive(Debug, Clone, Serialize)]
pub struct Inbound {
    pub id: i64,
    pub node_id: i64,
    pub node_name: String,
    pub protocol: Kind,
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
    #[serde(skip)]
    pub certificate: String,
    #[serde(skip)]
    pub certificate_key: String,
    pub obfs: String,
    pub public_host: String,
    pub public_port: Option<u16>,
    pub up: i64,
    pub down: i64,
}

impl Inbound {
    /// The site this listener passes itself off as.
    pub fn site(&self) -> &str {
        self.server_names.first().map_or("", String::as_str)
    }

    /// What customers read in their app. The two ways to one server have to differ there.
    pub fn title(&self) -> String {
        match (self.remark.as_str(), self.protocol) {
            ("", Kind::Vless) => self.node_name.clone(),
            ("", Kind::Hysteria2) => format!("{} HY2", self.node_name),
            (remark, _) => remark.to_string(),
        }
    }
}

/// Expects all columns of the table and the server's name as `node_name`.
pub fn from_row(r: &Row) -> rusqlite::Result<Inbound> {
    let list = |name: &str| -> rusqlite::Result<Vec<String>> {
        Ok(serde_json::from_str(&r.get::<_, String>(name)?).unwrap_or_default())
    };
    Ok(Inbound {
        id: r.get("id")?,
        node_id: r.get("node_id")?,
        node_name: r.get("node_name")?,
        protocol: r.get("protocol")?,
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
        certificate: r.get("certificate")?,
        certificate_key: r.get("certificate_key")?,
        obfs: r.get("obfs")?,
        public_host: r.get("public_host")?,
        public_port: r.get("public_port")?,
        up: r.get("up")?,
        down: r.get("down")?,
    })
}

const SELECT: &str =
    "SELECT i.*, n.name AS node_name FROM inbounds i JOIN nodes n ON n.id = i.node_id";

pub fn list(db: &Connection) -> Result<Vec<Inbound>> {
    let mut q = db.prepare_cached(&format!(
        "{SELECT} ORDER BY n.sort, n.id, i.protocol = 'hysteria2', i.port"
    ))?;
    Ok(q.query_map([], from_row)?.collect::<rusqlite::Result<_>>()?)
}

/// The listeners a server should have open.
pub fn enabled_on(db: &Connection, node_id: i64) -> Result<Vec<Inbound>> {
    let mut q = db.prepare_cached(&format!(
        "{SELECT} WHERE i.node_id = ?1 AND i.enabled = 1 ORDER BY i.id"
    ))?;
    Ok(q.query_map([node_id], from_row)?.collect::<rusqlite::Result<_>>()?)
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
    /// Only counts for a new inbound: links depend on it.
    pub protocol: Kind,
    pub remark: String,
    pub enabled: bool,
    pub listen: String,
    pub port: u16,
    /// The site to pass off as; empty means [`DEFAULT_DEST`].
    pub dest: String,
    /// For VLESS. Empty means the destination's own name.
    pub server_names: Vec<String>,
    /// For VLESS. Empty means a new key.
    pub private_key: String,
    /// For VLESS, like the next two.
    pub short_ids: Vec<String>,
    pub fingerprint: String,
    pub flow: String,
    /// For Hysteria2: a password that makes packets look like noise; empty for none.
    pub obfs: String,
    /// What customers connect to when it differs from the server itself, e.g. a relay in front.
    pub public_host: String,
    pub public_port: Option<u16>,
    /// Only counts for a new inbound: plans and customers with a choice of inbounds get it if they
    /// have one of these.
    pub like: Vec<i64>,
}

impl Default for InboundInput {
    fn default() -> Self {
        Self {
            node_id: 0,
            protocol: Kind::Vless,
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
            obfs: String::new(),
            public_host: String::new(),
            public_port: None,
            like: vec![],
        }
    }
}

/// What a new server starts with: both ways in, each on port 443.
pub fn defaults(node_id: i64) -> [InboundInput; 2] {
    [Kind::Vless, Kind::Hysteria2].map(|protocol| InboundInput {
        node_id,
        protocol,
        ..Default::default()
    })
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

/// What only one of the protocols has.
#[derive(Default)]
struct Details {
    dest: String,
    server_names: Vec<String>,
    private_key: String,
    public_key: String,
    short_ids: Vec<String>,
    fingerprint: String,
    flow: String,
    certificate: String,
    certificate_key: String,
    obfs: String,
}

fn invalid(message: &str) -> ApiError {
    bad("inbound_invalid", message)
}

fn site(input: &InboundInput) -> ApiResult<(String, u16)> {
    let dest = if input.dest.trim().is_empty() { DEFAULT_DEST } else { &input.dest };
    split_dest(dest)
        .map_err(|e| bad("dest_invalid", format!("The destination site is not usable: {e}")))
}

fn vless(input: &InboundInput) -> ApiResult<Details> {
    let (host, port) = site(input)?;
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
    Ok(Details {
        dest: format!("{host}:{port}"),
        server_names,
        private_key: pair.private,
        public_key: pair.public,
        short_ids,
        fingerprint: input.fingerprint.clone(),
        flow: input.flow.clone(),
        ..Default::default()
    })
}

fn hysteria(input: &InboundInput, before: Option<Inbound>) -> ApiResult<Details> {
    let (host, port) = site(input)?;
    if port != 443 || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return Err(bad("dest_invalid", "For Hysteria2, enter just the name of a website"));
    }
    let obfs = input.obfs.trim();
    let usable = obfs.bytes().all(|b| b.is_ascii_graphic()) && (4..=64).contains(&obfs.len());
    if !obfs.is_empty() && !usable {
        return Err(bad(
            "obfs_invalid",
            "The obfuscation password must be 4 to 64 letters, digits or symbols",
        ));
    }
    // Apps know the server by its certificate. It stays the same even if the site changes, or
    // every link given out so far would stop working.
    let (certificate, certificate_key) = match before {
        Some(b) => (b.certificate, b.certificate_key),
        None => keys::certificate(&host)?,
    };
    Ok(Details {
        dest: format!("{host}:{port}"),
        server_names: vec![host],
        fingerprint: "chrome".into(),
        certificate,
        certificate_key,
        obfs: obfs.into(),
        ..Default::default()
    })
}

/// Saves a new inbound (`id` is none) or changes one.
pub fn save(db: &Connection, id: Option<i64>, input: &InboundInput, now: i64) -> ApiResult<i64> {
    if input.port == 0 || input.public_port == Some(0) {
        return Err(invalid("The port must be between 1 and 65535"));
    }
    let listen = input.listen.trim();
    if !listen.is_empty() && listen.parse::<IpAddr>().is_err() {
        return Err(invalid("The listen address must be an IP address, or empty for all"));
    }
    let public_host = input.public_host.trim().trim_matches(['[', ']']);
    if !public_host.is_empty() && !valid_host(public_host) {
        return Err(invalid("The public address must be a domain or IP address without port"));
    }
    let before = id.map(|id| get(db, id)).transpose()?;
    let protocol = before.as_ref().map_or(input.protocol, |b| b.protocol);
    let details = match protocol {
        Kind::Vless => vless(input)?,
        Kind::Hysteria2 => hysteria(input, before)?,
    };

    let id = match id {
        Some(id) => id,
        None => {
            let id = db
                .execute(
                    "INSERT INTO inbounds (node_id, protocol, port, dest, server_names, private_key, public_key, short_ids, created_at)
                     SELECT id, ?2, ?3, '', '', '', '', '', ?4 FROM nodes WHERE id = ?1",
                    params![input.node_id, protocol, input.port, now],
                )
                .map_err(duplicate)?
                .eq(&1)
                .then(|| db.last_insert_rowid())
                .ok_or_else(|| not_found("server"))?;
            for like in &input.like {
                db.execute(
                    "INSERT OR IGNORE INTO plan_inbounds SELECT plan_id, ?2 FROM plan_inbounds WHERE inbound_id = ?1",
                    [*like, id],
                )?;
                db.execute(
                    "INSERT OR IGNORE INTO user_inbounds SELECT user_id, ?2 FROM user_inbounds WHERE inbound_id = ?1",
                    [*like, id],
                )?;
            }
            id
        }
    };
    db.execute(
        "UPDATE inbounds SET remark = ?2, enabled = ?3, listen = ?4, port = ?5, dest = ?6,
            server_names = ?7, private_key = ?8, public_key = ?9, short_ids = ?10,
            fingerprint = ?11, flow = ?12, public_host = ?13, public_port = ?14,
            certificate = ?15, certificate_key = ?16, obfs = ?17
         WHERE id = ?1",
        params![
            id,
            input.remark.trim(),
            input.enabled,
            listen,
            input.port,
            details.dest,
            serde_json::to_string(&details.server_names).map_err(anyhow::Error::from)?,
            details.private_key,
            details.public_key,
            serde_json::to_string(&details.short_ids).map_err(anyhow::Error::from)?,
            details.fingerprint,
            details.flow,
            public_host,
            input.public_port,
            details.certificate,
            details.certificate_key,
            details.obfs,
        ],
    )
    .map_err(duplicate)?;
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
    fn a_new_inbound_goes_to_those_who_have_the_one_beside_it() {
        let db = in_memory();
        db.execute_batch(
            "INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0);
             INSERT INTO plans (id, name, all_inbounds, created_at) VALUES (1, 'Has it', 0, 0), (2, 'Has not', 0, 0);
             INSERT INTO users (id, name, uuid, sub_token, access, created_at)
             VALUES (1, 'Anna', 'a', 'a', 'custom', 0), (2, 'Ben', 'b', 'b', 'custom', 0);",
        )
        .unwrap();
        let [tcp, udp] = defaults(1);
        let tcp = save(&db, None, &tcp, 0).unwrap();
        db.execute("INSERT INTO plan_inbounds VALUES (1, ?1)", [tcp]).unwrap();
        db.execute("INSERT INTO user_inbounds VALUES (2, ?1)", [tcp]).unwrap();
        let udp = save(&db, None, &InboundInput { like: vec![tcp], ..udp }, 0).unwrap();
        let who = |table: &str| -> Vec<i64> {
            let sql = format!("SELECT * FROM {table} WHERE inbound_id = ?1");
            let mut q = db.prepare(&sql).unwrap();
            q.query_map([udp], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        assert_eq!((who("plan_inbounds"), who("user_inbounds")), (vec![1], vec![2]));
    }

    #[test]
    fn hysteria2_shares_the_port_number_and_keeps_its_certificate() {
        let db = in_memory();
        db.execute("INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0)", []).unwrap();
        let [first, second] = defaults(1).map(|input| save(&db, None, &input, 0).unwrap());
        let (tcp, udp) = (get(&db, first).unwrap(), get(&db, second).unwrap());
        assert_eq!((tcp.protocol, udp.protocol), (Kind::Vless, Kind::Hysteria2));
        assert_eq!((tcp.port, udp.port, udp.site()), (443, 443, "www.apple.com"));
        assert_eq!((tcp.title(), udp.title()), ("A".into(), "A HY2".into()));
        assert!(udp.private_key.is_empty() && tcp.certificate.is_empty());

        // Whatever the form says, a listener does not change its kind.
        let edit = InboundInput {
            protocol: Kind::Vless,
            dest: "www.example.com".into(),
            obfs: "noise".into(),
            port: 8443,
            ..Default::default()
        };
        save(&db, Some(second), &edit, 0).unwrap();
        let after = get(&db, second).unwrap();
        assert_eq!(
            (after.protocol, after.site(), &*after.obfs),
            (Kind::Hysteria2, "www.example.com", "noise")
        );
        assert_eq!(
            (&after.certificate, &after.certificate_key),
            (&udp.certificate, &udp.certificate_key)
        );
        let public = serde_json::to_string(&after).unwrap();
        assert!(!public.contains("PRIVATE KEY"));

        for (input, code) in [
            (InboundInput { port: 8443, ..defaults(1)[1].clone() }, "port_taken"),
            (InboundInput { dest: "1.2.3.4".into(), ..defaults(1)[1].clone() }, "dest_invalid"),
            (InboundInput { dest: "x.com:8443".into(), ..defaults(1)[1].clone() }, "dest_invalid"),
            (InboundInput { obfs: "abc".into(), ..defaults(1)[1].clone() }, "obfs_invalid"),
        ] {
            assert_eq!(save(&db, None, &input, 0).unwrap_err().code, code);
        }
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
