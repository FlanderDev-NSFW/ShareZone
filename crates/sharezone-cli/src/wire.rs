//! What the commands and the terminal UI ask of whoever has the zones open: this very program, or
//! the service over a socket. Both ways carry the same JSON.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sharezone_accountless::{
    hub::{Pairing, Prefs, Transfer, WordsQuestion, ZoneView},
    join::Kind,
    zone::Shared,
};
use sharezone_proto::{EntryId, ZoneId, ZoneRole};

/// Both sides have to be the same program: what they say to each other changes with any release.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The first line on a new connection, from the side that has the zones open.
#[derive(Serialize, Deserialize)]
pub struct Greeting {
    pub sharezone_cli: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
pub enum InviteAs {
    /// Someone who sees and shares files.
    Member,
    /// Someone who only looks and gets files.
    Viewer,
    /// Another device of yours; it gets all your zones.
    Device,
    /// Someone in the zone who lost their devices and has their recovery phrase.
    Recover,
}

impl InviteAs {
    pub fn kind(self) -> Kind {
        match self {
            InviteAs::Member => Kind::Person(ZoneRole::Member),
            InviteAs::Viewer => Kind::Person(ZoneRole::Viewer),
            InviteAs::Device => Kind::Device,
            InviteAs::Recover => Kind::Recover,
        }
    }
}

/// Only what is set changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneChange {
    pub name: Option<String>,
    pub days: Option<u32>,
    pub strip_gps: Option<bool>,
    /// Get new files by itself; for this device only.
    pub auto_get: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// → [`State`]
    State,
    /// Answers once something has changed since `State::seen`, or after a few seconds.
    Wait(u64),
    /// → `Vec<File>`, newest first.
    Files(ZoneId),
    Setup { name: String, device: String, words: String },
    /// New recovery words. → names of zones where it didn't work.
    NewWords(String),
    /// See [`State::words`].
    AnswerWords { id: String, yes: bool },
    /// → the id of a [`Pairing`]
    Join { link: String, device: Option<String>, words: Option<String> },
    /// → the id of a [`Pairing`]
    Invite { zone: ZoneId, kind: InviteAs },
    /// The number the user has compared. Naming it makes sure that it's what they saw.
    Confirm(String),
    /// Take back or refuse an invitation, stop joining, or take one that's over off the list.
    Cancel(u64),
    /// Waits until a new device of one's own has all zones, for a program that ends then.
    Linked,
    /// → [`ZoneId`]
    Create { name: String, server: String },
    SetRole { zone: ZoneId, member: String, role: ZoneRole },
    Remove { zone: ZoneId, member: String },
    RemoveDevice { zone: ZoneId, device: String },
    Leave(ZoneId),
    Change { zone: ZoneId, change: ZoneChange },
    Prefs(Prefs),
    /// For new zones.
    Server(String),
    /// → [`Given`]
    Share { zone: ZoneId, paths: Vec<PathBuf> },
    Unshare(EntryId),
    /// → where it is, once it's there.
    Get { zone: ZoneId, entry: EntryId },
    /// Stop a download, or take a failed one off the list.
    Stop(u64),
    /// Answer someone who wants a file. → `false`: they have given up.
    Decide { id: u64, yes: bool },
    AddFolder { path: PathBuf, zone: ZoneId },
    /// `None`: for every zone.
    RemoveFolder { path: PathBuf, zone: Option<ZoneId> },
    /// Watch the folders that the version with accounts watched, for this zone. → how many
    TakeFolders(ZoneId),
    /// Look into the folders, tell the others, look for news. → how many new files
    Sync,
    /// Only look for news.
    News,
    /// → `false`: the others can't be told, so nothing was done. Only with `anyway` then.
    Forget { anyway: bool },
}

/// Everything but the lists of files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    /// For [`Request::Wait`].
    pub seen: u64,
    /// The names of this device's user and of the device.
    pub me: Option<(String, String)>,
    /// There is data of a version with accounts.
    pub old: bool,
    /// Kept by the service rather than by a program that will end.
    pub service: bool,
    pub zones: Vec<ZoneView>,
    /// Zones whose new files this device gets by itself.
    pub auto_get: Vec<ZoneId>,
    /// Zones that can't be opened, and why.
    pub broken: Vec<(ZoneId, String)>,
    pub prefs: Prefs,
    /// For new zones; empty: the user hasn't said yet.
    pub server: String,
    pub folders: Vec<Folder>,
    pub pairings: Vec<Pairing>,
    pub transfers: Vec<Transfer>,
    /// Recovery words that other devices of the user made: was it them?
    pub words: Vec<WordsQuestion>,
    /// Where files that were got are.
    pub received: PathBuf,
}

impl State {
    pub fn zone(&self, id: &ZoneId) -> Option<&ZoneView> {
        self.zones.iter().find(|z| z.id == *id)
    }

    /// Folders that wait for someone to say which zone they are for.
    pub fn homeless(&self) -> usize {
        self.folders.iter().filter(|f| f.zone.is_none_or(|z| self.zone(&z).is_none())).count()
    }
}

/// A folder whose new files are shared with one zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Random; what was seen in it is kept under this.
    pub id: String,
    pub path: PathBuf,
    /// `None`: from the version with accounts, for a zone that no longer exists.
    pub zone: Option<ZoneId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub shared: Shared,
    pub mine: bool,
    /// On this device.
    pub path: Option<PathBuf>,
}

/// What came of sharing files by hand.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Given {
    pub shared: usize,
    /// This device shares the same bytes there already.
    pub already: usize,
    pub failed: Vec<(PathBuf, String)>,
}
