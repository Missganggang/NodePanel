//! Builds Xray's JSON configuration from a [`DesiredState`].

use super::api::ApiAddr;
use crate::shared::{DesiredState, InboundSpec, RoutingSpec};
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

pub fn build(state: &DesiredState, api: &ApiAddr, block: BlockStyle) -> Value {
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
            "system": { "statsInboundUplink": true, "statsInboundDownlink": true }
        },
        "inbounds": state.inbounds.iter().map(inbound).collect::<Vec<_>>(),
        "outbounds": outbounds(&state.routing, block),
        "routing": routing(&state.routing, api),
    })
}

fn inbound(spec: &InboundSpec) -> Value {
    let clients: Vec<Value> = spec
        .users
        .iter()
        .map(|u| json!({ "id": u.uuid, "email": u.key, "flow": spec.flow, "level": 0 }))
        .collect();
    let mut inbound = json!({
        "tag": spec.tag,
        "port": spec.port,
        "protocol": "vless",
        "settings": { "clients": clients, "decryption": "none" },
        "streamSettings": {
            "network": "raw",
            "security": "reality",
            "realitySettings": {
                "target": spec.dest,
                "serverNames": spec.server_names,
                "privateKey": spec.private_key,
                "shortIds": spec.short_ids,
            }
        },
        // Sniffing is only used to route (BitTorrent, domain rules); the destination is untouched.
        "sniffing": { "enabled": true, "destOverride": ["http", "tls", "quic"], "routeOnly": true }
    });
    if !spec.listen.is_empty() {
        inbound["listen"] = json!(spec.listen);
    }
    inbound
}

/// Outbounds are fixed for the life of an Xray process: changing them needs a restart.
pub fn outbounds(routing: &RoutingSpec, block: BlockStyle) -> Vec<Value> {
    // Xray refuses private addresses for VLESS users by default. Lift that only when asked to.
    let direct_settings = if routing.block_private {
        json!({})
    } else {
        json!({ "firewall": [{ "action": "allow" }] })
    };
    let mut list =
        vec![json!({ "tag": DIRECT, "protocol": "freedom", "settings": direct_settings })];
    list.extend(routing.custom_outbounds.iter().cloned());
    list.push(match block {
        BlockStyle::Blackhole => json!({ "tag": BLOCK, "protocol": "blackhole" }),
        BlockStyle::Firewall => json!({
            "tag": BLOCK, "protocol": "freedom",
            "settings": { "firewall": [{ "action": "block" }] }
        }),
    });
    list
}

pub fn routing(spec: &RoutingSpec, api: &ApiAddr) -> Value {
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
    rules.extend(spec.custom_rules.iter().cloned());
    // IPIfNonMatch also resolves names, so a domain pointing at a private address is caught too.
    json!({ "domainStrategy": "IPIfNonMatch", "rules": rules })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::BlockedIp;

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
            custom_outbounds: vec![],
        };
        let api = ApiAddr::Tcp(([127, 0, 0, 1], 700).into());
        let rules = routing(&spec, &api)["rules"].as_array().unwrap().clone();
        assert_eq!(rules.len(), 5);
        assert_eq!((&rules[0]["port"], &rules[0]["outboundTag"]), (&json!(700), &json!(BLOCK)));
        assert_eq!(rules[1]["user"], json!(["u7"]));
        assert_eq!(rules[1]["source"], json!(["203.0.113.9", "203.0.113.10"]));
        assert_eq!(rules[4]["outboundTag"], "warp");
    }

    #[test]
    fn unmatched_traffic_goes_direct_not_to_a_custom_or_block_outbound() {
        let spec = RoutingSpec {
            custom_outbounds: vec![json!({ "tag": "warp", "protocol": "wireguard" })],
            ..Default::default()
        };
        let list = outbounds(&spec, BlockStyle::Blackhole);
        assert_eq!(list[0]["tag"], DIRECT);
        assert_eq!(list.last().unwrap()["tag"], BLOCK);
    }
}
