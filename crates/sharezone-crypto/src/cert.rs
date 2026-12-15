//! Device certificates (DESIGN.md §5.1).
//!
//! A user's first device anchors the chain with a self-signed certificate; every later device is
//! certified by an already-trusted device of the same user. Clients pin each user's anchor on
//! first sight (TOFU) and remember every device they have verified, so a signer that is later
//! revoked (and no longer listed by the server) still vouches for certificates it issued.
//!
//! A user who lost every device starts a new chain, which clients that knew the old one only
//! trust after a confirmation (DESIGN.md §5.6).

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
    /// Every device verified so far under that anchor (includes it).
    pub trusted: BTreeSet<DeviceId>,
    /// Devices of earlier chains, from before the user lost all devices and started over. What
    /// they signed back then counts; they must not get keys or publish any more.
    pub history: BTreeSet<DeviceId>,
    /// The user started over, says the server: a chain this client's user hasn't confirmed yet.
    pub unconfirmed: Option<NewChain>,
}

/// A new self-signed first device of a user whose known devices are all gone (DESIGN.md §5.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChain {
    pub anchor: DeviceId,
    /// Anchors of chains that came and went without this client confirming them.
    pub skipped: BTreeSet<DeviceId>,
}

impl UserTrust {
    /// The person compared the new chain's fingerprint with the user: move the pin to it. The
    /// anchor is given so that a chain that changed meanwhile isn't confirmed by mistake.
    pub fn confirm(&mut self, anchor: &str) -> Result<()> {
        let new = self
            .unconfirmed
            .take_if(|n| n.anchor == anchor)
            .ok_or_else(|| CryptoError::Cert("there is no such new device to confirm (any more)".into()))?;
        self.history.append(&mut self.trusted);
        self.history.extend(new.skipped);
        self.trusted.insert(new.anchor.clone());
        self.anchor = Some(new.anchor);
        Ok(())
    }

    /// Was this device ever verified? Enough for signatures on old roster ops, nothing else.
    pub fn may_have_signed(&self, device: &str) -> bool {
        self.trusted.contains(device) || self.history.contains(device)
    }
}

/// Add every device to `set` whose certificate was signed by a device in it, except `not`.
fn grow(set: &mut BTreeSet<DeviceId>, valid: &BTreeMap<&str, (&SignedCertificate, bool)>, not: &BTreeSet<DeviceId>) {
    loop {
        let before = set.len();
        for (dev, (sc, _)) in valid {
            if !set.contains(*dev) && !not.contains(*dev) && set.contains(&sc.signer_device) {
                set.insert(dev.to_string());
            }
        }
        if set.len() == before {
            break;
        }
    }
}

