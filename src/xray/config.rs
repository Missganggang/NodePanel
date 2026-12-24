//! Builds Xray's JSON configuration from a [`DesiredState`].

use super::{
    api::ApiAddr,
    exits::{self, Sessions},
};
use crate::shared::{DesiredState, InboundSpec, Protocol, RoutingSpec};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const DIRECT: &str = "direct";
pub const BLOCK: &str = "block";

/// How "drop this traffic" is written. Recent Xray versions deprecate the `blackhole` outbound in
/// favour of a `freedom` outbound with a blocking firewall. The agent asks the installed version
/// which one it accepts, because an older version would silently ignore the firewall setting and
/// let the traffic through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockStyle {
    Blackhole,
    Firewall,
}

/// What the installed version is like.
#[derive(Debug, Clone, Copy)]
pub struct Style {
    pub block: BlockStyle,
    /// Whether connections end when their outbound is removed. Only then does it help that
    /// customers do not share theirs; see [`exits`]. These versions also know `firewall`.
    pub ends_with_outbound: bool,
}

pub fn build(state: &DesiredState, api: &ApiAddr, style: Style) -> Value {
    let sessions = match style.ends_with_outbound {
        true => Sessions::of(state),
        false => Sessions::default(),
    };
    json!({
        // Without a file name Xray writes connections to its output, where the agent reads them.
        "log": { "loglevel": "warning", "access": if state.log_connections { "" } else { "none" } },
        "api": {
            "tag": "api",
            "listen": api.listen(),
            "services": ["HandlerService", "StatsService", "RoutingService"]
        },
        "stats": {},
        "policy": {
            "levels": { "0": {
                "statsUserUplink": true,
                "statsUserDownlink": true,
                "statsUserOnline": true
            }},
            "system": {
                "statsInboundUplink": true,
                "statsInboundDownlink": true,
                "statsOutboundUplink": true,
                "statsOutboundDownlink": true
            }
        },
        "inbounds": state.inbounds.iter().map(inbound).collect::<Vec<_>>(),
        "outbounds": outbounds(state, &sessions, style),
        "routing": routing(state, &sessions, api),
    })
}

fn inbound(spec: &InboundSpec) -> Value {
    let mut inbound = match &spec.protocol {
        Protocol::Vless { dest, server_names, private_key, short_ids, flow } => json!({
            "protocol": "vless",
            "settings": {
                "clients": spec
                    .users
                    .iter()
                    .map(|u| json!({ "id": u.uuid, "email": u.key, "flow": flow, "level": 0 }))
                    .collect::<Vec<_>>(),
                "decryption": "none"
            },
            "streamSettings": {
                "network": "raw",
                "security": "reality",
                "realitySettings": {
                    "target": dest,
                    "serverNames": server_names,
                    "privateKey": private_key,
                    "shortIds": short_ids,
                }
            }
        }),
        Protocol::Hysteria { server_name, certificate, certificate_key, obfs } => {
            let mut stream = json!({
                "network": "hysteria",
                "security": "tls",
                "tlsSettings": {
                    "alpn": ["h3"],
                    "certificates": [{ "certificate": [certificate], "key": [certificate_key] }],
                },
                "hysteriaSettings": {
                    "version": 2,
                    // Whoever comes without a password sees that site.
                    "masquerade": {
                        "type": "proxy", "url": format!("https://{server_name}/"), "rewriteHost": true
                    },
                }
            });
            if !obfs.is_empty() {
                stream["finalmask"] =
                    json!({ "udp": [{ "type": "salamander", "settings": { "password": obfs } }] });
            }
            json!({
                "protocol": "hysteria",
                "settings": {
                    "version": 2,
                    "users": spec
                        .users
                        .iter()
                        .map(|u| json!({ "auth": u.uuid, "email": u.key, "level": 0 }))
                        .collect::<Vec<_>>()
                },
                "streamSettings": stream
            })
        }
    };
    inbound["tag"] = json!(spec.tag);
    inbound["port"] = json!(spec.port);
    if !spec.listen.is_empty() {
        inbound["listen"] = json!(spec.listen);
    }
    // Sniffing is only used to route (BitTorrent, domain rules); the destination is untouched.
    inbound["sniffing"] =
        json!({ "enabled": true, "destOverride": ["http", "tls", "quic"], "routeOnly": true });
    inbound
}

/// Settings for what leaves from the node itself.
fn direct(routing: &RoutingSpec, style: Style) -> Value {
    // Xray refuses customers private addresses by default. Lift that only when asked to.
    let allow = json!([{ "action": "allow" }]);
    match (routing.block_private, style.ends_with_outbound) {
        (true, _) => json!({}),
        // The other name earns a warning, for every single outbound.
        (false, true) => json!({ "firewall": allow }),
        // Some of these versions only know that one.
        (false, false) => json!({ "firewall": allow, "finalRules": allow }),
    }
}

