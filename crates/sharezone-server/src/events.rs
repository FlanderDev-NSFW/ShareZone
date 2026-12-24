//! Event log + live fan-out. Events are stored (for catch-up by cursor) and broadcast.
//! Each event targets either a zone (all members) or a single user.

use rusqlite::Connection;
use sharezone_proto::{Event, EventKind, UserId, ZoneId};
use tokio::sync::broadcast;

use crate::util::now_ms;

#[derive(Debug, Clone)]
pub struct Routed {
    pub event: Event,
    pub user_id: Option<UserId>,
}

#[derive(Clone)]
pub struct Hub {
    tx: broadcast::Sender<Routed>,
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Hub {
    pub fn new() -> Self {
        Hub { tx: broadcast::channel(1024).0 }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Routed> {
        self.tx.subscribe()
    }
    pub fn publish(&self, events: Vec<Routed>) {
        for e in events {
            let _ = self.tx.send(e); // no subscribers is fine
        }
    }
}

/// Insert an event inside the caller's transaction; publish the returned value after commit.
pub fn record(
    c: &Connection,
    kind: EventKind,
    zone_id: Option<ZoneId>,
    user_id: Option<UserId>,
    payload: serde_json::Value,
) -> rusqlite::Result<Routed> {
    let at = now_ms();
    // Who asks whom for a file is only passed on, not written down (DESIGN.md §14).
    if matches!(kind, EventKind::RequestIncoming | EventKind::RequestUpdated) && !crate::db::stores_lists(c)? {
        return Ok(Routed { event: Event { cursor: 0, kind, zone_id, payload, at }, user_id });
    }
    let cursor: i64 = c.query_row(
        "INSERT INTO events(kind, zone_id, user_id, payload, at) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING cursor",
        rusqlite::params![
            kind.as_str(),
            zone_id.map(|z| z.to_string()),
            user_id.map(|u| u.to_string()),
            payload.to_string(),
            at
        ],
        |r| r.get(0),
    )?;
    Ok(Routed { event: Event { cursor, kind, zone_id, payload, at }, user_id })
}
