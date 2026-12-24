//! UniFFI bindings over `sharezone-core` for the Android app (DESIGN.md §7.1, M3).
//!
//! Kotlin sees one object, `ShareZone`, plus plain records. IDs cross the boundary as strings;
//! `async` methods become `suspend` functions run on a tokio runtime.

use std::{
    collections::{BTreeSet, HashMap},
    os::fd::{FromRawFd, OwnedFd},
    path::Path,
    sync::Arc,
};

use sharezone_core::{
    CachedEntry, Core, CoreError, DetectOutcome, DetectedFile, EntryKind, KeyWrapper,
    api::ApiError,
    store::{SHARED_VOLUME, now_ms},
};
use sharezone_crypto::CryptoError;
use sharezone_proto::{CreateInviteReq, GlobalRole, Platform, ZoneId, ZoneInfo, ZoneRole, ZoneSettingsPatch};
use uuid::Uuid;

mod transfers;
pub use transfers::*;

uniffi::setup_scaffolding!();

// ---------------------------------------------------------------- errors

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SzError {
    /// The server refused the request (`status` is the HTTP status, `code` the server's code).
    #[error("{msg}")]
    Server { status: u16, code: String, msg: String },
    /// The server couldn't be reached.
    #[error("{msg}")]
    Network { msg: String },
    /// Something the server sent failed verification: treat as an alarm, not a glitch.
    #[error("{msg}")]
    Security { msg: String },
    #[error("{msg}")]
    Other { msg: String },
}

impl From<CoreError> for SzError {
    fn from(e: CoreError) -> Self {
        let message = e.to_string();
        match e {
            CoreError::Api(ApiError::Http { status, code, message }) => Self::Server { status, code, msg: message },
            CoreError::Api(ApiError::Transport(_)) => Self::Network { msg: message },
            CoreError::Crypto(_) => Self::Security { msg: message },
            _ => Self::Other { msg: message },
        }
    }
}

impl From<CryptoError> for SzError {
    fn from(e: CryptoError) -> Self {
        Self::Security { msg: e.to_string() }
    }
}

fn other(m: impl std::fmt::Display) -> SzError {
    SzError::Other { msg: m.to_string() }
}

fn zone_id(s: &str) -> Result<ZoneId, SzError> {
    Uuid::parse_str(s).map_err(|_| other("bad zone id"))
}

fn role(s: &str) -> Result<ZoneRole, SzError> {
    ZoneRole::parse(s).ok_or_else(|| other("role must be owner, member or viewer"))
}

// ---------------------------------------------------------------- key wrapping

/// Implemented in Kotlin with an Android Keystore key.
#[uniffi::export(with_foreign)]
pub trait SeedWrapper: Send + Sync {
    fn wrap(&self, plain: Vec<u8>) -> Result<Vec<u8>, SzError>;
    fn unwrap(&self, wrapped: Vec<u8>) -> Result<Vec<u8>, SzError>;
}

struct Wrap(Arc<dyn SeedWrapper>);

