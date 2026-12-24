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
", "
-- Hysteria2 beside VLESS. One is reached over UDP, the other over TCP, so both can have a port.
CREATE TABLE new_inbounds (
    id INTEGER PRIMARY KEY,
    node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    protocol TEXT NOT NULL DEFAULT 'vless' CHECK (protocol IN ('vless', 'hysteria2')),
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
    certificate TEXT NOT NULL DEFAULT '',
    certificate_key TEXT NOT NULL DEFAULT '',
    obfs TEXT NOT NULL DEFAULT '',
    public_host TEXT NOT NULL DEFAULT '',
    public_port INTEGER,
    up INTEGER NOT NULL DEFAULT 0,
    down INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    UNIQUE (node_id, protocol, port)
);
INSERT INTO new_inbounds (id, node_id, remark, enabled, listen, port, dest, server_names,
        private_key, public_key, short_ids, fingerprint, flow, public_host, public_port, up, down, created_at)
    SELECT id, node_id, remark, enabled, listen, port, dest, server_names,
        private_key, public_key, short_ids, fingerprint, flow, public_host, public_port, up, down, created_at
    FROM inbounds;
DROP TABLE inbounds;
ALTER TABLE new_inbounds RENAME TO inbounds;

-- SOCKS5 servers that customers leave through.
CREATE TABLE exits (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL DEFAULT '',
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    password TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    -- Until when it is rented. Only a reminder.
    expires_at INTEGER,
    reminded_for INTEGER,
    note TEXT NOT NULL DEFAULT '',
    -- What sites see.
    ip TEXT NOT NULL DEFAULT '',
    country TEXT NOT NULL DEFAULT '',
    up INTEGER NOT NULL DEFAULT 0,
    down INTEGER NOT NULL DEFAULT 0,
    -- Since when the admins know that it does not work.
    alerted_at INTEGER,
    created_at INTEGER NOT NULL,
    UNIQUE (host, port, username, password)
);
-- What each server found out about an exit the last time.
CREATE TABLE exit_checks (
    exit_id INTEGER NOT NULL REFERENCES exits(id) ON DELETE CASCADE,
    node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    checked_at INTEGER NOT NULL,
    completed_at INTEGER,
    failures INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    udp INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (exit_id, node_id)
) WITHOUT ROWID;
-- The links of customers who have exits. Without an exit a link leaves from the server itself.
CREATE TABLE user_exits (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    slot INTEGER NOT NULL,
    exit_id INTEGER REFERENCES exits(id),
    PRIMARY KEY (user_id, slot)
) WITHOUT ROWID;
CREATE INDEX user_exits_exit ON user_exits(exit_id);
-- The highest slot ever given out, so that a link which was taken away never leads elsewhere.
ALTER TABLE users ADD COLUMN last_slot INTEGER NOT NULL DEFAULT 1;

-- Which traffic counts towards the quota: both, down or up; without it, as in the settings.
ALTER TABLE users ADD COLUMN count_mode TEXT;
ALTER TABLE plans ADD COLUMN count_mode TEXT;

-- The install command works as often as needed. Who had this server's place before goes on for a
-- while, until customers have found the new machine.
ALTER TABLE nodes ADD COLUMN install_token TEXT;
ALTER TABLE nodes ADD COLUMN prev_secret_hash TEXT;
ALTER TABLE nodes ADD COLUMN prev_until INTEGER;
ALTER TABLE nodes ADD COLUMN prev_ip TEXT NOT NULL DEFAULT '';
ALTER TABLE nodes ADD COLUMN prev_batch TEXT;
ALTER TABLE nodes ADD COLUMN prev_seen_at INTEGER;
CREATE UNIQUE INDEX nodes_prev_secret ON nodes(prev_secret_hash);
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
        keep_copy(&connection, path).context("backing up the database before the update")?;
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

/// Which entry of `MIGRATIONS` comes next; 0 means a new database.
fn version(connection: &Connection) -> Result<usize> {
    let version: u32 = connection.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    Ok(version as usize)
}

