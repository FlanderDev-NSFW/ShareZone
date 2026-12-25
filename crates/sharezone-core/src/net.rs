//! What every kind of transfer needs, whoever admits the other side: an iroh endpoint and its
//! address, framed control messages, and moving a file with resume and a check of the whole.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, PublicKey, RelayMap, RelayMode, RelayUrl, SecretKey,
    endpoint::{RecvStream, SendStream, presets},
};
use serde::{Serialize, de::DeserializeOwned};
use sharezone_proto::DeviceAddr;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::store::now_ms;

/// Progress is reported each time this much has moved.
const CHUNK: u64 = 256 * 1024;

/// Told how a transfer gets on; may end it.
pub trait Watch: Sync {
    fn moved(&self, done: u64);
    fn cancelled(&self) -> bool {
        false
    }
}

/// `relay`: `None` = direct connections only, for tests. `direct`: `false` = everything through
/// the relay, so that the other side doesn't learn this device's IP address. `code`: what the
/// relay wants to be told, if it's not for everyone.
pub async fn bind(key: SecretKey, relay: Option<&str>, code: Option<&str>, direct: bool, alpns: &[&[u8]]) -> Result<Endpoint, String> {
    let mode = match relay {
        Some(u) => {
            let url: RelayUrl = u.parse().map_err(|e| format!("relay url: {e}"))?;
            let map = RelayMap::from_iter([url]);
            RelayMode::Custom(match code {
                Some(c) => map.with_auth_token(c),
                None => map,
            })
        }
        None => RelayMode::Disabled,
    };
    let b = Endpoint::builder(presets::Minimal).secret_key(key).alpns(alpns.iter().map(|a| a.to_vec()).collect()).relay_mode(mode);
    let b = if direct { b } else { b.clear_ip_transports() };
    b.bind().await.map_err(|e| format!("starting the transfer endpoint: {e}"))
}

/// Where others can reach this endpoint. Without a relay, that includes the loopback address.
pub fn advertised(ep: &Endpoint, relay: Option<&str>) -> DeviceAddr {
    let a = ep.addr();
    let mut direct: Vec<String> = a.ip_addrs().filter(|s| !is_documentation(s)).map(|s| s.to_string()).collect();
    if relay.is_none() {
        for s in ep.bound_sockets() {
            let lo = if s.is_ipv4() { format!("127.0.0.1:{}", s.port()) } else { format!("[::1]:{}", s.port()) };
            if !direct.contains(&lo) {
                direct.push(lo);
            }
        }
    }
    DeviceAddr { relay_url: a.relay_urls().next().map(|u| u.to_string()).or_else(|| relay.map(Into::into)), direct_addrs: direct, updated_at: now_ms() }
}

pub async fn write_msg(s: &mut SendStream, m: &impl Serialize) -> Result<(), String> {
    let body = serde_json::to_vec(m).map_err(|e| e.to_string())?;
    s.write_all(&(body.len() as u32).to_be_bytes()).await.map_err(|e| format!("send: {e}"))?;
    s.write_all(&body).await.map_err(|e| format!("send: {e}"))
}

pub async fn read_msg_max<T: DeserializeOwned>(r: &mut RecvStream, max: u32) -> Result<T, String> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await.map_err(|e| format!("receive: {e}"))?;
    let len = u32::from_be_bytes(len);
    if len > max {
        return Err("oversized control message".into());
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).await.map_err(|e| format!("receive: {e}"))?;
    serde_json::from_slice(&body).map_err(|e| format!("bad control message: {e}"))
}

pub async fn timed<T>(d: Duration, what: &str, f: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::time::timeout(d, f).await.map_err(|_| format!("{what} timed out"))?
}

