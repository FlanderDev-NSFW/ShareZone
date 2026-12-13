//! Desktop integration: one running instance, autostart, notifications (DESIGN.md §12.4).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// What a second launch asks the running instance to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Show,
    Share(Vec<PathBuf>),
}

impl Request {
    fn encode(&self) -> String {
        match self {
            Request::Show => "show\n".into(),
            Request::Share(p) => {
                let mut s = String::from("share\n");
                for p in p {
                    if let Some(p) = p.to_str().filter(|p| !p.contains('\n')) {
                        s.push_str(p);
                        s.push('\n');
                    }
                }
                s
            }
        }
    }

    fn decode(lines: Vec<String>) -> Option<Self> {
        let (first, rest) = lines.split_first()?;
        match first.as_str() {
            "show" => Some(Request::Show),
            "share" => Some(Request::Share(rest.iter().map(PathBuf::from).collect())),
            _ => None,
        }
    }
}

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

/// A desktop notification; failures (no notification daemon) are ignored.
pub fn notify(summary: &str, body: &str) {
    let r = notify_rust::Notification::new().appname("ShareZone").icon("dev.sharezone.ShareZone").summary(summary).body(body).show();
    if let Err(e) = r {
        tracing::debug!("notification failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn second_instance_hands_over() {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("s.sock");
        let (tx, rx) = mpsc::channel();
        let guard = single_instance(&sock, &Request::Show, move |r| tx.send(r).unwrap()).unwrap();
        assert!(guard.is_some());
        let files = vec![PathBuf::from("/tmp/a b.jpg"), PathBuf::from("/tmp/c.png")];
        assert!(single_instance(&sock, &Request::Share(files.clone()), |_| {}).unwrap().is_none());
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), Request::Share(files));
        drop(guard);
        assert!(!sock.exists());
    }
}