pub fn prepare(connection: &mut Connection) -> Result<()> {
    // Not with foreign keys: replacing a table would delete everything that refers to it.
    connection.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = OFF;
         PRAGMA busy_timeout = 5000;",
    )?;
    let version = version(connection)?;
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
    connection.execute_batch("PRAGMA foreign_keys = ON")?;
    Ok(())
}

/// The way back to the version from before an update, if this start is one.
fn keep_copy(connection: &Connection, path: &Path) -> Result<()> {
    let version = version(connection)?;
    if !(1..MIGRATIONS.len()).contains(&version) {
        return Ok(());
    }
    let copy = path.with_extension(format!("v{version}.db"));
    // Has to be empty for SQLite, and private.
    write_private(&copy, &[])?;
    connection.execute("VACUUM INTO ?1", [copy.to_string_lossy()])?;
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

/// Lets the database hold an enum under the names it has in JSON.
macro_rules! stored_as_text {
    ($type:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        impl rusqlite::types::FromSql for $type {
            fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                match value.as_str()? {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(rusqlite::types::FromSqlError::InvalidType),
                }
            }
        }

        impl rusqlite::ToSql for $type {
            fn to_sql(&self, value: rusqlite::types::Assign) -> rusqlite::Result<()> {
                match self { $(Self::$variant => $text,)+ }.to_sql(value)
            }
        }
    };
}
pub(crate) use stored_as_text;

/// True for the error SQLite raises when a value has to be unique and is not.
pub fn is_duplicate(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(e, _)
        if e.code == rusqlite::ErrorCode::ConstraintViolation
            && [2067, 1555].contains(&e.extended_code.get()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_database_keeps_everything_and_leaves_a_copy() {
        let dir = std::env::temp_dir().join(format!("np-db-{}", uuid::Uuid::new_v4()));
        let path = dir.join("panel.db");
        create_private(&path).unwrap();
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(MIGRATIONS[0]).unwrap();
            old.execute_batch(
                "PRAGMA user_version = 1; PRAGMA foreign_keys = ON;
                 INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0);
                 INSERT INTO inbounds (id, node_id, remark, port, dest, server_names, private_key, public_key,
                    short_ids, flow, public_port, up, created_at)
                 VALUES (7, 1, 'main', 443, 'x.com:443', '[\"x.com\"]', 'k', 'p', '[\"ab\"]', '', 444, 5, 9);
                 INSERT INTO plans (id, name, created_at) VALUES (1, 'P', 0);
                 INSERT INTO plan_inbounds VALUES (1, 7);
                 INSERT INTO users (id, name, uuid, sub_token, access, created_at) VALUES (1, 'Anna', 'u', 's', 'custom', 0);
                 INSERT INTO user_inbounds VALUES (1, 7);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        db.call_sync(|db| {
            let row = db.query_row(
                "SELECT protocol, remark, port, dest, private_key, flow, public_port, up, created_at FROM inbounds WHERE id = 7",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, i64>(6)?, r.get::<_, i64>(7)?, r.get::<_, i64>(8)?)),
            )?;
            let text = |t: &str| t.to_string();
            assert_eq!(row, (text("vless"), text("main"), 443, text("x.com:443"), text("k"), text(""), 444, 5, 9));
            let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
            assert_eq!(count("SELECT COUNT(*) FROM plan_inbounds, user_inbounds"), 1);
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
            // The links between tables work with the new one.
            db.execute("DELETE FROM nodes", [])?;
            assert_eq!(count("SELECT (SELECT COUNT(*) FROM plan_inbounds) + (SELECT COUNT(*) FROM user_inbounds)"), 0);
            Ok(())
        })
        .unwrap();
        let copy = Connection::open(dir.join("panel.v1.db")).unwrap();
        assert!(copy.prepare("SELECT 1 FROM inbounds WHERE id = 7").unwrap().exists([]).unwrap());
        assert_eq!(copy.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop((db, copy));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
