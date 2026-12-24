//! Sends customers out through SOCKS5 servers.
//!
//! One thing matters above all: a customer who has an exit must never appear under the server's
//! own address. So these customers get rules of their own, and whatever those do not cover is
//! refused: an exit that is switched off, a link that was taken away, UDP that the exit cannot
//! carry.
//!
//! Over Hysteria2 there is something else. An app signs in once and then opens connections for as
//! long as it runs. Removing a customer ends these, but not the session, and in that nothing works
//! any more, not even when the customer is back: after paying they would have to switch the app off
//! and on. Connections also end when their outbound goes, and that does the session no harm. So
//! customers do not share outbounds there: each has their own, be it to an exit or from the node
//! itself.

use super::config::BLOCK;
use crate::{
    shared::{DesiredState, EXTRA_ROUTES, ExitSpec, LineSpec, RoutingSpec, Way},
    util::hash_token,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Outbounds of an admin must not have names that begin like this.
pub const PREFIX: &str = "exit-";

/// The name of an exit's outbound. It depends on the server behind the exit, so another server can
/// be set up beside the old one before customers move over.
fn tag(exit: &ExitSpec) -> String {
    let server = [&exit.host, &exit.port.to_string(), &exit.username, &exit.password];
    let hash = hash_token(&server.map(|s| s.replace('\n', " ")).join("\n"));
    format!("{PREFIX}{}-{}", exit.id, &hash[..8])
}

/// Where name lookups go if the exit behind an outbound does not forward UDP.
fn lookup_tag(tag: &str) -> String {
    format!("{tag}-dns")
}

/// The number of the exit whose traffic an outbound carries. Lookups pass through the outbound of
/// the exit itself and are counted there.
pub fn number(tag: &str) -> Option<&str> {
    let (id, rest) = tag.strip_prefix(PREFIX)?.split_once('-')?;
    (id.parse::<i64>().is_ok() && !rest.ends_with("-dns")).then_some(id)
}

/// Whoever comes over Hysteria2.
#[derive(Default)]
pub struct Sessions<'a> {
    pub inbounds: Vec<&'a str>,
    users: BTreeSet<&'a str>,
}

impl<'a> Sessions<'a> {
    pub fn of(state: &'a DesiredState) -> Self {
        let inbounds = || state.inbounds.iter().filter(|i| i.is_udp());
        Self {
            inbounds: inbounds().map(|i| &*i.tag).collect(),
            users: inbounds().flat_map(|i| &i.users).map(|u| &*u.key).collect(),
        }
    }

    /// Those who leave from the node itself, by one of their links at least.
    fn direct(&self, lines: &[LineSpec]) -> Vec<&'a str> {
        let mut leave: HashMap<&str, bool> = HashMap::new();
        for line in lines {
            *leave.entry(&line.key).or_default() |= line.way == Way::Node;
        }
        self.users.iter().copied().filter(|u| leave.get(u).copied().unwrap_or(true)).collect()
    }

    /// Those of them whom the admin's rules may send through outbounds that others use as well.
    pub fn elsewhere(&self, lines: &[LineSpec], routing: &RoutingSpec) -> Vec<&'a str> {
        let refuses = refusing(routing);
        match routing.custom_rules.iter().all(refuses) {
            true => vec![],
            false => self.direct(lines),
        }
    }

    /// Outbounds of their own.
    pub fn outbounds(&self, state: &DesiredState, direct: &Value) -> Vec<Value> {
        let exits: HashMap<i64, &ExitSpec> = state.exits.iter().map(|e| (e.id, e)).collect();
        // Two links may lead to the same exit.
        let mut own: BTreeMap<(&str, i64), &ExitSpec> = BTreeMap::new();
        for line in state.lines.iter().filter(|l| self.users.contains(&*l.key)) {
            if let Way::Exit(id) = line.way
                && let Some(exit) = exits.get(&id)
            {
                own.insert((&line.key, id), exit);
            }
        }
        let to_exits =
            own.into_iter().flat_map(|((key, _), exit)| through(exit, own_tag(exit, key)));
        let from_node = self
            .direct(&state.lines)
            .into_iter()
            .map(|key| json!({ "tag": node_tag(key), "protocol": "freedom", "settings": direct }));
        to_exits.chain(from_node).collect()
    }

    /// Rules for those who leave from the node itself. They come last: until then nothing has sent
    /// them elsewhere.
    pub fn last_rules(&self, lines: &[LineSpec], routing: &RoutingSpec) -> Vec<Value> {
        // Xray looks a name up when no rule matches without its address, and goes through all of
        // them again. The admin's rules about addresses must not miss that.
        let by_address = routing.custom_rules.iter().any(|r| !r["ip"].is_null());
        let rule = |key| {
            let mut rule = json!({
                "type": "field", "inboundTag": self.inbounds, "user": [key],
                "outboundTag": node_tag(key)
            });
            if by_address {
                rule["ip"] = json!(["0.0.0.0/0", "::/0"]);
            }
            rule
        };
        self.direct(lines).into_iter().map(rule).collect()
    }
}

