//! Transfer requests: the server is the rendezvous. It wakes the source device via Web Push,
//! tracks status and hands the requester's iroh address to the source. Bytes go P2P (or via the
//! iroh relay), never through this server.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use sharezone_proto::{
    CreateRequestReq, DecisionReq, DeviceAddr, EventKind, PushPayload, RequestInfo, RequestStatus, StatusReq, ZoneRole,
};
use uuid::Uuid;

use super::{parse_uuid, require_device_in_zone, require_role, uuid_at};
use crate::{
    AppState,
    auth::Auth,
    error::{AppError, AppResult, bad, conflict, forbidden, not_found},
    events::{self, Routed},
    push,
    util::now_ms,
};

const REQ_COLS: &str = "id, entry_id, zone_id, requester_device, source_device, status, detail, created_at, updated_at";

fn load(c: &Connection, id: &Uuid) -> rusqlite::Result<Option<RequestInfo>> {
    let info = c
        .query_row(&format!("SELECT {REQ_COLS} FROM requests WHERE id = ?1"), [id.to_string()], |r| {
            Ok(RequestInfo {
                id: uuid_at(r, 0)?,
                entry_id: uuid_at(r, 1)?,
                zone_id: uuid_at(r, 2)?,
                requester_device: r.get(3)?,
                source_device: r.get(4)?,
                status: RequestStatus::parse(&r.get::<_, String>(5)?).unwrap_or(RequestStatus::Failed),
                detail: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
                requester_addr: None,
            })
        })
        .optional()?;
    let Some(mut info) = info else { return Ok(None) };
    info.requester_addr = c
        .query_row("SELECT json FROM device_addrs WHERE device_id = ?1", [&info.requester_device], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|j| serde_json::from_str::<DeviceAddr>(&j).ok());
    Ok(Some(info))
}

fn device_user(c: &Connection, device: &str) -> AppResult<Uuid> {
    let u: String = c
        .query_row("SELECT user_id FROM devices WHERE id = ?1", [device], |r| r.get(0))
        .optional()?
        .ok_or_else(|| not_found("device not found"))?;
    Uuid::parse_str(&u).map_err(|e| AppError::Internal(e.to_string()))
}

/// RequestUpdated to both parties' users (once if it is the same user).
fn record_update(c: &Connection, info: &RequestInfo) -> AppResult<Vec<Routed>> {
    let src = device_user(c, &info.source_device)?;
    let req = device_user(c, &info.requester_device)?;
    let payload = serde_json::to_value(info)?;
    let mut evs = vec![events::record(c, EventKind::RequestUpdated, Some(info.zone_id), Some(src), payload.clone())?];
    if req != src {
        evs.push(events::record(c, EventKind::RequestUpdated, Some(info.zone_id), Some(req), payload)?);
    }
    Ok(evs)
}

fn set_status(c: &Connection, id: &Uuid, status: RequestStatus, detail: Option<&str>) -> AppResult<(RequestInfo, Vec<Routed>)> {
    c.execute(
        "UPDATE requests SET status = ?1, detail = ?2, updated_at = ?3 WHERE id = ?4",
        params![status.as_str(), detail, now_ms(), id.to_string()],
    )?;
    let info = load(c, id)?.ok_or_else(|| not_found("request not found"))?;
    let evs = record_update(c, &info)?;
    Ok((info, evs))
}