impl KeyWrapper for Wrap {
    fn wrap(&self, plain: Vec<u8>) -> Result<Vec<u8>, String> {
        self.0.wrap(plain).map_err(|e| e.to_string())
    }
    fn unwrap(&self, wrapped: Vec<u8>) -> Result<Vec<u8>, String> {
        self.0.unwrap(wrapped).map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------- records

/// A zone member who started over with new devices; nothing is shared with those until
/// `confirm_identity` (DESIGN.md §5.6).
#[derive(uniffi::Record)]
pub struct NewIdentityRecord {
    pub user_id: String,
    pub anchor: String,
    /// Must equal the account fingerprint the person sees under Devices.
    pub fingerprint: String,
    /// Earlier times they started over that this device never confirmed.
    pub skipped: u32,
}

#[derive(uniffi::Record)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub platform: String,
    /// pending, active or revoked
    pub state: String,
    pub is_this_device: bool,
    pub trusted: bool,
    pub link_code: String,
    pub fingerprint: String,
    pub created_at: i64,
    pub last_seen: i64,
}

#[derive(uniffi::Record)]
pub struct MemberRecord {
    pub user_id: String,
    pub username: String,
    pub role: String,
}

/// An entry auto-pull should download now.
#[derive(uniffi::Record)]
pub struct PullRecord {
    pub zone_id: String,
    pub entry_id: String,
    pub mime: Option<String>,
}

#[derive(uniffi::Record)]
pub struct ZoneRecord {
    pub id: String,
    pub name: String,
    pub my_role: String,
    pub current_epoch: u32,
    pub expiry_days: u32,
    pub members: Vec<MemberRecord>,
    pub pending_members: Vec<MemberRecord>,
    /// The owner asks every member to remove GPS data from shared photos.
    pub strip_gps: bool,
}

impl From<ZoneInfo> for ZoneRecord {
    fn from(z: ZoneInfo) -> Self {
        let m = |v: Vec<sharezone_proto::ZoneMember>| {
            v.into_iter().map(|m| MemberRecord { user_id: m.user_id.to_string(), username: m.username, role: m.role.as_str().into() }).collect()
        };
        Self {
            id: z.id.to_string(),
            name: z.settings.name,
            my_role: z.my_role.as_str().into(),
            current_epoch: z.current_epoch,
            expiry_days: z.settings.expiry_days,
            members: m(z.members),
            pending_members: m(z.pending_members),
            strip_gps: z.settings.strip_gps_default,
        }
    }
}

#[derive(uniffi::Record)]
pub struct EntryRecord {
    pub id: String,
    pub zone_id: String,
    pub source_device: String,
    /// Published by this device.
    pub mine: bool,
    pub name: Option<String>,
    pub size: u64,
    pub mime: Option<String>,
    pub kind: Option<String>,
    pub blake3: Option<String>,
    pub taken_at: Option<i64>,
    pub thumb: Option<Vec<u8>>,
    pub created_at: i64,
    pub expires_at: i64,
    /// Why the entry can't be shown (no key yet, untrusted source…); `None` when it's fine.
    pub problem: Option<String>,
    /// Where this device saved the file, if it downloaded it (M4).
    pub downloaded: Option<String>,
    /// For this device's own entries: its file (content URI or path), if it's still there.
    pub own_file: Option<String>,
}

#[derive(uniffi::Record)]
pub struct SyncRecord {
    pub zone_id: String,
    pub error: Option<String>,
    pub keys_received: u32,
    pub keys_sent: u32,
    pub published: u32,
    pub deleted: u32,
    pub entries_fetched: u32,
}

#[derive(uniffi::Record)]
pub struct DetectedRecord {
    pub volume: String,
    pub media_id: i64,
    pub uri: String,
    pub name: String,
    pub size: u64,
    pub mime: String,
    /// photo, video, screenshot, screen_recording, download, other
    pub kind: String,
    pub taken_at: Option<i64>,
    pub added_at: i64,
}

#[derive(uniffi::Record)]
pub struct DetectResult {
    pub local_id: i64,
    pub is_new: bool,
}

#[derive(uniffi::Record)]
pub struct HashJob {
    pub local_id: i64,
    pub uri: String,
}

#[derive(uniffi::Record)]
pub struct ScanCursor {
    pub version: String,
    pub generation: i64,
}

#[derive(uniffi::Record)]
pub struct InviteRecord {
    pub token: String,
    pub expires_at: i64,
}

fn count(n: usize) -> u32 {
    n.min(u32::MAX as usize) as u32
}

// ---------------------------------------------------------------- the object

#[derive(uniffi::Object)]
pub struct ShareZone {
    core: Arc<Core>,
    server: String,
    transfers: std::sync::Mutex<Option<Arc<sharezone_core::Transfers>>>,
    events: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[uniffi::export(async_runtime = "tokio")]
impl ShareZone {
    /// Open the device state in `db_path` for `server` (origin, e.g. `https://sharezone.flander.dev`).
    #[uniffi::constructor]
    pub fn open(db_path: String, server: String, wrapper: Option<Arc<dyn SeedWrapper>>) -> Result<Arc<Self>, SzError> {
        let w = wrapper.map(Wrap);
        let core = Core::open_with(Some(Path::new(&db_path)), &server, w.as_ref().map(|w| w as &dyn KeyWrapper))?;
        Ok(Arc::new(Self {
            core: Arc::new(core),
            server: server.trim().trim_end_matches('/').to_string(),
            transfers: Default::default(),
            events: Default::default(),
        }))
    }