/// A customer's own outbound to an exit.
fn own_tag(exit: &ExitSpec, key: &str) -> String {
    format!("{}-{key}", tag(exit))
}

/// A customer's own outbound from the node itself.
fn node_tag(key: &str) -> String {
    format!("{PREFIX}node-{key}")
}

pub fn outbounds(exit: &ExitSpec) -> Vec<Value> {
    through(exit, tag(exit))
}

fn through(exit: &ExitSpec, tag: String) -> Vec<Value> {
    let mut settings = json!({ "address": exit.host, "port": exit.port });
    if !exit.username.is_empty() {
        settings["user"] = exit.username.clone().into();
        settings["pass"] = exit.password.clone().into();
    }
    let mut list = vec![json!({ "tag": tag, "protocol": "socks", "settings": settings })];
    if !exit.udp {
        list.push(json!({
            "tag": lookup_tag(&tag),
            "protocol": "dns",
            // The lookup itself stays as it is, only the way there changes.
            "settings": { "rewriteNetwork": "tcp", "rules": [{ "action": "direct" }] },
            "streamSettings": { "sockopt": { "dialerProxy": tag } }
        }));
    }
    list
}

/// Customers who may have connections open that would leave another way by now, or not at all.
pub fn moved(old: (&[ExitSpec], &[LineSpec]), new: (&[ExitSpec], &[LineSpec])) -> HashSet<String> {
    // Whoever has no lines leaves from the node, by the first link.
    let plain = HashSet::from([(None, String::new())]);
    let (old, new) = (open_ways(old), open_ways(new));
    old.keys()
        .chain(new.keys())
        .filter(|key| {
            let [old, new] = [&old, &new].map(|ways| ways.get(*key).unwrap_or(&plain));
            !old.is_subset(new)
        })
        .map(|key| key.to_string())
        .collect()
}

/// Each customer's links and where they lead: the name of an outbound, empty for the node itself.
fn open_ways<'a>(
    (exits, lines): (&[ExitSpec], &'a [LineSpec]),
) -> HashMap<&'a str, HashSet<(Option<u16>, String)>> {
    let tags: HashMap<i64, String> = exits.iter().map(|e| (e.id, tag(e))).collect();
    let mut ways: HashMap<&str, HashSet<_>> = HashMap::new();
    for line in lines {
        let ways = ways.entry(&line.key).or_default();
        let to = match line.way {
            Way::Exit(id) => tags.get(&id).cloned(),
            Way::Node => Some(String::new()),
            Way::Closed => None,
        };
        ways.extend(to.map(|to| (link(line.route), to)));
    }
    ways
}

/// Which link a number stands for; none is the first one.
fn link(route: u16) -> Option<u16> {
    EXTRA_ROUTES.contains(&route).then_some(route)
}

/// Rules for everyone in `lines`, and for nobody else.
pub fn rules(
    exits: &[ExitSpec],
    lines: &[LineSpec],
    routing: &RoutingSpec,
    sessions: &Sessions,
) -> Vec<Value> {
    let exits: HashMap<i64, &ExitSpec> = exits.iter().map(|e| (e.id, e)).collect();
    // Customers who share an exit share its rules.
    let mut leaving: BTreeMap<(i64, Option<u16>), Vec<&str>> = BTreeMap::new();
    // The links of each customer that leave from the node itself.
    let mut from_node: BTreeMap<&str, BTreeSet<Option<u16>>> = BTreeMap::new();
    for line in lines {
        let route = link(line.route);
        let from_node = from_node.entry(&line.key).or_default();
        match line.way {
            Way::Exit(id) if exits.contains_key(&id) => {
                leaving.entry((id, route)).or_default().push(&line.key);
            }
            Way::Node => {
                from_node.insert(route);
            }
            Way::Exit(_) | Way::Closed => {}
        }
    }

    let everyone: Vec<&str> = from_node.keys().copied().collect();
    let mut rules = refusals(routing, &everyone);
    for ((id, route), users) in leaving {
        let exit = exits[&id];
        for key in users.iter().filter(|u| sessions.users.contains(*u)) {
            let who = json!({ "inboundTag": sessions.inbounds, "user": [key] });
            rules.extend(rules_to(exit, route, own_tag(exit, key), who));
        }
        rules.extend(rules_to(exit, route, tag(exit), json!({ "user": users })));
    }
    let mut rest: BTreeMap<Option<String>, Vec<&str>> = BTreeMap::new();
    for (user, open) in from_node {
        rest.entry(all_but(&open)).or_default().push(user);
    }
    for (route, users) in rest {
        let mut rule = json!({ "type": "field", "user": users, "outboundTag": BLOCK });
        if let Some(route) = route {
            rule["vlessRoute"] = route.into();
        }
        rules.push(rule);
    }
    rules
}

