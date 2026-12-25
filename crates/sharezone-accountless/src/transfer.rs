//! Files directly between two devices of a zone (docs/ACCOUNTLESS.md §7). The receiver calls the
//! source; one connection per file:
//!
//! ```text
//! R → S  Hello {v, device, proof, want: File {entry, offset}}
//! S → R  Wait                       the source's user is being asked
//! S → R  Ready {size} | Refuse {reason}, then the raw bytes from `offset`
//! R → S  Outcome {ok, detail}
//! ```
//!
//! Previews, from any device that has them, many at once and without asking anyone:
//!
//! ```text
//! R → S  Hello {v, device, proof, want: Previews {hashes}}
//! S → R  Preview {hash, data}*, End | Refuse {reason}
//! ```
//!
//! No server takes part. The transport keys are random, so they say nothing about who that is:
//! the receiver knows the source's from its signed presence, and shows with `proof` which device
//! of the zone it is itself. The source checks that against its zone log.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, RwLock, Weak,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::Duration,
};

use iroh::{
    Endpoint, SecretKey,
    endpoint::{Connection, Incoming, RecvStream, SendStream},
};
use serde::{Deserialize, Serialize};
use sharezone_core::{
    EntryKind, EntryMeta, RequestPolicy, gps,
    net::{self, endpoint_addr, read_msg_max, timed, write_msg},
    store::now_ms,
};
use sharezone_crypto::{DeviceKey, hash, keys};
use sharezone_proto::{DeviceAddr, DeviceId, EntryId, ZoneId, b64, mailbox::Watch};
use tokio::{
    sync::{OnceCell, mpsc, oneshot, watch},
    time::Instant,
};

use crate::{
    Error, Result,
    disk::{Disk, Local},
    join::{Extra, Invite, Kind},
    log::{OpId, Settings, State},
    notes::Presence,
    wake::{self, Push},
    zone::{NewWords, Person, Shared, Zone},
};
use uuid::Uuid;

const ALPN: &[u8] = b"sharezone/file/2";
const PROTOCOL: u32 = 2;
const MAX_MSG: u32 = 16 * 1024;
/// A preview, a small WebP picture.
pub const MAX_PREVIEW: usize = 64 * 1024;
const MAX_PREVIEW_MSG: u32 = 96 * 1024;
/// Previews to ask for at once.
const PREVIEWS: usize = 100;
const PROOF: &[u8] = b"sharezone/v2/connect\0";
const STEP: Duration = Duration::from_secs(20);
const RELAY: Duration = Duration::from_secs(5);
/// How long the source's user may take to answer.
const ASK: Duration = Duration::from_secs(120);
/// A request makes the source look whether someone was removed, but not more often than this.
const FRESH: Duration = Duration::from_secs(2);
/// If the server doesn't answer by then, what's known has to do.
const LOOK: Duration = Duration::from_secs(5);
/// How long a device may take to answer before it's taken to be asleep.
const PATIENCE: Duration = Duration::from_secs(3);
/// How long it then has to wake up.
const WAKE: Duration = Duration::from_secs(25);
/// The same for a zone that isn't this one and for a device that isn't in it.
/// How often to insist at once on being the one with this device's keys, before that waits for
/// the next time anyway.
const MAX_ANSWERS: u32 = 8;
const OUTSIDE: &str = "not in this zone";

pub struct Config {
    /// `None`: direct connections only, for tests.
    pub relay_url: Option<String>,
    /// The server's access code, which its relay wants to be told as well.
    pub relay_code: Option<String>,
    /// Everything through the relay: slower, but other members don't learn the IP address.
    pub relay_only: bool,
    pub download_dir: PathBuf,
    /// Asked for every request.
    pub rules: Rules,
    /// Where the zone is kept; `None`: in memory, gone when the program ends.
    pub disk: Option<Arc<Disk>>,
    pub open: Opener,
}

/// Opens a file to share, by what [`Offer::path`] says. Has to be one that can be read from the
/// middle, too.
pub type Opener = Arc<dyn Fn(&Path) -> std::io::Result<std::fs::File> + Send + Sync>;

/// For files that are just that.
pub fn by_path() -> Opener {
    Arc::new(|p| std::fs::File::open(p))
}

/// What to do with a request for a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Give,
    /// Ask the user, see [`Ask`].
    Ask,
    /// The reason is for the other side.
    Refuse(String),
}

/// Whether the request comes from another device of the same person.
pub type Rules = Arc<dyn Fn(bool) -> Pin<Box<dyn Future<Output = Verdict> + Send>> + Send + Sync>;

/// Rules that never change and depend on nothing else.
pub fn by_policy(policy: RequestPolicy) -> Rules {
    Arc::new(move |own| Box::pin(std::future::ready(verdict(policy, own))))
}

pub fn verdict(policy: RequestPolicy, own: bool) -> Verdict {
    match policy {
        RequestPolicy::AlwaysAuto => Verdict::Give,
        RequestPolicy::OwnAuto if own => Verdict::Give,
        _ => Verdict::Ask,
    }
}

