//! The tray icon (StatusNotifierItem via ksni, DESIGN.md §12.1). GNOME shows it with the
//! AppIndicator extension; without a tray, closing the window quits the app.

use std::time::Duration;

use ksni::TrayMethods;
use tokio::sync::{mpsc, watch};

use super::UiMsg;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrayState {
    pub active: bool,
    pub paused: bool,
    pub pending_devices: usize,
    pub problem: Option<String>,
}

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
        [22, 32, 48, 64].into_iter().map(|s| ksni::Icon { width: s, height: s, data: argb(&icon_rgba(s as u32, self.state.problem.is_some() || self.state.paused)) }).collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let description = match (&self.state.problem, self.state.paused, self.state.pending_devices) {
            (Some(p), _, _) => p.clone(),
            (_, true, _) => "Sharing paused".into(),
            (_, _, n) if n > 0 => format!("{n} device(s) waiting for approval"),
            _ if self.state.active => "Sharing new files".into(),
            _ => "Not signed in".into(),
        };
        ksni::ToolTip { title: "ShareZone".into(), description, ..Default::default() }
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

/// The app icon, drawn: a teal disc with a white "share" glyph (three linked nodes). Amber
/// when something needs attention.
pub fn icon_rgba(size: u32, attention: bool) -> Vec<u8> {
    let s = size as f32;
    let bg = if attention { [0xc9, 0x7a, 0x00] } else { [0x2e, 0x7d, 0x6b] };
    let nodes = [(0.66, 0.28), (0.32, 0.5), (0.66, 0.72)];
    let seg = |px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
    };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            // 3×3 supersampling for smooth edges.
            let (mut disc, mut glyph) = (0.0f32, 0.0f32);
            for sy in 0..3 {
                for sx in 0..3 {
                    let px = (x as f32 + (sx as f32 + 0.5) / 3.0) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / 3.0) / s;
                    let in_disc = ((px - 0.5).powi(2) + (py - 0.5).powi(2)).sqrt() <= 0.48;
                    let near_node = nodes.iter().any(|(nx, ny)| ((px - nx).powi(2) + (py - ny).powi(2)).sqrt() <= 0.1);
                    let near_line = seg(px, py, nodes[1], nodes[0]) <= 0.035 || seg(px, py, nodes[1], nodes[2]) <= 0.035;
                    if in_disc {
                        disc += 1.0;
                        if near_node || near_line {
                            glyph += 1.0;
                        }
                    }
                }
            }
            let (a, g) = (disc / 9.0, if disc > 0.0 { glyph / disc } else { 0.0 });
            let mix = |c: u8| (c as f32 * (1.0 - g) + 255.0 * g).round() as u8;
            out.extend_from_slice(&[mix(bg[0]), mix(bg[1]), mix(bg[2]), (a * 255.0).round() as u8]);
        }
    }
    out
}

/// RGBA → ARGB32 in network byte order, as StatusNotifierItem wants it.
fn argb(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect()
}
