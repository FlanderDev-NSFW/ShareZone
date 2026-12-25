//! What the server answers besides mailboxes, which `sharezone-accountless` tests with real devices.

use axum::http::HeaderName;
use sharezone_crypto::keys::DeviceKey;
use sharezone_proto::{b64, mailbox::{SIZES, now, request_bytes}};
use sharezone_server::{Config, serve};

async fn start(codes: &str) -> String {
    start_with(codes, 0, None).await
}

async fn start_with(codes: &str, ip_bytes: usize, client_ip: Option<&'static str>) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let cfg = Config { bind: addr, access: codes.parse().unwrap(), limits: Default::default(), ip_bytes, client_ip: client_ip.map(HeaderName::from_static) };
    tokio::spawn(async move { serve(&cfg, l).await.unwrap() });
    format!("http://{addr}")
}

async fn get(url: String) -> (u16, String) {
    let r = reqwest::get(url).await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test]
async fn open_to_everyone() {
    let s = start("").await;
    assert_eq!(get(format!("{s}/api/v2/hello")).await, (200, "ShareZone".into()));
    assert_eq!(get(format!("{s}/something/api/v2/hello")).await.0, 404);
    assert_eq!(get(format!("{s}/")).await.0, 404);
    let (status, health) = get(format!("{s}/health")).await;
    assert!(status == 200 && health.contains("\"ok\":true") && health.contains(env!("CARGO_PKG_VERSION")), "{health}");
    // Old apps get told, in the form they know.
    let (status, old) = get(format!("{s}/api/v1/zones")).await;
    assert!(status == 410 && old.contains("\"message\":\"") && old.contains("update"), "{old}");
}

#[tokio::test]
async fn only_with_a_code() {
    let s = start("first-code-123, second_code_456").await;
    for code in ["first-code-123", "second_code_456"] {
        assert_eq!(get(format!("{s}/{code}/api/v2/hello")).await.0, 200);
        // Unsigned, but it gets that far.
        assert_eq!(get(format!("{s}/{code}/api/v2/box/00")).await.0, 401);
    }
    for path in ["/api/v2/hello", "/api/v2/box/00", "/api/v2/live", "/wrong-code-123/api/v2/hello", "/first-code-12/api/v2/hello", "//api/v2/hello"] {
        assert_eq!(get(format!("{s}{path}")).await.0, 403, "{path}");
    }
    assert_eq!(get(format!("{s}/health")).await.0, 200);
}

#[tokio::test]
async fn the_relay_is_for_the_same_people() {
    let allowed = async |s: &str, code: Option<&str>| {
        let r = reqwest::Client::new().get(format!("{s}/relay-allowed"));
        code.map_or(r.try_clone().unwrap(), |c| r.bearer_auth(c)).send().await.unwrap().status().as_u16()
    };
    let s = start("first-code-123,second_code_456").await;
    assert_eq!((allowed(&s, Some("first-code-123")).await, allowed(&s, Some("second_code_456")).await), (204, 204));
    assert_eq!((allowed(&s, Some("first-code-12")).await, allowed(&s, Some("")).await, allowed(&s, None).await), (403, 403, 403));
    let open = start("").await;
    assert_eq!((allowed(&open, None).await, allowed(&open, Some("whatever")).await), (204, 204));
}

/// Leave something of the smallest size, as if from `ip`.
async fn leave(s: &str, ip: &str) -> u16 {
    let key = DeviceKey::generate();
    let (address, time) = (key.id(), now());
    let body: Vec<u8> = (0..SIZES[0]).map(|_| rand::random()).collect();
    let signature = b64::encode(&key.sign(&request_bytes("POST", &address, 0, time, &body)));
    let r = reqwest::Client::new().post(format!("{s}/api/v2/box/{address}")).header("x-time", time.to_string()).header("x-signature", signature);
    r.header("x-real-ip", ip).body(body).send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn one_address_cannot_fill_it_up() {
    let s = start_with("", SIZES[0] * 2, Some("x-real-ip")).await;
    assert_eq!((leave(&s, "203.0.113.5").await, leave(&s, "203.0.113.5").await, leave(&s, "203.0.113.5").await), (201, 201, 429));
    assert_eq!(leave(&s, "203.0.113.6").await, 201, "others can go on");
    for _ in 0..3 {
        assert_eq!(leave(&s, "172.20.0.7").await, 201, "from the server's own network");
    }
    // Without a header to believe, nobody can say to be someone else.
    let s = start_with("", SIZES[0] * 2, None).await;
    for _ in 0..3 {
        assert_eq!(leave(&s, "203.0.113.5").await, 201);
    }
}

#[tokio::test]
async fn too_many_requests() {
    let s = start_with("only-for-tests", 0, Some("x-real-ip")).await;
    let c = reqwest::Client::new();
    let from = async |ip: &str| c.get(format!("{s}/wrong-code-123/api/v2/hello")).header("x-real-ip", ip).send().await.unwrap().status().as_u16();
    let mut refused = false;
    for _ in 0..4000 {
        refused = from("2001:db8::1").await == 429;
        if refused {
            break;
        }
    }
    assert!(refused);
    assert_eq!(from("2001:db8:0:1::1").await, 429, "the same household");
    assert_eq!(from("2001:db8:1::1").await, 403);
}

#[test]
fn codes() {
    let parse = |s: &str| s.parse::<sharezone_server::Access>();
    assert!(parse("").unwrap().0.is_empty() && parse(" , ").unwrap().0.is_empty());
    for bad in ["short", "has space in it", "slash/slash/slash", "{address}aaaaa", "ümläut-ümläut"] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert!(!format!("{:?}", parse("first-code-123").unwrap()).contains("first"));
}
