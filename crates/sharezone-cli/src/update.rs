//! Updating the CLI itself from the GitHub release (DESIGN.md §13). The shared updater does the
//! download, the checksum and the replacement; this restarts the service if it runs.

use anyhow::{Result, bail};
use sharezone_update as up;

use crate::config::Paths;
use crate::service;

/// Where the update service is. `SHAREZONE_UPDATE_API` points tests at a local server.
fn api() -> String {
    std::env::var("SHAREZONE_UPDATE_API").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| up::DEFAULT_API.to_string())
}

/// Linux asset name for this machine, e.g. `sharezone-cli-0.6.0-linux-x86_64.tar.gz`.
pub fn asset_name(version: &str) -> Result<String> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        other => bail!("no CLI build for {other} yet"),
    };
    Ok(format!("sharezone-cli-{version}-linux-{arch}.tar.gz"))
}

/// Check for a newer release, without changing anything.
pub async fn check() -> Result<Option<String>> {
    let http = up::client()?;
    Ok(up::latest(&http, &api(), up::REPO, up::CURRENT).await?.map(|r| r.tag))
}

/// Download, verify and install the newest release. Returns the new version, or None when the
/// installed one is current.
pub async fn install(paths: &Paths) -> Result<Option<String>> {
    let http = up::client()?;
    let exe = std::env::current_exe()?;
    let work = paths.data_dir.join("updates");
    let new = up::install_release(&http, &api(), up::REPO, up::CURRENT, asset_name, "sharezone-cli", &exe, &work).await?;
    if new.is_some() {
        restart_if_running(paths)?;
    }
    Ok(new)
}

/// Put back the previous binary (from the last update) and restart the service.
pub fn rollback(paths: &Paths) -> Result<bool> {
    let exe = std::env::current_exe()?;
    let done = up::rollback_program(&exe)?;
    if done {
        restart_if_running(paths)?;
    }
    Ok(done)
}

fn restart_if_running(paths: &Paths) -> Result<()> {
    let (_, active) = service::state(paths);
    if active == "active" {
        service::control(paths, "restart")?;
    }
    Ok(())
}
