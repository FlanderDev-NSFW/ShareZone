//! UniFFI bindings over `sharezone-accountless` for the Android app (docs/DESIGN.md §7.1).
//!
//! Kotlin sees one object, `ShareZone`, plus plain records. IDs cross the boundary as strings;
//! `async` methods become `suspend` functions run on a tokio runtime. What starts something in
//! the background has to be `async` for that reason, even if it doesn't wait for anything.

use std::{
    collections::{BTreeSet, HashSet},
    os::fd::{FromRawFd, OwnedFd},
    path::Path,
    sync::Arc,
};

use sharezone_accountless::{
    Error,
    hub::{self, Hub, Platform},
    join::{Kind, Link},
    phrase,
    wake::Push,
};
use sharezone_core::{
    Conditions, DetectOutcome, DetectedFile, EntryKind, KeyWrapper, gps,
    store::{SHARED_VOLUME, now_ms},
};
use sharezone_crypto::hash;
use tokio::sync::{Mutex, mpsc::UnboundedReceiver, watch};
use uuid::Uuid;

mod records;
pub use records::*;

uniffi::setup_scaffolding!();

// ---------------------------------------------------------------- errors

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SzError {
    /// The server can't be reached; what was asked for may still be told later.
    #[error("{msg}")]
    Unreachable { msg: String },
    #[error("{msg}")]
    Other { msg: String },
}

impl From<Error> for SzError {
    fn from(e: Error) -> Self {
        let msg = hub::explain(&e);
        match e {
            Error::Server(_) => Self::Unreachable { msg },
            _ => Self::Other { msg },
        }
    }
}

/// Something in Kotlin that nobody expected. Without this it would be a panic.
impl From<uniffi::UnexpectedUniFFICallbackError> for SzError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        // Only what kind of exception: the rest may contain names of files.
        other(format!("the app failed ({})", e.reason.split([':', '\n']).next().unwrap_or_default()))
    }
}

fn other(m: impl std::fmt::Display) -> SzError {
    SzError::Other { msg: m.to_string() }
}

type Result<T> = std::result::Result<T, SzError>;

fn uuid(s: &str) -> Result<Uuid> {
    Uuid::parse_str(s).map_err(|_| other("bad id"))
}

// ---------------------------------------------------------------- what Kotlin does for Rust

/// Implemented in Kotlin with an Android Keystore key.
#[uniffi::export(with_foreign)]
pub trait SeedWrapper: Send + Sync {
    fn wrap(&self, plain: Vec<u8>) -> Result<Vec<u8>>;
    fn unwrap(&self, wrapped: Vec<u8>) -> Result<Vec<u8>>;
}

struct Wrap(Arc<dyn SeedWrapper>);

impl KeyWrapper for Wrap {
    fn wrap(&self, plain: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
        self.0.wrap(plain).map_err(|e| e.to_string())
    }
    fn unwrap(&self, wrapped: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
        self.0.unwrap(wrapped).map_err(|e| e.to_string())
    }
}

/// The phone's part. Called on threads that may wait.
#[uniffi::export(with_foreign)]
pub trait Phone: Send + Sync {
    /// Opens what the index stored: a content URI, or a path for share-sheet copies. Ownership
    /// of the descriptor passes to Rust (`ParcelFileDescriptor.detachFd()`).
    fn open_fd(&self, uri: String) -> Result<i32>;
    /// Puts a finished download where the user finds it, and returns its URI.
    fn keep(&self, file: ArrivedRecord) -> Result<String>;
    fn conditions(&self) -> ConditionsRecord;
}

fn owned(fd: i32) -> std::io::Result<std::fs::File> {
    if fd < 0 {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: the caller hands over an open descriptor it no longer uses.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) }.into())
}