pub fn endpoint_addr(device: &str, a: &DeviceAddr) -> Result<EndpointAddr, String> {
    let bytes = sharezone_crypto::keys::device_id_bytes(device).map_err(|e| e.to_string())?;
    let pk = PublicKey::from_bytes(&bytes).map_err(|e| e.to_string())?;
    let mut addr = EndpointAddr::new(pk);
    if let Some(u) = &a.relay_url {
        if let Ok(u) = u.parse::<RelayUrl>() {
            addr = addr.with_relay_url(u);
        }
    }
    for d in &a.direct_addrs {
        if let Ok(s) = d.parse::<SocketAddr>() {
            addr = addr.with_ip_addr(s);
        }
    }
    if addr.is_empty() {
        return Err("the other device has no usable address".into());
    }
    Ok(addr)
}

/// VPN apps advertise documentation ranges (192.0.2.0/24, 2001:db8::/32); nobody can reach them.
fn is_documentation(s: &SocketAddr) -> bool {
    match s.ip() {
        std::net::IpAddr::V4(v) => v.octets()[..3] == [192, 0, 2] || v.octets()[..3] == [198, 51, 100] || v.octets()[..3] == [203, 0, 113],
        std::net::IpAddr::V6(v) => v.segments()[0] == 0x2001 && v.segments()[1] == 0x0db8,
    }
}

/// A plain file name from metadata another device wrote: no folders, no hidden or empty names.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base.chars().map(|c| if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    let trimmed = cleaned.trim().trim_start_matches('.').to_string();
    let name = if trimmed.is_empty() { "file".into() } else { trimmed };
    if cfg!(windows) { windows_name(name) } else { name }
}

/// Names that Windows can't store: it drops dots and spaces at the end, and `CON`, `NUL.txt`
/// and the like are devices.
fn windows_name(name: String) -> String {
    let name = name.trim_end_matches(['.', ' ']);
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"));
    if name.is_empty() {
        "file".into()
    } else if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT") {
        format!("_{name}")
    } else {
        name.into()
    }
}