    pub fn device_id(&self) -> String {
        self.core.device_id()
    }

    pub fn link_code(&self) -> String {
        self.core.link_code()
    }

    pub fn fingerprint(&self) -> String {
        self.core.fingerprint()
    }

    pub fn link_qr_payload(&self) -> String {
        self.core.link_qr_payload()
    }

    pub fn user_id(&self) -> Option<String> {
        self.core.user_id().ok().flatten().map(|u| u.to_string())
    }

    pub fn is_signed_in(&self) -> bool {
        self.core.is_signed_in()
    }

    // ------------------------------------------------------------ account

    pub async fn redeem_invite(&self, token: String, username: String, password: String) -> Result<String, SzError> {
        Ok(self.core.redeem_invite(token.trim(), username.trim(), &password).await?.to_string())
    }

    /// Returns the device state: `active` or `pending` (needs approval from another device).
    pub async fn login(&self, username: String, password: String, device_name: String) -> Result<String, SzError> {
        Ok(self.core.login(username.trim(), &password, device_name.trim(), Platform::Android).await?.as_str().into())
    }

    pub async fn logout(&self) -> Result<(), SzError> {
        Ok(self.core.logout().await?)
    }

    /// Sign out for good: revoke this device (its zones change their keys), end the session.
    /// Fails if the server can't be reached; see `Core::sign_out`.
    pub async fn sign_out(&self) -> Result<(), SzError> {
        self.core.sign_out().await?;
        self.stop_events();
        Ok(())
    }

    pub async fn set_member_role(&self, zone: String, user_id: String, role: String) -> Result<(), SzError> {
        let user = Uuid::parse_str(&user_id).map_err(|_| other("bad user id"))?;
        let role = ZoneRole::parse(&role).ok_or_else(|| other("unknown role"))?;
        Ok(self.core.set_role(&zone_id(&zone)?, &user, role).await?)
    }

    pub async fn rename_zone(&self, zone: String, name: String) -> Result<(), SzError> {
        Ok(self.core.rename_zone(&zone_id(&zone)?, &name).await?)
    }

    pub async fn set_zone_strip_gps(&self, zone: String, on: bool) -> Result<(), SzError> {
        Ok(self.core.set_zone_strip_gps(&zone_id(&zone)?, on).await?)
    }

    pub fn auto_pull(&self, zone: String) -> Result<bool, SzError> {
        Ok(self.core.store().auto_pull(&zone_id(&zone)?).map_err(CoreError::from)?)
    }

    /// Download new entries of `zone` automatically (from now on; see `auto_pull_candidates`).
    pub fn set_auto_pull(&self, zone: String, on: bool) -> Result<(), SzError> {
        Ok(self.core.store().set_auto_pull(&zone_id(&zone)?, on).map_err(CoreError::from)?)
    }

    pub fn auto_pull_candidates(&self) -> Result<Vec<PullRecord>, SzError> {
        Ok(self
            .core
            .auto_pull_candidates()?
            .into_iter()
            .map(|(z, e, mime)| PullRecord { zone_id: z.to_string(), entry_id: e.to_string(), mime })
            .collect())
    }

    /// Delete share-sheet copies whose entries are gone or expired; returns how many.
    pub fn prune_shared_copies(&self) -> u32 {
        self.core.prune_shared_copies() as u32
    }

    pub async fn device_state(&self) -> Result<String, SzError> {
        Ok(self.core.device_state().await?.as_str().into())
    }

