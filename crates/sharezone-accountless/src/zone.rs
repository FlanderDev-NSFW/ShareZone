//! A device's copy of a zone. The current key's mailbox holds the whole log; mailboxes of earlier
//! keys only lead to the next one, so someone who was removed learns nothing more there.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sharezone_core::{EntryMeta, store::now_ms};
use sharezone_crypto::{DeviceKey, hash::Hash, sealed};
use sharezone_proto::{DeviceAddr, DeviceId, EntryId, ZoneId, ZoneRole, b64};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Error, Result,
    disk::ChannelState,
    log::{Action, Card, Log, Op, OpId, Settings},
    mailbox::{MAX_MESSAGE, Mailbox},
    notes::{Listing, MAX_LISTED_MS, Presence, Signed},
    server::Watch,
    wake::{Own, Push},
};

/// Files a device keeps track of at most, per device that shares them.
const MAX_FILES: usize = 5000;

/// Mailboxes to look into at most; someone in the zone could make up any number of keys.
const MAX_BOXES: usize = 32;

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Message {
    Ops { ops: Vec<Op> },
    /// In an earlier key's mailbox: a key op, sealed to the devices that are still here.
    Next { op: Op },
    /// Only ever in the current key's mailbox: someone who was removed may still read others.
    Notes {
        #[serde(default)]
        files: Vec<Signed<Listing>>,
        #[serde(default)]
        here: Vec<Signed<Presence>>,
    },
}

/// A note on disk.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kept {
    File(Signed<Listing>),
    Here(Signed<Presence>),
}

/// A file that someone in the zone shares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shared {
    pub device: DeviceId,
    pub member: OpId,
    pub entry: EntryId,
    pub meta: EntryMeta,
    pub preview: Option<String>,
    pub at: i64,
    pub until: i64,
}

/// What the user of this device is called, the same in every zone unless they want otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Me {
    pub name: String,
    pub device: String,
    /// The public key of their recovery phrase ([`crate::phrase`]).
    pub phrase: String,
}

/// Someone in the zone, as this device sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub member: OpId,
    pub name: String,
    /// Tells people with the same name apart; only set if there are any.
    pub mark: Option<String>,
    pub role: ZoneRole,
    pub devices: BTreeMap<DeviceId, String>,
    pub me: bool,
    /// Names of those who can remove them, without this device's user; see `can_remove`.
    pub removers: Vec<String>,
    /// This device's user can remove them.
    pub can_remove: bool,
}

impl Person {
    pub fn label(&self) -> String {
        match &self.mark {
            Some(m) => format!("{} #{m}", self.name),
            None => self.name.clone(),
        }
    }
}

struct Channel {
    /// Counts up; the oldest goes when there are too many.
    nr: u64,
    key: Zeroizing<[u8; 32]>,
    mailbox: Mailbox,
    /// Ops and notes that are in there.
    there: BTreeSet<String>,
    /// How often it was read since it was found empty or new.
    reads: u32,
    /// This device made the key.
    mine: bool,
}

pub struct Zone {
    pub server: String,
    pub key: DeviceKey,
    pub log: Log,
    channels: BTreeMap<String, Channel>,
    /// Where to write while no key is right (someone left, and a new key isn't made yet).
    last: Option<String>,
    files: BTreeMap<(DeviceId, EntryId), (Signed<Listing>, Listing)>,
    here: BTreeMap<DeviceId, (Signed<Presence>, Presence)>,
    pub(crate) push: Option<Own>,
}

fn key_id(zone: &ZoneId, key: &[u8; 32]) -> String {
    hex::encode(Sha256::digest([b"sharezone/v2/key-id\0".as_slice(), zone.as_bytes(), key].concat()))
}

fn key_context(zone: &ZoneId, id: &str) -> Vec<u8> {
    [b"sharezone/v2/zone-key\0".as_slice(), zone.as_bytes(), id.as_bytes()].concat()
}

impl Zone {
    pub fn create(server: &str, name: &str, me: &Me) -> Result<Zone> {
        let (id, key) = (Uuid::from_bytes(rand::random()), DeviceKey::generate());
        let (card, vouched) = Card::first(&id, &me.phrase, &key, &me.name, &me.device)?;
        let log = Log::start(id, name, &key, card, vouched)?;
        let mut z = Self::new(server, key, log);
        z.renew_key()?;
        Ok(z)
    }

    pub(crate) fn new(server: &str, key: DeviceKey, log: Log) -> Zone {
        Zone { server: server.into(), key, log, channels: BTreeMap::new(), last: None, files: BTreeMap::new(), here: BTreeMap::new(), push: None }
    }

