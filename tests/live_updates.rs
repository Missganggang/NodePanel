//! What customers notice when the panel changes something, tested against the real Xray.

mod common;
mod socks;

use common::*;
use nodepanel::{
    agent::{
        AgentConfig,
        client::PanelClient,
        core::{Core, CoreView, Msg},
        install::Installer,
    },
    shared::{
        BlockedIp, DesiredState, ExitSpec, LineSpec, Protocol, RoutingSpec, UserSpec, Way,
        XrayState, customer_in_log, route_of, with_route,
    },
    xray::api::{ApiAddr, XrayApi},
};
use serde_json::json;
use socks::Socks;
use std::{net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{io::AsyncWriteExt, sync::mpsc};

struct Node {
    core: mpsc::Sender<Msg>,
    view: Arc<CoreView>,
    api: ApiAddr,
    dir: TempDir,
}

impl Node {
    fn start(xray: &std::path::Path) -> Self {
        let dir = TempDir::new("node");
        install_xray(xray, &dir.0);
        Self::start_in(dir)
    }

    fn start_in(dir: TempDir) -> Self {
        nodepanel::tls::install_crypto_provider();
        let config = AgentConfig {
            panel_urls: vec!["https://127.0.0.1:1".into()],
            pins: vec![],
            node_id: 1,
            secret: "unused".into(),
        };
        let panel = Arc::new(PanelClient::new(&config).unwrap());
        let installer = Installer::new(dir.0.join("xray"), panel).unwrap();
        let view = CoreView::new();
        #[cfg(unix)]
        let api = ApiAddr::Unix(dir.0.join("xray.sock"));
        #[cfg(not(unix))]
        let api = ApiAddr::Tcp(std::net::SocketAddr::from(([127, 0, 0, 1], free_port())));
        let core = Core::spawn(dir.0.clone(), api.clone(), installer, view.clone());
        Self { core, view, api, dir }
    }

    fn starts(&self) -> usize {
        self.view.logs(1000).iter().filter(|l| l.starts_with("--- starting")).count()
    }

    async fn apply(&self, state: &DesiredState) {
        self.core.send(Msg::Apply(Box::new(state.clone()))).await.unwrap();
        // Messages are handled in order, so an answer means the change has been applied.
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.core.send(Msg::TestRouting(Box::default(), tx)).await.unwrap();
        let _ = rx.await;
    }
}

fn state(inbounds: Vec<nodepanel::shared::InboundSpec>) -> DesiredState {
    DesiredState {
        xray_version: version(),
        inbounds,
        // The tests' "internet" is this machine, which is a private address.
        routing: RoutingSpec { block_private: false, block_bittorrent: true, ..Default::default() },
        ..Default::default()
    }
}

/// Whether this version ends the connections of a removed customer without a restart.
fn cuts_off() -> bool {
    !nodepanel::xray::release::is_older(&version(), "26.12.22")
}

#[tokio::test(flavor = "multi_thread")]
async fn customers_come_and_go_without_disturbing_each_other() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let (anna, ben) = (user("u1"), user("u2"));
    let port = free_port();
    let node = Node::start(&xray);

    node.apply(&state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone()])])).await;
    let status = node.view.status().await;
    assert_eq!(status.state, XrayState::Running, "{status:?} {:?}", node.view.logs(20));

    let anna_device = Device::connect(&xray, port, &keys.public, &anna).await;
    let ben_device = Device::connect(&xray, port, &keys.public, &ben).await;
    assert!(anna_device.works(origin).await);
    assert!(!ben_device.works(origin).await, "Ben is not a customer yet");
    let mut anna_call = anna_device.open(origin).await.unwrap();
    assert!(alive(&mut anna_call).await);

    // Ben signs up. Anna's open connection must survive it.
    node.apply(&state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone(), ben.clone()])]))
        .await;
    assert!(ben_device.works(origin).await);
    assert!(alive(&mut anna_call).await, "adding a customer dropped another one's connection");

    // Both are seen online, from this machine's address.
    let mut ben_call = ben_device.open(origin).await.unwrap();
    assert!(alive(&mut ben_call).await);
    let online = node.view.online().await;
    for who in [&anna, &ben] {
        let seen = online.iter().find(|o| o.key == who.key).expect("online");
        assert_eq!(seen.ips, vec![lan_ip().to_string()]);
    }

    // Anna runs out. Her open connection ends at once, Ben's stays.
    node.apply(&state(vec![inbound("in-1", port, &keys, decoy, vec![ben.clone()])])).await;
    assert!(!alive(&mut anna_call).await, "a removed customer kept an open connection");
    assert!(!anna_device.works(origin).await);
    if !cuts_off() {
        // Such a version has to restart for that, so everyone connects anew.
        assert!(ben_device.works(origin).await);
        return;
    }
    assert!(alive(&mut ben_call).await, "removing a customer dropped another one's connection");
    assert_eq!(node.starts(), 1, "Xray restarted");
}

