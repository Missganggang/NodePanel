//! Runs Xray and keeps it equal to the desired state.
//!
//! Adding or removing customers, listeners, exits and routing rules goes through Xray's API while
//! it runs, so nobody else's connection drops. Xray restarts only for what its API cannot change:
//! its own version, whether connections are logged, and the outbounds of an admin, whose order can
//! matter. If it does not start after such a change, the last setup that worked comes back.

use super::{install::Installer, ports::Ports};
use crate::{
    shared::{
        DesiredState, ExitSpec, InboundError, InboundSpec, Installing, LineSpec, OnlineUser,
        RoutingSpec, Traffic, UserSpec, XrayState, XrayStatus, customer_in_log,
    },
    xray::{
        api::{ApiAddr, XrayApi},
        config::{self, BlockStyle, Style},
        exits::{self, Sessions},
        pb::xray::{
            common::serial::TypedMessage,
            core::{Config as CoreConfig, InboundHandlerConfig, OutboundHandlerConfig},
        },
        release,
    },
};
use anyhow::{Context, Result, anyhow, bail};
use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    ffi::OsStr,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::{Child, Command},
    sync::{Mutex, Notify, mpsc, oneshot},
    task::JoinHandle,
    time::Instant,
};
use tracing::{info, warn};

const LOG_LINES: usize = 20_000;
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// How often to look whether another program has given up the port of a listener.
const PORT_RETRY: Duration = Duration::from_secs(2);
/// How often a listener is tried again that did not open for another reason.
const LISTENER_RETRY: Duration = Duration::from_secs(15);
/// Before this version Xray cannot offer its API on a socket file. Such a version may still be at
/// work until the one the panel wants is there.
#[cfg(unix)]
const SOCKET_FILE_SINCE: &str = "26.5.3";
/// Before this version the open connections of a removed customer or exit went on.
const CUTS_OFF_SINCE: &str = "26.12.22";
/// Before this version Xray counted what the kernel copies for it only when a connection ended, so
/// a long HTTPS download went past every quota.
const COUNTS_COPIED_SINCE: &str = "26.12.22";
pub const PROVEN: &str = "proven.json";

pub enum Msg {
    Apply(Box<DesiredState>),
    Restart(oneshot::Sender<Result<()>>),
    /// Checks extra outbounds and rules with the real Xray before the panel saves them.
    TestRouting(Box<RoutingSpec>, oneshot::Sender<Result<()>>),
    Stop(oneshot::Sender<()>),
}

/// What the rest of the agent sees of Xray.
pub struct CoreView {
    status: StdMutex<XrayStatus>,
    logs: Arc<StdMutex<VecDeque<String>>>,
    live: Mutex<Live>,
    /// Wakes the report loop early, so changes show in the panel without waiting for a turn.
    pub report_now: Notify,
}

/// Held for the whole of a read or a restart, so a slow read of the old process can never be
/// booked against the new one.
#[derive(Default)]
struct Live {
    api: Option<XrayApi>,
    started: Option<Instant>,
    /// Last value seen for each counter.
    seen: HashMap<String, u64>,
    /// Customers who are cut off although Xray still knows them. Whatever their apps try counts
    /// for nothing.
    gone: HashSet<String>,
    /// Traffic counted but not yet handed out.
    users: HashMap<String, (u64, u64)>,
    inbounds: HashMap<String, (u64, u64)>,
    exits: HashMap<String, (u64, u64)>,
}

#[derive(Default, Clone)]
pub struct Collected {
    pub users: Vec<Traffic>,
    pub inbounds: Vec<Traffic>,
    pub exits: Vec<Traffic>,
}

