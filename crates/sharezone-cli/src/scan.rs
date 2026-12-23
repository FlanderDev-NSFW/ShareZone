//! Watched folders: finds files that appeared since the last look and publishes them.
//!
//! Like the apps (DESIGN.md §7), only new files count; edits and renames are ignored. Adding a
//! folder takes what is already there as seen, so it doesn't share the whole folder at once.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use anyhow::Result;
use sharezone_core::store::{SHARED_VOLUME, now_ms};
use sharezone_core::{Core, DetectOutcome, DetectedFile, EntryKind};
use uuid::Uuid;

use crate::config::Folder;

/// At most this many files per scan, so a huge first folder can't stall the service.
pub const MAX_PER_SCAN: usize = 500;

#[derive(Default, Debug)]
pub struct Report {
    pub published: usize,
    pub failed: usize,
}

/// Look through a folder (recursively, skipping hidden names and symlinks). With `baseline`,
/// everything found is marked as seen without being published.
pub fn scan_folder(core: &Core, folder: &Folder, seen: &mut BTreeSet<String>, baseline: bool) -> Result<Report> {
    let zone: Uuid = folder.zone.parse()?;
    let mut report = Report::default();
    let mut dirs = vec![folder.path.clone()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            report.failed += 1;
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let key = path.to_string_lossy().into_owned();
            if seen.contains(&key) {
                continue;
            }
            if baseline {
                seen.insert(key);
                continue;
            }
            // Still being written (a download, a copy): look again on a later scan.
            if !settled(&path, &entry) {
                continue;
            }
            if report.published + report.failed >= MAX_PER_SCAN {
                return Ok(report);
            }
            // Errors aren't logged: they can carry file names.
            match publish(core, &zone, &path) {
                Ok(()) => {
                    report.published += 1;
                    seen.insert(key);
                }
                Err(_) => report.failed += 1,
            }
        }
    }
    Ok(report)
}

/// Seconds a file must stay unchanged before it is shared. Downloaders write to a temporary name
/// and then rename, but some (and copies over the network) write in place.
pub const SETTLE_SECS: u64 = 120;

/// Temporary names used by common downloaders and copy tools, and hidden files.
pub fn is_temporary(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || name.starts_with('~')
        || [".part", ".crdownload", ".tmp", ".download", ".!qb"].iter().any(|suffix| lower.ends_with(suffix))
        || lower.contains(".!qb")
}

fn settled(path: &Path, entry: &std::fs::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy().into_owned();
    if is_temporary(&name) {
        return false;
    }
    let Ok(meta) = entry.metadata().or_else(|_| std::fs::metadata(path)) else { return false };
    let Ok(modified) = meta.modified() else { return false };
    match std::time::SystemTime::now().duration_since(modified) {
        Ok(age) => age.as_secs() >= SETTLE_SECS,
        // Modified in the future (clock change): not settled yet.
        Err(_) => false,
    }
}

fn publish(core: &Core, zone: &Uuid, path: &Path) -> Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let size = std::fs::metadata(path)?.len();
    let mime = mime_for(&name);
    let kind = if mime.starts_with("image/") { EntryKind::Photo } else if mime.starts_with("video/") { EntryKind::Video } else { EntryKind::Other };
    // Same path, same id: a file indexed once is never published twice.
    let media_id = path_id(path);
    let file = DetectedFile {
        volume: SHARED_VOLUME.into(),
        media_id,
        uri: path.to_string_lossy().into_owned(),
        name,
        size,
        mime: mime.into(),
        kind,
        taken_at: None,
        added_at: now_ms(),
    };
    if let DetectOutcome::New(id) = core.store().record_detected(&file)? {
        let (hash, _) = sharezone_crypto::hash::blake3_reader(BufReader::new(File::open(path)?))?;
        core.store().set_hash(id, &hash)?;
        core.store().queue_publication(id, zone)?;
    }
    Ok(())
}

fn path_id(path: &Path) -> i64 {
    let h = blake3::hash(path.as_os_str().as_encoded_bytes());
    let mut b = [0u8; 8];
    b.copy_from_slice(&h.as_bytes()[..8]);
    i64::from_le_bytes(b) & i64::MAX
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
    use super::is_temporary;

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
}