    // ------------------------------------------------------------ devices

    pub async fn own_devices(&self) -> Result<Vec<DeviceRecord>, SzError> {
        Ok(self
            .core
            .own_devices()
            .await?
            .into_iter()
            .map(|d| DeviceRecord {
                id: d.info.id,
                name: d.info.name,
                platform: d.info.platform.as_str().into(),
                state: d.info.state.as_str().into(),
                is_this_device: d.is_this_device,
                trusted: d.trusted,
                link_code: d.link_code,
                fingerprint: d.fingerprint,
                created_at: d.info.created_at,
                last_seen: d.info.last_seen,
            })
            .collect())
    }

    pub fn new_identities(&self) -> Result<Vec<NewIdentityRecord>, SzError> {
        Ok(self
            .core
            .new_identities()?
            .into_iter()
            .map(|n| NewIdentityRecord { user_id: n.user_id.to_string(), anchor: n.anchor, fingerprint: n.fingerprint, skipped: count(n.skipped) })
            .collect())
    }

    pub fn confirm_identity(&self, user_id: String, anchor: String) -> Result<(), SzError> {
        let user = Uuid::parse_str(&user_id).map_err(|_| other("bad user id"))?;
        Ok(self.core.confirm_identity(&user, &anchor)?)
    }

    /// The same on all of the user's devices.
    pub fn account_fingerprint(&self) -> Option<String> {
        self.core.account_fingerprint()
    }

    /// No other device could approve a new one.
    pub async fn is_only_device(&self) -> Result<bool, SzError> {
        Ok(self.core.is_only_device().await?)
    }

    /// `device` is a scanned QR payload or a device id.
    pub async fn approve_device(&self, device: String, name: String) -> Result<(), SzError> {
        Ok(self.core.approve_device(device.trim(), name.trim()).await?)
    }

    pub async fn revoke_device(&self, device_id: String) -> Result<(), SzError> {
        Ok(self.core.revoke_device(&device_id).await?)
    }

    // ------------------------------------------------------------ zones

    pub async fn zones(&self) -> Result<Vec<ZoneRecord>, SzError> {
        Ok(self.core.zones().await?.into_iter().map(Into::into).collect())
    }

    /// Names of the devices in a zone by device id, as the server lists them (for display only).
    pub async fn device_names(&self, zone: String) -> Result<HashMap<String, String>, SzError> {
        let devices = self.core.api().zone_devices(&zone_id(&zone)?).await.map_err(CoreError::from)?;
        Ok(devices.into_iter().map(|d| (d.device.id, d.device.name)).collect())
    }

    pub async fn create_zone(&self, name: String) -> Result<String, SzError> {
        Ok(self.core.create_zone(name.trim()).await?.to_string())
    }

    /// An invite link token for a new account that joins `zone` with `role` once an owner confirms.
    pub async fn create_zone_invite(&self, zone: String, role_name: String) -> Result<InviteRecord, SzError> {
        let r = self
            .core
            .api()
            .create_invite(&CreateInviteReq { role: GlobalRole::User, zone_id: Some(zone_id(&zone)?), zone_role: Some(role(&role_name)?), expires_in_hours: None })
            .await
            .map_err(CoreError::from)?;
        Ok(InviteRecord { token: r.token, expires_at: r.expires_at })
    }

    pub async fn add_member(&self, zone: String, user_id: String, role_name: String) -> Result<(), SzError> {
        let user = Uuid::parse_str(&user_id).map_err(|_| other("bad user id"))?;
        Ok(self.core.add_member(&zone_id(&zone)?, &user, role(&role_name)?).await?)
    }

    pub async fn remove_member(&self, zone: String, user_id: String) -> Result<(), SzError> {
        let user = Uuid::parse_str(&user_id).map_err(|_| other("bad user id"))?;
        Ok(self.core.remove_member(&zone_id(&zone)?, &user).await?)
    }