impl CoreView {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            status: StdMutex::default(),
            logs: Arc::default(),
            live: Mutex::default(),
            report_now: Notify::new(),
        })
    }

    pub async fn status(&self) -> XrayStatus {
        let uptime = self.live.lock().await.started.map_or(0, |s| s.elapsed().as_secs());
        let mut status = self.status.lock().unwrap().clone();
        status.uptime_secs = uptime;
        status
    }

    pub fn logs(&self, lines: usize) -> Vec<String> {
        self.find_logs(lines, "", &[])
    }

    /// The newest lines that contain a text, in any case, or belong to one of these customers.
    pub fn find_logs(&self, lines: usize, find: &str, users: &[String]) -> Vec<String> {
        let find = find.to_lowercase();
        let wanted = |line: &&String| {
            find.is_empty()
                || line.to_lowercase().contains(&find)
                || customer_in_log(line).is_some_and(|(_, key)| users.iter().any(|u| u == key))
        };
        let logs = self.logs.lock().unwrap();
        let mut found: Vec<String> =
            logs.iter().rev().filter(wanted).take(lines).cloned().collect();
        found.reverse();
        found
    }

    /// Traffic since the last call.
    pub async fn take_traffic(&self) -> Collected {
        let mut live = self.live.lock().await;
        live.read_counters().await;
        let drain = |map: &mut HashMap<String, (u64, u64)>| {
            map.drain().map(|(key, (up, down))| Traffic { key, up, down }).collect()
        };
        Collected {
            users: drain(&mut live.users),
            inbounds: drain(&mut live.inbounds),
            exits: drain(&mut live.exits),
        }
    }

    pub async fn online(&self) -> Vec<OnlineUser> {
        let (api, gone) = {
            let live = self.live.lock().await;
            (live.api.clone(), live.gone.clone())
        };
        let mut online = match api {
            Some(api) => api.online().await.unwrap_or_default(),
            None => vec![],
        };
        online.retain(|user| !gone.contains(&user.key));
        online
    }

    fn set(&self, change: impl FnOnce(&mut XrayStatus)) {
        let mut status = self.status.lock().unwrap();
        let before = status.clone();
        change(&mut status);
        if *status != before {
            self.report_now.notify_one();
        }
    }
}

impl Live {
    /// Whether a customer has used this process at all.
    fn has_been_seen(&self, key: &str) -> bool {
        self.seen.contains_key(&format!("user>>>{key}>>>traffic>>>uplink"))
    }

    async fn read_counters(&mut self) {
        let Some(api) = &self.api else { return };
        let counters = match api.counters().await {
            Ok(c) => c,
            Err(e) => return warn!("reading traffic counters failed: {e:#}"),
        };
        for (name, value) in counters {
            let before = self.seen.insert(name.clone(), value).unwrap_or(0);
            // A smaller value means the counter started over.
            let delta = value.checked_sub(before).unwrap_or(value);
            if delta == 0 {
                continue;
            }
            // <kind>>>>u12>>>traffic>>>uplink
            let parts: Vec<&str> = name.split(">>>").collect();
            let [kind, key, "traffic", direction] = parts[..] else { continue };
            let (map, key) = match (kind, exits::number(key)) {
                ("user", _) if self.gone.contains(key) => continue,
                ("user", _) => (&mut self.users, key),
                ("inbound", _) => (&mut self.inbounds, key),
                ("outbound", Some(number)) => (&mut self.exits, number),
                _ => continue,
            };
            let entry = map.entry(key.to_string()).or_default();
            match direction {
                "uplink" => entry.0 += delta,
                "downlink" => entry.1 += delta,
                _ => {}
            }
        }
    }
}

/// The part of a state that can keep Xray from starting. The rest is customers, listeners and
/// exits.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Setup {
    xray_version: String,
    log_connections: bool,
    block_private: bool,
    custom_outbounds: Vec<Value>,
    custom_rules: Vec<Value>,
}

impl Setup {
    fn of(state: &DesiredState) -> Self {
        Self {
            xray_version: state.xray_version.clone(),
            log_connections: state.log_connections,
            block_private: state.routing.block_private,
            custom_outbounds: state.routing.custom_outbounds.clone(),
            custom_rules: state.routing.custom_rules.clone(),
        }
    }

    /// All the rest of another state on this setup.
    fn with(&self, state: &DesiredState) -> DesiredState {
        DesiredState {
            xray_version: self.xray_version.clone(),
            routing: RoutingSpec {
                block_private: self.block_private,
                custom_outbounds: self.custom_outbounds.clone(),
                custom_rules: self.custom_rules.clone(),
                ..state.routing.clone()
            },
            log_connections: self.log_connections,
            ..state.clone()
        }
    }

    /// Whether changing from one to the other works while Xray runs: only the rules differ.
    fn is_live_change(&self, other: &Self) -> bool {
        Self { custom_rules: other.custom_rules.clone(), ..self.clone() } == *other
    }
}

/// An installed version and how to deal with it.
#[derive(Clone)]
struct Program {
    binary: PathBuf,
    api: ApiAddr,
    style: Style,
}

/// The process as it is right now.
struct Running {
    setup: Setup,
    program: Program,
    inbounds: BTreeMap<String, InboundSpec>,
    routing: RoutingSpec,
    exits: Vec<ExitSpec>,
    lines: Vec<LineSpec>,
    /// The outbounds that come and go.
    ways: BTreeSet<String>,
    /// Customers who are not served over Hysteria2 any more, but whose apps are still signed in.
    shut_out: BTreeMap<String, SignedIn>,
    /// Those who came over Hysteria2 and may have used outbounds that are not their own.
    elsewhere: BTreeSet<String>,
}

/// What Xray still knows about a customer who is cut off.
#[derive(Clone)]
struct SignedIn {
    uuid: String,
    listeners: BTreeSet<String>,
}

