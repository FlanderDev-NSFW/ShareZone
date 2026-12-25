//! All zones of a device together, for the apps: opens them, keeps them up to date, shares this
//! device's files, downloads those of others, and handles invitations and questions. Knows
//! nothing about folders, windows or notifications.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sharezone_core::{Conditions, EntryMeta, KeyWrapper, RequestPolicy, store::Store, store::now_ms};
use sharezone_crypto::DeviceKey;
use sharezone_proto::{DeviceId, EntryId, ZoneId, ZoneRole};
use tokio::{
    sync::{Notify, mpsc, oneshot, watch},
    task::{AbortHandle, JoinSet},
};

use crate::{
    Error, Result,
    disk::{self, Disk},
    join::{Extra, Invite, Join, Kind, Link, Purpose},
    live::Live,
    log::{MAX_NAME, Settings},
    phrase,
    transfer::{Ask, Config, Offer, Online, Opener, Rules, Sending, Verdict, by_path, verdict},
    wake::Push,
    zone::{Me, Person, Shared, Zone},
};

/// How long an invitation for a person stays open, as long as the app runs.
pub const PERSON_VALID: Duration = Duration::from_secs(24 * 3600);
/// The same for one's own devices, which are usually at hand.
pub const DEVICE_VALID: Duration = Duration::from_secs(3600);
/// Files to tell the others about with one message.
const BATCH: u32 = 200;

const ME: &str = "hub.me";
const PREFS: &str = "hub.prefs";

fn leaving(zone: &ZoneId) -> String {
    format!("hub.leaving.{zone}")
}

/// Set once the user was told.
fn removed(zone: &ZoneId) -> String {
    format!("hub.removed.{zone}")
}

/// How this device deals with requests, and what it shows of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub policy: RequestPolicy,
    /// Don't send while on a metered network, and don't download by itself.
    pub wifi_only: bool,
    pub pause_on_low_battery: bool,
    /// Remove location data from photos shared from now on.
    pub strip_gps: bool,
    /// Everything through the relay: the others don't learn this device's IP address.
    pub relay_only: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { policy: RequestPolicy::OwnAuto, wifi_only: false, pause_on_low_battery: true, strip_gps: false, relay_only: false }
    }
}

/// Asks the platform for the situation right now.
pub type Situation = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Conditions> + Send>> + Send + Sync>;

/// A finished download.
#[derive(Debug, Clone)]
pub struct Arrived {
    pub zone: ZoneId,
    pub entry: EntryId,
    pub path: PathBuf,
    pub meta: EntryMeta,
    /// Whose device it came from.
    pub who: String,
    /// Not asked for just now, but because the user wants everything from this zone.
    pub by_itself: bool,
}

/// Puts a finished download where it belongs, and says where that is.
pub type Keep = Arc<dyn Fn(Arrived) -> Pin<Box<dyn Future<Output = Result<PathBuf>> + Send>> + Send + Sync>;

/// What differs between the platforms.
pub struct Platform {
    /// Where downloads are written to.
    pub downloads: PathBuf,
    pub situation: Situation,
    /// Paths of files to share may be something else than that, like Android's `content://`.
    pub open: Opener,
    /// `None`: finished downloads stay where they are.
    pub keep: Option<Keep>,
    /// `false`: nobody hears of this device before [`Hub::wake`].
    pub awake: bool,
}

impl Platform {
    pub fn new(downloads: PathBuf, situation: Situation) -> Platform {
        Platform { downloads, situation, open: by_path(), keep: None, awake: true }
    }
}

/// Something the user may want to be told while the app isn't visible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Someone wants a file, see [`Transfer`].
    Question { transfer: u64, who: String, file: String },
    /// Someone opened an invitation; the codes have to be compared, see [`Pairing`].
    Compare { who: String, zone: String },
    /// This device is no longer in a zone, and it wasn't this device's user who left.
    Removed { zone: String },
    /// Another device of the user made new recovery words, see [`Hub::words_questions`].
    NewWords { made_on: String },
    /// This device's data is in use elsewhere, too, so here it goes on as another device.
    Copied { zone: String },
}

/// Were the recovery words that another device made really the user's?
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WordsQuestion {
    pub id: String,
    /// Names of the devices.
    pub made_on: String,
    /// Names of the zones.
    pub zones: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Looking for the other device, or waiting for its user.
    Asking,
    Moving,
    Failed(String),
    /// Someone else wants this file; see [`Hub::decide`].
    Question,
}

/// A download that is running or failed, or a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transfer {
    pub id: u64,
    pub zone: ZoneId,
    pub entry: EntryId,
    pub name: String,
    pub who: String,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
}

enum Control {
    None,
    Stop(AbortHandle),
    Answer(oneshot::Sender<bool>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    /// For the other side.
    Waiting,
    /// Both sides see `code`; the inviter's user has to say whether it's the same.
    Compare { who: String, device: String, code: String },
    Working,
    Done(ZoneId),
    Failed(String),
}

/// An invitation from here, or a link that was opened here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    pub id: u64,
    /// Set for an invitation from here.
    pub zone: Option<ZoneId>,
    pub purpose: Purpose,
    pub link: String,
    pub until: i64,
    /// Who opened an invitation from here, once someone has.
    pub who: Option<String>,
    pub stage: Stage,
}

/// With the way to answer for the user, and to end the task.
type Running = (Pairing, Option<oneshot::Sender<bool>>, Option<AbortHandle>);

/// What an app shows of a zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneView {
    pub id: ZoneId,
    pub settings: Settings,
    /// Everyone, this device's user first.
    pub people: Vec<Person>,
    pub role: Option<ZoneRole>,
    /// `false`: removed or left; what's known is still there.
    pub is_in: bool,
    /// Left, but the others don't know yet.
    pub leaving: bool,
    pub device: DeviceId,
    /// Devices that can be reached, as far as they said so.
    pub here: HashSet<DeviceId>,
    pub last_contact: Option<i64>,
    pub problem: Option<String>,
    /// What doesn't work although the server answers, for the user.
    pub notice: Option<String>,
    /// The user's recovery words are known not to bring them back into this zone. New ones do.
    pub words_missing: bool,
}

impl ZoneView {
    pub fn can_share(&self) -> bool {
        self.is_in && self.role.is_some_and(|r| r >= ZoneRole::Member)
    }

    pub fn owner(&self) -> bool {
        self.is_in && self.role == Some(ZoneRole::Owner)
    }

