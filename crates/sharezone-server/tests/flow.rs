//! End-to-end test of the M1 API against a real server on a random port:
//! bootstrap → accounts → devices → zones/roster → keys → entries → requests (+ Web Push) → events.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use axum::{Router, body::Bytes, extract::State as AxState, http::HeaderMap, routing::post};
use ed25519_dalek::{Signer, SigningKey};
use futures_util::StreamExt;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use reqwest::Method;
use serde_json::{Value, json};
use sharezone_proto::{DeviceCertificate, RosterOp, ZoneRole, b64, roster_signing_bytes, session_signing_bytes};
use sharezone_server::{AppState, Config, push, serve};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use uuid::Uuid;

struct Srv {
    base: String,
    http: reqwest::Client,
    dir: tempfile::TempDir,
    setup_file: PathBuf,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Srv {
    async fn start() -> Srv {
        Self::start_in(tempfile::tempdir().unwrap(), true).await
    }

    async fn start_in(dir: tempfile::TempDir, store_lists: bool) -> Srv {
        let setup_file = dir.path().join("setup-invite");
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            db_path: dir.path().join("sz.db"),
            push_rewrites: vec![],
            ack_timeout: Duration::from_millis(1500),
            setup_invite_file: Some(setup_file.clone()),
            store_lists,
        };
        let listener = TcpListener::bind(cfg.bind).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = AppState::new(cfg).unwrap();
        let task = tokio::spawn(serve(state, listener));
        for _ in 0..100 {
            if setup_file.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Srv { base: format!("http://{addr}/api/v1"), http: reqwest::Client::new(), dir, setup_file, task }
    }

    async fn call(&self, method: Method, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
        let mut rb = self.http.request(method, format!("{}{path}", self.base));
        if let Some(t) = token {
            rb = rb.bearer_auth(t);
        }
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        let resp = rb.send().await.unwrap();
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap();
        (status, if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::String(text)) })
    }

    async fn ok(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(method.clone(), path, Some(token), body).await;
        assert!((200..300).contains(&s), "{method} {path} -> {s} {v}");
        v
    }
}

struct Dev {
    key: SigningKey,
    id: String,
    token: String,
}

async fn login(srv: &Srv, user: &str, pw: &str, name: &str, key: Option<SigningKey>) -> (Dev, String) {
    let key = key.unwrap_or_else(|| SigningKey::generate(&mut rand::rngs::OsRng));
    let id = hex::encode(key.verifying_key().to_bytes());
    let (s, v) = srv
        .call(
            Method::POST,
            "/auth/login",
            None,
            Some(json!({ "username": user, "password": pw, "device_id": id, "device_name": name, "platform": "linux" })),
        )
        .await;
    assert_eq!(s, 200, "login {v}");
    let nonce = b64::decode(v["nonce"].as_str().unwrap()).unwrap();
    let sig = key.sign(&session_signing_bytes(&nonce, &key.verifying_key().to_bytes()));
    let (s, sv) = srv
        .call(
            Method::POST,
            "/auth/session",
            None,
            Some(json!({ "challenge_id": v["challenge_id"], "signature": b64::encode(&sig.to_bytes()) })),
        )
        .await;
    assert_eq!(s, 200, "session {sv}");
    let state = sv["device_state"].as_str().unwrap().to_string();
    (Dev { key, id, token: sv["token"].as_str().unwrap().to_string() }, state)
}

fn cert(signer: &Dev, user: Uuid, target: &str, name: &str) -> Value {
    let c = DeviceCertificate { user_id: user, device_id: target.into(), name: name.into(), created_at: 1 };
    let sig = signer.key.sign(&c.signing_bytes());
    json!({ "cert": c, "signer_device": signer.id, "signature": b64::encode(&sig.to_bytes()) })
}