/// A version being fetched beside everything else, for as long as that takes.
struct Fetching {
    version: String,
    task: JoinHandle<()>,
}

impl Drop for Fetching {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct Core {
    dir: PathBuf,
    api_addr: ApiAddr,
    installer: Arc<Installer>,
    fetching: Option<Fetching>,
    view: Arc<CoreView>,
    child: Option<Child>,
    running: Option<Running>,
    /// The last setup Xray started with, also across restarts of the agent.
    proven: Option<Setup>,
    /// A setup it did not start with, and why.
    refused: Option<(Setup, String)>,
    desired: Option<DesiredState>,
    ports: Ports,
    failures: u32,
    retry_at: Option<Instant>,
}

impl Core {
    pub fn spawn(
        dir: PathBuf,
        api_addr: ApiAddr,
        installer: Installer,
        view: Arc<CoreView>,
    ) -> mpsc::Sender<Msg> {
        let (tx, rx) = mpsc::channel(16);
        let proven =
            std::fs::read(dir.join(PROVEN)).ok().and_then(|s| serde_json::from_slice(&s).ok());
        let core = Self {
            ports: Ports::load(&dir),
            dir,
            api_addr,
            installer: Arc::new(installer),
            fetching: None,
            view,
            child: None,
            running: None,
            proven,
            refused: None,
            desired: None,
            failures: 0,
            retry_at: None,
        };
        tokio::spawn(core.run(rx));
        tx
    }

    async fn run(mut self, mut rx: mpsc::Receiver<Msg>) {
        loop {
            let retry_at = self.retry_at;
            tokio::select! {
                msg = rx.recv() => match msg {
                    Some(Msg::Apply(state)) => {
                        self.desired = Some(*state);
                        self.failures = 0;
                        // The outcome is in the status the panel receives.
                        let _ = self.reconcile().await;
                    }
                    Some(Msg::Restart(reply)) => {
                        self.stop().await;
                        self.failures = 0;
                        self.refused = None;
                        let _ = reply.send(self.reconcile().await);
                    }
                    Some(Msg::TestRouting(routing, reply)) => {
                        let _ = reply.send(self.test_routing(&routing).await);
                    }
                    Some(Msg::Stop(reply)) => {
                        self.stop().await;
                        let _ = reply.send(());
                        return;
                    }
                    None => return self.stop().await,
                },
                exit = exited(&mut self.child) => {
                    let reason = self.last_error().unwrap_or_else(|| format!("exited: {exit}"));
                    warn!("Xray stopped unexpectedly: {reason}");
                    self.forget_process().await;
                    self.fail(reason);
                }
                () = fetched(&mut self.fetching) => {
                    self.fetching = None;
                    let _ = self.reconcile().await;
                }
                () = sleep_until(retry_at) => { let _ = self.reconcile().await; }
            }
        }
    }

    /// Moves Xray to the desired state and records how that went.
    async fn reconcile(&mut self) -> Result<()> {
        self.retry_at = None;
        let Some(mut desired) = self.desired.clone() else { return Ok(()) };
        if self.installer.is_installed(&desired.xray_version) {
            self.fetching = None;
            self.view.set(|s| s.installing = None);
        } else {
            self.fetch(&desired.xray_version);
            // Until it is there the version at hand serves the customers, with all other changes.
            let proven = self.proven.as_ref().map(|p| p.xray_version.clone());
            desired.xray_version = proven
                .filter(|v| self.installer.is_installed(v))
                .or_else(|| self.installer.newest())
                .with_context(|| {
                    format!("Xray {} is still being installed", desired.xray_version)
                })?;
        }
        match self.apply(&desired).await {
            Ok(errors) => {
                self.failures = 0;
                if !errors.is_empty() {
                    let waits_for_port = |e: &InboundError| {
                        desired.inbounds.iter().any(|i| i.tag == e.tag && self.ports.is_taken(i))
                    };
                    let pause =
                        if errors.iter().all(waits_for_port) { PORT_RETRY } else { LISTENER_RETRY };
                    self.retry_at = Some(Instant::now() + pause);
                }
                self.view.set(|s| {
                    s.state = XrayState::Running;
                    s.error = None;
                    s.inbound_errors = errors;
                });
                Ok(())
            }
            Err(e) => {
                warn!("applying the configuration failed: {e:#}");
                self.fail(format!("{e:#}"));
                Err(e)
            }
        }
    }

