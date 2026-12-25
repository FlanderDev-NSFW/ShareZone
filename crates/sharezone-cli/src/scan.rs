//! Watched folders: finds files that appeared since the last look and shares them, each folder
//! with its zone.
//!
//! Only new files count (DESIGN.md §7); edits are ignored. Adding a folder takes what is already
//! there as seen, so it doesn't share the whole folder at once. Files that are gone are taken
//! back, and renamed ones are followed.
//!
//! What was seen is remembered by path: inode numbers change on some file systems when they are
//! mounted again, and everything would look new.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use sharezone_accountless::hub::Hub;
use sharezone_core::store::{SHARED_VOLUME, now_ms};
use sharezone_core::{DetectOutcome, DetectedFile, EntryKind, gps};
use sharezone_proto::ZoneId;
use uuid::Uuid;

use crate::wire::Folder;

/// At most this many files per scan, so a huge first folder can't stall the service.
const MAX_PER_SCAN: usize = 500;

/// Seconds a file must stay unchanged before it is shared. Downloaders write to a temporary name
/// and then rename, but some (and copies over the network) write in place.
const SETTLE_SECS: u64 = 120;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub shared: usize,
    pub gone: usize,
    pub failed: usize,
}

fn seen_key(f: &Folder) -> String {
    format!("cli.seen.{}", f.id)
}

fn load(hub: &Hub, f: &Folder) -> Option<BTreeSet<String>> {
    serde_json::from_slice(&hub.store.get(&seen_key(f)).ok()??).ok()
}

fn save(hub: &Hub, f: &Folder, seen: &BTreeSet<String>) -> Result<(), String> {
    hub.store.set(&seen_key(f), &serde_json::to_vec(seen).expect("plain data")).map_err(|e| e.to_string())
}

pub fn forget(hub: &Hub, f: &Folder) {
    let _ = hub.store.remove(&seen_key(f));
}

/// Take everything in the folder as seen. How folders start.
pub fn baseline(hub: &Hub, f: &Folder, not: &Path) -> Result<(), String> {
    std::fs::read_dir(&f.path).map_err(|e| format!("the folder can't be read: {e}"))?;
    let seen = load(hub, f);
    let mut now = seen.clone().unwrap_or_default();
    // Downloads that are still going on get their real name later, and are new then.
    now.extend(walk(&f.path, not).0.into_iter().filter(|p| !temporary(p)).filter_map(|p| p.to_str().map(String::from)));
    if seen.as_ref() == Some(&now) { Ok(()) } else { save(hub, f, &now) }
}

/// Look through all folders (hidden names and symlinks are skipped), and at whether shared files
/// are still there. The zones hear of it with [`Hub::publish`]. `not`: a folder to leave out.
pub fn scan(hub: &Hub, folders: &[Folder], not: &Path) -> Report {
    let mut r = Report::default();
    for f in folders {
        let Some(z) = f.zone.and_then(|z| hub.zone(&z)) else { continue };
        // What came while one couldn't share there isn't shared afterwards.
        let Some(seen) = load(hub, f).filter(|_| z.can_share()) else {
            r.failed += baseline(hub, f, not).is_err() as usize;
            continue;
        };
        let mut now = seen.clone();
        let (files, failed) = walk(&f.path, not);
        r.failed += failed;
        for p in &files {
            let Some(name) = p.to_str() else {
                r.failed += 1;
                continue;
            };
            if seen.contains(name) || temporary(p) || !settled(p) {
                continue;
            }
            if r.shared + r.failed >= MAX_PER_SCAN {
                break;
            }
            // Errors aren't logged: they can carry file names.
            match share(hub, &z.id, p) {
                Ok(what) => {
                    r.shared += (what == Share::New) as usize;
                    now.insert(name.into());
                }
                Err(_) => r.failed += 1,
            }
        }
        // Another file may come under the same name.
        let there: BTreeSet<&PathBuf> = files.iter().collect();
        now.retain(|p| there.contains(&PathBuf::from(p)) || !gone(Path::new(p), Some(&f.path)));
        if now != seen && save(hub, f, &now).is_err() {
            r.failed += 1;
        }
    }
    for (id, path) in hub.store.live_files(SHARED_VOLUME).unwrap_or_default() {
        let path = Path::new(&path);
        let root = folders.iter().map(|f| f.path.as_path()).find(|f| path.starts_with(f));
        if gone(path, root) && hub.store.mark_deleted(SHARED_VOLUME, id).is_ok() {
            r.gone += 1;
        }
    }
    r
}

/// Whether a file was deleted, rather than being on a disk that isn't there right now: that
/// leaves an empty folder, or none.
fn gone(path: &Path, root: Option<&Path>) -> bool {
    if !std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return false;
    }
    let root = root.or(path.parent()).unwrap_or(path);
    let nearest = path.ancestors().skip(1).take_while(|p| p.starts_with(root)).find(|p| p.is_dir());
    nearest.and_then(|p| std::fs::read_dir(p).ok()).is_some_and(|mut d| d.next().is_some())
}

/// All files in a folder, and how much couldn't be read.
fn walk(root: &Path, not: &Path) -> (Vec<PathBuf>, usize) {
    let (mut files, mut failed) = (vec![], 0);
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            failed += 1;
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if e.file_name().to_string_lossy().starts_with('.') || path == not {
                continue;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(path),
                Ok(t) if t.is_file() => files.push(path),
                _ => {}
            }
        }
    }
    files.sort();
    (files, failed)
}

/// Temporary names used by common downloaders and copy tools, and hidden files.
fn is_temporary(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || name.starts_with('~')
        || [".part", ".crdownload", ".tmp", ".download", ".!qb"].iter().any(|suffix| lower.ends_with(suffix))
        || lower.contains(".!qb")
}

