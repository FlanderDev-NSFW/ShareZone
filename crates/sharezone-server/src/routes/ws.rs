//! `GET /api/v1/events` — WebSocket stream of events for the caller's user and zones.
//! Replays stored events after `?since=<cursor>`, then streams live ones. Pending (unapproved)
//! devices only receive user-targeted events (e.g. their own approval).

use std::{collections::HashSet, time::Duration};

use axum::{
    extract::{
        Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use rusqlite::params;
use serde::Deserialize;
use sharezone_proto::{DeviceState, Event, EventKind, WsMessage};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use super::user_zones;
use crate::{AppState, auth::Session, events::Routed, presence};

#[derive(Deserialize)]
pub struct EventsQuery {
    since: Option<i64>,
}

pub async fn events(State(st): State<AppState>, s: Session, Query(q): Query<EventsQuery>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = run(st, s, q.since, socket).await {
            tracing::debug!("event stream closed: {e}");
        }
    })
}

struct Conn {
    st: AppState,
    s: Session,
    zones: HashSet<Uuid>,
    last: i64,
}

impl Conn {
    fn active(&self) -> bool {
        self.s.device_state == DeviceState::Active
    }

    async fn refresh(&mut self) -> anyhow::Result<()> {
        if !self.active() {
            return Ok(());
        }
        let user = self.s.user_id;
        self.zones = self.st.db.call(move |c| Ok(user_zones(c, &user)?)).await?.into_iter().collect();
        Ok(())
    }

    fn wants(&self, r: &Routed) -> bool {
        match r.user_id {
            Some(u) => u == self.s.user_id,
            None => self.active() && r.event.zone_id.is_some_and(|z| self.zones.contains(&z)),
        }
    }

    /// Stored events after `self.last` visible to this connection, in batches.
    async fn backlog(&self) -> anyhow::Result<Vec<Event>> {
        let (user, last, active) = (self.s.user_id.to_string(), self.last, self.active());
        Ok(self
            .st
            .db
            .call(move |c| {
                let mut q = c.prepare(
                    "SELECT cursor, kind, zone_id, payload, at FROM events
                     WHERE cursor > ?1 AND (user_id = ?2 OR (?3 AND user_id IS NULL AND zone_id IN
                        (SELECT zone_id FROM zone_members WHERE user_id = ?2)))
                     ORDER BY cursor LIMIT 500",
                )?;
                let rows = q
                    .query_map(params![last, user, active], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows
                    .into_iter()
                    .filter_map(|(cursor, kind, zone, payload, at)| {
                        Some(Event {
                            cursor,
                            kind: EventKind::parse(&kind)?,
                            zone_id: zone.and_then(|z| Uuid::parse_str(&z).ok()),
                            payload: serde_json::from_str(&payload).ok()?,
                            at,
                        })
                    })
                    .collect())
            })
            .await?)
    }

    /// Catch up from the stored events, then read the user's zones. In this order: an event that
    /// changes them may be part of the backlog, and the live copy of it is skipped as already sent.
    async fn replay(&mut self, socket: &mut WebSocket) -> anyhow::Result<()> {
        loop {
            let batch = self.backlog().await?;
            let n = batch.len();
            for event in batch {
                self.last = event.cursor;
                send(socket, &WsMessage::Event { event }).await?;
            }
            if n < 500 {
                return self.refresh().await;
            }
        }
    }
}

async fn send(socket: &mut WebSocket, msg: &WsMessage) -> anyhow::Result<()> {
    socket.send(Message::Text(serde_json::to_string(msg)?.into())).await?;
    Ok(())
}

async fn run(st: AppState, s: Session, since: Option<i64>, mut socket: WebSocket) -> anyhow::Result<()> {
    // Subscribe before reading the backlog so nothing falls between the two.
    let mut rx = st.hub.subscribe();
    let (head, oldest): (i64, i64) = st
        .db
        .call(|c| Ok(c.query_row("SELECT COALESCE(MAX(cursor), 0), COALESCE(MIN(cursor), 0) FROM events", [], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .await?;
    let mut conn = Conn { st: st.clone(), s, zones: HashSet::new(), last: since.unwrap_or(head) };
    let resync = since.is_some_and(|c| c + 1 < oldest);
    // Before the device hears that it's connected: what it does next relies on it.
    let _online = conn.active().then(|| {
        let (st, device) = (st.clone(), conn.s.device_id.clone());
        let online = st.presence.enter(&device);
        tokio::spawn(async move { presence::wake_waiting(&st, &device).await });
        online
    });
    send(&mut socket, &WsMessage::Hello { head, resync }).await?;
    conn.replay(&mut socket).await?;

    let mut ping = tokio::time::interval(Duration::from_secs(30));
    ping.tick().await;
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Ok(r) => {
                    let live_only = r.event.cursor == 0;
                    if !live_only && r.event.cursor <= conn.last {
                        continue;
                    }
                    if r.user_id == Some(conn.s.user_id) && matches!(r.event.kind, EventKind::ZoneUpdated | EventKind::DeviceChanged) {
                        conn.refresh().await?;
                    }
                    if conn.wants(&r) {
                        if !live_only {
                            conn.last = r.event.cursor;
                        }
                        send(&mut socket, &WsMessage::Event { event: r.event }).await?;
                    }
                }
                Err(RecvError::Lagged(_)) => conn.replay(&mut socket).await?,
                Err(RecvError::Closed) => break,
            },
            incoming = socket.recv() => match incoming {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                Some(Ok(_)) => {}
            },
            _ = ping.tick() => {
                let th = conn.s.token_hash.clone();
                let valid = st.db.call(move |c| Ok(crate::auth::session_still_valid(c, &th)?)).await?;
                if !valid {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                conn.refresh().await?;
                socket.send(Message::Ping(Vec::new().into())).await?;
            }
        }
    }
    Ok(())
}
