//! The device-side engine: identity and session, device linking, verified zone state (roster,
//! certificates, keys), key distribution and rotation, publishing the local index as encrypted
//! entries, and fetching and decrypting other devices' entries.
//!
//! Everything the server returns is checked before use; see DESIGN.md §5.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use sharezone_crypto::{
    CryptoError, DeviceKey, ZoneKey,
    blob::{self, BlobKind},
    cert, link, roster,
    roster::Roster,
    zonekey,
};
use sharezone_proto::{
    CreateZoneReq, DeviceCertificate, DeviceId, DeviceInfo, DeviceState, EntryId, EnvelopeFor, LoginReq, NewEntry, Platform,
    PutKeysReq, RedeemInviteReq, RosterOp, SessionReq, SignedCertificate, UserId, ZoneDevice, ZoneId, ZoneInfo, ZoneRole,
    limits, session_signing_bytes,
};
use uuid::Uuid;

use crate::{
    api::{Api, ApiError},
    meta::EntryMeta,
    store::{CachedEntry, PendingPublication, Store, now_ms},
};

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error("local store: {0}")]
    Store(#[from] rusqlite::Error),
    #[error("{0}")]
    State(String),
}

pub type CoreResult<T> = Result<T, CoreError>;

fn state(m: impl Into<String>) -> CoreError {
    CoreError::State(m.into())
}

/// Set once this device changed a zone's key after its user started over.
fn fresh_key_flag(zone: &ZoneId) -> String {
    format!("fresh_key:{zone}")
}

/// Encrypts the device key seed at rest, e.g. with an Android Keystore key that never leaves
/// the secure hardware. Errors are reported as strings because they cross the FFI boundary.
pub trait KeyWrapper: Send + Sync {
    fn wrap(&self, plain: Vec<u8>) -> Result<Vec<u8>, String>;
    fn unwrap(&self, wrapped: Vec<u8>) -> Result<Vec<u8>, String>;
}

mod kv {
    pub const DEVICE_SEED: &str = "device_seed";
    pub const DEVICE_SEED_WRAPPED: &str = "device_seed_wrapped";
    pub const TOKEN: &str = "session_token";
    pub const USER_ID: &str = "user_id";
}

/// One of the signed-in user's devices.
#[derive(Debug, Clone)]
pub struct OwnDevice {
    pub info: DeviceInfo,
    pub is_this_device: bool,
    /// Its certificate chains back to the pinned anchor.
    pub trusted: bool,
    /// For pending devices: the code they display, to compare before approving.
    pub link_code: String,
    /// See [`link::fingerprint`]: compared when approving without the QR code.
    pub fingerprint: String,
}

/// A user who lost all devices and started over; this device doesn't trust the new ones until
/// its user confirms them (DESIGN.md §5.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIdentity {
    pub user_id: UserId,
    /// What [`Core::confirm_identity`] takes.
    pub anchor: DeviceId,
    /// Must equal the account fingerprint the person sees under Devices.
    pub fingerprint: String,
    /// They started over this many times before without this device confirming it.
    pub skipped: usize,
}

/// A device in a zone, as this client judges it.
#[derive(Debug, Clone)]
pub struct PeerDevice {
    pub device: ZoneDevice,
    pub trusted: bool,
    /// Trusted, and admitted by the verified roster.
    pub admitted: bool,
}

/// Verified state of one zone.
#[derive(Debug, Clone)]
pub struct ZoneView {
    pub info: ZoneInfo,
    pub roster: Roster,
    pub devices: Vec<PeerDevice>,
    /// This device holds the key for the zone's current epoch.
    pub has_current_key: bool,
    /// Differences between the server's member list and the verified roster (should be empty).
    pub warnings: Vec<String>,
}

impl ZoneView {
    pub fn my_role(&self, me: &UserId) -> Option<ZoneRole> {
        self.roster.role(me)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub keys_received: usize,
    pub keys_sent: usize,
    pub published: usize,
    pub deleted: usize,
    pub entries_fetched: usize,
}

pub struct Core {
    api: Api,
    store: Store,
    key: DeviceKey,
    /// For servers that don't store lists: what reaches the other devices, and what happened.
    pub(crate) swap: std::sync::Arc<crate::swap::SwapState>,
}

impl Core {
    /// Open (or create) the device state at `db` (`None` = in memory, for tests) for `server`,
    /// e.g. `https://sharezone.flander.dev`. A new install generates its device key here.
    pub fn open(db: Option<&Path>, server: &str) -> CoreResult<Self> {
        Self::open_with(db, server, None)
    }

