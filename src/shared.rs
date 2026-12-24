//! The contract between the panel and its agents.
//!
//! The panel never tells an agent *how* to change Xray. It publishes the state the node should be
//! in, and the agent works out the difference. That keeps the two sides in step after restarts,
//! lost connections or missed messages.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Seconds between agent reports.
pub const REPORT_INTERVAL_SECS: u64 = 10;
/// Longest time the panel holds an agent's watch request open.
pub const WATCH_HOLD_SECS: u64 = 25;
/// Error code for a server that was deleted while it was out of reach.
pub const NODE_REMOVED: &str = "node_removed";
/// What an agent of this version understands, told with every request for news.
///
/// The first agents told nothing. They know VLESS listeners only, and would send customers who
/// have an exit out under the server's own address, so they must not get to see either.
pub const AGENT_LEVEL: u32 = 2;

/// Everything a node should be running.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DesiredState {
    pub xray_version: String,
    pub inbounds: Vec<InboundSpec>,
    #[serde(default)]
    pub exits: Vec<ExitSpec>,
    /// Which links leave through which exit. Customers without an entry leave from the node itself.
    #[serde(default)]
    pub lines: Vec<LineSpec>,
    pub routing: RoutingSpec,
    /// Whether Xray writes down which customer connects where.
    #[serde(default)]
    pub log_connections: bool,
}

/// One listener.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboundSpec {
    pub tag: String,
    /// Empty means every address.
    pub listen: String,
    pub port: u16,
    pub users: Vec<UserSpec>,
    #[serde(flatten)]
    pub protocol: Protocol,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Protocol {
    /// VLESS + TCP + REALITY.
    Vless {
        /// REALITY destination as `host:port`.
        dest: String,
        server_names: Vec<String>,
        private_key: String,
        short_ids: Vec<String>,
        flow: String,
    },
    /// Hysteria2, over UDP.
    Hysteria {
        /// The site the server passes itself off as. The certificate carries its name.
        server_name: String,
        certificate: String,
        certificate_key: String,
        /// Password that makes packets look like noise; empty means they look like HTTP/3.
        obfs: String,
    },
}

impl InboundSpec {
    /// True when two specs differ only in their user list, so users can be changed in place.
    pub fn same_listener(&self, other: &Self) -> bool {
        (&self.tag, &self.listen, self.port) == (&other.tag, &other.listen, other.port)
            && self.protocol == other.protocol
    }

    pub fn is_udp(&self) -> bool {
        matches!(self.protocol, Protocol::Hysteria { .. })
    }
}

/// A customer as Xray sees one. `key` is `u<id>`: names can change and may hold characters that
/// would break Xray's stat names, ids cannot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSpec {
    pub key: String,
    pub uuid: String,
}

/// A SOCKS5 server that customers leave through, so that sites see its address.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitSpec {
    pub id: i64,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    /// Whether it forwards UDP. If not, names are looked up through it over TCP, and all other UDP
    /// is refused: sent from the node itself, it would give away the node's address.
    #[serde(default)]
    pub udp: bool,
}

/// Where the connections of one link leave.
///
/// The links of a customer differ in the third group of the id. Xray does not look at it to
/// recognise the customer, but hands it to the routing rules as a number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineSpec {
    /// The customer, as in [`UserSpec`].
    pub key: String,
    /// One of [`EXTRA_ROUTES`], or anything else for the customer's first link, which keeps the
    /// id it always had.
    pub route: u16,
    pub way: Way,
}

/// The numbers of a customer's further links.
pub const EXTRA_ROUTES: std::ops::RangeInclusive<u16> = 0x4000..=0x40FF;

/// The number in an id.
pub fn route_of(id: Uuid) -> u16 {
    let bytes = id.as_bytes();
    u16::from_be_bytes([bytes[6], bytes[7]])
}

/// The id of the same customer with another number in it.
pub fn with_route(id: Uuid, route: u16) -> Uuid {
    let mut bytes = id.into_bytes();
    bytes[6..8].copy_from_slice(&route.to_be_bytes());
    Uuid::from_bytes(bytes)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    /// Through the exit with this number.
    Exit(i64),
    /// From the node itself.
    Node,
    /// The exit is switched off. Nothing leaves at all.
    Closed,
}

