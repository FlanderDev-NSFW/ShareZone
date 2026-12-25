//! ShareZone wire protocol: request/response types shared by server and clients,
//! plus the exact byte strings that devices sign.
//!
//! Conventions: JSON over HTTPS under [`API_PREFIX`]; binary fields are base64url (no padding);
//! timestamps are Unix milliseconds; a device id is the lowercase hex of its Ed25519 public key.

pub mod mailbox;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const API_PREFIX: &str = "/api/v1";
pub const PROTOCOL_VERSION: u32 = 1;

pub type UserId = Uuid;
pub type ZoneId = Uuid;
pub type EntryId = Uuid;
pub type RequestId = Uuid;
/// Lowercase hex of the device's 32-byte Ed25519 public key (also its iroh endpoint id).
pub type DeviceId = String;

/// Limits enforced by the server.
pub mod limits {
    pub const MAX_META_CT: usize = 4 * 1024;
    pub const MAX_THUMB_CT: usize = 64 * 1024;
    pub const MAX_ENTRIES_PER_BATCH: usize = 100;
    pub const MAX_ENVELOPE: usize = 512;
    pub const MIN_PASSWORD_LEN: usize = 10;
    pub const MAX_NAME_LEN: usize = 64;
}

/// Domain-separation prefixes for everything a device signs.
pub mod sign_ctx {
    pub const SESSION: &[u8] = b"sharezone/v1/session\0";
    pub const DEVICE_CERT: &[u8] = b"sharezone/v1/device-cert\0";
    pub const ROSTER: &[u8] = b"sharezone/v1/roster\0";
    pub const LIST_ITEM: &[u8] = b"sharezone/v1/list-item\0";
}

/// serde helper: `Vec<u8>` as base64url without padding.
pub mod b64 {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn encode(b: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(b)
    }
    pub fn decode(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
        URL_SAFE_NO_PAD.decode(s.trim_end_matches('='))
    }
    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        decode(&s).map_err(serde::de::Error::custom)
    }
    pub mod opt {
        use super::*;
        pub fn serialize<S: Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
            match v {
                Some(b) => s.serialize_some(&encode(b)),
                None => s.serialize_none(),
            }
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
            Option::<String>::deserialize(d)?
                .map(|s| decode(&s).map_err(serde::de::Error::custom))
                .transpose()
        }
    }
}

// ---------------------------------------------------------------- enums

macro_rules! str_enum {
    ($t:ty { $($v:ident = $s:literal),* $(,)? }) => {
        impl $t {
            pub fn as_str(&self) -> &'static str { match self { $(Self::$v => $s),* } }
            pub fn parse(s: &str) -> Option<Self> { match s { $($s => Some(Self::$v),)* _ => None } }
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalRole {
    Admin,
    User,
}
str_enum!(GlobalRole { Admin = "admin", User = "user" });

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneRole {
    Viewer,
    Member,
    Owner,
}
str_enum!(ZoneRole { Viewer = "viewer", Member = "member", Owner = "owner" });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Pending,
    Active,
    Revoked,
}
str_enum!(DeviceState { Pending = "pending", Active = "active", Revoked = "revoked" });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Android,
    Linux,
    Windows,
    Macos,
    Other,
}
str_enum!(Platform { Android = "android", Linux = "linux", Windows = "windows", Macos = "macos", Other = "other" });

// ---------------------------------------------------------------- errors

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
    pub error: String,
}

