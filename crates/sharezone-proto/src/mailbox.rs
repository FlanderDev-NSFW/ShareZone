//! What devices and the server agree on about blind mailboxes (docs/ACCOUNTLESS.md §3).

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::b64;

pub const PREFIX: &str = "/api/v2";
/// Items have one of these sizes, so that their size says little.
pub const SIZES: [usize; 5] = [1 << 10, 4 << 10, 16 << 10, 64 << 10, 256 << 10];
const REQUEST: &[u8] = b"sharezone/v2/box-request\0";

/// From the server on `/live`: it now watches the mailboxes it was given.
pub const WATCHING: &str = "watching";
pub const NEWS: &str = "news";

/// Comes before [`WATCHING`], with those of the watched mailboxes that aren't empty, and before
/// [`NEWS`], with those that something was put into.
#[derive(Serialize, Deserialize)]
pub struct Named {
    #[serde(rename = "in")]
    pub addresses: Vec<String>,
}

/// Asks to be told of news in a mailbox.
#[derive(Serialize, Deserialize)]
pub struct Watch {
    pub address: String,
    pub time: u64,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Page {
    pub run: String,
    /// Base64, oldest first.
    pub items: Vec<String>,
    /// To be passed as `since` next time.
    pub next: u64,
    pub more: bool,
}

/// What a request signs: it is only good for this box, content and moment.
pub fn request_bytes(method: &str, address: &str, since: u64, time: u64, body: &[u8]) -> Vec<u8> {
    [REQUEST, method.as_bytes(), b"\0", address.as_bytes(), &since.to_be_bytes(), &time.to_be_bytes(), &Sha256::digest(body)].concat()
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
