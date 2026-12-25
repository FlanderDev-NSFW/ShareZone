//! What the apps need on top: names, settings, roles, leaving, recovery, and other zones.

mod common;

use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};

use common::*;
use sharezone_accountless::{
    Error,
    join::{Extra, Invite, Join, Kind, Link, Purpose},
    phrase as words,
    transfer::{by_path, Config, Offer, Online, Verdict, by_policy},
    zone::Zone,
};
use sharezone_core::RequestPolicy::{AlwaysAsk, AlwaysAuto};
use sharezone_crypto::hash;
use sharezone_proto::ZoneRole;

/// Everyone hears of everything.
async fn round(zones: &mut [&mut Zone]) {
    for _ in 0..3 {
        for z in zones.iter_mut() {
            z.sync().await.unwrap();
        }
    }
}

fn names(z: &Zone) -> Vec<(String, ZoneRole)> {
    z.people().into_iter().map(|p| (p.name, p.role)).collect()
}

#[tokio::test]
async fn settings_and_who_may_change_them() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = person(&mut anna, ZoneRole::Member, "Bob").await;
    assert!(bob.change_settings(|s| s.name = "Bob's".into()).is_err());
    anna.change_settings(|s| (s.name, s.days) = ("Holidays".into(), 30)).unwrap();
    assert!(anna.change_settings(|s| s.days = 0).is_err());
    assert!(anna.change_settings(|s| s.name = " ".into()).is_err());
    round(&mut [&mut anna, &mut bob]).await;
    assert_eq!((bob.log.settings().name, bob.log.settings().days), ("Holidays".into(), 30));
    // Two at once: everyone ends up with the same one.
    let bob_id = me(&bob);
    anna.promote(&bob_id).unwrap();
    round(&mut [&mut anna, &mut bob]).await;
    anna.change_settings(|s| s.days = 1).unwrap();
    bob.change_settings(|s| s.days = 2).unwrap();
    round(&mut [&mut anna, &mut bob]).await;
    assert_eq!(anna.log.settings(), bob.log.settings());
    // Those of a removed owner that the remover hadn't seen don't count.
    anna.change_settings(|s| s.days = 5).unwrap();
    round(&mut [&mut anna, &mut bob]).await;
    bob.change_settings(|s| s.name = "Mine now".into()).unwrap();
    anna.remove(&bob_id).unwrap();
    bob.sync().await.unwrap();
    anna.sync().await.unwrap();
    assert_eq!((anna.log.settings().name.as_str(), anna.log.settings().days), ("Holidays", 5));
}

#[tokio::test]
async fn roles_removing_and_leaving() {
    use ZoneRole::*;
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let mut carl = person(&mut anna, Viewer, "Carl").await;
    let (a, b, c) = (me(&anna), me(&bob), me(&carl));
    anna.set_role(&b, Owner).unwrap();
    anna.set_role(&c, Owner).unwrap();
    round(&mut [&mut anna, &mut bob, &mut carl]).await;
    assert_eq!(names(&anna), [("Anna".into(), Owner), ("Bob".into(), Owner), ("Carl".into(), Owner)]);
    let who = |z: &Zone, m: &str| z.people().into_iter().find(|p| p.member == m).map(|p| (p.can_remove, p.removers)).unwrap();
    assert_eq!(who(&bob, &c), (false, vec!["Anna".into()]), "only Anna can remove Carl");
    assert_eq!(who(&anna, &c), (true, vec![]));
    assert_eq!(who(&bob, &a), (false, vec![]), "nobody can remove the creator");
    assert!(bob.remove(&c).is_err() && bob.set_role(&c, Viewer).is_err() && anna.set_role(&a, Member).is_err());
    // No owner any more, and then removed by the other one.
    anna.set_role(&c, Viewer).unwrap();
    round(&mut [&mut anna, &mut bob, &mut carl]).await;
    assert_eq!(names(&carl), [("Carl".into(), Viewer), ("Anna".into(), Owner), ("Bob".into(), Owner)]);
    assert_eq!(who(&bob, &c), (true, vec!["Anna".into()]));
    // An owner leaves, then the creator does.
    bob.leave().unwrap();
    round(&mut [&mut bob, &mut anna, &mut carl]).await;
    assert_eq!(names(&anna), [("Anna".into(), Owner), ("Carl".into(), Viewer)]);
    assert!(anna.current().is_some() && anna.current() == carl.current());
    assert!(!anna.log.current_key().map(|(_, k)| bob.addresses().len() > 1 && Some(k) == bob.current().map(|c| c.0)).unwrap(), "Bob has no key any more");
    anna.set_role(&c, Owner).unwrap();
    round(&mut [&mut anna, &mut carl]).await;
    anna.leave().unwrap();
    round(&mut [&mut anna, &mut carl]).await;
    assert_eq!(names(&carl), [("Carl".into(), Owner)]);
    carl.change_settings(|s| s.days = 3).unwrap();
}

