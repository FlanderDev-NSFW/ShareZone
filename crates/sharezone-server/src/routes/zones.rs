//! Zones: creation (signed genesis), signed hash-chained roster, settings, zone devices and
//! sealed zone-key envelopes. The server validates signatures and chain integrity, but clients
//! verify the roster themselves — the server is not trusted with membership.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use sharezone_proto::{
    CreateZoneReq, DeviceInfo, DeviceState, EventKind, KeyEnvelope, PutKeysReq, RosterOp, SignedRosterOp, WaitingReq, WaitingResp, ZoneDevice, ZoneId,
    ZoneInfo, ZoneMember, ZoneRole, ZoneSettings, ZoneSettingsPatch, limits, roster_signing_bytes,
};
use uuid::Uuid;

use super::{
    DEVICE_COLS, device_in_zone, map_device, parse_uuid, require_device_in_zone, require_role, uuid_at,
    zone_member_ids, zone_role,
};
use crate::{
    AppState,
    auth::Auth,
    error::{AppError, AppResult, bad, conflict, forbidden, not_found},
    events::{self, Routed},
    presence::has_address,
    util::{check_name, now_ms, sha256_hex, verify_sig},
};

fn zone_info(c: &Connection, zone: &Uuid, me: &Uuid) -> AppResult<ZoneInfo> {
    let my_role = require_role(c, zone, me, ZoneRole::Viewer)?;
    let (settings, current_epoch) = c.query_row(
        "SELECT name, expiry_days, strip_gps_default, auto_join_new_devices, current_epoch FROM zones WHERE id = ?1",
        [zone.to_string()],
        |r| {
            Ok((
                ZoneSettings {
                    name: r.get(0)?,
                    expiry_days: r.get(1)?,
                    strip_gps_default: r.get(2)?,
                    auto_join_new_devices: r.get(3)?,
                },
                r.get::<_, u32>(4)?,
            ))
        },
    )?;
    let roster_head: i64 =
        c.query_row("SELECT COALESCE(MAX(seq), 0) FROM roster_ops WHERE zone_id = ?1", [zone.to_string()], |r| r.get(0))?;
    let members_of = |table: &str| -> rusqlite::Result<Vec<ZoneMember>> {
        let mut q = c.prepare(&format!(
            "SELECT m.user_id, u.username, m.role FROM {table} m JOIN users u ON u.id = m.user_id
             WHERE m.zone_id = ?1 ORDER BY u.username"
        ))?;
        q.query_map([zone.to_string()], |r| {
            Ok(ZoneMember {
                user_id: uuid_at(r, 0)?,
                username: r.get(1)?,
                role: ZoneRole::parse(&r.get::<_, String>(2)?).unwrap_or(ZoneRole::Viewer),
            })
        })?
        .collect()
    };
    Ok(ZoneInfo {
        id: *zone,
        settings,
        my_role,
        current_epoch,
        roster_head: roster_head as u64,
        members: members_of("zone_members")?,
        pending_members: members_of("zone_pending")?,
        lists_on_devices: !crate::db::stores_lists(c)?,
    })
}

