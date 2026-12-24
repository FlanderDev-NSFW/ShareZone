//! Lists kept on the devices (DESIGN.md §14): a real server that stores none, devices with real
//! iroh endpoints that come and go, a device that forges, and one that isn't in the zone.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use iroh::{Endpoint, RelayMode, SecretKey, endpoint::presets};
use serde_json::{Value, json};
use sharezone_core::{
    Conditions, Core, DetectOutcome, DetectedFile, EntryKind, PathOpener, TransferConfig, Transfers,
    events::{self, StreamEvent},
    store::now_ms,
};
use sharezone_crypto::listing;
use sharezone_proto::{CreateInviteReq, EventKind, GlobalRole, ListBody, ListItem, Platform, ZoneId, ZoneRole};
use sharezone_server::{AppState, Config, serve};
use tokio::{net::TcpListener, runtime::Runtime, sync::mpsc, task::JoinHandle};
use uuid::Uuid;

/// Runs in its own runtime, so stopping it also ends its connections, as a real stop does.
struct Server {
    rt: Option<Runtime>,
    dir: PathBuf,
    port: u16,
}

impl Server {
    async fn start(dir: &Path, port: u16, store_lists: bool) -> Server {
        let cfg = Config {
            bind: format!("127.0.0.1:{port}").parse().unwrap(),
            db_path: dir.join("sz.db"),
            push_rewrites: vec![],
            ack_timeout: Duration::from_secs(3),
            setup_invite_file: Some(dir.join("setup-invite")),
            store_lists,
        };
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let mut tries = 0;
            let listener = loop {
                match TcpListener::bind(cfg.bind).await {
                    Ok(l) => break l,
                    Err(_) if tries < 100 => tokio::time::sleep(Duration::from_millis(50)).await,
                    Err(e) => panic!("{e}"),
                }
                tries += 1;
            };
            let state = AppState::new(cfg).unwrap();
            let _ = tx.send(listener.local_addr().unwrap().port());
            let _ = serve(state, listener).await;
        });
        let port = rx.await.unwrap();
        let s = Server { rt: Some(rt), dir: dir.into(), port };
        until("the server", || dir.join("setup-invite").exists()).await;
        s
    }

    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    async fn restart(mut self, store_lists: bool) -> Server {
        self.rt.take().unwrap().shutdown_background();
        tokio::time::sleep(Duration::from_millis(200)).await;
        Server::start(&self.dir, self.port, store_lists).await
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    // Well below the first retry: things have to work without one.
    for _ in 0..400 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("waited 20 s for: {what}");
}

/// A device with the app: syncs when it connects and when it hears of new entries.
struct App {
    core: Arc<Core>,
    t: Arc<Transfers>,
    dir: PathBuf,
    running: Option<JoinHandle<()>>,
    next_id: i64,
}

impl App {
    fn new(core: Arc<Core>, dir: PathBuf) -> App {
        std::fs::create_dir_all(dir.join("files")).unwrap();
        let t = Transfers::new(core.clone(), TransferConfig { relay_url: None, download_dir: dir.join("dl") }, Arc::new(PathOpener));
        App { core, t, dir, running: None, next_id: 1 }
    }

    fn online(&mut self) {
        let t = self.t.clone();
        self.running = Some(tokio::spawn(async move {
            let (tx, mut rx) = mpsc::unbounded_channel();
            // Ends with this task.
            let mut stream = tokio::task::JoinSet::new();
            stream.spawn(events::run(t.core().clone(), tx));
            while let Some(ev) = rx.recv().await {
                match ev {
                    StreamEvent::Connected { .. } => drop(t.core().sync_all().await),
                    StreamEvent::Event(ev) => {
                        if let Some(id) = t.on_event(&ev) {
                            let t = t.clone();
                            tokio::spawn(async move { t.serve(&id, Conditions::default()).await });
                        } else if ev.kind == EventKind::EntryAdded {
                            let _ = t.core().sync_all().await;
                        }
                    }
                    _ => {}
                }
            }
        }));
    }

    async fn offline(&mut self) {
        if let Some(r) = self.running.take() {
            r.abort();
            let _ = r.await;
        }
        self.t.shutdown().await;
    }