/// A file to share.
pub struct Offer {
    /// `meta.size` and `meta.blake3` are of what is handed out, see `strip`.
    pub entry: EntryId,
    pub path: PathBuf,
    pub meta: EntryMeta,
    pub valid: Duration,
    /// Hand it out without the location data in it.
    pub strip: bool,
    /// A small picture (WebP or JPEG), at most [`MAX_PREVIEW`].
    pub preview: Option<Vec<u8>>,
}

/// Someone wants a file; answer with `answer`. If they give up first, `answer` is closed.
pub struct Ask {
    pub device: DeviceId,
    pub entry: EntryId,
    /// The person's name and that of the device.
    pub who: String,
    pub file: String,
    pub answer: oneshot::Sender<bool>,
}

/// A file on its way to another device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sending {
    pub name: String,
    /// The person's name and that of the device.
    pub who: String,
    pub done: u64,
    pub total: u64,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    v: u32,
    device: DeviceId,
    #[serde(with = "b64")]
    proof: Vec<u8>,
    want: Want,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Want {
    File { entry: EntryId, offset: u64 },
    Previews { hashes: Vec<String> },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Reply {
    Wait,
    Preview {
        hash: String,
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    End,
    Ready { size: u64 },
    Refuse { reason: String },
}

#[derive(Serialize, Deserialize)]
struct Outcome {
    ok: bool,
    detail: Option<String>,
}

/// Only good for this zone and this pair of transport keys, both of which TLS vouches for. So
/// it's of no use to anyone who sees it.
fn proof(zone: &ZoneId, from: &[u8; 32], to: &[u8; 32]) -> Vec<u8> {
    [PROOF, zone.as_bytes(), from, to].concat()
}

/// What requests are checked against; a copy, so that a slow server doesn't hold them up.
#[derive(PartialEq)]
struct Known {
    state: State,
    files: Vec<Shared>,
    settings: Settings,
    is_in: bool,
    outdated: bool,
    copied: bool,
    words: Vec<NewWords>,
    people: Vec<Person>,
    presence: HashMap<DeviceId, Presence>,
    push: HashMap<DeviceId, Push>,
    /// This device's own, and whether it should get a new one.
    own_push: Option<(Push, bool)>,
}

impl Known {
    fn of(z: &Zone) -> Arc<Known> {
        let state = z.log.state();
        let devices = state.devices();
        let presence = devices.iter().filter_map(|d| Some((d.clone(), z.presence(d)?.clone()))).collect();
        let push = devices.iter().filter_map(|d| Some((d.clone(), z.push_of(d)?.clone()))).collect();
        Arc::new(Known { state, files: z.files(), settings: z.log.settings(), is_in: z.is_in(), outdated: z.is_outdated(), copied: z.is_copied(), words: z.new_words(), people: z.people(), presence, push, own_push: z.push.as_ref().map(|p| (p.push.clone(), z.push_is_outdated())) })
    }

    fn person(&self, device: &str) -> Option<&OpId> {
        self.state.members.iter().find(|(_, m)| m.devices.contains_key(device)).map(|(id, _)| id)
    }
}

/// A zone that's in use on this device: online, serving its files and getting those of others.
pub struct Online {
    cfg: Config,
    zone_id: ZoneId,
    device: DeviceId,
    sign: DeviceKey,
    zone: tokio::sync::Mutex<Zone>,
    known: RwLock<Arc<Known>>,
    changes: watch::Sender<()>,
    looked: Mutex<Option<Instant>>,
    answers: AtomicU32,
    /// When the server last answered, and what's wrong since.
    contact: Mutex<(Option<i64>, Option<String>)>,
    notice: Mutex<Option<String>>,
    ep: Endpoint,
    /// Whether the relay was waited for.
    relayed: OnceCell<()>,
    disk: Arc<Disk>,
    local: Mutex<HashMap<EntryId, Arc<Local>>>,
    receiving: Mutex<HashSet<EntryId>>,
    sending: watch::Sender<BTreeMap<u64, Sending>>,
    asks: mpsc::UnboundedSender<Ask>,
}

/// On the list as long as it's there.
struct Sent<'a>(&'a Online, u64);

impl<'a> Sent<'a> {
    fn new(on: &'a Online, s: Sending) -> Self {
        let mut id = 0;
        on.sending.send_modify(|all| {
            id = all.last_key_value().map_or(0, |(id, _)| id + 1);
            all.insert(id, s);
        });
        Sent(on, id)
    }
}

impl net::Watch for Sent<'_> {
    fn moved(&self, done: u64) {
        self.0.sending.send_modify(|all| all.get_mut(&self.1).into_iter().for_each(|s| s.done = done));
    }
}

impl Drop for Sent<'_> {
    fn drop(&mut self) {
        self.0.sending.send_modify(|all| drop(all.remove(&self.1)));
    }
}

struct Report<'a>(&'a (dyn Fn(u64) + Sync));

