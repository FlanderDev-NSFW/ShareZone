//! The desktop's background half (DESIGN.md §12): no GPUI in here.
//!
//! One tokio runtime runs everything: the zones ([`Hub`]), the folder watcher's event loop,
//! catch-up walks, hashing and thumbnails (on blocking threads), and the sync schedule. The UI
//! reads [`Status`] from a watch channel and sends [`Cmd`]s; what it wants from the zones it
//! asks the hub, on this runtime ([`Engine::spawn`]). Logs never contain file names, only
//! counts and error kinds.

pub mod files;
pub mod keys;
pub mod scan;
pub mod settings;
pub mod thumbs;
pub mod xfer;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use notify::event::{AccessKind, AccessMode, CreateKind, ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use sharezone_core::store::{SHARED_VOLUME, now_ms};
use sharezone_accountless::hub::{Event, Hub, explain};
use sharezone_core::{DetectedFile, EntryKind, KeyWrapper, gps};
use sharezone_proto::{EntryId, ZoneId};
use tokio::sync::{mpsc, watch};

pub use keys::KeyStorage;
pub use settings::{Folder, Paths, Role, Settings, Theme};

/// Quiet time before a changed file is looked at (§12.2).
const SETTLE: Duration = Duration::from_secs(2);
/// Deletes are reconciled a little later, so a rename's second half arrives first.
const DELETE_DELAY: Duration = Duration::from_secs(4);
/// How soon files that couldn't be hashed are tried again; doubled each time, up to the maximum.
const HASH_RETRY: Duration = Duration::from_secs(5);
const HASH_RETRY_MAX: Duration = Duration::from_secs(600);
const SYNC_DELAY: Duration = Duration::from_secs(5);
const SYNC_EVERY: Duration = Duration::from_secs(15 * 60);
const WALK_EVERY: Duration = Duration::from_secs(3 * 3600);
const POLL_EVERY: Duration = Duration::from_secs(5 * 60);
/// Catch-up walks look this far back before the previous walk.
const WALK_OVERLAP_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchState {
    Watching,
    /// The system couldn't watch it (the reason is shown): walked every 5 minutes instead.
    Polling(String),
    /// Missing or unmounted: skipped, and its files are kept.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderStatus {
    pub path: PathBuf,
    pub role: Role,
    pub state: WatchState,
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub key_storage: Option<KeyStorage>,
    pub background: bool,
    pub folders: Vec<FolderStatus>,
    pub syncing: bool,
    /// Sharing paused until this time (ms); `i64::MAX` = until resumed.
    pub paused_until: Option<i64>,
    /// Bumped whenever zones or entries may have changed: the UI reloads its lists.
    pub generation: u64,
    /// Bumped whenever a transfer or an invitation moved on.
    pub progress: u64,
}

#[derive(Debug)]
pub enum Cmd {
    SyncNow,
    /// Folders or other settings changed: re-watch and catch up.
    Reload,
    Share { zone: ZoneId, paths: Vec<PathBuf> },
    Pause(Option<Duration>),
    Resume,
    /// Back from suspend: catch up on the folders and sync.
    Resumed,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Paused {
    until: i64,
    zones: Vec<ZoneId>,
}

const PAUSED_KEY: &str = "desktop.paused";

/// Where the key that wraps the device seed comes from.
#[derive(Debug, Clone, Copy)]
pub enum KeySource {
    /// The system's key store (normal use).
    Keyring,
    /// A given key (tests: never touch the user's keyring).
    Fixed([u8; 32]),
    /// No wrapping (`--no-keyring`).
    Plain,
}

/// What the key store files this computer's key under.
const KEY_NAME: &str = "this computer";

pub struct Engine {
    /// The zones; received files go to [`Paths::received`].
    pub hub: Arc<Hub>,
    pub paths: Paths,
    keys: KeySource,
    rt: tokio::runtime::Runtime,
    status: watch::Sender<Status>,
    cmd: mpsc::UnboundedSender<Cmd>,
    rx: Mutex<Option<(mpsc::UnboundedReceiver<Cmd>, mpsc::UnboundedReceiver<Event>)>>,
    settings: Mutex<Settings>,
}

impl Engine {
    /// Open this computer's zones. With [`KeySource::Keyring`] the system's key store provides
    /// the key that protects them; without one they are stored plain (and the health strip says
    /// so). What is protected already can't be opened without: that is an error to retry.
    pub fn open(paths: Paths, keys: KeySource) -> anyhow::Result<Arc<Self>> {
        paths.create()?;
        Self::finish_wipe(&paths)?;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().thread_name("sharezone").build()?;
        let wrapper = match keys {
            KeySource::Keyring => rt
                .block_on(async { tokio::time::timeout(Duration::from_secs(120), keys::SecretWrapper::from_keyring(KEY_NAME)).await })
                .unwrap_or_else(|_| Err("the keyring didn't answer".into())),
            KeySource::Fixed(k) => Ok(keys::SecretWrapper::from_key(k)),
            KeySource::Plain => Err("keyring disabled".into()),
        };
        let received = paths.received();
        settings::set_received_dir(received.clone());
        let open = |w: Option<&dyn KeyWrapper>| rt.block_on(Hub::open(Some(&paths.data), w, received.clone(), Arc::new(|| Box::pin(xfer::conditions()))));
        let ((hub, events), storage) = match &wrapper {
            Ok(w) => (open(Some(w))?, KeyStorage::Keyring),
            Err(reason) => match open(None) {
                Ok(h) => (h, KeyStorage::Plain(reason.clone())),
                Err(e) => anyhow::bail!("{e} ({reason})"),
            },
        };
        let settings = Settings::load(&hub.store, &paths);
        let (cmd, cmd_rx) = mpsc::unbounded_channel();
        let status = watch::Sender::new(Status { key_storage: Some(storage), ..Default::default() });
        Ok(Arc::new(Self { hub, paths, keys, rt, status, cmd, rx: Mutex::new(Some((cmd_rx, events))), settings: Mutex::new(settings) }))
    }

