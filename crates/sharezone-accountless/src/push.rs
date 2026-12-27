//! The encryption of Web Push (RFC 8291, aes128gcm), for UnifiedPush endpoints such as ntfy's.
//! No VAPID: ntfy's UnifiedPush endpoints accept unauthenticated pushes to the random topic.

use aes_gcm::{Aes128Gcm, KeyInit, Nonce, aead::Aead};
use hkdf::Hkdf;
use p256::{
    PublicKey,
    ecdh::EphemeralSecret,
    elliptic_curve::{Generate, sec1::ToSec1Point},
};
use sha2::Sha256;
use sharezone_proto::b64;

const RECORD_SIZE: u32 = 4096;

/// Encrypt `plaintext` for a subscription (`ua_public` = uncompressed P-256 point, `auth` = 16-byte secret).
pub fn encrypt(ua_public: &[u8], auth: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, &'static str> {
    let ua = PublicKey::from_sec1_bytes(ua_public).map_err(|_| "invalid p256dh key")?;
    if auth.len() != 16 {
        return Err("auth secret must be 16 bytes");
    }
    if plaintext.len() + 1 + 16 > RECORD_SIZE as usize {
        return Err("push payload too large");
    }
    let secret = EphemeralSecret::generate();
    let as_public = secret.public_key().to_sec1_point(false);
    let shared = secret.diffie_hellman(&ua);

    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public.as_bytes());
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth), shared.raw_secret_bytes())
        .expand(&key_info, &mut ikm)
        .map_err(|_| "hkdf ikm")?;

    let salt = rand::random::<[u8; 16]>();
    let hk = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut cek = [0u8; 16];
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|_| "hkdf cek")?;
    let mut nonce = [0u8; 12];
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| "hkdf nonce")?;

    let mut padded = plaintext.to_vec();
    padded.push(0x02); // last-record delimiter
    let ct = Aes128Gcm::new_from_slice(&cek)
        .map_err(|_| "aes key")?
        .encrypt(Nonce::from_slice(&nonce), padded.as_slice())
        .map_err(|_| "aes-gcm encrypt")?;

    let mut out = Vec::with_capacity(16 + 4 + 1 + 65 + ct.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(as_public.as_bytes().len() as u8);
    out.extend_from_slice(as_public.as_bytes());
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Validate a subscription's keys as given by the client.
pub fn validate_keys(p256dh: &str, auth: &str) -> Result<(), &'static str> {
    let key = b64::decode(p256dh).map_err(|_| "p256dh is not base64url")?;
    if key.len() != 65 || PublicKey::from_sec1_bytes(&key).is_err() {
        return Err("p256dh must be an uncompressed P-256 public key");
    }
    if b64::decode(auth).map_err(|_| "auth is not base64url")?.len() != 16 {
        return Err("auth must be 16 bytes");
    }
    Ok(())
}

/// User-agent side decryption (RFC 8291), for tests. Panics on malformed input.
#[doc(hidden)]
pub fn decrypt(ua_secret: &p256::SecretKey, auth: &[u8], body: &[u8]) -> Vec<u8> {
    let salt = &body[..16];
    let idlen = body[20] as usize;
    let as_public = &body[21..21 + idlen];
    let ct = &body[21 + idlen..];
    let ua_public = ua_secret.public_key().to_sec1_point(false);
    let shared = p256::ecdh::diffie_hellman(
        ua_secret.to_nonzero_scalar(),
        PublicKey::from_sec1_bytes(as_public).unwrap().as_affine(),
    );
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public.as_bytes());
    key_info.extend_from_slice(as_public);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth), shared.raw_secret_bytes()).expand(&key_info, &mut ikm).unwrap();
    let hk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).unwrap();
    let mut nonce = [0u8; 12];
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).unwrap();
    let mut pt = Aes128Gcm::new_from_slice(&cek).unwrap().decrypt(Nonce::from_slice(&nonce), ct).unwrap();
    assert_eq!(pt.pop(), Some(2));
    pt
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::SecretKey;

    #[test]
    fn roundtrip() {
        let ua = SecretKey::generate();
        let ua_pub = ua.public_key().to_sec1_point(false);
        let auth = rand::random::<[u8; 16]>();
        let body = encrypt(ua_pub.as_bytes(), &auth, b"{\"t\":\"req\"}").unwrap();
        assert_eq!(decrypt(&ua, &auth, &body), b"{\"t\":\"req\"}");
        assert!(validate_keys(&b64::encode(ua_pub.as_bytes()), &b64::encode(&auth)).is_ok());
    }

    /// The example in RFC 8291, appendix A.
    #[test]
    fn the_example_of_the_standard() {
        let ua = SecretKey::from_slice(&b64::decode("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94").unwrap()).unwrap();
        let auth = b64::decode("BTBZMqHH6r4Tts7J_aSIgg").unwrap();
        let body = b64::decode("DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN").unwrap();
        assert_eq!(decrypt(&ua, &auth, &body), b"When I grow up, I want to be a watermelon");
    }
}
