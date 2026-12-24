//! Direct gRPC client for Xray-core's own API: users, listeners, routing rules and statistics.

use super::pb::xray::{
    app::{
        proxyman::command::{
            AddInboundRequest, AddOutboundRequest, AddUserOperation, AlterInboundRequest,
            GetInboundUserRequest, ListInboundsRequest, ListOutboundsRequest, RemoveInboundRequest,
            RemoveOutboundRequest, RemoveUserOperation,
            handler_service_client::HandlerServiceClient,
        },
        router::command::{
            AddRuleRequest, ListRuleRequest, routing_service_client::RoutingServiceClient,
        },
        stats::command::{
            GetUsersStatsRequest, QueryStatsRequest, SysStatsRequest,
            stats_service_client::StatsServiceClient,
        },
    },
    common::{protocol::User, serial::TypedMessage},
    core::{InboundHandlerConfig, OutboundHandlerConfig},
    proxy::{hysteria, vless},
};
use crate::shared::{OnlineUser, Protocol, UserSpec};
use anyhow::{Context, Result};
use prost::Message;
use std::{collections::HashMap, time::Duration};
use tonic::transport::{Channel, Endpoint};

const MAX_MESSAGE: usize = 64 * 1024 * 1024;
const VLESS_ACCOUNT: &str = "xray.proxy.vless.Account";
const HYSTERIA_ACCOUNT: &str = "xray.proxy.hysteria.account.Account";

/// Where Xray's API listens. On Linux this is a socket file only the agent can open, so neither
/// other local users nor traffic passing through the proxy can reach it.
#[derive(Debug, Clone)]
pub enum ApiAddr {
    #[cfg_attr(unix, allow(dead_code))]
    Tcp(std::net::SocketAddr),
    #[cfg(unix)]
    Unix(std::path::PathBuf),
}

impl ApiAddr {
    /// Only this server itself can connect to it.
    pub fn on_free_port() -> Result<Self> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        Ok(Self::Tcp(listener.local_addr()?))
    }

    /// The value for `api.listen` in Xray's config.
    pub fn listen(&self) -> String {
        match self {
            Self::Tcp(addr) => addr.to_string(),
            #[cfg(unix)]
            Self::Unix(path) => path.display().to_string(),
        }
    }
}

#[derive(Clone)]
pub struct XrayApi {
    handler: HandlerServiceClient<Channel>,
    stats: StatsServiceClient<Channel>,
    routing: RoutingServiceClient<Channel>,
}

impl XrayApi {
    pub async fn connect(addr: &ApiAddr) -> Result<Self> {
        let configure = |e: Endpoint| {
            e.connect_timeout(Duration::from_secs(2)).timeout(Duration::from_secs(10))
        };
        let channel = match addr {
            ApiAddr::Tcp(addr) => {
                configure(Endpoint::from_shared(format!("http://{addr}"))?).connect().await?
            }
            #[cfg(unix)]
            ApiAddr::Unix(path) => {
                let path = path.clone();
                // The URL is required by the API but unused: every connection goes to the socket.
                configure(Endpoint::from_static("http://xray.local"))
                    .connect_with_connector(tower::service_fn(move |_| {
                        let path = path.clone();
                        async move {
                            tokio::net::UnixStream::connect(path)
                                .await
                                .map(hyper_util::rt::TokioIo::new)
                        }
                    }))
                    .await?
            }
        };
        Ok(Self {
            handler: HandlerServiceClient::new(channel.clone())
                .max_decoding_message_size(MAX_MESSAGE)
                .max_encoding_message_size(MAX_MESSAGE),
            stats: StatsServiceClient::new(channel.clone()).max_decoding_message_size(MAX_MESSAGE),
            routing: RoutingServiceClient::new(channel).max_encoding_message_size(MAX_MESSAGE),
        })
    }

    pub async fn uptime_secs(&self) -> Result<u64> {
        let reply = self.stats.clone().get_sys_stats(SysStatsRequest {}).await?;
        Ok(u64::from(reply.into_inner().uptime))
    }

    pub async fn add_inbound(&self, inbound: InboundHandlerConfig) -> Result<()> {
        self.handler
            .clone()
            .add_inbound(AddInboundRequest { inbound: Some(inbound) })
            .await
            .map_err(readable)?;
        Ok(())
    }

    pub async fn remove_inbound(&self, tag: &str) -> Result<()> {
        self.handler
            .clone()
            .remove_inbound(RemoveInboundRequest { tag: tag.into() })
            .await
            .map_err(readable)
            .with_context(|| format!("removing listener {tag}"))?;
        Ok(())
    }

    pub async fn inbound_tags(&self) -> Result<Vec<String>> {
        let reply = self
            .handler
            .clone()
            .list_inbounds(ListInboundsRequest { is_only_tags: true })
            .await
            .map_err(readable)?;
        Ok(reply.into_inner().inbounds.into_iter().map(|i| i.tag).collect())
    }

