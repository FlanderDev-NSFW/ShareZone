//! A server that asks for a code, and addresses where there's none at all.

use std::{sync::Arc, time::Duration};

use sharezone_accountless::{
    Error,
    hub::{Hub, PERSON_VALID, Stage},
    join::Kind,
    phrase,
};
use sharezone_core::Conditions;
use sharezone_proto::ZoneRole;
use sharezone_server::{Config, serve};

async fn device(name: &str) -> (Arc<Hub>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = Hub::open(Some(dir.path()), None, dir.path().join("received"), Arc::new(|| Box::pin(async { Conditions::default() }))).await.unwrap();
    hub.introduce(name, name, &phrase::new()).unwrap();
    (hub, dir)
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("waited too long for: {what}");
}

#[tokio::test]
async fn the_code_travels_with_the_link() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    let cfg = Config { bind: l.local_addr().unwrap(), access: "code-for-friends".parse().unwrap(), limits: Default::default(), ip_bytes: 0, client_ip: None };
    tokio::spawn(async move { serve(&cfg, l).await });
    let ((anna, _a), (bob, _b)) = (device("Anna").await, device("Bob").await);
    for wrong in [at.clone(), format!("{at}/code-for-nobody"), format!("{at}/")] {
        let e = anna.create(&wrong, "Home").await.unwrap_err();
        assert!(matches!(e, Error::WrongServer(why) if why.contains("access code")), "{wrong}: {e}");
    }
    assert!(anna.zones().is_empty());
    let home = anna.create(&format!("{at}/code-for-friends/"), "Home").await.unwrap();
    let i = anna.invite(home, Kind::Person(ZoneRole::Member), PERSON_VALID).await.unwrap();
    let link = anna.pairings()[0].link.clone();
    let j = bob.join(&link, None, None).await.unwrap();
    until("the code", || matches!(anna.pairings()[0].stage, Stage::Compare { .. })).await;
    anna.confirm_pairing(i);
    until("Bob being in", || bob.pairings().iter().any(|p| p.id == j && matches!(p.stage, Stage::Done(_)))).await;
    // Without anyone asking for it: the live connection works with the code, too.
    until("live news", || anna.zone(&home).unwrap().here.len() == 2 && bob.zone(&home).unwrap().here.len() == 2).await;
    anna.change_settings(&home, |s| s.name = "Sweet home".into()).await.unwrap();
    until("the new name", || bob.zone(&home).unwrap().settings.name == "Sweet home").await;
}

#[tokio::test]
async fn not_a_server_for_zones() {
    let (anna, _a) = device("Anna").await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    let other = tokio::spawn(async move { axum::serve(l, axum::Router::new().route("/", axum::routing::get(async || "hi"))).await });
    assert!(matches!(anna.create(&at, "Home").await.unwrap_err(), Error::WrongServer(why) if why.contains("too old")));
    other.abort();
    let _ = other.await;
    assert!(matches!(anna.create(&at, "Home").await.unwrap_err(), Error::Server(_)));
    assert!(anna.zones().is_empty());
}
