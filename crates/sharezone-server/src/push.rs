//! Web Push (RFC 8291, aes128gcm) wake-ups to UnifiedPush endpoints (ntfy).
//! No VAPID: ntfy's UnifiedPush endpoints accept unauthenticated pushes to the random topic.

use aes_gcm::{Aes128Gcm, KeyInit, Nonce, aead::Aead};
use anyhow::anyhow;
use hkdf::Hkdf;
use p256::{PublicKey, ecdh::EphemeralSecret, elliptic_curve::sec1::ToEncodedPoint};
use sha2::Sha256;
use sharezone_proto::b64;

#[cfg(feature = "standalone")]
pub use wake::wake;

const RECORD_SIZE: u32 = 4096;

/// Encrypt `plaintext` for a subscription (`ua_public` = uncompressed P-256 point, `auth` = 16-byte secret).
pub fn encrypt(ua_public: &[u8], auth: &[u8], plaintext: &[u8]) -> anyhow::Result<Vec<u8>> {
    let ua = PublicKey::from_sec1_bytes(ua_public).map_err(|_| anyhow!("invalid p256dh key"))?;
    if auth.len() != 16 {
        anyhow::bail!("auth secret must be 16 bytes");
    }
    if plaintext.len() + 1 + 16 > RECORD_SIZE as usize {
        anyhow::bail!("push payload too large");
    }
    let secret = EphemeralSecret::random(&mut rand::rngs::OsRng);
    let as_public = secret.public_key().to_encoded_point(false);
    let shared = secret.diffie_hellman(&ua);

    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public.as_bytes());
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth), shared.raw_secret_bytes())
        .expand(&key_info, &mut ikm)
        .map_err(|_| anyhow!("hkdf ikm"))?;

    let salt = rand::random::<[u8; 16]>();
    let hk = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut cek = [0u8; 16];
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|_| anyhow!("hkdf cek"))?;
    let mut nonce = [0u8; 12];
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| anyhow!("hkdf nonce"))?;

    let mut padded = plaintext.to_vec();
    padded.push(0x02); // last-record delimiter
    let ct = Aes128Gcm::new_from_slice(&cek)
        .map_err(|_| anyhow!("aes key"))?
        .encrypt(Nonce::from_slice(&nonce), padded.as_slice())
        .map_err(|_| anyhow!("aes-gcm encrypt"))?;

    let mut out = Vec::with_capacity(16 + 4 + 1 + 65 + ct.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(as_public.as_bytes().len() as u8);
    out.extend_from_slice(as_public.as_bytes());
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Apply the first matching prefix rewrite (public push URL -> internal Docker URL).
pub fn rewrite(rules: &[(String, String)], url: &str) -> String {
    for (from, to) in rules {
        if let Some(rest) = url.strip_prefix(from.as_str()) {
            return format!("{to}{rest}");
        }
    }
    url.to_string()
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

#[cfg(feature = "standalone")]
mod wake {
    use anyhow::{Context, anyhow};
    use rusqlite::OptionalExtension;
    use sharezone_proto::{PushPayload, b64};

    use super::{encrypt, rewrite};
    use crate::AppState;

    /// Send a wake-up to a device. Returns Ok(true) if the push service accepted it.
    /// Never logs the endpoint URL (it is a capability).
    pub async fn wake(st: &AppState, device_id: &str, payload: &PushPayload) -> anyhow::Result<bool> {
        let dev = device_id.to_string();
        let ep = st
            .db
            .call(move |c| {
                Ok(c.query_row("SELECT url, p256dh, auth FROM push_endpoints WHERE device_id = ?1", [&dev], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })
                .optional()?)
            })
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let Some((url, p256dh, auth)) = ep else {
            return Ok(false);
        };
        let body = encrypt(&b64::decode(&p256dh)?, &b64::decode(&auth)?, &serde_json::to_vec(payload)?)
            .context("encrypting push")?;
        let target = rewrite(&st.cfg.push_rewrites, &url);
        let started = std::time::Instant::now();
        let resp = st
            .http
            .post(&target)
            .header("TTL", "60")
            .header("Urgency", "high")
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .body(body)
            .send()
            .await;
        let dev_short = &device_id[..8.min(device_id.len())];
        match resp {
            Ok(r) if r.status().is_success() => {
                tracing::debug!(device = dev_short, ms = started.elapsed().as_millis() as u64, "push sent");
                Ok(true)
            }
            Ok(r) if r.status() == 404 || r.status() == 410 => {
                tracing::info!(device = dev_short, status = %r.status(), "push endpoint gone, removing");
                let dev = device_id.to_string();
                st.db
                    .call(move |c| Ok(c.execute("DELETE FROM push_endpoints WHERE device_id = ?1", [&dev])?))
                    .await
                    .map_err(|e| anyhow!("{e}"))?;
                Ok(false)
            }
            Ok(r) => {
                tracing::warn!(device = dev_short, status = %r.status(), "push rejected");
                Ok(false)
            }
            Err(e) => {
                tracing::warn!(device = dev_short, "push failed: {}", e.without_url());
                Ok(false)
            }
        }
    }
}

/// User-agent side decryption (RFC 8291), for tests. Panics on malformed input.
#[doc(hidden)]
pub fn decrypt(ua_secret: &p256::SecretKey, auth: &[u8], body: &[u8]) -> Vec<u8> {
    let salt = &body[..16];
    let idlen = body[20] as usize;
    let as_public = &body[21..21 + idlen];
    let ct = &body[21 + idlen..];
    let ua_public = ua_secret.public_key().to_encoded_point(false);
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
        let ua = SecretKey::random(&mut rand::rngs::OsRng);
        let ua_pub = ua.public_key().to_encoded_point(false);
        let auth = rand::random::<[u8; 16]>();
        let body = encrypt(ua_pub.as_bytes(), &auth, b"{\"t\":\"req\"}").unwrap();
        assert_eq!(decrypt(&ua, &auth, &body), b"{\"t\":\"req\"}");
        assert!(validate_keys(&b64::encode(ua_pub.as_bytes()), &b64::encode(&auth)).is_ok());
    }

    #[test]
    fn rewrites() {
        let rules = vec![("https://push.example.com".to_string(), "http://ntfy:80".to_string())];
        assert_eq!(rewrite(&rules, "https://push.example.com/upABC?up=1"), "http://ntfy:80/upABC?up=1");
        assert_eq!(rewrite(&rules, "https://other.example/x"), "https://other.example/x");
    }
}
