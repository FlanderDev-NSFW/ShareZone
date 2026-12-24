//! M4: transfers, push registration and the event stream for Kotlin.

use std::{
    os::fd::{FromRawFd, OwnedFd},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use sharezone_core::{
    Conditions, FileOpener, RequestPolicy, ServeOutcome, TransferConfig, TransferPrefs, Transfers,
    events::{self, StreamEvent},
    transfer::{Direction, Phase},
};
use sharezone_proto::{EventKind, PushEndpointReq, RequestId};
use uuid::Uuid;

use crate::{ShareZone, SzError, other, zone_id};

/// Opens an indexed file (content URI or path) and hands over a file descriptor, which Rust
/// closes. Implemented in Kotlin with `ContentResolver.openFileDescriptor(…).detachFd()`.
#[uniffi::export(with_foreign)]
pub trait FdOpener: Send + Sync {
    fn open_fd(&self, uri: String) -> Result<i32, SzError>;
}

struct Opener(Arc<dyn FdOpener>);

impl FileOpener for Opener {
    fn open(&self, uri: &str) -> Result<std::fs::File, String> {
        let fd = self.0.open_fd(uri.to_string()).map_err(|e| e.to_string())?;
        if fd < 0 {
            return Err("invalid file descriptor".into());
        }
        // SAFETY: the opener detached the descriptor for us; we own it from here on.
        Ok(std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
    }
}

/// Live updates from the server's event stream (called on a background thread).
/// Called on the thread that also runs the core's requests: an implementation must return quickly
/// and never wait for another call into this library, or everything stops.
#[uniffi::export(with_foreign)]
pub trait EventListener: Send + Sync {
    fn on_connected(&self, resync: bool);
    /// `kind`: entry_added, entry_deleted, roster_changed, zone_updated, keys_updated,
    /// request_incoming, request_updated, device_changed. `serve` is set when this device is
    /// the source of a new request and should serve it.
    fn on_event(&self, kind: String, zone_id: Option<String>, serve: Option<String>);
    fn on_disconnected(&self, reason: String);
}

#[derive(uniffi::Record)]
pub struct TransferRecord {
    pub request_id: String,
    pub zone_id: String,
    pub entry_id: String,
    pub name: String,
    /// receive or send
    pub direction: String,
    /// The other device ("Pixel", or "bob (Bob's phone)" for another user); may be empty.
    pub peer: String,
    /// requesting, waiting, ask, transferring, done, failed
    pub phase: String,
    /// waiting: what for; failed: why.
    pub detail: Option<String>,
    /// done (receive): where the file was saved.
    pub path: Option<String>,
    pub done: u64,
    pub total: u64,
}

#[derive(uniffi::Record)]
pub struct TransferPrefsRecord {
    /// own_auto, always_ask, always_auto
    pub policy: String,
    pub wifi_only: bool,
    pub pause_on_low_battery: bool,
    /// Remove GPS data from JPEG photos shared from now on.
    pub strip_gps: bool,
}

fn request_id(s: &str) -> Result<RequestId, SzError> {
    Uuid::parse_str(s).map_err(|_| other("bad request id"))
}

fn kind_name(k: EventKind) -> String {
    serde_json::to_value(k).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

impl ShareZone {
    fn t(&self) -> Result<Arc<Transfers>, SzError> {
        self.transfers.lock().unwrap().clone().ok_or_else(|| other("transfers aren't started"))
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl ShareZone {
    /// Set up transfers once per process: received files go to `download_dir`; `opener` opens
    /// files this device serves. The relay is the server itself.
    pub fn start_transfers(&self, download_dir: String, opener: Arc<dyn FdOpener>) {
        let mut g = self.transfers.lock().unwrap();
        if g.is_none() {
            let cfg = TransferConfig { relay_url: Some(self.server.clone()), download_dir: PathBuf::from(download_dir) };
            *g = Some(Transfers::new(self.core.clone(), cfg, Arc::new(Opener(opener))));
        }
    }

    /// Ask the entry's source device for the file; returns where it was saved (in the download
    /// folder given to [`ShareZone::start_transfers`]).
    pub async fn download(&self, zone: String, entry: String) -> Result<String, SzError> {
        let t = self.t()?;
        let p = t.download(&zone_id(&zone)?, &request_id(&entry)?).await?;
        Ok(p.to_string_lossy().into_owned())
    }

    /// The platform moved a downloaded file (e.g. into MediaStore): remember the new location.
    pub fn set_download_location(&self, zone: String, entry: String, location: String) -> Result<(), SzError> {
        Ok(self.core.store().record_download(&zone_id(&zone)?, &request_id(&entry)?, &location).map_err(sharezone_core::CoreError::from)?)
    }

    /// Serve a request for which this device is the source. Returns sent, needs_decision,
    /// skipped, or `not_sent:<reason>`.
    pub async fn serve(&self, request: String, metered: bool, low_battery: bool) -> Result<String, SzError> {
        let out = self.t()?.serve(&request_id(&request)?, Conditions { metered, low_battery }).await?;
        Ok(outcome(out))
    }

    /// The user's answer to a request in phase `ask`.
    pub async fn decide(&self, request: String, accept: bool, metered: bool, low_battery: bool) -> Result<String, SzError> {
        let out = self.t()?.decide(&request_id(&request)?, accept, Conditions { metered, low_battery }).await?;
        Ok(outcome(out))
    }

    pub async fn cancel_transfer(&self, request: String) -> Result<(), SzError> {
        Ok(self.t()?.cancel(&request_id(&request)?).await?)
    }

    /// The OS refused a background start; a "tap to share" notification is up instead.
    pub async fn mark_needs_tap(&self, request: String) -> Result<(), SzError> {
        Ok(self.t()?.mark_needs_tap(&request_id(&request)?).await?)
    }

    /// Open requests where this device is the source (e.g. missed while offline).
    pub async fn incoming_requests(&self) -> Result<Vec<String>, SzError> {
        Ok(self.t()?.incoming_requests().await?.into_iter().map(|r| r.to_string()).collect())
    }

    /// Bind the transfer endpoint and publish this device's address.
    pub async fn go_online(&self) -> Result<(), SzError> {
        Ok(self.t()?.go_online().await?)
    }

    /// Close the transfer endpoint (the service is stopping).
    pub async fn stop_transfers(&self) {
        if let Ok(t) = self.t() {
            t.rest().await;
        }
    }

    pub fn transfers(&self) -> Vec<TransferRecord> {
        let Ok(t) = self.t() else { return vec![] };
        t.list()
            .into_iter()
            .map(|x| {
                let (phase, detail, path) = match x.phase {
                    Phase::Requesting => ("requesting", None, None),
                    Phase::Waiting(w) => ("waiting", Some(w), None),
                    Phase::Ask => ("ask", None, None),
                    Phase::Transferring => ("transferring", None, None),
                    Phase::Done { path } => ("done", None, path),
                    Phase::Failed(e) => ("failed", Some(e), None),
                };
                TransferRecord {
                    request_id: x.request_id.to_string(),
                    zone_id: x.zone_id.to_string(),
                    entry_id: x.entry_id.to_string(),
                    name: x.name,
                    direction: match x.direction {
                        Direction::Receive => "receive",
                        Direction::Send => "send",
                    }
                    .into(),
                    peer: x.peer,
                    phase: phase.into(),
                    detail,
                    path,
                    done: x.done,
                    total: x.total,
                }
            })
            .collect()
    }

    /// Wait until the transfer list changes or `timeout_ms` passes; returns whether it changed.
    pub async fn wait_transfers_changed(&self, timeout_ms: u64) -> bool {
        let Ok(t) = self.t() else {
            tokio::time::sleep(Duration::from_millis(timeout_ms)).await;
            return false;
        };
        let mut rx = t.subscribe();
        rx.borrow_and_update();
        tokio::time::timeout(Duration::from_millis(timeout_ms), rx.changed()).await.is_ok()
    }

    pub fn transfer_prefs(&self) -> Result<TransferPrefsRecord, SzError> {
        let p = self.t()?.prefs()?;
        Ok(TransferPrefsRecord { policy: p.policy.as_str().into(), wifi_only: p.wifi_only, pause_on_low_battery: p.pause_on_low_battery, strip_gps: p.strip_gps })
    }

    pub fn set_transfer_prefs(&self, prefs: TransferPrefsRecord) -> Result<(), SzError> {
        let policy = RequestPolicy::parse(&prefs.policy).ok_or_else(|| other("unknown policy"))?;
        Ok(self.t()?.set_prefs(TransferPrefs { policy, wifi_only: prefs.wifi_only, pause_on_low_battery: prefs.pause_on_low_battery, strip_gps: prefs.strip_gps })?)
    }

    // ------------------------------------------------------------ push

    /// UnifiedPush gave this device an endpoint (Web Push keys base64url, as the connector
    /// reports them): the server wakes it there when a file is requested.
    pub async fn set_push_endpoint(&self, url: String, p256dh: String, auth: String) -> Result<(), SzError> {
        Ok(self.core.api().put_push(&PushEndpointReq { url, p256dh, auth }).await.map_err(sharezone_core::CoreError::from)?)
    }

    pub async fn clear_push_endpoint(&self) -> Result<(), SzError> {
        Ok(self.core.api().delete_push().await.map_err(sharezone_core::CoreError::from)?)
    }

    // ------------------------------------------------------------ events

    /// Keep the event stream open (while the app is visible), reporting to `listener`.
    /// Replaces a running stream.
    pub async fn start_events(&self, listener: Arc<dyn EventListener>) {
        self.stop_events();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let core = self.core.clone();
        let core2 = self.core.clone();
        let transfers = self.transfers.lock().unwrap().clone();
        let task = tokio::spawn(async move {
            // Ends with this task, so that `stop_events` closes the connection right away.
            let mut stream = tokio::task::JoinSet::new();
            stream.spawn(events::run(core, tx));
            while let Some(ev) = rx.recv().await {
                match ev {
                    StreamEvent::Connected { resync } => listener.on_connected(resync),
                    StreamEvent::Disconnected(r) => listener.on_disconnected(r),
                    StreamEvent::Event(e) => {
                        {
                            // Key rotation after a revocation talks to the server: off the event loop.
                            let (c, e) = (core2.clone(), e.clone());
                            tokio::spawn(async move { c.handle_event(&e).await });
                        }
                        let serve = transfers.as_ref().and_then(|t| t.on_event(&e)).map(|r| r.to_string());
                        listener.on_event(kind_name(e.kind), e.zone_id.map(|z| z.to_string()), serve);
                    }
                }
            }
        });
        *self.events.lock().unwrap() = Some(task);
    }

    pub fn stop_events(&self) {
        if let Some(t) = self.events.lock().unwrap().take() {
            t.abort();
        }
    }
}

fn outcome(o: ServeOutcome) -> String {
    match o {
        ServeOutcome::Sent => "sent".into(),
        ServeOutcome::NeedsDecision => "needs_decision".into(),
        ServeOutcome::Skipped => "skipped".into(),
        ServeOutcome::NotSent(r) => format!("not_sent:{r}"),
    }
}
