//! Signing in, the admin's own account, sessions and API tokens.

use super::{DONE, Json, Path, Shared, Who};
use crate::{
    panel::{
        App,
        auth::{self, SignIn, check_new_password, hash_password, totp, verify_password},
        db::is_duplicate,
        error::{ApiResult, bad, not_found},
        subscription::qr_svg,
    },
    util::{hash_token, now, random_token},
};
use anyhow::{Context, anyhow};
use axum::{
    Router,
    extract::ConnectInfo,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc};

pub fn public_router() -> Router<Arc<App>> {
    Router::new().route("/public", get(public)).route("/login", post(login))
}

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/logout", post(logout))
        .route("/me", get(me).put(change_login))
        .route("/me/totp", post(totp_start).put(totp_enable).delete(totp_disable))
        .route("/sessions", get(sessions).delete(end_other_sessions))
        .route("/tokens", get(tokens).post(add_token))
        .route("/tokens/{id}", delete(remove_token))
        .route("/ping", put(async || DONE))
}

async fn public(axum::extract::State(app): Shared) -> Json<Value> {
    let settings = app.settings();
    Json(json!({ "brand": settings.brand, "language": settings.language }))
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
    code: Option<String>,
}

async fn login(
    axum::extract::State(app): Shared,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(login): Json<Login>,
) -> ApiResult<Response> {
    let ip = auth::client_ip(&app, peer, &headers);
    let agent = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let username = login.username.trim().to_string();
    Ok(match auth::sign_in(&app, ip, agent.into(), username, login.password, login.code).await? {
        SignIn::Done { cookie } => {
            ([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response()
        }
        SignIn::NeedsCode => Json(json!({ "ok": false, "needs_code": true })).into_response(),
    })
}

async fn logout(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<Response> {
    let session = who.session;
    app.db
        .call(move |db| {
            db.execute("DELETE FROM sessions WHERE token_hash = ?1", [session])?;
            Ok(())
        })
        .await?;
    Ok(([(header::SET_COOKIE, auth::clear_cookie(&app))], StatusCode::NO_CONTENT).into_response())
}

async fn me(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<Json<Value>> {
    let id = who.admin_id;
    let two_factor: bool = app
        .db
        .call(move |db| {
            Ok(db.query_row(
                "SELECT EXISTS (SELECT 1 FROM admins WHERE id = ?1 AND totp_secret IS NOT NULL)",
                [id],
                |r| r.get(0),
            )?)
        })
        .await?;
    let settings = app.settings();
    Ok(Json(json!({
        "name": who.name,
        "two_factor": two_factor,
        "version": crate::VERSION,
        "brand": settings.brand,
        "language": settings.language,
        "currency": settings.currency,
        "utc_offset_minutes": settings.utc_offset_minutes,
        "count_mode": settings.count_mode,
        "sub_url": settings.sub_url(""),
        "telegram": app.bot.name(),
    })))
}

/// Changing the account always takes the current password: an unlocked computer is not enough.
async fn confirm(app: &Arc<App>, who: &auth::Actor, password: String) -> ApiResult<i64> {
    let id = who.admin_id.ok_or_else(|| {
        bad("session_needed", "This is only possible when signed in, not with an API token")
    })?;
    if let Some(minutes) = app.login_guard.locked_minutes(who.ip) {
        return Err(auth::too_many(minutes));
    }
    let _permit = app.login_slots.acquire().await.context("the panel is stopping")?;
    let matches = app
        .db
        .call(move |db| {
            let hash: String =
                db.query_row("SELECT password_hash FROM admins WHERE id = ?1", [id], |r| r.get(0))?;
            Ok(hash)
        })
        .await?;
    let matches = tokio::task::spawn_blocking(move || verify_password(&password, &matches))
        .await
        .map_err(anyhow::Error::from)?;
    if !matches {
        app.login_guard.failed(who.ip, now());
        return Err(bad("password_wrong", "The current password is wrong"));
    }
    Ok(id)
}

#[derive(Deserialize)]
struct NewLogin {
    current_password: String,
    username: String,
    #[serde(default)]
    new_password: String,
}

async fn change_login(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(input): Json<NewLogin>,
) -> ApiResult<StatusCode> {
    let id = confirm(&app, &who, input.current_password).await?;
    let username = input.username.trim().to_string();
    if username.is_empty() || username.chars().count() > 64 {
        return Err(bad("name_invalid", "Enter a name of up to 64 characters"));
    }
    let hash = if input.new_password.is_empty() {
        None
    } else {
        check_new_password(&input.new_password)?;
        let password = input.new_password;
        let hashed = tokio::task::spawn_blocking(move || hash_password(&password)).await;
        Some(hashed.map_err(anyhow::Error::from)??)
    };
    let session = who.session.clone();
    app.db
        .call(move |db| {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE admins SET username = ?2, password_hash = COALESCE(?3, password_hash) WHERE id = ?1",
                params![id, username, hash],
            )
            .map_err(|e| match is_duplicate(&e) {
                true => anyhow!(bad("name_taken", "This name is already in use")),
                false => e.into(),
            })?;
            if hash.is_some() {
                // Whoever knew the old password is signed out everywhere.
                tx.execute(
                    "DELETE FROM sessions WHERE admin_id = ?1 AND token_hash <> ?2",
                    params![id, session],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
    app.audit(&who, "account.change", "");
    DONE
}

async fn totp_start(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<Json<Value>> {
    let mut secret = [0u8; 20];
    rand::fill(&mut secret[..]);
    let code = base32(&secret);
    let label = crate::panel::links::encode(&format!("{}:{}", app.settings().brand, who.name));
    let issuer = crate::panel::links::encode(&app.settings().brand);
    let uri = format!("otpauth://totp/{label}?secret={code}&issuer={issuer}");
    Ok(Json(json!({ "secret": code, "qr": qr_svg(&uri), "uri": uri })))
}

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// The way authenticator apps write secrets.
fn base32(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(5) {
        let mut block = [0u8; 8];
        block[3..3 + chunk.len()].copy_from_slice(chunk);
        let bits = u64::from_be_bytes(block);
        for i in 0..(chunk.len() * 8).div_ceil(5) {
            out.push(BASE32[(bits >> (35 - 5 * i) & 31) as usize] as char);
        }
    }
    out
}

fn from_base32(text: &str) -> Option<Vec<u8>> {
    let mut out = vec![];
    let (mut bits, mut count) = (0u32, 0);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        let value = BASE32.iter().position(|b| *b == c.to_ascii_uppercase())? as u32;
        bits = bits << 5 | value;
        count += 5;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    Some(out)
}

#[derive(Deserialize)]
struct EnableTotp {
    current_password: String,
    secret: String,
    code: String,
}

async fn totp_enable(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(input): Json<EnableTotp>,
) -> ApiResult<StatusCode> {
    let id = confirm(&app, &who, input.current_password).await?;
    let secret = from_base32(&input.secret)
        .filter(|s| s.len() == 20)
        .ok_or_else(|| bad("code", "Start again: the key is damaged"))?;
    let step = totp(&secret)?
        .check(input.code.trim(), now() as u64)
        .ok_or_else(|| bad("code", "The code is wrong. Is the clock on your phone right?"))?;
    app.db
        .call(move |db| {
            db.execute(
                "UPDATE admins SET totp_secret = ?2, totp_last_step = ?3 WHERE id = ?1",
                params![id, hex::encode(secret), step as i64],
            )?;
            Ok(())
        })
        .await?;
    app.audit(&who, "account.2fa_on", "");
    DONE
}

#[derive(Deserialize)]
struct Confirm {
    current_password: String,
}

async fn totp_disable(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(input): Json<Confirm>,
) -> ApiResult<StatusCode> {
    let id = confirm(&app, &who, input.current_password).await?;
    app.db
        .call(move |db| {
            db.execute("UPDATE admins SET totp_secret = NULL WHERE id = ?1", [id])?;
            Ok(())
        })
        .await?;
    app.audit(&who, "account.2fa_off", "");
    DONE
}

async fn sessions(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<Json<Value>> {
    let list: Vec<Value> = app
        .db
        .call(move |db| {
            let mut q = db.prepare(
                "SELECT token_hash = ?1, created_at, seen_at, ip, user_agent FROM sessions
                 WHERE admin_id = ?2 ORDER BY seen_at DESC LIMIT 50",
            )?;
            let rows =
                q.query_map(params![who.session.unwrap_or_default(), who.admin_id], |r| {
                    Ok(json!({
                        "current": r.get::<_, bool>(0)?,
                        "created_at": r.get::<_, i64>(1)?,
                        "seen_at": r.get::<_, i64>(2)?,
                        "ip": r.get::<_, String>(3)?,
                        "user_agent": r.get::<_, String>(4)?,
                    }))
                })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await?;
    Ok(Json(list.into()))
}

async fn end_other_sessions(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
) -> ApiResult<StatusCode> {
    let (admin, session) = (who.admin_id, who.session.clone());
    app.db
        .call(move |db| {
            db.execute(
                "DELETE FROM sessions WHERE admin_id = ?1 AND token_hash <> ?2",
                params![admin, session],
            )?;
            Ok(())
        })
        .await?;
    app.audit(&who, "account.sign_out_others", "");
    DONE
}

async fn tokens(axum::extract::State(app): Shared) -> ApiResult<Json<Value>> {
    let list: Vec<Value> = app
        .db
        .call(|db| {
            let mut q = db.prepare(
                "SELECT id, name, read_only, created_at, used_at FROM api_tokens ORDER BY id",
            )?;
            let rows = q.query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "read_only": r.get::<_, bool>(2)?,
                    "created_at": r.get::<_, i64>(3)?,
                    "used_at": r.get::<_, Option<i64>>(4)?,
                }))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await?;
    Ok(Json(list.into()))
}

#[derive(Deserialize)]
struct NewToken {
    current_password: String,
    name: String,
    #[serde(default)]
    read_only: bool,
}

async fn add_token(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Json(input): Json<NewToken>,
) -> ApiResult<Json<Value>> {
    confirm(&app, &who, input.current_password).await?;
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(bad("name_invalid", "Enter a name of up to 64 characters"));
    }
    let token = format!("np_{}", random_token(32));
    let (hash, detail) = (hash_token(&token), name.clone());
    app.db
        .call(move |db| {
            db.execute(
                "INSERT INTO api_tokens (name, token_hash, read_only, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![name, hash, input.read_only, now()],
            )?;
            Ok(())
        })
        .await?;
    app.audit(&who, "token.create", detail);
    Ok(Json(json!({ "token": token })))
}

async fn remove_token(
    axum::extract::State(app): Shared,
    axum::Extension(who): Who,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let name: Option<String> = app
        .db
        .call(move |db| {
            use rusqlite::OptionalExtension;
            Ok(db
                .query_row("DELETE FROM api_tokens WHERE id = ?1 RETURNING name", [id], |r| {
                    r.get(0)
                })
                .optional()?)
        })
        .await?;
    app.audit(&who, "token.delete", name.ok_or_else(|| not_found("token"))?);
    DONE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_survive_the_authenticator_format() {
        // From RFC 4648.
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(from_base32("mzxw6 ytboi").unwrap(), b"foobar");
        assert!(from_base32("0189").is_none());
        for len in 1..=20 {
            let data: Vec<u8> = (0..len).map(|i| i * 13 + 7).collect();
            assert_eq!(from_base32(&base32(&data)).unwrap(), data);
        }
    }
}
