//! File transfers (DESIGN.md §6.3, §6.4): an iroh endpoint keyed by the device key, the
//! requester and source sides of the request flow, request policies, resume and progress.
//!
//! The source dials the requester (the requester is online by definition). One QUIC stream per
//! file, framed as:
//!
//! ```text
//! S → R  Hello  {v, request_id}
//! R → S  Reply  {t: ready, offset} | {t: refuse, reason}
//! S → R  Header {size}, then the raw bytes from `offset`; S finishes the stream
//! R → S  Outcome {ok, detail}   (after R checked the BLAKE3 of the whole file)
//! ```
//!
//! Control messages are a u32 big-endian length plus JSON. Both sides check that the peer's
//! iroh id (its Ed25519 device key) is the device the server named in the request, and the
//! source only serves devices that its verified roster admits to the entry's zone.
//!
//! Platform hooks: [`FileOpener`] opens a local file by the URI the index stored (a path on
//! the desktop, a content URI on Android); received files land in [`TransferConfig::download_dir`].

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use iroh::{
    Endpoint, SecretKey,
    endpoint::{Connection, Incoming, RecvStream, SendStream},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sharezone_proto::{EntryId, Event, EventKind, ListedAt, RequestId, RequestInfo, RequestStatus, ZoneId};
use tokio::sync::{Notify, oneshot, watch};

use crate::{
    Core, CoreError, CoreResult, EntryMeta,
    api::ApiError,
    net::{self, endpoint_addr, read_msg_max, timed, write_msg},
    store::{LocalFile, now_ms},
};

pub const ALPN: &[u8] = b"sharezone/xfer/1";
const PROTOCOL: u32 = 1;
const MAX_CONTROL: u32 = 16 * 1024;
/// How long a download may sit without any sign of life (status change or bytes).
const STALL: Duration = Duration::from_secs(180);
/// Finished transfers stay in [`Transfers::list`] this long.
const KEEP_FINISHED_MS: i64 = 10 * 60 * 1000;

fn err(m: impl Into<String>) -> CoreError {
    CoreError::State(m.into())
}

// ---------------------------------------------------------------- platform hooks and settings

/// Opens an indexed file for reading. Errors are strings because they cross the FFI boundary.
pub trait FileOpener: Send + Sync {
    fn open(&self, uri: &str) -> Result<std::fs::File, String>;

    /// Hash the file before sending it. Files shared by path can be edited in place after they
    /// were indexed; then the send fails with "the file changed" instead of sending other bytes.
    fn verify_before_send(&self) -> bool {
        false
    }
}

/// The URI is a filesystem path (desktop, and Android's share-sheet copies).
pub struct PathOpener;

impl FileOpener for PathOpener {
    fn open(&self, uri: &str) -> Result<std::fs::File, String> {
        std::fs::File::open(uri).map_err(|e| e.kind().to_string())
    }

    fn verify_before_send(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone)]
pub struct TransferConfig {
    /// iroh relay (the ShareZone server's origin; Caddy routes `/relay` to it). `None` = direct
    /// connections only, for tests; the loopback address is then advertised as well.
    pub relay_url: Option<String>,
    /// Where received files are saved. Unfinished ones wait in a hidden `.sharezone-partial`
    /// folder inside it, so a later request resumes them.
    pub download_dir: PathBuf,
}

/// Who may get files without asking (DESIGN.md §2 "Request policy").
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestPolicy {
    /// The user's own devices get files without a prompt; other users' requests ask. Default.
    OwnAuto,
    AlwaysAsk,
    AlwaysAuto,
}

impl RequestPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OwnAuto => "own_auto",
            Self::AlwaysAsk => "always_ask",
            Self::AlwaysAuto => "always_auto",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "own_auto" => Self::OwnAuto,
            "always_ask" => Self::AlwaysAsk,
            "always_auto" => Self::AlwaysAuto,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferPrefs {
    pub policy: RequestPolicy,
    /// Don't send while on a metered network.
    pub wifi_only: bool,
    /// Don't send while the battery is low.
    pub pause_on_low_battery: bool,
    /// Remove GPS data from JPEG photos shared from now on (see [`crate::gps`]).
    pub strip_gps: bool,
}

impl Default for TransferPrefs {
    fn default() -> Self {
        Self { policy: RequestPolicy::OwnAuto, wifi_only: false, pause_on_low_battery: true, strip_gps: false }
    }
}

/// The source device's situation when a request arrives (the platform knows it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Conditions {
    pub metered: bool,
    pub low_battery: bool,
}

