//! ShareZone client core (DESIGN.md §3.1, milestone M2), shared by the Android app (through
//! `sharezone-ffi`, M3) and the desktop app.
//!
//! - [`api`]: typed REST client.
//! - [`store`]: local SQLite state: identity, verified trust, the local file index, the entry cache.
//! - [`meta`]: plaintext entry metadata.
//! - [`client`]: the engine tying them together ([`Core`]).
//! - [`events`]: the WebSocket event stream (M4).
//! - [`lists`]: file lists kept on the devices, for servers that don't store them.
//! - [`net`]: endpoint, framing and moving files, for every kind of transfer.
//! - `swap`: devices handing each other those lists directly.
//! - [`transfer`]: iroh transfers and the request flow (M4).

pub mod api;
pub mod client;
pub mod events;
pub mod gps;
pub mod lists;
pub mod meta;
pub mod net;
pub mod store;
mod swap;
pub mod transfer;

pub use client::{Core, CoreError, CoreResult, KeyWrapper, NewIdentity, OwnDevice, PeerDevice, SyncReport, ZoneView};
pub use meta::{EntryKind, EntryMeta};
pub use store::{CachedEntry, DetectOutcome, DetectedFile};
pub use transfer::{Conditions, FileOpener, PathOpener, RequestPolicy, ServeOutcome, Transfer, TransferConfig, TransferPrefs, Transfers};