    pub async fn set_zone_expiry(&self, zone: String, days: u32) -> Result<(), SzError> {
        let patch = ZoneSettingsPatch { expiry_days: Some(days), ..Default::default() };
        self.core.api().patch_zone_settings(&zone_id(&zone)?, &patch).await.map_err(CoreError::from)?;
        Ok(())
    }

    pub fn zone_publish(&self, zone: String) -> Result<bool, SzError> {
        Ok(self.core.store().zone_publish(&zone_id(&zone)?).map_err(CoreError::from)?)
    }

    /// Whether files detected on this device are published to `zone` (from now on).
    pub fn set_zone_publish(&self, zone: String, publish: bool) -> Result<(), SzError> {
        self.core.store().set_zone_publish(&zone_id(&zone)?, publish).map_err(CoreError::from)?;
        Ok(())
    }

    // ------------------------------------------------------------ sync and listing

    pub async fn sync_zone(&self, zone: String) -> Result<SyncRecord, SzError> {
        let r = self.core.sync_zone(&zone_id(&zone)?).await?;
        Ok(SyncRecord {
            zone_id: zone,
            error: None,
            keys_received: count(r.keys_received),
            keys_sent: count(r.keys_sent),
            published: count(r.published),
            deleted: count(r.deleted),
            entries_fetched: count(r.entries_fetched),
        })
    }

    /// Sync every zone; one failing zone is reported in its record and doesn't stop the rest.
    pub async fn sync_all(&self) -> Result<Vec<SyncRecord>, SzError> {
        Ok(self
            .core
            .sync_all()
            .await?
            .into_iter()
            .map(|(z, r)| match r {
                Ok(r) => SyncRecord {
                    zone_id: z.to_string(),
                    error: None,
                    keys_received: count(r.keys_received),
                    keys_sent: count(r.keys_sent),
                    published: count(r.published),
                    deleted: count(r.deleted),
                    entries_fetched: count(r.entries_fetched),
                },
                Err(e) => SyncRecord { zone_id: z.to_string(), error: Some(e), keys_received: 0, keys_sent: 0, published: 0, deleted: 0, entries_fetched: 0 },
            })
            .collect())
    }

    /// Cached entries of a zone, newest first (no network).
    pub fn entries(&self, zone: String) -> Result<Vec<EntryRecord>, SzError> {
        let me = self.core.device_id();
        Ok(self
            .core
            .entries(&zone_id(&zone)?)?
            .into_iter()
            .map(|e: CachedEntry| EntryRecord {
                id: e.entry_id.to_string(),
                zone_id: e.zone_id.to_string(),
                mine: e.source_device == me,
                source_device: e.source_device,
                size: e.meta.as_ref().map_or(0, |m| m.size),
                name: e.meta.as_ref().map(|m| m.name.clone()),
                mime: e.meta.as_ref().map(|m| m.mime.clone()),
                kind: e.meta.as_ref().map(|m| m.kind.as_str().into()),
                blake3: e.meta.as_ref().map(|m| m.blake3.clone()),
                taken_at: e.meta.as_ref().and_then(|m| m.taken_at),
                thumb: e.thumb,
                created_at: e.created_at,
                expires_at: e.expires_at,
                downloaded: self.core.store().download_path(&e.entry_id).ok().flatten(),
                own_file: self.core.store().own_file(&e.entry_id).ok().flatten(),
                problem: e.problem,
            })
            .collect())
    }

    // ------------------------------------------------------------ local index (detection workers)

    pub fn scan_cursor(&self, volume: String) -> Result<Option<ScanCursor>, SzError> {
        Ok(self.core.store().scan_cursor(&volume).map_err(CoreError::from)?.map(|(version, generation)| ScanCursor { version, generation }))
    }

    pub fn set_scan_cursor(&self, volume: String, version: String, generation: i64) -> Result<(), SzError> {
        self.core.store().set_scan_cursor(&volume, &version, generation).map_err(CoreError::from)?;
        Ok(())
    }