    /// Whom to show for a device.
    pub fn whose(&self, device: &str) -> String {
        if device == self.device {
            return "this device".into();
        }
        match self.people.iter().find_map(|p| Some((p, p.devices.get(device)?))) {
            Some((p, name)) if p.me => name.clone(),
            Some((p, name)) => format!("{} ({name})", p.label()),
            None => "a device that has left".into(),
        }
    }
}

struct Open {
    on: Arc<Online>,
    words_missing: AtomicBool,
    live: Mutex<Option<Live>>,
    pull: Notify,
    tasks: Mutex<JoinSet<()>>,
}

pub struct Hub {
    pub store: Store,
    disk: Arc<Disk>,
    platform: Platform,
    awake: AtomicBool,
    zones: Mutex<Vec<Arc<Open>>>,
    /// Zones on disk that can't be opened, and why.
    broken: Mutex<Vec<(ZoneId, String)>>,
    me: Mutex<Option<Me>>,
    prefs: Mutex<Prefs>,
    /// The recovery phrase's key pair, until the program ends; only the public half is kept.
    secret: Mutex<Option<DeviceKey>>,
    transfers: Mutex<BTreeMap<u64, (Transfer, Control)>>,
    pairings: Mutex<BTreeMap<u64, Running>>,
    next: Mutex<u64>,
    news: watch::Sender<u64>,
    progress: watch::Sender<()>,
    events: mpsc::UnboundedSender<Event>,
    publishing: tokio::sync::Mutex<()>,
    /// Other zones that a new device of one's own is still being let into.
    linking: watch::Sender<usize>,
    /// Questions about recovery words that the user was told of.
    told_words: Mutex<HashSet<String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn stored<T>(r: std::result::Result<T, impl std::fmt::Display>) -> Result<T> {
    r.map_err(|e| Error::Disk(e.to_string()))
}

/// For the user, who doesn't know what a mailbox is.
pub fn explain(e: &Error) -> String {
    match e {
        Error::NotAllowed => "You're not allowed to do that in this zone.".into(),
        Error::LinkUsedTwice => "Someone else has opened this link, too. Don't use it; make a new one.".into(),
        Error::TimedOut => "The other side didn't answer in time. Try again with a new link.".into(),
        Error::Declined => "The other side said no. If the codes differed, try again with a new link.".into(),
        Error::WrongPhrase => "This recovery phrase doesn't belong to anyone in this zone.".into(),
        Error::Server(_) => "The server can't be reached.".into(),
        Error::Invalid("link") => "This isn't a complete ShareZone link.".into(),
        Error::Invalid(why) if why.contains("recovery phrase") => format!("{}{}.", why[..1].to_uppercase(), &why[1..]),
        Error::Transfer(why) => why.clone(),
        e => e.to_string(),
    }
}

/// What was changed is written down, and the others are told later.
fn told(r: Result<()>) -> Result<()> {
    match r {
        Err(e @ (Error::Server(_) | Error::Full)) => {
            tracing::info!("the others hear of a change later: {e}");
            Ok(())
        }
        r => r,
    }
}

/// Everything through a relay on this very computer makes no sense, and a test server has none.
/// With the server's access code, if it has one.
fn relay_of(server: &str) -> Option<(String, Option<String>)> {
    let (scheme, rest) = server.split_once("://").unwrap_or(("https", server));
    let (host, code) = rest.split_once('/').unwrap_or((rest, ""));
    let local = ["localhost", "127.", "[::1]"].iter().any(|l| host.starts_with(l));
    (!local).then(|| (format!("{scheme}://{host}"), Some(code.trim_matches('/').to_string()).filter(|c| !c.is_empty())))
}

/// As the user typed it.
pub fn server_url(typed: &str) -> String {
    let s = typed.trim().trim_end_matches('/');
    if s.contains("://") { s.into() } else { format!("https://{s}") }
}

fn name(typed: &str) -> Result<String> {
    let s = typed.trim();
    match s.len() {
        0 => Err(Error::Invalid("a name is missing")),
        1..=MAX_NAME => Ok(s.into()),
        _ => Err(Error::Invalid("the name is too long")),
    }
}

/// Not a path, but something that only the platform can open. Whether it's still there would
/// take too long to ask each time.
fn is_address(p: &Path) -> bool {
    p.to_str().is_some_and(|s| s.starts_with("content://"))
}

impl Hub {
    /// `folder` holds the device's data (`None`: in memory). Opens the zones in it.
    pub async fn open(folder: Option<&Path>, wrapper: Option<&dyn KeyWrapper>, downloads: PathBuf, situation: Situation) -> Result<(Arc<Hub>, mpsc::UnboundedReceiver<Event>)> {
        Self::open_on(folder, wrapper, Platform::new(downloads, situation)).await
    }

    pub async fn open_on(folder: Option<&Path>, wrapper: Option<&dyn KeyWrapper>, platform: Platform) -> Result<(Arc<Hub>, mpsc::UnboundedReceiver<Event>)> {
        let disk = Arc::new(Disk::open(folder.map(|f| f.join("zones.db")).as_deref(), wrapper)?);
        let store = match folder.map(|f| f.join("index.db")) {
            Some(p) => {
                disk::private(&p).map_err(|e| Error::Disk(e.to_string()))?;
                stored(Store::open(&p))?
            }
            None => stored(Store::in_memory())?,
        };
        fn kept<T: for<'a> Deserialize<'a>>(store: &Store, k: &str) -> Option<T> {
            serde_json::from_slice(&store.get(k).ok()??).ok()
        }
        let (events, rx) = mpsc::unbounded_channel();
        let hub = Arc::new(Hub {
            me: Mutex::new(kept(&store, ME)),
            prefs: Mutex::new(kept(&store, PREFS).unwrap_or_default()),
            store,
            disk,
            awake: AtomicBool::new(platform.awake),
            platform,
            zones: Default::default(),
            broken: Default::default(),
            secret: Default::default(),
            transfers: Default::default(),
            pairings: Default::default(),
            next: Mutex::new(1),
            news: watch::Sender::new(0),
            progress: watch::Sender::new(()),
            events,
            publishing: Default::default(),
            linking: watch::Sender::new(0),
            told_words: Default::default(),
        });
        stored(hub.store.prune())?;
        hub.open_zones().await?;
        Ok((hub, rx))
    }

