//! Whoever has the zones open: the service, the terminal UI, or a single command. Only one
//! program at a time can, so it does what the others ask for, over a socket in the data folder.

use std::fs::{File, TryLockError};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use sharezone_accountless::{
    Error,
    hub::{self, DEVICE_VALID, Event, Hub, PERSON_VALID, Prefs, Stage},
    join::{Kind, Link, Purpose},
};
use sharezone_core::{Conditions, RequestPolicy};
use sharezone_proto::ZoneId;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};

use crate::paths::Paths;
use crate::scan;
use crate::wire::{self, Folder, Given, Greeting, Request, State};

const SCAN_EVERY: Duration = Duration::from_secs(30);
/// News comes by itself; this is for when it doesn't.
const SYNC_EVERY: Duration = Duration::from_secs(15 * 60);
const WAIT: Duration = Duration::from_secs(5);
/// A request is one line; names of files are the longest that comes.
const MAX_REQUEST: u64 = 16 << 20;
const CLOSING: Duration = Duration::from_secs(8);

const KEPT: &str = "cli.kept";

type Result<T> = std::result::Result<T, String>;

/// The CLI's own settings, next to the index of files.
#[derive(Debug, Clone, Default, serde::Deserialize, Serialize)]
#[serde(default)]
struct Kept {
    /// For new zones; empty: the default.
    server: String,
    folders: Vec<Folder>,
}

pub struct Node {
    pub paths: Paths,
    service: bool,
    hub: RwLock<Arc<Hub>>,
    kept: Mutex<Kept>,
    /// Counts up with everything that changes.
    changes: watch::Sender<u64>,
    /// One look into the folders at a time.
    scanning: tokio::sync::Mutex<()>,
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
    _lock: File,
}