pub async fn create(
    State(st): State<AppState>,
    auth: Auth,
    Json(req): Json<CreateRequestReq>,
) -> AppResult<(StatusCode, Json<RequestInfo>)> {
    let id = Uuid::now_v7();
    let (info, evs) = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let row: Option<(String, String, bool, i64)> = if crate::db::stores_lists(&tx)? {
                tx.query_row(
                    "SELECT zone_id, source_device, deleted, expires_at FROM entries WHERE id = ?1",
                    [req.entry_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?
            } else {
                // Taken as given: the source checks that it lists the entry in that zone.
                req.listed.map(|l| (l.zone_id.to_string(), l.source_device, false, i64::MAX))
            };
            let (zone, source, deleted, expires_at) = row.ok_or_else(|| not_found("entry not found"))?;
            let zone = parse_uuid(&zone)?;
            require_role(&tx, &zone, &auth.user_id, ZoneRole::Viewer)?;
            if deleted || expires_at <= now_ms() {
                return Err(not_found("entry was deleted or expired"));
            }
            if source == auth.device_id {
                return Err(bad("this device is the source of the entry"));
            }
            require_device_in_zone(&tx, &zone, &auth.device_id)?;
            if !super::device_in_zone(&tx, &zone, &source)? {
                return Err(conflict("the source device is no longer part of the zone"));
            }
            let active: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM requests WHERE entry_id = ?1 AND requester_device = ?2
                   AND status NOT IN ('denied','done','failed','offline'))",
                params![req.entry_id.to_string(), auth.device_id],
                |r| r.get(0),
            )?;
            if active {
                return Err(conflict("a request for this entry is already in progress"));
            }
            let now = now_ms();
            tx.execute(
                &format!("INSERT INTO requests({REQ_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', NULL, ?6, ?6)"),
                params![id.to_string(), req.entry_id.to_string(), zone.to_string(), auth.device_id, source, now],
            )?;
            let info = load(&tx, &id)?.ok_or_else(|| not_found("request not found"))?;
            let src_user = device_user(&tx, &source)?;
            let payload = serde_json::to_value(&info)?;
            let mut evs = vec![events::record(&tx, EventKind::RequestIncoming, Some(zone), Some(src_user), payload.clone())?];
            if src_user != auth.user_id {
                evs.push(events::record(&tx, EventKind::RequestUpdated, Some(zone), Some(auth.user_id), payload)?);
            }
            tx.commit()?;
            Ok((info, evs))
        })
        .await?;
    st.hub.publish(evs);

    // Wake the source and arm the fail-fast timeout.
    let st2 = st.clone();
    let source = info.source_device.clone();
    tokio::spawn(async move {
        match push::wake(&st2, &source, &PushPayload { kind: "req".into(), id }).await {
            Ok(sent) => tracing::debug!(request = %id, sent, "wake-up"),
            Err(e) => tracing::warn!(request = %id, "wake-up failed: {e:#}"),
        }
        tokio::time::sleep(st2.cfg.ack_timeout).await;
        let res = st2
            .db
            .call(move |c| {
                let still_pending: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM requests WHERE id = ?1 AND status = 'pending')",
                    [id.to_string()],
                    |r| r.get(0),
                )?;
                if !still_pending {
                    return Ok(vec![]);
                }
                Ok(set_status(c, &id, RequestStatus::Offline, Some("source did not respond"))?.1)
            })
            .await;
        match res {
            Ok(evs) => st2.hub.publish(evs),
            Err(e) => tracing::warn!(request = %id, "timeout update failed: {e}"),
        }
    });
    Ok((StatusCode::CREATED, Json(info)))
}

#[derive(Deserialize)]
pub struct ListQuery {
    /// `incoming` (this device is the source), `outgoing` (this device requested); default both.
    role: Option<String>,
    /// Only non-final requests (default true).
    active: Option<bool>,
}

