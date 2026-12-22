//! Shared actions: opening the device, signing in, approving, syncing and publishing.
//! Used by the command line, the terminal UI and the background service.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use sharezone_core::Core;
use sharezone_proto::{DeviceState, Platform};

use crate::config::{Config, Paths, load_seen, restrict, save_seen};
use crate::scan::scan_folder;

pub fn platform() -> Platform {
    if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::Macos
    } else {
        Platform::Linux
    }
}

/// Open the local device (its database and key). Needs a server address in the config.
pub fn open(paths: &Paths, cfg: &Config) -> Result<Arc<Core>> {
    if cfg.server.is_empty() {
        bail!("no server set: sign in first");
    }
    std::fs::create_dir_all(&paths.data_dir)?;
    restrict(&paths.data_dir, 0o700);
    let db = paths.db();
    let core = Core::open(Some(&db), &cfg.server).context("opening the local database")?;
    restrict(&db, 0o600);
    Ok(Arc::new(core))
}

/// Sign this device in. The device is pending until another of your devices approves it.
pub async fn login(paths: &Paths, cfg: &mut Config, server: &str, user: &str, password: &str, name: &str) -> Result<DeviceState> {
    cfg.server = server.trim_end_matches('/').to_string();
    let core = open(paths, cfg)?;
    let state = core.login(user, password, name, platform()).await.context("signing in")?;
    cfg.username = Some(user.to_string());
    cfg.device_name = Some(name.to_string());
    cfg.save(paths)?;
    Ok(state)
}

/// Approve a pending device of yours by the 6-digit code it shows. Returns its name.
pub async fn approve_by_code(core: &Core, code: &str) -> Result<String> {
    let code = code.trim();
    let matches: Vec<_> = core
        .own_devices()
        .await?
        .into_iter()
        .filter(|d| d.info.state.as_str() == "pending" && d.link_code == code)
        .collect();
    match matches.as_slice() {
        [one] => {
            core.approve_device(&one.info.id, &one.info.name).await?;
            Ok(one.info.name.clone())
        }
        [] => bail!("no pending device shows that code"),
        _ => bail!("several pending devices show that code: approve them in the ShareZone app instead"),
    }
}

/// Publish new files from the watched folders, then sync every zone.
/// Returns (files published, zones synced).
pub async fn scan_and_sync(paths: &Paths, cfg: &Config, core: &Core) -> Result<(usize, usize)> {
    let mut seen = load_seen(paths);
    let mut published = 0;
    for folder in &cfg.folders {
        // Folder by position only: names and paths stay out of the output.
        match scan_folder(core, folder, &mut seen, false) {
            Ok(r) => published += r.published,
            Err(_) => eprintln!("a watched folder can't be read"),
        }
    }
    save_seen(paths, &seen)?;
    let synced = core.sync_all().await?.values().filter(|r| r.is_ok()).count();
    Ok((published, synced))
}