    fn add(&mut self, name: &str, bytes: &[u8]) {
        let path = self.dir.join("files").join(name);
        std::fs::write(&path, bytes).unwrap();
        let f = DetectedFile {
            volume: "fs:test".into(),
            media_id: self.next_id,
            uri: path.to_string_lossy().into_owned(),
            name: name.into(),
            size: bytes.len() as u64,
            mime: "image/jpeg".into(),
            kind: EntryKind::Photo,
            taken_at: None,
            added_at: now_ms(),
        };
        self.next_id += 1;
        let DetectOutcome::New(id) = self.core.store().record_detected(&f).unwrap() else { panic!() };
        self.core.store().set_thumbnail(id, b"preview").unwrap();
        assert!(self.core.store().set_hash(id, &sharezone_crypto::hash::blake3(bytes)).unwrap());
    }

    fn shows(&self, zone: &ZoneId) -> Vec<String> {
        let mut v: Vec<String> = self.core.entries(zone).unwrap().into_iter().filter_map(|e| e.meta.map(|m| m.name)).collect();
        v.sort();
        v
    }

    async fn until_shows(&self, zone: &ZoneId, names: &[&str]) {
        until(&format!("{names:?} on {}", self.dir.display()), || self.shows(zone) == names).await;
    }

    fn entry(&self, zone: &ZoneId, name: &str) -> Uuid {
        self.core.entries(zone).unwrap().into_iter().find(|e| e.meta.as_ref().is_some_and(|m| m.name == name)).unwrap().entry_id
    }
}

async fn sign_up(srv: &Server, dir: &Path, token: &str, user: &str, device: &str) -> (App, Uuid) {
    let core = Arc::new(Core::open(None, &srv.origin()).unwrap());
    let id = core.redeem_invite(token, user, &format!("{user}-password-1")).await.unwrap();
    core.login(user, &format!("{user}-password-1"), device, Platform::Linux).await.unwrap();
    (App::new(core, dir.join(device)), id)
}

async fn add_device(srv: &Server, dir: &Path, by: &App, user: &str, device: &str) -> App {
    let core = Arc::new(Core::open(None, &srv.origin()).unwrap());
    core.login(user, &format!("{user}-password-1"), device, Platform::Linux).await.unwrap();
    by.core.approve_device(&core.link_qr_payload(), device).await.unwrap();
    App::new(core, dir.join(device))
}

/// Phone, always-on box and laptop of alice, who has one zone.
async fn alice(srv: &Server, dir: &Path) -> (App, App, App, ZoneId) {
    let setup = std::fs::read_to_string(dir.join("setup-invite")).unwrap();
    let (phone, _) = sign_up(srv, dir, setup.trim(), "alice", "phone").await;
    let boxx = add_device(srv, dir, &phone, "alice", "box").await;
    let laptop = add_device(srv, dir, &phone, "alice", "laptop").await;
    let zone = phone.core.create_zone("Home").await.unwrap();
    phone.core.sync_zone(&zone).await.unwrap(); // hands out the key
    (phone, boxx, laptop, zone)
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_that_never_meet() {
    let tmp = tempfile::tempdir().unwrap();
    let srv = Server::start(tmp.path(), 0, false).await;
    let (mut phone, mut boxx, mut laptop, zone) = alice(&srv, tmp.path()).await;

    // Nobody is online: the phone keeps its list, the others see nothing.
    phone.add("one.jpg", b"first");
    phone.core.sync_all().await.unwrap();
    boxx.core.sync_all().await.unwrap();
    assert!(boxx.shows(&zone).is_empty());

    // The phone meets the box and leaves; then the laptop comes.
    boxx.online();
    phone.online();
    boxx.until_shows(&zone, &["one.jpg"]).await;
    phone.add("two.jpg", b"second");
    phone.core.sync_all().await.unwrap();
    boxx.until_shows(&zone, &["one.jpg", "two.jpg"]).await;
    phone.offline().await;
    laptop.online();
    laptop.until_shows(&zone, &["one.jpg", "two.jpg"]).await;
    let e = laptop.core.entries(&zone).unwrap().into_iter().next().unwrap();
    assert_eq!((e.source_device, e.thumb.as_deref()), (phone.core.device_id(), Some(&b"preview"[..])), "passed on, still the phone's");
    laptop.offline().await;

    // A file goes while the laptop is away, and the phone is gone again when it returns.
    phone.online();
    phone.core.store().mark_deleted("fs:test", 1).unwrap();
    phone.core.sync_all().await.unwrap();
    boxx.until_shows(&zone, &["two.jpg"]).await;
    phone.offline().await;
    assert_eq!(laptop.shows(&zone), ["one.jpg", "two.jpg"], "not told yet");
    laptop.online();
    laptop.until_shows(&zone, &["two.jpg"]).await;

    // A device added later gets everything, from the others.
    let mut tablet = add_device(&srv, tmp.path(), &phone, "alice", "tablet").await;
    phone.core.sync_zone(&zone).await.unwrap();
    phone.offline().await;
    tablet.online();
    tablet.until_shows(&zone, &["two.jpg"]).await;

    // The removed one doesn't come back from a device that missed the removal.
    laptop.core.sync_all().await.unwrap();
    boxx.core.sync_all().await.unwrap();
    assert_eq!(boxx.shows(&zone), ["two.jpg"]);

    for a in [&mut phone, &mut boxx, &mut laptop, &mut tablet] {
        a.offline().await;
    }
}

/// As after a restart of the server: nobody sees anybody online yet when they look.
#[tokio::test(flavor = "multi_thread")]
async fn all_connect_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let mut srv = Server::start(tmp.path(), 0, false).await;
    let (mut phone, mut boxx, mut laptop, zone) = alice(&srv, tmp.path()).await;
    for a in [&boxx, &laptop] {
        a.core.sync_all().await.unwrap();
    }
    let mut names = vec![];
    for round in 0..4 {
        for (who, a) in [("phone", &mut phone), ("box", &mut boxx), ("laptop", &mut laptop)] {
            let name = format!("{round}-{who}.jpg");
            a.add(&name, name.as_bytes());
            names.push(name);
            a.online();
        }
        names.sort();
        let want: Vec<&str> = names.iter().map(String::as_str).collect();
        for a in [&phone, &boxx, &laptop] {
            a.until_shows(&zone, &want).await;
        }
        for a in [&mut phone, &mut boxx, &mut laptop] {
            a.offline().await;
        }
        if round == 1 {
            srv = srv.restart(false).await;
        }
    }
    drop(srv);
}