    /// The server new zones were last made on.
    pub fn saved_server(paths: &Paths) -> Option<String> {
        std::fs::read_to_string(paths.server_file()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub fn save_server(paths: &Paths, server: &str) {
        if let Err(e) = std::fs::write(paths.server_file(), server) {
            tracing::warn!("remembering the server: {e}");
        }
    }

    /// Forget everything about this computer's zones. The key store's entry stays, which only
    /// protects whatever there is next.
    pub fn wipe(paths: &Paths) {
        let mut left = false;
        for db in paths.dbs() {
            for p in [db.clone(), db.with_extension("db-wal"), db.with_extension("db-shm")] {
                left |= std::fs::remove_file(&p).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound);
            }
        }
        // Windows doesn't delete open files: the next start does it (`finish_wipe`).
        let marker = Self::wipe_marker(paths);
        if left {
            let _ = std::fs::write(marker, b"");
        } else {
            let _ = std::fs::remove_file(marker);
        }
    }

    fn wipe_marker(paths: &Paths) -> PathBuf {
        paths.data.join("wipe-pending")
    }

    /// Finish a [`Engine::wipe`] that couldn't delete open files. Call before opening.
    pub fn finish_wipe(paths: &Paths) -> std::io::Result<()> {
        if Self::wipe_marker(paths).exists() {
            Self::wipe(paths);
            if Self::wipe_marker(paths).exists() {
                return Err(std::io::Error::other("the old data couldn't be deleted: another program has it open"));
            }
        }
        Ok(())
    }

    /// Whether this profile has any data.
    pub fn has_state(paths: &Paths) -> bool {
        paths.dbs().iter().any(|p| p.exists())
    }

    /// Tell the others that this computer is off now. Before the program ends.
    pub fn shut_down(&self) {
        let hub = self.hub.clone();
        let _ = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(4), hub.shut_down()).await });
    }

