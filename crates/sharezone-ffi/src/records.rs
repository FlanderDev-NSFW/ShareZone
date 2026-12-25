//! What crosses the boundary, as plain data.

use std::collections::HashSet;

use sharezone_accountless::{hub, join, zone::Person};
use sharezone_core::RequestPolicy;
use sharezone_proto::{DeviceId, ZoneRole};

/// The same variants on both sides.
macro_rules! mirror {
    ($(#[$doc:meta])* $name:ident = $of:path { $($v:ident),* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
        pub enum $name { $($v),* }

        impl From<$of> for $name {
            fn from(x: $of) -> Self {
                use $of as Of;
                match x { $(Of::$v => Self::$v),* }
            }
        }

        impl From<$name> for $of {
            fn from(x: $name) -> Self {
                use $of as Of;
                match x { $($name::$v => Of::$v),* }
            }
        }
    };
}

mirror!(
    /// What someone may do in a zone.
    Role = ZoneRole { Viewer, Member, Owner }
);
mirror!(
    /// When to ask before sending a file.
    Policy = RequestPolicy { OwnAuto, AlwaysAsk, AlwaysAuto }
);
mirror!(
    /// Whom a link is for.
    Purpose = join::Purpose { Person, Device, Recover }
);

#[derive(Debug, Clone, uniffi::Record)]
pub struct MeRecord {
    pub name: String,
    pub device: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PrefsRecord {
    pub policy: Policy,
    pub wifi_only: bool,
    pub pause_on_low_battery: bool,
    pub strip_gps: bool,
    pub relay_only: bool,
}

impl From<hub::Prefs> for PrefsRecord {
    fn from(p: hub::Prefs) -> Self {
        PrefsRecord { policy: p.policy.into(), wifi_only: p.wifi_only, pause_on_low_battery: p.pause_on_low_battery, strip_gps: p.strip_gps, relay_only: p.relay_only }
    }
}

impl From<PrefsRecord> for hub::Prefs {
    fn from(p: PrefsRecord) -> Self {
        hub::Prefs { policy: p.policy.into(), wifi_only: p.wifi_only, pause_on_low_battery: p.pause_on_low_battery, strip_gps: p.strip_gps, relay_only: p.relay_only }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct LinkRecord {
    pub purpose: Purpose,
    pub server: String,
    /// Without the text around it.
    pub link: String,
}

/// Whether this phone can be woken for a zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PushState {
    None,
    Fine,
    /// Someone who knows the address has left the zone: it needs a new one.
    Outdated,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub is_this: bool,
    /// Can be reached, as far as it said so.
    pub here: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PersonRecord {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub me: bool,
    pub can_remove: bool,
    /// Names of the others who can remove them.
    pub removers: Vec<String>,
    pub devices: Vec<DeviceRecord>,
}

pub(crate) fn person(p: &Person, here: &HashSet<DeviceId>, this: &str) -> PersonRecord {
    PersonRecord {
        id: p.member.clone(),
        name: p.label(),
        role: p.role.into(),
        me: p.me,
        can_remove: p.can_remove,
        removers: p.removers.clone(),
        devices: p.devices.iter().map(|(id, name)| DeviceRecord { id: id.clone(), name: name.clone(), is_this: id == this, here: here.contains(id) }).collect(),
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ZoneRecord {
    pub id: String,
    pub name: String,
    /// How long files stay listed.
    pub days: u32,
    /// Everyone removes location data from what they share here.
    pub strip_gps: bool,
    /// Everyone, this phone's user first.
    pub people: Vec<PersonRecord>,
    /// `false`: removed or left; what's known is still there.
    pub is_in: bool,
    /// Left, but the others don't know yet.
    pub leaving: bool,
    pub can_share: bool,
    pub owner: bool,
    pub last_contact: Option<i64>,
    pub problem: Option<String>,
    /// What doesn't work although the server answers.
    pub notice: Option<String>,
    /// The recovery phrase doesn't bring this user back into this zone.
    pub phrase_missing: bool,
    /// This phone shares what it finds here.
    pub publish: bool,
    pub auto_pull: bool,
    pub push: PushState,
}

/// A recovery phrase that was made on another device.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PhraseQuestion {
    pub id: String,
    pub made_on: String,
    pub zones: Vec<String>,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum Happened {
    /// This phone or its user was removed from a zone.
    Removed { zone: String },
    /// See [`crate::ShareZone::phrase_questions`].
    NewPhrase { made_on: String },
    /// This phone's data is in use elsewhere, too, so here it goes on as another device.
    Copied { zone: String },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FileRecord {
    pub id: String,
    pub zone_id: String,
    /// Shared by this phone.
    pub mine: bool,
    /// Whose device it's on.
    pub from: String,
    /// That device can be reached, as far as it said so.
    pub here: bool,
    pub name: String,
    pub size: u64,
    pub mime: String,
    pub kind: String,
    pub taken_at: Option<i64>,
    pub thumb: Option<Vec<u8>>,
    pub shared_at: i64,
    pub expires_at: i64,
    /// Where it is on this phone (content URI or path), if it is.
    pub local: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum Phase {
    /// Looking for the other device, or waiting for its user.
    Asking,
    Moving,
    Failed { why: String },
    /// Someone else wants this file.
    Question,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct TransferRecord {
    pub id: u64,
    pub zone_id: String,
    pub file_id: String,
    pub name: String,
    pub who: String,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
}

impl From<hub::Transfer> for TransferRecord {
    fn from(t: hub::Transfer) -> Self {
        let phase = match t.phase {
            hub::Phase::Asking => Phase::Asking,
            hub::Phase::Moving => Phase::Moving,
            hub::Phase::Failed(why) => Phase::Failed { why },
            hub::Phase::Question => Phase::Question,
        };
        TransferRecord { id: t.id, zone_id: t.zone.to_string(), file_id: t.entry.to_string(), name: t.name, who: t.who, phase, done: t.done, total: t.total }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct SendingRecord {
    pub name: String,
    pub who: String,
    pub done: u64,
    pub total: u64,
}

/// A finished download, still in the app's own storage.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ArrivedRecord {
    pub file_id: String,
    pub path: String,
    pub name: String,
    pub mime: String,
    pub who: String,
}

impl From<hub::Arrived> for ArrivedRecord {
    fn from(a: hub::Arrived) -> Self {
        ArrivedRecord { file_id: a.entry.to_string(), path: a.path.to_string_lossy().into_owned(), name: a.meta.name, mime: a.meta.mime, who: a.who }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct ConditionsRecord {
    pub metered: bool,
    pub low_battery: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum Stage {
    /// For the other side.
    Waiting,
    /// Both sides see `code`; the user who made the link has to say whether it's the same.
    Compare { who: String, device: String, code: String },
    Working,
    Done { zone_id: String },
    Failed { why: String },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingRecord {
    pub id: u64,
    /// Set for an invitation from here.
    pub zone_id: Option<String>,
    pub purpose: Purpose,
    pub link: String,
    pub until: i64,
    pub who: Option<String>,
    pub stage: Stage,
}

impl From<hub::Pairing> for PairingRecord {
    fn from(p: hub::Pairing) -> Self {
        let stage = match p.stage {
            hub::Stage::Waiting => Stage::Waiting,
            hub::Stage::Compare { who, device, code } => Stage::Compare { who, device, code },
            hub::Stage::Working => Stage::Working,
            hub::Stage::Done(z) => Stage::Done { zone_id: z.to_string() },
            hub::Stage::Failed(why) => Stage::Failed { why },
        };
        PairingRecord { id: p.id, zone_id: p.zone.map(|z| z.to_string()), purpose: p.purpose.into(), link: p.link, until: p.until, who: p.who, stage }
    }
}

/// How far the detection scan got for one MediaStore volume.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ScanCursor {
    pub version: String,
    pub generation: i64,
}

/// A file found by the detection workers.
#[derive(Debug, Clone, uniffi::Record)]
pub struct DetectedRecord {
    pub volume: String,
    pub media_id: i64,
    pub uri: String,
    pub name: String,
    pub size: u64,
    pub mime: String,
    /// photo, screenshot, video, screen_recording, download or other
    pub kind: String,
    pub taken_at: Option<i64>,
    pub added_at: i64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DetectResult {
    pub local_id: i64,
    pub is_new: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct HashJob {
    pub local_id: i64,
    pub uri: String,
}
