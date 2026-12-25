//! The setup in `deploy/` as a whole, with the web server in front and the real relay:
//! tools/test-setup.sh starts it and runs this.

use std::{path::Path, time::Duration};

use iroh::SecretKey;
use sharezone_accountless::{
    mailbox::check_server,
    transfer::{Config, Online, by_path, by_policy},
    zone::Zone,
};
use sharezone_core::{RequestPolicy::AlwaysAuto, net};
use sharezone_proto::ZoneRole::Member;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod common;
use common::*;

fn quiet(_: u64) {}

#[tokio::test]
#[ignore = "needs SZ_ENTRY=http://<address>/<code>"]
async fn the_whole_setup() {
    let entry = std::env::var("SZ_ENTRY").unwrap();
    let (url, code) = entry.rsplit_once('/').unwrap();
    check_server(&entry).await.unwrap();
    for wrong in [url.to_string(), format!("{url}/another-code-123")] {
        assert!(check_server(&wrong).await.is_err(), "{wrong}");
    }
    // What isn't for the public.
    let host = url.strip_prefix("http://").unwrap();
    let mut s = tokio::net::TcpStream::connect(host).await.unwrap();
    s.write_all(format!("GET /relay-allowed HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {code}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");

    // The relay asks for the code, too.
    for (c, works) in [(None, false), (Some("another-code-123"), false), (Some(code), true)] {
        let ep = net::bind(SecretKey::from_bytes(&rand::random()), Some(url), c, false, &[]).await.unwrap();
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), ep.online()).await.is_ok(), works, "{c:?}");
        ep.close().await;
    }

    // Two devices that only have the relay; news arrive right away.
    let dir = tempfile::tempdir().unwrap();
    let cfg = |d: &str| Config { relay_url: Some(url.into()), relay_code: Some(code.into()), relay_only: true, download_dir: dir.path().join(d), rules: by_policy(AlwaysAuto), disk: None, open: by_path() };
    let mut anna = Zone::create(&entry, "Home", &user("Anna", &phrase().id())).unwrap();
    let bob = person(&mut anna, Member, "Bob").await;
    let annas = anna.key.id();
    let ((anna, _a), (bob, _b)) = (Online::start(anna, cfg("a")).await.unwrap(), Online::start(bob, cfg("b")).await.unwrap());
    let _live = (anna.live(), bob.live());
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 + i / 911) as u8).collect();
    let file = dir.path().join("big.bin");
    std::fs::write(&file, &big).unwrap();
    let mut news = bob.changes();
    let e = anna.offer(Path::new(&file), Duration::from_secs(3600)).await.unwrap();
    anna.sync().await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while bob.files().is_empty() {
            news.changed().await.unwrap();
        }
    })
    .await
    .expect("hearing of the file");
    let got = bob.get(&annas, &e, &quiet).await.unwrap();
    assert!(std::fs::read(got).unwrap() == big);
}