/// Verify a roster op's signature and chain position. Returns its hash.
fn check_op(c: &Connection, zone: &ZoneId, op: &SignedRosterOp) -> AppResult<String> {
    let head = c
        .query_row(
            "SELECT seq, hash FROM roster_ops WHERE zone_id = ?1 ORDER BY seq DESC LIMIT 1",
            [zone.to_string()],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let (want_seq, want_prev) = match head {
        None => (0, String::new()),
        Some((seq, hash)) => (seq + 1, hash),
    };
    if op.seq != want_seq || op.prev_hash != want_prev {
        return Err(conflict(format!("roster head moved: expected seq {want_seq}")));
    }
    let bytes = roster_signing_bytes(zone, op.seq, &op.prev_hash, &op.op);
    verify_sig(&op.signer_device, &bytes, &op.signature)?;
    Ok(sha256_hex(&bytes))
}

fn store_op(c: &Connection, zone: &ZoneId, op: &SignedRosterOp, hash: &str) -> AppResult<()> {
    c.execute(
        "INSERT INTO roster_ops(zone_id, seq, json, hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![zone.to_string(), op.seq as i64, serde_json::to_string(op)?, hash, now_ms()],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- zone CRUD

pub async fn create(
    State(st): State<AppState>,
    auth: Auth,
    Json(req): Json<CreateZoneReq>,
) -> AppResult<(StatusCode, Json<ZoneInfo>)> {
    check_name("name", &req.name)?;
    let g = &req.genesis;
    if g.seq != 0 || !g.prev_hash.is_empty() {
        return Err(bad("genesis must be seq 0 with empty prev_hash"));
    }
    if g.op != (RosterOp::AddMember { user_id: auth.user_id, role: ZoneRole::Owner }) {
        return Err(bad("genesis must add the creator as owner"));
    }
    if g.signer_device != auth.device_id {
        return Err(bad("genesis must be signed by the calling device"));
    }
    let (info, evs) = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let exists: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM zones WHERE id = ?1)", [req.id.to_string()], |r| r.get(0))?;
            if exists {
                return Err(conflict("zone id already exists"));
            }
            let hash = check_op(&tx, &req.id, &req.genesis)?;
            tx.execute(
                "INSERT INTO zones(id, name, created_by, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![req.id.to_string(), req.name.trim(), auth.user_id.to_string(), now_ms()],
            )?;
            tx.execute(
                "INSERT INTO zone_members(zone_id, user_id, role) VALUES (?1, ?2, 'owner')",
                params![req.id.to_string(), auth.user_id.to_string()],
            )?;
            store_op(&tx, &req.id, &req.genesis, &hash)?;
            let evs = vec![events::record(
                &tx,
                EventKind::ZoneUpdated,
                Some(req.id),
                Some(auth.user_id),
                json!({ "zone_id": req.id, "added": true, "role": "owner" }),
            )?];
            let info = zone_info(&tx, &req.id, &auth.user_id)?;
            tx.commit()?;
            Ok((info, evs))
        })
        .await?;
    st.hub.publish(evs);
    Ok((StatusCode::CREATED, Json(info)))
}

pub async fn list(State(st): State<AppState>, auth: Auth) -> AppResult<Json<Vec<ZoneInfo>>> {
    let zones = st
        .db
        .call(move |c| {
            super::user_zones(c, &auth.user_id)?.iter().map(|z| zone_info(c, z, &auth.user_id)).collect::<AppResult<Vec<_>>>()
        })
        .await?;
    Ok(Json(zones))
}

pub async fn get_one(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<Json<ZoneInfo>> {
    let zone = parse_uuid(&id)?;
    Ok(Json(st.db.call(move |c| zone_info(c, &zone, &auth.user_id)).await?))
}

pub async fn patch_settings(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Json(p): Json<ZoneSettingsPatch>,
) -> AppResult<Json<ZoneInfo>> {
    let zone = parse_uuid(&id)?;
    if let Some(n) = &p.name {
        check_name("name", n)?;
    }
    if p.expiry_days.is_some_and(|d| !(1..=365).contains(&d)) {
        return Err(bad("expiry_days must be 1..=365"));
    }
    let (info, evs) = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            require_role(&tx, &zone, &auth.user_id, ZoneRole::Owner)?;
            let z = zone.to_string();
            if let Some(n) = &p.name {
                tx.execute("UPDATE zones SET name = ?1 WHERE id = ?2", params![n.trim(), z])?;
            }
            if let Some(d) = p.expiry_days {
                tx.execute("UPDATE zones SET expiry_days = ?1 WHERE id = ?2", params![d, z])?;
            }
            if let Some(v) = p.strip_gps_default {
                tx.execute("UPDATE zones SET strip_gps_default = ?1 WHERE id = ?2", params![v, z])?;
            }
            if let Some(v) = p.auto_join_new_devices {
                tx.execute("UPDATE zones SET auto_join_new_devices = ?1 WHERE id = ?2", params![v, z])?;
            }
            let info = zone_info(&tx, &zone, &auth.user_id)?;
            let evs = vec![events::record(
                &tx,
                EventKind::ZoneUpdated,
                Some(zone),
                None,
                json!({ "zone_id": zone, "settings": info.settings }),
            )?];
            tx.commit()?;
            Ok((info, evs))
        })
        .await?;
    st.hub.publish(evs);
    Ok(Json(info))
}