    // For [`crate::disk`].

    pub(crate) fn last_key(&self) -> Option<String> {
        self.last.clone()
    }

    pub(crate) fn channel_states(&self) -> BTreeMap<String, ChannelState> {
        let state = |c: &Channel| {
            let (run, since) = c.mailbox.position();
            ChannelState { nr: c.nr, key: c.key.to_vec(), run, since, there: c.there.clone(), reads: c.reads, mine: c.mine }
        };
        self.channels.iter().map(|(id, c)| (id.clone(), state(c))).collect()
    }

    /// What each note is about, its id, and how to get its text.
    pub(crate) fn notes(&self) -> BTreeMap<String, (String, impl Fn() -> String + '_)> {
        let text = |n: Kept| serde_json::to_string(&n).expect("plain data");
        let files = self.files.iter().map(|((d, e), (s, _))| (format!("file {d} {e}"), (s.id(), Kept::File(s.clone()))));
        let here = self.here.iter().map(|(d, (s, _))| (format!("here {d}"), (s.id(), Kept::Here(s.clone()))));
        files.chain(here).map(|(about, (id, n))| (about, (id, move || text(n.clone())))).collect()
    }

    pub(crate) fn restore(server: &str, key: DeviceKey, log: Log, last: Option<String>, channels: BTreeMap<String, ChannelState>, notes: Vec<String>) -> Result<Zone> {
        let mut z = Self::new(server, key, log);
        for (id, s) in channels {
            let key: [u8; 32] = s.key.try_into().map_err(|_| Error::Invalid("stored zone key"))?;
            if z.learn(key) != id {
                return Err(Error::Invalid("stored zone key"));
            }
            let c = z.channels.get_mut(&id).expect("just learnt");
            c.mailbox.resume(s.run, s.since);
            (c.nr, c.there, c.reads, c.mine) = (s.nr, s.there, s.reads, s.mine);
        }
        z.last = last.filter(|l| z.channels.contains_key(l));
        for n in notes {
            match serde_json::from_str(&n).map_err(|_| Error::Invalid("stored note"))? {
                Kept::File(s) => z.hear_file(s),
                Kept::Here(s) => z.hear_presence(s),
            }
        }
        Ok(z)
    }

