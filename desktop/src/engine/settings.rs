//! Desktop settings, kept next to the file index (DESIGN.md §12.1), and where the app's
//! files go.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sharezone_core::store::Store;

use crate::platform;

const KEY: &str = "desktop.settings";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Pictures, Videos, or a folder the user added: images and videos only.
    Media,
    /// The Download folder: every file.
    Downloads,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Random, stable: the index volume is `fs:<id>`.
    pub id: String,
    pub path: PathBuf,
    pub role: Role,
    /// The filesystem (`st_dev`, volume serial number) when the folder was added. A different device means an unmounted or replaced
    /// folder, which must not be reconciled (§12.2).
    pub dev: u64,
}

impl Folder {
    pub fn new(path: PathBuf, role: Role) -> Option<Self> {
        let dev = platform::volume_of(&path).filter(|_| path.is_dir())?;
        Some(Self { id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(), path, role, dev })
    }

    pub fn volume(&self) -> String {
        format!("fs:{}", self.id)
    }

    /// Present, a directory, and still on the same device.
    pub fn available(&self) -> bool {
        self.path.is_dir() && platform::volume_of(&self.path) == Some(self.dev)
    }
}

/// Light or dark colors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Whatever the desktop is set to, changing along with it.
    #[default]
    System,
    Light,
    Dark,
}

/// Fields added after 0.6.1 need `#[serde(default)]`: settings that don't parse are replaced by
/// the defaults, which would drop the user's folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub folders: Vec<Folder>,
    pub autostart: bool,
    pub notifications: bool,
    #[serde(default)]
    pub theme: Theme,
}

impl Settings {
    /// The user's Pictures, Videos and Download folders (wherever they were moved or whatever
    /// they are called: `user-dirs.dirs` on Linux, known folders on Windows). A
    /// profile under one folder ([`Paths::under`]) watches its own `Pictures`, `Videos` and
    /// `Download` instead, never the user's.
    pub fn defaults(paths: &Paths) -> Self {
        let mut folders = Vec::new();
        let dirs = match &paths.media_root {
            Some(r) => {
                for d in ["Pictures", "Videos", "Download"] {
                    let _ = std::fs::create_dir_all(r.join(d));
                }
                [Some(r.join("Pictures")), Some(r.join("Videos")), Some(r.join("Download"))]
            }
            None => [dirs::picture_dir(), dirs::video_dir(), dirs::download_dir()],
        };
        for (dir, role) in dirs.into_iter().zip([Role::Media, Role::Media, Role::Downloads]) {
            if let Some(f) = dir.and_then(|d| Folder::new(d, role))
                && !folders.iter().any(|x: &Folder| x.path == f.path)
            {
                folders.push(f);
            }
        }
        // A separate profile never starts at login: the autostart entry is the user's.
        Self { folders, autostart: paths.media_root.is_none(), notifications: true, theme: Theme::System }
    }

    pub fn load(store: &Store, paths: &Paths) -> Self {
        store
            .get(KEY)
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| {
                let s = Self::defaults(paths);
                s.save(store);
                s
            })
    }

    pub fn save(&self, store: &Store) {
        if let Err(e) = store.set(KEY, &serde_json::to_vec(self).expect("settings serialize")) {
            tracing::warn!("saving settings failed: {e}");
        }
    }
}

/// Where the desktop app keeps its files.
#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
    pub runtime: PathBuf,
    /// Set for a profile under one folder: its default watched folders live here too.
    pub media_root: Option<PathBuf>,
}

impl Paths {
    /// `%LOCALAPPDATA%\\ShareZone`: not the roaming folder, the device key belongs to this
    /// computer.
    #[cfg(windows)]
    pub fn user() -> Self {
        let root = dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("ShareZone");
        Self { data: root.join("data"), config: root.join("config"), state: root.join("logs"), runtime: root, media_root: None }
    }

    /// XDG base directories.
    #[cfg(not(windows))]
    pub fn user() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        Self {
            data: dirs::data_dir().unwrap_or_else(|| home.join(".local/share")).join("sharezone"),
            config: dirs::config_dir().unwrap_or_else(|| home.join(".config")).join("sharezone"),
            state: dirs::state_dir().unwrap_or_else(|| home.join(".local/state")).join("sharezone"),
            runtime: dirs::runtime_dir().unwrap_or_else(std::env::temp_dir),
            media_root: None,
        }
    }

    /// Everything under one folder (tests, or a second profile via `SHAREZONE_HOME`).
    pub fn under(root: &Path) -> Self {
        Self { data: root.join("data"), config: root.join("config"), state: root.join("state"), runtime: root.join("run"), media_root: Some(root.join("home")) }
    }

    /// The zones, and the index of this computer's files. (`state.db` was that of ShareZone with
    /// accounts, until 0.6.)
    pub fn dbs(&self) -> [PathBuf; 2] {
        [self.data.join("zones.db"), self.data.join("index.db")]
    }

    /// The server for new zones.
    pub fn server_file(&self) -> PathBuf {
        self.config.join("server")
    }

    /// Where the running instance listens (on Windows the name of its pipe is derived from this).
    pub fn socket(&self) -> PathBuf {
        self.runtime.join("sharezone.sock")
    }

    /// `Download/ShareZone` (the profile's own under [`Paths::under`]).
    pub fn received(&self) -> PathBuf {
        match &self.media_root {
            Some(r) => r.join("Download").join("ShareZone"),
            None => dirs::download_dir().unwrap_or_else(|| self.data.join("received")).join("ShareZone"),
        }
    }

    pub fn log(&self) -> PathBuf {
        self.state.join("sharezone.log")
    }

    pub fn create(&self) -> std::io::Result<()> {
        for d in [&self.data, &self.config, &self.state, &self.runtime] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}

static RECEIVED: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

/// Set by the engine to its profile's [`Paths::received`].
pub fn set_received_dir(p: PathBuf) {
    *RECEIVED.write().unwrap() = Some(p);
}

/// Received files land here (M6b) and are never detected as new local files.
pub fn received_dir() -> Option<PathBuf> {
    RECEIVED.read().unwrap().clone().or_else(|| dirs::download_dir().map(|d| d.join("ShareZone")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_before_the_theme_still_load() {
        let old = r#"{"folders":[{"id":"abc","path":"/home/u/Pictures","role":"media","dev":7}],"autostart":false,"notifications":true}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!((s.folders.len(), s.autostart, s.theme), (1, false, Theme::System));
    }
}
