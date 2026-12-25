//! The rules of the zone log (docs/ACCOUNTLESS.md §4), by example and by random runs.

use std::collections::{BTreeMap, BTreeSet};

use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};
use sharezone_accountless::{
    Error,
    log::{Action, Added, Body, Card, Log, Op, OpId, State, VERSION, Words},
};
use sharezone_crypto::DeviceKey;
use sharezone_proto::ZoneRole::{self, Member, Owner, Viewer};
use uuid::Uuid;

/// A device with its own copy of the log.
struct Dev {
    key: DeviceKey,
    recovery: DeviceKey,
    log: Log,
    /// The op that admitted its person.
    me: OpId,
}

fn key(rng: &mut StdRng) -> DeviceKey {
    DeviceKey::from_seed(&rng.r#gen())
}

impl Dev {
    fn creator(rng: &mut StdRng) -> Dev {
        let (key, recovery) = (key(rng), key(rng));
        let log = Log::create(Uuid::from_u128(7), "Home", &key, "creator", &recovery).unwrap();
        Dev { me: log.root().clone(), key, recovery, log }
    }

    /// The first ownership this person holds.
    fn own(&self) -> Option<OpId> {
        let st = self.log.state();
        st.members.get(&self.me)?.claims.iter().find(|c| *c == self.log.root() || **c != self.me).cloned()
    }

    fn admit(&mut self, rng: &mut StdRng, role: ZoneRole) -> Dev {
        let (key, recovery) = (key(rng), key(rng));
        let card = Card::new(&self.log.zone, &recovery.id(), &key, "first");
        let vouched = card.vouch(&self.log.zone, &recovery);
        let me = self.log.act(&self.key, Action::Admit { under: self.own().unwrap(), role, card, vouched }).unwrap();
        Dev { key, recovery, log: self.log.clone(), me }
    }

    fn promote(&mut self, who: &Dev) -> OpId {
        self.log.act(&self.key, Action::Promote { under: self.own().unwrap(), member: who.me.clone() }).unwrap()
    }

    fn remove(&mut self, who: &Dev) -> Result<OpId, sharezone_accountless::Error> {
        let claims = self.log.claims_of(&who.me);
        self.log.act(&self.key, Action::Revoke { under: self.own().unwrap(), claims })
    }

    fn add_device(&mut self, rng: &mut StdRng) -> Dev {
        let key = key(rng);
        let card = Card::new(&self.log.zone, &self.recovery.id(), &key, "another");
        self.log.act(&self.key, Action::AddDevice { member: self.me.clone(), card }).unwrap();
        Dev { key, recovery: DeviceKey::from_seed(&self.recovery.seed()), log: self.log.clone(), me: self.me.clone() }
    }

    fn new_key(&mut self, rng: &mut StdRng) -> Option<OpId> {
        let sealed = self.log.state().devices().into_iter().map(|d| (d, String::new())).collect();
        self.log.act(&self.key, Action::Key { key: hex::encode(rng.r#gen::<[u8; 32]>()), sealed }).ok()
    }

    /// New recovery words; returns their key.
    fn new_words(&mut self, phrase: &DeviceKey) -> Result<String, Error> {
        let words = Words::new(&self.log.zone, &self.me, &phrase.id())?;
        let key = words.key.clone();
        self.log.act(&self.key, Action::Words { member: self.me.clone(), words, told: BTreeMap::new() })?;
        Ok(key)
    }

    fn agree(&mut self, key: &str) -> Result<OpId, Error> {
        let words = self.log.words(&self.me).get(key).ok_or(Error::NotAllowed)?.words.clone();
        self.log.act(&self.key, Action::Words { member: self.me.clone(), words, told: BTreeMap::new() })
    }

    fn refuse(&mut self, key: &str) -> Result<OpId, Error> {
        self.log.act(&self.key, Action::Refuse { member: self.me.clone(), key: key.into() })
    }

    fn words(&self) -> Vec<String> {
        self.log.words(&self.me).into_keys().collect()
    }

    fn remove_device(&mut self, device: &DeviceKey) -> Result<OpId, Error> {
        self.log.act(&self.key, Action::RemoveDevice { member: self.me.clone(), device: device.id() })
    }

    fn copy(&self) -> Dev {
        Dev { key: key_of(&self.key), recovery: key_of(&self.recovery), log: self.log.clone(), me: self.me.clone() }
    }

    fn sees(&self, who: &Dev) -> Option<ZoneRole> {
        self.log.state().members.get(&who.me).map(|m| m.role)
    }
}

fn give(from: &Log, to: &mut Log) {
    for (_, op) in from.ops() {
        to.add(op.clone()).unwrap();
    }
}

fn sync(devs: &mut [&mut Dev]) {
    for i in 0..devs.len() {
        for j in 0..devs.len() {
            if i != j {
                let from = devs[i].log.clone();
                give(&from, &mut devs[j].log);
            }
        }
    }
    for d in &devs[1..] {
        assert_eq!(d.log.state(), devs[0].log.state());
        assert_eq!(d.log.current_key(), devs[0].log.current_key());
    }
}

#[test]
fn owners_cant_remove_each_other_only_those_below() {
    let r = &mut StdRng::seed_from_u64(1);
    let mut anna = Dev::creator(r);
    let mut bob = anna.admit(r, Member);
    let mut carl = anna.admit(r, Member);
    assert!(bob.own().is_none());
    anna.promote(&bob);
    anna.promote(&carl);
    sync(&mut [&mut anna, &mut bob, &mut carl]);
    assert_eq!(anna.sees(&bob), Some(Owner));
    assert!(bob.remove(&carl).is_err(), "side by side");
    assert!(carl.remove(&anna).is_err(), "above");
    let mut dora = bob.admit(r, Member);
    bob.promote(&dora);
    sync(&mut [&mut anna, &mut bob, &mut carl, &mut dora]);
    assert!(carl.remove(&dora).is_err(), "someone else's branch");
    // Bob goes; whom he had made an owner before stays, and Anna is above her.
    anna.remove(&bob).unwrap();
    sync(&mut [&mut anna, &mut bob, &mut carl, &mut dora]);
    assert_eq!((anna.sees(&bob), anna.sees(&dora)), (None, Some(Owner)));
    assert!(bob.log.state().members.contains_key(&dora.me));
    anna.remove(&dora).unwrap();
    assert_eq!(anna.sees(&dora), None);
}

#[test]
fn a_removed_owner_cant_reach_back() {
    let r = &mut StdRng::seed_from_u64(2);
    let mut anna = Dev::creator(r);
    let mut bob = anna.admit(r, Member);
    let carl = anna.admit(r, Member);
    anna.promote(&bob);
    sync(&mut [&mut anna, &mut bob]);
    let mut before = Dev { key: DeviceKey::from_seed(&bob.key.seed()), recovery: DeviceKey::from_seed(&bob.recovery.seed()), log: bob.log.clone(), me: bob.me.clone() };
    anna.remove(&bob).unwrap();
    // Built on what Bob knew before, as if he hadn't heard of it.
    before.remove(&carl).unwrap();
    let mallory = before.admit(r, Member);
    before.promote(&mallory);
    let me = Dev { key: DeviceKey::from_seed(&bob.key.seed()), recovery: key(r), log: before.log.clone(), me: bob.me.clone() };
    before.promote(&me);
    let state = anna.log.state();
    give(&before.log, &mut anna.log);
    assert_eq!(anna.log.state(), state);
    // And with it: not allowed. By hand, since `act` refuses.
    assert!(bob.log.clone().add(Op::sign(&bob.key, &Body { parents: BTreeSet::from(["ab".repeat(32)]), action: Action::Revoke { under: bob.me.clone(), claims: BTreeSet::from([carl.me.clone()]) } })).unwrap() == Added::Waiting);
    give(&anna.log, &mut bob.log);
    let head = bob.log.ops().last().unwrap().0.clone();
    for action in [Action::Revoke { under: bob.me.clone(), claims: BTreeSet::from([bob.log.root().clone()]) }, Action::Promote { under: bob.log.root().clone(), member: bob.me.clone() }] {
        anna.log.add(Op::sign(&bob.key, &Body { parents: BTreeSet::from([head.clone()]), action })).unwrap();
    }
    assert_eq!(anna.log.state(), state);
}

#[test]
fn changes_at_the_same_time() {
    let r = &mut StdRng::seed_from_u64(3);
    let mut anna = Dev::creator(r);
    let mut bob = anna.admit(r, Member);
    let mut carl = anna.admit(r, Member);
    anna.promote(&bob);
    sync(&mut [&mut anna, &mut bob, &mut carl]);
    // Both admit someone; both keys lack the other's guest, so a third key is due.
    let (ka, kb);
    let dora = anna.admit(r, Member);
    ka = anna.new_key(r);
    let emil = bob.admit(r, Viewer);
    kb = bob.new_key(r);
    assert!(ka.is_some() && kb.is_some());
    sync(&mut [&mut anna, &mut bob, &mut carl]);
    assert_eq!((anna.sees(&dora), anna.sees(&emil)), (Some(Member), Some(Viewer)));
    assert_eq!(anna.log.current_key(), None);
    // Everyone makes one; they agree on which to use.
    for d in [&mut anna, &mut bob, &mut carl] {
        d.new_key(r).unwrap();
    }
    sync(&mut [&mut anna, &mut bob, &mut carl]);
    assert!(anna.log.current_key().is_some());

    // One removes Carl while the other makes him an owner: that he keeps, Anna can still undo it.
    bob.remove(&carl).unwrap();
    anna.promote(&carl);
    sync(&mut [&mut anna, &mut bob, &mut carl]);
    assert_eq!(anna.sees(&carl), Some(Owner));
    anna.remove(&carl).unwrap();
    assert_eq!(anna.sees(&carl), None);
    // Different roles at once: the lower one.
    for (d, role) in [(&mut anna, Viewer), (&mut bob, Member)] {
        let under = d.own().unwrap();
        d.log.act(&d.key, Action::SetRole { under, member: dora.me.clone(), role }).unwrap();
    }
    sync(&mut [&mut anna, &mut bob]);
    assert_eq!(anna.sees(&dora), Some(Viewer));
}

#[test]
fn a_stolen_phone() {
    let r = &mut StdRng::seed_from_u64(4);
    let mut anna = Dev::creator(r);
    let mut phone = anna.admit(r, Member);
    anna.promote(&phone);
    sync(&mut [&mut anna, &mut phone]);
    let mut pc = phone.add_device(r);
    pc.new_key(r).unwrap();
    // The PC throws the phone out; at the same time the thief throws out the PC.
    pc.log.act(&pc.key, Action::RemoveDevice { member: pc.me.clone(), device: phone.key.id() }).unwrap();
    pc.new_key(r).unwrap();
    let mallory = phone.admit(r, Member);
    phone.log.act(&phone.key, Action::RemoveDevice { member: pc.me.clone(), device: pc.key.id() }).unwrap();
    sync(&mut [&mut anna, &mut pc, &mut phone]);
    let st = anna.log.state();
    assert!(st.members[&pc.me].devices.is_empty(), "to be safe, both are out");
    assert!(!st.members.contains_key(&mallory.me));
    assert_eq!(anna.log.current_key(), None);

    // The recovery key brings the person back, with a new device.
    let new = key(r);
    let recovery = DeviceKey::from_seed(&pc.recovery.seed());
    let mut log = anna.log.clone();
    log.act(&recovery, Action::AddDevice { member: pc.me.clone(), card: Card::new(&log.zone, &recovery.id(), &new, "new phone") }).unwrap();
    assert_eq!(log.state().devices(), BTreeSet::from([anna.key.id(), new.id()]));
    // Someone else's device can't be claimed, nor can the thief add one.
    let foreign = Card { person: recovery.id(), ..Card::new(&log.zone, &anna.recovery.id(), &anna.key, "x") };
    assert!(log.act(&recovery, Action::AddDevice { member: pc.me.clone(), card: foreign }).is_err());
    let card = Card::new(&log.zone, &recovery.id(), &key(r), "x");
    assert!(log.act(&phone.key, Action::AddDevice { member: pc.me.clone(), card }).is_err());
}

/// Found by the random runs: an ownership given up on one device must not live on in another.
#[test]
fn stepping_down_ends_it_everywhere() {
    let r = &mut StdRng::seed_from_u64(8);
    let mut anna = Dev::creator(r);
    let mut bob = anna.admit(r, Member);
    let carl = anna.admit(r, Member);
    let own = anna.promote(&bob);
    sync(&mut [&mut anna, &mut bob]);
    let mut second = bob.add_device(r);
    bob.log.act(&bob.key, Action::Revoke { under: own.clone(), claims: BTreeSet::from([own.clone()]) }).unwrap();
    second.remove(&carl).unwrap();
    let both = Action::Revoke { under: own.clone(), claims: BTreeSet::from([own.clone(), carl.me.clone()]) };
    assert!(second.log.act(&second.key, both).is_err(), "nothing rides on stepping down");
    second.log.act(&second.key, Action::Revoke { under: own.clone(), claims: BTreeSet::from([own]) }).unwrap();
    sync(&mut [&mut anna, &mut bob, &mut second]);
    assert_eq!((anna.sees(&bob), anna.sees(&carl)), (Some(Member), Some(Member)));
}

/// Found by the random runs: a removed owner "removes" their other device, long ago as it seems,
/// so that what that device did wouldn't count.
#[test]
fn a_removed_owner_cant_undo_the_past() {
    let r = &mut StdRng::seed_from_u64(10);
    let mut anna = Dev::creator(r);
    let mut bob = anna.admit(r, Member);
    anna.promote(&bob);
    sync(&mut [&mut anna, &mut bob]);
    let mut second = bob.add_device(r);
    let carl = second.admit(r, Member);
    sync(&mut [&mut anna, &mut second]);
    anna.remove(&bob).unwrap();
    bob.log.act(&bob.key, Action::RemoveDevice { member: bob.me.clone(), device: second.key.id() }).unwrap();
    sync(&mut [&mut anna, &mut bob]);
    assert_eq!((anna.sees(&bob), anna.sees(&carl)), (None, Some(Member)));
}

/// The creator has nobody above. A thief with one of their devices can do the same to them; the
/// recovery key takes it back.
#[test]
fn the_recovery_key_undoes_what_a_thief_did() {
    let r = &mut StdRng::seed_from_u64(11);
    let mut phone = Dev::creator(r);
    let mut pc = phone.add_device(r);
    let carl = pc.admit(r, Member);
    assert_eq!(pc.log.state().members.len(), 2);
    let theft = phone.log.act(&phone.key, Action::RemoveDevice { member: phone.me.clone(), device: pc.key.id() }).unwrap();
    give(&phone.log, &mut pc.log);
    assert_eq!(pc.sees(&carl), None);
    let recovery = key_of(&pc.recovery);
    let undo = Action::Undo { member: pc.me.clone(), removals: BTreeSet::from([theft]) };
    assert!(phone.log.act(&phone.key, undo.clone()).is_err(), "only the recovery key");
    pc.log.act(&recovery, undo).unwrap();
    pc.log.act(&recovery, Action::RemoveDevice { member: pc.me.clone(), device: phone.key.id() }).unwrap();
    assert_eq!(pc.sees(&carl), Some(Member));
    assert_eq!(pc.log.state().members[&pc.me].devices.keys().collect::<Vec<_>>(), [&pc.key.id()]);
    // More of the same, as if from before: it knew nothing of the recovery, so it's overruled.
    let mut again = Dev { key: key_of(&phone.key), recovery: key(r), log: Log::from_genesis(phone.log.ops().next().unwrap().1.clone()).unwrap(), me: phone.me.clone() };
    let add = phone.log.ops().nth(1).unwrap().1.clone();
    again.log.add(add).unwrap();
    again.log.act(&again.key, Action::RemoveDevice { member: phone.me.clone(), device: pc.key.id() }).unwrap();
    again.admit(r, Member);
    let state = pc.log.state();
    give(&again.log, &mut pc.log);
    assert_eq!(pc.log.state(), state);
}

/// A key made before someone joined and was removed again must not come back into use: they got
/// it when they joined.
#[test]
fn an_old_key_isnt_reused() {
    let r = &mut StdRng::seed_from_u64(5);
    let mut anna = Dev::creator(r);
    anna.new_key(r).unwrap();
    let first = anna.log.current_key().unwrap();
    let bob = anna.admit(r, Member);
    assert_eq!(anna.log.current_key(), None);
    anna.remove(&bob).unwrap();
    assert_eq!(anna.log.state().devices().len(), 1, "the same devices as at first");
    assert_eq!(anna.log.current_key(), None);
    anna.new_key(r).unwrap();
    assert_ne!(anna.log.current_key().unwrap(), first);
}

#[test]
fn viewers_and_outsiders() {
    let r = &mut StdRng::seed_from_u64(6);
    let mut anna = Dev::creator(r);
    let mut eve = anna.admit(r, Viewer);
    assert!(eve.new_key(r).is_some());
    let own = anna.own().unwrap();
    assert!(eve.log.act(&eve.key, Action::Promote { under: own.clone(), member: eve.me.clone() }).is_err());
    assert!(eve.log.act(&eve.key, Action::Promote { under: eve.me.clone(), member: eve.me.clone() }).is_err());
    assert!(eve.log.act(&eve.key, Action::Revoke { under: eve.me.clone(), claims: BTreeSet::from([own.clone()]) }).is_err());
    let stranger = key(r);
    let sealed = eve.log.state().devices().into_iter().map(|d| (d, String::new())).collect();
    assert!(eve.log.act(&stranger, Action::Key { key: "ab".repeat(32), sealed }).is_err());
    assert!(eve.log.act(&stranger, Action::Promote { under: own, member: eve.me.clone() }).is_err());
    // Leaving always works.
    eve.log.act(&eve.key, Action::Revoke { under: eve.me.clone(), claims: BTreeSet::from([eve.me.clone()]) }).unwrap();
    give(&eve.log, &mut anna.log);
    assert_eq!(anna.sees(&eve), None);
    // A changed op isn't accepted, and a second genesis neither.
    let mut op = anna.log.ops().last().unwrap().1.clone();
    op.body[20] ^= 1;
    assert!(anna.log.add(op).is_err());
    assert!(anna.log.add(Dev::creator(r).log.ops().next().unwrap().1.clone()).is_err());
}

fn random_action(d: &mut Dev, r: &mut StdRng, born: &mut Vec<Dev>) {
    let st = d.log.state();
    if !st.members.get(&d.me).is_some_and(|m| m.devices.contains_key(&d.key.id())) {
        return;
    }
    let members: Vec<OpId> = st.members.keys().cloned().collect();
    let who = members.choose(r).unwrap().clone();
    let own = d.own();
    match (r.gen_range(0..11), own) {
        (0 | 1, Some(_)) if born.len() < 14 => {
            let role = if r.gen_bool(0.3) { Viewer } else { Member };
            let new = d.admit(r, role);
            born.push(new);
        }
        (2 | 3, Some(under)) => drop(d.log.act(&d.key, Action::Promote { under, member: who })),
        // Seldom oneself, or few zones get anywhere.
        (4 | 5, Some(under)) if who != d.me || r.gen_bool(0.1) => {
            if who == d.me {
                let _ = d.log.act(&d.key, Action::Revoke { claims: BTreeSet::from([under.clone()]), under });
            } else {
                let _ = d.log.act(&d.key, Action::Revoke { under, claims: d.log.claims_of(&who) });
            }
        }
        (6, Some(under)) => drop(d.log.act(&d.key, Action::SetRole { under, member: who, role: if r.gen_bool(0.5) { Viewer } else { Member } })),
        (7, _) if born.len() < 14 => {
            let new = d.add_device(r);
            born.push(new);
        }
        (8, _) if r.gen_bool(0.4) => {
            let device = st.members[&d.me].devices.keys().collect::<Vec<_>>().choose(r).unwrap().to_string();
            let _ = d.log.act(&d.key, Action::RemoveDevice { member: d.me.clone(), device });
        }
        (9, _) => {
            let words = d.words();
            match words.choose(r) {
                Some(w) if r.gen_bool(0.7) => drop(if r.gen_bool(0.5) { d.agree(w) } else { d.refuse(w) }),
                _ => drop(d.new_words(&key(r))),
            }
        }
        _ => drop(d.new_key(r)),
    }
}

/// Someone who has lost all devices: the words let a new one in and all others out.
fn recover(zone: &Log, phrase: &DeviceKey, r: &mut StdRng) -> Option<Dev> {
    let (me, by) = zone.find_recovery(phrase)?;
    let mut log = zone.clone();
    let ops = sharezone_accountless::join::come_back(&mut log, phrase, &key(r), "new").ok()?;
    let new = ops.device;
    Some(Dev { key: new, recovery: by, log, me })
}

/// A phone lost its owner's trust; what it may and may not do about the words.
#[test]
fn new_recovery_words() {
    let r = &mut StdRng::seed_from_u64(20);
    let mut anna = Dev::creator(r);
    let mut pc = anna.admit(r, Member);
    let (first, second, third) = (key(r), key(r), key(r));
    let mut phone = pc.add_device(r);
    sync(&mut [&mut anna, &mut pc, &mut phone]);
    let w = pc.new_words(&first).unwrap();
    assert!(pc.log.find_recovery(&first).is_some() && pc.log.find_recovery(&second).is_none());
    sync(&mut [&mut anna, &mut pc, &mut phone]);
    assert_eq!(anna.log.words(&pc.me).keys().collect::<Vec<_>>(), [&w]);
    assert!(anna.refuse(&w).is_err() && anna.agree(&w).is_err(), "someone else's");
    // The phone was there before. It could refuse them, but its user agrees.
    assert!(!phone.log.relies(&phone.key.id(), &w));
    let mut angry = phone.copy();
    angry.refuse(&w).unwrap();
    assert!(angry.words().is_empty() && angry.log.find_recovery(&first).is_none());
    phone.agree(&w).unwrap();
    let mut later = phone.add_device(r);
    sync(&mut [&mut anna, &mut pc, &mut phone, &mut later]);
    // From now on, neither the phone nor what it let in can take them away.
    for d in [&mut phone, &mut later] {
        let mut d = d.copy();
        let _ = d.refuse(&w);
        d.remove_device(&pc.key).unwrap();
        assert_eq!(d.words(), [w.clone()]);
    }
    // Words made on the stolen phone: the PC says no to them and to the phone.
    let bad = phone.new_words(&second).unwrap();
    let theirs = recover(&phone.log, &second, r).unwrap();
    give(&phone.log, &mut pc.log);
    pc.refuse(&bad).unwrap();
    pc.remove_device(&phone.key).unwrap();
    give(&theirs.log, &mut pc.log);
    assert_eq!(pc.words(), [w.clone()]);
    assert!(pc.log.find_recovery(&second).is_none());
    assert!(!pc.log.state().devices().contains(&theirs.key.id()), "let in by words that don't count");
    // All gone: the words bring the person back.
    let mut back = recover(&pc.log, &first, r).unwrap();
    assert_eq!(back.log.state().members[&pc.me].devices.keys().cloned().collect::<Vec<_>>(), [back.key.id()]);
    assert_eq!(back.words(), [w.clone()]);
    // The original key is above all that.
    back.new_words(&third).unwrap();
    let mut log = back.log.clone();
    log.act(&pc.recovery, Action::Refuse { member: pc.me.clone(), key: w.clone() }).unwrap();
    assert!(!log.words(&pc.me).contains_key(&w));
}

/// Nobody can pass off the words of someone else, or a copy that says something different.
#[test]
fn words_of_others() {
    let r = &mut StdRng::seed_from_u64(21);
    let mut anna = Dev::creator(r);
    let mut bob = anna.admit(r, Member);
    let phrase = key(r);
    let words = Words::new(&anna.log.zone, &anna.me, &phrase.id()).unwrap();
    assert!(words.are(&anna.log.zone, &phrase.id()) && !words.are(&anna.log.zone, &key(r).id()));
    let claim = Action::Words { member: bob.me.clone(), words: words.clone(), told: BTreeMap::new() };
    assert!(bob.log.act(&bob.key, claim).is_err());
    let mut changed = serde_json::to_value(&words).unwrap();
    changed["tag"] = "ab".repeat(32).into();
    let changed: Words = serde_json::from_value(changed).unwrap();
    assert!(anna.log.act(&anna.key, Action::Words { member: anna.me.clone(), words: changed, told: BTreeMap::new() }).is_err());
    anna.log.act(&anna.key, Action::Words { member: anna.me.clone(), words, told: BTreeMap::new() }).unwrap();
}

/// A thief has one of two devices, whose user had agreed to the words made on the other. With it,
/// they make up what they like, as if they had seen as little as they like. The words still bring
/// the owner back, and then the thief is out for good.
#[test]
fn a_thief_cant_take_the_words_away() {
    let mut made_up = 0;
    for seed in seeds(120) {
        let r = &mut StdRng::seed_from_u64(9000 + seed);
        let mut anna = Dev::creator(r);
        let mut one = anna.admit(r, Member);
        let mut two = one.add_device(r);
        // The stolen one let the other in.
        let mut elder = r.gen_bool(0.5);
        if elder {
            std::mem::swap(&mut one, &mut two);
        }
        sync(&mut [&mut anna, &mut one, &mut two]);
        let mut then = vec![two.log.clone()];
        let phrase = key(r);
        let w = one.new_words(&phrase).unwrap();
        sync(&mut [&mut anna, &mut one, &mut two]);
        then.push(two.log.clone());
        if r.gen_bool(0.5) {
            two.agree(&w).unwrap();
        } else {
            // Or it's one that came later.
            two = one.add_device(r);
            then = vec![two.log.clone()];
            elder = false;
        }
        sync(&mut [&mut anna, &mut one, &mut two]);
        then.push(two.log.clone());
        let attack = |r: &mut StdRng, then: &[Log], thieves: &mut Vec<DeviceKey>, words: &mut Vec<DeviceKey>| -> Vec<Op> {
            let mut ops = vec![];
            for _ in 0..3 {
                let log = then.choose(r).unwrap().clone();
                let mut evil = Dev { key: key_of(thieves.choose(r).unwrap()), recovery: key(r), log, me: one.me.clone() };
                for _ in 0..8 {
                    match r.gen_range(0..8) {
                        0 | 1 => {
                            let p = key(r);
                            if evil.new_words(&p).is_ok() {
                                words.push(p);
                            }
                        }
                        2 => drop(evil.refuse(&w)),
                        3 => {
                            let all = evil.words();
                            let k = all.choose(r).cloned().unwrap_or_default();
                            let _ = if r.gen_bool(0.7) { evil.agree(&k) } else { evil.refuse(&k) };
                        }
                        4 => {
                            let d = evil.log.state().members.get(&evil.me).and_then(|m| m.devices.keys().collect::<Vec<_>>().choose(r).map(|d| d.to_string()));
                            let _ = d.map(|device| evil.log.act(&evil.key, Action::RemoveDevice { member: evil.me.clone(), device }));
                        }
                        5 => {
                            let k = key(r);
                            let card = Card::new(&evil.log.zone, &one.recovery.id(), &k, "thief");
                            if evil.log.act(&evil.key, Action::AddDevice { member: evil.me.clone(), card }).is_ok() {
                                evil.key = key_of(&k);
                                thieves.push(k);
                            }
                        }
                        6 => {
                            if let Some(back) = words.choose(r).map(key_of).and_then(|p| recover(&evil.log, &p, r)) {
                                thieves.push(key_of(&back.key));
                                evil = Dev { recovery: key(r), ..back };
                            }
                        }
                        // One of their own that knows something else.
                        _ => evil.key = key_of(thieves.choose(r).unwrap()),
                    }
                }
                ops.extend(evil.log.ops().map(|(_, o)| o.clone()));
            }
            ops
        };
        let (mut thieves, mut theirs) = (vec![key_of(&two.key)], vec![]);
        let hear = |log: &mut Log, ops: Vec<Op>| ops.into_iter().for_each(|o| drop(log.add(o).unwrap()));
        let mut zone = anna.log.clone();
        let before = zone.len();
        let ops = attack(r, &then, &mut thieves, &mut theirs);
        hear(&mut zone, ops);
        made_up += zone.len() - before;
        assert!(zone.state().members[&one.me].words.contains(&w), "seed {seed}: the words are gone");
        let back = recover(&zone, &phrase, r).unwrap_or_else(|| panic!("seed {seed}: the words don't help"));
        let good = |log: &Log| {
            let m = &log.state().members[&one.me];
            if elder {
                // It can claim to have had its own words before that, and then these can't be
                // refused: the thief may come back, but so may the owner.
                assert!(m.words.contains(&w), "seed {seed}");
                return;
            }
            assert_eq!(m.devices.keys().cloned().collect::<Vec<_>>(), [back.key.id()], "seed {seed}");
            assert_eq!(m.words, BTreeSet::from([w.clone()]), "seed {seed}");
        };
        good(&back.log);
        // They go on, knowing of it or not.
        then.push(back.log.clone());
        then.push(zone);
        let mut zone = back.log.clone();
        let ops = attack(r, &then, &mut thieves, &mut theirs);
        hear(&mut zone, ops);
        good(&zone);
    }
    println!("{made_up} ops made up");
}

/// What a later version of ShareZone may add.
#[test]
fn ops_from_a_later_version() {
    let r = &mut StdRng::seed_from_u64(22);
    let mut anna = Dev::creator(r);
    let mut bob = anna.admit(r, Member);
    // By hand, since this version doesn't know how to make one.
    let mut later = Op::sign(&anna.key, &Body { parents: BTreeSet::new(), action: Action::RemoveDevice { member: anna.me.clone(), device: "x".into() } });
    let body = serde_json::json!({ "parents": [bob.log.ops().last().unwrap().0], "t": "paint", "color": "green" });
    later.body = serde_json::to_vec(&body).unwrap();
    assert!(anna.log.clone().add(later.clone()).is_err(), "signed for something else");
    let bytes = [b"sharezone/v2/op\0".as_slice(), anna.key.id().as_bytes(), &later.body].concat();
    later.signature = anna.key.sign(&bytes);
    let state = bob.log.state();
    // It changes nothing here, but what comes after it still finds its place, and it's passed on.
    let key = Body { parents: BTreeSet::from([later.id()]), action: Action::Promote { under: anna.log.root().clone(), member: bob.me.clone() } };
    let next = Op::sign(&anna.key, &key);
    assert_eq!(bob.log.add(next).unwrap(), Added::Waiting);
    assert_eq!(bob.log.add(later.clone()).unwrap(), Added::New);
    assert!(bob.log.ops().any(|(_, o)| *o == later));
    assert_ne!(bob.log.state(), state);
    assert_eq!(bob.sees(&bob), Some(Owner));
    // One that matters needs a zone that an owner has raised. Then this version keeps still.
    assert_eq!(bob.log.version(), 1);
    let mut carl = anna.admit(r, Member);
    assert!(carl.log.act(&carl.key, Action::Version { under: carl.me.clone(), version: VERSION + 1 }).is_err(), "only owners");
    let under = anna.own().unwrap();
    anna.log.act(&anna.key, Action::Version { under, version: VERSION + 1 }).unwrap();
    give(&anna.log, &mut carl.log);
    assert_eq!(carl.log.version(), VERSION + 1);
    let leave = Action::Revoke { under: carl.me.clone(), claims: BTreeSet::from([carl.me.clone()]) };
    assert!(matches!(carl.log.act(&carl.key, leave), Err(Error::Outdated)));
}

/// `SEEDS=<from>..<to>` tries others than the usual ones.
fn seeds(n: u64) -> std::ops::Range<u64> {
    let given = std::env::var("SEEDS").ok().and_then(|s| s.split_once("..").map(|(a, b)| a.parse().unwrap()..b.parse().unwrap()));
    given.unwrap_or(0..n)
}

/// Random zones: devices act on what they know and sometimes hear from another one.
fn random_zone(seed: u64, steps: usize) -> (Vec<Dev>, StdRng) {
    let mut r = StdRng::seed_from_u64(seed);
    let mut devs = vec![Dev::creator(&mut r)];
    for _ in 0..steps {
        let i = r.gen_range(0..devs.len());
        if r.gen_bool(0.35) && devs.len() > 1 {
            let j = r.gen_range(0..devs.len());
            let from = devs[j].log.clone();
            give(&from, &mut devs[i].log);
        } else {
            let mut born = std::mem::take(&mut devs);
            let mut d = born.swap_remove(i);
            random_action(&mut d, &mut r, &mut born);
            born.push(d);
            devs = born;
        }
    }
    (devs, r)
}

fn everything(devs: &[Dev]) -> Vec<Op> {
    let all: BTreeMap<OpId, Op> = devs.iter().flat_map(|d| d.log.ops().map(|(i, o)| (i.clone(), o.clone()))).collect();
    all.into_values().collect()
}

fn build(genesis: &Op, ops: &[Op]) -> Log {
    let mut log = Log::from_genesis(genesis.clone()).unwrap();
    for op in ops.iter().filter(|o| *o != genesis) {
        log.add(op.clone()).unwrap();
    }
    log
}

#[test]
fn any_order_gives_the_same_zone() {
    let (mut people, mut owners, mut without_owner) = (0, 0, 0);
    for seed in seeds(60) {
        let (devs, mut r) = random_zone(1000 + seed, 70);
        let mut ops = everything(&devs);
        let genesis = devs[0].log.ops().next().unwrap().1.clone();
        let first = build(&genesis, &ops);
        assert_eq!(first.len(), ops.len(), "all found their place");
        let (state, key): (State, _) = (first.state(), first.current_key());
        for _ in 0..3 {
            ops.shuffle(&mut r);
            let log = build(&genesis, &ops);
            assert_eq!((log.state(), log.current_key()), (state.clone(), key.clone()), "seed {seed}");
        }
        people += state.members.len();
        let n = state.members.values().filter(|m| m.role == Owner).count();
        owners += n;
        without_owner += usize::from(n == 0);
        // Whoever can make keys can always agree on one.
        if let Some(d) = devs.iter().find(|d| state.members.get(&d.me).is_some_and(|m| m.role >= Member && m.devices.contains_key(&d.key.id()))) {
            let mut d = Dev { key: DeviceKey::from_seed(&d.key.seed()), recovery: key_of(&d.recovery), log: first, me: d.me.clone() };
            d.new_key(&mut r).unwrap();
            assert!(d.log.current_key().is_some());
        }
    }
    println!("60 zones: {people} people, {owners} owners, {without_owner} zones left without an owner");
    assert!(people > 60 && owners > 30, "the runs should lead somewhere");
}

fn key_of(k: &DeviceKey) -> DeviceKey {
    DeviceKey::from_seed(&k.seed())
}

/// The creator removes an owner. Whatever that one then makes up, on any old state, changes
/// nothing for the others.
#[test]
fn nothing_a_removed_owner_makes_up_counts() {
    let (mut tried, mut made_up) = (0, 0);
    for seed in seeds(200) {
        let (devs, mut r) = random_zone(5000 + seed, 50);
        let ops = everything(&devs);
        let genesis = devs[0].log.ops().next().unwrap().1.clone();
        let mut full = build(&genesis, &ops);
        let st = full.state();
        let root = full.root().clone();
        // The creator, still holding the root and with a device that is in, and another owner.
        let Some(creator) = devs.iter().find(|d| d.me == root && st.members.get(&root).is_some_and(|m| m.claims.contains(&root) && m.devices.contains_key(&d.key.id()))) else { continue };
        let Some(bad) = devs.iter().find(|d| d.me != root && st.members.get(&d.me).is_some_and(|m| m.role == Owner && m.devices.contains_key(&d.key.id()))) else { continue };
        let claims = full.claims_of(&bad.me);
        full.act(&creator.key, Action::Revoke { under: root.clone(), claims }).unwrap();
        full.act(&creator.key, Action::Key { key: "ab".repeat(32), sealed: full.state().devices().into_iter().map(|d| (d, String::new())).collect() }).unwrap();
        let (state, key) = (full.state(), full.current_key());
        assert!(key.is_some() && !state.members.contains_key(&bad.me));
        // Starting from its own old copy and from everything just before the removal.
        for log in [bad.log.clone(), build(&genesis, &ops)] {
            let mut evil = Dev { key: key_of(&bad.key), recovery: key_of(&bad.recovery), log, me: bad.me.clone() };
            let mut helpers = vec![];
            for _ in 0..25 {
                random_action(&mut evil, &mut r, &mut helpers);
            }
            for h in &mut helpers {
                let log = evil.log.clone();
                give(&log, &mut h.log);
                random_action(h, &mut r, &mut vec![]);
                give(&h.log, &mut evil.log);
            }
            let mut after = full.clone();
            give(&evil.log, &mut after);
            made_up += after.len() - full.len();
            assert_eq!((after.state(), after.current_key()), (state.clone(), key.clone()), "seed {seed}");
        }
        tried += 1;
    }
    println!("{tried} removed owners made up {made_up} ops");
    assert!(tried >= 40 && made_up > 20 * tried, "only {tried}, {made_up}");
}

#[test]
fn how_long_a_large_log_takes() {
    let r = &mut StdRng::seed_from_u64(9);
    let mut anna = Dev::creator(r);
    for _ in 0..75 {
        let b = anna.admit(r, Member);
        anna.new_key(r).unwrap();
        anna.remove(&b).unwrap();
        anna.new_key(r).unwrap();
    }
    let ops: Vec<Op> = anna.log.ops().map(|(_, o)| o.clone()).collect();
    let t = std::time::Instant::now();
    let log = build(&ops[0], &ops);
    let load = t.elapsed();
    let t = std::time::Instant::now();
    assert!(log.current_key().is_some());
    println!("{} ops: loading {load:?}, state and key {:?}, {} KB", ops.len(), t.elapsed(), ops.iter().map(|o| o.body.len() + 128).sum::<usize>() / 1024);
}