/// A phone whose app isn't open: it only syncs now and then, or when a push wakes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_in_the_background() {
    let tmp = tempfile::tempdir().unwrap();
    let srv = Server::start(tmp.path(), 0, false).await;
    let (mut phone, mut boxx, mut laptop, zone) = alice(&srv, tmp.path()).await;
    phone.add("one.jpg", b"first");
    laptop.core.sync_all().await.unwrap(); // shares what's added after it joined
    laptop.add("other.jpg", b"from the laptop");
    laptop.core.sync_all().await.unwrap();
    phone.core.sync_all().await.unwrap();
    let box_id = boxx.core.device_id();
    assert!(phone.core.store().has_news_for(&zone, &phone.core.device_id(), &box_id).unwrap());
    boxx.online();
    // The box publishes its address with its first sync; the server's push comes after that.
    for _ in 0..200 {
        if phone.core.api().device_addr(&box_id).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    phone.core.sync_all().await.unwrap();
    boxx.until_shows(&zone, &["one.jpg"]).await;
    assert!(!phone.core.store().has_news_for(&zone, &phone.core.device_id(), &box_id).unwrap());
    laptop.core.sync_all().await.unwrap();
    boxx.until_shows(&zone, &["one.jpg", "other.jpg"]).await;
    // One visit works both ways: the laptop heard of the phone's file, and the phone hears of
    // the laptop's as soon as it has news itself.
    assert_eq!(laptop.shows(&zone), ["one.jpg", "other.jpg"]);
    phone.add("two.jpg", b"second");
    phone.core.sync_all().await.unwrap();
    assert_eq!(phone.shows(&zone).iter().filter(|n| *n == "other.jpg").count(), 1);
    boxx.until_shows(&zone, &["one.jpg", "other.jpg", "two.jpg"]).await;
    boxx.offline().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_and_restarts() {
    let tmp = tempfile::tempdir().unwrap();
    let srv = Server::start(tmp.path(), 0, false).await;
    let (mut phone, mut boxx, _, zone) = alice(&srv, tmp.path()).await;
    let bytes: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
    phone.add("big.jpg", &bytes);
    phone.online();
    boxx.online();
    boxx.until_shows(&zone, &["big.jpg"]).await;
    let entry = boxx.entry(&zone, "big.jpg");
    assert_eq!(std::fs::read(boxx.t.download(&zone, &entry).await.unwrap()).unwrap(), bytes);

    // Another zone of the same people: the file isn't shared there, whatever a request says.
    let other = phone.core.create_zone("Other").await.unwrap();
    phone.core.sync_zone(&other).await.unwrap();
    let listed = sharezone_proto::ListedAt { zone_id: other, source_device: phone.core.device_id() };
    let r = boxx.core.api().create_request(&entry, listed).await.unwrap();
    let mut end = None;
    for _ in 0..200 {
        end = boxx.core.api().requests(None, false).await.unwrap().into_iter().find(|x| x.id == r.id && x.status.is_final());
        if end.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let end = end.expect("an answer");
    assert_eq!((end.status, end.detail.as_deref()), (sharezone_proto::RequestStatus::Failed, Some("the file is no longer on the other device")));

    // The server restarts and has forgotten addresses and who is online: all goes on.
    let srv = srv.restart(false).await;
    phone.add("later.jpg", b"later");
    for _ in 0..200 {
        let _ = phone.core.sync_all().await;
        if boxx.shows(&zone) == ["big.jpg", "later.jpg"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    boxx.until_shows(&zone, &["big.jpg", "later.jpg"]).await;
    let entry = boxx.entry(&zone, "later.jpg");
    assert_eq!(std::fs::read(boxx.t.download(&zone, &entry).await.unwrap()).unwrap(), b"later");
    phone.offline().await;
    boxx.offline().await;
    drop(srv);
}

#[tokio::test(flavor = "multi_thread")]
async fn switching_the_server_both_ways() {
    let tmp = tempfile::tempdir().unwrap();
    let srv = Server::start(tmp.path(), 0, true).await;
    let (mut phone, mut boxx, mut laptop, zone) = alice(&srv, tmp.path()).await;
    phone.add("one.jpg", b"first");
    phone.add("two.jpg", b"second");
    phone.core.sync_all().await.unwrap();
    boxx.core.sync_all().await.unwrap();
    assert_eq!(boxx.shows(&zone), ["one.jpg", "two.jpg"], "from the server");

    let srv = srv.restart(false).await;
    phone.core.sync_all().await.unwrap();
    assert_eq!(phone.core.store().list_items_after(&zone, &BTreeMap::new(), 10).unwrap().len(), 2, "listed anew by itself");
    boxx.core.sync_all().await.unwrap();
    assert_eq!(boxx.shows(&zone), ["one.jpg", "two.jpg"], "what it knew stays");
    phone.core.store().mark_deleted("fs:test", 1).unwrap();
    phone.add("three.jpg", b"third");
    phone.online();
    boxx.online();
    phone.core.sync_all().await.unwrap();
    boxx.until_shows(&zone, &["three.jpg", "two.jpg"]).await;
    phone.offline().await;
    // This one knew nothing before the switch.
    laptop.online();
    laptop.until_shows(&zone, &["three.jpg", "two.jpg"]).await;
    laptop.offline().await;
    boxx.offline().await;

    let srv = srv.restart(true).await;
    phone.core.sync_all().await.unwrap();
    phone.add("four.jpg", b"fourth");
    phone.core.store().mark_deleted("fs:test", 2).unwrap();
    phone.core.sync_all().await.unwrap();
    boxx.core.sync_all().await.unwrap();
    assert_eq!(boxx.shows(&zone), ["four.jpg", "three.jpg"], "from the server again");
    drop(srv);
}

/// A device that speaks the protocol by hand.
struct Raw(Endpoint);

impl Raw {
    async fn new(core: &Core) -> Raw {
        let sk = SecretKey::from_bytes(&core.device_key().seed());
        Raw(Endpoint::builder(presets::Minimal).secret_key(sk).relay_mode(RelayMode::Disabled).bind().await.unwrap())
    }

    /// Greets `to`; if let in, sends `items`. Returns its first and its last answer.
    async fn swap(&self, to: &App, addr: &sharezone_proto::DeviceAddr, zone: &ZoneId, items: &[ListItem]) -> (Value, Option<Value>) {
        let id = iroh::EndpointId::from_bytes(hex::decode(to.core.device_id()).unwrap()[..].try_into().unwrap()).unwrap();
        let mut a = iroh::EndpointAddr::new(id);
        for d in &addr.direct_addrs {
            a = a.with_ip_addr(d.parse().unwrap());
        }
        let c = self.0.connect(a, b"sharezone/list/1").await.unwrap();
        let (mut s, mut r) = c.open_bi().await.unwrap();
        async fn put(s: &mut iroh::endpoint::SendStream, v: Value) {
            let b = serde_json::to_vec(&v).unwrap();
            s.write_all(&(b.len() as u32).to_be_bytes()).await.unwrap();
            s.write_all(&b).await.unwrap();
        }
        async fn get(r: &mut iroh::endpoint::RecvStream) -> Value {
            let mut n = [0; 4];
            r.read_exact(&mut n).await.unwrap();
            let mut b = vec![0; u32::from_be_bytes(n) as usize];
            r.read_exact(&mut b).await.unwrap();
            serde_json::from_slice(&b).unwrap()
        }
        put(&mut s, json!({"v": 1, "zone": zone, "have": {}})).await;
        let first = get(&mut r).await;
        if first["t"] != "have" {
            c.close(0u32.into(), b"");
            return (first, None);
        }
        for i in items {
            put(&mut s, json!({"t": "item", "item": i})).await;
        }
        put(&mut s, json!({"t": "end"})).await;
        put(&mut s, json!({"t": "stored", "refused": []})).await;
        let last = loop {
            let m = get(&mut r).await;
            if m["t"] == "stored" {
                break m;
            }
        };
        c.close(0u32.into(), b"");
        (first, Some(last))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn outsiders_and_forgers() {
    let tmp = tempfile::tempdir().unwrap();
    let srv = Server::start(tmp.path(), 0, false).await;
    let (mut phone, mut boxx, laptop, zone) = alice(&srv, tmp.path()).await;
    phone.add("one.jpg", b"first");
    phone.online();
    boxx.online();
    boxx.until_shows(&zone, &["one.jpg"]).await;
    phone.offline().await;
    let addr = laptop.core.api().device_addr(&boxx.core.device_id()).await.unwrap();

    // bob has an account here, but isn't in the zone.
    let inv = phone
        .core
        .api()
        .create_invite(&CreateInviteReq { role: GlobalRole::User, zone_id: None, zone_role: None, expires_in_hours: None })
        .await
        .unwrap();
    let (bob, bob_id) = sign_up(&srv, tmp.path(), &inv.token, "bob", "bob-pc").await;
    let raw_bob = Raw::new(&bob.core).await;
    let (first, _) = raw_bob.swap(&boxx, &addr, &zone, &[]).await;
    assert_eq!(first, json!({"t": "refuse", "reason": "not in this zone"}));
    assert_eq!(raw_bob.swap(&boxx, &addr, &Uuid::now_v7(), &[]).await.0, first, "nor does he learn which zones exist");

    // The laptop is in the zone, but only the phone can change the phone's list.
    let raw = Raw::new(&laptop.core).await;
    let genuine = boxx.core.store().list_items_after(&zone, &BTreeMap::new(), 10).unwrap().remove(0);
    let mut removal = ListItem { seq: genuine.seq + 1, body: None, ..genuine.clone() };
    removal = ListItem { source_device: genuine.source_device.clone(), ..listing::sign(laptop.core.device_key(), &zone, removal) };
    let (_, last) = raw.swap(&boxx, &addr, &zone, &[removal]).await;
    assert_eq!(last.unwrap()["refused"], json!([phone.core.device_id()]));
    // Nor list anything for someone outside of the zone.
    let now = now_ms();
    let foreign = ListItem {
        source_device: String::new(),
        seq: now,
        entry_id: Uuid::now_v7(),
        created_at: now,
        expires_at: now + 1_000_000,
        body: Some(ListBody { epoch: 0, meta_ct: vec![1; 40], thumb_ct: None }),
        signature: vec![],
    };
    let (_, last) = raw.swap(&boxx, &addr, &zone, &[listing::sign(bob.core.device_key(), &zone, foreign.clone())]).await;
    assert_eq!(last.unwrap()["refused"], json!([bob.core.device_id()]));
    // Taking over the phone's entry under its own name doesn't work either.
    let stolen = listing::sign(laptop.core.device_key(), &zone, ListItem { entry_id: genuine.entry_id, body: None, ..foreign.clone() });
    raw.swap(&boxx, &addr, &zone, &[stolen]).await;
    assert_eq!(boxx.shows(&zone), ["one.jpg"]);
    assert_eq!(boxx.core.store().list_items_after(&zone, &BTreeMap::new(), 10).unwrap()[0], genuine);

    // A viewer gets the list, but can't share.
    phone.core.add_member(&zone, &bob_id, ZoneRole::Viewer).await.unwrap();
    phone.core.sync_zone(&zone).await.unwrap();
    let (first, last) = raw_bob.swap(&boxx, &addr, &zone, &[listing::sign(bob.core.device_key(), &zone, foreign)]).await;
    assert_eq!((&first["t"], &last.unwrap()["refused"]), (&json!("have"), &json!([bob.core.device_id()])));
    // Out again: refused.
    phone.core.remove_member(&zone, &bob_id).await.unwrap();
    assert_eq!(raw_bob.swap(&boxx, &addr, &zone, &[]).await.0["t"], "refuse");
    phone.offline().await;
    boxx.offline().await;
}
