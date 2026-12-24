//! A user without any device left starts over (DESIGN.md §5.6), against a real sharezone-server:
//! signing out of the only device and back in, how other members' clients take it, the server
//! operator's reset, and a server that tries to swap in a device of its own.

use std::{path::PathBuf, time::Duration};

use sharezone_core::{Core, CoreResult, DetectOutcome, DetectedFile, EntryKind, NewIdentity, store::now_ms};
use sharezone_crypto::{DeviceKey, cert};
use sharezone_proto::{CreateInviteReq, DeviceCertificate, DeviceState, GlobalRole, Platform, UserId, ZoneId, ZoneRole};
use sharezone_server::{AppState, Config, serve};
use tokio::net::TcpListener;

const PW: &str = "a-long-password-1";

struct Srv {
    origin: String,
    setup: String,
    db: PathBuf,
    state: AppState,
    _dir: tempfile::TempDir,
}

async fn start() -> Srv {
    let dir = tempfile::tempdir().unwrap();
    let setup_file = dir.path().join("setup-invite");
    let db = dir.path().join("sz.db");
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        db_path: db.clone(),
        push_rewrites: vec![],
        ack_timeout: Duration::from_secs(15),
        setup_invite_file: Some(setup_file.clone()),
        store_lists: true,
    };
    let listener = TcpListener::bind(cfg.bind).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState::new(cfg).unwrap();
    tokio::spawn(serve(state.clone(), listener));
    for _ in 0..100 {
        if std::fs::read_to_string(&setup_file).is_ok_and(|s| s.ends_with('\n')) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let setup = std::fs::read_to_string(&setup_file).unwrap().trim().to_string();
    Srv { origin: format!("http://{addr}"), setup, db, state, _dir: dir }
}

impl Srv {
    /// A new install (new device key) that signs in.
    async fn sign_in(&self, user: &str, device: &str) -> (Core, DeviceState) {
        let c = Core::open(None, &self.origin).unwrap();
        let s = c.login(user, PW, device, Platform::Linux).await.unwrap();
        (c, s)
    }

    async fn first_user(&self, user: &str) -> (Core, UserId) {
        let c = Core::open(None, &self.origin).unwrap();
        let id = c.redeem_invite(&self.setup, user, PW).await.unwrap();
        c.login(user, PW, "first", Platform::Android).await.unwrap();
        (c, id)
    }

    /// `user` joins `zone` on the invitation of `owner`.
    async fn join(&self, owner: &Core, zone: &ZoneId, user: &str, role: ZoneRole) -> (Core, UserId) {
        let inv = owner
            .api()
            .create_invite(&CreateInviteReq { role: GlobalRole::User, zone_id: Some(*zone), zone_role: Some(role), expires_in_hours: None })
            .await
            .unwrap();
        let c = Core::open(None, &self.origin).unwrap();
        let id = c.redeem_invite(&inv.token, user, PW).await.unwrap();
        c.login(user, PW, "first", Platform::Android).await.unwrap();
        owner.add_member(zone, &id, role).await.unwrap();
        c.sync_zone(zone).await.unwrap();
        (c, id)
    }
}

fn add_photo(core: &Core, n: i64) {
    let f = DetectedFile {
        volume: "v".into(),
        media_id: n,
        uri: format!("content://{n}"),
        name: format!("photo-{n}.jpg"),
        size: 4,
        mime: "image/jpeg".into(),
        kind: EntryKind::Photo,
        taken_at: None,
        added_at: now_ms(),
    };
    let DetectOutcome::New(id) = core.store().record_detected(&f).unwrap() else { panic!() };
    core.store().set_thumbnail(id, b"t").unwrap();
    core.store().set_hash(id, &sharezone_crypto::hash::blake3(format!("{}{n}", core.device_id()).as_bytes())).unwrap();
}

fn names(core: &Core, zone: &ZoneId) -> Vec<String> {
    let mut v: Vec<_> = core.entries(zone).unwrap().into_iter().filter(|e| e.problem.is_none()).filter_map(|e| Some(e.meta?.name)).collect();
    v.sort();
    v
}

fn only_identity(core: &Core) -> NewIdentity {
    let mut v = core.new_identities().unwrap();
    assert_eq!(v.len(), 1);
    v.remove(0)
}

