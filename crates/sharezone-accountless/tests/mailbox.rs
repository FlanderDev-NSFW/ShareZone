//! Devices, a real mailbox server over HTTP, and nothing else.

use std::{collections::BTreeSet, time::Duration};

use sharezone_accountless::{
    Error,
    join::{Hello, Invite, Join, Kind, Link},
    log::{Action, Body, Card, Op},
    mailbox::Mailbox,
    server::{Limits, SIZES, Server, now, request_bytes},
    zone::Zone,
};
use sharezone_crypto::DeviceKey;
use sharezone_proto::{
    ZoneRole::{self, Member, Owner, Viewer},
    b64,
};
use tokio::task::JoinHandle;

const SOON: Duration = Duration::from_secs(20);

struct Host {
    url: String,
    server: Server,
    task: JoinHandle<()>,
}

async fn host_at(addr: &str, limits: Limits) -> Host {
    let server = Server::new(limits);
    let mut tries = 0;
    let l = loop {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => break l,
            Err(e) if tries > 50 => panic!("{e}"),
            Err(_) => tries += 1,
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let url = format!("http://{}", l.local_addr().unwrap());
    let app = server.router();
    Host { url, server, task: tokio::spawn(async move { axum::serve(l, app).await.unwrap() }) }
}

async fn host() -> Host {
    host_at("127.0.0.1:0", Limits::default()).await
}

fn phrase() -> DeviceKey {
    DeviceKey::generate()
}

async fn join(by: &mut Zone, kind: Kind, name: &str, phrase: &DeviceKey) -> Zone {
    let mut invite = Invite::new(by, kind, SOON).unwrap();
    // As text, the way it's shown or sent.
    let link: Link = invite.link.to_string().parse().unwrap();
    let theirs = async {
        let mut j = Join::start(&link, name, SOON).await.unwrap();
        let code = j.code(&phrase.id()).await.unwrap();
        (code, j.finish().await.unwrap())
    };
    let ours = async {
        let (who, code) = invite.wait().await.unwrap();
        assert_eq!(who, name);
        invite.confirm(by).await.unwrap();
        code
    };
    let ((theirs, zone), ours) = tokio::join!(theirs, ours);
    assert_eq!(theirs, ours);
    assert_eq!(theirs.len(), 6);
    zone
}

async fn person(by: &mut Zone, role: ZoneRole, name: &str) -> Zone {
    join(by, Kind::Person(role), name, &phrase()).await
}

fn me(z: &Zone) -> String {
    z.log.member_of(&z.key.id()).unwrap().0
}

/// Everyone looks again and again until nothing changes; then they have to agree.
async fn settle(zones: &mut [&mut Zone]) {
    for _ in 0..4 {
        for z in zones.iter_mut() {
            z.sync().await.unwrap();
        }
    }
    let key = zones[0].current().expect("a key");
    for z in &zones[1..] {
        assert_eq!(z.log.state(), zones[0].log.state());
        assert_eq!(z.current(), Some(key.clone()));
    }
}

#[tokio::test]
async fn people_and_devices_join() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna's PC", &phrase().id()).unwrap();
    let mut bob = person(&mut anna, Member, "Bob's phone").await;
    let bobs_phrase = phrase();
    let mut pc = join(&mut bob, Kind::Device, "Bob's PC", &bobs_phrase).await;
    let mut eve = person(&mut anna, Viewer, "Eve").await;
    settle(&mut [&mut anna, &mut bob, &mut pc, &mut eve]).await;
    let st = anna.log.state();
    assert_eq!(st.members.len(), 3);
    assert_eq!(st.members[&me(&bob)].devices.values().collect::<BTreeSet<_>>(), BTreeSet::from([&"Bob's PC".to_string(), &"Bob's phone".to_string()]));
    assert_eq!((me(&bob), eve.log.name()), (me(&pc), "Home"));
    // Only owners invite people.
    assert!(matches!(Invite::new(&bob, Kind::Person(Member), SOON), Err(Error::NotAllowed)));
    anna.promote(&me(&bob)).unwrap();
    settle(&mut [&mut anna, &mut pc]).await;
    person(&mut pc, Member, "Carl").await;
    settle(&mut [&mut anna, &mut bob, &mut pc, &mut eve]).await;
    assert_eq!(anna.log.state().members.len(), 4);
}

