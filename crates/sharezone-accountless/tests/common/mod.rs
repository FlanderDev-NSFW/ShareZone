//! A real mailbox server and zones on it.
#![allow(dead_code)]

use std::time::Duration;

use sharezone_accountless::{
    join::{Invite, Join, Kind, Link},
    zone::{Me, Zone},
};
use sharezone_core::{EntryKind, EntryMeta};
use sharezone_crypto::DeviceKey;
use sharezone_proto::ZoneRole;
use sharezone_server::mailbox::{Limits, Server};
use tokio::task::JoinHandle;

pub const SOON: Duration = Duration::from_secs(20);

pub struct Host {
    pub url: String,
    pub server: Server,
    pub task: JoinHandle<()>,
}

pub async fn host_at(addr: &str, limits: Limits) -> Host {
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
    let old = server.clone();
    // A server whose program has ended doesn't go on answering on connections that were open.
    let ended = axum::middleware::from_fn(move |r: axum::extract::Request, next: axum::middleware::Next| {
        let old = old.clone();
        async move {
            if old.is_closed() {
                return axum::response::IntoResponse::into_response((axum::http::StatusCode::BAD_GATEWAY, [("connection", "close")]));
            }
            next.run(r).await
        }
    });
    let app = axum::Router::new().nest(sharezone_proto::mailbox::PREFIX, server.router()).layer(ended);
    Host { url, server, task: tokio::spawn(async move { axum::serve(l, app).await.unwrap() }) }
}

pub async fn host() -> Host {
    host_at("127.0.0.1:0", Limits::default()).await
}

/// The same name for the person and their device.
pub fn user(name: &str, phrase: &str) -> Me {
    Me { name: name.into(), device: name.into(), phrase: phrase.into() }
}

pub fn phrase() -> DeviceKey {
    DeviceKey::generate()
}

pub async fn join(by: &mut Zone, kind: Kind, name: &str, phrase: &DeviceKey) -> Zone {
    let mut invite = Invite::new(by, kind, SOON).unwrap();
    // As text, the way it's shown or sent.
    let link: Link = invite.link.to_string().parse().unwrap();
    let theirs = async {
        let mut j = Join::start(&link, &user(name, &phrase.id()), None, SOON).await.unwrap();
        let code = j.code().await.unwrap();
        (code, j.finish().await.unwrap().zone)
    };
    let ours = async {
        let (who, code) = invite.wait().await.unwrap();
        assert_eq!(who.name, name);
        invite.confirm(by, None).await.unwrap();
        code
    };
    let ((theirs, zone), ours) = tokio::join!(theirs, ours);
    assert_eq!(theirs, ours);
    assert_eq!(theirs.len(), 6);
    zone
}

pub async fn person(by: &mut Zone, role: ZoneRole, name: &str) -> Zone {
    join(by, Kind::Person(role), name, &phrase()).await
}

pub fn me(z: &Zone) -> String {
    z.log.member_of(&z.key.id()).unwrap().0
}

/// A listing for a file that doesn't exist.
pub fn file(name: &str) -> EntryMeta {
    EntryMeta { name: name.into(), size: 5, mime: "text/plain".into(), kind: EntryKind::Other, blake3: "ab".repeat(32), taken_at: None }
}
