//! A device's copy of a zone. The current key's mailbox holds the whole log; mailboxes of earlier
//! keys only lead to the next one, so someone who was removed learns nothing more there.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sharezone_crypto::{DeviceKey, sealed};
use sharezone_proto::{ZoneId, ZoneRole, b64};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Error, Result,
    log::{Action, Card, Log, Op, OpId},
    mailbox::{MAX_MESSAGE, Mailbox},
};

/// Mailboxes to look into at most; someone in the zone could make up any number of keys.
const MAX_BOXES: usize = 32;

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Message {
    Ops { ops: Vec<Op> },
    /// In an earlier key's mailbox: a key op, sealed to the devices that are still here.
    Next { op: Op },
}

struct Channel {
    /// Counts up; the oldest goes when there are too many.
    nr: u64,
    key: Zeroizing<[u8; 32]>,
    mailbox: Mailbox,
    /// Ops that are in there.
    there: BTreeSet<OpId>,
}

pub struct Zone {
    pub server: String,
    pub key: DeviceKey,
    pub log: Log,
    channels: BTreeMap<String, Channel>,
    /// Where to write while no key is right (someone left, and a new key isn't made yet).
    last: Option<String>,
}

fn key_id(zone: &ZoneId, key: &[u8; 32]) -> String {
    hex::encode(Sha256::digest([b"sharezone/v2/key-id\0".as_slice(), zone.as_bytes(), key].concat()))
}

fn key_context(zone: &ZoneId, id: &str) -> Vec<u8> {
    [b"sharezone/v2/zone-key\0".as_slice(), zone.as_bytes(), id.as_bytes()].concat()
}

impl Zone {
    /// `phrase` is the public key of the creator's recovery phrase.
    pub fn create(server: &str, name: &str, device_name: &str, phrase: &str) -> Result<Zone> {
        let (id, key) = (Uuid::from_bytes(rand::random()), DeviceKey::generate());
        let (card, vouched) = Card::first(&id, phrase, &key, device_name)?;
        let log = Log::start(id, name, &key, card, vouched)?;
        let mut z = Self::new(server, key, log);
        z.renew_key()?;
        Ok(z)
    }

    pub(crate) fn new(server: &str, key: DeviceKey, log: Log) -> Zone {
        Zone { server: server.into(), key, log, channels: BTreeMap::new(), last: None }
    }

    /// The zone key in use, if this device has it.
    pub fn current(&self) -> Option<(String, Zeroizing<[u8; 32]>)> {
        let (_, id) = self.log.current_key()?;
        self.channels.get(&id).map(|c| (id, c.key.clone()))
    }

    /// Addresses of the mailboxes this device looks into.
    pub fn addresses(&self) -> BTreeSet<String> {
        self.channels.values().map(|c| c.mailbox.address()).collect()
    }

    pub(crate) fn learn(&mut self, key: [u8; 32]) -> String {
        let id = key_id(&self.log.zone, &key);
        if self.channels.contains_key(&id) {
            return id;
        }
        if self.channels.len() >= MAX_BOXES {
            let keep = [self.last.clone(), self.log.current_key().map(|(_, k)| k)];
            let old = self.channels.iter().filter(|(k, _)| !keep.iter().flatten().any(|x| x == *k)).min_by_key(|(_, c)| c.nr);
            if let Some(old) = old.map(|(k, _)| k.clone()) {
                self.channels.remove(&old);
            }
        }
        let nr = self.channels.values().map(|c| c.nr + 1).max().unwrap_or(0);
        let mailbox = Mailbox::new(&self.server, &key);
        self.channels.insert(id.clone(), Channel { nr, key: Zeroizing::new(key), mailbox, there: BTreeSet::new() });
        id
    }

