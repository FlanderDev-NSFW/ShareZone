//! What phones need from the hub: files that have no path, downloads that end up elsewhere, and
//! sleeping most of the time.

mod common;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{Router, body::Bytes, extract::State, http::StatusCode, routing::post};
use common::*;
use p256::{
    SecretKey,
    elliptic_curve::{Generate, sec1::ToSec1Point},
};
use sharezone_accountless::{
    hub::{Arrived, Hub, PERSON_VALID, Platform, Stage},
    join::Kind,
    phrase as words,
    wake::Push,
};
use sharezone_core::{Conditions, DetectOutcome, DetectedFile, EntryKind, store::SHARED_VOLUME, store::now_ms};
use sharezone_crypto::hash::blake3 as hash;
use sharezone_proto::{ZoneId, ZoneRole, b64};

type Media = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

struct Phone {
    hub: Arc<Hub>,
    /// What the system keeps under `content://`.
    media: Media,
    arrived: Arc<Mutex<Vec<Arrived>>>,
    dir: tempfile::TempDir,
}

async fn phone(name: &str, awake: bool) -> Phone {
    let dir = tempfile::tempdir().unwrap();
    let (media, arrived): (Media, Arc<Mutex<Vec<Arrived>>>) = Default::default();
    let (m, a, d) = (media.clone(), arrived.clone(), dir.path().to_path_buf());
    let platform = Platform {
        open: Arc::new(move |p| {
            let m = m.lock().unwrap();
            let (_, data) = m.iter().find(|(u, _)| Some(u.as_str()) == p.to_str()).ok_or(std::io::ErrorKind::NotFound)?;
            let copy = d.join("open");
            std::fs::write(&copy, data)?;
            std::fs::File::open(copy)
        }),
        keep: Some(Arc::new(move |f: Arrived| {
            a.lock().unwrap().push(f.clone());
            Box::pin(async move {
                std::fs::remove_file(&f.path).unwrap();
                Ok(PathBuf::from(format!("content://media/{}", f.meta.name)))
            })
        })),
        awake,
        ..Platform::new(dir.path().join("received"), Arc::new(|| Box::pin(async { Conditions::default() })))
    };
    let hub = Hub::open_on(Some(dir.path()), None, platform).await.unwrap().0;
    hub.introduce(name, &format!("{name}'s phone"), &words::new()).unwrap();
    Phone { hub, media, arrived, dir }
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

fn stage(h: &Hub, id: u64) -> Stage {
    h.pairings().into_iter().find(|p| p.id == id).unwrap().stage
}

async fn bring(by: &Arc<Hub>, zone: ZoneId, new: &Arc<Hub>) {
    let i = by.invite(zone, Kind::Person(ZoneRole::Member), PERSON_VALID).await.unwrap();
    let j = new.join(&by.pairings()[0].link, None, None).await.unwrap();
    until("the code", || matches!(stage(by, i), Stage::Compare { .. }).then_some(())).await;
    by.confirm_pairing(i);
    until("being in", || matches!(stage(new, j), Stage::Done(_)).then_some(())).await;
}

fn share(p: &Phone, volume: &str, uri: &str, data: &[u8]) -> i64 {
    p.media.lock().unwrap().push((uri.into(), data.into()));
    let f = DetectedFile {
        volume: volume.into(),
        media_id: i64::from(hash(data)[0]),
        uri: uri.into(),
        name: "photo.jpg".into(),
        size: data.len() as u64,
        mime: "image/jpeg".into(),
        kind: EntryKind::Photo,
        taken_at: None,
        added_at: now_ms(),
    };
    let DetectOutcome::New(id) = p.hub.store.record_detected(&f).unwrap() else { panic!("known already") };
    p.hub.store.set_hash_variant(id, &hash(data), false).unwrap();
    id
}

#[tokio::test]
async fn files_without_a_path() {
    let h = host().await;
    let (anna, bob) = (phone("Anna", true).await, phone("Bob", true).await);
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    bring(&anna.hub, home, &bob.hub).await;
    anna.hub.set_prefs(sharezone_accountless::hub::Prefs { policy: sharezone_core::RequestPolicy::AlwaysAuto, ..Default::default() }).await.unwrap();
    share(&anna, "external", "content://media/1", b"a photo");
    assert_eq!(anna.hub.publish().await.unwrap(), 1);
    let f = until("the photo", || bob.hub.files(&home).pop()).await;
    let one = std::slice::from_ref(&f);
    assert_eq!(anna.hub.local(&home, one)[&f.entry], PathBuf::from("content://media/1"));

    let (sent, a) = (Arc::new(Mutex::new(vec![])), anna.hub.clone());
    let (seen, mut progress) = (sent.clone(), a.progress());
    tokio::spawn(async move {
        while progress.changed().await.is_ok() {
            seen.lock().unwrap().extend(a.sending());
        }
    });
    let at = bob.hub.download(home, f.entry).await.unwrap();
    let first = sent.lock().unwrap()[0].clone();
    assert_eq!((first.name.as_str(), first.who.as_str(), first.total), ("photo.jpg", "Bob (Bob's phone)", 7));
    until("being done", || anna.hub.sending().is_empty().then_some(())).await;
    assert_eq!(at, PathBuf::from("content://media/photo.jpg"));
    assert_eq!(bob.hub.local(&home, one)[&f.entry], at, "found there from now on");
    let a = bob.arrived.lock().unwrap().pop().unwrap();
    assert_eq!((a.zone, a.entry, a.meta.name.as_str(), a.who.as_str(), a.by_itself), (home, f.entry, "photo.jpg", "Anna (Anna's phone)", false));
    let left: Vec<_> = std::fs::read_dir(bob.dir.path().join("received")).unwrap().map(|e| e.unwrap()).filter(|e| e.path().is_file()).map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "left behind: {left:?}");

    // From now on by itself.
    bob.hub.store.set_auto_pull(&home, true).unwrap();
    share(&anna, "external", "content://media/2", b"another photo");
    anna.hub.publish().await.unwrap();
    assert!(until("the other photo", || bob.arrived.lock().unwrap().pop()).await.by_itself);

    // It's gone, and the other side is told so.
    anna.media.lock().unwrap().clear();
    let e = bob.hub.download(home, f.entry).await.unwrap_err().to_string();
    assert!(e.contains("gone from the other device"), "{e}");
}

