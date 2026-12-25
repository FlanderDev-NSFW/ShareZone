//! The zone log: who is in a zone, kept by its devices alone.
//!
//! Every change is a signed op that names the ops its author had seen (`parents`), so the log is
//! a graph, not a chain: two people can change a zone at the same time and nobody has to put
//! that in order. The state is a function of the *set* of ops; devices with the same ops agree.
//!
//! Rules (docs/ACCOUNTLESS.md §4):
//! 1. An op must have been allowed as far as its author knew: judged by its own past only.
//! 2. Ownership is a tree: the creator is the root, whoever makes someone an owner is above
//!    them. An owner is removed only by an owner above them, or steps down. So two owners can
//!    never remove each other. Any owner can remove people who aren't owners.
//! 3. What a removed owner did without the removal's author having seen it doesn't count. That
//!    includes ops made up afterwards that claim to be older.
//! 4. A person's devices can remove each other, and that always counts, even if both do it at
//!    once. Only the recovery key stands above them; it can also undo such removals.
//! 5. Removing an owner freezes what they did under that ownership: it is judged by what the
//!    removal's author knew. So nothing made up later can take that back either.
//! 6. Stepping down ends an ownership everywhere, also for what the same person's other devices
//!    do with it at that moment.
//! 7. A person can get further recovery words from any of their devices ([`Words`]). Their other
//!    devices can refuse them, except those that rely on them ([`View::relies`]): that made or
//!    agreed to them, or were let in by one that had, or by the words themselves.
//!
//! **Later versions.** An op that this version doesn't understand keeps its place in the log, but
//! counts for nothing. Whoever invents one that matters to who is in the zone lets it count only
//! in zones that an owner has raised to a new [`VERSION`]; devices that don't know that version
//! stop acting there. New fields in ops that exist are ignored by older versions, so they too may
//! only appear in such zones, unless ignoring them does no harm.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sharezone_crypto::{DeviceKey, keys, sealed};
use sharezone_proto::{DeviceId, ZoneId, ZoneRole, b64};

use crate::{Error, Result};

/// The rules that this program knows. Zones begin with 1.
pub const VERSION: u32 = 1;

/// Hex SHA-256 of author and body. Without the signature: signing again makes no new op.
pub type OpId = String;
/// Public key of a person's recovery key in this zone.
pub type PersonId = String;

const OP: &[u8] = b"sharezone/v2/op\0";
const CARD_DEVICE: &[u8] = b"sharezone/v2/card-device\0";
const RECOVERY: &[u8] = b"sharezone/v2/recovery\0";
const CARD_PERSON: &[u8] = b"sharezone/v2/card-person\0";
const WORDS: &[u8] = b"sharezone/v2/words\0";
const WORDS_TAG: &[u8] = b"sharezone/v2/words-tag\0";
pub const MAX_OP: usize = 48 * 1024;
const MAX_PARENTS: usize = 64;
/// In bytes, for zones, people and devices.
pub const MAX_NAME: usize = 64;
/// Ops waiting for ones they build on.
const MAX_PENDING: usize = 2000;

/// A device says whose it is. Without its signature, a member could claim someone else's device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub person: PersonId,
    pub device: DeviceId,
    /// What the person calls themselves in this zone; on their first device only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub who: String,
    /// The device's name.
    pub name: String,
    /// On a person's first device: this zone's recovery key, sealed to their recovery phrase. So
    /// devices don't have to keep it, and any member can give it back.
    #[serde(with = "b64", default)]
    pub recovery: Vec<u8>,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
}

impl Card {
    pub fn new(zone: &ZoneId, person: &str, device: &DeviceKey, name: &str) -> Card {
        Self::sign(zone, person, device, "", name, vec![])
    }

    /// A new person: makes a recovery key for this zone alone, so that zones can't be linked by
    /// it, seals it to `phrase` (a public key) and forgets it. Returns the card and the vouching.
    pub fn first(zone: &ZoneId, phrase: &str, device: &DeviceKey, who: &str, name: &str) -> Result<(Card, Vec<u8>)> {
        let recovery = DeviceKey::generate();
        let sealed = sealed::seal(phrase, &[RECOVERY, zone.as_bytes()].concat(), recovery.seed().as_slice())?;
        let card = Self::sign(zone, &recovery.id(), device, who, name, sealed);
        let vouched = card.vouch(zone, &recovery);
        Ok((card, vouched))
    }

    fn open_recovery(&self, zone: &ZoneId, phrase: &DeviceKey) -> Option<DeviceKey> {
        open_recovery(zone, phrase, &self.recovery).filter(|k| k.id() == self.person)
    }

    fn sign(zone: &ZoneId, person: &str, device: &DeviceKey, who: &str, name: &str, recovery: Vec<u8>) -> Card {
        let mut c = Card { person: person.into(), device: device.id(), who: who.into(), name: name.into(), recovery, signature: vec![] };
        c.signature = device.sign(&c.bytes(CARD_DEVICE, zone));
        c
    }

    fn bytes(&self, ctx: &[u8], zone: &ZoneId) -> Vec<u8> {
        let len = |s: &str| (s.len() as u32).to_be_bytes();
        let names = [&len(&self.who), self.who.as_bytes(), &len(&self.name), self.name.as_bytes()].concat();
        [ctx, zone.as_bytes(), self.person.as_bytes(), self.device.as_bytes(), &names, &self.recovery].concat()
    }

    /// The person's recovery key vouches for their first device.
    pub fn vouch(&self, zone: &ZoneId, recovery: &DeviceKey) -> Vec<u8> {
        recovery.sign(&self.bytes(CARD_PERSON, zone))
    }

