//! M4 transfers end to end: a real sharezone-server, devices with real iroh endpoints (direct
//! over loopback, no relay), the WebSocket event stream waking the source, request policies,
//! decisions, resume, hash checks and Wi-Fi-only.

use std::{path::Path, sync::Arc, time::Duration};

use sharezone_core::{
    Conditions, Core, DetectOutcome, DetectedFile, EntryKind, PathOpener, RequestPolicy, ServeOutcome, TransferConfig, TransferPrefs,
    Transfers,
    events::{self, StreamEvent},
    store::now_ms,
    transfer::{Direction, Phase},
};
use sharezone_proto::{CreateInviteReq, GlobalRole, Platform, RequestId, ZoneId, ZoneRole};
use sharezone_server::{AppState, Config, serve};
use tokio::{net::TcpListener, sync::mpsc};

async fn start(dir: &Path) -> (String, String) {
    let setup_file = dir.join("setup-invite");
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        db_path: dir.join("sz.db"),
        push_rewrites: vec![],
        ack_timeout: Duration::from_secs(3),
        setup_invite_file: Some(setup_file.clone()),
        store_lists: true,
    };
    let listener = TcpListener::bind(cfg.bind).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(AppState::new(cfg).unwrap(), listener));
    for _ in 0..100 {
        if setup_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (format!("http://{addr}"), std::fs::read_to_string(&setup_file).unwrap().trim().to_string())
}

fn transfers(core: &Arc<Core>, dir: &Path) -> Arc<Transfers> {
    Transfers::new(core.clone(), TransferConfig { relay_url: None, download_dir: dir.to_path_buf() }, Arc::new(PathOpener))
}

/// A file in the source's folder, indexed the way the desktop engine does it.
fn add_file(core: &Core, dir: &Path, media_id: i64, name: &str, bytes: &[u8]) {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    let f = DetectedFile {
        volume: "fs:test".into(),
        media_id,
        uri: path.to_string_lossy().into_owned(),
        name: name.into(),
        size: bytes.len() as u64,
        mime: "image/jpeg".into(),
        kind: EntryKind::Photo,
        taken_at: None,
        added_at: now_ms(),
    };
    let DetectOutcome::New(id) = core.store().record_detected(&f).unwrap() else { panic!() };
    core.store().set_thumbnail(id, b"t").unwrap();
    assert!(core.store().set_hash(id, &sharezone_crypto::hash::blake3(bytes)).unwrap());
}

fn data(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| ((i * 31 + seed as usize * 7) % 251) as u8).collect()
}

/// The source side as an app runs it: the event stream wakes it, it serves, and requests that
/// need a decision are handed to the "user" (`asks`).
fn run_source(t: Arc<Transfers>, cond: Arc<std::sync::Mutex<Conditions>>, asks: mpsc::UnboundedSender<RequestId>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(events::run(t.core().clone(), tx));
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let StreamEvent::Event(ev) = ev else { continue };
            let Some(id) = t.on_event(&ev) else { continue };
            let (t, asks, c) = (t.clone(), asks.clone(), *cond.lock().unwrap());
            tokio::spawn(async move {
                match t.serve(&id, c).await {
                    Ok(ServeOutcome::NeedsDecision) => {
                        let _ = asks.send(id);
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("serve failed: {e}"),
                }
            });
        }
    });
}

fn entry_named(core: &Core, zone: &ZoneId, name: &str) -> uuid::Uuid {
    core.entries(zone).unwrap().into_iter().find(|e| e.meta.as_ref().is_some_and(|m| m.name == name)).unwrap().entry_id
}