pub async fn delete_zone(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<StatusCode> {
    let zone = parse_uuid(&id)?;
    let evs = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            require_role(&tx, &zone, &auth.user_id, ZoneRole::Owner)?;
            let members = zone_member_ids(&tx, &zone)?;
            let z = zone.to_string();
            for table in ["zone_members", "zone_pending", "zone_devices", "roster_ops", "zone_keys", "entries", "requests", "events"] {
                tx.execute(&format!("DELETE FROM {table} WHERE zone_id = ?1"), [&z])?;
            }
            tx.execute("DELETE FROM invites WHERE zone_id = ?1 AND used_by IS NULL", [&z])?;
            tx.execute("DELETE FROM zones WHERE id = ?1", [&z])?;
            let evs = members
                .into_iter()
                .map(|u| events::record(&tx, EventKind::ZoneUpdated, Some(zone), Some(u), json!({ "zone_id": zone, "deleted": true })))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            tx.commit()?;
            Ok(evs)
        })
        .await?;
    st.hub.publish(evs);
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------- roster

#[derive(Deserialize)]
pub struct SinceQuery {
    since: Option<i64>,
}

pub async fn roster(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Query(q): Query<SinceQuery>,
) -> AppResult<Json<Vec<SignedRosterOp>>> {
    let zone = parse_uuid(&id)?;
    let ops = st
        .db
        .call(move |c| {
            require_role(c, &zone, &auth.user_id, ZoneRole::Viewer)?;
            let mut s = c.prepare("SELECT json FROM roster_ops WHERE zone_id = ?1 AND seq >= ?2 ORDER BY seq")?;
            let rows = s.query_map(params![zone.to_string(), q.since.unwrap_or(0)], |r| r.get::<_, String>(0))?;
            rows.map(|j| Ok(serde_json::from_str(&j?)?)).collect::<AppResult<Vec<SignedRosterOp>>>()
        })
        .await?;
    Ok(Json(ops))
}

fn count_owners(c: &Connection, zone: &Uuid) -> rusqlite::Result<i64> {
    c.query_row("SELECT COUNT(*) FROM zone_members WHERE zone_id = ?1 AND role = 'owner'", [zone.to_string()], |r| r.get(0))
}

