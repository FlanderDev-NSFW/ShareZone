//! Invites, login (password + device-key challenge), sessions, admin user management.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use sharezone_proto::{
    CreateInviteReq, CreateInviteResp, DeviceState, EventKind, GlobalRole, LoginReq, LoginResp, MeResp,
    PatchUserReq, RedeemInviteReq, RedeemInviteResp, SessionReq, SessionResp, UserInfo, ZoneRole, limits,
    session_signing_bytes,
};
use uuid::Uuid;

use super::{device_info, parse_uuid, require_role, uuid_at};
use crate::{
    AppState,
    auth::{Auth, Session, dummy_hash, hash_password, verify_password},
    error::{AppError, AppResult, bad, conflict, forbidden, not_found},
    events,
    util::{check_name, check_username, now_ms, parse_device_id, random_bytes, random_token, sha256_hex, verify_sig},
};

const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW_MS: i64 = 15 * 60 * 1000;
const CHALLENGE_TTL_MS: i64 = 2 * 60 * 1000;

fn check_password(pw: &str) -> AppResult<()> {
    let n = pw.chars().count();
    if n < limits::MIN_PASSWORD_LEN || pw.len() > 1024 {
        return Err(bad(format!("password must be at least {} characters", limits::MIN_PASSWORD_LEN)));
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> AppResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| AppError::Internal(format!("blocking task: {e}")))
}

fn user_info(r: &rusqlite::Row) -> rusqlite::Result<UserInfo> {
    Ok(UserInfo {
        id: uuid_at(r, 0)?,
        username: r.get(1)?,
        role: GlobalRole::parse(&r.get::<_, String>(2)?).unwrap_or(GlobalRole::User),
        disabled: r.get(3)?,
        created_at: r.get(4)?,
    })
}

// ---------------------------------------------------------------- invites

/// Admins may create any invite. Zone owners may create plain-user invites into their zone.
pub async fn create_invite(
    State(st): State<AppState>,
    auth: Auth,
    Json(req): Json<CreateInviteReq>,
) -> AppResult<(StatusCode, Json<CreateInviteResp>)> {
    let hours = req.expires_in_hours.unwrap_or(72);
    if !(1..=720).contains(&hours) {
        return Err(bad("expires_in_hours must be 1..=720"));
    }
    if req.zone_id.is_some() != req.zone_role.is_some() {
        return Err(bad("zone_id and zone_role go together"));
    }
    let token = random_token();
    let hash = sha256_hex(token.as_bytes());
    let now = now_ms();
    let expires_at = now + hours as i64 * 3600 * 1000;
    st.db
        .call(move |c| {
            if let Some(zone) = &req.zone_id {
                if auth.is_admin() {
                    let exists: bool =
                        c.query_row("SELECT EXISTS(SELECT 1 FROM zones WHERE id = ?1)", [zone.to_string()], |r| r.get(0))?;
                    if !exists {
                        return Err(not_found("zone not found"));
                    }
                } else {
                    require_role(c, zone, &auth.user_id, ZoneRole::Owner)?;
                }
            } else if !auth.is_admin() {
                return Err(forbidden("only admins can create invites without a zone"));
            }
            if req.role == GlobalRole::Admin && !auth.is_admin() {
                return Err(forbidden("only admins can invite admins"));
            }
            c.execute(
                "INSERT INTO invites(token_hash, created_by, role, zone_id, zone_role, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    hash,
                    auth.user_id.to_string(),
                    req.role.as_str(),
                    req.zone_id.map(|z| z.to_string()),
                    req.zone_role.map(|r| r.as_str()),
                    now,
                    expires_at
                ],
            )?;
            Ok(())
        })
        .await?;
    Ok((StatusCode::CREATED, Json(CreateInviteResp { token, expires_at })))
}

