//! Admin sign-in, sessions and API tokens.

use super::{
    App,
    error::{ApiError, ApiResult, bad},
    live::lock,
    settings::TlsMode,
};
use crate::util::{hash_token, now, random_token};
use anyhow::{Context, Result, anyhow};
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::Response,
};
use rusqlite::{OptionalExtension, params};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
};
use totp_rs::{Builder, Totp};

const COOKIE: &str = "np_session";
const IDLE_LIMIT: i64 = 7 * 86400;
const TOTAL_LIMIT: i64 = 30 * 86400;
const TRIES: u32 = 5;
const LOCKOUT: i64 = 15 * 60;
/// Required on every change made with a session cookie. Other websites cannot add it.
const CSRF_HEADER: &str = "x-nodepanel";

/// Who is making a request.
#[derive(Clone)]
pub struct Actor {
    pub admin_id: Option<i64>,
    pub name: String,
    pub ip: IpAddr,
    pub session: Option<String>,
    /// An API token that may look but not touch, and that sees no private keys.
    pub read_only: bool,
}

pub fn hash_password(password: &str) -> Result<String> {
    Ok(Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow!("hashing the password failed: {e}"))?
        .to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

pub fn check_new_password(password: &str) -> ApiResult<()> {
    if password.chars().count() < 10 {
        return Err(bad("password_short", "Use at least 10 characters"));
    }
    Ok(())
}

/// Slows down password guessing, per address.
#[derive(Default)]
pub struct LoginGuard {
    failures: Mutex<HashMap<IpAddr, (u32, i64)>>,
}

impl LoginGuard {
    /// Seconds until this address may try again.
    fn locked_for(&self, ip: IpAddr, now: i64) -> Option<i64> {
        let mut failures = lock(&self.failures);
        failures.retain(|_, (_, at)| now - *at < LOCKOUT);
        let (count, at) = failures.get(&group(ip))?;
        (*count >= TRIES).then(|| at + LOCKOUT - now)
    }

    pub fn locked_minutes(&self, ip: IpAddr) -> Option<i64> {
        self.locked_for(ip, now()).map(|seconds| seconds / 60 + 1)
    }

    /// Returns true when this failure locked the address.
    pub fn failed(&self, ip: IpAddr, now: i64) -> bool {
        let mut failures = lock(&self.failures);
        let entry = failures.entry(group(ip)).or_insert((0, now));
        entry.0 += 1;
        entry.1 = now;
        entry.0 == TRIES
    }

    fn succeeded(&self, ip: IpAddr) {
        lock(&self.failures).remove(&group(ip));
    }
}

/// One IPv6 user controls at least a /64, so addresses in it count as one.
fn group(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.into(),
            None => IpAddr::from((u128::from(v6) >> 64 << 64).to_be_bytes()),
        },
        v4 @ IpAddr::V4(_) => v4,
    }
}

/// The caller's address. Behind a local reverse proxy it is the last one the proxy added; earlier
/// entries come from the caller and can be made up.
pub fn client_ip(app: &App, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
    if app.settings().tls == TlsMode::Off && peer.ip().is_loopback() {
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .filter_map(|v| v.trim().parse().ok())
            .next_back();
        if let Some(ip) = forwarded {
            return ip;
        }
    }
    peer.ip().to_canonical()
}

pub fn totp(secret: &[u8]) -> Result<Totp> {
    Builder::new()
        .with_secret(secret.to_vec())
        .build()
        .map_err(|e| anyhow!("creating the two-factor generator failed: {e}"))
}

pub enum SignIn {
    Done { cookie: String },
    NeedsCode,
}

pub async fn sign_in(
    app: &Arc<App>,
    ip: IpAddr,
    user_agent: String,
    username: String,
    password: String,
    code: Option<String>,
) -> ApiResult<SignIn> {
    if let Some(minutes) = app.login_guard.locked_minutes(ip) {
        return Err(too_many(minutes));
    }
    // Checking a password costs memory on purpose; a flood of attempts must not exhaust it.
    let _permit = app.login_slots.acquire().await.context("the panel is shutting down")?;
    let name = username.clone();
    let admin = app
        .db
        .call(move |db| {
            Ok(db
                .query_row(
                    "SELECT id, password_hash, totp_secret, totp_last_step FROM admins WHERE username = ?1",
                    [name],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, i64>(3)?,
                        ))
                    },
                )
                .optional()?)
        })
        .await?;
    // An unknown name takes as long as a wrong password, so names cannot be found by timing.
    let known = admin.as_ref().map(|a| a.1.clone());
    let decoy = app.decoy_hash.clone();
    let matches = tokio::task::spawn_blocking(move || match known {
        Some(hash) => verify_password(&password, &hash),
        None => {
            verify_password(&password, &decoy);
            false
        }
    })
    .await
    .map_err(anyhow::Error::from)?;

    let fail = |code: &'static str, message: &str| {
        if app.login_guard.failed(ip, now()) {
            app.audit_as("-", ip, "login.locked", username.as_str());
            let text = app
                .settings()
                .t("locked out after failed sign-ins as", "多次登录失败，已被锁定，用户名");
            app.notify(format!("🔒 {ip} {text} \"{username}\""));
        }
        ApiError::new(StatusCode::UNAUTHORIZED, code, message)
    };
    let Some((id, _, secret, last_step)) = admin.filter(|_| matches) else {
        return Err(fail("credentials", "Wrong username or password"));
    };
    if let Some(secret) = secret {
        let Some(code) = code.filter(|c| !c.trim().is_empty()) else {
            return Ok(SignIn::NeedsCode);
        };
        let secret = hex::decode(secret).context("unreadable two-factor secret")?;
        // A code works once: someone who saw it being typed cannot use it again.
        let step = totp(&secret)?
            .check(code.trim(), now() as u64)
            .map(|step| step as i64)
            .filter(|step| *step > last_step);
        let Some(step) = step else {
            return Err(fail("code", "Wrong or already used code"));
        };
        app.db
            .call(move |db| {
                db.execute(
                    "UPDATE admins SET totp_last_step = ?2 WHERE id = ?1",
                    params![id, step],
                )?;
                Ok(())
            })
            .await?;
    }
    app.login_guard.succeeded(ip);

    let token = random_token(32);
    let hash = hash_token(&token);
    let agent: String = user_agent.chars().take(200).collect();
    app.db
        .call(move |db| {
            db.execute(
                "INSERT INTO sessions (token_hash, admin_id, created_at, seen_at, ip, user_agent)
                 VALUES (?1, ?2, ?3, ?3, ?4, ?5)",
                params![hash, id, now(), ip.to_string(), agent],
            )?;
            Ok(())
        })
        .await?;
    app.audit_as(&username, ip, "login", "");
    app.notify(format!("🔑 {username} {} {ip}", app.settings().t("signed in from", "登录，来自")));
    Ok(SignIn::Done { cookie: cookie(app, &token, TOTAL_LIMIT) })
}

