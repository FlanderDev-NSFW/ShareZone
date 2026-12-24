//! Devices handing each other their file lists directly (DESIGN.md §14), over the same iroh
//! endpoint as transfers. One QUIC stream per zone, both directions at once:
//!
//! ```text
//! D → A  Hello {v, zone, have}      have: per device, how far its list has arrived here
//! A → D  Have {have} | Refuse {reason}
//! both   Item*, End                 what the other one lacks, in order
//! both   Stored {refused}           devices whose items weren't taken
//! ```
//!
//! Framed like the control messages of [`crate::transfer`]. Both sides check that the other
//! one's iroh id is a device that the zone's verified roster admits.
//!
//! Who calls whom: a device that syncs visits every online device that lacks something from
//! its own list, and each online device once after connecting to the server and every
//! [`REVISIT`]. So whoever is online has everything, and whoever comes online gets it.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use iroh::endpoint::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use sharezone_proto::{DeviceId, ListItem, ZoneId};
use tokio::{sync::broadcast, task::JoinSet, time::Instant};

use crate::{
    Core, Transfers, ZoneView,
    lists::Have,
    transfer::{endpoint_addr, read_msg_max, timed, write_msg},
};

pub(crate) const ALPN: &[u8] = b"sharezone/list/1";
const PROTOCOL: u32 = 1;
/// An item is at most 4 + 64 KB of ciphertext, a third more as text.
const MAX_MSG: u32 = 256 * 1024;
/// Items stored in one go.
const BATCH: usize = 32;
const STEP: Duration = Duration::from_secs(20);
const CONNECT: Duration = Duration::from_secs(12);
const WHOLE: Duration = Duration::from_secs(180);
const REVISIT: Duration = Duration::from_secs(15 * 60);
/// A device that is online but couldn't be reached is tried again after this, and after twice
/// as long each further time.
const RETRY: Duration = Duration::from_secs(30);
const AT_ONCE: usize = 8;

/// What [`Core`] keeps about swapping, for as long as the process runs.
pub(crate) struct SwapState {
    transfers: Mutex<Weak<Transfers>>,
    visits: Mutex<HashMap<(ZoneId, DeviceId), Visit>>,
    /// Zones to sync: another device called and brought news, or one is to be tried again.
    changed: broadcast::Sender<ZoneId>,
    /// Which event stream is open (0: none): the server tells others that this device is online.
    live: AtomicU64,
    /// A server that doesn't store lists was seen.
    in_use: AtomicBool,
    /// This device's address isn't known to the server (any more).
    address_due: AtomicBool,
    running: AtomicUsize,
}

#[derive(Clone, Copy)]
struct Visit {
    at: Instant,
    /// Failed attempts in a row.
    failed: u32,
}

impl Visit {
    fn pause(&self) -> Duration {
        (RETRY * 2u32.pow(self.failed.clamp(1, 6) - 1)).min(REVISIT)
    }
}

impl Default for SwapState {
    fn default() -> Self {
        Self {
            transfers: Default::default(),
            visits: Default::default(),
            changed: broadcast::channel(64).0,
            live: AtomicU64::new(0),
            in_use: AtomicBool::new(false),
            address_due: AtomicBool::new(true),
            running: AtomicUsize::new(0),
        }
    }
}

impl SwapState {
    pub fn set_transfers(&self, t: &Arc<Transfers>) {
        *self.transfers.lock().unwrap() = Arc::downgrade(t);
    }

    pub fn transfers(&self) -> Option<Arc<Transfers>> {
        self.transfers.lock().unwrap().upgrade()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ZoneId> {
        self.changed.subscribe()
    }

    /// Newly connected: others may have changed meanwhile, and the server may have restarted.
    pub fn connected(&self, stream: u64) {
        self.live.store(stream, Ordering::SeqCst);
        self.visits.lock().unwrap().clear();
        self.address_due.store(true, Ordering::SeqCst);
    }

    /// Ignored if another stream has taken over since.
    pub fn disconnected(&self, stream: u64) {
        let _ = self.live.compare_exchange(stream, 0, Ordering::SeqCst, Ordering::SeqCst);
    }

    fn is_live(&self) -> bool {
        self.live.load(Ordering::SeqCst) != 0
    }

    /// The endpoint closed; the next one has another address.
    pub fn address_gone(&self) {
        self.address_due.store(true, Ordering::SeqCst);
    }

    pub fn expects_visits(&self) -> bool {
        self.is_live() && self.in_use.load(Ordering::SeqCst)
    }

    /// The server says that a device which couldn't be reached can be now.
    pub fn retry(&self, zone: &ZoneId) {
        self.visits.lock().unwrap().retain(|(z, _), v| z != zone || v.failed == 0);
    }

    fn note(self: &Arc<Self>, zone: &ZoneId, peer: &str, ok: bool) {
        let v = {
            let mut visits = self.visits.lock().unwrap();
            let v = visits.entry((*zone, peer.into())).or_insert(Visit { at: Instant::now(), failed: 0 });
            *v = Visit { at: Instant::now(), failed: if ok { 0 } else { v.failed + 1 } };
            *v
        };
        if !ok && self.is_live() {
            // Nothing else may lead to a sync by then.
            let (this, zone) = (Arc::downgrade(self), *zone);
            tokio::spawn(async move {
                tokio::time::sleep(v.pause() + Duration::from_millis(200)).await;
                if let Some(this) = this.upgrade().filter(|s| s.is_live()) {
                    let _ = this.changed.send(zone);
                }
            });
        }
    }

    fn due(&self, zone: &ZoneId, peer: &str, has_news: bool) -> bool {
        match self.visits.lock().unwrap().get(&(*zone, peer.into())) {
            None => true,
            Some(v) if v.failed > 0 => v.at.elapsed() > v.pause(),
            Some(v) => has_news || v.at.elapsed() > REVISIT,
        }
    }
}

struct Running<'a>(&'a AtomicUsize);

