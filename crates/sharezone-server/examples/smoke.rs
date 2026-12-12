//! Deployment smoke test against a THROWAWAY server instance (it redeems the setup invite!).
//! Exercises accounts, device approval, zone + keys, an entry, and a request whose Web Push
//! wake-up travels server → ntfy → (public push URL), which is read back and decrypted.
//!
//! Usage: sz-smoke <api base, e.g. http://127.0.0.1:62551/api/v1> <setup invite token> <public push base>

use std::time::{Duration, Instant};

use ed25519_dalek::{Signer, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use rand::RngCore;
use reqwest::Method;
use serde_json::{Value, json};
use sharezone_proto::{DeviceCertificate, RosterOp, ZoneRole, b64, roster_signing_bytes, session_signing_bytes};
use uuid::Uuid;

struct C {
    http: reqwest::Client,
    base: String,
}

impl C {
    async fn call(&self, m: Method, path: &str, token: Option<&str>, body: Option<Value>) -> anyhow::Result<Value> {
        let mut rb = self.http.request(m.clone(), format!("{}{path}", self.base));
        if let Some(t) = token {
            rb = rb.bearer_auth(t);
        }
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        let r = rb.send().await?;
        let s = r.status();
        let text = r.text().await?;
        anyhow::ensure!(s.is_success(), "{m} {path} -> {s}: {text}");
        Ok(if text.is_empty() { Value::Null } else { serde_json::from_str(&text)? })
    }
}

fn key() -> SigningKey {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    SigningKey::from_bytes(&b)
}

async fn login(c: &C, user: &str, pw: &str, k: &SigningKey, name: &str) -> anyhow::Result<(String, String)> {
    let id = hex::encode(k.verifying_key().to_bytes());
    let v = c
        .call(Method::POST, "/auth/login", None, Some(json!({"username": user, "password": pw, "device_id": id, "device_name": name, "platform": "linux"})))
        .await?;
    let nonce = b64::decode(v["nonce"].as_str().unwrap())?;
    let sig = k.sign(&session_signing_bytes(&nonce, &k.verifying_key().to_bytes()));
    let s = c
        .call(Method::POST, "/auth/session", None, Some(json!({"challenge_id": v["challenge_id"], "signature": b64::encode(&sig.to_bytes())})))
        .await?;
    Ok((s["token"].as_str().unwrap().to_string(), s["device_state"].as_str().unwrap().to_string()))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    anyhow::ensure!(args.len() == 4, "usage: sz-smoke <api base> <setup token> <public push base>");
    let (base, setup, push_base) = (&args[1], &args[2], args[3].trim_end_matches('/'));
    let c = C { http: reqwest::Client::builder().user_agent("sharezone-smoke/0.1").build()?, base: base.clone() };
    let t0 = Instant::now();
    let step = |s: &str| println!("[{:>6} ms] {s}", t0.elapsed().as_millis());

    let health = c.call(Method::GET, "/health", None, None).await?;
    step(&format!("health {health}"));

    let pw = format!("smoke-{}", hex::encode(rand::random::<[u8; 8]>()));
    let user = c.call(Method::POST, &format!("/invites/{setup}/redeem"), None, Some(json!({"username": "smoke", "password": pw}))).await?;
    let uid: Uuid = serde_json::from_value(user["user_id"].clone())?;
    step("setup invite redeemed");

    let ka = key();
    let a_id = hex::encode(ka.verifying_key().to_bytes());
    let (ta, sa) = login(&c, "smoke", &pw, &ka, "smoke-a").await?;
    anyhow::ensure!(sa == "active");
    let kb = key();
    let b_id = hex::encode(kb.verifying_key().to_bytes());
    let (tb, sb) = login(&c, "smoke", &pw, &kb, "smoke-b").await?;
    anyhow::ensure!(sb == "pending");
    let cert = DeviceCertificate { user_id: uid, device_id: b_id.clone(), name: "smoke-b".into(), created_at: 0 };
    c.call(
        Method::POST,
        &format!("/devices/{b_id}/approve"),
        Some(&ta),
        Some(json!({"cert": cert, "signer_device": a_id, "signature": b64::encode(&ka.sign(&cert.signing_bytes()).to_bytes())})),
    )
    .await?;
    step("device A active (TOFU), device B approved by A");

    let zone = Uuid::now_v7();
    let op = RosterOp::AddMember { user_id: uid, role: ZoneRole::Owner };
    let sig = ka.sign(&roster_signing_bytes(&zone, 0, "", &op));
    c.call(
        Method::POST,
        "/zones",
        Some(&ta),
        Some(json!({"id": zone, "name": "smoke", "genesis": {"seq": 0, "prev_hash": "", "op": op, "signer_device": a_id, "signature": b64::encode(&sig.to_bytes())}})),
    )
    .await?;
    let env = |d: &str| json!({"device_id": d, "envelope": b64::encode(&[1u8; 72])});
    c.call(Method::PUT, &format!("/zones/{zone}/keys"), Some(&ta), Some(json!({"epoch": 0, "envelopes": [env(&a_id), env(&b_id)]}))).await?;
    step("zone created, keys sealed for A and B");

    let ua = p256::SecretKey::random(&mut rand::rngs::OsRng);
    let auth: [u8; 16] = rand::random();
    let topic = format!("upsmoke{}", hex::encode(rand::random::<[u8; 6]>()));
    c.call(
        Method::PUT,
        "/devices/me/push",
        Some(&ta),
        Some(json!({"url": format!("{push_base}/{topic}?up=1"), "p256dh": b64::encode(ua.public_key().to_encoded_point(false).as_bytes()), "auth": b64::encode(&auth)})),
    )
    .await?;
    let entry = Uuid::now_v7();
    c.call(Method::POST, &format!("/zones/{zone}/entries"), Some(&ta), Some(json!({"entries": [{"id": entry, "epoch": 0, "meta_ct": b64::encode(b"smoke")}]}))).await?;
    step("A registered push endpoint and posted an entry");

    let sent = Instant::now();
    let req = c.call(Method::POST, "/requests", Some(&tb), Some(json!({"entry_id": entry}))).await?;
    let req_id = req["id"].as_str().unwrap().to_string();
    step("B requested the entry; waiting for the wake-up on the public push URL");

    let mut got = None;
    while sent.elapsed() < Duration::from_secs(10) && got.is_none() {
        let text = c.http.get(format!("{push_base}/{topic}/json?poll=1&since=all")).send().await?.error_for_status()?.text().await?;
        for line in text.lines().filter(|l| !l.is_empty()) {
            let m: Value = serde_json::from_str(line)?;
            if m["event"] == "message" {
                got = Some(m);
            }
        }
        if got.is_none() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let m = got.ok_or_else(|| anyhow::anyhow!("no push message arrived within 10 s"))?;
    let body = match m["encoding"].as_str() {
        Some("base64") => base64_std(m["message"].as_str().unwrap())?,
        _ => m["message"].as_str().unwrap().as_bytes().to_vec(),
    };
    let plain: Value = serde_json::from_slice(&sharezone_server::push::decrypt(&ua, &auth, &body))?;
    anyhow::ensure!(plain["id"] == json!(req_id), "push payload mismatch");
    step(&format!("wake-up received and decrypted after {} ms: {plain}", sent.elapsed().as_millis()));

    let acked = c.call(Method::POST, &format!("/requests/{req_id}/ack"), Some(&ta), None).await?;
    c.call(Method::POST, &format!("/requests/{req_id}/status"), Some(&tb), Some(json!({"status": "done"}))).await?;
    step(&format!("request acked ({}) and completed", acked["status"]));

    // Ensure no public topic other than up* is usable (ntfy ACL).
    let r = c.http.post(format!("{push_base}/smoke-not-allowed")).body("x").send().await?;
    anyhow::ensure!(r.status() == 403, "ntfy accepted a non-UnifiedPush topic: {}", r.status());
    step("ntfy ACL: non-up* topic rejected with 403");
    println!("SMOKE OK");
    Ok(())
}

fn base64_std(s: &str) -> anyhow::Result<Vec<u8>> {
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.decode(s)?)
}
