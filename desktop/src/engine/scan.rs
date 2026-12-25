//! Catch-up walks and reconciling the index against the disk (DESIGN.md §12.2).

use std::collections::BTreeSet;
use std::path::Path;

use sharezone_core::store::Store;
use walkdir::WalkDir;

use super::files::{self, identity, skip_name};
use super::settings::{Folder, received_dir};
use crate::platform;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WalkReport {
    /// Newly indexed files.
    pub new: usize,
    /// Known files found at a new path.
    pub moved: usize,
}

/// Walk `folder`: index files added at or after `cutoff_ms`, and update the path of every file
/// that is already indexed (renames while the app wasn't running). Older unknown files are left
/// alone, so the first walk (cutoff = now) only sets the baseline.
pub fn walk(store: &Store, folder: &Folder, cutoff_ms: i64) -> WalkReport {
    let mut r = WalkReport::default();
    if !folder.available() {
        return r;
    }
    let excluded = received_dir();
    let it = WalkDir::new(&folder.path).follow_links(false).into_iter().filter_entry(|e| {
        e.depth() == 0
            || (e.file_name().to_str().is_some_and(|n| !skip_name(n))
                && excluded.as_deref().is_none_or(|x| e.path() != x)
                && !(e.file_type().is_dir() && e.metadata().is_ok_and(|m| platform::hidden(&m))))
    });
    for e in it.flatten() {
        if !e.file_type().is_file() {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        let Some(f) = files::detected(folder, e.path(), &m) else { continue };
        let res = if f.added_at >= cutoff_ms {
            store.record_detected(&f).map(|o| matches!(o, sharezone_core::DetectOutcome::New(_)))
        } else {
            store.follow_known(&f.volume, f.media_id, &f.uri).map(|known| {
                r.moved += known as usize;
                false
            })
        };
        match res {
            Ok(true) => r.new += 1,
            Ok(false) => {}
            Err(err) => tracing::warn!("indexing failed: {err}"),
        }
    }
    r
}

/// Index one file that a live event pointed at. Returns whether it was new.
pub fn record_one(store: &Store, folder: &Folder, path: &Path) -> bool {
    if received_dir().is_some_and(|x| path.starts_with(x)) {
        return false;
    }
    // Folders hidden by attribute: the walk doesn't enter them either.
    let inside = path.ancestors().skip(1).take_while(|p| *p != folder.path && p.starts_with(&folder.path));
    if inside.into_iter().any(|p| std::fs::metadata(p).is_ok_and(|m| platform::hidden(&m))) {
        return false;
    }
    let Ok(m) = std::fs::symlink_metadata(path) else { return false };
    let Some(f) = files::detected(folder, path, &m) else { return false };
    matches!(store.record_detected(&f), Ok(sharezone_core::DetectOutcome::New(_)))
}

/// Mark indexed files of `folder` deleted when they are no longer at their stored path (as the
/// same file). Skipped entirely when the folder is unavailable, so an unmounted disk never
/// withdraws its entries. Returns how many were deleted.
pub fn reconcile(store: &Store, folder: &Folder) -> usize {
    if !folder.available() {
        return 0;
    }
    reconcile_volume(store, &folder.volume())
}

/// Same for any volume whose `uri`s are paths (also hand-shared files).
pub fn reconcile_volume(store: &Store, volume: &str) -> usize {
    let Ok(live) = store.live_files(volume) else { return 0 };
    let present: BTreeSet<i64> = live
        .into_iter()
        .filter(|(id, uri)| std::fs::symlink_metadata(uri).is_ok_and(|m| {
            // A file that is there but can't be identified right now is not a deleted one.
            m.is_file() && identity(Path::new(uri), &m).is_none_or(|(i, _)| i == *id)
        }))
        .map(|(id, _)| id)
        .collect();
    store.reconcile_volume(volume, &present).unwrap_or_else(|e| {
        tracing::warn!("reconcile failed: {e}");
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::settings::Role;

    fn now_ms() -> i64 {
        sharezone_core::store::now_ms()
    }

    #[test]
    fn walk_baseline_new_files_renames_and_deletes() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Pictures");
        std::fs::create_dir_all(root.join("Screenshots")).unwrap();
        std::fs::write(root.join("old.jpg"), b"old").unwrap();
        let folder = Folder::new(root.clone(), Role::Media).unwrap();
        let store = Store::in_memory().unwrap();

        assert_eq!(walk(&store, &folder, now_ms() + 1000), WalkReport::default(), "the first walk only sets the baseline");

        // File times come from the kernel's coarse clock: leave a margin on both sides.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let cutoff = now_ms() - 100;
        std::fs::write(root.join("Screenshots/shot.png"), b"png").unwrap();
        std::fs::write(root.join("dl.jpg.part"), b"partial").unwrap();
        std::fs::write(root.join("notes.txt"), b"text").unwrap();
        std::fs::create_dir(root.join(".thumbnails")).unwrap();
        std::fs::write(root.join(".thumbnails/t.png"), b"t").unwrap();
        assert_eq!(walk(&store, &folder, cutoff).new, 1, "only the screenshot counts");

        std::fs::rename(root.join("Screenshots/shot.png"), root.join("renamed.png")).unwrap();
        assert_eq!(walk(&store, &folder, now_ms() + 1000).moved, 1, "an old walk still follows renames");
        assert_eq!(reconcile(&store, &folder), 0, "the renamed file is still there");

        std::fs::remove_file(root.join("renamed.png")).unwrap();
        assert_eq!(reconcile(&store, &folder), 1);
    }

    #[tokio::test]
    async fn moved_before_it_was_hashed() {
        let d = tempfile::tempdir().unwrap();
        let (hub, _) = sharezone_accountless::hub::Hub::open(None, None, d.path().join("in"), std::sync::Arc::new(|| Box::pin(crate::engine::xfer::conditions()))).await.unwrap();
        let folder = Folder::new(d.path().to_path_buf(), Role::Media).unwrap();
        let (a, b) = (d.path().join("a.jpg"), d.path().join("b.jpg"));
        std::fs::write(&a, b"a").unwrap();
        assert!(record_one(&hub.store, &folder, &a));
        std::fs::rename(&a, &b).unwrap();
        let p = crate::engine::prepare_files(&hub);
        assert_eq!((p.done, p.later), (0, 1), "kept for another try");
        assert!(!record_one(&hub.store, &folder, &b), "still the same file");
        assert_eq!(crate::engine::prepare_files(&hub).done, 1);
        assert_eq!(reconcile(&hub.store, &folder), 0);
    }

    #[test]
    fn missing_folder_is_never_reconciled() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Disk");
        std::fs::create_dir(&root).unwrap();
        let folder = Folder::new(root.clone(), Role::Media).unwrap();
        let store = Store::in_memory().unwrap();
        std::fs::write(root.join("a.jpg"), b"a").unwrap();
        assert!(record_one(&store, &folder, &root.join("a.jpg")));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(reconcile(&store, &folder), 0);
        assert_eq!(store.live_files(&folder.volume()).unwrap().len(), 1);
    }
}