/// Sends connections by one of the links to an exit.
fn rules_to(exit: &ExitSpec, route: Option<u16>, tag: String, who: Value) -> Vec<Value> {
    let rule = |what: Value| {
        let mut rule = json!({ "type": "field", "vlessRoute": numbers(route) });
        for (name, value) in [&who, &what].into_iter().filter_map(Value::as_object).flatten() {
            rule[name] = value.clone();
        }
        rule
    };
    if exit.udp {
        return vec![rule(json!({ "outboundTag": tag }))];
    }
    vec![
        rule(json!({ "network": "udp", "port": 53, "outboundTag": lookup_tag(&tag) })),
        rule(json!({ "network": "tcp", "outboundTag": tag })),
    ]
}

/// Tells an admin's rules that refuse something from those that send it elsewhere.
fn refusing(routing: &RoutingSpec) -> impl Fn(&Value) -> bool {
    move |rule| {
        let Some(tag) = rule["outboundTag"].as_str() else { return false };
        let blackhole = |o: &Value| o["tag"] == tag && o["protocol"] == "blackhole";
        tag == BLOCK || routing.custom_outbounds.iter().any(blackhole)
    }
}

/// What the admin refuses to everybody also applies to customers with an exit. Rules that send
/// traffic elsewhere do not: an exit is there to be used.
fn refusals(routing: &RoutingSpec, everyone: &[&str]) -> Vec<Value> {
    let refuses = refusing(routing);
    let mut rules = vec![];
    for rule in routing.custom_rules.iter().filter(|r| refuses(r)) {
        let Some(mut rule) = rule.as_object().cloned() else { continue };
        let users: Vec<String> = match rule.get("user") {
            None => everyone.iter().map(|u| u.to_string()).collect(),
            Some(names) => {
                let names = match names {
                    Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
                    names => names.as_str().unwrap_or_default().split(',').collect::<Vec<_>>(),
                };
                let applies = |u: &&str| everyone.contains(u) || u.starts_with("regexp:");
                names.into_iter().filter(applies).map(str::to_owned).collect()
            }
        };
        if users.is_empty() {
            continue;
        }
        // Xray wants the names of rules to be unique, and the original has this one.
        rule.remove("ruleTag");
        rule.insert("user".into(), users.into());
        rules.push(rule.into());
    }
    rules
}

/// Everything but [`EXTRA_ROUTES`]: the first link, whatever number the customer's id happens to
/// hold.
fn numbers(route: Option<u16>) -> String {
    match route {
        Some(route) => route.to_string(),
        None => {
            let (first, last) = (*EXTRA_ROUTES.start(), *EXTRA_ROUTES.end());
            format!("0-{},{}-65535", first - 1, last + 1)
        }
    }
}

