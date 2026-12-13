//! Device certificates (DESIGN.md §5.1).
//!
//! A user's first device anchors the chain with a self-signed certificate; every later device is
//! certified by an already-trusted device of the same user. Clients pin each user's anchor on
//! first sight (TOFU) and remember every device they have verified, so a signer that is later
//! revoked (and no longer listed by the server) still vouches for certificates it issued.

use std::collections::{BTreeMap, BTreeSet};

use sharezone_proto::{DeviceCertificate, DeviceId, SignedCertificate, UserId};

use crate::{CryptoError, DeviceKey, Result, keys};

pub fn sign_certificate(signer: &DeviceKey, cert: DeviceCertificate) -> SignedCertificate {
    let signature = signer.sign(&cert.signing_bytes());
    SignedCertificate { cert, signer_device: signer.id(), signature }
}

/// Checks the signature only (not whether the signer is trusted).
pub fn verify_signature(sc: &SignedCertificate) -> Result<()> {
    keys::verify(&sc.signer_device, &sc.cert.signing_bytes(), &sc.signature)
}

/// Trust state for one user's devices, as a client remembers it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserTrust {
    /// The pinned first device (self-signed anchor).
    pub anchor: Option<DeviceId>,
    /// Every device verified so far (includes the anchor).
    pub trusted: BTreeSet<DeviceId>,
}

/// Verify a user's certificates against what this client already trusts and return the updated
/// trust state. Certificates for other users or with bad signatures are ignored; a device whose
/// chain can't be completed simply stays untrusted.
///
/// Fails if the server presents a different anchor than the pinned one, or (before a pin exists)
/// more than one self-signed anchor.
pub fn verify_user_devices(user_id: &UserId, certs: &[SignedCertificate], known: &UserTrust) -> Result<UserTrust> {
    let valid: BTreeMap<&str, &SignedCertificate> = certs
        .iter()
        .filter(|sc| sc.cert.user_id == *user_id && verify_signature(sc).is_ok())
        .map(|sc| (sc.cert.device_id.as_str(), sc))
        .collect();

    let mut out = known.clone();
    let anchors: Vec<&str> =
        valid.values().filter(|sc| sc.signer_device == sc.cert.device_id).map(|sc| sc.cert.device_id.as_str()).collect();
    match (&known.anchor, anchors.as_slice()) {
        (Some(pin), list) => {
            if list.iter().any(|a| a != pin) {
                return Err(CryptoError::Cert(format!("user {user_id} presented an anchor other than the pinned one")));
            }
        }
        (None, []) => {}
        (None, [one]) => {
            out.anchor = Some(one.to_string());
            out.trusted.insert(one.to_string());
        }
        (None, _) => return Err(CryptoError::Cert(format!("user {user_id} has several self-signed anchors"))),
    }
    if let Some(a) = &out.anchor {
        out.trusted.insert(a.clone());
    }

    // Grow the trusted set to a fixpoint: a cert counts once its signer is trusted.
    loop {
        let before = out.trusted.len();
        for (dev, sc) in &valid {
            if !out.trusted.contains(*dev) && out.trusted.contains(&sc.signer_device) {
                out.trusted.insert(dev.to_string());
            }
        }
        if out.trusted.len() == before {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn cert(signer: &DeviceKey, user: Uuid, dev: &DeviceKey) -> SignedCertificate {
        sign_certificate(signer, DeviceCertificate { user_id: user, device_id: dev.id(), name: "d".into(), created_at: 1 })
    }

    #[test]
    fn chain_from_anchor() {
        let user = Uuid::now_v7();
        let (a, b, c) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        // c is certified by b, b by a, a anchors itself; order shouldn't matter.
        let certs = vec![cert(&b, user, &c), cert(&a, user, &b), cert(&a, user, &a)];
        let t = verify_user_devices(&user, &certs, &UserTrust::default()).unwrap();
        assert_eq!(t.anchor.as_deref(), Some(a.id().as_str()));
        assert_eq!(t.trusted.len(), 3);
    }

    #[test]
    fn forged_or_foreign_certs_dont_count() {
        let user = Uuid::now_v7();
        let (a, b, evil) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let mut forged = cert(&a, user, &b);
        forged.signature[0] ^= 1;
        let other_user = cert(&a, Uuid::now_v7(), &evil);
        let certs = vec![cert(&a, user, &a), forged, other_user, cert(&evil, user, &DeviceKey::generate())];
        let t = verify_user_devices(&user, &certs, &UserTrust::default()).unwrap();
        assert_eq!(t.trusted, BTreeSet::from([a.id()]));
    }

    #[test]
    fn pin_enforced_and_revoked_signer_still_vouches() {
        let user = Uuid::now_v7();
        let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
        let t = verify_user_devices(&user, &[cert(&a, user, &a)], &UserTrust::default()).unwrap();
        // The server swaps in a new anchor: rejected.
        let m = DeviceKey::generate();
        assert!(verify_user_devices(&user, &[cert(&m, user, &m)], &t).is_err());
        // a is revoked and no longer listed, but b's cert (signed by a) still verifies.
        let t2 = verify_user_devices(&user, &[cert(&a, user, &b)], &t).unwrap();
        assert!(t2.trusted.contains(&b.id()));
    }

    #[test]
    fn two_anchors_without_pin_rejected() {
        let user = Uuid::now_v7();
        let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
        assert!(verify_user_devices(&user, &[cert(&a, user, &a), cert(&b, user, &b)], &UserTrust::default()).is_err());
    }
}
