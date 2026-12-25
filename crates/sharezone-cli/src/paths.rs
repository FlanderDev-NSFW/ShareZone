//! Where the CLI keeps its files, and what the version with accounts left there.
//!
//! Normally `~/.config/sharezone-cli/` and `~/.local/share/sharezone-cli/`. With
//! `SHAREZONE_CLI_HOME=<dir>` everything lives under that folder instead, and the service is
//! written there but never handed to systemd (tests and dry runs).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

pub const DEFAULT_SERVER: &str = "https://sharezone.flander.dev";
pub const UNIT: &str = "sharezone-cli.service";

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    /// Where the systemd user unit goes.
    pub systemd_dir: PathBuf,
    /// Test mode: systemd is never called.
    pub test: bool,
}

/// What counts of the settings of the version with accounts (until 0.6): the folders, whose zone
/// ids mean nothing any more, the server, and who gets files without being asked.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Old {
    pub server: String,
    pub policy: String,
    pub folders: Vec<OldFolder>,
}

#[derive(Debug, Deserialize)]
pub struct OldFolder {
    pub path: PathBuf,
}

impl Paths {
    pub fn resolve() -> Result<Self> {
        if let Some(root) = non_empty("SHAREZONE_CLI_HOME") {
            // Absolute, since the service's unit names it.
            return Ok(Self::under(&std::path::absolute(root)?));
        }
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
        let config = non_empty("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let data = non_empty("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
        Ok(Self { config_dir: config.join("sharezone-cli"), data_dir: data.join("sharezone-cli"), systemd_dir: config.join("systemd/user"), test: false })
    }

    pub fn under(root: &Path) -> Self {
        Self { config_dir: root.join("config"), data_dir: root.join("data"), systemd_dir: root.join("systemd/user"), test: true }
    }

    /// For this user only: whoever gets at the data can take this device's place.
    pub fn create(&self) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&self.data_dir).and_then(|()| std::fs::set_permissions(&self.data_dir, std::fs::Permissions::from_mode(0o700))).with_context(|| format!("the data folder {}", self.data_dir.display()))
    }

    /// Everything about the zones and this device's files.
    pub fn dbs(&self) -> [PathBuf; 2] {
        [self.data_dir.join("zones.db"), self.data_dir.join("index.db")]
    }

    /// Where whoever has the zones open listens for the others.
    pub fn socket(&self) -> PathBuf {
        self.data_dir.join("socket")
    }

    /// Held by whoever has the zones open.
    pub fn lock(&self) -> PathBuf {
        self.data_dir.join("lock")
    }

    pub fn received(&self) -> PathBuf {
        self.data_dir.join("downloads")
    }

    pub fn unit_file(&self) -> PathBuf {
        self.systemd_dir.join(UNIT)
    }

    /// The account, devices and lists of the version with accounts. Neither read nor deleted.
    pub fn old_db(&self) -> PathBuf {
        self.data_dir.join("state.db")
    }

    pub fn old_config(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    /// Has no secrets in it.
    pub fn old(&self) -> Option<Old> {
        serde_json::from_slice(&std::fs::read(self.old_config()).ok()?).ok()
    }
}

fn non_empty(var: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(var).filter(|v| !v.is_empty())
}

pub fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "this machine".into())
}

/// As the user typed it.
pub fn expand(typed: &str) -> PathBuf {
    match (typed.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(typed),
    }
}