/// Alone with a zone: sign out, sign in again, and both account and zone work.
#[tokio::test(flavor = "multi_thread")]
async fn only_device_signs_out_and_in_again() {
    let srv = start().await;
    let (d1, _) = srv.first_user("alice").await;
    let zone = d1.create_zone("Home").await.unwrap();
    assert!(d1.is_only_device().await.unwrap());
    d1.sign_out().await.unwrap();

    let (d2, state) = srv.sign_in("alice", "second").await;
    assert_eq!(state, DeviceState::Active);
    assert!(d2.own_devices().await.unwrap().iter().any(|d| d.is_this_device && d.trusted));
    assert_eq!(d2.account_fingerprint(), Some(d2.fingerprint()));
    assert!(d2.new_identities().unwrap().is_empty(), "nothing to confirm about yourself");

    // Nobody else has the zone key: a new epoch, once.
    d2.sync_zone(&zone).await.unwrap();
    add_photo(&d2, 1);
    assert_eq!(d2.sync_zone(&zone).await.unwrap().published, 1);
    let epoch = d2.api().zone(&zone).await.unwrap().current_epoch;
    assert_eq!(epoch, 1);

    // It can approve further devices, which see the same account fingerprint and the zone, and
    // don't change its key again.
    let (d3, state) = srv.sign_in("alice", "third").await;
    assert_eq!(state, DeviceState::Pending);
    d2.approve_device(&d3.device_id(), "third").await.unwrap();
    d3.own_devices().await.unwrap();
    d3.sync_zone(&zone).await.unwrap();
    assert_eq!(names(&d3, &zone), ["photo-1.jpg"]);
    assert_eq!(d3.account_fingerprint(), Some(d2.fingerprint()));
    assert_eq!(d3.api().zone(&zone).await.unwrap().current_epoch, epoch);
    assert!(!d3.is_only_device().await.unwrap());

    // And all over again.
    d2.sign_out().await.unwrap();
    d3.sign_out().await.unwrap();
    let (d4, state) = srv.sign_in("alice", "fourth").await;
    assert_eq!(state, DeviceState::Active);
    d4.sync_zone(&zone).await.unwrap();
    assert!(d4.verify_zone(&zone).await.unwrap().0.has_current_key);
}

/// The zone's owner starts over while another member is in the zone.
#[tokio::test(flavor = "multi_thread")]
async fn other_members_confirm_the_owner() {
    let srv = start().await;
    let (a1, alice) = srv.first_user("alice").await;
    let zone = a1.create_zone("Family").await.unwrap();
    let (bob, _) = srv.join(&a1, &zone, "bob", ZoneRole::Member).await;
    add_photo(&bob, 1);
    bob.sync_zone(&zone).await.unwrap();
    a1.sign_out().await.unwrap();

    let (a2, _) = srv.sign_in("alice", "second").await;
    a2.sync_zone(&zone).await.unwrap();
    assert!(names(&a2, &zone).is_empty(), "bob holds the key and hasn't confirmed alice yet");
    assert_eq!(a2.api().zone(&zone).await.unwrap().current_epoch, 0, "so it waits instead of making a new one");

    // Bob keeps working, gives alice nothing, and is asked.
    add_photo(&bob, 2);
    let r = bob.sync_zone(&zone).await.unwrap();
    assert_eq!((r.published, r.keys_sent), (1, 0));
    let new = only_identity(&bob);
    assert_eq!((new.user_id, new.skipped), (alice, 0));
    assert_eq!(Some(new.fingerprint.clone()), a2.account_fingerprint());

    bob.confirm_identity(&alice, &new.anchor).unwrap();
    assert!(bob.new_identities().unwrap().is_empty());
    assert_eq!(bob.sync_zone(&zone).await.unwrap().keys_sent, 1);

    // Alice reads what is there, then changes the key because the lost device knows it.
    a2.sync_zone(&zone).await.unwrap();
    assert_eq!(names(&a2, &zone), ["photo-1.jpg", "photo-2.jpg"]);
    a2.sync_zone(&zone).await.unwrap();
    assert_eq!(a2.api().zone(&zone).await.unwrap().current_epoch, 1);
    add_photo(&a2, 3);
    a2.sync_zone(&zone).await.unwrap();
    bob.sync_zone(&zone).await.unwrap();
    assert_eq!(names(&bob, &zone), ["photo-1.jpg", "photo-2.jpg", "photo-3.jpg"]);

    // Alice is still the owner, and a newcomer gets along with the roster signed by both.
    let (carol, _) = srv.join(&a2, &zone, "carol", ZoneRole::Member).await;
    assert!(carol.new_identities().unwrap().is_empty());
    assert_eq!(names(&carol, &zone), ["photo-3.jpg"]);
    bob.sync_zone(&zone).await.unwrap();
}

/// What the new device did before the confirmation shows up with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_starts_over() {
    let srv = start().await;
    let (alice, _) = srv.first_user("alice").await;
    let zone = alice.create_zone("Family").await.unwrap();
    let (b1, bob) = srv.join(&alice, &zone, "bob", ZoneRole::Member).await;
    b1.sign_out().await.unwrap();
    let (b2, _) = srv.sign_in("bob", "second").await;
    alice.sync_zone(&zone).await.unwrap();
    b2.sync_zone(&zone).await.unwrap();
    assert!(!b2.verify_zone(&zone).await.unwrap().0.has_current_key);

    // Bob starts over once more before alice looks again: both chains are named.
    b2.sign_out().await.unwrap();
    let (b3, _) = srv.sign_in("bob", "third").await;
    alice.sync_zone(&zone).await.unwrap();
    let new = only_identity(&alice);
    assert_eq!((Some(new.fingerprint), new.skipped), (b3.account_fingerprint(), 1));
    assert!(alice.confirm_identity(&bob, &b2.device_id()).is_err(), "only what was shown can be confirmed");
    alice.confirm_identity(&bob, &new.anchor).unwrap();
    alice.sync_zone(&zone).await.unwrap();
    b3.sync_zone(&zone).await.unwrap();
    assert!(b3.verify_zone(&zone).await.unwrap().0.has_current_key);
}