#[tokio::test(flavor = "multi_thread")]
async fn transfers_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let (origin, setup) = start(tmp.path()).await;
    let dir = |n: &str| {
        let d = tmp.path().join(n);
        std::fs::create_dir_all(&d).unwrap();
        d
    };

    // alice: phone (source) and laptop; bob: another user in the zone
    let phone = Arc::new(Core::open(None, &origin).unwrap());
    phone.redeem_invite(&setup, "alice", "alice-password-1").await.unwrap();
    phone.login("alice", "alice-password-1", "Pixel", Platform::Android).await.unwrap();
    let laptop = Arc::new(Core::open(None, &origin).unwrap());
    laptop.login("alice", "alice-password-1", "Laptop", Platform::Linux).await.unwrap();
    phone.approve_device(&laptop.link_qr_payload(), "Laptop").await.unwrap();
    let zone = phone.create_zone("Home").await.unwrap();
    let inv = phone
        .api()
        .create_invite(&CreateInviteReq { role: GlobalRole::User, zone_id: Some(zone), zone_role: Some(ZoneRole::Member), expires_in_hours: None })
        .await
        .unwrap();
    let bob = Arc::new(Core::open(None, &origin).unwrap());
    let bob_id = bob.redeem_invite(&inv.token, "bob", "bob-password-12").await.unwrap();
    bob.login("bob", "bob-password-12", "Bob phone", Platform::Android).await.unwrap();
    phone.add_member(&zone, &bob_id, ZoneRole::Member).await.unwrap();

    let src_dir = dir("phone-files");
    let big = data(3 * 1024 * 1024 + 123, 1);
    add_file(&phone, &src_dir, 1, "PXL_big.jpg", &big);
    add_file(&phone, &src_dir, 2, "PXL_two.jpg", &data(500_000, 2));
    add_file(&phone, &src_dir, 3, "PXL_three.jpg", &data(200_000, 3));
    phone.sync_zone(&zone).await.unwrap();
    laptop.sync_zone(&zone).await.unwrap();
    bob.sync_zone(&zone).await.unwrap();

    let src = transfers(&phone, &dir("phone-dl"));
    let cond = Arc::new(std::sync::Mutex::new(Conditions::default()));
    let (asks_tx, mut asks) = mpsc::unbounded_channel();
    run_source(src.clone(), cond.clone(), asks_tx);
    tokio::time::sleep(Duration::from_millis(300)).await; // event stream connected

    // --- 1. alice's laptop: own device, no prompt; bytes arrive intact
    let laptop_dl = dir("laptop-dl");
    let lt = transfers(&laptop, &laptop_dl);
    let big_entry = entry_named(&laptop, &zone, "PXL_big.jpg");
    let path = tokio::time::timeout(Duration::from_secs(60), lt.download(&zone, &big_entry)).await.unwrap().unwrap();
    assert_eq!(path, laptop_dl.join("PXL_big.jpg"));
    assert_eq!(std::fs::read(&path).unwrap(), big);
    assert_eq!(laptop.store().download_path(&big_entry).unwrap().as_deref(), Some(path.to_str().unwrap()));
    let t = &lt.list()[0];
    assert_eq!((t.direction, t.done, t.total), (Direction::Receive, big.len() as u64, big.len() as u64));
    assert_eq!(t.peer, "Pixel");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let s = src.list().into_iter().find(|x| x.entry_id == big_entry).unwrap();
    assert_eq!((s.direction, &s.phase, &s.peer), (Direction::Send, &Phase::Done { path: None }, &"Laptop".to_string()));

    // the same name again gets a number instead of overwriting
    let again = tokio::time::timeout(Duration::from_secs(60), lt.download(&zone, &big_entry)).await.unwrap().unwrap();
    assert_eq!(again, laptop_dl.join("PXL_big (2).jpg"));

    // --- 2. resume: half of the file is already there from an interrupted run
    let two = entry_named(&laptop, &zone, "PXL_two.jpg");
    let part_dir = laptop_dl.join(".sharezone-partial");
    std::fs::create_dir_all(&part_dir).unwrap();
    std::fs::write(part_dir.join(format!("{two}.part")), &data(500_000, 2)[..250_000]).unwrap();
    let p = lt.download(&zone, &two).await.unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), data(500_000, 2));
    assert!(!part_dir.join(format!("{two}.part")).exists());

    // a partial file with wrong bytes fails the hash check and is discarded; a retry works
    let three = entry_named(&laptop, &zone, "PXL_three.jpg");
    std::fs::write(part_dir.join(format!("{three}.part")), vec![0u8; 1000]).unwrap();
    let e = lt.download(&zone, &three).await.unwrap_err().to_string();
    assert!(e.contains("didn't match"), "{e}");
    assert!(!part_dir.join(format!("{three}.part")).exists());
    let p = lt.download(&zone, &three).await.unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), data(200_000, 3));

    // --- 3. bob: another user, so the phone asks; yes once, no once
    let bt = transfers(&bob, &dir("bob-dl"));
    let bt2 = bt.clone();
    let dl = tokio::spawn(async move { bt2.download(&zone, &three).await });
    let ask = tokio::time::timeout(Duration::from_secs(20), asks.recv()).await.unwrap().unwrap();
    let pending = src.list().into_iter().find(|x| x.request_id == ask).unwrap();
    assert_eq!((pending.phase, pending.peer.as_str()), (Phase::Ask, "bob (Bob phone)"));
    assert_eq!(src.decide(&ask, true, Conditions::default()).await.unwrap(), ServeOutcome::Sent);
    assert_eq!(std::fs::read(dl.await.unwrap().unwrap()).unwrap(), data(200_000, 3));

    let bt2 = bt.clone();
    let dl = tokio::spawn(async move { bt2.download(&zone, &big_entry).await });
    let ask = tokio::time::timeout(Duration::from_secs(20), asks.recv()).await.unwrap().unwrap();
    src.decide(&ask, false, Conditions::default()).await.unwrap();
    let e = dl.await.unwrap().unwrap_err().to_string();
    assert!(e.contains("declined"), "{e}");

    // with "always auto" bob gets it without a prompt
    src.set_prefs(TransferPrefs { policy: RequestPolicy::AlwaysAuto, ..src.prefs().unwrap() }).unwrap();
    let two_bob = entry_named(&bob, &zone, "PXL_two.jpg");
    assert_eq!(std::fs::read(bt.download(&zone, &two_bob).await.unwrap()).unwrap(), data(500_000, 2));

    // --- 4. Wi-Fi only while the phone is on mobile data: refused with a reason
    src.set_prefs(TransferPrefs { wifi_only: true, ..src.prefs().unwrap() }).unwrap();
    cond.lock().unwrap().metered = true;
    let e = lt.download(&zone, &two).await.unwrap_err().to_string();
    assert!(e.contains("Wi-Fi"), "{e}");
    cond.lock().unwrap().metered = false;

    // --- 5. the source deleted the file: refused, not a crash
    std::fs::remove_file(src_dir.join("PXL_two.jpg")).unwrap();
    phone.store().mark_deleted("fs:test", 2).unwrap();
    let e = lt.download(&zone, &two).await.unwrap_err().to_string();
    assert!(e.contains("no longer"), "{e}");

    // --- 6. edited in place after it was shared (same size, other bytes): not sent
    std::fs::write(src_dir.join("PXL_three.jpg"), data(200_000, 9)).unwrap();
    let e = lt.download(&zone, &three).await.unwrap_err().to_string();
    assert!(e.contains("changed"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_source_fails_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let (origin, setup) = start(tmp.path()).await;
    let phone = Arc::new(Core::open(None, &origin).unwrap());
    phone.redeem_invite(&setup, "alice", "alice-password-1").await.unwrap();
    phone.login("alice", "alice-password-1", "Pixel", Platform::Android).await.unwrap();
    let laptop = Arc::new(Core::open(None, &origin).unwrap());
    laptop.login("alice", "alice-password-1", "Laptop", Platform::Linux).await.unwrap();
    phone.approve_device(&laptop.link_qr_payload(), "Laptop").await.unwrap();
    let zone = phone.create_zone("Home").await.unwrap();
    let files = tmp.path().join("files");
    std::fs::create_dir_all(&files).unwrap();
    add_file(&phone, &files, 1, "a.jpg", b"abc");
    phone.sync_zone(&zone).await.unwrap();
    laptop.sync_zone(&zone).await.unwrap();

    // nothing serves on the phone: the server's ack timeout (3 s here) ends it
    let lt = transfers(&laptop, &tmp.path().join("dl"));
    let entry = entry_named(&laptop, &zone, "a.jpg");
    let started = std::time::Instant::now();
    let e = lt.download(&zone, &entry).await.unwrap_err().to_string();
    assert!(e.contains("didn't answer"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(15));

    // when the phone comes back it finds no open request to serve
    let src = transfers(&phone, &tmp.path().join("pdl"));
    assert!(src.incoming_requests().await.unwrap().is_empty());
}
