//! Panel settings, stored as one JSON document.

use super::customers::CountMode;
use crate::{util::random_code, xray::release};
use anyhow::{Context, Result};
use chrono::FixedOffset;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    /// The panel's own certificate. Agents recognise its key; browsers show a warning.
    SelfSigned,
    /// Free trusted certificate from Let's Encrypt, for a domain or a public IP address.
    LetsEncrypt,
    /// Certificate files the admin keeps up to date.
    Files,
    /// Plain HTTP on this machine only, for use behind a reverse proxy.
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Domain or IP address that agents, customers and admins reach the panel at.
    pub public_host: String,
    pub port: u16,
    /// Port in public addresses when a reverse proxy or port forwarding sits in front; 0 = `port`.
    pub public_port: u16,
    /// Secret first part of the admin interface's address.
    pub admin_path: String,
    /// Same for the address agents use. Fixed, so changing the admin path never cuts them off.
    pub agent_path: String,
    pub sub_path: String,
    /// Extra port that serves only subscriptions, e.g. the one customers already use; 0 = none.
    pub sub_port: u16,

    pub tls: TlsMode,
    pub cert_file: String,
    pub key_file: String,

    pub brand: String,
    /// `en` or `zh`: for messages the panel sends, and the interface until someone picks another.
    pub language: String,
    pub support_url: String,
    pub sub_update_hours: u32,
    /// Countries whose sites customers reach directly instead of through a server.
    pub sub_direct: Vec<String>,
    /// Traffic and time left as a line in the app's list of servers, for apps that do not show them.
    pub sub_show_usage: bool,
    pub currency: String,
    pub utc_offset_minutes: i32,
    /// Which traffic uses up a quota, unless a plan or customer says otherwise.
    pub count_mode: CountMode,

    pub xray_version: String,
    /// Servers get the panel's version of the agent by themselves after the panel was updated.
    pub update_agents: bool,

    pub telegram_token: String,
    pub telegram_admins: Vec<i64>,
    /// Replaceable for servers that cannot reach Telegram directly.
    pub telegram_api: String,
    pub telegram_daily_report: bool,
    /// Attach the database to the daily report.
    pub telegram_backup: bool,
    /// Remind customers this many days before they expire; 0 = never.
    pub remind_days: u32,

    pub backups_to_keep: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            public_host: String::new(),
            port: 8443,
            public_port: 0,
            admin_path: random_code(12),
            agent_path: random_code(20),
            sub_path: format!("s-{}", random_code(8)),
            sub_port: 0,
            tls: TlsMode::SelfSigned,
            cert_file: String::new(),
            key_file: String::new(),
            brand: "NodePanel".into(),
            language: "en".into(),
            support_url: String::new(),
            sub_update_hours: 12,
            sub_direct: vec![],
            sub_show_usage: false,
            currency: "USD".into(),
            utc_offset_minutes: chrono::Local::now().offset().local_minus_utc() / 60,
            count_mode: CountMode::Both,
            xray_version: release::DEFAULT_VERSION.into(),
            update_agents: true,
            telegram_token: String::new(),
            telegram_admins: vec![],
            telegram_api: "https://api.telegram.org".into(),
            telegram_daily_report: true,
            telegram_backup: false,
            remind_days: 3,
            backups_to_keep: 7,
        }
    }
}

impl Settings {
    pub fn load(db: &Connection) -> Result<Option<Self>> {
        let json: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key = 'panel'", [], |r| r.get(0))
            .optional()?;
        let settings: Option<Self> =
            json.map(|j| serde_json::from_str(&j).context("reading the settings")).transpose()?;
        Ok(settings.map(|mut s| {
            // Chosen before an update, and too old for what servers have to do since then.
            if release::is_older(&s.xray_version, release::OLDEST_VERSION) {
                s.xray_version = release::DEFAULT_VERSION.into();
            }
            s
        }))
    }

    pub fn save(&self, db: &Connection) -> Result<()> {
        db.execute(
            "INSERT INTO settings (key, value) VALUES ('panel', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![serde_json::to_string(self)?],
        )?;
        Ok(())
    }