#[tokio::test]
async fn copies_are_kept_as_long_as_they_are_listed() {
    let h = host().await;
    let anna = phone("Anna", true).await;
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    let id = share(&anna, SHARED_VOLUME, "/copies/1", b"a copy");
    anna.hub.store.publish_anew(id, &home).unwrap();
    assert_eq!(anna.hub.stale_copies().unwrap(), [], "waits to be shared");
    anna.hub.publish().await.unwrap();
    assert_eq!(anna.hub.stale_copies().unwrap(), []);
    anna.hub.unshare(&anna.hub.files(&home)[0].entry).await.unwrap();
    assert_eq!(anna.hub.stale_copies().unwrap(), [(id, "/copies/1".into())]);
    anna.hub.store.drop_shared_copy(id).unwrap();
    assert_eq!(anna.hub.stale_copies().unwrap(), []);
}

/// The push service and the system, for one phone.
struct Service {
    secret: SecretKey,
    hub: Arc<Hub>,
    zones: Mutex<Vec<Option<ZoneId>>>,
}

async fn pushed(State(s): State<Arc<Service>>, body: Bytes) -> StatusCode {
    let zone = s.hub.knocked(&sharezone_accountless::push::decrypt(&s.secret, &[7; 16], &body));
    s.zones.lock().unwrap().push(zone);
    if zone.is_some() {
        s.hub.wake();
    }
    StatusCode::CREATED
}

#[tokio::test]
async fn asleep_until_someone_knocks() {
    let h = host().await;
    let (anna, bob, eve) = (phone("Anna", false).await, phone("Bob", true).await, phone("Eve", true).await);
    let home = anna.hub.create(&h.url, "Home").await.unwrap();
    anna.hub.set_prefs(sharezone_accountless::hub::Prefs { policy: sharezone_core::RequestPolicy::AlwaysAuto, ..Default::default() }).await.unwrap();
    assert!(anna.hub.zone(&home).unwrap().here.is_empty(), "opened, but not there");
    anna.hub.wake();
    bring(&anna.hub, home, &bob.hub).await;
    bring(&anna.hub, home, &eve.hub).await;

    let service = Arc::new(Service { secret: SecretKey::generate(), hub: anna.hub.clone(), zones: Default::default() });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let push = |n: u32| Push {
        url: format!("http://{}/up{n}", l.local_addr().unwrap()),
        p256dh: b64::encode(service.secret.public_key().to_sec1_point(false).as_bytes()),
        auth: b64::encode(&[7; 16]),
    };
    let (first, second) = (push(1), push(2));
    assert_eq!(anna.hub.push(&home), None);
    assert!(anna.hub.set_push(&home, Some(Push { url: "http://192.0.2.1/up".into(), ..first.clone() })).await.is_err(), "nobody would use it");
    anna.hub.set_push(&home, Some(first.clone())).await.unwrap();
    assert_eq!(anna.hub.push(&home), Some((first.clone(), false)));
    let app = Router::new().route("/up1", post(pushed)).with_state(service.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    share(&anna, "external", "content://media/1", b"a photo");
    anna.hub.publish().await.unwrap();
    let f = until("the photo", || bob.hub.files(&home).pop()).await;
    anna.hub.sleep().await;
    until("Anna's phone being asleep", || (!bob.hub.zone(&home).unwrap().here.contains(&f.device)).then_some(())).await;
    // The phone does something in between, and sleeps again.
    anna.hub.sync().await.unwrap();
    anna.hub.sleep().await;
    // Not only the first half of it.
    bob.hub.sync().await.unwrap();
    bob.hub.download(home, f.entry).await.unwrap();
    assert_eq!(*service.zones.lock().unwrap(), [Some(home)]);
    assert_eq!(anna.hub.knocked(b"something else"), None);

    // Eve could wake it, too, and isn't in any more.
    let member = anna.hub.zone(&home).unwrap().people.into_iter().find(|p| p.name == "Eve").unwrap().member;
    anna.hub.remove_person(&home, &member).await.unwrap();
    assert_eq!(anna.hub.push(&home), Some((first.clone(), true)), "a new address is needed");
    anna.hub.set_push(&home, Some(first.clone())).await.unwrap();
    assert_eq!(anna.hub.push(&home), Some((first, true)), "not the same once more");
    anna.hub.set_push(&home, Some(second.clone())).await.unwrap();
    assert_eq!(anna.hub.push(&home), Some((second, false)));
    anna.hub.set_push(&home, None).await.unwrap();
    assert_eq!(anna.hub.push(&home), None);
}