fn roster_op(signer: &Dev, zone: Uuid, seq: u64, prev: &str, op: RosterOp) -> Value {
    let bytes = roster_signing_bytes(&zone, seq, prev, &op);
    let sig = signer.key.sign(&bytes);
    json!({ "seq": seq, "prev_hash": prev, "op": op, "signer_device": signer.id, "signature": b64::encode(&sig.to_bytes()) })
}

fn sha256_hex(b: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(b))
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws(srv: &Srv, token: &str, since: Option<i64>) -> Ws {
    let url = format!(
        "{}/events{}",
        srv.base.replace("http://", "ws://"),
        since.map(|s| format!("?since={s}")).unwrap_or_default()
    );
    let mut req = url.into_client_request().unwrap();
    req.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
    tokio_tungstenite::connect_async(req).await.unwrap().0
}

/// Read frames until one matches `pred`; returns it.
async fn wait_for(ws: &mut Ws, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let msg = tokio::time::timeout_at(deadline, ws.next()).await.unwrap_or_else(|_| panic!("timeout waiting for {what}"));
        let msg = msg.expect("stream ended").expect("ws error");
        if let Message::Text(t) = msg {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if pred(&v) {
                return v;
            }
        }
    }
}

fn is_event(v: &Value, kind: &str) -> bool {
    v["type"] == "event" && v["event"]["kind"] == kind
}

/// Minimal push service: records (path, content-encoding, body).
async fn mock_push() -> (String, mpsc::UnboundedReceiver<(String, String, Bytes)>) {
    let (tx, rx) = mpsc::unbounded_channel();
    async fn h(
        AxState(tx): AxState<mpsc::UnboundedSender<(String, String, Bytes)>>,
        uri: axum::http::Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> &'static str {
        let enc = headers.get("content-encoding").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let _ = tx.send((uri.to_string(), enc, body));
        "ok"
    }
    let app = Router::new().route("/{*rest}", post(h)).with_state(tx);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), rx)
}

