//! A phone that sleeps is woken by whoever wants something from it, over a stand-in for a push
//! service.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{Router, body::Bytes, extract::State, http::StatusCode, routing::post};
use p256::{SecretKey, elliptic_curve::sec1::ToEncodedPoint};
use sharezone_accountless::{
    disk::Disk,
    notes::{Note, Signed},
    transfer::{by_path, by_policy, Config, Online},
    wake::Push,
    zone::Zone,
};
use sharezone_core::{RequestPolicy::AlwaysAuto, store::now_ms};
use sharezone_crypto::DeviceKey;
use sharezone_proto::{EntryId, ZoneId, ZoneRole::Member, b64};
use tempfile::TempDir;

mod common;
use common::*;

/// What the push service and the phone's system do while the app isn't running.
struct Phone {
    secret: SecretKey,
    auth: Vec<u8>,
    dir: TempDir,
    zone: ZoneId,
    /// As the push service gets them.
    knocks: Mutex<Vec<Bytes>>,
    running: Mutex<Option<Arc<Online>>>,
    /// What the push service says instead of passing anything on.
    broken: Mutex<Option<StatusCode>>,
}

impl Phone {
    fn config(&self) -> (Arc<Disk>, Config) {
        let disk = Arc::new(Disk::open(Some(&self.dir.path().join("zones.db")), None).unwrap());
        (disk.clone(), Config { relay_url: None, relay_code: None, relay_only: false, download_dir: self.dir.path().join("in"), rules: by_policy(AlwaysAuto), disk: Some(disk), open: by_path() })
    }

    async fn start(&self) -> Arc<Online> {
        let (disk, cfg) = self.config();
        let on = Online::start(disk.load(&self.zone).unwrap(), cfg).await.unwrap().0;
        on.sync().await.unwrap();
        *self.running.lock().unwrap() = Some(on.clone());
        on
    }

    fn running(&self) -> Arc<Online> {
        self.running.lock().unwrap().take().expect("runs")
    }