#[tokio::test]
async fn the_server_learns_nothing() {
    let h = host().await;
    let phrase = phrase();
    let mut anna = Zone::create(&h.url, "SecretZoneName", "AnnasDeviceName", &phrase.id()).unwrap();
    let mut bob = person(&mut anna, Member, "BobsDeviceName").await;
    anna.promote(&me(&bob)).unwrap();
    settle(&mut [&mut anna, &mut bob]).await;
    let dump = h.server.dump();
    let all: Vec<u8> = dump.iter().flat_map(|(a, items)| a.bytes().chain(hex::decode(a).unwrap()).chain(items.concat())).collect();
    let mut hidden: Vec<String> = ["SecretZoneName", "AnnasDeviceName", "BobsDeviceName", "genesis", "parents"].map(String::from).to_vec();
    hidden.extend([anna.key.id(), bob.key.id(), phrase.id(), anna.log.zone.to_string(), me(&anna), me(&bob)]);
    let raw: Vec<Vec<u8>> = hidden.iter().filter_map(|h| hex::decode(h).ok()).chain([anna.log.zone.as_bytes().to_vec()]).collect();
    for what in hidden.iter().map(|h| h.as_bytes()).chain(raw.iter().map(Vec::as_slice)) {
        assert!(!all.windows(what.len()).any(|w| w == what), "{}", String::from_utf8_lossy(what));
    }
    assert!(dump.iter().flat_map(|(_, i)| i).all(|i| SIZES.contains(&i.len())));
    // A mailbox per zone key and one for the link; no address says which belong together.
    assert!(dump.len() >= 3);
}

#[tokio::test]
async fn someone_removed_is_left_behind() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let mut away = person(&mut anna, Member, "Away").await;
    settle(&mut [&mut anna, &mut bob, &mut away]).await;
    let bobs = me(&bob);
    // Together with a new device, so that the pointer in Bob's mailbox comes after both.
    anna.remove(&bobs).unwrap();
    let (annas, tablet) = (anna.log.state().members[&me(&anna)].person.clone(), DeviceKey::generate());
    anna.add_own_device(Card::new(&anna.log.zone, &annas, &tablet, "NewSecretGuestTablet")).unwrap();
    anna.sync().await.unwrap();
    // Several more keys while someone is away.
    let carl = person(&mut anna, Member, "NewSecretGuest").await;
    anna.remove(&me(&carl)).unwrap();
    anna.sync().await.unwrap();
    bob.sync().await.unwrap();
    bob.sync().await.unwrap();
    assert_ne!(bob.current().map(|c| c.0), anna.current().map(|c| c.0));
    assert!(!bob.addresses().contains(&Mailbox::new(&h.url, anna.current().unwrap().1.as_slice()).address()));
    assert!(!bob.log.state().members.values().any(|m| m.devices.values().any(|n| n.contains("Guest"))));
    // Bob tries to make himself heard where he still can.
    let _ = bob.renew_key();
    let _ = bob.sync().await;
    settle(&mut [&mut anna, &mut away]).await;
    assert!(!away.log.state().members.contains_key(&bobs));
    assert_ne!(bob.current().map(|c| c.0), anna.current().map(|c| c.0));
}

#[tokio::test]
async fn two_owners_change_things_at_once() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let mut carl = person(&mut anna, Member, "Carl").await;
    anna.promote(&me(&bob)).unwrap();
    settle(&mut [&mut anna, &mut bob, &mut carl]).await;
    // Neither hears of the other before both are done.
    let (mut dora, mut emil) = tokio::join!(person(&mut anna, Member, "Dora"), person(&mut bob, Viewer, "Emil"));
    // Dora only has Anna's key and Emil only Bob's.
    settle(&mut [&mut dora, &mut anna, &mut emil, &mut bob, &mut carl]).await;
    assert_eq!(carl.log.state().members.len(), 5);
    // One removes someone, the other adds someone.
    anna.remove(&me(&carl)).unwrap();
    let mut fred = person(&mut bob, Member, "Fred").await;
    settle(&mut [&mut fred, &mut bob, &mut dora, &mut anna, &mut emil]).await;
    assert_eq!(emil.log.state().members.len(), 5);
    carl.sync().await.unwrap();
    assert_ne!(carl.current().map(|c| c.0), anna.current().map(|c| c.0));
}

