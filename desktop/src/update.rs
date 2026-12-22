//! Updates from the GitHub release (DESIGN.md §13). The app checks once at start and logs it;
//! `sharezone --update-check` and `sharezone --update` do the same from the terminal, without
//! opening a window.

use std::path::Path;

use anyhow::Result;
use sharezone_update as up;

fn api() -> String {
    std::env::var("SHAREZONE_UPDATE_API").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| up::DEFAULT_API.to_string())
}

/// Linux archive name for a version. Windows updates come with the installer (not built yet).
fn linux_archive(version: &str) -> Result<String> {
    Ok(format!("ShareZone-{version}-linux-x86_64.tar.gz"))
}

/// Terminal mode: `install` replaces this program with the newest release, otherwise only checks.
pub fn headless(install: bool, data: &Path) -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let http = up::client()?;
        if !install {
            match up::latest(&http, &api(), up::REPO, up::CURRENT).await? {
                Some(r) => println!("{} is available; run sharezone --update", r.tag),
                None => println!("up to date ({})", up::CURRENT),
            }
            return Ok(());
        }
        install_now(&http, data).await.map(|v| match v {
            Some(v) => println!("updated to {v}; start ShareZone again"),
            None => println!("up to date ({})", up::CURRENT),
        })
    })
}

#[cfg(unix)]
async fn install_now(http: &up::reqwest::Client, data: &Path) -> Result<Option<String>> {
    let exe = std::env::current_exe()?;
    up::install_release(http, &api(), up::REPO, up::CURRENT, linux_archive, "sharezone", &exe, &data.join("updates")).await
}

#[cfg(not(unix))]
async fn install_now(_: &up::reqwest::Client, _: &Path) -> Result<Option<String>> {
    anyhow::bail!("on Windows, updates come with the installer; check with --update-check")
}

/// Log, once at start, that a newer release exists. Never installs anything.
pub fn check_in_background() {
    std::thread::spawn(|| {
        let Ok(rt) = tokio::runtime::Runtime::new() else { return };
        rt.block_on(async {
            let Ok(http) = up::client() else { return };
            match up::latest(&http, &api(), up::REPO, up::CURRENT).await {
                Ok(Some(r)) => tracing::info!("update available: {} (run sharezone --update)", r.tag),
                Ok(None) => tracing::info!("up to date ({})", up::CURRENT),
                Err(e) => tracing::info!("update check skipped: {e:#}"),
            }
        });
    });
}
