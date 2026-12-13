//! Zone roster (DESIGN.md §5.2): an append-only log of owner-signed, hash-chained operations.
//! The server stores it but can't forge it; every client replays and verifies it with the same
//! rules the server enforces, and trusts a peer only if the verified roster admits it.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};
use sharezone_proto::{DeviceId, RosterOp, SignedRosterOp, UserId, ZoneId, ZoneRole, roster_signing_bytes};

use crate::{CryptoError, DeviceKey, Result, keys};

/// Hex SHA-256 of an op's signing bytes: the next op's `prev_hash`.
pub fn op_hash(zone: &ZoneId, seq: u64, prev_hash: &str, op: &RosterOp) -> String {
    hex::encode(Sha256::digest(roster_signing_bytes(zone, seq, prev_hash, op)))
}

pub fn sign_op(key: &DeviceKey, zone: &ZoneId, seq: u64, prev_hash: &str, op: RosterOp) -> SignedRosterOp {
    let signature = key.sign(&roster_signing_bytes(zone, seq, prev_hash, &op));
    SignedRosterOp { seq, prev_hash: prev_hash.to_string(), op, signer_device: key.id(), signature }
}

/// Zone membership as established by a verified roster log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roster {
    pub zone_id: ZoneId,
    pub members: BTreeMap<UserId, ZoneRole>,
    /// Devices explicitly admitted (`AddDevice`) or excluded (`RemoveDevice`); the latest op wins.
    pub device_overrides: BTreeMap<DeviceId, bool>,
    /// Seq of the last applied op (`None` before genesis).
    pub head_seq: Option<u64>,
    /// Hash of the last applied op (empty before genesis).
    pub head_hash: String,
}

impl Roster {
    pub fn new(zone_id: ZoneId) -> Self {
        Self { zone_id, members: BTreeMap::new(), device_overrides: BTreeMap::new(), head_seq: None, head_hash: String::new() }
    }

    /// Verify a full log from genesis. `signer_user` maps a device id to its user, and must only
    /// answer for devices whose certificate chain this client has verified.
    pub fn from_log(zone_id: ZoneId, ops: &[SignedRosterOp], signer_user: impl Fn(&str) -> Option<UserId>) -> Result<Self> {
        let mut r = Self::new(zone_id);
        for op in ops {
            r.apply(op, &signer_user)?;
        }
        Ok(r)
    }

    /// Seq and prev_hash for the next op.
    pub fn next_position(&self) -> (u64, String) {
        (self.head_seq.map_or(0, |s| s + 1), self.head_hash.clone())
    }

    pub fn role(&self, user: &UserId) -> Option<ZoneRole> {
        self.members.get(user).copied()
    }

    fn owners(&self) -> usize {
        self.members.values().filter(|r| **r == ZoneRole::Owner).count()
    }

    /// Is this (certified) device of `user` part of the zone? Members' devices are in unless an
    /// owner removed them. Zones with auto-join off additionally need an `AddDevice`, but that
    /// flag is a server setting, so a client can only hold devices to the roster's own record.
    pub fn admits_device(&self, user: &UserId, device: &str) -> bool {
        self.members.contains_key(user) && self.device_overrides.get(device).copied().unwrap_or(true)
    }

    /// Verify and apply one op.
    pub fn apply(&mut self, s: &SignedRosterOp, signer_user: impl Fn(&str) -> Option<UserId>) -> Result<()> {
        let err = |m: String| CryptoError::Roster(format!("op {}: {m}", s.seq));
        let (seq, prev) = self.next_position();
        if s.seq != seq {
            return Err(err(format!("expected seq {seq}")));
        }
        if s.prev_hash != prev {
            return Err(err("prev_hash does not match the chain".into()));
        }
        keys::verify(&s.signer_device, &roster_signing_bytes(&self.zone_id, s.seq, &s.prev_hash, &s.op), &s.signature)
            .map_err(|_| err("bad signature".into()))?;
        let signer = signer_user(&s.signer_device).ok_or_else(|| err("signer device is not certified".into()))?;

        if seq == 0 {
            if s.op != (RosterOp::AddMember { user_id: signer, role: ZoneRole::Owner }) {
                return Err(err("genesis must add the signing user as owner".into()));
            }
        } else if self.role(&signer) != Some(ZoneRole::Owner) {
            return Err(err("signer is not an owner".into()));
        }

        match &s.op {
            RosterOp::AddMember { user_id, role } => {
                if self.members.contains_key(user_id) {
                    return Err(err("user is already a member".into()));
                }
                self.members.insert(*user_id, *role);
            }
            RosterOp::RemoveMember { user_id } => {
                let role = self.role(user_id).ok_or_else(|| err("not a member".into()))?;
                if role == ZoneRole::Owner && self.owners() <= 1 {
                    return Err(err("cannot remove the last owner".into()));
                }
                self.members.remove(user_id);
            }
            RosterOp::SetRole { user_id, role } => {
                let old = self.role(user_id).ok_or_else(|| err("not a member".into()))?;
                if old == ZoneRole::Owner && *role != ZoneRole::Owner && self.owners() <= 1 {
                    return Err(err("cannot demote the last owner".into()));
                }
                self.members.insert(*user_id, *role);
            }
            RosterOp::AddDevice { device_id } => {
                keys::parse_device_id(device_id).map_err(|_| err("bad device id".into()))?;
                self.device_overrides.insert(device_id.clone(), true);
            }
            RosterOp::RemoveDevice { device_id } => {
                keys::parse_device_id(device_id).map_err(|_| err("bad device id".into()))?;
                self.device_overrides.insert(device_id.clone(), false);
            }
        }
        self.head_seq = Some(s.seq);
        self.head_hash = op_hash(&self.zone_id, s.seq, &s.prev_hash, &s.op);
        Ok(())
    }

