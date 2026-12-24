//! The address each customer gets: their servers for apps, and a status page for browsers.

use super::{
    App,
    customers::{self, Customer},
    error::ApiResult,
    links::{self, Link},
    settings::Settings,
};
use crate::util::now;
use axum::{
    Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, prelude::BASE64_STANDARD};
use chrono::DateTime;
use qrcode::{QrCode, render::svg};
use serde::Deserialize;
use std::{fmt::Write, sync::Arc};

pub fn router() -> Router<Arc<App>> {
    Router::new().route("/{token}", get(subscription))
}

#[derive(Deserialize)]
struct Options {
    /// `links`, `clash`, `singbox` or `html`; by default the app is recognised by its name.
    format: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Format {
    Base64,
    Links,
    Clash,
    SingBox,
    Page,
}

fn choose(asked: Option<&str>, agent: &str, accept: &str) -> Format {
    match asked {
        Some("links") => return Format::Links,
        Some("clash" | "mihomo") => return Format::Clash,
        Some("singbox" | "sing-box") => return Format::SingBox,
        Some("html") => return Format::Page,
        Some(_) => return Format::Base64,
        None => {}
    }
    let agent = agent.to_lowercase();
    let is = |names: &[&str]| names.iter().any(|n| agent.contains(n));
    if is(&["clash", "mihomo", "stash", "meta"]) {
        Format::Clash
    } else if is(&["sing-box", "sfa/", "sfi/", "sfm/", "sft/"]) {
        Format::SingBox
    } else if agent.contains("mozilla") && accept.contains("text/html") {
        Format::Page
    } else {
        Format::Base64
    }
}

async fn subscription(
    State(app): State<Arc<App>>,
    Path(token): Path<String>,
    Query(options): Query<Options>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let settings = app.settings();
    let s = settings.clone();
    let found = app
        .db
        .call(move |db| {
            let Some(customer) = customers::find(db, "u.sub_token = :key", token, now())? else {
                return Ok(None);
            };
            // Who used up their traffic keeps the servers: they work again after the next reset.
            let keeps = usable(&customer) || customer.status == "depleted";
            let links = if keeps { links::for_customer(db, &s, customer.id)? } else { vec![] };
            Ok(Some((customer, links)))
        })
        .await?;
    // Nothing distinguishes a wrong address from a server that never had subscriptions.
    let Some((customer, mut links)) = found else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };

    let text = |name| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let format = choose(options.format.as_deref(), text(header::USER_AGENT), text(header::ACCEPT));
    // Without a server there is nothing the lists of countries could be loaded through.
    let direct = if links.is_empty() { &[][..] } else { &settings.sub_direct };
    if format != Format::Page {
        add_notice(&settings, &customer, &mut links);
    }
    let all = || links.iter().map(|l| l.url.as_str()).collect::<Vec<_>>().join("\n");
    let (kind, body) = match format {
        Format::Page => {
            let chinese = text(header::ACCEPT_LANGUAGE).to_lowercase().starts_with("zh");
            let nonce = crate::util::random_token(16);
            let bot = app.bot.name();
            let page = page(&settings, bot.as_deref(), &customer, &links, chinese, &nonce);
            let policy = format!(
                "default-src 'none'; style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'; \
                 img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
            );
            let mut reply =
                ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], page).into_response();
            reply.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_str(&policy).map_err(anyhow::Error::from)?,
            );
            return Ok(reply);
        }
        Format::Clash => {
            ("text/yaml; charset=utf-8", links::clash(&links, &settings.brand, direct))
        }
        Format::SingBox => (
            "application/json; charset=utf-8",
            format!("{:#}", links::sing_box(&links, direct, text(header::USER_AGENT))),
        ),
        Format::Links => ("text/plain; charset=utf-8", all()),
        Format::Base64 => ("text/plain; charset=utf-8", BASE64_STANDARD.encode(all())),
    };
    let mut reply = ([(header::CONTENT_TYPE, kind)], body).into_response();
    for (name, value) in details(&settings, &customer) {
        if let Ok(value) = HeaderValue::from_str(&value) {
            reply.headers_mut().insert(name, value);
        }
    }
    Ok(reply)
}

fn usable(customer: &Customer) -> bool {
    matches!(customer.status.as_str(), "active" | "waiting")
}

