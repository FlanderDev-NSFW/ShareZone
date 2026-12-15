//! What counts as a file worth sharing, and how a file is identified without MediaStore
//! (DESIGN.md §12.2).

use std::fs::Metadata;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use sharezone_core::{DetectedFile, EntryKind};

use super::settings::{Folder, Role};
use crate::platform;

/// Names of files that are still being written, or never meant to be shared.
const TEMP_SUFFIXES: &[&str] = &[".part", ".partial", ".crdownload", ".download", ".opdownload", ".tmp", ".swp", ".swx", ".kate-swp"];

/// Screenshot and screen-recording folders as GNOME, KDE and Windows (Snipping Tool, Game Bar)
/// name them, English and German.
const SCREENSHOT_DIRS: &[&str] = &["screenshots", "bildschirmfotos", "captures"];
const SCREENCAST_DIRS: &[&str] = &["screencasts", "bildschirmaufnahmen", "screen recordings", "captures"];

/// `(media_id, birth time in ms)`. The id survives renames and moves within a filesystem
/// (same device and file number) and doesn't collide when a number is reused (birth time).
/// `None` when the system can't tell (the file can't be opened on Windows).
pub fn identity(path: &Path, m: &Metadata) -> Option<(i64, Option<i64>)> {
    let (volume, number) = platform::file_id(path, m)?;
    let birth = m.created().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    let mut h = blake3::Hasher::new();
    h.update(b"sharezone/desktop/file-identity\0");
    h.update(&volume.to_le_bytes());
    h.update(&number.to_le_bytes());
    if let Some(b) = birth {
        h.update(&b.as_nanos().to_le_bytes());
    }
    let bytes: [u8; 8] = h.finalize().as_bytes()[..8].try_into().expect("8 bytes");
    // Kept positive, like MediaStore ids.
    Some((i64::from_le_bytes(bytes) & i64::MAX, birth.map(|b| b.as_millis() as i64)))
}

pub fn skip_name(name: &str) -> bool {
    name.starts_with('.') || name.ends_with('~') || TEMP_SUFFIXES.iter().any(|s| name.to_ascii_lowercase().ends_with(s))
}

/// Whether any part of `path` below `root` is hidden or in-progress.
pub fn skipped_path(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else { return true };
    rel.components().any(|c| c.as_os_str().to_str().is_none_or(skip_name))
}

pub fn mime_of(path: &Path) -> String {
    mime_guess::from_path(path).first_or_octet_stream().essence_str().to_string()
}

/// The entry kind, or `None` when the file doesn't belong in a share (a text file in Pictures).
pub fn classify(role: Role, rel: &Path, mime: &str) -> Option<EntryKind> {
    let in_dir = |names: &[&str]| {
        rel.parent()
            .into_iter()
            .flat_map(|p| p.components())
            .any(|c| c.as_os_str().to_str().is_some_and(|s| names.contains(&s.to_lowercase().as_str())))
    };
    let image = mime.starts_with("image/");
    let video = mime.starts_with("video/");
    match role {
        Role::Downloads => Some(EntryKind::Download),
        Role::Media if image && in_dir(SCREENSHOT_DIRS) => Some(EntryKind::Screenshot),
        Role::Media if video && in_dir(SCREENCAST_DIRS) => Some(EntryKind::ScreenRecording),
        Role::Media if image => Some(EntryKind::Photo),
        Role::Media if video => Some(EntryKind::Video),
        Role::Media => None,
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The index record for a regular file under `folder`, or `None` if it isn't one to share.
pub fn detected(folder: &Folder, path: &Path, m: &Metadata) -> Option<DetectedFile> {
    if !m.is_file() || m.len() == 0 || skipped_path(&folder.path, path) || platform::hidden(m) || platform::cloud_only(m) {
        return None;
    }
    let mime = mime_of(path);
    let rel = path.strip_prefix(&folder.path).ok()?;
    let kind = classify(folder.role, rel, &mime)?;
    let (media_id, birth) = identity(path, m)?;
    // Without a birth time (some filesystems) the modification time is the best guess; a fresh
    // copy has a fresh one.
    let added_at = birth.unwrap_or_else(|| m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or_else(now_ms, |d| d.as_millis() as i64));
    Some(DetectedFile {
        volume: folder.volume(),
        media_id,
        uri: path.to_str()?.to_string(),
        name: path.file_name()?.to_str()?.to_string(),
        size: m.len(),
        mime,
        kind,
        taken_at: None,
        added_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_kinds() {
        assert!(skip_name("photo.jpg.part") && skip_name(".hidden") && skip_name("x.CRDOWNLOAD") && skip_name("notes~"));
        assert!(!skip_name("photo.jpg"));
        assert!(skipped_path(Path::new("/r"), Path::new("/r/.cache/a.jpg")));
        assert!(!skipped_path(Path::new("/r"), Path::new("/r/2026/a.jpg")));
        let k = |role, rel: &str| classify(role, Path::new(rel), &mime_of(Path::new(rel)));
        assert_eq!(k(Role::Media, "Screenshots/Shot.png"), Some(EntryKind::Screenshot));
        assert_eq!(k(Role::Media, "Bildschirmfotos/Bildschirmfoto.png"), Some(EntryKind::Screenshot));
        assert_eq!(k(Role::Media, "Screencasts/rec.webm"), Some(EntryKind::ScreenRecording));
        assert_eq!(k(Role::Media, "Holiday/IMG_1.JPG"), Some(EntryKind::Photo));
        assert_eq!(k(Role::Media, "clip.mp4"), Some(EntryKind::Video));
        assert_eq!(k(Role::Media, "notes.txt"), None);
        assert_eq!(k(Role::Downloads, "manual.pdf"), Some(EntryKind::Download));
    }

    #[test]
    fn identity_follows_renames() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.jpg");
        std::fs::write(&a, b"x").unwrap();
        let id = |p: &Path| identity(p, &std::fs::metadata(p).unwrap()).unwrap().0;
        let before = id(&a);
        let b = d.path().join("b.jpg");
        std::fs::rename(&a, &b).unwrap();
        assert_eq!(id(&b), before);
        std::fs::write(&a, b"y").unwrap();
        assert_ne!(id(&a), before, "a new file at the old path is new");
    }
}
