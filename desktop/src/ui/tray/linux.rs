//! StatusNotifierItem via ksni. GNOME shows it with the AppIndicator extension; without a tray,
//! closing the window quits the app.

use std::time::Duration;

use ksni::TrayMethods;
use tokio::sync::{mpsc, watch};

use super::TrayState;
use crate::ui::UiMsg;
use sharezone_desktop::icon::icon_rgba;

struct SzTray {
    state: TrayState,
    tx: mpsc::UnboundedSender<UiMsg>,
}

impl ksni::Tray for SzTray {
    fn id(&self) -> String {
        "dev.sharezone.ShareZone".into()
    }

    fn title(&self) -> String {
        "ShareZone".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [22, 32, 48, 64].into_iter().map(|s| ksni::Icon { width: s, height: s, data: argb(&icon_rgba(s as u32, self.state.attention())) }).collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "ShareZone".into(), description: self.state.description(), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(UiMsg::Show);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        let mut items: Vec<ksni::MenuItem<Self>> = vec![StandardItem {
            label: "Open ShareZone".into(),
            activate: Box::new(|t: &mut Self| {
                let _ = t.tx.send(UiMsg::Show);
            }),
            ..Default::default()
        }
        .into()];
        if self.state.active {
            items.push(
                StandardItem {
                    label: "Sync now".into(),
                    activate: Box::new(|t: &mut Self| {
                        let _ = t.tx.send(UiMsg::SyncNow);
                    }),
                    ..Default::default()
                }
                .into(),
            );
            items.push(if self.state.paused {
                StandardItem {
                    label: "Resume sharing".into(),
                    activate: Box::new(|t: &mut Self| {
                        let _ = t.tx.send(UiMsg::Resume);
                    }),
                    ..Default::default()
                }
                .into()
            } else {
                StandardItem {
                    label: "Pause sharing for 1 hour".into(),
                    activate: Box::new(|t: &mut Self| {
                        let _ = t.tx.send(UiMsg::Pause(Some(Duration::from_secs(3600))));
                    }),
                    ..Default::default()
                }
                .into()
            });
        }
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(UiMsg::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

/// Start the tray on its own thread. Returns whether a tray host accepted it.
pub fn spawn(tx: mpsc::UnboundedSender<UiMsg>, mut state: watch::Receiver<TrayState>) -> bool {
    let (ok_tx, ok_rx) = std::sync::mpsc::channel();
    let r = std::thread::Builder::new().name("tray".into()).spawn(move || {
        futures_lite::future::block_on(async move {
            let tray = SzTray { state: state.borrow().clone(), tx };
            let handle = match tray.spawn().await {
                Ok(h) => {
                    let _ = ok_tx.send(true);
                    h
                }
                Err(e) => {
                    tracing::warn!("no tray: {e}");
                    let _ = ok_tx.send(false);
                    return;
                }
            };
            while state.changed().await.is_ok() {
                let s = state.borrow_and_update().clone();
                if handle.update(move |t| t.state = s).await.is_none() {
                    break;
                }
            }
        })
    });
    r.is_ok() && ok_rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
}

/// Nothing to do: the icon goes away with the process.
pub fn remove() {}

/// RGBA → ARGB32 in network byte order, as StatusNotifierItem wants it.
fn argb(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect()
}
