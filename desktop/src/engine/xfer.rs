//! Transfers on the desktop (DESIGN.md §12.4): the event stream, serving requests, ask
//! notifications, and suspend handling. The transfer engine itself is the core's.

use std::sync::Arc;
use std::time::Duration;

use futures_lite::StreamExt;
use sharezone_core::events::{self, StreamEvent};
use sharezone_core::{Conditions, ServeOutcome, transfer::Phase};
use sharezone_proto::{EventKind, RequestId};
use tokio::sync::mpsc;

use super::{Cmd, Engine};

/// Keep the WebSocket open while the app runs: serve requests, and sync on zone events.
pub(super) async fn run(e: Arc<Engine>) {
    if let Err(err) = e.transfers.go_online().await {
        tracing::warn!("going online: {}", super::short(err));
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stream = tokio::spawn(events::run(e.core.clone(), tx));
    tokio::spawn(watch_sleep(e.clone()));
    while let Some(ev) = rx.recv().await {
        match ev {
            StreamEvent::Connected { .. } => {
                e.status.send_modify(|s| s.live = true);
                // Missed while offline: requests still open, and whatever changed meanwhile.
                if let Ok(ids) = e.transfers.incoming_requests().await {
                    for id in ids {
                        serve(&e, id);
                    }
                }
                e.send(Cmd::SyncSoon);
            }
            StreamEvent::Disconnected(why) => {
                tracing::debug!("event stream lost: {why}");
                e.status.send_modify(|s| s.live = false);
            }
            StreamEvent::Event(ev) => {
                {
                    // A revoked device: zone owners rotate the key (talks to the server).
                    let (core, ev) = (e.core.clone(), ev.clone());
                    tokio::spawn(async move { core.handle_event(&ev).await });
                }
                if let Some(id) = e.transfers.on_event(&ev) {
                    serve(&e, id);
                }
                match ev.kind {
                    EventKind::EntryAdded | EventKind::EntryDeleted | EventKind::RosterChanged | EventKind::ZoneUpdated | EventKind::KeysUpdated | EventKind::DeviceChanged => e.send(Cmd::SyncSoon),
                    EventKind::RequestIncoming | EventKind::RequestUpdated => {}
                }
            }
        }
    }
    stream.abort();
}

/// Auto-pull (DESIGN.md §6.4): download new entries of zones set to do so, one after another,
/// when the Wi-Fi and battery rules allow it. Runs after each sync; one run at a time.
pub(super) fn auto_pull(e: &Arc<Engine>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    let Ok(list) = e.core.auto_pull_candidates() else { return };
    if list.is_empty() || RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let e = e.clone();
    tokio::spawn(async move {
        let p = e.transfers.prefs().unwrap_or_default();
        let c = conditions().await;
        if !((p.wifi_only && c.metered) || (p.pause_on_low_battery && c.low_battery)) {
            for (zone, entry, _) in list {
                let busy = e.transfers.list().iter().any(|t| t.entry_id == entry && !matches!(t.phase, Phase::Done { .. } | Phase::Failed(_)));
                if busy {
                    continue;
                }
                match e.transfers.download(&zone, &entry).await {
                    Ok(_) => tracing::info!("auto-pull: received an entry"),
                    Err(err) => tracing::info!("auto-pull: {}", super::short(err)),
                }
            }
        }
        RUNNING.store(false, Ordering::Release);
    });
}

/// Serve a request in the background; asks the user through a notification when the policy
/// wants a decision (the app's window shows the same question).
pub(super) fn serve(e: &Arc<Engine>, id: RequestId) {
    let e = e.clone();
    tokio::spawn(async move {
        match e.transfers.serve(&id, conditions().await).await {
            Ok(ServeOutcome::NeedsDecision) => ask(&e, id),
            Ok(ServeOutcome::NotSent(why)) => tracing::info!("request not sent: {}", super::short(why)),
            Ok(_) => {}
            Err(err) => tracing::warn!("serving a request: {}", super::short(err)),
        }
    });
}

pub(super) async fn decide(e: &Arc<Engine>, id: RequestId, yes: bool) -> Result<(), String> {
    match e.transfers.decide(&id, yes, conditions().await).await.map_err(super::short)? {
        ServeOutcome::NotSent(why) if yes => Err(why),
        _ => Ok(()),
    }
}

/// "<who> wants <file>" with Send and Decline. Waiting for the click blocks, so it runs on its
/// own thread; a dismissed notification leaves the question in the window.
fn ask(e: &Arc<Engine>, id: RequestId) {
    if !e.settings().notifications {
        return;
    }
    let Some(t) = e.transfers.list().into_iter().find(|t| t.request_id == id) else { return };
    let who = if t.peer.is_empty() { "Another device".to_string() } else { t.peer.clone() };
    let e = e.clone();
    std::thread::spawn(move || {
        let shown = notify_rust::Notification::new()
            .appname("ShareZone")
            .icon("dev.sharezone.ShareZone")
            .summary(&format!("{who} wants a file"))
            .body(&t.name)
            .action("send", "Send")
            .action("decline", "Decline")
            .timeout(notify_rust::Timeout::Never)
            .show();
        let Ok(handle) = shown else { return };
        let mut choice = None;
        handle.wait_for_action(|a| {
            choice = match a {
                "send" => Some(true),
                "decline" => Some(false),
                _ => None,
            }
        });
        if let Some(yes) = choice {
            let e2 = e.clone();
            e.spawn(async move {
                if let Err(why) = decide(&e2, id, yes).await {
                    tracing::info!("decision not carried out: {}", super::short(why));
                }
            });
        }
    });
}

/// The machine's situation for the request policy: metered network (NetworkManager) and a low
/// battery (≤ 15 % and discharging). Unknown counts as "no".
pub async fn conditions() -> Conditions {
    Conditions { metered: metered().await, low_battery: low_battery() }
}

async fn metered() -> bool {
    let probe = async {
        let conn = zbus::Connection::system().await.ok()?;
        let nm = zbus::Proxy::new(&conn, "org.freedesktop.NetworkManager", "/org/freedesktop/NetworkManager", "org.freedesktop.NetworkManager").await.ok()?;
        nm.get_property::<u32>("Metered").await.ok()
    };
    // NMMetered: 1 = yes, 3 = guessed yes.
    matches!(tokio::time::timeout(Duration::from_secs(2), probe).await, Ok(Some(1 | 3)))
}

fn low_battery() -> bool {
    let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") else { return false };
    dir.flatten().any(|d| {
        let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap_or_default().trim().to_string();
        read("type") == "Battery" && read("status") == "Discharging" && read("capacity").parse::<u32>().is_ok_and(|c| c <= 15)
    })
}

/// logind's PrepareForSleep: close connections before suspend; after resume publish the new
/// address and catch up (the clock-jump check in the background loop stays as a fallback).
async fn watch_sleep(e: Arc<Engine>) {
    let res: zbus::Result<()> = async {
        let conn = zbus::Connection::system().await?;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.login1")
            .interface("org.freedesktop.login1.Manager")
            .member("PrepareForSleep")
            .build()?;
        let mut signals = zbus::MessageStream::for_match_rule(rule, &conn, None).await?;
        while let Some(msg) = signals.next().await {
            let Ok(sleeping) = msg?.body().deserialize::<bool>() else { continue };
            if sleeping {
                tracing::info!("suspending: closing connections");
                e.transfers.shutdown().await;
            } else {
                tracing::info!("resumed: reconnecting");
                if let Err(err) = e.transfers.go_online().await {
                    tracing::warn!("going online after resume: {}", super::short(err));
                }
                e.send(Cmd::Resumed);
            }
        }
        Ok(())
    }
    .await;
    if let Err(err) = res {
        tracing::info!("no suspend notifications (logind): {err}");
    }
}
