//! Works out what each node should be running.

use super::{
    customers::{HAS_ACCESS, MAY_CONNECT},
    exits,
    inbounds::{self, Inbound, Kind},
    settings::Settings,
};
use crate::{
    shared::{AGENT_LEVEL, BlockedIp, DesiredState, InboundSpec, Protocol, RoutingSpec, UserSpec},
    util::hash_token,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, named_params};
use std::collections::HashSet;

pub fn user_key(id: i64) -> String {
    format!("u{id}")
}

pub fn inbound_tag(id: i64) -> String {
    format!("in-{id}")
}

/// The number in keys like `u12` and `in-3`.
pub fn parse_id(key: &str, prefix: &str) -> Option<i64> {
    key.strip_prefix(prefix)?.parse().ok()
}

/// `level` is what the node's agent understands, see [`AGENT_LEVEL`].
pub fn desired_state(
    db: &Connection,
    settings: &Settings,
    refused: Vec<BlockedIp>,
    node_id: i64,
    level: u32,
    now: i64,
) -> Result<DesiredState> {
    let (enabled, routing, log_connections) = db.query_row(
        "SELECT enabled, block_private, block_bittorrent, custom_outbounds, custom_rules, log_connections
         FROM nodes WHERE id = ?1",
        [node_id],
        |r| {
            let list = |text: String| serde_json::from_str(&text).unwrap_or_default();
            Ok((
                r.get::<_, bool>(0)?,
                RoutingSpec {
                    block_private: r.get(1)?,
                    block_bittorrent: r.get(2)?,
                    blocked_ips: refused,
                    custom_outbounds: list(r.get(3)?),
                    custom_rules: list(r.get(4)?),
                    shut_out: vec![],
                },
                r.get(5)?,
            ))
        },
    )?;
    let listeners = if enabled { inbounds::enabled_on(db, node_id)? } else { vec![] };
    let mut specs = vec![];
    let mut seen = HashSet::new();
    let mut users = db.prepare_cached(&format!(
        "SELECT u.id, u.uuid FROM users u, inbounds i
         WHERE i.id = :inbound AND {MAY_CONNECT} AND {HAS_ACCESS} ORDER BY u.id"
    ))?;
    for listener in listeners {
        let row = |r: &rusqlite::Row| {
            let id = r.get(0)?;
            seen.insert(id);
            Ok(UserSpec { key: user_key(id), uuid: r.get(1)? })
        };
        let users = users
            .query_map(named_params! { ":inbound": listener.id, ":now": now }, row)?
            .collect::<rusqlite::Result<_>>()?;
        specs.push(spec(listener, users));
    }
    let (mut exits, mut lines) = exits::on_node(db, node_id, &seen)?;
    if level < AGENT_LEVEL {
        // This agent would not even notice an exit, and let its customers out under the server's
        // own address. Better not at all, for the moment until it is updated.
        let with_exit: HashSet<String> = lines.drain(..).map(|l| l.key).collect();
        exits.clear();
        specs.retain(|s| !s.is_udp());
        specs.iter_mut().for_each(|s| s.users.retain(|u| !with_exit.contains(&u.key)));
    }
    Ok(DesiredState {
        xray_version: settings.xray_version.clone(),
        inbounds: specs,
        exits,
        lines,
        routing,
        log_connections,
    })
}

fn spec(listener: Inbound, users: Vec<UserSpec>) -> InboundSpec {
    InboundSpec {
        tag: inbound_tag(listener.id),
        port: listener.port,
        users,
        protocol: match listener.protocol {
            Kind::Vless => Protocol::Vless {
                dest: listener.dest,
                server_names: listener.server_names,
                private_key: listener.private_key,
                short_ids: listener.short_ids,
                flow: listener.flow,
            },
            Kind::Hysteria2 => Protocol::Hysteria {
                server_name: listener.site().into(),
                certificate: listener.certificate,
                certificate_key: listener.certificate_key,
                obfs: listener.obfs,
            },
        },
        listen: listener.listen,
    }
}