    /// Starts fetching a version, unless that is under way, and tries until it is there.
    fn fetch(&mut self, version: &str) {
        if self.fetching.as_ref().is_some_and(|f| f.version == version) {
            return;
        }
        let (installer, view) = (self.installer.clone(), self.view.clone());
        let in_use = self.proven.as_ref().map(|p| p.xray_version.clone());
        let wanted = version.to_string();
        view.set(|s| s.installing = Some(Installing { version: wanted.clone(), error: None }));
        let task = tokio::spawn(async move {
            let mut pause = Duration::from_secs(5);
            while let Err(e) = installer.install(&wanted, in_use.as_deref()).await {
                warn!("installing Xray {wanted} failed: {e:#}");
                view.set(|s| {
                    if let Some(i) = s.installing.as_mut().filter(|i| i.version == wanted) {
                        i.error = Some(format!("{e:#}"));
                    }
                });
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_secs(120));
            }
        });
        self.fetching = Some(Fetching { version: version.into(), task });
    }

    fn fail(&mut self, error: String) {
        self.failures += 1;
        let wait = Duration::from_secs((1u64 << self.failures.min(6)).min(60));
        self.retry_at = Some(Instant::now() + wait);
        let running = self.running.is_some();
        self.view.set(|s| {
            s.state = if running { XrayState::Running } else { XrayState::Error };
            s.error = Some(error);
        });
    }

    async fn apply(&mut self, desired: &DesiredState) -> Result<Vec<InboundError>> {
        let setup = Setup::of(desired);
        let fallback = self.proven.clone().filter(|p| *p != setup);
        let known =
            self.refused.as_ref().filter(|(s, _)| *s == setup).map(|(_, error)| error.clone());
        let error = match known.filter(|_| fallback.is_some()) {
            // Each attempt cuts everyone off, so the next one takes a change or a restart by hand.
            Some(error) => error,
            None => match self.change_to(desired, &setup).await {
                Ok(errors) => {
                    self.refused = None;
                    if self.proven.as_ref() != Some(&setup) {
                        if let Err(e) = write_private(&self.dir.join(PROVEN), &setup) {
                            warn!("cannot remember what works: {e:#}");
                        }
                        self.proven = Some(setup);
                    }
                    return Ok(errors);
                }
                Err(e) => format!("{e:#}"),
            },
        };
        let Some(fallback) = fallback else { bail!(error) };
        // Customers still have to be served, added and cut off.
        if let Err(e) = self.change_to(&fallback.with(desired), &fallback).await {
            warn!("the last setup that worked does not start either: {e:#}");
        }
        self.refused = self.running.is_some().then(|| (setup, error.clone()));
        bail!(error)
    }

    async fn change_to(
        &mut self,
        state: &DesiredState,
        setup: &Setup,
    ) -> Result<Vec<InboundError>> {
        let program = self.program(&state.xray_version).await?;
        if self.running.as_ref().is_some_and(|r| r.setup.is_live_change(setup)) {
            match self.update_live(state).await {
                Ok(Some(errors)) => {
                    if let Some(r) = &mut self.running {
                        r.setup = setup.clone();
                    }
                    return Ok(errors);
                }
                Ok(None) => info!("restarting Xray to end the connections of a removed customer"),
                Err(e) => warn!("live update failed, restarting Xray instead: {e:#}"),
            }
        }
        self.start(state, setup, program).await.with_context(|| {
            format!("Xray {} does not start with these settings", state.xray_version)
        })
    }

    /// Finds out how to deal with an installed version.
    async fn program(&self, version: &str) -> Result<Program> {
        if let Some(r) = self.running.as_ref().filter(|r| r.setup.xray_version == version) {
            return Ok(r.program.clone());
        }
        // A socket file is out of everyone else's reach, but not every version can use one.
        let api = match &self.api_addr {
            #[cfg(unix)]
            ApiAddr::Unix(_) if release::is_older(version, SOCKET_FILE_SINCE) => {
                ApiAddr::on_free_port()?
            }
            usual => usual.clone(),
        };
        let style = Style {
            block: BlockStyle::Blackhole,
            ends_with_outbound: !release::is_older(version, CUTS_OFF_SINCE),
        };
        let mut program = Program { binary: self.installer.binary(version), api, style };
        let empty = DesiredState::default();
        if let Err(first) = self.encode(&program, &empty).await {
            program.style.block = BlockStyle::Firewall;
            self.encode(&program, &empty).await.map_err(|_| first)?;
        }
        Ok(program)
    }