#[tokio::test(flavor = "multi_thread")]
async fn hysteria_customers_are_served_like_the_others() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let (anna, ben) = (user("u1"), user("u2"));
    // Both protocols on one port number, as on most servers.
    let port = free_port();
    let node = Node::start(&xray);
    let (listener, pin) = hysteria("in-2", port, "", vec![anna.clone()]);
    let mut wanted = state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone()]), listener]);
    node.apply(&wanted).await;
    let status = node.view.status().await;
    assert_eq!((status.state, status.inbound_errors), (XrayState::Running, vec![]));

    let anna_device = Device::connect_hysteria(&xray, port, &pin, "", &anna).await;
    let ben_device = Device::connect_hysteria(&xray, port, &pin, "", &ben).await;
    let stranger = "0".repeat(64);
    let fooled = Device::connect_hysteria(&xray, port, &stranger, "", &anna).await;
    anna_device.download(origin, 3_000_000).await.unwrap();
    let used = node.view.take_traffic().await;
    let of = |list: &[nodepanel::shared::Traffic], key: &str| {
        list.iter().find(|t| t.key == key).map_or(0, |t| t.down)
    };
    let (user, listener) = (of(&used.users, "u1"), of(&used.inbounds, "in-2"));
    assert!((3_000_000..3_010_000).contains(&user), "counted {user}");
    assert!((3_000_000..3_010_000).contains(&listener), "counted {listener}");
    assert!(!ben_device.works(origin).await, "Ben is not a customer yet");
    assert!(!fooled.works(origin).await, "the app has to notice another server's certificate");
    let echo = udp_origin_at(lan_ip()).await;
    assert_eq!(anna_device.ask_udp(echo, b"who").await.unwrap(), lan_ip().to_string().as_bytes());

    // Ben signs up, and nobody notices.
    let mut anna_call = anna_device.open(origin).await.unwrap();
    assert!(alive(&mut anna_call).await);
    wanted.inbounds[1].users.push(ben.clone());
    node.apply(&wanted).await;
    assert!(ben_device.works(origin).await);
    assert!(alive(&mut anna_call).await, "adding a customer dropped another one's connection");
    let mut ben_call = ben_device.open(origin).await.unwrap();
    assert!(alive(&mut ben_call).await);
    let online = node.view.online().await;
    for who in [&anna, &ben] {
        let seen = online.iter().find(|o| o.key == who.key).expect("online");
        assert_eq!(seen.ips, vec![lan_ip().to_string()]);
    }

    // The device limit applies here as well.
    wanted.routing.blocked_ips = vec![BlockedIp { key: "u1".into(), ip: lan_ip().to_string() }];
    node.apply(&wanted).await;
    assert!(!anna_device.works(origin).await && ben_device.works(origin).await);
    wanted.routing.blocked_ips.clear();
    node.apply(&wanted).await;
    assert!(anna_device.works(origin).await);

    // Anna runs out. Her open connection ends at once, Ben's stays.
    wanted.inbounds[1].users.remove(0);
    node.apply(&wanted).await;
    assert!(!alive(&mut anna_call).await, "a removed customer kept an open connection");
    assert!(!anna_device.works(origin).await);
    if cuts_off() {
        assert!(alive(&mut ben_call).await, "removing one dropped another one's connection");
        assert_eq!(node.starts(), 1, "Xray restarted");
        // She pays, and her app does not have to be switched off and on.
        wanted.inbounds[1].users.push(anna.clone());
        node.apply(&wanted).await;
        assert!(anna_device.works(origin).await, "the app would have to connect anew");
        // With another id it does.
        wanted.inbounds[1].users[1].uuid = common::user("u1").uuid;
        node.apply(&wanted).await;
        assert!(!anna_device.works(origin).await, "the old link still works");
        wanted.inbounds[1].users.pop();
        node.apply(&wanted).await;
        assert!(alive(&mut ben_call).await);
    }

    // The listener changes: from now on its packets look like noise.
    let starts = node.starts();
    let (listener, pin) = hysteria("in-2", port, "p@ss", vec![ben.clone()]);
    node.apply(&state(vec![wanted.inbounds[0].clone(), listener])).await;
    let status = node.view.status().await;
    assert_eq!((status.error, status.inbound_errors, node.starts()), (None, vec![], starts));
    assert!(!ben_device.works(origin).await);
    let ben_device = Device::connect_hysteria(&xray, port, &pin, "p@ss", &ben).await;
    assert!(ben_device.works(origin).await);
}