impl net::Watch for Report<'_> {
    fn moved(&self, done: u64) {
        (self.0)(done)
    }
}

/// Takes the entry off the list of running downloads, however the download ends.
struct Receiving<'a>(&'a Online, EntryId);

impl Drop for Receiving<'_> {
    fn drop(&mut self) {
        self.0.receiving.lock().unwrap().remove(&self.1);
    }
}

impl Online {
    pub async fn start(zone: Zone, cfg: Config) -> Result<(Arc<Online>, mpsc::UnboundedReceiver<Ask>)> {
        if cfg.relay_only && cfg.relay_url.is_none() {
            return Err(Error::Invalid("relay only without a relay"));
        }
        let disk = cfg.disk.clone().map_or_else(|| Disk::open(None, None).map(Arc::new), Ok)?;
        disk.save(&zone)?;
        let mut local: HashMap<_, _> = disk.files(&zone.log.zone)?.into_iter().map(|(e, l)| (e, Arc::new(l))).collect();
        // Left over from a moment when the listing couldn't be kept any more, or expired.
        let listed: HashSet<EntryId> = zone.files().into_iter().filter(|f| f.device == zone.key.id()).map(|f| f.entry).collect();
        for e in local.extract_if(|e, _| !listed.contains(e)) {
            disk.remove_file(&zone.log.zone, &e.0)?;
        }
        let ep = net::bind(SecretKey::from_bytes(&rand::random()), cfg.relay_url.as_deref(), cfg.relay_code.as_deref(), !cfg.relay_only, &[ALPN]).await.map_err(Error::Transfer)?;
        let (asks, rx) = mpsc::unbounded_channel();
        let this = Arc::new(Online {
            zone_id: zone.log.zone,
            device: zone.key.id(),
            sign: DeviceKey::from_seed(&zone.key.seed()),
            known: RwLock::new(Known::of(&zone)),
            changes: watch::Sender::new(()),
            looked: Mutex::new(None),
            answers: Default::default(),
            contact: Default::default(),
            notice: Default::default(),
            zone: tokio::sync::Mutex::new(zone),
            cfg,
            ep: ep.clone(),
            relayed: OnceCell::new(),
            disk,
            local: Mutex::new(local),
            receiving: Default::default(),
            sending: Default::default(),
            asks,
        });
        tokio::spawn(accept_loop(Arc::downgrade(&this), ep));
        Ok((this, rx))
    }

    /// Bring this device and the zone up to date. To be called now and then.
    pub async fn sync(&self) -> Result<()> {
        if self.cfg.relay_url.is_some() {
            // Without it, nobody could reach this device through the relay yet. Once: if the
            // relay is away, direct connections still work.
            self.relayed.get_or_init(|| async { drop(tokio::time::timeout(RELAY, self.ep.online()).await) }).await;
        }
        let mut z = self.zone.lock().await;
        let mut addr = net::advertised(&self.ep, self.cfg.relay_url.as_deref());
        if self.cfg.relay_only {
            addr.direct_addrs.clear();
        }
        let transport = hex::encode(self.ep.id().as_bytes());
        let same = |a: &DeviceAddr| {
            let set = |a: &DeviceAddr| a.direct_addrs.iter().cloned().collect::<HashSet<_>>();
            a.relay_url == addr.relay_url && set(a) == set(&addr)
        };
        let push = z.push.as_ref().map(|p| p.push.clone());
        if z.is_contradicted() || !z.presence(&self.device).is_some_and(|p| p.transport == transport && same(&p.addr) && p.push == push) {
            z.set_presence(Some((transport.clone(), addr.clone())));
        }
        let mut r = z.sync().await;
        // Either something old, or a copy of this device, which will answer.
        if r.is_ok() && z.is_contradicted() && !z.is_copied() && self.answers.fetch_add(1, Relaxed) < MAX_ANSWERS {
            z.set_presence(Some((transport, addr)));
            r = z.sync().await;
        }
        self.learn(&z);
        // Also if it failed half way: what did arrive won't come again.
        self.disk.save(&z)?;
        if r.is_ok() {
            *self.looked.lock().unwrap() = Some(Instant::now());
        }
        // It does answer, but not everything works.
        let notice = r.as_ref().err().filter(|e| matches!(e, Error::Full | Error::Outdated)).map(ToString::to_string);
        self.trouble(r.as_ref().err().filter(|_| notice.is_none()).map(ToString::to_string));
        if std::mem::replace(&mut *self.notice.lock().unwrap(), notice.clone()) != notice {
            self.changes.send_replace(());
        }
        r
    }

    /// For the user: what doesn't work in this zone although the server answers.
    pub fn notice(&self) -> Option<String> {
        self.notice.lock().unwrap().clone()
    }

    /// `None`: the server answers.
    pub(crate) fn trouble(&self, why: Option<String>) {
        let mut c = self.contact.lock().unwrap();
        let differs = c.1.is_some() != why.is_some() || c.0.is_none();
        *c = (if why.is_none() { Some(now_ms()) } else { c.0 }, why);
        drop(c);
        if differs {
            self.changes.send_replace(());
        }
    }

