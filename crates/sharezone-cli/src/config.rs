//! Where the CLI keeps its files, and its settings.
//!
//! Normally `~/.config/sharezone-cli/config.json` and `~/.local/share/sharezone-cli/`. With
//! `SHAREZONE_CLI_HOME=<dir>` everything lives under that folder instead, and the service is
//! written there but never handed to systemd (tests and dry runs).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_SERVER: &str = "https://sharezone.flander.dev";

pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    /// Where the systemd user unit goes.
    pub systemd_dir: PathBuf,
    /// Test mode: systemd is never called.
    pub test: bool,
}

impl Paths {
    pub fn resolve() -> Result<Self> {
        if let Some(root) = non_empty("SHAREZONE_CLI_HOME") {
            let root = PathBuf::from(root);
            return Ok(Self {
                config_dir: root.join("config"),
                data_dir: root.join("data"),
                systemd_dir: root.join("systemd/user"),
                test: true,
            });
        }
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
        let config = non_empty("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let data = non_empty("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
        Ok(Self {
            config_dir: config.join("sharezone-cli"),
            data_dir: data.join("sharezone-cli"),
            systemd_dir: config.join("systemd/user"),
            test: false,
        })
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }
    pub fn db(&self) -> PathBuf {
        self.data_dir.join("state.db")
    }
    pub fn seen_file(&self) -> PathBuf {
        self.data_dir.join("seen.json")
    }
    pub fn downloads(&self) -> PathBuf {
        self.data_dir.join("downloads")
    }
    pub fn unit_file(&self) -> PathBuf {
        self.systemd_dir.join(UNIT)
    }
}

pub const UNIT: &str = "sharezone-cli.service";

fn non_empty(var: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(var).filter(|v| !v.is_empty())
}

/// A folder whose new files are shared to one zone.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Folder {
    pub path: PathBuf,
    /// Zone id (UUID).
    pub zone: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub server: String,
    pub username: Option<String>,
    pub device_name: Option<String>,
    /// Who gets files without a prompt: `own_auto` (default) or `always_auto`. Headless, nobody
    /// can answer a prompt, so requests that need one simply stay open.
    pub policy: String,
    pub folders: Vec<Folder>,
}

impl Default for Config {
    fn default() -> Self {
        Self { server: DEFAULT_SERVER.into(), username: None, device_name: None, policy: "own_auto".into(), folders: vec![] }
    }
}

impl Config {
    pub fn load(paths: &Paths) -> Result<Self> {
        match std::fs::read(paths.config_file()) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("the config file is damaged"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).context("reading the config file"),
        }
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        std::fs::create_dir_all(&paths.config_dir)?;
        restrict(&paths.config_dir, 0o700);
        let tmp = paths.config_dir.join("config.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        restrict(&tmp, 0o600);
        std::fs::rename(&tmp, paths.config_file())?;
        Ok(())
    }
}

/// Paths of files already looked at in the watched folders (published or taken as they were).
pub fn load_seen(paths: &Paths) -> BTreeSet<String> {
    std::fs::read(paths.seen_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_seen(paths: &Paths, seen: &BTreeSet<String>) -> Result<()> {
    std::fs::create_dir_all(&paths.data_dir)?;
    restrict(&paths.data_dir, 0o700);
    std::fs::write(paths.seen_file(), serde_json::to_vec(seen)?)?;
    Ok(())
}

#[cfg(unix)]
pub fn restrict(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
pub fn restrict(_: &Path, _: u32) {}
