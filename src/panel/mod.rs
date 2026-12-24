//! The panel: admin interface, agent API, subscriptions and everything behind them.

mod addresses;
mod agent_api;
mod api;
pub mod auth;
pub mod backup;
pub mod certs;
pub mod customers;
pub mod db;
mod deploy;
mod desired;
mod devices;
mod error;
mod exits;
mod import;
mod inbounds;
mod jobs;
mod links;
mod listener;
mod live;
mod nodes;
mod programs;
pub mod settings;
mod subscription;
mod telegram;
mod traffic;
mod ui;
mod updates;

use crate::{
    shared::{Action, DesiredState},
    util::{now, random_token},
};
use anyhow::{Context, Result, anyhow, bail};
use auth::{Actor, LoginGuard};
use axum::{
    Router,
    http::{HeaderName, HeaderValue, StatusCode, header},
};
use axum_server::{
    Handle,
    tls_rustls::{RustlsAcceptor, RustlsConfig},
};
use certs::{Certificate, CertificateInfo};
use db::Db;
use error::{ApiResult, bad};
use live::{Live, lock};
pub use nodes::valid_host;
use rusqlite::params;
use serde_json::Value;
use settings::{Settings, TlsMode};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use tower_http::{compression::CompressionLayer, set_header::SetResponseHeaderLayer};
use tracing::{info, warn};

pub struct App {
    pub dir: PathBuf,
    pub db: Db,
    settings: RwLock<Arc<Settings>>,
    /// Counts changes that may concern a node; agents waiting for news watch it.
    changes: watch::Sender<u64>,
    live: Live,
    login_guard: LoginGuard,
    login_slots: Semaphore,
    decoy_hash: String,
    programs: programs::Programs,
    xray_cache: programs::XrayCache,
    deploys: deploy::Deploys,
    bot: telegram::Bot,
    http: reqwest::Client,
    tls: Option<RustlsConfig>,
    certificate: Mutex<Option<CertificateInfo>>,
    own_pin: String,
    /// Nodes reported as offline, and since when.
    down: Mutex<HashMap<i64, i64>>,
    /// Where the domains of the nodes lead.
    places: Mutex<HashMap<i64, addresses::Place>>,
    /// Where the panel's own name leads, for a domain that is to lead there as well.
    own_ip: Mutex<Option<IpAddr>>,
    /// When the panel last tried to update the agent of a node by itself.
    agent_updates: Mutex<HashMap<i64, i64>>,
    started_at: i64,
    stopping: CancellationToken,
    restart: std::sync::atomic::AtomicBool,
}

/// The same rules for the web interface and the command line.
pub fn check_settings(settings: &Settings) -> Result<()> {
    api::settings::check(settings).map_err(|e| anyhow!(e.message))
}

pub fn db_path(dir: &Path) -> PathBuf {
    dir.join("panel.db")
}

