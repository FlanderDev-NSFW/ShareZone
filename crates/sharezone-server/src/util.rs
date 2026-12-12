use ed25519_dalek::{Signature, VerifyingKey};
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult, bad};

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_millis() as i64
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

/// 32 random bytes, base64url — used for session and invite tokens.
pub fn random_token() -> String {
    sharezone_proto::b64::encode(&random_bytes::<32>())
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Parse a device id (hex Ed25519 public key) into raw bytes + verifying key.
pub fn parse_device_id(id: &str) -> AppResult<([u8; 32], VerifyingKey)> {
    if id.len() != 64 || id.chars().any(|c| !c.is_ascii_hexdigit() || c.is_ascii_uppercase()) {
        return Err(bad("device_id must be 64 lowercase hex chars"));
    }
    let mut raw = [0u8; 32];
    hex::decode_to_slice(id, &mut raw).map_err(|_| bad("device_id is not hex"))?;
    let key = VerifyingKey::from_bytes(&raw).map_err(|_| bad("device_id is not a valid Ed25519 key"))?;
    Ok((raw, key))
}

pub fn verify_sig(device_id: &str, msg: &[u8], sig: &[u8]) -> AppResult<()> {
    let (_, key) = parse_device_id(device_id)?;
    let sig = Signature::from_slice(sig).map_err(|_| bad("malformed signature"))?;
    key.verify_strict(msg, &sig)
        .map_err(|_| AppError::Forbidden("signature verification failed".into()))
}

pub fn check_name(field: &str, s: &str) -> AppResult<()> {
    let n = s.trim().chars().count();
    if n == 0 || n > sharezone_proto::limits::MAX_NAME_LEN {
        return Err(bad(format!("{field} must be 1..={} characters", sharezone_proto::limits::MAX_NAME_LEN)));
    }
    Ok(())
}

pub fn check_username(s: &str) -> AppResult<()> {
    let ok = (3..=32).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
    if !ok {
        return Err(bad("username must be 3-32 chars of a-z 0-9 . _ -"));
    }
    Ok(())
}