    async fn open_zones(self: &Arc<Self>) -> Result<()> {
        lock(&self.broken).clear();
        for id in self.disk.zones()? {
            let r = async { self.bring_up(self.disk.load(&id)?).await }.await;
            if let Err(e) = r {
                tracing::error!("a zone can't be opened: {e}");
                lock(&self.broken).push((id, e.to_string()));
            }
        }
        if lock(&self.broken).is_empty() {
            self.disk.up_to_date()?;
        }
        self.bump();
        Ok(())
    }

    /// Something in the lists changed; the number only goes up.
    pub fn news(&self) -> watch::Receiver<u64> {
        self.news.subscribe()
    }

    /// Transfers or invitations moved on.
    pub fn progress(&self) -> watch::Receiver<()> {
        self.progress.subscribe()
    }

    fn bump(&self) {
        self.news.send_modify(|n| *n += 1);
    }

    fn id(&self) -> u64 {
        let mut n = lock(&self.next);
        *n += 1;
        *n
    }

    // ------------------------------------------------------------ this person

    pub fn me(&self) -> Option<Me> {
        lock(&self.me).clone()
    }

    fn set_me(&self, me: Me) -> Result<()> {
        stored(self.store.set(ME, &serde_json::to_vec(&me).expect("plain data")))?;
        *lock(&self.me) = Some(me);
        Ok(())
    }

    /// The first start, or a new name or phrase. Zones that there are already keep what they have.
    pub fn introduce(&self, person: &str, device: &str, words: &str) -> Result<()> {
        let key = phrase::key(words)?;
        self.set_me(Me { name: name(person)?, device: name(device)?, phrase: key.id() })?;
        *lock(&self.secret) = Some(key);
        self.bump();
        Ok(())
    }

    /// Whether the phrase was typed since the program started, so that it needn't be again.
    pub fn knows_phrase(&self) -> bool {
        lock(&self.secret).is_some()
    }

    /// New recovery words, for all zones that this device is in. The old ones aren't taken back:
    /// whoever has them can still use them. The user's other devices ask whether it's all right.
    /// Returns the names of zones where it didn't work.
    pub async fn new_words(self: &Arc<Self>, words: &str) -> Result<Vec<String>> {
        let key = phrase::key(words)?;
        let me = self.me().ok_or(Error::Invalid("a name is missing"))?;
        let id = key.id();
        self.set_me(Me { phrase: id.clone(), ..me })?;
        *lock(&self.secret) = Some(key);
        Ok(self.use_words(&id).await)
    }

    /// Have the words with this public key work in all zones. Returns where it didn't.
    async fn use_words(self: &Arc<Self>, phrase: &str) -> Vec<String> {
        let mut failed = vec![];
        for o in self.all().into_iter().filter(|o| o.on.is_in()) {
            if o.on.words_hold(phrase, None).await != Some(true)
                && let Err(e) = told(o.on.change(|z| z.make_words(phrase)).await)
            {
                tracing::warn!("new recovery words for a zone: {e}");
                failed.push(o.on.settings().name);
            }
            self.look_at_words(&o).await;
        }
        self.bump();
        failed
    }

    /// Recovery words that other devices of the user made. Those for several zones are one
    /// question.
    pub fn words_questions(&self) -> Vec<WordsQuestion> {
        let mut all: BTreeMap<String, WordsQuestion> = BTreeMap::new();
        for o in self.all().into_iter().filter(|o| o.on.is_in()) {
            for w in o.on.new_words() {
                let id = w.phrase.unwrap_or(w.key);
                let q = all.entry(id.clone()).or_insert(WordsQuestion { id, made_on: w.made_on, zones: vec![] });
                q.zones.push(o.on.settings().name);
            }
        }
        all.into_values().collect()
    }

    /// `yes`: they are used from now on, also for other zones. No: they are gone, and the devices
    /// that made them, too.
    pub async fn answer_words(self: &Arc<Self>, id: &str, yes: bool) -> Result<()> {
        // Those for the other zones may just be arriving.
        let _ = self.sync().await;
        let mut phrase = None;
        for o in self.all().into_iter().filter(|o| o.on.is_in()) {
            for w in o.on.new_words().into_iter().filter(|w| w.phrase.as_deref().unwrap_or(&w.key) == id) {
                told(o.on.change(|z| if yes { z.agree_to_words(&w.key) } else { z.refuse_words(&w.key) }).await)?;
                phrase = w.phrase;
            }
        }
        if let (true, Some(p), Some(me)) = (yes, phrase, self.me()) {
            if me.phrase != p {
                self.set_me(Me { phrase: p.clone(), ..me })?;
                lock(&self.secret).take();
            }
            self.use_words(&p).await;
        }
        self.bump();
        Ok(())
    }

    async fn look_at_words(&self, o: &Open) {
        let secret = lock(&self.secret).as_ref().map(|k| DeviceKey::from_seed(&k.seed()));
        let Some(me) = self.me() else { return };
        let missing = o.on.is_in() && o.on.words_hold(&me.phrase, secret.as_ref()).await == Some(false);
        if o.words_missing.swap(missing, Relaxed) != missing {
            self.bump();
        }
    }

    pub fn prefs(&self) -> Prefs {
        *lock(&self.prefs)
    }

    pub async fn set_prefs(self: &Arc<Self>, p: Prefs) -> Result<()> {
        stored(self.store.set(PREFS, &serde_json::to_vec(&p).expect("plain data")))?;
        let before = std::mem::replace(&mut *lock(&self.prefs), p);
        if before.relay_only != p.relay_only {
            // Only at the start of a connection can that be chosen.
            self.close_zones().await;
            self.open_zones().await?;
        }
        self.bump();
        Ok(())
    }

    // ------------------------------------------------------------ zones

    fn open_one(&self, id: &ZoneId) -> Result<Arc<Open>> {
        lock(&self.zones).iter().find(|o| o.on.zone_id() == *id).cloned().ok_or(Error::Invalid("the zone isn't open"))
    }

    fn all(&self) -> Vec<Arc<Open>> {
        lock(&self.zones).clone()
    }

    pub fn zones(&self) -> Vec<ZoneView> {
        self.all().iter().map(|o| self.view(o)).collect()
    }

    pub fn zone(&self, id: &ZoneId) -> Option<ZoneView> {
        self.open_one(id).ok().map(|o| self.view(&o))
    }

    /// Zones that are there but can't be opened, and why.
    pub fn broken(&self) -> Vec<(ZoneId, String)> {
        lock(&self.broken).clone()
    }