    /// Changes customers, listeners, exits and rules of the running Xray. Answers `None` if that
    /// takes a restart after all.
    async fn update_live(&mut self, desired: &DesiredState) -> Result<Option<Vec<InboundError>>> {
        let api = self.view.live.lock().await.api.clone().context("Xray is not running")?;
        let r = self.running.as_mut().context("Xray is not running")?;
        let wanted: BTreeMap<&str, &InboundSpec> =
            desired.inbounds.iter().map(|i| (i.tag.as_str(), i)).collect();
        let moved = exits::moved((&r.exits, &r.lines), (&desired.exits, &desired.lines));
        if release::is_older(&r.setup.xray_version, CUTS_OFF_SINCE) {
            let stays = |tag: &str, user: &UserSpec| {
                !moved.contains(&user.key)
                    && wanted.get(tag).is_some_and(|i| i.users.contains(user))
            };
            let leaving: Vec<(&InboundSpec, &str)> = r
                .inbounds
                .iter()
                .flat_map(|(tag, i)| {
                    i.users.iter().filter(move |u| !stays(tag, u)).map(move |u| (i, &*u.key))
                })
                .collect();
            if !leaving.is_empty() {
                let online: HashSet<String> =
                    api.online().await?.into_iter().map(|o| o.key).collect();
                let live = self.view.live.lock().await;
                // Over Hysteria2 a session outlives its connections, and lets in new ones.
                let session = |i: &InboundSpec, key| i.is_udp() && live.has_been_seen(key);
                if leaving.iter().any(|(i, key)| online.contains(*key) || session(i, key)) {
                    return Ok(None);
                }
            }
        }
        // Over Hysteria2 a session does not get over the removal of its customer, not even if they
        // are back at once: the app would have to connect anew. Connections end with the outbound
        // there, which nobody else uses. Only those that an admin's rules may have sent through
        // another one leave no choice.
        let moved_sessions: HashSet<String> =
            moved.iter().filter(|key| r.elsewhere.contains(*key)).cloned().collect();
        let forced = |i: &InboundSpec| if i.is_udp() { &moved_sessions } else { &moved };

        let stale: Vec<String> = r
            .inbounds
            .values()
            .filter(|have| !wanted.get(have.tag.as_str()).is_some_and(|w| w.same_listener(have)))
            .map(|have| have.tag.clone())
            .collect();
        for tag in stale {
            api.remove_inbound(&tag).await?;
            r.inbounds.remove(&tag);
            r.shut_out.values_mut().for_each(|s| _ = s.listeners.remove(&tag));
        }

        // Customers of all listeners, and those who are served over Hysteria2.
        let [customers, served] = [false, true].map(|only_udp| -> HashSet<&str> {
            let listeners = wanted.values().filter(|i| i.is_udp() || !only_udp);
            listeners.flat_map(|i| &i.users).map(|u| &*u.key).collect()
        });
        // Whoever is back goes on with the session they have.
        let back = r.shut_out.iter().filter(|(key, _)| served.contains(&***key));
        for (key, SignedIn { uuid, listeners }) in back {
            for i in r.inbounds.values_mut().filter(|i| listeners.contains(&i.tag)) {
                i.users.push(UserSpec { key: key.clone(), uuid: uuid.clone() });
            }
        }
        r.shut_out.retain(|key, s| !served.contains(&**key) && !s.listeners.is_empty());
        // Whoever is cut off keeps theirs, if all of their connections end with their outbounds.
        if r.program.style.ends_with_outbound {
            for i in r.inbounds.values().filter(|i| i.is_udp()) {
                let goes =
                    |u: &&UserSpec| !served.contains(&*u.key) && !r.elsewhere.contains(&u.key);
                for user in i.users.iter().filter(goes) {
                    let signed_in = r.shut_out.entry(user.key.clone()).or_insert_with(|| {
                        SignedIn { uuid: user.uuid.clone(), listeners: BTreeSet::new() }
                    });
                    signed_in.listeners.insert(i.tag.clone());
                }
            }
        }
        let mut desired = desired.clone();
        desired.routing.shut_out = r.shut_out.keys().cloned().collect();
        let desired = &desired;

        let mut missing: Vec<&InboundSpec> =
            desired.inbounds.iter().filter(|i| !r.inbounds.contains_key(&i.tag)).collect();
        let mut errors = vec![];
        missing.retain(|spec| match self.ports.problem(spec) {
            Some(error) => {
                errors.push(InboundError { tag: spec.tag.clone(), error });
                false
            }
            None => true,
        });
        let rules_changed =
            (&r.routing, &r.exits, &r.lines) != (&desired.routing, &desired.exits, &desired.lines);
        // Over Hysteria2 each customer needs outbounds of their own.
        let ways_changed = r.program.style.ends_with_outbound
            && r.inbounds.values().filter(|i| i.is_udp()).any(|have| {
                let keys = |i: &InboundSpec| -> BTreeSet<String> {
                    i.users.iter().map(|u| u.key.clone()).collect()
                };
                keys(have) != keys(wanted[have.tag.as_str()])
            });
        let mut encoded = Encoded::default();
        let anew = rules_changed || ways_changed || !missing.is_empty();
        if anew {
            let program = r.program.clone();
            let refused;
            (encoded, refused) = self.encode_usable(&program, desired).await?;
            for error in refused {
                if !errors.iter().any(|e| e.tag == error.tag) {
                    errors.push(error);
                }
            }
        }
        let r = self.running.as_mut().context("Xray is not running")?;

        // At no moment may a customer get in while it is not settled where they leave: whoever
        // goes is gone before the rules change, and whoever comes finds the new ones.
        let before = r.ways.clone();
        if anew {
            r.ways = passing(encoded.outbounds.keys());
        }
        for tag in r.ways.difference(&before) {
            let outbound = encoded.outbounds.remove(tag).context("Xray left out an outbound")?;
            api.add_outbound(outbound).await?;
        }
        for (tag, have) in &r.inbounds {
            for user in differing(&have.users, &wanted[tag.as_str()].users, forced(have)) {
                if !(have.is_udp() && r.shut_out.contains_key(&user.key)) {
                    api.remove_user(tag, &user.key).await?;
                }
            }
        }
        if let Some(router) = encoded.router {
            api.replace_rules(router).await?;
            r.routing = desired.routing.clone();
            r.exits = desired.exits.clone();
            r.lines = desired.lines.clone();
        }
        for (tag, have) in &mut r.inbounds {
            let want = wanted[tag.as_str()];
            for user in differing(&want.users, &have.users, forced(want)) {
                api.add_user(tag, user, &want.protocol).await?;
            }
            have.users = want.users.clone();
        }
        for spec in missing {
            let Some(listener) = encoded.inbounds.remove(&spec.tag) else { continue };
            match api.add_inbound(listener).await {
                Ok(()) => {
                    r.inbounds.insert(spec.tag.clone(), spec.clone());
                }
                Err(e) => {
                    errors.push(InboundError { tag: spec.tag.clone(), error: format!("{e:#}") });
                }
            }
        }
        for tag in before.difference(&r.ways) {
            api.remove_outbound(tag).await?;
        }
        r.elsewhere.retain(|key| served.contains(&**key));
        r.elsewhere.extend(elsewhere(desired));
        let gone = r.shut_out.keys().filter(|key| !customers.contains(&***key));
        let gone: HashSet<String> = gone.cloned().collect();
        let mut live = self.view.live.lock().await;
        if live.gone != gone {
            // What they used until now still counts.
            live.read_counters().await;
            live.gone = gone;
        }
        Ok(Some(errors))
    }

