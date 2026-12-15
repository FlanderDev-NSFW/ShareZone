//! Linux: a Unix socket for the single instance, XDG autostart, freedesktop notifications, the
//! Secret Service, NetworkManager, logind.

use std::collections::HashMap;
use std::fs::Metadata;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_lite::StreamExt;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::{APP_ID, Request};

/// What keeps the key that wraps the device key, in the middle of a sentence.
pub const KEY_STORE: &str = "the keyring";

/// Become the one running instance, or hand `req` to the one that runs and return `None`.
/// The listener's requests arrive on `on_request`, from a background thread.
pub fn single_instance(socket: &Path, req: &Request, on_request: impl Fn(Request) + Send + 'static) -> std::io::Result<Option<InstanceGuard>> {
    if let Ok(mut s) = UnixStream::connect(socket) {
        s.write_all(req.encode().as_bytes())?;
        return Ok(None);
    }
    // Nobody answers: a stale socket from a crash.
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    std::thread::Builder::new().name("instance".into()).spawn(move || {
        for s in listener.incoming().flatten() {
            let lines: Vec<String> = BufReader::new(s).lines().map_while(Result::ok).take(10_000).collect();
            if let Some(r) = Request::decode(lines) {
                on_request(r);
            }
        }
    })?;
    Ok(Some(InstanceGuard(socket.to_path_buf())))
}

/// Removes the socket on exit.
pub struct InstanceGuard(PathBuf);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Let the next process become the running instance while this one is still shutting down.
pub fn release_instance(socket: &Path) {
    let _ = std::fs::remove_file(socket);
}

fn autostart_file() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("autostart/dev.sharezone.ShareZone.desktop"))
}

/// Start in the tray at login (XDG autostart).
pub fn set_autostart(on: bool) -> std::io::Result<()> {
    let Some(f) = autostart_file() else { return Ok(()) };
    if !on {
        return match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(f.parent().expect("has parent"))?;
    std::fs::write(
        &f,
        format!(
            "[Desktop Entry]\nType=Application\nName=ShareZone\nComment=Share new photos and files with your zones\nExec=\"{}\" --background\nIcon=dev.sharezone.ShareZone\nTerminal=false\nX-GNOME-Autostart-enabled=true\nX-GNOME-Autostart-Delay=5\n",
            exe.display()
        ),
    )
}

pub fn autostart_enabled() -> bool {
    autostart_file().is_some_and(|f| f.exists())
}

/// Nothing to register: the launcher entry names the app and its icon.
pub fn register_app() {}

/// A desktop notification; failures (no notification daemon) are ignored.
pub fn notify(summary: &str, body: &str) {
    let r = notify_rust::Notification::new().appname("ShareZone").icon(APP_ID).summary(summary).body(body).show();
    if let Err(e) = r {
        tracing::debug!("notification failed: {e}");
    }
}

/// A notification with Send and Decline; blocks until one is clicked (`None`: dismissed).
pub fn ask(summary: &str, body: &str) -> Option<bool> {
    let handle = notify_rust::Notification::new()
        .appname("ShareZone")
        .icon(APP_ID)
        .summary(summary)
        .body(body)
        .action("send", "Send")
        .action("decline", "Decline")
        .timeout(notify_rust::Timeout::Never)
        .show()
        .ok()?;
    let mut choice = None;
    handle.wait_for_action(|a| {
        choice = match a {
            "send" => Some(true),
            "decline" => Some(false),
            _ => None,
        }
    });
    choice
}

/// Fetch (or create) the 32-byte wrapping key for `server_host` from the Secret Service. A
/// locked keyring asks the user to unlock it.
pub async fn stored_key(server_host: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let kr = oo7::Keyring::new().await.map_err(|e| format!("no keyring: {e}"))?;
    kr.unlock().await.map_err(|e| format!("keyring stays locked: {e}"))?;
    let attrs = key_attrs(server_host);
    let items = kr.search_items(&attrs).await.map_err(|e| format!("keyring search failed: {e}"))?;
    if let Some(item) = items.first() {
        item.unlock().await.map_err(|e| format!("keyring item stays locked: {e}"))?;
        let s = item.secret().await.map_err(|e| format!("reading the key failed: {e}"))?;
        return s.as_bytes().try_into().map(Zeroizing::new).map_err(|_| "stored key has the wrong length".to_string());
    }
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::fill(key.as_mut()).map_err(|e| e.to_string())?;
    kr.create_item(&format!("ShareZone device key ({server_host})"), &attrs, key.to_vec(), true)
        .await
        .map_err(|e| format!("storing the key failed: {e}"))?;
    Ok(key)
}

/// Delete the wrapping key for `server_host`. Returns how many items were removed.
pub async fn forget_key(server_host: &str) -> Result<usize, String> {
    let kr = oo7::Keyring::new().await.map_err(|e| format!("no keyring: {e}"))?;
    let attrs = key_attrs(server_host);
    let n = kr.search_items(&attrs).await.map_err(|e| e.to_string())?.len();
    if n > 0 {
        kr.delete(&attrs).await.map_err(|e| e.to_string())?;
    }
    Ok(n)
}

fn key_attrs(server_host: &str) -> HashMap<&'static str, &str> {
    HashMap::from([("application", "sharezone"), ("purpose", "device-seed-wrap"), ("server", server_host)])
}

