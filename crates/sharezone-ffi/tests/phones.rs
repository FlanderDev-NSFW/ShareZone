//! Two phones as Kotlin sees them, on a real mailbox server.

use std::{
    os::fd::IntoRawFd,
    sync::{Arc, Mutex},
    time::Duration,
};

use sharezone_proto::mailbox::PREFIX;
use sharezone_server::mailbox::Server;
use sharezone_ffi::*;
use tempfile::TempDir;

struct Plain;

impl SeedWrapper for Plain {
    fn wrap(&self, plain: Vec<u8>) -> Result<Vec<u8>, SzError> {
        Ok(plain.iter().rev().copied().collect())
    }
    fn unwrap(&self, wrapped: Vec<u8>) -> Result<Vec<u8>, SzError> {
        self.wrap(wrapped)
    }
}

/// `content://n` is the file `media/n`.
#[derive(Default)]
struct System {
    media: std::path::PathBuf,
    metered: Mutex<bool>,
    arrived: Mutex<Vec<ArrivedRecord>>,
}

impl Phone for System {
    fn open_fd(&self, uri: String) -> Result<i32, SzError> {
        let path = uri.strip_prefix("content://").map_or_else(|| uri.clone().into(), |n| self.media.join(n));
        std::fs::File::open(path).map(IntoRawFd::into_raw_fd).map_err(|_| SzError::Other { msg: "gone".into() })
    }
    fn keep(&self, file: ArrivedRecord) -> Result<String, SzError> {
        let to = self.media.join(&file.name);
        std::fs::rename(&file.path, to).unwrap();
        let uri = format!("content://{}", file.name);
        self.arrived.lock().unwrap().push(file);
        Ok(uri)
    }
    fn conditions(&self) -> ConditionsRecord {
        ConditionsRecord { metered: *self.metered.lock().unwrap(), low_battery: false }
    }
}

struct Device {
    sz: Arc<ShareZone>,
    system: Arc<System>,
    dir: TempDir,
}

async fn start(dir: TempDir) -> Device {
    let media = dir.path().join("media");
    let data = dir.path().join("data");
    [&media, &data].iter().for_each(|d| std::fs::create_dir_all(d).unwrap());
    let system = Arc::new(System { media, ..Default::default() });
    let path = |p: std::path::PathBuf| p.to_str().unwrap().to_string();
    let sz = ShareZone::open(path(data), path(dir.path().join("incoming")), Arc::new(Plain), system.clone()).await.unwrap();
    Device { sz, system, dir }
}

async fn phone(name: &str) -> Device {
    let d = start(tempfile::tempdir().unwrap()).await;
    assert!(d.sz.me().is_none());
    d.sz.introduce(name.into(), format!("{name}'s phone"), new_phrase()).unwrap();
    d.sz.wake().await;
    d
}

async fn host() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let app = axum::Router::new().nest(PREFIX, Server::new(Default::default()).router());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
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

fn stage(d: &Device, id: u64) -> Stage {
    d.sz.pairings().into_iter().find(|p| p.id == id).unwrap().stage
}

/// Like the media scanner: detected, hashed, shared.
async fn take_photo(d: &Device, n: i64, data: &[u8]) {
    std::fs::write(d.system.media.join(n.to_string()), data).unwrap();
    let uri = format!("content://{n}");
    let f = DetectedRecord { volume: "external".into(), media_id: n, uri: uri.clone(), name: format!("{n}.jpg"), size: data.len() as u64, mime: "image/jpeg".into(), kind: "photo".into(), taken_at: Some(7), added_at: sharezone_core::store::now_ms() };
    assert!(d.sz.record_detected(f).unwrap().is_new);
    for job in d.sz.files_needing_hash(20).unwrap() {
        assert_eq!(job.uri, uri);
        assert!(d.sz.set_hash_from_fd(job.local_id, d.system.open_fd(job.uri).unwrap()).unwrap());
        d.sz.set_thumbnail(job.local_id, b"a small picture".to_vec()).unwrap();
    }
    assert_eq!(d.sz.publish().await.unwrap(), 1);
}