/// Found by the random runs: removed by one owner and promoted by another at the same time, Carl
/// stays. But the first key after that wasn't made for him, so it can't be all that leads on.
#[tokio::test]
async fn removed_and_promoted_at_once() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let mut carl = person(&mut anna, Member, "Carl").await;
    anna.promote(&me(&bob)).unwrap();
    settle(&mut [&mut anna, &mut bob, &mut carl]).await;
    let carls = me(&carl);
    bob.promote(&carls).unwrap();
    anna.remove(&carls).unwrap();
    anna.sync().await.unwrap();
    assert!(!anna.log.state().members.contains_key(&carls));
    settle(&mut [&mut anna, &mut bob, &mut carl]).await;
    assert_eq!(anna.log.state().members[&carls].role, Owner);
}

#[tokio::test]
async fn a_server_restart_loses_nothing() {
    let mut h = host().await;
    let addr = h.url.trim_start_matches("http://").to_string();
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let mut away = person(&mut anna, Member, "Away").await;
    settle(&mut [&mut anna, &mut bob, &mut away]).await;
    let restart = async |h: &mut Host| {
        h.task.abort();
        *h = host_at(&addr, Limits::default()).await;
    };
    // Two keys further and two restarts later, someone comes back.
    anna.remove(&me(&bob)).unwrap();
    anna.sync().await.unwrap();
    restart(&mut h).await;
    let mut carl = person(&mut anna, Member, "Carl").await;
    restart(&mut h).await;
    assert!(h.server.dump().is_empty());
    carl.sync().await.unwrap();
    anna.sync().await.unwrap();
    settle(&mut [&mut away, &mut carl, &mut anna]).await;
    assert_eq!(away.log.state().members.len(), 3);
}

#[tokio::test]
async fn a_link_that_someone_else_saw() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    anna.sync().await.unwrap();
    // Both use it: noticed on both sides.
    let mut invite = Invite::new(&anna, Kind::Person(Member), SOON).unwrap();
    let mut thief = Join::start(&invite.link, "Bob", SOON).await.unwrap();
    let mut bob = Join::start(&invite.link, "Bob", SOON).await.unwrap();
    assert!(matches!(invite.wait().await, Err(Error::LinkUsedTwice)));
    assert!(matches!(bob.code(&phrase().id()).await, Err(Error::LinkUsedTwice)));
    assert!(matches!(thief.code(&phrase().id()).await, Err(Error::LinkUsedTwice)));
    assert_eq!(anna.log.state().members.len(), 1);

    // The server helps the thief: Bob is led to another server, where the thief plays Anna.
    let other = host().await;
    let mut invite = Invite::new(&anna, Kind::Person(Member), SOON).unwrap();
    let mut thief = Join::start(&invite.link, "Bob", SOON).await.unwrap();
    let (_, annas_code) = invite.wait().await.unwrap();
    thief.code(&phrase().id()).await.unwrap();
    let mut diverted = invite.link.clone();
    diverted.server = other.url.clone();
    let mut bob = Join::start(&diverted, "Bob", SOON).await.unwrap();
    // With a number of their own choosing, the thief could look for one that gives the same code.
    // The link rules that out.
    let mut hasty = invite.link.clone();
    hasty.server = host().await.url;
    let forged = serde_json::json!({ "t": "reveal", "nonce": "AAAA", "genesis": anna.log.root(), "person": null });
    let mut careful = Join::start(&hasty, "Bob", Duration::from_millis(600)).await.unwrap();
    Mailbox::new(&hasty.server, &invite_secret(&invite.link)).put(&forged).await.unwrap();
    assert!(matches!(careful.code(&phrase().id()).await, Err(Error::TimedOut)));
    // So the thief passes on the inviter's answer.
    let raw = invite_secret(&invite.link);
    let mut here = Mailbox::new(&h.url, &raw);
    let there = Mailbox::new(&other.url, &raw);
    for m in here.read::<serde_json::Value>().await.unwrap().0 {
        if m["t"] == "reveal" {
            there.put(&m).await.unwrap();
        }
    }
    let bobs_code = bob.code(&phrase().id()).await.unwrap();
    assert_ne!(annas_code, bobs_code, "so Anna says no");
}