pub async fn redeem(
    State(st): State<AppState>,
    Path(token): Path<String>,
    Json(req): Json<RedeemInviteReq>,
) -> AppResult<(StatusCode, Json<RedeemInviteResp>)> {
    check_username(&req.username)?;
    check_password(&req.password)?;
    let token_hash = sha256_hex(token.as_bytes());

    // Cheap validity check before spending CPU on Argon2.
    let th = token_hash.clone();
    let valid: bool = st
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM invites WHERE token_hash = ?1 AND used_by IS NULL AND expires_at > ?2)",
                params![th, now_ms()],
                |r| r.get(0),
            )?)
        })
        .await?;
    if !valid {
        return Err(not_found("invite not found, expired or already used"));
    }

    let pw = req.password.clone();
    let pw_hash = blocking(move || hash_password(&pw)).await??;
    let user_id = Uuid::now_v7();
    let username = req.username.clone();
    let evs = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let now = now_ms();
            let inv = tx
                .query_row(
                    "SELECT role, zone_id, zone_role FROM invites WHERE token_hash = ?1 AND used_by IS NULL AND expires_at > ?2",
                    params![token_hash, now],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)),
                )
                .optional()?
                .ok_or_else(|| not_found("invite not found, expired or already used"))?;
            let taken: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE username = ?1)", [&username], |r| r.get(0))?;
            if taken {
                return Err(conflict("username is taken"));
            }
            tx.execute(
                "INSERT INTO users(id, username, pw_hash, role, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![user_id.to_string(), username, pw_hash, inv.0, now],
            )?;
            tx.execute(
                "UPDATE invites SET used_by = ?1, used_at = ?2 WHERE token_hash = ?3",
                params![user_id.to_string(), now, token_hash],
            )?;
            let mut evs = vec![];
            if let (Some(zone), Some(zrole)) = (inv.1, inv.2) {
                let zone_exists: bool =
                    tx.query_row("SELECT EXISTS(SELECT 1 FROM zones WHERE id = ?1)", [&zone], |r| r.get(0))?;
                if zone_exists {
                    tx.execute(
                        "INSERT OR REPLACE INTO zone_pending(zone_id, user_id, role, created_at) VALUES (?1, ?2, ?3, ?4)",
                        params![zone, user_id.to_string(), zrole, now],
                    )?;
                    let zid = Uuid::parse_str(&zone).map_err(|e| AppError::Internal(e.to_string()))?;
                    evs.push(events::record(
                        &tx,
                        EventKind::ZoneUpdated,
                        Some(zid),
                        None,
                        json!({ "pending_member": { "user_id": user_id, "username": username, "role": zrole } }),
                    )?);
                }
            }
            tx.commit()?;
            Ok(evs)
        })
        .await?;
    st.hub.publish(evs);
    tracing::info!("invite redeemed by new user {user_id}");
    Ok((StatusCode::CREATED, Json(RedeemInviteResp { user_id })))
}

// ---------------------------------------------------------------- login / session

fn throttled(st: &AppState, username: &str) -> bool {
    let map = st.login_failures.lock().expect("lock");
    map.get(username)
        .is_some_and(|(n, start)| *n >= MAX_FAILURES && now_ms() - start < FAILURE_WINDOW_MS)
}

fn note_failure(st: &AppState, username: &str) {
    let mut map = st.login_failures.lock().expect("lock");
    let now = now_ms();
    let e = map.entry(username.to_string()).or_insert((0, now));
    if now - e.1 >= FAILURE_WINDOW_MS {
        *e = (0, now);
    }
    e.0 += 1;
    if map.len() > 10_000 {
        map.retain(|_, (_, start)| now - *start < FAILURE_WINDOW_MS);
    }
}