fn platform(downloads: String, phone: Arc<dyn Phone>) -> Platform {
    let (opens, keeps) = (phone.clone(), phone.clone());
    Platform {
        open: Arc::new(move |p| owned(opens.open_fd(p.to_string_lossy().into_owned()).map_err(std::io::Error::other)?)),
        keep: Some(Arc::new(move |a| {
            let phone = keeps.clone();
            Box::pin(async move {
                let failed = |e: String| Error::Transfer(format!("saving the file: {e}"));
                let done = tokio::task::spawn_blocking(move || phone.keep(a.into())).await.map_err(|e| failed(e.to_string()))?;
                done.map(Into::into).map_err(|e| failed(e.to_string()))
            })
        })),
        // Kotlin says when: usually this is only opened to look for new photos.
        awake: false,
        ..Platform::new(
            downloads.into(),
            Arc::new(move || {
                let phone = phone.clone();
                Box::pin(async move {
                    let now = tokio::task::spawn_blocking(move || phone.conditions()).await;
                    now.map_or_else(|_| Conditions::default(), |c| Conditions { metered: c.metered, low_battery: c.low_battery })
                })
            }),
        )
    }
}

// ---------------------------------------------------------------- links and phrases

/// Twelve new words. They aren't stored anywhere; [`ShareZone::introduce`] takes them.
#[uniffi::export]
pub fn new_phrase() -> String {
    phrase::new().to_string()
}

/// The link in a text or QR code, if there is a complete one.
#[uniffi::export]
pub fn parse_link(text: String) -> Option<LinkRecord> {
    let l: Link = text.parse().ok()?;
    Some(LinkRecord { purpose: l.purpose.into(), server: l.server.clone(), link: l.to_string() })
}

// ---------------------------------------------------------------- the object

#[derive(uniffi::Object)]
pub struct ShareZone {
    hub: Arc<Hub>,
    events: Mutex<UnboundedReceiver<hub::Event>>,
    news: Mutex<watch::Receiver<u64>>,
    progress: Mutex<watch::Receiver<()>>,
    /// A copy that is being added looks as if nobody needed it.
    copies: std::sync::Mutex<()>,
}

#[uniffi::export(async_runtime = "tokio")]
impl ShareZone {
    /// `folder` holds the data and has to exist. Nobody hears of this device before
    /// [`ShareZone::wake`].
    #[uniffi::constructor]
    pub async fn open(folder: String, downloads: String, wrapper: Arc<dyn SeedWrapper>, phone: Arc<dyn Phone>) -> Result<Arc<Self>> {
        let (hub, events) = Hub::open_on(Some(Path::new(&folder)), Some(&Wrap(wrapper)), platform(downloads, phone)).await?;
        let (news, progress) = (Mutex::new(hub.news()), Mutex::new(hub.progress()));
        Ok(Arc::new(ShareZone { hub, events: Mutex::new(events), news, progress, copies: Default::default() }))
    }

    /// The end, before the data is removed or the process ends.
    pub async fn shut_down(&self) {
        self.hub.shut_down().await;
    }

    /// Connect, or connect anew after the network changed.
    pub async fn wake(&self) {
        self.hub.wake();
    }

    /// Say goodbye to the others and disconnect. Knocks can still wake this phone.
    pub async fn sleep(&self) {
        self.hub.sleep().await;
    }

    /// Look for news now. Works without [`ShareZone::wake`], too, but the others then take this
    /// phone to be reachable until [`ShareZone::sleep`].
    pub async fn sync(&self) -> Result<()> {
        Ok(self.hub.sync().await?)
    }

    /// Download now what is set to be downloaded by itself; returns when that's done.
    pub async fn pull(&self) {
        self.hub.pull().await;
    }

    // ------------------------------------------------------------ waiting for something
    // For one listener each: what one was told, another doesn't hear.

    /// Zones, people or files changed since the last call.
    pub async fn wait_news(&self) {
        let _ = self.news.lock().await.changed().await;
    }

    /// Transfers or invitations moved on since the last call.
    pub async fn wait_progress(&self) {
        let _ = self.progress.lock().await.changed().await;
    }