/// What whoever has the link can work out.
fn invite_secret(link: &Link) -> Vec<u8> {
    let raw = b64::decode(link.to_string().strip_prefix("sharezone:join:").unwrap()).unwrap();
    [b"join".as_slice(), &raw[17..33]].concat()
}

/// The link leads to the mailbox, but what's in the welcome is for the joiner's device only.
#[tokio::test]
async fn the_link_alone_opens_nothing() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    let mut invite = Invite::new(&anna, Kind::Person(Member), SOON).unwrap();
    let link = invite.link.clone();
    let joiner = async {
        let mut j = Join::start(&link, "Bob", SOON).await.unwrap();
        j.code(&phrase().id()).await.unwrap();
        j.finish().await.unwrap()
    };
    let inviter = async {
        invite.wait().await.unwrap();
        invite.confirm(&mut anna).await.unwrap()
    };
    let (bob, _) = tokio::join!(joiner, inviter);
    let mut spy = Mailbox::new(&h.url, &invite_secret(&link));
    let (seen, _) = spy.read::<serde_json::Value>().await.unwrap();
    assert_eq!(seen.len(), 4);
    let key = b64::encode(bob.current().unwrap().1.as_slice());
    let text = serde_json::to_string(&seen).unwrap();
    assert!(!text.contains(&key) && !text.contains("Home") && !text.contains("Anna"));
    // Later it's of no use to anyone.
    assert!(matches!(Join::start(&link, "Late", SOON).await.unwrap().code(&phrase().id()).await, Err(Error::LinkUsedTwice)));
    // A link nobody answers, and an invitation nobody uses.
    let gone = Invite::new(&anna, Kind::Person(Member), SOON).unwrap().link;
    assert!(matches!(Join::start(&gone, "x", Duration::from_millis(500)).await.unwrap().code(&phrase().id()).await, Err(Error::TimedOut)));
    assert!(matches!(Invite::new(&anna, Kind::Device, Duration::from_millis(500)).unwrap().wait().await, Err(Error::TimedOut)));
    for bad in ["", "sharezone:join:", "sharezone:join:AAAA", "https://example.com"] {
        assert!(bad.parse::<Link>().is_err());
    }
}

/// All devices gone; only the phrase is left, and someone in the zone who lets them in.
#[tokio::test]
async fn back_with_the_recovery_phrase() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    let words = phrase();
    let bob = join(&mut anna, Kind::Person(Member), "Bob's phone", &words).await;
    let (bobs, lost) = (me(&bob), bob.key.id());
    drop(bob);
    settle(&mut [&mut anna]).await;
    assert!(anna.log.find_recovery(&phrase()).is_none(), "other words");
    let (member, recovery) = anna.log.find_recovery(&words).unwrap();
    assert_eq!(member, bobs);
    let new = DeviceKey::generate();
    let card = Card::new(&anna.log.zone, &recovery.id(), &new, "Bob's new phone");
    anna.log.act(&recovery, Action::AddDevice { member: member.clone(), card }).unwrap();
    anna.log.act(&recovery, Action::RemoveDevice { member, device: lost }).unwrap();
    settle(&mut [&mut anna]).await;
    assert_eq!(anna.log.state().members[&bobs].devices.keys().cloned().collect::<Vec<_>>(), [new.id()]);
}

