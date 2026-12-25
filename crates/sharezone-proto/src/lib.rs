//! Types that several parts share, and what devices and the server agree on ([`mailbox`]).
//!
//! Binary fields are base64url (no padding), timestamps are Unix milliseconds.

pub mod mailbox;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type ZoneId = Uuid;
pub type EntryId = Uuid;
/// Lowercase hex of the device's 32-byte Ed25519 public key (also its iroh endpoint id).
pub type DeviceId = String;

/// serde helper: `Vec<u8>` as base64url without padding.
pub mod b64 {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn encode(b: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(b)
    }
    pub fn decode(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
        URL_SAFE_NO_PAD.decode(s.trim_end_matches('='))
    }
    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        decode(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneRole {
    Viewer,
    Member,
    Owner,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceAddr {
    pub relay_url: Option<String>,
    pub direct_addrs: Vec<String>,
    #[serde(default)]
    pub updated_at: i64,
}