    /// When the server last answered, and what's wrong if it doesn't now.
    pub fn contact(&self) -> (Option<i64>, Option<String>) {
        self.contact.lock().unwrap().clone()
    }

    /// Tell the others that this device is off now, before it sleeps. The next [`Online::sync`]
    /// takes it back.
    pub async fn goodbye(&self) {
        let mut z = self.zone.lock().await;
        z.set_presence(None);
        let _ = tokio::time::timeout(LOOK, z.sync()).await;
        if let Err(e) = self.disk.save(&z) {
            tracing::warn!("{e}");
        }
    }

    fn learn(&self, z: &Zone) {
        let now = Known::of(z);
        let before = std::mem::replace(&mut *self.known.write().unwrap(), now.clone());
        if before != now {
            self.changes.send_replace(());
        }
    }

    /// Hears whenever someone's files, presence or membership changed.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// What this device is sending right now.
    pub fn sending(&self) -> watch::Receiver<BTreeMap<u64, Sending>> {
        self.sending.subscribe()
    }

    // For [`crate::live`].

    pub(crate) fn endpoint(&self) -> &Endpoint {
        &self.ep
    }

    pub async fn server(&self) -> String {
        self.zone.lock().await.server.trim_end_matches('/').into()
    }

    /// The mailboxes, and what the server needs to say when something comes in.
    pub(crate) async fn watch(&self) -> (BTreeSet<String>, Vec<Watch>) {
        let mut z = self.zone.lock().await;
        z.watched()
    }

    /// The server named the mailboxes with something new in them, unless it's an old one.
    /// `all`: these are all that aren't empty.
    pub(crate) async fn named(&self, addresses: Option<BTreeSet<String>>, all: bool) {
        self.zone.lock().await.look_in(addresses, all);
    }

    /// Up to date, or as good as it gets right now.
    async fn look(&self) -> Arc<Known> {
        if self.looked.lock().unwrap().is_none_or(|t| t.elapsed() > FRESH) {
            match tokio::time::timeout(LOOK, self.sync()).await {
                Ok(Ok(())) => {}
                _ => tracing::debug!("the server can't be reached; going by what's known"),
            }
        }
        self.known()
    }

    fn known(&self) -> Arc<Known> {
        self.known.read().unwrap().clone()
    }

    /// Change something in the zone, then tell the others.
    pub async fn change<T>(&self, f: impl FnOnce(&mut Zone) -> Result<T>) -> Result<T> {
        let r = {
            let mut z = self.zone.lock().await;
            let r = f(&mut z)?;
            self.learn(&z);
            self.disk.save(&z)?;
            r
        };
        self.sync().await?;
        Ok(r)
    }

    pub async fn invite(&self, kind: Kind, valid: Duration) -> Result<Invite> {
        Invite::new(&*self.zone.lock().await, kind, valid)
    }

    /// The user says that the codes are the same.
    pub async fn confirm(&self, mut invite: Invite, extra: Option<Extra>) -> Result<OpId> {
        // Before taking the zone: if they don't answer, it isn't held up.
        let log = self.zone.lock().await.log.clone();
        invite.ready(&log).await?;
        let r = {
            let mut z = self.zone.lock().await;
            let r = invite.confirm(&mut z, extra).await;
            self.learn(&z);
            self.disk.save(&z)?;
            r
        };
        self.sync().await?;
        r
    }

    /// What is shared in the zone, newest first, as of the last sync.
    pub fn files(&self) -> Vec<Shared> {
        self.known().files.clone()
    }

    pub fn zone_id(&self) -> ZoneId {
        self.zone_id
    }

    /// This device's id in the zone.
    pub fn device(&self) -> &DeviceId {
        &self.device
    }

    /// Whether this device is still part of the zone.
    pub fn is_in(&self) -> bool {
        self.known().is_in
    }

    /// Another program uses this device's keys, too, and it's up to this one to get its own; see
    /// [`Zone::split_off`].
    pub(crate) fn copied(&self) -> bool {
        self.known().copied
    }

    /// Recovery words that another device of this person made, and that weren't answered yet.
    pub fn new_words(&self) -> Vec<NewWords> {
        self.known().words.clone()
    }

    /// Everyone in the zone, this device's user first.
    pub fn people(&self) -> Vec<Person> {
        self.known().people.clone()
    }

    /// Where this device can be woken, and whether it should get a new address because someone
    /// who knows this one has left.
    pub fn push(&self) -> Option<(Push, bool)> {
        self.known().own_push.clone()
    }

    /// `None`: this device can't be woken any more. The address it has already changes nothing.
    pub async fn set_push(&self, push: Option<Push>) -> Result<()> {
        if let Some(p) = &push {
            p.check(self.cfg.relay_url.is_none())?;
        }
        // Handed out once more. If it's outdated, it still is.
        if self.push().map(|(p, _)| p) == push {
            return Ok(());
        }
        self.change(|z| {
            z.set_push(push);
            Ok(())
        })
        .await
    }