    async fn start(
        &mut self,
        desired: &DesiredState,
        setup: &Setup,
        program: Program,
    ) -> Result<Vec<InboundError>> {
        // Asking first keeps a working Xray out of harm's way.
        let (_, mut errors) = self.encode_usable(&program, desired).await?;
        let mut usable = desired.clone();
        usable.inbounds.retain(|i| !errors.iter().any(|e| e.tag == i.tag));
        self.rehearse(&program, &usable).await?;
        self.stop().await;
        // One taken port must not keep every other listener down.
        for spec in std::mem::take(&mut usable.inbounds) {
            match self.ports.problem(&spec) {
                Some(error) => errors.push(InboundError { tag: spec.tag.clone(), error }),
                None => usable.inbounds.push(spec),
            }
        }
        let config = self.dir.join("config.json");
        let text = config::build(&usable, &program.api, program.style);
        write_private(&config, &text)?;
        let outbounds = text["outbounds"].as_array().into_iter().flatten();
        let ways = passing(outbounds.filter_map(|o| o["tag"].as_str()));
        #[cfg(unix)]
        if let ApiAddr::Unix(path) = &program.api {
            let _ = std::fs::remove_file(path);
        }
        self.view
            .logs
            .lock()
            .unwrap()
            .push_back(format!("--- starting Xray {}", desired.xray_version));
        let mut xray = command(&program.binary);
        if release::is_older(&desired.xray_version, COUNTS_COPIED_SINCE) {
            xray.env("XRAY_BUF_SPLICE", "disable");
        }
        let mut child = xray
            .args(["run", "-c"])
            .arg(&config)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", program.binary.display()))?;
        capture(child.stdout.take().expect("piped"), self.view.logs.clone());
        capture(child.stderr.take().expect("piped"), self.view.logs.clone());

        let deadline = Instant::now() + START_TIMEOUT;
        let api = loop {
            if let Some(status) = child.try_wait()? {
                // Give the readers a moment to pick up the reason.
                tokio::time::sleep(Duration::from_millis(50)).await;
                bail!(self.last_error().unwrap_or_else(|| format!("Xray exited: {status}")));
            }
            if let Ok(api) = XrayApi::connect(&program.api).await
                && api.uptime_secs().await.is_ok()
            {
                break api;
            }
            if Instant::now() > deadline {
                let _ = child.kill().await;
                bail!("Xray did not answer on its API within {}s", START_TIMEOUT.as_secs());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        info!(
            "Xray {} is running with {} listener(s)",
            desired.xray_version,
            usable.inbounds.len()
        );
        {
            let mut live = self.view.live.lock().await;
            live.api = Some(api);
            live.started = Some(Instant::now());
            live.seen.clear();
            live.gone.clear();
        }
        self.child = Some(child);
        self.running = Some(Running {
            setup: setup.clone(),
            program,
            ways,
            shut_out: BTreeMap::new(),
            elsewhere: elsewhere(&usable),
            inbounds: usable.inbounds.into_iter().map(|i| (i.tag.clone(), i)).collect(),
            routing: usable.routing,
            exits: usable.exits,
            lines: usable.lines,
        });
        self.view.set(|s| s.version = desired.xray_version.clone());
        Ok(errors)
    }

    /// Books the last traffic, then ends the process.
    async fn stop(&mut self) {
        if self.child.is_some() {
            let read = async { self.view.live.lock().await.read_counters().await };
            let _ = tokio::time::timeout(Duration::from_secs(3), read).await;
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
        }
        self.forget_process().await;
    }

    async fn forget_process(&mut self) {
        self.child = None;
        self.running = None;
        {
            let mut live = self.view.live.lock().await;
            live.api = None;
            live.started = None;
            live.seen.clear();
            live.gone.clear();
        }
        self.view.set(|s| {
            s.state = XrayState::Stopped;
            s.inbound_errors.clear();
        });
    }

    fn last_error(&self) -> Option<String> {
        let logs = self.view.logs(8);
        logs.iter()
            .rev()
            .take_while(|l| !l.starts_with("---"))
            .find(|l| l.contains("Failed") || l.contains("failed") || l.contains("[Error]"))
            .map(|l| tidy(l))
    }

    /// Has Xray turn its JSON into the exact messages its API takes. Using the installed binary
    /// for this keeps the two in step whatever version is running, and validates the result.
    async fn encode(&self, program: &Program, state: &DesiredState) -> Result<Encoded> {
        let json = self.dir.join("next.json");
        let pb = self.dir.join("next.pb");
        write_private(&json, &config::build(state, &program.api, program.style))?;
        let args = ["convert", "pb", "-outpbfile"].map(OsStr::new);
        let result =
            ask(&program.binary, &[&args[..], &[pb.as_os_str(), json.as_os_str()]].concat()).await;
        let _ = std::fs::remove_file(&json);
        let bytes = result.and_then(|()| Ok(std::fs::read(&pb)?));
        let _ = std::fs::remove_file(&pb);
        let core =
            CoreConfig::decode(bytes?.as_slice()).context("decoding Xray's configuration")?;
        let router = core.app.into_iter().find(|a| a.r#type == "xray.app.router.Config");
        Ok(Encoded {
            inbounds: core.inbound.into_iter().map(|i| (i.tag.clone(), i)).collect(),
            outbounds: core.outbound.into_iter().map(|o| (o.tag.clone(), o)).collect(),
            router: Some(router.context("no routing section in Xray's configuration")?),
        })
    }

    /// Has Xray set everything up without opening a port. This finds mistakes that [`encode`]
    /// cannot see, such as two outbounds with the same name.
    ///
    /// [`encode`]: Self::encode
    async fn rehearse(&self, program: &Program, state: &DesiredState) -> Result<()> {
        let json = self.dir.join("next.json");
        write_private(&json, &config::build(state, &program.api, program.style))?;
        let args = ["run", "-test", "-c"].map(OsStr::new);
        let result = ask(&program.binary, &[&args[..], &[json.as_os_str()]].concat()).await;
        let _ = std::fs::remove_file(&json);
        result
    }

    /// Leaves out listeners Xray does not accept, so that they cannot keep the others down.
    async fn encode_usable(
        &self,
        program: &Program,
        state: &DesiredState,
    ) -> Result<(Encoded, Vec<InboundError>)> {
        if let Ok(encoded) = self.encode(program, state).await {
            return Ok((encoded, vec![]));
        }
        let mut errors = vec![];
        let mut usable = DesiredState { inbounds: vec![], ..state.clone() };
        for spec in &state.inbounds {
            let alone = DesiredState { inbounds: vec![spec.clone()], ..Default::default() };
            match self.encode(program, &alone).await {
                Ok(_) => usable.inbounds.push(spec.clone()),
                Err(e) => {
                    errors.push(InboundError { tag: spec.tag.clone(), error: format!("{e:#}") })
                }
            }
        }
        Ok((self.encode(program, &usable).await?, errors))
    }

    async fn test_routing(&self, routing: &RoutingSpec) -> Result<()> {
        let r = self.running.as_ref().context("Xray is not running on this node")?;
        let state = DesiredState { routing: routing.clone(), ..Default::default() };
        self.encode(&r.program, &state).await?;
        self.rehearse(&r.program, &state).await
    }
}

#[derive(Default)]
struct Encoded {
    inbounds: HashMap<String, InboundHandlerConfig>,
    outbounds: HashMap<String, OutboundHandlerConfig>,
    router: Option<TypedMessage>,
}

/// The outbounds that may come and go while Xray runs.
fn passing<T: AsRef<str>>(names: impl Iterator<Item = T>) -> BTreeSet<String> {
    names.filter(|n| n.as_ref().starts_with(exits::PREFIX)).map(|n| n.as_ref().into()).collect()
}

/// Customers over Hysteria2 whom the admin's rules may send through outbounds that others use too.
fn elsewhere(state: &DesiredState) -> BTreeSet<String> {
    let sessions = Sessions::of(state);
    sessions.elsewhere(&state.lines, &state.routing).into_iter().map(Into::into).collect()
}

/// The customers in a list who are not in the other one, or have to reconnect.
fn differing<'a>(
    list: &'a [UserSpec],
    other: &[UserSpec],
    moved: &HashSet<String>,
) -> Vec<&'a UserSpec> {
    let other: HashMap<&str, &str> = other.iter().map(|u| (&*u.key, &*u.uuid)).collect();
    let same = |u: &UserSpec| other.get(&*u.key).is_some_and(|uuid| *uuid == u.uuid);
    list.iter().filter(|u| !same(u) || moved.contains(&u.key)).collect()
}

/// Runs Xray for a question about a configuration. What it dislikes becomes the error.
async fn ask(binary: &Path, args: &[&OsStr]) -> Result<()> {
    let run = command(binary).args(args).stdin(Stdio::null()).kill_on_drop(true).output();
    let output = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .map_err(|_| anyhow!("Xray took too long to check the configuration"))??;
    if !output.status.success() {
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        let line = text.lines().rev().find(|l| l.to_lowercase().contains("failed"));
        bail!(tidy(line.unwrap_or("Xray rejected the configuration")));
    }
    Ok(())
}

fn command(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    if let Some(dir) = binary.parent() {
        cmd.env("XRAY_LOCATION_ASSET", dir);
    }
    cmd
}

/// Turns Xray's nested log lines into the part a person can act on.
fn tidy(line: &str) -> String {
    let mut text = line;
    if let Some((_, rest)) = text.split_once("] ") {
        text = rest;
    }
    let text = text.trim_end_matches(['|', ' ']).trim_start_matches("Failed to start: ");
    let parts: Vec<&str> = text
        .split(" > ")
        .map(|p| p.trim_start_matches("multierr: "))
        .filter(|p| !p.starts_with("main: ") || !text.contains(" > "))
        .collect();
    parts[parts.len().saturating_sub(2)..].join(": ").trim().to_string()
}

fn capture(stream: impl AsyncRead + Unpin + Send + 'static, logs: Arc<StdMutex<VecDeque<String>>>) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            // The system's journal keeps more than fits in memory here.
            let _ = writeln!(std::io::stdout(), "{line}");
            let mut logs = logs.lock().unwrap();
            if logs.len() >= LOG_LINES {
                logs.pop_front();
            }
            logs.push_back(line);
        }
    });
}

/// The config holds REALITY private keys, so only the agent may read it.
pub fn write_private(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    use std::io::Write;
    let temp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp).with_context(|| format!("writing {}", path.display()))?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)?;
    Ok(())
}

async fn exited(child: &mut Option<Child>) -> String {
    match child {
        Some(child) => match child.wait().await {
            Ok(status) => status.to_string(),
            Err(e) => e.to_string(),
        },
        None => std::future::pending().await,
    }
}

async fn fetched(fetching: &mut Option<Fetching>) {
    match fetching {
        Some(f) => {
            let _ = (&mut f.task).await;
        }
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_what_is_wrong_and_nothing_else() {
        for (line, wanted) in [
            (
                "Failed to start: main: failed to create server > multierr: app/proxyman/outbound: existing tag found: direct | ",
                "app/proxyman/outbound: existing tag found: direct",
            ),
            (
                "2026/12/22 13:00:00 [Error] a > infra/conf: no such list > infra/conf: NOPE",
                "infra/conf: no such list: infra/conf: NOPE",
            ),
            ("Failed to start: listen tcp: port in use", "listen tcp: port in use"),
        ] {
            assert_eq!(tidy(line), wanted);
        }
    }
}
