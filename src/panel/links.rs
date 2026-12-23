//! What a customer needs to connect, in the formats their apps understand.

use super::{customers::HAS_ACCESS, settings::Settings};
use anyhow::Result;
use rusqlite::{Connection, named_params};
use serde::Serialize;
use serde_json::{Value, json};
use std::fmt::Write;

/// One server as one customer sees it.
#[derive(Debug, Clone, Serialize)]
pub struct Link {
    pub name: String,
    pub node_id: i64,
    pub inbound_id: i64,
    pub host: String,
    pub port: u16,
    pub uuid: String,
    pub flow: String,
    pub server_name: String,
    pub fingerprint: String,
    pub public_key: String,
    pub short_id: String,
    pub url: String,
}

/// Percent-encodes everything that could mean something else inside a link.
pub fn encode(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

impl Link {
    /// A line of text among the servers: the only way to tell customers something in every app.
    /// It leads nowhere.
    pub fn notice(text: String) -> Self {
        let mut link = Self {
            name: text,
            node_id: 0,
            inbound_id: 0,
            host: "127.0.0.1".into(),
            port: 1,
            uuid: uuid::Uuid::nil().to_string(),
            flow: String::new(),
            server_name: "localhost".into(),
            fingerprint: "chrome".into(),
            // Apps refuse the whole list if a key is not 32 bytes long.
            public_key: "A".repeat(43),
            short_id: String::new(),
            url: String::new(),
        };
        link.url = link.vless();
        link
    }

    pub fn is_notice(&self) -> bool {
        self.inbound_id == 0
    }

    fn vless(&self) -> String {
        let host =
            if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let flow =
            if self.flow.is_empty() { String::new() } else { format!("&flow={}", self.flow) };
        // Current servers refuse apps that leave out the key exchange X25519MLKEM768. Clash apps
        // only use it when the link says so, all others ignore the parameter.
        format!(
            "vless://{}@{host}:{}?type=tcp&encryption=none&security=reality{flow}&sni={}&fp={}&pbk={}&sid={}&spx=%2F\
             &support-x25519mlkem768=true#{}",
            self.uuid,
            self.port,
            encode(&self.server_name),
            encode(&self.fingerprint),
            encode(&self.public_key),
            encode(&self.short_id),
            encode(&self.name),
        )
    }
}

/// Every server a customer may use. Servers that have not joined yet are left out: they would
/// only show up as broken in the customer's app.
pub fn for_customer(db: &Connection, settings: &Settings, user_id: i64) -> Result<Vec<Link>> {
    let mut q = db.prepare_cached(&format!(
        "SELECT i.id, n.id, n.name, i.remark, i.public_host, n.address, n.detected_ip, i.public_port, i.port,
                u.uuid, i.flow, i.server_names, i.fingerprint, i.public_key, i.short_ids
         FROM users u, inbounds i JOIN nodes n ON n.id = i.node_id
         WHERE u.id = :id AND i.enabled = 1 AND n.enabled = 1 AND n.secret_hash IS NOT NULL
            AND {HAS_ACCESS}
         ORDER BY n.sort, n.id, i.port"
    ))?;
    let mut links: Vec<Link> = q
        .query_map(named_params! { ":id": user_id }, |r| {
            let list = |i| -> rusqlite::Result<Vec<String>> {
                Ok(serde_json::from_str(&r.get::<_, String>(i)?).unwrap_or_default())
            };
            let first = |names: [String; 3]| names.into_iter().find(|n| !n.is_empty());
            let (node_name, remark): (String, String) = (r.get(2)?, r.get(3)?);
            let port: u16 = r.get(8)?;
            Ok(Link {
                inbound_id: r.get(0)?,
                node_id: r.get(1)?,
                name: if remark.is_empty() { node_name } else { remark },
                // An agent on the panel's own server is reached at the panel's address.
                host: first([r.get(4)?, r.get(5)?, r.get(6)?])
                    .unwrap_or_else(|| settings.public_host.clone()),
                port: r.get::<_, Option<u16>>(7)?.unwrap_or(port),
                uuid: r.get(9)?,
                flow: r.get(10)?,
                server_name: list(11)?.into_iter().next().unwrap_or_default(),
                fingerprint: r.get(12)?,
                public_key: r.get(13)?,
                short_id: list(14)?.into_iter().next().unwrap_or_default(),
                url: String::new(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    // Apps tell servers apart by name, so names have to be unique.
    for i in 0..links.len() {
        let same = links[..i].iter().filter(|l| l.name == links[i].name).count();
        if same > 0 {
            links[i].name = format!("{} ({})", links[i].name, links[i].port);
        }
        if links[..i].iter().any(|l| l.name == links[i].name) {
            links[i].name = format!("{} #{}", links[i].name, i + 1);
        }
        links[i].url = links[i].vless();
    }
    Ok(links)
}

/// Addresses that stay inside the customer's own network.
const PRIVATE: &[&str] = &[
    "127.0.0.0/8",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "fc00::/7",
    "fe80::/10",
];

/// The names a customer can choose from, and those the app may pick by itself.
fn choices<'a>(links: &'a [Link], auto: &'a str) -> (Vec<&'a str>, Vec<&'a str>) {
    let servers: Vec<&str> =
        links.iter().filter(|l| !l.is_notice()).map(|l| l.name.as_str()).collect();
    let auto = (!servers.is_empty()).then_some(auto);
    (auto.into_iter().chain(links.iter().map(|l| l.name.as_str())).collect(), servers)
}

/// Configuration for Clash Meta (mihomo) and the apps built on it. Values are written as JSON,
/// which is valid YAML and needs no further escaping.
pub fn clash(links: &[Link], title: &str, direct: &[String]) -> String {
    let mut out = String::from(
        "mode: rule\nmixed-port: 7890\nallow-lan: false\nlog-level: warning\nunified-delay: true\nproxies:\n",
    );
    for l in links {
        let mut proxy = json!({
            "name": l.name,
            "type": "vless",
            "server": l.host,
            "port": l.port,
            "uuid": l.uuid,
            "network": "tcp",
            "udp": true,
            "tls": true,
            "servername": l.server_name,
            "client-fingerprint": l.fingerprint,
            // Left to itself, Clash omits the key exchange that current servers insist on.
            "reality-opts": {
                "public-key": l.public_key, "short-id": l.short_id, "support-x25519mlkem768": true,
            },
        });
        if !l.flow.is_empty() {
            proxy["flow"] = l.flow.clone().into();
        }
        let _ = writeln!(out, "  - {proxy}");
    }
    let (choices, servers) = choices(links, "Auto");
    let group = group_name(title, &choices);
    let _ = writeln!(
        out,
        "proxy-groups:\n  - {}",
        json!({ "name": group, "type": "select", "proxies": choices })
    );
    if !servers.is_empty() {
        let test = json!({
            "name": "Auto", "type": "url-test", "proxies": servers,
            "url": "https://www.gstatic.com/generate_204", "interval": 300, "tolerance": 50,
        });
        let _ = writeln!(out, "  - {test}");
    }
    out.push_str("rules:\n");
    for range in PRIVATE {
        let kind = if range.contains(':') { "IP-CIDR6" } else { "IP-CIDR" };
        let _ = writeln!(out, "  - {kind},{range},DIRECT,no-resolve");
    }
    for country in direct {
        if country == "cn" {
            out.push_str("  - GEOSITE,cn,DIRECT\n");
        }
        let _ = writeln!(out, "  - GEOIP,{},DIRECT", country.to_uppercase());
    }
    let _ = writeln!(out, "  - {}", Value::from(format!("MATCH,{group}")));
    out
}

/// A group must not share its name with a server, and a comma would end the name in a rule.
fn group_name(title: &str, names: &[&str]) -> String {
    let title = title.replace(',', " ");
    if names.contains(&title.as_str()) || title.trim().is_empty() {
        return "Proxy group".into();
    }
    title
}

/// Complete configuration for sing-box 1.12 and later. The app names itself when it asks, which
/// tells the version.
pub fn sing_box(links: &[Link], direct: &[String], app: &str) -> Value {
    let (choices, servers) = choices(links, "auto");
    let mut outbounds = vec![json!({ "type": "selector", "tag": "proxy", "outbounds": choices })];
    if !servers.is_empty() {
        outbounds.push(json!({ "type": "urltest", "tag": "auto", "outbounds": servers }));
    }
    for l in links {
        let mut outbound = json!({
            "type": "vless",
            "tag": l.name,
            "server": l.host,
            "server_port": l.port,
            "uuid": l.uuid,
            "packet_encoding": "xudp",
            "tls": {
                "enabled": true,
                "server_name": l.server_name,
                "utls": { "enabled": true, "fingerprint": l.fingerprint },
                "reality": { "enabled": true, "public_key": l.public_key, "short_id": l.short_id },
            },
        });
        if !l.flow.is_empty() {
            outbound["flow"] = l.flow.clone().into();
        }
        outbounds.push(outbound);
    }
    outbounds.push(json!({ "type": "direct", "tag": "direct" }));

    let mut rules = vec![
        json!({ "action": "sniff" }),
        json!({ "protocol": "dns", "action": "hijack-dns" }),
        json!({ "ip_is_private": true, "outbound": "direct" }),
    ];
    let mut rule_sets = vec![];
    let mut dns_rules = vec![];
    for country in direct {
        let base = "https://raw.githubusercontent.com/SagerNet";
        let ip_set = format!("geoip-{country}");
        let mut sets = vec![(ip_set.clone(), format!("{base}/sing-geoip/rule-set/{ip_set}.srs"))];
        if country == "cn" {
            let site = "geosite-cn".to_string();
            sets.push((site.clone(), format!("{base}/sing-geosite/rule-set/{site}.srs")));
            dns_rules.push(json!({ "rule_set": site, "server": "local" }));
        }
        let tags: Vec<&String> = sets.iter().map(|(tag, _)| tag).collect();
        rules.push(json!({ "rule_set": tags, "outbound": "direct" }));
        for (tag, url) in &sets {
            let mut set = json!({ "type": "remote", "tag": tag, "format": "binary", "url": url });
            if sing_box_version(app) >= Some((1, 14)) {
                set["http_client"] = json!({ "detour": "proxy" });
            } else {
                // Unknown to 1.16 and later.
                set["download_detour"] = "proxy".into();
            }
            rule_sets.push(set);
        }
    }
    json!({
        "log": { "level": "warn" },
        "dns": {
            "servers": [
                { "type": "https", "tag": "remote", "server": "1.1.1.1", "detour": "proxy" },
                { "type": "local", "tag": "local" },
            ],
            "rules": dns_rules,
            "final": "remote",
            // Told about an IPv6 address, apps use it, and fail where the network has none.
            "strategy": "ipv4_only",
        },
        "inbounds": [{
            "type": "tun",
            "tag": "tun-in",
            "address": ["172.19.0.1/30", "fdfe:dcba:9876::1/126"],
            "auto_route": true,
            "strict_route": true,
        }],
        "outbounds": outbounds,
        "route": {
            "rules": rules,
            "rule_set": rule_sets,
            "final": "proxy",
            "auto_detect_interface": true,
            "default_domain_resolver": "local",
        },
        "experimental": { "cache_file": { "enabled": true } },
    })
}

/// `(1, 14)` for `SFA/1.14.0 (Build 1; sing-box 1.14.0)`.
fn sing_box_version(app: &str) -> Option<(u32, u32)> {
    let (_, version) = app.rsplit_once("sing-box")?;
    let mut numbers = version
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .split(|c: char| !c.is_ascii_digit())
        .map(str::parse);
    Some((numbers.next()?.ok()?, numbers.next()?.ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::{
        customers::{self, CustomerInput},
        db::in_memory,
        inbounds::{self, InboundInput},
    };
    use chrono::FixedOffset;

    fn setup() -> (Connection, i64) {
        let db = in_memory();
        db.execute_batch(
            "INSERT INTO nodes (id, name, address, detected_ip, secret_hash, created_at) VALUES
                (1, '东京 Tokyo', '', '203.0.113.5', 'a', 0),
                (2, 'Paris', 'fr.example.com', '203.0.113.6', 'b', 0),
                (3, 'Not installed', '203.0.113.7', '', NULL, 0),
                (4, 'Panel', '', '', 'd', 0);",
        )
        .unwrap();
        for (node_id, port, remark) in
            [(1, 443, ""), (1, 8443, ""), (2, 443, ""), (3, 443, ""), (4, 443, "")]
        {
            let input = InboundInput { node_id, port, remark: remark.into(), ..Default::default() };
            inbounds::save(&db, None, &input, 0).unwrap();
        }
        let input = CustomerInput { name: "Anna".into(), ..Default::default() };
        let id = customers::create(&db, &input, 0, FixedOffset::east_opt(0).unwrap()).unwrap();
        (db, id)
    }

    fn settings() -> Settings {
        Settings { public_host: "2001:db8::1".into(), ..Default::default() }
    }

    #[test]
    fn links_cover_every_installed_server_with_unique_names() {
        let (db, id) = setup();
        let links = for_customer(&db, &settings(), id).unwrap();
        let names: Vec<_> = links.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["东京 Tokyo", "东京 Tokyo (8443)", "Paris", "Panel"]);
        let hosts: Vec<_> = links.iter().map(|l| l.host.as_str()).collect();
        assert_eq!(hosts, ["203.0.113.5", "203.0.113.5", "fr.example.com", "2001:db8::1"]);
        assert!(links[3].url.contains("@[2001:db8::1]:443?"), "{}", links[3].url);
        let url = &links[0].url;
        assert!(
            url.starts_with("vless://") && url.ends_with("#%E4%B8%9C%E4%BA%AC%20Tokyo"),
            "{url}"
        );
        for part in [
            "security=reality",
            "flow=xtls-rprx-vision",
            "sni=www.apple.com",
            "fp=chrome",
            "type=tcp",
        ] {
            assert!(url.contains(part), "{part} in {url}");
        }
    }

    #[test]
    fn clash_groups_never_clash_with_server_names() {
        assert_eq!(group_name("My VPN", &["Tokyo"]), "My VPN");
        assert_eq!(group_name("Tokyo", &["Tokyo"]), "Proxy group");
        assert_eq!(group_name("a,b", &[]), "a b");
    }

    #[test]
    fn apps_show_a_notice_but_never_use_it_by_themselves() {
        let (db, id) = setup();
        let mut links = for_customer(&db, &settings(), id).unwrap();
        links.push(Link::notice("5 GB left".into()));

        let profile = sing_box(&links, &[], "");
        let [choice, auto] = [0, 1].map(|i| profile["outbounds"][i]["outbounds"].to_string());
        assert!(choice.contains("5 GB left") && !auto.contains("5 GB left"), "{choice} {auto}");
        let yaml = clash(&links, "x", &[]);
        let group = |kind: &str| yaml.lines().find(|l| l.contains(kind)).unwrap();
        assert!(
            group(r#""select""#).contains("5 GB left")
                && !group(r#""url-test""#).contains("5 GB left")
        );

        // Alone, there is nothing to pick from: an empty group would keep the apps from starting.
        let alone = &links[links.len() - 1..];
        let profile = sing_box(alone, &[], "");
        assert_eq!(profile["outbounds"][0]["outbounds"], json!(["5 GB left"]));
        assert!(
            !profile.to_string().contains("urltest") && !clash(alone, "x", &[]).contains("Auto")
        );
    }

    #[test]
    fn sing_box_gets_what_its_version_understands() {
        for (app, version) in [
            ("SFA/1.14.0 (Build 1; sing-box 1.14.0)", Some((1, 14))),
            ("SFI/1.12.3 (Build 5; sing-box 1.12.3-beta.1; language en)", Some((1, 12))),
            ("sing-box/2.0", Some((2, 0))),
            ("sing-box unknown", None),
            ("Mozilla/5.0", None),
        ] {
            assert_eq!(sing_box_version(app), version, "{app}");
            let set = &sing_box(&[], &["ir".into()], app)["route"]["rule_set"][0];
            assert_eq!(set["http_client"].is_object(), version >= Some((1, 14)), "{set}");
            assert_eq!(set["download_detour"].is_string(), version < Some((1, 14)), "{set}");
        }
    }
}
