//! ShareZone client core (DESIGN.md §3.1, milestone M2), shared by the Android app (through
//! `sharezone-ffi`, M3) and the desktop app.
//!
//! - [`api`]: typed REST client.
//! - [`store`]: local SQLite state: identity, verified trust, the local file index, the entry cache.
//! - [`meta`]: plaintext entry metadata.
//! - [`client`]: the engine tying them together ([`Core`]).

pub mod api;
pub mod client;
pub mod meta;
pub mod store;

pub use client::{Core, CoreError, CoreResult, KeyWrapper, OwnDevice, PeerDevice, SyncReport, ZoneView};
pub use meta::{EntryKind, EntryMeta};
pub use store::{CachedEntry, DetectOutcome, DetectedFile};