    pub fn key_source(&self) -> KeySource {
        self.keys
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn set_settings(&self, s: Settings) {
        s.save(&self.hub.store);
        *self.settings.lock().unwrap() = s;
        self.send(Cmd::Reload);
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }

    /// Run a future on the engine's runtime; the handle can be awaited from any executor.
    pub fn spawn<F>(&self, f: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.rt.spawn(f)
    }

    pub fn block_on<F: Future>(&self, f: F) -> F::Output {
        self.rt.block_on(f)
    }

    /// Start watching and syncing. Call once the device is active; calling again is a no-op.
    pub fn start_background(self: &Arc<Self>) {
        let Some((rx, events)) = self.rx.lock().unwrap().take() else { return };
        self.status.send_modify(|s| s.background = true);
        let me = self.clone();
        self.rt.spawn(async move { Background::new(me, rx).run().await });
        self.rt.spawn(xfer::run(self.clone(), events));
    }

    /// Download a file to the received folder; resolves with the saved path.
    pub fn download(self: &Arc<Self>, zone: ZoneId, entry: EntryId) -> tokio::task::JoinHandle<Result<PathBuf, String>> {
        let hub = self.hub.clone();
        self.rt.spawn(async move { hub.download(zone, entry).await.map_err(|e| short(explain(&e))) })
    }

    fn bump(&self) {
        self.status.send_modify(|s| s.generation += 1);
    }
}

// ------------------------------------------------------------------------- background

struct Pending {
    last_event: Instant,
    /// `(size, mtime, when seen)`: processed once unchanged a second later.
    snapshot: Option<(u64, SystemTime, Instant)>,
}

struct Background {
    e: Arc<Engine>,
    rx: mpsc::UnboundedReceiver<Cmd>,
    folders: Vec<Folder>,
    watcher: Option<RecommendedWatcher>,
    fs_rx: mpsc::UnboundedReceiver<notify::Result<notify::Event>>,
    fs_tx: mpsc::UnboundedSender<notify::Result<notify::Event>>,
    polled: HashSet<String>,
    pending: HashMap<PathBuf, Pending>,
    reconcile_due: HashMap<String, Instant>,
    sync_due: Option<Instant>,
    /// Look for news, too, not only tell about own files (others' news come by themselves).
    look: bool,
    next_sync: Instant,
    next_walk: Instant,
    next_poll: Instant,
    /// Files that couldn't be hashed (locked by another program, or just moved): try again.
    prepare_due: Option<Instant>,
    prepare_retry: Duration,
}

impl Background {
    fn new(e: Arc<Engine>, rx: mpsc::UnboundedReceiver<Cmd>) -> Self {
        let (fs_tx, fs_rx) = mpsc::unbounded_channel();
        let now = Instant::now();
        Self {
            e,
            rx,
            folders: Vec::new(),
            watcher: None,
            fs_rx,
            fs_tx,
            polled: HashSet::new(),
            pending: HashMap::new(),
            reconcile_due: HashMap::new(),
            sync_due: Some(now),
            look: true,
            next_sync: now + SYNC_EVERY,
            next_walk: now + WALK_EVERY,
            next_poll: now + POLL_EVERY,
            prepare_due: None,
            prepare_retry: HASH_RETRY,
        }
    }

    async fn run(mut self) {
        self.reload().await;
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Wall clock vs. monotonic clock: a jump means the machine was suspended (§12.4).
        let mut clocks = (SystemTime::now(), Instant::now());
        loop {
            tokio::select! {
                Some(cmd) = self.rx.recv() => self.command(cmd).await,
                Some(ev) = self.fs_rx.recv() => self.fs_event(ev),
                _ = tick.tick() => {
                    let (wall, mono) = (SystemTime::now(), Instant::now());
                    let wall_gap = wall.duration_since(clocks.0).unwrap_or_default();
                    if wall_gap > mono.duration_since(clocks.1) + Duration::from_secs(30) {
                        tracing::info!("resumed after suspend: catching up");
                        self.catch_up().await;
                        self.sync_now();
                    }
                    clocks = (wall, mono);
                    self.on_tick().await;
                }
            }
        }
    }

    fn sync_now(&mut self) {
        (self.sync_due, self.look) = (Some(Instant::now()), true);
    }