#[tokio::test]
async fn back_in_with_the_phrase() {
    let h = host().await;
    let text = words::new();
    let secret = words::key(&text).unwrap();
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = join(&mut anna, Kind::Person(ZoneRole::Member), "Bob", &secret).await;
    let bobs_pc = join(&mut bob, Kind::Device, "PC", &secret).await;
    let mut carl = person(&mut anna, ZoneRole::Viewer, "Carl").await;
    round(&mut [&mut anna, &mut bob, &mut carl]).await;
    let b = me(&bob);

    let try_with = async |carl: &mut Zone, key: sharezone_crypto::DeviceKey| {
        let mut invite = Invite::new(carl, Kind::Recover, SOON).unwrap();
        let link: Link = format!("Here, Bob: {}.", invite.link).parse().unwrap();
        assert_eq!(link.purpose, Purpose::Recover);
        assert!(Join::start(&link, &user("Bob", &phrase().id()), None, SOON).await.is_err(), "needs the phrase");
        let mut j = Join::start(&link, &user("New phone", &phrase().id()), Some(key), SOON).await.unwrap();
        let (ours, theirs) = tokio::join!(invite.wait(), j.code());
        assert_eq!(ours.unwrap().1, theirs.unwrap());
        tokio::join!(j.finish(), invite.confirm(carl, None))
    };
    let (j, i) = try_with(&mut carl, phrase()).await;
    assert!(matches!((j.err(), i), (Some(Error::WrongPhrase), Err(Error::WrongPhrase))));
    assert_eq!(names(&carl).len(), 3);

    // Even a viewer can help. The role stays, the old devices are out.
    let (j, i) = try_with(&mut carl, words::key(&text).unwrap()).await;
    let mut phone = j.unwrap().zone;
    assert_eq!(i.unwrap(), b);
    round(&mut [&mut carl, &mut anna, &mut phone, &mut bob]).await;
    let p = anna.people().into_iter().find(|p| p.member == b).unwrap();
    assert_eq!((p.name.as_str(), p.role, p.devices.into_values().collect::<Vec<_>>()), ("Bob", ZoneRole::Member, vec!["New phone".to_string()]));
    assert!(!bob.is_in() && phone.is_in() && anna.is_in() && carl.is_in() && anna.log.member_of(&bobs_pc.key.id()).is_none());
    assert_ne!(bob.current().map(|c| c.0), anna.current().map(|c| c.0));
    assert_eq!(phone.current(), anna.current());
    phone.share(file("a.txt"), sharezone_core::store::now_ms() + 60_000).unwrap();

    // Once removed from the zone, the phrase doesn't help either.
    anna.remove(&b).unwrap();
    round(&mut [&mut anna, &mut carl]).await;
    let (j, i) = try_with(&mut carl, words::key(&text).unwrap()).await;
    assert!(j.is_err() && i.is_err());
    assert_eq!(names(&anna).len(), 2);
    phone.sync().await.unwrap();
    assert!(!phone.is_in());
}