    fn view(&self, o: &Open) -> ZoneView {
        let (on, id) = (&o.on, o.on.zone_id());
        let people = on.people();
        let (last_contact, problem) = on.contact();
        ZoneView {
            id,
            settings: on.settings(),
            role: people.first().filter(|p| p.me).map(|p| p.role),
            people,
            is_in: on.is_in(),
            leaving: self.store.get(&leaving(&id)).ok().flatten().is_some(),
            device: on.device().clone(),
            here: on.here(),
            last_contact,
            problem,
            notice: on.notice(),
            words_missing: o.words_missing.load(Relaxed),
        }
    }

    /// Newest first.
    pub fn files(&self, zone: &ZoneId) -> Vec<Shared> {
        self.open_one(zone).map(|o| o.on.files()).unwrap_or_default()
    }

    pub fn preview(&self, zone: &ZoneId, hash: &str) -> Option<Vec<u8>> {
        self.open_one(zone).ok()?.on.preview(hash)
    }

    /// Where listed files are on this device: its own, and those that were downloaded.
    pub fn local(&self, zone: &ZoneId, files: &[Shared]) -> HashMap<EntryId, PathBuf> {
        let Ok(o) = self.open_one(zone) else { return HashMap::new() };
        let mut mine = o.on.mine();
        let mut find = |f: &Shared| match f.device == *o.on.device() {
            true => mine.remove(&f.entry),
            false => self.store.download_path(&f.entry).ok().flatten().map(PathBuf::from),
        };
        files.iter().filter_map(|f| Some((f.entry, find(f).filter(|p| is_address(p) || p.exists())?))).collect()
    }

    pub async fn create(self: &Arc<Self>, server: &str, zone: &str) -> Result<ZoneId> {
        let me = self.me().ok_or(Error::Invalid("a name is missing"))?;
        let (server, zone) = (server_url(server), name(zone)?);
        // Better now than a zone that nobody can ever be invited to.
        crate::mailbox::check_server(&server).await?;
        self.add(Zone::create(&server, &zone, &me)?).await
    }

    async fn add(self: &Arc<Self>, z: Zone) -> Result<ZoneId> {
        let id = z.log.zone;
        stored(self.store.ensure_zone(&id))?;
        if z.log.member_of(&z.key.id()).is_some_and(|(_, m)| m.role == ZoneRole::Viewer) {
            stored(self.store.set_zone_publish(&id, false))?;
        }
        self.bring_up(z).await?;
        self.bump();
        Ok(id)
    }

    async fn bring_up(self: &Arc<Self>, z: Zone) -> Result<()> {
        let hub = Arc::downgrade(self);
        let rules: Rules = Arc::new(move |own| {
            let hub = hub.upgrade();
            Box::pin(async move {
                let Some(hub) = hub else { return Verdict::Refuse("shutting down".into()) };
                let (p, now) = (hub.prefs(), (hub.platform.situation)().await);
                if p.wifi_only && now.metered {
                    Verdict::Refuse("the other device doesn't send on a metered connection".into())
                } else if p.pause_on_low_battery && now.low_battery {
                    Verdict::Refuse("the other device's battery is low".into())
                } else {
                    verdict(p.policy, own)
                }
            })
        });
        let (relay_url, relay_code) = relay_of(&z.server).unzip();
        let cfg = Config { relay_only: self.prefs().relay_only && relay_url.is_some(), relay_url, relay_code: relay_code.flatten(), download_dir: self.platform.downloads.clone(), rules, disk: Some(self.disk.clone()), open: self.platform.open.clone() };
        let (on, asks) = Online::start(z, cfg).await?;
        let o = Arc::new(Open { words_missing: AtomicBool::new(false), live: Mutex::new(self.awake.load(Relaxed).then(|| on.live())), on, pull: Notify::new(), tasks: Default::default() });
        {
            let mut t = lock(&o.tasks);
            t.spawn(answer(Arc::downgrade(self), o.on.zone_id(), asks));
            t.spawn(follow(Arc::downgrade(self), Arc::downgrade(&o)));
            t.spawn(pull(Arc::downgrade(self), Arc::downgrade(&o)));
            let (hub, mut sending) = (Arc::downgrade(self), o.on.sending());
            t.spawn(async move {
                while sending.changed().await.is_ok() {
                    let Some(h) = hub.upgrade() else { return };
                    h.progress.send_replace(());
                }
            });
        }
        lock(&self.zones).push(o);
        Ok(())
    }

    async fn close(o: &Open) {
        lock(&o.tasks).abort_all();
        lock(&o.live).take();
        o.on.goodbye().await;
        o.on.close().await;
    }

    async fn close_zones(&self) {
        let all = std::mem::take(&mut *lock(&self.zones));
        futures_util::future::join_all(all.iter().map(|o| Self::close(o))).await;
    }

    /// Before the program ends: the others needn't find out by themselves that it's gone.
    pub async fn shut_down(&self) {
        let running: Vec<u64> = lock(&self.pairings).keys().copied().collect();
        running.into_iter().for_each(|id| self.cancel_pairing(id));
        self.close_zones().await;
    }

    /// Before the computer sleeps, or the app isn't needed any more for now. Whoever has this
    /// device's [`Push`] can still wake it.
    pub async fn sleep(&self) {
        self.awake.store(false, Relaxed);
        let all = self.all();
        all.iter().for_each(|o| drop(lock(&o.live).take()));
        futures_util::future::join_all(all.iter().map(|o| o.on.goodbye())).await;
    }

    /// Also after the network changed, where the system doesn't tell programs by itself.
    pub fn wake(&self) {
        self.awake.store(true, Relaxed);
        for o in self.all() {
            *lock(&o.live) = Some(o.on.live());
            o.pull.notify_one();
            tokio::spawn(async move { o.on.endpoint().network_change().await });
        }
    }

    /// Where this device can be woken for a zone, and whether it should get a new address
    /// because someone who knows this one has left. [`Hub::news`] tells of that.
    pub fn push(&self, zone: &ZoneId) -> Option<(Push, bool)> {
        self.open_one(zone).ok()?.on.push()
    }

    /// Each zone should have its own address: people in two of them needn't know that it's the
    /// same device.
    pub async fn set_push(&self, zone: &ZoneId, push: Option<Push>) -> Result<()> {
        let o = self.open_one(zone)?;
        told(o.on.set_push(push).await)
    }

    /// Something came in at a push address. Is it someone who wants this device to
    /// [`Hub::wake`]? Returns the zone they are in.
    pub fn knocked(&self, message: &[u8]) -> Option<ZoneId> {
        self.all().iter().find(|o| o.on.is_in() && o.on.knocked(message)).map(|o| o.on.zone_id())
    }