    /// See [`Zone::knocked`].
    pub fn knocked(&self, message: &[u8]) -> bool {
        wake::knocked(message, &self.zone_id, &self.known().state, &self.device)
    }

    pub fn settings(&self) -> Settings {
        self.known().settings.clone()
    }

    /// Devices that said how they can be reached and haven't said goodbye.
    pub fn here(&self) -> HashSet<DeviceId> {
        self.known().presence.keys().cloned().collect()
    }

    /// Share a file of this device for some time.
    pub async fn offer(&self, path: &Path, valid: Duration) -> Result<EntryId> {
        self.offer_with_preview(path, valid, None).await
    }

    pub async fn offer_with_preview(&self, path: &Path, valid: Duration, preview: Option<Vec<u8>>) -> Result<EntryId> {
        let io = |e: std::io::Error| Error::Transfer(format!("reading the file: {}", e.kind()));
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or(Error::Invalid("file name"))?;
        let path = tokio::fs::canonicalize(path).await.map_err(io)?;
        let (hash, size) = hashed(self.cfg.open.clone(), path.clone(), false).await.map_err(io)?;
        let meta = EntryMeta { name, size, mime: "application/octet-stream".into(), kind: EntryKind::Other, blake3: hex::encode(hash), taken_at: None };
        let entry = Uuid::from_bytes(rand::random());
        self.offer_all(vec![Offer { entry, path, meta, valid, strip: false, preview }]).await?;
        Ok(entry)
    }

    /// Share files, all with one message to the others. Offering an entry again replaces it.
    /// If it fails with [`Error::Server`], they are shared, but the others don't know yet.
    pub async fn offer_all(&self, offers: Vec<Offer>) -> Result<()> {
        self.change(|z| {
            for o in offers {
                let mut hash = [0; 32];
                hex::decode_to_slice(&o.meta.blake3, &mut hash).map_err(|_| Error::Invalid("file hash"))?;
                let preview = o.preview.filter(|p| p.len() <= MAX_PREVIEW).map(|p| (hash::blake3(&p), p));
                let local = Local { path: o.path, size: o.meta.size, hash, strip: o.strip };
                // As with the server's limits: a name that's too long is shortened.
                let meta = o.meta.clone().shortened();
                z.share_as(o.entry, meta, now_ms() + o.valid.as_millis() as i64, preview.as_ref().map(|p| p.0))?;
                // Before the listing is saved: one without its file would promise too much.
                self.disk.add_file(&self.zone_id, &o.entry, &local)?;
                if let Some((hash, data)) = &preview {
                    self.disk.add_preview(&self.zone_id, &hex::encode(hash), data, true)?;
                }
                self.local.lock().unwrap().insert(o.entry, Arc::new(local));
            }
            Ok(())
        })
        .await
    }

    pub async fn withdraw(&self, entry: &EntryId) -> Result<()> {
        self.withdraw_all(&[*entry]).await
    }

    pub async fn withdraw_all(&self, entries: &[EntryId]) -> Result<()> {
        self.change(|z| {
            for e in entries {
                self.local.lock().unwrap().remove(e);
                z.unshare(e);
                self.disk.remove_file(&self.zone_id, e)?;
            }
            Ok(())
        })
        .await
    }

    /// A shared file has another path now.
    pub fn moved(&self, entry: &EntryId, path: &Path) -> Result<()> {
        let mut all = self.local.lock().unwrap();
        if let Some(l) = all.get(entry).filter(|l| l.path != path) {
            let l = Local { path: path.into(), ..**l };
            self.disk.add_file(&self.zone_id, entry, &l)?;
            all.insert(*entry, Arc::new(l));
        }
        Ok(())
    }

    /// The files of this device that are shared here, and where they are.
    pub fn mine(&self) -> HashMap<EntryId, PathBuf> {
        self.local.lock().unwrap().iter().map(|(e, l)| (*e, l.path.clone())).collect()
    }

    /// Go on with keys of its own; see [`Online::copied`]. The files listed so far are the other
    /// one's. To be started again after that.
    pub(crate) async fn split_off(&self) -> Result<()> {
        let mut z = self.zone.lock().await;
        self.ep.close().await;
        z.split_off()?;
        self.disk.save(&z)
    }

    /// Whether the user's recovery words bring them back into this zone; see
    /// [`Zone::words_hold`]. `secret`: if they were typed since the program started.
    pub(crate) async fn words_hold(&self, phrase: &str, secret: Option<&DeviceKey>) -> Option<bool> {
        let z = self.zone.lock().await;
        let key = |k: &DeviceKey| k.id() == phrase;
        z.words_hold(phrase).or_else(|| secret.filter(|k| key(k)).map(|k| z.log.find_recovery(k).is_some()))
    }

    /// Take no more requests, and end those that are running.
    pub async fn close(&self) {
        self.ep.close().await;
    }