pub async fn login(State(st): State<AppState>, Json(req): Json<LoginReq>) -> AppResult<Json<LoginResp>> {
    parse_device_id(&req.device_id)?;
    check_name("device_name", &req.device_name)?;
    if req.username.len() > 64 || req.password.len() > 1024 {
        return Err(AppError::Unauthorized("invalid username or password".into()));
    }
    if throttled(&st, &req.username) {
        return Err(AppError::TooManyRequests("too many failed logins, try again later".into()));
    }
    let uname = req.username.clone();
    let row = st
        .db
        .call(move |c| {
            Ok(c.query_row("SELECT id, pw_hash, disabled FROM users WHERE username = ?1", [&uname], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?))
            })
            .optional()?)
        })
        .await?;
    let pw = req.password.clone();
    let hash = row.as_ref().map(|r| r.1.clone());
    let ok = blocking(move || match hash {
        Some(h) => verify_password(&pw, &h),
        None => {
            verify_password(&pw, dummy_hash());
            false
        }
    })
    .await?;
    let Some((user_id, _, disabled)) = row.filter(|_| ok) else {
        note_failure(&st, &req.username);
        return Err(AppError::Unauthorized("invalid username or password".into()));
    };
    if disabled {
        return Err(AppError::Forbidden("account disabled".into()));
    }
    st.login_failures.lock().expect("lock").remove(&req.username);

    let challenge_id = Uuid::now_v7();
    let nonce = random_bytes::<32>().to_vec();
    let nonce_db = nonce.clone();
    let (state, evs) = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let now = now_ms();
            let existing = tx
                .query_row("SELECT user_id, state FROM devices WHERE id = ?1", [&req.device_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?;
            let mut evs = vec![];
            let state = match existing {
                Some((owner, _)) if owner != user_id => {
                    return Err(conflict("this device key is registered to another account"));
                }
                Some((_, s)) if s == DeviceState::Revoked.as_str() => {
                    return Err(forbidden("this device was revoked; reinstall to get a new device key"));
                }
                Some((_, s)) => {
                    let mut state = DeviceState::parse(&s).unwrap_or(DeviceState::Pending);
                    // It waited for an approval by devices that are all gone now.
                    if state == DeviceState::Pending && active_devices(&tx, &user_id)? == 0 {
                        state = DeviceState::Active;
                    }
                    tx.execute(
                        "UPDATE devices SET name = ?1, platform = ?2, last_seen = ?3, state = ?4 WHERE id = ?5",
                        params![req.device_name.trim(), req.platform.as_str(), now, state.as_str(), req.device_id],
                    )?;
                    state
                }
                None => {
                    // The first device of an account is trusted on first use, and so is the first
                    // one after all were lost (DESIGN.md §5.6); later ones need approval.
                    let state = if active_devices(&tx, &user_id)? == 0 { DeviceState::Active } else { DeviceState::Pending };
                    tx.execute(
                        "INSERT INTO devices(id, user_id, name, platform, state, created_at, last_seen)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                        params![req.device_id, user_id, req.device_name.trim(), req.platform.as_str(), state.as_str(), now],
                    )?;
                    let uid = Uuid::parse_str(&user_id).map_err(|e| AppError::Internal(e.to_string()))?;
                    evs.push(events::record(
                        &tx,
                        EventKind::DeviceChanged,
                        None,
                        Some(uid),
                        json!({ "device_id": req.device_id, "state": state, "name": req.device_name.trim() }),
                    )?);
                    state
                }
            };
            tx.execute(
                "INSERT INTO challenges(id, user_id, device_id, nonce, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![challenge_id.to_string(), user_id, req.device_id, nonce_db, now + CHALLENGE_TTL_MS],
            )?;
            tx.commit()?;
            Ok((state, evs))
        })
        .await?;
    st.hub.publish(evs);
    Ok(Json(LoginResp { challenge_id, nonce, device_state: state }))
}

fn active_devices(c: &Connection, user_id: &str) -> rusqlite::Result<i64> {
    c.query_row("SELECT COUNT(*) FROM devices WHERE user_id = ?1 AND state = 'active'", [user_id], |r| r.get(0))
}