/// Append an owner-signed op. The signer must be an active device of a current owner.
pub async fn append_roster(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Json(op): Json<SignedRosterOp>,
) -> AppResult<(StatusCode, Json<SignedRosterOp>)> {
    let zone = parse_uuid(&id)?;
    let evs = st
        .db
        .call({
            let op = op.clone();
            move |c| {
                let tx = c.transaction()?;
                require_role(&tx, &zone, &auth.user_id, ZoneRole::Viewer)?;
                let signer: Option<(String, String)> = tx
                    .query_row("SELECT user_id, state FROM devices WHERE id = ?1", [&op.signer_device], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()?;
                let Some((signer_user, signer_state)) = signer else {
                    return Err(forbidden("unknown signer device"));
                };
                let signer_user = Uuid::parse_str(&signer_user).map_err(|e| AppError::Internal(e.to_string()))?;
                if signer_state != DeviceState::Active.as_str() || zone_role(&tx, &zone, &signer_user)? != Some(ZoneRole::Owner) {
                    return Err(forbidden("roster ops must be signed by an active device of a zone owner"));
                }
                if op.seq == 0 {
                    return Err(bad("genesis is created with the zone"));
                }
                let hash = check_op(&tx, &zone, &op)?;
                let z = zone.to_string();
                let mut user_evs: Vec<Routed> = vec![];
                let mut payload = json!({ "seq": op.seq, "op": op.op });
                match &op.op {
                    RosterOp::AddMember { user_id, role } => {
                        let exists: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM users WHERE id = ?1 AND disabled = 0)",
                            [user_id.to_string()],
                            |r| r.get(0),
                        )?;
                        if !exists {
                            return Err(not_found("user not found"));
                        }
                        if zone_role(&tx, &zone, user_id)?.is_some() {
                            return Err(conflict("user is already a member"));
                        }
                        tx.execute(
                            "INSERT INTO zone_members(zone_id, user_id, role) VALUES (?1, ?2, ?3)",
                            params![z, user_id.to_string(), role.as_str()],
                        )?;
                        tx.execute("DELETE FROM zone_pending WHERE zone_id = ?1 AND user_id = ?2", params![z, user_id.to_string()])?;
                        // Added user first, so their live connections learn the zone before its events.
                        user_evs.push(events::record(
                            &tx,
                            EventKind::ZoneUpdated,
                            Some(zone),
                            Some(*user_id),
                            json!({ "zone_id": zone, "added": true, "role": role }),
                        )?);
                    }
                    RosterOp::RemoveMember { user_id } => {
                        let role = zone_role(&tx, &zone, user_id)?.ok_or_else(|| not_found("not a member"))?;
                        if role == ZoneRole::Owner && count_owners(&tx, &zone)? <= 1 {
                            return Err(conflict("cannot remove the last owner"));
                        }
                        tx.execute("DELETE FROM zone_members WHERE zone_id = ?1 AND user_id = ?2", params![z, user_id.to_string()])?;
                        tx.execute(
                            "UPDATE requests SET status = 'failed', detail = 'member removed', updated_at = ?1
                             WHERE zone_id = ?2 AND status NOT IN ('denied','done','failed','offline')
                               AND (requester_device IN (SELECT id FROM devices WHERE user_id = ?3)
                                 OR source_device IN (SELECT id FROM devices WHERE user_id = ?3))",
                            params![now_ms(), z, user_id.to_string()],
                        )?;
                        payload["rotate"] = json!(true);
                    }
                    RosterOp::SetRole { user_id, role } => {
                        let old = zone_role(&tx, &zone, user_id)?.ok_or_else(|| not_found("not a member"))?;
                        if old == ZoneRole::Owner && *role != ZoneRole::Owner && count_owners(&tx, &zone)? <= 1 {
                            return Err(conflict("cannot demote the last owner"));
                        }
                        tx.execute(
                            "UPDATE zone_members SET role = ?1 WHERE zone_id = ?2 AND user_id = ?3",
                            params![role.as_str(), z, user_id.to_string()],
                        )?;
                    }
                    RosterOp::AddDevice { device_id } => {
                        let d = super::device_info(&tx, device_id)?.ok_or_else(|| not_found("device not found"))?;
                        if d.state != DeviceState::Active || zone_role(&tx, &zone, &d.user_id)?.is_none() {
                            return Err(bad("device must be active and belong to a member"));
                        }
                        tx.execute(
                            "INSERT OR REPLACE INTO zone_devices(zone_id, device_id, allowed) VALUES (?1, ?2, 1)",
                            params![z, device_id],
                        )?;
                        payload["needs_key"] = json!(true);
                    }
                    RosterOp::RemoveDevice { device_id } => {
                        if super::device_info(&tx, device_id)?.is_none() {
                            return Err(not_found("device not found"));
                        }
                        tx.execute(
                            "INSERT OR REPLACE INTO zone_devices(zone_id, device_id, allowed) VALUES (?1, ?2, 0)",
                            params![z, device_id],
                        )?;
                        payload["rotate"] = json!(true);
                    }
                }
                store_op(&tx, &zone, &op, &hash)?;
                let mut evs = user_evs;
                evs.push(events::record(&tx, EventKind::RosterChanged, Some(zone), None, payload)?);
                // Removed user last, after they received the zone event above.
                if let RosterOp::RemoveMember { user_id } = &op.op {
                    evs.push(events::record(
                        &tx,
                        EventKind::ZoneUpdated,
                        Some(zone),
                        Some(*user_id),
                        json!({ "zone_id": zone, "removed": true }),
                    )?);
                }
                tx.commit()?;
                Ok(evs)
            }
        })
        .await?;
    st.hub.publish(evs);
    Ok((StatusCode::CREATED, Json(op)))
}

