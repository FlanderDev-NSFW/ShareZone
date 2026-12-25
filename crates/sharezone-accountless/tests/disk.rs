//! Zones that outlive the program.

use std::{path::Path, sync::Arc, time::Duration};

use sharezone_accountless::{
    disk::{Disk, Local},
    join::Kind,
    transfer::{by_path, by_policy, Config, Online},
    zone::Zone,
};
use sharezone_core::{KeyWrapper, RequestPolicy::AlwaysAuto, store::now_ms};
use sharezone_proto::{ZoneRole::Member, b64};

mod common;
use common::*;

const DAY: Duration = Duration::from_secs(86400);

struct Xor(u8);

impl KeyWrapper for Xor {
    fn wrap(&self, plain: Vec<u8>) -> Result<Vec<u8>, String> {
        Ok([vec![self.0], plain.iter().map(|b| b ^ self.0).collect()].concat())
    }
    fn unwrap(&self, w: Vec<u8>) -> Result<Vec<u8>, String> {
        if w[0] == self.0 { Ok(w[1..].iter().map(|b| b ^ self.0).collect()) } else { Err("another key".into()) }
    }
}

/// Everything in the folder, next to each other.
fn raw(dir: &Path) -> Vec<u8> {
    std::fs::read_dir(dir).unwrap().filter_map(|f| std::fs::read(f.unwrap().path()).ok()).flatten().collect()
}

fn has(all: &[u8], what: &[u8]) -> bool {
    all.windows(what.len()).any(|w| w == what)
}

/// Also as text, the way JSON could hold them.
fn secrets(z: &Zone) -> Vec<Vec<u8>> {
    let both = |k: &[u8; 32]| [k.to_vec(), b64::encode(k).into_bytes(), hex::encode(k).into_bytes()];
    [both(&z.key.seed()), both(&z.current().unwrap().1)].concat()
}

#[tokio::test]
async fn everything_is_still_there() {
    let h = host().await;
    let dir = tempfile::tempdir().unwrap();
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let e = anna.share(file("a.txt"), now_ms() + 3_600_000).unwrap();
    let out = anna.share(file("b.txt"), now_ms() + 3_600_000).unwrap();
    anna.unshare(&out);
    anna.sync().await.unwrap();
    bob.share(file("c.txt"), now_ms() + 3_600_000).unwrap();
    bob.sync().await.unwrap();
    anna.sync().await.unwrap();
    let other = Zone::create(&h.url, "Work", &user("Anna", &phrase().id())).unwrap();
    let path = dir.path().join("zones.db");
    let local = Local { path: "/some/where/a.txt".into(), size: 5, hash: [7; 32], strip: true };
    {
        let d = Disk::open(Some(&path), None).unwrap();
        d.save(&anna).unwrap();
        d.save(&anna).unwrap();
        d.save(&other).unwrap();
        d.add_file(&anna.log.zone, &e, &local).unwrap();
        // Two programs at once would get in each other's way.
        assert!(Disk::open(Some(&path), None).err().unwrap().to_string().contains("locked"));
    }
    let d = Disk::open(Some(&path), None).unwrap();
    assert_eq!(d.zones().unwrap(), [anna.log.zone, other.log.zone]);
    let mut again = d.load(&anna.log.zone).unwrap();
    assert_eq!((again.log.name(), again.key.id(), again.log.state()), (anna.log.name(), anna.key.id(), anna.log.state()));
    assert_eq!((again.current(), again.files(), again.addresses()), (anna.current(), anna.files(), anna.addresses()));
    assert_eq!(d.files(&anna.log.zone).unwrap().into_iter().collect::<Vec<_>>(), [(e, local)]);
    // It says nothing twice, and it goes on: changes made by both sides arrive.
    let before = h.server.dump().iter().map(|(_, i)| i.len()).sum::<usize>();
    again.sync().await.unwrap();
    assert_eq!(h.server.dump().iter().map(|(_, i)| i.len()).sum::<usize>(), before);
    let bob_id = me(&bob);
    again.promote(&bob_id).unwrap();
    again.sync().await.unwrap();
    bob.sync().await.unwrap();
    assert_eq!(bob.log.state(), again.log.state());
    d.save(&again).unwrap();
    assert_eq!(d.load(&anna.log.zone).unwrap().log.state(), bob.log.state());
    // Forgotten is forgotten; the other zone stays.
    d.forget(&anna.log.zone).unwrap();
    assert!(d.load(&anna.log.zone).is_err() && d.files(&anna.log.zone).unwrap().is_empty());
    assert_eq!(d.zones().unwrap(), [other.log.zone]);
    assert_eq!(d.load(&other.log.zone).unwrap().log.name(), "Work");
    // It can come back.
    d.save(&anna).unwrap();
    assert_eq!(d.load(&anna.log.zone).unwrap().current(), anna.current());
}

