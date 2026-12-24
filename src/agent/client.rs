//! Talks to the panel.

use super::AgentConfig;
use crate::shared::{
    AGENT_LEVEL, CommandResult, NODE_REMOVED, PanelAddress, Report, WATCH_HOLD_SECS, WatchReply,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use std::{sync::Mutex, time::Duration};

pub struct PanelClient {
    route: Mutex<Route>,
    secret: String,
}

struct Route {
    http: reqwest::Client,
    /// The one that worked last comes first. Others are kept as a way back.
    urls: Vec<String>,
    pins: Vec<String>,
}

/// Addresses and keys remembered from before a change.
const REMEMBERED: usize = 3;

impl PanelClient {
    pub fn new(config: &AgentConfig) -> Result<Self> {
        Ok(Self {
            route: Mutex::new(Route {
                http: crate::tls::http_client(&config.pins)?.build()?,
                urls: config.panel_urls.clone(),
                pins: config.pins.clone(),
            }),
            secret: config.secret.clone(),
        })
    }

    /// Takes in where the panel says it is. Returns all addresses and keys if one was new.
    pub fn learn(&self, panel: &PanelAddress) -> Result<Option<(Vec<String>, Vec<String>)>> {
        let mut route = self.route.lock().unwrap();
        let mut changed = false;
        let mut pins = panel.pins.clone();
        pins.extend(route.pins.iter().filter(|p| !panel.pins.contains(p)).cloned());
        pins.truncate(REMEMBERED);
        if pins != route.pins {
            route.http = crate::tls::http_client(&pins)?.build()?;
            route.pins = pins;
            changed = true;
        }
        for (place, url) in [&panel.url].into_iter().chain(&panel.from_outside).enumerate() {
            if !route.urls.contains(url) {
                route.urls.insert(place, url.clone());
                route.urls.truncate(REMEMBERED);
                changed = true;
            }
        }
        Ok(changed.then(|| (route.urls.clone(), route.pins.clone())))
    }

    /// The next request starts with the address that just worked, not with one that times out.
    fn worked(&self, url: &str) {
        let mut route = self.route.lock().unwrap();
        if let Some(i) = route.urls.iter().position(|u| u == url) {
            route.urls[..=i].rotate_right(1);
        }
    }

    /// Tries each known address until one answers.
    async fn send(
        &self,
        method: Method,
        path: &str,
        timeout: Duration,
        build: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<Response> {
        // What a panel answers says more than an address where nobody is.
        let (mut answer, mut failure) = (None, None);
        let (http, urls) = {
            let route = self.route.lock().unwrap();
            (route.http.clone(), route.urls.clone())
        };
        for url in urls {
            let request = http
                .request(method.clone(), format!("{url}/{path}"))
                .bearer_auth(&self.secret)
                .timeout(timeout);
            match build(request).send().await {
                Ok(reply) if reply.status().is_success() => {
                    self.worked(&url);
                    return Ok(reply);
                }
                Ok(reply) => answer = Some(refusal(reply).await),
                Err(e) => failure = Some(anyhow::Error::from(e.without_url())),
            }
        }
        Err(answer.or(failure).context("no panel address is configured")?)
    }

    pub async fn report(&self, report: &Report) -> Result<()> {
        self.send(Method::POST, "report", Duration::from_secs(15), |r| r.json(report)).await?;
        Ok(())
    }

    pub async fn watch(&self, rev: &str) -> Result<WatchReply> {
        let timeout = Duration::from_secs(WATCH_HOLD_SECS + 15);
        let path = format!("watch?rev={rev}&v={AGENT_LEVEL}");
        let reply = self.send(Method::GET, &path, timeout, |r| r).await?;
        Ok(reply.json().await?)
    }

    pub async fn command_result(&self, id: &str, result: &CommandResult) -> Result<()> {
        self.send(Method::POST, &format!("result/{id}"), Duration::from_secs(15), |r| {
            r.json(result)
        })
        .await?;
        Ok(())
    }

    pub async fn xray_archive(&self, version: &str, platform: &str) -> Result<Vec<u8>> {
        let path = format!("xray/{version}/{platform}");
        self.download(&path, None).await
    }

    pub async fn agent_binary(&self, sha256: &str) -> Result<Vec<u8>> {
        let path = format!("bin/{}/{}", std::env::consts::OS, std::env::consts::ARCH);
        self.download(&path, Some(sha256)).await
    }

    /// The panel sends the checksum with the file, so a cut-off download is never used.
    async fn download(&self, path: &str, expected: Option<&str>) -> Result<Vec<u8>> {
        let reply = self.send(Method::GET, path, Duration::from_secs(600), |r| r).await?;
        let announced = reply
            .headers()
            .get("x-sha256")
            .and_then(|v| v.to_str().ok())
            .context("the panel sent no checksum")?
            .to_string();
        let body = reply.bytes().await?;
        let actual = crate::xray::release::sha256_hex(&body);
        ensure!(actual == announced, "the download was damaged");
        if let Some(expected) = expected
            && actual != expected
        {
            bail!("the panel offered a different file than announced");
        }
        Ok(body.to_vec())
    }
}

/// This server was deleted in the panel while the two could not talk.
#[derive(Debug)]
pub struct Removed;

impl std::fmt::Display for Removed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("this server was removed from the panel")
    }
}