#[tokio::test]
async fn the_server_only_takes_what_is_signed_for() {
    let h = host_at("127.0.0.1:0", Limits { box_bytes: 3 << 10, total_bytes: 5 << 10, ..Default::default() }).await;
    let http = reqwest::Client::new();
    let (key, other) = (DeviceKey::generate(), DeviceKey::generate());
    let send = async |sign: &DeviceKey, to: &str, time: u64, body: Vec<u8>, signed: &[u8]| {
        let s = sign.sign(&request_bytes("POST", to, 0, time, signed));
        let r = http.post(format!("{}/box/{to}", h.url)).header("x-time", time).header("x-signature", b64::encode(&s)).body(body);
        r.send().await.unwrap().status().as_u16()
    };
    let item = |n: u8| vec![n; 1 << 10];
    let (id, t) = (key.id(), now());
    assert_eq!(send(&key, &id, t, item(1), &item(1)).await, 201);
    assert_eq!(send(&key, &id, t, item(1), &item(1)).await, 200, "the same again takes no room");
    assert_eq!(send(&other, &id, t, item(2), &item(2)).await, 401, "someone else's box");
    assert_eq!(send(&key, &id, t, item(2), &item(1)).await, 401, "other contents");
    assert_eq!(send(&key, &id, t - 1000, item(2), &item(2)).await, 401, "long ago");
    assert_eq!(send(&key, &id, t, vec![0; 1000], &vec![0; 1000]).await, 400, "a telling size");
    assert_eq!(send(&key, &id, t, item(2), &item(2)).await, 201);
    assert_eq!(send(&key, &id, t, item(3), &item(3)).await, 201);
    assert_eq!(send(&key, &id, t, item(4), &item(4)).await, 507, "full");
    assert_eq!(send(&other, &other.id(), t, item(4), &item(4)).await, 201);
    assert_eq!(send(&other, &other.id(), t, item(5), &item(5)).await, 201);
    assert_eq!(send(&other, &other.id(), t, item(6), &item(6)).await, 507, "all of it");
    // A signature for one thing isn't good for another.
    let s = b64::encode(&key.sign(&request_bytes("POST", &id, 0, t, b"")));
    let r = http.get(format!("{}/box/{id}", h.url)).header("x-time", t).header("x-signature", s).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
    assert_eq!(http.get(format!("{}/box/{id}", h.url)).send().await.unwrap().status().as_u16(), 401);
}

#[tokio::test]
async fn items_expire() {
    let h = host_at("127.0.0.1:0", Limits { keep: Duration::from_millis(400), ..Default::default() }).await;
    let mut m = Mailbox::new(&h.url, b"secret");
    m.put(&"one").await.unwrap();
    assert_eq!(m.read::<String>().await.unwrap(), (vec!["one".to_string()], true));
    tokio::time::sleep(Duration::from_millis(500)).await;
    m.put(&"two").await.unwrap();
    assert_eq!(m.read::<String>().await.unwrap().0, ["two"]);
    assert_eq!(Mailbox::new(&h.url, b"secret").read::<String>().await.unwrap().0, ["two"]);
    assert!(Mailbox::new(&h.url, b"other").read::<String>().await.unwrap().0.is_empty());
}

/// Someone in the zone puts rubbish into the mailbox.
#[tokio::test]
async fn rubbish_from_a_member() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    settle(&mut [&mut anna, &mut bob]).await;
    let bad = Mailbox::new(&h.url, bob.current().unwrap().1.as_slice());
    bad.put(&"?").await.unwrap();
    bad.put(&Hello { device: "x".into(), name: "y".into() }).await.unwrap();
    // A key op whose contents aren't what it says, for everybody else.
    let id = "ab".repeat(32);
    let context = [b"sharezone/v2/zone-key\0".as_slice(), anna.log.zone.as_bytes(), id.as_bytes()].concat();
    let devices = anna.log.state().devices().into_iter().map(|d| (d.clone(), b64::encode(&sharezone_crypto::sealed::seal(&d, &context, &[7; 32]).unwrap()))).collect();
    let head = bob.log.ops().last().unwrap().0.clone();
    let op = Op::sign(&bob.key, &Body { parents: BTreeSet::from([head]), action: Action::Key { key: id.clone(), sealed: devices } });
    let mut forged = op.clone();
    forged.signature[3] ^= 1;
    bad.put(&serde_json::json!({ "t": "ops", "ops": [forged, op] })).await.unwrap();
    // It isn't the key it claims to be, so they make another one.
    settle(&mut [&mut anna, &mut bob]).await;
    assert_ne!(anna.current().unwrap().0, id);
    assert!(!anna.addresses().contains(&Mailbox::new(&h.url, &[7; 32]).address()));
    assert_eq!(anna.log.state().members.values().filter(|m| m.role == Owner).count(), 1);
}

