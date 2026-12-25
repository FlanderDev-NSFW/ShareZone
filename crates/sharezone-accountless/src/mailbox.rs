//! A device's side of a mailbox. Address, signing key and encryption key all come from one
//! secret: a zone key, or the secret in a link.

use std::time::Duration;

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use serde::{Serialize, de::DeserializeOwned};
use sha2::Sha256;
use sharezone_crypto::DeviceKey;
use sharezone_proto::{b64, mailbox::{PREFIX, Page, SIZES, Watch, now, request_bytes}};
use zeroize::Zeroizing;

use crate::{Error, Result};

const OVERHEAD: usize = 24 + 16 + 4;
/// The most one message can hold.
pub const MAX_MESSAGE: usize = SIZES[SIZES.len() - 1] - OVERHEAD;

pub struct Mailbox {
    server: String,
    http: reqwest::Client,
    sign: DeviceKey,
    seal: Zeroizing<[u8; 32]>,
    run: String,
    since: u64,
}

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder().tls_backend_preconfigured(sharezone_core::tls_config()).timeout(Duration::from_secs(20)).build().expect("plain client")
}

/// Whether zones can be made on this server.
pub async fn check_server(server: &str) -> Result<()> {
    use reqwest::StatusCode;
    let r = client().get(format!("{}{PREFIX}/hello", server.trim_end_matches('/'))).send().await?;
    match r.status() {
        StatusCode::OK if r.text().await? == "ShareZone" => Ok(()),
        StatusCode::FORBIDDEN => Err(Error::WrongServer("This server needs an access code: https://its.address/code")),
        s if s.is_server_error() => Err(Error::Server(s.to_string())),
        _ => Err(Error::WrongServer("There's no ShareZone server at this address, or one that is too old.")),
    }
}

fn derive(secret: &[u8], what: &str) -> Zeroizing<[u8; 32]> {
    let mut out = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(b"sharezone/v2/mailbox"), secret).expand(what.as_bytes(), out.as_mut()).expect("32 bytes is a valid HKDF length");
    out
}

impl Mailbox {
    pub fn new(server: &str, secret: &[u8]) -> Mailbox {
        Self::with(client(), server, secret)
    }

    /// Several with the same client share their connections.
    pub(crate) fn with(http: reqwest::Client, server: &str, secret: &[u8]) -> Mailbox {
        Mailbox { server: format!("{}{PREFIX}", server.trim_end_matches('/')), http, sign: DeviceKey::from_seed(&derive(secret, "address")), seal: derive(secret, "contents"), run: String::new(), since: 0 }
    }

    /// How far it was read, to go on from there with [`Mailbox::resume`].
    pub(crate) fn position(&self) -> (String, u64) {
        (self.run.clone(), self.since)
    }

    pub(crate) fn resume(&mut self, run: String, since: u64) {
        (self.run, self.since) = (run, since);
    }

    pub(crate) fn server(&self) -> &str {
        &self.server
    }

    pub fn address(&self) -> String {
        self.sign.id()
    }

    fn request(&self, method: reqwest::Method, since: u64, body: Vec<u8>) -> reqwest::RequestBuilder {
        let (address, time) = (self.address(), now());
        let signature = self.sign.sign(&request_bytes(method.as_str(), &address, since, time, &body));
        let url = format!("{}/box/{address}?since={since}", self.server);
        self.http.request(method, url).header("x-time", time).header("x-signature", b64::encode(&signature)).body(body)
    }

    /// To be told when something is put in, see [`crate::live`].
    pub fn watch(&self) -> Watch {
        let (address, time) = (self.address(), now());
        let signature = self.sign.sign(&request_bytes("WATCH", &address, 0, time, b""));
        Watch { address, time, signature }
    }

    pub async fn put(&self, message: &impl Serialize) -> Result<()> {
        let sealed = self.seal(message)?;
        let r = self.request(reqwest::Method::POST, 0, sealed).send().await?;
        match r.status() {
            s if s.is_success() => Ok(()),
            reqwest::StatusCode::INSUFFICIENT_STORAGE => Err(Error::Full),
            s => Err(Error::Server(s.to_string())),
        }
    }

    pub fn seal(&self, message: &impl Serialize) -> Result<Vec<u8>> {
        let json = serde_json::to_vec(message).expect("plain data");
        let size = SIZES.into_iter().find(|s| *s >= json.len() + OVERHEAD).ok_or(Error::Invalid("message too large"))?;
        let mut plain = (json.len() as u32).to_be_bytes().to_vec();
        plain.extend(json);
        plain.resize(size - OVERHEAD + 4, 0);
        let nonce: [u8; 24] = rand::random();
        let ct = XChaCha20Poly1305::new(self.seal.as_ref().into())
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: &plain, aad: self.address().as_bytes() })
            .map_err(|_| Error::Invalid("message"))?;
        Ok([nonce.as_slice(), &ct].concat())
    }

    fn open<T: DeserializeOwned>(&self, item: &str) -> Option<T> {
        let item = b64::decode(item).ok()?;
        let (nonce, ct) = item.split_at_checked(24)?;
        let plain = XChaCha20Poly1305::new(self.seal.as_ref().into())
            .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: self.address().as_bytes() })
            .ok()?;
        let (len, rest) = plain.split_at_checked(4)?;
        serde_json::from_slice(rest.get(..u32::from_be_bytes(len.try_into().ok()?) as usize)?).ok()
    }

    /// What is new, and whether the server has started over: then this is everything it has, and
    /// what it lost has to be put there again. Skips what can't be read.
    ///
    /// Remembers how far it got only at the end: if it fails or is dropped on the way, the next
    /// one brings all of it.
    pub async fn read<T: DeserializeOwned>(&mut self) -> Result<(Vec<T>, bool)> {
        let (mut out, mut fresh) = (vec![], false);
        let (mut since, mut run) = (self.since, self.run.clone());
        loop {
            let r = self.request(reqwest::Method::GET, since, vec![]).send().await?;
            if !r.status().is_success() {
                return Err(Error::Server(r.status().to_string()));
            }
            let page: Page = r.json().await?;
            if page.run != run {
                fresh = true;
                run = page.run;
                out.clear();
                if since > 0 {
                    since = 0;
                    continue;
                }
            }
            out.extend(page.items.iter().filter_map(|i| self.open(i)));
            if page.next < since || (page.more && page.next == since) {
                return Err(Error::Server("goes backwards".into()));
            }
            since = page.next;
            if !page.more {
                (self.since, self.run) = (since, run);
                return Ok((out, fresh));
            }
        }
    }
}
