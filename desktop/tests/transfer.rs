//! The desktop engine in a zone, through a real sharezone-server (DESIGN.md §12.4). The desktop
//! is a full engine with its folder watcher, in a profile under a temp folder; the other
//! devices are plain hubs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sharezone_accountless::hub::{DEVICE_VALID, Event, Hub, Phase, Prefs, Stage};
use sharezone_accountless::{join::Kind, phrase, zone::Shared};
use sharezone_core::{Conditions, DetectOutcome, DetectedFile, EntryKind, store::now_ms};
use sharezone_desktop::engine::{Cmd, Engine, Folder, KeySource, Paths, Role, Settings, share_paths};
use sharezone_proto::{ZoneId, ZoneRole};
use sharezone_server::{AppState, Config, serve};
use tokio::sync::mpsc::UnboundedReceiver;

fn wait_for<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Some(v) = f() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for: {what}");
}

fn data(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| ((i * 31 + seed as usize * 7) % 251) as u8).collect()
}

fn named(hub: &Hub, zone: &ZoneId, name: &str) -> Option<Shared> {
    hub.files(zone).into_iter().find(|f| f.meta.name == name)
}

async fn device(dir: &Path) -> (Arc<Hub>, UnboundedReceiver<Event>) {
    std::fs::create_dir_all(dir).unwrap();
    Hub::open(Some(dir), None, dir.join("received"), Arc::new(|| Box::pin(async { Conditions::default() }))).await.unwrap()
}