#[tokio::test]
async fn another_device_gets_all_zones() {
    let h = host().await;
    let anna = user("Anna", &phrase().id());
    let mut zones: Vec<Zone> = ["Home", "Work", "Club"].iter().map(|n| Zone::create(&h.url, n, &anna).unwrap()).collect();
    let (first, rest) = zones.split_first_mut().unwrap();
    let mut invite = Invite::new(first, Kind::Device, SOON).unwrap();
    let link = invite.link.clone();
    let mut others: Vec<Invite> = rest.iter().map(|z| Invite::new(z, Kind::Device, SOON).unwrap()).collect();
    let extra = Extra { name: anna.name.clone(), phrase: anna.phrase.clone(), links: others.iter().map(|i| i.link.to_string()).collect() };
    let theirs = async {
        let blank = user("Laptop", "");
        let mut j = Join::start(&link, &blank, None, SOON).await.unwrap();
        j.code().await.unwrap();
        let got = j.finish().await.unwrap();
        assert_eq!((&got.me.name, &got.me.phrase, got.me.device.as_str()), (&anna.name, &anna.phrase, "Laptop"));
        let mut all = vec![got.zone];
        for l in &got.links {
            let mut j = Join::start(l, &got.me, None, SOON).await.unwrap();
            j.code().await.unwrap();
            all.push(j.finish().await.unwrap().zone);
        }
        all
    };
    let ours = async {
        invite.wait().await.unwrap();
        invite.confirm(first, Some(extra)).await.unwrap();
        for (z, mut i) in rest.iter_mut().zip(others.drain(..)) {
            i.wait().await.unwrap();
            i.confirm(z, None).await.unwrap();
        }
    };
    let (laptop, ()) = tokio::join!(theirs, ours);
    assert_eq!(laptop.iter().map(|z| z.log.name()).collect::<Vec<_>>(), ["Home", "Work", "Club"]);
    for z in &laptop {
        assert_eq!(z.people()[0].devices.values().map(String::as_str).collect::<BTreeSet<_>>(), BTreeSet::from(["Anna", "Laptop"]));
    }
}

/// A JPEG with a location in it, made of the parts that matter.
fn photo() -> Vec<u8> {
    let mut tiff = b"II*\0\x08\0\0\0\x01\0\x25\x88\x04\0\x01\0\0\0\x1a\0\0\0\0\0\0\0".to_vec();
    tiff.extend(b"\x01\0\x01\0\x02\0\x02\0\0\0N\0\0\0\0\0\0\0");
    let mut j = vec![0xff, 0xd8, 0xff, 0xe1];
    j.extend(((tiff.len() + 8) as u16).to_be_bytes());
    j.extend(b"Exif\0\0");
    j.extend(tiff);
    j.extend([0xff, 0xda]);
    j.extend((0..100_000u32).map(|i| (i % 251) as u8));
    j
}

fn config(dir: &Path, rules: sharezone_accountless::transfer::Rules) -> Config {
    Config { relay_url: None, relay_code: None, relay_only: false, download_dir: dir.join("in"), rules, disk: None, open: by_path() }
}