/// Tells the customer in their app why nothing works, or how much is left if that is wanted.
fn add_notice(settings: &Settings, customer: &Customer, links: &mut Vec<Link>) {
    let zh = settings.chinese();
    let day = |at: i64| {
        DateTime::from_timestamp(at, 0)
            .map(|d| d.with_timezone(&settings.offset()).format("%Y-%m-%d").to_string())
            .unwrap_or_default()
    };
    let text = match (customer.status.as_str(), customer.expires_at, customer.next_reset_at) {
        ("active" | "waiting", ends, _) => {
            if links.is_empty() {
                links.push(Link::notice(
                    settings.t("No servers available yet", "暂无可用服务器").into(),
                ));
            } else if settings.sub_show_usage {
                let left = size((customer.quota_bytes - customer.used_bytes).max(0));
                let left = (customer.quota_bytes > 0)
                    .then(|| if zh { format!("剩余 {left}") } else { format!("{left} left") });
                let ends = ends
                    .map(day)
                    .map(|d| if zh { format!("{d} 到期") } else { format!("until {d}") });
                let text = left.into_iter().chain(ends).collect::<Vec<_>>().join(" · ");
                // Apps start with the first entry, which has to work.
                links.extend((!text.is_empty()).then(|| Link::notice(text)));
            }
            return;
        }
        ("expired", Some(at), _) if zh => format!("已于 {} 到期，续费后请更新订阅", day(at)),
        ("expired", Some(at), _) => {
            format!("Expired on {}. Update the subscription after renewing", day(at))
        }
        ("depleted", _, Some(at)) if zh => format!("流量已用完，{} 重置", day(at)),
        ("depleted", _, Some(at)) => format!("Traffic used up. It starts again on {}", day(at)),
        ("depleted", ..) => settings.t("Traffic used up", "流量已用完").into(),
        _ => settings.t("This account is disabled", "账号已停用").into(),
    };
    links.insert(0, Link::notice(text));
}

/// What apps show next to the subscription: name, usage, end date, how often to refresh.
fn details(settings: &Settings, customer: &Customer) -> Vec<(&'static str, String)> {
    let mut usage =
        format!("upload=0; download={}; total={}", customer.used_bytes, customer.quota_bytes);
    if let Some(end) = customer.expires_at {
        let _ = write!(usage, "; expire={end}");
    }
    let mut list = vec![
        ("subscription-userinfo", usage),
        ("profile-update-interval", settings.sub_update_hours.max(1).to_string()),
        ("profile-title", format!("base64:{}", BASE64_STANDARD.encode(&settings.brand))),
        ("profile-web-page-url", settings.sub_url(&customer.sub_token)),
        (
            "content-disposition",
            format!("attachment; filename*=UTF-8''{}", links::encode(&settings.brand)),
        ),
    ];
    if !settings.support_url.is_empty() {
        list.push(("support-url", settings.support_url.clone()));
    }
    list
}

pub fn qr_svg(text: &str) -> String {
    // The least error correction gives the largest squares, which cameras read best on a screen.
    QrCode::with_error_correction_level(text, qrcode::EcLevel::L)
        .map(|code| {
            code.render::<svg::Color>()
                .min_dimensions(220, 220)
                .dark_color(svg::Color("#000"))
                .light_color(svg::Color("#fff"))
                .build()
        })
        .unwrap_or_default()
        .replace(r#"<?xml version="1.0" standalone="yes"?>"#, "")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn size(bytes: i64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1000.0 {
            return if unit == "B" { format!("{value} B") } else { format!("{value:.1} {unit}") };
        }
        value /= 1024.0;
    }
    format!("{value:.2} TB")
}

