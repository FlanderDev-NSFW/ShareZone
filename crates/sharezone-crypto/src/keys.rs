//! Device keys. A device id is the lowercase hex of its Ed25519 public key; the same key is the
//! device's iroh endpoint key, so transport connections authenticate the device directly.
//! For sealing, the key is converted to X25519 (the standard Ed25519 → Curve25519 mapping).

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::RngCore;
use sharezone_proto::DeviceId;
use zeroize::Zeroizing;

use crate::{CryptoError, Result};

pub struct DeviceKey(SigningKey);

impl DeviceKey {
    pub fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.fill_bytes(seed.as_mut());
        Self::from_seed(&seed)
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

    /// Written by 0.8.0. Zones on people's devices depend on these staying the same.
    #[test]
    fn same_as_ever() {
        let (a, b) = (DeviceKey::from_seed(&[1; 32]), DeviceKey::from_seed(&[2; 32]));
        assert_eq!(a.id(), "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c");
        assert_eq!(
            hex::encode(a.sign(b"hello")),
            "e1430c6ebd0d53573b5c803452174f8991ef5955e0906a09e8fdc7310459e9c8\
             2a402526748c3431fe7f0e5faafbf7e703234789734063ee42be17af16438d08"
        );
        assert_eq!(hex::encode(a.shared(&b.id(), b"x").unwrap().as_slice()), "799b22adfd3070e0db7651ee6ef495671464c6dec8e167c41389b3be697bb739");
        let sealed = "0ece4929a7cfdf65768a82a7f71609caaff8f0ba9a5139d73e4062cb5253dd0b\
                      04675b3e0523a53b73cbbbe4934cbc26866d7d88fb26e0bda2a4067872b4c6b0fc42dd6b73ba8f1290d72e879e";
        assert_eq!(crate::sealed::open(&b, b"x", &hex::decode(sealed).unwrap()).unwrap().as_slice(), b"hello");
    }
}