#[tokio::test(flavor = "multi_thread")]
async fn full_flow() {
    let srv = Srv::start().await;
    let (s, h) = srv.call(Method::GET, "/health", None, None).await;
    assert_eq!((s, h["ok"].as_bool()), (200, Some(true)));

    // --- bootstrap admin
    let setup = std::fs::read_to_string(&srv.setup_file).unwrap().trim().to_string();
    let (s, _) = srv.call(Method::POST, &format!("/invites/{setup}/redeem"), None, Some(json!({"username":"alice","password":"short"}))).await;
    assert_eq!(s, 400, "short password rejected");
    let (s, v) = srv
        .call(Method::POST, &format!("/invites/{setup}/redeem"), None, Some(json!({"username":"alice","password":"alice-password-1"})))
        .await;
    assert_eq!(s, 201, "{v}");
    let alice_id: Uuid = serde_json::from_value(v["user_id"].clone()).unwrap();
    let (s, _) = srv
        .call(Method::POST, &format!("/invites/{setup}/redeem"), None, Some(json!({"username":"eve","password":"eve-password-12"})))
        .await;
    assert_eq!(s, 404, "setup invite is single use");

    // --- first device is trusted on first use, and anchors its own certificate
    let (a1, st) = login(&srv, "alice", "alice-password-1", "alice-laptop", None).await;
    assert_eq!(st, "active");
    let (s, _) = srv.call(Method::GET, "/me", Some("garbage"), None).await;
    assert_eq!(s, 401);
    srv.ok(Method::POST, &format!("/devices/{}/approve", a1.id), &a1.token, Some(cert(&a1, alice_id, &a1.id, "alice-laptop"))).await;
    let me = srv.ok(Method::GET, "/me", &a1.token, None).await;
    assert_eq!(me["user"]["role"], "admin");
    assert!(me["device"]["certificate"].is_object());

    // --- zone with signed genesis
    let zone = Uuid::now_v7();
    let genesis = roster_op(&a1, zone, 0, "", RosterOp::AddMember { user_id: alice_id, role: ZoneRole::Owner });
    let z = srv.ok(Method::POST, "/zones", &a1.token, Some(json!({"id": zone, "name": "Home", "genesis": genesis}))).await;
    assert_eq!(z["my_role"], "owner");
    let mut head_hash = sha256_hex(&roster_signing_bytes(&zone, 0, "", &RosterOp::AddMember { user_id: alice_id, role: ZoneRole::Owner }));

    // --- zone invite for bob → pending until an owner device signs AddMember
    let inv = srv
        .ok(Method::POST, "/invites", &a1.token, Some(json!({"role":"user","zone_id": zone, "zone_role":"member"})))
        .await;
    let (s, v) = srv
        .call(Method::POST, &format!("/invites/{}/redeem", inv["token"].as_str().unwrap()), None, Some(json!({"username":"bob","password":"bob-password-12"})))
        .await;
    assert_eq!(s, 201);
    let bob_id: Uuid = serde_json::from_value(v["user_id"].clone()).unwrap();
    let z = srv.ok(Method::GET, &format!("/zones/{zone}"), &a1.token, None).await;
    assert_eq!(z["pending_members"][0]["username"], "bob");

    let (b1, st) = login(&srv, "bob", "bob-password-12", "bob-phone", None).await;
    assert_eq!(st, "active");
    let (s, _) = srv.call(Method::GET, &format!("/zones/{zone}"), Some(&b1.token), None).await;
    assert_eq!(s, 404, "not a member yet");

    // bob's live stream: he must learn about the zone as soon as he is added
    let mut bob_ws = ws(&srv, &b1.token, None).await;
    wait_for(&mut bob_ws, "hello", |v| v["type"] == "hello").await;

    // bad signer (bob is not an owner) and wrong chain position are rejected
    let add_bob = RosterOp::AddMember { user_id: bob_id, role: ZoneRole::Member };
    let (s, _) = srv.call(Method::POST, &format!("/zones/{zone}/roster"), Some(&a1.token), Some(roster_op(&b1, zone, 1, &head_hash, add_bob.clone()))).await;
    assert_eq!(s, 403);
    let (s, _) = srv.call(Method::POST, &format!("/zones/{zone}/roster"), Some(&a1.token), Some(roster_op(&a1, zone, 1, "bogus", add_bob.clone()))).await;
    assert_eq!(s, 409);
    srv.ok(Method::POST, &format!("/zones/{zone}/roster"), &a1.token, Some(roster_op(&a1, zone, 1, &head_hash, add_bob.clone()))).await;
    head_hash = sha256_hex(&roster_signing_bytes(&zone, 1, &head_hash, &add_bob));
    wait_for(&mut bob_ws, "zone added", |v| is_event(v, "zone_updated") && v["event"]["payload"]["added"] == true).await;
    wait_for(&mut bob_ws, "roster changed", |v| is_event(v, "roster_changed")).await;
    let roster = srv.ok(Method::GET, &format!("/zones/{zone}/roster"), &b1.token, None).await;
    assert_eq!(roster.as_array().unwrap().len(), 2);

    // --- second alice device needs approval from the first
    let (a2, st) = login(&srv, "alice", "alice-password-1", "alice-phone", None).await;
    assert_eq!(st, "pending");
    let (s, _) = srv.call(Method::GET, "/zones", Some(&a2.token), None).await;
    assert_eq!(s, 403, "pending device is locked out");
    let (s, _) = srv.call(Method::POST, &format!("/devices/{}/approve", a2.id), Some(&a1.token), Some(cert(&a2, alice_id, &a2.id, "x"))).await;
    assert_eq!(s, 400, "cert must be signed by the caller");
    srv.ok(Method::POST, &format!("/devices/{}/approve", a2.id), &a1.token, Some(cert(&a1, alice_id, &a2.id, "alice-phone"))).await;
    srv.ok(Method::GET, "/zones", &a2.token, None).await;

    // --- zone keys (epoch 0)
    let env = |d: &Dev| json!({ "device_id": d.id, "envelope": b64::encode(&[7u8; 80]) });
    srv.ok(Method::PUT, &format!("/zones/{zone}/keys"), &a1.token, Some(json!({"epoch": 0, "envelopes": [env(&a1), env(&a2), env(&b1)]}))).await;
    let devs = srv.ok(Method::GET, &format!("/zones/{zone}/devices"), &b1.token, None).await;
    assert_eq!(devs.as_array().unwrap().len(), 3);
    assert!(devs.as_array().unwrap().iter().all(|d| d["has_current_key"] == true));
    let mine = srv.ok(Method::GET, &format!("/zones/{zone}/keys/mine"), &b1.token, None).await;
    assert_eq!(mine[0]["epoch"], 0);

    // --- entries
    let entry = Uuid::now_v7();
    let new_entry = json!({"entries": [{"id": entry, "epoch": 0, "meta_ct": b64::encode(b"ciphertext"), "thumb_ct": b64::encode(&[1u8; 100])}]});
    let r = srv.ok(Method::POST, &format!("/zones/{zone}/entries"), &a1.token, Some(new_entry.clone())).await;
    assert_eq!(r["accepted"], 1);
    let r = srv.ok(Method::POST, &format!("/zones/{zone}/entries"), &a1.token, Some(new_entry)).await;
    assert_eq!(r["accepted"], 0, "retries are idempotent");
    let ev = wait_for(&mut bob_ws, "entry added", |v| is_event(v, "entry_added")).await;
    assert_eq!(ev["event"]["payload"]["id"], json!(entry));
    let page = srv.ok(Method::GET, &format!("/zones/{zone}/entries?since=0"), &b1.token, None).await;
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    let cursor = page["next_cursor"].as_i64().unwrap();
    let (s, _) = srv
        .call(Method::POST, &format!("/zones/{zone}/entries"), Some(&a1.token), Some(json!({"entries": [{"id": Uuid::now_v7(), "epoch": 5, "meta_ct": "AA"}]})))
        .await;
    assert_eq!(s, 409, "stale epoch");

    // --- request: source (a1) gets an encrypted Web Push wake-up
    let (push_base, mut pushes) = mock_push().await;
    let ua = p256::SecretKey::random(&mut rand::rngs::OsRng);
    let auth_secret = [9u8; 16];
    srv.ok(
        Method::PUT,
        "/devices/me/push",
        &a1.token,
        Some(json!({
            "url": format!("{push_base}/upTESTTOPIC?up=1"),
            "p256dh": b64::encode(ua.public_key().to_encoded_point(false).as_bytes()),
            "auth": b64::encode(&auth_secret),
        })),
    )
    .await;
    srv.ok(Method::PUT, "/devices/me/addr", &b1.token, Some(json!({"relay_url": "https://relay.example", "direct_addrs": ["192.168.1.5:4242"]}))).await;
    let req = srv.ok(Method::POST, "/requests", &b1.token, Some(json!({"entry_id": entry}))).await;
    let req_id = req["id"].as_str().unwrap().to_string();
    assert_eq!(req["status"], "pending");
    let (path, enc, body) = tokio::time::timeout(Duration::from_secs(5), pushes.recv()).await.unwrap().unwrap();
    assert_eq!(path, "/upTESTTOPIC?up=1");
    assert_eq!(enc, "aes128gcm");
    let plain: Value = serde_json::from_slice(&push::decrypt(&ua, &auth_secret, &body)).unwrap();
    assert_eq!(plain["t"], "req");
    assert_eq!(plain["id"], json!(req_id));

    let (s, _) = srv.call(Method::POST, "/requests", Some(&b1.token), Some(json!({"entry_id": entry}))).await;
    assert_eq!(s, 409, "one active request per entry and device");
    let (s, _) = srv.call(Method::POST, &format!("/requests/{req_id}/ack"), Some(&b1.token), None).await;
    assert_eq!(s, 403, "only the source acks");
    let acked = srv.ok(Method::POST, &format!("/requests/{req_id}/ack"), &a1.token, None).await;
    assert_eq!(acked["status"], "acked");
    assert_eq!(acked["requester_addr"]["direct_addrs"][0], "192.168.1.5:4242");
    srv.ok(Method::POST, &format!("/requests/{req_id}/status"), &a1.token, Some(json!({"status": "transferring"}))).await;
    srv.ok(Method::POST, &format!("/requests/{req_id}/status"), &b1.token, Some(json!({"status": "done"}))).await;
    let (s, _) = srv.call(Method::POST, &format!("/requests/{req_id}/status"), Some(&b1.token), Some(json!({"status": "failed"}))).await;
    assert_eq!(s, 409, "final states are final");
    wait_for(&mut bob_ws, "request done", |v| is_event(v, "request_updated") && v["event"]["payload"]["status"] == "done").await;

    // --- unanswered request goes offline after the ack timeout (1.5 s here)
    let req2 = srv.ok(Method::POST, "/requests", &b1.token, Some(json!({"entry_id": entry}))).await;
    let req2_id = req2["id"].as_str().unwrap().to_string();
    let ev = wait_for(&mut bob_ws, "offline", |v| is_event(v, "request_updated") && v["event"]["payload"]["status"] == "offline").await;
    assert_eq!(ev["event"]["payload"]["id"], json!(req2_id));

    // --- replay from a cursor
    let mut replay = ws(&srv, &b1.token, Some(0)).await;
    wait_for(&mut replay, "hello", |v| v["type"] == "hello").await;
    wait_for(&mut replay, "replayed entry", |v| is_event(v, "entry_added")).await;

    // --- propagated delete leaves a tombstone
    srv.ok(Method::DELETE, &format!("/zones/{zone}/entries/{entry}"), &a1.token, None).await;
    let page = srv.ok(Method::GET, &format!("/zones/{zone}/entries?since={cursor}"), &b1.token, None).await;
    assert_eq!(page["entries"][0]["deleted"], true);
    wait_for(&mut bob_ws, "entry deleted", |v| is_event(v, "entry_deleted")).await;

    // --- revoking a device kills its session; zone members are told to rotate
    srv.ok(Method::POST, &format!("/devices/{}/revoke", a2.id), &a1.token, None).await;
    let (s, _) = srv.call(Method::GET, "/me", Some(&a2.token), None).await;
    assert_eq!(s, 401);
    wait_for(&mut bob_ws, "rotate hint", |v| is_event(v, "device_changed") && v["event"]["payload"]["rotate"] == true).await;
    // rotation to epoch 1 (must include the rotating device)
    srv.ok(Method::PUT, &format!("/zones/{zone}/keys"), &a1.token, Some(json!({"epoch": 1, "envelopes": [env(&a1), env(&b1)]}))).await;
    let z = srv.ok(Method::GET, &format!("/zones/{zone}"), &b1.token, None).await;
    assert_eq!(z["current_epoch"], 1);

    // --- removing bob: he loses access and is told so
    let rm = RosterOp::RemoveMember { user_id: bob_id };
    srv.ok(Method::POST, &format!("/zones/{zone}/roster"), &a1.token, Some(roster_op(&a1, zone, 2, &head_hash, rm))).await;
    wait_for(&mut bob_ws, "removed", |v| is_event(v, "zone_updated") && v["event"]["payload"]["removed"] == true).await;
    let (s, _) = srv.call(Method::GET, &format!("/zones/{zone}/entries"), Some(&b1.token), None).await;
    assert_eq!(s, 404);

    // --- admin: non-admins can't list users; disabling ends sessions
    let (s, _) = srv.call(Method::GET, "/admin/users", Some(&b1.token), None).await;
    assert_eq!(s, 403);
    let users = srv.ok(Method::GET, "/admin/users", &a1.token, None).await;
    assert_eq!(users.as_array().unwrap().len(), 2);
    srv.ok(Method::PATCH, &format!("/admin/users/{bob_id}"), &a1.token, Some(json!({"disabled": true}))).await;
    let (s, _) = srv.call(Method::GET, "/me", Some(&b1.token), None).await;
    assert_eq!(s, 401);
    // a device key can't be moved to another account
    let (s, _) = srv
        .call(
            Method::POST,
            "/auth/login",
            None,
            Some(json!({"username":"alice","password":"alice-password-1","device_id": b1.id,"device_name":"x","platform":"linux"})),
        )
        .await;
    assert_eq!(s, 409);
    let _ = bob_ws.close(None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn login_throttling() {
    let srv = Srv::start().await;
    let id = hex::encode(SigningKey::generate(&mut rand::rngs::OsRng).verifying_key().to_bytes());
    let body = json!({"username":"nobody","password":"wrong-password","device_id": id,"device_name":"x","platform":"linux"});
    for _ in 0..10 {
        let (s, _) = srv.call(Method::POST, "/auth/login", None, Some(body.clone())).await;
        assert_eq!(s, 401);
    }
    let (s, _) = srv.call(Method::POST, "/auth/login", None, Some(body)).await;
    assert_eq!(s, 429);
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_keeps_data_and_rotates_setup_invite() {
    let dir = tempfile::tempdir().unwrap();
    let mk = || Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        db_path: dir.path().join("sz.db"),
        push_rewrites: vec![],
        ack_timeout: Duration::from_secs(15),
        setup_invite_file: None,
        store_lists: true,
    };
    let s1 = AppState::new(mk()).unwrap();
    let t1 = sharezone_server::bootstrap(&s1).await.unwrap().unwrap();
    drop(s1);
    let s2 = AppState::new(mk()).unwrap(); // re-opens, migrations are idempotent
    let t2 = sharezone_server::bootstrap(&s2).await.unwrap().unwrap();
    assert_ne!(t1, t2, "unredeemed setup invite is replaced on restart");
}

/// Everything the server has on disk.
fn on_disk(dir: &std::path::Path) -> Vec<u8> {
    std::fs::read_dir(dir).unwrap().flat_map(|f| std::fs::read(f.unwrap().path()).unwrap()).collect()
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_only_passes_on() {
    // A server that stored lists so far, with an entry and a request.
    let srv = Srv::start().await;
    let setup = std::fs::read_to_string(&srv.setup_file).unwrap().trim().to_string();
    let (_, v) = srv.call(Method::POST, &format!("/invites/{setup}/redeem"), None, Some(json!({"username":"alice","password":"alice-password-1"}))).await;
    let alice: Uuid = serde_json::from_value(v["user_id"].clone()).unwrap();
    let (phone, _) = login(&srv, "alice", "alice-password-1", "phone", None).await;
    srv.ok(Method::POST, &format!("/devices/{}/approve", phone.id), &phone.token, Some(cert(&phone, alice, &phone.id, "phone"))).await;
    let (pc, _) = login(&srv, "alice", "alice-password-1", "pc", None).await;
    srv.ok(Method::POST, &format!("/devices/{}/approve", pc.id), &phone.token, Some(cert(&phone, alice, &pc.id, "pc"))).await;
    let zone = Uuid::now_v7();
    let genesis = roster_op(&phone, zone, 0, "", RosterOp::AddMember { user_id: alice, role: ZoneRole::Owner });
    srv.ok(Method::POST, "/zones", &phone.token, Some(json!({"id": zone, "name": "Home", "genesis": genesis}))).await;
    let (secret, entry) = (b"the-encrypted-details".to_vec(), Uuid::now_v7());
    let new = json!({"entries": [{"id": entry, "epoch": 0, "meta_ct": b64::encode(&secret), "thumb_ct": b64::encode(&secret)}]});
    srv.ok(Method::POST, &format!("/zones/{zone}/entries"), &phone.token, Some(new.clone())).await;
    srv.ok(Method::PUT, "/devices/me/addr", &pc.token, Some(json!({"relay_url": null, "direct_addrs": ["203.0.113.77:4242"]}))).await;
    srv.ok(Method::POST, "/requests", &pc.token, Some(json!({"entry_id": entry}))).await;
    let z = srv.ok(Method::GET, &format!("/zones/{zone}"), &pc.token, None).await;
    assert_eq!(z["lists_on_devices"], false);
    let disk = on_disk(srv.dir.path());
    assert!(has(&disk, &secret) && has(&disk, entry.to_string().as_bytes()) && has(&disk, b"203.0.113.77"));

    // Restarted with SZ_LISTS=devices: nothing about files is left, the accounts are.
    srv.task.abort();
    let _ = srv.task.await;
    let srv = Srv::start_in(srv.dir, false).await;
    let disk = on_disk(srv.dir.path());
    assert!(!has(&disk, &secret) && !has(&disk, entry.to_string().as_bytes()) && !has(&disk, b"203.0.113.77"));
    let z = srv.ok(Method::GET, &format!("/zones/{zone}"), &pc.token, None).await;
    assert_eq!((&z["lists_on_devices"], &z["settings"]["name"]), (&json!(true), &json!("Home")));
    // Apps that don't know about this are told why nothing arrives.
    let (s, e) = srv.call(Method::POST, &format!("/zones/{zone}/entries"), Some(&phone.token), Some(new)).await;
    assert_eq!(s, 409);
    assert!(e["error"].as_str().unwrap().contains("update ShareZone"), "{e}");
    let page = srv.ok(Method::GET, &format!("/zones/{zone}/entries?since=0"), &pc.token, None).await;
    assert_eq!(page["entries"], json!([]));

    // A request names the source, since the server can't look it up.
    let (s, _) = srv.call(Method::POST, "/requests", Some(&pc.token), Some(json!({"entry_id": entry}))).await;
    assert_eq!(s, 404);
    let stranger = "ab".repeat(32);
    let (s, _) = srv.call(Method::POST, "/requests", Some(&pc.token), Some(json!({"entry_id": entry, "listed": {"zone_id": zone, "source_device": stranger}}))).await;
    assert_eq!(s, 409, "not a device of the zone");
    let mut pc_ws = ws(&srv, &pc.token, Some(0)).await;
    wait_for(&mut pc_ws, "hello", |v| v["type"] == "hello").await;
    srv.ok(Method::PUT, "/devices/me/addr", &pc.token, Some(json!({"relay_url": null, "direct_addrs": ["203.0.113.78:4242"]}))).await;
    let r = srv.ok(Method::POST, "/requests", &pc.token, Some(json!({"entry_id": entry, "listed": {"zone_id": zone, "source_device": phone.id}}))).await;
    let id = r["id"].as_str().unwrap().to_string();
    let ev = wait_for(&mut pc_ws, "the request", |v| is_event(v, "request_incoming")).await;
    assert_eq!((&ev["event"]["cursor"], &ev["event"]["payload"]["id"]), (&json!(0), &json!(id)), "only passed on");
    let acked = srv.ok(Method::POST, &format!("/requests/{id}/ack"), &phone.token, None).await;
    assert_eq!(acked["requester_addr"]["direct_addrs"][0], "203.0.113.78:4242");
    wait_for(&mut pc_ws, "the ack", |v| is_event(v, "request_updated") && v["event"]["payload"]["status"] == "acked").await;
    // Events about devices and members are still kept for those who are offline.
    let (tablet, _) = login(&srv, "alice", "alice-password-1", "tablet", None).await;
    let ev = wait_for(&mut pc_ws, "the new device", |v| is_event(v, "device_changed")).await;
    assert!(ev["event"]["cursor"].as_i64().unwrap() > 0);
    let (s, _) = srv.call(Method::PUT, &format!("/zones/{zone}/waiting"), Some(&tablet.token), Some(json!({"devices": []}))).await;
    assert_eq!(s, 403, "not approved");

    // The phone has news for the PC, which is offline: it is woken when the PC comes back.
    let devices = srv.ok(Method::GET, &format!("/zones/{zone}/devices"), &phone.token, None).await;
    let online = |d: &Value| d.as_array().unwrap().iter().map(|d| (d["device"]["name"].as_str().unwrap().to_string(), d["online"] == true)).collect::<Vec<_>>();
    assert_eq!(online(&devices), [("phone".to_string(), false), ("pc".to_string(), true)]);
    let (push_base, mut pushes) = mock_push().await;
    let ua = p256::SecretKey::random(&mut rand::rngs::OsRng);
    let auth_secret = [9u8; 16];
    let endpoint = json!({"url": format!("{push_base}/upPHONE"), "p256dh": b64::encode(ua.public_key().to_encoded_point(false).as_bytes()), "auth": b64::encode(&auth_secret)});
    srv.ok(Method::PUT, "/devices/me/push", &phone.token, Some(endpoint)).await;
    let waiting = json!({"devices": [pc.id]});
    let w = srv.ok(Method::PUT, &format!("/zones/{zone}/waiting"), &phone.token, Some(waiting.clone())).await;
    assert_eq!(w["online"], json!([pc.id]), "it is there right now");
    pc_ws.close(None).await.unwrap();
    drop(pc_ws);
    for _ in 0..100 {
        let d = srv.ok(Method::GET, &format!("/zones/{zone}/devices"), &phone.token, None).await;
        if online(&d).iter().all(|(_, on)| !on) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let w = srv.ok(Method::PUT, &format!("/zones/{zone}/waiting"), &phone.token, Some(waiting)).await;
    assert_eq!(w["online"], json!([]));
    assert!(tokio::time::timeout(Duration::from_millis(300), pushes.recv()).await.is_err(), "not before");
    // The tablet has no address yet: too early for the phone to try it.
    srv.ok(Method::POST, &format!("/devices/{}/approve", tablet.id), &phone.token, Some(cert(&phone, alice, &tablet.id, "tablet"))).await;
    srv.ok(Method::PUT, &format!("/zones/{zone}/waiting"), &phone.token, Some(json!({"devices": [pc.id, tablet.id]}))).await;
    let mut tablet_ws = ws(&srv, &tablet.token, None).await;
    wait_for(&mut tablet_ws, "hello", |v| v["type"] == "hello").await;
    assert!(tokio::time::timeout(Duration::from_millis(300), pushes.recv()).await.is_err(), "no address yet");
    srv.ok(Method::PUT, "/devices/me/addr", &tablet.token, Some(json!({"relay_url": null, "direct_addrs": ["203.0.113.78:1"]}))).await;
    let (_, _, body) = tokio::time::timeout(Duration::from_secs(5), pushes.recv()).await.unwrap().unwrap();
    let plain: Value = serde_json::from_slice(&push::decrypt(&ua, &auth_secret, &body)).unwrap();
    assert_eq!(plain, json!({"t": "list", "id": zone}));
    let _pc_ws = ws(&srv, &pc.token, None).await;
    assert!(tokio::time::timeout(Duration::from_millis(300), pushes.recv()).await.is_err(), "not again right after");

    let disk = on_disk(srv.dir.path());
    for trace in [entry.to_string(), id, "203.0.113.78".into(), "request_incoming".into(), "request_updated".into()] {
        assert!(!has(&disk, trace.as_bytes()), "{trace} was written to disk");
    }
}
