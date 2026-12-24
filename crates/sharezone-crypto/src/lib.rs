//! ShareZone client-side cryptography (DESIGN.md §5).
//!
//! - [`keys`]: the per-install Ed25519 device key (also the iroh endpoint key) and its X25519 form.
//! - [`cert`]: device certificates and chain verification back to each user's pinned first device.
//! - [`roster`]: the zone roster, an owner-signed, hash-chained log, replayed and verified client-side.
//! - [`zonekey`]: zone keys sealed to each device in *signed* envelopes.
//! - [`sealed`]: any bytes sealed to one device.
//! - [`blob`]: AEAD for entry metadata and thumbnails under the zone key.
//! - [`listing`]: signed lines of the file lists that devices hand to each other.
//! - [`link`]: the confirmation code shown when linking a new device.
//! - [`hash`]: BLAKE3 file hashing.
//!
//! The server is trusted for availability only: everything it relays is verified here.

pub mod blob;
pub mod cert;
pub mod hash;
pub mod keys;
pub mod link;
pub mod listing;
pub mod roster;
pub mod sealed;
pub mod zonekey;

pub use keys::DeviceKey;
pub use zonekey::ZoneKey;

/// Domain-separation prefixes for signatures and KDF inputs defined by this crate
/// (the ones the server also checks live in [`sharezone_proto::sign_ctx`]).
pub mod ctx {
    /// Ed25519 signature over a zone-key envelope.
    pub const ZONE_KEY_ENVELOPE_SIG: &[u8] = b"sharezone/v1/zone-key-envelope\0";
    /// AEAD associated data for a sealed zone key.
    pub const ZONE_KEY_AAD: &[u8] = b"sharezone/v1/zone-key\0";
    /// HKDF info for the envelope's symmetric key.
    pub const ZONE_KEY_KDF: &[u8] = b"sharezone/v1/zone-key-seal\0";
    /// AEAD associated data labels for entry blobs.
    pub const ENTRY_META_AAD: &[u8] = b"sharezone/v1/entry-meta\0";
    pub const ENTRY_THUMB_AAD: &[u8] = b"sharezone/v1/entry-thumb\0";
    /// Hash input for the device-link confirmation code.
    pub const LINK_CODE: &[u8] = b"sharezone/v1/link-code\0";
    /// Hash input for the longer device fingerprint (approval without a camera, §12.1).
    pub const LINK_FINGERPRINT: &[u8] = b"sharezone/v1/link-fingerprint\0";
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("malformed device id")]
    BadDeviceId,
    #[error("signature verification failed")]
    BadSignature,
    #[error("malformed {0}")]
    Malformed(&'static str),
    #[error("decryption failed")]
    Decrypt,
    #[error("certificate: {0}")]
    Cert(String),
    #[error("roster: {0}")]
    Roster(String),
}

pub type Result<T> = std::result::Result<T, CryptoError>;
