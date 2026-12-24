//! M6b: the desktop engine sending and receiving through a real sharezone-server (DESIGN.md
//! §12.4). The "phone" and "bob" are plain cores in this process; the desktop is a full engine
//! with its folder watcher, event stream and transfer engine, in a profile under a temp folder.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sharezone_core::events::{self, StreamEvent};
use sharezone_core::transfer::{Direction, Phase};
use sharezone_core::{Conditions, Core, DetectOutcome, DetectedFile, EntryKind, PathOpener, TransferConfig, TransferPrefs, Transfers, store::now_ms};
use sharezone_desktop::engine::{Engine, Folder, KeySource, Paths, Role, Settings};
use sharezone_proto::{CreateInviteReq, GlobalRole, Platform, ZoneId, ZoneRole};
use sharezone_server::{AppState, Config, serve};

fn wait_for<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Some(v) = f() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out waiting for: {what}");
}

fn data(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| ((i * 31 + seed as usize * 7) % 251) as u8).collect()
}

fn entry_named(core: &Core, zone: &ZoneId, name: &str) -> Option<uuid::Uuid> {
    core.entries(zone).ok()?.into_iter().find(|e| e.meta.as_ref().is_some_and(|m| m.name == name)).map(|e| e.entry_id)
}

fn transfers(core: &Arc<Core>, dir: &Path) -> Arc<Transfers> {
    std::fs::create_dir_all(dir).unwrap();
    Transfers::new(core.clone(), TransferConfig { relay_url: None, download_dir: dir.to_path_buf() }, Arc::new(PathOpener))
}

/// Serve whatever the event stream brings, without asking (the phone's own-device policy).
fn run_source(t: Arc<Transfers>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(events::run(t.core().clone(), tx));
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if let StreamEvent::Event(ev) = ev
                && let Some(id) = t.on_event(&ev)
            {
                let t = t.clone();
                tokio::spawn(async move {
                    let _ = t.serve(&id, Conditions::default()).await;
                });
            }
        }
    });
}

