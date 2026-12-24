//! sharezone-core against a real sharezone-server on a random port: accounts, device linking,
//! zones, key distribution and rotation, publishing from the local index, fetching and
//! decrypting entries, propagated deletes, and tamper detection.

use std::{path::PathBuf, time::Duration};

use sharezone_core::{Core, DetectOutcome, DetectedFile, EntryKind, store::now_ms};
use sharezone_proto::{CreateInviteReq, DeviceState, GlobalRole, Platform, ZoneRole};
use sharezone_server::{AppState, Config, serve};
use tokio::net::TcpListener;

struct Srv {
    origin: String,
    setup_file: PathBuf,
    _dir: tempfile::TempDir,
}

async fn start() -> Srv {
    let dir = tempfile::tempdir().unwrap();
    let setup_file = dir.path().join("setup-invite");
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        db_path: dir.path().join("sz.db"),
        push_rewrites: vec![],
        ack_timeout: Duration::from_secs(15),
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
    Srv { origin: format!("http://{addr}"), setup_file, _dir: dir }
}

fn photo(media_id: i64, added_at: i64) -> DetectedFile {
    DetectedFile {
        volume: "external_primary".into(),
        media_id,
        uri: format!("content://media/external/images/media/{media_id}"),
        name: format!("PXL_{media_id}.jpg"),
        size: 4,
        mime: "image/jpeg".into(),
        kind: EntryKind::Photo,
        taken_at: Some(added_at),
        added_at,
    }
}

