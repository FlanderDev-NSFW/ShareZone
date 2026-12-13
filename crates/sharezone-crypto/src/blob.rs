//! AEAD for entry metadata and thumbnails (DESIGN.md §5.4): XChaCha20-Poly1305 under the zone
//! key, `nonce[24] ‖ ciphertext`. The AAD binds the blob to its kind (so a thumbnail can't be
//! passed off as metadata), zone, epoch, entry and source device.

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use rand::RngCore;
use sharezone_proto::{EntryId, ZoneId};

use crate::{CryptoError, Result, ZoneKey, ctx, keys};

pub const OVERHEAD: usize = 24 + 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobKind {
    Meta,
    Thumb,
}

fn aad(kind: BlobKind, zone: &ZoneId, epoch: u32, entry: &EntryId, source: &[u8; 32]) -> Vec<u8> {
    let label = match kind {
        BlobKind::Meta => ctx::ENTRY_META_AAD,
        BlobKind::Thumb => ctx::ENTRY_THUMB_AAD,
    };
    [label, zone.as_bytes(), &epoch.to_be_bytes(), entry.as_bytes(), source].concat()
}

pub fn encrypt(key: &ZoneKey, kind: BlobKind, zone: &ZoneId, entry: &EntryId, source_device: &str, plain: &[u8]) -> Result<Vec<u8>> {
    let source = keys::device_id_bytes(source_device)?;
    let mut nonce = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let ct = XChaCha20Poly1305::new(key.bytes().into())
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad: &aad(kind, zone, key.epoch, entry, &source) })
        .map_err(|_| CryptoError::Decrypt)?;
    Ok([nonce.as_slice(), &ct].concat())
}

pub fn decrypt(key: &ZoneKey, kind: BlobKind, zone: &ZoneId, entry: &EntryId, source_device: &str, blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() < OVERHEAD {
        return Err(CryptoError::Malformed("entry blob"));
    }
    let source = keys::device_id_bytes(source_device)?;
    let (nonce, ct) = blob.split_at(24);
    XChaCha20Poly1305::new(key.bytes().into())
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: &aad(kind, zone, key.epoch, entry, &source) })
        .map_err(|_| CryptoError::Decrypt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeviceKey;
    use uuid::Uuid;

    #[test]
    fn roundtrip_and_bindings() {
        let k = ZoneKey::generate(2);
        let (zone, entry, src) = (Uuid::now_v7(), Uuid::now_v7(), DeviceKey::generate().id());
        let ct = encrypt(&k, BlobKind::Meta, &zone, &entry, &src, b"{\"name\":\"a.jpg\"}").unwrap();
        assert_eq!(ct.len(), 16 + OVERHEAD);
        assert_eq!(decrypt(&k, BlobKind::Meta, &zone, &entry, &src, &ct).unwrap(), b"{\"name\":\"a.jpg\"}");
        assert!(decrypt(&k, BlobKind::Thumb, &zone, &entry, &src, &ct).is_err(), "kind");
        assert!(decrypt(&k, BlobKind::Meta, &Uuid::now_v7(), &entry, &src, &ct).is_err(), "zone");
        assert!(decrypt(&k, BlobKind::Meta, &zone, &Uuid::now_v7(), &src, &ct).is_err(), "entry");
        assert!(decrypt(&k, BlobKind::Meta, &zone, &entry, &DeviceKey::generate().id(), &ct).is_err(), "source");
        assert!(decrypt(&ZoneKey::from_bytes(3, *k.bytes()), BlobKind::Meta, &zone, &entry, &src, &ct).is_err(), "epoch");
        assert!(decrypt(&ZoneKey::generate(2), BlobKind::Meta, &zone, &entry, &src, &ct).is_err(), "key");
    }
}