    /// Take the key out of a key op, if there is one for this device and it's what it claims.
    fn unseal(&mut self, op: &Op) -> bool {
        let Some((id, sealed)) = op.key_op() else { return false };
        if self.channels.contains_key(&id) {
            return false;
        }
        let me = self.key.id();
        let key = sealed.get(&me).and_then(|s| b64::decode(s).ok()).and_then(|s| sealed::open(&self.key, &key_context(&self.log.zone, &id), &s).ok());
        let Some(key) = key.and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok()).filter(|k| key_id(&self.log.zone, k) == id) else { return false };
        self.learn(key);
        true
    }

    /// Make a new zone key for whoever is here now.
    pub fn renew_key(&mut self) -> Result<()> {
        let key: [u8; 32] = rand::random();
        let id = key_id(&self.log.zone, &key);
        let ctx = key_context(&self.log.zone, &id);
        let sealed = self.log.state().devices().into_iter().map(|d| Ok((d.clone(), b64::encode(&sealed::seal(&d, &ctx, &key)?)))).collect::<Result<_>>()?;
        self.log.act(&self.key, Action::Key { key: id, sealed })?;
        self.last = Some(self.learn(key));
        Ok(())
    }

    /// Hear what others did, tell what they don't know yet, and see to it that there is a key
    /// that fits. Safe to repeat and to interrupt.
    pub async fn sync(&mut self) -> Result<()> {
        // Reading may lead to further keys and so to further mailboxes.
        let mut read = BTreeSet::new();
        while let Some(id) = self.channels.keys().find(|k| !read.contains(*k)).cloned() {
            let c = self.channels.get_mut(&id).expect("found");
            let (messages, fresh) = c.mailbox.read::<Message>().await?;
            if fresh {
                c.there.clear();
            }
            let mut ops = vec![];
            for m in messages {
                match m {
                    Message::Ops { ops: o } => ops.extend(o),
                    Message::Next { op } => ops.push(op),
                }
            }
            c.there.extend(ops.iter().map(Op::id));
            for op in ops {
                self.unseal(&op);
                // One bad op doesn't spoil the others.
                let _ = self.log.add(op);
            }
            read.insert(id);
        }
        if self.current().is_none() && self.log.member_of(&self.key.id()).is_some() {
            self.renew_key()?;
        }
        if let Some((id, _)) = self.current() {
            self.last = Some(id);
        }
        self.tell().await
    }

    async fn tell(&mut self) -> Result<()> {
        if let Some(c) = self.last.as_ref().and_then(|l| self.channels.get_mut(l)) {
            let missing: Vec<(OpId, Op)> = self.log.ops().filter(|(id, _)| !c.there.contains(*id)).map(|(i, o)| (i.clone(), o.clone())).collect();
            let mut rest = missing.as_slice();
            while !rest.is_empty() {
                let mut size = 0;
                let n = rest.iter().take_while(|(_, o)| {
                    size += o.body.len() * 4 / 3 + 300;
                    size < MAX_MESSAGE
                });
                let (now, later) = rest.split_at(n.count().max(1));
                c.mailbox.put(&Message::Ops { ops: now.iter().map(|(_, o)| o.clone()).collect() }).await?;
                c.there.extend(now.iter().map(|(i, _)| i.clone()));
                rest = later;
            }
        }
        // Only now, so that whoever follows finds everything there. One step is enough, the next
        // mailbox leads on: those who were removed needn't see every later change.
        let Some((next, current)) = self.log.current_key().filter(|(_, k)| self.channels.contains_key(k)) else { return Ok(()) };
        let here = self.log.state().devices();
        let held: BTreeSet<String> = self.channels.keys().cloned().collect();
        for (id, c) in self.channels.iter_mut().filter(|(id, _)| **id != current) {
            let leads_on = c.there.iter().any(|op| *op == next || self.log.leads_on(op, id, &here).is_some_and(|k| held.contains(k)));
            if !leads_on {
                c.mailbox.put(&Message::Next { op: self.log.get(&next).expect("current").clone() }).await?;
                c.there.insert(next.clone());
            }
        }
        Ok(())
    }

    /// This person's ownership that reaches furthest: the one nearest to the creator's.
    fn ownership(&self) -> Result<OpId> {
        let (_, me) = self.log.member_of(&self.key.id()).ok_or(Error::NotAllowed)?;
        self.log.highest_ownership(&me.claims).ok_or(Error::NotAllowed)
    }

    pub fn promote(&mut self, member: &str) -> Result<OpId> {
        let under = self.ownership()?;
        self.log.act(&self.key, Action::Promote { under, member: member.into() })
    }

    pub fn remove(&mut self, member: &str) -> Result<OpId> {
        let under = self.ownership()?;
        self.log.act(&self.key, Action::Revoke { under, claims: self.log.claims_of(member) })
    }

    pub fn admit(&mut self, role: ZoneRole, card: Card, vouched: Vec<u8>) -> Result<OpId> {
        let under = self.ownership()?;
        self.log.act(&self.key, Action::Admit { under, role, card, vouched })
    }

    pub fn add_own_device(&mut self, card: Card) -> Result<OpId> {
        let (member, _) = self.log.member_of(&self.key.id()).ok_or(Error::NotAllowed)?;
        self.log.act(&self.key, Action::AddDevice { member, card })
    }
}
