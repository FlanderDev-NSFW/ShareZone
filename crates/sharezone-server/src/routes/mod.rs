mod account;
mod devices;
pub use devices::reset_user;
mod entries;
mod requests;
mod ws;
mod zones;

use std::time::Duration;

use axum::{
    Json, Router,
    routing::{delete, get, patch, post, put},
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use sharezone_proto::{DeviceInfo, DeviceState, HealthResp, PROTOCOL_VERSION, Platform, ZoneRole};
use uuid::Uuid;

use crate::{
    AppState,
    error::{AppResult, bad, forbidden, not_found},
    util::now_ms,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/invites", post(account::create_invite))
        .route("/invites/{token}/redeem", post(account::redeem))
        .route("/auth/login", post(account::login))
        .route("/auth/session", post(account::session).delete(account::logout))
        .route("/me", get(account::me))
        .route("/admin/users", get(account::list_users))
        .route("/admin/users/{id}", patch(account::patch_user))
        .route("/devices", get(devices::list))
        .route("/devices/me/push", put(devices::put_push).delete(devices::delete_push))
        .route("/devices/me/addr", put(devices::put_addr))
        .route("/devices/{id}/addr", get(devices::get_addr))
        .route("/devices/{id}/approve", post(devices::approve))
        .route("/devices/{id}/revoke", post(devices::revoke))
        .route("/zones", get(zones::list).post(zones::create))
        .route("/zones/{id}", get(zones::get_one).delete(zones::delete_zone))
        .route("/zones/{id}/settings", patch(zones::patch_settings))
        .route("/zones/{id}/roster", get(zones::roster).post(zones::append_roster))
        .route("/zones/{id}/devices", get(zones::devices))
        .route("/zones/{id}/signers", get(zones::signers))
        .route("/zones/{id}/keys", put(zones::put_keys))
        .route("/zones/{id}/keys/mine", get(zones::my_keys))
        .route("/zones/{id}/entries", get(entries::list).post(entries::post))
        .route("/zones/{id}/entries/{entry_id}", delete(entries::delete_entry))
        .route("/zones/{id}/waiting", put(zones::put_waiting))
        .route("/requests", get(requests::list).post(requests::create))
        .route("/requests/{id}", get(requests::get_one))
        .route("/requests/{id}/ack", post(requests::ack))
        .route("/requests/{id}/decision", post(requests::decision))
        .route("/requests/{id}/status", post(requests::status))
        .route("/events", get(ws::events))
}

async fn health() -> Json<HealthResp> {
    Json(HealthResp { ok: true, version: env!("CARGO_PKG_VERSION").into(), protocol: PROTOCOL_VERSION })
}

// ---------------------------------------------------------------- shared helpers

pub(crate) fn parse_uuid(s: &str) -> AppResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| bad("invalid id"))
}

pub(crate) fn uuid_at(r: &Row, i: usize) -> rusqlite::Result<Uuid> {
    let s: String = r.get(i)?;
    Uuid::parse_str(&s)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e)))
}

pub(crate) const DEVICE_COLS: &str = "id, user_id, name, platform, state, created_at, last_seen, cert_json";

