//! Device key protection: a random key in the Secret Service wraps the device seed in the
//! database (DESIGN.md §12.1), like the Android Keystore does on the phone.

use std::collections::HashMap;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use sharezone_core::KeyWrapper;
use zeroize::Zeroizing;

const AAD: &[u8] = b"sharezone/desktop/seed-wrap\0";

/// How the device key is stored, for the health strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStorage {
    /// Wrapped with a key from the Secret Service.
    Keyring,
    /// Plain in the database: no Secret Service (the reason is shown).
    Plain(String),
}

pub struct SecretWrapper {
    key: Zeroizing<[u8; 32]>,
}

impl SecretWrapper {
    pub fn from_key(key: [u8; 32]) -> Self {
        Self { key: Zeroizing::new(key) }
    }

    /// Fetch (or create) the wrapping key for `server_host` from the Secret Service. A locked
    /// keyring asks the user to unlock it.
    pub async fn from_keyring(server_host: &str) -> Result<Self, String> {
        let kr = oo7::Keyring::new().await.map_err(|e| format!("no keyring: {e}"))?;
        kr.unlock().await.map_err(|e| format!("keyring stays locked: {e}"))?;
        let attrs = HashMap::from([("application", "sharezone"), ("purpose", "device-seed-wrap"), ("server", server_host)]);
        let items = kr.search_items(&attrs).await.map_err(|e| format!("keyring search failed: {e}"))?;
        if let Some(item) = items.first() {
            item.unlock().await.map_err(|e| format!("keyring item stays locked: {e}"))?;
            let s = item.secret().await.map_err(|e| format!("reading the key failed: {e}"))?;
            let key: [u8; 32] = s.as_bytes().try_into().map_err(|_| "stored key has the wrong length".to_string())?;
            return Ok(Self::from_key(key));
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| e.to_string())?;
        kr.create_item(&format!("ShareZone device key ({server_host})"), &attrs, key.to_vec(), true)
            .await
            .map_err(|e| format!("storing the key failed: {e}"))?;
        Ok(Self::from_key(key))
    }
}

/// Delete the wrapping key for `server_host` (after signing out: the seed it wrapped is gone).
/// Returns how many items were removed.
pub async fn forget(server_host: &str) -> Result<usize, String> {
    let kr = oo7::Keyring::new().await.map_err(|e| format!("no keyring: {e}"))?;
    let attrs = HashMap::from([("application", "sharezone"), ("purpose", "device-seed-wrap"), ("server", server_host)]);
    let n = kr.search_items(&attrs).await.map_err(|e| e.to_string())?.len();
    if n > 0 {
        kr.delete(&attrs).await.map_err(|e| e.to_string())?;
    }
    Ok(n)
}

/// The keyring attribute for a server URL.
pub fn host_of(server: &str) -> String {
    server.split("://").nth(1).unwrap_or(server).trim_end_matches('/').to_string()
}

impl KeyWrapper for SecretWrapper {
    fn wrap(&self, plain: Vec<u8>) -> Result<Vec<u8>, String> {
        let plain = Zeroizing::new(plain);
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let ct = XChaCha20Poly1305::new(self.key.as_ref().into())
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: &plain, aad: AAD })
            .map_err(|_| "wrapping failed".to_string())?;
        Ok([nonce.as_slice(), &ct].concat())
    }

    fn unwrap(&self, wrapped: Vec<u8>) -> Result<Vec<u8>, String> {
        if wrapped.len() < 24 + 16 {
            return Err("wrapped seed too short".into());
        }
        let (nonce, ct) = wrapped.split_at(24);
        XChaCha20Poly1305::new(self.key.as_ref().into())
            .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: AAD })
            .map_err(|_| "unwrapping failed: wrong key".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_roundtrip_and_wrong_key() {
        let w = SecretWrapper::from_key([7; 32]);
        let c = w.wrap(b"seed-bytes".to_vec()).unwrap();
        assert_eq!(w.unwrap(c.clone()).unwrap(), b"seed-bytes");
        assert!(SecretWrapper::from_key([8; 32]).unwrap(c).is_err());
    }
}