impl std::error::Error for Removed {}

async fn refusal(reply: Response) -> anyhow::Error {
    let status = reply.status();
    let text = reply.text().await.unwrap_or_default();
    match status {
        StatusCode::GONE if text.contains(NODE_REMOVED) => Removed.into(),
        StatusCode::UNAUTHORIZED => anyhow::anyhow!(
            "the panel does not recognise this server; choose Install for it there and run the command here"
        ),
        _ => anyhow::anyhow!("panel answered {status}: {}", brief(&text)),
    }
}

fn brief(text: &str) -> String {
    let message = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned));
    message.unwrap_or_else(|| text.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_address_is_tried_first_but_the_working_one_wins() {
        crate::tls::install_crypto_provider();
        let pin = |c: char| format!("{}=", c.to_string().repeat(43));
        let client = PanelClient::new(&AgentConfig {
            panel_urls: vec!["https://old".into()],
            pins: vec![pin('A')],
            node_id: 1,
            secret: String::new(),
        })
        .unwrap();
        let moved =
            PanelAddress { url: "https://new".into(), pins: vec![pin('A')], from_outside: None };
        let (urls, pins) = client.learn(&moved).unwrap().unwrap();
        assert_eq!((urls, pins.len()), (vec!["https://new".into(), "https://old".into()], 1));
        // Only the old address answers: it goes first again, and hearing the same news changes
        // nothing, so the agent does not run into a timeout every time.
        client.worked("https://old");
        assert!(client.learn(&moved).unwrap().is_none());
        assert_eq!(client.route.lock().unwrap().urls[0], "https://old");
        let rekeyed = PanelAddress { pins: vec![pin('E'), pin('I')], ..moved };
        assert_eq!(client.learn(&rekeyed).unwrap().unwrap().1, [pin('E'), pin('I'), pin('A')]);
        assert!(client.learn(&rekeyed).unwrap().is_none());

        // Beside the panel, the way in from outside is only for later.
        client.worked("https://new");
        let beside =
            |outside: &str| PanelAddress { from_outside: Some(outside.into()), ..rekeyed.clone() };
        let urls = |outside| client.learn(&beside(outside)).unwrap().map(|(urls, _)| urls);
        assert_eq!(urls("https://a").unwrap(), ["https://new", "https://a", "https://old"]);
        assert_eq!(urls("https://a"), None);
        assert_eq!(urls("https://b").unwrap(), ["https://new", "https://b", "https://a"]);
    }
}
