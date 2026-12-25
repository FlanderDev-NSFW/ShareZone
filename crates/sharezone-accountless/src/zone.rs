//! A device's copy of a zone. The current key's mailbox holds the whole log; mailboxes of earlier
//! keys only lead to the next one, so someone who was removed learns nothing more there.
//!
//! Anyone who has a key can also fill its mailbox. For that there's a mailbox for every two
//! devices, which nobody else can find: there, one can still be told the next key.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sharezone_core::{EntryMeta, store::now_ms};
use sharezone_crypto::{DeviceKey, hash::Hash, sealed};
use sharezone_proto::{DeviceAddr, DeviceId, EntryId, ZoneId, ZoneRole, b64, mailbox::Watch};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Error, Result,
    disk::ChannelState,
    log::{Action, Card, Log, MAX_NAME, Op, OpId, PersonId, Settings, VERSION, Words},
    mailbox::{MAX_MESSAGE, Mailbox, client},
    notes::{Listing, MAX_LISTED_MS, Presence, Signed},
    wake::{Own, Push},
};

/// Files a device keeps track of at most, per device that shares them.
const MAX_FILES: usize = 5000;

/// Mailboxes to look into at most; someone in the zone could make up any number of keys.
const MAX_BOXES: usize = 32;
/// As many as the server lets one connection watch.
const MAX_WATCHED: usize = 64;
/// A key this old may be replaced to get an empty mailbox. Not sooner, or someone who fills
/// one after the other would keep everybody busy.
const FULL_AFTER: i64 = 3_600_000;
/// If a zone needs more than this, an empty mailbox would soon be full again.
const MAX_WEIGHT: usize = 4 << 20;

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
    /// Between two devices: "I can't open the key with this id that I was given", and the answer.
    Stuck { key: String },
    Key {
        #[serde(with = "b64")]
        key: Vec<u8>,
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

/// Recovery words that another device of this person made. Were they really the user's?
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWords {
    pub key: PersonId,
    /// The devices that made them, by name.
    pub made_on: String,
    /// The words' public key, if this device was told.
    pub phrase: Option<String>,
}

/// The mailboxes between two devices that are worth a look.
enum Look {
    /// Nobody said which.
    All,
    In(BTreeSet<String>),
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
    /// Since when it's known here.
    at: i64,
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
    http: reqwest::Client,
    pairs: BTreeMap<DeviceId, Mailbox>,
    look: Look,
    /// Told to a device in the mailbox between the two, since the program started.
    told: BTreeSet<(DeviceId, String)>,
    /// Keys that this device was given, but can't open.
    stuck: BTreeSet<String>,
    /// The presence this program made last: number and transport key.
    said: Option<(i64, String)>,
    /// Another program spoke as this device after that: its transport key, whether it was heard
    /// before [`Zone::set_presence`] answered it, and whether it was heard since.
    twin: Option<(String, bool, bool)>,
}

fn told_context(zone: &ZoneId) -> Vec<u8> {
    [b"sharezone/v2/words-told\0".as_slice(), zone.as_bytes()].concat()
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
        Zone {
            server: server.into(),
            key,
            log,
            channels: BTreeMap::new(),
            last: None,
            files: BTreeMap::new(),
            here: BTreeMap::new(),
            push: None,
            http: client(),
            pairs: BTreeMap::new(),
            look: Look::All,
            told: BTreeSet::new(),
            stuck: BTreeSet::new(),
            said: None,
            twin: None,
        }
    }

    // For [`crate::disk`].

    pub(crate) fn last_key(&self) -> Option<String> {
        self.last.clone()
    }

    pub(crate) fn channel_states(&self) -> BTreeMap<String, ChannelState> {
        let state = |c: &Channel| {
            let (run, since) = c.mailbox.position();
            ChannelState { nr: c.nr, key: c.key.to_vec(), run, since, there: c.there.clone(), reads: c.reads, mine: c.mine, at: c.at }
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
            (c.nr, c.there, c.reads, c.mine, c.at) = (s.nr, s.there, s.reads, s.mine, s.at);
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

    #[cfg(test)]
    pub(crate) fn backdate_keys(&mut self, ms: i64) {
        self.channels.values_mut().for_each(|c| c.at -= ms);
    }

    /// Whether this device is still part of the zone, as far as it was told.
    pub fn is_in(&self) -> bool {
        let me = self.key.id();
        // By rules that this version doesn't know, it might still be.
        self.is_outdated() || self.log.member_of(&me).is_some() && !self.log.shut_out(&me)
    }

    /// The zone has rules that only later versions of ShareZone know.
    pub fn is_outdated(&self) -> bool {
        self.log.version() > VERSION
    }

    /// The zone key in use, if this device has it.
    pub fn current(&self) -> Option<(String, Zeroizing<[u8; 32]>)> {
        let (_, id) = self.log.current_key()?;
        self.channels.get(&id).map(|c| (id, c.key.clone()))
    }

    /// Addresses of the mailboxes this device looks into, without those between two devices.
    pub fn addresses(&self) -> BTreeSet<String> {
        self.channels.values().map(|c| c.mailbox.address()).collect()
    }

    /// All of them, and what the server needs for that.
    pub(crate) fn watched(&mut self) -> (BTreeSet<String>, Vec<Watch>) {
        self.pair_up();
        let all: Vec<&Mailbox> = self.channels.values().map(|c| &c.mailbox).chain(self.pairs.values()).take(MAX_WATCHED).collect();
        (all.iter().map(|m| m.address()).collect(), all.iter().map(|m| m.watch()).collect())
    }

    /// `None`: the server doesn't say. `all`: the others are empty.
    pub(crate) fn look_in(&mut self, addresses: Option<BTreeSet<String>>, all: bool) {
        match (&mut self.look, addresses) {
            (look, None) => *look = Look::All,
            (look, Some(new)) if all => *look = Look::In(new),
            (Look::All, _) => {}
            (Look::In(at), Some(new)) => at.extend(new),
        }
    }

    /// A mailbox with each other device that is in the zone.
    fn pair_up(&mut self) {
        let me = self.key.id();
        let mut here = self.log.state().devices();
        here.remove(&me);
        self.pairs.retain(|d, _| here.contains(d));
        for d in here {
            if !self.pairs.contains_key(&d)
                && let Ok(secret) = self.key.shared(&d, &[b"mailbox".as_slice(), self.log.zone.as_bytes()].concat())
            {
                self.pairs.insert(d, Mailbox::with(self.http.clone(), &self.server, &[b"pair".as_slice(), secret.as_slice()].concat()));
            }
        }
    }

    async fn read_pairs(&mut self) -> Result<()> {
        self.pair_up();
        let wanted = |m: &Mailbox| match &self.look {
            Look::All => true,
            Look::In(at) => at.contains(&m.address()),
        };
        let reads = self.pairs.iter_mut().filter(|(_, m)| wanted(m)).map(|(d, m)| async { m.read::<Message>().await.map(|(all, _)| (d.clone(), all)) });
        let heard = futures_util::future::try_join_all(reads).await?;
        self.look = Look::In(BTreeSet::new());
        let mut answers = vec![];
        for (from, messages) in heard {
            for m in messages {
                match m {
                    Message::Next { op } => self.hear_op(op),
                    Message::Ops { ops } => ops.into_iter().for_each(|o| self.hear_op(o)),
                    Message::Stuck { key } => answers.extend(self.channels.get(&key).map(|c| (from.clone(), key, c.key.to_vec()))),
                    Message::Key { key } => {
                        if let Ok(key) = <[u8; 32]>::try_from(key)
                            && self.stuck.contains(&key_id(&self.log.zone, &key))
                        {
                            self.learn(key);
                        }
                    }
                    Message::Notes { .. } => {}
                }
            }
        }
        for (to, id, key) in answers {
            self.whisper(&to, &format!("key {id}"), &Message::Key { key }).await?;
        }
        Ok(())
    }

    /// In the mailbox between the two, unless it was said there already.
    async fn whisper(&mut self, to: &str, about: &str, m: &Message) -> Result<()> {
        let said = (to.to_string(), about.to_string());
        if let Some(mailbox) = self.pairs.get(to).filter(|_| !self.told.contains(&said)) {
            match mailbox.put(m).await {
                // They have filled it themselves.
                Ok(()) | Err(Error::Full) => drop(self.told.insert(said)),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    async fn whisper_to_all(&mut self, about: &str, m: &Message) -> Result<()> {
        self.pair_up();
        for to in self.pairs.keys().cloned().collect::<Vec<_>>() {
            self.whisper(&to, about, m).await?;
        }
        Ok(())
    }

    /// One bad op doesn't spoil the others.
    fn hear_op(&mut self, op: Op) {
        self.unseal(&op);
        let _ = self.log.add(op);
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
        let mailbox = Mailbox::with(self.http.clone(), &self.server, &key);
        self.channels.insert(id.clone(), Channel { nr, key: Zeroizing::new(key), mailbox, there: BTreeSet::new(), reads: 0, mine: false, at: now_ms() });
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
        let Some(key) = key.and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok()).filter(|k| key_id(&self.log.zone, k) == id) else {
            if sealed.contains_key(&me) {
                self.stuck.insert(id);
            }
            return false;
        };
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
        loop {
            self.read_channels(&mut read).await?;
            // Someone who has filled a mailbox can't keep others from saying it here.
            if matches!(&self.look, Look::In(at) if at.is_empty()) {
                break;
            }
            self.read_pairs().await?;
        }
        for key in self.stuck.iter().filter(|k| !self.channels.contains_key(*k)).cloned().collect::<Vec<_>>() {
            self.whisper_to_all(&format!("stuck {key}"), &Message::Stuck { key: key.clone() }).await?;
        }
        if self.is_outdated() {
            return Err(Error::Outdated);
        }
        if self.current().is_none() && self.log.member_of(&self.key.id()).is_some() {
            self.renew_key()?;
        }
        if let Some((id, _)) = self.current() {
            self.last = Some(id);
        }
        match self.tell().await {
            Err(Error::Full) if self.renew_when_full()? => self.tell().await,
            Err(Error::Full) => {
                // At least who is in the zone has to get around, or nobody could end this.
                let there = self.last.as_ref().and_then(|l| self.channels.get(l)).map(|c| c.there.clone()).unwrap_or_default();
                let missing: Vec<(OpId, Op)> = self.log.ops().filter(|(id, _)| !there.contains(*id)).map(|(i, o)| (i.clone(), o.clone())).collect();
                for (id, op) in missing {
                    self.whisper_to_all(&id, &Message::Ops { ops: vec![op] }).await?;
                }
                Err(Error::Full)
            }
            r => r,
        }
    }

    /// Listings pile up in a mailbox until they expire there. A new key brings an empty one, in
    /// which only what still holds is repeated.
    fn renew_when_full(&mut self) -> Result<bool> {
        let old = self.last.as_ref().and_then(|l| self.channels.get(l)).is_some_and(|c| now_ms() - c.at >= FULL_AFTER);
        let weight = self.log.ops().map(|(_, o)| o.body.len() * 4 / 3 + 300).sum::<usize>() + self.files.values().map(|(s, _)| s.size()).sum::<usize>();
        if !old || weight > MAX_WEIGHT || self.current().is_none() {
            return Ok(false);
        }
        self.renew_key()?;
        Ok(true)
    }

    async fn read_channels(&mut self, read: &mut BTreeSet<String>) -> Result<()> {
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
                    // Not in this kind of mailbox.
                    Message::Stuck { .. } | Message::Key { .. } => {}
                }
            }
            c.there.extend(ops.iter().map(Op::id));
            for (files, here) in notes {
                files.into_iter().for_each(|f| self.hear_file(f));
                here.into_iter().for_each(|h| self.hear_presence(h));
            }
            ops.into_iter().for_each(|o| self.hear_op(o));
            read.insert(id);
        }
        Ok(())
    }

    async fn tell(&mut self) -> Result<()> {
        let here = self.log.state().devices();
        let held: BTreeSet<String> = self.channels.keys().cloned().collect();
        let mut tell: BTreeSet<String> = self.last.iter().cloned().collect();
        if self.current().is_none() {
            // This device is out, so it can't lead the others on any more. If it made the last
            // key itself, they may not know that mailbox: say it wherever they may still be.
            let ends = self.channels.iter().filter(|(id, c)| !c.there.iter().any(|op| self.log.leads_on(op, id, &here).is_some_and(|k| held.contains(k))));
            tell.extend(ends.map(|(id, _)| id.clone()));
        }
        for id in tell {
            let Some(c) = self.channels.get_mut(&id) else { continue };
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
        let mut full = vec![];
        for (id, c) in self.channels.iter_mut().filter(|(id, _)| **id != current) {
            let leads_on = c.there.iter().any(|op| *op == next || self.log.leads_on(op, id, &here).is_some_and(|k| held.contains(k)));
            if !leads_on {
                match c.mailbox.put(&Message::Next { op: self.log.get(&next).expect("current").clone() }).await {
                    Ok(()) => drop(c.there.insert(next.clone())),
                    Err(Error::Full) => full.push(id.clone()),
                    Err(e) => return Err(e),
                }
            }
        }
        if !full.is_empty() {
            let op = self.log.get(&next).expect("current").clone();
            self.whisper_to_all(&next, &Message::Next { op }).await?;
            for id in full {
                self.channels.get_mut(&id).expect("just there").there.insert(next.clone());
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
        // Nobody else can say anything as this device, unless its data was copied.
        if s.author == self.key.id() && !p.transport.is_empty() && self.said.as_ref().is_some_and(|(seq, t)| p.seq >= *seq && p.transport != *t) {
            let before = self.twin.as_ref().is_some_and(|(t, before, _)| *t == p.transport && *before);
            self.twin = Some((p.transport.clone(), before, true));
        }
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
        if let Some((_, before, now)) = &mut self.twin {
            (*before, *now) = (*before || *now, false);
        }
        self.said = Some((self.next_seq(), transport.clone()));
        let p = Presence { seq: self.next_seq(), transport, addr, push: self.push.as_ref().map(|p| p.push.clone()) };
        let s = Signed::new(&self.key, &self.log.zone, &p);
        self.hear_presence(s);
    }

    /// Where a device of the zone was last, unless it has said goodbye.
    pub fn presence(&self, device: &str) -> Option<&Presence> {
        self.here.get(device).map(|(_, p)| p).filter(|p| !p.transport.is_empty())
    }

    /// This device's data was copied, and the copy is in use, too. Only one of the two can keep
    /// the keys, since the others can reach only one. Both come to the same result as to which.
    ///
    /// Something this program said before it was restarted, or before its data was restored from
    /// a backup, may also be newer than what it knows. But that doesn't answer.
    pub(crate) fn is_copied(&self) -> bool {
        matches!((&self.twin, &self.said), (Some((theirs, true, true)), Some((_, mine))) if mine > theirs)
    }

    /// Another program had the last word on where this device is.
    pub(crate) fn is_contradicted(&self) -> bool {
        self.twin.as_ref().is_some_and(|(.., now)| *now)
    }

    /// Go on as another device of the same person.
    pub(crate) fn split_off(&mut self) -> Result<()> {
        let (member, me) = self.log.member_of(&self.key.id()).ok_or(Error::NotAllowed)?;
        const COPY: &str = " (copy)";
        let mut name = me.devices[&self.key.id()].clone();
        while name.len() > MAX_NAME - COPY.len() {
            name.pop();
        }
        let key = DeviceKey::generate();
        let card = Card::new(&self.log.zone, &me.person, &key, &(name + COPY));
        self.log.act(&self.key, Action::AddDevice { member, card })?;
        self.key = key;
        self.pairs.clear();
        // The push address is the other one's, too.
        (self.said, self.twin, self.push, self.look) = (None, None, None, Look::All);
        Ok(())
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
        let me = self.key.id();
        let (member, _) = self.log.member_of(&me).ok_or(Error::NotAllowed)?;
        let mine: Vec<Words> = self.log.words(&member).into_values().filter(|w| self.log.relies(&me, &w.words.key) && !self.log.relies(device, &w.words.key)).map(|w| w.words.clone()).collect();
        let id = self.log.act(&self.key, Action::RemoveDevice { member: member.clone(), device: device.into() })?;
        if device != me {
            // It might refuse words that it never agreed to, as if that had been before. What is
            // said now, it can't have known then.
            for words in mine {
                self.log.act(&self.key, Action::Words { member: member.clone(), words, told: BTreeMap::new() })?;
            }
        }
        Ok(id)
    }

    /// From now on, the recovery words with this public key bring this person back into the zone,
    /// too. Their other devices ask whether that's right.
    pub fn make_words(&mut self, phrase: &str) -> Result<()> {
        let me = self.key.id();
        let (member, m) = self.log.member_of(&me).ok_or(Error::NotAllowed)?;
        let words = Words::new(&self.log.zone, &member, phrase)?;
        let ctx = told_context(&self.log.zone);
        let others = m.devices.into_keys().filter(|d| *d != me).take(100);
        let told = others.map(|d| Ok((d.clone(), b64::encode(&sealed::seal(&d, &ctx, phrase.as_bytes())?)))).collect::<Result<_>>()?;
        self.log.act(&self.key, Action::Words { member, words, told }).map(|_| ())
    }

    /// Words that another device of this person made, and that this one has neither agreed to
    /// nor refused.
    pub fn new_words(&self) -> Vec<NewWords> {
        let me = self.key.id();
        let Some((member, m)) = self.log.member_of(&me) else { return vec![] };
        let ctx = told_context(&self.log.zone);
        let open = |s: &String| String::from_utf8(sealed::open(&self.key, &ctx, &b64::decode(s).ok()?).ok()?.to_vec()).ok();
        let all = self.log.words(&member).into_iter().filter(|(key, _)| !self.log.relies(&me, key));
        all.map(|(key, w)| {
            // Only if it's true: these words are meant to be used for other zones, too.
            let phrase = w.told.iter().filter_map(|(_, t)| open(t.get(&me)?)).find(|p| w.words.are(&self.log.zone, p));
            let names: BTreeSet<&str> = w.by.iter().map(|d| m.devices.get(d).map_or("a device that was removed", String::as_str)).collect();
            NewWords { key, made_on: names.into_iter().collect::<Vec<_>>().join(", "), phrase }
        })
        .collect()
    }

    /// They are the user's: no device can refuse them any more that this one let in, nor itself.
    pub fn agree_to_words(&mut self, key: &str) -> Result<()> {
        let (member, _) = self.log.member_of(&self.key.id()).ok_or(Error::NotAllowed)?;
        let words = self.log.words(&member).get(key).ok_or(Error::NotAllowed)?.words.clone();
        self.log.act(&self.key, Action::Words { member, words, told: BTreeMap::new() }).map(|_| ())
    }

    /// They aren't. The devices that made them go, too.
    pub fn refuse_words(&mut self, key: &str) -> Result<()> {
        let me = self.key.id();
        let (member, m) = self.log.member_of(&me).ok_or(Error::NotAllowed)?;
        if self.log.relies(&me, key) {
            return Err(Error::NotAllowed);
        }
        let by = self.log.words(&member).get(key).map(|w| w.by.clone()).unwrap_or_default();
        self.log.act(&self.key, Action::Refuse { member, key: key.into() })?;
        by.iter().filter(|d| m.devices.contains_key(*d)).try_for_each(|d| self.remove_device(d).map(|_| ()))
    }

    /// Whether the words with this public key bring this person back. `None`: they were never
    /// changed here since the person joined.
    pub fn words_hold(&self, phrase: &str) -> Option<bool> {
        let me = self.key.id();
        let (_, m) = self.log.member_of(&me)?;
        let these: Vec<PersonId> = self.log.all_words().filter(|w| w.are(&self.log.zone, phrase) && self.log.relies(&me, &w.key)).map(|w| w.key.clone()).collect();
        (!these.is_empty()).then(|| these.iter().any(|k| m.words.contains(k)))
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
