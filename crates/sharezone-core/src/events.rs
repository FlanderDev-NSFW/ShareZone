//! WebSocket event client (DESIGN.md §6.2): keeps `GET /api/v1/events` open while an app wants
//! live updates, resumes after the last handled cursor, and reconnects with backoff.
//!
//! Used while an app is visible, by the desktop app all the time (it has no push wake-up), and
//! by the requester side of a transfer.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt;
use sharezone_proto::{Event, EventKind, WsMessage};
use tokio::sync::mpsc;
use tokio_tungstenite::{
    Connector,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
};

use crate::{Core, api::tls_config, store::now_ms};

const CURSOR_KEY: &str = "events_cursor";
/// The server pings every 30 s; silence for this long means the connection is dead.
const SILENCE: Duration = Duration::from_secs(75);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// Connected. `resync`: events were missed (cursor older than the server's log), so
    /// refetch state over REST instead of relying on replay.
    Connected { resync: bool },
    Event(Event),
    /// Lost the connection (reason for logs); reconnects on its own.
    Disconnected(String),
}

/// Run the event stream until `tx` is closed (the receiver dropped). Spawn it on a runtime;
/// abort the task to stop earlier. The cursor is stored after each event is handed over.
pub async fn run(core: Arc<Core>, tx: mpsc::UnboundedSender<StreamEvent>) {
    let mut backoff = Duration::from_secs(1);
    static STREAMS: AtomicU64 = AtomicU64::new(1);
    let stream = STREAMS.fetch_add(1, Ordering::Relaxed);
    let _live = LiveGuard(core.clone(), stream);
    loop {
        if tx.is_closed() {
            return;
        }
        let started = tokio::time::Instant::now();
        let reason = match connect_once(&core, stream, &tx).await {
            Ok(()) => return, // receiver gone
            Err(e) => e,
        };
        core.swap.disconnected(stream);
        tracing::debug!("event stream: {reason}");
        if tx.send(StreamEvent::Disconnected(reason)).is_err() {
            return;
        }
        // A connection that lived a while resets the backoff.
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// The stream ends by aborting its task, too.
struct LiveGuard(Arc<Core>, u64);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.swap.disconnected(self.1);
    }
}

/// `Ok(())` only when the receiver is gone; any connection problem is an `Err` with a reason.
async fn connect_once(core: &Core, stream: u64, tx: &mpsc::UnboundedSender<StreamEvent>) -> Result<(), String> {
    let Some(token) = core.api().token() else {
        return Err("not signed in".into());
    };
    let since = core.store().get_str(CURSOR_KEY).map_err(|e| e.to_string())?.and_then(|s| s.parse::<i64>().ok());
    let mut req = core.api().events_url(since).into_client_request().map_err(|e| e.to_string())?;
    req.headers_mut()
        .insert("authorization", HeaderValue::from_str(&format!("Bearer {token}")).map_err(|e| e.to_string())?);
    let connector = Connector::Rustls(Arc::new(tls_config()));
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(20), tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(connector)))
        .await
        .map_err(|_| "connect timed out".to_string())?
        .map_err(|e| format!("connect: {e}"))?;

    let mut lists = core.swap.subscribe();
    loop {
        let next = tokio::select! {
            m = tokio::time::timeout(SILENCE, ws.next()) => m,
            zone = lists.recv() => {
                // Another device handed over its list (or is to be asked again). To the apps
                // that's what a server that stores lists would tell them.
                if let Ok(zone) = zone {
                    let event = Event { cursor: 0, kind: EventKind::EntryAdded, zone_id: Some(zone), payload: serde_json::json!({}), at: now_ms() };
                    if tx.send(StreamEvent::Event(event)).is_err() {
                        return Ok(());
                    }
                }
                continue;
            }
        };
        let msg = match next {
            Err(_) => return Err("no data from the server".into()),
            Ok(None) => return Err("closed by the server".into()),
            Ok(Some(Err(e))) => return Err(format!("read: {e}")),
            Ok(Some(Ok(m))) => m,
        };
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => return Err("closed by the server".into()),
            _ => continue, // pings are answered by tungstenite while reading
        };
        let frame: WsMessage = match serde_json::from_str(&text) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!("event stream: unreadable frame: {e}");
                continue;
            }
        };
        match frame {
            WsMessage::Hello { head, resync } => {
                // Without a cursor (or after missing events) start from the head.
                if since.is_none() || resync {
                    save_cursor(core, head);
                }
                core.swap.connected(stream);
                if tx.send(StreamEvent::Connected { resync }).is_err() {
                    return Ok(());
                }
            }
            WsMessage::Event { event } => {
                let cursor = event.cursor;
                if let (0, EventKind::EntryAdded, Some(zone)) = (cursor, event.kind, &event.zone_id) {
                    core.swap.retry(zone);
                }
                if tx.send(StreamEvent::Event(event)).is_err() {
                    return Ok(());
                }
                // 0: only passed on, no place in the log.
                if cursor > 0 {
                    save_cursor(core, cursor);
                }
            }
        }
    }
}

fn save_cursor(core: &Core, cursor: i64) {
    if let Err(e) = core.store().set(CURSOR_KEY, cursor.to_string().as_bytes()) {
        tracing::warn!("event stream: saving the cursor: {e}");
    }
}
