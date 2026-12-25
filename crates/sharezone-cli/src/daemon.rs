//! `sharezone-cli daemon`: what the service runs. Keeps the zones open, shares new files from the
//! watched folders, hands out files, and does what commands and the terminal UI ask for.
//!
//! Logs say how many files and requests, never their names or paths.

use std::time::Duration;

use anyhow::Result;
use sharezone_core::RequestPolicy;

use crate::node::{self, Node};
use crate::paths::Paths;
use crate::text;

pub async fn run(paths: &Paths) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_env("SHAREZONE_LOG").unwrap_or_else(|_| "warn,sharezone_cli=info,sharezone_accountless=info".into());
    // The journal has the time already.
    tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_target(false).without_time().with_writer(std::io::stderr).init();
    let mut stop = Box::pin(stopped());
    let lock = tokio::select! {
        l = turn(paths) => l?,
        _ = stop.as_mut() => return Ok(()),
    };
    let node = Node::open(paths, lock, true).await?;
    let s = node.state();
    tracing::info!("started, version {}: {} zone(s), {} watched folder(s)", crate::wire::VERSION, s.zones.len(), s.folders.len());
    if s.me.is_none() && s.old {
        text::moved_on(s.folders.len()).iter().for_each(|l| tracing::warn!("{l}"));
    } else if s.me.is_none() {
        tracing::info!("not set up yet: run `sharezone-cli join <link>` or `sharezone-cli setup`");
    } else if s.prefs.policy != RequestPolicy::AlwaysAuto {
        tracing::info!("requests for files: {}", text::policy(s.prefs.policy));
    }
    if s.homeless() > 0 && s.me.is_some() {
        tracing::warn!("{} watched folder(s) without a zone: `sharezone-cli folders`", s.homeless());
    }
    for (_, why) in &s.broken {
        tracing::error!("a zone can't be opened: {why}");
    }
    // Without zones, there's just nothing to do until a command makes or joins one.
    node.work();
    stop.await;
    node.close().await;
    tracing::info!("stopped");
    Ok(())
}

/// Until no other program has the zones open.
async fn turn(paths: &Paths) -> Result<std::fs::File> {
    let mut told = false;
    loop {
        if let Some(l) = node::lock(paths)? {
            return Ok(l);
        }
        if !std::mem::replace(&mut told, true) {
            tracing::info!("another sharezone-cli has the zones open; waiting until it ends");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Ctrl+C, a closed terminal, or how systemd stops the service.
pub async fn stopped() {
    use tokio::signal::unix::{SignalKind, signal};
    let one = |k: SignalKind| async move {
        match signal(k) {
            Ok(mut s) => drop(s.recv().await),
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = one(SignalKind::terminate()) => {}
        _ = one(SignalKind::interrupt()) => {}
        _ = one(SignalKind::hangup()) => {}
    }
}