    /// Look for news in all zones now.
    pub async fn sync(&self) -> Result<()> {
        let all = self.all();
        let r = futures_util::future::join_all(all.iter().map(|o| o.on.sync())).await;
        self.bump();
        r.into_iter().collect()
    }

    /// Change something in a zone; the others hear of it at once, or as soon as they can.
    async fn change(&self, zone: &ZoneId, f: impl FnOnce(&mut Zone) -> Result<()>) -> Result<()> {
        let o = self.open_one(zone)?;
        told(o.on.change(f).await)
    }

    pub async fn change_settings(&self, zone: &ZoneId, f: impl FnOnce(&mut Settings)) -> Result<()> {
        self.change(zone, |z| z.change_settings(f)).await
    }

    pub async fn set_role(&self, zone: &ZoneId, member: &str, role: ZoneRole) -> Result<()> {
        self.change(zone, |z| z.set_role(member, role)).await
    }

    pub async fn remove_person(&self, zone: &ZoneId, member: &str) -> Result<()> {
        self.change(zone, |z| z.remove(member).map(|_| ())).await
    }

    pub async fn remove_device(&self, zone: &ZoneId, device: &str) -> Result<()> {
        self.change(zone, |z| z.remove_device(device).map(|_| ())).await
    }

    /// Leave a zone and forget it, once the others know.
    pub async fn leave(self: &Arc<Self>, zone: &ZoneId) -> Result<()> {
        stored(self.store.set(&leaving(zone), b"1"))?;
        let o = self.open_one(zone)?;
        match o.on.change(|z| z.leave()).await {
            Ok(()) => self.forget(zone).await,
            // `follow` does the rest as soon as the server answers.
            Err(Error::Server(_) | Error::Full) => {
                self.bump();
                Ok(())
            }
            Err(e) => {
                stored(self.store.remove(&leaving(zone)))?;
                Err(e)
            }
        }
    }

    /// Take this device out of all zones: with its user, where it's their only one. An error means
    /// that others may not know; calling it again tells them.
    pub async fn leave_all(&self) -> Result<()> {
        let mut r = Ok(());
        for o in self.all() {
            let last = o.on.people().first().is_none_or(|p| p.devices.len() < 2);
            let done = match o.on.is_in() {
                true if last => o.on.change(|z| z.leave()).await,
                true => o.on.change(|z| z.remove_device(&z.key.id()).map(|_| ())).await,
                false => o.on.sync().await,
            };
            // A zone that this device was removed from before has nothing to be told.
            if let Err(e) = done
                && self.view(&o).problem.is_some()
            {
                r = Err(e);
            }
        }
        r
    }

    /// Remove a zone from this device only. The files stay where they are.
    pub async fn forget(self: &Arc<Self>, zone: &ZoneId) -> Result<()> {
        let o = {
            let mut z = lock(&self.zones);
            z.iter().position(|o| o.on.zone_id() == *zone).map(|i| z.remove(i))
        };
        lock(&self.broken).retain(|(z, _)| z != zone);
        self.stop_all(|t| t.zone == *zone);
        // On its own: this may be one of the tasks that closing ends.
        let (hub, zone) = (self.clone(), *zone);
        let done = tokio::spawn(async move {
            if let Some(o) = o {
                Self::close(&o).await;
            }
            hub.disk.forget(&zone)?;
            stored(hub.store.forget_zone(&zone))?;
            stored(hub.store.remove(&leaving(&zone)))?;
            stored(hub.store.remove(&removed(&zone)))?;
            hub.bump();
            Ok(())
        });
        done.await.map_err(|e| Error::Disk(e.to_string()))?
    }

    // ------------------------------------------------------------ sharing

    /// Whether photos should lose their location data: this user or any of the zones wants it.
    pub fn strip_gps(&self) -> bool {
        self.prefs().strip_gps || self.all().iter().any(|o| o.on.is_in() && o.on.settings().strip_gps)
    }

    /// Tell the others about files that are new or gone, as the store has them. Returns how many
    /// were new.
    pub async fn publish(&self) -> Result<usize> {
        let _one = self.publishing.lock().await;
        let mut n = 0;
        let mut r = Ok(());
        for o in self.all() {
            match self.publish_in(&o).await {
                Ok(m) => n += m,
                Err(e) => r = Err(e),
            }
        }
        r.map(|()| n)
    }

    async fn publish_in(&self, o: &Open) -> Result<usize> {
        let (on, zone) = (&o.on, o.on.zone_id());
        if !self.view(o).can_share() {
            return Ok(0);
        }
        for (entry, path) in on.mine() {
            if let Some(now) = stored(self.store.own_file(&entry))?.map(PathBuf::from).filter(|now| *now != path) {
                on.moved(&entry, &now)?;
            }
        }
        let gone = stored(self.store.pending_deletes(&zone))?;
        if !gone.is_empty() {
            told(on.withdraw_all(&gone).await)?;
            gone.iter().try_for_each(|e| stored(self.store.set_publication_state(e, "deleted")))?;
        }
        let valid = Duration::from_secs(u64::from(on.settings().days) * 86400);
        let mut n = 0;
        loop {
            let mut offers = vec![];
            for p in stored(self.store.pending_publications(&zone, BATCH))? {
                let Some(f) = stored(self.store.local_file(p.local_id))? else { continue };
                let Some(hash) = f.hash else { continue };
                let meta = EntryMeta { name: f.file.name, size: f.file.size, mime: f.file.mime, kind: f.file.kind, blake3: hex::encode(hash), taken_at: f.file.taken_at };
                offers.push(Offer { entry: p.entry_id, path: f.file.uri.into(), meta, valid, strip: f.gps_stripped, preview: p.thumb });
            }
            if offers.is_empty() {
                return Ok(n);
            }
            let entries: Vec<EntryId> = offers.iter().map(|o| o.entry).collect();
            told(on.offer_all(offers).await)?;
            entries.iter().try_for_each(|e| stored(self.store.set_publication_state(e, "published")))?;
            n += entries.len();
        }
    }

    /// Take a file of this device out of its zone. It stays where it is.
    pub async fn unshare(&self, entry: &EntryId) -> Result<()> {
        stored(self.store.set_publication_state(entry, "delete_pending"))?;
        self.publish().await?;
        self.bump();
        Ok(())
    }