/// A customer's further link: the same id with another number in it.
fn link(user: &UserSpec, route: u16) -> UserSpec {
    let id = with_route(user.uuid.parse().unwrap(), route);
    UserSpec { uuid: id.to_string(), ..user.clone() }
}

fn exit(id: i64, server: &Socks, (username, password): (&str, &str), udp: bool) -> ExitSpec {
    ExitSpec {
        id,
        host: "127.0.0.1".into(),
        port: server.port,
        username: username.into(),
        password: password.into(),
        udp,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn customers_leave_through_their_exits_and_never_past_them() {
    let Some(xray) = xray() else { return };
    let local = Ipv4Addr::LOCALHOST.into();
    let (decoy, site, keys) = (decoy_site().await, origin_at(local).await, keys());
    let udp_site = udp_origin_at(local).await;
    let (one, two) = (("anna", "p@ss:1 ö"), ("bert", "zwei"));
    let first = Socks::start(one.0, one.1, [127, 0, 0, 2], true).await;
    let second = Socks::start(two.0, two.1, [127, 0, 0, 3], false).await;
    let third = Socks::start("", "", [127, 0, 0, 4], true).await;

    // Anna has two links with an exit each, Ben has none.
    let (anna, ben) = (user("u1"), user("u2"));
    let line = |user: &UserSpec, route: Option<u16>, way: Way| LineSpec {
        key: user.key.clone(),
        route: route.unwrap_or(route_of(user.uuid.parse().unwrap())),
        way,
    };
    let port = free_port();
    let node = Node::start(&xray);
    let users = vec![anna.clone(), ben.clone()];
    let (listener, pin) = hysteria("in-2", port, "", users.clone());
    let mut wanted = state(vec![inbound("in-1", port, &keys, decoy, users), listener]);
    wanted.exits = vec![exit(1, &first, one, true), exit(2, &second, two, false)];
    wanted.lines = vec![line(&anna, None, Way::Exit(1)), line(&anna, Some(0x4002), Way::Exit(2))];
    node.apply(&wanted).await;
    let status = node.view.status().await;
    assert_eq!((status.error, status.inbound_errors), (None, vec![]));

    let vless = async |user: &UserSpec| Device::connect(&xray, port, &keys.public, user).await;
    let hy2 = async |user: &UserSpec| Device::connect_hysteria(&xray, port, &pin, "", user).await;
    let (anna_2, anna_3) = (link(&anna, 0x4002), link(&anna, 0x4003));
    let [mut ones, mut twos, mut plain, mut unknown] = [vec![], vec![], vec![], vec![]];
    for (list, user) in
        [(&mut ones, &anna), (&mut twos, &anna_2), (&mut plain, &ben), (&mut unknown, &anna_3)]
    {
        list.push(vless(user).await);
        list.push(hy2(user).await);
    }
    // It takes apps half a minute to notice that a Hysteria2 server started again.
    let connected_anew =
        async || [hy2(&anna).await, hy2(&anna_2).await, hy2(&ben).await, hy2(&anna_3).await];
    // A name server that repeats the question, which is the right form for an answer.
    let name_server = ([203, 0, 113, 53], 53).into();
    second.redirect("203.0.113.53:53", site.port());
    let question = b"\x12\x34\x01\0\0\x01\0\0\0\0\0\0\x07example\x03com\0\0\x01\0\x01";
    for i in 0..2 {
        assert_eq!(ones[i].seen_as(site).await, "127.0.0.2");
        assert_eq!(twos[i].seen_as(site).await, "127.0.0.3");
        assert_eq!(plain[i].seen_as(site).await, "127.0.0.1");
        assert_eq!(unknown[i].seen_as(site).await, "", "a link nobody gave out");
        assert_eq!(ones[i].ask_udp(udp_site, b"who").await.unwrap(), b"127.0.0.2");
        assert_eq!(plain[i].ask_udp(udp_site, b"who").await.unwrap(), b"127.0.0.1");
        // No UDP there. Names are looked up through it over TCP, and nothing else gets out.
        assert_eq!(twos[i].ask_udp(name_server, question).await.unwrap(), question);
        assert!(twos[i].ask_udp(udp_site, b"who").await.is_err());
    }
    assert!(second.log().contains(&"tcp 203.0.113.53:53".to_string()));

    ones[0].download(site, 1_000_000).await.unwrap();
    let used = node.view.take_traffic().await;
    let first_exit = used.exits.iter().find(|t| t.key == "1").unwrap();
    assert!((1_000_000..1_020_000).contains(&first_exit.down), "counted {}", first_exit.down);
    let mut numbers: Vec<_> = used.exits.iter().map(|t| t.key.as_str()).collect();
    numbers.sort();
    assert_eq!(numbers, ["1", "2"]);

    // Another server takes over behind the first link, while everyone goes on with the rest. The
    // customer's app does not have to do anything.
    let mut anna_calls = [ones[0].open(site).await.unwrap(), ones[1].open(site).await.unwrap()];
    let mut ben_calls = [plain[0].open(site).await.unwrap(), plain[1].open(site).await.unwrap()];
    for call in anna_calls.iter_mut().chain(&mut ben_calls) {
        assert!(alive(call).await);
    }
    wanted.exits[0] = exit(1, &third, ("", ""), true);
    node.apply(&wanted).await;
    if !cuts_off() {
        [ones[1], twos[1], plain[1], unknown[1]] = connected_anew().await;
    }
    for i in 0..2 {
        assert_eq!(ones[i].seen_as(site).await, "127.0.0.4", "device {i}");
        assert_eq!(twos[i].seen_as(site).await, "127.0.0.3", "device {i}");
        assert_eq!(plain[i].seen_as(site).await, "127.0.0.1", "device {i}");
        assert!(!alive(&mut anna_calls[i]).await, "a connection went on through the old exit");
    }
    if cuts_off() {
        for call in &mut ben_calls {
            assert!(alive(call).await, "a change for one dropped another one's connection");
        }
        assert_eq!(node.starts(), 1, "Xray restarted");
    }
    let outbounds = async || {
        let mut tags = XrayApi::connect(&node.api).await.unwrap().outbound_tags().await.unwrap();
        tags.retain(|t| t.starts_with("exit-"));
        tags.len()
    };
    let own = if cuts_off() { 4 } else { 0 };
    assert_eq!(outbounds().await, 3 + own, "one for the first exit, two for the second");

    // Ben gets an exit, Anna's first is switched off, her second one starts to forward UDP.
    let starts = node.starts();
    wanted.exits.remove(0);
    wanted.exits[0].udp = true;
    wanted.lines[0].way = Way::Closed;
    wanted.lines.push(line(&ben, None, Way::Exit(2)));
    let mut anna_calls = [ones[0].open(site).await.unwrap(), ones[1].open(site).await.unwrap()];
    for call in &mut anna_calls {
        assert!(alive(call).await);
    }
    node.apply(&wanted).await;
    if !cuts_off() {
        [ones[1], twos[1], plain[1], unknown[1]] = connected_anew().await;
    }
    for i in 0..2 {
        assert_eq!(ones[i].seen_as(site).await, "", "past the exit, device {i}");
        assert_eq!(plain[i].seen_as(site).await, "127.0.0.3", "device {i}");
        assert_eq!(twos[i].seen_as(site).await, "127.0.0.3", "device {i}");
        assert!(!alive(&mut anna_calls[i]).await, "a connection went on through the old exit");
    }
    for (i, call) in ben_calls.iter_mut().enumerate() {
        assert!(!alive(call).await, "a connection went on without the exit, device {i}");
    }
    // Those who come over Hysteria2 do not share theirs.
    let own = |ways: usize| if cuts_off() { ways } else { 0 };
    assert_eq!(outbounds().await, 1 + own(2));

    // Everything back to normal, and the restart in between changes nothing.
    wanted.exits.clear();
    wanted.lines = vec![line(&anna, None, Way::Node)];
    node.apply(&wanted).await;
    assert_eq!(outbounds().await, if cuts_off() { 2 } else { 0 });
    if cuts_off() {
        assert_eq!(node.starts(), starts, "Xray restarted");
    }
    wanted.exits = vec![exit(7, &second, two, false)];
    wanted.lines.push(line(&anna, Some(0x4002), Way::Exit(7)));
    wanted.log_connections = true;
    node.apply(&wanted).await;
    [ones[1], twos[1], plain[1], unknown[1]] = connected_anew().await;
    for i in 0..2 {
        assert_eq!(ones[i].seen_as(site).await, "127.0.0.1");
        assert_eq!(twos[i].seen_as(site).await, "127.0.0.3");
        assert_eq!(unknown[i].seen_as(site).await, "");
        assert_eq!(plain[i].seen_as(site).await, "127.0.0.1");
    }
    let status = node.view.status().await;
    assert_eq!((status.state, status.error), (XrayState::Running, None));

    // The SOCKS5 server goes away. Its customers get nothing, least of all the server's address.
    wanted.exits[0].password = "changed".into();
    node.apply(&wanted).await;
    assert_eq!(
        (twos[0].seen_as(site).await, twos[1].seen_as(site).await),
        (String::new(), String::new())
    );
    assert_eq!(ones[0].seen_as(site).await, "127.0.0.1");
}

/// Over Hysteria2 an app signs in once. Cutting a customer off must not leave it with a session in
/// which nothing works any more.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_pays_goes_on_where_they_were_cut_off() {
    let Some(xray) = xray() else { return };
    let local = Ipv4Addr::LOCALHOST.into();
    let site = origin_at(local).await;
    let udp_site = udp_origin_at(local).await;
    let login = ("anna", "secret");
    let first = Socks::start(login.0, login.1, [127, 0, 0, 2], true).await;
    let second = Socks::start(login.0, login.1, [127, 0, 0, 3], true).await;

    // Anna has an exit for herself, Ben and Carl share one, Dora has none.
    let all = [user("u1"), user("u2"), user("u3"), user("u4")];
    let addresses = ["127.0.0.2", "127.0.0.3", "127.0.0.3", "127.0.0.1"];
    let line = |user: &UserSpec, id: i64| LineSpec {
        key: user.key.clone(),
        route: route_of(user.uuid.parse().unwrap()),
        way: Way::Exit(id),
    };
    let port = free_port();
    let node = Node::start(&xray);
    let (listener, pin) = hysteria("in-2", port, "", all.to_vec());
    let mut everyone = state(vec![listener]);
    everyone.exits = vec![exit(1, &first, login, true), exit(2, &second, login, true)];
    everyone.lines = vec![line(&all[0], 1), line(&all[1], 2), line(&all[2], 2)];
    node.apply(&everyone).await;
    let mut devices = vec![];
    for user in &all {
        devices.push(Device::connect_hysteria(&xray, port, &pin, "", user).await);
    }

    // Everyone but Carl runs out of time, twice.
    for round in 1..=2 {
        let mut calls = vec![];
        for (device, address) in devices.iter().zip(addresses) {
            assert_eq!(device.seen_as(site).await, address, "round {round}");
            assert_eq!(device.ask_udp(udp_site, b"who").await.unwrap(), address.as_bytes());
            calls.push(device.open(site).await.unwrap());
            assert!(alive(calls.last_mut().unwrap()).await);
        }
        let mut carl = everyone.clone();
        carl.inbounds[0].users.retain(|u| u.key == "u3");
        carl.lines.retain(|l| l.key == "u3");
        carl.exits.remove(0);
        node.apply(&carl).await;
        node.view.take_traffic().await;
        if !cuts_off() {
            // Such a version has to restart for that, and apps take half a minute to notice.
            for (device, user) in devices.iter_mut().zip(&all) {
                *device = Device::connect_hysteria(&xray, port, &pin, "", user).await;
            }
        }
        for (i, device) in devices.iter().enumerate() {
            let carl = i == 2;
            assert_eq!(alive(&mut calls[i]).await, carl && cuts_off(), "connection {i}");
            assert_eq!(device.seen_as(site).await, if carl { addresses[i] } else { "" }, "{i}");
            assert_eq!(device.ask_udp(udp_site, b"who").await.is_ok(), carl, "UDP {i}");
        }
        // What their apps keep trying counts for nothing.
        let used = node.view.take_traffic().await;
        let users: Vec<_> = used.users.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(users, ["u3"]);
        assert!(node.view.online().await.iter().all(|o| o.key == "u3"));

        // They pay, and their apps go on.
        node.apply(&everyone).await;
        for (i, (device, address)) in devices.iter().zip(addresses).enumerate() {
            assert_eq!(device.seen_as(site).await, address, "back again, {i}");
        }
        if cuts_off() {
            assert!(alive(&mut calls[2]).await);
            assert_eq!(node.starts(), 1, "Xray restarted");
        }
    }

    // Rules of the admin can send Dora through outbounds that others need as well. She is cut off
    // all the same.
    everyone.routing.custom_rules = vec![serde_json::json!({
        "type": "field", "port": site.port(), "outboundTag": "direct"
    })];
    node.apply(&everyone).await;
    let mut calls =
        vec![devices[0].open(site).await.unwrap(), devices[3].open(site).await.unwrap()];
    for call in &mut calls {
        assert!(alive(call).await);
    }
    everyone.inbounds[0].users.retain(|u| u.key != "u1" && u.key != "u4");
    everyone.lines.remove(0);
    node.apply(&everyone).await;
    for (i, call) in calls.iter_mut().enumerate() {
        assert!(!alive(call).await, "a connection went on after the end, {i}");
    }
    assert_eq!(devices[3].seen_as(site).await, "");
    let status = node.view.status().await;
    assert_eq!((status.state, status.error), (XrayState::Running, None));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_old_version_serves_until_the_new_one_is_there() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let (anna, ben) = (user("u1"), user("u2"));
    let port = free_port();
    let node = Node::start(&xray);
    // The way it starts after a reboot in the middle of an update: something else than wanted is
    // installed. There is no such version, so fetching it takes forever.
    let mut wanted = state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone()])]);
    wanted.xray_version = "99.1.1".into();
    node.apply(&wanted).await;
    let anna_device = Device::connect(&xray, port, &keys.public, &anna).await;
    let ben_device = Device::connect(&xray, port, &keys.public, &ben).await;
    assert!(anna_device.works(origin).await);

    // Customers still come and go meanwhile.
    wanted.inbounds[0].users = vec![ben.clone()];
    node.apply(&wanted).await;
    assert!(!anna_device.works(origin).await, "a removed customer still gets through");
    assert!(ben_device.works(origin).await);
    let status = node.view.status().await;
    assert_eq!((status.state, &*status.version), (XrayState::Running, &*version()));
    assert_eq!(status.installing.expect("is being installed").version, "99.1.1");

    wanted.xray_version = version();
    node.apply(&wanted).await;
    assert!(node.view.status().await.installing.is_none());
    assert!(ben_device.works(origin).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn traffic_is_counted_exactly_and_survives_a_restart() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let anna = user("u1");
    let port = free_port();
    let node = Node::start(&xray);
    let mut wanted = state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone()])]);
    node.apply(&wanted).await;
    let device = Device::connect(&xray, port, &keys.public, &anna).await;

    device.download(origin, 3_000_000).await.unwrap();
    let first = node.view.take_traffic().await;
    let used = &first.users[0];
    assert_eq!(used.key, "u1");
    assert!((3_000_000..3_010_000).contains(&used.down), "counted {}", used.down);
    assert_eq!(first.inbounds[0].key, "in-1");
    assert!(first.inbounds[0].down >= 3_000_000);
    assert!(node.view.take_traffic().await.users.iter().all(|t| t.down < 1000), "counted twice");

    // Traffic not yet read when Xray has to restart (new outbound) must not get lost.
    device.download(origin, 2_000_000).await.unwrap();
    wanted.routing.custom_outbounds = vec![json!({ "tag": "extra", "protocol": "freedom" })];
    node.apply(&wanted).await;
    assert!(device.works(origin).await);
    let down: u64 = node.view.take_traffic().await.users.iter().map(|t| t.down).sum();
    assert!((2_000_000..2_010_000).contains(&down), "counted {down}");
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_are_written_down_only_when_asked_to() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let (anna, ben) = (user("u1"), user("u12"));
    let port = free_port();
    let node = Node::start(&xray);
    let users = vec![anna.clone(), ben.clone()];
    let mut wanted = state(vec![inbound("in-1", port, &keys, decoy, users)]);
    node.apply(&wanted).await;
    let anna_device = Device::connect(&xray, port, &keys.public, &anna).await;
    let ben_device = Device::connect(&xray, port, &keys.public, &ben).await;
    assert!(anna_device.works(origin).await);
    assert!(node.view.find_logs(100, "accepted", &[]).is_empty(), "logged without being asked");

    wanted.log_connections = true;
    node.apply(&wanted).await;
    assert!(anna_device.works(origin).await && ben_device.works(origin).await);
    let of = |key: &str| node.view.find_logs(100, "nothing has this text", &[key.to_string()]);
    let (anna_lines, ben_lines) = (of("u1"), of("u12"));
    let place = format!(":{}", origin.port());
    for (lines, key) in [(&anna_lines, "u1"), (&ben_lines, "u12")] {
        assert!(!lines.is_empty(), "nothing about {key}");
        for line in lines {
            assert!(line.contains(&place), "{line}");
            assert_eq!(customer_in_log(line).unwrap().1, key);
        }
    }
    let all = node.view.find_logs(100, "ACCEPTED", &[]);
    assert_eq!(all.len(), anna_lines.len() + ben_lines.len());
    assert_eq!(
        node.view.find_logs(1, "accepted", &[]),
        all[all.len() - 1..],
        "the newest come first"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_over_the_limit_is_refused_while_others_keep_working() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let (anna, ben) = (user("u1"), user("u2"));
    let port = free_port();
    let node = Node::start(&xray);
    let mut wanted =
        state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone(), ben.clone()])]);
    node.apply(&wanted).await;
    let anna_device = Device::connect(&xray, port, &keys.public, &anna).await;
    let ben_device = Device::connect(&xray, port, &keys.public, &ben).await;
    assert!(anna_device.works(origin).await && ben_device.works(origin).await);

    // Same address for both: only Anna's traffic from it may be refused.
    wanted.routing.blocked_ips = vec![BlockedIp { key: "u1".into(), ip: lan_ip().to_string() }];
    node.apply(&wanted).await;
    assert!(!anna_device.works(origin).await);
    assert!(ben_device.works(origin).await);

    wanted.routing.blocked_ips.clear();
    node.apply(&wanted).await;
    assert!(anna_device.works(origin).await, "a freed slot should work again");
}