/// Index a file the way the Android workers will: detect, hash, thumbnail.
fn index(core: &Core, f: &DetectedFile, content: &[u8], thumb: &[u8]) -> bool {
    let DetectOutcome::New(id) = core.store().record_detected(f).unwrap() else { panic!("already indexed") };
    core.store().set_thumbnail(id, thumb).unwrap();
    core.store().set_hash(id, &sharezone_crypto::hash::blake3(content)).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn core_end_to_end() {
    let srv = start().await;
    let setup = std::fs::read_to_string(&srv.setup_file).unwrap().trim().to_string();

    // --- alice: first device is trusted on first use and anchors itself
    let phone = Core::open(None, &srv.origin).unwrap();
    let alice = phone.redeem_invite(&setup, "alice", "alice-password-1").await.unwrap();
    assert_eq!(phone.login("alice", "alice-password-1", "Pixel", Platform::Android).await.unwrap(), DeviceState::Active);
    let devs = phone.own_devices().await.unwrap();
    assert!(devs[0].trusted && devs[0].is_this_device);

    // --- second device: pending until the phone approves it (codes match on both screens)
    let laptop = Core::open(None, &srv.origin).unwrap();
    assert_eq!(laptop.login("alice", "alice-password-1", "Laptop", Platform::Linux).await.unwrap(), DeviceState::Pending);
    let pending = phone.own_devices().await.unwrap().into_iter().find(|d| d.info.state == DeviceState::Pending).unwrap();
    assert_eq!(pending.link_code, laptop.link_code());
    phone.approve_device(&laptop.link_qr_payload(), "Laptop").await.unwrap();
    assert_eq!(laptop.device_state().await.unwrap(), DeviceState::Active);
    assert!(laptop.own_devices().await.unwrap().iter().all(|d| d.trusted), "laptop pins the phone as anchor");

    // --- zone: the key goes to both of alice's devices
    let zone = phone.create_zone("Home").await.unwrap();
    let r = laptop.sync_zone(&zone).await.unwrap();
    assert_eq!(r.keys_received, 1);

    // --- a device approved after the zone exists gets the key at approval, not at the
    // approver's next sync (found on a real phone: it could not publish until then)
    let tablet = Core::open(None, &srv.origin).unwrap();
    tablet.login("alice", "alice-password-1", "Tablet", Platform::Android).await.unwrap();
    laptop.approve_device(&tablet.device_id(), "Tablet").await.unwrap();
    assert_eq!(tablet.sync_zone(&zone).await.unwrap().keys_received, 1);

    // --- bob joins through a zone invite; an owner device signs him in and seals him the key
    let inv = phone
        .api()
        .create_invite(&CreateInviteReq { role: GlobalRole::User, zone_id: Some(zone), zone_role: Some(ZoneRole::Member), expires_in_hours: None })
        .await
        .unwrap();
    let bob_dev = Core::open(None, &srv.origin).unwrap();
    let bob = bob_dev.redeem_invite(&inv.token, "bob", "bob-password-12").await.unwrap();
    bob_dev.login("bob", "bob-password-12", "Bob phone", Platform::Android).await.unwrap();
    let info = phone.api().zone(&zone).await.unwrap();
    assert_eq!(info.pending_members[0].user_id, bob);
    phone.add_member(&zone, &bob, ZoneRole::Member).await.unwrap();
    let r = bob_dev.sync_zone(&zone).await.unwrap();
    assert_eq!(r.keys_received, 1);

    // --- the phone takes a photo: published encrypted; old files and copies are not
    assert!(index(&phone, &photo(1, now_ms()), b"jpeg", b"thumb-1"));
    assert!(!index(&phone, &photo(2, now_ms()), b"jpeg", b"thumb-2"), "same bytes = duplicate");
    assert!(index(&phone, &photo(3, 1_000), b"old", b"thumb-3"), "unique but from before the zone existed");
    let r = phone.sync_zone(&zone).await.unwrap();
    assert_eq!(r.published, 1);

    bob_dev.sync_zone(&zone).await.unwrap();
    let list = bob_dev.entries(&zone).unwrap();
    assert_eq!(list.len(), 1);
    let e = &list[0];
    assert_eq!(e.problem, None);
    let meta = e.meta.as_ref().unwrap();
    assert_eq!((meta.name.as_str(), meta.kind, meta.size), ("PXL_1.jpg", EntryKind::Photo, 4));
    assert_eq!(meta.blake3, hex::encode(sharezone_crypto::hash::blake3(b"jpeg")));
    assert_eq!(e.thumb.as_deref(), Some(&b"thumb-1"[..]));
    assert_eq!(e.source_device, phone.device_id());

    // --- deleting the photo on the phone removes it everywhere
    phone.store().mark_deleted("external_primary", 1).unwrap();
    assert_eq!(phone.sync_zone(&zone).await.unwrap().deleted, 1);
    bob_dev.sync_zone(&zone).await.unwrap();
    assert!(bob_dev.entries(&zone).unwrap().is_empty());

    // --- removing bob rotates the key; new entries are for alice's devices only
    phone.remove_member(&zone, &bob).await.unwrap();
    assert_eq!(phone.api().zone(&zone).await.unwrap().current_epoch, 1);
    assert!(index(&phone, &photo(4, now_ms()), b"after", b"thumb-4"));
    assert_eq!(phone.sync_zone(&zone).await.unwrap().published, 1);
    let r = laptop.sync_zone(&zone).await.unwrap();
    assert_eq!(r.keys_received, 1, "laptop gets epoch 1");
    let list = laptop.entries(&zone).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].meta.as_ref().unwrap().name, "PXL_4.jpg");
    assert!(bob_dev.sync_zone(&zone).await.is_err(), "bob is out");
    assert!(bob_dev.store().zone_key(&zone, 1).unwrap().is_none(), "bob never got epoch 1");

    // --- a rewritten roster history is detected
    laptop.store().set_roster_hashes(&zone, &["forged".to_string()]).unwrap();
    let err = laptop.sync_zone(&zone).await.unwrap_err().to_string();
    assert!(err.contains("no longer extends"), "{err}");

    // --- persisted state survives a restart (same device key, session and keys)
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let id = {
        let c = Core::open(Some(&db), &srv.origin).unwrap();
        c.login("alice", "alice-password-1", "Tablet", Platform::Android).await.unwrap();
        c.device_id()
    };
    let c = Core::open(Some(&db), &srv.origin).unwrap();
    assert_eq!(c.device_id(), id);
    assert!(c.is_signed_in());
    assert_eq!(c.device_state().await.unwrap(), DeviceState::Pending);
    let _ = alice;
}