    /// Copies that were made only to share them (in [`SHARED_VOLUME`]) and that nobody can get
    /// any more: their number for [`Store::drop_shared_copy`], and where they are.
    pub fn stale_copies(&self) -> Result<Vec<(i64, PathBuf)>> {
        // Nothing is known about zones that can't be opened.
        if !self.broken().is_empty() {
            return Ok(vec![]);
        }
        let mine = |o: &Arc<Open>| o.on.files().into_iter().filter(|f| f.device == *o.on.device()).map(|f| f.entry).collect::<Vec<_>>();
        let listed: HashSet<EntryId> = self.all().iter().flat_map(mine).collect();
        let copies = stored(self.store.shared_copies())?;
        let needed = |(entry, state): &(EntryId, String)| state == "pending" || state == "theirs" || state == "published" && listed.contains(entry);
        Ok(copies.into_iter().filter(|(.., p)| !p.iter().any(needed)).map(|(id, path, _)| (id, path.into())).collect())
    }

    // ------------------------------------------------------------ transfers

    /// Running and failed downloads, and questions; the latest first.
    pub fn transfers(&self) -> Vec<Transfer> {
        lock(&self.transfers).values().rev().map(|(t, _)| t.clone()).collect()
    }

    /// Files on their way from this device to others; [`Hub::progress`] tells of them, too.
    pub fn sending(&self) -> Vec<Sending> {
        self.all().iter().flat_map(|o| o.on.sending().borrow().values().cloned().collect::<Vec<_>>()).collect()
    }

    fn step(&self, id: u64, f: impl FnOnce(&mut Transfer)) {
        if let Some((t, _)) = lock(&self.transfers).get_mut(&id) {
            f(t);
        }
        self.progress.send_replace(());
    }

    fn drop_transfer(&self, id: u64) {
        lock(&self.transfers).remove(&id);
        self.progress.send_replace(());
    }

    /// Get a file. Failing is also reported by [`Hub::transfers`]. Runs on when this is dropped.
    pub fn download(self: &Arc<Self>, zone: ZoneId, entry: EntryId) -> impl Future<Output = Result<PathBuf>> + Send + 'static {
        let hub = self.clone();
        async move {
            let (tx, rx) = oneshot::channel();
            hub.begin(zone, entry, false, tx)?;
            drop(hub);
            rx.await.unwrap_or(Err(Error::Transfer("stopped".into())))
        }
    }

    fn begin(self: &Arc<Self>, zone: ZoneId, entry: EntryId, by_itself: bool, tx: oneshot::Sender<Result<PathBuf>>) -> Result<()> {
        let o = self.open_one(&zone)?;
        let f = o.on.files().into_iter().find(|f| f.entry == entry).ok_or_else(|| Error::Transfer("the file is no longer shared".into()))?;
        let who = self.view(&o).whose(&f.device);
        let id = self.id();
        {
            let mut all = lock(&self.transfers);
            if all.values().any(|(t, _)| t.entry == entry && matches!(t.phase, Phase::Asking | Phase::Moving)) {
                return Err(Error::Transfer("already being downloaded".into()));
            }
            // An earlier try that failed.
            all.retain(|_, (t, _)| t.entry != entry || t.phase == Phase::Question);
            let t = Transfer { id, zone, entry, name: f.meta.name.clone(), who: who.clone(), phase: Phase::Asking, done: 0, total: f.meta.size };
            all.insert(id, (t, Control::None));
        }
        let hub = self.clone();
        let task = tokio::spawn(async move {
            let _ = hub.store.record_pull_attempt(&entry);
            let moved = |done| hub.step(id, |t| (t.phase, t.done) = (Phase::Moving, done));
            let mut r = o.on.get(&f.device, &entry, &moved).await;
            if let (Ok(path), Some(keep)) = (&r, &hub.platform.keep) {
                r = keep(Arrived { zone, entry, path: path.clone(), meta: f.meta, who, by_itself }).await;
            }
            match &r {
                Ok(path) => {
                    if let Err(e) = hub.store.record_download(&zone, &entry, &path.to_string_lossy()) {
                        tracing::warn!("remembering a download: {e}");
                    }
                    hub.drop_transfer(id);
                    hub.bump();
                }
                Err(e) => hub.step(id, |t| t.phase = Phase::Failed(explain(e))),
            }
            let _ = tx.send(r);
        });
        if let Some((_, c)) = lock(&self.transfers).get_mut(&id) {
            *c = Control::Stop(task.abort_handle());
        }
        self.progress.send_replace(());
        Ok(())
    }

    /// Stop a download (what's there is kept for the next try), or take a failed one off the list.
    pub fn stop(&self, id: u64) {
        self.stop_all(|t| t.id == id);
    }

    fn stop_all(&self, which: impl Fn(&Transfer) -> bool) {
        for (_, (_, c)) in lock(&self.transfers).extract_if(.., |_, (t, _)| which(t)) {
            if let Control::Stop(h) = c {
                h.abort();
            }
        }
        self.progress.send_replace(());
    }

    /// Answer a question. `false`: the other side has given up meanwhile.
    pub fn decide(&self, id: u64, yes: bool) -> bool {
        let c = lock(&self.transfers).remove(&id).map(|(_, c)| c);
        self.progress.send_replace(());
        match c {
            Some(Control::Answer(tx)) => tx.send(yes).is_ok(),
            _ => false,
        }
    }

    // ------------------------------------------------------------ invitations

    /// Invitations and opened links, the latest first.
    pub fn pairings(&self) -> Vec<Pairing> {
        lock(&self.pairings).values().rev().map(|(p, ..)| p.clone()).collect()
    }

    fn stage(&self, id: u64, stage: Stage) {
        if let Some((p, ..)) = lock(&self.pairings).get_mut(&id) {
            p.stage = stage;
        }
        self.progress.send_replace(());
    }

    fn pairing(&self, zone: Option<ZoneId>, purpose: Purpose, link: String, valid: Duration) -> u64 {
        let id = self.id();
        let p = Pairing { id, zone, purpose, link, until: now_ms() + valid.as_millis() as i64, who: None, stage: Stage::Waiting };
        lock(&self.pairings).insert(id, (p, None, None));
        id
    }

