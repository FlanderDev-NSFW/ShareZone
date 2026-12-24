//! M5 core features end to end against a real sharezone-server: GPS stripping on the way out,
//! and zone key rotation after a device signs out (revokes itself).

use std::{path::Path, sync::Arc, time::Duration};

use sharezone_core::{
    Conditions, Core, DetectOutcome, DetectedFile, EntryKind, PathOpener, TransferConfig, TransferPrefs, Transfers,
    events::{self, StreamEvent},
    store::now_ms,
};
use sharezone_proto::Platform;
use sharezone_server::{AppState, Config, serve};
use tokio::net::TcpListener;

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

/// A JPEG whose EXIF has a GPS IFD with a latitude of 52°31' (little endian), plus `body`.
fn jpeg_with_gps(body: usize) -> Vec<u8> {
    let mut t: Vec<u8> = b"II".to_vec();
    t.extend(42u16.to_le_bytes());
    t.extend(8u32.to_le_bytes());
    t.extend(1u16.to_le_bytes()); // IFD0: the GPS pointer only
    t.extend(0x8825u16.to_le_bytes());
    t.extend(4u16.to_le_bytes());
    t.extend(1u32.to_le_bytes());
    t.extend(26u32.to_le_bytes());
    t.extend(0u32.to_le_bytes());
    t.extend(1u16.to_le_bytes()); // GPS IFD at 26: GPSLatitude, 3 rationals at 44
    t.extend(2u16.to_le_bytes());
    t.extend(5u16.to_le_bytes());
    t.extend(3u32.to_le_bytes());
    t.extend(44u32.to_le_bytes());
    t.extend(0u32.to_le_bytes());
    for v in [52u32, 1, 31, 1, 0, 1] {
        t.extend(v.to_le_bytes());
    }
    let mut seg = b"Exif\0\0".to_vec();
    seg.extend(&t);
    let mut j = vec![0xFF, 0xD8, 0xFF, 0xE1];
    j.extend(((seg.len() + 2) as u16).to_be_bytes());
    j.extend(&seg);
    j.extend([0xFF, 0xDA, 0, 2]);
    j.extend((0..body).map(|i| (i % 251) as u8));
    j
}

fn run_source(t: Arc<Transfers>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(events::run(t.core().clone(), tx));
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let StreamEvent::Event(ev) = ev else { continue };
            t.core().handle_event(&ev).await;
            if let Some(id) = t.on_event(&ev) {
                let t = t.clone();
                tokio::spawn(async move {
                    let _ = t.serve(&id, Conditions::default()).await;
                });
            }
        }
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn gps_stripping_and_rotation_on_sign_out() {
    let tmp = tempfile::tempdir().unwrap();
    let (origin, setup) = start(tmp.path()).await;
    let phone = Arc::new(Core::open(None, &origin).unwrap());
    phone.redeem_invite(&setup, "alice", "alice-password-1").await.unwrap();
    phone.login("alice", "alice-password-1", "Pixel", Platform::Android).await.unwrap();
    let laptop = Arc::new(Core::open(None, &origin).unwrap());
    laptop.login("alice", "alice-password-1", "Laptop", Platform::Linux).await.unwrap();
    phone.approve_device(&laptop.link_qr_payload(), "Laptop").await.unwrap();
    let zone = phone.create_zone("Home").await.unwrap();

    // --- GPS: the phone removes location data; the laptop gets the stripped bytes.
    let src = Transfers::new(phone.clone(), TransferConfig { relay_url: None, download_dir: tmp.path().join("phone-dl") }, Arc::new(PathOpener));
    src.set_prefs(TransferPrefs { strip_gps: true, ..src.prefs().unwrap() }).unwrap();
    run_source(src.clone());
    let original = jpeg_with_gps(400_000);
    let path = tmp.path().join("IMG_gps.jpg");
    std::fs::write(&path, &original).unwrap();
    let f = DetectedFile {
        volume: "fs:test".into(),
        media_id: 1,
        uri: path.to_string_lossy().into_owned(),
        name: "IMG_gps.jpg".into(),
        size: original.len() as u64,
        mime: "image/jpeg".into(),
        kind: EntryKind::Photo,
        taken_at: None,
        added_at: now_ms(),
    };
    let DetectOutcome::New(id) = phone.store().record_detected(&f).unwrap() else { panic!() };
    phone.store().set_thumbnail(id, b"t").unwrap();
    let (h, size, stripped) = phone.hash_local("image/jpeg", std::fs::File::open(&path).unwrap()).unwrap();
    assert!(stripped && size == original.len() as u64);
    phone.store().set_hash_variant(id, &h, stripped).unwrap();
    phone.sync_zone(&zone).await.unwrap();
    laptop.sync_zone(&zone).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let lt = Transfers::new(laptop.clone(), TransferConfig { relay_url: None, download_dir: tmp.path().join("laptop-dl") }, Arc::new(PathOpener));
    let entry = laptop.entries(&zone).unwrap()[0].entry_id;
    let got = std::fs::read(lt.download(&zone, &entry).await.unwrap()).unwrap();
    assert_eq!(got.len(), original.len(), "same size: stripped in place");
    assert_ne!(got, original);
    let lat = 52u32.to_le_bytes();
    assert!(original.windows(4).any(|w| w == lat) && !got.windows(4).any(|w| w == lat), "latitude removed");
    assert_eq!(&got[100..], &original[100..], "image data untouched");

    // --- Two owner devices rotate at the same moment: both end up with the server's key.
    let (a, b) = tokio::join!(phone.rotate_key(&zone), laptop.rotate_key(&zone));
    a.unwrap();
    b.unwrap();
    let now = phone.zones().await.unwrap()[0].current_epoch;
    phone.sync_zone(&zone).await.unwrap();
    laptop.sync_zone(&zone).await.unwrap();
    let k1 = phone.store().zone_key(&zone, now).unwrap().expect("phone has the key");
    let k2 = laptop.store().zone_key(&zone, now).unwrap().expect("laptop has the key");
    assert_eq!(k1.bytes(), k2.bytes(), "one key per epoch");

    // --- Sign-out: the laptop revokes itself; the phone (owner) rotates the zone key.
    let before = phone.zones().await.unwrap()[0].current_epoch;
    laptop.sign_out().await.unwrap();
    assert!(laptop.zones().await.is_err(), "session ended");
    let mut epoch = before;
    for _ in 0..100 {
        epoch = phone.zones().await.unwrap()[0].current_epoch;
        if epoch > before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(epoch, before + 1, "key rotated after the revocation");
    let devices = phone.own_devices().await.unwrap();
    assert!(devices.iter().any(|d| d.info.name == "Laptop" && d.info.state == sharezone_proto::DeviceState::Revoked));
}