    /// Whether this device is still part of the zone, as far as it was told.
    pub fn is_in(&self) -> bool {
        let me = self.key.id();
        self.log.member_of(&me).is_some() && !self.log.shut_out(&me)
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

    pub(crate) fn watch(&self) -> Vec<Watch> {
        self.channels.values().map(|c| c.mailbox.watch()).collect()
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
        self.channels.insert(id.clone(), Channel { nr, key: Zeroizing::new(key), mailbox, there: BTreeSet::new(), reads: 0, mine: false });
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
        let id = self.learn(key);
        self.channels.get_mut(&id).expect("just learnt").mine = true;
        self.last = Some(id);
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
                c.reads = 0;
            }
            c.reads += 1;
            let (mut ops, mut notes) = (vec![], vec![]);
            for m in messages {
                match m {
                    Message::Ops { ops: o } => ops.extend(o),
                    Message::Next { op } => ops.push(op),
                    Message::Notes { files, here } => {
                        c.there.extend(files.iter().map(Signed::id).chain(here.iter().map(Signed::id)));
                        notes.push((files, here));
                    }
                }
            }
            c.there.extend(ops.iter().map(Op::id));
            for (files, here) in notes {
                files.into_iter().for_each(|f| self.hear_file(f));
                here.into_iter().for_each(|h| self.hear_presence(h));
            }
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
        self.tell_notes().await?;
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

    /// Put notes into the current mailbox that aren't there. Those of others at once if this
    /// device made the key, so that someone new sees everything right away; otherwise only if
    /// they are still missing the next time, or everyone would do it.
    async fn tell_notes(&mut self) -> Result<()> {
        let now = now_ms();
        self.files.retain(|_, (_, l)| l.until > now);
        let Some((current, _)) = self.current() else { return Ok(()) };
        let (me, sharers, devices) = (self.key.id(), self.sharers(), self.log.state().devices());
        let c = self.channels.get_mut(&current).expect("has the key");
        let due = |author: &str| author == me || c.mine || c.reads > 1;
        let mut files: Vec<Signed<Listing>> = self.files.values().map(|(s, _)| s).filter(|s| sharers.contains_key(&s.author) && due(&s.author) && !c.there.contains(&s.id())).cloned().collect();
        let mut here: Vec<Signed<Presence>> = self.here.values().map(|(s, _)| s).filter(|s| devices.contains(&s.author) && due(&s.author) && !c.there.contains(&s.id())).cloned().collect();
        while !files.is_empty() || !here.is_empty() {
            let mut size = here.iter().map(Signed::size).sum::<usize>();
            let n = files.iter().take_while(|f| {
                size += f.size();
                size < MAX_MESSAGE
            });
            let rest = files.split_off(n.count());
            let ids: Vec<String> = files.iter().map(Signed::id).chain(here.iter().map(Signed::id)).collect();
            c.mailbox.put(&Message::Notes { files, here }).await?;
            c.there.extend(ids);
            (files, here) = (rest, vec![]);
        }
        Ok(())
    }

    /// Later ones replace earlier ones; from whom they count is decided when they're used, since
    /// the log may still change.
    fn hear_file(&mut self, s: Signed<Listing>) {
        let Some(l) = s.check(&self.log.zone) else { return };
        let at = (s.author.clone(), l.entry);
        let known = self.files.get(&at);
        let now = now_ms();
        if l.until <= now || l.until > now + MAX_LISTED_MS || known.is_some_and(|(_, k)| k.seq >= l.seq) {
            return;
        }
        let all = (s.author.clone(), EntryId::nil())..=(s.author.clone(), EntryId::max());
        if known.is_some() || self.files.range(all).count() < MAX_FILES {
            self.files.insert(at, (s, l));
        }
    }

    fn hear_presence(&mut self, s: Signed<Presence>) {
        let Some(p) = s.check(&self.log.zone) else { return };
        if self.here.get(&s.author).is_none_or(|(_, k)| p.seq > k.seq) {
            self.here.insert(s.author.clone(), (s, p));
        }
    }

    /// Devices that may share files, and whose they are.
    fn sharers(&self) -> BTreeMap<DeviceId, OpId> {
        let st = self.log.state();
        let may = st.members.into_iter().filter(|(_, m)| m.role >= ZoneRole::Member);
        may.flat_map(|(id, m)| m.devices.into_keys().map(move |d| (d, id.clone()))).collect()
    }

    /// What is shared in the zone now, newest first.
    pub fn files(&self) -> Vec<Shared> {
        let (now, sharers) = (now_ms(), self.sharers());
        let mut v: Vec<Shared> = self
            .files
            .iter()
            .filter(|(_, (_, l))| l.until > now)
            .filter_map(|((device, entry), (_, l))| {
                let (member, meta) = (sharers.get(device)?.clone(), l.file.clone()?);
                let preview = l.preview.clone().filter(|p| p.len() == 64);
                Some(Shared { device: device.clone(), member, entry: *entry, meta, preview, at: l.at, until: l.until })
            })
            .collect();
        v.sort_by(|a, b| (b.at, &b.entry).cmp(&(a.at, &a.entry)));
        v
    }

    fn next_seq(&self) -> i64 {
        let me = self.key.id();
        let last = self.files.iter().filter(|((d, _), _)| *d == me).map(|(_, (_, l))| l.seq).chain(self.here.get(&me).map(|(_, p)| p.seq)).max();
        now_ms().max(last.unwrap_or(0) + 1)
    }

    /// List a file. The others hear of it with the next [`Zone::sync`].
    pub fn share(&mut self, meta: EntryMeta, until: i64) -> Result<EntryId> {
        self.share_with_preview(meta, until, None)
    }

    /// `preview`: its BLAKE3 hash.
    pub fn share_with_preview(&mut self, meta: EntryMeta, until: i64, preview: Option<Hash>) -> Result<EntryId> {
        self.share_as(Uuid::from_bytes(rand::random()), meta, until, preview)
    }

    /// Under an id of one's own; doing it again replaces the listing.
    pub fn share_as(&mut self, entry: EntryId, meta: EntryMeta, until: i64, preview: Option<Hash>) -> Result<EntryId> {
        if !self.sharers().contains_key(&self.key.id()) {
            return Err(Error::NotAllowed);
        }
        self.list(Listing { entry, seq: self.next_seq(), at: now_ms(), until, file: Some(meta), preview: preview.map(hex::encode) });
        if self.files.contains_key(&(self.key.id(), entry)) { Ok(entry) } else { Err(Error::Invalid("listing")) }
    }

    pub fn unshare(&mut self, entry: &EntryId) {
        if let Some((_, l)) = self.files.get(&(self.key.id(), *entry)) {
            let l = Listing { seq: self.next_seq(), file: None, preview: None, ..l.clone() };
            self.list(l);
        }
    }

    fn list(&mut self, l: Listing) {
        let s = Signed::new(&self.key, &self.log.zone, &l);
        self.hear_file(s);
    }

    /// Say how this device can be reached; `None`: not any more.
    pub fn set_presence(&mut self, transport: Option<(String, DeviceAddr)>) {
        let (transport, addr) = transport.unwrap_or((String::new(), DeviceAddr { relay_url: None, direct_addrs: vec![], updated_at: 0 }));
        let p = Presence { seq: self.next_seq(), transport, addr, push: self.push.as_ref().map(|p| p.push.clone()) };
        let s = Signed::new(&self.key, &self.log.zone, &p);
        self.hear_presence(s);
    }

    /// Where a device of the zone was last, unless it has said goodbye.
    pub fn presence(&self, device: &str) -> Option<&Presence> {
        self.here.get(device).map(|(_, p)| p).filter(|p| !p.transport.is_empty())
    }

    /// Where a device of the zone can be woken.
    pub fn push_of(&self, device: &str) -> Option<&Push> {
        self.here.get(device)?.1.push.as_ref()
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
        let m = self.log.state().members.remove(member).ok_or(Error::NotAllowed)?;
        let claims = self.log.revocable(&under, &m).ok_or(Error::NotAllowed)?;
        self.log.act(&self.key, Action::Revoke { under, claims })
    }

    /// Owner, or no owner any more; the zone log has several ways for that.
    pub fn set_role(&mut self, member: &str, role: ZoneRole) -> Result<()> {
        if role == ZoneRole::Owner {
            return self.promote(member).map(|_| ());
        }
        let claims = self.log.state().members.get(member).ok_or(Error::NotAllowed)?.claims.clone();
        let owned = self.log.ownerships(&claims);
        if !owned.is_empty() {
            // They would be out of the zone altogether.
            if owned == claims {
                return Err(Error::NotAllowed);
            }
            let under = self.ownership()?;
            self.log.act(&self.key, Action::Revoke { under, claims: owned })?;
        }
        let under = self.ownership()?;
        self.log.act(&self.key, Action::SetRole { under, member: member.into(), role }).map(|_| ())
    }

    /// Leave the zone, with all of this person's devices; their files are no longer listed then.
    /// The others hear of it with the next [`Zone::sync`].
    pub fn leave(&mut self) -> Result<()> {
        while let Some((_, me)) = self.log.member_of(&self.key.id()) {
            let claim = me.claims.first().ok_or(Error::NotAllowed)?.clone();
            self.log.act(&self.key, Action::Revoke { under: claim.clone(), claims: BTreeSet::from([claim]) })?;
        }
        Ok(())
    }

    /// Take one of this person's own devices out of the zone.
    pub fn remove_device(&mut self, device: &str) -> Result<OpId> {
        let (member, _) = self.log.member_of(&self.key.id()).ok_or(Error::NotAllowed)?;
        self.log.act(&self.key, Action::RemoveDevice { member, device: device.into() })
    }

    pub fn change_settings(&mut self, f: impl FnOnce(&mut Settings)) -> Result<()> {
        let mut settings = self.log.settings();
        f(&mut settings);
        let under = self.ownership()?;
        self.log.act(&self.key, Action::Settings { under, settings }).map(|_| ())
    }

    /// Everyone in the zone: this device's user first, then owners, then by name.
    pub fn people(&self) -> Vec<Person> {
        let st = self.log.state();
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        let me = st.members.iter().find(|(_, m)| m.devices.contains_key(&self.key.id())).map(|(id, _)| id);
        let mut all: Vec<Person> = st
            .members
            .iter()
            .map(|(id, m)| {
                let removers = self.log.removers(id);
                let others = removers.iter().filter(|r| Some(*r) != me);
                Person {
                    member: id.clone(),
                    name: m.name.clone(),
                    mark: (st.members.values().filter(|o| same(&o.name, &m.name)).count() > 1).then(|| m.person[..6].to_string()),
                    role: m.role,
                    devices: m.devices.clone(),
                    me: Some(id) == me,
                    can_remove: me.is_some_and(|me| removers.contains(me)),
                    removers: others.filter_map(|r| Some(st.members.get(r)?.name.clone())).collect(),
                }
            })
            .collect();
        all.sort_by_key(|p| (!p.me, p.role != ZoneRole::Owner, p.name.to_lowercase(), p.mark.clone()));
        all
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