mod kv {
    pub const POLICY: &str = "transfer.policy";
    pub const WIFI_ONLY: &str = "transfer.wifi_only";
    pub const LOW_BATTERY: &str = "transfer.pause_low_battery";
}

// ---------------------------------------------------------------- progress

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// This device asked for the file.
    Receive,
    /// This device is the source.
    Send,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Receive: waiting for the other device to answer.
    Requesting,
    /// Waiting for something outside this device, e.g. a tap on the other device.
    Waiting(String),
    /// Send: the user decides whether to send (see [`Transfers::decide`]).
    Ask,
    Transferring,
    /// Receive: saved at `path`. Send: delivered.
    Done { path: Option<String> },
    Failed(String),
}

impl Phase {
    pub fn is_final(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::Failed(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub request_id: RequestId,
    pub zone_id: ZoneId,
    pub entry_id: EntryId,
    pub name: String,
    pub direction: Direction,
    /// The other side: "device" for the user's own, "user (device)" for others; may be empty.
    pub peer: String,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServeOutcome {
    /// Delivered and confirmed by the requester.
    Sent,
    /// The policy wants the user's decision; the transfer shows [`Phase::Ask`].
    NeedsDecision,
    /// Not sent (declined, policy, problem); the request was closed with this reason.
    NotSent(String),
    /// Nothing to do: already final, or being served by another call.
    Skipped,
}

// ---------------------------------------------------------------- wire format

#[derive(Serialize, Deserialize)]
struct Hello {
    v: u32,
    request_id: RequestId,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Reply {
    Ready { offset: u64 },
    Refuse { reason: String },
}

#[derive(Serialize, Deserialize)]
struct Header {
    size: u64,
}

#[derive(Serialize, Deserialize)]
struct Outcome {
    ok: bool,
    detail: Option<String>,
}

async fn read_msg<T: DeserializeOwned>(r: &mut RecvStream) -> Result<T, String> {
    read_msg_max(r, MAX_CONTROL).await
}

// ---------------------------------------------------------------- the engine

struct PendingDownload {
    zone: ZoneId,
    entry: EntryId,
    meta: EntryMeta,
    source_device: String,
    wake: Notify,
    receiving: AtomicBool,
    result: Mutex<Option<oneshot::Sender<Result<PathBuf, String>>>>,
}

impl PendingDownload {
    fn finish(&self, r: Result<PathBuf, String>) {
        if let Some(tx) = self.result.lock().unwrap().take() {
            let _ = tx.send(r);
        }
    }
}

pub struct Transfers {
    core: Arc<Core>,
    cfg: TransferConfig,
    opener: Arc<dyn FileOpener>,
    ep: tokio::sync::Mutex<Option<Endpoint>>,
    republishing: AtomicBool,
    downloads: Mutex<HashMap<RequestId, Arc<PendingDownload>>>,
    serving: Mutex<HashSet<RequestId>>,
    cancelled: Mutex<HashSet<RequestId>>,
    list: Mutex<BTreeMap<RequestId, Transfer>>,
    changed: watch::Sender<u64>,
}

impl Transfers {
    pub fn new(core: Arc<Core>, cfg: TransferConfig, opener: Arc<dyn FileOpener>) -> Arc<Self> {
        let this = Arc::new(Self {
            core,
            cfg,
            opener,
            ep: Default::default(),
            republishing: AtomicBool::new(false),
            downloads: Default::default(),
            serving: Default::default(),
            cancelled: Default::default(),
            list: Default::default(),
            changed: watch::channel(0).0,
        });
        this.core.swap.set_transfers(&this);
        this
    }

    pub fn core(&self) -> &Arc<Core> {
        &self.core
    }

    pub fn download_dir(&self) -> &Path {
        &self.cfg.download_dir
    }

    // ------------------------------------------------------------ settings

    pub fn prefs(&self) -> CoreResult<TransferPrefs> {
        let s = self.core.store();
        let d = TransferPrefs::default();
        let flag = |k: &str, def: bool| -> CoreResult<bool> { Ok(s.get_str(k)?.map(|v| v == "1").unwrap_or(def)) };
        Ok(TransferPrefs {
            policy: s.get_str(kv::POLICY)?.and_then(|p| RequestPolicy::parse(&p)).unwrap_or(d.policy),
            wifi_only: flag(kv::WIFI_ONLY, d.wifi_only)?,
            pause_on_low_battery: flag(kv::LOW_BATTERY, d.pause_on_low_battery)?,
            strip_gps: flag(crate::gps::PREF_KEY, d.strip_gps)?,
        })
    }

    pub fn set_prefs(&self, p: TransferPrefs) -> CoreResult<()> {
        let s = self.core.store();
        let b = |v: bool| if v { b"1" } else { b"0" };
        s.set(kv::POLICY, p.policy.as_str().as_bytes())?;
        s.set(kv::WIFI_ONLY, b(p.wifi_only))?;
        s.set(kv::LOW_BATTERY, b(p.pause_on_low_battery))?;
        s.set(crate::gps::PREF_KEY, b(p.strip_gps))?;
        Ok(())
    }

    // ------------------------------------------------------------ progress

    /// Current and recently finished transfers, newest first.
    pub fn list(&self) -> Vec<Transfer> {
        let mut v: Vec<Transfer> = self.list.lock().unwrap().values().cloned().collect();
        v.sort_by(|a, b| b.request_id.cmp(&a.request_id));
        v
    }

    /// Changes whenever [`Transfers::list`] does.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn put(&self, t: Transfer) {
        let mut l = self.list.lock().unwrap();
        let now = now_ms();
        l.retain(|_, x| !x.phase.is_final() || now - x.updated_at < KEEP_FINISHED_MS);
        l.insert(t.request_id, t);
        drop(l);
        self.changed.send_modify(|g| *g += 1);
    }

    fn update(&self, id: &RequestId, f: impl FnOnce(&mut Transfer)) {
        let mut l = self.list.lock().unwrap();
        let Some(t) = l.get_mut(id) else { return };
        f(t);
        t.updated_at = now_ms();
        drop(l);
        self.changed.send_modify(|g| *g += 1);
    }

    fn phase(&self, id: &RequestId, p: Phase) {
        self.update(id, |t| t.phase = p);
    }

    fn watch<'a>(&'a self, id: &'a RequestId) -> impl net::Watch + 'a {
        struct W<'a>(&'a Transfers, &'a RequestId);
        impl net::Watch for W<'_> {
            fn moved(&self, done: u64) {
                self.0.update(self.1, |t| t.done = done);
            }
            fn cancelled(&self) -> bool {
                self.0.is_cancelled(self.1)
            }
        }
        W(self, id)
    }

    fn is_cancelled(&self, id: &RequestId) -> bool {
        self.cancelled.lock().unwrap().contains(id)
    }

    // ------------------------------------------------------------ endpoint

    pub(crate) async fn endpoint(self: &Arc<Self>) -> CoreResult<Endpoint> {
        let mut g = self.ep.lock().await;
        if let Some(e) = g.as_ref().filter(|e| !e.is_closed()) {
            return Ok(e.clone());
        }
        let sk = SecretKey::from_bytes(&self.core.device_key().seed());
        let ep = net::bind(sk, self.cfg.relay_url.as_deref(), true, &[ALPN, crate::swap::ALPN]).await.map_err(err)?;
        tokio::spawn(accept_loop(Arc::downgrade(self), ep.clone()));
        *g = Some(ep.clone());
        Ok(ep)
    }

    /// Bind the endpoint and publish this device's address to the server, so a source can dial
    /// it. Publishes again once the relay is connected and the network report is in.
    pub async fn go_online(self: &Arc<Self>) -> CoreResult<()> {
        let ep = self.endpoint().await?;
        self.core.api().put_addr(&net::advertised(&ep, self.cfg.relay_url.as_deref())).await?;
        if !self.republishing.swap(true, Ordering::SeqCst) {
            let this = Arc::downgrade(self);
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(15), ep.online()).await;
                if let Some(this) = this.upgrade() {
                    if let Err(e) = this.core.api().put_addr(&net::advertised(&ep, this.cfg.relay_url.as_deref())).await {
                        tracing::debug!("republishing the address: {e}");
                    }
                    this.republishing.store(false, Ordering::SeqCst);
                }
            });
        }
        Ok(())
    }

    /// Nothing to do for now (e.g. when an Android service stops): close the endpoint, unless
    /// transfers run or others may want to hand over their lists (DESIGN.md §14).
    pub async fn rest(&self) {
        if !self.core.swap.expects_visits() && self.is_idle() {
            self.shutdown().await;
        }
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.downloads.lock().unwrap().is_empty() && self.serving.lock().unwrap().is_empty()
    }

    /// Close the endpoint in any case (exit, suspend). It is bound again on demand.
    pub async fn shutdown(&self) {
        self.core.swap.address_gone();
        if let Some(ep) = self.ep.lock().await.take() {
            ep.close().await;
        }
    }

    // ------------------------------------------------------------ events

    /// Feed an event from [`crate::events`]. Returns a request this device should serve
    /// ([`Transfers::serve`]); it is the caller's choice when (Android serves from a service).
    pub fn on_event(&self, ev: &Event) -> Option<RequestId> {
        if !matches!(ev.kind, EventKind::RequestIncoming | EventKind::RequestUpdated) {
            return None;
        }
        let info: RequestInfo = serde_json::from_value(ev.payload.clone()).ok()?;
        if let Some(p) = self.downloads.lock().unwrap().get(&info.id) {
            p.wake.notify_one();
        }
        let me = self.core.device_id();
        if info.source_device == me && info.status == RequestStatus::Failed && self.serving.lock().unwrap().contains(&info.id) {
            // The requester gave up: stop sending.
            self.cancelled.lock().unwrap().insert(info.id);
        }
        (ev.kind == EventKind::RequestIncoming && info.source_device == me && !info.status.is_final()).then_some(info.id)
    }

    /// Open requests for this device as the source (e.g. at start, after being offline).
    pub async fn incoming_requests(&self) -> CoreResult<Vec<RequestId>> {
        let me = self.core.device_id();
        Ok(self.core.api().requests(Some("incoming"), true).await?.into_iter().filter(|r| r.source_device == me).map(|r| r.id).collect())
    }

    /// Stop a transfer from this side; the other side sees `failed`.
    pub async fn cancel(&self, id: &RequestId) -> CoreResult<()> {
        self.cancelled.lock().unwrap().insert(*id);
        let pending = self.downloads.lock().unwrap().get(id).cloned();
        if let Some(p) = pending {
            p.finish(Err("cancelled".into()));
        }
        self.phase(id, Phase::Failed("cancelled".into()));
        close_request(&self.core, id, "cancelled").await;
        Ok(())
    }

    /// The source's OS wouldn't start the transfer in the background; it posted a "tap to
    /// share" notification instead (Android, DESIGN.md §6.3). The requester shows that it waits.
    pub async fn mark_needs_tap(&self, id: &RequestId) -> CoreResult<()> {
        let info = self.core.api().request(id).await?;
        if info.status == RequestStatus::Pending {
            self.core.api().ack_request(id).await?;
        }
        self.core.api().request_status(id, RequestStatus::NeedsTap, None).await?;
        Ok(())
    }

    // ------------------------------------------------------------ receiving

    /// Ask the source of an entry for the file and wait until it is saved. Progress shows in
    /// [`Transfers::list`]. An earlier interrupted download of the same entry resumes.
    pub async fn download(self: &Arc<Self>, zone: &ZoneId, entry: &EntryId) -> CoreResult<PathBuf> {
        let cached = self.core.store().remote_entry(zone, entry)?.ok_or_else(|| err("unknown entry"))?;
        let meta = cached.meta.clone().ok_or_else(|| err("this entry can't be read on this device"))?;
        if cached.source_device == self.core.device_id() {
            return Err(err("this device is the entry's source"));
        }
        self.go_online().await?;
        self.core.store().record_pull_attempt(entry)?;
        let listed = || ListedAt { zone_id: *zone, source_device: cached.source_device.clone() };
        let info = match self.core.api().create_request(entry, listed()).await {
            Err(ApiError::Http { status: 409, .. }) => {
                // A request from an earlier run is still open: close it and ask again.
                let me = self.core.device_id();
                for r in self.core.api().requests(Some("outgoing"), true).await? {
                    if r.entry_id == *entry && r.requester_device == me {
                        close_request(&self.core, &r.id, "superseded").await;
                    }
                }
                self.core.api().create_request(entry, listed()).await?
            }
            r => r?,
        };
        let id = info.id;
        let (tx, rx) = oneshot::channel();
        let p = Arc::new(PendingDownload {
            zone: *zone,
            entry: *entry,
            meta: meta.clone(),
            source_device: cached.source_device.clone(),
            wake: Notify::new(),
            receiving: AtomicBool::new(false),
            result: Mutex::new(Some(tx)),
        });
        self.downloads.lock().unwrap().insert(id, p.clone());
        let partial = self.partial_path(entry);
        let done = tokio::fs::metadata(&partial).await.map(|m| m.len()).unwrap_or(0).min(meta.size);
        self.put(Transfer {
            request_id: id,
            zone_id: *zone,
            entry_id: *entry,
            name: meta.name.clone(),
            direction: Direction::Receive,
            peer: self.device_name(zone, &cached.source_device).await,
            phase: Phase::Requesting,
            done,
            total: meta.size,
            updated_at: now_ms(),
        });

        let res = self.wait_download(&id, &p, rx).await;
        self.downloads.lock().unwrap().remove(&id);
        self.cancelled.lock().unwrap().remove(&id);
        match res {
            Ok(path) => {
                self.phase(&id, Phase::Done { path: Some(path.to_string_lossy().into_owned()) });
                Ok(path)
            }
            Err(e) => {
                self.phase(&id, Phase::Failed(e.clone()));
                close_request(&self.core, &id, &e).await;
                Err(err(e))
            }
        }
    }

    async fn wait_download(&self, id: &RequestId, p: &PendingDownload, mut rx: oneshot::Receiver<Result<PathBuf, String>>) -> Result<PathBuf, String> {
        let mut last_status = RequestStatus::Pending;
        let mut last_life = tokio::time::Instant::now();
        loop {
            tokio::select! {
                r = &mut rx => return r.unwrap_or_else(|_| Err("cancelled".into())),
                _ = p.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            }
            if p.receiving.load(Ordering::SeqCst) {
                // The connection handler finishes it (it has its own timeouts).
                last_life = tokio::time::Instant::now();
                continue;
            }
            let info = match self.core.api().request(id).await {
                Ok(i) => i,
                Err(e) => {
                    tracing::debug!("request status: {e}");
                    if last_life.elapsed() > STALL {
                        return Err("lost contact with the server".into());
                    }
                    continue;
                }
            };
            if info.status != last_status {
                last_status = info.status;
                last_life = tokio::time::Instant::now();
            }
            match info.status {
                RequestStatus::Offline => return Err("the other device didn't answer (it may be offline)".into()),
                RequestStatus::Denied => return Err("declined on the other device".into()),
                RequestStatus::Failed => return Err(info.detail.unwrap_or_else(|| "the other device couldn't send it".into())),
                RequestStatus::NeedsTap => self.phase(id, Phase::Waiting("waiting for a tap on the other device".into())),
                RequestStatus::Acked => self.phase(id, Phase::Waiting("the other device is checking the request".into())),
                RequestStatus::Accepted | RequestStatus::Transferring => self.phase(id, Phase::Waiting("connecting".into())),
                RequestStatus::Pending | RequestStatus::Done => {}
            }
            if last_life.elapsed() > STALL {
                return Err("timed out waiting for the other device".into());
            }
        }
    }

    fn partial_path(&self, entry: &EntryId) -> PathBuf {
        self.cfg.download_dir.join(".sharezone-partial").join(format!("{entry}.part"))
    }

    async fn device_name(&self, zone: &ZoneId, device: &str) -> String {
        match self.core.api().zone_devices(zone).await {
            Ok(ds) => ds.into_iter().find(|d| d.device.id == device).map(|d| d.device.name).unwrap_or_default(),
            Err(_) => String::new(),
        }
    }

    async fn handle_conn(self: Arc<Self>, incoming: Incoming) -> Result<(), String> {
        let conn = incoming.await.map_err(|e| format!("incoming connection: {e}"))?;
        if conn.alpn() == crate::swap::ALPN {
            return self.visit(conn).await;
        }
        let remote = hex::encode(conn.remote_id().as_bytes());
        let (mut send, mut recv) = timed(Duration::from_secs(20), "stream", async { conn.accept_bi().await.map_err(|e| e.to_string()) }).await?;
        let hello: Hello = timed(Duration::from_secs(20), "hello", read_msg(&mut recv)).await?;
        let pending = self.downloads.lock().unwrap().get(&hello.request_id).cloned();
        let refuse = |reason: &str| Reply::Refuse { reason: reason.into() };
        let p = match pending {
            _ if hello.v != PROTOCOL => return write_msg(&mut send, &refuse("unsupported protocol version")).await,
            None => return write_msg(&mut send, &refuse("no such download")).await,
            Some(p) if p.source_device != remote => {
                tracing::warn!(request = %hello.request_id, "a device other than the entry's source tried to send it");
                return write_msg(&mut send, &refuse("wrong device")).await;
            }
            Some(p) => p,
        };
        if p.receiving.swap(true, Ordering::SeqCst) {
            return write_msg(&mut send, &refuse("already receiving")).await;
        }
        let id = hello.request_id;
        self.phase(&id, Phase::Transferring);
        let res = self.receive(&id, &p, &mut send, &mut recv).await;
        let out = Outcome { ok: res.is_ok(), detail: res.as_ref().err().cloned() };
        let _ = write_msg(&mut send, &out).await;
        let _ = send.finish();
        // Let the source read the outcome; it closes the connection.
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
        if res.is_ok() {
            if let Err(e) = self.core.api().request_status(&id, RequestStatus::Done, None).await {
                tracing::debug!("marking the request done: {e}");
            }
        }
        p.receiving.store(false, Ordering::SeqCst);
        p.finish(res);
        Ok(())
    }

    async fn receive(&self, id: &RequestId, p: &PendingDownload, send: &mut SendStream, recv: &mut RecvStream) -> Result<PathBuf, String> {
        let partial = self.partial_path(&p.entry);
        let offset = net::resume_at(&partial, p.meta.size).await;
        write_msg(send, &Reply::Ready { offset }).await?;
        let header: Header = timed(Duration::from_secs(60), "header", read_msg(recv)).await?;
        if header.size != p.meta.size {
            return Err("the file's size differs from its listing".into());
        }
        net::receive(recv, &partial, offset, p.meta.size, &p.meta.blake3, &self.watch(id)).await?;
        let target = net::keep(&partial, &self.cfg.download_dir, &p.meta.name).await?;
        self.core.store().record_download(&p.zone, &p.entry, &target.to_string_lossy()).map_err(|e| e.to_string())?;
        Ok(target)
    }

    // ------------------------------------------------------------ sending

    /// Handle a request for which this device is the source: acknowledge it, check the
    /// requester and the policy, and send the file. A request that needs the user's decision
    /// returns [`ServeOutcome::NeedsDecision`]; answer it with [`Transfers::decide`].
    pub async fn serve(self: &Arc<Self>, id: &RequestId, cond: Conditions) -> CoreResult<ServeOutcome> {
        self.guarded(id, cond, None).await
    }

    /// The user's answer to a request that showed [`Phase::Ask`].
    pub async fn decide(self: &Arc<Self>, id: &RequestId, accept: bool, cond: Conditions) -> CoreResult<ServeOutcome> {
        self.guarded(id, cond, Some(accept)).await
    }

    async fn guarded(self: &Arc<Self>, id: &RequestId, cond: Conditions, decision: Option<bool>) -> CoreResult<ServeOutcome> {
        if !self.serving.lock().unwrap().insert(*id) {
            return Ok(ServeOutcome::Skipped);
        }
        let r = self.serve_inner(id, cond, decision).await;
        self.serving.lock().unwrap().remove(id);
        self.cancelled.lock().unwrap().remove(id);
        if let Err(e) = &r {
            self.phase(id, Phase::Failed(e.to_string()));
        }
        r
    }

    async fn serve_inner(self: &Arc<Self>, id: &RequestId, cond: Conditions, decision: Option<bool>) -> CoreResult<ServeOutcome> {
        let api = self.core.api();
        let mut info = api.request(id).await?;
        if info.source_device != self.core.device_id() {
            return Err(err("this device isn't the source of that request"));
        }
        if info.status.is_final() {
            return Ok(ServeOutcome::Skipped);
        }
        if info.status == RequestStatus::Pending {
            info = match api.ack_request(id).await {
                Ok(i) => i,
                Err(ApiError::Http { status: 409, .. }) => api.request(id).await?,
                Err(e) => return Err(e.into()),
            };
        }

        // Only as shared in this zone: the zone and entry in a request come from others.
        let mut local: Option<LocalFile> = self.core.store().shared_file(&info.zone_id, &info.entry_id)?;
        let (view, _) = self.core.verify_zone(&info.zone_id).await?;
        // Expired and removed entries: a server that stores lists checks that itself.
        if view.info.lists_on_devices && !self.core.store().lists_own(&info.zone_id, &info.entry_id, &self.core.device_id())? {
            local = None;
        }
        let requester = view.devices.iter().find(|d| d.device.device.id == info.requester_device).filter(|d| d.admitted);
        let me = self.core.user_id()?;
        let (own, peer) = match requester {
            Some(d) => {
                let user = d.device.device.user_id;
                let own = Some(user) == me;
                let name = &d.device.device.name;
                let peer = if own {
                    name.clone()
                } else {
                    let who = view.info.members.iter().find(|m| m.user_id == user).map(|m| m.username.clone()).unwrap_or_default();
                    format!("{who} ({name})")
                };
                (own, peer)
            }
            None => (false, String::new()),
        };
        let size = local.as_ref().map(|l| l.file.size).unwrap_or(0);
        let name = local.as_ref().map(|l| l.file.name.clone()).unwrap_or_default();
        let known = self.list.lock().unwrap().contains_key(id);
        if !known {
            self.put(Transfer {
                request_id: *id,
                zone_id: info.zone_id,
                entry_id: info.entry_id,
                name,
                direction: Direction::Send,
                peer,
                phase: Phase::Waiting("checking the request".into()),
                done: 0,
                total: size,
                updated_at: now_ms(),
            });
        }

        let refuse = |reason: &'static str| async move {
            close_request(&self.core, id, reason).await;
            self.phase(id, Phase::Failed(reason.into()));
            Ok::<_, CoreError>(ServeOutcome::NotSent(reason.into()))
        };
        if requester.is_none() {
            tracing::warn!(request = %id, "request from a device this zone's verified roster doesn't admit");
            return refuse("the requesting device isn't verified in this zone").await;
        }
        let Some(local) = local.filter(|l| !l.deleted) else {
            return refuse("the file is no longer on the other device").await;
        };
        let prefs = self.prefs()?;
        if prefs.wifi_only && cond.metered {
            return refuse("the other device only sends files on Wi-Fi").await;
        }
        if prefs.pause_on_low_battery && cond.low_battery {
            return refuse("the other device's battery is low").await;
        }
        let accept = match decision {
            Some(a) => a,
            None if info.status == RequestStatus::Accepted => true,
            None => match prefs.policy {
                RequestPolicy::AlwaysAuto => true,
                RequestPolicy::OwnAuto if own => true,
                _ => {
                    self.phase(id, Phase::Ask);
                    return Ok(ServeOutcome::NeedsDecision);
                }
            },
        };
        if !accept {
            api.decide_request(id, false).await?;
            self.phase(id, Phase::Failed("declined".into()));
            return Ok(ServeOutcome::NotSent("declined".into()));
        }
        if !self.unchanged(&local).await {
            return refuse("the file changed on the other device since it was shared").await;
        }
        if info.status != RequestStatus::Accepted {
            api.decide_request(id, true).await?;
        }
        api.request_status(id, RequestStatus::Transferring, None).await?;
        self.phase(id, Phase::Transferring);
        match self.send_file(&info, &local).await {
            Ok(()) => {
                self.phase(id, Phase::Done { path: None });
                Ok(ServeOutcome::Sent)
            }
            Err(e) => {
                close_request(&self.core, id, &e).await;
                self.phase(id, Phase::Failed(e.clone()));
                Ok(ServeOutcome::NotSent(e))
            }
        }
    }

    /// For openers that ask for it (files shared by path): is the file still what was indexed?
    /// Unreadable files count as unchanged here; opening them fails with its own reason later.
    async fn unchanged(&self, local: &LocalFile) -> bool {
        let (true, Some(want)) = (self.opener.verify_before_send(), local.hash) else { return true };
        let (opener, uri, size, stripped) = (self.opener.clone(), local.file.uri.clone(), local.file.size, local.gps_stripped);
        tokio::task::spawn_blocking(move || {
            let Ok(f) = opener.open(&uri) else { return true };
            let hashed = if stripped { crate::gps::hash_stripped(std::io::BufReader::new(f)) } else { sharezone_crypto::hash::blake3_reader(std::io::BufReader::new(f)) };
            match hashed {
                Ok((got, len)) => got == want && len == size,
                Err(_) => true,
            }
        })
        .await
        .unwrap_or(true)
    }

    async fn send_file(self: &Arc<Self>, info: &RequestInfo, local: &LocalFile) -> Result<(), String> {
        let id = info.id;
        let addr = info.requester_addr.clone().ok_or("the requesting device has no address")?;
        let target = endpoint_addr(&info.requester_device, &addr)?;
        let ep = self.endpoint().await.map_err(|e| e.to_string())?;
        let conn: Connection = timed(Duration::from_secs(45), "connecting", async { ep.connect(target, ALPN).await.map_err(|e| format!("connecting: {e}")) }).await?;
        let res = self.stream_file(&id, &conn, local).await;
        conn.close(0u32.into(), b"bye");
        res
    }

    async fn stream_file(&self, id: &RequestId, conn: &Connection, local: &LocalFile) -> Result<(), String> {
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
        write_msg(&mut send, &Hello { v: PROTOCOL, request_id: *id }).await?;
        let offset = match timed(Duration::from_secs(30), "reply", read_msg::<Reply>(&mut recv)).await? {
            Reply::Ready { offset } => offset,
            Reply::Refuse { reason } => return Err(format!("the requesting device refused: {reason}")),
        };
        let opener = self.opener.clone();
        let uri = local.file.uri.clone();
        let file = tokio::task::spawn_blocking(move || opener.open(&uri)).await.map_err(|e| e.to_string())?.map_err(|e| format!("opening the file: {e}"))?;
        let f = tokio::fs::File::from_std(file);
        let len = f.metadata().await.map_err(|e| e.kind().to_string())?.len();
        if len != local.file.size {
            return Err("the file changed since it was shared".into());
        }
        if offset > len {
            return Err("bad resume offset".into());
        }
        write_msg(&mut send, &Header { size: len }).await?;
        net::send(&mut send, f, offset, len, local.gps_stripped, &self.watch(id)).await?;
        // The requester hashes the whole file before answering.
        let out: Outcome = timed(Duration::from_secs(600), "confirmation", read_msg(&mut recv)).await?;
        if out.ok { Ok(()) } else { Err(out.detail.unwrap_or_else(|| "the requesting device rejected the file".into())) }
    }
}

async fn accept_loop(this: Weak<Transfers>, ep: Endpoint) {
    while let Some(incoming) = ep.accept().await {
        let Some(t) = this.upgrade() else { break };
        tokio::spawn(async move {
            if let Err(e) = t.handle_conn(incoming).await {
                tracing::debug!("incoming transfer connection: {e}");
            }
        });
    }
}

/// Mark a request failed (either side may), ignoring "already final".
async fn close_request(core: &Core, id: &RequestId, reason: &str) {
    let detail: String = reason.chars().take(200).collect();
    if let Err(e) = core.api().request_status(id, RequestStatus::Failed, Some(detail)).await {
        tracing::debug!(request = %id, "closing the request: {e}");
    }
}