/// Exits and customers' own ways come and go while Xray runs. Changing any other outbound takes a
/// restart.
fn outbounds(state: &DesiredState, sessions: &Sessions, style: Style) -> Vec<Value> {
    let direct = direct(&state.routing, style);
    let mut list = vec![json!({ "tag": DIRECT, "protocol": "freedom", "settings": direct })];
    list.extend(state.routing.custom_outbounds.iter().cloned());
    list.extend(state.exits.iter().flat_map(exits::outbounds));
    list.extend(sessions.outbounds(state, &direct));
    list.push(match style.block {
        BlockStyle::Blackhole => json!({ "tag": BLOCK, "protocol": "blackhole" }),
        BlockStyle::Firewall => json!({
            "tag": BLOCK, "protocol": "freedom",
            "settings": { "firewall": [{ "action": "block" }] }
        }),
    });
    list
}

fn routing(state: &DesiredState, sessions: &Sessions, api: &ApiAddr) -> Value {
    let spec: &RoutingSpec = &state.routing;
    let mut rules = Vec::new();
    // Whoever reaches the API controls the server, so it is closed to customers in any case.
    // They cannot name a socket file; a port they could.
    #[cfg_attr(not(unix), allow(irrefutable_let_patterns))]
    if let ApiAddr::Tcp(addr) = api {
        rules.push(json!({
            "type": "field", "ruleTag": "block-api",
            "ip": ["127.0.0.0/8", "0.0.0.0/8", "::/127"], "port": addr.port(), "outboundTag": BLOCK
        }));
    }
    // The first matching rule wins, so the refusals come before anything the admin added.
    if !spec.shut_out.is_empty() {
        rules.push(json!({
            "type": "field", "ruleTag": "shut-out",
            "inboundTag": sessions.inbounds, "user": spec.shut_out, "outboundTag": BLOCK
        }));
    }
    let mut by_user: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for b in &spec.blocked_ips {
        by_user.entry(&b.key).or_default().push(&b.ip);
    }
    for (key, ips) in by_user {
        rules.push(json!({
            "type": "field", "ruleTag": format!("ip-limit-{key}"),
            "user": [key], "source": ips, "outboundTag": BLOCK
        }));
    }
    if spec.block_private {
        rules.push(json!({
            "type": "field", "ruleTag": "block-private",
            "ip": ["geoip:private"], "outboundTag": BLOCK
        }));
    }
    if spec.block_bittorrent {
        rules.push(json!({
            "type": "field", "ruleTag": "block-bittorrent",
            "protocol": ["bittorrent"], "outboundTag": BLOCK
        }));
    }
    rules.extend(exits::rules(&state.exits, &state.lines, spec, sessions));
    rules.extend(spec.custom_rules.iter().cloned());
    rules.extend(sessions.last_rules(&state.lines, spec));
    // This way names are looked up as well, for those that no rule matches without an address.
    json!({ "domainStrategy": "IPIfNonMatch", "rules": rules })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::{BlockedIp, ExitSpec, LineSpec, Way};

    #[test]
    fn device_limit_rules_come_first_and_are_scoped_to_the_customer() {
        let spec = RoutingSpec {
            block_private: true,
            block_bittorrent: true,
            blocked_ips: vec![
                BlockedIp { key: "u7".into(), ip: "203.0.113.9".into() },
                BlockedIp { key: "u7".into(), ip: "203.0.113.10".into() },
            ],
            custom_rules: vec![json!({ "domain": ["geosite:openai"], "outboundTag": "warp" })],
            ..Default::default()
        };
        let mut state = DesiredState { routing: spec, ..Default::default() };
        let api = ApiAddr::Tcp(([127, 0, 0, 1], 700).into());
        let rules =
            routing(&state, &Sessions::default(), &api)["rules"].as_array().unwrap().clone();
        assert_eq!(rules.len(), 5);
        assert_eq!((&rules[0]["port"], &rules[0]["outboundTag"]), (&json!(700), &json!(BLOCK)));
        assert_eq!(rules[1]["user"], json!(["u7"]));
        assert_eq!(rules[1]["source"], json!(["203.0.113.9", "203.0.113.10"]));
        assert_eq!(rules[4]["outboundTag"], "warp");

        // Exits come after what is refused and before what the admin sends elsewhere.
        state.exits = vec![ExitSpec { id: 1, udp: true, ..Default::default() }];
        state.lines = vec![LineSpec { key: "u8".into(), route: 1, way: Way::Exit(1) }];
        let rules =
            routing(&state, &Sessions::default(), &api)["rules"].as_array().unwrap().clone();
        assert_eq!(rules.len(), 7);
        assert_eq!((&rules[4]["user"], &rules[5]["user"]), (&json!(["u8"]), &json!(["u8"])));
        assert_eq!(rules[6]["outboundTag"], "warp");
    }

    #[test]
    fn unmatched_traffic_goes_direct_not_to_a_custom_or_block_outbound() {
        let state = DesiredState {
            routing: RoutingSpec {
                custom_outbounds: vec![json!({ "tag": "warp", "protocol": "wireguard" })],
                ..Default::default()
            },
            exits: vec![ExitSpec { id: 1, udp: true, ..Default::default() }],
            ..Default::default()
        };
        let style = Style { block: BlockStyle::Blackhole, ends_with_outbound: false };
        let list = outbounds(&state, &Sessions::default(), style);
        assert_eq!((list.len(), &list[0]["tag"]), (4, &json!(DIRECT)));
        assert_eq!(list.last().unwrap()["tag"], BLOCK);
    }
}