/// Stores the first settings and creates the admin account. Returns its password.
pub fn set_up(db: &Db, settings: &Settings, username: &str) -> Result<String> {
    let password = settings::new_password();
    let hash = auth::hash_password(&password)?;
    db.call_sync(|db| {
        let tx = db.transaction()?;
        settings.save(&tx)?;
        tx.execute(
            "INSERT INTO admins (username, password_hash, created_at) VALUES (?1, ?2, ?3)",
            params![username, hash, now()],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    Ok(password)
}

/// Runs until the process is asked to stop. Changed addresses or a restored backup start it over
/// without ending the process.
pub async fn run(dir: PathBuf) -> Result<()> {
    let mut signal = std::pin::pin!(crate::agent::shutdown_signal());
    loop {
        backup::finish_restore(&dir)?;
        let app = App::open(&dir)?;
        let serving = app.clone().serve();
        tokio::pin!(serving);
        tokio::select! {
            result = &mut serving => result?,
            () = &mut signal => {
                info!("stopping");
                app.stopping.cancel();
                return serving.await;
            }
        }
        if !app.restart.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        info!("restarting with the new settings");
    }
}

/// Opens a port on every address of this machine.
async fn listen(port: u16) -> io::Result<TcpListener> {
    // On Linux an IPv6 socket serves IPv4 as well, unless IPv6 is switched off.
    #[cfg(target_os = "linux")]
    match TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await {
        Err(e) if e.kind() != io::ErrorKind::AddrInUse => {}
        result => return result,
    }
    #[cfg(not(target_os = "linux"))]
    let _ = Ipv6Addr::UNSPECIFIED;
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await
}

impl App {
    pub fn open(dir: &Path) -> Result<Arc<Self>> {
        let db = Db::open(&db_path(dir))?;
        let (settings, certificate, own_pin) = db.call_sync(|db| {
            let Some(settings) = Settings::load(db)? else {
                bail!("this panel is not set up yet; run `nodepanel panel init` first");
            };
            let certificate = certs::load(db, &settings)?;
            Ok((settings, certificate, certs::own_pin(db)?))
        })?;
        let http = crate::tls::http_client(&[])?.timeout(Duration::from_secs(300)).build()?;
        let (config, info) = match certificate {
            Some(Certificate { config, info }) => {
                (Some(RustlsConfig::from_config(config)), Some(info))
            }
            None => (None, None),
        };
        Ok(Arc::new(Self {
            dir: dir.into(),
            db,
            settings: RwLock::new(Arc::new(settings)),
            changes: watch::Sender::new(0),
            live: Live::default(),
            login_guard: LoginGuard::default(),
            login_slots: Semaphore::new(2),
            decoy_hash: auth::hash_password(&random_token(16))?,
            programs: programs::Programs::new()?,
            xray_cache: programs::XrayCache::new(dir, http.clone()),
            deploys: deploy::Deploys::default(),
            bot: telegram::Bot::default(),
            http,
            tls: config,
            certificate: Mutex::new(info),
            own_pin,
            down: Mutex::default(),
            places: Mutex::default(),
            own_ip: Mutex::default(),
            agent_updates: Mutex::default(),
            started_at: now(),
            stopping: CancellationToken::new(),
            restart: false.into(),
        }))
    }

    async fn serve(self: Arc<Self>) -> Result<()> {
        let settings = self.settings();
        let address = |port| {
            if settings.tls == TlsMode::Off {
                format!("127.0.0.1:{port}")
            } else {
                format!("port {port}")
            }
        };
        let mut listeners = vec![(settings.port, self.router())];
        if settings.sub_port != 0 && settings.sub_port != settings.port {
            listeners.push((settings.sub_port, self.subscription_router()));
        }
        let mut servers = JoinSet::new();
        for (port, router) in listeners {
            let listener = if settings.tls == TlsMode::Off {
                TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await
            } else {
                listen(port).await
            };
            let listener = listener.with_context(|| format!("cannot open {}", address(port)))?;
            let handle = Handle::new();
            servers.spawn(serve_on(listener.into_std()?, router, self.tls.clone(), handle.clone()));
            let stopping = self.stopping.clone();
            tokio::spawn(async move {
                stopping.cancelled().await;
                handle.graceful_shutdown(Some(Duration::from_secs(3)));
            });
        }
        info!("NodePanel {} is ready at {}", crate::VERSION, settings.admin_url());

        let mut background = JoinSet::new();
        background.spawn(jobs::run(self.clone()));
        background.spawn(telegram::run(self.clone()));
        tokio::select! {
            Some(ended) = servers.join_next() => ended??,
            Some(ended) = background.join_next() => {
                ended.context("a background task failed")?;
            }
            () = self.stopping.cancelled() => {}
        }
        self.stopping.cancel();
        while let Some(ended) = servers.join_next().await {
            ended??;
        }
        background.shutdown().await;
        Ok(())
    }

    fn router(self: &Arc<Self>) -> Router {
        let s = self.settings();
        let fixed = |name: HeaderName, value: &'static str| {
            SetResponseHeaderLayer::if_not_present(name, HeaderValue::from_static(value))
        };
        Router::new()
            .nest(&format!("/{}", s.admin_path), api::router(self))
            .route(&format!("/{}/", s.admin_path), axum::routing::get(ui::index))
            .merge(self.subscription_router())
            .route_layer(axum::middleware::from_fn(listener::require_https))
            .layer(CompressionLayer::new())
            .nest(&format!("/{}", s.agent_path), agent_api::router().with_state(self.clone()))
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(fixed(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
            .layer(fixed(header::X_FRAME_OPTIONS, "DENY"))
            .layer(fixed(header::REFERRER_POLICY, "no-referrer"))
            .layer(fixed(header::CACHE_CONTROL, "no-store"))
    }

    fn subscription_router(self: &Arc<Self>) -> Router {
        Router::new()
            .nest(&format!("/{}", self.settings().sub_path), subscription::router())
            .with_state(self.clone())
    }

    pub fn settings(&self) -> Arc<Settings> {
        self.settings.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    async fn save_settings(&self, new: Settings) -> Result<Arc<Settings>> {
        let new = Arc::new(new);
        let copy = new.clone();
        self.db.call(move |db| copy.save(db)).await?;
        *self.settings.write().unwrap_or_else(std::sync::PoisonError::into_inner) = new.clone();
        Ok(new)
    }

    /// Tells every waiting agent to look whether something changed for it.
    fn changed(&self) {
        self.changes.send_modify(|n| *n += 1);
    }

    /// Ends the current run; [`run`] starts the panel again.
    fn restart_soon(self: &Arc<Self>) {
        let app = self.clone();
        tokio::spawn(async move {
            // Gives agents the time to hear about a new address on the old one, and the admin's
            // browser its answer.
            tokio::time::sleep(Duration::from_secs(2)).await;
            app.restart.store(true, std::sync::atomic::Ordering::Relaxed);
            app.stopping.cancel();
        });
    }

    /// What a node should be running, as far as its agent understands it.
    async fn desired_state(&self, node_id: i64, level: u32) -> Result<DesiredState> {
        let settings = self.settings();
        let refused = lock(&self.live.devices).refusals();
        self.db
            .call(move |db| desired::desired_state(db, &settings, refused, node_id, level, now()))
            .await
    }

    /// Asks a node to do something and waits for its answer.
    async fn command(&self, node_id: i64, action: Action, patience: Duration) -> ApiResult<Value> {
        if !nodes::is_online(self, node_id).await? {
            return Err(bad("node_offline", "This server is not connected right now"));
        }
        let mut pending = self.live.send(node_id, action);
        match tokio::time::timeout(patience, &mut pending.answer).await {
            Ok(Ok(result)) if result.ok => Ok(result.data),
            Ok(Ok(result)) => Err(bad("node_failed", result.error.unwrap_or_default())),
            _ => Err(bad("node_timeout", "The server did not answer in time")),
        }
    }

    fn audit(&self, actor: &Actor, action: &'static str, detail: impl Into<String>) {
        self.audit_as(&actor.name, actor.ip, action, detail);
    }

    fn audit_as(&self, actor: &str, ip: IpAddr, action: &'static str, detail: impl Into<String>) {
        let (db, actor, detail) = (self.db.clone(), actor.to_string(), detail.into());
        tokio::spawn(async move {
            let saved = db
                .call(move |db| {
                    db.execute(
                        "INSERT INTO audit (at, actor, ip, action, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![now(), actor, ip.to_string(), action, detail],
                    )?;
                    Ok(())
                })
                .await;
            if let Err(e) = saved {
                warn!("cannot write to the activity log: {e:#}");
            }
        });
    }

    /// Sends a message to the admins, if Telegram is set up.
    fn notify(&self, text: String) {
        self.bot.to_admins(&self.settings(), text);
    }

    /// Re-assigns device slots and tells the nodes if someone has to be refused or let in.
    async fn enforce_device_limits(&self, at: i64) -> Result<()> {
        let limits: HashMap<i64, i64> = self
            .db
            .call(|db| {
                let mut q =
                    db.prepare_cached("SELECT id, ip_limit FROM users WHERE ip_limit > 0")?;
                Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await?;
        if lock(&self.live.devices).enforce(&limits, at) {
            self.changed();
        }
        Ok(())
    }

    fn certificate(&self) -> Option<CertificateInfo> {
        lock(&self.certificate).clone()
    }

    /// Keys by which servers recognise the panel, the one in use first.
    fn pins(&self) -> Vec<String> {
        let mut pins: Vec<String> = self.certificate().map(|c| c.pin).into_iter().collect();
        if !pins.contains(&self.own_pin) {
            pins.push(self.own_pin.clone());
        }
        pins
    }

    /// Puts a new certificate to use without interrupting anything.
    async fn use_certificate(&self, new: Certificate) {
        let same_key = lock(&self.certificate)
            .replace(new.info.clone())
            .is_some_and(|c| c.pin == new.info.pin);
        if !same_key {
            // Agents learn the new key while the old one still answers.
            self.changed();
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if let Some(tls) = &self.tls {
            tls.reload_from_config(new.config);
        }
    }
}

/// What a script needs to install the first server together with the panel.
pub struct NewNode {
    pub command: String,
    pub local_url: String,
    pub token: String,
    pub pin: String,
}

/// Adds a server with the default inbounds, for use from the command line.
pub async fn add_node(app: &App, name: String) -> Result<NewNode> {
    let token = app
        .db
        .call(move |db| {
            let tx = db.transaction()?;
            let node = nodes::NodeInput { name, ..Default::default() };
            let node_id = nodes::save(&tx, None, &node, now())?;
            for inbound in inbounds::defaults(node_id) {
                inbounds::save(&tx, None, &inbound, now())?;
            }
            let token = nodes::install_token(&tx, node_id, false)?;
            tx.commit()?;
            Ok(token)
        })
        .await?;
    Ok(NewNode {
        command: nodes::install_command(app, &token, true),
        local_url: app.settings().local_agent_url(),
        token,
        pin: app.certificate().map(|c| c.pin).unwrap_or_default(),
    })
}

async fn serve_on(
    listener: std::net::TcpListener,
    router: Router,
    tls: Option<RustlsConfig>,
    handle: Handle<SocketAddr>,
) -> io::Result<()> {
    let service = router.into_make_service_with_connect_info::<SocketAddr>();
    match tls {
        Some(tls) => {
            let acceptor = listener::Detect(RustlsAcceptor::new(tls));
            axum_server::from_tcp(listener)?.acceptor(acceptor).handle(handle).serve(service).await
        }
        None => axum_server::from_tcp(listener)?.handle(handle).serve(service).await,
    }
}
