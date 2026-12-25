//! Files between devices that only know each other through a zone without accounts: a real
//! mailbox server, real iroh connections over loopback, and once through a real relay.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use iroh::SecretKey;
use sharezone_accountless::{
    join::Kind,
    mailbox::Mailbox,
    transfer::{by_path, by_policy, Ask, Config, Online},
    wake::Push,
    zone::Zone,
};
use sharezone_core::{
    RequestPolicy::{self, AlwaysAuto, OwnAuto},
    net::{self, endpoint_addr, read_msg_max, write_msg},
    store::now_ms,
};
use sharezone_crypto::DeviceKey;
use sharezone_proto::{
    EntryId,
    ZoneRole::{Member, Viewer},
    b64,
};
use sharezone_server::mailbox::Limits;
use tempfile::TempDir;
use tokio::sync::mpsc::UnboundedReceiver;

mod common;
use common::*;

const DAY: Duration = Duration::from_secs(86400);

type Sign<'a> = &'a dyn Fn(&[u8], &[u8]) -> Vec<u8>;

fn quiet(_: u64) {}

fn config(dir: &Path, policy: RequestPolicy) -> Config {
    Config { relay_url: None, relay_code: None, relay_only: false, download_dir: dir.into(), rules: by_policy(policy), disk: None, open: by_path() }
}

struct Dev {
    on: Arc<Online>,
    asks: UnboundedReceiver<Ask>,
    dir: TempDir,
    id: String,
}

async fn online(zone: Zone, policy: RequestPolicy) -> Dev {
    let dir = tempfile::tempdir().unwrap();
    let id = zone.key.id();
    let (on, asks) = Online::start(zone, config(&dir.path().join("in"), policy)).await.unwrap();
    on.sync().await.unwrap();
    Dev { on, asks, dir, id }
}

impl Dev {
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    async fn offer(&self, name: &str, bytes: &[u8]) -> EntryId {
        self.on.offer(&self.write(name, bytes), DAY).await.unwrap()
    }

    async fn get(&self, from: &Dev, e: &EntryId) -> Result<Vec<u8>, String> {
        self.on.get(&from.id, e, &quiet).await.map(|p| std::fs::read(p).unwrap()).map_err(|e| e.to_string())
    }

    fn leftovers(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.dir.path().join("in/.sharezone-partial")).map(|d| d.map(|e| e.unwrap().path()).collect()).unwrap_or_default()
    }
}

fn content(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 251) as u8).collect()
}

/// Anna with Bob in her zone, both online.
async fn two(h: &Host, policy: RequestPolicy) -> (Dev, Dev) {
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let bob = person(&mut anna, Member, "Bob").await;
    let (anna, bob) = (online(anna, policy).await, online(bob, policy).await);
    anna.on.sync().await.unwrap();
    (anna, bob)
}

#[tokio::test]
async fn files_go_both_ways() {
    let h = host().await;
    let (anna, bob) = two(&h, AlwaysAuto).await;
    let big = content(3_000_000);
    let e = anna.offer("holiday.mp4", &big).await;
    bob.on.sync().await.unwrap();
    let f = bob.on.files().pop().unwrap();
    assert_eq!((f.entry, f.meta.name.as_str(), f.meta.size, &f.device), (e, "holiday.mp4", 3_000_000, &anna.id));
    let last = AtomicU64::new(0);
    let path = bob.on.get(&anna.id, &e, &|n| last.store(n, Ordering::SeqCst)).await.unwrap();
    assert_eq!(path.file_name().unwrap(), "holiday.mp4");
    assert!(std::fs::read(path).unwrap() == big);
    assert_eq!(last.load(Ordering::SeqCst), 3_000_000);
    // Again: under another name; and an empty file the other way.
    assert_eq!(bob.on.get(&anna.id, &e, &quiet).await.unwrap().file_name().unwrap(), "holiday (2).mp4");
    let e = bob.offer("empty.txt", b"").await;
    assert_eq!(anna.get(&bob, &e).await.unwrap(), b"");
    assert!(bob.leftovers().is_empty());
}

