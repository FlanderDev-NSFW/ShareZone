//! Device key protection: a random key in the system's key store (Secret Service, Windows
//! Credential Manager) wraps the key of the zones' database (DESIGN.md §12.1), like the
//! Android Keystore does on the phone.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use sharezone_core::KeyWrapper;
use zeroize::Zeroizing;

use crate::platform;

const AAD: &[u8] = b"sharezone/desktop/seed-wrap\0";

/// How the device key is stored, for the health strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStorage {
    /// Wrapped with a key from the system's key store.
    Keyring,
    /// Plain in the database: no key store (the reason is shown).
    Plain(String),
}

pub struct SecretWrapper {
    key: Zeroizing<[u8; 32]>,
}

impl SecretWrapper {
    pub fn from_key(key: [u8; 32]) -> Self {
        Self { key: Zeroizing::new(key) }
    }

    /// The wrapping key called `name` from the system's key store, created at first use.
    pub async fn from_keyring(name: &str) -> Result<Self, String> {
        platform::stored_key(name).await.map(|key| Self { key })
    }
}

/// Delete a wrapping key. Returns how many items were removed.
pub async fn forget(name: &str) -> Result<usize, String> {
    platform::forget_key(name).await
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