/// Mark a received file as coming from elsewhere, as browsers do: Windows then warns before
/// it runs a program, and Office opens documents protected. Best effort (NTFS only).
fn mark_received(path: &Path) {
    if cfg!(windows) {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// `dir/name`, or `dir/stem (2).ext` and so on if taken.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .expect("some name is free")
}

/// How much of a file is here already from an earlier attempt.
pub async fn resume_at(partial: &Path, size: u64) -> u64 {
    let have = tokio::fs::metadata(partial).await.map(|m| m.len()).unwrap_or(0);
    if have > size {
        let _ = tokio::fs::remove_file(partial).await;
        return 0;
    }
    have
}

/// Receive a file from `offset` on into `partial`, then check all of it, resumed parts included.
/// If it isn't what was announced, it's deleted; if the connection breaks, it stays for later.
pub async fn receive(recv: &mut RecvStream, partial: &Path, offset: u64, size: u64, blake3: &str, watch: &impl Watch) -> Result<(), String> {
    let saving = |e: std::io::Error| format!("saving: {}", e.kind());
    let dir = partial.parent().expect("partial path has a parent");
    tokio::fs::create_dir_all(dir).await.map_err(|e| format!("download folder: {}", e.kind()))?;
    let mut f = tokio::fs::OpenOptions::new().create(true).append(true).open(partial).await.map_err(saving)?;
    let mut done = offset;
    let mut buf = vec![0u8; 64 * 1024];
    let mut reported = done;
    while done < size {
        if watch.cancelled() {
            return Err("cancelled".into());
        }
        let n = match tokio::time::timeout(Duration::from_secs(60), recv.read(&mut buf)).await {
            Err(_) => return Err("the connection stalled".into()),
            Ok(Err(e)) => return Err(format!("connection lost: {e}")),
            Ok(Ok(None)) => break,
            Ok(Ok(Some(n))) => n,
        };
        let n = n.min((size - done) as usize);
        f.write_all(&buf[..n]).await.map_err(saving)?;
        done += n as u64;
        if done - reported >= CHUNK || done == size {
            reported = done;
            watch.moved(done);
        }
    }
    f.flush().await.map_err(saving)?;
    f.sync_all().await.map_err(saving)?;
    drop(f);
    if done != size {
        return Err(format!("connection lost after {done} of {size} bytes"));
    }
    let path = partial.to_path_buf();
    let (hash, len) = tokio::task::spawn_blocking(move || {
        let f = std::fs::File::open(&path)?;
        sharezone_crypto::hash::blake3_reader(std::io::BufReader::new(f))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("checking: {}", e.kind()))?;
    if hex::encode(hash) != blake3.to_lowercase() || len != size {
        let _ = tokio::fs::remove_file(partial).await;
        return Err("the received file didn't match its listing and was discarded".into());
    }
    Ok(())
}

/// Move a checked file to `dir` under its name, or a similar one if that is taken.
pub async fn keep(partial: &Path, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let target = unique_path(dir, &safe_name(name));
    tokio::fs::rename(partial, &target).await.map_err(|e| format!("saving: {}", e.kind()))?;
    mark_received(&target);
    Ok(target)
}

/// Send a file of `len` bytes from `offset` on, and finish the stream. `strip_gps`: as it was
/// listed, without its GPS data (see [`crate::gps`]).
pub async fn send(send: &mut SendStream, mut f: tokio::fs::File, offset: u64, len: u64, strip_gps: bool, watch: &impl Watch) -> Result<(), String> {
    let mut done = offset;
    let mut reported = done;
    watch.moved(done);
    if strip_gps {
        // The published variant: the head with its GPS data removed, then the rest as is.
        let mut head = vec![0u8; crate::gps::HEAD.min(len as usize)];
        f.read_exact(&mut head).await.map_err(|e| format!("reading the file: {}", e.kind()))?;
        crate::gps::strip_jpeg_head(&mut head);
        if (done as usize) < head.len() {
            send.write_all(&head[done as usize..]).await.map_err(|e| format!("connection lost: {e}"))?;
            done = head.len() as u64;
        }
    }
    f.seek(std::io::SeekFrom::Start(done)).await.map_err(|e| e.kind().to_string())?;
    let mut buf = vec![0u8; 64 * 1024];
    while done < len {
        if watch.cancelled() {
            let _ = send.reset(1u32.into());
            return Err("cancelled".into());
        }
        let n = f.read(&mut buf).await.map_err(|e| format!("reading the file: {}", e.kind()))?;
        if n == 0 {
            return Err("the file got shorter while sending".into());
        }
        let n = n.min((len - done) as usize);
        send.write_all(&buf[..n]).await.map_err(|e| format!("connection lost: {e}"))?;
        done += n as u64;
        if done - reported >= CHUNK || done == len {
            reported = done;
            watch.moved(done);
        }
    }
    send.finish().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_other_devices_are_tamed() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("C:\\x\\a.jpg"), "a.jpg");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name(""), "file");
        assert_eq!(safe_name("a\nb?.png"), "a_b_.png");
    }

    #[test]
    fn names_windows_cannot_store() {
        let w = |n: &str| windows_name(n.into());
        assert_eq!(w("photo.jpg"), "photo.jpg");
        assert_eq!(w("report. ."), "report");
        assert_eq!(w("..."), "file");
        assert_eq!(w("con"), "_con");
        assert_eq!(w("NUL.tar.gz"), "_NUL.tar.gz");
        assert_eq!(w("com1 .txt"), "_com1 .txt");
        assert_eq!(w("COM10.txt"), "COM10.txt");
        assert_eq!(w("console.log"), "console.log");
    }

    #[test]
    fn taken_names_get_a_number() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(unique_path(d.path(), "a.jpg"), d.path().join("a.jpg"));
        std::fs::write(d.path().join("a.jpg"), b"x").unwrap();
        assert_eq!(unique_path(d.path(), "a.jpg"), d.path().join("a (2).jpg"));
        std::fs::write(d.path().join("README"), b"x").unwrap();
        assert_eq!(unique_path(d.path(), "README"), d.path().join("README (2)"));
    }

    #[test]
    fn documentation_ranges() {
        assert!(is_documentation(&"192.0.2.1:5".parse().unwrap()));
        assert!(is_documentation(&"[2001:db8::1]:5".parse().unwrap()));
        assert!(!is_documentation(&"10.1.2.3:5".parse().unwrap()));
    }
}
