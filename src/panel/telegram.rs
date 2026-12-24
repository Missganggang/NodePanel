//! The Telegram bot: news for the admins, account information for customers.

use super::{
    App, backup,
    customers::{self, Customer, DAY, MAY_CONNECT},
    exits::checks::{self, News, Trouble},
    live::lock,
    nodes,
    settings::Settings,
    subscription::size,
    traffic::Depleted,
};
use crate::{agent::exits::in_chinese, util::now};
use anyhow::{Result, anyhow};
use chrono::DateTime;
use rusqlite::{Connection, named_params, params};
use serde_json::{Value, json};
use std::{
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

pub struct Bot {
    outgoing: UnboundedSender<Message>,
    queue: Mutex<Option<UnboundedReceiver<Message>>>,
    /// Name of the bot, or what is wrong with the setup.
    pub state: Mutex<Option<Result<String, String>>>,
}

impl Default for Bot {
    fn default() -> Self {
        let (outgoing, queue) = unbounded_channel();
        Self { outgoing, queue: Mutex::new(Some(queue)), state: Mutex::default() }
    }
}

struct Message {
    chat: i64,
    text: String,
    file: Option<(String, Vec<u8>)>,
}

impl Bot {
    /// The bot's user name, once Telegram has accepted the token.
    pub fn name(&self) -> Option<String> {
        lock(&self.state).as_ref()?.as_ref().ok().cloned()
    }

    pub fn to_admins(&self, settings: &Settings, text: String) {
        for admin in &settings.telegram_admins {
            self.to(settings, *admin, text.clone());
        }
    }

    pub fn to(&self, settings: &Settings, chat: i64, text: String) {
        if !settings.telegram_token.is_empty() {
            let _ = self.outgoing.send(Message { chat, text, file: None });
        }
    }

    fn file(&self, chat: i64, text: String, name: String, data: Vec<u8>) {
        let _ = self.outgoing.send(Message { chat, text, file: Some((name, data)) });
    }
}

/// Seconds between the tries to deliver a message.
const PAUSES: [u64; 4] = [3, 15, 60, 300];

/// What came back instead of a result.
#[derive(Debug)]
enum Failure {
    Unreachable(anyhow::Error),
    /// Too many messages at once; Telegram says how many seconds to wait.
    TooFast(u64),
    Refused(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Unreachable(e) => write!(f, "Telegram cannot be reached: {e:#}"),
            Self::TooFast(seconds) => write!(f, "Telegram asks for a pause of {seconds} seconds"),
            Self::Refused(reason) => write!(f, "Telegram: {reason}"),
        }
    }
}

/// Calls the bot API. Errors never contain the address, because the token is part of it.
async fn call(
    app: &App,
    settings: &Settings,
    method: &str,
    body: &Value,
    patience: u64,
) -> Result<Value, Failure> {
    let url = format!("{}/bot{}/{method}", settings.telegram_api, settings.telegram_token);
    result(app.http.post(url).timeout(Duration::from_secs(patience)).json(body).send().await).await
}

async fn result(reply: reqwest::Result<reqwest::Response>) -> Result<Value, Failure> {
    let unreachable = |e: reqwest::Error| Failure::Unreachable(e.without_url().into());
    let mut body: Value = reply.map_err(unreachable)?.json().await.map_err(unreachable)?;
    if body["ok"] == true {
        return Ok(body["result"].take());
    }
    if let Some(seconds) = body["parameters"]["retry_after"].as_u64() {
        return Err(Failure::TooFast(seconds));
    }
    let reason = body["description"].as_str().unwrap_or("unknown error").to_string();
    Err(match body["error_code"].as_u64() {
        Some(500..) => Failure::Unreachable(anyhow!(reason)),
        _ => Failure::Refused(reason),
    })
}