    /// Say goodbye and give the zone back.
    pub async fn stop(self: Arc<Self>) -> Option<Zone> {
        self.goodbye().await;
        self.ep.close().await;
        // The last connections may still hold it for a moment.
        let mut this = self;
        for _ in 0..50 {
            match Arc::try_unwrap(this) {
                Ok(o) => return Some(o.zone.into_inner()),
                Err(t) => this = t,
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        None
    }

    // ------------------------------------------------------------ getting files

    /// Get a file from the device that shares it. `moved` hears how far it is.
    pub async fn get(&self, device: &str, entry: &EntryId, moved: &(dyn Fn(u64) + Sync)) -> Result<PathBuf> {
        let find = |k: &Known| k.files.iter().find(|f| f.device == device && f.entry == *entry).map(|f| f.meta.clone());
        let mut known = self.known();
        if find(&known).is_none() || !(known.presence.contains_key(device) || known.push.contains_key(device)) {
            let _ = tokio::time::timeout(LOOK, self.sync()).await;
            known = self.known();
        }
        let meta = find(&known).ok_or_else(|| Error::Transfer("the file is no longer shared".into()))?;
        if !self.receiving.lock().unwrap().insert(*entry) {
            return Err(Error::Transfer("already being downloaded".into()));
        }
        let _running = Receiving(self, *entry);
        let conn = self.reach(device).await.map_err(Error::Transfer)?;
        let r = self.fetch(&conn, entry, &meta, &Report(moved)).await;
        conn.close(0u32.into(), b"bye");
        r.map_err(Error::Transfer)
    }

    /// Connect to a device, wherever it is by now, and wake it if it's asleep.
    async fn reach(&self, device: &str) -> std::result::Result<Connection, String> {
        let mut at = self.known().presence.get(device).cloned();
        let mut attempt = Some(Box::pin(self.connect(at.clone())));
        let (start, mut looked, mut woken) = (Instant::now(), false, None::<Instant>);
        let mut problem = String::new();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                r = async { attempt.as_mut().expect("checked").await }, if attempt.is_some() => match r {
                    Ok(c) => return Ok(c),
                    Err(e) => (attempt, problem) = (None, e),
                },
                _ = tick.tick() => {}
            }
            // One that sleeps doesn't say so, it just doesn't answer.
            if attempt.is_some() && start.elapsed() < PATIENCE {
                continue;
            }
            // It may have started again meanwhile and be somewhere else.
            if !looked || woken.is_some() {
                let _ = tokio::time::timeout(LOOK, self.sync()).await;
                looked = true;
            }
            let known = self.known();
            let now = known.presence.get(device).cloned();
            if now.is_some() && now != at {
                at = now;
                attempt = Some(Box::pin(self.connect(at.clone())));
                continue;
            }
            if now.is_none() && at.is_some() {
                // It has said goodbye; nobody will answer there.
                (at, attempt, problem) = (None, None, "the other device isn't online".into());
            }
            match woken {
                // The push service would see the address, and it's one that someone else chose.
                None => match known.push.get(device).filter(|_| !self.cfg.relay_only) {
                    Some(push) => {
                        let knock = self.zone.lock().await.knock(device);
                        match wake::send(push, &knock, self.cfg.relay_url.is_none()).await {
                            Ok(()) => woken = Some(Instant::now()),
                            Err(e) if attempt.is_none() => return Err(format!("the other device can't be woken: {e}")),
                            // There's still the first attempt.
                            Err(e) => {
                                tracing::debug!("waking a device: {e}");
                                return attempt.take().expect("checked").await;
                            }
                        }
                    }
                    None => match attempt.take() {
                        Some(a) => return a.await,
                        None => return Err(problem),
                    },
                },
                Some(t) if t.elapsed() > WAKE => return Err("the other device doesn't wake up".into()),
                // Awake, but where it was before.
                Some(_) if attempt.is_none() && at.is_some() => attempt = Some(Box::pin(self.connect(at.clone()))),
                Some(_) => {}
            }
        }
    }

    async fn connect(&self, at: Option<Presence>) -> std::result::Result<Connection, String> {
        let p = at.ok_or("the other device isn't online")?;
        let to = endpoint_addr(&p.transport, &p.addr)?;
        timed(STEP, "connecting", async { self.ep.connect(to, ALPN).await.map_err(|e| format!("the other device can't be reached: {e}")) }).await
    }