// ---------------------------------------------------------------- devices & keys

pub async fn devices(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<Json<Vec<ZoneDevice>>> {
    let zone = parse_uuid(&id)?;
    let presence = st.presence.clone();
    let list = st
        .db
        .call(move |c| {
            require_role(c, &zone, &auth.user_id, ZoneRole::Viewer)?;
            let epoch: u32 = c.query_row("SELECT current_epoch FROM zones WHERE id = ?1", [zone.to_string()], |r| r.get(0))?;
            let mut q = c.prepare(&format!(
                "SELECT {DEVICE_COLS} FROM devices WHERE state = 'active'
                   AND user_id IN (SELECT user_id FROM zone_members WHERE zone_id = ?1)
                   AND id NOT IN (SELECT device_id FROM zone_devices WHERE zone_id = ?1 AND allowed = 0)
                 ORDER BY created_at"
            ))?;
            let devices = q.query_map([zone.to_string()], map_device)?.collect::<rusqlite::Result<Vec<_>>>()?;
            devices
                .into_iter()
                .map(|device| {
                    let has_current_key: bool = c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM zone_keys WHERE zone_id = ?1 AND epoch = ?2 AND device_id = ?3)",
                        params![zone.to_string(), epoch, device.id],
                        |r| r.get(0),
                    )?;
                    Ok(ZoneDevice { online: presence.is_online(&device.id) && has_address(c, &device.id)?, device, has_current_key })
                })
                .collect::<AppResult<Vec<_>>>()
        })
        .await?;
    Ok(Json(list))
}

/// This device has news in its list for devices it couldn't reach (see [`WaitingReq`]).
pub async fn put_waiting(State(st): State<AppState>, auth: Auth, Path(id): Path<String>, Json(req): Json<WaitingReq>) -> AppResult<Json<WaitingResp>> {
    let zone = parse_uuid(&id)?;
    if req.devices.len() > 256 || req.devices.iter().any(|d| d.len() != 64) {
        return Err(bad("at most 256 device ids"));
    }
    let me = auth.device_id.clone();
    st.db
        .call(move |c| {
            require_role(c, &zone, &auth.user_id, ZoneRole::Viewer)?;
            require_device_in_zone(c, &zone, &auth.device_id)
        })
        .await?;
    // Noted first: whoever becomes reachable from here on is reported by `wake_waiting`.
    let online = st.presence.set_waiting(zone, &me, req.devices);
    let online = st.db.call(move |c| Ok(online.into_iter().filter(|d| has_address(c, d).unwrap_or(false)).collect())).await?;
    Ok(Json(WaitingResp { online }))
}