fn page(
    settings: &Settings,
    bot: Option<&str>,
    customer: &Customer,
    links: &[Link],
    zh: bool,
    nonce: &str,
) -> String {
    let t = |en: &'static str, cn: &'static str| if zh { cn } else { en };
    let status = match customer.status.as_str() {
        "active" => ("ok", t("Active", "使用中")),
        "waiting" => ("ok", t("Starts at first use", "首次使用时开始计时")),
        "expired" => ("bad", t("Expired", "已到期")),
        "depleted" => ("bad", t("Traffic used up", "流量已用完")),
        _ => ("bad", t("Disabled", "已停用")),
    };
    let date = |at: i64| {
        DateTime::from_timestamp(at, 0)
            .map(|d| d.with_timezone(&settings.offset()).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default()
    };
    let days = |n: i64| match (zh, n) {
        (true, n) => format!("{n} 天"),
        (false, 1) => "1 day".into(),
        (false, n) => format!("{n} days"),
    };
    let ends = match (customer.expires_at, customer.start_days) {
        (Some(end), _) if end <= now() => date(end),
        (Some(end), _) if zh => format!("{}（剩余 {}）", date(end), days((end - now()) / 86400)),
        (Some(end), _) => format!("{} ({} left)", date(end), days((end - now()) / 86400)),
        (None, Some(n)) if zh => format!("首次使用后 {}", days(n)),
        (None, Some(n)) => format!("{} after first use", days(n)),
        (None, None) => t("No end date", "长期有效").into(),
    };
    let used = size(customer.used_bytes);
    let (usage, percent) = if customer.quota_bytes > 0 {
        let percent = (customer.used_bytes as f64 / customer.quota_bytes as f64 * 100.0).min(100.0);
        (format!("{used} / {}", size(customer.quota_bytes)), Some(percent))
    } else {
        (format!("{used} / ∞"), None)
    };
    let resets = match customer.next_reset_at {
        Some(at) if customer.quota_bytes > 0 => {
            format!("<dt>{}</dt><dd>{}</dd>", t("Starts again", "流量重置"), date(at))
        }
        _ => String::new(),
    };
    let url = settings.sub_url(&customer.sub_token);
    let name = links::encode(&settings.brand);
    let encoded = links::encode(&url);
    let with = |format: &str| links::encode(&format!("{url}?format={format}"));
    let apps = [
        ("v2rayNG", format!("v2rayng://install-config?url={encoded}#{name}")),
        ("Hiddify", format!("hiddify://import/{url}#{name}")),
        ("Clash Meta", format!("clash://install-config?url={}&name={name}", with("clash"))),
        ("sing-box", format!("sing-box://import-remote-profile?url={}#{name}", with("singbox"))),
        ("Streisand", format!("streisand://import/{url}#{name}")),
        ("Shadowrocket", format!("sub://{}?remark={name}", BASE64_STANDARD.encode(&url))),
        ("Stash", format!("stash://install-config?url={}&name={name}", with("clash"))),
    ];

    let mut out = format!(
        r#"<!doctype html><html lang="{}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex">
<title>{}</title><style nonce="{nonce}">{}</style></head><body><main>
<header><h1>{}</h1><span class="tag {}">{}</span></header><p class="name">{}</p>
<section><dl><dt>{}</dt><dd>{usage}</dd>{}<dt>{}</dt><dd>{ends}</dd></dl>"#,
        t("en", "zh"),
        escape(&settings.brand),
        STYLE,
        escape(&settings.brand),
        status.0,
        status.1,
        escape(&customer.name),
        t("Traffic", "流量"),
        resets,
        t("Valid until", "有效期至"),
    );
    if let Some(percent) = percent {
        let level = if percent >= 90.0 { "high" } else { "" };
        let _ = write!(
            out,
            r#"<svg class="bar {level}" viewBox="0 0 100 2" preserveAspectRatio="none" role="img" aria-label="{percent:.0}%"><rect width="100" height="2"/><rect width="{percent:.1}" height="2"/></svg>"#
        );
    }
    out.push_str("</section>");
    if usable(customer) {
        let _ = write!(
            out,
            r#"<section><h2>{}</h2><p class="hint">{}</p><div class="qr">{}</div><div class="copy"><input readonly value="{}"><button data-copy="{}">{}</button></div><div class="apps">"#,
            t("Your subscription", "订阅地址"),
            t(
                "Add this address to your app once. New servers then appear by themselves.",
                "只需在客户端添加一次，之后服务器会自动更新。"
            ),
            qr_svg(&url),
            escape(&url),
            escape(&url),
            t("Copy", "复制"),
        );
        for (app, link) in &apps {
            let _ = write!(out, r#"<a href="{}">{app}</a>"#, escape(link));
        }
        let _ = write!(
            out,
            r#"</div><p class="hint last">{}</p></section>"#,
            t(
                "Use the newest version of the app: older ones often cannot connect.",
                "请使用最新版本的应用，旧版本往往无法连接。"
            )
        );
        if !links.is_empty() {
            let _ = write!(out, "<section><h2>{}</h2>", t("Single servers", "单个服务器"));
            for link in links {
                let _ = write!(
                    out,
                    r#"<details><summary><span>{}</span><button data-copy="{}">{}</button></summary><div class="qr">{}</div></details>"#,
                    escape(&link.name),
                    escape(&link.url),
                    t("Copy", "复制"),
                    qr_svg(&link.url),
                );
            }
            out.push_str("</section>");
        }
    }
    if let Some(bot) = bot {
        let _ = write!(
            out,
            r#"<p class="hint"><a href="https://t.me/{}?start={}" rel="noreferrer">{}</a></p>"#,
            escape(bot),
            escape(&customer.sub_token),
            t("Get reminders in Telegram", "通过 Telegram 接收提醒")
        );
    }
    if !settings.support_url.is_empty() {
        let _ = write!(
            out,
            r#"<p class="hint"><a href="{}" rel="noreferrer">{}</a></p>"#,
            escape(&settings.support_url),
            t("Contact support", "联系客服")
        );
    }
    let _ = write!(
        out,
        r#"</main><script nonce="{nonce}">document.addEventListener("click",async e=>{{const b=e.target.closest("[data-copy]");if(!b)return;e.preventDefault();const t=b.dataset.copy;try{{await navigator.clipboard.writeText(t)}}catch{{const a=document.createElement("textarea");a.value=t;document.body.append(a);a.select();document.execCommand("copy");a.remove()}}const o=b.textContent;b.textContent="{}";setTimeout(()=>b.textContent=o,1500)}})</script></body></html>"#,
        t("Copied", "已复制")
    );
    out
}

const STYLE: &str = ":root{color-scheme:light dark;--bg:#f5f6f8;--card:#fff;--text:#1c1e21;--soft:#667;--line:#e3e5e8;--main:#1f6fd6}\
@media(prefers-color-scheme:dark){:root{--bg:#121314;--card:#1d1f21;--text:#eceef0;--soft:#9aa0a6;--line:#33363a;--main:#5b9df0}}\
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:16px/1.5 system-ui,sans-serif}\
main{max-width:520px;margin:0 auto;padding:24px 16px}header{display:flex;align-items:center;justify-content:space-between;gap:12px}\
h1{font-size:22px;margin:0;overflow-wrap:anywhere}h2{font-size:17px;margin:0 0 4px}.name{color:var(--soft);margin:2px 0 16px;overflow-wrap:anywhere}\
.tag{font-size:13px;padding:3px 10px;border-radius:20px;white-space:nowrap}.ok{background:#0a7d2c;color:#fff}.bad{background:#b3261e;color:#fff}\
section{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:16px;margin-bottom:14px}\
dl{display:grid;grid-template-columns:auto 1fr;gap:6px 16px;margin:0}dt{color:var(--soft)}dd{margin:0;text-align:right}\
.bar{display:block;width:100%;height:8px;margin-top:12px;border-radius:4px;overflow:hidden}.bar rect:first-child{fill:var(--line)}\
.bar rect:last-child{fill:var(--main)}.bar.high rect:last-child{fill:#dc3c3d}.hint{color:var(--soft);font-size:14px;margin:0 0 12px}.last{margin:12px 0 0}\
.qr{text-align:center;margin:12px 0}.qr svg{width:220px;height:220px;background:#fff;border-radius:8px}.copy{display:flex;gap:8px}\
input{flex:1;min-width:0;padding:9px 10px;border:1px solid var(--line);border-radius:8px;background:var(--bg);color:var(--text);font:14px monospace}\
button{flex:none;padding:9px 14px;border:0;white-space:nowrap;border-radius:8px;background:var(--main);color:#fff;font:inherit;font-size:14px;cursor:pointer}\
.apps{display:flex;flex-wrap:wrap;gap:8px;margin-top:12px}.apps a{padding:7px 12px;border:1px solid var(--line);border-radius:8px;color:var(--main);text-decoration:none;font-size:14px}\
summary{display:flex;align-items:center;justify-content:space-between;gap:12px;padding:8px 0;cursor:pointer}summary span{overflow-wrap:anywhere}\
details+details{border-top:1px solid var(--line)}a{color:var(--main)}";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::{
        customers::{CustomerInput, DAY, ResetPeriod},
        db::in_memory,
    };

    #[test]
    fn apps_are_recognised_by_name() {
        let html = "text/html,application/xhtml+xml";
        for (agent, format) in [
            ("clash.meta", Format::Clash),
            ("ClashMetaForAndroid/2.11.0.Meta", Format::Clash),
            ("mihomo/1.19", Format::Clash),
            ("Stash/3.0", Format::Clash),
            ("SFA/1.12.0 (Build 1; sing-box 1.12.0)", Format::SingBox),
            ("sing-box 1.12.0", Format::SingBox),
            ("v2rayNG/1.10", Format::Base64),
            ("v2rayN/7.0", Format::Base64),
            ("Shadowrocket/2070 CFNetwork", Format::Base64),
            ("Streisand/1.6 Mozilla", Format::Base64),
            ("", Format::Base64),
        ] {
            assert_eq!(choose(None, agent, "*/*"), format, "{agent}");
        }
        assert_eq!(choose(None, "Mozilla/5.0 (iPhone)", html), Format::Page);
        assert_eq!(choose(Some("clash"), "Mozilla/5.0", html), Format::Clash);
    }

    #[test]
    fn customers_read_in_their_app_why_it_stopped_working() {
        let db = in_memory();
        let input = CustomerInput {
            name: "Anna".into(),
            quota_bytes: 10 << 30,
            expires_at: Some(100 * DAY),
            reset_period: ResetPeriod::Monthly,
            ..Default::default()
        };
        let mut settings = Settings { utc_offset_minutes: 0, ..Default::default() };
        let id = customers::create(&db, &input, 0, settings.offset()).unwrap();
        let shown = |settings: &Settings, used: i64, at: i64| {
            db.execute("UPDATE users SET used_bytes = ?1", [used << 30]).unwrap();
            let mut links =
                vec![Link { inbound_id: 1, name: "Tokyo".into(), ..Link::notice(String::new()) }];
            add_notice(settings, &customers::get(&db, id, at).unwrap(), &mut links);
            links.into_iter().map(|l| l.name).collect::<Vec<_>>()
        };
        assert_eq!(shown(&settings, 4, DAY), ["Tokyo"]);
        assert_eq!(
            shown(&settings, 10, DAY),
            ["Traffic used up. It starts again on 1970-02-01", "Tokyo"]
        );
        assert_eq!(
            shown(&settings, 4, 101 * DAY)[0],
            "Expired on 1970-04-11. Update the subscription after renewing"
        );
        settings.sub_show_usage = true;
        assert_eq!(shown(&settings, 4, DAY), ["Tokyo", "6.0 GB left · until 1970-04-11"]);
    }

    #[test]
    fn the_page_says_when_access_ends_and_traffic_starts_again() {
        let db = in_memory();
        let settings = Settings { utc_offset_minutes: 0, ..Default::default() };
        let input = CustomerInput {
            name: "Anna <b>".into(),
            quota_bytes: 10 << 30,
            expires_at: Some(now() + 3 * DAY / 2),
            reset_period: ResetPeriod::Monthly,
            ..Default::default()
        };
        let id = customers::create(&db, &input, now(), settings.offset()).unwrap();
        let shown =
            |zh| page(&settings, None, &customers::get(&db, id, now()).unwrap(), &[], zh, "x");
        for part in ["(1 day left)", "<dt>Starts again</dt>", "Anna &lt;b&gt;", "Your subscription"]
        {
            assert!(shown(false).contains(part), "{part}");
        }
        assert!(shown(true).contains("（剩余 1 天）"));
        db.execute("UPDATE users SET expires_at = ?1", [now() - 5]).unwrap();
        assert!(!shown(false).contains(" left)") && !shown(false).contains("Your subscription"));
    }

    #[test]
    fn names_cannot_inject_markup() {
        assert_eq!(escape("<b onclick='x'>&\""), "&lt;b onclick=&#39;x&#39;&gt;&amp;&quot;");
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(size(500), "500 B");
        assert_eq!(size(100 << 30), "100.0 GB");
        assert_eq!(size(3 << 40), "3.00 TB");
    }
}