    fn run_pairing(self: &Arc<Self>, id: u64, f: impl Future<Output = Result<ZoneId>> + Send + 'static) {
        let hub = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            let r = f.await;
            let Some(hub) = hub.upgrade() else { return };
            match r {
                Ok(zone) => hub.stage(id, Stage::Done(zone)),
                Err(e) => hub.stage(id, Stage::Failed(explain(&e))),
            }
            hub.bump();
        });
        if let Some((_, _, t)) = lock(&self.pairings).get_mut(&id) {
            *t = Some(task.abort_handle());
        }
        self.progress.send_replace(());
    }

    /// Say no, stop waiting, or take a finished one off the list.
    pub fn cancel_pairing(&self, id: u64) {
        if let Some((p, answer, task)) = lock(&self.pairings).remove(&id) {
            // Someone is waiting for the answer: the task says no to them and ends by itself.
            match answer {
                Some(a) if matches!(p.stage, Stage::Compare { .. }) => drop(a.send(false)),
                _ => task.into_iter().for_each(|t| t.abort()),
            }
        }
        self.progress.send_replace(());
    }

    /// The codes are the same.
    pub fn confirm_pairing(&self, id: u64) {
        let answer = lock(&self.pairings).get_mut(&id).and_then(|(_, a, _)| a.take());
        if let Some(a) = answer {
            let _ = a.send(true);
        }
    }

    /// Make a link. It works as long as the program runs and `valid` isn't over.
    pub async fn invite(self: &Arc<Self>, zone: ZoneId, kind: Kind, valid: Duration) -> Result<u64> {
        let o = self.open_one(&zone)?;
        if !o.on.is_in() {
            return Err(Error::NotAllowed);
        }
        let mut invite = o.on.invite(kind, valid).await?;
        let id = self.pairing(Some(zone), invite.link.purpose, invite.link.to_string(), valid);
        let hub = self.clone();
        self.run_pairing(id, async move {
            let (hello, code) = invite.wait().await?;
            // Known already, unless it's someone new.
            let who = if hello.who.is_empty() { hello.name.clone() } else { hello.who.clone() };
            let (tx, rx) = oneshot::channel();
            if let Some((p, a, _)) = lock(&hub.pairings).get_mut(&id) {
                p.who = Some(who.clone());
                p.stage = Stage::Compare { who: who.clone(), device: hello.name, code };
                *a = Some(tx);
            }
            hub.progress.send_replace(());
            let _ = hub.events.send(Event::Compare { who, zone: o.on.settings().name });
            let yes = tokio::time::timeout_at(tokio::time::Instant::now() + valid, rx).await;
            if !matches!(yes, Ok(Ok(true))) {
                invite.decline().await?;
                return Err(Error::Declined);
            }
            hub.stage(id, Stage::Working);
            let (extra, others) = if kind == Kind::Device { hub.other_zones(&zone).await } else { (None, vec![]) };
            o.on.confirm(invite, extra).await?;
            hub.linking.send_modify(|n| *n += others.len());
            for (o, mut i) in others {
                let hub = Arc::downgrade(&hub);
                // Sealed to the device whose code was just compared.
                tokio::spawn(async move {
                    let r = async {
                        i.wait().await?;
                        o.on.confirm(i, None).await
                    };
                    if let Err(e) = r.await {
                        tracing::info!("linking a device to another zone: {e}");
                    }
                    if let Some(hub) = hub.upgrade() {
                        hub.linking.send_modify(|n| *n -= 1);
                    }
                });
            }
            Ok(zone)
        });
        Ok(id)
    }

    /// For a program that ends after an invitation: a new device of one's own gets the other zones
    /// a moment after the first one.
    pub async fn linked(&self, patience: Duration) {
        let _ = tokio::time::timeout(patience, self.linking.subscribe().wait_for(|n| *n == 0)).await;
    }

    async fn other_zones(&self, but: &ZoneId) -> (Option<Extra>, Vec<(Arc<Open>, Invite)>) {
        let Some(me) = self.me() else { return (None, vec![]) };
        let mut others = vec![];
        for o in self.all().into_iter().filter(|o| o.on.zone_id() != *but && o.on.is_in()) {
            match o.on.invite(Kind::Device, DEVICE_VALID).await {
                Ok(i) => others.push((o, i)),
                Err(e) => tracing::info!("no link for a zone: {e}"),
            }
        }
        (Some(Extra { name: me.name, phrase: me.phrase, links: others.iter().map(|(_, i)| i.link.to_string()).collect() }), others)
    }

    /// Open a link. `device`: this device's name, if it hasn't introduced itself yet. `words`:
    /// the recovery phrase, for a link of [`Purpose::Recover`].
    pub async fn join(self: &Arc<Self>, link: &str, device: Option<&str>, words: Option<&str>) -> Result<u64> {
        let link: Link = link.parse()?;
        if self.open_one(&link.zone()).is_ok_and(|o| o.on.is_in()) {
            return Err(Error::Transfer("This device is in that zone already.".into()));
        }
        let me = match (self.me(), device) {
            (Some(me), _) => me,
            // The rest comes from the other device.
            (None, Some(d)) if link.purpose == Purpose::Device => Me { name: String::new(), device: name(d)?, phrase: String::new() },
            _ => return Err(Error::Invalid("a name is missing")),
        };
        let key = match (link.purpose, words) {
            (Purpose::Recover, Some(w)) => Some(phrase::key(w)?),
            (Purpose::Recover, None) => Some(lock(&self.secret).as_ref().map(|k| DeviceKey::from_seed(&k.seed())).ok_or(Error::Invalid("the recovery phrase is missing"))?),
            _ => None,
        };
        let id = self.pairing(None, link.purpose, link.to_string(), DEVICE_VALID);
        let hub = self.clone();
        self.run_pairing(id, async move {
            let mut j = Join::start(&link, &me, key, DEVICE_VALID).await?;
            let code = j.code().await?;
            hub.stage(id, Stage::Compare { who: String::new(), device: String::new(), code });
            let joined = j.finish().await?;
            hub.stage(id, Stage::Working);
            if hub.me().is_none() {
                hub.set_me(joined.me.clone())?;
            }
            hub.replace(&joined.zone.log.zone).await?;
            let zone = hub.add(joined.zone).await?;
            let links = joined.links.into_iter().filter(|l| hub.open_one(&l.zone()).is_err());
            let rest = links.map(|l| {
                let (hub, me) = (hub.clone(), joined.me.clone());
                async move {
                    let mut j = Join::start(&l, &me, None, Duration::from_secs(300)).await?;
                    j.code().await?;
                    hub.add(j.finish().await?.zone).await
                }
            });
            for r in futures_util::future::join_all(rest).await {
                if let Err(e) = r {
                    tracing::warn!("joining another zone: {e}");
                }
            }
            Ok(zone)
        });
        Ok(id)
    }

    /// Someone who was removed, or lost this device's place, comes back to the same zone.
    async fn replace(self: &Arc<Self>, zone: &ZoneId) -> Result<()> {
        if self.disk.zones()?.contains(zone) { self.forget(zone).await } else { Ok(()) }
    }

    /// The data of this device was copied, and the other one keeps the keys.
    fn split(self: &Arc<Self>, zone: ZoneId) {
        let Some(o) = ({
            let mut z = lock(&self.zones);
            z.iter().position(|o| o.on.zone_id() == zone).map(|i| z.remove(i))
        }) else {
            return;
        };
        self.stop_all(|t| t.zone == zone);
        let hub = self.clone();
        // On its own: this ends the task that it was called from.
        tokio::spawn(async move {
            lock(&o.tasks).abort_all();
            lock(&o.live).take();
            let r = async {
                o.on.split_off().await?;
                stored(hub.store.disown_publications(&zone))
            };
            match r.await {
                Ok(()) => drop(hub.events.send(Event::Copied { zone: o.on.settings().name })),
                Err(e) => tracing::error!("a copied zone can't go on with keys of its own: {e}"),
            }
            if let Err(e) = async { hub.bring_up(hub.disk.load(&zone)?).await }.await {
                lock(&hub.broken).push((zone, e.to_string()));
            }
            hub.bump();
        });
    }

    // ------------------------------------------------------------ in the background

    async fn after_change(self: &Arc<Self>, o: &Arc<Open>) {
        self.bump();
        let (on, zone) = (&o.on, o.on.zone_id());
        if !on.is_in() {
            let left = self.store.get(&leaving(&zone)).ok().flatten().is_some();
            if left {
                // Only an exchange that worked means that the others can know.
                if on.sync().await.is_ok()
                    && let Err(e) = self.forget(&zone).await
                {
                    tracing::warn!("forgetting a zone: {e}");
                }
                return;
            }
            let key = removed(&zone);
            if self.store.get(&key).ok().flatten().is_none() {
                let _ = self.store.set(&key, b"1");
                let _ = self.events.send(Event::Removed { zone: on.settings().name });
            }
            return;
        }
        if on.copied() {
            return self.split(zone);
        }
        self.look_at_words(o).await;
        for q in self.words_questions() {
            if lock(&self.told_words).insert(q.id) {
                let _ = self.events.send(Event::NewWords { made_on: q.made_on });
            }
        }
        o.pull.notify_one();
        let missing: Vec<String> = on.files().into_iter().filter_map(|f| f.preview).filter(|h| on.preview(h).is_none()).collect::<HashSet<_>>().into_iter().collect();
        if !missing.is_empty() && !on.fetch_previews(&missing).await.is_empty() {
            self.bump();
        }
    }

    /// Download now what the user wants to have by itself; otherwise that happens in the
    /// background while this device is awake.
    pub async fn pull(self: &Arc<Self>) {
        for o in self.all() {
            self.auto_pull(&o).await;
        }
    }

    /// Download what the user wants to have by itself, one after the other.
    async fn auto_pull(self: &Arc<Self>, o: &Open) {
        if !self.awake.load(Relaxed) {
            return;
        }
        let (on, zone) = (&o.on, o.on.zone_id());
        let mut files = on.files();
        files.reverse();
        for f in files {
            // Those that are asleep aren't woken for it.
            if f.device == *on.device() || !on.here().contains(&f.device) || !self.store.should_pull(&zone, &f.entry, f.at).unwrap_or(false) {
                continue;
            }
            let (p, now) = (self.prefs(), (self.platform.situation)().await);
            if (p.wifi_only && now.metered) || (p.pause_on_low_battery && now.low_battery) {
                return;
            }
            let (tx, rx) = oneshot::channel();
            match self.begin(zone, f.entry, true, tx).map(|()| rx) {
                Ok(rx) => match rx.await {
                    Ok(Ok(_)) => tracing::info!("received a file by itself"),
                    r => tracing::info!("receiving a file by itself: {r:?}"),
                },
                Err(e) => tracing::info!("receiving a file by itself: {e}"),
            }
        }
    }
}

