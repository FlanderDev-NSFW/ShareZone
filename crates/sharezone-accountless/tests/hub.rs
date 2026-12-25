//! Whole devices as the apps see them, on a real mailbox server.

mod common;

use std::{path::Path, sync::Arc, time::Duration};

use common::*;
use sharezone_accountless::{
    hub::{DEVICE_VALID, Event, Hub, PERSON_VALID, Pairing, Phase, Prefs, Stage},
    join::Kind,
    phrase as words,
    zone::Shared,
};
use sharezone_core::{Conditions, DetectOutcome, DetectedFile, EntryKind, RequestPolicy};
use sharezone_crypto::hash::blake3 as hash;
use sharezone_proto::{ZoneId, ZoneRole};
use sharezone_server::mailbox::Limits;
use tokio::sync::mpsc::UnboundedReceiver;

struct Device {
    hub: Arc<Hub>,
    events: UnboundedReceiver<Event>,
    dir: tempfile::TempDir,
}

async fn open(dir: tempfile::TempDir) -> Device {
    let (hub, events) = Hub::open(Some(dir.path()), None, dir.path().join("received"), Arc::new(|| Box::pin(async { Conditions::default() }))).await.unwrap();
    Device { hub, events, dir }
}

async fn device(name: &str) -> (Device, String) {
    let d = open(tempfile::tempdir().unwrap()).await;
    let w = words::new();
    d.hub.introduce(name, &format!("{name}'s computer"), &w).unwrap();
    (d, w.to_string())
}

async fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    for _ in 0..400 {
        if let Some(t) = f() {
            return t;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("waited too long for: {what}");
}

fn pairing(h: &Hub, id: u64) -> Pairing {
    h.pairings().into_iter().find(|p| p.id == id).unwrap()
}

async fn code(h: &Hub, id: u64) -> (String, String) {
    until("a code", || match pairing(h, id).stage {
        Stage::Compare { who, code, .. } => Some((who, code)),
        Stage::Failed(e) => panic!("{e}"),
        _ => None,
    })
    .await
}

async fn done(h: &Hub, id: u64) -> ZoneId {
    until("being done", || match pairing(h, id).stage {
        Stage::Done(z) => Some(z),
        Stage::Failed(e) => panic!("{e}"),
        _ => None,
    })
    .await
}

/// Returns whom the inviter was shown.
async fn bring(by: &Arc<Hub>, zone: ZoneId, kind: Kind, new: &Arc<Hub>, device: Option<&str>) -> String {
    let i = by.invite(zone, kind, PERSON_VALID).await.unwrap();
    let j = new.join(&pairing(by, i).link, device, None).await.unwrap();
    let ((who, a), (_, b)) = tokio::join!(code(by, i), code(new, j));
    assert_eq!(a, b);
    by.confirm_pairing(i);
    assert_eq!((done(by, i).await, done(new, j).await), (zone, zone));
    who
}

/// As if the folder watcher had found it.
fn share(d: &Device, name: &str, content: &[u8]) -> std::path::PathBuf {
    let path = d.dir.path().join(name);
    std::fs::write(&path, content).unwrap();
    let f = DetectedFile {
        volume: "test".into(),
        media_id: i64::from(hash(content)[0]) << 8 | i64::from(hash(content)[1]),
        uri: path.to_str().unwrap().into(),
        name: name.into(),
        size: content.len() as u64,
        mime: "text/plain".into(),
        kind: EntryKind::Download,
        taken_at: None,
        added_at: sharezone_core::store::now_ms(),
    };
    let DetectOutcome::New(id) = d.hub.store.record_detected(&f).unwrap() else { panic!("known already") };
    d.hub.store.set_hash_variant(id, &hash(content), false).unwrap();
    path
}

async fn sees(h: &Hub, zone: &ZoneId, name: &str) -> Shared {
    until(&format!("the file {name}"), || h.files(zone).into_iter().find(|f| f.meta.name == name)).await
}

fn read(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap()
}

#[tokio::test]
async fn from_the_first_start_to_a_file() {
    let h = host().await;
    let (mut anna, _) = device("Anna").await;
    let (bob, _) = device("Bob").await;
    let home = anna.hub.create(&h.url, " Home ").await.unwrap();
    assert_eq!(bring(&anna.hub, home, Kind::Person(ZoneRole::Member), &bob.hub, None).await, "Bob");
    assert_eq!(anna.events.recv().await, Some(Event::Compare { who: "Bob".into(), zone: "Home".into() }));
    let v = bob.hub.zone(&home).unwrap();
    assert_eq!((v.settings.name.as_str(), v.role, v.can_share(), v.owner()), ("Home", Some(ZoneRole::Member), true, false));

    let path = share(&anna, "hello.txt", b"hello from Anna");
    assert_eq!(anna.hub.publish().await.unwrap(), 1);
    assert_eq!(anna.hub.publish().await.unwrap(), 0, "only once");
    let f = sees(&bob.hub, &home, "hello.txt").await;
    assert_eq!(v.whose(&f.device), "Anna (Anna's computer)");
    assert!(bob.hub.local(&home, std::slice::from_ref(&f)).is_empty());
    assert_eq!(anna.hub.local(&home, std::slice::from_ref(&f))[&f.entry], path);

    // Anna is asked, says no, and then yes.
    for yes in [false, true] {
        let got = tokio::spawn(bob.hub.download(home, f.entry));
        let Some(Event::Question { transfer, who, file }) = anna.events.recv().await else { panic!("no question") };
        assert_eq!((who.as_str(), file.as_str()), ("Bob (Bob's computer)", "hello.txt"));
        assert_eq!(anna.hub.transfers()[0].phase, Phase::Question);
        assert!(anna.hub.decide(transfer, yes));
        assert!(!anna.hub.decide(transfer, yes), "answered already");
        let got = got.await.unwrap();
        assert_eq!(got.is_ok(), yes);
        match got {
            Ok(p) => assert_eq!(read(&p), b"hello from Anna"),
            Err(_) => assert!(matches!(bob.hub.transfers()[0].phase, Phase::Failed(_))),
        }
    }
    assert!(bob.hub.transfers().is_empty() && anna.hub.transfers().is_empty());
    assert_eq!(bob.hub.local(&home, std::slice::from_ref(&f)).len(), 1);

    // Files that move are still found; those that are gone are taken back.
    let moved = path.with_file_name("elsewhere.txt");
    std::fs::rename(&path, &moved).unwrap();
    let (media_id, _) = anna.hub.store.live_files("test").unwrap()[0].clone();
    anna.hub.store.follow_known("test", media_id, moved.to_str().unwrap()).unwrap();
    anna.hub.publish().await.unwrap();
    assert_eq!(anna.hub.local(&home, std::slice::from_ref(&f))[&f.entry], moved);
    anna.hub.store.mark_deleted("test", media_id).unwrap();
    anna.hub.publish().await.unwrap();
    until("the file being gone", || bob.hub.files(&home).is_empty().then_some(())).await;
}

#[tokio::test]
async fn another_device_of_mine_gets_everything_with_one_code() {
    let h = host().await;
    let (anna, _) = device("Anna").await;
    let mut zones = vec![];
    for name in ["Home", "Work", "Club"] {
        zones.push(anna.hub.create(&h.url, name).await.unwrap());
    }
    let laptop = open(tempfile::tempdir().unwrap()).await;
    assert!(laptop.hub.me().is_none());
    bring(&anna.hub, zones[1], Kind::Device, &laptop.hub, Some("Laptop")).await;
    let me = laptop.hub.me().unwrap();
    assert_eq!((me.name.as_str(), me.device.as_str(), me.phrase), ("Anna", "Laptop", anna.hub.me().unwrap().phrase));
    let mut got: Vec<ZoneId> = laptop.hub.zones().iter().map(|z| z.id).collect();
    got.sort();
    zones.sort();
    assert_eq!(got, zones);
    // The first device may end now, without leaving one of the zones to be linked.
    anna.hub.linked(Duration::from_secs(20)).await;
    for z in &zones {
        assert_eq!(anna.hub.zone(z).unwrap().people[0].devices.len(), 2);
    }
    // One person with two devices, who isn't asked among themselves.
    for z in &zones {
        until("two devices", || (anna.hub.zone(z)?.people[0].devices.len() == 2).then_some(())).await;
        assert_eq!(laptop.hub.zone(z).unwrap().people.len(), 1);
        assert!(laptop.hub.zone(z).unwrap().owner());
    }
    share(&anna, "a.txt", b"mine");
    assert_eq!(anna.hub.publish().await.unwrap(), 3, "in every zone");
    let f = sees(&laptop.hub, &zones[0], "a.txt").await;
    assert_eq!(read(&laptop.hub.download(zones[0], f.entry).await.unwrap()), b"mine");
    // By itself, from now on.
    laptop.hub.store.set_auto_pull(&zones[0], true).unwrap();
    share(&anna, "b.txt", b"more");
    anna.hub.publish().await.unwrap();
    let b = sees(&laptop.hub, &zones[0], "b.txt").await;
    until("getting it by itself", || laptop.hub.local(&zones[0], std::slice::from_ref(&b)).remove(&b.entry)).await;
}

#[tokio::test]
async fn differing_codes_and_giving_up() {
    let h = host().await;
    let (anna, _) = device("Anna").await;
    let (bob, _) = device("Bob").await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    let i = anna.hub.invite(home, Kind::Person(ZoneRole::Member), PERSON_VALID).await.unwrap();
    let j = bob.hub.join(&pairing(&anna.hub, i).link, None, None).await.unwrap();
    tokio::join!(code(&anna.hub, i), code(&bob.hub, j));
    anna.hub.cancel_pairing(i);
    let why = until("hearing the no", || match pairing(&bob.hub, j).stage {
        Stage::Failed(e) => Some(e),
        _ => None,
    })
    .await;
    assert!(why.contains("said no"), "{why}");
    assert!(anna.hub.pairings().is_empty() && bob.hub.zones().is_empty());
    assert_eq!(anna.hub.zone(&home).unwrap().people.len(), 1);
    // Taking back a link before anyone has used it.
    let i = anna.hub.invite(home, Kind::Device, DEVICE_VALID).await.unwrap();
    anna.hub.cancel_pairing(i);
    assert!(anna.hub.pairings().is_empty());
    assert!(bob.hub.join("https://example.com/", None, None).await.is_err());
}

#[tokio::test]
async fn leaving_and_being_removed() {
    let h = host().await;
    let (anna, _) = device("Anna").await;
    let (mut bob, _) = device("Bob").await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    let member = Kind::Person(ZoneRole::Member);
    bring(&anna.hub, home, member, &bob.hub, None).await;
    bob.hub.leave(&home).await.unwrap();
    assert!(bob.hub.zones().is_empty());
    until("Bob being gone", || (anna.hub.zone(&home)?.people.len() == 1).then_some(())).await;

    // He can come back, and is removed.
    bring(&anna.hub, home, member, &bob.hub, None).await;
    let b = anna.hub.zone(&home).unwrap().people[1].clone();
    assert!(b.can_remove);
    anna.hub.remove_person(&home, &b.member).await.unwrap();
    until("Bob knowing", || (!bob.hub.zone(&home)?.is_in).then_some(())).await;
    assert_eq!(bob.events.recv().await, Some(Event::Removed { zone: "Home".into() }));
    assert_eq!(bob.hub.publish().await.unwrap(), 0);
    // And once more, over what is still there of the zone.
    bring(&anna.hub, home, member, &bob.hub, None).await;
    assert!(bob.hub.zone(&home).unwrap().is_in);
    assert_eq!(bob.hub.zones().len(), 1);
    let b = anna.hub.zone(&home).unwrap().people[1].clone();
    anna.hub.remove_person(&home, &b.member).await.unwrap();
    let again = async { while bob.events.recv().await != Some(Event::Removed { zone: "Home".into() }) {} };
    tokio::time::timeout(SOON, again).await.expect("told again");
    bring(&anna.hub, home, member, &bob.hub, None).await;
    // Leaving without the server: as soon as it's back.
    let addr = h.url.strip_prefix("http://").unwrap().to_string();
    h.task.abort();
    let _ = h.task.await;
    bob.hub.leave(&home).await.unwrap();
    assert!(bob.hub.zone(&home).unwrap().leaving);
    let _h = host_at(&addr, Limits::default()).await;
    until("Bob having left", || {
        let bob = bob.hub.clone();
        tokio::spawn(async move { bob.sync().await });
        bob_left(&anna.hub, &home)
    })
    .await;
    until("Bob having forgotten", || bob.hub.zones().is_empty().then_some(())).await;
}

fn bob_left(anna: &Arc<Hub>, home: &ZoneId) -> Option<()> {
    let a = anna.clone();
    tokio::spawn(async move { a.sync().await });
    (anna.zone(home)?.people.len() == 1).then_some(())
}

#[tokio::test]
async fn all_devices_lost() {
    let h = host().await;
    let (anna, phrase) = device("Anna").await;
    let (bob, _) = device("Bob").await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    bring(&anna.hub, home, Kind::Person(ZoneRole::Viewer), &bob.hub, None).await;
    drop(anna);

    let new = open(tempfile::tempdir().unwrap()).await;
    new.hub.introduce("Anna", "New phone", &phrase).unwrap();
    assert!(new.hub.knows_phrase());
    bring(&bob.hub, home, Kind::Recover, &new.hub, None).await;
    let v = new.hub.zone(&home).unwrap();
    assert!(v.owner());
    assert_eq!(v.people[0].devices.values().collect::<Vec<_>>(), ["New phone"]);
    until("Bob seeing it", || (bob.hub.zone(&home)?.people.iter().find(|p| p.name == "Anna")?.devices.len() == 1).then_some(())).await;

    // Someone else's words don't help.
    let (carl, _) = device("Carl").await;
    let i = bob.hub.invite(home, Kind::Recover, DEVICE_VALID).await.unwrap();
    let j = carl.hub.join(&pairing(&bob.hub, i).link, None, None).await.unwrap();
    tokio::join!(code(&bob.hub, i), code(&carl.hub, j));
    bob.hub.confirm_pairing(i);
    let why = until("the wrong phrase", || match pairing(&carl.hub, j).stage {
        Stage::Failed(e) => Some(e),
        _ => None,
    })
    .await;
    assert!(why.contains("phrase"), "{why}");
}

#[tokio::test]
async fn after_a_restart_and_without_the_server() {
    let h = host().await;
    let (anna, _) = device("Anna").await;
    let (bob, _) = device("Bob").await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    bring(&anna.hub, home, Kind::Person(ZoneRole::Member), &bob.hub, None).await;
    share(&anna, "a.txt", b"a");
    anna.hub.publish().await.unwrap();
    sees(&bob.hub, &home, "a.txt").await;
    let prefs = Prefs { policy: RequestPolicy::AlwaysAuto, relay_only: true, ..Default::default() };
    anna.hub.set_prefs(prefs).await.unwrap();
    assert_eq!(anna.hub.zones().len(), 1, "opened again");
    until("Anna being here", || (!bob.hub.zone(&home)?.here.is_empty()).then_some(())).await;

    let Device { hub, dir, .. } = anna;
    hub.shut_down().await;
    drop(hub);
    until("Anna being gone", || bob.hub.zone(&home)?.here.iter().all(|d| *d == bob.hub.zone(&home).unwrap().device).then_some(())).await;
    let addr = h.url.strip_prefix("http://").unwrap().to_string();
    h.task.abort();
    let _ = h.task.await;

    let start = std::time::Instant::now();
    let anna = open(dir).await;
    assert!(start.elapsed() < Duration::from_secs(15), "doesn't wait for the server");
    assert_eq!((anna.hub.me().unwrap().name.as_str(), anna.hub.prefs()), ("Anna", prefs));
    assert!(!anna.hub.knows_phrase());
    assert_eq!(anna.hub.files(&home).len(), 1);
    anna.hub.change_settings(&home, |s| s.name = "Sweet home".into()).await.unwrap();
    share(&anna, "b.txt", b"b");
    assert_eq!(anna.hub.publish().await.unwrap(), 1);
    until("noticing", || anna.hub.zone(&home)?.problem).await;

    let _h = host_at(&addr, Limits::default()).await;
    let mut n = 0;
    let f = until("everything arriving", || {
        n += 1;
        if n % 10 == 0 {
            let (a, b) = (anna.hub.clone(), bob.hub.clone());
            tokio::spawn(async move { (a.sync().await, b.sync().await) });
        }
        bob.hub.files(&home).into_iter().find(|f| f.meta.name == "b.txt")
    })
    .await;
    until("the new name", || (bob.hub.zone(&home)?.settings.name == "Sweet home").then_some(())).await;
    until("no problem", || anna.hub.zone(&home)?.problem.is_none().then_some(())).await;
    assert_eq!(read(&bob.hub.download(home, f.entry).await.unwrap()), b"b");
}

#[tokio::test]
async fn taking_ones_time() {
    let h = host().await;
    let (anna, _) = device("Anna").await;
    let (bob, _) = device("Bob").await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    let i = anna.hub.invite(home, Kind::Person(ZoneRole::Member), PERSON_VALID).await.unwrap();
    // Long enough for both sides to stop asking the server all the time.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let j = bob.hub.join(&pairing(&anna.hub, i).link, None, None).await.unwrap();
    let at = std::time::Instant::now();
    tokio::join!(code(&anna.hub, i), code(&bob.hub, j));
    assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
    tokio::time::sleep(Duration::from_secs(4)).await;
    let at = std::time::Instant::now();
    anna.hub.confirm_pairing(i);
    done(&bob.hub, j).await;
    assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
}

#[tokio::test]
async fn out_of_all_zones() {
    let h = host().await;
    let (anna, _) = device("Anna").await;
    let (bob, _) = device("Bob").await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    bring(&anna.hub, home, Kind::Person(ZoneRole::Member), &bob.hub, None).await;
    let laptop = open(tempfile::tempdir().unwrap()).await;
    bring(&bob.hub, home, Kind::Device, &laptop.hub, Some("Laptop")).await;
    let bobs = |h: &Hub| h.zone(&home).unwrap().people.iter().find(|p| p.name == "Bob").map(|p| p.devices.len());
    until("both devices", || (bobs(&anna.hub) == Some(2)).then_some(())).await;
    // One of two devices: Bob stays.
    laptop.hub.leave_all().await.unwrap();
    until("one device less", || (bobs(&anna.hub) == Some(1)).then_some(())).await;
    until("Bob knowing it", || (bobs(&bob.hub) == Some(1)).then_some(())).await;
    assert!(bob.hub.zone(&home).unwrap().is_in);
    // Their last one, while the server is away: it says that nobody knows, and can be repeated.
    let addr = h.url.strip_prefix("http://").unwrap().to_string();
    h.server.close();
    h.task.abort();
    let _ = h.task.await;
    assert!(bob.hub.leave_all().await.is_err());
    assert!(bob.hub.leave_all().await.is_err());
    let _h = host_at(&addr, Limits::default()).await;
    // The first try may still go to the old one.
    while bob.hub.leave_all().await.is_err() {}
    // By itself she'd look again after a pause, which grows while the server is away.
    while anna.hub.sync().await.is_err() {}
    until("Bob being gone", || bobs(&anna.hub).is_none().then_some(())).await;
    bob.hub.leave_all().await.unwrap();
}

fn copy(from: &Path, to: &Path) {
    for f in std::fs::read_dir(from).unwrap().map(|f| f.unwrap()).filter(|f| f.path().is_file()) {
        std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
    }
}

fn devices_of(h: &Hub, zone: &ZoneId, who: &str) -> Vec<String> {
    let mut v: Vec<String> = h.zone(zone).unwrap().people.iter().find(|p| p.name == who).map(|p| p.devices.values().cloned().collect()).unwrap_or_default();
    v.sort();
    v
}

/// The paper with the words is lost, but there are still devices.
#[tokio::test]
async fn new_recovery_words() {
    let h = host().await;
    let (mut anna, _) = device("Anna").await;
    let (bob, _) = device("Bob").await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    let work = anna.hub.create(&h.url, "Work").await.unwrap();
    bring(&anna.hub, home, Kind::Person(ZoneRole::Member), &bob.hub, None).await;
    bring(&anna.hub, work, Kind::Person(ZoneRole::Member), &bob.hub, None).await;
    let laptop = open(tempfile::tempdir().unwrap()).await;
    bring(&anna.hub, home, Kind::Device, &laptop.hub, Some("Laptop")).await;
    until("both zones", || (laptop.hub.zones().len() == 2).then_some(())).await;
    assert!(!anna.hub.zone(&home).unwrap().words_missing);

    let new = words::new();
    assert_eq!(laptop.hub.new_words(&new).await.unwrap(), Vec::<String>::new());
    assert!(laptop.hub.knows_phrase() && laptop.hub.words_questions().is_empty());
    // One question on the other device, for both zones.
    let q = until("the question", || anna.hub.words_questions().into_iter().find(|q| q.zones.len() == 2)).await;
    assert_eq!((anna.hub.words_questions().len(), q.made_on.as_str()), (1, "Laptop"));
    assert_eq!(anna.events.try_recv().map(|e| matches!(e, Event::Compare { .. })), Ok(true));
    let told = until("being told", || std::iter::from_fn(|| anna.events.try_recv().ok()).find(|e| matches!(e, Event::NewWords { .. }))).await;
    assert_eq!(told, Event::NewWords { made_on: "Laptop".into() });
    anna.hub.answer_words(&q.id, true).await.unwrap();
    assert!(anna.hub.words_questions().is_empty());
    assert_eq!(anna.hub.me().unwrap().phrase, laptop.hub.me().unwrap().phrase);
    drop((anna, laptop));

    let back = open(tempfile::tempdir().unwrap()).await;
    back.hub.introduce("Anna", "New phone", &new).unwrap();
    bring(&bob.hub, home, Kind::Recover, &back.hub, None).await;
    bring(&bob.hub, work, Kind::Recover, &back.hub, None).await;
    assert!(back.hub.zone(&home).unwrap().owner());
    until("Bob seeing it", || (devices_of(&bob.hub, &home, "Anna") == ["New phone"]).then_some(())).await;
    until("the words being fine", || (!back.hub.zone(&home)?.words_missing).then_some(())).await;
    assert!(back.hub.words_questions().is_empty());
}

/// It wasn't the user, but someone who has their phone.
#[tokio::test]
async fn words_that_a_thief_made() {
    let h = host().await;
    let (anna, old) = device("Anna").await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    let phone = open(tempfile::tempdir().unwrap()).await;
    bring(&anna.hub, home, Kind::Device, &phone.hub, Some("Phone")).await;
    let (bob, _) = device("Bob").await;
    bring(&anna.hub, home, Kind::Person(ZoneRole::Viewer), &bob.hub, None).await;
    let thiefs = words::new();
    phone.hub.new_words(&thiefs).await.unwrap();
    let q = until("the question", || anna.hub.words_questions().pop()).await;
    anna.hub.answer_words(&q.id, false).await.unwrap();
    assert!(anna.hub.words_questions().is_empty());
    assert_eq!(devices_of(&anna.hub, &home, "Anna"), ["Anna's computer"]);
    until("the phone being out", || (!phone.hub.zone(&home)?.is_in).then_some(())).await;
    until("Bob knowing it", || (devices_of(&bob.hub, &home, "Anna").len() == 1).then_some(())).await;
    // The thief's words are of no use, the old ones still are. But not on Anna's own invitation:
    // that would take out the device it came from.
    for (by, w, ok) in [(&bob, thiefs.to_string(), false), (&anna, old.clone(), false), (&bob, old, true)] {
        let back = open(tempfile::tempdir().unwrap()).await;
        back.hub.introduce("Anna", "New phone", &w).unwrap();
        let i = by.hub.invite(home, Kind::Recover, DEVICE_VALID).await.unwrap();
        let j = back.hub.join(&pairing(&by.hub, i).link, None, None).await.unwrap();
        tokio::join!(code(&by.hub, i), code(&back.hub, j));
        by.hub.confirm_pairing(i);
        let came = until("the end", || match pairing(&back.hub, j).stage {
            Stage::Failed(_) => Some(false),
            Stage::Done(_) => Some(true),
            _ => None,
        });
        assert_eq!(came.await, ok);
    }
}

/// The user copied the program's data to a new computer, and uses both.
#[tokio::test]
async fn a_copied_folder() {
    let h = host().await;
    let (anna, _) = device("Anna").await;
    let (bob, _) = device("Bob").await;
    bob.hub.set_prefs(Prefs { policy: RequestPolicy::AlwaysAuto, ..Default::default() }).await.unwrap();
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    bring(&anna.hub, home, Kind::Person(ZoneRole::Member), &bob.hub, None).await;
    share(&bob, "before.txt", b"before");
    bob.hub.publish().await.unwrap();
    sees(&anna.hub, &home, "before.txt").await;
    let Device { hub, dir, .. } = bob;
    hub.shut_down().await;
    drop(hub);
    let other = tempfile::tempdir().unwrap();
    copy(dir.path(), other.path());
    let (mut one, mut two) = (open(dir).await, open(other).await);
    let mut names = until("two devices", || Some(devices_of(&anna.hub, &home, "Bob")).filter(|d| d.len() == 2)).await;
    names.sort();
    assert_eq!(names, ["Bob's computer", "Bob's computer (copy)"]);
    until("both being here", || (anna.hub.zone(&home)?.here.len() == 3).then_some(())).await;
    // Exactly one of them went, and each works on its own.
    let mut copied = 0;
    for d in [&mut one, &mut two] {
        copied += std::iter::from_fn(|| d.events.try_recv().ok()).filter(|e| *e == Event::Copied { zone: "Home".into() }).count();
        until("being back", || d.hub.zone(&home)?.is_in.then_some(())).await;
    }
    assert_eq!(copied, 1);
    for (d, name) in [(&one, "one.txt"), (&two, "two.txt")] {
        share(d, name, name.as_bytes());
        d.hub.publish().await.unwrap();
        let f = sees(&anna.hub, &home, name).await;
        assert_eq!(read(&anna.hub.download(home, f.entry).await.unwrap()), name.as_bytes());
    }
    // Still there, once, from whoever kept the keys.
    let before: Vec<Shared> = anna.hub.files(&home).into_iter().filter(|f| f.meta.name == "before.txt").collect();
    assert_eq!(before.len(), 1);
    assert_eq!(read(&anna.hub.download(home, before[0].entry).await.unwrap()), b"before");
    // It stays that way.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(devices_of(&anna.hub, &home, "Bob").len(), 2);
}