/// The numbers that are not open; none if nothing is.
fn all_but(open: &BTreeSet<Option<u16>>) -> Option<String> {
    if open.is_empty() {
        return None;
    }
    let mut ranges: Vec<(u32, u32)> = vec![];
    for route in open {
        match route {
            Some(route) => ranges.push(((*route).into(), (*route).into())),
            None => ranges.extend([
                (0, u32::from(*EXTRA_ROUTES.start()) - 1),
                (u32::from(*EXTRA_ROUTES.end()) + 1, 65535),
            ]),
        }
    }
    ranges.sort_unstable();
    let mut closed = vec![];
    let mut next = 0;
    for (from, to) in ranges {
        if from > next {
            closed.push(format!("{next}-{}", from - 1));
        }
        next = to + 1;
    }
    if next <= 65535 {
        closed.push(format!("{next}-65535"));
    }
    Some(closed.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::{InboundSpec, Protocol, UserSpec};

    fn exit(id: i64, udp: bool) -> ExitSpec {
        let (username, password) = ("anna".into(), "secret".into());
        ExitSpec { id, host: "198.51.100.7".into(), port: 1080, username, password, udp }
    }

    fn line(key: &str, route: u16, way: Way) -> LineSpec {
        LineSpec { key: key.into(), route, way }
    }

    /// A listener for Hysteria2 with customers.
    fn sessions(users: &[&str]) -> InboundSpec {
        InboundSpec {
            tag: "in-2".into(),
            listen: String::new(),
            port: 443,
            protocol: Protocol::Hysteria {
                server_name: "www.example.com".into(),
                certificate: String::new(),
                certificate_key: String::new(),
                obfs: String::new(),
            },
            users: users
                .iter()
                .map(|k| UserSpec { key: k.to_string(), uuid: "x".into() })
                .collect(),
        }
    }

    /// The outbound the first matching rule names, as Xray would find it.
    fn way_out(rules: &[Value], user: &str, route: u16, network: &str, port: u16) -> String {
        way_out_of(rules, "in-1", user, route, network, port)
    }

    fn way_out_of(
        rules: &[Value],
        inbound: &str,
        user: &str,
        route: u16,
        network: &str,
        port: u16,
    ) -> String {
        let in_ranges = |text: &str| {
            text.split(',').any(|r| {
                let (from, to) = r.split_once('-').unwrap_or((r, r));
                (from.parse().unwrap()..=to.parse().unwrap()).contains(&route)
            })
        };
        let hit = rules.iter().find(|r| {
            r["user"].as_array().unwrap().iter().any(|u| u == user)
                && r["inboundTag"].as_array().is_none_or(|t| t.iter().any(|t| t == inbound))
                && r["vlessRoute"].as_str().is_none_or(in_ranges)
                && r["network"].as_str().is_none_or(|n| n == network)
                && r["port"].as_u64().is_none_or(|p| p == u64::from(port))
        });
        hit.map_or("the usual rules".into(), |r| r["outboundTag"].as_str().unwrap().into())
    }

    #[test]
    fn each_link_leaves_through_its_exit_and_nothing_slips_past() {
        let exits = [exit(1, true), exit(2, false)];
        let lines = [
            line("u7", 0x4D53, Way::Exit(1)),
            line("u7", 0x4002, Way::Exit(2)),
            line("u8", 0x4002, Way::Exit(2)),
            line("u9", 0x4001, Way::Closed),
            line("u9", 0x4002, Way::Exit(99)),
        ];
        let rules = rules(&exits, &lines, &RoutingSpec::default(), &Sessions::default());
        let way = |user, route, network, port| way_out(&rules, user, route, network, port);
        let [one, two] = [tag(&exits[0]), tag(&exits[1])];

        assert_eq!(way("u7", 0x4D53, "tcp", 443), one);
        assert_eq!(way("u7", 0x4D53, "udp", 443), one);
        assert_eq!(way("u7", 0x4002, "tcp", 443), two);
        // No UDP there: names are looked up another way, the rest stays in.
        assert_eq!(way("u7", 0x4002, "udp", 53), format!("{two}-dns"));
        assert_eq!(way("u7", 0x4002, "udp", 443), BLOCK);
        // A link that was taken away, one that is switched off, one whose exit is unknown.
        assert_eq!(way("u7", 0x4005, "tcp", 443), BLOCK);
        assert_eq!(way("u9", 0x4001, "tcp", 443), BLOCK);
        assert_eq!(way("u9", 0x4002, "tcp", 443), BLOCK);
        assert_eq!(way("u8", 0x4D53, "tcp", 443), BLOCK);
        assert_eq!(way("u1", 0x4002, "tcp", 443), "the usual rules");
        // Two customers on one exit need no rules of their own.
        assert_eq!(rules.iter().filter(|r| r["outboundTag"] == two).count(), 1);
    }

    #[test]
    fn over_hysteria_nobody_shares_an_outbound() {
        let state = DesiredState {
            exits: vec![exit(1, true), exit(2, false)],
            lines: vec![
                line("u7", 0x4D53, Way::Exit(1)),
                line("u7", 0x4002, Way::Exit(2)),
                line("u7", 0x4003, Way::Exit(2)),
                line("u8", 0x4001, Way::Exit(2)),
                line("u8", 0x4002, Way::Node),
                line("u9", 0x4001, Way::Closed),
                line("u5", 0x4001, Way::Exit(2)),
            ],
            inbounds: vec![sessions(&["u1", "u7", "u8", "u9"])],
            ..Default::default()
        };
        let sessions = Sessions::of(&state);
        let mut rules = rules(&state.exits, &state.lines, &state.routing, &sessions);
        rules.extend(sessions.last_rules(&state.lines, &state.routing));
        let way = |inbound, user, route, network, port| {
            way_out_of(&rules, inbound, user, route, network, port)
        };
        let [one, two] = [tag(&state.exits[0]), tag(&state.exits[1])];

        assert_eq!(way("in-2", "u7", 0x4D53, "tcp", 443), format!("{one}-u7"));
        assert_eq!(way("in-2", "u7", 0x4D53, "udp", 443), format!("{one}-u7"));
        assert_eq!(way("in-2", "u7", 0x4002, "tcp", 443), format!("{two}-u7"));
        assert_eq!(way("in-2", "u7", 0x4003, "tcp", 443), format!("{two}-u7"));
        assert_eq!(way("in-2", "u7", 0x4002, "udp", 53), format!("{two}-u7-dns"));
        assert_eq!(way("in-2", "u8", 0x4001, "tcp", 443), format!("{two}-u8"));
        assert_eq!(way("in-2", "u8", 0x4002, "tcp", 443), "exit-node-u8");
        assert_eq!(way("in-2", "u1", 0x4D53, "udp", 443), "exit-node-u1");
        // It is as strict as elsewhere, and there nothing changes.
        for (user, route, network) in [
            ("u7", 0x4002, "udp"),
            ("u7", 0x4004, "tcp"),
            ("u8", 0x4D53, "tcp"),
            ("u9", 0x4001, "tcp"),
        ] {
            assert_eq!(way("in-2", user, route, network, 443), BLOCK, "{user} {route:x}");
            assert_eq!(way("in-1", user, route, network, 443), BLOCK, "{user} {route:x}");
        }
        assert_eq!(way("in-1", "u7", 0x4D53, "tcp", 443), one);
        assert_eq!(way("in-1", "u8", 0x4001, "tcp", 443), two);
        assert_eq!(way("in-1", "u1", 0x4D53, "tcp", 443), "the usual rules");

        // Every rule finds its outbound, and there is one of each.
        let mut own: Vec<String> = sessions
            .outbounds(&state, &json!({}))
            .iter()
            .map(|o| o["tag"].as_str().unwrap().into())
            .collect();
        own.sort();
        let mut wanted = [
            format!("{one}-u7"),
            format!("{two}-u7"),
            format!("{two}-u7-dns"),
            format!("{two}-u8"),
            format!("{two}-u8-dns"),
            "exit-node-u1".into(),
            "exit-node-u8".into(),
        ];
        wanted.sort();
        assert_eq!(own, wanted);
        // What leaves through them counts for the exit.
        assert_eq!(number(&format!("{two}-u7")), Some("2"));
        assert_eq!((number(&format!("{two}-u7-dns")), number("exit-node-u1")), (None, None));

        // Only rules that send customers elsewhere take them past an outbound of their own.
        let mut routing = state.routing.clone();
        routing.custom_rules = vec![json!({ "port": 25, "outboundTag": "block" })];
        assert!(sessions.elsewhere(&state.lines, &routing).is_empty());
        routing.custom_rules.push(json!({ "domain": ["example.org"], "outboundTag": "warp" }));
        assert_eq!(sessions.elsewhere(&state.lines, &routing), ["u1", "u8"]);
        // A rule about addresses needs names to be looked up before the last rules apply.
        assert!(sessions.last_rules(&state.lines, &routing)[0]["ip"].is_null());
        routing.custom_rules.push(json!({ "ip": ["geoip:cn"], "outboundTag": "block" }));
        assert!(sessions.last_rules(&state.lines, &routing).iter().all(|r| r["ip"].is_array()));
    }

    #[test]
    fn a_customer_can_have_links_with_and_without_an_exit() {
        let lines = [
            line("u1", 0x4D53, Way::Node),
            line("u1", 0x4002, Way::Exit(1)),
            line("u1", 0x4003, Way::Node),
            line("u2", 0x4001, Way::Exit(1)),
            line("u2", 0x4005, Way::Node),
        ];
        let exits = [exit(1, true)];
        let rules = rules(&exits, &lines, &RoutingSpec::default(), &Sessions::default());
        let way = |user, route| way_out(&rules, user, route, "tcp", 443);
        assert_eq!((way("u1", 0x4002), way("u2", 0x4001)), (tag(&exits[0]), tag(&exits[0])));
        for (user, route) in
            [("u1", 0x4D53), ("u1", 0), ("u1", 0xFFFF), ("u1", 0x4003), ("u2", 0x4005)]
        {
            assert_eq!(way(user, route), "the usual rules", "{user} {route:x}");
        }
        for (user, route) in [("u1", 0x4000), ("u1", 0x4004), ("u1", 0x40FF), ("u2", 0x4D53)] {
            assert_eq!(way(user, route), BLOCK, "{user} {route:x}");
        }
    }

    #[test]
    fn what_is_refused_to_everyone_is_refused_to_customers_with_an_exit() {
        let routing = RoutingSpec {
            custom_outbounds: vec![
                json!({ "tag": "warp", "protocol": "wireguard" }),
                json!({ "tag": "hole", "protocol": "blackhole" }),
            ],
            custom_rules: vec![
                json!({ "ruleTag": "ads", "domain": ["geosite:category-ads"], "outboundTag": "block" }),
                json!({ "domain": ["geosite:netflix"], "outboundTag": "warp" }),
                json!({ "user": ["u7", "u1"], "port": 25, "outboundTag": "hole" }),
                json!({ "user": "u1", "port": 26, "outboundTag": "hole" }),
            ],
            ..Default::default()
        };
        let nobody = Sessions::default();
        let rules = rules(&[exit(1, true)], &[line("u7", 1, Way::Exit(1))], &routing, &nobody);
        assert_eq!(rules.len(), 4);
        assert_eq!(
            rules[..2],
            [
                json!({ "user": ["u7"], "domain": ["geosite:category-ads"], "outboundTag": "block" }),
                json!({ "user": ["u7"], "port": 25, "outboundTag": "hole" }),
            ]
        );
        assert!(super::rules(&[], &[], &routing, &nobody).is_empty(), "nobody has an exit");
    }

    #[test]
    fn only_customers_whose_way_changed_have_to_reconnect() {
        let exits = [exit(1, true), exit(2, true)];
        let old = [
            line("plain", 1, Way::Node),
            line("swapped", 1, Way::Exit(1)),
            line("gets more", 1, Way::Exit(2)),
            line("loses one", 1, Way::Exit(2)),
            line("loses one", 0x4002, Way::Exit(1)),
            line("closed", 1, Way::Closed),
            line("no longer", 1, Way::Exit(2)),
        ];
        let new = [
            line("gets one", 1, Way::Exit(1)),
            line("swapped", 1, Way::Exit(2)),
            line("gets more", 1, Way::Exit(2)),
            line("gets more", 0x4002, Way::Exit(1)),
            line("loses one", 1, Way::Exit(2)),
            line("closed", 1, Way::Exit(1)),
        ];
        let mut found: Vec<_> = moved((&exits, &old), (&exits, &new)).into_iter().collect();
        found.sort();
        assert_eq!(found, ["gets one", "loses one", "no longer", "swapped"]);

        // Another server behind the same exit.
        let mut other = exits.clone();
        other[0].host = "198.51.100.8".into();
        assert_eq!(moved((&exits, &old), (&other, &old)).len(), 2);
        // That it forwards UDP now is no reason to cut anyone off.
        let slow = [exit(1, false), exit(2, true)];
        assert!(moved((&slow, &old), (&exits, &old)).is_empty());
    }

    #[test]
    fn another_server_behind_an_exit_gets_another_outbound() {
        let old = exit(12, false);
        let new = ExitSpec { password: "other".into(), ..old.clone() };
        assert_ne!(tag(&old), tag(&new));
        assert_eq!((number(&tag(&old)), number(&lookup_tag(&tag(&old)))), (Some("12"), None));
        assert_eq!((number("direct"), number("exit-x")), (None, None));
        let list = outbounds(&old);
        assert_eq!(list[1]["streamSettings"]["sockopt"]["dialerProxy"], list[0]["tag"]);
        assert_eq!(outbounds(&exit(1, true)).len(), 1);
        let open = ExitSpec { username: String::new(), ..old };
        assert!(outbounds(&open)[0]["settings"].get("user").is_none());
    }
}
