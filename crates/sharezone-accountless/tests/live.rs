//! News arrives by itself, and nobody keeps asking.

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use sharezone_accountless::{
    join::{Join, Kind},
    live::Live,
    mailbox::Mailbox,
    transfer::{by_path, by_policy, Config, Online},
    zone::Zone,
};
use sharezone_core::RequestPolicy::AlwaysAuto;
use sharezone_crypto::DeviceKey;
use sharezone_proto::{ZoneRole::Member, mailbox::{NEWS, WATCHING, Watch}};
use sharezone_server::mailbox::{Limits, Server};
use tempfile::TempDir;
use tokio_tungstenite::{connect_async, tungstenite::Message};

mod common;
use common::*;

struct Dev {
    on: Arc<Online>,
    _live: Live,
    dir: TempDir,
    id: String,
}

async fn live(zone: Zone) -> Dev {
    let dir = tempfile::tempdir().unwrap();
    let id = zone.key.id();
    let cfg = Config { relay_url: None, relay_code: None, relay_only: false, download_dir: dir.path().join("in"), rules: by_policy(AlwaysAuto), disk: None, open: by_path() };
    let (on, _asks) = Online::start(zone, cfg).await.unwrap();
    Dev { _live: on.live(), on, dir, id }
}

async fn offer(d: &Dev, name: &str) {
    let p = d.dir.path().join(name);
    std::fs::write(&p, name).unwrap();
    d.on.offer(Path::new(&p), Duration::from_secs(3600)).await.unwrap();
}

/// Only looks at what the device already knows.
async fn until(d: &Dev, what: &str, ok: impl Fn(&Dev) -> bool) -> Duration {
    let (start, mut changes) = (Instant::now(), d.on.changes());
    while !ok(d) {
        tokio::time::timeout(SOON, changes.changed()).await.unwrap_or_else(|_| panic!("{what}: never heard of it")).unwrap();
    }
    start.elapsed()
}

fn sees(name: &str) -> impl Fn(&Dev) -> bool + '_ {
    move |d| d.on.files().iter().any(|f| f.meta.name == name)
}

async fn zone_of(h: &Host, others: &[&str]) -> Vec<Dev> {
    let mut first = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut rest = vec![];
    for n in others {
        rest.push(person(&mut first, Member, n).await);
    }
    let mut all = vec![live(first).await];
    for z in rest {
        all.push(live(z).await);
    }
    all
}

#[tokio::test]
async fn news_arrives_by_itself() {
    let h = host().await;
    let devs = zone_of(&h, &["Bob", "Carla"]).await;
    let [anna, bob, carla] = &devs[..] else { panic!() };
    offer(anna, "one.txt").await;
    for d in [bob, carla] {
        let took = until(d, "a file", sees("one.txt")).await;
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
    // Carla is removed. There is a new key and mailbox, and Bob listens there without being told.
    let carla_id = carla.id.clone();
    anna.on.change(|z| {
        let who = z.log.member_of(&carla_id).unwrap().0;
        z.remove(&who)
    })
    .await
    .unwrap();
    offer(anna, "two.txt").await;
    until(bob, "a file after the removal", sees("two.txt")).await;
    offer(bob, "three.txt").await;
    until(anna, "a file from Bob", sees("three.txt")).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!sees("two.txt")(carla) && !sees("three.txt")(carla));
}

