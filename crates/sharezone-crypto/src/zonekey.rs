//! Zone keys and their envelopes (DESIGN.md §5.3).
//!
//! Each zone has a 32-byte symmetric key per epoch, delivered to every device as an envelope:
//! an X25519 sealed box (ephemeral key, HKDF-SHA256, XChaCha20-Poly1305) **signed by the sending
//! device**. A plain sealed box would be anonymous, letting the server seal a key of its own
//! choosing to a device; the signature lets the recipient check that a certified zone member sent
//! it. The ciphertext is bound to zone, epoch, recipient and sender through the AEAD's AAD.
//!
//! Envelope v1 (201 bytes):
//! `0x01 ‖ sender_pub[32] ‖ eph_pub[32] ‖ nonce[24] ‖ ct[48] ‖ sig[64]`,
//! with `sig = Ed25519(sender, ctx ‖ zone_id ‖ epoch_be ‖ recipient_pub ‖ envelope[..137])`.

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use sharezone_proto::{DeviceId, ZoneId};
use zeroize::{Zeroize, Zeroizing};

use crate::{CryptoError, DeviceKey, Result, ctx, keys};

const VERSION: u8 = 1;
const BODY_LEN: usize = 1 + 32 + 32 + 24 + 48;
pub const ENVELOPE_LEN: usize = BODY_LEN + 64;

#[derive(Clone, Zeroize)]
#[zeroize(drop)]
pub struct ZoneKey {
    pub epoch: u32,
    key: [u8; 32],
}

impl ZoneKey {
    pub fn generate(epoch: u32) -> Self {
        let mut key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self { epoch, key }
    }

    pub fn from_bytes(epoch: u32, key: [u8; 32]) -> Self {
        Self { epoch, key }
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.key
    }
}

impl std::fmt::Debug for ZoneKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ZoneKey(epoch {})", self.epoch)
    }
}

fn aad(zone: &ZoneId, epoch: u32, recipient: &[u8; 32], sender: &[u8; 32]) -> Vec<u8> {
    [ctx::ZONE_KEY_AAD, zone.as_bytes(), &epoch.to_be_bytes(), recipient, sender].concat()
}

fn sig_input(zone: &ZoneId, epoch: u32, recipient: &[u8; 32], body: &[u8]) -> Vec<u8> {
    [ctx::ZONE_KEY_ENVELOPE_SIG, zone.as_bytes(), &epoch.to_be_bytes(), recipient, body].concat()
}

fn kdf(shared: &[u8; 32], eph_pub: &[u8; 32], recipient_x: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let mut out = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, shared)
        .expand(&[ctx::ZONE_KEY_KDF, eph_pub, recipient_x].concat(), out.as_mut())
        .expect("32 bytes is a valid HKDF length");
    out
}

/// Seal `key` (for `zone`) to `recipient`, signed by `sender`.
pub fn seal(sender: &DeviceKey, zone: &ZoneId, key: &ZoneKey, recipient: &str) -> Result<Vec<u8>> {
    let recipient_pub = keys::device_id_bytes(recipient)?;
    let recipient_x = keys::x25519_public(recipient)?;
    let eph = x25519_dalek::EphemeralSecret::random_from_rng(rand::rngs::OsRng);
    let eph_pub = x25519_dalek::PublicKey::from(&eph);
    let shared = eph.diffie_hellman(&recipient_x);
    if !shared.was_contributory() {
        return Err(CryptoError::BadDeviceId);
    }
    let k = kdf(shared.as_bytes(), eph_pub.as_bytes(), recipient_x.as_bytes());
    let mut nonce = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let sender_pub = sender.public();
    let ct = XChaCha20Poly1305::new(k.as_ref().into())
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: key.bytes(), aad: &aad(zone, key.epoch, &recipient_pub, &sender_pub) })
        .map_err(|_| CryptoError::Decrypt)?;

    let mut env = Vec::with_capacity(ENVELOPE_LEN);
    env.push(VERSION);
    env.extend_from_slice(&sender_pub);
    env.extend_from_slice(eph_pub.as_bytes());
    env.extend_from_slice(&nonce);
    env.extend_from_slice(&ct);
    debug_assert_eq!(env.len(), BODY_LEN);
    let sig = sender.sign(&sig_input(zone, key.epoch, &recipient_pub, &env));
    env.extend_from_slice(&sig);
    Ok(env)
}