fn say(e: Error) -> String {
    hub::explain(&e)
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// `None`: another program has the zones open.
pub fn lock(paths: &Paths) -> anyhow::Result<Option<File>> {
    paths.create()?;
    let f = File::options().create(true).truncate(false).write(true).open(paths.lock())?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

async fn open_hub(paths: &Paths) -> std::result::Result<(Arc<Hub>, mpsc::UnboundedReceiver<Event>), Error> {
    // A machine without a screen has neither a battery nor a metered connection to look after.
    let situation: hub::Situation = Arc::new(|| Box::pin(async { Conditions::default() }));
    Hub::open(Some(&paths.data_dir), None, paths.received(), situation).await
}

/// Delete everything about the zones. The version with accounts keeps its files.
pub fn wipe(paths: &Paths) -> std::io::Result<()> {
    for db in paths.dbs() {
        for p in [db.clone(), db.with_extension("db-wal"), db.with_extension("db-shm")] {
            match std::fs::remove_file(p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
    }
    Ok(())
}

impl Node {
    /// `service`: it goes on running.
    pub async fn open(paths: &Paths, lock: File, service: bool) -> anyhow::Result<Arc<Node>> {
        let (hub, events) = open_hub(paths).await.map_err(|e| anyhow::anyhow!("The zones can't be opened: {e}"))?;
        let kept = match hub.store.get(KEPT)? {
            Some(k) => serde_json::from_slice(&k).unwrap_or_default(),
            None => first(paths, &hub).await,
        };
        let node = Arc::new(Node {
            paths: paths.clone(),
            service,
            hub: RwLock::new(hub.clone()),
            kept: Mutex::new(kept.clone()),
            changes: watch::Sender::new(1),
            scanning: Default::default(),
            tasks: Default::default(),
            _lock: lock,
        });
        node.keep(|k| *k = kept).map_err(anyhow::Error::msg)?;
        node.follow(hub, events);
        node.listen();
        Ok(node)
    }

    fn hub(&self) -> Arc<Hub> {
        self.hub.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn kept(&self) -> Kept {
        self.kept.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn keep(&self, f: impl FnOnce(&mut Kept)) -> Result<()> {
        let mut k = self.kept.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut k);
        self.hub().store.set(KEPT, &serde_json::to_vec(&*k).expect("plain data")).map_err(text)?;
        self.changed();
        Ok(())
    }

    fn changed(&self) {
        self.changes.send_modify(|n| *n += 1);
    }

    fn task(self: &Arc<Self>, f: impl Future<Output = ()> + Send + 'static) {
        let mut t = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
        t.retain(|t| !t.is_finished());
        t.push(tokio::spawn(f).abort_handle());
    }

    /// Hear what the zones have to say, as long as they are open.
    fn follow(self: &Arc<Self>, hub: Arc<Hub>, mut events: mpsc::UnboundedReceiver<Event>) {
        let (mut news, mut progress) = (hub.news(), hub.progress());
        let (node, hub) = (Arc::downgrade(self), Arc::downgrade(&hub));
        self.task(async move {
            loop {
                tokio::select! {
                    Some(ev) = events.recv() => match ev {
                        // No names in the log.
                        Event::Question { .. } if hub.upgrade().is_some_and(|h| h.prefs().policy != RequestPolicy::AlwaysAuto) => {
                            tracing::info!("someone wants a file and waits for an answer: open the terminal UI, or run `sharezone-cli requests`")
                        }
                        Event::Question { .. } => {}
                        Event::Compare { .. } => tracing::info!("someone opened an invitation; it needs `sharezone-cli confirm`"),
                        Event::Removed { .. } => tracing::warn!("this device was removed from a zone"),
                        Event::NewWords { .. } => tracing::warn!("another device of yours made new recovery words; was that you? Answer with `sharezone-cli phrase`"),
                        Event::Copied { .. } => tracing::warn!("ShareZone's data from here is also in use on another device; in one of your zones, this one is a device of its own now, marked as a copy"),
                    },
                    Ok(()) = news.changed() => {}
                    Ok(()) = progress.changed() => {}
                    else => return,
                }
                match node.upgrade() {
                    Some(n) => n.changed(),
                    None => return,
                }
            }
        });
    }

    /// Before the program ends: tell the others, and let the next one open the zones.
    pub async fn close(&self) {
        self.tasks.lock().unwrap_or_else(|p| p.into_inner()).drain(..).for_each(|t| t.abort());
        let _ = std::fs::remove_file(self.paths.socket());
        let _ = tokio::time::timeout(CLOSING, self.hub().shut_down()).await;
    }

    // ------------------------------------------------------------ for other programs

    fn listen(self: &Arc<Self>) {
        let at = self.paths.socket();
        // Left over from a crash: with the lock, it's nobody's.
        let _ = std::fs::remove_file(&at);
        let l = match UnixListener::bind(&at) {
            Ok(l) => l,
            Err(e) => return tracing::warn!("other commands can't reach this one: {e}"),
        };
        // The folder is this user's only, too.
        let _ = std::fs::set_permissions(&at, std::os::unix::fs::PermissionsExt::from_mode(0o600));
        let node = Arc::downgrade(self);
        self.task(async move {
            loop {
                let Ok((conn, _)) = l.accept().await else {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                };
                let Some(node) = node.upgrade() else { return };
                tokio::spawn(async move {
                    if let Err(e) = node.serve(conn).await {
                        tracing::debug!("a command: {e}");
                    }
                });
            }
        });
    }

    /// One request per connection: a greeting, a line with the request, one with the answer.
    async fn serve(self: Arc<Self>, conn: UnixStream) -> std::io::Result<()> {
        let (r, mut w) = conn.into_split();
        let line = |v: &Value| format!("{v}\n");
        let hello = serde_json::to_value(Greeting { sharezone_cli: wire::VERSION.into() }).expect("plain data");
        w.write_all(line(&hello).as_bytes()).await?;
        let mut ask = String::new();
        if BufReader::new(r.take(MAX_REQUEST)).read_line(&mut ask).await? == 0 {
            return Ok(());
        }
        let r = match serde_json::from_str::<Request>(&ask) {
            Ok(r) => self.handle(r).await,
            Err(_) => Err("The service doesn't understand this. Restart it: sharezone-cli service restart".into()),
        };
        w.write_all(line(&serde_json::to_value(r).expect("plain data")).as_bytes()).await
    }

    // ------------------------------------------------------------ requests

    pub fn state(&self) -> State {
        // Before looking, so that nothing gets lost.
        let seen = *self.changes.borrow();
        let (hub, kept) = (self.hub(), self.kept());
        let zones = hub.zones();
        State {
            seen,
            me: hub.me().map(|m| (m.name, m.device)),
            old: self.paths.old_db().exists(),
            service: self.service,
            auto_get: zones.iter().map(|z| z.id).filter(|z| hub.store.auto_pull(z).unwrap_or(false)).collect(),
            zones,
            broken: hub.broken(),
            prefs: hub.prefs(),
            server: kept.server,
            folders: kept.folders,
            pairings: hub.pairings(),
            transfers: hub.transfers(),
            words: hub.words_questions(),
            received: self.paths.received(),
        }
    }

    #[allow(clippy::unit_arg)]
    pub async fn handle(self: &Arc<Self>, r: Request) -> Result<Value> {
        fn ok(v: impl Serialize) -> Result<Value> {
            serde_json::to_value(v).map_err(text)
        }
        let hub = self.hub();
        match r {
            Request::State => ok(self.state()),
            Request::Wait(seen) => {
                let _ = tokio::time::timeout(WAIT, self.changes.subscribe().wait_for(|n| *n != seen)).await;
                ok(())
            }
            Request::Files(zone) => {
                let me = hub.zone(&zone).ok_or("This zone is gone.")?.device;
                let files = hub.files(&zone);
                let mut local = hub.local(&zone, &files);
                ok(files.into_iter().map(|f| wire::File { mine: f.device == me, path: local.remove(&f.entry), shared: f }).collect::<Vec<_>>())
            }
            Request::Setup { name, device, words } => {
                if hub.me().is_some() && !hub.zones().is_empty() {
                    return Err("This device is set up already.".into());
                }
                ok(hub.introduce(&name, &device, &words).map_err(say)?)
            }
            Request::NewWords(words) => ok(hub.new_words(&words).await.map_err(say)?),
            Request::AnswerWords { id, yes } => ok(hub.answer_words(&id, yes).await.map_err(say)?),
            Request::Join { link, device, words } => {
                let parsed: Link = link.parse().map_err(say)?;
                let id = hub.join(&link, device.as_deref(), words.as_deref()).await.map_err(say)?;
                // One's own zones are there: new ones probably belong on the same server.
                if parsed.purpose != Purpose::Person && self.kept().server.is_empty() {
                    self.keep(|k| k.server = parsed.server)?;
                }
                ok(id)
            }
            Request::Invite { zone, kind } => {
                let valid = if matches!(kind.kind(), Kind::Person(_)) { PERSON_VALID } else { DEVICE_VALID };
                ok(hub.invite(zone, kind.kind(), valid).await.map_err(say)?)
            }
            Request::Confirm(number) => {
                let same = |s: &Stage| matches!(s, Stage::Compare { code, .. } if *code == number);
                let waiting: Vec<u64> = hub.pairings().iter().filter(|p| p.zone.is_some() && same(&p.stage)).map(|p| p.id).collect();
                match waiting[..] {
                    [id] => ok(hub.confirm_pairing(id)),
                    [] => Err("Nobody who opened a link from here has this number.".into()),
                    _ => Err("Several have this number. Take the invitations back and make new ones.".into()),
                }
            }
            Request::Cancel(id) => ok(hub.cancel_pairing(id)),
            Request::Linked => ok(hub.linked(Duration::from_secs(60)).await),
            Request::Create { name, server } => {
                if server.trim().is_empty() {
                    return Err("Which server? It passes messages on, and you or someone you know runs it.".into());
                }
                let server = hub::server_url(&server);
                let id = hub.create(&server, &name).await.map_err(say)?;
                self.keep(|k| k.server = server)?;
                ok(id)
            }
            Request::SetRole { zone, member, role } => ok(hub.set_role(&zone, &member, role).await.map_err(say)?),
            Request::Remove { zone, member } => ok(hub.remove_person(&zone, &member).await.map_err(say)?),
            Request::RemoveDevice { zone, device } => ok(hub.remove_device(&zone, &device).await.map_err(say)?),
            Request::Leave(zone) => match hub.zone(&zone) {
                Some(z) if z.is_in => ok(hub.leave(&zone).await.map_err(say)?),
                _ => ok(hub.forget(&zone).await.map_err(say)?),
            },
            Request::Change { zone, change } => {
                if let Some(on) = change.auto_get {
                    hub.store.set_auto_pull(&zone, on).map_err(text)?;
                    self.changed();
                }
                if change.name.is_some() || change.days.is_some() || change.strip_gps.is_some() {
                    let new = |s: &mut sharezone_accountless::log::Settings| {
                        s.name = change.name.map_or(std::mem::take(&mut s.name), |n| n.trim().to_string());
                        s.days = change.days.unwrap_or(s.days);
                        s.strip_gps = change.strip_gps.unwrap_or(s.strip_gps);
                    };
                    hub.change_settings(&zone, new).await.map_err(say)?;
                }
                ok(())
            }
            Request::Prefs(p) => ok(hub.set_prefs(p).await.map_err(say)?),
            Request::Server(s) => ok(self.keep(|k| k.server = hub::server_url(&s))?),
            Request::Share { zone, paths } => {
                self.may_share(&zone)?;
                let given = tokio::task::spawn_blocking(move || {
                    let mut g = Given::default();
                    for p in paths {
                        match scan::share(&hub, &zone, &p) {
                            Ok(scan::Share::New) => g.shared += 1,
                            Ok(scan::Share::Already) => g.already += 1,
                            Err(why) => g.failed.push((p, why)),
                        }
                    }
                    g
                });
                let given = given.await.map_err(text)?;
                self.hub().publish().await.map_err(say)?;
                self.changed();
                ok(given)
            }
            Request::Unshare(entry) => ok(hub.unshare(&entry).await.map_err(say)?),
            Request::Get { zone, entry } => ok(hub.download(zone, entry).await.map_err(say)?),
            Request::Stop(id) => ok(hub.stop(id)),
            Request::Decide { id, yes } => ok(hub.decide(id, yes)),
            Request::AddFolder { path, zone } => {
                self.may_share(&zone)?;
                if self.kept().folders.iter().any(|f| f.path == path && f.zone == Some(zone)) {
                    return Err("That folder is already watched for this zone.".into());
                }
                let f = Folder { id: uuid::Uuid::new_v4().simple().to_string(), path, zone: Some(zone) };
                self.adopt(vec![f]).await?;
                ok(())
            }
            Request::TakeFolders(zone) => {
                self.may_share(&zone)?;
                let homeless = self.kept().folders.into_iter().filter(|f| f.zone.is_none_or(|z| hub.zone(&z).is_none()));
                let new: Vec<Folder> = homeless.map(|f| Folder { zone: Some(zone), ..f }).collect();
                let n = new.len();
                self.adopt(new).await?;
                ok(n)
            }
            Request::RemoveFolder { path, zone } => {
                let which = |f: &Folder| f.path == path && (zone.is_none() || f.zone == zone);
                let going: Vec<Folder> = self.kept().folders.into_iter().filter(which).collect();
                if going.is_empty() {
                    return Err("That folder isn't watched.".into());
                }
                self.keep(|k| k.folders.retain(|f| !which(f)))?;
                ok(going.iter().for_each(|f| scan::forget(&hub, f)))
            }
            Request::Sync => {
                let n = self.look().await?;
                hub.sync().await.map_err(say)?;
                ok(n)
            }
            Request::News => ok(hub.sync().await.map_err(say)?),
            Request::Forget { anyway } => {
                if let Err(e) = hub.leave_all().await {
                    tracing::info!("leaving the zones: {e}");
                    if !anyway {
                        return ok(false);
                    }
                }
                let _one = self.scanning.lock().await;
                let _ = tokio::time::timeout(CLOSING, hub.shut_down()).await;
                wipe(&self.paths).map_err(text)?;
                let (new, events) = open_hub(&self.paths).await.map_err(say)?;
                *self.hub.write().unwrap_or_else(|p| p.into_inner()) = new.clone();
                self.follow(new, events);
                self.keep(|k| *k = Kept::default())?;
                ok(true)
            }
        }
    }

    fn may_share(&self, zone: &ZoneId) -> Result<()> {
        match self.hub().zone(zone) {
            None => Err("This zone is gone.".into()),
            Some(z) if !z.is_in => Err("You're no longer in this zone.".into()),
            Some(z) if !z.can_share() => Err("You can only look in this zone, not share.".into()),
            _ => Ok(()),
        }
    }

    // ------------------------------------------------------------ folders

    /// Watch folders from now on; one with the same id is replaced. What's there now counts as
    /// seen.
    async fn adopt(self: &Arc<Self>, new: Vec<Folder>) -> Result<()> {
        let _one = self.scanning.lock().await;
        let (hub, received, add) = (self.hub(), self.paths.received(), new.clone());
        let r = tokio::task::spawn_blocking(move || {
            add.iter().try_for_each(|f| {
                scan::forget(&hub, f);
                scan::baseline(&hub, f, &received).map_err(|e| format!("{}: {e}", f.path.display()))
            })
        });
        r.await.map_err(text)??;
        self.keep(|k| {
            k.folders.retain(|f| new.iter().all(|n| n.id != f.id));
            // One that waited for a zone has it now.
            k.folders.retain(|f| f.zone.is_some() || new.iter().all(|n| n.path != f.path));
            k.folders.extend(new);
        })
    }

    /// Look for new files and tell the others. Returns how many there were.
    async fn look(self: &Arc<Self>) -> Result<usize> {
        let _one = self.scanning.lock().await;
        let (hub, folders, received) = (self.hub(), self.kept().folders, self.paths.received());
        let h = hub.clone();
        let r = tokio::task::spawn_blocking(move || scan::scan(&h, &folders, &received)).await.map_err(text)?;
        if r.failed > 0 {
            tracing::warn!("{} file(s) or folder(s) can't be read", r.failed);
        }
        let told = hub.publish().await.map_err(say)?;
        if told + r.gone > 0 {
            tracing::info!("shared {told} new file(s); {} deleted", r.gone);
            self.changed();
        }
        Ok(told)
    }

    /// What the service and an open terminal UI do all the time.
    pub fn work(self: &Arc<Self>) {
        let node = Arc::downgrade(self);
        self.task(async move {
            let mut synced = tokio::time::Instant::now();
            loop {
                let Some(n) = node.upgrade() else { return };
                if let Err(e) = n.look().await {
                    tracing::warn!("sharing new files: {e}");
                }
                if synced.elapsed() > SYNC_EVERY {
                    synced = tokio::time::Instant::now();
                    if let Err(e) = n.hub().sync().await {
                        tracing::info!("the server can't be reached: {e}");
                    }
                }
                drop(n);
                tokio::time::sleep(SCAN_EVERY).await;
            }
        });
    }
}

/// The first start of this version: take over what the one with accounts had and is of use.
async fn first(paths: &Paths, hub: &Arc<Hub>) -> Kept {
    let Some(old) = paths.old() else { return Kept::default() };
    if let Some(policy) = RequestPolicy::parse(&old.policy)
        && let Err(e) = hub.set_prefs(Prefs { policy, ..hub.prefs() }).await
    {
        tracing::warn!("taking over the settings: {e}");
    }
    let mut folders: Vec<Folder> = vec![];
    for f in old.folders {
        if folders.iter().all(|o| o.path != f.path) {
            folders.push(Folder { id: uuid::Uuid::new_v4().simple().to_string(), path: f.path, zone: None });
        }
    }
    Kept { server: old.server, folders }
}
