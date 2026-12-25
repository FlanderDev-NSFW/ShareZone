//! Previews: from whoever has them, but only what the listing says.

use std::{path::Path, sync::Arc, time::Duration};

use iroh::SecretKey;
use sharezone_accountless::{
    disk::Disk,
    transfer::{by_path, by_policy, Config, MAX_PREVIEW, Online},
    zone::Zone,
};
use sharezone_core::{
    RequestPolicy::AlwaysAsk,
    net::{self, advertised, read_msg_max, write_msg},
    store::now_ms,
};
use sharezone_crypto::hash;
use sharezone_proto::{EntryId, ZoneRole::Member, b64};
use tempfile::TempDir;

mod common;
use common::*;

const DAY: Duration = Duration::from_secs(86400);

struct Dev {
    on: Arc<Online>,
    disk: Arc<Disk>,
    dir: TempDir,
}

/// They'd have to ask for files, but not for previews.
async fn online(z: Zone) -> Dev {
    let (dir, disk) = (tempfile::tempdir().unwrap(), Arc::new(Disk::open(None, None).unwrap()));
    let cfg = Config { relay_url: None, relay_code: None, relay_only: false, download_dir: dir.path().join("in"), rules: by_policy(AlwaysAsk), disk: Some(disk.clone()), open: by_path() };
    let on = Online::start(z, cfg).await.unwrap().0;
    on.sync().await.unwrap();
    Dev { on, disk, dir }
}

async fn offer(d: &Dev, name: &str, preview: Vec<u8>) -> (EntryId, Option<String>) {
    let p = d.dir.path().join(name);
    std::fs::write(&p, name).unwrap();
    let e = d.on.offer_with_preview(Path::new(&p), DAY, Some(preview)).await.unwrap();
    (e, d.on.files().into_iter().find(|f| f.entry == e).unwrap().preview)
}

fn hex(data: &[u8]) -> String {
    hex::encode(hash::blake3(data))
}

#[tokio::test]
async fn others_hand_them_on() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let bob = person(&mut anna, Member, "Bob").await;
    let carla = person(&mut anna, Member, "Carla").await;
    let zone = anna.log.zone;
    let (anna, bob) = (online(anna).await, online(bob).await);
    let (a, pa) = offer(&anna, "a.jpg", b"picture a".to_vec()).await;
    let (_, pb) = offer(&anna, "b.jpg", b"picture b".to_vec()).await;
    let (_, none) = offer(&anna, "huge.jpg", vec![1; MAX_PREVIEW + 1]).await;
    let (pa, pb) = (pa.unwrap(), pb.unwrap());
    assert_eq!((pa.as_str(), none), (hex(b"picture a").as_str(), None));
    bob.on.sync().await.unwrap();
    // Something Anna has, but doesn't share in this zone.
    let secret = hex(b"something else");
    anna.disk.add_preview(&zone, &secret, b"something else", true).unwrap();
    let mut got = bob.on.fetch_previews(&[pa.clone(), pb.clone(), secret.clone()]).await;
    got.sort();
    let mut both = vec![pa.clone(), pb.clone()];
    both.sort();
    assert_eq!(got, both);
    assert_eq!(bob.on.preview(&pa).unwrap(), b"picture a");
    assert!(bob.on.preview(&secret).is_none());
    // Not again.
    assert!(bob.on.fetch_previews(std::slice::from_ref(&pa)).await.is_empty());
    // Anna goes, Carla comes: she gets them from Bob.
    anna.on.clone().stop().await;
    let carla = online(carla).await;
    assert_eq!(carla.on.fetch_previews(&[pa.clone(), pb.clone()]).await.len(), 2);
    // No longer shared: gone everywhere, and nobody gives it to anyone.
    let anna = Dev { on: Online::start(anna.disk.load(&zone).unwrap(), Config { relay_url: None, relay_code: None, relay_only: false, download_dir: anna.dir.path().join("in"), rules: by_policy(AlwaysAsk), disk: Some(anna.disk.clone()), open: by_path() }).await.unwrap().0, ..anna };
    assert_eq!(anna.on.preview(&pa).unwrap(), b"picture a");
    anna.on.withdraw(&a).await.unwrap();
    for d in [&bob, &carla] {
        d.on.sync().await.unwrap();
    }
    for d in [&anna, &bob, &carla] {
        assert!(d.on.preview(&pa).is_none() && d.on.preview(&pb).is_some());
    }
    assert!(bob.on.fetch_previews(&[pa]).await.is_empty());
}

#[tokio::test]
async fn very_many() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let bob = person(&mut anna, Member, "Bob").await;
    let pictures: Vec<Vec<u8>> = (0..250u32).map(|i| [i.to_be_bytes().to_vec(), vec![i as u8; 20_000]].concat()).collect();
    for p in &pictures {
        anna.share_with_preview(file("x.jpg"), now_ms() + 3_600_000, Some(hash::blake3(p))).unwrap();
    }
    let zone = anna.log.zone;
    let anna = online(anna).await;
    for p in &pictures {
        anna.disk.add_preview(&zone, &hex(p), p, true).unwrap();
    }
    let bob = online(bob).await;
    let all: Vec<String> = pictures.iter().map(|p| hex(p)).collect();
    assert_eq!(bob.on.fetch_previews(&all).await.len(), 250);
    assert_eq!(bob.on.preview(&all[249]).unwrap(), pictures[249]);
}

/// Bob says to have Anna's preview and sends something else.
#[tokio::test]
async fn a_swapped_picture() {
    let h = host().await;
    let mut anna = Zone::create(&h.url, "Home", &user("Anna", &phrase().id())).unwrap();
    let mut bob = person(&mut anna, Member, "Bob").await;
    let carla = person(&mut anna, Member, "Carla").await;
    let anna = online(anna).await;
    let (_, p) = offer(&anna, "a.jpg", b"picture a".to_vec()).await;
    let p = p.unwrap();
    anna.on.stop().await;
    let ep = net::bind(SecretKey::from_bytes(&rand::random()), None, None, true, &[b"sharezone/file/2"]).await.unwrap();
    bob.set_presence(Some((hex::encode(ep.id().as_bytes()), advertised(&ep, None))));
    bob.sync().await.unwrap();
    let hash = p.clone();
    let asked = Arc::new(tokio::sync::Notify::new());
    let heard = asked.clone();
    tokio::spawn(async move {
        let conn = ep.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let _: serde_json::Value = read_msg_max(&mut recv, 9999).await.unwrap();
        write_msg(&mut send, &serde_json::json!({ "t": "preview", "hash": hash, "data": b64::encode(b"another") })).await.unwrap();
        write_msg(&mut send, &serde_json::json!({ "t": "end" })).await.unwrap();
        heard.notify_one();
        conn.closed().await;
    });
    let carla = online(carla).await;
    assert!(carla.on.fetch_previews(std::slice::from_ref(&p)).await.is_empty());
    tokio::time::timeout(SOON, asked.notified()).await.expect("Bob was asked");
    assert!(carla.on.preview(&p).is_none());
}