    pub async fn inbound_users(&self, tag: &str) -> Result<Vec<UserSpec>> {
        let reply = self
            .handler
            .clone()
            .get_inbound_users(GetInboundUserRequest { tag: tag.into(), email: String::new() })
            .await
            .map_err(readable)?;
        reply
            .into_inner()
            .users
            .into_iter()
            .map(|u| {
                let account = u.account.context("user without an account")?;
                let data = account.value.as_slice();
                let uuid = match account.r#type.as_str() {
                    HYSTERIA_ACCOUNT => hysteria::account::Account::decode(data)?.auth,
                    _ => vless::Account::decode(data)?.id,
                };
                Ok(UserSpec { key: u.email, uuid })
            })
            .collect()
    }

    pub async fn add_user(&self, tag: &str, user: &UserSpec, protocol: &Protocol) -> Result<()> {
        let account = match protocol {
            Protocol::Vless { flow, .. } => typed(
                VLESS_ACCOUNT,
                &vless::Account {
                    id: user.uuid.clone(),
                    flow: flow.clone(),
                    encryption: "none".into(),
                },
            ),
            Protocol::Hysteria { .. } => {
                typed(HYSTERIA_ACCOUNT, &hysteria::account::Account { auth: user.uuid.clone() })
            }
        };
        let user_with_account = User { level: 0, email: user.key.clone(), account: Some(account) };
        self.alter(
            tag,
            typed(
                "xray.app.proxyman.command.AddUserOperation",
                &AddUserOperation { user: Some(user_with_account) },
            ),
        )
        .await
        .with_context(|| format!("adding user {} to {tag}", user.key))
    }

    /// Also ends the user's open connections: Xray cancels everything tied to the account.
    pub async fn remove_user(&self, tag: &str, key: &str) -> Result<()> {
        self.alter(
            tag,
            typed(
                "xray.app.proxyman.command.RemoveUserOperation",
                &RemoveUserOperation { email: key.into() },
            ),
        )
        .await
        .with_context(|| format!("removing user {key} from {tag}"))
    }

    async fn alter(&self, tag: &str, operation: TypedMessage) -> Result<()> {
        self.handler
            .clone()
            .alter_inbound(AlterInboundRequest { tag: tag.into(), operation: Some(operation) })
            .await
            .map_err(readable)?;
        Ok(())
    }

    pub async fn add_outbound(&self, outbound: OutboundHandlerConfig) -> Result<()> {
        self.handler
            .clone()
            .add_outbound(AddOutboundRequest { outbound: Some(outbound) })
            .await
            .map_err(readable)
            .context("adding an exit")?;
        Ok(())
    }

    pub async fn remove_outbound(&self, tag: &str) -> Result<()> {
        self.handler
            .clone()
            .remove_outbound(RemoveOutboundRequest { tag: tag.into() })
            .await
            .map_err(readable)
            .with_context(|| format!("removing outbound {tag}"))?;
        Ok(())
    }

    pub async fn outbound_tags(&self) -> Result<Vec<String>> {
        let request = ListOutboundsRequest {};
        let reply = self.handler.clone().list_outbounds(request).await.map_err(readable)?;
        Ok(reply.into_inner().outbounds.into_iter().map(|o| o.tag).collect())
    }

    /// Swaps the complete rule set in one step, so there is never a moment without rules.
    pub async fn replace_rules(&self, router_config: TypedMessage) -> Result<()> {
        self.routing
            .clone()
            .add_rule(AddRuleRequest { config: Some(router_config), should_append: false })
            .await
            .map_err(readable)
            .context("replacing routing rules")?;
        Ok(())
    }

    pub async fn rule_tags(&self) -> Result<Vec<String>> {
        let reply = self.routing.clone().list_rule(ListRuleRequest {}).await.map_err(readable)?;
        Ok(reply.into_inner().rules.into_iter().map(|r| r.rule_tag).collect())
    }

    /// Every traffic counter, by Xray's stat name. Counters are read without being reset: a reply
    /// lost on the way must not lose the traffic it reported.
    pub async fn counters(&self) -> Result<HashMap<String, u64>> {
        let reply = self
            .stats
            .clone()
            .query_stats(QueryStatsRequest { pattern: String::new(), reset: false })
            .await
            .map_err(readable)?;
        Ok(reply.into_inner().stat.into_iter().map(|s| (s.name, s.value.max(0) as u64)).collect())
    }

    pub async fn online(&self) -> Result<Vec<OnlineUser>> {
        let request = GetUsersStatsRequest { include_traffic: false, reset: false };
        let reply = self.stats.clone().get_users_stats(request).await.map_err(readable)?;
        // IPv6 addresses arrive in brackets.
        let plain = |ip: &str| ip.trim_matches(['[', ']']).to_string();
        Ok(reply
            .into_inner()
            .users
            .into_iter()
            .map(|u| OnlineUser { key: u.email, ips: u.ips.iter().map(|i| plain(&i.ip)).collect() })
            .collect())
    }
}

fn typed(name: &str, message: &impl Message) -> TypedMessage {
    TypedMessage { r#type: name.into(), value: message.encode_to_vec() }
}

/// gRPC statuses print with metadata noise; Xray's own message is the useful part.
fn readable(status: tonic::Status) -> anyhow::Error {
    anyhow::anyhow!("{}", status.message())
}