/// Splits a line of Xray's connection log into the part before the customer and the customer's key.
pub fn customer_in_log(line: &str) -> Option<(&str, &str)> {
    line.rsplit_once(" email: ")
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoutingSpec {
    pub block_private: bool,
    pub block_bittorrent: bool,
    /// Devices over a customer's limit. Only that customer's traffic from that address is refused.
    pub blocked_ips: Vec<BlockedIp>,
    /// Extra Xray outbounds and rules, exactly as written in Xray's own JSON format.
    pub custom_outbounds: Vec<Value>,
    pub custom_rules: Vec<Value>,
    /// Customers who are not served over Hysteria2 any more while their apps are still signed in.
    /// The agent keeps this list for itself.
    #[serde(skip)]
    pub shut_out: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BlockedIp {
    pub key: String,
    pub ip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollRequest {
    pub token: String,
    /// Hash of the secret this machine had until now. It tells a machine that joins once more from
    /// one that takes the place of another.
    #[serde(default)]
    pub before: Option<String>,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub agent_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollReply {
    pub node_id: i64,
    pub secret: String,
}

/// Agents are updated after the panel, and from the panel, so a report has to be understood
/// whatever version it comes from: new parts are optional, and unknown words mean the default.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    /// Revision of the last state the agent received.
    pub rev: String,
    /// Counted exactly once: the agent resends a batch under the same id until it is accepted.
    pub batch: Option<TrafficBatch>,
    pub online: Vec<OnlineUser>,
    pub system: SystemStats,
    pub xray: XrayStatus,
    pub agent: AgentInfo,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentInfo {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub hostname: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrafficBatch {
    pub id: String,
    pub users: Vec<Traffic>,
    pub inbounds: Vec<Traffic>,
    /// By the exit's number.
    #[serde(default)]
    pub exits: Vec<Traffic>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Traffic {
    pub key: String,
    pub up: u64,
    pub down: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnlineUser {
    pub key: String,
    pub ips: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemStats {
    pub cpu_percent: f32,
    pub cpu_cores: usize,
    pub load1: f64,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disk_used: u64,
    pub disk_total: u64,
    /// Bytes per second across all network interfaces.
    pub net_rx_rate: u64,
    pub net_tx_rate: u64,
    pub uptime_secs: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XrayState {
    Running,
    Error,
    #[default]
    #[serde(other)]
    Stopped,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XrayStatus {
    pub state: XrayState,
    pub version: String,
    pub uptime_secs: u64,
    pub error: Option<String>,
    /// A version on its way. Until it is there, the one before it goes on serving.
    pub installing: Option<Installing>,
    /// Listeners that could not start, for example because the port is taken. The rest keep running.
    pub inbound_errors: Vec<InboundError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Installing {
    pub version: String,
    /// Why the last attempt failed. There is always a next one.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboundError {
    pub tag: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WatchReply {
    pub rev: String,
    /// Present only when it differs from the revision the agent already has.
    pub state: Option<DesiredState>,
    pub commands: Vec<Command>,
    /// Where the panel can be reached now, so agents follow a changed address or certificate.
    pub panel: Option<PanelAddress>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelAddress {
    pub url: String,
    /// Keys to recognise the panel by: the one of its certificate, unless a reverse proxy handles
    /// TLS, and its own, which it can always go back to.
    #[serde(default)]
    pub pins: Vec<String>,
    /// Where everybody else finds the panel, for an agent beside it: one day the panel may move to
    /// another machine, and the agent stays behind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_outside: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub id: String,
    pub action: Action,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    RestartXray,
    /// The newest lines that contain `find` or belong to one of these customers.
    Logs {
        lines: usize,
        find: String,
        users: Vec<String>,
    },
    /// Checks from the node's own network whether a site works as a REALITY destination.
    CheckTarget {
        host: String,
    },
    /// Asks the node's Xray whether it accepts these outbounds and rules, without applying them.
    TestRouting {
        routing: RoutingSpec,
    },
    /// Logs in to these SOCKS5 servers. A complete check also finds out which address sites see.
    /// Not for the first agents, see [`AGENT_LEVEL`].
    CheckExits {
        exits: Vec<ExitSpec>,
        complete: bool,
    },
    /// Replaces the agent binary with the panel's and restarts it.
    UpgradeAgent {
        sha256: String,
    },
    /// The server was removed from the panel: stop serving customers and forget the panel.
    Leave,
}

/// What a node found out about an exit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExitCheck {
    pub id: i64,
    /// Why it does not work.
    pub error: Option<String>,
    /// How long the SOCKS5 server takes to open a connection.
    pub latency_ms: u64,
    /// Only a complete check tells the rest.
    pub seen: Option<ExitSeen>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExitSeen {
    /// The address sites see.
    pub ip: String,
    /// Its country, as two letters.
    pub country: String,
    pub udp: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResult {
    pub ok: bool,
    pub data: Value,
    pub error: Option<String>,
}

impl CommandResult {
    pub fn from_result(result: anyhow::Result<Value>) -> Self {
        match result {
            Ok(data) => Self { ok: true, data, error: None },
            Err(e) => Self { ok: false, data: Value::Null, error: Some(format!("{e:#}")) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reports_from_other_versions_are_understood() {
        let report: Report = serde_json::from_value(json!({
            "rev": "1",
            "agent": { "version": "9.9.9" },
            "xray": { "state": "dancing", "mood": "good" },
            "news": [1],
        }))
        .unwrap();
        assert_eq!(report.agent.version, "9.9.9");
        assert_eq!(report.xray.state, XrayState::Stopped);
    }

    /// An updated agent starts with the state the one before it saved.
    #[test]
    fn the_state_saved_by_the_first_agents_is_understood() {
        let state: DesiredState = serde_json::from_value(json!({
            "xray_version": "26.12.22",
            "inbounds": [{
                "tag": "in-1", "listen": "", "port": 443, "dest": "www.apple.com:443",
                "server_names": ["www.apple.com"], "private_key": "k", "short_ids": ["ab"],
                "flow": "xtls-rprx-vision", "users": [{ "key": "u1", "uuid": "x" }],
            }],
            "routing": {
                "block_private": true, "block_bittorrent": true, "blocked_ips": [],
                "custom_outbounds": [], "custom_rules": [],
            },
        }))
        .unwrap();
        let inbound = &state.inbounds[0];
        assert!(
            matches!(&inbound.protocol, Protocol::Vless { dest, .. } if dest == "www.apple.com:443")
        );
        assert_eq!((inbound.users.len(), state.lines.len()), (1, 0));
        let again: DesiredState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(again, state);
    }
}