#[tokio::test]
async fn keys_arent_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zones.db");
    let z = Zone::create("http://127.0.0.1:1", "Home", &user("Anna", &phrase().id())).unwrap();
    let id = z.log.zone;
    {
        // Before the platform's protection was there.
        let d = Disk::open(Some(&path), None).unwrap();
        d.save(&z).unwrap();
    }
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
    let storage: Vec<u8> = rusqlite::Connection::open(&path).unwrap().query_row("SELECT v FROM kv WHERE k = 'key'", [], |r| r.get(0)).unwrap();
    assert!(has(&raw(dir.path()), &storage));
    let d = Disk::open(Some(&path), Some(&Xor(9))).unwrap();
    assert_eq!(d.load(&id).unwrap().key.id(), z.key.id());
    d.save(&z).unwrap();
    let look = || {
        let all = raw(dir.path());
        assert!(has(&all, z.key.id().as_bytes()), "looks in the right place");
        assert!(!secrets(&z).iter().chain([&storage]).any(|s| has(&all, s)));
    };
    look();
    drop(d);
    look();
    // Not overwritten with a new one.
    assert!(Disk::open(Some(&path), Some(&Xor(8))).is_err());
    assert!(Disk::open(Some(&path), None).is_err());
    assert_eq!(Disk::open(Some(&path), Some(&Xor(9))).unwrap().load(&id).unwrap().current(), z.current());
}

/// Someone who can write to the file can break it, but not make a device use another key.
#[tokio::test]
async fn swapped_and_damaged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zones.db");
    let make = |name: &str| Zone::create("http://127.0.0.1:1", name, &user("Anna", &phrase().id())).unwrap();
    let (a, b) = (make("A"), make("B"));
    let d = Disk::open(Some(&path), None).unwrap();
    d.save(&a).unwrap();
    d.save(&b).unwrap();
    drop(d);
    let (za, zb) = (a.log.zone.to_string(), b.log.zone.to_string());
    let sql = |s: &str, p: &[&str]| rusqlite::Connection::open(&path).unwrap().execute(s, rusqlite::params_from_iter(p)).unwrap();
    let load = |z: &Zone| Disk::open(Some(&path), None).unwrap().load(&z.log.zone);
    assert!(load(&a).is_ok());
    sql("UPDATE zones SET secret = (SELECT secret FROM zones WHERE zone = ?1) WHERE zone = ?2", &[&zb, &za]);
    assert!(load(&a).is_err() && load(&b).is_ok());
    sql("UPDATE channels SET state = zeroblob(80) WHERE zone = ?1", &[&zb]);
    assert!(load(&b).is_err());
}

fn config(dir: &Path, disk: &Arc<Disk>) -> Config {
    Config { relay_url: None, relay_code: None, relay_only: false, download_dir: dir.join("in"), rules: by_policy(AlwaysAuto), disk: Some(disk.clone()), open: by_path() }
}

/// The program is killed, not stopped. Afterwards it still has its zone and shares its files.
#[tokio::test]
async fn sharing_goes_on_after_a_crash() {
    let h = host().await;
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let open = |d: &Path| Arc::new(Disk::open(Some(&d.join("zones.db")), None).unwrap());
    let (disk_a, disk_b) = (open(da.path()), open(db.path()));
    let anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let id = anna.log.zone;
    let (anna, _asks) = Online::start(anna, config(da.path(), &disk_a)).await.unwrap();
    // Invited while the zone is in use.
    let mut invite = anna.invite(Kind::Person(Member), SOON).await.unwrap();
    let mut j = sharezone_accountless::join::Join::start(&invite.link, &user("Bob", &phrase().id()), None, SOON).await.unwrap();
    let (theirs, ours) = tokio::join!(j.code(), invite.wait());
    assert_eq!(theirs.unwrap(), ours.unwrap().1);
    let (bob, ok) = tokio::join!(j.finish(), anna.confirm(invite, None));
    ok.unwrap();
    let (bob, _asks_b) = Online::start(bob.unwrap().zone, config(db.path(), &disk_b)).await.unwrap();
    // A name that isn't text, as Linux allows.
    #[cfg(unix)]
    let name = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(b"caf\xe9.txt".to_vec());
    #[cfg(not(unix))]
    let name = std::ffi::OsString::from("cafe.txt");
    let (kept, gone) = (da.path().join(name), da.path().join("gone.txt"));
    std::fs::write(&kept, b"hello").unwrap();
    std::fs::write(&gone, b"bye").unwrap();
    let kept = anna.offer(&kept, DAY).await.unwrap();
    let gone = anna.offer(&gone, DAY).await.unwrap();
    anna.withdraw(&gone).await.unwrap();
    bob.sync().await.unwrap();
    let anna_id = anna.change(|z| Ok(z.key.id())).await.unwrap();
    let stop = |on: Arc<Online>, d: Arc<Disk>| async move {
        // Nothing is said or written any more.
        let gone = Arc::downgrade(&d);
        drop((on, d));
        for _ in 0..100 {
            if gone.strong_count() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("something holds on to it");
    };
    stop(anna, disk_a).await;
    stop(bob, disk_b).await;
    let (disk_a, disk_b) = (open(da.path()), open(db.path()));
    let (anna, _asks) = Online::start(disk_a.load(&id).unwrap(), config(da.path(), &disk_a)).await.unwrap();
    anna.sync().await.unwrap();
    // Bob knows Anna's old address only, and what she shared.
    let (bob, _asks_b) = Online::start(disk_b.load(&id).unwrap(), config(db.path(), &disk_b)).await.unwrap();
    assert_eq!(bob.files().into_iter().map(|f| f.entry).collect::<Vec<_>>(), [kept]);
    let got = bob.get(&anna_id, &kept, &|_| {}).await.unwrap();
    assert_eq!(std::fs::read(got).unwrap(), b"hello");
    assert!(bob.get(&anna_id, &gone, &|_| {}).await.is_err());
    assert_eq!(disk_a.files(&id).unwrap().len(), 1);
}
