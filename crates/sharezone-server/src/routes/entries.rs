//! Encrypted file listings ("entries"). The server only sees opaque ciphertext plus routing data.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use sharezone_proto::{EntriesPage, Entry, EventKind, PostEntriesReq, PostEntriesResp, ZoneRole, limits};

use super::{parse_uuid, require_device_in_zone, require_role, uuid_at};
use crate::{
    AppState,
    auth::Auth,
    db::next_counter,
    error::{AppResult, bad, conflict, forbidden, not_found},
    events,
    util::now_ms,
};

pub async fn post(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Json(req): Json<PostEntriesReq>,
) -> AppResult<(StatusCode, Json<PostEntriesResp>)> {
    let zone = parse_uuid(&id)?;
    if req.entries.is_empty() || req.entries.len() > limits::MAX_ENTRIES_PER_BATCH {
        return Err(bad(format!("1..={} entries per batch", limits::MAX_ENTRIES_PER_BATCH)));
    }
    for e in &req.entries {
        if e.meta_ct.is_empty() || e.meta_ct.len() > limits::MAX_META_CT {
            return Err(bad(format!("meta_ct must be 1..={} bytes", limits::MAX_META_CT)));
        }
        if e.thumb_ct.as_ref().is_some_and(|t| t.len() > limits::MAX_THUMB_CT) {
            return Err(bad(format!("thumb_ct must be at most {} bytes", limits::MAX_THUMB_CT)));
        }
    }
    let (accepted, evs) = st
        .db
        .call(move |c| {
            if !crate::db::stores_lists(c)? {
                // Apps before 0.7 show this at the zone.
                return Err(conflict("this server no longer stores file lists: please update ShareZone on this device"));
            }
            let tx = c.transaction()?;
            require_role(&tx, &zone, &auth.user_id, ZoneRole::Member)?;
            require_device_in_zone(&tx, &zone, &auth.device_id)?;
            let (epoch, expiry_days): (u32, i64) = tx.query_row(
                "SELECT current_epoch, expiry_days FROM zones WHERE id = ?1",
                [zone.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let now = now_ms();
            let expires_at = now + expiry_days * 24 * 3600 * 1000;
            let mut evs = vec![];
            let mut accepted = 0;
            for e in req.entries {
                if e.epoch != epoch {
                    return Err(conflict(format!("stale key epoch {} (current is {epoch})", e.epoch)));
                }
                let rev = next_counter(&tx, "entry_rev")?;
                let n = tx.execute(
                    "INSERT INTO entries(id, rev, zone_id, source_device, epoch, meta_ct, thumb_ct, created_at, expires_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT(id) DO NOTHING",
                    params![e.id.to_string(), rev, zone.to_string(), auth.device_id, e.epoch, e.meta_ct, e.thumb_ct, now, expires_at],
                )?;
                if n == 0 {
                    continue; // retry of an already-posted entry
                }
                accepted += 1;
                evs.push(events::record(
                    &tx,
                    EventKind::EntryAdded,
                    Some(zone),
                    None,
                    // Not the details themselves: events outlive a deleted entry.
                    json!({
                        "id": e.id, "zone_id": zone, "source_device": auth.device_id, "epoch": e.epoch,
                        "has_thumb": e.thumb_ct.is_some(),
                        "created_at": now, "expires_at": expires_at, "seq": rev,
                    }),
                )?);
            }
            tx.commit()?;
            Ok((accepted, evs))
        })
        .await?;
    st.hub.publish(evs);
    Ok((StatusCode::CREATED, Json(PostEntriesResp { accepted })))
}

#[derive(Deserialize)]
pub struct ListQuery {
    since: Option<i64>,
    limit: Option<u32>,
    thumbs: Option<bool>,
}

/// Entries (and deletion tombstones) with `seq > since`, oldest first.
pub async fn list(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    Query(q): Query<ListQuery>,
) -> AppResult<Json<EntriesPage>> {
    let zone = parse_uuid(&id)?;
    let since = q.since.unwrap_or(0);
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let thumbs = q.thumbs.unwrap_or(true);
    let page = st
        .db
        .call(move |c| {
            require_role(c, &zone, &auth.user_id, ZoneRole::Viewer)?;
            let mut s = c.prepare(
                "SELECT id, zone_id, source_device, epoch, meta_ct, thumb_ct, created_at, expires_at, deleted, rev
                 FROM entries WHERE zone_id = ?1 AND rev > ?2 AND expires_at > ?3 ORDER BY rev LIMIT ?4",
            )?;
            let entries = s
                .query_map(params![zone.to_string(), since, now_ms(), limit], |r| {
                    Ok(Entry {
                        id: uuid_at(r, 0)?,
                        zone_id: uuid_at(r, 1)?,
                        source_device: r.get(2)?,
                        epoch: r.get(3)?,
                        meta_ct: r.get(4)?,
                        thumb_ct: if thumbs { r.get(5)? } else { None },
                        created_at: r.get(6)?,
                        expires_at: r.get(7)?,
                        deleted: r.get(8)?,
                        seq: r.get(9)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let next_cursor = entries.last().map(|e| e.seq).unwrap_or(since);
            Ok(EntriesPage { entries, next_cursor })
        })
        .await?;
    Ok(Json(page))
}

/// Propagated delete: the source user's devices or a zone owner may delete. Leaves a tombstone.
pub async fn delete_entry(
    State(st): State<AppState>,
    auth: Auth,
    Path((id, entry_id)): Path<(String, String)>,
) -> AppResult<StatusCode> {
    let zone = parse_uuid(&id)?;
    let entry = parse_uuid(&entry_id)?;
    let evs = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let role = require_role(&tx, &zone, &auth.user_id, ZoneRole::Viewer)?;
            let row: Option<(String, bool)> = tx
                .query_row(
                    "SELECT e.source_device, e.deleted FROM entries e WHERE e.id = ?1 AND e.zone_id = ?2",
                    params![entry.to_string(), zone.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (source, deleted) = row.ok_or_else(|| not_found("entry not found"))?;
            if deleted {
                return Ok(vec![]);
            }
            let source_user: Option<String> =
                tx.query_row("SELECT user_id FROM devices WHERE id = ?1", [&source], |r| r.get(0)).optional()?;
            let own = source_user.as_deref() == Some(auth.user_id.to_string().as_str());
            if !own && role != ZoneRole::Owner {
                return Err(forbidden("only the source user or a zone owner can delete an entry"));
            }
            let rev = next_counter(&tx, "entry_rev")?;
            tx.execute(
                "UPDATE entries SET deleted = 1, meta_ct = x'', thumb_ct = NULL, rev = ?1 WHERE id = ?2",
                params![rev, entry.to_string()],
            )?;
            tx.execute(
                "UPDATE requests SET status = 'failed', detail = 'entry deleted', updated_at = ?1
                 WHERE entry_id = ?2 AND status NOT IN ('denied','done','failed','offline','transferring')",
                params![now_ms(), entry.to_string()],
            )?;
            let evs = vec![events::record(
                &tx,
                EventKind::EntryDeleted,
                Some(zone),
                None,
                json!({ "id": entry, "zone_id": zone, "seq": rev }),
            )?];
            tx.commit()?;
            Ok(evs)
        })
        .await?;
    st.hub.publish(evs);
    Ok(StatusCode::NO_CONTENT)
}
