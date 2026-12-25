//! ShareZone server: accounts, devices, zones, encrypted listings, transfer requests,
//! Web Push wake-ups and a WebSocket event stream. File bytes never pass through here
//! (transfers use iroh; the iroh relay is a separate process).

#[cfg(feature = "standalone")]
pub mod auth;
#[cfg(feature = "standalone")]
pub mod db;
#[cfg(feature = "standalone")]
pub mod error;
#[cfg(feature = "standalone")]
pub mod events;
pub mod mailbox;
#[cfg(feature = "standalone")]
pub mod presence;
pub mod push;
#[cfg(feature = "standalone")]
pub mod routes;
#[cfg(feature = "standalone")]
mod standalone;
#[cfg(feature = "standalone")]
pub mod util;

#[cfg(feature = "standalone")]
pub use standalone::*;