    /// Like [`Core::open`], with the device key seed stored encrypted by `wrapper`. A seed stored
    /// in plain by an earlier version is wrapped and the plain copy removed.
    pub fn open_with(db: Option<&Path>, server: &str, wrapper: Option<&dyn KeyWrapper>) -> CoreResult<Self> {
        let store = match db {
            Some(p) => Store::open(p)?,
            None => Store::in_memory()?,
        };
        let seed_of = |v: Vec<u8>| -> CoreResult<DeviceKey> {
            let seed: [u8; 32] = v.try_into().map_err(|_| state("stored device key is corrupt"))?;
            Ok(DeviceKey::from_seed(&seed))
        };
        let key = match (wrapper, store.get(kv::DEVICE_SEED_WRAPPED)?, store.get(kv::DEVICE_SEED)?) {
            (Some(w), Some(wrapped), _) => seed_of(w.unwrap(wrapped).map_err(|e| state(format!("unwrapping the device key: {e}")))?)?,
            (None, Some(_), _) => return Err(state("the device key is wrapped but no key wrapper was given")),
            (Some(w), None, Some(plain)) => {
                let k = seed_of(plain)?;
                store.set(kv::DEVICE_SEED_WRAPPED, &w.wrap(k.seed().to_vec()).map_err(|e| state(format!("wrapping the device key: {e}")))?)?;
                store.remove(kv::DEVICE_SEED)?;
                k
            }
            (None, None, Some(plain)) => seed_of(plain)?,
            (w, None, None) => {
                let k = DeviceKey::generate();
                match w {
                    Some(w) => store.set(kv::DEVICE_SEED_WRAPPED, &w.wrap(k.seed().to_vec()).map_err(|e| state(format!("wrapping the device key: {e}")))?)?,
                    None => store.set(kv::DEVICE_SEED, k.seed().as_slice())?,
                }
                k
            }
        };
        let api = Api::new(server)?;
        api.set_token(store.get_str(kv::TOKEN)?);
        Ok(Self { api, store, key, swap: Default::default() })
    }