/// The device that signed an envelope (check it is allowed to share keys before trusting it).
pub fn envelope_sender(envelope: &[u8]) -> Result<DeviceId> {
    if envelope.len() != ENVELOPE_LEN || envelope[0] != VERSION {
        return Err(CryptoError::Malformed("zone key envelope"));
    }
    Ok(hex::encode(&envelope[1..33]))
}

/// Verify and open an envelope addressed to `me`. Returns the key and the sender's device id;
/// the caller must check that the sender may distribute keys for this zone.
pub fn open(me: &DeviceKey, zone: &ZoneId, epoch: u32, envelope: &[u8]) -> Result<(ZoneKey, DeviceId)> {
    let sender = envelope_sender(envelope)?;
    let my_pub = me.public();
    let (body, sig) = envelope.split_at(BODY_LEN);
    keys::verify(&sender, &sig_input(zone, epoch, &my_pub, body), sig)?;

    let sender_pub: [u8; 32] = body[1..33].try_into().unwrap();
    let eph_pub: [u8; 32] = body[33..65].try_into().unwrap();
    let nonce = &body[65..89];
    let ct = &body[89..];
    let my_x = me.x25519_secret();
    let shared = my_x.diffie_hellman(&x25519_dalek::PublicKey::from(eph_pub));
    if !shared.was_contributory() {
        return Err(CryptoError::Decrypt);
    }
    let k = kdf(shared.as_bytes(), &eph_pub, x25519_dalek::PublicKey::from(&my_x).as_bytes());
    let plain = Zeroizing::new(
        XChaCha20Poly1305::new(k.as_ref().into())
            .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: &aad(zone, epoch, &my_pub, &sender_pub) })
            .map_err(|_| CryptoError::Decrypt)?,
    );
    let key: [u8; 32] = plain.as_slice().try_into().map_err(|_| CryptoError::Decrypt)?;
    Ok((ZoneKey::from_bytes(epoch, key), sender))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn seal_open_roundtrip() {
        let (alice, bob) = (DeviceKey::generate(), DeviceKey::generate());
        let zone = Uuid::now_v7();
        let k = ZoneKey::generate(3);
        let env = seal(&alice, &zone, &k, &bob.id()).unwrap();
        assert_eq!(env.len(), ENVELOPE_LEN);
        assert!(env.len() <= sharezone_proto::limits::MAX_ENVELOPE);
        let (got, sender) = open(&bob, &zone, 3, &env).unwrap();
        assert_eq!(got.bytes(), k.bytes());
        assert_eq!(sender, alice.id());
    }

    #[test]
    fn bound_to_recipient_zone_epoch_and_signed() {
        let (alice, bob, carol) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let zone = Uuid::now_v7();
        let env = seal(&alice, &zone, &ZoneKey::generate(0), &bob.id()).unwrap();
        assert!(open(&carol, &zone, 0, &env).is_err(), "other recipient");
        assert!(open(&bob, &Uuid::now_v7(), 0, &env).is_err(), "other zone");
        assert!(open(&bob, &zone, 1, &env).is_err(), "other epoch");
        for i in [0, 5, 40, 100, 150, ENVELOPE_LEN - 1] {
            let mut t = env.clone();
            t[i] ^= 1;
            assert!(open(&bob, &zone, 0, &t).is_err(), "tampered byte {i}");
        }
    }

    #[test]
    fn server_cannot_substitute_sender() {
        // A "server" re-signs alice's sealed body with its own key: the sender changes to the
        // server's key, which the client then rejects as not being a zone device.
        let (alice, bob, server) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let zone = Uuid::now_v7();
        let forged = seal(&server, &zone, &ZoneKey::generate(0), &bob.id()).unwrap();
        let (_, sender) = open(&bob, &zone, 0, &forged).unwrap();
        assert_ne!(sender, alice.id());
        assert_eq!(sender, server.id());
        // Swapping only the sender field breaks the signature and AAD.
        let mut swapped = seal(&server, &zone, &ZoneKey::generate(0), &bob.id()).unwrap();
        swapped[1..33].copy_from_slice(&alice.public());
        assert!(open(&bob, &zone, 0, &swapped).is_err());
    }
}