pub(crate) fn map_device(r: &Row) -> rusqlite::Result<DeviceInfo> {
    Ok(DeviceInfo {
        id: r.get(0)?,
        user_id: uuid_at(r, 1)?,
        name: r.get(2)?,
        platform: Platform::parse(&r.get::<_, String>(3)?).unwrap_or(Platform::Other),
        state: DeviceState::parse(&r.get::<_, String>(4)?).unwrap_or(DeviceState::Revoked),
        created_at: r.get(5)?,
        last_seen: r.get(6)?,
        certificate: r.get::<_, Option<String>>(7)?.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

pub(crate) fn device_info(c: &Connection, id: &str) -> rusqlite::Result<Option<DeviceInfo>> {
    c.query_row(&format!("SELECT {DEVICE_COLS} FROM devices WHERE id = ?1"), [id], map_device).optional()
}

pub(crate) fn zone_role(c: &Connection, zone: &Uuid, user: &Uuid) -> rusqlite::Result<Option<ZoneRole>> {
    Ok(c
        .query_row(
            "SELECT role FROM zone_members WHERE zone_id = ?1 AND user_id = ?2",
            params![zone.to_string(), user.to_string()],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| ZoneRole::parse(&s)))
}

/// Membership check; non-members get 404 so zone ids do not leak.
pub(crate) fn require_role(c: &Connection, zone: &Uuid, user: &Uuid, min: ZoneRole) -> AppResult<ZoneRole> {
    match zone_role(c, zone, user)? {
        None => Err(not_found("zone not found")),
        Some(r) if r < min => Err(forbidden(format!("requires zone role {} or higher", min.as_str()))),
        Some(r) => Ok(r),
    }
}

/// A device takes part in a zone if it is active, its user is a member and it was not removed
/// from the zone with a `RemoveDevice` roster op.
pub(crate) fn device_in_zone(c: &Connection, zone: &Uuid, device: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM devices d JOIN zone_members m ON m.user_id = d.user_id AND m.zone_id = ?1
            WHERE d.id = ?2 AND d.state = 'active'
              AND NOT EXISTS (SELECT 1 FROM zone_devices zd WHERE zd.zone_id = ?1 AND zd.device_id = d.id AND zd.allowed = 0))",
        params![zone.to_string(), device],
        |r| r.get(0),
    )
}

pub(crate) fn require_device_in_zone(c: &Connection, zone: &Uuid, device: &str) -> AppResult<()> {
    if !device_in_zone(c, zone, device)? {
        return Err(forbidden("this device is not part of the zone"));
    }
    Ok(())
}

pub(crate) fn user_zones(c: &Connection, user: &Uuid) -> rusqlite::Result<Vec<Uuid>> {
    let mut st = c.prepare("SELECT zone_id FROM zone_members WHERE user_id = ?1")?;
    st.query_map([user.to_string()], |r| uuid_at(r, 0))?.collect()
}

pub(crate) fn zone_member_ids(c: &Connection, zone: &Uuid) -> rusqlite::Result<Vec<Uuid>> {
    let mut st = c.prepare("SELECT user_id FROM zone_members WHERE zone_id = ?1")?;
    st.query_map([zone.to_string()], |r| uuid_at(r, 0))?.collect()
}

// ---------------------------------------------------------------- background cleanup

pub async fn janitor(st: AppState) {
    let mut tick = tokio::time::interval(Duration::from_secs(600));
    let ack_ms = st.cfg.ack_timeout.as_millis() as i64;
    loop {
        tick.tick().await;
        let res = st
            .db
            .call(move |c| {
                let now = now_ms();
                let day = 24 * 3600 * 1000;
                let entries = c.execute("DELETE FROM entries WHERE expires_at < ?1", [now])?;
                c.execute("DELETE FROM challenges WHERE expires_at < ?1", [now])?;
                c.execute("DELETE FROM sessions WHERE last_used < ?1", [now - 90 * day])?;
                c.execute("DELETE FROM events WHERE at < ?1", [now - 30 * day])?;
                c.execute("DELETE FROM invites WHERE expires_at < ?1", [now - 30 * day])?;
                let keep = if crate::db::stores_lists(c)? { 7 * day } else { 3600 * 1000 };
                c.execute(
                    "DELETE FROM requests WHERE updated_at < ?1 AND status IN ('denied','done','failed','offline')",
                    [now - keep],
                )?;
                // Safety net for timeouts lost to a restart; live ones are handled per request.
                c.execute(
                    "UPDATE requests SET status = 'offline', detail = 'source did not respond', updated_at = ?1
                     WHERE status = 'pending' AND created_at < ?2",
                    params![now, now - 2 * ack_ms],
                )?;
                // Requests stuck mid-flight for a day are failed.
                c.execute(
                    "UPDATE requests SET status = 'failed', detail = 'timed out', updated_at = ?1
                     WHERE status IN ('acked','needs_tap','accepted','transferring') AND updated_at < ?2",
                    params![now, now - day],
                )?;
                crate::db::truncate_wal(c)?;
                Ok(entries)
            })
            .await;
        match res {
            Ok(n) if n > 0 => tracing::info!("janitor: removed {n} expired entries"),
            Ok(_) => {}
            Err(e) => tracing::warn!("janitor failed: {e}"),
        }
    }
}