/// Identifies a state by its content, so equal states never cause work on a node.
pub fn revision(state: &DesiredState) -> Result<String> {
    let json = serde_json::to_string(state).context("encoding a node's state")?;
    Ok(hash_token(&json)[..32].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        panel::{
            customers::{self, CustomerInput, DAY},
            db::in_memory,
            devices::Devices,
            exits::{Line, Socks},
        },
        shared::{LineSpec, Way},
    };
    use chrono::FixedOffset;
    use std::collections::HashMap;

    fn setup() -> Connection {
        let db = in_memory();
        db.execute_batch(
            "INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0), (2, 'B', 0);
             INSERT INTO inbounds (id, node_id, port, dest, server_names, private_key, public_key, short_ids, created_at)
             VALUES (1, 1, 443, 'www.apple.com:443', '[\"www.apple.com\"]', 'k', 'p', '[\"ab\"]', 0),
                    (2, 2, 443, 'www.apple.com:443', '[\"www.apple.com\"]', 'k', 'p', '[\"ab\"]', 0);
             INSERT INTO plans (id, name, all_inbounds, created_at) VALUES (1, 'only B', 0, 0);
             INSERT INTO plan_inbounds VALUES (1, 2);",
        )
        .unwrap();
        db
    }

    fn add(db: &Connection, input: CustomerInput) -> i64 {
        customers::create(db, &input, 1000, FixedOffset::east_opt(0).unwrap()).unwrap()
    }

    fn state(db: &Connection, node: i64, level: u32, now: i64) -> DesiredState {
        desired_state(db, &Settings::default(), vec![], node, level, now).unwrap()
    }

    fn keys(db: &Connection, node: i64, now: i64) -> Vec<String> {
        let state = state(db, node, AGENT_LEVEL, now);
        state.inbounds.iter().flat_map(|i| i.users.iter().map(|u| u.key.clone())).collect()
    }

    #[test]
    fn exits_reach_the_nodes_that_need_them_and_agents_that_know_them() {
        let db = setup();
        let udp = inbounds::defaults(1)[1].clone();
        let udp = inbounds::save(&db, None, &udp, 0).unwrap();
        let socks = |port| Socks::new("192.0.2.1".into(), port, ("a", "b"));
        let exits = [(socks(1), "one".into()), (socks(2), "two".into()), (socks(3), String::new())];
        let ids = exits::add(&db, &exits, None, "", 0).unwrap();
        let line = |exit_id| Line { slot: None, exit_id };
        let named = |name: &str, lines: Option<Vec<Line>>| CustomerInput {
            name: name.into(),
            uuid: Some(format!("b831381d-6324-4d53-ad4f-{:0>12}", name.len())),
            lines,
            ..Default::default()
        };
        let plain = add(&db, named("a", None));
        let one = add(&db, named("bb", Some(vec![line(Some(ids[0])), line(Some(ids[1]))])));
        let two = add(&db, named("ccc", Some(vec![line(None), line(Some(ids[1]))])));
        // Expired: neither the customer nor the exit has any business on a node.
        let lines = Some(vec![line(Some(ids[2]))]);
        add(&db, CustomerInput { expires_at: Some(1), ..named("dddd", lines) });

        let now = state(&db, 1, AGENT_LEVEL, 1000);
        assert_eq!(now.inbounds.len(), 2);
        assert_eq!(
            (now.inbounds[1].tag.clone(), now.inbounds[1].is_udp()),
            (inbound_tag(udp), true)
        );
        assert_eq!(now.exits.iter().map(|e| e.id).collect::<Vec<_>>(), ids[..2]);
        let wanted = |user, route, way| LineSpec { key: user_key(user), route, way };
        let lines = [
            wanted(one, 0x4d53, Way::Exit(ids[0])),
            wanted(one, 0x4002, Way::Exit(ids[1])),
            wanted(two, 0x4d53, Way::Node),
            wanted(two, 0x4002, Way::Exit(ids[1])),
        ];
        assert_eq!(now.lines, lines);

        // The first agents know neither of this.
        let old = state(&db, 1, 0, 1000);
        assert_eq!((old.inbounds.len(), old.exits.len(), old.lines.len()), (1, 0, 0));
        let users: Vec<_> = old.inbounds[0].users.iter().map(|u| u.key.clone()).collect();
        assert_eq!(users, [user_key(plain)]);

        // Switched off, an exit closes its links. They do not open again without it either.
        db.execute("UPDATE exits SET enabled = 0 WHERE id = ?1", [ids[0]]).unwrap();
        assert_eq!(state(&db, 1, AGENT_LEVEL, 1000).lines[0], wanted(one, 0x4d53, Way::Closed));
        exits::set_lines(&db, one, &[]).unwrap();
        let after = state(&db, 1, AGENT_LEVEL, 1000).lines;
        assert_eq!(after[0], wanted(one, 0x4d53, Way::Node));
        assert_eq!(after.len(), 3);
        exits::set_lines(&db, one, &[line(Some(ids[1]))]).unwrap();
        assert_eq!(
            state(&db, 1, AGENT_LEVEL, 1000).lines[0],
            wanted(one, 0x4003, Way::Exit(ids[1]))
        );
    }

    #[test]
    fn only_customers_in_good_standing_are_on_a_node() {
        let db = setup();
        let named = |name: &str| CustomerInput { name: name.into(), ..Default::default() };
        let good = add(&db, named("good"));
        let ends = add(&db, CustomerInput { expires_at: Some(1000 + DAY), ..named("ends") });
        let full = add(&db, CustomerInput { quota_bytes: 100, ..named("full") });
        add(&db, CustomerInput { enabled: Some(false), ..named("off") });
        let waiting = add(&db, CustomerInput { start_days: Some(30), ..named("waiting") });
        let all = |ids: &[i64]| ids.iter().map(|i| user_key(*i)).collect::<Vec<_>>();

        assert_eq!(keys(&db, 1, 1000), all(&[good, ends, full, waiting]));
        db.execute("UPDATE users SET used_bytes = 100 WHERE id = ?1", [full]).unwrap();
        assert_eq!(keys(&db, 1, 1000 + DAY), all(&[good, waiting]));
        db.execute("UPDATE nodes SET enabled = 0 WHERE id = 1", []).unwrap();
        assert!(keys(&db, 1, 1000).is_empty());
    }

    #[test]
    fn access_follows_the_plan_even_when_the_plan_changes_later() {
        let db = setup();
        let base = |name: &str| CustomerInput { name: name.into(), ..Default::default() };
        let on_plan = add(
            &db,
            CustomerInput { plan_id: Some(1), access: Some("plan".into()), ..base("plan") },
        );
        let custom = add(
            &db,
            CustomerInput { access: Some("custom".into()), inbound_ids: vec![1], ..base("custom") },
        );
        assert_eq!(keys(&db, 1, 0), [user_key(custom)]);
        assert_eq!(keys(&db, 2, 0), [user_key(on_plan)]);
        db.execute("INSERT INTO plan_inbounds VALUES (1, 1)", []).unwrap();
        assert_eq!(keys(&db, 1, 0), [user_key(on_plan), user_key(custom)]);
    }

    #[test]
    fn the_revision_changes_exactly_when_the_content_does() {
        let db = setup();
        let rev = |devices: &Devices| {
            let refused = devices.refusals();
            let state = desired_state(&db, &Settings::default(), refused, 1, AGENT_LEVEL, 0);
            revision(&state.unwrap()).unwrap()
        };
        let mut devices = Devices::default();
        let before = rev(&devices);
        assert_eq!(before, rev(&devices));
        devices.seen(7, 1, "203.0.113.1", 0);
        devices.seen(7, 1, "203.0.113.2", 1);
        assert_eq!(before, rev(&devices), "being online is not a change");
        devices.enforce(&HashMap::from([(7, 1)]), 1);
        assert_ne!(before, rev(&devices));
    }
}
