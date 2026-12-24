//! Device listing, approval (certificate signed by another active device), revocation,
//! push endpoints and iroh address info.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use sharezone_proto::{DeviceAddr, DeviceInfo, DeviceState, EventKind, PushEndpointReq, SignedCertificate, UserId, ZoneRole};
use uuid::Uuid;

use super::{DEVICE_COLS, device_info, map_device, user_zones, zone_role};
use crate::{
    AppState,
    auth::{Auth, Session},
    error::{AppError, AppResult, bad, forbidden, not_found},
    events::{self, Routed},
    presence, push,
    util::{check_name, now_ms, verify_sig},
};

pub async fn list(State(st): State<AppState>, s: Session) -> AppResult<Json<Vec<DeviceInfo>>> {
    let devices = st
        .db
        .call(move |c| {
            let mut q = c.prepare(&format!("SELECT {DEVICE_COLS} FROM devices WHERE user_id = ?1 ORDER BY created_at"))?;
            Ok(q.query_map([s.user_id.to_string()], map_device)?.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(devices))
}

/// Activate a pending device of the same user. The certificate must be signed by the calling
/// (active) device. An active device without a certificate (the account's first device) may
/// post a self-signed one to anchor the chain.
pub async fn approve(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Json(sc): Json<SignedCertificate>,
) -> AppResult<Json<DeviceInfo>> {
    if sc.cert.device_id != id || sc.cert.user_id != auth.user_id {
        return Err(bad("certificate does not match the device or user"));
    }
    if sc.signer_device != auth.device_id {
        return Err(bad("certificate must be signed by the calling device"));
    }
    check_name("name", &sc.cert.name)?;
    verify_sig(&sc.signer_device, &sc.cert.signing_bytes(), &sc.signature)?;
    let cert_json = serde_json::to_string(&sc)?;
    let (info, evs) = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let target = device_info(&tx, &id)?.ok_or_else(|| not_found("device not found"))?;
            if target.user_id != auth.user_id {
                return Err(not_found("device not found"));
            }
            let self_anchor = id == auth.device_id;
            match (self_anchor, target.state, target.certificate.is_some()) {
                (true, DeviceState::Active, false) => {}
                (true, _, _) => return Err(bad("this device already has a certificate")),
                (false, DeviceState::Pending, _) => {}
                (false, _, _) => return Err(bad("device is not pending approval")),
            }
            tx.execute(
                "UPDATE devices SET state = 'active', cert_json = ?1, name = ?2 WHERE id = ?3",
                params![cert_json, sc.cert.name.trim(), id],
            )?;
            let mut evs = vec![events::record(
                &tx,
                EventKind::DeviceChanged,
                None,
                Some(auth.user_id),
                json!({ "device_id": id, "state": "active" }),
            )?];
            // Also for a user who lost all devices and started over: a self-signed device that
            // finds zones (DESIGN.md §5.6).
            for zone in user_zones(&tx, &auth.user_id)? {
                let mut auto: bool =
                    tx.query_row("SELECT auto_join_new_devices FROM zones WHERE id = ?1", [zone.to_string()], |r| r.get(0))?;
                // An owner without any other device couldn't be let in by anyone.
                auto |= self_anchor && zone_role(&tx, &zone, &auth.user_id)? == Some(ZoneRole::Owner);
                if !auto {
                    // Zone requires an explicit, owner-signed AddDevice op.
                    tx.execute(
                        "INSERT OR REPLACE INTO zone_devices(zone_id, device_id, allowed) VALUES (?1, ?2, 0)",
                        params![zone.to_string(), id],
                    )?;
                }
                // Zone devices with the key should seal it for the new device.
                evs.push(events::record(
                    &tx,
                    EventKind::DeviceChanged,
                    Some(zone),
                    None,
                    json!({ "device_id": id, "user_id": auth.user_id, "state": "active", "needs_key": auto }),
                )?);
            }
            let info = device_info(&tx, &id)?.ok_or_else(|| not_found("device not found"))?;
            tx.commit()?;
            Ok((info, evs))
        })
        .await?;
    st.hub.publish(evs);
    Ok(Json(info))
}

/// Mark a device revoked, end its sessions and tell its user and zones (to change their keys).
fn revoke_device(tx: &Connection, id: &str, user_id: &UserId) -> AppResult<Vec<Routed>> {
    tx.execute("UPDATE devices SET state = 'revoked' WHERE id = ?1", [id])?;
    tx.execute("DELETE FROM sessions WHERE device_id = ?1", [id])?;
    tx.execute("DELETE FROM push_endpoints WHERE device_id = ?1", [id])?;
    tx.execute("DELETE FROM device_addrs WHERE device_id = ?1", [id])?;
    let mut evs = vec![events::record(
        tx,
        EventKind::DeviceChanged,
        None,
        Some(*user_id),
        json!({ "device_id": id, "state": "revoked" }),
    )?];
    for zone in user_zones(tx, user_id)? {
        evs.push(events::record(
            tx,
            EventKind::DeviceChanged,
            Some(zone),
            None,
            json!({ "device_id": id, "user_id": user_id, "state": "revoked", "rotate": true }),
        )?);
    }
    Ok(evs)
}

