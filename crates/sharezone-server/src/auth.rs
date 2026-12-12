//! Password hashing and the bearer-session extractors.

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{extract::FromRequestParts, http::request::Parts};
use rusqlite::OptionalExtension;
use sharezone_proto::{DeviceState, GlobalRole, UserId};
use uuid::Uuid;

use crate::{
    AppState,
    error::{AppError, AppResult},
    util::{now_ms, sha256_hex},
};

pub fn hash_password(pw: &str) -> AppResult<String> {
    let salt = SaltString::generate(&mut rand::rngs::OsRng);
    Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| AppError::Internal(format!("argon2: {e}")))
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
        .unwrap_or(false)
}

/// A real hash to verify against when the username does not exist (keeps timing similar).
pub fn dummy_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_password("sharezone-dummy-password").expect("argon2 works"))
}

/// Re-check that a session is still valid (used by long-lived WebSocket connections).
pub fn session_still_valid(c: &rusqlite::Connection, token_hash: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN users u ON u.id = s.user_id JOIN devices d ON d.id = s.device_id
         WHERE s.token_hash = ?1 AND u.disabled = 0 AND d.state != 'revoked')",
        [token_hash],
        |r| r.get(0),
    )
}

/// Any valid session (device may still be pending approval).
#[derive(Debug, Clone)]
pub struct Session {
    pub token_hash: String,
    pub user_id: UserId,
    pub device_id: String,
    pub role: GlobalRole,
    pub device_state: DeviceState,
}

/// A session whose device is active (approved). Required for almost everything.
#[derive(Debug, Clone)]
pub struct Auth(pub Session);

impl std::ops::Deref for Auth {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.0
    }
}

impl Session {
    pub fn is_admin(&self) -> bool {
        self.role == GlobalRole::Admin
    }
}

fn bearer(parts: &Parts) -> Option<String> {
    let v = parts.headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    v.strip_prefix("Bearer ").map(|t| t.trim().to_string())
}

impl FromRequestParts<AppState> for Session {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let token = bearer(parts).ok_or_else(|| AppError::Unauthorized("missing bearer token".into()))?;
        let hash = sha256_hex(token.as_bytes());
        state
            .db
            .call(move |c| {
                let row = c
                    .query_row(
                        "SELECT s.user_id, s.device_id, u.role, u.disabled, d.state, s.last_used
                         FROM sessions s JOIN users u ON u.id = s.user_id JOIN devices d ON d.id = s.device_id
                         WHERE s.token_hash = ?1",
                        [&hash],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, bool>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, i64>(5)?,
                            ))
                        },
                    )
                    .optional()?;
                let (user_id, device_id, role, disabled, state, last_used) =
                    row.ok_or_else(|| AppError::Unauthorized("invalid or expired session".into()))?;
                let device_state = DeviceState::parse(&state).unwrap_or(DeviceState::Revoked);
                if disabled || device_state == DeviceState::Revoked {
                    return Err(AppError::Unauthorized("account disabled or device revoked".into()));
                }
                let now = now_ms();
                if now - last_used > 60_000 {
                    c.execute("UPDATE sessions SET last_used = ?1 WHERE token_hash = ?2", rusqlite::params![now, hash])?;
                    c.execute("UPDATE devices SET last_seen = ?1 WHERE id = ?2", rusqlite::params![now, device_id])?;
                }
                Ok(Session {
                    token_hash: hash,
                    user_id: Uuid::parse_str(&user_id).map_err(|e| AppError::Internal(e.to_string()))?,
                    device_id,
                    role: GlobalRole::parse(&role).unwrap_or(GlobalRole::User),
                    device_state,
                })
            })
            .await
    }
}

impl FromRequestParts<AppState> for Auth {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let s = Session::from_request_parts(parts, state).await?;
        if s.device_state != DeviceState::Active {
            return Err(AppError::Forbidden("device is pending approval from one of your other devices".into()));
        }
        Ok(Auth(s))
    }
}
