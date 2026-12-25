//! What all apps need besides the zones themselves, which are in `sharezone-accountless`.
//!
//! - [`store`]: the index of this device's own files, in SQLite.
//! - [`meta`]: what a list says about a file.
//! - [`gps`]: taking the location out of photos.
//! - [`net`]: endpoint, framing and moving files.
//! - [`tls`]: HTTPS, the same on all platforms.
//! - [`platform`]: the device's situation, key storage, and who gets files without asking.

pub mod gps;
pub mod meta;
pub mod net;
pub mod platform;
pub mod store;
pub mod tls;

pub use meta::{EntryKind, EntryMeta};
pub use platform::{Conditions, KeyWrapper, RequestPolicy};
pub use store::{DetectOutcome, DetectedFile};
pub use tls::tls_config;
