//! Device-link confirmation code (DESIGN.md §5.1, step 2).
//!
//! The QR code carries the full device id and is the primary path. The 6-digit code is for
//! typing; it has only ~20 bits, so a malicious server could grind a key that matches it. Use
//! it to *confirm* a device the user can see, not as the sole proof of identity.

use sha2::{Digest, Sha256};

use crate::{Result, ctx, keys};

pub fn link_code(device_id: &str) -> Result<String> {
    let raw = keys::device_id_bytes(device_id)?;
    let h = Sha256::digest([ctx::LINK_CODE, &raw].concat());
    let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000;
    Ok(format!("{n:06}"))
}

/// 64-bit fingerprint, shown as `abcd-ef01-2345-6789`, for approving a device without
/// scanning its QR code (desktop, DESIGN.md §12.1). Grinding a key to match it costs ~2^64
/// tries, unlike the 6-digit code.
pub fn fingerprint(device_id: &str) -> Result<String> {
    let raw = keys::device_id_bytes(device_id)?;
    let h = Sha256::digest([ctx::LINK_FINGERPRINT, &raw].concat());
    let hex = hex::encode(&h[..8]);
    Ok(format!("{}-{}-{}-{}", &hex[0..4], &hex[4..8], &hex[8..12], &hex[12..16]))
}

/// Content of the QR code a pending device shows.
pub fn link_qr_payload(device_id: &str) -> String {
    format!("sharezone:link:{device_id}")
}

/// Parse a scanned QR payload back into a device id.
pub fn parse_link_qr(payload: &str) -> Option<String> {
    let id = payload.strip_prefix("sharezone:link:")?;
    keys::parse_device_id(id).ok().map(|_| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeviceKey;

    #[test]
    fn code_is_stable_and_six_digits() {
        let id = DeviceKey::generate().id();
        let c = link_code(&id).unwrap();
        assert_eq!(c.len(), 6);
        assert_eq!(c, link_code(&id).unwrap());
        assert_eq!(parse_link_qr(&link_qr_payload(&id)).as_deref(), Some(id.as_str()));
        assert_eq!(parse_link_qr("sharezone:link:nothex"), None);
        let f = fingerprint(&id).unwrap();
        assert_eq!(f.len(), 19);
        assert_eq!(f, fingerprint(&id).unwrap());
        assert_ne!(f, fingerprint(&DeviceKey::generate().id()).unwrap());
    }
}