/// Random zones over a real server: people join, are removed, made owners, are away, and the
/// server restarts. In the end, everyone who's in agrees, and nobody else has the key.
/// `SEEDS=<from>..<to>` tries others than the usual ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn random_zones_over_the_server() {
    let given = std::env::var("SEEDS").ok().and_then(|s| s.split_once("..").map(|(a, b)| a.parse().unwrap()..b.parse().unwrap()));
    let runs: Vec<_> = given.unwrap_or(0..8u64).map(|seed| tokio::spawn(random_run(seed))).collect();
    let mut sum = (0, 0, 0);
    for r in runs {
        let (present, gone, rounds) = r.await.unwrap();
        sum = (sum.0 + present, sum.1 + gone, sum.2.max(rounds));
    }
    println!("{} devices in, {} out, agreed after at most {} rounds", sum.0, sum.1, sum.2);
    assert!(sum.0 > 8 && sum.1 > 3);
}

async fn random_run(seed: u64) -> (usize, usize, usize) {
    use rand::{Rng, SeedableRng, seq::SliceRandom};
    let mut r = rand::rngs::StdRng::seed_from_u64(seed);
    let mut h = host().await;
    let addr = h.url.trim_start_matches("http://").to_string();
    let mut zones = vec![Zone::create(&h.url, "Home", "creator", &phrase().id()).unwrap()];
    for _ in 0..30 {
        let i = r.gen_range(0..zones.len());
        let Some((mine, m)) = zones[i].log.member_of(&zones[i].key.id()) else { continue };
        match r.gen_range(0..10) {
            0..=2 if zones.len() < 9 => {
                let kind = match r.gen_range(0..3) {
                    _ if m.role != Owner => Kind::Device,
                    0 => Kind::Device,
                    1 => Kind::Person(Viewer),
                    _ => Kind::Person(Member),
                };
                // Whoever was removed without knowing it can still try; nobody lets them in.
                let z = &mut zones[i];
                z.sync().await.unwrap();
                if z.log.member_of(&z.key.id()).is_some() && z.current().is_some() && Invite::new(z, kind, SOON).is_ok() {
                    let new = join(z, kind, "someone", &phrase()).await;
                    zones.push(new);
                }
            }
            3 | 4 if m.role == Owner => {
                let who = zones[i].log.state().members.into_keys().collect::<Vec<_>>().choose(&mut r).unwrap().clone();
                let _ = zones[i].promote(&who);
            }
            5 | 6 if m.role == Owner => {
                let who = zones[i].log.state().members.into_keys().collect::<Vec<_>>().choose(&mut r).unwrap().clone();
                if who != mine {
                    let _ = zones[i].remove(&who);
                }
            }
            7 if r.gen_bool(0.3) => {
                h.task.abort();
                h = host_at(&addr, Limits::default()).await;
            }
            _ => zones[i].sync().await.unwrap(),
        }
    }
    // Everyone is back.
    let mut rounds = 0;
    loop {
        for z in zones.iter_mut() {
            z.sync().await.unwrap();
        }
        rounds += 1;
        let creator = &zones[0];
        let st = creator.log.state();
        let here = st.devices();
        let key = creator.current().map(|c| c.0);
        let agree = zones.iter().filter(|z| here.contains(&z.key.id())).all(|z| z.log.state() == st && z.current().map(|c| c.0) == key);
        if key.is_some() && agree {
            let gone: Vec<&Zone> = zones.iter().filter(|z| !here.contains(&z.key.id())).collect();
            assert!(gone.iter().all(|z| z.current().map(|c| c.0) != key), "seed {seed}: someone removed has the key");
            return (here.len(), gone.len(), rounds);
        }
        assert!(rounds < 12, "seed {seed}: they don't come to agree");
    }
}

/// The code was about one device; sending another one's card afterwards doesn't work.
#[tokio::test]
async fn another_device_than_the_code_was_for() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", "Anna", &phrase().id()).unwrap();
    let mut invite = Invite::new(&anna, Kind::Person(Member), SOON).unwrap();
    let _bob = Join::start(&invite.link, "Bob", SOON).await.unwrap();
    invite.wait().await.unwrap();
    let thief = DeviceKey::generate();
    let (card, vouched) = Card::first(&anna.log.zone, &phrase().id(), &thief, "Bob").unwrap();
    let thiefs = Mailbox::new(&h.url, &invite_secret(&invite.link));
    thiefs.put(&serde_json::json!({ "t": "card", "card": card, "vouched": b64::encode(&vouched) })).await.unwrap();
    assert!(matches!(invite.confirm(&mut anna).await, Err(Error::Invalid("card"))));
    assert_eq!(anna.log.state().members.len(), 1);
}