#[tokio::test]
async fn lists_reach_devices_that_never_meet() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let hour = now_ms() + 3_600_000;
    let gone = anna.share(file("gone.txt"), hour).unwrap();
    anna.share(file("stays.txt"), hour).unwrap();
    anna.share(file("soon over.txt"), now_ms() + 1500).unwrap();
    anna.sync().await.unwrap();
    // Anna is away from here on.
    bob.sync().await.unwrap();
    assert_eq!(bob.files().len(), 3);
    anna.unshare(&gone);
    anna.sync().await.unwrap();
    // Someone puts what she said before back in, after her removal.
    let mut raw = Mailbox::new(&h.url, anna.current().unwrap().1.as_slice());
    let (old, _) = raw.read::<serde_json::Value>().await.unwrap();
    for m in old.iter().filter(|m| m["t"] == "notes").rev() {
        raw.put(m).await.unwrap();
    }
    bob.sync().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1600)).await;
    let names = |z: &Zone| z.files().into_iter().map(|f| f.meta.name).collect::<Vec<_>>();
    assert_eq!(names(&bob), ["stays.txt"]);
    // Bob passes it on when the server has forgotten it, removals included.
    let addr = h.url.trim_start_matches("http://").to_string();
    h.task.abort();
    let h = host_at(&addr, Limits::default()).await;
    bob.sync().await.unwrap();
    bob.sync().await.unwrap();
    assert!(!h.server.dump().is_empty());
    // Someone new sees it at once.
    let tablet = join(&mut bob, Kind::Device, "Bob's tablet", &phrase()).await;
    assert_eq!(names(&tablet), ["stays.txt"]);
    // Nobody can list for years.
    assert!(bob.share(file("x"), now_ms() + 401 * 86_400_000).is_err());
}

#[tokio::test]
async fn the_source_is_asked_for_others_not_for_own_devices() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let tablet = join(&mut anna, Kind::Device, "Anna's tablet", &phrase()).await;
    let bob = person(&mut anna, Member, "Bob").await;
    let mut anna = online(anna, OwnAuto).await;
    let mut asks = std::mem::replace(&mut anna.asks, tokio::sync::mpsc::unbounded_channel().1);
    let (tablet, bob) = (online(tablet, OwnAuto).await, online(bob, OwnAuto).await);
    let e = anna.offer("a.txt", b"hello").await;
    for d in [&tablet, &bob] {
        d.on.sync().await.unwrap();
    }
    assert_eq!(tablet.get(&anna, &e).await.unwrap(), b"hello");
    assert!(asks.try_recv().is_err());
    for yes in [false, true] {
        let answer = async {
            let a = asks.recv().await.unwrap();
            assert_eq!((a.who.as_str(), a.file.as_str(), &a.device), ("Bob (Bob)", "a.txt", &bob.id));
            a.answer.send(yes).unwrap();
        };
        let (got, _) = tokio::join!(bob.get(&anna, &e), answer);
        assert_eq!(got.map_err(|e| e.contains("declined")), if yes { Ok(b"hello".to_vec()) } else { Err(true) });
    }
    // Withdrawn while the question is on the screen.
    let answer = async {
        let a = asks.recv().await.unwrap();
        anna.on.withdraw(&e).await.unwrap();
        a.answer.send(true).unwrap();
    };
    assert!(tokio::join!(bob.get(&anna, &e), answer).0.unwrap_err().contains("no longer shared"));
}

#[tokio::test]
async fn someone_removed_gets_nothing_more() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let bob = person(&mut anna, Member, "Bob").await;
    let carl = person(&mut anna, Member, "Carl").await;
    let (anna, bob, carl) = (online(anna, AlwaysAuto).await, online(bob, AlwaysAuto).await, online(carl, AlwaysAuto).await);
    let e = carl.offer("a.txt", b"hello").await;
    let bobs = bob.offer("bobs.txt", b"bob").await;
    for d in [&anna, &bob, &carl] {
        d.on.sync().await.unwrap();
    }
    assert_eq!(bob.get(&carl, &e).await.unwrap(), b"hello");
    let who = anna.on.change(|z| Ok(z.log.member_of(&bob.id).unwrap().0)).await.unwrap();
    anna.on.change(|z| z.remove(&who)).await.unwrap();
    // Neither Bob nor Carl has heard of it. Bob still knows where Carl is.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert!(bob.get(&carl, &e).await.unwrap_err().contains("not in this zone"));
    // What is shared from now on he doesn't even see; nor do the others see his.
    carl.offer("later.txt", b"x").await;
    let _ = bob.on.sync().await;
    assert!(!bob.on.files().iter().any(|f| f.meta.name == "later.txt"));
    anna.on.sync().await.unwrap();
    assert!(!anna.on.files().iter().any(|f| f.entry == bobs));
    assert_eq!(anna.get(&carl, &e).await.unwrap(), b"hello");
}

