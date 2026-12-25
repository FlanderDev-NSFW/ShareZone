//! Desktop integration: one running instance, autostart, notifications, the key store, power
//! and network state, file identity (DESIGN.md §12.1, §12.6). Linux and Windows provide the
//! same functions; nothing outside this folder (and the tray) uses OS calls.

use std::path::PathBuf;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// Desktop entry, icon and notification identity.
pub const APP_ID: &str = "dev.sharezone.ShareZone";

/// What a second launch asks the running instance to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Show,
    Share(Vec<PathBuf>),
    /// Exit (the Windows installer, before it replaces the program).
    Quit,
}

impl Request {
    fn encode(&self) -> String {
        match self {
            Request::Show => "show\n".into(),
            Request::Quit => "quit\n".into(),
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
            "quit" => Some(Request::Quit),
            "share" => Some(Request::Share(rest.iter().map(PathBuf::from).collect())),
            _ => None,
        }
    }
}

/// This program's file. After an update while it runs, Linux names the old one, "… (deleted)";
/// the new one is in the same place.
pub fn exe() -> std::io::Result<std::path::PathBuf> {
    std::env::current_exe().map(in_place)
}

fn in_place(p: std::path::PathBuf) -> std::path::PathBuf {
    match p.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(s) if !p.exists() => s.into(),
        _ => p,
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
        let files = vec![std::env::temp_dir().join("a b.jpg"), std::env::temp_dir().join("ü.png")];
        let wait = std::time::Duration::from_secs(5);
        for r in [Request::Share(files), Request::Show, Request::Quit] {
            assert!(single_instance(&sock, &r, |_| {}).unwrap().is_none());
            assert_eq!(rx.recv_timeout(wait).unwrap(), r);
        }
        drop(guard);
        assert!(!sock.exists());
    }

    #[test]
    fn writers_are_noticed() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.jpg");
        let f = std::fs::File::create(&p).unwrap();
        // Linux has its own event for a finished file; Windows has to ask.
        assert_eq!(being_written(&p), cfg!(windows));
        drop(f);
        assert!(!being_written(&p));
    }

    #[test]
    fn own_file_after_an_update() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sharezone");
        assert_eq!(in_place(p.clone()), p);
        let gone = d.path().join("sharezone (deleted)");
        assert_eq!(in_place(gone.clone()), p);
        std::fs::write(&gone, "").unwrap();
        assert_eq!(in_place(gone.clone()), gone, "really called that");
    }
}