    pub fn api(&self) -> &Api {
        &self.api
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn device_id(&self) -> DeviceId {
        self.key.id()
    }

    /// The device's secret key seed, e.g. to build its iroh endpoint (M4).
    pub fn device_key(&self) -> &DeviceKey {
        &self.key
    }

    pub fn link_code(&self) -> String {
        link::link_code(&self.key.id()).expect("own id is valid")
    }

    pub fn fingerprint(&self) -> String {
        link::fingerprint(&self.key.id()).expect("own id is valid")
    }

    pub fn link_qr_payload(&self) -> String {
        link::link_qr_payload(&self.key.id())
    }

    pub fn user_id(&self) -> CoreResult<Option<UserId>> {
        Ok(self.store.get_str(kv::USER_ID)?.and_then(|s| Uuid::parse_str(&s).ok()))
    }

    pub(crate) fn me(&self) -> CoreResult<UserId> {
        self.user_id()?.ok_or_else(|| state("not signed in"))
    }

    pub fn is_signed_in(&self) -> bool {
        self.api.token().is_some()
    }

    // ------------------------------------------------------------ account and session

    pub async fn redeem_invite(&self, token: &str, username: &str, password: &str) -> CoreResult<UserId> {
        let r = self.api.redeem_invite(token, &RedeemInviteReq { username: username.into(), password: password.into() }).await?;
        Ok(r.user_id)
    }

    /// Password login, then prove possession of the device key. The account's first device is
    /// active at once and anchors its own certificate; later devices stay pending until an
    /// existing device approves them ([`Core::approve_device`]).
    pub async fn login(&self, username: &str, password: &str, device_name: &str, platform: Platform) -> CoreResult<DeviceState> {
        let id = self.key.id();
        let l = self
            .api
            .login(&LoginReq {
                username: username.into(),
                password: password.into(),
                device_id: id.clone(),
                device_name: device_name.into(),
                platform,
            })
            .await?;
        let signature = self.key.sign(&session_signing_bytes(&l.nonce, &self.key.public()));
        let s = self.api.session(&SessionReq { challenge_id: l.challenge_id, signature }).await?;
        if s.device_id != id {
            return Err(state("server bound the session to another device"));
        }
        self.api.set_token(Some(s.token.clone()));
        self.store.set(kv::TOKEN, s.token.as_bytes())?;
        self.store.set(kv::USER_ID, s.user_id.to_string().as_bytes())?;

        let me = self.api.me().await?;
        if me.device.state == DeviceState::Active && me.device.certificate.is_none() {
            // First device of the account: anchor the chain with a self-signed certificate.
            let sc = cert::sign_certificate(
                &self.key,
                DeviceCertificate { user_id: s.user_id, device_id: id.clone(), name: device_name.into(), created_at: now_ms() },
            );
            self.api.approve_device(&id, &sc).await?;
        }
        if me.device.state == DeviceState::Active {
            self.own_devices().await?;
        }
        Ok(me.device.state)
    }

    pub async fn logout(&self) -> CoreResult<()> {
        let r = self.api.logout().await;
        self.api.set_token(None);
        self.store.remove(kv::TOKEN)?;
        match r {
            Ok(()) | Err(ApiError::Http { status: 401, .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Current state of this device on the server (a pending device polls this after showing
    /// its link code).
    pub async fn device_state(&self) -> CoreResult<DeviceState> {
        Ok(self.api.me().await?.device.state)
    }

    // ------------------------------------------------------------ devices and trust

    /// Verify certificate chains for the users in `devices` and remember the result.
    fn absorb_certs<'a>(&self, devices: impl IntoIterator<Item = &'a DeviceInfo>) -> CoreResult<()> {
        let mut by_user: BTreeMap<UserId, Vec<(SignedCertificate, bool)>> = BTreeMap::new();
        for d in devices {
            if let Some(c) = &d.certificate {
                by_user.entry(d.user_id).or_default().push((c.clone(), d.state == DeviceState::Active));
            }
        }
        for (user, certs) in by_user {
            let known = self.store.user_trust(&user)?;
            let t = cert::verify_user_devices(&user, &certs, &known)?;
            if t != known {
                if t.unconfirmed.is_some() && t.unconfirmed != known.unconfirmed {
                    tracing::warn!(user = %user, "a user started over with a new device; waiting for a confirmation");
                }
                self.store.set_user_trust(&user, &t)?;
            }
        }
        Ok(())
    }

    fn is_trusted(&self, user: &UserId, device: &str) -> CoreResult<bool> {
        Ok(self.store.user_trust(user)?.trusted.contains(device))
    }

    /// Users whose new devices wait for a confirmation, in no particular order.
    pub fn new_identities(&self) -> CoreResult<Vec<NewIdentity>> {
        self.store
            .unconfirmed_users()?
            .into_iter()
            .map(|(user_id, n)| Ok(NewIdentity { user_id, fingerprint: link::fingerprint(&n.anchor)?, anchor: n.anchor, skipped: n.skipped.len() }))
            .collect()
    }

    /// The user compared the fingerprint of a [`NewIdentity`] with the person: trust the new
    /// devices from now on. The old ones only count for what they signed back then.
    pub fn confirm_identity(&self, user: &UserId, anchor: &str) -> CoreResult<()> {
        let mut t = self.store.user_trust(user)?;
        t.confirm(anchor)?;
        self.store.set_user_trust(user, &t)?;
        // What the new devices published so far was set aside as untrusted.
        self.store.refetch_entries()?;
        Ok(())
    }

    /// The fingerprint of this account's first device, the same on all of the user's devices.
    /// Others compare it when the user had to start over.
    pub fn account_fingerprint(&self) -> Option<String> {
        let anchor = self.store.user_trust(&self.user_id().ok()??).ok()?.anchor?;
        link::fingerprint(&anchor).ok()
    }

    /// No other device of this account could approve a new one.
    pub async fn is_only_device(&self) -> CoreResult<bool> {
        let me = self.key.id();
        Ok(!self.api.my_devices().await?.iter().any(|d| d.state == DeviceState::Active && d.id != me))
    }

    pub async fn own_devices(&self) -> CoreResult<Vec<OwnDevice>> {
        let me = self.me()?;
        let list = self.api.my_devices().await?;
        self.absorb_certs(&list)?;
        let trust = self.store.user_trust(&me)?;
        Ok(list
            .into_iter()
            .map(|info| OwnDevice {
                is_this_device: info.id == self.key.id(),
                trusted: trust.trusted.contains(&info.id),
                link_code: link::link_code(&info.id).unwrap_or_default(),
                fingerprint: link::fingerprint(&info.id).unwrap_or_default(),
                info,
            })
            .collect())
    }

    /// Approve a pending device of this user, identified by its QR payload or by its id after
    /// the user compared link codes.
    pub async fn approve_device(&self, device_id_or_qr: &str, name: &str) -> CoreResult<()> {
        let me = self.me()?;
        let target = link::parse_link_qr(device_id_or_qr).unwrap_or_else(|| device_id_or_qr.to_string());
        sharezone_crypto::keys::parse_device_id(&target)?;
        if !self.is_trusted(&me, &self.key.id())? {
            return Err(state("this device is not certified yet, so it can't approve others"));
        }
        let sc = cert::sign_certificate(&self.key, DeviceCertificate { user_id: me, device_id: target.clone(), name: name.into(), created_at: now_ms() });
        self.api.approve_device(&target, &sc).await?;
        self.own_devices().await?;
        // Hand the new device its zone keys now, not at this device's next sync: otherwise it
        // can't publish or read anything until then. Best effort; a later sync retries.
        for z in self.api.zones().await? {
            if let Err(e) = self.distribute_keys(&z.id).await {
                tracing::warn!(zone = %z.id, "key hand-over after approval failed: {e}");
            }
        }
        Ok(())
    }

    pub async fn revoke_device(&self, device: &str) -> CoreResult<()> {
        self.api.revoke_device(device).await?;
        Ok(())
    }

    // ------------------------------------------------------------ zones

    /// Zones the server says this user is in; local state of zones that disappeared is dropped.
    pub async fn zones(&self) -> CoreResult<Vec<ZoneInfo>> {
        let zones = self.api.zones().await?;
        for z in &zones {
            self.store.ensure_zone(&z.id)?;
        }
        // Remembered for hashing, which runs offline: zones that ask for GPS removal.
        let strip: Vec<ZoneId> = zones.iter().filter(|z| z.settings.strip_gps_default).map(|z| z.id).collect();
        self.store.set(crate::gps::ZONES_KEY, &serde_json::to_vec(&strip).expect("serializes"))?;
        Ok(zones)
    }

    pub async fn rename_zone(&self, zone: &ZoneId, name: &str) -> CoreResult<()> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return Err(state("a zone name has 1 to 80 characters"));
        }
        let patch = sharezone_proto::ZoneSettingsPatch { name: Some(name.into()), ..Default::default() };
        self.api.patch_zone_settings(zone, &patch).await?;
        Ok(())
    }

    /// Ask every member to remove GPS data from the photos they share to this zone.
    pub async fn set_zone_strip_gps(&self, zone: &ZoneId, on: bool) -> CoreResult<()> {
        let patch = sharezone_proto::ZoneSettingsPatch { strip_gps_default: Some(on), ..Default::default() };
        self.api.patch_zone_settings(zone, &patch).await?;
        self.zones().await?;
        Ok(())
    }

    /// Whether files hashed now are published without GPS data: the device setting, or a zone
    /// this device publishes to asks for it.
    pub fn strip_gps_wanted(&self) -> bool {
        if self.store.get_str(crate::gps::PREF_KEY).ok().flatten().as_deref() == Some("1") {
            return true;
        }
        let zones: Vec<ZoneId> = self.store.get(crate::gps::ZONES_KEY).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        zones.iter().any(|z| self.store.zone_publish(z).unwrap_or(false))
    }

    /// Hash a local file the way it will be published: `(blake3, size, gps_stripped)`. JPEG
    /// photos lose their GPS data when [`Core::strip_gps_wanted`]; the rest is hashed as is.
    pub fn hash_local(&self, mime: &str, file: std::fs::File) -> std::io::Result<([u8; 32], u64, bool)> {
        let r = std::io::BufReader::new(file);
        if crate::gps::applies_to(mime) && self.strip_gps_wanted() {
            let (h, n) = crate::gps::hash_stripped(r)?;
            Ok((h, n, true))
        } else {
            let (h, n) = sharezone_crypto::hash::blake3_reader(r)?;
            Ok((h, n, false))
        }
    }

    /// React to server events that need the core itself (the apps call this for every event):
    /// a revoked device of a zone member makes the zone's owners rotate its key, so the
    /// revoked device can't read new entries.
    pub async fn handle_event(&self, ev: &sharezone_proto::Event) {
        if ev.kind != sharezone_proto::EventKind::DeviceChanged || ev.payload.get("rotate").and_then(|v| v.as_bool()) != Some(true) {
            return;
        }
        let Some(zone) = ev.zone_id else { return };
        if ev.payload.get("device_id").and_then(|v| v.as_str()) == Some(self.device_id().as_str()) {
            return;
        }
        let Ok(me) = self.me() else { return };
        let before = match self.verify_zone(&zone).await {
            Ok((view, _)) if view.my_role(&me) == Some(ZoneRole::Owner) => view.info.current_epoch,
            Ok(_) => return,
            Err(e) => return tracing::debug!(zone = %zone, "checking a revocation: {e}"),
        };
        // Every online owner device gets this event. Each waits a different 0–7 s (from its id)
        // and skips the rotation if another one already did it.
        let wait = self.device_id().bytes().fold(0u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64)) % 8;
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        match self.verify_zone(&zone).await {
            Ok((view, _)) if view.info.current_epoch > before => {}
            Ok(_) => match self.rotate_key(&zone).await {
                Ok(epoch) => tracing::info!(zone = %zone, "rotated the zone key after a revocation (epoch {epoch})"),
                Err(e) => tracing::warn!(zone = %zone, "rotating after a revocation: {e}"),
            },
            Err(e) => tracing::debug!(zone = %zone, "checking a revocation: {e}"),
        }
    }

    /// Sign out for good: remove this device from the user's devices (its zones' owners then
    /// rotate their keys) and end the session. The caller wipes the local state afterwards.
    ///
    /// Fails if the server couldn't be reached. Wiping anyway would leave a device that the
    /// server still counts but nobody has; if it was the only one, the user can't sign in again
    /// without help (DESIGN.md §5.6).
    pub async fn sign_out(&self) -> CoreResult<()> {
        let me = self.device_id();
        match self.api.revoke_device(&me).await {
            Ok(_) => {}
            // Already revoked, or still pending.
            Err(ApiError::Http { status: 400..=499, message, .. }) => tracing::info!("revoking this device on sign-out: {message}"),
            Err(e) => return Err(e.into()),
        }
        // Revocation already ended the session; this only covers a failed revoke.
        let _ = self.api.logout().await;
        Ok(())
    }

    /// Delete share-sheet copies whose entries are gone or expired; returns how many.
    pub fn prune_shared_copies(&self) -> usize {
        let Ok(stale) = self.store.stale_shared_copies() else { return 0 };
        let mut n = 0;
        for (id, path) in stale {
            let p = Path::new(&path);
            if p.is_absolute() && (std::fs::remove_file(p).is_ok() || !p.exists()) && self.store.drop_shared_copy(id).is_ok() {
                n += 1;
            }
        }
        n
    }

    /// Entries auto-pull should download now (see [`Store::auto_pull_candidates`]).
    pub fn auto_pull_candidates(&self) -> CoreResult<Vec<(ZoneId, EntryId, Option<String>)>> {
        Ok(self.store.auto_pull_candidates(&self.device_id(), 20)?)
    }

    pub fn forget_zone(&self, zone: &ZoneId) -> CoreResult<()> {
        Ok(self.store.forget_zone(zone)?)
    }

    /// Fetch and verify a zone: certificates, the roster log (which must extend the prefix this
    /// device verified before), and any new key envelopes for this device.
    pub async fn verify_zone(&self, zone: &ZoneId) -> CoreResult<(ZoneView, usize)> {
        let info = self.api.zone(zone).await?;
        let devices = self.api.zone_devices(zone).await?;
        let signers = self.api.zone_signers(zone).await?;
        self.absorb_certs(devices.iter().map(|d| &d.device).chain(signers.iter()))?;

        let ops = self.api.roster(zone, 0).await?;
        let r = Roster::from_log(*zone, &ops, |d| self.store.signer_user(d).ok().flatten())?;
        let mut hashes = Vec::with_capacity(ops.len());
        let mut prev = String::new();
        for o in &ops {
            prev = roster::op_hash(zone, o.seq, &prev, &o.op);
            hashes.push(prev.clone());
        }
        let known = self.store.roster_hashes(zone)?;
        if known.len() > hashes.len() || known.iter().zip(&hashes).any(|(a, b)| a != b) {
            return Err(CryptoError::Roster("the server's roster no longer extends the log this device verified".into()).into());
        }
        self.store.set_roster_hashes(zone, &hashes)?;

        let mut warnings = vec![];
        let server_members: BTreeMap<UserId, ZoneRole> = info.members.iter().map(|m| (m.user_id, m.role)).collect();
        if server_members != r.members {
            warnings.push("server member list differs from the signed roster".to_string());
        }
        if info.roster_head + 1 != ops.len() as u64 {
            warnings.push("server roster head differs from the log it served".to_string());
        }

        let mut peers = Vec::with_capacity(devices.len());
        for d in devices {
            let trusted = self.is_trusted(&d.device.user_id, &d.device.id)?;
            let admitted = trusted && r.admits_device(&d.device.user_id, &d.device.id);
            peers.push(PeerDevice { device: d, trusted, admitted });
        }

        // New envelopes: accept only keys sent by a certified, admitted Member/Owner device.
        let mut received = 0;
        let mut new_key = false;
        for env in self.api.my_keys(zone).await? {
            if self.store.zone_key(zone, env.epoch)?.is_some() {
                continue;
            }
            let sender = zonekey::envelope_sender(&env.envelope)?;
            let sender_user = self.store.trusted_device_user(&sender)?;
            let allowed = sender_user.is_some_and(|u| r.role(&u) >= Some(ZoneRole::Member) && r.admits_device(&u, &sender));
            if !allowed {
                tracing::warn!(zone = %zone, epoch = env.epoch, sender = &sender[..12], "ignoring zone key from a device that may not share keys");
                continue;
            }
            let (k, _) = zonekey::open(&self.key, zone, env.epoch, &env.envelope)?;
            self.store.put_zone_key(zone, &k)?;
            received += 1;
            new_key = true;
        }
        if new_key {
            // Entries that arrived before their key can be decrypted now.
            self.store.set_entry_cursor(zone, 0)?;
        }
        self.store.ensure_zone(zone)?;
        let has_current_key = self.store.zone_key(zone, info.current_epoch)?.is_some();
        Ok((ZoneView { info, roster: r, devices: peers, has_current_key, warnings }, received))
    }

    /// Create a zone owned by this user; its first key goes to all of this user's certified devices.
    pub async fn create_zone(&self, name: &str) -> CoreResult<ZoneId> {
        let me = self.me()?;
        let id = Uuid::now_v7();
        let genesis = roster::sign_op(&self.key, &id, 0, "", RosterOp::AddMember { user_id: me, role: ZoneRole::Owner });
        self.api.create_zone(&CreateZoneReq { id, name: name.into(), genesis }).await?;
        self.store.ensure_zone(&id)?;
        // Files created from now on are published; nothing older floods in.
        self.store.put_zone_key(&id, &ZoneKey::generate(0))?;
        self.store.set(&fresh_key_flag(&id), b"1")?;
        self.distribute_keys(&id).await?;
        Ok(id)
    }

    /// Seal the current zone key for every admitted device that lacks it (new members, newly
    /// linked devices). Returns how many envelopes were sent.
    pub async fn distribute_keys(&self, zone: &ZoneId) -> CoreResult<usize> {
        let me = self.me()?;
        let (view, _) = self.verify_zone(zone).await?;
        if view.my_role(&me) < Some(ZoneRole::Member) {
            return Ok(0);
        }
        let Some(key) = self.store.zone_key(zone, view.info.current_epoch)? else {
            return Ok(0);
        };
        let envelopes = view
            .devices
            .iter()
            .filter(|d| d.admitted && !d.device.has_current_key)
            .map(|d| Ok(EnvelopeFor { device_id: d.device.device.id.clone(), envelope: zonekey::seal(&self.key, zone, &key, &d.device.device.id)? }))
            .collect::<CoreResult<Vec<_>>>()?;
        if envelopes.is_empty() {
            return Ok(0);
        }
        let n = envelopes.len();
        for chunk in envelopes.chunks(256) {
            self.api.put_keys(zone, &PutKeysReq { epoch: key.epoch, envelopes: chunk.to_vec() }).await?;
        }
        Ok(n)
    }

    /// Start a new key epoch sealed only to the devices the roster still admits. Run after a
    /// member or device is removed; removed devices can't read anything published afterwards.
    pub async fn rotate_key(&self, zone: &ZoneId) -> CoreResult<u32> {
        let me = self.me()?;
        let (view, _) = self.verify_zone(zone).await?;
        if view.my_role(&me) < Some(ZoneRole::Member) {
            return Err(state("viewers can't rotate zone keys"));
        }
        let key = ZoneKey::generate(view.info.current_epoch + 1);
        let mut envelopes = vec![];
        for d in view.devices.iter().filter(|d| d.admitted) {
            envelopes.push(EnvelopeFor { device_id: d.device.device.id.clone(), envelope: zonekey::seal(&self.key, zone, &key, &d.device.device.id)? });
        }
        if !envelopes.iter().any(|e| e.device_id == self.key.id()) {
            return Err(state("this device is not admitted to the zone"));
        }
        if envelopes.len() > 256 {
            return Err(state("more than 256 devices in one zone"));
        }
        self.api.put_keys(zone, &PutKeysReq { epoch: key.epoch, envelopes }).await?;
        // Two devices rotating at once: the server keeps the first key for an epoch and takes a
        // second upload for the same epoch as an "add" whose envelopes it ignores. Keep what the
        // server holds for this device, not the key generated here.
        let held = self.api.my_keys(zone).await?.into_iter().find(|e| e.epoch == key.epoch);
        match held.map(|e| zonekey::open(&self.key, zone, key.epoch, &e.envelope)) {
            Some(Ok((k, _))) if k.bytes() == key.bytes() => self.store.put_zone_key(zone, &key)?,
            _ => {
                tracing::info!(zone = %zone, "another device rotated the key at the same time; using its key");
                self.verify_zone(zone).await?;
            }
        }
        Ok(key.epoch)
    }

    async fn append_op(&self, zone: &ZoneId, op: RosterOp) -> CoreResult<ZoneView> {
        let me = self.me()?;
        let (view, _) = self.verify_zone(zone).await?;
        if view.my_role(&me) != Some(ZoneRole::Owner) {
            return Err(state("only zone owners can change the roster"));
        }
        let (seq, prev) = view.roster.next_position();
        // Check locally first so an invalid op never reaches the server.
        let mut next = view.roster.clone();
        let signed = roster::sign_op(&self.key, zone, seq, &prev, op);
        next.apply(&signed, |d| self.store.trusted_device_user(d).ok().flatten())?;
        self.api.append_roster(zone, &signed).await?;
        Ok(view)
    }

    /// Admit a user (e.g. one listed in `pending_members` after redeeming a zone invite) and
    /// hand the zone key to their devices.
    pub async fn add_member(&self, zone: &ZoneId, user: &UserId, role: ZoneRole) -> CoreResult<()> {
        self.append_op(zone, RosterOp::AddMember { user_id: *user, role }).await?;
        self.distribute_keys(zone).await?;
        Ok(())
    }

    pub async fn set_role(&self, zone: &ZoneId, user: &UserId, role: ZoneRole) -> CoreResult<()> {
        self.append_op(zone, RosterOp::SetRole { user_id: *user, role }).await?;
        Ok(())
    }

    /// Remove a member and rotate the key so they can't read new entries.
    pub async fn remove_member(&self, zone: &ZoneId, user: &UserId) -> CoreResult<()> {
        self.append_op(zone, RosterOp::RemoveMember { user_id: *user }).await?;
        self.rotate_key(zone).await?;
        Ok(())
    }

    /// Exclude one device from the zone and rotate the key.
    pub async fn remove_device(&self, zone: &ZoneId, device: &str) -> CoreResult<()> {
        self.append_op(zone, RosterOp::RemoveDevice { device_id: device.into() }).await?;
        self.rotate_key(zone).await?;
        Ok(())
    }

    /// Admit a device explicitly (zones with auto-join off).
    pub async fn add_device(&self, zone: &ZoneId, device: &str) -> CoreResult<()> {
        self.append_op(zone, RosterOp::AddDevice { device_id: device.into() }).await?;
        self.distribute_keys(zone).await?;
        Ok(())
    }

    // ------------------------------------------------------------ entries

    /// Upload this device's pending entries for a zone and propagate deletes.
    /// Returns `(published, deleted)`.
    pub async fn publish(&self, zone: &ZoneId, view: &ZoneView) -> CoreResult<(usize, usize)> {
        let me = self.me()?;
        if view.my_role(&me) < Some(ZoneRole::Member) {
            return Ok((0, 0));
        }
        let mut published = 0;
        if let Some(key) = self.store.zone_key(zone, view.info.current_epoch)? {
            loop {
                let pending = self.store.pending_publications(zone, limits::MAX_ENTRIES_PER_BATCH as u32)?;
                if pending.is_empty() {
                    break;
                }
                let mut batch = Vec::with_capacity(pending.len());
                for p in &pending {
                    let (meta_ct, thumb_ct) = self.seal_entry(zone, &key, p)?;
                    batch.push(NewEntry { id: p.entry_id, epoch: key.epoch, meta_ct, thumb_ct });
                }
                let ids: Vec<EntryId> = batch.iter().map(|e| e.id).collect();
                self.api.post_entries(zone, batch).await?;
                for id in &ids {
                    self.store.set_publication_state(id, "published")?;
                }
                published += ids.len();
            }
        }
        let mut deleted = 0;
        for entry in self.store.pending_deletes(zone)? {
            match self.api.delete_entry(zone, &entry).await {
                Ok(()) | Err(ApiError::Http { status: 404, .. }) => {
                    self.store.set_publication_state(&entry, "deleted")?;
                    deleted += 1;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok((published, deleted))
    }

    /// Encrypt a file's details and preview for a zone: `(meta_ct, thumb_ct)`.
    pub(crate) fn seal_entry(&self, zone: &ZoneId, key: &ZoneKey, p: &PendingPublication) -> CoreResult<(Vec<u8>, Option<Vec<u8>>)> {
        let (entry, source) = (&p.entry_id, self.key.id());
        let f = self.store.local_file(p.local_id)?.ok_or_else(|| state("indexed file vanished"))?;
        let meta = EntryMeta {
            name: f.file.name.clone(),
            size: f.file.size,
            mime: f.file.mime.clone(),
            kind: f.file.kind,
            blake3: hex::encode(f.hash.ok_or_else(|| state("unhashed file queued"))?),
            taken_at: f.file.taken_at,
        };
        let meta_ct = blob::encrypt(key, BlobKind::Meta, zone, entry, &source, &meta.to_bytes())?;
        let thumb_ct = match &p.thumb {
            Some(t) if t.len() + blob::OVERHEAD <= limits::MAX_THUMB_CT => Some(blob::encrypt(key, BlobKind::Thumb, zone, entry, &source, t)?),
            _ => None,
        };
        Ok((meta_ct, thumb_ct))
    }

    /// Fetch new entries and tombstones and decrypt them into the local cache. Entries from
    /// devices the verified roster doesn't admit, or without a key, are kept with a `problem`.
    pub async fn fetch_entries(&self, zone: &ZoneId, view: &ZoneView) -> CoreResult<usize> {
        let mut cursor = self.store.entry_cursor(zone)?;
        let mut n = 0;
        let mut user_of: BTreeMap<String, Option<UserId>> = BTreeMap::new();
        loop {
            let page = self.api.entries(zone, cursor, 100, true).await?;
            for e in &page.entries {
                if e.zone_id != *zone {
                    continue;
                }
                let user = match user_of.get(&e.source_device) {
                    Some(u) => *u,
                    None => {
                        let u = self.store.trusted_device_user(&e.source_device)?;
                        user_of.insert(e.source_device.clone(), u);
                        u
                    }
                };
                let mut c = CachedEntry {
                    zone_id: *zone,
                    entry_id: e.id,
                    source_device: e.source_device.clone(),
                    meta: None,
                    thumb: None,
                    created_at: e.created_at,
                    expires_at: e.expires_at,
                    problem: None,
                };
                if !e.deleted {
                    let admitted = user.is_some_and(|u| view.roster.role(&u) >= Some(ZoneRole::Member) && view.roster.admits_device(&u, &e.source_device));
                    if !admitted {
                        c.problem = Some("untrusted source".into());
                    } else {
                        self.open_entry(&mut c, e.epoch, &e.meta_ct, e.thumb_ct.as_deref())?;
                    }
                }
                self.store.upsert_remote(&c, e.seq, e.deleted)?;
                n += 1;
            }
            cursor = page.next_cursor;
            self.store.set_entry_cursor(zone, cursor)?;
            if page.entries.len() < 100 {
                break;
            }
        }
        Ok(n)
    }

    /// Entries to show for a zone (decrypted, unexpired, newest first).
    pub fn entries(&self, zone: &ZoneId) -> CoreResult<Vec<CachedEntry>> {
        Ok(self.store.zone_entries(zone)?)
    }

    /// One full pass for a zone: verify, pick up keys, hand keys to devices that need them,
    /// publish local files, fetch remote entries.
    pub async fn sync_zone(&self, zone: &ZoneId) -> CoreResult<SyncReport> {
        let (mut view, mut keys_received) = self.verify_zone(zone).await?;
        // First the own address, then the look at who is online: of two devices that connect at
        // the same time, the later one sees the other.
        if view.info.lists_on_devices
            && let Some(t) = self.swap.transfers()
            && t.publish_address().await
        {
            (view, keys_received) = self.verify_zone(zone).await.map(|(v, n)| (v, n + keys_received))?;
        }
        if self.wants_fresh_key(zone, &view)? {
            match self.rotate_key(zone).await {
                Ok(epoch) => {
                    tracing::info!(zone = %zone, "new zone key after starting over (epoch {epoch})");
                    self.store.set(&fresh_key_flag(zone), b"1")?;
                    (view, keys_received) = self.verify_zone(zone).await.map(|(v, n)| (v, n + keys_received))?;
                }
                Err(e) => tracing::warn!(zone = %zone, "new zone key after starting over: {e}"),
            }
        }
        let keys_sent = if view.devices.iter().any(|d| d.admitted && !d.device.has_current_key) && view.has_current_key {
            self.distribute_keys(zone).await?
        } else {
            0
        };
        let (published, deleted, entries_fetched);
        if view.info.lists_on_devices {
            (published, deleted) = self.update_own_list(zone, &view)?;
            entries_fetched = match self.swap.transfers() {
                Some(t) => t.swap_lists(&view).await,
                None => 0,
            };
            self.show_lists(zone)?;
        } else {
            self.store.leave_lists(zone, &self.key.id())?;
            (published, deleted) = self.publish(zone, &view).await?;
            entries_fetched = self.fetch_entries(zone, &view).await?;
        }
        Ok(SyncReport { keys_received, keys_sent, published, deleted, entries_fetched })
    }

    /// After this user started over (DESIGN.md §5.6), their first new device changes the key of
    /// each zone they own once: the lost devices know the old one. If other devices still hold it, wait until one
    /// of them trusts this device and hands it over, so existing entries stay readable.
    fn wants_fresh_key(&self, zone: &ZoneId, view: &ZoneView) -> CoreResult<bool> {
        let me = self.me()?;
        let mine = self.store.user_trust(&me)?;
        let started_over = !mine.history.is_empty() && mine.anchor.as_deref() == Some(self.key.id().as_str());
        if !started_over || view.my_role(&me) != Some(ZoneRole::Owner) || self.store.get(&fresh_key_flag(zone))?.is_some() {
            return Ok(false);
        }
        if !view.devices.iter().any(|d| d.admitted && d.device.device.id == self.key.id()) {
            return Ok(false);
        }
        Ok(view.has_current_key || !view.devices.iter().any(|d| d.admitted && d.device.has_current_key))
    }

    /// [`Core::sync_zone`] for every zone; a failing zone doesn't stop the others.
    pub async fn sync_all(&self) -> CoreResult<BTreeMap<ZoneId, Result<SyncReport, String>>> {
        let zones = self.zones().await?;
        let live: BTreeSet<ZoneId> = zones.iter().map(|z| z.id).collect();
        let mut out = BTreeMap::new();
        for z in live {
            out.insert(z, self.sync_zone(&z).await.map_err(|e| e.to_string()));
        }
        self.store.prune()?;
        if let Some(t) = self.swap.transfers() {
            t.swap_done().await;
        }
        Ok(out)
    }
}