    async fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::SyncNow => self.sync_now(),
            Cmd::Reload => self.reload().await,
            Cmd::Share { zone, paths } => {
                let e = self.e.clone();
                let n = tokio::task::spawn_blocking(move || share_paths(&e.hub, &zone, &paths)).await.unwrap_or(0);
                tracing::info!("shared {n} file(s) by hand");
                self.sync_due = Some(Instant::now());
            }
            Cmd::Pause(d) => self.pause(d),
            Cmd::Resume => self.resume(),
            Cmd::Resumed => {
                self.catch_up().await;
                self.sync_now();
            }
        }
    }

    /// (Re)read folders, re-create the watcher, catch up.
    async fn reload(&mut self) {
        self.folders = self.e.settings().folders;
        self.watcher = None;
        self.polled.clear();
        let tx = self.fs_tx.clone();
        let mut watcher = match notify::recommended_watcher(move |r| {
            let _ = tx.send(r);
        }) {
            Ok(w) => Some(w),
            Err(err) => {
                tracing::warn!("no file watcher: {err}");
                None
            }
        };
        let mut states = Vec::new();
        for f in &self.folders {
            let state = if !f.available() {
                WatchState::Missing
            } else if let Some(w) = watcher.as_mut() {
                match w.watch(&f.path, RecursiveMode::Recursive) {
                    Ok(()) => WatchState::Watching,
                    Err(err) => {
                        self.polled.insert(f.id.clone());
                        WatchState::Polling(match err.kind {
                            notify::ErrorKind::MaxFilesWatch => "too many folders to watch live (raise fs.inotify.max_user_watches)".into(),
                            _ => format!("can't watch live: {}", err),
                        })
                    }
                }
            } else {
                self.polled.insert(f.id.clone());
                WatchState::Polling("no file watcher".into())
            };
            states.push(FolderStatus { path: f.path.clone(), role: f.role, state });
        }
        self.watcher = watcher;
        let watching = states.iter().filter(|s| s.state == WatchState::Watching).count();
        tracing::info!("watching {watching} of {} folder(s)", states.len());
        self.e.status.send_modify(|s| {
            s.folders = states;
            s.paused_until = self.e.hub.store.get(PAUSED_KEY).ok().flatten().and_then(|b| serde_json::from_slice::<Paused>(&b).ok()).map(|p| p.until);
        });
        self.catch_up().await;
    }

    /// Walk every available folder since its last walk, reconcile, prepare new files.
    async fn catch_up(&mut self) {
        let e = self.e.clone();
        let folders = self.folders.clone();
        let (new, gone) = tokio::task::spawn_blocking(move || {
            let store = &e.hub.store;
            let (mut new, mut gone) = (0, 0);
            for f in &folders {
                if !f.available() {
                    continue;
                }
                let key = format!("desktop.walk.{}", f.id);
                let base_key = format!("desktop.baseline.{}", f.id);
                let now = now_ms();
                let read = |k: &str| store.get_str(k).ok().flatten().and_then(|s| s.parse::<i64>().ok());
                // First walk of a folder: everything already there is the baseline, and the
                // overlap never reaches back before it.
                let base = read(&base_key).unwrap_or_else(|| {
                    let _ = store.set(&base_key, now.to_string().as_bytes());
                    now
                });
                let cutoff = read(&key).map_or(base, |t| (t - WALK_OVERLAP_MS).max(base));
                let r = scan::walk(store, f, cutoff);
                new += r.new;
                gone += scan::reconcile(store, f);
                let _ = store.set(&key, now.to_string().as_bytes());
            }
            gone += scan::reconcile_volume(store, SHARED_VOLUME);
            (new, gone)
        })
        .await
        .unwrap_or((0, 0));
        if new + gone > 0 {
            tracing::info!("catch-up: {new} new, {gone} deleted");
            self.prepare().await;
            self.sync_due.get_or_insert(Instant::now() + SYNC_DELAY);
        }
        self.next_walk = Instant::now() + WALK_EVERY;
    }

    fn folder_of(&self, path: &Path) -> Option<&Folder> {
        self.folders.iter().filter(|f| path.starts_with(&f.path)).max_by_key(|f| f.path.as_os_str().len())
    }

    fn fs_event(&mut self, ev: notify::Result<notify::Event>) {
        let ev = match ev {
            Ok(ev) => ev,
            Err(err) => {
                // Only the kind: the error's paths are file names.
                let kind = match err.kind {
                    notify::ErrorKind::Io(e) => format!("io {:?}", e.kind()),
                    notify::ErrorKind::MaxFilesWatch => "watch limit".into(),
                    notify::ErrorKind::PathNotFound | notify::ErrorKind::WatchNotFound => "path gone".into(),
                    _ => "other".into(),
                };
                tracing::warn!("watcher error: {kind}");
                return;
            }
        };
        if ev.need_rescan() {
            self.next_walk = Instant::now(); // overflow: walk everything on the next tick
            return;
        }
        let now = Instant::now();
        for path in &ev.paths {
            let Some(folder) = self.folder_of(path) else { continue };
            let id = folder.id.clone();
            match ev.kind {
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                    self.reconcile_due.insert(id, now + DELETE_DELAY);
                }
                EventKind::Create(CreateKind::Folder) => self.pend_tree(path, now),
                EventKind::Create(_)
                | EventKind::Access(AccessKind::Close(AccessMode::Write))
                | EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Both | RenameMode::Any))
                | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any) => {
                    // For a paired rename, the new path is the last one.
                    if matches!(ev.kind, EventKind::Modify(ModifyKind::Name(RenameMode::Both))) && Some(path) != ev.paths.last() {
                        continue;
                    }
                    if path.is_dir() {
                        // Windows reports a folder as modified whenever something in it changes.
                        if matches!(ev.kind, EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any)) {
                            continue;
                        }
                        // A folder renamed or moved in: its files must get their new paths
                        // before the reconcile that the rename's other half scheduled.
                        self.pend_tree(path, now);
                    } else {
                        self.pending.insert(path.clone(), Pending { last_event: now, snapshot: None });
                    }
                }
                _ => {}
            }
        }
    }

    /// Every file under `dir` becomes a candidate (new folders: files can land before the
    /// folder's watch exists; renamed folders: their files moved).
    fn pend_tree(&mut self, dir: &Path, now: Instant) {
        for e in walkdir::WalkDir::new(dir).follow_links(false).into_iter().flatten().filter(|e| e.file_type().is_file()) {
            self.pending.insert(e.into_path(), Pending { last_event: now, snapshot: None });
        }
    }

    async fn on_tick(&mut self) {
        let now = Instant::now();
        // Settled files: unchanged for SETTLE, and the same size and mtime a second later.
        let mut ready = Vec::new();
        self.pending.retain(|path, p| {
            if now.duration_since(p.last_event) < SETTLE {
                return true;
            }
            let Ok(m) = std::fs::symlink_metadata(path) else { return false };
            let cur = (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            match p.snapshot {
                Some((len, mtime, seen)) if (len, mtime) == cur => {
                    if now.duration_since(seen) >= Duration::from_secs(1) {
                        // Windows gives a file its final size before the copy is done.
                        if crate::platform::being_written(path) {
                            (p.last_event, p.snapshot) = (now, None);
                            return true;
                        }
                        ready.push(path.clone());
                        false
                    } else {
                        true
                    }
                }
                _ => {
                    p.snapshot = Some((cur.0, cur.1, now));
                    true
                }
            }
        });
        if !ready.is_empty() {
            let jobs: Vec<(Folder, PathBuf)> = ready.into_iter().filter_map(|p| self.folder_of(&p).cloned().map(|f| (f, p))).collect();
            let e = self.e.clone();
            let new = tokio::task::spawn_blocking(move || jobs.iter().filter(|(f, p)| scan::record_one(&e.hub.store, f, p)).count()).await.unwrap_or(0);
            if new > 0 {
                tracing::info!("detected {new} new file(s)");
                self.prepare_retry = HASH_RETRY;
                self.prepare().await;
                self.sync_due.get_or_insert(Instant::now() + SYNC_DELAY);
            }
        }
        // Deletes.
        let due: Vec<String> = self.reconcile_due.iter().filter(|(_, t)| **t <= now).map(|(id, _)| id.clone()).collect();
        if !due.is_empty() {
            self.reconcile_due.retain(|id, _| !due.contains(id));
            let folders: Vec<Folder> = self.folders.iter().filter(|f| due.contains(&f.id)).cloned().collect();
            let e = self.e.clone();
            let gone = tokio::task::spawn_blocking(move || folders.iter().map(|f| scan::reconcile(&e.hub.store, f)).sum::<usize>()).await.unwrap_or(0);
            if gone > 0 {
                tracing::info!("{gone} indexed file(s) deleted");
                self.sync_due.get_or_insert(Instant::now() + SYNC_DELAY);
            }
        }
        if now >= self.next_walk {
            self.catch_up().await;
        }
        if self.prepare_due.is_some_and(|t| t <= now) {
            self.prepare().await;
        }
        if now >= self.next_poll {
            self.next_poll = now + POLL_EVERY;
            if !self.polled.is_empty() {
                self.catch_up().await;
            }
        }
        let paused_until = self.e.status.borrow().paused_until;
        if paused_until.is_some_and(|t| t <= now_ms()) {
            self.resume();
        }
        if now >= self.next_sync {
            self.sync_now();
        }
        if self.sync_due.is_some_and(|t| t <= now) {
            self.sync_due = None;
            self.next_sync = now + SYNC_EVERY;
            self.sync().await;
        }
    }

    /// Hash and thumbnail new files (blocking threads).
    async fn prepare(&mut self) {
        let e = self.e.clone();
        let p = tokio::task::spawn_blocking(move || prepare_files(&e.hub)).await.unwrap_or_default();
        if p.later == 0 {
            (self.prepare_due, self.prepare_retry) = (None, HASH_RETRY);
        } else {
            self.prepare_due = Some(Instant::now() + self.prepare_retry);
            self.prepare_retry = (self.prepare_retry * 2).min(HASH_RETRY_MAX);
        }
        if p.done > 0 {
            self.sync_due.get_or_insert(Instant::now() + SYNC_DELAY);
        }
    }

    async fn sync(&mut self) {
        self.e.status.send_modify(|s| s.syncing = true);
        match self.e.hub.publish().await {
            Ok(0) => {}
            Ok(n) => tracing::info!("told the others about {n} new file(s)"),
            Err(e) => tracing::warn!("sharing: {}", short(e)),
        }
        if std::mem::take(&mut self.look)
            && let Err(e) = self.e.hub.sync().await
        {
            tracing::info!("sync: {}", short(e));
        }
        self.e.status.send_modify(|s| s.syncing = false);
        self.e.bump();
    }

    /// Stop publishing new files for a while: zones that publish are switched off and
    /// remembered; resuming switches them back on from that moment (files from the pause are
    /// not flooded in, as on Android).
    fn pause(&mut self, d: Option<Duration>) {
        let store = &self.e.hub.store;
        let until = d.map_or(i64::MAX, |d| now_ms() + d.as_millis() as i64);
        let mut p: Paused = store.get(PAUSED_KEY).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        for z in self.e.hub.zones() {
            if store.zone_publish(&z.id).unwrap_or(false) && !p.zones.contains(&z.id) {
                let _ = store.set_zone_publish(&z.id, false);
                p.zones.push(z.id);
            }
        }
        p.until = until;
        let _ = store.set(PAUSED_KEY, &serde_json::to_vec(&p).expect("serializes"));
        self.e.status.send_modify(|s| s.paused_until = Some(until));
        self.e.bump();
    }

    fn resume(&mut self) {
        let store = &self.e.hub.store;
        if let Some(p) = store.get(PAUSED_KEY).ok().flatten().and_then(|b| serde_json::from_slice::<Paused>(&b).ok()) {
            for z in &p.zones {
                let _ = store.set_zone_publish(z, true);
            }
        }
        let _ = store.remove(PAUSED_KEY);
        self.e.status.send_modify(|s| s.paused_until = None);
        self.e.bump();
    }
}

