//! ShareZone's cryptographic building blocks; how zones use them is in `sharezone-accountless`
//! (docs/ACCOUNTLESS.md).
//!
//! - [`keys`]: the Ed25519 key of a device in a zone (also its iroh endpoint key) and its X25519 form.
//! - [`sealed`]: any bytes sealed to one device.
//! - [`hash`]: BLAKE3 file hashing.

pub mod hash;
pub mod keys;
pub mod sealed;

pub use keys::DeviceKey;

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
}

pub type Result<T> = std::result::Result<T, CryptoError>;