    async fn fetch(&self, conn: &Connection, entry: &EntryId, meta: &EntryMeta, watch: &impl net::Watch) -> std::result::Result<PathBuf, String> {
        // By content: the name in the listing is someone else's choice.
        let blake3 = Some(meta.blake3.to_lowercase()).filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("bad listing")?;
        let partial = self.cfg.download_dir.join(".sharezone-partial").join(format!("{entry}-{}.part", &blake3[..16]));
        let offset = net::resume_at(&partial, meta.size).await;
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
        self.hello(conn, &mut send, Want::File { entry: *entry, offset }).await?;
        let mut asked = false;
        let size = loop {
            match timed(ASK + STEP, "the answer", read_msg_max(&mut recv, MAX_MSG)).await? {
                Reply::Wait if !asked => asked = true,
                Reply::Wait => return Err("the other device keeps this one waiting".into()),
                Reply::Ready { size } => break size,
                Reply::Refuse { reason } => return Err(refused(&reason)),
                Reply::Preview { .. } | Reply::End => return Err("unexpected answer".into()),
            }
        };
        if size != meta.size {
            return Err("the file's size differs from its listing".into());
        }
        let r = net::receive(&mut recv, &partial, offset, size, &blake3, watch).await;
        let r = match r {
            Ok(()) => net::keep(&partial, &self.cfg.download_dir, &meta.name).await,
            Err(e) => Err(e),
        };
        let _ = write_msg(&mut send, &Outcome { ok: r.is_ok(), detail: r.as_ref().err().cloned() }).await;
        let _ = send.finish();
        // Closing right away could overtake the outcome.
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        r
    }

    /// A preview this device has.
    pub fn preview(&self, hash: &str) -> Option<Vec<u8>> {
        self.disk.preview(&self.zone_id, hash).ok().flatten()
    }

    /// Get previews that this device doesn't have yet, as far as there's someone online who does.
    /// Nobody is woken for it. Returns those that came; get them with [`Online::preview`].
    pub async fn fetch_previews(&self, hashes: &[String]) -> Vec<String> {
        let known = self.known();
        let mut missing: HashSet<String> = hashes.iter().filter(|h| self.preview(h).is_none()).cloned().collect();
        let sources: HashSet<&String> = known.files.iter().filter(|f| f.preview.as_ref().is_some_and(|p| missing.contains(p))).map(|f| &f.device).collect();
        let mut devices: Vec<&String> = known.presence.keys().filter(|d| **d != self.device).collect();
        // Whoever shares the files has all of theirs; the others maybe.
        devices.sort_by_key(|d| !sources.contains(d));
        let mut got = vec![];
        for d in devices {
            if missing.is_empty() {
                break;
            }
            let Ok(Ok(conn)) = tokio::time::timeout(PATIENCE, self.connect(known.presence.get(d).cloned())).await else { continue };
            let r = self.previews_from(&conn, &mut missing, &mut got).await;
            conn.close(0u32.into(), b"bye");
            if let Err(e) = r {
                tracing::debug!("previews: {e}");
            }
        }
        got
    }

    async fn previews_from(&self, conn: &Connection, missing: &mut HashSet<String>, got: &mut Vec<String>) -> std::result::Result<(), String> {
        let ask: Vec<String> = missing.iter().cloned().collect();
        for hashes in ask.chunks(PREVIEWS) {
            let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
            self.hello(conn, &mut send, Want::Previews { hashes: hashes.to_vec() }).await?;
            loop {
                match timed(STEP, "a preview", read_msg_max(&mut recv, MAX_PREVIEW_MSG)).await? {
                    // Whoever hands it on can't change it.
                    Reply::Preview { hash, data } if data.len() <= MAX_PREVIEW && hex::encode(hash::blake3(&data)) == hash && missing.remove(&hash) => {
                        self.disk.add_preview(&self.zone_id, &hash, &data, false).map_err(|e| e.to_string())?;
                        got.push(hash);
                    }
                    Reply::End => break,
                    Reply::Refuse { reason } => return Err(refused(&reason)),
                    _ => return Err("unexpected answer".into()),
                }
            }
        }
        Ok(())
    }

    async fn hello(&self, conn: &Connection, send: &mut SendStream, want: Want) -> std::result::Result<(), String> {
        let proof = self.sign.sign(&proof(&self.zone_id, self.ep.id().as_bytes(), conn.remote_id().as_bytes()));
        write_msg(send, &Hello { v: PROTOCOL, device: self.device.clone(), proof, want }).await
    }

    // ------------------------------------------------------------ giving files

    async fn handle(self: Arc<Self>, incoming: Incoming) -> std::result::Result<(), String> {
        let conn = incoming.await.map_err(|e| e.to_string())?;
        // One after the other; only previews need more than one. The receiver closes when it has all.
        while let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(STEP, conn.accept_bi()).await {
            if let Err(reason) = self.serve(&conn, &mut send, &mut recv).await {
                let _ = write_msg(&mut send, &Reply::Refuse { reason: reason.clone() }).await;
                let _ = send.finish();
                // The receiver closes once it has read that.
                let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
                conn.close(0u32.into(), b"bye");
                return Err(reason);
            }
        }
        conn.close(0u32.into(), b"bye");
        Ok(())
    }