/// A newcomer must verify roster ops signed by a device that was revoked before they joined:
/// `/zones/{id}/signers` supplies the certificate chain the active-device list no longer has.
#[tokio::test(flavor = "multi_thread")]
async fn roster_signed_by_revoked_device_still_verifies() {
    let srv = start().await;
    let setup = std::fs::read_to_string(&srv.setup_file).unwrap().trim().to_string();
    let old_phone = Core::open(None, &srv.origin).unwrap();
    old_phone.redeem_invite(&setup, "alice", "alice-password-1").await.unwrap();
    old_phone.login("alice", "alice-password-1", "Old phone", Platform::Android).await.unwrap();
    let new_phone = Core::open(None, &srv.origin).unwrap();
    new_phone.login("alice", "alice-password-1", "New phone", Platform::Android).await.unwrap();
    old_phone.approve_device(&new_phone.device_id(), "New phone").await.unwrap();
    new_phone.own_devices().await.unwrap();

    // Genesis is signed by the old phone, which is then revoked.
    let zone = old_phone.create_zone("Family").await.unwrap();
    new_phone.sync_zone(&zone).await.unwrap();
    new_phone.revoke_device(&old_phone.device_id()).await.unwrap();
    new_phone.rotate_key(&zone).await.unwrap();

    let inv = new_phone
        .api()
        .create_invite(&CreateInviteReq { role: GlobalRole::User, zone_id: Some(zone), zone_role: Some(ZoneRole::Member), expires_in_hours: None })
        .await
        .unwrap();
    let carol = Core::open(None, &srv.origin).unwrap();
    let carol_id = carol.redeem_invite(&inv.token, "carol", "carol-password-1").await.unwrap();
    carol.login("carol", "carol-password-1", "Carol", Platform::Linux).await.unwrap();
    new_phone.add_member(&zone, &carol_id, ZoneRole::Member).await.unwrap();

    let r = carol.sync_zone(&zone).await.unwrap();
    assert_eq!(r.keys_received, 1, "carol verified the whole roster and accepted the epoch-1 key");
    let (view, _) = carol.verify_zone(&zone).await.unwrap();
    assert!(view.warnings.is_empty(), "{:?}", view.warnings);
    assert!(view.devices.iter().all(|d| d.device.device.id != old_phone.device_id()), "revoked device is gone");
}

/// The device key seed can be stored wrapped (Android Keystore in the app); a plain seed from
/// before is migrated.
#[test]
fn key_wrapper_wraps_and_migrates() {
    struct Xor;
    impl sharezone_core::KeyWrapper for Xor {
        fn wrap(&self, p: Vec<u8>) -> Result<Vec<u8>, String> {
            Ok(p.iter().map(|b| b ^ 0x5a).collect())
        }
        fn unwrap(&self, w: Vec<u8>) -> Result<Vec<u8>, String> {
            self.wrap(w)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("s.db");
    let id = Core::open(Some(&db), "http://127.0.0.1:1").unwrap().device_id();
    let c = Core::open_with(Some(&db), "http://127.0.0.1:1", Some(&Xor)).unwrap();
    assert_eq!(c.device_id(), id, "plain seed migrated");
    assert!(c.store().get("device_seed").unwrap().is_none(), "plain copy removed");
    drop(c);
    assert!(Core::open(Some(&db), "http://127.0.0.1:1").is_err(), "wrapped seed needs the wrapper");
    assert_eq!(Core::open_with(Some(&db), "http://127.0.0.1:1", Some(&Xor)).unwrap().device_id(), id);
}