#[tokio::test]
async fn outsiders_and_pretenders() {
    let h = host().await;
    let (anna, bob) = two(&h, AlwaysAuto).await;
    let e = anna.offer("a.txt", b"hello").await;
    bob.on.sync().await.unwrap();
    // Everything an insider could have told them: where Anna is, the zone, the file.
    let (to, zone, bobs_key) = bob.on.change(|z| Ok((z.presence(&anna.id).unwrap().clone(), z.log.zone, DeviceKey::from_seed(&z.key.seed())))).await.unwrap();
    let proof = |zone: &uuid::Uuid, from: &[u8], to: &[u8]| [b"sharezone/v2/connect\0".as_slice(), zone.as_bytes(), from, to].concat();
    let ask = async |device: &str, sign: Sign<'_>, v: u32, want: serde_json::Value| -> serde_json::Value {
        let ep = net::bind(SecretKey::from_bytes(&rand::random()), None, None, true, &[]).await.unwrap();
        let conn = ep.connect(endpoint_addr(&to.transport, &to.addr).unwrap(), b"sharezone/file/2").await.unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        let proof = b64::encode(&sign(ep.id().as_bytes(), conn.remote_id().as_bytes()));
        write_msg(&mut send, &serde_json::json!({ "v": v, "device": device, "proof": proof, "want": want })).await.unwrap();
        let r = read_msg_max(&mut recv, 9999).await.unwrap();
        ep.close().await;
        r
    };
    // Previews are no less closed to them than files.
    let ask = async |device: &str, sign: Sign<'_>, v: u32| {
        let file = ask(device, sign, v, serde_json::json!({ "t": "file", "entry": e, "offset": 0 })).await;
        let previews = ask(device, sign, v, serde_json::json!({ "t": "previews", "hashes": [] })).await;
        assert_eq!(if file["t"] == "ready" { serde_json::json!({ "t": "end" }) } else { file.clone() }, previews);
        file
    };
    let no = serde_json::json!({ "t": "refuse", "reason": "not in this zone" });
    let own = DeviceKey::generate();
    assert_eq!(ask(&own.id(), &|f, t| own.sign(&proof(&zone, f, t)), 2).await, no, "a stranger");
    assert_eq!(ask(&bob.id, &|f, t| own.sign(&proof(&zone, f, t)), 2).await, no, "says to be Bob");
    // Bob's own proof, for another connection: seen or tricked out of him.
    assert_eq!(ask(&bob.id, &|_, t| bobs_key.sign(&proof(&zone, &[7; 32], t)), 2).await, no, "Bob's proof for elsewhere");
    assert_eq!(ask(&bob.id, &|f, _| bobs_key.sign(&proof(&zone, f, &[7; 32])), 2).await, no, "Bob's proof for someone else");
    assert_eq!(ask(&bob.id, &|f, t| bobs_key.sign(&proof(&uuid::Uuid::nil(), f, t)), 2).await, no, "for another zone");
    assert_eq!(ask(&bob.id, &|f, t| bobs_key.sign(&proof(&zone, f, t)), 9).await["reason"], "one of the two devices needs a newer version of ShareZone");
    // This way it's right, so it was the above that was wrong with the others.
    assert_eq!(ask(&bob.id, &|f, t| bobs_key.sign(&proof(&zone, f, t)), 2).await, serde_json::json!({ "t": "ready", "size": 5 }));
}