    /// Something the user should be told. Everything else that happens is in
    /// [`ShareZone::transfers`] and [`ShareZone::pairings`].
    pub async fn wait_event(&self) -> Option<Happened> {
        let mut events = self.events.lock().await;
        loop {
            return Some(match events.recv().await? {
                hub::Event::Removed { zone } => Happened::Removed { zone },
                hub::Event::NewWords { made_on } => Happened::NewPhrase { made_on },
                hub::Event::Copied { zone } => Happened::Copied { zone },
                hub::Event::Question { .. } | hub::Event::Compare { .. } => continue,
            });
        }
    }

    // ------------------------------------------------------------ this person

    /// `None` before the first start is done.
    pub fn me(&self) -> Option<MeRecord> {
        self.hub.me().map(|m| MeRecord { name: m.name, device: m.device })
    }

    pub fn introduce(&self, person: String, device: String, words: String) -> Result<()> {
        Ok(self.hub.introduce(&person, &device, &words)?)
    }

    /// Whether the phrase was typed since the app started, so that it needn't be again.
    pub fn knows_phrase(&self) -> bool {
        self.hub.knows_phrase()
    }

    /// Another recovery phrase, for all zones. Returns the names of those where it didn't work.
    pub async fn renew_phrase(&self, words: String) -> Result<Vec<String>> {
        Ok(self.hub.new_words(&words).await?)
    }

    /// Recovery phrases that were made on other devices of this user. Was it them?
    pub fn phrase_questions(&self) -> Vec<PhraseQuestion> {
        self.hub.words_questions().into_iter().map(|q| PhraseQuestion { id: q.id, made_on: q.made_on, zones: q.zones }).collect()
    }

    pub async fn answer_phrase(&self, id: String, yes: bool) -> Result<()> {
        Ok(self.hub.answer_words(&id, yes).await?)
    }

    pub fn prefs(&self) -> PrefsRecord {
        self.hub.prefs().into()
    }

    pub async fn set_prefs(&self, prefs: PrefsRecord) -> Result<()> {
        Ok(self.hub.set_prefs(prefs.into()).await?)
    }

    // ------------------------------------------------------------ zones

    pub fn zones(&self) -> Vec<ZoneRecord> {
        self.hub.zones().into_iter().map(|z| self.zone_record(z)).collect()
    }

    /// Why zones that are there can't be opened.
    pub fn broken(&self) -> Vec<String> {
        self.hub.broken().into_iter().map(|(_, why)| why).collect()
    }

    pub async fn create_zone(&self, server: String, name: String) -> Result<String> {
        Ok(self.hub.create(&server, &name).await?.to_string())
    }

    pub async fn rename_zone(&self, zone: String, name: String) -> Result<()> {
        Ok(self.hub.change_settings(&uuid(&zone)?, |s| s.name = name.trim().into()).await?)
    }

    pub async fn set_days(&self, zone: String, days: u32) -> Result<()> {
        Ok(self.hub.change_settings(&uuid(&zone)?, |s| s.days = days).await?)
    }

    pub async fn set_zone_strip_gps(&self, zone: String, on: bool) -> Result<()> {
        Ok(self.hub.change_settings(&uuid(&zone)?, |s| s.strip_gps = on).await?)
    }

    pub async fn set_role(&self, zone: String, member: String, role: Role) -> Result<()> {
        Ok(self.hub.set_role(&uuid(&zone)?, &member, role.into()).await?)
    }

    pub async fn remove_person(&self, zone: String, member: String) -> Result<()> {
        Ok(self.hub.remove_person(&uuid(&zone)?, &member).await?)
    }

    pub async fn remove_device(&self, zone: String, device: String) -> Result<()> {
        Ok(self.hub.remove_device(&uuid(&zone)?, &device).await?)
    }

    pub async fn leave(&self, zone: String) -> Result<()> {
        Ok(self.hub.leave(&uuid(&zone)?).await?)
    }

    /// Take this phone out of all zones, before its data is removed. If it fails, others go on
    /// seeing it.
    pub async fn leave_all(&self) -> Result<()> {
        Ok(self.hub.leave_all().await?)
    }

