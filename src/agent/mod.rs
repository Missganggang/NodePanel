//! The part that runs on every server: keeps Xray in the state the panel asks for and reports back.
//!
//! The agent always connects out to the panel, so a node needs no management port. It also keeps
//! working while the panel is unreachable: the last state is on disk, and traffic is counted and
//! delivered later.

pub mod client;
pub mod core;
pub mod exits;
pub mod install;
mod ports;
mod system;

use crate::{
    shared::{
        Action, AgentInfo, Command, CommandResult, DesiredState, EnrollReply, EnrollRequest,
        PanelAddress, REPORT_INTERVAL_SECS, Report, Traffic, TrafficBatch,
    },
    target,
    util::hash_token,
    xray::api::ApiAddr,
};
use anyhow::{Context, Result, bail};
use client::PanelClient;
use core::{Collected, Core, CoreView, Msg, write_private};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, mpsc, oneshot};
use tracing::{info, warn};

#[derive(Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub panel_urls: Vec<String>,
    /// Public keys the panel's certificate may have, newest first.
    pub pins: Vec<String>,
    pub node_id: i64,
    pub secret: String,
}

fn config_path(dir: &Path) -> PathBuf {
    dir.join("agent.json")
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Trades the token in the install command for a secret of this machine's own.
pub async fn join(dir: &Path, url: &str, token: &str, pin: Option<String>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let url = url.trim_end_matches('/').to_string();
    let pins: Vec<String> = pin.into_iter().collect();
    let before: Option<AgentConfig> = read_json(&config_path(dir));
    let request = EnrollRequest {
        token: token.into(),
        before: before.map(|c| hash_token(&c.secret)),
        hostname: hostname(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        agent_version: crate::VERSION.into(),
    };
    let enroll = async |from: Option<IpAddr>| {
        let http = crate::tls::http_client(&pins)?.local_address(from).build()?;
        let sending = http.post(format!("{url}/enroll")).json(&request);
        anyhow::Ok(sending.timeout(Duration::from_secs(20)).send().await)
    };
    // The panel hands the address it sees here on to the customers, and not all of them have
    // IPv6. So that is only used where there is no other way.
    let mut reply = enroll(Some(Ipv4Addr::UNSPECIFIED.into())).await?;
    if reply.as_ref().is_err_and(reqwest::Error::is_connect) {
        reply = enroll(None).await?;
    }
    let reply = reply.map_err(reqwest::Error::without_url).context("cannot reach the panel")?;
    if !reply.status().is_success() {
        let body: Value = reply.json().await.unwrap_or_default();
        bail!("{}", body["message"].as_str().unwrap_or("the panel refused this install token"));
    }
    let reply: EnrollReply = reply.json().await?;
    // What an earlier identity was told to run does not apply to the new one.
    for stale in ["state.json", "outbox.json", core::PROVEN] {
        let _ = std::fs::remove_file(dir.join(stale));
    }
    write_private(
        &config_path(dir),
        &AgentConfig { panel_urls: vec![url], pins, node_id: reply.node_id, secret: reply.secret },
    )?;
    Ok(())
}

fn hostname() -> String {
    sysinfo::System::host_name().unwrap_or_else(|_| "unknown".into())
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedState {
    rev: String,
    state: DesiredState,
}

struct Agent {
    dir: PathBuf,
    config: Mutex<AgentConfig>,
    panel: Arc<PanelClient>,
    view: Arc<CoreView>,
    core: mpsc::Sender<Msg>,
    rev: Mutex<String>,
    stop: Notify,
    /// The new version of this program, once it is in place.
    updated: Mutex<Option<PathBuf>>,
}

/// Runs until the service is stopped, the server leaves the panel or an update is in place. Then
/// it returns the program to go on with.
pub async fn run(dir: PathBuf) -> Result<Option<PathBuf>> {
    let config: AgentConfig = read_json(&config_path(&dir)).with_context(|| {
        format!("no agent configuration in {}; join a panel first", dir.display())
    })?;
    let panel = Arc::new(PanelClient::new(&config)?);
    let view = CoreView::new();
    let installer = install::Installer::new(dir.join("xray"), panel.clone())?;
    let core = Core::spawn(dir.clone(), api_addr(&dir)?, installer, view.clone());
    info!("NodePanel agent {} for node {}", crate::VERSION, config.node_id);

    let saved: Option<SavedState> = read_json(&dir.join("state.json"));
    let agent = Arc::new(Agent {
        rev: Mutex::new(saved.as_ref().map(|s| s.rev.clone()).unwrap_or_default()),
        dir,
        config: Mutex::new(config),
        panel,
        view,
        core,
        stop: Notify::new(),
        updated: Mutex::default(),
    });
    if let Some(saved) = saved {
        // Customers are served right away, even if the panel is down.
        agent.core.send(Msg::Apply(Box::new(saved.state))).await?;
    }

    let mut outbox = Outbox::load(agent.dir.join("outbox.json"));
    let mut system = system::SystemMonitor::new(agent.dir.clone());
    // Ends with this function, however that ends.
    let mut watcher = tokio::task::JoinSet::new();
    watcher.spawn(agent.clone().watch_loop());
    let mut tick = tokio::time::interval(Duration::from_secs(REPORT_INTERVAL_SECS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut signal = std::pin::pin!(shutdown_signal());
    let mut trouble = String::new();
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            () = agent.view.report_now.notified() => {}
            () = &mut signal => break,
            () = agent.stop.notified() => break,
        }
        outbox.add(agent.view.take_traffic().await);
        match agent.report(&mut outbox, &mut system).await {
            Ok(()) if trouble.is_empty() => {}
            Ok(()) => {
                info!("the panel is reachable again");
                trouble.clear();
            }
            Err(e) if e.is::<client::Removed>() => {
                agent.leave()?;
                break;
            }
            // Each reason once, not every ten seconds.
            Err(e) if format!("{e:#}") != trouble => {
                trouble = format!("{e:#}");
                warn!("reporting failed, traffic is kept until it works: {trouble}");
            }
            Err(_) => {}
        }
    }

    info!("stopping");
    watcher.abort_all();
    let (tx, rx) = oneshot::channel();
    if agent.core.send(Msg::Stop(tx)).await.is_ok() {
        let _ = rx.await;
    }
    outbox.add(agent.view.take_traffic().await);
    outbox.save();
    let _ =
        tokio::time::timeout(Duration::from_secs(4), agent.report(&mut outbox, &mut system)).await;
    Ok(agent.updated.lock().unwrap().take())
}

impl Agent {
    async fn report(&self, outbox: &mut Outbox, system: &mut system::SystemMonitor) -> Result<()> {
        // Not inside the expression below: the lock would be held while waiting for the rest.
        let rev = self.rev.lock().unwrap().clone();
        let report = Report {
            rev,
            batch: outbox.next_batch(),
            online: self.view.online().await,
            system: system.read(),
            xray: self.view.status().await,
            agent: AgentInfo {
                version: crate::VERSION.into(),
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                hostname: hostname(),
            },
        };
        match self.panel.report(&report).await {
            Ok(()) => {
                outbox.delivered();
                Ok(())
            }
            Err(e) => {
                outbox.save();
                Err(e)
            }
        }
    }

    /// Waits for changes. The panel answers the moment there is one, so they apply immediately.
    async fn watch_loop(self: Arc<Self>) {
        let mut failures = 0u32;
        loop {
            let rev = self.rev.lock().unwrap().clone();
            match self.panel.watch(&rev).await {
                Ok(reply) => {
                    failures = 0;
                    if let Some(panel) = reply.panel {
                        self.remember_panel(&panel);
                    }
                    if let Some(state) = reply.state {
                        self.accept(reply.rev, state).await;
                    }
                    for command in reply.commands {
                        tokio::spawn(self.clone().execute(command));
                    }
                }
                Err(e) => {
                    failures += 1;
                    if failures == 1 {
                        warn!("waiting for the panel: {e:#}");
                    }
                    tokio::time::sleep(Duration::from_secs(u64::from(failures.min(6)) * 5)).await;
                }
            }
        }
    }

    async fn accept(&self, rev: String, state: DesiredState) {
        let saved = SavedState { rev: rev.clone(), state };
        if let Err(e) = write_private(&self.dir.join("state.json"), &saved) {
            warn!("cannot save the state for the next start: {e:#}");
        }
        *self.rev.lock().unwrap() = rev;
        let _ = self.core.send(Msg::Apply(Box::new(saved.state))).await;
        self.view.report_now.notify_one();
    }

    fn remember_panel(&self, panel: &PanelAddress) {
        match self.panel.learn(panel) {
            Ok(None) => {}
            Ok(Some((urls, pins))) => {
                info!("the panel announced a new address or certificate");
                let mut config = self.config.lock().unwrap();
                config.panel_urls = urls;
                config.pins = pins;
                if let Err(e) = write_private(&config_path(&self.dir), &*config) {
                    warn!("cannot save the panel's new address: {e:#}");
                }
            }
            Err(e) => warn!("ignoring the panel's new address: {e:#}"),
        }
    }

    async fn execute(self: Arc<Self>, command: Command) {
        let ends = matches!(command.action, Action::UpgradeAgent { .. } | Action::Leave);
        let result = CommandResult::from_result(self.perform(command.action).await);
        let ok = result.ok;
        if let Err(e) = self.panel.command_result(&command.id, &result).await {
            warn!("cannot deliver a command result: {e:#}");
        }
        if ends && ok {
            self.stop.notify_one();
        }
    }

    async fn perform(&self, action: Action) -> Result<Value> {
        match action {
            Action::RestartXray => {
                let (tx, rx) = oneshot::channel();
                self.core.send(Msg::Restart(tx)).await?;
                rx.await??;
                self.view.report_now.notify_one();
                Ok(Value::Null)
            }
            Action::TestRouting { routing } => {
                let (tx, rx) = oneshot::channel();
                self.core.send(Msg::TestRouting(Box::new(routing), tx)).await?;
                rx.await??;
                Ok(Value::Null)
            }
            Action::Logs { lines, find, users } => {
                Ok(json!(self.view.find_logs(lines.min(1000), &find, &users)))
            }
            Action::CheckTarget { host } => Ok(serde_json::to_value(target::check(&host).await)?),
            Action::CheckExits { exits, complete } => {
                Ok(serde_json::to_value(exits::check(exits, complete).await?)?)
            }
            Action::UpgradeAgent { sha256 } => {
                let binary = self.panel.agent_binary(&sha256).await?;
                *self.updated.lock().unwrap() = Some(replace_self(&binary)?);
                info!("agent updated, restarting");
                Ok(Value::Null)
            }
            Action::Leave => {
                self.leave()?;
                Ok(Value::Null)
            }
        }
    }

    /// Forgets the panel and its customers, so the next start does nothing.
    fn leave(&self) -> Result<()> {
        info!("{}", client::Removed);
        for file in ["agent.json", "state.json"] {
            std::fs::remove_file(self.dir.join(file))
                .with_context(|| format!("removing {file}"))?;
        }
        Ok(())
    }
}

/// Swaps the running binary for a new one and returns its path. The rename is atomic, so a crash
/// in between leaves either the old or the new file, never half of one.
fn replace_self(binary: &[u8]) -> Result<PathBuf> {
    let current = std::env::current_exe()?;
    let temp = current.with_extension("new");
    std::fs::write(&temp, binary).with_context(|| format!("writing {}", temp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
    }
    // Make sure it runs here before depending on it.
    let check = std::process::Command::new(&temp).arg("--version").output();
    if !check.is_ok_and(|o| o.status.success()) {
        let _ = std::fs::remove_file(&temp);
        bail!("the new agent does not run on this server");
    }
    std::fs::rename(&temp, &current)?;
    Ok(current)
}

#[cfg(unix)]
fn api_addr(dir: &Path) -> Result<ApiAddr> {
    Ok(ApiAddr::Unix(std::path::absolute(dir)?.join("xray.sock")))
}

#[cfg(not(unix))]
fn api_addr(_dir: &Path) -> Result<ApiAddr> {
    ApiAddr::on_free_port()
}

pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("signal handler");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

/// Traffic on its way to the panel. A batch keeps its id until the panel confirms it, so a lost
/// reply neither loses nor doubles what a customer used.
#[derive(Default, Serialize, Deserialize)]
struct Outbox {
    #[serde(skip)]
    path: PathBuf,
    in_flight: Option<TrafficBatch>,
    users: HashMap<String, (u64, u64)>,
    inbounds: HashMap<String, (u64, u64)>,
    #[serde(default)]
    exits: HashMap<String, (u64, u64)>,
}

impl Outbox {
    fn load(path: PathBuf) -> Self {
        let mut outbox: Self = read_json(&path).unwrap_or_default();
        outbox.path = path;
        outbox
    }

    fn add(&mut self, collected: Collected) {
        let merge = |map: &mut HashMap<String, (u64, u64)>, list: Vec<Traffic>| {
            for t in list {
                let entry = map.entry(t.key).or_default();
                entry.0 += t.up;
                entry.1 += t.down;
            }
        };
        merge(&mut self.users, collected.users);
        merge(&mut self.inbounds, collected.inbounds);
        merge(&mut self.exits, collected.exits);
    }

    fn next_batch(&mut self) -> Option<TrafficBatch> {
        let nothing = [&self.users, &self.inbounds, &self.exits].iter().all(|map| map.is_empty());
        if self.in_flight.is_none() && !nothing {
            let drain = |map: &mut HashMap<String, (u64, u64)>| {
                map.drain().map(|(key, (up, down))| Traffic { key, up, down }).collect()
            };
            self.in_flight = Some(TrafficBatch {
                id: uuid::Uuid::new_v4().to_string(),
                users: drain(&mut self.users),
                inbounds: drain(&mut self.inbounds),
                exits: drain(&mut self.exits),
            });
        }
        self.in_flight.clone()
    }

    fn delivered(&mut self) {
        self.in_flight = None;
        let _ = std::fs::remove_file(&self.path);
    }

    fn save(&self) {
        if let Err(e) = write_private(&self.path, self) {
            warn!("cannot save undelivered traffic: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn traffic(key: &str, up: u64, down: u64) -> Collected {
        let users = vec![Traffic { key: key.into(), up, down }];
        Collected { users, ..Default::default() }
    }

    #[test]
    fn a_batch_is_resent_unchanged_until_it_is_confirmed() {
        let dir = std::env::temp_dir().join(format!("np-outbox-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("outbox.json");
        let mut outbox = Outbox::load(path.clone());
        assert!(outbox.next_batch().is_none());

        outbox.add(traffic("u1", 10, 100));
        let first = outbox.next_batch().unwrap();
        // The reply got lost and more traffic arrived: the same batch goes out again.
        outbox.add(traffic("u1", 1, 2));
        let again = outbox.next_batch().unwrap();
        assert_eq!(first.id, again.id);
        assert_eq!(again.users, vec![Traffic { key: "u1".into(), up: 10, down: 100 }]);

        // A restart in between keeps both the unconfirmed batch and the newer traffic.
        outbox.save();
        let mut outbox = Outbox::load(path);
        assert_eq!(outbox.next_batch().unwrap().id, first.id);
        outbox.delivered();
        let second = outbox.next_batch().unwrap();
        assert_ne!(second.id, first.id);
        assert_eq!(second.users, vec![Traffic { key: "u1".into(), up: 1, down: 2 }]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