#[tokio::test]
async fn resuming_and_damaged_parts() {
    let h = host().await;
    let (anna, bob) = two(&h, AlwaysAuto).await;
    let big = content(2_000_000);
    let e = anna.offer("big.bin", &big).await;
    bob.on.sync().await.unwrap();
    let part = {
        let hash = bob.on.files()[0].meta.blake3.clone();
        let dir = bob.dir.path().join("in/.sharezone-partial");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{e}-{}.part", &hash[..16]))
    };
    let started = Mutex::new(vec![]);
    std::fs::write(&part, &big[..1_500_000]).unwrap();
    let p = bob.on.get(&anna.id, &e, &|n| started.lock().unwrap().push(n)).await.unwrap();
    assert!(std::fs::read(p).unwrap() == big);
    assert!(started.lock().unwrap()[0] > 1_500_000, "only the rest came");
    // Damaged: noticed and thrown away, then all of it.
    std::fs::write(&part, vec![9; 1_000_000]).unwrap();
    assert!(bob.get(&anna, &e).await.unwrap_err().contains("didn't match"));
    assert!(!part.exists());
    assert!(bob.get(&anna, &e).await.unwrap() == big);
    // Longer than the file: starts over.
    std::fs::write(&part, vec![9; 2_000_001]).unwrap();
    assert!(bob.get(&anna, &e).await.unwrap() == big);

    // The connection breaks half way, for real; what came stays and is continued.
    let huge = content(80_000_000);
    let e = anna.offer("huge.bin", &huge).await;
    bob.on.sync().await.unwrap();
    let on = bob.on.clone();
    let (half, id) = (Arc::new(tokio::sync::Notify::new()), anna.id.clone());
    let signal = half.clone();
    let run = tokio::spawn(async move { on.get(&id, &e, &|n| if n > 10_000_000 { signal.notify_one() }).await });
    half.notified().await;
    run.abort();
    let _ = run.await;
    let left = std::fs::metadata(&bob.leftovers()[0]).unwrap().len();
    assert!(left > 10_000_000 && left < 80_000_000, "{left}");
    let first = Mutex::new(None);
    let p = bob.on.get(&anna.id, &e, &|n| {
        first.lock().unwrap().get_or_insert(n);
    }).await.unwrap();
    assert!(first.lock().unwrap().unwrap() > 10_000_000);
    assert!(std::fs::read(p).unwrap() == huge);
}

#[tokio::test]
async fn only_what_was_shared_is_sent() {
    let h = host().await;
    let (anna, bob) = two(&h, AlwaysAuto).await;
    let (a, b) = (anna.offer("a.txt", b"hello").await, anna.offer("b.txt", b"hello").await);
    let c = anna.offer("c.txt", b"hello").await;
    bob.on.sync().await.unwrap();
    anna.write("a.txt", b"SECRET");
    assert!(bob.get(&anna, &a).await.unwrap_err().contains("changed"));
    anna.write("a.txt", b"HELLO");
    assert!(bob.get(&anna, &a).await.unwrap_err().contains("changed"), "the same length");
    std::fs::remove_file(anna.dir.path().join("b.txt")).unwrap();
    assert!(bob.get(&anna, &b).await.unwrap_err().contains("gone"));
    // Bob hasn't heard that it was withdrawn.
    anna.on.withdraw(&c).await.unwrap();
    assert!(bob.get(&anna, &c).await.unwrap_err().contains("no longer shared"));
    assert!(bob.get(&anna, &EntryId::nil()).await.is_err());
}

/// The file is cut off while it's being sent. What had come by then is good and stays.
#[tokio::test]
async fn a_file_that_gets_shorter_on_the_way() {
    let h = host().await;
    let (anna, bob) = two(&h, AlwaysAuto).await;
    let big = content(80_000_000);
    let e = anna.offer("big.bin", &big).await;
    bob.on.sync().await.unwrap();
    let path = anna.dir.path().join("big.bin");
    let cut = std::sync::Once::new();
    let moved = |_: u64| cut.call_once(|| std::fs::File::options().write(true).open(&path).unwrap().set_len(40_000_000).unwrap());
    let err = bob.on.get(&anna.id, &e, &moved).await.unwrap_err().to_string();
    assert!(err.contains("connection lost"), "{err}");
    let part = std::fs::read(&bob.leftovers()[0]).unwrap();
    assert!(!part.is_empty() && part.len() <= 40_000_000 && part == big[..part.len()]);
    // The file is whole again: it goes on from there.
    anna.write("big.bin", &big);
    assert!(bob.get(&anna, &e).await.unwrap() == big);
}