/// The server forgets everything. The devices notice, put it back once, and go on.
#[tokio::test]
async fn after_a_restart_of_the_server() {
    let h = host().await;
    let addr = h.url.trim_start_matches("http://").to_string();
    let devs = zone_of(&h, &["Bob", "Carla", "Dora", "Emil"]).await;
    for (i, d) in devs.iter().enumerate() {
        offer(d, &format!("{i}.txt")).await;
    }
    for d in &devs {
        until(d, "everyone's files", |d| d.on.files().len() == 5).await;
    }
    // Emil is away meanwhile; the others have to tell for him.
    let mut devs = devs;
    drop(devs.pop());
    h.server.close();
    h.task.abort();
    let h = host_at(&addr, Limits::default()).await;
    let start = Instant::now();
    while h.server.watched() == 0 || h.server.dump().iter().map(|(_, i)| i.len()).sum::<usize>() < 5 {
        assert!(start.elapsed() < SOON, "they don't come back");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    offer(&devs[0], "new.txt").await;
    for d in &devs[1..] {
        until(d, "a file after the restart", sees("new.txt")).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let n = h.server.dump().iter().map(|(_, i)| i.len()).sum::<usize>();
    println!("{n} items after the restart");
    assert!(n < 40, "{n} items: they all say everything");
    // Someone new finds it all, Emil's file as well.
    let mut invite = devs[0].on.invite(Kind::Person(Member), SOON).await.unwrap();
    let mut j = Join::start(&invite.link, &user("Fritz", &phrase().id()), None, SOON).await.unwrap();
    let (code, _) = tokio::join!(j.code(), invite.wait());
    code.unwrap();
    let (fritz, ok) = tokio::join!(j.finish(), devs[0].on.confirm(invite, None));
    ok.unwrap();
    let names = fritz.unwrap().zone.files().into_iter().map(|f| f.meta.name).collect::<BTreeSet<_>>();
    assert_eq!(names.into_iter().collect::<Vec<_>>(), ["0.txt", "1.txt", "2.txt", "3.txt", "4.txt", "new.txt"]);
}

/// Nothing happens, so nothing is asked.
#[tokio::test]
async fn silence() {
    let server = Server::new(Limits::default());
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let app = axum::Router::new().nest(sharezone_proto::mailbox::PREFIX, server.router()).layer(axum::middleware::from_fn(move |r: axum::extract::Request, next: axum::middleware::Next| {
        c.fetch_add(1, Ordering::SeqCst);
        next.run(r)
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let h = Host { url, server, task: tokio::spawn(async move { axum::serve(l, app).await.unwrap() }) };
    let devs = zone_of(&h, &["Bob", "Carla"]).await;
    offer(&devs[0], "a.txt").await;
    until(&devs[1], "a file", sees("a.txt")).await;
    let quiet = async || {
        // Until the last ones have looked.
        for _ in 0..40 {
            let before = count.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(1)).await;
            if count.load(Ordering::SeqCst) == before {
                return before;
            }
        }
        panic!("they never come to rest");
    };
    let before = quiet().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(count.load(Ordering::SeqCst), before);
    offer(&devs[1], "b.txt").await;
    let took = quiet().await - before;
    println!("{took} requests for one file and three devices");
    assert!(took < 60, "{took} requests");
    // Those who are gone are forgotten.
    assert!(h.server.watched() > 0);
    drop(devs);
    let start = Instant::now();
    while h.server.watched() > 0 {
        assert!(start.elapsed() < SOON);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn only_with_the_key_to_the_mailbox() {
    let h = host().await;
    let url = format!("{}/api/v2/live", h.url).replace("http", "ws");
    let (mine, other) = (Mailbox::new(&h.url, b"mine"), Mailbox::new(&h.url, b"other"));
    let ask = async |list: Vec<Watch>| {
        let (mut ws, _) = connect_async(&url).await.unwrap();
        ws.send(Message::text(serde_json::to_string(&list).unwrap())).await.unwrap();
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) if t.as_str() == WATCHING => return Some(ws),
                Some(Ok(Message::Ping(_))) => {}
                // The names of those that aren't empty.
                Some(Ok(Message::Text(_))) => {}
                _ => return None,
            }
        }
    };
    let forged = || Watch { signature: DeviceKey::generate().sign(b"x"), ..other.watch() };
    assert!(ask(vec![forged()]).await.is_none());
    assert!(ask(vec![mine.watch(), forged()]).await.is_none(), "one bad one spoils all");
    assert!(ask(vec![Watch { address: other.address(), ..mine.watch() }]).await.is_none());
    assert!(ask(vec![Watch { time: mine.watch().time - 3600, ..mine.watch() }]).await.is_none());
    assert!(ask((0..65).map(|_| mine.watch()).collect()).await.is_none());
    let start = Instant::now();
    while h.server.watched() > 0 {
        assert!(start.elapsed() < SOON);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut ws = ask(vec![mine.watch()]).await.expect("a good one");
    other.put(&"for others").await.unwrap();
    mine.put(&"for me").await.unwrap();
    let mut heard = vec![];
    while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_millis(500), ws.next()).await {
        heard.extend(m.is_text().then(|| m.to_text().unwrap().to_string()));
    }
    // And which mailbox it is.
    assert_eq!(heard, [format!(r#"{{"in":["{}"]}}"#, mine.address()), NEWS.into()]);
}