    /// Remove a zone from this phone only.
    pub async fn forget(&self, zone: String) -> Result<()> {
        Ok(self.hub.forget(&uuid(&zone)?).await?)
    }

    /// Whether files found on this phone are shared in `zone` from now on.
    pub fn set_zone_publish(&self, zone: String, on: bool) -> Result<()> {
        self.hub.store.set_zone_publish(&uuid(&zone)?, on).map_err(other)
    }

    /// Whether what others share there from now on is downloaded by itself.
    pub fn set_auto_pull(&self, zone: String, on: bool) -> Result<()> {
        self.hub.store.set_auto_pull(&uuid(&zone)?, on).map_err(other)
    }

    // ------------------------------------------------------------ files

    /// Newest first, as far as they are known here.
    pub fn files(&self, zone: String) -> Result<Vec<FileRecord>> {
        let id = uuid(&zone)?;
        let files = self.hub.files(&id);
        let Some(z) = self.hub.zone(&id) else { return Ok(vec![]) };
        let mut local = self.hub.local(&id, &files);
        Ok(files
            .into_iter()
            .map(|f| FileRecord {
                id: f.entry.to_string(),
                zone_id: zone.clone(),
                mine: f.device == z.device,
                from: z.whose(&f.device),
                here: f.device == z.device || z.here.contains(&f.device),
                name: f.meta.name,
                size: f.meta.size,
                mime: f.meta.mime,
                kind: f.meta.kind.as_str().into(),
                taken_at: f.meta.taken_at,
                thumb: f.preview.and_then(|p| self.hub.preview(&id, &p)),
                shared_at: f.at,
                expires_at: f.until,
                local: local.remove(&f.entry).map(|p| p.to_string_lossy().into_owned()),
            })
            .collect())
    }

    /// Get a file; returns where [`Phone::keep`] put it. Goes on if nobody waits for it. If it
    /// fails, that's in [`ShareZone::transfers`], too, as soon as it had begun.
    pub async fn download(&self, zone: String, file: String) -> Result<String> {
        Ok(self.hub.download(uuid(&zone)?, uuid(&file)?).await?.to_string_lossy().into_owned())
    }

    /// Tell the others about files that are new or gone. Returns how many were new.
    pub async fn publish(&self) -> Result<u32> {
        Ok(count(self.hub.publish().await?))
    }

    /// Take a file of this phone out of its zone. It stays where it is.
    pub async fn unshare(&self, file: String) -> Result<()> {
        Ok(self.hub.unshare(&uuid(&file)?).await?)
    }

    /// Running and failed downloads, and questions; the latest first.
    pub fn transfers(&self) -> Vec<TransferRecord> {
        self.hub.transfers().into_iter().map(Into::into).collect()
    }

    /// What this phone is sending right now.
    pub fn sending(&self) -> Vec<SendingRecord> {
        self.hub.sending().into_iter().map(|s| SendingRecord { name: s.name, who: s.who, done: s.done, total: s.total }).collect()
    }

    /// Stop a download, or take a failed one off the list.
    pub fn stop(&self, transfer: u64) {
        self.hub.stop(transfer);
    }

    /// Answer a question. `false`: the other side has given up meanwhile.
    pub fn decide(&self, transfer: u64, yes: bool) -> bool {
        self.hub.decide(transfer, yes)
    }

    // ------------------------------------------------------------ invitations

    /// Invitations from here and links that were opened here, the latest first.
    pub fn pairings(&self) -> Vec<PairingRecord> {
        self.hub.pairings().into_iter().map(Into::into).collect()
    }

    /// `role` is for a new person only.
    pub async fn invite(&self, zone: String, purpose: Purpose, role: Role) -> Result<u64> {
        let (kind, valid) = match purpose {
            Purpose::Person => (Kind::Person(role.into()), hub::PERSON_VALID),
            Purpose::Device => (Kind::Device, hub::DEVICE_VALID),
            Purpose::Recover => (Kind::Recover, hub::DEVICE_VALID),
        };
        Ok(self.hub.invite(uuid(&zone)?, kind, valid).await?)
    }