pub async fn session(State(st): State<AppState>, Json(req): Json<SessionReq>) -> AppResult<Json<SessionResp>> {
    let token = random_token();
    let token_hash = sha256_hex(token.as_bytes());
    let resp = st
        .db
        .call(move |c| {
            let cid = req.challenge_id.to_string();
            let ch = c
                .query_row("SELECT user_id, device_id, nonce, expires_at FROM challenges WHERE id = ?1", [&cid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Vec<u8>>(2)?, r.get::<_, i64>(3)?))
                })
                .optional()?;
            // Single use, whatever the outcome.
            c.execute("DELETE FROM challenges WHERE id = ?1", [&cid])?;
            let (user_id, device_id, nonce, expires_at) =
                ch.ok_or_else(|| AppError::Unauthorized("unknown or used challenge".into()))?;
            if expires_at < now_ms() {
                return Err(AppError::Unauthorized("challenge expired".into()));
            }
            let (raw, _) = parse_device_id(&device_id)?;
            verify_sig(&device_id, &session_signing_bytes(&nonce, &raw), &req.signature)
                .map_err(|_| AppError::Unauthorized("bad challenge signature".into()))?;
            let (role, state): (String, String) = c.query_row(
                "SELECT u.role, d.state FROM users u JOIN devices d ON d.user_id = u.id WHERE u.id = ?1 AND d.id = ?2",
                params![user_id, device_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let now = now_ms();
            c.execute(
                "INSERT INTO sessions(token_hash, user_id, device_id, created_at, last_used) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![token_hash, user_id, device_id, now],
            )?;
            Ok(SessionResp {
                token,
                user_id: Uuid::parse_str(&user_id).map_err(|e| AppError::Internal(e.to_string()))?,
                device_id,
                device_state: DeviceState::parse(&state).unwrap_or(DeviceState::Pending),
                role: GlobalRole::parse(&role).unwrap_or(GlobalRole::User),
            })
        })
        .await?;
    Ok(Json(resp))
}

pub async fn logout(State(st): State<AppState>, s: Session) -> AppResult<StatusCode> {
    st.db.call(move |c| Ok(c.execute("DELETE FROM sessions WHERE token_hash = ?1", [&s.token_hash])?)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn me(State(st): State<AppState>, s: Session) -> AppResult<Json<MeResp>> {
    let resp = st
        .db
        .call(move |c| {
            let user = c.query_row(
                "SELECT id, username, role, disabled, created_at FROM users WHERE id = ?1",
                [s.user_id.to_string()],
                user_info,
            )?;
            let device = device_info(c, &s.device_id)?.ok_or_else(|| not_found("device not found"))?;
            Ok(MeResp { user, device })
        })
        .await?;
    Ok(Json(resp))
}

// ---------------------------------------------------------------- admin

fn require_admin(auth: &Auth) -> AppResult<()> {
    if !auth.is_admin() {
        return Err(forbidden("admin only"));
    }
    Ok(())
}

pub async fn list_users(State(st): State<AppState>, auth: Auth) -> AppResult<Json<Vec<UserInfo>>> {
    require_admin(&auth)?;
    let users = st
        .db
        .call(|c| {
            let mut q = c.prepare("SELECT id, username, role, disabled, created_at FROM users ORDER BY created_at")?;
            Ok(q.query_map([], user_info)?.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(users))
}

pub async fn patch_user(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Json(req): Json<PatchUserReq>,
) -> AppResult<Json<UserInfo>> {
    require_admin(&auth)?;
    let target = parse_uuid(&id)?;
    if target == auth.user_id {
        return Err(bad("admins cannot change their own role or disable themselves"));
    }
    let user = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let exists: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id = ?1)", [target.to_string()], |r| r.get(0))?;
            if !exists {
                return Err(not_found("user not found"));
            }
            if let Some(role) = req.role {
                tx.execute("UPDATE users SET role = ?1 WHERE id = ?2", params![role.as_str(), target.to_string()])?;
            }
            if let Some(disabled) = req.disabled {
                tx.execute("UPDATE users SET disabled = ?1 WHERE id = ?2", params![disabled, target.to_string()])?;
                if disabled {
                    tx.execute("DELETE FROM sessions WHERE user_id = ?1", [target.to_string()])?;
                }
            }
            let user = tx.query_row(
                "SELECT id, username, role, disabled, created_at FROM users WHERE id = ?1",
                [target.to_string()],
                user_info,
            )?;
            tx.commit()?;
            Ok(user)
        })
        .await?;
    Ok(Json(user))
}
