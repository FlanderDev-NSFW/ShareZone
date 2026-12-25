//! What can only be seen from the inside: a real mailbox server, and zones on it.

use sharezone_proto::ZoneRole::{Member, Owner};
use sharezone_server::mailbox::Limits;

use crate::{
    Error,
    disk::Disk,
    join::{Invite, Kind, Link},
    log::{Action, Body, Op, VERSION},
    mailbox::Mailbox,
    zone::Zone,
};
#[path = "../tests/common/mod.rs"]
mod common;
use common::*;
use sharezone_core::store::now_ms;
use sharezone_proto::DeviceAddr;

/// As if the server had named every mailbox. Everyone twice.
async fn round(zones: &mut [&mut Zone]) {
    for _ in 0..2 {
        for z in zones.iter_mut() {
            z.look_in(None, false);
            match z.sync().await {
                Ok(()) | Err(Error::Full) => {}
                Err(e) => panic!("{e}"),
            }
        }
    }
}

async fn fill(h: &Host, by: &Zone) {
    let m = Mailbox::new(&h.url, by.current().unwrap().1.as_slice());
    let mut n = 0;
    while m.put(&format!("{n}{}", "x".repeat(900))).await.is_ok() {
        n += 1;
    }
    assert!(matches!(m.put(&"one more").await, Err(Error::Full)));
}

async fn three(h: &Host) -> [Zone; 3] {
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let mut eve = person(&mut anna, Member, "Eve").await;
    round(&mut [&mut anna, &mut bob, &mut eve]).await;
    [anna, bob, eve]
}

fn small() -> Limits {
    Limits { box_bytes: 128 << 10, ..Default::default() }
}

#[tokio::test]
async fn whoever_fills_the_mailbox_can_be_removed() {
    let h = host_at("127.0.0.1:0", small()).await;
    let [mut anna, mut bob, mut eve] = three(&h).await;
    fill(&h, &eve).await;
    // What has to do with who is in the zone gets around anyway.
    let bobs = me(&bob);
    anna.promote(&bobs).unwrap();
    assert!(matches!(anna.sync().await, Err(Error::Full)));
    round(&mut [&mut bob]).await;
    assert_eq!(bob.log.state().members[&bobs].role, Owner);
    // Bob removes Eve, and there's a new mailbox that she knows nothing of.
    bob.remove(&me(&eve)).unwrap();
    bob.sync().await.unwrap();
    round(&mut [&mut anna, &mut bob, &mut eve]).await;
    assert_eq!(anna.current().map(|c| c.0), bob.current().map(|c| c.0));
    assert_ne!(anna.current().map(|c| c.0), eve.current().map(|c| c.0));
    anna.share(file("a.txt"), now_ms() + 3_600_000).unwrap();
    anna.sync().await.unwrap();
    bob.sync().await.unwrap();
    assert_eq!(bob.files().len(), 1);
}

/// Without anybody meaning any harm.
#[tokio::test]
async fn a_full_mailbox_is_replaced_after_a_while() {
    let h = host_at("127.0.0.1:0", small()).await;
    let [mut anna, mut bob, mut eve] = three(&h).await;
    anna.share(file("old.txt"), now_ms() + 3_600_000).unwrap();
    round(&mut [&mut anna, &mut bob, &mut eve]).await;
    let before = anna.current().unwrap().0;
    fill(&h, &eve).await;
    anna.share(file("new.txt"), now_ms() + 3_600_000).unwrap();
    assert!(matches!(anna.sync().await, Err(Error::Full)), "not at once");
    assert_eq!(anna.current().unwrap().0, before);
    // An hour later.
    anna.backdate_keys(3_600_000);
    anna.sync().await.unwrap();
    assert_ne!(anna.current().unwrap().0, before);
    round(&mut [&mut bob, &mut eve]).await;
    for z in [&bob, &eve] {
        assert_eq!((z.current().map(|c| c.0), z.files().len()), (anna.current().map(|c| c.0), 2));
    }
}

/// Eve makes a key that only some can open.
#[tokio::test]
async fn a_key_that_was_sealed_badly() {
    let h = host().await;
    let [mut anna, mut bob, mut eve] = three(&h).await;
    eve.renew_key().unwrap();
    let (id, _) = eve.current().unwrap();
    let ops: Vec<Op> = eve.log.ops().map(|(_, o)| o.clone()).collect();
    let good = ops.last().unwrap();
    let mut body: Body = serde_json::from_slice(&good.body).unwrap();
    let Action::Key { sealed, .. } = &mut body.action else { panic!() };
    let annas = sealed[&anna.key.id()].clone();
    sealed.insert(bob.key.id(), annas);
    let bad = Op::sign(&eve.key, &body);
    // Her own log has the good one; the others get to see only this.
    let secret = eve.current().unwrap().1;
    for (box_, m) in [(anna.current().unwrap().1, serde_json::json!({ "t": "next", "op": bad })), (secret, serde_json::json!({ "t": "ops", "ops": &ops[..ops.len() - 1] })), (eve.current().unwrap().1, serde_json::json!({ "t": "ops", "ops": [bad] }))] {
        Mailbox::new(&h.url, box_.as_slice()).put(&m).await.unwrap();
    }
    anna.sync().await.unwrap();
    assert_eq!(anna.current().unwrap().0, id);
    bob.sync().await.unwrap();
    assert_ne!(bob.current().map(|c| c.0), Some(id.clone()));
    round(&mut [&mut anna, &mut bob]).await;
    assert_eq!(bob.current().map(|c| c.0), anna.current().map(|c| c.0));
}

