//! The folder watcher end to end on temporary folders (DESIGN.md §12.2): new files, files
//! still being written, renames, moves out, deletes, an unmounted folder. No server is needed
//! for detection; sync attempts fail against a closed port and are retried later.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sharezone_desktop::engine::{Engine, Folder, KeySource, Paths, Role, Settings};

fn live(e: &Engine, f: &Folder) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = e.core.store().live_files(&f.volume()).unwrap().into_iter().map(|(_, u)| PathBuf::from(u)).collect();
    v.sort();
    v
}

fn wait_for(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for: {what}");
}

fn engine(root: &Path, folders: &[(&Path, Role)]) -> (Arc<Engine>, Vec<Folder>) {
    let e = Engine::open(Paths::under(&root.join("app")), "http://127.0.0.1:9", KeySource::Fixed([3; 32])).unwrap();
    let folders: Vec<Folder> = folders.iter().map(|(p, r)| Folder::new(p.to_path_buf(), *r).unwrap()).collect();
    e.set_settings(Settings { folders: folders.clone(), autostart: false, notifications: false, theme: Default::default() });
    e.start_background();
    (e, folders)
}

#[test]
fn watcher_follows_the_folder() {
    let d = tempfile::tempdir().unwrap();
    let pics = d.path().join("Pictures");
    std::fs::create_dir_all(pics.join("Screenshots")).unwrap();
    std::fs::write(pics.join("before.jpg"), b"already here").unwrap();
    let (e, folders) = engine(d.path(), &[(&pics, Role::Media)]);
    let f = &folders[0];
    std::thread::sleep(Duration::from_millis(500));
    assert!(live(&e, f).is_empty(), "files from before the first start are the baseline");

    // A screenshot appears.
    let shot = pics.join("Screenshots/shot.png");
    std::fs::write(&shot, b"png bytes").unwrap();
    wait_for("screenshot indexed", 15, || live(&e, f) == vec![shot.clone()]);

    // A download in progress: invisible until renamed to its final name.
    let part = pics.join("big.jpg.part");
    std::fs::write(&part, b"half").unwrap();
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(live(&e, f).len(), 1, ".part files are skipped");
    let done = pics.join("big.jpg");
    std::fs::rename(&part, &done).unwrap();
    wait_for("finished download indexed", 15, || live(&e, f).contains(&done));

    // Rename inside the folder: same entry, new path.
    let renamed = pics.join("renamed.png");
    std::fs::rename(&shot, &renamed).unwrap();
    wait_for("rename followed", 15, || live(&e, f) == vec![done.clone(), renamed.clone()]);

    // A folder with a photo is renamed: the photo stays published under its new path.
    let trip = pics.join("Trip");
    std::fs::create_dir(&trip).unwrap();
    let photo = trip.join("beach.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    wait_for("photo in a new folder indexed", 15, || live(&e, f).contains(&photo));
    let moved = pics.join("Trip 2026").join("beach.jpg");
    std::fs::rename(&trip, pics.join("Trip 2026")).unwrap();
    wait_for("folder rename followed", 15, || live(&e, f).contains(&moved));
    std::thread::sleep(std::time::Duration::from_secs(6));
    assert!(live(&e, f).contains(&moved), "the delayed reconcile must not withdraw it");
    std::fs::remove_dir_all(pics.join("Trip 2026")).unwrap();
    wait_for("folder delete reconciled", 15, || !live(&e, f).contains(&moved));

    // Moved out of the watched folder, and deleted: both withdraw the entry.
    let outside = d.path().join("elsewhere.png");
    std::fs::rename(&renamed, &outside).unwrap();
    std::fs::remove_file(&done).unwrap();
    wait_for("moves out and deletes reconciled", 15, || live(&e, f).is_empty());

    // Files hashed (and thumbnails tried) along the way; nothing waits for hashing.
    assert!(e.core.store().files_needing_hash(10).unwrap().is_empty());
}

#[test]
fn unmounted_folder_keeps_its_files() {
    let d = tempfile::tempdir().unwrap();
    let disk = d.path().join("Disk");
    std::fs::create_dir(&disk).unwrap();
    let (e, folders) = engine(d.path(), &[(&disk, Role::Media)]);
    let f = &folders[0];
    std::thread::sleep(Duration::from_millis(500));
    let a = disk.join("a.jpg");
    std::fs::write(&a, b"a").unwrap();
    wait_for("indexed", 15, || live(&e, f) == vec![a.clone()]);
    // The whole folder disappears (like an unmounted disk): its entries must stay.
    std::fs::remove_dir_all(&disk).unwrap();
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(live(&e, f), vec![a]);
}

#[test]
fn signing_out_leaves_no_state() {
    let d = tempfile::tempdir().unwrap();
    let paths = Paths::under(d.path());
    let open = || Engine::open(paths.clone(), "http://127.0.0.1:9", KeySource::Fixed([3; 32]));
    let e = open().unwrap();
    let device = e.core.device_id();
    // As on sign-out: the database is still open, which keeps Windows from deleting it.
    Engine::wipe(&paths);
    if cfg!(windows) {
        assert!(open().is_err(), "the signed-out state is never opened again");
    }
    drop(e);
    // As the next start does.
    Engine::finish_wipe(&paths).unwrap();
    assert!(!Engine::has_state(&paths));
    assert_ne!(open().unwrap().core.device_id(), device, "a new device");
    Engine::finish_wipe(&paths).unwrap();
    assert!(Engine::has_state(&paths), "only wiped once");
}
