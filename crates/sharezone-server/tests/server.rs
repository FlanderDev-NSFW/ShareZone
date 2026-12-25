//! What the server answers besides mailboxes, which `sharezone-accountless` tests with real devices.

use sharezone_server::{Config, serve};

async fn start(codes: &str) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let cfg = Config { bind: addr, access: codes.parse().unwrap(), limits: Default::default() };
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

#[test]
fn codes() {
    let parse = |s: &str| s.parse::<sharezone_server::Access>();
    assert!(parse("").unwrap().0.is_empty() && parse(" , ").unwrap().0.is_empty());
    for bad in ["short", "has space in it", "slash/slash/slash", "{address}aaaaa", "ümläut-ümläut"] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert!(!format!("{:?}", parse("first-code-123").unwrap()).contains("first"));
}
