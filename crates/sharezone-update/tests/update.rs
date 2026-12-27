//! Tests against a small fake GitHub: serves a release JSON, SHA256SUMS and assets over HTTP.

use std::collections::HashMap;
use std::sync::Arc;

use sharezone_update::{Release, download_verified, is_newer, latest, parse_sums};
#[cfg(unix)]
use sharezone_update::{replace_program, rollback_program};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serve `routes` (path → body) on a random local port. Returns the base URL.
async fn serve(routes: HashMap<String, Vec<u8>>) -> String {
    let routes = Arc::new(routes);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let base2 = base.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let routes = routes.clone();
            let base = base2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, body) = match routes.get(&path) {
                    Some(b) => ("200 OK", b.clone()),
                    None => ("404 Not Found", b"no".to_vec()),
                };
                // Release JSON needs asset URLs that point back at this server.
                let body = String::from_utf8(body.clone()).map(|s| s.replace("BASE", &base)).map(String::into_bytes).unwrap_or(body);
                let head = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\ncontent-type: application/octet-stream\r\nconnection: close\r\n\r\n", body.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    base
}

fn release_json(tag: &str, assets: &[&str]) -> Vec<u8> {
    let assets: Vec<String> = assets
        .iter()
        .map(|n| format!(r#"{{"name":"{n}","browser_download_url":"BASE/dl/{n}"}}"#))
        .collect();
    format!(r#"{{"tag_name":"{tag}","assets":[{}]}}"#, assets.join(",")).into_bytes()
}

#[test]
fn sums_parse_both_formats() {
    let hex = "a".repeat(64);
    let sums = parse_sums(&format!("{hex}  ShareZone-0.5.0.apk\n{hex}  *sharezone-cli-0.5.0-linux-x86_64.tar.gz\nnot a line\n"));
    assert_eq!(sums.len(), 2);
    assert!(sums.contains_key("ShareZone-0.5.0.apk"));
    assert!(sums.contains_key("sharezone-cli-0.5.0-linux-x86_64.tar.gz"));
}

#[test]
fn versions_compare_as_semver() {
    assert!(is_newer("v0.10.0", "0.9.9").unwrap());
    assert!(!is_newer("0.5.0", "0.5.0").unwrap());
    assert!(!is_newer("0.4.2", "0.5.0").unwrap());
    assert!(is_newer("0.5.1", "0.5.0").unwrap());
}

#[tokio::test]
async fn newer_release_is_found_and_older_is_not() {
    let base = serve(HashMap::from([("/repos/o/r/releases/latest".to_string(), release_json("v0.6.0", &["a.tar.gz"]))])).await;
    let http = sharezone_update::client().unwrap();
    let found = latest(&http, &base, "o/r", "0.5.0").await.unwrap().expect("0.6.0 is newer");
    assert_eq!(found.tag, "v0.6.0");
    assert!(latest(&http, &base, "o/r", "0.6.0").await.unwrap().is_none(), "same version is not an update");
    assert!(latest(&http, &base, "o/r", "0.7.0").await.unwrap().is_none(), "older is not an update");
}

#[tokio::test]
async fn download_is_kept_only_when_it_matches_the_checksum() {
    let good = b"new program bytes".to_vec();
    let good_hash = hex::encode(Sha256::digest(&good));
    let bad_hash = "0".repeat(64);
    let sums_ok = format!("{good_hash}  prog.tar.gz\n").into_bytes();
    let sums_bad = format!("{bad_hash}  prog.tar.gz\n").into_bytes();

    let base = serve(HashMap::from([
        ("/repos/o/r/releases/latest".to_string(), release_json("v0.6.0", &["prog.tar.gz", "SHA256SUMS"])),
        ("/dl/prog.tar.gz".to_string(), good.clone()),
        ("/dl/SHA256SUMS".to_string(), sums_ok),
    ]))
    .await;
    let http = sharezone_update::client().unwrap();
    let release: Release = latest(&http, &base, "o/r", "0.5.0").await.unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = download_verified(&http, &release, "prog.tar.gz", dir.path()).await.unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), good);

    // Same asset, checksum that doesn't match: refused, and nothing is left behind.
    let base = serve(HashMap::from([
        ("/repos/o/r/releases/latest".to_string(), release_json("v0.6.0", &["prog.tar.gz", "SHA256SUMS"])),
        ("/dl/prog.tar.gz".to_string(), good),
        ("/dl/SHA256SUMS".to_string(), sums_bad),
    ]))
    .await;
    let release = latest(&http, &base, "o/r", "0.5.0").await.unwrap().unwrap();
    let dir2 = tempfile::tempdir().unwrap();
    assert!(download_verified(&http, &release, "prog.tar.gz", dir2.path()).await.is_err());
    assert!(!dir2.path().join("prog.tar.gz").exists(), "a mismatching download must not be kept");
}

#[cfg(unix)]
#[test]
fn replace_keeps_the_old_program_and_can_roll_back() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("bin/tool");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, b"old").unwrap();
    let new = dir.path().join("new-tool");
    std::fs::write(&new, b"new").unwrap();

    let prev = replace_program(&new, &target).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
    assert_eq!(std::fs::read(&prev).unwrap(), b"old");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
    assert!(!target.with_extension("new").exists(), "no half-written copy is left");

    assert!(rollback_program(&target).unwrap());
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    assert!(!rollback_program(&target).unwrap(), "nothing left to roll back to");
}
