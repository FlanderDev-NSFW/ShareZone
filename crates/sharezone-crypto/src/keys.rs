//! Device keys. A device id is the lowercase hex of its Ed25519 public key; the same key is the
//! device's iroh endpoint key, so transport connections authenticate the device directly.
//! For sealing, the key is converted to X25519 (the standard Ed25519 → Curve25519 mapping).

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sharezone_proto::DeviceId;
use zeroize::Zeroizing;

use crate::{CryptoError, Result};

pub struct DeviceKey(SigningKey);

impl DeviceKey {
    pub fn generate() -> Self {
        Self(SigningKey::generate(&mut rand::rngs::OsRng))
    }

    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(SigningKey::from_bytes(seed))
    }

    /// The 32-byte secret seed, for storage by the app (wrap it with the platform keystore).
    pub fn seed(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.0.to_bytes())
    }

    pub fn public(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    pub fn id(&self) -> DeviceId {
        hex::encode(self.public())
    }

    pub fn sign(&self, msg: &[u8]) -> Vec<u8> {
        self.0.sign(msg).to_bytes().to_vec()
    }

    /// A secret that only this device and `other` can work out, the same on both sides.
    pub fn shared(&self, other: &str, context: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        let dh = self.x25519_secret().diffie_hellman(&x25519_public(other)?);
        if !dh.was_contributory() {
            return Err(CryptoError::BadDeviceId);
        }
        let (me, other) = (self.public(), device_id_bytes(other)?);
        let mut out = Zeroizing::new([0u8; 32]);
        let info = [b"sharezone/v2/shared\0".as_slice(), &me.min(other), &me.max(other), context].concat();
        hkdf::Hkdf::<sha2::Sha256>::new(None, dh.as_bytes()).expand(&info, out.as_mut()).expect("32 bytes is a valid HKDF length");
        Ok(out)
    }

    pub(crate) fn x25519_secret(&self) -> x25519_dalek::StaticSecret {
        x25519_dalek::StaticSecret::from(*Zeroizing::new(self.0.to_scalar_bytes()))
    }
}

impl std::fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceKey({})", &self.id()[..12])
    }
}

/// Parse a device id (64 lowercase hex chars) into its Ed25519 public key.
pub fn parse_device_id(id: &str) -> Result<VerifyingKey> {
    if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        return Err(CryptoError::BadDeviceId);
    }
    let mut raw = [0u8; 32];
    hex::decode_to_slice(id, &mut raw).map_err(|_| CryptoError::BadDeviceId)?;
    VerifyingKey::from_bytes(&raw).map_err(|_| CryptoError::BadDeviceId)
}

pub fn device_id_bytes(id: &str) -> Result<[u8; 32]> {
    Ok(parse_device_id(id)?.to_bytes())
}

/// Strict Ed25519 verification (rejects small-order keys and non-canonical signatures),
/// the same check the server applies.
pub fn verify(device_id: &str, msg: &[u8], sig: &[u8]) -> Result<()> {
    let key = parse_device_id(device_id)?;
    let sig = Signature::from_slice(sig).map_err(|_| CryptoError::BadSignature)?;
    key.verify_strict(msg, &sig).map_err(|_| CryptoError::BadSignature)
}

pub(crate) fn x25519_public(device_id: &str) -> Result<x25519_dalek::PublicKey> {
    Ok(x25519_dalek::PublicKey::from(parse_device_id(device_id)?.to_montgomery().to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_roundtrip_and_ids() {
        let k = DeviceKey::generate();
        let k2 = DeviceKey::from_seed(&k.seed());
        assert_eq!(k.id(), k2.id());
        assert_eq!(k.id().len(), 64);
        assert_eq!(parse_device_id(&k.id()).unwrap().to_bytes(), k.public());
        assert_eq!(parse_device_id(&k.id().to_uppercase()), Err(CryptoError::BadDeviceId));
    }

    #[test]
    fn sign_verify() {
        let k = DeviceKey::generate();
        let sig = k.sign(b"hello");
        verify(&k.id(), b"hello", &sig).unwrap();
        assert_eq!(verify(&k.id(), b"hellO", &sig), Err(CryptoError::BadSignature));
        assert_eq!(verify(&DeviceKey::generate().id(), b"hello", &sig), Err(CryptoError::BadSignature));
    }

    #[test]
    fn x25519_conversion_agrees() {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let ab = a.x25519_secret().diffie_hellman(&x25519_public(&b.id()).unwrap());
        let ba = b.x25519_secret().diffie_hellman(&x25519_public(&a.id()).unwrap());
        assert_eq!(ab.as_bytes(), ba.as_bytes());
        let s = a.shared(&b.id(), b"x").unwrap();
        assert_eq!(s, b.shared(&a.id(), b"x").unwrap());
        assert_ne!(s, a.shared(&b.id(), b"y").unwrap());
        assert_ne!(s, DeviceKey::generate().shared(&b.id(), b"x").unwrap());
    }
}