    async fn kill(&self) {
        let on = self.running();
        let weak = Arc::downgrade(&on);
        drop(on);
        while weak.strong_count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn pushed(State(p): State<Arc<Phone>>, body: Bytes) -> StatusCode {
    if let Some(s) = *p.broken.lock().unwrap() {
        return s;
    }
    p.knocks.lock().unwrap().push(body.clone());
    tokio::spawn(async move {
        let plain = sharezone_accountless::push::decrypt(&p.secret, &p.auth, &body);
        // Only looks who it is; the zone isn't in use for that.
        let wanted = p.running.lock().unwrap().is_none() && p.config().0.load(&p.zone).unwrap().knocked(&plain);
        if wanted {
            p.start().await;
        }
    });
    StatusCode::CREATED
}

/// Anna's phone with a file, and Bob, who is running.
async fn anna_and_bob(h: &Host) -> (Arc<Phone>, Push, String, EntryId, Arc<Online>, TempDir) {
    let mut anna = Zone::create(&h.url, "Home", &user("Anna's phone", &phrase().id())).unwrap();
    let bob = person(&mut anna, Member, "Bob").await;
    let id = anna.key.id();
    let secret = SecretKey::random(&mut rand::rngs::OsRng);
    let phone = Phone { auth: vec![7; 16], dir: tempfile::tempdir().unwrap(), zone: anna.log.zone, knocks: Default::default(), running: Default::default(), broken: Default::default(), secret };
    let phone = Arc::new(phone);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/up/SecretTopic", l.local_addr().unwrap());
    let app = Router::new().route("/up/SecretTopic", post(pushed)).with_state(phone.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let push = Push { url, p256dh: b64::encode(phone.secret.public_key().to_encoded_point(false).as_bytes()), auth: b64::encode(&phone.auth) };
    anna.set_push(Some(push.clone()));
    {
        phone.config().0.save(&anna).unwrap();
        drop(anna);
    }
    let on = phone.start().await;
    let file = phone.dir.path().join("photo.jpg");
    std::fs::write(&file, b"hello").unwrap();
    let e = on.offer(&file, Duration::from_secs(86400)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config { relay_url: None, relay_code: None, relay_only: false, download_dir: dir.path().join("in"), rules: by_policy(AlwaysAuto), disk: None, open: by_path() };
    let bob = Online::start(bob, cfg).await.unwrap().0;
    bob.sync().await.unwrap();
    (phone, push, id, e, bob, dir)
}

async fn get(by: &Online, from: &str, e: &EntryId) -> Result<PathBuf, String> {
    by.get(from, e, &|_| {}).await.map_err(|e| e.to_string())
}

#[tokio::test]
async fn a_sleeping_phone_is_woken() {
    let h = host().await;
    let (phone, _, anna, e, bob, _dir) = anna_and_bob(&h).await;
    // Awake: nobody bothers the push service.
    get(&bob, &anna, &e).await.unwrap();
    assert!(phone.knocks.lock().unwrap().is_empty());
    // Properly stopped: Bob knows that it's away.
    phone.running().stop().await;
    let start = Instant::now();
    assert_eq!(std::fs::read(get(&bob, &anna, &e).await.unwrap()).unwrap(), b"hello");
    println!("woken after a goodbye in {:?}", start.elapsed());
    assert_eq!(phone.knocks.lock().unwrap().len(), 1);
    // Killed by the system: Bob only notices that nobody answers.
    phone.kill().await;
    let start = Instant::now();
    get(&bob, &anna, &e).await.unwrap();
    println!("woken after being killed in {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_secs(15));
    assert_eq!(phone.knocks.lock().unwrap().len(), 2);
    // Neither server learns anything from it.
    let bob_id = bob.change(|z| Ok(z.key.id())).await.unwrap();
    let boxes: Vec<u8> = h.server.dump().iter().flat_map(|(_, i)| i.concat()).collect();
    let seen = [boxes, phone.knocks.lock().unwrap().concat()].concat();
    for secret in ["SecretTopic", &bob_id, &anna, &phone.zone.to_string()] {
        assert!(!seen.windows(secret.len()).any(|w| w == secret.as_bytes()), "{secret}");
    }
    // The push service has forgotten the phone.
    phone.running().stop().await;
    *phone.broken.lock().unwrap() = Some(StatusCode::GONE);
    let start = Instant::now();
    let err = get(&bob, &anna, &e).await.unwrap_err();
    assert!(err.contains("can't be woken") && err.contains("410") && !err.contains("SecretTopic"), "{err}");
    assert!(start.elapsed() < Duration::from_secs(10));
}

/// Takes half a minute: `cargo test --test wake -- --ignored`
#[tokio::test]
#[ignore]
async fn a_phone_that_stays_asleep() {
    let h = host().await;
    let (phone, _, anna, e, bob, _dir) = anna_and_bob(&h).await;
    phone.running().stop().await;
    *phone.broken.lock().unwrap() = Some(StatusCode::OK);
    let err = get(&bob, &anna, &e).await.unwrap_err();
    assert!(err.contains("doesn't wake up"), "{err}");
}

#[tokio::test]
async fn only_someone_in_the_zone_wakes() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Fake {
        at: i64,
        to: String,
    }
    impl Note for Fake {
        const KIND: &'static [u8] = b"sharezone/v2/knock\0";
    }
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let other = Zone::create(&h.url, "Other", &user("Bob", &phrase().id())).unwrap();
    let knock = |key: &DeviceKey, zone: &ZoneId, to: &str, ago: i64| serde_json::to_vec(&Signed::new(key, zone, &Fake { at: now_ms() - ago, to: to.into() })).unwrap();
    let (a, zone) = (anna.key.id(), anna.log.zone);
    assert!(anna.knocked(&knock(&bob.key, &zone, &a, 0)));
    assert!(anna.knocked(&knock(&bob.key, &zone, &a, 60_000)));
    assert!(!anna.knocked(&knock(&bob.key, &zone, &a, 3_600_000)), "an old one");
    assert!(!anna.knocked(&knock(&bob.key, &zone, &a, -3_600_000)), "from the future");
    assert!(!anna.knocked(&knock(&bob.key, &zone, &bob.key.id(), 0)), "for someone else");
    assert!(!anna.knocked(&knock(&bob.key, &other.log.zone, &a, 0)), "about another zone");
    assert!(!anna.knocked(&knock(&DeviceKey::generate(), &zone, &a, 0)), "by a stranger");
    assert!(!anna.knocked(b"{}") && !anna.knocked(b""));
    let bob_id = me(&bob);
    anna.remove(&bob_id).unwrap();
    assert!(!anna.knocked(&knock(&bob.key, &zone, &a, 0)), "by someone removed");
    bob.sync().await.unwrap();
}

/// Someone who left could go on waking the phone. It notices that it needs another address,
/// also if it slept through all of it.
#[tokio::test]
async fn a_new_address_after_a_removal() {
    let h = host().await;
    let push = |n: u8| {
        let key = SecretKey::random(&mut rand::rngs::OsRng).public_key().to_encoded_point(false);
        Some(Push { url: format!("https://push.example.org/{n}"), p256dh: b64::encode(key.as_bytes()), auth: b64::encode(&[n; 16]) })
    };
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut phone = join(&mut anna, sharezone_accountless::join::Kind::Device, "Phone", &phrase()).await;
    let bob = person(&mut anna, Member, "Bob").await;
    phone.sync().await.unwrap();
    phone.set_push(push(1));
    phone.set_presence(None);
    phone.sync().await.unwrap();
    assert!(!phone.push_is_outdated());
    let disk = Disk::open(None, None).unwrap();
    disk.save(&phone).unwrap();
    // Carla comes and goes while the phone sleeps. She has seen its address, too.
    let mut carla = person(&mut anna, Member, "Carla").await;
    anna.sync().await.unwrap();
    carla.sync().await.unwrap();
    assert!(carla.push_of(&phone.key.id()).unwrap().url.ends_with("/1"));
    let carla_id = me(&carla);
    anna.remove(&carla_id).unwrap();
    anna.sync().await.unwrap();
    let mut phone = disk.load(&phone.log.zone).unwrap();
    assert!(!phone.push_is_outdated());
    phone.sync().await.unwrap();
    assert!(phone.push_is_outdated());
    phone.set_push(push(2));
    phone.set_presence(None);
    phone.sync().await.unwrap();
    assert!(!phone.push_is_outdated());
    disk.save(&phone).unwrap();
    assert!(!disk.load(&phone.log.zone).unwrap().push_is_outdated());
    anna.sync().await.unwrap();
    carla.sync().await.unwrap();
    let id = phone.key.id();
    assert!(anna.push_of(&id).unwrap().url.ends_with("/2"));
    assert!(carla.push_of(&id).unwrap().url.ends_with("/1"));
    drop(bob);
}
