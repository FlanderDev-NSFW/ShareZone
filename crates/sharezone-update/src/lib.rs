//! Update checks for ShareZone. Talks to the GitHub releases API, verifies every download
//! against the release's `SHA256SUMS`, and replaces a program file while keeping the old one.
//!
//! See DESIGN.md §13. Nothing here installs anything by itself: callers decide when.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// The HTTP client type the functions take, re-exported so callers don't need their own copy.
pub use reqwest;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const DEFAULT_API: &str = "https://api.github.com";
pub const REPO: &str = "FlanderDev-NSFW/ShareZone";
pub const SUMS: &str = "SHA256SUMS";

/// The version this build was made from.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// A GitHub release, reduced to what the updater needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: semver::Version,
    pub tag: String,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
}

#[derive(Deserialize)]
struct Json {
    tag_name: String,
    assets: Vec<JsonAsset>,
}

#[derive(Deserialize)]
struct JsonAsset {
    name: String,
    browser_download_url: String,
}

/// An HTTP client for update traffic: ring TLS and bundled roots, like the sync engine.
pub fn client() -> Result<reqwest::Client> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)]
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .user_agent(format!("sharezone-update/{CURRENT}"))
        .timeout(Duration::from_secs(60))
        .build()
        .context("building the HTTP client")
}

/// Ask the API for the newest release. `Ok(None)` when it isn't newer than `current`.
/// `api` is the API base (`DEFAULT_API` in the programs; a local server in tests).
pub async fn latest(http: &reqwest::Client, api: &str, repo: &str, current: &str) -> Result<Option<Release>> {
    let url = format!("{}/repos/{repo}/releases/latest", api.trim_end_matches('/'));
    let json: Json = http
        .get(&url)
        .header("accept", "application/vnd.github+json")
        .send()
        .await
        .context("asking for the latest release")?
        .error_for_status()
        .context("the release service refused the check")?
        .json()
        .await
        .context("reading the release list")?;
    let release = parse_release(json)?;
    let current = semver::Version::parse(current).context("this program's own version")?;
    Ok((release.version > current).then_some(release))
}

fn parse_release(json: Json) -> Result<Release> {
    let tag = json.tag_name;
    let version = semver::Version::parse(tag.trim_start_matches('v')).with_context(|| format!("the release tag {tag:?} isn't a version"))?;
    let assets = json.assets.into_iter().map(|a| Asset { name: a.name, url: a.browser_download_url }).collect();
    Ok(Release { version, tag, assets })
}

/// Parse `sha256sum` output: `<hex>  <name>` per line. Names may carry a leading `*`.
pub fn parse_sums(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (hash, name) = line.split_once(char::is_whitespace)?;
            let name = name.trim_start().trim_start_matches('*');
            (hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then(|| (name.to_string(), hash.to_ascii_lowercase()))
        })
        .collect()
}

/// Download `asset_name` of `release` into `dir` and check it against the release's SHA256SUMS.
/// Returns the verified file. A file that doesn't match is not kept and an error is returned.
pub async fn download_verified(http: &reqwest::Client, release: &Release, asset_name: &str, dir: &Path) -> Result<PathBuf> {
    let asset = release.assets.iter().find(|a| a.name == asset_name).with_context(|| format!("the release has no {asset_name}"))?;
    let sums_asset = release.assets.iter().find(|a| a.name == SUMS).context("the release has no SHA256SUMS")?;
    let sums = parse_sums(&get_text(http, &sums_asset.url).await?);
    let expected = sums.get(asset_name).with_context(|| format!("SHA256SUMS doesn't list {asset_name}"))?.clone();

    std::fs::create_dir_all(dir)?;
    let dest = dir.join(asset_name);
    let bytes = http.get(&asset.url).send().await?.error_for_status()?.bytes().await.context("downloading the update")?;
    let actual = hex::encode(Sha256::digest(&bytes));
    if actual != expected {
        bail!("the download doesn't match SHA256SUMS; it was not kept");
    }
    tokio::fs::write(&dest, &bytes).await?;
    Ok(dest)
}

async fn get_text(http: &reqwest::Client, url: &str) -> Result<String> {
    Ok(http.get(url).send().await?.error_for_status()?.text().await?)
}

/// Put `new` in place of `target`: copy beside it, mark it executable, keep the old file as
/// `<target>.prev`, then rename into place. Returns the path of the kept file.
#[cfg(unix)]
pub fn replace_program(new: &Path, target: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dir = target.parent().context("the program has no folder")?;
    std::fs::create_dir_all(dir)?;
    let staged = with_suffix(target, ".new");
    let prev = with_suffix(target, ".prev");
    std::fs::copy(new, &staged).context("copying the update next to the program")?;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    if target.exists() {
        std::fs::copy(target, &prev).context("keeping the previous program")?;
    }
    std::fs::rename(&staged, target).context("putting the update in place")?;
    Ok(prev)
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Put the kept program back, if one exists. Returns false when there is nothing to roll back to.
#[cfg(unix)]
pub fn rollback_program(target: &Path) -> Result<bool> {
    let prev = with_suffix(target, ".prev");
    if !prev.exists() {
        return Ok(false);
    }
    std::fs::rename(&prev, target).context("restoring the previous program")?;
    Ok(true)
}

/// Compare two version strings (leading `v` allowed).
pub fn is_newer(candidate: &str, current: &str) -> Result<bool> {
    let c = semver::Version::parse(candidate.trim_start_matches('v'))?;
    let k = semver::Version::parse(current.trim_start_matches('v'))?;
    Ok(c > k)
}

/// Check for a newer release and, if there is one, download its archive `asset_for(version)`,
/// verify it, unpack it, and put `binary` (a file inside the archive's folder) in place of
/// `target`. The previous program is kept as `<target>.prev`. Returns the new version, or
/// `None` when the installed one is current.
#[cfg(unix)]
pub async fn install_release(
    http: &reqwest::Client,
    api: &str,
    repo: &str,
    current: &str,
    asset_for: impl Fn(&str) -> Result<String>,
    binary: &str,
    target: &Path,
    work: &Path,
) -> Result<Option<String>> {
    let Some(release) = latest(http, api, repo, current).await? else {
        return Ok(None);
    };
    let version = release.version.to_string();
    let name = asset_for(&version)?;
    let archive = download_verified(http, &release, &name, work).await?;

    // Unpack into an empty folder; the archive is already verified.
    let unpack = work.join(format!("unpack-{version}"));
    let _ = std::fs::remove_dir_all(&unpack);
    std::fs::create_dir_all(&unpack)?;
    let status = std::process::Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(&unpack).status().context("unpacking the update")?;
    if !status.success() {
        bail!("the update archive could not be unpacked");
    }
    let new_bin = find_in(&unpack, binary)?;
    replace_program(&new_bin, target)?;
    let _ = std::fs::remove_dir_all(&unpack);
    let _ = std::fs::remove_file(&archive);
    Ok(Some(version))
}

/// The file `name` in `dir` or in one of its subfolders (archives have one top folder).
fn find_in(dir: &Path, name: &str) -> Result<PathBuf> {
    for entry in std::fs::read_dir(dir)? {
        let p = entry?.path();
        if p.is_dir() {
            let bin = p.join(name);
            if bin.is_file() {
                return Ok(bin);
            }
        }
    }
    bail!("the archive has no {name} program")
}