fn at(z: &mut Zone, transport: &str) {
    z.set_presence(Some((transport.into(), DeviceAddr { relay_url: None, direct_addrs: vec![], updated_at: 0 })));
}

#[tokio::test]
async fn a_copy_gets_keys_of_its_own_but_a_backup_keeps_them() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    at(&mut bob, "b1");
    bob.sync().await.unwrap();
    let disk = Disk::open(None, None).unwrap();
    disk.save(&bob).unwrap();
    for t in ["b2", "b3"] {
        at(&mut bob, t);
        bob.sync().await.unwrap();
    }

    // Bob's computer broke. From a backup, it hears what it said later, but nobody answers.
    let mut back = disk.load(&bob.log.zone).unwrap();
    for _ in 0..4 {
        at(&mut back, "zz");
        back.sync().await.unwrap();
        assert!(!back.is_copied());
    }
    assert!(!back.is_contradicted());

    // It didn't break, both are in use. Both see it, and only one of them goes.
    for _ in 0..6 {
        for (z, t) in [(&mut bob, "b3"), (&mut back, "zz")] {
            if z.is_contradicted() && !z.is_copied() {
                at(z, t);
            }
            z.sync().await.unwrap();
        }
    }
    assert!(back.is_copied() && !bob.is_copied());
    let old = bob.key.id();
    back.split_off().unwrap();
    at(&mut back, "zz");
    assert_eq!(bob.key.id(), old);
    round(&mut [&mut back, &mut bob, &mut anna]).await;
    assert!(!back.is_copied() && !bob.is_copied() && !bob.is_contradicted());
    let bobs: Vec<String> = anna.log.state().members[&me(&bob)].devices.values().cloned().collect();
    assert!(bobs.len() == 2 && bobs.contains(&"Bob".into()) && bobs.contains(&"Bob (copy)".into()), "{bobs:?}");
    assert_eq!(anna.presence(&old).unwrap().transport, "b3");
    assert_eq!(anna.presence(&back.key.id()).unwrap().transport, "zz");
    assert_eq!(back.current().map(|c| c.0), anna.current().map(|c| c.0));
}

/// What this version does in a zone that has the rules of a later one.
#[tokio::test]
async fn an_outdated_device_keeps_still() {
    let h = host().await;
    let [mut anna, mut bob, _] = three(&h).await;
    let link = Invite::new(&anna, Kind::Person(Member), SOON).unwrap().link.to_string();
    let link_ok: Link = link.parse().unwrap();
    assert_eq!(link_ok.to_string(), link);
    let under = me(&anna);
    anna.log.act(&anna.key, Action::Version { under, version: VERSION + 1 }).unwrap();
    assert!(matches!(anna.sync().await, Err(Error::Outdated)));
    let all: Vec<Op> = anna.log.ops().map(|(_, o)| o.clone()).collect();
    Mailbox::new(&h.url, bob.current().unwrap().1.as_slice()).put(&serde_json::json!({ "t": "ops", "ops": all })).await.unwrap();
    assert!(matches!(bob.sync().await, Err(Error::Outdated)));
    assert!(bob.is_in() && bob.is_outdated());
    assert!(matches!(Invite::new(&bob, Kind::Device, SOON), Err(Error::Outdated)));
    assert!(matches!(bob.leave(), Err(Error::Outdated)));
    let n = h.server.dump().iter().map(|(_, i)| i.len()).sum::<usize>();
    let _ = bob.sync().await;
    assert_eq!(h.server.dump().iter().map(|(_, i)| i.len()).sum::<usize>(), n);
}

/// Someone makes a new key, the server goes away before the others hear of it, and then they leave.
#[tokio::test]
async fn leaving_from_a_mailbox_that_nobody_knows() {
    let h = host().await;
    let [mut anna, mut bob, mut eve] = three(&h).await;
    let bobs = me(&bob);
    bob.renew_key().unwrap();
    bob.leave().unwrap();
    bob.sync().await.unwrap();
    round(&mut [&mut anna, &mut eve]).await;
    for z in [&anna, &eve] {
        assert!(!z.log.state().members.contains_key(&bobs));
    }
    assert_eq!(anna.current().map(|c| c.0), eve.current().map(|c| c.0));
    assert_ne!(anna.current().map(|c| c.0), bob.current().map(|c| c.0));
}
