//! Zones without accounts. The design is docs/ACCOUNTLESS.md. Apps use [`hub`].
//!
//! - [`log`]: who is in a zone, agreed on by its devices without a server that orders changes.
//! - [`phrase`]: the recovery phrase.
//! - [`mailbox`]: the devices' side of it: encrypted, padded, signed for.
//! - [`notes`]: files that are shared, and how devices can be reached.
//! - [`transfer`]: files directly between devices that the zone log admits.
//! - [`zone`]: a device's copy of a zone, kept up to date through mailboxes.
//! - [`disk`]: zones on disk.
//! - [`hub`]: all of a device's zones together, for the apps.
//! - [`join`]: adding a person or a device with a link or QR code.

pub mod disk;
pub mod hub;
pub mod join;
pub mod live;
pub mod log;
pub mod mailbox;
pub mod notes;
pub mod phrase;
pub mod push;
pub mod transfer;
pub mod wake;
pub mod zone;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid: {0}")]
    Invalid(&'static str),
    #[error("not allowed in this zone")]
    NotAllowed,
    #[error("someone else used this link too")]
    LinkUsedTwice,
    #[error("the phrase doesn't belong to anyone in this zone")]
    WrongPhrase,
    /// See [`log::VERSION`].
    #[error("This zone needs a newer version of ShareZone. Please update this app.")]
    Outdated,
    #[error("the other side said no")]
    Declined,
    #[error("the other side didn't answer in time")]
    TimedOut,
    #[error("{0}")]
    Transfer(String),
    #[error("storage: {0}")]
    Disk(String),
    #[error("server: {0}")]
    Server(String),
    /// There's no more room in a mailbox.
    #[error("This zone's mailbox on the server is full. Someone in the zone may have filled it. What's new may arrive late until there's room again.")]
    Full,
    /// It answers, but can't be used.
    #[error("{0}")]
    WrongServer(&'static str),
    #[error(transparent)]
    Crypto(#[from] sharezone_crypto::CryptoError),
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::Server(e.without_url().to_string())
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Disk(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
extern crate self as sharezone_accountless;
#[cfg(test)]
mod tests;