    /// Open a link. `device`: this phone's name, if it wasn't introduced yet. `words`: the
    /// recovery phrase, for a link for someone who lost their devices.
    pub async fn join(&self, link: String, device: Option<String>, words: Option<String>) -> Result<u64> {
        Ok(self.hub.join(&link, device.as_deref(), words.as_deref()).await?)
    }

    /// Both sides see the same number: let the other one in.
    pub fn confirm_pairing(&self, id: u64) {
        self.hub.confirm_pairing(id);
    }

    /// Say no, stop waiting, or take a finished one off the list.
    pub fn cancel_pairing(&self, id: u64) {
        self.hub.cancel_pairing(id);
    }

    // ------------------------------------------------------------ push

    /// UnifiedPush gave this phone an address (with Web Push keys, base64url) for a zone.
    pub async fn set_push(&self, zone: String, url: String, p256dh: String, auth: String) -> Result<()> {
        Ok(self.hub.set_push(&uuid(&zone)?, Some(Push { url, p256dh, auth })).await?)
    }

    pub async fn clear_push(&self, zone: String) -> Result<()> {
        Ok(self.hub.set_push(&uuid(&zone)?, None).await?)
    }

    /// Something came in by push, decrypted. The zone of whoever wants this phone to
    /// [`ShareZone::wake`]; `None` if it's nothing of the kind.
    pub fn knocked(&self, message: Vec<u8>) -> Option<String> {
        self.hub.knocked(&message).map(|z| z.to_string())
    }

    // ------------------------------------------------------------ local index (detection workers)

    pub fn scan_cursor(&self, volume: String) -> Result<Option<ScanCursor>> {
        Ok(self.hub.store.scan_cursor(&volume).map_err(other)?.map(|(version, generation)| ScanCursor { version, generation }))
    }

    pub fn set_scan_cursor(&self, volume: String, version: String, generation: i64) -> Result<()> {
        self.hub.store.set_scan_cursor(&volume, &version, generation).map_err(other)
    }

    pub fn record_detected(&self, file: DetectedRecord) -> Result<DetectResult> {
        let f = DetectedFile {
            volume: file.volume,
            media_id: file.media_id,
            uri: file.uri,
            name: file.name,
            size: file.size,
            mime: file.mime,
            kind: EntryKind::parse(&file.kind),
            taken_at: file.taken_at,
            added_at: file.added_at,
        };
        Ok(match self.hub.store.record_detected(&f).map_err(other)? {
            DetectOutcome::New(local_id) => DetectResult { local_id, is_new: true },
            DetectOutcome::Known(local_id) => DetectResult { local_id, is_new: false },
        })
    }

    pub fn files_needing_hash(&self, limit: u32) -> Result<Vec<HashJob>> {
        Ok(self.hub.store.files_needing_hash(limit).map_err(other)?.into_iter().map(|(local_id, uri)| HashJob { local_id, uri }).collect())
    }

    /// Hash the file behind `fd` (ownership passes to Rust, which closes it; Kotlin uses
    /// `ParcelFileDescriptor.detachFd()`). Returns `false` if it duplicates an indexed file.
    pub fn set_hash_from_fd(&self, local_id: i64, fd: i32) -> Result<bool> {
        let file = owned(fd).map_err(other)?;
        let mime = self.hub.store.local_file(local_id).map_err(other)?.map(|f| f.file.mime).unwrap_or_default();
        let (h, _, stripped) = self.hashed(&mime, file)?;
        self.hub.store.set_hash_variant(local_id, &h, stripped).map_err(other)
    }

    pub fn set_thumbnail(&self, local_id: i64, webp: Vec<u8>) -> Result<()> {
        self.hub.store.set_thumbnail(local_id, &webp).map_err(other)
    }