impl<'a> Running<'a> {
    fn new(n: &'a AtomicUsize) -> Self {
        n.fetch_add(1, Ordering::SeqCst);
        Self(n)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Serialize, Deserialize)]
struct Hello {
    v: u32,
    zone: ZoneId,
    have: Have,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Reply {
    Have { have: Have },
    Refuse { reason: String },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Msg {
    Item { item: Box<ListItem> },
    End,
    Stored { refused: BTreeSet<DeviceId> },
}

impl Transfers {
    /// If connected and the server may not know this device's address: publish it, so that others
    /// can visit. Returns whether it did.
    pub(crate) async fn publish_address(self: &Arc<Self>) -> bool {
        let state = &self.core().swap;
        state.in_use.store(true, Ordering::SeqCst);
        if !state.is_live() || !state.address_due.swap(false, Ordering::SeqCst) {
            return false;
        }
        if let Err(e) = self.go_online().await {
            state.address_due.store(true, Ordering::SeqCst);
            tracing::debug!("publishing the address: {e}");
            return false;
        }
        true
    }

    /// Visit the devices of a zone that are online and due. Returns how many items were news.
    /// Devices that can't be reached are left for later; the server wakes this one for them.
    pub(crate) async fn swap_lists(self: &Arc<Self>, view: &ZoneView) -> usize {
        let core = self.core().clone();
        let state = &core.swap;
        let _running = Running::new(&state.running);
        let (zone, me) = (view.info.id, core.device_id());
        let news_for = |d: &str| core.store().has_news_for(&zone, &me, d).unwrap_or(false);
        let others: Vec<(DeviceId, bool)> =
            view.devices.iter().filter(|d| d.admitted && d.device.device.id != me).map(|d| (d.device.device.id.clone(), d.device.online)).collect();
        let view = Arc::new(view.clone());
        let due: Vec<DeviceId> = others.iter().filter(|(d, online)| *online && state.due(&zone, d, news_for(d))).map(|(d, _)| d.clone()).collect();
        let mut news = self.visit_all(&view, &due).await;

        // Those that still lack something from this device: the server wakes it (by push) when
        // they connect.
        let lacking = || -> Vec<DeviceId> { others.iter().map(|(d, _)| d.clone()).filter(|d| news_for(d)).collect() };
        let missing = lacking();
        let key = format!("list_waiting:{zone}");
        let told_before = core.store().get(&key).ok().flatten().is_some();
        if missing.is_empty() && !told_before {
            return news;
        }
        match core.api().put_waiting(&zone, missing.clone()).await {
            Ok(online) => {
                let _ = if missing.is_empty() { core.store().remove(&key) } else { core.store().set(&key, b"1") };
                // They connected while this ran.
                let late: Vec<DeviceId> = online.into_iter().filter(|d| missing.contains(d) && !due.contains(d) && state.due(&zone, d, true)).collect();
                if !late.is_empty() {
                    news += self.visit_all(&view, &late).await;
                    if let Err(e) = core.api().put_waiting(&zone, lacking()).await {
                        tracing::debug!("telling whom this device waits for: {e}");
                    }
                }
            }
            Err(e) => tracing::debug!("telling whom this device waits for: {e}"),
        }
        news
    }

    /// After a sync in the background: nobody will call, so don't keep the network busy.
    pub(crate) async fn swap_done(&self) {
        let s = &self.core().swap;
        if s.in_use.load(Ordering::SeqCst) && s.running.load(Ordering::SeqCst) == 0 {
            self.rest().await;
        }
    }

    async fn visit_all(self: &Arc<Self>, view: &Arc<ZoneView>, peers: &[DeviceId]) -> usize {
        let mut news = 0;
        for some in peers.chunks(AT_ONCE) {
            let mut set = JoinSet::new();
            for peer in some {
                let (this, view, peer) = (self.clone(), view.clone(), peer.clone());
                set.spawn(async move {
                    let r = timed(WHOLE, "swapping lists", this.call(&view, &peer)).await;
                    this.core().swap.note(&view.info.id, &peer, r.is_ok());
                    r.unwrap_or_else(|e| {
                        tracing::debug!(peer = peer.get(..12).unwrap_or_default(), "swapping lists: {e}");
                        0
                    })
                });
            }
            while let Some(n) = set.join_next().await {
                news += n.unwrap_or(0);
            }
        }
        news
    }

    async fn call(self: &Arc<Self>, view: &ZoneView, peer: &str) -> Result<usize, String> {
        let zone = view.info.id;
        let core = self.core();
        let addr = core.api().device_addr(peer).await.map_err(|e| e.to_string())?;
        let ep = self.endpoint().await.map_err(|e| e.to_string())?;
        let conn = timed(CONNECT, "connecting", async { ep.connect(endpoint_addr(peer, &addr)?, ALPN).await.map_err(|e| format!("connecting: {e}")) }).await?;
        let r = async {
            let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
            write_msg(&mut send, &Hello { v: PROTOCOL, zone, have: core.store().list_have(&zone, peer).map_err(|e| e.to_string())? }).await?;
            match timed(STEP, "reply", read_msg_max(&mut recv, MAX_MSG)).await? {
                Reply::Have { have } => swap(core, view, peer, have, &mut send, &mut recv).await,
                Reply::Refuse { reason } => Err(format!("refused: {reason}")),
            }
        }
        .await;
        conn.close(0u32.into(), b"bye");
        r
    }

    /// Another device calls.
    pub(crate) async fn visit(self: &Arc<Self>, conn: Connection) -> Result<(), String> {
        let core = self.core().clone();
        let _running = Running::new(&core.swap.running);
        let peer = hex::encode(conn.remote_id().as_bytes());
        let news = timed(WHOLE, "swapping lists", async {
            let (mut send, mut recv) = timed(STEP, "stream", async { conn.accept_bi().await.map_err(|e| e.to_string()) }).await?;
            let hello: Hello = timed(STEP, "hello", read_msg_max(&mut recv, MAX_MSG)).await?;
            let zone = hello.zone;
            // The same answer for a zone this device doesn't know and one the caller isn't in.
            let view = match core.verify_zone(&zone).await {
                Ok((v, _)) if v.info.lists_on_devices && v.devices.iter().any(|d| d.admitted && d.device.device.id == peer) => v,
                _ => {
                    write_msg(&mut send, &Reply::Refuse { reason: "not in this zone".into() }).await?;
                    let _ = send.finish();
                    return Ok(None);
                }
            };
            if hello.v != PROTOCOL {
                write_msg(&mut send, &Reply::Refuse { reason: "unsupported protocol version".into() }).await?;
                let _ = send.finish();
                return Ok(None);
            }
            write_msg(&mut send, &Reply::Have { have: core.store().list_have(&zone, &peer).map_err(|e| e.to_string())? }).await?;
            let r = swap(&core, &view, &peer, hello.have, &mut send, &mut recv).await;
            core.swap.note(&zone, &peer, r.is_ok());
            r.map(|n| Some((zone, n)))
        })
        .await;
        // The caller closes once it has read everything.
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
        if let Some((zone, 1..)) = news? {
            core.show_lists(&zone).map_err(|e| e.to_string())?;
            let _ = core.swap.changed.send(zone);
        }
        Ok(())
    }
}

/// Both sides after the greeting. Returns how many items were news.
async fn swap(core: &Core, view: &ZoneView, peer: &str, mut theirs: Have, send: &mut SendStream, recv: &mut RecvStream) -> Result<usize, String> {
    let (zone, me) = (view.info.id, core.device_id());
    let store = core.store();
    let give = async {
        loop {
            let items = store.list_items_after(&zone, &theirs, BATCH).map_err(|e| e.to_string())?;
            if items.is_empty() {
                break;
            }
            for item in items {
                theirs.insert(item.source_device.clone(), item.seq);
                timed(STEP, "sending", write_msg(send, &Msg::Item { item: Box::new(item) })).await?;
            }
        }
        timed(STEP, "sending", write_msg(send, &Msg::End)).await?;
        Ok::<_, String>(theirs)
    };
    let take = async {
        let (mut news, mut refused, mut batch) = (0, BTreeSet::new(), Vec::with_capacity(BATCH));
        loop {
            let msg = timed(STEP, "receiving", read_msg_max(recv, MAX_MSG)).await?;
            let end = match msg {
                Msg::Item { item } => {
                    batch.push(*item);
                    false
                }
                Msg::End => true,
                Msg::Stored { .. } => return Err("unexpected message".into()),
            };
            if end || batch.len() == BATCH {
                news += core.take_list_items(&zone, view, peer, &batch, &mut refused).map_err(|e| e.to_string())?;
                batch.clear();
            }
            if end {
                return Ok((news, refused));
            }
        }
    };
    let (theirs, (news, refused)) = tokio::try_join!(give, take)?;
    write_msg(send, &Msg::Stored { refused }).await?;
    let _ = send.finish();
    match timed(STEP, "confirmation", read_msg_max(recv, MAX_MSG)).await? {
        Msg::Stored { refused } => {
            if !refused.contains(&me) {
                store.set_peer_has(&zone, peer, theirs.get(&me).copied().unwrap_or(0)).map_err(|e| e.to_string())?;
            }
        }
        _ => return Err("unexpected message".into()),
    }
    Ok(news)
}
