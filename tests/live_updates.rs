//! What customers notice when the panel changes something, tested against the real Xray.

mod common;

use common::*;
use nodepanel::{
    agent::{
        AgentConfig,
        client::PanelClient,
        core::{Core, CoreView, Msg},
        install::Installer,
    },
    shared::{BlockedIp, DesiredState, RoutingSpec, XrayState, customer_in_log},
    xray::api::ApiAddr,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::{io::AsyncWriteExt, sync::mpsc};

struct Node {
    core: mpsc::Sender<Msg>,
    view: Arc<CoreView>,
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
        let core = Core::spawn(dir.0.clone(), api, installer, view.clone());
        Self { core, view, dir }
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
        log_connections: false,
    }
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
    if nodepanel::xray::release::is_older(&version(), "26.12.22") {
        // Such a version has to restart for that, so everyone connects anew.
        assert!(ben_device.works(origin).await);
        return;
    }
    assert!(alive(&mut ben_call).await, "removing a customer dropped another one's connection");
    assert!(
        node.view.logs(1000).iter().filter(|l| l.starts_with("---")).count() == 1,
        "Xray restarted"
    );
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
    let starts = || node.view.logs(1000).iter().filter(|l| l.starts_with("--- starting")).count();
    let before = starts();
    wanted.inbounds[0].users = vec![anna.clone(), ben.clone()];
    node.apply(&wanted).await;
    assert_eq!(starts(), before);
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
    odd.private_key = "not a key".into();
    wanted.inbounds.push(odd);
    node.apply(&wanted).await;
    assert!(anna_device.works(origin).await);
    let before = starts();
    node.apply(&wanted).await;
    assert_eq!(starts(), before, "restarted for a listener that cannot work");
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