    pub fn check(&self, zone: &ZoneId) -> bool {
        self.name.len() <= MAX_NAME
            && self.who.len() <= MAX_NAME
            && self.recovery.len() <= 128
            && keys::parse_device_id(&self.person).is_ok()
            && self.person != self.device
            && keys::verify(&self.device, &self.bytes(CARD_DEVICE, zone), &self.signature).is_ok()
    }

    pub fn check_vouched(&self, zone: &ZoneId, vouched: &[u8]) -> bool {
        self.check(zone) && keys::verify(&self.person, &self.bytes(CARD_PERSON, zone), vouched).is_ok()
    }
}

fn open_recovery(zone: &ZoneId, phrase: &DeviceKey, sealed: &[u8]) -> Option<DeviceKey> {
    let seed = sealed::open(phrase, &[RECOVERY, zone.as_bytes()].concat(), sealed).ok()?;
    Some(DeviceKey::from_seed(seed.as_slice().try_into().ok()?))
}

/// Another recovery key of a person, for new recovery words. The one on their first card stays
/// above it: with that, everything that was done with this one can be undone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Words {
    pub key: PersonId,
    /// The key, sealed to the words.
    #[serde(with = "b64")]
    sealed: Vec<u8>,
    /// Lets devices that have the words' public key tell which ones these are; see [`Words::are`].
    tag: String,
    /// By `key`, so that nobody passes off someone else's as theirs.
    #[serde(with = "b64")]
    proof: Vec<u8>,
}

impl Words {
    /// `phrase`: the public key of the new words. The recovery key is forgotten at once.
    pub fn new(zone: &ZoneId, member: &str, phrase: &str) -> Result<Words> {
        let key = DeviceKey::generate();
        let sealed = sealed::seal(phrase, &[RECOVERY, zone.as_bytes()].concat(), key.seed().as_slice())?;
        let mut w = Words { key: key.id(), sealed, tag: Self::tag(zone, phrase), proof: vec![] };
        w.proof = key.sign(&w.bytes(zone, member));
        Ok(w)
    }

    fn tag(zone: &ZoneId, phrase: &str) -> String {
        hex::encode(Sha256::digest([WORDS_TAG, zone.as_bytes(), phrase.as_bytes()].concat()))
    }

    fn bytes(&self, zone: &ZoneId, member: &str) -> Vec<u8> {
        [WORDS, zone.as_bytes(), member.as_bytes(), &(self.tag.len() as u32).to_be_bytes(), self.tag.as_bytes(), &self.sealed].concat()
    }

    fn check(&self, zone: &ZoneId, member: &str) -> bool {
        self.sealed.len() <= 128 && self.tag.len() == 64 && keys::verify(&self.key, &self.bytes(zone, member), &self.proof).is_ok()
    }

    /// Whether they claim to be the ones with this public key. Any device of the person could say
    /// so of others.
    pub fn are(&self, zone: &ZoneId, phrase: &str) -> bool {
        self.tag == Self::tag(zone, phrase)
    }
}

/// What owners decide for the whole zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub name: String,
    /// How long files stay listed. The devices that share them see to it.
    pub days: u32,
    /// Everyone is asked to take location data out of photos before sharing them here.
    pub strip_gps: bool,
}

pub const DEFAULT_DAYS: u32 = 7;
pub const MAX_DAYS: u32 = 365;

impl Settings {
    fn ok(&self) -> bool {
        !self.name.trim().is_empty() && self.name.len() <= MAX_NAME && (1..=MAX_DAYS).contains(&self.days)
    }
}