    fn origin(&self, host: &str, port: u16) -> String {
        let scheme =
            if self.tls == TlsMode::Off && self.public_port == 0 { "http" } else { "https" };
        // IPv6 addresses need brackets in a URL.
        let host = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
        if (scheme, port) == ("https", 443) || (scheme, port) == ("http", 80) {
            format!("{scheme}://{host}")
        } else {
            format!("{scheme}://{host}:{port}")
        }
    }

    fn outside_port(&self) -> u16 {
        if self.public_port == 0 { self.port } else { self.public_port }
    }

    pub fn admin_url(&self) -> String {
        format!("{}/{}/", self.origin(&self.public_host, self.outside_port()), self.admin_path)
    }

    pub fn agent_url(&self) -> String {
        format!("{}/{}", self.origin(&self.public_host, self.outside_port()), self.agent_path)
    }

    /// For an agent on the panel's own server. Cloud servers often cannot reach themselves through
    /// their public address.
    pub fn local_agent_url(&self) -> String {
        let scheme = if self.tls == TlsMode::Off { "http" } else { "https" };
        format!("{scheme}://127.0.0.1:{}/{}", self.port, self.agent_path)
    }

    pub fn sub_url(&self, token: &str) -> String {
        let port = if self.sub_port == 0 { self.outside_port() } else { self.sub_port };
        format!("{}/{}/{token}", self.origin(&self.public_host, port), self.sub_path)
    }

    pub fn chinese(&self) -> bool {
        self.language == "zh"
    }

    pub fn t(&self, english: &'static str, chinese: &'static str) -> &'static str {
        if self.chinese() { chinese } else { english }
    }

    pub fn offset(&self) -> FixedOffset {
        FixedOffset::east_opt(self.utc_offset_minutes * 60)
            .unwrap_or_else(|| FixedOffset::east_opt(0).expect("zero is valid"))
    }

    /// Day number in the panel's time zone.
    pub fn day(&self, time: i64) -> i64 {
        (time + i64::from(self.utc_offset_minutes) * 60).div_euclid(86400)
    }

    pub fn hour(&self, time: i64) -> i64 {
        (time + i64::from(self.utc_offset_minutes) * 60).div_euclid(3600)
    }

    /// Unix time at which a day begins.
    pub fn day_start(&self, day: i64) -> i64 {
        day * 86400 - i64::from(self.utc_offset_minutes) * 60
    }
}

/// Paths are typed into addresses and must not collide with each other.
pub fn valid_path(path: &str) -> bool {
    (3..=64).contains(&path.len())
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A value stored outside the settings document, such as a key.
pub fn secret(db: &Connection, key: &str) -> Result<Option<String>> {
    Ok(db.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?)
}

pub fn set_secret(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn new_password() -> String {
    random_code(16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_built_for_every_setup() {
        let mut s = Settings {
            public_host: "203.0.113.5".into(),
            admin_path: "admin".into(),
            agent_path: "agent".into(),
            sub_path: "sub".into(),
            ..Default::default()
        };
        assert_eq!(s.admin_url(), "https://203.0.113.5:8443/admin/");
        assert_eq!(s.sub_url("abc"), "https://203.0.113.5:8443/sub/abc");
        s.sub_port = 2096;
        assert_eq!(s.sub_url("abc"), "https://203.0.113.5:2096/sub/abc");
        // Behind a reverse proxy: plain HTTP locally, HTTPS on 443 outside.
        s.tls = TlsMode::Off;
        s.public_port = 443;
        s.public_host = "panel.example.com".into();
        assert_eq!(s.agent_url(), "https://panel.example.com/agent");
        assert_eq!(s.local_agent_url(), "http://127.0.0.1:8443/agent");
        s.public_host = "2001:db8::1".into();
        assert_eq!(s.agent_url(), "https://[2001:db8::1]/agent");
    }

    #[test]
    fn days_follow_the_panels_time_zone() {
        let at = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp();
        let s = Settings { utc_offset_minutes: 480, ..Default::default() };
        // 16:00 UTC is midnight in UTC+8.
        let midnight = at("2026-12-22T16:00:00Z");
        assert_eq!(s.day(midnight), s.day(midnight - 1) + 1);
        assert_eq!(s.day_start(s.day(midnight + 5000)), midnight);
        assert_eq!(s.hour(midnight), s.hour(midnight + 3599));
    }
}
