//! Sealed boxes: any bytes, readable by one device only (X25519 with a fresh key, HKDF-SHA256,
//! XChaCha20-Poly1305): `eph_pub[32] ‖ nonce[24] ‖ ct`. They don't say who sealed them, so use
//! them inside something signed or otherwise authenticated. `context` has to match on both sides.

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::{CryptoError, DeviceKey, Result, keys};

const KDF: &[u8] = b"sharezone/v1/sealed\0";

fn kdf(shared: &x25519_dalek::SharedSecret, eph: &[u8; 32], to: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    if !shared.was_contributory() {
        return Err(CryptoError::Decrypt);
    }
    let mut out = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, shared.as_bytes()).expand(&[KDF, eph, to].concat(), out.as_mut()).expect("32 bytes is a valid HKDF length");
    Ok(out)
}

pub fn seal(recipient: &str, context: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    let to = keys::x25519_public(recipient)?;
    let eph = x25519_dalek::EphemeralSecret::random_from_rng(rand::rngs::OsRng);
    let eph_pub = x25519_dalek::PublicKey::from(&eph);
    let k = kdf(&eph.diffie_hellman(&to), eph_pub.as_bytes(), to.as_bytes())?;
    let mut nonce = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let ct = XChaCha20Poly1305::new(k.as_ref().into())
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad: context })
        .map_err(|_| CryptoError::Decrypt)?;
    Ok([eph_pub.as_bytes().as_slice(), &nonce, &ct].concat())
}

pub fn open(me: &DeviceKey, context: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if sealed.len() < 32 + 24 + 16 {
        return Err(CryptoError::Malformed("sealed box"));
    }
    let eph: [u8; 32] = sealed[..32].try_into().expect("checked");
    let mine = me.x25519_secret();
    let k = kdf(&mine.diffie_hellman(&eph.into()), &eph, x25519_dalek::PublicKey::from(&mine).as_bytes())?;
    XChaCha20Poly1305::new(k.as_ref().into())
        .decrypt(XNonce::from_slice(&sealed[32..56]), Payload { msg: &sealed[56..], aad: context })
        .map(Zeroizing::new)
        .map_err(|_| CryptoError::Decrypt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_recipient_in_the_same_context() {
        let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
        let s = seal(&a.id(), b"x", b"hello").unwrap();
        assert_eq!(open(&a, b"x", &s).unwrap().as_slice(), b"hello");
        assert!(open(&b, b"x", &s).is_err());
        assert!(open(&a, b"y", &s).is_err());
        for i in [0, 40, 60, s.len() - 1] {
            let mut t = s.clone();
            t[i] ^= 1;
            assert!(open(&a, b"x", &t).is_err());
        }
        assert!(open(&a, b"x", &s[..50]).is_err());
    }
}