/// Revoke all active devices of a user who lost them, so that the next sign-in starts over
/// (DESIGN.md §5.6). Only for the person who runs the server: the password alone must not
/// suffice to take over an account. Returns the names of the revoked devices.
pub async fn reset_user(st: &AppState, username: &str) -> AppResult<Vec<String>> {
    let username = username.trim().to_string();
    let (names, evs) = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let user: Option<String> = tx.query_row("SELECT id FROM users WHERE username = ?1", [&username], |r| r.get(0)).optional()?;
            let user = user.ok_or_else(|| not_found("user not found"))?;
            let user_id = Uuid::parse_str(&user).map_err(|e| AppError::Internal(e.to_string()))?;
            let devices = {
                let mut q = tx.prepare("SELECT id, name FROM devices WHERE user_id = ?1 AND state = 'active' ORDER BY created_at")?;
                q.query_map([&user], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut evs = vec![];
            for (id, _) in &devices {
                evs.extend(revoke_device(&tx, id, &user_id)?);
            }
            tx.commit()?;
            Ok((devices.into_iter().map(|(_, n)| n).collect(), evs))
        })
        .await?;
    st.hub.publish(evs);
    Ok(names)
}

/// Revoke one of your devices (admins: any device). Members of its zones are told to rotate keys.
pub async fn revoke(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<Json<DeviceInfo>> {
    let (info, evs) = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let target = device_info(&tx, &id)?.ok_or_else(|| not_found("device not found"))?;
            if target.user_id != auth.user_id && !auth.is_admin() {
                return Err(not_found("device not found"));
            }
            if target.state == DeviceState::Revoked {
                return Err(bad("device is already revoked"));
            }
            let evs = revoke_device(&tx, &id, &target.user_id)?;
            let info = device_info(&tx, &id)?.ok_or_else(|| not_found("device not found"))?;
            tx.commit()?;
            Ok((info, evs))
        })
        .await?;
    st.hub.publish(evs);
    Ok(Json(info))
}

pub async fn put_push(State(st): State<AppState>, s: Session, Json(req): Json<PushEndpointReq>) -> AppResult<StatusCode> {
    if req.url.len() > 2048 || !(req.url.starts_with("https://") || req.url.starts_with("http://")) {
        return Err(bad("push url must be http(s) and at most 2048 chars"));
    }
    push::validate_keys(&req.p256dh, &req.auth).map_err(bad)?;
    st.db
        .call(move |c| {
            Ok(c.execute(
                "INSERT INTO push_endpoints(device_id, url, p256dh, auth, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(device_id) DO UPDATE SET url = ?2, p256dh = ?3, auth = ?4, updated_at = ?5",
                params![s.device_id, req.url, req.p256dh, req.auth, now_ms()],
            )?)
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_push(State(st): State<AppState>, s: Session) -> AppResult<StatusCode> {
    st.db.call(move |c| Ok(c.execute("DELETE FROM push_endpoints WHERE device_id = ?1", [&s.device_id])?)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn put_addr(State(st): State<AppState>, auth: Auth, Json(mut addr): Json<DeviceAddr>) -> AppResult<StatusCode> {
    if addr.direct_addrs.len() > 16
        || addr.direct_addrs.iter().any(|a| a.len() > 64)
        || addr.relay_url.as_ref().is_some_and(|u| u.len() > 256)
    {
        return Err(bad("address info too large"));
    }
    addr.updated_at = now_ms();
    let json = serde_json::to_string(&addr)?;
    let me = auth.device_id.clone();
    st.db
        .call(move |c| {
            Ok(c.execute(
                "INSERT INTO device_addrs(device_id, json, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(device_id) DO UPDATE SET json = ?2, updated_at = ?3",
                params![auth.device_id, json, addr.updated_at],
            )?)
        })
        .await?;
    tokio::spawn(async move { presence::wake_waiting(&st, &me).await });
    Ok(StatusCode::NO_CONTENT)
}

/// Address info of a device that shares a zone with the caller (or is the caller's own).
pub async fn get_addr(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<Json<DeviceAddr>> {
    let addr = st
        .db
        .call(move |c| {
            let visible: bool = c.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM devices d WHERE d.id = ?1 AND d.state = 'active' AND (d.user_id = ?2 OR EXISTS(
                        SELECT 1 FROM zone_members a JOIN zone_members b ON a.zone_id = b.zone_id
                        WHERE a.user_id = ?2 AND b.user_id = d.user_id)))",
                params![id, auth.user_id.to_string()],
                |r| r.get(0),
            )?;
            if !visible {
                return Err(forbidden("device not visible"));
            }
            let json: Option<String> = c
                .query_row("SELECT json FROM device_addrs WHERE device_id = ?1", [&id], |r| r.get(0))
                .optional()?;
            json.map(|j| serde_json::from_str::<DeviceAddr>(&j).map_err(crate::error::AppError::from))
                .transpose()?
                .ok_or_else(|| not_found("no address published"))
        })
        .await?;
    Ok(Json(addr))
}