fn cookie(app: &App, value: &str, max_age: i64) -> String {
    let settings = app.settings();
    let secure = if settings.tls == TlsMode::Off { "" } else { "; Secure" };
    format!(
        "{COOKIE}={value}; Path=/{}/; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}",
        settings.admin_path
    )
}

pub fn clear_cookie(app: &App) -> String {
    cookie(app, "", 0)
}

fn read_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")
}

pub fn too_many(minutes: i64) -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "locked",
        format!("Too many failed attempts. Try again in {minutes} minutes."),
    )
}

fn unauthorized() -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "signed_out", "Please sign in")
}

/// Lets a request through only with a valid session or API token.
pub async fn require_admin(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut request: Request,
    next: Next,
) -> ApiResult<Response> {
    let ip = client_ip(&app, peer, request.headers());
    let changes = !matches!(*request.method(), Method::GET | Method::HEAD);
    let actor = if let Some(token) = bearer(request.headers()) {
        let hash = hash_token(token);
        let found: Option<(String, bool)> = app
            .db
            .call(move |db| {
                Ok(db
                    .query_row(
                        "UPDATE api_tokens SET used_at = ?2 WHERE token_hash = ?1 RETURNING name, read_only",
                        params![hash, now()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?)
            })
            .await?;
        let (name, read_only) = found.ok_or_else(unauthorized)?;
        if read_only && changes {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "read_only",
                "This API token can only read",
            ));
        }
        Actor { admin_id: None, name: format!("API: {name}"), ip, session: None, read_only }
    } else {
        let hash = hash_token(read_cookie(request.headers()).ok_or_else(unauthorized)?);
        if changes && !request.headers().contains_key(CSRF_HEADER) {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "csrf", "Request header missing"));
        }
        let (session, at) = (hash.clone(), now());
        let found: Option<(i64, String)> = app
            .db
            .call(move |db| {
                Ok(db
                    .query_row(
                        "UPDATE sessions SET seen_at = ?2
                         WHERE token_hash = ?1 AND seen_at > ?2 - ?3 AND created_at > ?2 - ?4
                         RETURNING admin_id, (SELECT username FROM admins WHERE id = admin_id)",
                        params![hash, at, IDLE_LIMIT, TOTAL_LIMIT],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?)
            })
            .await?;
        let (admin_id, name) = found.ok_or_else(unauthorized)?;
        Actor { admin_id: Some(admin_id), name, ip, session: Some(session), read_only: false }
    };
    request.extensions_mut().insert(actor);
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guessing_is_stopped_after_five_failures_and_only_for_that_address() {
        let guard = LoginGuard::default();
        let bad: IpAddr = "203.0.113.9".parse().unwrap();
        for i in 0..4 {
            assert!(!guard.failed(bad, i));
        }
        assert!(guard.locked_for(bad, 4).is_none());
        assert!(guard.failed(bad, 5), "the fifth failure locks");
        assert!(guard.locked_for(bad, 6).is_some());
        assert!(guard.locked_for("203.0.113.10".parse().unwrap(), 6).is_none());
        assert!(guard.locked_for(bad, 6 + LOCKOUT).is_none());
    }

    #[test]
    fn switching_addresses_inside_an_ipv6_network_does_not_help() {
        let guard = LoginGuard::default();
        for i in 0..5u16 {
            guard.failed(IpAddr::from([0x2001, 0xdb8, 1, 2, 0, 0, 0, i]), 0);
        }
        assert!(guard.locked_for("2001:db8:1:2::ffff".parse().unwrap(), 1).is_some());
        assert!(guard.locked_for("2001:db8:1:3::1".parse().unwrap(), 1).is_none());
    }

    #[test]
    fn passwords_are_verified_against_their_hash() {
        let hash = hash_password("correct horse").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse", &hash));
        assert!(!verify_password("wrong", &hash) && !verify_password("x", "garbage"));
    }

    #[test]
    fn the_session_cookie_is_found_among_others() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "a=1; np_session=abc; np_session_x=2".parse().unwrap());
        assert_eq!(read_cookie(&headers), Some("abc"));
    }
}