pub async fn list(State(st): State<AppState>, auth: Auth, Query(q): Query<ListQuery>) -> AppResult<Json<Vec<RequestInfo>>> {
    let cond = match q.role.as_deref() {
        Some("incoming") => "source_device = ?1",
        Some("outgoing") => "requester_device = ?1",
        None => "(source_device = ?1 OR requester_device = ?1)",
        Some(_) => return Err(bad("role must be incoming or outgoing")),
    };
    let active = if q.active.unwrap_or(true) { " AND status NOT IN ('denied','done','failed','offline')" } else { "" };
    let sql = format!("SELECT id FROM requests WHERE {cond}{active} ORDER BY created_at DESC LIMIT 200");
    let list = st
        .db
        .call(move |c| {
            let mut s = c.prepare(&sql)?;
            let ids = s.query_map([&auth.device_id], |r| uuid_at(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ids.iter().filter_map(|id| load(c, id).transpose()).collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(list))
}

/// Who is asking: the source device, the requester device, or another device of either user.
#[derive(PartialEq)]
enum Party {
    Source,
    Requester,
    Observer,
}

fn party(c: &Connection, info: &RequestInfo, auth: &Auth) -> AppResult<Party> {
    if info.source_device == auth.device_id {
        return Ok(Party::Source);
    }
    if info.requester_device == auth.device_id {
        return Ok(Party::Requester);
    }
    if device_user(c, &info.source_device)? == auth.user_id || device_user(c, &info.requester_device)? == auth.user_id {
        return Ok(Party::Observer);
    }
    Err(not_found("request not found"))
}

pub async fn get_one(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<Json<RequestInfo>> {
    let id = parse_uuid(&id)?;
    let info = st
        .db
        .call(move |c| {
            let info = load(c, &id)?.ok_or_else(|| not_found("request not found"))?;
            party(c, &info, &auth)?;
            Ok(info)
        })
        .await?;
    Ok(Json(info))
}

/// Shared shape of the transition endpoints.
async fn transition(
    st: &AppState,
    auth: Auth,
    id: &str,
    f: impl FnOnce(&RequestInfo, Party) -> AppResult<(RequestStatus, Option<String>)> + Send + 'static,
) -> AppResult<Json<RequestInfo>> {
    let id = parse_uuid(id)?;
    let (info, evs) = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let info = load(&tx, &id)?.ok_or_else(|| not_found("request not found"))?;
            let p = party(&tx, &info, &auth)?;
            if info.status.is_final() {
                return Err(conflict(format!("request is already {}", info.status.as_str())));
            }
            let (status, detail) = f(&info, p)?;
            let out = set_status(&tx, &id, status, detail.as_deref())?;
            tx.commit()?;
            Ok(out)
        })
        .await?;
    st.hub.publish(evs);
    Ok(Json(info))
}

/// Source device woke up. Response includes the requester's address.
pub async fn ack(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<Json<RequestInfo>> {
    transition(&st, auth, &id, |info, p| {
        if p != Party::Source {
            return Err(forbidden("only the source device can acknowledge"));
        }
        if info.status != RequestStatus::Pending {
            return Err(conflict("request was already acknowledged"));
        }
        Ok((RequestStatus::Acked, None))
    })
    .await
}

pub async fn decision(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Json(d): Json<DecisionReq>,
) -> AppResult<Json<RequestInfo>> {
    transition(&st, auth, &id, move |info, p| {
        if p != Party::Source {
            return Err(forbidden("only the source device can decide"));
        }
        if !matches!(info.status, RequestStatus::Pending | RequestStatus::Acked | RequestStatus::NeedsTap) {
            return Err(conflict("request was already decided"));
        }
        Ok((if d.accept { RequestStatus::Accepted } else { RequestStatus::Denied }, None))
    })
    .await
}

pub async fn status(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Json(s): Json<StatusReq>,
) -> AppResult<Json<RequestInfo>> {
    if s.detail.as_ref().is_some_and(|d| d.len() > 500) {
        return Err(bad("detail too long"));
    }
    transition(&st, auth, &id, move |info, p| {
        use RequestStatus::*;
        let from = info.status;
        let ok = match s.status {
            NeedsTap => p == Party::Source && matches!(from, Pending | Acked),
            Transferring => p != Party::Observer && matches!(from, Pending | Acked | Accepted | NeedsTap | Transferring),
            Done => p != Party::Observer && matches!(from, Acked | Accepted | Transferring),
            Failed => true, // either party (or the user's other device) may cancel
            Pending | Acked | Accepted | Denied | Offline => {
                return Err(bad("use /ack or /decision for this status"));
            }
        };
        if !ok {
            return Err(conflict(format!("cannot go from {} to {}", from.as_str(), s.status.as_str())));
        }
        Ok((s.status, s.detail))
    })
    .await
}
