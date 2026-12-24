//! `sharezone-cli daemon`: what the service runs. Stays connected, publishes new files from the
//! watched folders, syncs the zones, and answers requests for files it published.
//!
//! Logs say how many files and requests, never their names or paths.

use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail};
use sharezone_core::{Conditions, PathOpener, RequestPolicy, ServeOutcome, TransferConfig, TransferPrefs, Transfers, events::{self, StreamEvent}};
use sharezone_proto::EventKind;
use tokio::sync::mpsc;

use crate::config::{Config, Paths};
use crate::device;

/// After news, sync this soon; more news within it leads to one sync.
const SOON: Duration = Duration::from_millis(700);

pub async fn run(paths: &Paths) -> Result<()> {
    let cfg = Config::load(paths)?;
    let core = device::open(paths, &cfg)?;
    if !core.is_signed_in() {
        bail!("not signed in: run sharezone-cli login first");
    }
    let state = core.device_state().await?;
    if state.as_str() != "active" {
        bail!("this device is {}: approve it from another device of yours first", state.as_str());
    }
    let policy = match cfg.policy.as_str() {
        "always_auto" => RequestPolicy::AlwaysAuto,
        _ => RequestPolicy::OwnAuto,
    };
    let transfers = Transfers::new(
        core.clone(),
        TransferConfig { relay_url: Some(cfg.server.clone()), download_dir: paths.downloads() },
        Arc::new(PathOpener),
    );
    transfers.set_prefs(TransferPrefs { policy, ..TransferPrefs::default() })?;
    transfers.go_online().await?;
    log("online");

    let (tx, mut rx) = mpsc::unbounded_channel();
    let events = tokio::spawn(events::run(core.clone(), tx));
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    let mut stop = Box::pin(stopped());

    loop {
        tokio::select! {
            _ = stop.as_mut() => break,
            _ = tick.tick() => {
                // Config is read again each round, so folders added in the UI apply without a restart.
                let cfg = Config::load(paths).unwrap_or_else(|_| cfg.clone());
                match device::scan_and_sync(paths, &cfg, &core).await {
                    Ok((0, _)) => {}
                    Ok((published, synced)) => log(&format!("published {published} new file(s); {synced} zone(s) synced")),
                    Err(e) => log(&format!("sync failed: {e:#}")),
                }
            }
            ev = rx.recv() => match ev {
                Some(StreamEvent::Event(e)) => {
                    core.handle_event(&e).await;
                    if let Some(id) = transfers.on_event(&e) {
                        serve_later(transfers.clone(), id);
                    }
                    if !matches!(e.kind, EventKind::RequestIncoming | EventKind::RequestUpdated) {
                        tick.reset_after(SOON);
                    }
                }
                Some(StreamEvent::Connected { .. }) => {
                    log("connected to the server");
                    // Missed while offline: requests still open, and other devices' lists.
                    for id in transfers.incoming_requests().await.unwrap_or_default() {
                        serve_later(transfers.clone(), id);
                    }
                    tick.reset_after(SOON);
                }
                Some(StreamEvent::Disconnected(_)) => log("connection lost; reconnecting"),
                None => break,
            },
        }
    }
    events.abort();
    transfers.shutdown().await;
    log("stopped");
    Ok(())
}

/// Ctrl+C, or how systemd stops the service.
async fn stopped() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn serve_later(transfers: Arc<Transfers>, id: sharezone_proto::RequestId) {
    tokio::spawn(async move {
        match transfers.serve(&id, Conditions::default()).await {
            Ok(ServeOutcome::Sent) => log("sent a file to another device"),
            Ok(ServeOutcome::NeedsDecision) => log("a request from someone else needs a decision; headless, it stays open"),
            Ok(ServeOutcome::NotSent(reason)) => log(&format!("request not sent: {reason}")),
            Ok(ServeOutcome::Skipped) => {}
            Err(e) => log(&format!("request failed: {e}")),
        }
    });
}

fn log(msg: &str) {
    eprintln!("sharezone-cli: {msg}");
}