/// Passes requests for files on to the user.
async fn answer(hub: Weak<Hub>, zone: ZoneId, mut asks: mpsc::UnboundedReceiver<Ask>) {
    while let Some(mut a) = asks.recv().await {
        let Some(h) = hub.upgrade() else { return };
        let id = h.id();
        let (tx, rx) = oneshot::channel();
        let t = Transfer { id, zone, entry: a.entry, name: a.file.clone(), who: a.who.clone(), phase: Phase::Question, done: 0, total: 0 };
        lock(&h.transfers).insert(id, (t, Control::Answer(tx)));
        h.progress.send_replace(());
        let _ = h.events.send(Event::Question { transfer: id, who: a.who.clone(), file: a.file.clone() });
        drop(h);
        let hub = hub.clone();
        tokio::spawn(async move {
            tokio::select! {
                yes = rx => drop(a.answer.send(yes.unwrap_or(false))),
                // They gave up, or it took too long.
                _ = a.answer.closed() => {}
            }
            if let Some(h) = hub.upgrade() {
                h.drop_transfer(id);
            }
        });
    }
}

async fn follow(hub: Weak<Hub>, o: Weak<Open>) {
    let Some(mut changes) = o.upgrade().map(|o| o.on.changes()) else { return };
    loop {
        // Before looking, so that nothing gets lost meanwhile.
        changes.borrow_and_update();
        match (hub.upgrade(), o.upgrade()) {
            (Some(h), Some(o)) => h.after_change(&o).await,
            _ => return,
        }
        if changes.changed().await.is_err() {
            return;
        }
    }
}

async fn pull(hub: Weak<Hub>, o: Weak<Open>) {
    loop {
        match (hub.upgrade(), o.upgrade()) {
            (Some(h), Some(o)) => h.auto_pull(&o).await,
            _ => return,
        }
        let Some(o) = o.upgrade() else { return };
        // Now and then without a reason: some failed, or the battery is charged again.
        let _ = tokio::time::timeout(Duration::from_secs(600), o.pull.notified()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::relay_of;

    #[test]
    fn the_relay_is_at_the_servers_name() {
        assert_eq!(relay_of("https://example.org/some-code-123"), Some(("https://example.org".into(), Some("some-code-123".into()))));
        assert_eq!(relay_of("https://example.org:8443"), Some(("https://example.org:8443".into(), None)));
        assert_eq!(relay_of("https://example.org/"), Some(("https://example.org".into(), None)));
        assert_eq!((relay_of("http://127.0.0.1:8080/x"), relay_of("http://localhost:1")), (None, None));
    }
}