/// `under` names the ownership an owner acts with. A person is known by the op that admitted
/// them (`member`); a *claim* is what makes them part of the zone: that op, or an ownership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Action {
    /// Creates the zone; its author is the first owner.
    Genesis { zone: ZoneId, name: String, card: Card, #[serde(with = "b64")] vouched: Vec<u8> },
    Admit { under: OpId, role: ZoneRole, card: Card, #[serde(with = "b64")] vouched: Vec<u8> },
    Promote { under: OpId, member: OpId },
    SetRole { under: OpId, member: OpId, role: ZoneRole },
    /// `under` is an ownership, or the claim itself (leaving, stepping down). That is an op of
    /// its own: it can't be overruled by the person, so nothing else may ride on it.
    Revoke { under: OpId, claims: BTreeSet<OpId> },
    /// The latest one counts; of several at once the one with the lowest hash.
    Settings { under: OpId, settings: Settings },
    AddDevice { member: OpId, card: Card },
    RemoveDevice { member: OpId, device: DeviceId },
    /// By the recovery key: these device removals (by a stolen device, say) never counted.
    Undo { member: OpId, removals: BTreeSet<OpId> },
    /// A new zone key, sealed to every device that is in the zone.
    Key { key: String, sealed: BTreeMap<DeviceId, String> },
    /// Further recovery words. Others of the person's devices agree by repeating them. `told`:
    /// for those devices, the words' public key, sealed.
    Words {
        member: OpId,
        words: Words,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        told: BTreeMap<DeviceId, String>,
    },
    /// "Those weren't me": the words with this key don't count, nor what was done with them.
    Refuse { member: OpId, key: PersonId },
    /// The zone needs programs that know the rules of this version.
    Version { under: OpId, version: u32 },
    /// From a later version of ShareZone.
    #[serde(skip)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Body {
    pub parents: BTreeSet<OpId>,
    #[serde(flatten)]
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Op {
    /// JSON of [`Body`], kept as signed.
    #[serde(with = "b64")]
    pub body: Vec<u8>,
    pub author: DeviceId,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
}

impl Op {
    pub fn sign(key: &DeviceKey, body: &Body) -> Op {
        let body = serde_json::to_vec(body).expect("plain data");
        let author = key.id();
        let signature = key.sign(&Self::bytes(&author, &body));
        Op { body, author, signature }
    }

    fn bytes(author: &str, body: &[u8]) -> Vec<u8> {
        [OP, author.as_bytes(), body].concat()
    }

    /// What a key op says, if its signature holds. Whether it counts, only the log knows.
    pub fn key_op(&self) -> Option<(String, BTreeMap<DeviceId, String>)> {
        match check_op(self).ok()?.action {
            Action::Key { key, sealed } => Some((key, sealed)),
            _ => None,
        }
    }

    pub fn id(&self) -> OpId {
        hex::encode(Sha256::digest(Self::bytes(&self.author, &self.body)))
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Bits(Vec<u64>);

impl Bits {
    fn has(&self, i: usize) -> bool {
        self.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
    }
    fn set(&mut self, i: usize) {
        if self.0.len() <= i / 64 {
            self.0.resize(i / 64 + 1, 0);
        }
        self.0[i / 64] |= 1 << (i % 64);
    }
    fn join(&mut self, o: &Bits) {
        if self.0.len() < o.0.len() {
            self.0.resize(o.0.len(), 0);
        }
        self.0.iter_mut().zip(&o.0).for_each(|(a, b)| *a |= b);
    }
    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(w, b)| (0..64).filter(move |i| b >> i & 1 == 1).map(move |i| w * 64 + i))
    }
}

#[derive(Clone)]
struct Node {
    id: OpId,
    op: Op,
    action: Action,
    past: Bits,
    /// Rule 1. Depends on `past` only, so it never changes.
    allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub person: PersonId,
    /// What they call themselves. Not checked by anyone, and not unique.
    pub name: String,
    pub role: ZoneRole,
    pub devices: BTreeMap<DeviceId, String>,
    /// Those that hold; the person is in the zone as long as there is one.
    pub claims: BTreeSet<OpId>,
    /// Keys of further recovery words that hold.
    pub words: BTreeSet<PersonId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub members: BTreeMap<OpId, Member>,
}

impl State {
    pub fn devices(&self) -> BTreeSet<DeviceId> {
        self.members.values().flat_map(|m| m.devices.keys().cloned()).collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Added {
    New,
    Known,
    /// Builds on ops that aren't here yet.
    Waiting,
}

#[derive(Clone)]
pub struct Log {
    pub zone: ZoneId,
    nodes: Vec<Node>,
    index: HashMap<OpId, usize>,
    waiting: BTreeMap<OpId, (Op, Body)>,
}

/// See [`Log::words`].
pub struct WordsMade<'a> {
    pub words: &'a Words,
    pub by: Vec<DeviceId>,
    pub told: Vec<(DeviceId, &'a BTreeMap<DeviceId, String>)>,
}

/// One look at a set of ops; remembers what it has worked out.
struct View<'a> {
    log: &'a Log,
    set: &'a Bits,
    counts: HashMap<usize, bool>,
    /// Rule 5: whether an op counted as far as a removal's author knew.
    frozen: HashMap<(usize, usize), bool>,
}

impl Log {
    pub fn create(zone: ZoneId, name: &str, device: &DeviceKey, device_name: &str, recovery: &DeviceKey) -> Result<Log> {
        let card = Card::new(&zone, &recovery.id(), device, device_name);
        let vouched = card.vouch(&zone, recovery);
        Self::start(zone, name, device, card, vouched)
    }

    pub fn start(zone: ZoneId, name: &str, device: &DeviceKey, card: Card, vouched: Vec<u8>) -> Result<Log> {
        let g = Op::sign(device, &Body { parents: BTreeSet::new(), action: Action::Genesis { zone, name: name.into(), card, vouched } });
        Self::from_genesis(g)
    }

    /// The caller must know the genesis op's id from someone it trusts.
    pub fn from_genesis(op: Op) -> Result<Log> {
        let body = check_op(&op)?;
        let Action::Genesis { zone, name, card, vouched } = &body.action else { return Err(Error::Invalid("not a genesis op")) };
        if !body.parents.is_empty() || name.trim().is_empty() || name.len() > MAX_NAME || op.author != card.device || !card.check_vouched(zone, vouched) {
            return Err(Error::Invalid("genesis op"));
        }
        let mut log = Log { zone: *zone, nodes: vec![], index: HashMap::new(), waiting: BTreeMap::new() };
        let id = op.id();
        log.index.insert(id.clone(), 0);
        log.nodes.push(Node { id, op, action: body.action, past: Bits::default(), allowed: true });
        Ok(log)
    }

    pub fn root(&self) -> &OpId {
        &self.nodes[0].id
    }

    pub fn name(&self) -> String {
        self.settings().name
    }

    pub fn settings(&self) -> Settings {
        let all = self.all();
        let mut v = self.view(&all);
        let good: Vec<usize> = (0..self.nodes.len()).filter(|i| matches!(self.nodes[*i].action, Action::Settings { .. }) && v.counts(*i)).collect();
        let latest = good.iter().filter(|i| !good.iter().any(|j| self.nodes[*j].past.has(**i)));
        match latest.map(|i| &self.nodes[*i]).min_by(|a, b| a.id.cmp(&b.id)).map(|n| &n.action) {
            Some(Action::Settings { settings, .. }) => settings.clone(),
            _ => {
                let Action::Genesis { name, .. } = &self.nodes[0].action else { unreachable!() };
                Settings { name: name.clone(), days: DEFAULT_DAYS, strip_gps: false }
            }
        }
    }

    /// The rules that count here; if they are later ones than [`VERSION`], this program can't
    /// tell who is in the zone.
    pub fn version(&self) -> u32 {
        let raised: Vec<(usize, u32)> = self.nodes.iter().enumerate().filter_map(|(i, n)| if let Action::Version { version, .. } = n.action { Some((i, version)) } else { None }).collect();
        if raised.is_empty() {
            return 1;
        }
        let all = self.all();
        let mut v = self.view(&all);
        raised.into_iter().filter(|(i, _)| v.counts(*i)).map(|(_, n)| n).max().unwrap_or(1)
    }

    /// Who can remove `member`: any owner, or if they are an owner themselves, only those above
    /// them. Empty for the creator.
    pub fn removers(&self, member: &str) -> BTreeSet<OpId> {
        let st = self.state();
        let Some(m) = st.members.get(member) else { return BTreeSet::new() };
        let can = |by: &Member| self.highest_ownership(&by.claims).is_some_and(|o| self.revocable(&o, m).is_some());
        st.members.iter().filter(|(id, by)| *id != member && can(by)).map(|(id, _)| id.clone()).collect()
    }

    /// What the holder of an ownership has to revoke to remove `m`, if they can: everything that
    /// makes them part of the zone now, and as far as possible what did so earlier (see
    /// [`Log::claims_of`]).
    pub fn revocable(&self, under: &str, m: &Member) -> Option<BTreeSet<OpId>> {
        let under = *self.index.get(under)?;
        let may = |c: &OpId| self.may_revoke(under, self.index[c]);
        let member = self.holder(*self.index.get(m.claims.first()?)?)?;
        m.claims.iter().all(may).then(|| self.claims_of(member).into_iter().filter(may).collect())
    }

    /// This device was shut out by others: they have a new key that isn't sealed to it, made
    /// after changes that nobody told it of.
    pub fn shut_out(&self, device: &str) -> bool {
        let here = self.state().devices();
        self.waiting().filter(|op| here.contains(&op.author)).filter_map(Op::key_op).any(|(_, sealed)| !sealed.contains_key(device))
    }

    /// Of these claims, the ownerships.
    pub fn ownerships(&self, claims: &BTreeSet<OpId>) -> BTreeSet<OpId> {
        claims.iter().filter(|c| self.index.get(*c).is_some_and(|i| self.owns(*i))).cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn has(&self, id: &str) -> bool {
        self.index.contains_key(id)
    }

    /// Every op after those it builds on.
    pub fn ops(&self) -> impl Iterator<Item = (&OpId, &Op)> {
        self.nodes.iter().map(|n| (&n.id, &n.op))
    }

    /// Those that build on ops which aren't here yet.
    pub fn waiting(&self) -> impl Iterator<Item = &Op> {
        self.waiting.values().map(|(op, _)| op)
    }

    pub fn add(&mut self, op: Op) -> Result<Added> {
        let id = op.id();
        if self.index.contains_key(&id) || self.waiting.contains_key(&id) {
            return Ok(Added::Known);
        }
        let body = check_op(&op)?;
        if body.parents.is_empty() || matches!(body.action, Action::Genesis { .. }) {
            return Err(Error::Invalid("a second genesis"));
        }
        if !body.parents.iter().all(|p| self.index.contains_key(p)) {
            if self.waiting.len() >= MAX_PENDING {
                return Err(Error::Invalid("too many ops without the ones they build on"));
            }
            self.waiting.insert(id, (op, body));
            return Ok(Added::Waiting);
        }
        self.place(id, op, body);
        while let Some(id) = self.waiting.iter().find(|(_, (_, b))| b.parents.iter().all(|p| self.index.contains_key(p))).map(|(id, _)| id.clone()) {
            let (op, body) = self.waiting.remove(&id).expect("found");
            self.place(id, op, body);
        }
        Ok(Added::New)
    }

    fn place(&mut self, id: OpId, op: Op, body: Body) {
        let mut past = Bits::default();
        for p in &body.parents {
            let i = self.index[p];
            past.join(&self.nodes[i].past);
            past.set(i);
        }
        let allowed = self.allowed(&op.author, &body.action, &past);
        self.index.insert(id.clone(), self.nodes.len());
        self.nodes.push(Node { id, op, action: body.action, past, allowed });
    }

    /// Make, check and add an op by this device, on top of everything that counts here.
    pub fn act(&mut self, key: &DeviceKey, action: Action) -> Result<OpId> {
        if self.version() > VERSION {
            return Err(Error::Outdated);
        }
        let all = self.all();
        let counting: Vec<usize> = {
            let mut v = self.view(&all);
            (0..self.nodes.len()).filter(|i| v.counts(*i)).collect()
        };
        // Ops that don't count aren't built upon, so everyone may forget them.
        let mut covered = Bits::default();
        counting.iter().for_each(|i| covered.join(&self.nodes[*i].past));
        let mut parents: BTreeSet<OpId> = counting.iter().rev().filter(|i| !covered.has(**i)).map(|i| self.nodes[*i].id.clone()).collect();
        while parents.len() > MAX_PARENTS / 2 {
            parents.pop_last();
        }
        // What the op names has to be in its past, even if it doesn't count right now.
        if let Action::Revoke { claims: named, .. } | Action::Undo { removals: named, .. } = &action {
            parents.extend(named.iter().filter(|c| self.index.get(*c).is_some_and(|i| !covered.has(*i))).cloned());
        }
        if let Action::RemoveDevice { device, .. } = &action {
            let added = |n: &&Node| n.allowed && matches!(&n.action, Action::AddDevice { card, .. } if card.device == *device);
            parents.extend(self.nodes.iter().filter(added).filter(|n| !covered.has(self.index[&n.id])).map(|n| n.id.clone()).take(MAX_PARENTS / 4));
        }
        let op = Op::sign(key, &Body { parents, action });
        let id = op.id();
        let body = check_op(&op)?;
        let mut past = Bits::default();
        for p in &body.parents {
            past.join(&self.nodes[self.index[p]].past);
            past.set(self.index[p]);
        }
        if !self.allowed(&op.author, &body.action, &past) {
            return Err(Error::NotAllowed);
        }
        self.add(op)?;
        Ok(id)
    }

    fn all(&self) -> Bits {
        let mut b = Bits::default();
        (0..self.nodes.len()).for_each(|i| b.set(i));
        b
    }

    fn view<'a>(&'a self, set: &'a Bits) -> View<'a> {
        View { log: self, set, counts: HashMap::new(), frozen: HashMap::new() }
    }

    pub fn state(&self) -> State {
        let all = self.all();
        self.view(&all).state()
    }

    /// Everything that ever made `member` part of the zone, also what doesn't hold right now: an
    /// op that arrives later may bring it back. To remove someone, revoke all of it.
    pub fn claims_of(&self, member: &str) -> BTreeSet<OpId> {
        (0..self.nodes.len()).filter(|i| self.nodes[*i].allowed && self.holder(*i).is_some_and(|m| m == member)).map(|i| self.nodes[i].id.clone()).collect()
    }

    /// The op of the zone key to use now: sealed to exactly the devices that are here, by someone
    /// who knew of every removal, so nobody who left or was removed has it. `None`: someone has
    /// to make a new one.
    ///
    /// Only removals matter, and only one of each: otherwise someone who was removed could make
    /// up more changes to themselves and put the key out of use again and again.
    pub fn current_key(&self) -> Option<(OpId, String)> {
        let all = self.all();
        let mut v = self.view(&all);
        let st = v.state();
        let here = st.devices();
        let mut removals: BTreeMap<(&OpId, &str), Vec<usize>> = BTreeMap::new();
        for (i, n) in self.nodes.iter().enumerate() {
            match &n.action {
                Action::Revoke { claims, .. } if v.counts(i) => claims.iter().for_each(|c| removals.entry((c, "")).or_default().push(i)),
                Action::RemoveDevice { member, device } if st.members.contains_key(member) && v.counts(i) => removals.entry((member, device)).or_default().push(i),
                _ => {}
            }
        }
        let good: Vec<usize> = (0..self.nodes.len())
            .filter(|i| {
                let n = &self.nodes[*i];
                let Action::Key { sealed, .. } = &n.action else { return false };
                sealed.contains_key(&n.op.author)
                    && sealed.keys().eq(here.iter())
                    && removals.values().all(|r| r.iter().any(|r| n.past.has(*r)))
                    && v.counts(*i)
            })
            .collect();
        let latest = good.iter().filter(|i| !good.iter().any(|j| self.nodes[*j].past.has(**i)));
        latest.map(|i| &self.nodes[*i]).min_by(|a, b| a.id.cmp(&b.id)).map(|n| {
            let Action::Key { key, .. } = &n.action else { unreachable!() };
            (n.id.clone(), key.clone())
        })
    }

    /// Whether the key op `op` leads those on who only have `key`: made by someone who knew
    /// `key`, and sealed to everyone who had it and is `here`. Someone removed and made an owner
    /// at the same time stays, but isn't in the keys made in between. Returns its key.
    pub fn leads_on(&self, op: &str, key: &str, here: &BTreeSet<DeviceId>) -> Option<&String> {
        let n = &self.nodes[*self.index.get(op)?];
        let Action::Key { key: next, sealed } = &n.action else { return None };
        let had = n.past.iter().find_map(|i| match &self.nodes[i].action {
            Action::Key { key: k, sealed } if k == key => Some(sealed),
            _ => None,
        })?;
        (n.allowed && had.keys().all(|d| !here.contains(d) || sealed.contains_key(d))).then_some(next)
    }

    /// The person a device belongs to right now.
    pub fn member_of(&self, device: &str) -> Option<(OpId, Member)> {
        self.state().members.into_iter().find(|(_, m)| m.devices.contains_key(device))
    }

    pub fn get(&self, id: &str) -> Option<&Op> {
        self.index.get(id).map(|i| &self.nodes[*i].op)
    }

    /// For the holder of a recovery phrase: the member it belongs to, and their recovery key.
    pub fn find_recovery(&self, phrase: &DeviceKey) -> Option<(OpId, DeviceKey)> {
        let st = self.state();
        self.nodes.iter().find_map(|n| match &n.action {
            Action::Genesis { card, .. } | Action::Admit { card, .. } => card.open_recovery(&self.zone, phrase).map(|k| (n.id.clone(), k)),
            Action::Words { member, words, .. } if n.allowed && st.members.get(member).is_some_and(|m| m.words.contains(&words.key)) => {
                open_recovery(&self.zone, phrase, &words.sealed).filter(|k| k.id() == words.key).map(|k| (member.clone(), k))
            }
            _ => None,
        })
    }

    /// Whether `device` relies on the words with this key, so that it can't refuse them.
    pub fn relies(&self, device: &str, key: &str) -> bool {
        let all = self.all();
        self.view(&all).relies(device, key)
    }

    /// The words that hold for `member`, each with the devices that made or agreed to them, and
    /// what they told the others.
    pub fn words(&self, member: &str) -> BTreeMap<PersonId, WordsMade<'_>> {
        let st = self.state();
        let mut out: BTreeMap<PersonId, WordsMade> = BTreeMap::new();
        for n in &self.nodes {
            if let Action::Words { member: m, words, told } = &n.action
                && m == member
                && n.allowed
                && st.members.get(member).is_some_and(|m| m.words.contains(&words.key))
            {
                let w = out.entry(words.key.clone()).or_insert_with(|| WordsMade { words, by: vec![], told: vec![] });
                w.by.push(n.op.author.clone());
                w.told.push((n.op.author.clone(), told));
            }
        }
        out
    }

    /// Also those that don't hold.
    pub fn all_words(&self) -> impl Iterator<Item = &Words> {
        self.nodes.iter().filter(|n| n.allowed).filter_map(|n| if let Action::Words { words, .. } = &n.action { Some(words) } else { None })
    }

    /// All devices that `member` ever had.
    pub fn all_devices(&self, member: &str) -> BTreeSet<DeviceId> {
        self.devices_ever(member, &self.all())
    }

    fn devices_ever(&self, member: &str, set: &Bits) -> BTreeSet<DeviceId> {
        let of = |i: usize| match &self.nodes[i].action {
            Action::Genesis { card, .. } | Action::Admit { card, .. } if self.nodes[i].id == member => Some(card.device.clone()),
            Action::AddDevice { member: m, card } if m == member => Some(card.device.clone()),
            _ => None,
        };
        set.iter().filter(|i| self.nodes[*i].allowed).filter_map(of).collect()
    }

    fn at(&self, id: &str, past: &Bits) -> Option<usize> {
        self.index.get(id).copied().filter(|i| past.has(*i))
    }

    fn owns(&self, claim: usize) -> bool {
        matches!(self.nodes[claim].action, Action::Genesis { .. } | Action::Promote { .. })
    }

    /// Whose claim it is.
    fn holder(&self, claim: usize) -> Option<&OpId> {
        match &self.nodes[claim].action {
            Action::Genesis { .. } | Action::Admit { .. } => Some(&self.nodes[claim].id),
            Action::Promote { member, .. } => Some(member),
            _ => None,
        }
    }

    /// Of these claims, the ownership nearest to the creator's.
    pub fn highest_ownership(&self, claims: &BTreeSet<OpId>) -> Option<OpId> {
        let depth = |mut i: usize| {
            let mut d = 0;
            while let Action::Promote { under, .. } = &self.nodes[i].action {
                (i, d) = (self.index[under], d + 1);
            }
            d
        };
        let owned = claims.iter().filter_map(|c| self.index.get(c)).filter(|i| self.owns(**i));
        owned.min_by_key(|i| (depth(**i), **i)).map(|i| self.nodes[*i].id.clone())
    }

    /// Rule 2: is ownership `u` above ownership `w`?
    fn above(&self, u: usize, mut w: usize) -> bool {
        while let Action::Promote { under, .. } = &self.nodes[w].action {
            w = self.index[under];
            if w == u {
                return true;
            }
        }
        false
    }

    fn may_revoke(&self, under: usize, claim: usize) -> bool {
        under == claim || (self.owns(under) && (!self.owns(claim) || self.above(under, claim)))
    }

    /// Rule 1.
    fn allowed(&self, author: &str, action: &Action, past: &Bits) -> bool {
        let st = self.view(past).state();
        let person_of = |m: &str| match self.index.get(m).map(|i| &self.nodes[*i].action) {
            Some(Action::Genesis { card, .. } | Action::Admit { card, .. }) => Some(&card.person),
            _ => None,
        };
        // The author acts for this member of the zone.
        let speaks = |m: &str| st.members.get(m).is_some_and(|x| x.devices.contains_key(author) || x.person == author || x.words.contains(author));
        let holds = |claim: &str| -> Option<usize> {
            let i = self.at(claim, past)?;
            let m = self.holder(i)?;
            (speaks(m) && st.members[m].claims.contains(claim)).then_some(i)
        };
        let as_owner = |under: &str| holds(under).is_some_and(|i| self.owns(i));
        match action {
            Action::Genesis { .. } | Action::Unknown => false,
            Action::Admit { under, role, card, vouched } => as_owner(under) && *role != ZoneRole::Owner && card.check_vouched(&self.zone, vouched),
            Action::Promote { under, member } => as_owner(under) && st.members.contains_key(member),
            Action::SetRole { under, member, role } => as_owner(under) && *role != ZoneRole::Owner && st.members.contains_key(member),
            Action::Settings { under, settings } => as_owner(under) && settings.ok(),
            Action::Revoke { under, claims } => {
                let Some(u) = holds(under) else { return false };
                (!claims.contains(under) || claims.len() == 1)
                    && !claims.is_empty() && claims.iter().all(|c| self.at(c, past).is_some_and(|c| self.holder(c).is_some() && self.may_revoke(u, c)))
            }
            Action::AddDevice { member, card } => speaks(member) && person_of(member) == Some(&card.person) && card.check(&self.zone),
            // Also one that is out already: see [`crate::join::come_back`].
            Action::RemoveDevice { member, device } => speaks(member) && self.devices_ever(member, past).contains(device),
            Action::Undo { member, removals } => {
                person_of(member).is_some_and(|p| p == author)
                    && removals.iter().all(|r| self.at(r, past).is_some_and(|r| matches!(&self.nodes[r].action, Action::RemoveDevice { member: m, .. } if m == member)))
            }
            Action::Words { member, words, .. } => speaks(member) && person_of(member) != Some(&words.key) && words.check(&self.zone, member),
            // Not with other words: they say nothing about whose these are.
            Action::Refuse { member, key } => {
                st.members.get(member).is_some_and(|x| x.devices.contains_key(author) || x.person == author)
                    && past.iter().any(|i| self.nodes[i].allowed && matches!(&self.nodes[i].action, Action::Words { member: m, words, .. } if m == member && words.key == *key))
            }
            Action::Version { under, version } => as_owner(under) && *version > 1,
            Action::Key { key, sealed } => {
                key.len() == 64
                    && sealed.keys().cloned().collect::<BTreeSet<_>>() == st.devices()
                    // Viewers too: they have the key anyway, and need a new one for a device of theirs.
                    && sealed.contains_key(author)
            }
        }
    }
}

fn check_op(op: &Op) -> Result<Body> {
    if op.body.len() > MAX_OP {
        return Err(Error::Invalid("op too large"));
    }
    keys::verify(&op.author, &Op::bytes(&op.author, &op.body), &op.signature).map_err(|_| Error::Invalid("signature"))?;
    // Dropping what a later version made would also cut off everything built on it.
    #[derive(Deserialize)]
    struct Unknown {
        parents: BTreeSet<OpId>,
    }
    let b: Body = serde_json::from_slice(&op.body)
        .or_else(|_| serde_json::from_slice::<Unknown>(&op.body).map(|u| Body { parents: u.parents, action: Action::Unknown }))
        .map_err(|_| Error::Invalid("op"))?;
    if b.parents.len() > MAX_PARENTS {
        return Err(Error::Invalid("too many parents"));
    }
    Ok(b)
}

impl View<'_> {
    /// Neither knew of the other.
    fn apart(&self, a: usize, b: usize) -> bool {
        a != b && !self.log.nodes[a].past.has(b) && !self.log.nodes[b].past.has(a)
    }

    /// Whether an op counts in this set: allowed (rule 1) and not overruled (rules 3 and 4).
    ///
    /// Always ends: an ownership is only overruled from above in the tree, or by stepping down,
    /// which in turn is only overruled from above; and a device's removal only by the recovery
    /// key, which nothing overrules.
    fn counts(&mut self, i: usize) -> bool {
        if let Some(c) = self.counts.get(&i) {
            return *c;
        }
        let c = self.log.nodes[i].allowed
            && match self.frozen_by(i) {
                _ if let Action::Refuse { key, .. } = &self.log.nodes[i].action => !self.relies(&self.log.nodes[i].op.author, key),
                removals if removals.is_empty() => self.device_ok(i) && self.owner_ok(i),
                removals => removals.into_iter().all(|x| self.counted_for(x, i)),
            };
        self.counts.insert(i, c);
        c
    }

    /// The ownership an op acts under.
    fn ownership(&self, i: usize) -> Option<usize> {
        match &self.log.nodes[i].action {
            Action::Admit { under, .. } | Action::Promote { under, .. } | Action::SetRole { under, .. } | Action::Settings { under, .. } | Action::Revoke { under, .. } | Action::Version { under, .. } => {
                Some(self.log.index[under]).filter(|u| self.log.owns(*u))
            }
            _ => None,
        }
    }

    /// Removals from above of the ownership that `i` acts under, by someone who knew of `i`.
    fn frozen_by(&mut self, i: usize) -> Vec<usize> {
        let (log, set) = (self.log, self.set);
        let Some(own) = self.ownership(i) else { return vec![] };
        set.iter()
            .filter(|x| {
                let n = &log.nodes[*x];
                let Action::Revoke { under, claims } = &n.action else { return false };
                claims.contains(&log.nodes[own].id) && n.past.has(i) && n.allowed && log.above(log.index[under], own) && self.counts(*x)
            })
            .collect()
    }

    fn counted_for(&mut self, removal: usize, i: usize) -> bool {
        if let Some(c) = self.frozen.get(&(removal, i)) {
            return *c;
        }
        let c = self.log.view(&self.log.nodes[removal].past).counts(i);
        self.frozen.insert((removal, i), c);
        c
    }

    fn undone(&self, r: usize) -> bool {
        let id = &self.log.nodes[r].id;
        self.set.iter().any(|u| self.log.nodes[u].allowed && matches!(&self.log.nodes[u].action, Action::Undo { removals, .. } if removals.contains(id)))
    }

    /// Rule 7: `who` (a device or the key of other words) has made or agreed to the words with this
    /// `key`, or everyone who let them in had. Looks at what is allowed only, not at what counts,
    /// so it ends.
    ///
    /// A thief can sign with a stolen device as if it hadn't seen what it did before. So "had"
    /// means: unless they knew at that point that they let `who` in. And *everyone*, or a thief
    /// could tie others to words of their own by letting them in once more.
    fn relies(&self, who: &str, key: &str) -> bool {
        self.relied(who, key, None, &mut BTreeSet::new())
    }

    fn relied(&self, who: &str, key: &str, before: Option<usize>, seen: &mut BTreeSet<(String, Option<usize>)>) -> bool {
        // Going round in circles says nothing either way.
        if who == key || !seen.insert((who.into(), before)) {
            return true;
        }
        let nodes = &self.log.nodes;
        let mut let_in = vec![];
        let mut first = false;
        for i in self.set.iter().filter(|i| nodes[*i].allowed) {
            match &nodes[i].action {
                Action::Words { words, .. } if nodes[i].op.author == who && words.key == key && before.is_none_or(|b| i == b || !nodes[i].past.has(b)) => return true,
                Action::Words { words, .. } if words.key == who => let_in.push(i),
                Action::AddDevice { card, .. } if card.device == who => let_in.push(i),
                Action::Genesis { card, .. } | Action::Admit { card, .. } if card.device == who => first = true,
                _ => {}
            }
        }
        !first && !let_in.is_empty() && let_in.into_iter().all(|i| self.relied(&nodes[i].op.author, key, Some(i), seen))
    }

    fn refused(&mut self, made: usize) -> bool {
        let (log, set) = (self.log, self.set);
        let Action::Words { words, .. } = &log.nodes[made].action else { return false };
        set.iter().any(|f| matches!(&log.nodes[f].action, Action::Refuse { key, .. } if *key == words.key) && log.nodes[f].past.has(made) && self.counts(f))
    }

    fn device_ok(&mut self, i: usize) -> bool {
        let (log, set) = (self.log, self.set);
        let n = &log.nodes[i];
        let sticky = matches!(n.action, Action::RemoveDevice { .. });
        if sticky && self.undone(i) {
            return false;
        }
        for r in set.iter() {
            let Action::RemoveDevice { member, device } = &log.nodes[r].action else { continue };
            if *device != n.op.author || !self.apart(r, i) || !log.nodes[r].allowed {
                continue;
            }
            // Someone who relies on these words can't take them away by removing who made them.
            if let Action::Words { words, .. } = &n.action
                && self.relies(&log.nodes[r].op.author, &words.key)
            {
                continue;
            }
            let by_recovery_key = log.nodes[log.index[member]].person() == Some(&log.nodes[r].op.author);
            if by_recovery_key || (!sticky && self.counts(r)) {
                return false;
            }
        }
        if sticky {
            return true;
        }
        // The author must have been added by an op that counts (its first device always is).
        let author = &n.op.author;
        n.past.iter().any(|a| match &log.nodes[a].action {
            Action::Genesis { card, .. } | Action::Admit { card, .. } => card.device == *author || card.person == *author,
            Action::AddDevice { card, .. } => card.device == *author && self.counts(a),
            Action::Words { words, .. } => words.key == *author && self.counts(a) && !self.refused(a),
            _ => false,
        }) || matches!(n.action, Action::Genesis { .. })
    }

    fn owner_ok(&mut self, i: usize) -> bool {
        let (log, set) = (self.log, self.set);
        // Without one: ops about oneself.
        let Some(under) = self.ownership(i) else { return true };
        if !self.counts(under) {
            return false;
        }
        let own = &log.nodes[under].id;
        let steps_down = |i: usize| matches!(&log.nodes[i].action, Action::Revoke { under, claims } if claims.contains(under));
        for r in set.iter() {
            let Action::Revoke { under: by, claims } = &log.nodes[r].action else { continue };
            if !claims.contains(own) || !self.apart(r, i) || !log.nodes[r].allowed {
                continue;
            }
            // Stepping down ends what this ownership does elsewhere at the same time, too: later
            // removals of the person might not mention an ownership that was given up.
            if (log.above(log.index[by], under) || (by == own && !steps_down(i))) && self.counts(r) {
                return false;
            }
        }
        true
    }

    fn state(&mut self) -> State {
        let (log, set) = (self.log, self.set);
        let mut st = State::default();
        let mut revoked = BTreeSet::new();
        let mut removed = BTreeSet::new();
        let mut roles: BTreeMap<&OpId, Vec<(usize, ZoneRole)>> = BTreeMap::new();
        for i in set.iter() {
            match &log.nodes[i].action {
                Action::Revoke { claims, .. } if self.counts(i) => revoked.extend(claims.iter()),
                Action::RemoveDevice { member, device } if self.counts(i) => drop(removed.insert((member, device))),
                Action::SetRole { member, role, .. } if self.counts(i) => roles.entry(member).or_default().push((i, *role)),
                _ => {}
            }
        }
        let mut claims: BTreeMap<&OpId, BTreeSet<OpId>> = BTreeMap::new();
        for i in set.iter() {
            if let Some(m) = log.holder(i).filter(|_| !revoked.contains(&log.nodes[i].id) && self.counts(i)) {
                claims.entry(m).or_default().insert(log.nodes[i].id.clone());
            }
        }
        for (m, claims) in claims {
            let (card, first) = match &log.nodes[log.index[m]].action {
                Action::Genesis { card, .. } => (card, ZoneRole::Owner),
                Action::Admit { card, role, .. } => (card, *role),
                _ => continue,
            };
            let role = if claims.iter().any(|c| log.owns(log.index[c])) {
                ZoneRole::Owner
            } else {
                // The latest one; of several at once the lowest.
                let set = roles.remove(m).unwrap_or_default();
                let last = set.iter().filter(|(i, _)| !set.iter().any(|(j, _)| log.nodes[*j].past.has(*i)));
                last.map(|(_, r)| *r).min().unwrap_or(first)
            };
            let name = if card.who.is_empty() { &card.name } else { &card.who }.clone();
            st.members.insert(m.clone(), Member { person: card.person.clone(), name, role, devices: BTreeMap::from([(card.device.clone(), card.name.clone())]), claims, words: BTreeSet::new() });
        }
        for i in set.iter() {
            if let Action::AddDevice { member, card } = &log.nodes[i].action
                && let Some(m) = st.members.get_mut(member)
                && self.counts(i)
            {
                m.devices.insert(card.device.clone(), card.name.clone());
            }
            if let Action::Words { member, words, .. } = &log.nodes[i].action
                && let Some(m) = st.members.get_mut(member)
                && self.counts(i)
                && !self.refused(i)
            {
                m.words.insert(words.key.clone());
            }
        }
        // A removed device stays removed; it would have to come back with a new key.
        for (m, d) in removed {
            if let Some(m) = st.members.get_mut(m) {
                m.devices.remove(d);
            }
        }
        st
    }
}

impl Node {
    fn person(&self) -> Option<&PersonId> {
        match &self.action {
            Action::Genesis { card, .. } | Action::Admit { card, .. } => Some(&card.person),
            _ => None,
        }
    }
}