async fn file(d: &Device, zone: &str, name: &str) -> FileRecord {
    until(name, || d.sz.files(zone.into()).unwrap().into_iter().find(|f| f.name == name)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn from_the_first_start_to_a_photo() {
    let url = host().await;
    let (anna, bob) = (phone("Anna").await, phone("Bob").await);
    let home = anna.sz.create_zone(url.clone(), "Home".into()).await.unwrap();
    let i = anna.sz.invite(home.clone(), Purpose::Person, Role::Member).await.unwrap();

    // The link as someone gets it: within a text.
    let text = format!("Join my zone “Home” in ShareZone: install the app and open this link in it:\n{}", anna.sz.pairings()[0].link);
    let link = parse_link(text).unwrap();
    assert_eq!((link.purpose, link.server.as_str()), (Purpose::Person, url.as_str()));
    assert!(parse_link("sharezone:join:abc".into()).is_none() && parse_link("https://example.org".into()).is_none());
    let j = bob.sz.join(link.link.clone(), None, None).await.unwrap();
    let Stage::Compare { who, device, code } = until("a code", || Some(stage(&anna, i)).filter(|s| matches!(s, Stage::Compare { .. }))).await else { unreachable!() };
    assert_eq!((who.as_str(), device.as_str()), ("Bob", "Bob's phone"));
    until("the same code", || matches!(stage(&bob, j), Stage::Compare { code: c, .. } if c == code).then_some(())).await;
    anna.sz.confirm_pairing(i);
    until("being in", || (stage(&bob, j) == Stage::Done { zone_id: home.clone() }).then_some(())).await;
    bob.sz.cancel_pairing(j);
    assert!(bob.sz.pairings().is_empty());
    let z = bob.sz.zones().remove(0);
    assert_eq!((z.name.as_str(), z.people.len(), z.is_in, z.can_share, z.owner, z.publish), ("Home", 2, true, true, false, true));
    assert_eq!((z.people[0].name.as_str(), z.people[0].me, z.people[0].role), ("Bob", true, Role::Member));

    take_photo(&anna, 1, b"a photo").await;
    let f = file(&bob, &home, "1.jpg").await;
    assert_eq!((f.from.as_str(), f.mine, f.size, f.kind.as_str(), f.taken_at, f.local.clone()), ("Anna (Anna's phone)", false, 7, "photo", Some(7), None));
    until("the preview", || bob.sz.files(home.clone()).unwrap()[0].thumb.clone().filter(|t| t == b"a small picture")).await;
    assert_eq!(anna.sz.files(home.clone()).unwrap()[0].local.as_deref(), Some("content://1"));

    // Anna is asked first.
    let get = tokio::spawn({
        let (sz, home, id) = (bob.sz.clone(), home.clone(), f.id.clone());
        async move { sz.download(home, id).await }
    });
    let q = until("the question", || anna.sz.transfers().into_iter().find(|t| t.phase == Phase::Question)).await;
    assert_eq!((q.who.as_str(), q.name.as_str()), ("Bob (Bob's phone)", "1.jpg"));
    assert!(anna.sz.decide(q.id, true));
    assert_eq!(get.await.unwrap().unwrap(), "content://1.jpg");
    assert_eq!(std::fs::read(bob.system.media.join("1.jpg")).unwrap(), b"a photo");
    assert_eq!(bob.system.arrived.lock().unwrap()[0].who, "Anna (Anna's phone)");
    assert_eq!(bob.sz.files(home.clone()).unwrap()[0].local.as_deref(), Some("content://1.jpg"));
    assert!(bob.sz.transfers().is_empty() && anna.sz.sending().is_empty());

    // Not on the mobile network.
    let prefs = PrefsRecord { policy: Policy::AlwaysAuto, wifi_only: true, ..anna.sz.prefs() };
    anna.sz.set_prefs(prefs.clone()).await.unwrap();
    assert_eq!(anna.sz.prefs(), prefs);
    *anna.system.metered.lock().unwrap() = true;
    let e = bob.sz.download(home.clone(), f.id.clone()).await.unwrap_err().to_string();
    assert!(e.contains("metered"), "{e}");
    let failed = bob.sz.transfers().remove(0);
    assert!(matches!(failed.phase, Phase::Failed { .. }));
    bob.sz.stop(failed.id);
    assert!(bob.sz.transfers().is_empty());

    // The process ends without a goodbye, and everything is there the next time.
    let Device { sz, dir, .. } = bob;
    sz.shut_down().await;
    drop(sz);
    let bob = start(dir).await;
    assert_eq!(bob.sz.me().unwrap().name, "Bob");
    assert_eq!(bob.sz.files(home.clone()).unwrap()[0].local.as_deref(), Some("content://1.jpg"));
    assert_eq!(bob.sz.knocked(b"{\"t\":\"req\"}".to_vec()), None, "from the server of the old app");

    // Removed: told once.
    let id = anna.sz.zones()[0].people.iter().find(|p| !p.me).unwrap().id.clone();
    anna.sz.remove_person(home.clone(), id).await.unwrap();
    bob.sz.sync().await.unwrap();
    assert!(matches!(bob.sz.wait_event().await, Some(Happened::Removed { zone }) if zone == "Home"));
    assert!(!bob.sz.zones()[0].is_in);
    bob.sz.forget(home).await.unwrap();
    assert!(bob.sz.zones().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_share_sheet() {
    let url = host().await;
    let anna = phone("Anna").await;
    let home = anna.sz.create_zone(url, "Home".into()).await.unwrap();
    let add = |name: &str, data: &[u8]| {
        let path = anna.dir.path().join(name);
        std::fs::write(&path, data).unwrap();
        (anna.sz.add_shared_file(path.to_str().unwrap().into(), "letter.txt".into(), "text/plain".into(), home.clone(), None).unwrap(), path)
    };
    let (new, copy) = add("copy1", b"a letter");
    assert!(new && !add("copy2", b"a letter").0, "the same bytes only once");
    assert_eq!(anna.sz.publish().await.unwrap(), 1);
    let f = file(&anna, &home, "letter.txt").await;
    assert_eq!(anna.sz.prune_shared_copies().unwrap(), 0);
    anna.sz.unshare(f.id).await.unwrap();
    assert!(anna.sz.files(home.clone()).unwrap().is_empty());
    assert_eq!((anna.sz.prune_shared_copies().unwrap(), copy.exists()), (1, false));
    assert!(add("copy3", b"a letter").0, "can be shared again");
    assert_eq!(anna.sz.publish().await.unwrap(), 1);
}