// ---------------------------------------------------------------- auth

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedeemInviteReq {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedeemInviteResp {
    pub user_id: UserId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginReq {
    pub username: String,
    pub password: String,
    pub device_id: DeviceId,
    pub device_name: String,
    pub platform: Platform,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginResp {
    pub challenge_id: Uuid,
    #[serde(with = "b64")]
    pub nonce: Vec<u8>,
    pub device_state: DeviceState,
}

/// Bytes a device signs to turn a password login into a session bound to its key.
pub fn session_signing_bytes(nonce: &[u8], device_pubkey: &[u8; 32]) -> Vec<u8> {
    [sign_ctx::SESSION, nonce, device_pubkey].concat()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReq {
    pub challenge_id: Uuid,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResp {
    pub token: String,
    pub user_id: UserId,
    pub device_id: DeviceId,
    pub device_state: DeviceState,
    pub role: GlobalRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeResp {
    pub user: UserInfo,
    pub device: DeviceInfo,
}

// ---------------------------------------------------------------- devices

/// Signed by an already-active device of the same user to activate a new device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceCertificate {
    pub user_id: UserId,
    pub device_id: DeviceId,
    pub name: String,
    pub created_at: i64,
}

impl DeviceCertificate {
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut v = sign_ctx::DEVICE_CERT.to_vec();
        v.extend(serde_json::to_vec(self).expect("cert serializes"));
        v
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedCertificate {
    pub cert: DeviceCertificate,
    pub signer_device: DeviceId,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub user_id: UserId,
    pub name: String,
    pub platform: Platform,
    pub state: DeviceState,
    pub created_at: i64,
    pub last_seen: i64,
    pub certificate: Option<SignedCertificate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushEndpointReq {
    pub url: String,
    /// P-256 public key, uncompressed, base64url (as given by UnifiedPush/Web Push).
    pub p256dh: String,
    /// 16-byte auth secret, base64url.
    pub auth: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceAddr {
    pub relay_url: Option<String>,
    pub direct_addrs: Vec<String>,
    #[serde(default)]
    pub updated_at: i64,
}

// ---------------------------------------------------------------- admin

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInviteReq {
    pub role: GlobalRole,
    pub zone_id: Option<ZoneId>,
    pub zone_role: Option<ZoneRole>,
    pub expires_in_hours: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInviteResp {
    pub token: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInfo {
    pub id: UserId,
    pub username: String,
    pub role: GlobalRole,
    pub disabled: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PatchUserReq {
    pub role: Option<GlobalRole>,
    pub disabled: Option<bool>,
}

// ---------------------------------------------------------------- zones / roster

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RosterOp {
    AddMember { user_id: UserId, role: ZoneRole },
    RemoveMember { user_id: UserId },
    SetRole { user_id: UserId, role: ZoneRole },
    AddDevice { device_id: DeviceId },
    RemoveDevice { device_id: DeviceId },
}

/// One entry of a zone's append-only, hash-chained, owner-signed roster log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedRosterOp {
    pub seq: u64,
    /// Hex SHA-256 of the previous op's signing bytes; empty for the genesis op (seq 0).
    pub prev_hash: String,
    pub op: RosterOp,
    pub signer_device: DeviceId,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
}

pub fn roster_signing_bytes(zone_id: &ZoneId, seq: u64, prev_hash: &str, op: &RosterOp) -> Vec<u8> {
    let mut v = sign_ctx::ROSTER.to_vec();
    v.extend(zone_id.as_bytes());
    v.extend(seq.to_be_bytes());
    v.extend(prev_hash.as_bytes());
    v.push(0);
    v.extend(serde_json::to_vec(op).expect("op serializes"));
    v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateZoneReq {
    /// Chosen by the client (UUIDv7) because the genesis op signs over it.
    pub id: ZoneId,
    pub name: String,
    /// Must be seq 0: `AddMember { user_id: <creator>, role: Owner }`, signed by the creating device.
    pub genesis: SignedRosterOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneMember {
    pub user_id: UserId,
    pub username: String,
    pub role: ZoneRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneSettings {
    pub name: String,
    pub expiry_days: u32,
    pub strip_gps_default: bool,
    pub auto_join_new_devices: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ZoneSettingsPatch {
    pub name: Option<String>,
    pub expiry_days: Option<u32>,
    pub strip_gps_default: Option<bool>,
    pub auto_join_new_devices: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneInfo {
    pub id: ZoneId,
    pub settings: ZoneSettings,
    pub my_role: ZoneRole,
    pub current_epoch: u32,
    pub roster_head: u64,
    pub members: Vec<ZoneMember>,
    /// Users who redeemed a zone invite but are not in the signed roster yet.
    /// An owner's device confirms them with a signed `AddMember` op.
    pub pending_members: Vec<ZoneMember>,
    /// This server doesn't store file lists: devices keep them and swap them directly
    /// (DESIGN.md §14).
    #[serde(default)]
    pub lists_on_devices: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneDevice {
    pub device: DeviceInfo,
    /// Whether this device has a key envelope for the zone's current epoch.
    pub has_current_key: bool,
    /// Its event stream is open, so it can be reached right now.
    #[serde(default)]
    pub online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvelopeFor {
    pub device_id: DeviceId,
    #[serde(with = "b64")]
    pub envelope: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PutKeysReq {
    pub epoch: u32,
    pub envelopes: Vec<EnvelopeFor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyEnvelope {
    pub zone_id: ZoneId,
    pub epoch: u32,
    pub device_id: DeviceId,
    #[serde(with = "b64")]
    pub envelope: Vec<u8>,
}

// ---------------------------------------------------------------- entries

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewEntry {
    pub id: EntryId,
    pub epoch: u32,
    #[serde(with = "b64")]
    pub meta_ct: Vec<u8>,
    #[serde(default, with = "b64::opt", skip_serializing_if = "Option::is_none")]
    pub thumb_ct: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostEntriesReq {
    pub entries: Vec<NewEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostEntriesResp {
    pub accepted: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: EntryId,
    pub zone_id: ZoneId,
    pub source_device: DeviceId,
    pub epoch: u32,
    #[serde(with = "b64")]
    pub meta_ct: Vec<u8>,
    #[serde(default, with = "b64::opt", skip_serializing_if = "Option::is_none")]
    pub thumb_ct: Option<Vec<u8>>,
    pub created_at: i64,
    pub expires_at: i64,
    pub deleted: bool,
    /// Monotonic per server; use as `since` cursor.
    pub seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntriesPage {
    pub entries: Vec<Entry>,
    pub next_cursor: i64,
}

// ---------------------------------------------------------------- lists kept on the devices

/// One line of a device's own list of shared files, for servers that don't store lists
/// (DESIGN.md §14). Devices hand these to each other directly and pass on those of others, so
/// each is signed by the device that shares the file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListItem {
    pub source_device: DeviceId,
    /// Grows with every item of this device in the zone; "send me what comes after N".
    pub seq: i64,
    pub entry_id: EntryId,
    pub created_at: i64,
    pub expires_at: i64,
    /// `None`: the file was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<ListBody>,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
}

/// The same ciphertexts as in [`NewEntry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListBody {
    pub epoch: u32,
    #[serde(with = "b64")]
    pub meta_ct: Vec<u8>,
    #[serde(default, with = "b64::opt", skip_serializing_if = "Option::is_none")]
    pub thumb_ct: Option<Vec<u8>>,
}

impl ListItem {
    /// Every field but the signature. The source device isn't in it: the signature only fits
    /// that device's key.
    pub fn signing_bytes(&self, zone_id: &ZoneId) -> Vec<u8> {
        fn part(v: &mut Vec<u8>, b: &[u8]) {
            v.extend((b.len() as u64).to_be_bytes());
            v.extend(b);
        }
        let mut v = sign_ctx::LIST_ITEM.to_vec();
        v.extend(zone_id.as_bytes());
        v.extend(self.seq.to_be_bytes());
        v.extend(self.entry_id.as_bytes());
        v.extend(self.created_at.to_be_bytes());
        v.extend(self.expires_at.to_be_bytes());
        match &self.body {
            None => v.push(0),
            Some(b) => {
                v.push(1);
                v.extend(b.epoch.to_be_bytes());
                part(&mut v, &b.meta_ct);
                match &b.thumb_ct {
                    None => v.push(0),
                    Some(t) => {
                        v.push(1);
                        part(&mut v, t);
                    }
                }
            }
        }
        v
    }
}

/// `PUT /zones/{id}/waiting`: this device has news for these devices, which weren't reachable.
/// The server wakes it when one of them comes online. Replaces what it said before; kept in
/// memory only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitingReq {
    pub devices: Vec<DeviceId>,
}

/// Those that came online in the meantime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitingResp {
    pub online: Vec<DeviceId>,
}

// ---------------------------------------------------------------- requests

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    /// Created; wake-up sent to the source device.
    Pending,
    /// Source device woke up and acknowledged.
    Acked,
    /// Source needs a user tap (OS refused a background start) or user approval.
    NeedsTap,
    Accepted,
    Denied,
    Transferring,
    Done,
    Failed,
    /// Source did not acknowledge in time.
    Offline,
}
str_enum!(RequestStatus {
    Pending = "pending", Acked = "acked", NeedsTap = "needs_tap", Accepted = "accepted", Denied = "denied",
    Transferring = "transferring", Done = "done", Failed = "failed", Offline = "offline",
});

impl RequestStatus {
    pub fn is_final(&self) -> bool {
        matches!(self, Self::Denied | Self::Done | Self::Failed | Self::Offline)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRequestReq {
    pub entry_id: EntryId,
    /// Where the entry is listed. A server that doesn't store lists can't look it up; others
    /// ignore this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed: Option<ListedAt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListedAt {
    pub zone_id: ZoneId,
    pub source_device: DeviceId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestInfo {
    pub id: RequestId,
    pub entry_id: EntryId,
    pub zone_id: ZoneId,
    pub requester_device: DeviceId,
    pub source_device: DeviceId,
    pub status: RequestStatus,
    pub detail: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Requester's iroh address info, so the source can dial it.
    pub requester_addr: Option<DeviceAddr>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionReq {
    pub accept: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReq {
    pub status: RequestStatus,
    pub detail: Option<String>,
}

/// Plaintext inside the (Web Push encrypted) wake-up message. Kept tiny (< 4 KB limit).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushPayload {
    /// `req`: serve the request `id`. `list`: someone who lacks news from this device's list of
    /// the zone `id` is online now.
    #[serde(rename = "t")]
    pub kind: String,
    pub id: Uuid,
}

// ---------------------------------------------------------------- events

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    EntryAdded,
    EntryDeleted,
    RosterChanged,
    ZoneUpdated,
    KeysUpdated,
    RequestIncoming,
    RequestUpdated,
    DeviceChanged,
}
str_enum!(EventKind {
    EntryAdded = "entry_added", EntryDeleted = "entry_deleted", RosterChanged = "roster_changed",
    ZoneUpdated = "zone_updated", KeysUpdated = "keys_updated", RequestIncoming = "request_incoming",
    RequestUpdated = "request_updated", DeviceChanged = "device_changed",
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    /// 0 for events that are only passed on and can't be replayed.
    pub cursor: i64,
    pub kind: EventKind,
    pub zone_id: Option<ZoneId>,
    pub payload: serde_json::Value,
    pub at: i64,
}

/// Frames sent by the server on `GET /api/v1/events` (WebSocket, text frames, JSON).
/// Connect with `?since=<last cursor>` to replay missed events; omit it to start at the head.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsMessage {
    /// First frame. `resync` = the requested cursor is older than the retained log:
    /// refetch zones/entries/requests instead of relying on replay.
    Hello { head: i64, resync: bool },
    Event { event: Event },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResp {
    pub ok: bool,
    pub version: String,
    pub protocol: u32,
}