#[tokio::test]
async fn viewers_get_files_but_share_none() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let eve = person(&mut anna, Viewer, "Eve").await;
    let (anna, eve) = (online(anna, AlwaysAuto).await, online(eve, AlwaysAuto).await);
    let e = anna.offer("a.txt", b"hello").await;
    eve.on.sync().await.unwrap();
    assert_eq!(eve.get(&anna, &e).await.unwrap(), b"hello");
    assert!(eve.on.offer(&eve.write("mine.txt", b"x"), DAY).await.is_err());
}

/// The name comes from another device.
#[tokio::test]
async fn names_cant_leave_the_folder() {
    let h = host().await;
    let (anna, bob) = two(&h, AlwaysAuto).await;
    let e = anna.offer("a.txt", b"hello").await;
    let bad = anna.on.files()[0].meta.clone();
    anna.on
        .change(|z| {
            z.unshare(&e);
            z.share(sharezone_core::EntryMeta { name: "../../../up.txt".into(), blake3: "../../../../x".into(), ..bad.clone() }, now_ms() + 9999)?;
            z.share(sharezone_core::EntryMeta { name: "../../../up.txt".into(), ..bad }, now_ms() + 9999)
        })
        .await
        .unwrap();
    bob.on.sync().await.unwrap();
    for f in bob.on.files() {
        assert!(bob.get(&anna, &f.entry).await.is_err());
    }
    assert!(!bob.dir.path().join("up.txt").exists() && bob.leftovers().is_empty());
}

#[tokio::test]
async fn restarts_and_a_server_that_is_away() {
    let mut h = host().await;
    let addr = h.url.trim_start_matches("http://").to_string();
    let (anna, bob) = two(&h, AlwaysAuto).await;
    let e = anna.offer("a.txt", b"hello").await;
    bob.on.sync().await.unwrap();
    let at = async |by: &Dev, who: &str| by.on.change(|z| Ok(z.presence(who).cloned())).await.unwrap();
    let before = at(&bob, &anna.id).await.unwrap();
    // Without the server: those who know each other don't need it.
    h.task.abort();
    let _ = (&mut h.task).await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(bob.get(&anna, &e).await.unwrap(), b"hello");
    // It comes back empty; Anna starts again and is somewhere else, which Bob finds out by himself.
    let _h = host_at(&addr, Limits::default()).await;
    let Dev { on, dir, id, .. } = anna;
    let zone = on.stop().await.expect("nothing holds on to it");
    let (on, asks) = Online::start(zone, config(&dir.path().join("in"), AlwaysAuto)).await.unwrap();
    let anna = Dev { on, asks, dir, id };
    anna.on.sync().await.unwrap();
    // Bob still has the old address. The answer comes from the new one: started again, Anna
    // doesn't know her file any more.
    assert!(bob.get(&anna, &e).await.unwrap_err().contains("refused: the file is no longer shared"));
    let e = anna.offer("a.txt", b"hello").await;
    let after = at(&anna, &anna.id).await.unwrap();
    assert_ne!(before.transport, after.transport);
    assert!(![&anna.id, &bob.id].contains(&&after.transport), "the relay can't tell who that is");
    assert_eq!(bob.get(&anna, &e).await.unwrap(), b"hello");
    // Stopped for good.
    anna.on.clone().stop().await;
    bob.on.sync().await.unwrap();
    assert!(bob.get(&anna, &e).await.unwrap_err().contains("isn't online"));
}

#[tokio::test]
async fn the_server_doesnt_see_files_or_addresses() {
    let h = host().await;
    let (anna, bob) = two(&h, AlwaysAuto).await;
    let e = anna.offer("SecretFileName.txt", b"hello").await;
    bob.on.sync().await.unwrap();
    bob.get(&anna, &e).await.unwrap();
    let p = bob.on.change(|z| Ok(z.presence(&anna.id).unwrap().clone())).await.unwrap();
    let all: Vec<u8> = h.server.dump().iter().flat_map(|(_, i)| i.concat()).collect();
    let mut hidden: Vec<Vec<u8>> = vec![b"SecretFileName".to_vec(), e.to_string().into(), e.as_bytes().to_vec(), p.transport.clone().into(), hex::decode(&p.transport).unwrap()];
    hidden.extend(p.addr.direct_addrs.iter().map(|a| a.clone().into_bytes()));
    hidden.push(b"direct_addrs".to_vec());
    for w in &hidden {
        assert!(!all.windows(w.len()).any(|x| x == w), "{}", String::from_utf8_lossy(w));
    }
}