fn temporary(p: &Path) -> bool {
    p.file_name().is_none_or(|n| is_temporary(&n.to_string_lossy()))
}

/// Not being written any more, as far as one can tell. One changed in the future (the clock was
/// set) isn't yet.
fn settled(p: &Path) -> bool {
    let age = std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    age.is_some_and(|a| a.as_secs() >= SETTLE_SECS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Share {
    New,
    /// This device shares the same bytes there already.
    Already,
}

/// Index a file and queue it for one zone.
pub fn share(hub: &Hub, zone: &ZoneId, path: &Path) -> Result<Share, String> {
    let io = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => "there is no such file".to_string(),
        _ => format!("it can't be read: {e}"),
    };
    let m = std::fs::metadata(path).map_err(io)?;
    if !m.is_file() {
        return Err("it isn't a file".into());
    }
    let (Some(uri), Some(name)) = (path.to_str(), path.file_name().and_then(|n| n.to_str())) else {
        return Err("its name isn't valid text".into());
    };
    let mime = mime_for(name);
    // As it will be handed out: without location data, if that is asked for.
    let strip = hub.strip_gps() && gps::applies_to(mime);
    let r = BufReader::new(File::open(path).map_err(io)?);
    let (hash, size) = if strip { gps::hash_stripped(r) } else { sharezone_crypto::hash::blake3_reader(r) }.map_err(io)?;

    let store = &hub.store;
    let before = store.publications_of(zone, &hash).map_err(db)?;
    if !before.is_empty() {
        let listed: BTreeSet<_> = hub.files(zone).into_iter().map(|f| f.entry).collect();
        for (entry, state) in before {
            if state != "pending" && !(state == "published" && listed.contains(&entry)) {
                continue;
            }
            let known = store.shared_file(zone, &entry).map_err(db)?;
            if let Some(f) = known.filter(|f| !Path::new(&f.file.uri).exists()) {
                // Renamed or moved: the others needn't notice.
                store.follow_known(&f.file.volume, f.file.media_id, uri).map_err(db)?;
            }
            return Ok(Share::Already);
        }
    }
    let kind = match mime.split('/').next() {
        Some("image") => EntryKind::Photo,
        Some("video") => EntryKind::Video,
        _ => EntryKind::Other,
    };
    let file = DetectedFile {
        // Files of this volume go only where they are told to, not into every zone.
        volume: SHARED_VOLUME.into(),
        media_id: (Uuid::new_v4().as_u128() as i64) & i64::MAX,
        uri: uri.into(),
        name: name.into(),
        size,
        mime: mime.into(),
        kind,
        taken_at: None,
        added_at: now_ms(),
    };
    let (DetectOutcome::New(id) | DetectOutcome::Known(id)) = store.record_detected(&file).map_err(db)?;
    store.set_hash_variant(id, &hash, strip).map_err(db)?;
    store.queue_publication(id, zone).map_err(db)?;
    Ok(Share::New)
}

fn db(e: impl std::fmt::Display) -> String {
    format!("the index: {e}")
}

fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "txt" => "text/plain",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_in_progress_are_recognised() {
        assert!(is_temporary("movie.mkv.part"));
        assert!(is_temporary("movie.mkv.!qB"));
        assert!(is_temporary("movie.mkv.!qB.part"));
        assert!(is_temporary("clip.mp4.crdownload"));
        assert!(is_temporary("~$report.docx"));
        assert!(is_temporary(".hidden.jpg"));
        assert!(!is_temporary("holiday.jpg"));
        assert!(!is_temporary("Movie (2020).mkv"));
    }

    #[test]
    fn a_disk_that_is_away_is_not_a_deleted_file() {
        let d = tempfile::tempdir().unwrap();
        let (root, file) = (d.path().join("disk"), d.path().join("disk/sub/a.jpg"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "x").unwrap();
        std::fs::write(root.join("b.jpg"), "x").unwrap();
        assert!(!gone(&file, Some(&root)));
        std::fs::remove_dir_all(root.join("sub")).unwrap();
        assert!(gone(&file, Some(&root)), "deleted with its folder, but the disk is there");
        std::fs::remove_file(root.join("b.jpg")).unwrap();
        assert!(!gone(&file, Some(&root)), "an empty mount point");
        std::fs::remove_dir(&root).unwrap();
        assert!(!gone(&file, Some(&root)) && !gone(&file, None));
    }

    #[test]
    fn files_that_count() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        for dir in ["sub", ".hidden", "downloads"] {
            std::fs::create_dir(p(dir)).unwrap();
        }
        for f in ["a.jpg", "sub/b.jpg", ".c.jpg", ".hidden/d.jpg", "downloads/e.jpg"] {
            std::fs::write(p(f), "x").unwrap();
        }
        std::os::unix::fs::symlink(p("a.jpg"), p("link.jpg")).unwrap();
        assert_eq!(walk(d.path(), &p("downloads")), (vec![p("a.jpg"), p("sub/b.jpg")], 0));
        assert_eq!(walk(&p("nowhere"), d.path()), (vec![], 1));
        assert!(!settled(&p("a.jpg")), "just written");
        let ago = |s| std::time::SystemTime::now() - std::time::Duration::from_secs(s);
        File::options().write(true).open(p("a.jpg")).unwrap().set_modified(ago(SETTLE_SECS + 1)).unwrap();
        assert!(settled(&p("a.jpg")));
        File::options().write(true).open(p("a.jpg")).unwrap().set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(600)).unwrap();
        assert!(!settled(&p("a.jpg")), "from the future");
    }
}