/// Every device (any state) of every member and of every user who signed one of this zone's
/// roster ops, with its certificate. `devices` lists only active devices, but clients need the
/// full certificate chains to verify devices certified by one that was revoked since, and ops
/// signed by such devices or by owners who left.
pub async fn signers(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<Json<Vec<DeviceInfo>>> {
    let zone = parse_uuid(&id)?;
    let list = st
        .db
        .call(move |c| {
            require_role(c, &zone, &auth.user_id, ZoneRole::Viewer)?;
            let mut q = c.prepare(&format!(
                "SELECT {DEVICE_COLS} FROM devices WHERE user_id IN (
                     SELECT d.user_id FROM roster_ops r JOIN devices d ON d.id = json_extract(r.json, '$.signer_device')
                     WHERE r.zone_id = ?1
                     UNION SELECT user_id FROM zone_members WHERE zone_id = ?1)
                 ORDER BY created_at"
            ))?;
            Ok(q.query_map([zone.to_string()], map_device)?.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(list))
}

/// Upload sealed zone keys. `epoch == current` adds envelopes for devices that lack one;
/// `epoch == current + 1` rotates (the new epoch becomes current). Existing envelopes are never
/// overwritten. Viewers cannot distribute keys.
pub async fn put_keys(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Json(req): Json<PutKeysReq>,
) -> AppResult<StatusCode> {
    let zone = parse_uuid(&id)?;
    if req.envelopes.is_empty() || req.envelopes.len() > 256 {
        return Err(bad("1..=256 envelopes per call"));
    }
    if req.envelopes.iter().any(|e| e.envelope.is_empty() || e.envelope.len() > limits::MAX_ENVELOPE) {
        return Err(bad(format!("envelopes must be 1..={} bytes", limits::MAX_ENVELOPE)));
    }
    let evs = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            require_role(&tx, &zone, &auth.user_id, ZoneRole::Member)?;
            require_device_in_zone(&tx, &zone, &auth.device_id)?;
            let current: u32 = tx.query_row("SELECT current_epoch FROM zones WHERE id = ?1", [zone.to_string()], |r| r.get(0))?;
            let any_keys: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM zone_keys WHERE zone_id = ?1)", [zone.to_string()], |r| r.get(0))?;
            let rotating = req.epoch == current + 1 && any_keys;
            if req.epoch != current && !rotating {
                return Err(conflict(format!("epoch must be {current} (add) or {} (rotate)", current + 1)));
            }
            if rotating && !req.envelopes.iter().any(|e| e.device_id == auth.device_id) {
                return Err(bad("a rotation must include an envelope for the rotating device"));
            }
            let now = now_ms();
            let mut added = 0;
            for e in &req.envelopes {
                if !device_in_zone(&tx, &zone, &e.device_id)? {
                    return Err(bad(format!("device {} is not part of the zone", &e.device_id[..8.min(e.device_id.len())])));
                }
                added += tx.execute(
                    "INSERT OR IGNORE INTO zone_keys(zone_id, epoch, device_id, envelope, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![zone.to_string(), req.epoch, e.device_id, e.envelope, now],
                )?;
            }
            if rotating {
                tx.execute("UPDATE zones SET current_epoch = ?1 WHERE id = ?2", params![req.epoch, zone.to_string()])?;
            }
            let evs = vec![events::record(
                &tx,
                EventKind::KeysUpdated,
                Some(zone),
                None,
                json!({ "epoch": req.epoch, "rotated": rotating, "devices": req.envelopes.iter().map(|e| &e.device_id).collect::<Vec<_>>(), "added": added }),
            )?];
            tx.commit()?;
            Ok(evs)
        })
        .await?;
    st.hub.publish(evs);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn my_keys(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<Json<Vec<KeyEnvelope>>> {
    let zone = parse_uuid(&id)?;
    let keys = st
        .db
        .call(move |c| {
            require_role(c, &zone, &auth.user_id, ZoneRole::Viewer)?;
            require_device_in_zone(c, &zone, &auth.device_id)?;
            let mut q = c.prepare("SELECT epoch, envelope FROM zone_keys WHERE zone_id = ?1 AND device_id = ?2 ORDER BY epoch")?;
            Ok(q.query_map(params![zone.to_string(), auth.device_id], |r| {
                Ok(KeyEnvelope { zone_id: zone, epoch: r.get(0)?, device_id: auth.device_id.clone(), envelope: r.get(1)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(keys))
}