pub(crate) fn short(e: impl std::fmt::Display) -> String {
    let s = e.to_string();
    if s.len() > 160 { format!("{}…", &s[..s.floor_char_boundary(160)]) } else { s }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Prepared {
    pub done: usize,
    /// Left for another try.
    pub later: usize,
}

/// Hash a file the way it will be shared: `(blake3, size, without location)`.
fn hash(strip: bool, mime: &str, file: std::fs::File) -> std::io::Result<([u8; 32], u64, bool)> {
    let r = std::io::BufReader::new(file);
    let strip = strip && gps::applies_to(mime);
    let (h, n) = if strip { gps::hash_stripped(r)? } else { sharezone_crypto::hash::blake3_reader(r)? };
    Ok((h, n, strip))
}

/// Hash (and thumbnail) every indexed file that has no hash yet; hashing queues publications.
pub fn prepare_files(hub: &Hub) -> Prepared {
    let store = &hub.store;
    let mut r = Prepared::default();
    let mut tried = HashSet::new();
    loop {
        // Each file is tried once per call, so a file that keeps failing can't spin this loop.
        let batch: Vec<(i64, String)> = match store.files_needing_hash(256) {
            Ok(b) => b.into_iter().filter(|(id, _)| tried.insert(*id)).take(32).collect(),
            Err(_) => return r,
        };
        if batch.is_empty() {
            return r;
        }
        for (id, uri) in batch {
            let path = Path::new(&uri);
            let mime = store.local_file(id).ok().flatten().map(|f| f.file.mime).unwrap_or_default();
            // Hashed as it will be published: without GPS data when that is asked for.
            let hashed = std::fs::File::open(path).and_then(|f| hash(hub.strip_gps(), &mime, f));
            match hashed {
                Ok((h, _, stripped)) => {
                    if let Some(t) = thumbs::make(path, &mime) {
                        let _ = store.set_thumbnail(id, &t);
                    }
                    let _ = store.set_hash_variant(id, &h, stripped);
                    r.done += 1;
                }
                // Another program has it open exclusively; or it was moved, or its disk removed,
                // since it was found. Whether it is really gone is for the reconcile to say,
                // which follows renames and knows about missing disks.
                Err(err) if crate::platform::is_locked(&err) || err.kind() == std::io::ErrorKind::NotFound => r.later += 1,
                Err(_) => {
                    // Unreadable: drop it from the index so it isn't retried forever.
                    if let Ok(Some(f)) = store.local_file(id) {
                        let _ = store.mark_deleted(&f.file.volume, f.file.media_id);
                    }
                }
            }
        }
    }
}

/// Publish files to one zone by hand (drag and drop, "Add files…", `--share`). By path, not
/// copied; skipped while this computer lists the same bytes there. Returns how many were queued.
pub fn share_paths(hub: &Hub, zone: &ZoneId, paths: &[PathBuf]) -> usize {
    let store = &hub.store;
    let listed: HashSet<EntryId> = hub.files(zone).into_iter().map(|f| f.entry).collect();
    let mut n = 0;
    for p in paths {
        let Ok(m) = std::fs::metadata(p) else { continue };
        if !m.is_file() {
            continue;
        }
        let mime = files::mime_of(p);
        let Ok((h, size, stripped)) = std::fs::File::open(p).and_then(|f| hash(hub.strip_gps(), &mime, f)) else { continue };
        let before = store.publications_of(zone, &h).unwrap_or_default();
        if before.iter().any(|(e, state)| state == "pending" || (state == "published" && listed.contains(e))) {
            continue;
        }
        let kind = if mime.starts_with("image/") {
            EntryKind::Photo
        } else if mime.starts_with("video/") {
            EntryKind::Video
        } else {
            EntryKind::Other
        };
        let (Some(uri), Some(name)) = (p.to_str(), p.file_name().and_then(|n| n.to_str())) else { continue };
        let Some((media_id, _)) = files::identity(p, &m) else { continue };
        let f = DetectedFile {
            volume: SHARED_VOLUME.into(),
            media_id,
            uri: uri.into(),
            name: name.into(),
            size,
            mime: mime.clone(),
            kind,
            taken_at: None,
            added_at: now_ms(),
        };
        let Ok(sharezone_core::DetectOutcome::New(id) | sharezone_core::DetectOutcome::Known(id)) = store.record_detected(&f) else { continue };
        if let Some(t) = thumbs::make(p, &mime) {
            let _ = store.set_thumbnail(id, &t);
        }
        if store.set_hash_variant(id, &h, stripped).is_ok() && store.publish_anew(id, zone).is_ok() {
            n += 1;
        }
    }
    n
}
