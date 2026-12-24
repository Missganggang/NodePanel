//! What a customer needs to connect, in the formats their apps understand.

use super::{
    customers::HAS_ACCESS,
    exits::{self, OpenLink},
    inbounds::{self, Kind},
    settings::Settings,
};
use crate::xray::keys;
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, named_params};
use serde::Serialize;
use serde_json::{Value, json};
use std::fmt::Write;
use uuid::Uuid;

/// One way for one customer: into a server, and out of it by the server itself or by an exit.
#[derive(Debug, Clone, Serialize)]
pub struct Link {
    pub name: String,
    pub node_id: i64,
    pub inbound_id: i64,
    pub protocol: Kind,
    /// Which of the customer's links through this server; see [`exits`].
    pub slot: i64,
    pub exit_id: Option<i64>,
    pub host: String,
    pub port: u16,
    pub url: String,
    #[serde(skip)]
    pub uuid: String,
    #[serde(skip)]
    pub site: String,
    #[serde(skip)]
    pub kind: Details,
}

/// What an app has to know for one of the protocols.
#[derive(Debug, Clone)]
pub enum Details {
    Vless { flow: String, fingerprint: String, public_key: String, short_id: String },
    Hysteria2 { certificate: String, obfs: String },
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
            protocol: Kind::Vless,
            slot: 1,
            exit_id: None,
            host: "127.0.0.1".into(),
            port: 1,
            url: String::new(),
            uuid: Uuid::nil().to_string(),
            site: "localhost".into(),
            kind: Details::Vless {
                flow: String::new(),
                fingerprint: "chrome".into(),
                // Apps refuse the whole list if a key is not 32 bytes long.
                public_key: "A".repeat(43),
                short_id: String::new(),
            },
        };
        link.url = link.address();
        link
    }

    pub fn is_notice(&self) -> bool {
        self.inbound_id == 0
    }

    fn address(&self) -> String {
        let host =
            if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let (uuid, port, site) = (&self.uuid, self.port, encode(&self.site));
        let name = encode(&self.name);
        match &self.kind {
            Details::Vless { flow, fingerprint, public_key, short_id } => {
                let flow = if flow.is_empty() { String::new() } else { format!("&flow={flow}") };
                // Current servers refuse apps that leave out the key exchange X25519MLKEM768.
                // Clash apps only use it when the link says so, all others ignore the parameter.
                format!(
                    "vless://{uuid}@{host}:{port}?type=tcp&encryption=none&security=reality{flow}&sni={site}\
                     &fp={}&pbk={}&sid={}&spx=%2F&support-x25519mlkem768=true#{name}",
                    encode(fingerprint),
                    encode(public_key),
                    encode(short_id),
                )
            }
            Details::Hysteria2 { certificate, obfs } => {
                // Nobody vouches for the certificate, so apps have to compare it.
                let pin = keys::fingerprint(certificate).unwrap_or_default();
                let obfs = match obfs.as_str() {
                    "" => String::new(),
                    password => format!("&obfs=salamander&obfs-password={}", encode(password)),
                };
                format!(
                    "hysteria2://{uuid}@{host}:{port}/?sni={site}&insecure=1&pinSHA256={pin}{obfs}#{name}"
                )
            }
        }
    }
}

