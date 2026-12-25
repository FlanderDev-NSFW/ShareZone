//! What the zones have to say to someone who isn't looking at the window, and what they have to
//! know about the computer: its battery, network and sleep.

use std::sync::Arc;

use sharezone_accountless::hub::Event;
use sharezone_core::Conditions;
use tokio::sync::mpsc;

use super::{Cmd, Engine};
use crate::platform;

pub(super) async fn run(e: Arc<Engine>, mut events: mpsc::UnboundedReceiver<Event>) {
    tokio::spawn(watch_sleep(e.clone()));
    let (mut news, mut progress) = (e.hub.news(), e.hub.progress());
    loop {
        tokio::select! {
            Some(ev) = events.recv() => tell(&e, ev),
            Ok(()) = news.changed() => e.bump(),
            Ok(()) = progress.changed() => e.status.send_modify(|s| s.progress += 1),
            else => return,
        }
    }
}

fn tell(e: &Arc<Engine>, ev: Event) {
    if !e.settings().notifications {
        return;
    }
    match ev {
        Event::Question { transfer, who, file } => ask(e, transfer, who, file),
        Event::Compare { who, zone } => {
            platform::notify(&format!("{who} opened your link"), &format!("Open ShareZone to compare the code and let them into “{zone}”."))
        }
        Event::Removed { zone } => platform::notify("You're no longer in a zone", &format!("Someone removed you or this computer from “{zone}”.")),
        Event::NewWords { made_on } => platform::notify("New recovery words", &format!("They were made on your device “{made_on}”. Open ShareZone to say whether that was you.")),
        Event::Copied { zone } => platform::notify("Copied to another device", &format!("ShareZone's data from here is also in use on another device. In “{zone}”, this one is a device of its own now, marked as a copy.")),
    }
}

/// "<who> wants <file>" with Send and Decline. Waiting for the click blocks, so it runs on its
/// own thread; a dismissed notification leaves the question in the window.
fn ask(e: &Arc<Engine>, transfer: u64, who: String, file: String) {
    let e = e.clone();
    std::thread::spawn(move || {
        if let Some(yes) = platform::ask(&format!("{who} wants a file"), &file) {
            e.hub.decide(transfer, yes);
        }
    });
}

/// The machine's situation for the request policy: metered network and a low battery (≤ 15 %
/// and discharging). Unknown counts as "no".
pub async fn conditions() -> Conditions {
    Conditions { metered: platform::metered().await, low_battery: platform::low_battery() }
}

/// Say goodbye before suspend; after resume come back and catch up (the clock-jump check in the
/// background loop stays as a fallback).
async fn watch_sleep(e: Arc<Engine>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(platform::watch_sleep(tx));
    while let Some(sleeping) = rx.recv().await {
        if sleeping {
            tracing::info!("suspending: saying goodbye");
            e.hub.sleep().await;
        } else {
            tracing::info!("resumed: reconnecting");
            e.hub.wake();
            e.send(Cmd::Resumed);
        }
    }
}