    pub fn record_detected(&self, file: DetectedRecord) -> Result<DetectResult, SzError> {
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
        Ok(match self.core.store().record_detected(&f).map_err(CoreError::from)? {
            DetectOutcome::New(local_id) => DetectResult { local_id, is_new: true },
            DetectOutcome::Known(local_id) => DetectResult { local_id, is_new: false },
        })
    }

    pub fn files_needing_hash(&self, limit: u32) -> Result<Vec<HashJob>, SzError> {
        Ok(self
            .core
            .store()
            .files_needing_hash(limit)
            .map_err(CoreError::from)?
            .into_iter()
            .map(|(local_id, uri)| HashJob { local_id, uri })
            .collect())
    }

    /// Hash the file behind `fd` (ownership passes to Rust, which closes it; Kotlin uses
    /// `ParcelFileDescriptor.detachFd()`). Returns `false` if it duplicates an indexed file.
    pub fn set_hash_from_fd(&self, local_id: i64, fd: i32) -> Result<bool, SzError> {
        if fd < 0 {
            return Err(other("invalid file descriptor"));
        }
        // SAFETY: the caller hands over an open descriptor it no longer uses.
        let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let store = self.core.store();
        let mime = store.local_file(local_id).map_err(CoreError::from)?.map(|f| f.file.mime).unwrap_or_default();
        // Hashed as it will be published: without GPS data when that is asked for (M5).
        let (h, _, stripped) = self.core.hash_local(&mime, file).map_err(other)?;
        Ok(store.set_hash_variant(local_id, &h, stripped).map_err(CoreError::from)?)
    }

    pub fn set_thumbnail(&self, local_id: i64, webp: Vec<u8>) -> Result<(), SzError> {
        self.core.store().set_thumbnail(local_id, &webp).map_err(CoreError::from)?;
        Ok(())
    }

    pub fn mark_deleted(&self, volume: String, media_id: i64) -> Result<(), SzError> {
        self.core.store().mark_deleted(&volume, media_id).map_err(CoreError::from)?;
        Ok(())
    }

    /// Safety net: every indexed file of `volume` missing from `present` counts as deleted.
    pub fn reconcile_volume(&self, volume: String, present: Vec<i64>) -> Result<u32, SzError> {
        let set: BTreeSet<i64> = present.into_iter().collect();
        Ok(count(self.core.store().reconcile_volume(&volume, &set).map_err(CoreError::from)?))
    }

    /// Share-sheet target: a file the app copied into its own storage at `path`, published to
    /// `zone` only. `thumb` is an optional WebP thumbnail.
    pub fn add_shared_file(&self, path: String, name: String, mime: String, zone: String, thumb: Option<Vec<u8>>) -> Result<bool, SzError> {
        let z = zone_id(&zone)?;
        let file = std::fs::File::open(&path).map_err(other)?;
        let (h, size, stripped) = self.core.hash_local(&mime, file).map_err(other)?;
        let store = self.core.store();
        if store.publishes_hash(&z, &h).map_err(CoreError::from)? {
            return Ok(false); // already in this zone from this device: the caller drops its copy
        }
        let now = now_ms();
        let kind = if mime.starts_with("image/") {
            EntryKind::Photo
        } else if mime.starts_with("video/") {
            EntryKind::Video
        } else {
            EntryKind::Other
        };
        let f = DetectedFile {
            volume: SHARED_VOLUME.into(),
            media_id: now,
            uri: path,
            name,
            size,
            mime,
            kind,
            taken_at: None,
            added_at: now,
        };
        let id = match store.record_detected(&f).map_err(CoreError::from)? {
            DetectOutcome::New(id) | DetectOutcome::Known(id) => id,
        };
        if let Some(t) = thumb {
            store.set_thumbnail(id, &t).map_err(CoreError::from)?;
        }
        store.set_hash_variant(id, &h, stripped).map_err(CoreError::from)?;
        store.queue_publication(id, &z).map_err(CoreError::from)?;
        Ok(true)
    }
}