/// Metered network, from NetworkManager. Unknown counts as "no".
pub async fn metered() -> bool {
    let probe = async {
        let conn = zbus::Connection::system().await.ok()?;
        let nm = zbus::Proxy::new(&conn, "org.freedesktop.NetworkManager", "/org/freedesktop/NetworkManager", "org.freedesktop.NetworkManager").await.ok()?;
        nm.get_property::<u32>("Metered").await.ok()
    };
    // NMMetered: 1 = yes, 3 = guessed yes.
    matches!(tokio::time::timeout(Duration::from_secs(2), probe).await, Ok(Some(1 | 3)))
}

/// On battery with 15 % or less.
pub fn low_battery() -> bool {
    let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") else { return false };
    dir.flatten().any(|d| {
        let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap_or_default().trim().to_string();
        read("type") == "Battery" && read("status") == "Discharging" && read("capacity").parse::<u32>().is_ok_and(|c| c <= 15)
    })
}

/// Sends `true` before the machine suspends and `false` after it resumes (logind's
/// PrepareForSleep). Returns when there is nothing (more) to listen to.
pub async fn watch_sleep(tx: mpsc::UnboundedSender<bool>) {
    let res: zbus::Result<()> = async {
        let conn = zbus::Connection::system().await?;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.login1")
            .interface("org.freedesktop.login1.Manager")
            .member("PrepareForSleep")
            .build()?;
        let mut signals = zbus::MessageStream::for_match_rule(rule, &conn, None).await?;
        while let Some(msg) = signals.next().await {
            if let Ok(sleeping) = msg?.body().deserialize::<bool>()
                && tx.send(sleeping).is_err()
            {
                break;
            }
        }
        Ok(())
    }
    .await;
    if let Err(err) = res {
        tracing::info!("no suspend notifications (logind): {err}");
    }
}

/// The filesystem a folder is on: changes when its disk is unmounted or replaced.
pub fn volume_of(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.dev())
}

/// `(filesystem, file number)`: stays the same across renames.
pub fn file_id(_path: &Path, m: &Metadata) -> Option<(u64, u64)> {
    Some((m.dev(), m.ino()))
}

/// Hidden by attribute (here only names starting with a dot are hidden).
pub fn hidden(_m: &Metadata) -> bool {
    false
}

/// Only a placeholder whose content is in the cloud.
pub fn cloud_only(_m: &Metadata) -> bool {
    false
}

/// Whether a program still has the file open for writing. Not needed here: inotify reports
/// when a written file is closed.
pub fn being_written(_path: &Path) -> bool {
    false
}

/// A read that failed only because another program has the file locked.
pub fn is_locked(_e: &std::io::Error) -> bool {
    false
}

/// Thumbnails for what the `image` crate can't decode come from ffmpeg here.
pub fn system_thumbnail(_path: &Path, _edge: u32) -> Option<image::DynamicImage> {
    None
}

/// A helper program, without a console window of its own.
pub fn helper(program: &str) -> std::process::Command {
    std::process::Command::new(program)
}

pub fn computer_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "Linux PC".into())
}

/// Wait for another process to end (restarting after signing out). Not needed here: the
/// instance socket and the database can be removed while the old process still runs.
pub fn wait_for_exit(_pid: u32) {}