    /// Devices that this roster removed (used to decide whether a key rotation is due).
    pub fn removed_devices(&self) -> BTreeSet<&str> {
        self.device_overrides.iter().filter(|(_, ok)| !**ok).map(|(d, _)| d.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    struct World {
        zone: ZoneId,
        alice: (UserId, DeviceKey),
        bob: (UserId, DeviceKey),
    }

    impl World {
        fn new() -> Self {
            Self {
                zone: Uuid::now_v7(),
                alice: (Uuid::now_v7(), DeviceKey::generate()),
                bob: (Uuid::now_v7(), DeviceKey::generate()),
            }
        }
        fn users(&self) -> impl Fn(&str) -> Option<UserId> + '_ {
            move |d| {
                if d == self.alice.1.id() {
                    Some(self.alice.0)
                } else if d == self.bob.1.id() {
                    Some(self.bob.0)
                } else {
                    None
                }
            }
        }
        fn push(&self, log: &mut Vec<SignedRosterOp>, signer: &DeviceKey, op: RosterOp) {
            let r = Roster::from_log(self.zone, log, self.users()).unwrap();
            let (seq, prev) = r.next_position();
            log.push(sign_op(signer, &self.zone, seq, &prev, op));
        }
    }

    #[test]
    fn valid_log_and_matches_server_hash() {
        let w = World::new();
        let mut log = vec![];
        w.push(&mut log, &w.alice.1, RosterOp::AddMember { user_id: w.alice.0, role: ZoneRole::Owner });
        w.push(&mut log, &w.alice.1, RosterOp::AddMember { user_id: w.bob.0, role: ZoneRole::Member });
        w.push(&mut log, &w.alice.1, RosterOp::RemoveDevice { device_id: w.bob.1.id() });
        let r = Roster::from_log(w.zone, &log, w.users()).unwrap();
        assert_eq!(r.role(&w.bob.0), Some(ZoneRole::Member));
        assert!(!r.admits_device(&w.bob.0, &w.bob.1.id()));
        assert!(r.admits_device(&w.alice.0, &w.alice.1.id()));
        assert_eq!(r.head_seq, Some(2));
        // prev_hash convention: hex SHA-256 of the previous op's signing bytes (what the server checks).
        assert_eq!(log[1].prev_hash, hex::encode(Sha256::digest(roster_signing_bytes(&w.zone, 0, "", &log[0].op))));
    }

    #[test]
    fn rejects_forgery_reorder_and_non_owner() {
        let w = World::new();
        let mut log = vec![];
        w.push(&mut log, &w.alice.1, RosterOp::AddMember { user_id: w.alice.0, role: ZoneRole::Owner });
        w.push(&mut log, &w.alice.1, RosterOp::AddMember { user_id: w.bob.0, role: ZoneRole::Member });

        let mut tampered = log.clone();
        tampered[1].op = RosterOp::AddMember { user_id: w.bob.0, role: ZoneRole::Owner };
        assert!(Roster::from_log(w.zone, &tampered, w.users()).is_err(), "changed op breaks the signature");

        assert!(Roster::from_log(w.zone, &[log[1].clone()], w.users()).is_err(), "missing genesis");

        let mut by_member = log.clone();
        w.push(&mut by_member, &w.bob.1, RosterOp::SetRole { user_id: w.bob.0, role: ZoneRole::Owner });
        // push() builds the op without checking; verification must catch it.
        assert!(Roster::from_log(w.zone, &by_member, w.users()).is_err(), "member can't sign ops");

        let unknown = DeviceKey::generate();
        let mut genesis_by_stranger = vec![sign_op(&unknown, &w.zone, 0, "", RosterOp::AddMember { user_id: w.alice.0, role: ZoneRole::Owner })];
        assert!(Roster::from_log(w.zone, &genesis_by_stranger, w.users()).is_err(), "uncertified signer");
        genesis_by_stranger[0] = sign_op(&w.bob.1, &w.zone, 0, "", RosterOp::AddMember { user_id: w.alice.0, role: ZoneRole::Owner });
        assert!(Roster::from_log(w.zone, &genesis_by_stranger, w.users()).is_err(), "genesis must add its signer");

        let other_zone = Roster::from_log(Uuid::now_v7(), &log, w.users());
        assert!(other_zone.is_err(), "ops are bound to their zone");
    }

    #[test]
    fn last_owner_protected() {
        let w = World::new();
        let mut log = vec![];
        w.push(&mut log, &w.alice.1, RosterOp::AddMember { user_id: w.alice.0, role: ZoneRole::Owner });
        let mut demote = log.clone();
        w.push(&mut demote, &w.alice.1, RosterOp::SetRole { user_id: w.alice.0, role: ZoneRole::Member });
        assert!(Roster::from_log(w.zone, &demote, w.users()).is_err());
    }
}
