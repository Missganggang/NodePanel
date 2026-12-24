//! The whole product at work: a real panel, a real agent and real Xray on both ends, driven
//! through the same addresses the web interface and customers' apps use.

mod common;
mod socks;

use common::{telegram::Telegram, *};
use nodepanel::{
    agent,
    panel::{self, db::Db, settings::Settings},
    shared::UserSpec,
};
use reqwest::Method;
use serde_json::{Value, json};
use socks::Socks;
use std::{path::Path, time::Duration};
use tokio::task::JoinHandle;

struct Panel {
    dir: TempDir,
    url: String,
    task: JoinHandle<()>,
    http: reqwest::Client,
    cookie: String,
    password: String,
}

fn browser() -> reqwest::Client {
    // Like a browser after its owner accepted the panel's own certificate.
    reqwest::Client::builder()
        .tls_danger_accept_invalid_certs(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

impl Panel {
    async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    async fn start_with(change: impl FnOnce(&mut Settings)) -> Self {
        nodepanel::tls::install_crypto_provider();
        let dir = TempDir::new("panel");
        let mut settings = Settings {
            public_host: lan_ip().to_string(),
            port: free_port(),
            utc_offset_minutes: 0,
            ..Default::default()
        };
        change(&mut settings);
        let password =
            panel::set_up(&Db::open(&panel::db_path(&dir.0)).unwrap(), &settings, "admin").unwrap();
        let path = dir.0.clone();
        let task = tokio::spawn(async move {
            if let Err(e) = panel::run(path).await {
                panic!("the panel ended: {e:#}");
            }
        });
        let mut panel = Self {
            dir,
            url: settings.admin_url(),
            task,
            http: browser(),
            cookie: String::new(),
            password,
        };
        panel.wait_until_up().await;
        let password = panel.password.clone();
        let (status, _) = panel.sign_in(&password, None).await;
        assert_eq!(status, 200);
        panel
    }

    async fn wait_until_up(&self) {
        for _ in 0..100 {
            if self.http.get(format!("{}api/public", self.url)).send().await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the panel did not start");
    }

    async fn sign_in(&mut self, password: &str, code: Option<&str>) -> (u16, Value) {
        let body = json!({ "username": "admin", "password": password, "code": code });
        let reply =
            self.http.post(format!("{}api/login", self.url)).json(&body).send().await.unwrap();
        if let Some(cookie) = reply.headers().get("set-cookie") {
            let cookie = cookie.to_str().unwrap();
            assert!(
                cookie.contains("HttpOnly")
                    && cookie.contains("Secure")
                    && cookie.contains("SameSite=Strict")
            );
            self.cookie = cookie.split(';').next().unwrap().to_string();
        }
        (reply.status().as_u16(), reply.json().await.unwrap_or_default())
    }

    async fn call(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}api/{path}", self.url))
            .header("cookie", &self.cookie)
            .header("x-nodepanel", "1");
        if !body.is_null() {
            request = request.json(&body);
        }
        let reply = request.send().await.unwrap();
        let status = reply.status().as_u16();
        (status, reply.json().await.unwrap_or_default())
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call(Method::GET, path, Value::Null).await;
        assert_eq!(status, 200, "GET {path}: {body}");
        body
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let (status, reply) = self.call(Method::POST, path, body).await;
        assert!((200..300).contains(&status), "POST {path}: {status} {reply}");
        reply
    }

    async fn put(&self, path: &str, body: Value) -> Value {
        let (status, reply) = self.call(Method::PUT, path, body).await;
        assert!((200..300).contains(&status), "PUT {path}: {status} {reply}");
        reply
    }

    /// Adds a server, installs its agent the way the install script does and waits for it.
    async fn add_node(
        &self,
        xray: &Path,
        name: &str,
        port: u16,
        decoy: std::net::SocketAddr,
    ) -> Node {
        let new = json!({
            // The tests' "internet" is this machine, which is a private address.
            "node": { "name": name, "address": lan_ip().to_string(), "block_private": false },
            "inbounds": [
                { "port": port, "dest": decoy.to_string(), "server_names": ["decoy.example"] },
                { "protocol": "hysteria2", "port": port, "dest": "decoy.example" },
            ],
        });
        let id = self.post("nodes", new).await["id"].as_i64().unwrap();
        self.install(xray, name, id).await
    }

    /// Runs a server's install command on a new machine, as far as the panel can tell.
    async fn install(&self, xray: &Path, name: &str, id: i64) -> Node {
        let (url, token, pin) = self.command(id).await;
        self.join(xray, name, id, &url, (&token, pin)).await
    }

    /// What a server's install command contains: address, token and key.
    async fn command(&self, id: i64) -> (String, String, String) {
        let command = self.post(&format!("nodes/{id}/join"), json!({})).await;
        let command = command["command"].as_str().unwrap().to_string();
        assert!(command.starts_with("curl -fsSLk --pinnedpubkey 'sha256//"), "{command}");
        let part = |from: &str, to: &str| {
            let rest = &command[command.find(from).unwrap() + from.len()..];
            rest[..rest.find(to).unwrap()].to_string()
        };
        let pin = part("sha256//", "'");
        let (url, token) =
            (format!("https:{}", part("'https:", "/install/")), part("/install/", "'"));
        (url, token, pin)
    }

    async fn join(
        &self,
        xray: &Path,
        name: &str,
        id: i64,
        url: &str,
        (token, pin): (&str, String),
    ) -> Node {
        let dir = TempDir::new("agent");
        install_xray(xray, &dir.0);
        agent::join(&dir.0, url, token, Some(pin)).await.unwrap();
        let path = dir.0.clone();
        let task = tokio::spawn(async move { drop(agent::run(path).await.unwrap()) });
        let node = Node { id, dir, task };
        self.wait_for(&format!("{name} to come online"), async || {
            let nodes = self.get("nodes").await;
            let node = nodes.as_array().unwrap().iter().find(|n| n["id"] == id).unwrap();
            node["state"] == "online" && node["status"]["xray"]["state"] == "running"
        })
        .await;
        node
    }

    async fn wait_for(&self, what: &str, mut ready: impl AsyncFnMut() -> bool) {
        for _ in 0..150 {
            if ready().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("waited too long for {what}\nnodes: {:#}", self.get("nodes").await);
    }

    async fn customer(&self, id: i64) -> Value {
        self.get(&format!("customers/{id}")).await
    }

    /// What a customer's app finds at the subscription address.
    async fn links(&self, customer: &Value) -> Vec<String> {
        let url = customer["sub_url"].as_str().unwrap();
        let reply = self.http.get(format!("{url}?format=links")).send().await.unwrap();
        reply.text().await.unwrap().lines().map(String::from).collect()
    }

    async fn device(&self, xray: &Path, customer: &Value) -> Device {
        let links = self.links(customer).await;
        connect(xray, links.first().expect("a server in the subscription")).await
    }
}

/// Connects a device with nothing but a link.
async fn connect(xray: &Path, link: &str) -> Device {
    let field = |name: &str| {
        let start = link.find(&format!("{name}="))? + name.len() + 1;
        link[start..].split(['&', '#']).next()
    };
    let (kind, rest) = link.split_once("://").unwrap();
    let (uuid, rest) = rest.split_once('@').unwrap();
    let place = rest.split(['?', '/']).next().unwrap();
    let port = place.rsplit(':').next().unwrap().parse().unwrap();
    let user = UserSpec { key: String::new(), uuid: uuid.into() };
    match kind {
        "vless" => {
            let (key, short_id) = (field("pbk").unwrap(), field("sid").unwrap());
            Device::connect_with(xray, port, key, short_id, &user).await
        }
        "hysteria2" => {
            assert_eq!((field("sni"), field("insecure")), (Some("decoy.example"), Some("1")));
            let obfs = field("obfs-password").unwrap_or_default();
            Device::connect_hysteria(xray, port, field("pinSHA256").unwrap(), obfs, &user).await
        }
        _ => panic!("{link}"),
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Node {
    id: i64,
    dir: TempDir,
    task: JoinHandle<()>,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_customer_from_sign_up_to_renewal() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, telegram) = (decoy_site().await, origin().await, Telegram::start().await);
    let panel = Panel::start_with(|s| telegram.connect(s, 100)).await;
    let port = free_port();
    let node = panel.add_node(&xray, "Tokyo", port, decoy).await;

    let plan = panel
        .post("plans", json!({ "name": "Monthly", "price_cents": 990, "quota_bytes": 300_000, "duration_days": 30, "all_inbounds": true }))
        .await["id"]
        .as_i64()
        .unwrap();
    let new = json!({
        "customer": { "name": "Anna 安娜", "plan_id": plan, "start_days": 1 },
        "use_plan": true, "amount_cents": 990,
    });
    let id = panel.post("customers", new).await["ids"][0].as_i64().unwrap();
    let anna = panel.customer(id).await;
    assert_eq!((&anna["status"], &anna["start_days"]), (&json!("waiting"), &json!(30)));
    assert_eq!(anna["payments"][0]["amount_cents"], 990);

    // Signed up a moment ago, and the server already lets Anna in.
    let phone = panel.device(&xray, &anna).await;
    panel.wait_for("Anna's first connection", async || phone.works(origin).await).await;
    phone.download(origin, 100_000).await.unwrap();
    let mut call = phone.open(origin).await.unwrap();
    assert!(alive(&mut call).await);
    panel
        .wait_for("the first traffic", async || {
            let anna = panel.customer(id).await;
            anna["used_bytes"].as_i64().unwrap() > 100_000
                && !anna["active_devices"].as_array().unwrap().is_empty()
        })
        .await;
    let anna = panel.customer(id).await;
    assert_eq!(anna["status"], "active", "the first connection started the 30 days");
    assert_eq!(anna["active_devices"][0]["ip"], lan_ip().to_string());
    assert!(anna["expires_at"].as_i64().unwrap() > nodepanel::util::now() + 29 * 86400);
    let list = panel.get("customers?status=online").await;
    assert_eq!((&list["total"], &list["items"][0]["devices"]), (&json!(1), &json!(1)));

    // Over the quota: cut off within one report, including what is already open.
    phone.download(origin, 250_000).await.unwrap();
    panel.wait_for("the cut-off", async || panel.customer(id).await["status"] == "depleted").await;
    telegram.wait_for(100, "📉 Traffic used up: Anna 安娜").await;
    panel.wait_for("the open connection to end", async || !alive(&mut call).await).await;
    assert!(!phone.works(origin).await);
    let sub = anna["sub_url"].as_str().unwrap().to_string();
    let list = panel.http.get(format!("{sub}?format=links")).send().await.unwrap();
    assert!(list.headers()["subscription-userinfo"].to_str().unwrap().contains("total=300000"));
    let list = list.text().await.unwrap();
    assert!(
        list.lines().next().unwrap().contains("#Traffic%20used%20up"),
        "the reason comes first: {list}"
    );

    let renewal = json!({ "plan_id": plan, "amount_cents": 990, "reset_usage": true });
    let renewed = panel.post(&format!("customers/{id}/renew"), renewal).await;
    assert_eq!((&renewed["status"], &renewed["used_bytes"]), (&json!("active"), &json!(0)));
    panel.wait_for("Anna to be back", async || phone.works(origin).await).await;
    assert_eq!(panel.get("overview").await["income_30_days"], 1980);

    // Connections are written down on request, and the log can be searched by a customer's name.
    let logging = json!({
        "name": "Tokyo", "address": lan_ip().to_string(), "block_private": false, "log_connections": true,
    });
    panel.put(&format!("nodes/{}", node.id), logging).await;
    let anna_in_log = format!("customer: Anna 安娜 (u{id})");
    panel
        .wait_for("Anna in the log", async || {
            phone.works(origin).await;
            let lines = panel.get(&format!("nodes/{}/logs?find=安娜", node.id)).await;
            lines.as_array().unwrap().iter().any(|l| l.as_str().unwrap().ends_with(&anna_in_log))
        })
        .await;
    let nobody = panel.get(&format!("nodes/{}/logs?find=Berta", node.id)).await;
    assert_eq!(nobody, json!([]));

    // The server is removed from the panel: it stops serving at once and forgets the panel.
    let (status, reply) =
        panel.call(Method::DELETE, &format!("nodes/{}", node.id), Value::Null).await;
    assert_eq!((status, &reply["stopped"]), (200, &json!(true)));
    assert!(!node.dir.0.join("agent.json").exists());
    panel.wait_for("the server to stop", async || !phone.works(origin).await).await;
}

/// The main thing: SOCKS5 servers go in, addresses for customers come out.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_socks_servers_becomes_customers_with_an_address_of_their_own() {
    let Some(xray) = xray() else { return };
    let (decoy, panel) = (decoy_site().await, Panel::start().await);
    // Seen from the site, everyone leaves from an address of their own.
    let site = origin_at([127, 0, 0, 1].into()).await;
    let one = Socks::start("user-1", "p:w@1", [127, 0, 0, 11], true).await;
    let two = Socks::start("user-2", "secret", [127, 0, 0, 12], true).await;
    let node = panel.add_node(&xray, "Tokyo", free_port(), decoy).await;

    let text = format!(
        "127.0.0.1:{}:user-1:p:w@1\nnonsense\nsocks5://user-2:secret@127.0.0.1:{}#Home",
        one.port, two.port
    );
    let lines = panel.post("exits/parse", json!({ "text": text })).await;
    assert_eq!(lines[1], json!({ "line": 2, "problem": "format" }));
    let servers =
        [&lines[0], &lines[2]].map(|l| json!({ "server": l["server"], "name": l["name"] }));
    let exits = panel.post("exits", json!({ "servers": servers, "note": "rented" })).await;
    let exits: Vec<i64> = serde_json::from_value(exits["ids"].clone()).unwrap();
    let new = json!({
        "customer": { "quota_bytes": 10_000_000 },
        "each": [{ "name": "Anna", "exit_id": exits[0] }, { "name": "Ben", "exit_id": exits[1] }],
    });
    let ids: Vec<i64> =
        serde_json::from_value(panel.post("customers", new).await["ids"].clone()).unwrap();

    // Each gets a VLESS address, a Hysteria2 address and a subscription link.
    let all = panel.post("customers/addresses", json!({ "ids": ids })).await;
    let mut devices = vec![];
    for (of, seen_as) in [(&all[0], "127.0.0.11"), (&all[1], "127.0.0.12")] {
        let links: Vec<&str> =
            of["links"].as_array().unwrap().iter().map(|l| l["url"].as_str().unwrap()).collect();
        assert_eq!(panel.links(of).await, links);
        assert_eq!(links.len(), 2);
        assert!(links[0].starts_with("vless://") && links[1].starts_with("hysteria2://"));
        for link in links {
            let device = connect(&xray, link).await;
            panel.wait_for("the exit", async || device.seen_as(site).await == seen_as).await;
            devices.push(device);
        }
    }
    let names = ["Exit 1 · Tokyo", "Exit 1 · Tokyo HY2", "Home · Tokyo", "Home · Tokyo HY2"];
    let found =
        [&all[0]["links"][0], &all[0]["links"][1], &all[1]["links"][0], &all[1]["links"][1]];
    assert_eq!(found.map(|l| l["name"].as_str().unwrap()), names);
    let whole = all.to_string();
    assert!(!whole.contains("127.0.0.1") && !whole.contains("user-1"), "{whole}");

    // Another server behind Anna's exit: the same links, now with its address.
    let three = Socks::start("user-3", "x", [127, 0, 0, 13], true).await;
    let server =
        json!({ "host": "127.0.0.1", "port": three.port, "username": "user-3", "password": "x" });
    let swap = json!({ "ids": [exits[0]], "servers": [{ "server": server }] });
    panel.post("exits/replace", swap).await;
    for device in &devices[..2] {
        panel.wait_for("the new exit", async || device.seen_as(site).await == "127.0.0.13").await;
    }
    let again = panel.post("customers/addresses", json!({ "ids": [ids[0]] })).await;
    assert_eq!(again[0]["links"], all[0]["links"]);

    // Anna gets Ben's as a second one. It is a link of its own and leaves the first alone.
    let mut anna = panel.customer(ids[0]).await;
    assert_eq!(anna["lines"], json!([{ "slot": 1, "exit_id": exits[0] }]));
    let input = json!({
        "name": "Anna", "quota_bytes": 10_000_000,
        "lines": [{ "slot": 1, "exit_id": exits[0] }, { "slot": null, "exit_id": exits[1] }],
    });
    panel.put(&format!("customers/{}", ids[0]), input).await;
    anna = panel.customer(ids[0]).await;
    let links = panel.links(&anna).await;
    assert_eq!((links.len(), &links[..2]), (4, &panel.links(&all[0]).await[..2]));
    let second = connect(&xray, &links[3]).await;
    panel.wait_for("the second exit", async || second.seen_as(site).await == "127.0.0.12").await;
    assert_eq!(devices[0].seen_as(site).await, "127.0.0.13");

    // Switched off, Ben's exit takes everything along that leads there. Nothing goes past it.
    let off = json!({
        "name": "Home", "enabled": false,
        "server": { "host": "127.0.0.1", "port": two.port, "username": "user-2", "password": "secret" },
    });
    panel.put(&format!("exits/{}", exits[1]), off).await;
    panel
        .wait_for("the end of the exit", async || {
            second.seen_as(site).await.is_empty() && devices[2].seen_as(site).await.is_empty()
        })
        .await;
    assert_eq!(panel.links(&all[1]).await.len(), 1, "a line that tells Ben why");
    assert_eq!(panel.links(&anna).await.len(), 2);

    // What went through is known for each exit, and one in use cannot be deleted.
    panel
        .wait_for("the traffic", async || {
            let list = panel.get("exits").await;
            let used = |e: &Value| e["down"].as_i64().unwrap() > 0;
            list.as_array().unwrap().iter().all(used)
        })
        .await;
    let list = panel.get("exits").await;
    assert_eq!((&list[0]["title"], &list[0]["state"]), (&json!("Home"), &json!("off")));
    assert_eq!(list[1]["customers"], json!([{ "id": ids[0], "name": "Anna" }]));
    let deleted = panel.post("exits/delete", json!({ "ids": exits })).await;
    assert_eq!(deleted, json!({ "deleted": 0, "in_use": 2 }));

    // Someone who was here before gets an exit, too, and does not have to change anything.
    let clara = panel.post("customers", json!({ "customer": { "name": "Clara" } })).await["ids"][0]
        .as_i64()
        .unwrap();
    let before = panel.links(&panel.customer(clara).await).await;
    let device = connect(&xray, &before[0]).await;
    panel.wait_for("Clara", async || device.seen_as(site).await == "127.0.0.1").await;
    let pairs = json!({ "pairs": [{ "exit_id": exits[0], "customer_id": clara }] });
    panel.post("exits/assign", pairs).await;
    panel.wait_for("her exit", async || device.seen_as(site).await == "127.0.0.13").await;
    let known = |links: Vec<String>| -> Vec<String> {
        links.iter().map(|l| l.split('#').next().unwrap().to_string()).collect()
    };
    let after = panel.links(&panel.customer(clara).await).await;
    assert_eq!(known(after), known(before), "only the names in the app differ");
    let figures = panel.get("exits/figures").await;
    assert_eq!((&figures["total"], &figures["free"]), (&json!(2), &json!(0)));
    let check = panel.post("inbounds/2/check", Value::Null).await;
    assert_eq!((&check["ok"], &check["astray"]), (&json!(true), &json!(false)), "{check}");
    // A domain that does not exist yet says nothing about the port.
    let named = json!({ "name": "Tokyo", "address": "tokyo.invalid" });
    panel.put(&format!("nodes/{}", node.id), named).await;
    let check = panel.post("inbounds/2/check", Value::Null).await;
    assert_eq!((&check["ok"], &check["astray"]), (&json!(true), &json!(true)), "{check}");
    drop(node);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_command_works_again_and_a_renewed_one_replaces_it() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, panel) = (decoy_site().await, origin().await, Panel::start().await);
    let first = panel.add_node(&xray, "Tokyo", free_port(), decoy).await;
    let id = panel.post("customers", json!({ "customer": { "name": "Ben" } })).await["ids"][0]
        .as_i64()
        .unwrap();
    let laptop = panel.device(&xray, &panel.customer(id).await).await;
    panel.wait_for("Ben's connection", async || laptop.works(origin).await).await;

    // The machine is set up from scratch with the command from back then. The links stay.
    first.task.abort();
    let command = panel.post(&format!("nodes/{}/join", first.id), json!({})).await;
    let second = panel.install(&xray, "Tokyo", first.id).await;
    panel.wait_for("Ben's connection", async || laptop.works(origin).await).await;
    assert_eq!(panel.post(&format!("nodes/{}/join", first.id), json!({})).await, command);
    let renewed = panel.post(&format!("nodes/{}/join", first.id), json!({ "renew": true })).await;
    assert_ne!(renewed, command);

    // The panel heard from the first installation a moment ago, so this may as well be a second
    // machine behind the same address. The first one goes on until somebody stops it.
    let previous = panel.get("nodes").await[0]["previous"].clone();
    assert!(previous["until"].as_i64().unwrap() > nodepanel::util::now() + 86400, "{previous}");
    // Both are the panel's own machine and go by its address, although they came in from outside.
    assert_eq!(previous["ip"], lan_ip().to_string());
    let db = Db::open(&panel::db_path(&panel.dir.0)).unwrap();
    let address = |db: &mut rusqlite::Connection| {
        Ok(db.query_row("SELECT detected_ip FROM nodes", [], |r| r.get::<_, String>(0))?)
    };
    assert_eq!(db.call_sync(address).unwrap(), "");
    second.task.abort();
    let returned = tokio::spawn(agent::run(first.dir.0.clone()));
    panel.wait_for("the first machine", async || laptop.works(origin).await).await;
    panel.post(&format!("nodes/{}/retire", first.id), Value::Null).await;
    let returned = tokio::time::timeout(Duration::from_secs(20), returned);
    returned.await.expect("the agent goes on").unwrap().expect("the agent failed");
    assert!(!first.dir.0.join("agent.json").exists());
    assert_eq!(panel.get("nodes").await[0]["previous"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_panels_own_server_goes_the_short_way_and_knows_the_other_one() {
    let Some(xray) = xray() else { return };
    let panel = Panel::start().await;
    let new = json!({ "node": { "name": "Server A" }, "inbounds": [] });
    let id = panel.post("nodes", new).await["id"].as_i64().unwrap();
    // The script notices where it runs, although it was asked for at the public address.
    let (outside, token, pin) = panel.command(id).await;
    let script = panel.http.get(format!("{outside}/install/{token}")).send().await.unwrap();
    let script = script.text().await.unwrap();
    let inside = outside.replace(&lan_ip().to_string(), "127.0.0.1");
    assert!(script.contains(&format!("'{inside}'")) && !script.contains(&outside), "{script}");

    // One day the panel may move to another machine. Then this agent has to find it there.
    let node = panel.join(&xray, "Server A", id, &inside, (&token, pin)).await;
    let known = async || {
        let config = std::fs::read(node.dir.0.join("agent.json")).unwrap();
        serde_json::from_slice::<Value>(&config).unwrap()["panel_urls"].clone()
    };
    let both = json!([inside, outside]);
    panel.wait_for("the other address", async || known().await == both).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_follow_the_panel_to_a_new_port_and_after_a_restore() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, mut panel) = (decoy_site().await, origin().await, Panel::start().await);
    let node = panel.add_node(&xray, "Tokyo", free_port(), decoy).await;
    let backup = panel
        .http
        .get(format!("{}api/backup", panel.url))
        .header("cookie", &panel.cookie)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(backup.starts_with(b"SQLite format 3"));

    // Everything at once: another port, another path, and a certificate with a key nobody knows.
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = rcgen::CertificateParams::new(vec![lan_ip().to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let (cert_file, key_file) = (panel.dir.0.join("cert.pem"), panel.dir.0.join("key.pem"));
    std::fs::write(&cert_file, certificate.pem()).unwrap();
    std::fs::write(&key_file, key.serialize_pem()).unwrap();
    let moved = json!({
        "port": free_port(), "admin_path": "new-secret-place", "brand": "My VPN",
        "tls": "files", "cert_file": cert_file, "key_file": key_file,
    });
    let reply = panel.put("settings", moved).await;
    assert_eq!(reply["restart"], true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    panel.url = reply["admin_url"].as_str().unwrap().to_string();
    panel.wait_until_up().await;
    let password = panel.password.clone();
    assert_eq!(panel.sign_in(&password, None).await.0, 200);
    let since = nodepanel::util::now();
    let reports =
        async |panel: &Panel| panel.get("nodes").await[0]["seen_at"].as_i64().unwrap() > since;
    panel.wait_for("the agent at the new address", async || reports(&panel).await).await;

    assert_eq!(panel.get("settings").await["certificate"]["issuer"], "rcgen self signed cert");

    // Changes still arrive.
    let id = panel.post("customers", json!({ "customer": { "name": "Ben" } })).await["ids"][0]
        .as_i64()
        .unwrap();
    let laptop = panel.device(&xray, &panel.customer(id).await).await;
    panel.wait_for("Ben's connection", async || laptop.works(origin).await).await;

    // Back to the backup: old address, no Ben, and the agent finds its way back as well.
    let reply = panel
        .http
        .post(format!("{}api/restore", panel.url))
        .header("cookie", &panel.cookie)
        .header("x-nodepanel", "1")
        .body(backup)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    let reply: Value = reply.json().await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    panel.url = reply["admin_url"].as_str().unwrap().to_string();
    panel.wait_until_up().await;
    assert_eq!(panel.sign_in(&password, None).await.0, 200);
    assert_eq!(panel.get("customers").await["total"], 0);
    panel.wait_for("Ben to be gone", async || !laptop.works(origin).await).await;
    drop(node);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_deleted_while_it_was_away_stops_when_it_returns() {
    let Some(xray) = xray() else { return };
    let (decoy, origin, panel) = (decoy_site().await, origin().await, Panel::start().await);
    let node = panel.add_node(&xray, "Tokyo", free_port(), decoy).await;
    let id = panel.post("customers", json!({ "customer": { "name": "Ben" } })).await["ids"][0]
        .as_i64()
        .unwrap();
    let laptop = panel.device(&xray, &panel.customer(id).await).await;
    panel.wait_for("Ben's connection", async || laptop.works(origin).await).await;

    node.task.abort();
    let (status, reply) =
        panel.call(Method::DELETE, &format!("nodes/{}", node.id), Value::Null).await;
    assert_eq!((status, &reply["stopped"]), (200, &json!(false)));
    let returned =
        tokio::time::timeout(Duration::from_secs(20), agent::run(node.dir.0.clone())).await;
    returned.expect("the agent goes on").expect("the agent failed");
    assert!(!node.dir.0.join("agent.json").exists() && !node.dir.0.join("state.json").exists());
    assert!(!laptop.works(origin).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn telegram_keeps_admins_and_customers_informed() {
    const ADMIN: i64 = 100;
    const ANNA: i64 = 200;
    const BEN: i64 = 300;
    const GROUP: i64 = -400;
    let telegram = Telegram::start().await;
    // It is noon at this panel, so the backup of the night and the morning's report are due.
    let hour = (nodepanel::util::now() / 3600 % 24) as i32;
    let mut panel = Panel::start_with(|s| {
        telegram.connect(s, ADMIN);
        s.telegram_backup = true;
        s.utc_offset_minutes = (12 - hour) * 60;
    })
    .await;
    telegram.wait_for(ADMIN, "📋 Yesterday").await;
    let is_backup = |file: &[u8]| file.windows(16).any(|part| part == b"SQLite format 3\0");
    assert!(is_backup(&telegram.wait_for_files(1).await[0]));
    assert_eq!(std::fs::read_dir(panel.dir.0.join("backups")).unwrap().count(), 1);
    assert_eq!(panel.get("settings").await["telegram_bot"], "test_bot");

    // Customers get to know their number, or connect the chat with the link on their page.
    let ends = nodepanel::util::now() + 2 * 86400;
    let anna = json!({ "customer": { "name": "Anna", "expires_at": ends } });
    let anna = panel.post("customers", anna).await["ids"][0].as_i64().unwrap();
    let sub_url = panel.customer(anna).await["sub_url"].as_str().unwrap().to_string();
    telegram.write(ANNA, "hello");
    telegram.wait_for(ANNA, "200").await;
    telegram.write(ANNA, &format!("/start {}", sub_url.rsplit('/').next().unwrap()));
    let account = telegram.wait_for(ANNA, "👤 Anna – active").await;
    assert!(account.contains(&sub_url), "{account}");
    assert_eq!(panel.customer(anna).await["telegram_id"], ANNA);

    // What the admin may ask for is not for others, and nothing is said in groups.
    telegram.write(GROUP, "/status");
    telegram.write(ANNA, "/backup");
    telegram.write(ADMIN, "/status");
    telegram.wait_for(ADMIN, "👥 0 online, 1 active, 1 in total").await;
    telegram.write(ADMIN, "/find ann");
    telegram.wait_for(ADMIN, "👤 Anna").await;
    telegram.write(ADMIN, "/backup");
    assert!(
        telegram
            .wait_for_files(2)
            .await
            .iter()
            .all(|f| is_backup(f) && f.windows(3).any(|p| p == b"100"))
    );

    // Messages arrive even if Telegram has trouble at first.
    telegram.refuse_next(json!({ "ok": false, "error_code": 502, "description": "Bad Gateway" }));
    telegram.refuse_next(json!({
        "ok": false, "error_code": 429, "description": "Too Many Requests: retry after 1", "parameters": { "retry_after": 1 },
    }));
    let ends = nodepanel::util::now() + 2;
    panel
        .post(
            "customers",
            json!({ "customer": { "name": "Ben", "expires_at": ends, "telegram_id": BEN } }),
        )
        .await;
    telegram.wait_for(BEN, "Your subscription has ended").await;
    telegram.wait_for(ADMIN, "⏰ Expired: Ben").await;

    // The bot comes back after a restart, and Anna is reminded once.
    let reply = panel.put("settings", json!({ "admin_path": "another-place" })).await;
    telegram.wait_for(ANNA, "Your subscription ends soon").await;
    panel.url = reply["admin_url"].as_str().unwrap().to_string();
    let password = panel.password.clone();
    assert_eq!(panel.sign_in(&password, None).await.0, 200);
    telegram.write(ADMIN, "/find ben");
    telegram.wait_for(ADMIN, "👤 Ben – expired").await;
    let count =
        |chat, part: &str| telegram.sent_to(chat).iter().filter(|t| t.contains(part)).count();
    assert_eq!(
        (count(ANNA, "ends soon"), count(BEN, "has ended"), count(ADMIN, "Yesterday")),
        (1, 1, 1)
    );
    assert_eq!((telegram.sent_to(GROUP).len(), telegram.wait_for_files(2).await.len()), (0, 2));

    panel.put("settings", json!({ "telegram_token": "wrong" })).await;
    panel
        .wait_for("the reason why the bot does not work", async || {
            panel.get("settings").await["telegram_error"] == "Telegram: Unauthorized"
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_admin_gets_in() {
    let mut panel = Panel::start().await;
    let (cookie, password) = (panel.cookie.clone(), panel.password.clone());
    let plain = |path: &str| panel.http.get(format!("{}{path}", panel.url));

    // Outside the secret path there is nothing to see.
    let root = panel.url.split('/').take(3).collect::<Vec<_>>().join("/");
    for path in ["/", "/admin/", "/api/me", "/robots.txt"] {
        let reply = panel.http.get(format!("{root}{path}")).send().await.unwrap();
        assert_eq!(
            (reply.status().as_u16(), reply.text().await.unwrap().as_str()),
            (404, ""),
            "{path}"
        );
    }
    // Typed without https: sent to the right place, but strangers learn nothing.
    let typed = panel.http.get(panel.url.replace("https:", "http:")).send().await.unwrap();
    assert_eq!(
        (typed.status().as_u16(), typed.headers()["location"].to_str().unwrap()),
        (307, panel.url.as_str())
    );
    let guess =
        panel.http.get(format!("{}/admin", root.replace("https:", "http:"))).send().await.unwrap();
    assert_eq!(guess.status(), 404);
    assert_eq!(plain("api/customers").send().await.unwrap().status(), 401);
    assert_eq!(
        plain("api/customers").header("cookie", "np_session=guess").send().await.unwrap().status(),
        401
    );
    // Another website can make a browser send the cookie at most, but not this header.
    let forged = panel.http.post(format!("{}api/plans", panel.url)).header("cookie", &cookie);
    assert_eq!(
        forged.json(&json!({ "name": "x", "all_inbounds": true })).send().await.unwrap().status(),
        403
    );

    // A read-only token reads, but neither changes anything nor sees keys.
    let secret = json!({ "current_password": password, "name": "monitoring", "read_only": true });
    let token = panel.post("tokens", secret).await["token"].as_str().unwrap().to_string();
    assert_eq!(plain("api/customers").bearer_auth(&token).send().await.unwrap().status(), 200);
    assert_eq!(plain("api/backup").bearer_auth(&token).send().await.unwrap().status(), 403);
    let change = panel.http.post(format!("{}api/plans", panel.url)).bearer_auth(&token);
    assert_eq!(
        change.json(&json!({ "name": "x", "all_inbounds": true })).send().await.unwrap().status(),
        403
    );

    // Two-factor sign-in: a code works once.
    let start = panel.post("me/totp", Value::Null).await;
    let secret = start["secret"].as_str().unwrap().to_string();
    let bytes = decode_base32(&secret);
    let totp = panel::auth::totp(&bytes).unwrap();
    let now = || nodepanel::util::now() as u64;
    let enable = json!({ "current_password": password, "secret": secret, "code": totp.generate(now() - 30).to_string() });
    panel.put("me/totp", enable).await;
    let (status, reply) = panel.sign_in(&password, None).await;
    assert_eq!((status, &reply["needs_code"]), (200, &json!(true)));
    let code = totp.generate(now()).to_string();
    assert_eq!(panel.sign_in(&password, Some(&code)).await.0, 200);
    let (status, reply) = panel.sign_in(&password, Some(&code)).await;
    assert_eq!((status, &reply["code"]), (401, &json!("code")), "a code must not work twice");

    // Guessing ends in a lockout, even with the right password.
    for _ in 0..4 {
        assert_eq!(panel.sign_in("wrong", None).await.0, 401);
    }
    let (status, reply) = panel.sign_in(&password, Some(&code)).await;
    assert_eq!((status, &reply["code"]), (429, &json!("locked")));
    let actions: Vec<String> = panel
        .get("audit")
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap().to_string())
        .collect();
    for expected in ["login", "token.create", "account.2fa_on", "login.locked"] {
        assert!(actions.iter().any(|a| a == expected), "{expected} in {actions:?}");
    }
}

fn decode_base32(text: &str) -> Vec<u8> {
    let bits: String = text
        .bytes()
        .map(|c| {
            format!(
                "{:05b}",
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".iter().position(|b| *b == c).unwrap()
            )
        })
        .collect();
    (0..bits.len() / 8).map(|i| u8::from_str_radix(&bits[i * 8..i * 8 + 8], 2).unwrap()).collect()
}