/// `new` opens a link made by `by`, and both compare the code.
async fn bring(by: &Arc<Hub>, zone: ZoneId, kind: Kind, new: &Arc<Hub>, name: Option<&str>) {
    let i = by.invite(zone, kind, DEVICE_VALID).await.unwrap();
    let link = by.pairings()[0].link.clone();
    let j = new.join(&link, name, None).await.unwrap();
    let stage = |h: &Hub, id| h.pairings().into_iter().find(|p| p.id == id).unwrap().stage;
    let mut codes = vec![];
    for (h, id) in [(by, i), (new, j)] {
        codes.push(loop {
            match stage(h, id) {
                Stage::Compare { code, .. } => break code,
                Stage::Failed(e) => panic!("{e}"),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        });
    }
    assert_eq!(codes[0], codes[1]);
    by.confirm_pairing(i);
    while !matches!(stage(new, j), Stage::Done(_)) {
        assert!(!matches!(stage(new, j), Stage::Failed(_)), "{:?}", stage(new, j));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn share(hub: &Hub, dir: &Path, name: &str, content: &[u8]) {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    let f = DetectedFile {
        volume: "phone".into(),
        media_id: i64::from(content[0]),
        uri: path.to_string_lossy().into_owned(),
        name: name.into(),
        size: content.len() as u64,
        mime: "image/jpeg".into(),
        kind: EntryKind::Photo,
        taken_at: None,
        added_at: now_ms(),
    };
    let DetectOutcome::New(id) = hub.store.record_detected(&f).unwrap() else { panic!() };
    hub.store.set_thumbnail(id, b"small picture").unwrap();
    hub.store.set_hash(id, &sharezone_crypto::hash::blake3(content)).unwrap();
}

#[test]
fn desktop_sends_and_receives() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let origin = rt.block_on(async {
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            db_path: tmp.path().join("sz.db"),
            push_rewrites: vec![],
            ack_timeout: Duration::from_secs(3),
            setup_invite_file: None,
            store_lists: false,
        };
        let listener = tokio::net::TcpListener::bind(cfg.bind).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(AppState::new(cfg).unwrap(), listener));
        format!("http://{addr}")
    });

    // Alice's phone makes a zone; her desktop and Bob come into it.
    let paths = Paths::under(&tmp.path().join("desktop"));
    let e = Engine::open(paths.clone(), KeySource::Fixed([5; 32])).unwrap();
    let phone_dir = tmp.path().join("phone");
    let (phone, bob, zone) = rt.block_on(async {
        let (phone, _) = device(&phone_dir).await;
        phone.introduce("Alice", "Pixel", &phrase::new()).unwrap();
        let zone = phone.create(&origin, "Home").await.unwrap();
        let (bob, _) = device(&tmp.path().join("bob")).await;
        bob.introduce("Bob", "Bob's phone", &phrase::new()).unwrap();
        bring(&phone, zone, Kind::Person(ZoneRole::Member), &bob, None).await;
        (phone, bob, zone)
    });
    e.block_on(bring(&phone, zone, Kind::Device, &e.hub, Some("Desktop")));
    assert_eq!(e.hub.me().unwrap().name, "Alice");

    // The desktop watches its profile's Pictures and Download, without notifications.
    let home = paths.media_root.clone().unwrap();
    let (pics, downloads) = (home.join("Pictures"), home.join("Download"));
    std::fs::create_dir_all(&pics).unwrap();
    std::fs::create_dir_all(&downloads).unwrap();
    let folders = vec![Folder::new(pics.clone(), Role::Media).unwrap(), Folder::new(downloads.clone(), Role::Downloads).unwrap()];
    e.set_settings(Settings { folders: folders.clone(), autostart: false, notifications: false, theme: Default::default() });
    // The machine's real battery and network must not decide the test: no metered/battery rules.
    e.block_on(e.hub.set_prefs(Prefs { wifi_only: false, pause_on_low_battery: false, ..e.hub.prefs() })).unwrap();
    e.start_background();

    // --- 1. receive: the phone shares a photo, the desktop downloads it into Download/ShareZone.
    let photo = data(2 * 1024 * 1024 + 77, 1);
    share(&phone, &phone_dir, "PXL_1.jpg", &photo);
    rt.block_on(phone.publish()).unwrap();
    let f = wait_for("the phone's photo on the desktop", 20, || named(&e.hub, &zone, "PXL_1.jpg"));
    let small = f.preview.clone().unwrap();
    assert_eq!(wait_for("its preview", 20, || e.hub.preview(&zone, &small)), b"small picture");
    let saved = e.block_on(e.download(zone, f.entry)).unwrap().unwrap();
    assert_eq!(saved, paths.received().join("PXL_1.jpg"));
    assert_eq!(std::fs::read(&saved).unwrap(), photo);
    // Received files are never detected as the desktop's own.
    std::thread::sleep(Duration::from_secs(4));
    assert!(e.hub.store.live_files(&folders[1].volume()).unwrap().is_empty(), "received file was indexed");

    // --- 2. send: a new photo on the desktop is shared and the phone gets it without asking.
    let desk = data(700_000, 2);
    std::fs::write(pics.join("desk.jpg"), &desk).unwrap();
    let on_phone = wait_for("the desktop's photo on the phone", 40, || named(&phone, &zone, "desk.jpg"));
    assert_eq!(std::fs::read(rt.block_on(phone.download(zone, on_phone.entry)).unwrap()).unwrap(), desk);

    // --- 3. Bob asks: the desktop waits for a decision; Send delivers.
    wait_for("the desktop's photo for bob", 20, || named(&bob, &zone, "desk.jpg"));
    let dl = rt.spawn(bob.download(zone, on_phone.entry));
    let ask = wait_for("the question on the desktop", 20, || e.hub.transfers().into_iter().find(|t| t.phase == Phase::Question));
    assert_eq!((ask.who.as_str(), ask.name.as_str()), ("Bob (Bob's phone)", "desk.jpg"));
    assert!(e.hub.decide(ask.id, true));
    assert_eq!(std::fs::read(rt.block_on(dl).unwrap().unwrap()).unwrap(), desk);

    // --- 4. edited in place after sharing (same size): the phone gets a reason, not other bytes.
    std::fs::write(pics.join("desk.jpg"), data(700_000, 3)).unwrap();
    std::fs::remove_file(phone_dir.join("received/desk.jpg")).unwrap();
    let err = rt.block_on(phone.download(zone, on_phone.entry)).unwrap_err().to_string();
    assert!(err.contains("changed"), "{err}");

    // --- 5. shared by hand: once, again after it was taken out, and without a word if gone.
    let note = tmp.path().join("note.txt");
    std::fs::write(&note, b"by hand").unwrap();
    let by_hand = |paths: Vec<PathBuf>| e.send(Cmd::Share { zone, paths });
    by_hand(vec![note.clone(), tmp.path().join("nothing here")]);
    let first = wait_for("the note", 20, || named(&bob, &zone, "note.txt")).entry;
    assert_eq!(share_paths(&e.hub, &zone, std::slice::from_ref(&note)), 0, "it's there already");
    e.block_on(e.hub.unshare(&first)).unwrap();
    wait_for("the note being gone", 20, || named(&bob, &zone, "note.txt").is_none().then_some(()));
    by_hand(vec![note.clone()]);
    let again = wait_for("the note again", 20, || named(&bob, &zone, "note.txt")).entry;
    assert_ne!(first, again);

    // --- 6. by itself: once it's on, what the phone shares arrives without asking.
    e.hub.store.set_auto_pull(&zone, true).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let auto = data(300_000, 4);
    share(&phone, &phone_dir, "PXL_2.jpg", &auto);
    rt.block_on(phone.publish()).unwrap();
    let pulled = paths.received().join("PXL_2.jpg");
    wait_for("the photo coming by itself", 40, || (std::fs::read(&pulled).ok()? == auto).then_some(()));
    assert!(!paths.received().join("PXL_1 (1).jpg").exists());

    // --- 7. paused: nothing new is shared, and nothing from the pause afterwards.
    e.send(Cmd::Pause(None));
    wait_for("the pause", 5, || e.status().borrow().paused_until);
    std::fs::write(pics.join("private.jpg"), data(1000, 5)).unwrap();
    wait_for("noticing it", 20, || (e.hub.store.live_files(&folders[0].volume()).unwrap().len() == 2).then_some(()));
    std::thread::sleep(Duration::from_secs(2));
    e.send(Cmd::Resume);
    wait_for("the end of the pause", 5, || e.status().borrow().paused_until.is_none().then_some(()));
    // File times come from the kernel's coarse clock.
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(pics.join("public.jpg"), data(1000, 6)).unwrap();
    wait_for("the next one", 40, || named(&bob, &zone, "public.jpg"));
    assert!(named(&bob, &zone, "private.jpg").is_none());

    // --- 8. switched off: the others see that at once, and everything is there afterwards.
    let desktop = e.hub.zone(&zone).unwrap().device;
    assert!(bob.zone(&zone).unwrap().here.contains(&desktop));
    e.shut_down();
    wait_for("the goodbye", 10, || (!bob.zone(&zone)?.here.contains(&desktop)).then_some(()));
}
