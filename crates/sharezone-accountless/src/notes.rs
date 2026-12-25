//! What devices tell each other apart from who is in the zone: the files they share, and how
//! they can be reached. Signed by the device, so anyone may pass it on, and put into the current
//! key's mailbox. Of several about the same thing, the author's latest counts.

use std::marker::PhantomData;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use sharezone_core::EntryMeta;
use sharezone_crypto::{DeviceKey, keys};
use sharezone_proto::{DeviceAddr, DeviceId, EntryId, ZoneId, b64};

use crate::wake::Push;

const MAX_BODY: usize = 8 * 1024;
/// Longest time a file can stay listed.
pub const MAX_LISTED_MS: i64 = 400 * 86_400_000;

pub trait Note: Serialize + DeserializeOwned {
    /// So that one kind can't be passed off as another.
    const KIND: &'static [u8];
}

/// A file, or that it's no longer shared (`file: None`, kept until it would have expired).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub entry: EntryId,
    /// Goes up with everything the device says about its files.
    pub seq: i64,
    pub at: i64,
    pub until: i64,
    pub file: Option<EntryMeta>,
    /// BLAKE3 of the preview. The devices that have it hand it out, not only the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

impl Note for Listing {
    const KIND: &'static [u8] = b"sharezone/v2/listing\0";
}

/// How to reach a device. The transport key is a new one at every start and in every zone: the
/// relay sees it, and it mustn't tell who that is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Presence {
    pub seq: i64,
    /// Hex; empty once the device has said goodbye.
    pub transport: String,
    pub addr: DeviceAddr,
    /// Where it can be woken, also after it has said goodbye.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<Push>,
}

impl Note for Presence {
    const KIND: &'static [u8] = b"sharezone/v2/presence\0";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Signed<T> {
    #[serde(with = "b64")]
    body: Vec<u8>,
    pub author: DeviceId,
    #[serde(with = "b64")]
    signature: Vec<u8>,
    #[serde(skip)]
    kind: PhantomData<T>,
}

impl<T: Note> Signed<T> {
    pub fn new(key: &DeviceKey, zone: &ZoneId, note: &T) -> Self {
        let body = serde_json::to_vec(note).expect("plain data");
        let signature = key.sign(&Self::bytes(zone, &body));
        Signed { body, author: key.id(), signature, kind: PhantomData }
    }

    fn bytes(zone: &ZoneId, body: &[u8]) -> Vec<u8> {
        [T::KIND, zone.as_bytes(), body].concat()
    }

    /// The contents, if the signature holds. Whether the author may say so is for the log.
    pub fn check(&self, zone: &ZoneId) -> Option<T> {
        if self.body.len() > MAX_BODY {
            return None;
        }
        keys::verify(&self.author, &Self::bytes(zone, &self.body), &self.signature).ok()?;
        serde_json::from_slice(&self.body).ok()
    }

    pub fn id(&self) -> String {
        hex::encode(Sha256::digest([T::KIND, self.author.as_bytes(), &self.body].concat()))
    }

    /// About how much room it takes in a message.
    pub fn size(&self) -> usize {
        self.body.len() * 4 / 3 + 250
    }
}