    async fn serve(&self, conn: &Connection, send: &mut SendStream, recv: &mut RecvStream) -> std::result::Result<(), String> {
        let hello: Hello = timed(STEP, "hello", read_msg_max(recv, MAX_MSG)).await?;
        let expected = proof(&self.zone_id, conn.remote_id().as_bytes(), self.ep.id().as_bytes());
        keys::verify(&hello.device, &expected, &hello.proof).map_err(|_| OUTSIDE)?;
        // Someone may have been removed since the last look.
        let known = self.look().await;
        let person = known.person(&hello.device).ok_or(OUTSIDE)?.clone();
        if hello.v != PROTOCOL {
            return Err("one of the two devices needs a newer version of ShareZone".into());
        }
        if known.outdated {
            return Err("the other device needs a newer version of ShareZone".into());
        }
        let (entry, offset) = match hello.want {
            Want::File { entry, offset } => (entry, offset),
            Want::Previews { hashes } => return self.give_previews(&known, &hashes, send).await,
        };
        let (local, name) = self.shared(&known, &entry).ok_or("the file is no longer shared")?;
        if offset > local.size {
            return Err("bad resume offset".into());
        }
        let ask = match (self.cfg.rules)(known.person(&self.device) == Some(&person)).await {
            Verdict::Give => false,
            Verdict::Ask => true,
            Verdict::Refuse(why) => return Err(why),
        };
        let from = &known.state.members[&person];
        let who = format!("{} ({})", from.name, from.devices[&hello.device]);
        if ask {
            write_msg(send, &Reply::Wait).await?;
            let (answer, rx) = oneshot::channel();
            self.asks.send(Ask { device: hello.device.clone(), entry, who: who.clone(), file: name.clone(), answer }).map_err(|_| "nobody is there to answer")?;
            let yes = tokio::select! {
                a = tokio::time::timeout(ASK, rx) => matches!(a, Ok(Ok(true))),
                _ = conn.closed() => return Err("the other device gave up".into()),
            };
            if !yes {
                return Err("declined".into());
            }
            // That may have taken a while.
            let known = self.look().await;
            known.person(&hello.device).ok_or(OUTSIDE)?;
            self.shared(&known, &entry).ok_or("the file is no longer shared")?;
        }
        // Edited since: what's in there now was never shared.
        let is = hashed(self.cfg.open.clone(), local.path.clone(), local.strip).await.map_err(|_| "the file is gone from the other device")?;
        if is != (local.hash, local.size) {
            return Err("the file changed on the other device since it was shared".into());
        }
        let (open, path) = (self.cfg.open.clone(), local.path.clone());
        let f = tokio::task::spawn_blocking(move || open(&path)).await.map_err(|e| e.to_string())?.map_err(|_| "the file is gone from the other device")?;
        let sent = Sent::new(self, Sending { name, who, done: offset, total: local.size });
        write_msg(send, &Reply::Ready { size: local.size }).await?;
        if let Err(e) = net::send(send, f.into(), offset, local.size, local.strip, &sent).await {
            // Nothing else may follow: the receiver would take a reason for part of the file.
            let _ = send.reset(1u32.into());
            return Err(e);
        }
        let out: Outcome = timed(Duration::from_secs(600), "confirmation", read_msg_max(recv, MAX_MSG)).await?;
        if !out.ok {
            tracing::debug!("the receiver rejected the file: {:?}", out.detail);
        }
        Ok(())
    }

    async fn give_previews(&self, known: &Known, hashes: &[String], send: &mut SendStream) -> std::result::Result<(), String> {
        // Only what belongs to a file that is shared here and now.
        let listed: HashSet<&String> = known.files.iter().filter(|f| f.until > now_ms()).filter_map(|f| f.preview.as_ref()).collect();
        for hash in hashes.iter().take(PREVIEWS).filter(|h| listed.contains(h)) {
            if let Some(data) = self.preview(hash) {
                timed(STEP, "sending a preview", write_msg(send, &Reply::Preview { hash: hash.clone(), data })).await?;
            }
        }
        write_msg(send, &Reply::End).await?;
        send.finish().map_err(|e| e.to_string())
    }

    fn shared(&self, known: &Known, entry: &EntryId) -> Option<(Arc<Local>, String)> {
        let f = known.files.iter().find(|f| f.device == self.device && f.entry == *entry && f.until > now_ms())?;
        Some((self.local.lock().unwrap().get(entry)?.clone(), f.meta.name.clone()))
    }
}

/// The reason comes from the other side.
fn refused(reason: &str) -> String {
    format!("refused: {}", reason.chars().take(200).collect::<String>())
}

async fn hashed(open: Opener, path: PathBuf, strip: bool) -> std::io::Result<(hash::Hash, u64)> {
    let read = move || {
        let f = std::io::BufReader::new(open(&path)?);
        if strip { gps::hash_stripped(f) } else { hash::blake3_reader(f) }
    };
    tokio::task::spawn_blocking(read).await.map_err(std::io::Error::other)?
}

async fn accept_loop(this: Weak<Online>, ep: Endpoint) {
    while let Some(incoming) = ep.accept().await {
        let Some(t) = this.upgrade() else { break };
        tokio::spawn(async move {
            if let Err(e) = t.handle(incoming).await {
                tracing::debug!("request for a file: {e}");
            }
        });
    }
}
