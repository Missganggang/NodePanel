//! A stand-in for Telegram: people write to the bot, and what it sends them is kept.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    routing::post,
};
use nodepanel::panel::settings::Settings;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

const TOKEN: &str = "123456789:test";

#[derive(Default)]
struct Chats {
    updates: Vec<Value>,
    written: i64,
    sent: Vec<(i64, String)>,
    files: Vec<Bytes>,
    trouble: VecDeque<Value>,
}

pub struct Telegram {
    url: String,
    chats: Arc<Mutex<Chats>>,
}

impl Telegram {
    pub async fn start() -> Self {
        let chats = Arc::<Mutex<Chats>>::default();
        let app = Router::new().route("/{bot}/{method}", post(answer)).with_state(chats.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, chats }
    }

    pub fn connect(&self, settings: &mut Settings, admin: i64) {
        settings.telegram_api = self.url.clone();
        settings.telegram_token = TOKEN.into();
        settings.telegram_admins = vec![admin];
    }

    /// Somebody writes to the bot; groups have negative numbers.
    pub fn write(&self, chat: i64, text: &str) {
        let mut chats = self.chats.lock().unwrap();
        chats.written += 1;
        let kind = if chat < 0 { "group" } else { "private" };
        let message = json!({ "chat": { "id": chat, "type": kind }, "text": text });
        let update = json!({ "update_id": chats.written, "message": message });
        chats.updates.push(update);
    }

    /// Telegram gives this answer instead of delivering the next message.
    pub fn refuse_next(&self, answer: Value) {
        self.chats.lock().unwrap().trouble.push_back(answer);
    }

    pub fn sent_to(&self, chat: i64) -> Vec<String> {
        let chats = self.chats.lock().unwrap();
        chats.sent.iter().filter(|(to, _)| *to == chat).map(|(_, text)| text.clone()).collect()
    }

    pub async fn wait_for(&self, chat: i64, part: &str) -> String {
        for _ in 0..200 {
            if let Some(text) = self.sent_to(chat).into_iter().find(|t| t.contains(part)) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no message with {part:?} to {chat}, only {:#?}", self.sent_to(chat));
    }

    pub async fn wait_for_files(&self, count: usize) -> Vec<Bytes> {
        for _ in 0..200 {
            let files = self.chats.lock().unwrap().files.clone();
            if files.len() >= count {
                return files;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{count} files did not arrive");
    }
}

async fn answer(
    State(chats): State<Arc<Mutex<Chats>>>,
    Path((bot, method)): Path<(String, String)>,
    body: Bytes,
) -> Json<Value> {
    if bot != format!("bot{TOKEN}") {
        return Json(json!({ "ok": false, "error_code": 401, "description": "Unauthorized" }));
    }
    let input: Value = serde_json::from_slice(&body).unwrap_or_default();
    if method == "getUpdates" {
        // Everything before the offset is done; without news the answer takes a while.
        for _ in 0..20 {
            {
                let mut chats = chats.lock().unwrap();
                chats.updates.retain(|u| u["update_id"].as_i64() >= input["offset"].as_i64());
                if !chats.updates.is_empty() {
                    return Json(json!({ "ok": true, "result": chats.updates }));
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        return Json(json!({ "ok": true, "result": [] }));
    }
    let mut chats = chats.lock().unwrap();
    if method.starts_with("send")
        && let Some(trouble) = chats.trouble.pop_front()
    {
        return Json(trouble);
    }
    match method.as_str() {
        "sendMessage" => {
            let text = input["text"].as_str().unwrap().to_string();
            chats.sent.push((input["chat_id"].as_i64().unwrap(), text));
        }
        "sendDocument" => chats.files.push(body),
        _ => assert_eq!(method, "getMe"),
    }
    Json(json!({ "ok": true, "result": { "username": "test_bot" } }))
}