/// Rules about addresses also hold for names, and an exit ends what went elsewhere before.
#[tokio::test(flavor = "multi_thread")]
async fn rules_of_the_admin_hold_over_both_protocols() {
    let Some(xray) = xray() else { return };
    let local = Ipv4Addr::LOCALHOST.into();
    let (decoy, site, keys) = (decoy_site().await, origin_at(local).await, keys());
    let login = ("anna", "secret");
    let server = Socks::start(login.0, login.1, [127, 0, 0, 2], true).await;
    let anna = user("u1");
    let port = free_port();
    let node = Node::start(&xray);
    let (listener, pin) = hysteria("in-2", port, "", vec![anna.clone()]);
    let mut wanted = state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone()]), listener]);
    let devices = async || {
        let hy2 = Device::connect_hysteria(&xray, port, &pin, "", &anna).await;
        [Device::connect(&xray, port, &keys.public, &anna).await, hy2]
    };

    let block = |ip: &str| vec![json!({ "ip": [ip], "outboundTag": "block" })];
    node.apply(&wanted).await;
    let now = devices().await;
    for (rules, open) in
        [(vec![], true), (block("203.0.113.0/24"), true), (block("127.0.0.0/8"), false)]
    {
        wanted.routing.custom_rules = rules;
        node.apply(&wanted).await;
        for (i, device) in now.iter().enumerate() {
            let rules = &wanted.routing.custom_rules;
            assert_eq!(device.works(site).await, open, "device {i}, {rules:?}");
            assert_eq!(device.finds("localhost", site.port()).await, open, "{i}, {rules:?}");
        }
    }
    assert_eq!(node.starts(), 1, "Xray restarted");

    // A site leaves through an outbound that everyone shares, until Anna gets an exit.
    let allow = json!([{ "action": "allow" }]);
    let settings = json!({ "firewall": allow, "finalRules": allow });
    wanted.routing.custom_outbounds =
        vec![json!({ "tag": "other", "protocol": "freedom", "settings": settings })];
    wanted.routing.custom_rules = vec![json!({ "port": site.port(), "outboundTag": "other" })];
    node.apply(&wanted).await;
    let now = devices().await;
    let mut calls = [now[0].open(site).await.unwrap(), now[1].open(site).await.unwrap()];
    for call in &mut calls {
        assert!(alive(call).await);
    }
    wanted.exits = vec![exit(1, &server, login, true)];
    let route = route_of(anna.uuid.parse().unwrap());
    wanted.lines = vec![LineSpec { key: anna.key.clone(), route, way: Way::Exit(1) }];
    node.apply(&wanted).await;
    for (i, call) in calls.iter_mut().enumerate() {
        assert!(!alive(call).await, "device {i} is still seen under the server's address");
    }
    for device in devices().await {
        assert_eq!(device.seen_as(site).await, "127.0.0.2");
    }

    // The node's own network stays closed, also for names that lead there.
    wanted.exits.clear();
    wanted.lines.clear();
    wanted.routing = RoutingSpec { block_private: true, ..Default::default() };
    node.apply(&wanted).await;
    for (i, device) in devices().await.iter().enumerate() {
        assert!(!device.works(site).await, "device {i}");
        assert!(!device.finds("localhost", site.port()).await, "device {i}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn private_addresses_and_bittorrent_are_refused() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let anna = user("u1");
    let port = free_port();
    let node = Node::start(&xray);
    let mut wanted = state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone()])]);
    node.apply(&wanted).await;
    let device = Device::connect(&xray, port, &keys.public, &anna).await;

    let mut torrent = device.open(origin).await.unwrap();
    torrent.write_all(b"\x13BitTorrent protocol").await.unwrap();
    assert!(!alive(&mut torrent).await, "a BitTorrent handshake got through");
    assert!(device.works(origin).await);

    // With protection on, customers cannot reach services on the server's own network.
    wanted.routing.block_private = true;
    node.apply(&wanted).await;
    assert_eq!(node.view.status().await.state, XrayState::Running);
    assert!(!device.works(origin).await, "a private address was reachable through the proxy");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_taken_port_only_affects_its_own_listener_and_recovers_by_itself() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let anna = user("u1");
    let (good, taken) = (free_port(), free_port());
    // What moving from 3x-ui looks like: the old service still holds the port.
    let old_service = tokio::net::TcpListener::bind(("0.0.0.0", taken)).await.unwrap();
    let node = Node::start(&xray);
    node.apply(&state(vec![
        inbound("in-1", good, &keys, decoy, vec![anna.clone()]),
        inbound("in-2", taken, &keys, decoy, vec![anna.clone()]),
    ]))
    .await;
    let status = node.view.status().await;
    assert_eq!(status.state, XrayState::Running);
    assert_eq!(status.inbound_errors.len(), 1);
    assert_eq!(status.inbound_errors[0].tag, "in-2");
    assert!(status.inbound_errors[0].error.contains("already used"), "{status:?}");
    assert!(Device::connect(&xray, good, &keys.public, &anna).await.works(origin).await);

    drop(old_service);
    let device = Device::connect(&xray, taken, &keys.public, &anna).await;
    let mut recovered = false;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if device.works(origin).await {
            recovered = true;
            break;
        }
    }
    assert!(recovered, "the listener did not come up after the port was freed");
    assert!(node.view.status().await.inbound_errors.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_custom_config_never_takes_a_working_node_down() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, keys) = (decoy_site().await, origin().await, keys());
    let (anna, ben) = (user("u1"), user("u2"));
    let port = free_port();
    let node = Node::start(&xray);
    let mut wanted = state(vec![inbound("in-1", port, &keys, decoy, vec![anna.clone()])]);
    node.apply(&wanted).await;
    let anna_device = Device::connect(&xray, port, &keys.public, &anna).await;
    let ben_device = Device::connect(&xray, port, &keys.public, &ben).await;
    assert!(anna_device.works(origin).await);

    // A typo in a custom outbound, together with a customer change that still has to happen.
    wanted.routing.custom_outbounds = vec![json!({ "tag": "warp", "protocol": "wiregard" })];
    wanted.inbounds[0].users = vec![ben.clone()];
    node.apply(&wanted).await;
    let status = node.view.status().await;
    assert_eq!(status.state, XrayState::Running);
    let error = status.error.expect("the problem is reported");
    assert!(error.contains("wiregard"), "{error}");
    assert!(!anna_device.works(origin).await, "a removed customer still gets through");
    assert!(ben_device.works(origin).await);

    // Every version accepts this one at first sight and then does not start with it: the tag
    // is taken. Trying it once more would cut everyone off for nothing.
    wanted.routing.custom_outbounds = vec![json!({ "tag": "direct", "protocol": "freedom" })];
    wanted.inbounds[0].users = vec![anna.clone()];
    node.apply(&wanted).await;
    let before = node.starts();
    wanted.inbounds[0].users = vec![anna.clone(), ben.clone()];
    node.apply(&wanted).await;
    assert_eq!(node.starts(), before);
    let status = node.view.status().await;
    assert_eq!(status.state, XrayState::Running);
    assert!(status.error.expect("the problem is reported").contains("direct"));
    assert!(anna_device.works(origin).await && ben_device.works(origin).await);

    // A rule that is broken, without any new outbound.
    wanted.routing.custom_outbounds.clear();
    wanted.routing.custom_rules =
        vec![json!({ "domain": ["geosite:no-such-list"], "outboundTag": "direct" })];
    node.apply(&wanted).await;
    let status = node.view.status().await;
    assert!(status.state == XrayState::Running && status.error.is_some(), "{status:?}");
    assert!(anna_device.works(origin).await);

    // A listener Xray does not accept only affects itself.
    let mut odd = inbound("in-2", free_port(), &keys, decoy, vec![anna.clone()]);
    if let Protocol::Vless { private_key, .. } = &mut odd.protocol {
        *private_key = "not a key".into();
    }
    wanted.inbounds.push(odd);
    node.apply(&wanted).await;
    assert!(anna_device.works(origin).await);
    let before = node.starts();
    node.apply(&wanted).await;
    assert_eq!(node.starts(), before, "restarted for a listener that cannot work");
    wanted.inbounds.pop();

    // The server restarts with the broken rule still in place.
    let (tx, rx) = tokio::sync::oneshot::channel();
    node.core.send(Msg::Stop(tx)).await.unwrap();
    rx.await.unwrap();
    assert!(!anna_device.works(origin).await);
    let node = Node::start_in(node.dir);
    node.apply(&wanted).await;
    let status = node.view.status().await;
    assert!(status.state == XrayState::Running && status.error.is_some(), "{status:?}");
    assert!(anna_device.works(origin).await);

    // Private keys must not be readable by other accounts on the server.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(node.dir.0.join("config.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
    #[cfg(not(unix))]
    assert!(node.dir.0.join("config.json").exists());
}