#[tokio::test]
async fn many_files_moved_and_without_location() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let bob = person(&mut anna, ZoneRole::Member, "Bob").await;
    let dir = tempfile::tempdir().unwrap();
    let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let b = busy.clone();
    let rules: sharezone_accountless::transfer::Rules = Arc::new(move |own| {
        assert!(!own);
        let v = if b.load(std::sync::atomic::Ordering::SeqCst) { Verdict::Refuse("the battery is low".into()) } else { Verdict::Give };
        Box::pin(std::future::ready(v))
    });
    let (anna, _a) = Online::start(anna, config(&dir.path().join("a"), rules)).await.unwrap();
    let (bob, _b) = Online::start(bob, config(&dir.path().join("b"), by_policy(AlwaysAuto))).await.unwrap();
    let mut offers = vec![];
    for i in 0..300 {
        let path = dir.path().join(format!("{i}.jpg"));
        let data = [photo(), vec![(i % 256) as u8, (i / 256) as u8]].concat();
        std::fs::write(&path, &data).unwrap();
        let (blake3, size) = sharezone_core::gps::hash_stripped(&data[..]).unwrap();
        assert_ne!(blake3, hash::blake3(&data), "there was a location in it");
        let mut meta = file(&format!("{i}.jpg"));
        (meta.size, meta.blake3, meta.mime) = (size, hex::encode(blake3), "image/jpeg".into());
        offers.push(Offer { entry: uuid::Uuid::now_v7(), path, meta, valid: Duration::from_secs(600), strip: true, preview: Some(vec![i as u8; 300]) });
    }
    let entries: Vec<_> = offers.iter().map(|o| o.entry).collect();
    anna.offer_all(offers).await.unwrap();
    bob.sync().await.unwrap();
    assert_eq!(bob.files().len(), 300);
    let f = bob.files().into_iter().find(|f| f.entry == entries[7]).unwrap();
    assert_eq!((f.meta.name.as_str(), f.meta.mime.as_str()), ("7.jpg", "image/jpeg"));

    let got = std::fs::read(bob.get(anna.device(), &entries[7], &|_| ()).await.unwrap()).unwrap();
    let original = std::fs::read(dir.path().join("7.jpg")).unwrap();
    assert_eq!(got.len(), original.len());
    assert!(original.windows(2).any(|w| w == b"N\0") && got != original, "the location stays here");

    std::fs::rename(dir.path().join("8.jpg"), dir.path().join("moved.jpg")).unwrap();
    assert!(bob.get(anna.device(), &entries[8], &|_| ()).await.unwrap_err().to_string().contains("gone"));
    anna.moved(&entries[8], &dir.path().join("moved.jpg")).unwrap();
    assert!(bob.get(anna.device(), &entries[8], &|_| ()).await.is_ok());

    busy.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(bob.get(anna.device(), &entries[9], &|_| ()).await.unwrap_err().to_string().contains("battery"));

    anna.withdraw_all(&entries[..200]).await.unwrap();
    bob.sync().await.unwrap();
    assert_eq!((bob.files().len(), anna.mine().len()), (100, 100));
}

#[tokio::test]
async fn asking_names_person_and_device() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut invite = Invite::new(&anna, Kind::Person(ZoneRole::Member), SOON).unwrap();
    let mut bobs = user("Bob", &phrase().id());
    bobs.device = "Laptop".into();
    let mut j = Join::start(&invite.link, &bobs, None, SOON).await.unwrap();
    let (_, w) = tokio::join!(j.code(), invite.wait());
    assert_eq!((w.as_ref().unwrap().0.who.as_str(), w.as_ref().unwrap().0.name.as_str()), ("Bob", "Laptop"));
    let (bob, _) = tokio::join!(j.finish(), invite.confirm(&mut anna, None));
    let dir = tempfile::tempdir().unwrap();
    let (anna, mut asks) = Online::start(anna, config(&dir.path().join("a"), by_policy(AlwaysAsk))).await.unwrap();
    let (bob, _b) = Online::start(bob.unwrap().zone, config(&dir.path().join("b"), by_policy(AlwaysAuto))).await.unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"hello").unwrap();
    let e = anna.offer(&path, Duration::from_secs(60)).await.unwrap();
    bob.sync().await.unwrap();
    let device = anna.device().clone();
    let (got, ()) = tokio::join!(bob.get(&device, &e, &|_| ()), async {
        let a = asks.recv().await.unwrap();
        assert_eq!((a.who.as_str(), a.file.as_str(), a.entry), ("Bob (Laptop)", "a.txt", e));
        a.answer.send(true).unwrap();
    });
    got.unwrap();
}
