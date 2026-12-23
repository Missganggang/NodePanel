//! SQLite storage.

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// Applied in order; `PRAGMA user_version` records how many have run. Never edit a released entry,
/// add a new one.
const MIGRATIONS: &[&str] = &["
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE admins (
    id INTEGER PRIMARY KEY,
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT NOT NULL,
    totp_secret TEXT,
    totp_last_step INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    admin_id INTEGER NOT NULL REFERENCES admins(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    seen_at INTEGER NOT NULL,
    ip TEXT NOT NULL,
    user_agent TEXT NOT NULL
);
CREATE TABLE api_tokens (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    read_only INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    used_at INTEGER
);

CREATE TABLE nodes (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    address TEXT NOT NULL DEFAULT '',
    detected_ip TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    sort INTEGER NOT NULL DEFAULT 0,
    traffic_rate REAL NOT NULL DEFAULT 1,
    block_private INTEGER NOT NULL DEFAULT 1,
    block_bittorrent INTEGER NOT NULL DEFAULT 1,
    log_connections INTEGER NOT NULL DEFAULT 0,
    custom_outbounds TEXT NOT NULL DEFAULT '[]',
    custom_rules TEXT NOT NULL DEFAULT '[]',
    note TEXT NOT NULL DEFAULT '',
    secret_hash TEXT UNIQUE,
    join_hash TEXT UNIQUE,
    join_expires_at INTEGER,
    last_batch TEXT,
    seen_at INTEGER,
    status TEXT,
    ssh_host_key TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE inbounds (
    id INTEGER PRIMARY KEY,
    node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    remark TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    listen TEXT NOT NULL DEFAULT '',
    port INTEGER NOT NULL,
    dest TEXT NOT NULL,
    server_names TEXT NOT NULL,
    private_key TEXT NOT NULL,
    public_key TEXT NOT NULL,
    short_ids TEXT NOT NULL,
    fingerprint TEXT NOT NULL DEFAULT 'chrome',
    flow TEXT NOT NULL DEFAULT 'xtls-rprx-vision',
    public_host TEXT NOT NULL DEFAULT '',
    public_port INTEGER,
    up INTEGER NOT NULL DEFAULT 0,
    down INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    UNIQUE (node_id, port)
);

CREATE TABLE plans (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    price_cents INTEGER NOT NULL DEFAULT 0,
    quota_bytes INTEGER NOT NULL DEFAULT 0,
    duration_days INTEGER NOT NULL DEFAULT 0,
    reset_period TEXT NOT NULL DEFAULT 'never',
    ip_limit INTEGER NOT NULL DEFAULT 0,
    all_inbounds INTEGER NOT NULL DEFAULT 1,
    enabled INTEGER NOT NULL DEFAULT 1,
    note TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE TABLE plan_inbounds (
    plan_id INTEGER NOT NULL REFERENCES plans(id) ON DELETE CASCADE,
    inbound_id INTEGER NOT NULL REFERENCES inbounds(id) ON DELETE CASCADE,
    PRIMARY KEY (plan_id, inbound_id)
) WITHOUT ROWID;

CREATE TABLE users (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    uuid TEXT NOT NULL UNIQUE,
    sub_token TEXT NOT NULL UNIQUE,
    enabled INTEGER NOT NULL DEFAULT 1,
    quota_bytes INTEGER NOT NULL DEFAULT 0,
    used_bytes INTEGER NOT NULL DEFAULT 0,
    total_up INTEGER NOT NULL DEFAULT 0,
    total_down INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER,
    start_days INTEGER,
    reset_period TEXT NOT NULL DEFAULT 'never',
    reset_anchor INTEGER,
    next_reset_at INTEGER,
    ip_limit INTEGER NOT NULL DEFAULT 0,
    plan_id INTEGER REFERENCES plans(id) ON DELETE SET NULL,
    access TEXT NOT NULL DEFAULT 'all' CHECK (access IN ('all', 'plan', 'custom')),
    group_name TEXT NOT NULL DEFAULT '',
    contact TEXT NOT NULL DEFAULT '',
    note TEXT NOT NULL DEFAULT '',
    telegram_id INTEGER,
    reminded_for INTEGER,
    online_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX users_expiry ON users(expires_at) WHERE expires_at IS NOT NULL;
CREATE INDEX users_reset ON users(next_reset_at) WHERE next_reset_at IS NOT NULL;
CREATE INDEX users_telegram ON users(telegram_id) WHERE telegram_id IS NOT NULL;
CREATE TABLE user_inbounds (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    inbound_id INTEGER NOT NULL REFERENCES inbounds(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, inbound_id)
) WITHOUT ROWID;
CREATE TABLE user_ips (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ip TEXT NOT NULL,
    node_id INTEGER NOT NULL,
    first_at INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, ip)
) WITHOUT ROWID;

CREATE TABLE payments (
    id INTEGER PRIMARY KEY,
    user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
    user_name TEXT NOT NULL,
    plan_name TEXT NOT NULL DEFAULT '',
    amount_cents INTEGER NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    expires_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX payments_time ON payments(created_at);
CREATE INDEX payments_user ON payments(user_id);

-- Days and hours are counted in the panel's time zone.
CREATE TABLE usage_daily (
    day INTEGER NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    node_id INTEGER NOT NULL,
    up INTEGER NOT NULL,
    down INTEGER NOT NULL,
    PRIMARY KEY (user_id, day, node_id)
) WITHOUT ROWID;
CREATE INDEX usage_daily_day ON usage_daily(day);
CREATE TABLE usage_hourly (
    hour INTEGER NOT NULL,
    node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    up INTEGER NOT NULL,
    down INTEGER NOT NULL,
    PRIMARY KEY (hour, node_id)
) WITHOUT ROWID;

CREATE TABLE audit (
    id INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    ip TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX audit_time ON audit(at);
"];

#[derive(Clone)]
pub struct Db {
    connection: Arc<Mutex<Connection>>,
    pub path: PathBuf,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        create_private(path)?;
        let mut connection =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        prepare(&mut connection)?;
        Ok(Self { connection: Arc::new(Mutex::new(connection)), path: path.into() })
    }

    /// Runs `work` on a thread where blocking is fine.
    pub async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.call_sync(work)).await?
    }

    pub fn call_sync<T>(&self, work: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        // A panic inside a transaction rolls it back, so the connection is still sound.
        let mut connection = self.connection.lock().unwrap_or_else(PoisonError::into_inner);
        work(&mut connection)
    }
}

pub fn prepare(connection: &mut Connection) -> Result<()> {
    connection.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    let version: u32 = connection.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let version = version as usize;
    ensure!(
        version <= MIGRATIONS.len(),
        "the database was written by a newer NodePanel; update this one first"
    );
    for (done, sql) in MIGRATIONS.iter().enumerate().skip(version) {
        let tx = connection.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", done as u32 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

/// The database holds private keys, so only the panel's own account may read it.
fn create_private(path: &Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_private(path, &[])
}

/// Writes a file that only the panel's own account may read.
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).with_context(|| format!("creating {}", path.display()))?;
    std::io::Write::write_all(&mut file, data)?;
    Ok(())
}

#[cfg(test)]
pub fn in_memory() -> Connection {
    let mut connection = Connection::open_in_memory().unwrap();
    prepare(&mut connection).unwrap();
    connection
}

/// True for the error SQLite raises when a value has to be unique and is not.
pub fn is_duplicate(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(e, _)
        if e.code == rusqlite::ErrorCode::ConstraintViolation
            && [2067, 1555].contains(&e.extended_code.get()))
}
