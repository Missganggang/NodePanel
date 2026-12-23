//! The contract between the panel and its agents.
//!
//! The panel never tells an agent *how* to change Xray. It publishes the state the node should be
//! in, and the agent works out the difference. That keeps the two sides in step after restarts,
//! lost connections or missed messages.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Seconds between agent reports.
pub const REPORT_INTERVAL_SECS: u64 = 10;
/// Longest time the panel holds an agent's watch request open.
pub const WATCH_HOLD_SECS: u64 = 25;
/// Error code for a server that was deleted while it was out of reach.
pub const NODE_REMOVED: &str = "node_removed";

/// Everything a node should be running.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DesiredState {
    pub xray_version: String,
    pub inbounds: Vec<InboundSpec>,
    pub routing: RoutingSpec,
    /// Whether Xray writes down which customer connects where.
    #[serde(default)]
    pub log_connections: bool,
}

/// One VLESS + TCP + REALITY listener.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboundSpec {
    pub tag: String,
    /// Empty means every address.
    pub listen: String,
    pub port: u16,
    /// REALITY destination as `host:port`.
    pub dest: String,
    pub server_names: Vec<String>,
    pub private_key: String,
    pub short_ids: Vec<String>,
    pub flow: String,
    pub users: Vec<UserSpec>,
}

impl InboundSpec {
    /// True when two specs differ only in their user list, so users can be changed in place.
    pub fn same_listener(&self, other: &Self) -> bool {
        self.tag == other.tag
            && self.listen == other.listen
            && self.port == other.port
            && self.dest == other.dest
            && self.server_names == other.server_names
            && self.private_key == other.private_key
            && self.short_ids == other.short_ids
            && self.flow == other.flow
    }
}

/// A customer as Xray sees one. `key` is `u<id>`: names can change and may hold characters that
/// would break Xray's stat names, ids cannot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSpec {
    pub key: String,
    pub uuid: String,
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
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BlockedIp {
    pub key: String,
    pub ip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollRequest {
    pub token: String,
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
    /// Replaces the agent binary with the panel's and restarts it.
    UpgradeAgent {
        sha256: String,
    },
    /// The server was removed from the panel: stop serving customers and forget the panel.
    Leave,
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
}