/// The same person in two zones: nothing in common that a member of both could go by.
#[tokio::test]
async fn zones_have_nothing_in_common() {
    let h = host().await;
    let words = phrase();
    let mut ids = vec![];
    for name in ["Family", "Work"] {
        let mut z = Zone::create(&h.url, name, &user("PC", &words.id())).unwrap();
        z.sync().await.unwrap();
        let (person, m) = z.log.member_of(&z.key.id()).unwrap();
        let d = online(z, AlwaysAuto).await;
        let p = d.on.change(|z| Ok(z.presence(&d.id).unwrap().clone())).await.unwrap();
        ids.push([person, m.person, d.id.clone(), p.transport]);
    }
    assert!(ids[0].iter().all(|i| !ids[1].contains(i)));
}

/// Lets in who has the server's access code.
#[derive(Debug)]
struct WithCode;

impl iroh_relay::server::AccessControl for WithCode {
    async fn on_connect(&self, r: &iroh_relay::server::ClientRequest) -> iroh_relay::server::Access {
        use iroh_relay::server::Access::{Allow, Deny};
        if r.auth_token().as_deref() == Some("only-for-tests") { Allow } else { Deny { reason: None } }
    }
}

/// Everything through a relay: devices that can't reach each other directly, or don't want to
/// show their address.
#[tokio::test]
async fn through_a_relay() {
    use iroh_relay::server::{RelayConfig, Server, ServerConfig};
    let mut cfg = ServerConfig::default();
    let mut only = RelayConfig::new((std::net::Ipv4Addr::LOCALHOST, 0));
    only.access = Arc::new(WithCode);
    cfg.relay = Some(only);
    let relay = Server::spawn(cfg).await.unwrap();
    let url = format!("http://{}", relay.http_addr().unwrap());
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let bob = person(&mut anna, Member, "Bob").await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = |d: &str| Config { relay_url: Some(url.clone()), relay_code: Some("only-for-tests".into()), relay_only: true, download_dir: dir.path().join(d), rules: by_policy(AlwaysAuto), disk: None, open: by_path() };
    let annas = anna.key.id();
    let ((anna, _a), (bob, _b)) = (Online::start(anna, cfg("a")).await.unwrap(), Online::start(bob, cfg("b")).await.unwrap());
    let big = content(5_000_000);
    std::fs::write(dir.path().join("big.bin"), &big).unwrap();
    let e = anna.offer(&dir.path().join("big.bin"), DAY).await.unwrap();
    bob.sync().await.unwrap();
    let p = bob.change(|z| Ok(z.presence(&annas).unwrap().clone())).await.unwrap();
    assert!(p.addr.direct_addrs.is_empty() && p.addr.relay_url.is_some());
    let got = bob.get(&annas, &e, &quiet).await.unwrap();
    assert!(std::fs::read(got).unwrap() == big);
    // The relay is for nobody else.
    for (code, works) in [(None, false), (Some("another-code"), false), (Some("only-for-tests"), true)] {
        let ep = net::bind(SecretKey::from_bytes(&rand::random()), Some(&url), code, false, &[]).await.unwrap();
        assert_eq!(tokio::time::timeout(Duration::from_secs(2), ep.online()).await.is_ok(), works, "{code:?}");
        ep.close().await;
    }
    // Nor does he show his address to a push service that Anna has chosen.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let key = "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    let push = Push { url: format!("https://{}/x", l.local_addr().unwrap()), p256dh: key.into(), auth: b64::encode(&[1; 16]) };
    let set = |z: &mut Zone| {
        z.set_push(Some(push));
        Ok(())
    };
    anna.change(set).await.unwrap();
    anna.stop().await;
    bob.sync().await.unwrap();
    assert!(bob.change(|z| Ok(z.push_of(&annas).is_some())).await.unwrap());
    let err = bob.get(&annas, &e, &quiet).await.unwrap_err().to_string();
    assert!(err.contains("isn't online"), "{err}");
    assert!(tokio::time::timeout(Duration::from_millis(100), l.accept()).await.is_err());
}