/// Every way a customer may use. Servers that have not joined yet are left out, and so is what
/// leads to an exit that is switched off: they would only show up as broken in the app.
pub fn for_customer(db: &Connection, settings: &Settings, user_id: i64) -> Result<Vec<Link>> {
    let id: Option<String> = db
        .prepare_cached("SELECT uuid FROM users WHERE id = ?1")?
        .query_row([user_id], |r| r.get(0))
        .optional()?;
    let Some(id) = id else { return Ok(vec![]) };
    let id: Uuid = id.parse().context("unreadable id")?;
    let mut q = db.prepare_cached(&format!(
        "SELECT i.*, n.name AS node_name, n.address, n.detected_ip
         FROM users u, inbounds i JOIN nodes n ON n.id = i.node_id
         WHERE u.id = :id AND i.enabled = 1 AND n.enabled = 1 AND n.secret_hash IS NOT NULL
            AND {HAS_ACCESS}
         ORDER BY n.sort, n.id, i.protocol = 'hysteria2', i.port"
    ))?;
    let servers: Vec<_> = q
        .query_map(named_params! { ":id": user_id }, |r| {
            let names: [String; 2] = [r.get("address")?, r.get("detected_ip")?];
            Ok((inbounds::from_row(r)?, names))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut links = vec![];
    for OpenLink { slot, exit } in exits::open_links(db, user_id)? {
        for (inbound, [address, detected]) in &servers {
            let server = inbound.title();
            // An agent on the panel's own server is reached at the panel's address.
            let host = [&inbound.public_host, address, detected, &settings.public_host]
                .into_iter()
                .find(|h| !h.is_empty());
            links.push(Link {
                name: match &exit {
                    Some((_, exit)) => format!("{exit} · {server}"),
                    None => server,
                },
                node_id: inbound.node_id,
                inbound_id: inbound.id,
                protocol: inbound.protocol,
                slot,
                exit_id: exit.as_ref().map(|(id, _)| *id),
                host: host.cloned().unwrap_or_default(),
                port: inbound.public_port.unwrap_or(inbound.port),
                url: String::new(),
                uuid: exits::link_id(id, slot).to_string(),
                site: inbound.site().into(),
                kind: match inbound.protocol {
                    Kind::Vless => Details::Vless {
                        flow: inbound.flow.clone(),
                        fingerprint: inbound.fingerprint.clone(),
                        public_key: inbound.public_key.clone(),
                        short_id: inbound.short_ids.first().cloned().unwrap_or_default(),
                    },
                    Kind::Hysteria2 => Details::Hysteria2 {
                        certificate: inbound.certificate.clone(),
                        obfs: inbound.obfs.clone(),
                    },
                },
            });
        }
    }
    // Apps tell servers apart by name, so names have to be unique.
    for i in 0..links.len() {
        let same = links[..i].iter().filter(|l| l.name == links[i].name).count();
        if same > 0 {
            links[i].name = format!("{} ({})", links[i].name, links[i].port);
        }
        if links[..i].iter().any(|l| l.name == links[i].name) {
            links[i].name = format!("{} #{}", links[i].name, i + 1);
        }
        links[i].url = links[i].address();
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
        let mut proxy = match &l.kind {
            Details::Vless { flow, fingerprint, public_key, short_id } => {
                let mut proxy = json!({
                    "type": "vless",
                    "uuid": l.uuid,
                    "network": "tcp",
                    "udp": true,
                    "tls": true,
                    "servername": l.site,
                    "client-fingerprint": fingerprint,
                    // Left to itself, Clash omits the key exchange that current servers insist on.
                    "reality-opts": {
                        "public-key": public_key, "short-id": short_id, "support-x25519mlkem768": true,
                    },
                });
                if !flow.is_empty() {
                    proxy["flow"] = flow.clone().into();
                }
                proxy
            }
            Details::Hysteria2 { certificate, obfs } => {
                let mut proxy = json!({
                    "type": "hysteria2",
                    "password": l.uuid,
                    "sni": l.site,
                    "alpn": ["h3"],
                    // Apps that compare the certificate do so in spite of this. The others would
                    // not connect without it.
                    "skip-cert-verify": true,
                    "fingerprint": keys::fingerprint(certificate).unwrap_or_default(),
                });
                if !obfs.is_empty() {
                    proxy["obfs"] = "salamander".into();
                    proxy["obfs-password"] = obfs.clone().into();
                }
                proxy
            }
        };
        proxy["name"] = l.name.clone().into();
        proxy["server"] = l.host.clone().into();
        proxy["port"] = l.port.into();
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
        let mut outbound = match &l.kind {
            Details::Vless { flow, fingerprint, public_key, short_id } => {
                let mut outbound = json!({
                    "type": "vless",
                    "uuid": l.uuid,
                    "packet_encoding": "xudp",
                    "tls": {
                        "enabled": true,
                        "server_name": l.site,
                        "utls": { "enabled": true, "fingerprint": fingerprint },
                        "reality": { "enabled": true, "public_key": public_key, "short_id": short_id },
                    },
                });
                if !flow.is_empty() {
                    outbound["flow"] = flow.clone().into();
                }
                outbound
            }
            Details::Hysteria2 { certificate, obfs } => {
                let mut tls = json!({ "enabled": true, "server_name": l.site, "alpn": ["h3"] });
                // It is trusted as if someone vouched for it, but only for the name it carries.
                if keys::is_for(certificate, &l.site) {
                    tls["certificate"] = certificate.clone().into();
                } else {
                    tls["insecure"] = true.into();
                }
                let mut outbound = json!({ "type": "hysteria2", "password": l.uuid, "tls": tls });
                if !obfs.is_empty() {
                    outbound["obfs"] = json!({ "type": "salamander", "password": obfs });
                }
                outbound
            }
        };
        outbound["tag"] = l.name.clone().into();
        outbound["server"] = l.host.clone().into();
        outbound["server_port"] = l.port.into();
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
        exits::{Line, Socks},
        inbounds::InboundInput,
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
    fn every_exit_is_a_link_of_its_own_on_every_server_and_protocol() {
        let (db, id) = setup();
        db.execute("DELETE FROM inbounds WHERE node_id > 1 OR port <> 443", []).unwrap();
        let udp = InboundInput { obfs: "p&ss=1".into(), ..inbounds::defaults(1)[1].clone() };
        let udp = inbounds::save(&db, None, &udp, 0).unwrap();
        let socks = |port| Socks::new("192.0.2.77".into(), port, ("anna", "geheim"));
        let ids =
            exits::add(&db, &[(socks(1), String::new()), (socks(2), "Home".into())], None, "", 0)
                .unwrap();
        db.execute("UPDATE exits SET ip = '203.0.113.9', country = 'US' WHERE id = ?1", [ids[0]])
            .unwrap();
        let line = |exit_id| Line { slot: None, exit_id };
        exits::set_lines(&db, id, &[line(Some(ids[0])), line(Some(ids[1])), line(None)]).unwrap();

        let links = for_customer(&db, &settings(), id).unwrap();
        let names: Vec<_> = links.iter().map(|l| l.name.as_str()).collect();
        let wanted = [
            "🇺🇸 203.0.113.9 · 东京 Tokyo",
            "🇺🇸 203.0.113.9 · 东京 Tokyo HY2",
            "Home · 东京 Tokyo",
            "Home · 东京 Tokyo HY2",
            "东京 Tokyo",
            "东京 Tokyo HY2",
        ];
        assert_eq!(names, wanted);
        let plain: String = db.query_row("SELECT uuid FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!((&links[0].uuid, &links[1].uuid), (&plain, &plain));
        assert_eq!(&links[2].uuid[14..18], "4002");
        assert_eq!(&links[4].uuid[14..18], "4003");
        let hy2 = &links[3];
        let pin = keys::fingerprint(&inbounds::get(&db, udp).unwrap().certificate).unwrap();
        let start = format!(
            "hysteria2://{}@203.0.113.5:443/?sni=www.apple.com&insecure=1&pinSHA256={pin}\
             &obfs=salamander&obfs-password=p%26ss%3D1#Home",
            hy2.uuid
        );
        assert!(hy2.url.starts_with(&start), "{}", hy2.url);
        // Customers must not learn anything about the SOCKS5 server.
        let clash = clash(&links, "x", &[]);
        let sing = sing_box(&links, &[], "").to_string();
        let seen = [clash.clone(), sing.clone(), serde_json::to_string(&links).unwrap()].concat();
        assert!(!seen.contains("192.0.2.77") && !seen.contains("geheim"));
        assert!(
            clash.contains(&format!(r#""fingerprint":"{pin}""#))
                && sing.contains("BEGIN CERTIFICATE")
        );

        // The certificate stays when the site changes, and apps are told what they need for that.
        let moved = InboundInput { dest: "www.example.com".into(), ..Default::default() };
        inbounds::save(&db, Some(udp), &moved, 0).unwrap();
        let links = for_customer(&db, &settings(), id).unwrap();
        assert!(links[1].url.contains(&format!("sni=www.example.com&insecure=1&pinSHA256={pin}#")));
        let outbounds = sing_box(&links[1..2], &[], "")["outbounds"].clone();
        assert_eq!(outbounds[2]["tls"]["insecure"], json!(true));

        // Two exits may show the same address. Their numbers tell them apart.
        db.execute("UPDATE exits SET name = '', ip = '203.0.113.9', country = 'US'", []).unwrap();
        let links = for_customer(&db, &settings(), id).unwrap();
        assert_eq!(links[0].name, "🇺🇸 203.0.113.9 · 东京 Tokyo");
        assert_eq!(links[2].name, "🇺🇸 203.0.113.9 #2 · 东京 Tokyo");

        db.execute("UPDATE exits SET enabled = 0 WHERE id = ?1", [ids[0]]).unwrap();
        assert_eq!(for_customer(&db, &settings(), id).unwrap().len(), 4);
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