async fn send(app: &App, settings: &Settings, message: &Message) -> Result<(), Failure> {
    if let Some((name, data)) = &message.file {
        let form = reqwest::multipart::Form::new()
            .text("chat_id", message.chat.to_string())
            .text("caption", message.text.clone())
            .part(
                "document",
                reqwest::multipart::Part::bytes(data.clone()).file_name(name.clone()),
            );
        let url = format!("{}/bot{}/sendDocument", settings.telegram_api, settings.telegram_token);
        result(app.http.post(url).multipart(form).send().await).await?;
        return Ok(());
    }
    let text: String = message.text.chars().take(4000).collect();
    let body = json!({ "chat_id": message.chat, "text": text, "link_preview_options": { "is_disabled": true } });
    call(app, settings, "sendMessage", &body, 20).await?;
    Ok(())
}

async fn deliver(app: &App, message: Message) {
    let mut pauses = PAUSES.into_iter();
    loop {
        let settings = app.settings();
        if settings.telegram_token.is_empty() {
            return;
        }
        let Err(failure) = send(app, &settings, &message).await else { return };
        let pause = match (&failure, pauses.next()) {
            (Failure::Unreachable(_), Some(pause)) => pause,
            (Failure::TooFast(seconds), Some(_)) => *seconds,
            _ => {
                tracing::warn!("a Telegram message was not delivered: {failure}");
                if message.file.is_some() {
                    let problem = settings.t("The backup could not be sent", "备份发送失败");
                    app.bot.to(&settings, message.chat, format!("⚠️ {problem}: {failure}"));
                }
                return;
            }
        };
        tokio::time::sleep(Duration::from_secs(pause)).await;
    }
}

pub async fn run(app: Arc<App>) {
    let queue = lock(&app.bot.queue).take();
    let Some(mut queue) = queue else { return };
    let sending = async {
        while let Some(message) = queue.recv().await {
            deliver(&app, message).await;
        }
    };
    tokio::join!(sending, receive(&app));
}