/// Verify a user's certificates (each with whether the server lists the device as active)
/// against what this client already trusts, and return the updated trust state. Certificates for
/// other users or with bad signatures are ignored; a device whose chain can't be completed
/// simply stays untrusted.
///
/// An anchor other than the pinned one is never trusted here. If the pinned chain has no active
/// device left, it is returned as `unconfirmed`; otherwise, or if there is more than one living
/// new chain, the server contradicts itself and this fails.
pub fn verify_user_devices(user_id: &UserId, certs: &[(SignedCertificate, bool)], known: &UserTrust) -> Result<UserTrust> {
    let valid: BTreeMap<&str, (&SignedCertificate, bool)> = certs
        .iter()
        .filter(|(sc, _)| sc.cert.user_id == *user_id && verify_signature(sc).is_ok())
        .map(|(sc, active)| (sc.cert.device_id.as_str(), (sc, *active)))
        .collect();
    let alive = |set: &BTreeSet<DeviceId>| set.iter().any(|d| valid.get(d.as_str()).is_some_and(|(_, active)| *active));

    let mut out = known.clone();
    out.unconfirmed = None;
    let none = BTreeSet::new();
    grow(&mut out.trusted, &valid, &out.history);
    grow(&mut out.history, &valid, &out.trusted);

    // Chains this client doesn't know, each with all its devices.
    let (living, dead): (Vec<_>, Vec<_>) = valid
        .values()
        .filter(|(sc, _)| sc.signer_device == sc.cert.device_id && !out.may_have_signed(&sc.signer_device))
        .map(|(sc, _)| {
            let mut chain = BTreeSet::from([sc.signer_device.clone()]);
            grow(&mut chain, &valid, &none);
            (sc.signer_device.clone(), chain)
        })
        .partition(|(_, chain)| alive(chain));
    if living.len() > 1 {
        return Err(CryptoError::Cert(format!("user {user_id} has several self-signed anchors")));
    }

    let first_sight = known.anchor.is_none() && known.history.is_empty();
    match (first_sight, living.into_iter().next()) {
        // Trust on first use: the living chain, or the only one there ever was.
        (true, Some((anchor, chain))) => {
            out.anchor = Some(anchor);
            out.trusted = chain;
            out.history.extend(dead.into_iter().flat_map(|(_, c)| c));
        }
        (true, None) if dead.len() == 1 => {
            let (anchor, chain) = dead.into_iter().next().expect("one");
            out.anchor = Some(anchor);
            out.trusted = chain;
        }
        (true, None) => out.history.extend(dead.into_iter().flat_map(|(_, c)| c)),
        (false, Some(_)) if alive(&out.trusted) => {
            return Err(CryptoError::Cert(format!("user {user_id} presented an anchor other than the pinned one")));
        }
        (false, Some((anchor, _))) => out.unconfirmed = Some(NewChain { anchor, skipped: dead.into_iter().map(|(a, _)| a).collect() }),
        // Nobody uses these; they only matter once a living chain is confirmed.
        (false, None) => {}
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

    /// All listed devices active.
    fn check(user: &Uuid, certs: &[SignedCertificate], known: &UserTrust) -> Result<UserTrust> {
        let l: Vec<_> = certs.iter().map(|c| (c.clone(), true)).collect();
        verify_user_devices(user, &l, known)
    }

    #[test]
    fn chain_from_anchor() {
        let user = Uuid::now_v7();
        let (a, b, c) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        // c is certified by b, b by a, a anchors itself; order shouldn't matter.
        let certs = vec![cert(&b, user, &c), cert(&a, user, &b), cert(&a, user, &a)];
        let t = check(&user, &certs, &UserTrust::default()).unwrap();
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
        let t = check(&user, &certs, &UserTrust::default()).unwrap();
        assert_eq!(t.trusted, BTreeSet::from([a.id()]));
    }

    #[test]
    fn pin_enforced_and_revoked_signer_still_vouches() {
        let user = Uuid::now_v7();
        let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
        let t = check(&user, &[cert(&a, user, &a)], &UserTrust::default()).unwrap();
        // The server swaps in a new anchor: never trusted by itself, and next to a living a
        // not even offered for confirmation.
        let m = DeviceKey::generate();
        let swapped = check(&user, &[cert(&m, user, &m)], &t).unwrap();
        assert_eq!((&swapped.anchor, &swapped.trusted), (&t.anchor, &t.trusted));
        assert!(!swapped.may_have_signed(&m.id()) && swapped.unconfirmed.is_some());
        assert!(check(&user, &[cert(&a, user, &a), cert(&m, user, &m)], &t).is_err());
        // a is revoked and no longer listed, but b's cert (signed by a) still verifies.
        let t2 = check(&user, &[cert(&a, user, &b)], &t).unwrap();
        assert!(t2.trusted.contains(&b.id()));
    }

    #[test]
    fn two_anchors_without_pin_rejected() {
        let user = Uuid::now_v7();
        let (a, b) = (DeviceKey::generate(), DeviceKey::generate());
        assert!(check(&user, &[cert(&a, user, &a), cert(&b, user, &b)], &UserTrust::default()).is_err());
    }

    #[test]
    fn starting_over_needs_a_confirmation() {
        let user = Uuid::now_v7();
        let (a, b, c, d) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let known = check(&user, &[cert(&a, user, &a), cert(&a, user, &b)], &UserTrust::default()).unwrap();

        // Both devices revoked, c starts over and certifies d.
        let list = |old: bool| vec![(cert(&a, user, &a), old), (cert(&a, user, &b), old), (cert(&c, user, &c), true), (cert(&c, user, &d), true)];
        let t = verify_user_devices(&user, &list(false), &known).unwrap();
        assert_eq!((&t.anchor, &t.trusted), (&known.anchor, &known.trusted), "nothing changes by itself");
        assert_eq!(t.unconfirmed.as_ref().unwrap().anchor, c.id());
        assert!(!t.may_have_signed(&c.id()) && !t.may_have_signed(&d.id()));

        // While an old device is still in use, a second chain is the server's doing.
        assert!(verify_user_devices(&user, &list(true), &known).is_err());

        // Only the chain that was shown can be confirmed.
        let mut t2 = t.clone();
        assert!(t2.confirm(&d.id()).is_err());
        assert_eq!(t2, t);
        t2.confirm(&c.id()).unwrap();
        let t3 = verify_user_devices(&user, &list(false), &t2).unwrap();
        assert_eq!(t3.anchor, Some(c.id()));
        assert_eq!(t3.trusted, BTreeSet::from([c.id(), d.id()]));
        assert_eq!(t3.history, BTreeSet::from([a.id(), b.id()]));
        assert_eq!(t3.unconfirmed, None);

        // The server revives the old chain, even with a new device: history stays history.
        let e = DeviceKey::generate();
        let mut revived = list(true);
        revived.push((cert(&a, user, &e), true));
        let t4 = verify_user_devices(&user, &revived, &t3).unwrap();
        assert_eq!(t4.trusted, t3.trusted);
        assert!(!t4.trusted.contains(&e.id()));
    }

    #[test]
    fn newcomers_take_the_living_chain() {
        let user = Uuid::now_v7();
        let (a, b, c) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let l = vec![(cert(&a, user, &a), false), (cert(&b, user, &b), true)];
        let t = verify_user_devices(&user, &l, &UserTrust::default()).unwrap();
        assert_eq!((t.anchor.clone(), t.unconfirmed.clone()), (Some(b.id()), None));
        assert_eq!(t.history, BTreeSet::from([a.id()]));

        // Seen only dead chains: the next living one isn't a first sight any more.
        let l = vec![(cert(&a, user, &a), false), (cert(&b, user, &b), false)];
        let t = verify_user_devices(&user, &l, &UserTrust::default()).unwrap();
        assert_eq!((t.anchor.clone(), t.trusted.len(), t.history.len()), (None, 0, 2));
        let l = [l, vec![(cert(&c, user, &c), true)]].concat();
        assert_eq!(verify_user_devices(&user, &l, &t).unwrap().unconfirmed.unwrap().anchor, c.id());
    }

    #[test]
    fn skipped_chains_are_reported() {
        let user = Uuid::now_v7();
        let (a, b, c) = (DeviceKey::generate(), DeviceKey::generate(), DeviceKey::generate());
        let known = check(&user, &[cert(&a, user, &a)], &UserTrust::default()).unwrap();
        let mut l = vec![(cert(&a, user, &a), false), (cert(&b, user, &b), false)];
        // A dead chain this client never confirmed gets no say by itself.
        let t = verify_user_devices(&user, &l, &known).unwrap();
        assert_eq!(t, known);
        l.push((cert(&c, user, &c), true));
        let mut t = verify_user_devices(&user, &l, &known).unwrap();
        assert_eq!(t.unconfirmed.as_ref().unwrap().skipped, BTreeSet::from([b.id()]));
        t.confirm(&c.id()).unwrap();
        assert!(t.may_have_signed(&b.id()) && !t.trusted.contains(&b.id()));
    }
}