/// A member whose first device is gone, but not all: newcomers can verify the second one.
#[tokio::test(flavor = "multi_thread")]
async fn newcomers_verify_members_without_their_first_device() {
    let srv = start().await;
    let (alice, _) = srv.first_user("alice").await;
    let zone = alice.create_zone("Family").await.unwrap();
    let (b1, _) = srv.join(&alice, &zone, "bob", ZoneRole::Member).await;
    let (b2, _) = srv.sign_in("bob", "second").await;
    b1.approve_device(&b2.device_id(), "second").await.unwrap();
    b1.sign_out().await.unwrap();

    let (carol, _) = srv.join(&alice, &zone, "carol", ZoneRole::Member).await;
    let (view, _) = carol.verify_zone(&zone).await.unwrap();
    assert!(view.devices.iter().any(|d| d.device.device.id == b2.device_id() && d.admitted));
}

/// The only device is lost, not signed out.
#[tokio::test(flavor = "multi_thread")]
async fn the_operator_resets_lost_devices() {
    let srv = start().await;
    let (_lost, _) = srv.first_user("alice").await;
    let (new, state) = srv.sign_in("alice", "new").await;
    assert_eq!(state, DeviceState::Pending, "the password alone doesn't throw out other devices");

    assert!(sharezone_server::routes::reset_user(&srv.state, "nobody").await.is_err());
    assert_eq!(sharezone_server::routes::reset_user(&srv.state, "alice").await.unwrap(), ["first"]);
    assert_eq!(new.login("alice", PW, "new", Platform::Linux).await.unwrap(), DeviceState::Active);
    assert!(new.own_devices().await.unwrap().iter().any(|d| d.is_this_device && d.trusted));
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_out_needs_the_server() {
    let srv = start().await;
    let (d1, _) = srv.first_user("alice").await;
    let offline: CoreResult<()> = {
        let dir = tempfile::tempdir().unwrap();
        Core::open(Some(&dir.path().join("s.db")), "http://127.0.0.1:1").unwrap().sign_out().await
    };
    assert!(offline.is_err(), "else the server would go on counting the device");
    // Revoked from elsewhere: there is nothing left to tell the server.
    sharezone_server::routes::reset_user(&srv.state, "alice").await.unwrap();
    d1.sign_out().await.unwrap();
}

/// The server invents a device for alice to get at the zone.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_cannot_swap_the_anchor_silently() {
    let srv = start().await;
    let (a1, alice) = srv.first_user("alice").await;
    let zone = a1.create_zone("Family").await.unwrap();
    let (bob, _) = srv.join(&a1, &zone, "bob", ZoneRole::Member).await;

    // A self-signed device in alice's name, straight into the server's database.
    let evil = DeviceKey::generate();
    let sc = cert::sign_certificate(&evil, DeviceCertificate { user_id: alice, device_id: evil.id(), name: "evil".into(), created_at: now_ms() });
    let db = rusqlite::Connection::open(&srv.db).unwrap();
    db.execute(
        "INSERT INTO devices(id, user_id, name, platform, state, created_at, last_seen, cert_json) VALUES (?1, ?2, 'evil', 'linux', 'active', 1, 1, ?3)",
        rusqlite::params![evil.id(), alice.to_string(), serde_json::to_string(&sc).unwrap()],
    )
    .unwrap();
    let keys_of_evil = || db.query_row("SELECT COUNT(*) FROM zone_keys WHERE device_id = ?1", [evil.id()], |r| r.get::<_, i64>(0)).unwrap();

    // Next to alice's living device it contradicts itself: an error, nothing to confirm.
    assert!(bob.sync_zone(&zone).await.unwrap_err().to_string().contains("anchor"));
    assert!(a1.own_devices().await.is_err(), "alice's own device notices too");
    assert!(bob.new_identities().unwrap().is_empty());

    // It claims alice's device is gone: bob is asked, with a fingerprint alice doesn't have,
    // and gives the device nothing meanwhile.
    db.execute("UPDATE devices SET state = 'revoked' WHERE id = ?1", [a1.device_id()]).unwrap();
    for _ in 0..2 {
        bob.sync_zone(&zone).await.unwrap();
    }
    assert_ne!(Some(only_identity(&bob).fingerprint), a1.account_fingerprint());
    assert_eq!(keys_of_evil(), 0);

    // Bob doesn't confirm; the truth comes back and all is as before.
    db.execute("DELETE FROM devices WHERE id = ?1", [evil.id()]).unwrap();
    db.execute("UPDATE devices SET state = 'active' WHERE id = ?1", [a1.device_id()]).unwrap();
    bob.sync_zone(&zone).await.unwrap();
    assert!(bob.new_identities().unwrap().is_empty());
}