/// Waits for messages to the bot. Starts and stops with the token in the settings.
async fn receive(app: &Arc<App>) {
    let mut token = String::new();
    let mut offset = 0i64;
    let mut connected = false;
    loop {
        let settings = app.settings();
        if token != settings.telegram_token {
            token = settings.telegram_token.clone();
            (offset, connected) = (0, false);
            *lock(&app.bot.state) = None;
        }
        if token.is_empty() {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        let body = json!({ "offset": offset, "timeout": 25, "allowed_updates": ["message"] });
        let reply = match connected {
            true => call(app, &settings, "getUpdates", &body, 40).await,
            false => call(app, &settings, "getMe", &json!({}), 20).await,
        };
        match reply {
            Ok(me) if !connected => {
                let name = me["username"].as_str().unwrap_or_default().to_string();
                *lock(&app.bot.state) = Some(Ok(name));
                connected = true;
            }
            Ok(updates) => {
                for update in updates.as_array().into_iter().flatten() {
                    offset = offset.max(update["update_id"].as_i64().unwrap_or(0) + 1);
                    let message = &update["message"];
                    // Account details do not belong in groups.
                    if message["chat"]["type"] != "private" {
                        continue;
                    }
                    if let (Some(chat), Some(text)) =
                        (message["chat"]["id"].as_i64(), message["text"].as_str())
                        && let Err(e) = answer(app, chat, text.trim()).await
                    {
                        tracing::warn!("answering a Telegram message failed: {e:#}");
                    }
                }
            }
            Err(e) => {
                tracing::debug!("waiting for Telegram: {e}");
                *lock(&app.bot.state) = Some(Err(e.to_string()));
                connected = false;
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }
    }
}

async fn answer(app: &Arc<App>, chat: i64, text: &str) -> Result<()> {
    let settings = app.settings();
    let (command, argument) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let command = command.split('@').next().unwrap_or_default().to_lowercase();
    let argument = argument.trim().to_string();
    if settings.telegram_admins.contains(&chat) {
        let reply = match command.as_str() {
            "/status" => status(app).await?,
            "/find" => find(app, argument).await?,
            "/backup" => {
                let data = backup::create(app).await?;
                let name = backup::file_name(&settings, now());
                app.bot.file(chat, settings.t("Keep this file safe.", "请妥善保管此文件。").into(), name, data);
                return Ok(());
            }
            _ => settings
                .t(
                    "/status – servers and traffic\n/find <name> – look up a customer\n/backup – download the database",
                    "/status – 服务器与流量\n/find <名称> – 查找客户\n/backup – 下载数据库",
                )
                .into(),
        };
        app.bot.to(&settings, chat, reply);
        return Ok(());
    }

    if command == "/start" && !argument.is_empty() {
        // The link on a customer's page carries their subscription token.
        app.db
            .call(move |db| {
                db.execute(
                    "UPDATE users SET telegram_id = ?2 WHERE sub_token = ?1",
                    params![argument, chat],
                )?;
                Ok(())
            })
            .await?;
    }
    let mine: Vec<Customer> = app
        .db
        .call(move |db| {
            let ids: Vec<i64> = db
                .prepare("SELECT id FROM users WHERE telegram_id = ?1 ORDER BY id LIMIT 10")?
                .query_map([chat], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            ids.into_iter()
                .filter_map(|id| customers::find(db, "u.id = :key", id, now()).transpose())
                .collect()
        })
        .await?;
    let reply = if mine.is_empty() {
        let hint = settings.t(
            "This chat is not linked to an account yet. Please send this number to your provider:",
            "此聊天尚未绑定账户。请将以下编号发送给服务商：",
        );
        format!("{hint}\n{chat}")
    } else {
        mine.iter().map(|c| account(&settings, c)).collect::<Vec<_>>().join("\n\n")
    };
    app.bot.to(&settings, chat, reply);
    Ok(())
}

fn date(settings: &Settings, at: i64) -> String {
    DateTime::from_timestamp(at, 0)
        .unwrap_or_default()
        .with_timezone(&settings.offset())
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

fn state_name(settings: &Settings, status: &str) -> &'static str {
    match status {
        "active" => settings.t("active", "使用中"),
        "waiting" => settings.t("starts at first use", "首次使用时开始计时"),
        "expired" => settings.t("expired", "已到期"),
        "depleted" => settings.t("traffic used up", "流量已用完"),
        _ => settings.t("disabled", "已停用"),
    }
}

fn account(settings: &Settings, c: &Customer) -> String {
    let quota = if c.quota_bytes > 0 { size(c.quota_bytes) } else { "∞".into() };
    let end = c.expires_at.map_or_else(|| "∞".into(), |at| date(settings, at));
    format!(
        "👤 {} – {}\n📊 {} / {quota}\n📅 {end}\n🔗 {}",
        c.name,
        state_name(settings, &c.status),
        size(c.used_bytes),
        settings.sub_url(&c.sub_token),
    )
}

async fn find(app: &App, text: String) -> Result<String> {
    let settings = app.settings();
    if text.is_empty() {
        return Ok(settings.t("Usage: /find <name>", "用法：/find <名称>").into());
    }
    let found: Vec<Customer> = app
        .db
        .call(move |db| {
            let ids: Vec<i64> = db
                .prepare("SELECT id FROM users WHERE instr(lower(name), lower(?1)) > 0 ORDER BY name LIMIT 10")?
                .query_map([text], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            ids.into_iter()
                .filter_map(|id| customers::find(db, "u.id = :key", id, now()).transpose())
                .collect()
        })
        .await?;
    if found.is_empty() {
        return Ok(settings.t("Nobody found.", "未找到客户。").into());
    }
    Ok(found.iter().map(|c| account(&settings, c)).collect::<Vec<_>>().join("\n\n"))
}

async fn status(app: &App) -> Result<String> {
    let settings = app.settings();
    let online = lock(&app.live.devices).online_users().count();
    let s = settings.clone();
    let (nodes, allowed, total) = app
        .db
        .call(move |db| {
            let nodes = nodes::list(db, &s, now())?;
            let (allowed, total): (i64, i64) = db.query_row(
                &format!("SELECT COALESCE(SUM({MAY_CONNECT}), 0), COUNT(*) FROM users u"),
                named_params! { ":now": now() },
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((nodes, allowed, total))
        })
        .await?;
    let mut out = format!(
        "{}\n",
        if settings.chinese() {
            format!("👥 在线 {online}，可用 {allowed}，共 {total}")
        } else {
            format!("👥 {online} online, {allowed} active, {total} in total")
        }
    );
    for n in nodes {
        let icon = match n.state {
            "online" => "🟢",
            "offline" => "🔴",
            _ => "⚪",
        };
        out += &format!(
            "{icon} {} – {} {}\n",
            n.name,
            settings.t("today", "今日"),
            size(n.traffic_today)
        );
    }
    Ok(out)
}

/// The first few of a list that may be long.
fn some(settings: &Settings, list: &[String], most: usize, between: &str) -> String {
    let mut text = list.iter().take(most).cloned().collect::<Vec<_>>().join(between);
    if list.len() > most {
        let more = list.len() - most;
        text += between;
        text += &if settings.chinese() {
            format!("…… 另有 {more} 个")
        } else {
            format!("… and {more} more")
        };
    }
    text
}

/// Exits that stopped working, or work again.
pub fn exits_changed(app: &App, news: &News) {
    let settings = app.settings();
    if !news.broken.is_empty() {
        let one = |t: &Trouble| {
            let chinese = if settings.chinese() { in_chinese(&t.error) } else { None };
            let error = chinese.unwrap_or(&t.error);
            format!(
                "{} ({})\n   {error}\n   👤 {}",
                t.title,
                some(&settings, &t.nodes, 3, ", "),
                some(&settings, &t.customers, 5, ", "),
            )
        };
        let list: Vec<String> = news.broken.iter().map(one).collect();
        let head = settings.t("Exit IPs that do not work:", "以下落地 IP 无法使用：");
        app.notify(format!("🔴 {head}\n\n{}", some(&settings, &list, 15, "\n\n")));
    }
    if !news.works_again.is_empty() {
        let head = settings.t("Exit IPs that work again:", "以下落地 IP 已恢复：");
        app.notify(format!("🟢 {head}\n{}", some(&settings, &news.works_again, 40, "\n")));
    }
}

/// Days before the rental of an exit ends.
const EXIT_NOTICE: i64 = 3;

/// Tells once about every exit whose rental ends soon: its customers would lose their way out.
pub async fn exits_ending(app: &App) -> Result<()> {
    let list = app.db.call(|db| checks::ending(db, now(), EXIT_NOTICE)).await?;
    if list.is_empty() {
        return Ok(());
    }
    let settings = app.settings();
    let one = |(title, at, customers): &(String, i64, i64)| {
        let day = &date(&settings, *at)[..10];
        if settings.chinese() {
            format!("{title} – {day}，{customers} 个客户")
        } else {
            format!("{title} – {day}, customers: {customers}")
        }
    };
    let lines: Vec<String> = list.iter().map(one).collect();
    let head = settings.t("Exit IPs that end soon:", "以下落地 IP 即将到期：");
    app.notify(format!("📅 {head}\n{}", some(&settings, &lines, 40, "\n")));
    Ok(())
}

/// Told as soon as someone has used up their traffic.
pub fn customers_depleted(app: &Arc<App>, list: Depleted) {
    let app = app.clone();
    tokio::spawn(async move {
        let settings = app.settings();
        let names: Vec<&str> = list.iter().map(|(_, name)| name.as_str()).collect();
        app.bot.to_admins(
            &settings,
            format!("📉 {}: {}", settings.t("Traffic used up", "流量已用完"), names.join(", ")),
        );
        let ids: Vec<i64> = list.iter().map(|(id, _)| *id).collect();
        tell_customers(&app, ids, |s, c| {
            format!(
                "📉 {}\n\n{}",
                s.t(
                    "Your traffic is used up. Please contact your provider to continue.",
                    "您的流量已用完，请联系服务商续费。"
                ),
                account(s, c)
            )
        })
        .await;
    });
}

pub async fn customers_expired(app: &Arc<App>, list: Vec<(i64, String)>) {
    let settings = app.settings();
    let names: Vec<&str> = list.iter().map(|(_, name)| name.as_str()).collect();
    app.bot.to_admins(
        &settings,
        format!("⏰ {}: {}", settings.t("Expired", "已到期"), names.join(", ")),
    );
    tell_customers(app, list.iter().map(|(id, _)| *id).collect(), |s, c| {
        format!(
            "⏰ {}\n\n{}",
            s.t(
                "Your subscription has ended. Please contact your provider to renew it.",
                "您的套餐已到期，请联系服务商续费。"
            ),
            account(s, c)
        )
    })
    .await;
}

async fn tell_customers(app: &App, ids: Vec<i64>, text: impl Fn(&Settings, &Customer) -> String) {
    let settings = app.settings();
    let found: Result<Vec<Customer>> = app
        .db
        .call(move |db| {
            ids.into_iter()
                .filter_map(|id| customers::find(db, "u.id = :key", id, now()).transpose())
                .collect()
        })
        .await;
    for c in found.unwrap_or_default() {
        if let Some(chat) = c.telegram_id {
            app.bot.to(&settings, chat, text(&settings, &c));
        }
    }
}

/// Reminds everyone whose subscription ends soon, once per end date.
pub async fn remind(app: &Arc<App>) -> Result<()> {
    let settings = app.settings();
    if settings.telegram_token.is_empty() || settings.remind_days == 0 {
        return Ok(());
    }
    let until = now() + i64::from(settings.remind_days) * DAY;
    let ids: Vec<i64> = app
        .db
        .call(move |db| {
            let mut q = db.prepare(
                "UPDATE users SET reminded_for = expires_at
                 WHERE telegram_id IS NOT NULL AND enabled = 1 AND expires_at > ?1 AND expires_at <= ?2
                    AND reminded_for IS NOT expires_at
                 RETURNING id",
            )?;
            Ok(q.query_map([now(), until], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
        })
        .await?;
    tell_customers(app, ids, |s, c| {
        format!(
            "📅 {}\n\n{}",
            s.t(
                "Your subscription ends soon. Renew in time to stay connected.",
                "您的套餐即将到期，请及时续费以免中断。"
            ),
            account(s, c)
        )
    })
    .await;
    Ok(())
}

pub async fn daily_report(app: &Arc<App>) -> Result<()> {
    let settings = app.settings();
    if settings.telegram_token.is_empty() || settings.telegram_admins.is_empty() {
        return Ok(());
    }
    if settings.telegram_daily_report {
        let s = settings.clone();
        let text = app.db.call(move |db| report(db, &s, now())).await?;
        app.bot.to_admins(&settings, format!("{text}\n{}", status(app).await?));
    }
    if settings.telegram_backup {
        let data = backup::create(app).await?;
        for admin in &settings.telegram_admins {
            let name = backup::file_name(&settings, now());
            app.bot.file(*admin, settings.t("Daily backup", "每日备份").into(), name, data.clone());
        }
    }
    Ok(())
}

fn report(db: &Connection, settings: &Settings, now: i64) -> Result<String> {
    let yesterday = settings.day(now) - 1;
    let (from, to) = (settings.day_start(yesterday), settings.day_start(yesterday + 1));
    let traffic: i64 = db.query_row(
        "SELECT COALESCE(SUM(up + down), 0) FROM usage_hourly WHERE hour >= ?1 AND hour < ?2",
        [yesterday * 24, (yesterday + 1) * 24],
        |r| r.get(0),
    )?;
    let income: i64 = db.query_row(
        "SELECT COALESCE(SUM(amount_cents), 0) FROM payments WHERE created_at >= ?1 AND created_at < ?2",
        [from, to],
        |r| r.get(0),
    )?;
    let new: i64 = db.query_row(
        "SELECT COUNT(*) FROM users WHERE created_at >= ?1 AND created_at < ?2",
        [from, to],
        |r| r.get(0),
    )?;
    let soon: Vec<String> = db
        .prepare("SELECT name FROM users WHERE enabled = 1 AND expires_at > ?1 AND expires_at <= ?2 ORDER BY expires_at LIMIT 30")?
        .query_map([now, now + 3 * DAY], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let soon = if soon.is_empty() { "–".into() } else { soon.join(", ") };
    let income = format!("{}.{:02} {}", income / 100, (income % 100).abs(), settings.currency);
    let traffic = size(traffic);
    Ok(if settings.chinese() {
        format!("📋 昨日报告\n流量：{traffic}\n收入：{income}\n新客户：{new}\n3 天内到期：{soon}")
    } else {
        format!(
            "📋 Yesterday\nTraffic: {traffic}\nIncome: {income}\nNew customers: {new}\nEnding within 3 days: {soon}"
        )
    })
}