#[test]
fn desktop_sends_and_receives() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let setup_file = tmp.path().join("setup-invite");
    let origin = rt.block_on(async {
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            db_path: tmp.path().join("sz.db"),
            push_rewrites: vec![],
            ack_timeout: Duration::from_secs(3),
            setup_invite_file: Some(setup_file.clone()),
            store_lists: true,
        };
        let listener = tokio::net::TcpListener::bind(cfg.bind).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(AppState::new(cfg).unwrap(), listener));
        format!("http://{addr}")
    });
    let setup = wait_for("setup invite", 5, || std::fs::read_to_string(&setup_file).ok()).trim().to_string();

    // alice's phone (a plain core) and her desktop (the engine), approved by the phone.
    let phone = Arc::new(Core::open(None, &origin).unwrap());
    rt.block_on(async {
        phone.redeem_invite(&setup, "alice", "alice-password-1").await.unwrap();
        phone.login("alice", "alice-password-1", "Pixel", Platform::Android).await.unwrap();
    });
    let root = tmp.path().join("desktop");
    let paths = Paths::under(&root);
    let e = Engine::open(paths.clone(), &origin, KeySource::Fixed([5; 32])).unwrap();
    e.block_on(e.core.login("alice", "alice-password-1", "Desktop", Platform::Linux)).unwrap();
    rt.block_on(phone.approve_device(&e.core.link_qr_payload(), "Desktop")).unwrap();

    // A zone with bob in it.
    let (zone, bob) = rt.block_on(async {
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
        (zone, bob)
    });

    // The desktop watches its profile's Pictures and Download, without notifications.
    let home = paths.media_root.clone().unwrap();
    let pics = home.join("Pictures");
    let downloads = home.join("Download");
    std::fs::create_dir_all(&pics).unwrap();
    std::fs::create_dir_all(&downloads).unwrap();
    let folders = vec![Folder::new(pics.clone(), Role::Media).unwrap(), Folder::new(downloads.clone(), Role::Downloads).unwrap()];
    e.set_settings(Settings { folders: folders.clone(), autostart: false, notifications: false, theme: Default::default() });
    // The machine's real battery and network must not decide the test: no metered/battery rules.
    e.transfers.set_prefs(TransferPrefs { wifi_only: false, pause_on_low_battery: false, ..e.transfers.prefs().unwrap() }).unwrap();
    e.start_background();
    wait_for("event stream", 20, || e.status().borrow().live.then_some(()));

    // --- 1. receive: the phone publishes a photo, the desktop downloads it into Download/ShareZone.
    let phone_files = tmp.path().join("phone-files");
    std::fs::create_dir_all(&phone_files).unwrap();
    let photo = data(2 * 1024 * 1024 + 77, 1);
    std::fs::write(phone_files.join("PXL_1.jpg"), &photo).unwrap();
    let f = DetectedFile {
        volume: "fs:phone".into(),
        media_id: 1,
        uri: phone_files.join("PXL_1.jpg").to_string_lossy().into_owned(),
        name: "PXL_1.jpg".into(),
        size: photo.len() as u64,
        mime: "image/jpeg".into(),
        kind: EntryKind::Photo,
        taken_at: None,
        added_at: now_ms(),
    };
    let DetectOutcome::New(id) = phone.store().record_detected(&f).unwrap() else { panic!() };
    phone.store().set_thumbnail(id, b"t").unwrap();
    phone.store().set_hash(id, &sharezone_crypto::hash::blake3(&photo)).unwrap();
    let phone_t = rt.block_on(async {
        phone.sync_zone(&zone).await.unwrap();
        let t = transfers(&phone, &tmp.path().join("phone-dl"));
        run_source(t.clone());
        t
    });
    // The entry_added event makes the desktop sync on its own.
    let entry = wait_for("the phone's entry on the desktop", 20, || entry_named(&e.core, &zone, "PXL_1.jpg"));
    let saved = e.block_on(e.download(zone, entry)).unwrap().unwrap();
    assert_eq!(saved, paths.received().join("PXL_1.jpg"));
    assert_eq!(std::fs::read(&saved).unwrap(), photo);
    // Received files are never detected as the desktop's own.
    std::thread::sleep(Duration::from_secs(4));
    assert!(e.core.store().live_files(&folders[1].volume()).unwrap().is_empty(), "received file was indexed");

    // --- 2. send: a new photo on the desktop is published and the phone fetches it (own device).
    let desk = data(700_000, 2);
    std::fs::write(pics.join("desk.jpg"), &desk).unwrap();
    let desk_entry = wait_for("the desktop's photo on the phone", 40, || {
        rt.block_on(phone.sync_zone(&zone)).ok()?;
        entry_named(&phone, &zone, "desk.jpg")
    });
    let got = rt.block_on(phone_t.download(&zone, &desk_entry)).unwrap();
    assert_eq!(std::fs::read(&got).unwrap(), desk);
    let sent = e.transfers.list().into_iter().find(|t| t.entry_id == desk_entry).unwrap();
    assert_eq!((sent.direction, sent.phase), (Direction::Send, Phase::Done { path: None }));

    // --- 3. bob asks: the desktop waits for a decision; Send delivers.
    let bob_t = transfers(&bob, &tmp.path().join("bob-dl"));
    let bob_entry = wait_for("the desktop's photo for bob", 20, || {
        rt.block_on(bob.sync_zone(&zone)).ok()?;
        entry_named(&bob, &zone, "desk.jpg")
    });
    let bt = bob_t.clone();
    let dl = rt.spawn(async move { bt.download(&zone, &bob_entry).await });
    let ask = wait_for("the ask on the desktop", 20, || e.transfers.list().into_iter().find(|t| t.phase == Phase::Ask));
    assert_eq!(ask.peer, "bob (Bob phone)");
    e.block_on(e.decide(ask.request_id, true)).unwrap().unwrap();
    assert_eq!(std::fs::read(rt.block_on(dl).unwrap().unwrap()).unwrap(), desk);

    // --- 4. edited in place after sharing (same size): the phone gets a reason, not other bytes.
    std::fs::write(pics.join("desk.jpg"), data(700_000, 3)).unwrap();
    let err = rt.block_on(phone_t.download(&zone, &desk_entry)).unwrap_err().to_string();
    assert!(err.contains("changed"), "{err}");

    // --- 5. auto-pull: with it on, a new phone photo arrives without asking.
    e.core.store().set_auto_pull(&zone, true).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let auto = data(300_000, 4);
    std::fs::write(phone_files.join("PXL_2.jpg"), &auto).unwrap();
    let f2 = DetectedFile {
        media_id: 2,
        uri: phone_files.join("PXL_2.jpg").to_string_lossy().into_owned(),
        name: "PXL_2.jpg".into(),
        size: auto.len() as u64,
        added_at: now_ms(),
        ..f
    };
    let DetectOutcome::New(id2) = phone.store().record_detected(&f2).unwrap() else { panic!() };
    phone.store().set_thumbnail(id2, b"t").unwrap();
    phone.store().set_hash(id2, &sharezone_crypto::hash::blake3(&auto)).unwrap();
    rt.block_on(phone.sync_zone(&zone)).unwrap();
    let pulled = paths.received().join("PXL_2.jpg");
    wait_for("the auto-pulled photo", 40, || (std::fs::read(&pulled).ok()? == auto).then_some(()));
    // PXL_1 came before auto-pull was switched on, and was downloaded anyway: one copy only.
    assert!(!paths.received().join("PXL_1 (1).jpg").exists());
}