    pub fn mark_deleted(&self, volume: String, media_id: i64) -> Result<()> {
        self.hub.store.mark_deleted(&volume, media_id).map_err(other)
    }

    /// Safety net: every indexed file of `volume` missing from `present` counts as deleted.
    pub fn reconcile_volume(&self, volume: String, present: Vec<i64>) -> Result<u32> {
        let set: BTreeSet<i64> = present.into_iter().collect();
        Ok(count(self.hub.store.reconcile_volume(&volume, &set).map_err(other)?))
    }

    /// Share-sheet target: a file the app copied into its own storage at `path`, for `zone`
    /// only. `thumb` is an optional WebP picture. `false`: this phone shares the same there
    /// already, and the copy isn't needed.
    pub fn add_shared_file(&self, path: String, name: String, mime: String, zone: String, thumb: Option<Vec<u8>>) -> Result<bool> {
        let (z, store) = (uuid(&zone)?, &self.hub.store);
        let (h, size, stripped) = self.hashed(&mime, std::fs::File::open(&path).map_err(other)?)?;
        let listed: HashSet<Uuid> = self.hub.files(&z).into_iter().map(|f| f.entry).collect();
        let before = store.publications_of(&z, &h).map_err(other)?;
        if before.iter().any(|(e, state)| state == "pending" || state == "published" && listed.contains(e)) {
            return Ok(false);
        }
        let kind = match mime.split('/').next() {
            Some("image") => EntryKind::Photo,
            Some("video") => EntryKind::Video,
            _ => EntryKind::Other,
        };
        // Any number that no other copy has.
        let _one = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        let media_id = (Uuid::now_v7().as_u128() >> 65) as i64;
        let f = DetectedFile { volume: SHARED_VOLUME.into(), media_id, uri: path, name, size, mime, kind, taken_at: None, added_at: now_ms() };
        let (DetectOutcome::New(id) | DetectOutcome::Known(id)) = store.record_detected(&f).map_err(other)?;
        if let Some(t) = thumb {
            store.set_thumbnail(id, &t).map_err(other)?;
        }
        store.set_hash_variant(id, &h, stripped).map_err(other)?;
        store.publish_anew(id, &z).map_err(other)?;
        Ok(true)
    }

    /// Delete share-sheet copies that nobody can get any more. Returns how many.
    pub fn prune_shared_copies(&self) -> Result<u32> {
        let _one = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = 0;
        for (id, path) in self.hub.stale_copies()? {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => continue,
                _ => self.hub.store.drop_shared_copy(id).map_err(other)?,
            }
            n += 1;
        }
        Ok(n)
    }
}

impl ShareZone {
    /// As it will be handed out: without location data if that is asked for.
    fn hashed(&self, mime: &str, file: std::fs::File) -> Result<(hash::Hash, u64, bool)> {
        let strip = self.hub.strip_gps() && gps::applies_to(mime);
        let f = std::io::BufReader::new(file);
        let (h, size) = if strip { gps::hash_stripped(f) } else { hash::blake3_reader(f) }.map_err(other)?;
        Ok((h, size, strip))
    }

    fn zone_record(&self, z: hub::ZoneView) -> ZoneRecord {
        let store = &self.hub.store;
        let push = self.hub.push(&z.id);
        ZoneRecord {
            id: z.id.to_string(),
            can_share: z.can_share(),
            owner: z.owner(),
            publish: store.zone_publish(&z.id).unwrap_or(false),
            auto_pull: store.auto_pull(&z.id).unwrap_or(false),
            push: match push {
                None => PushState::None,
                Some((_, false)) => PushState::Fine,
                Some((_, true)) => PushState::Outdated,
            },
            people: z.people.iter().map(|p| person(p, &z.here, &z.device)).collect(),
            name: z.settings.name,
            days: z.settings.days,
            strip_gps: z.settings.strip_gps,
            is_in: z.is_in,
            leaving: z.leaving,
            last_contact: z.last_contact,
            problem: z.problem,
            notice: z.notice,
            phrase_missing: z.words_missing,
        }
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
