//! Prototype: zones without accounts. The design is docs/ACCOUNTLESS.md; the apps and the server
//! don't use this yet.
//!
//! - [`log`]: who is in a zone, agreed on by its devices without a server that orders changes.

pub mod log;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid: {0}")]
    Invalid(&'static str),
    #[error("not allowed in this zone")]
    NotAllowed,
    #[error(transparent)]
    Crypto(#[from] sharezone_crypto::CryptoError),
}

pub type Result<T> = std::result::Result<T, Error>;
