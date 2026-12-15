//! The window (DESIGN.md §12.3): setup, pending approval, home with the health strip, zone,
//! devices, settings. One `Root` entity lives for the whole process; closing the window only
//! drops the window, so reopening it from the tray shows the same state.

pub mod input;
pub mod tray;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, ExternalPaths, FontWeight, Image, ImageFormat, ObjectFit, PathPromptOptions, SharedString,
    Stateful, Task, Window, WindowBounds, WindowHandle, WindowOptions, div, img, prelude::*, px, rgb, size,
};
use sharezone_core::transfer::{Direction, Phase};
use sharezone_core::{CachedEntry, CoreError, NewIdentity, OwnDevice, RequestPolicy, Transfer, TransferPrefs};
use sharezone_desktop::engine::{Cmd, Engine, Folder, KeySource, KeyStorage, Paths, Role, Status, WatchState};
use sharezone_desktop::platform;
use sharezone_proto::{CreateInviteReq, DeviceState, EntryId, GlobalRole, Platform, RequestId, UserId, ZoneId, ZoneInfo, ZoneRole, ZoneSettingsPatch};
use tokio::sync::watch;

use input::{Submit, TextInput};
use tray::TrayState;

pub const DEFAULT_SERVER: &str = "https://sharezone.flander.dev";

const THIS_PLATFORM: Platform = if cfg!(windows) { Platform::Windows } else { Platform::Linux };

// Colors.
const BG: u32 = 0xf4f5f7;
const SIDEBAR: u32 = 0xe9ecef;
const CARD: u32 = 0xffffff;
const BORDER: u32 = 0xd6dae0;
const TEXT: u32 = 0x1f2328;
const MUTED: u32 = 0x5f6b7a;
const ACCENT: u32 = 0x2e7d6b;
const ACCENT_SOFT: u32 = 0xdcefe9;
const WARN: u32 = 0xa15c00;
const ERROR: u32 = 0xb42318;

/// Messages from the tray and from other launches (single instance).
#[derive(Debug)]
pub enum UiMsg {
    Show,
    Share(Vec<PathBuf>),
    SyncNow,
    Pause(Option<Duration>),
    Resume,
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
enum Screen {
    Loading,
    Setup,
    Pending,
    Home,
    Zone(ZoneId),
    Devices,
    Settings,
}

pub struct Root {
    paths: Paths,
    keys: KeySource,
    engine: Option<Arc<Engine>>,
    pub window: Option<WindowHandle<Root>>,
    tray_ok: bool,
    tray: watch::Sender<TrayState>,
    screen: Screen,
    status: Status,
    zones: Vec<ZoneInfo>,
    entries: Vec<CachedEntry>,
    thumbs: HashMap<EntryId, Arc<Image>>,
    publish: bool,
    devices: Vec<OwnDevice>,
    me: Option<UserId>,
    busy: usize,
    /// Text, is-error, when shown (info messages fade after a few seconds).
    message: Option<(String, bool, std::time::Instant)>,
    invite_mode: bool,
    in_server: Entity<TextInput>,
    in_user: Entity<TextInput>,
    in_pass: Entity<TextInput>,
    in_invite: Entity<TextInput>,
    in_device: Entity<TextInput>,
    in_zone: Entity<TextInput>,
    in_rename: Entity<TextInput>,
    show_members: bool,
    /// New entries of the open zone are downloaded automatically.
    auto_pull: bool,
    /// Member whose removal waits for confirmation.
    removing: Option<UserId>,
    approving: Option<String>,
    revoking: Option<String>,
    confirm_signout: bool,
    /// Signing out of the last device has consequences (None: not known yet).
    only_device: Option<bool>,
    /// The server couldn't be told about the sign-out: offer to do it anyway.
    signout_offline: bool,
    /// Zone members who started over with new devices, and the ones put off for now.
    identities: Vec<NewIdentity>,
    identities_later: Vec<String>,
    pending_share: Option<Vec<PathBuf>>,
    /// When the last of them were handed over.
    shared_at: Option<std::time::Instant>,
    qr: Option<Arc<Image>>,
    tasks: Vec<Task<()>>,
    status_watch: bool,
    last_generation: u64,
    ui_font: SharedString,
    mono_font: SharedString,
    /// The core's transfers (both directions), refreshed when they change.
    transfers: Vec<Transfer>,
    /// Where entries of the open zone were saved on this computer.
    downloaded: HashMap<EntryId, PathBuf>,
    transfer_watch: bool,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Windows' own UI and monospace fonts.
#[cfg(windows)]
fn system_fonts() -> (SharedString, SharedString) {
    ("Segoe UI".into(), "Consolas".into())
}

/// The desktop's UI and monospace fonts (GNOME settings, else fontconfig): GPUI's own
/// ".SystemUIFont" alias doesn't resolve on Linux.
#[cfg(not(windows))]
fn system_fonts() -> (SharedString, SharedString) {
    let gsetting = |key: &str| {
        let out = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", key]).output().ok()?;
        let v = String::from_utf8(out.stdout).ok()?;
        let v = v.trim().trim_matches('\'');
        // "Inter 10" → "Inter"; "Noto Sans Bold 11" keeps the family words only.
        let family: Vec<&str> = v.split_whitespace().take_while(|w| w.parse::<f32>().is_err() && !matches!(*w, "Bold" | "Italic" | "Medium" | "Light" | "Regular")).collect();
        (!family.is_empty()).then(|| family.join(" "))
    };
    let fc = |pattern: &str| {
        let out = std::process::Command::new("fc-match").args(["-f", "%{family[0]}", pattern]).output().ok()?;
        String::from_utf8(out.stdout).ok().filter(|s| !s.is_empty())
    };
    let ui = gsetting("font-name").or_else(|| fc("sans-serif")).unwrap_or_else(|| "DejaVu Sans".into());
    let mono = gsetting("monospace-font-name").or_else(|| fc("monospace")).unwrap_or_else(|| "DejaVu Sans Mono".into());
    (ui.into(), mono.into())
}

fn ago(ms: i64) -> String {
    let s = (sharezone_core::store::now_ms() - ms).max(0) / 1000;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

fn image_of(bytes: &[u8]) -> Option<Arc<Image>> {
    let fmt = match bytes {
        [0xff, 0xd8, ..] => ImageFormat::Jpeg,
        [0x89, b'P', b'N', b'G', ..] => ImageFormat::Png,
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ImageFormat::Webp,
        [b'G', b'I', b'F', ..] => ImageFormat::Gif,
        _ => return None,
    };
    Some(Arc::new(Image::from_bytes(fmt, bytes.to_vec())))
}

fn qr_image(payload: &str) -> Option<Arc<Image>> {
    let code = qrcode::QrCode::new(payload.as_bytes()).ok()?;
    let (w, scale, quiet) = (code.width() as u32, 6u32, 4u32);
    let side = (w + 2 * quiet) * scale;
    let colors = code.to_colors();
    let img = image::GrayImage::from_fn(side, side, |x, y| {
        let (mx, my) = (x / scale, y / scale);
        let dark = mx >= quiet && my >= quiet && mx < w + quiet && my < w + quiet && colors[((my - quiet) * w + (mx - quiet)) as usize] == qrcode::Color::Dark;
        image::Luma([if dark { 0 } else { 255 }])
    });
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

/// The token from an invite text (`sharezone:invite:<token>`) or a bare token.
fn invite_token(s: &str) -> String {
    match s.find("sharezone:invite:") {
        Some(i) => s[i + 17..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect(),
        None => s.trim().to_string(),
    }
}

// ----------------------------------------------------------------------------- widgets

fn button(id: impl Into<SharedString>, label: impl Into<SharedString>, primary: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    div()
        .id(gpui::ElementId::Name(id))
        .px_3()
        .py_1p5()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .flex_shrink_0()
        .when(primary, |d| d.bg(rgb(ACCENT)).text_color(rgb(0xffffff)).hover(|s| s.bg(rgb(0x256a5a))))
        .when(!primary, |d| d.bg(rgb(CARD)).border_1().border_color(rgb(BORDER)).text_color(rgb(TEXT)).hover(|s| s.bg(rgb(0xf0f2f4))))
        .child(label.into())
}

fn card() -> Div {
    div().bg(rgb(CARD)).border_1().border_color(rgb(BORDER)).rounded_lg().p_4().flex().flex_col().gap_2()
}

fn label(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(rgb(MUTED)).child(text.into())
}

fn heading(text: impl Into<SharedString>) -> Div {
    div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(text.into())
}

fn toggle(id: impl Into<SharedString>, text: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    div()
        .id(gpui::ElementId::Name(id))
        .flex()
        .items_center()
        .gap_3()
        .cursor_pointer()
        .child(
            div()
                .w(px(36.))
                .h(px(20.))
                .rounded(px(10.))
                .p(px(2.))
                .flex()
                .when(on, |d| d.bg(rgb(ACCENT)).justify_end())
                .when(!on, |d| d.bg(rgb(0xb8bec7)))
                .child(div().w(px(16.)).h(px(16.)).rounded(px(8.)).bg(rgb(0xffffff))),
        )
        .child(div().text_sm().text_color(rgb(TEXT)).child(text.into()))
}

/// A line of the health strip: ok (green), warning (amber).
fn health(ok: bool, text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_sm()
        .child(div().w(px(8.)).h(px(8.)).rounded(px(4.)).flex_shrink_0().bg(rgb(if ok { ACCENT } else { WARN })))
        .child(div().text_color(rgb(if ok { TEXT } else { WARN })).child(text.into()))
}

fn field(name: &str, input: &Entity<TextInput>) -> Div {
    div().flex().flex_col().gap_1().child(label(name.to_string())).child(input.clone())
}

// ----------------------------------------------------------------------------- state

impl Root {
    pub fn new(cx: &mut Context<Self>, paths: Paths, keys: KeySource, engine: Option<Arc<Engine>>, tray_ok: bool, tray: watch::Sender<TrayState>, startup_error: Option<String>) -> Self {
        let server = Engine::saved_server(&paths).unwrap_or_else(|| DEFAULT_SERVER.into());
        let device = platform::computer_name();
        let fonts = system_fonts();
        Self {
            paths,
            keys,
            engine,
            window: None,
            tray_ok,
            tray,
            screen: Screen::Loading,
            status: Status::default(),
            zones: Vec::new(),
            entries: Vec::new(),
            thumbs: HashMap::new(),
            publish: true,
            devices: Vec::new(),
            me: None,
            busy: 0,
            message: startup_error.map(|e| (e, true, std::time::Instant::now())),
            invite_mode: false,
            in_server: cx.new(|cx| TextInput::new(cx, DEFAULT_SERVER, &server)),
            in_user: cx.new(|cx| TextInput::new(cx, "Username", "")),
            in_pass: cx.new(|cx| TextInput::new(cx, "Password", "").masked()),
            in_invite: cx.new(|cx| TextInput::new(cx, "sharezone:invite:…", "")),
            in_device: cx.new(|cx| TextInput::new(cx, "Name of this computer", &device)),
            in_zone: cx.new(|cx| TextInput::new(cx, "New zone name", "")),
            in_rename: cx.new(|cx| TextInput::new(cx, "Zone name", "")),
            show_members: false,
            auto_pull: false,
            removing: None,
            approving: None,
            revoking: None,
            confirm_signout: false,
            only_device: None,
            signout_offline: false,
            identities: Vec::new(),
            identities_later: Vec::new(),
            pending_share: None,
            shared_at: None,
            qr: None,
            tasks: Vec::new(),
            status_watch: false,
            last_generation: 0,
            ui_font: fonts.0,
            mono_font: fonts.1,
            transfers: Vec::new(),
            downloaded: HashMap::new(),
            transfer_watch: false,
        }
    }

    fn info(&mut self, m: impl Into<String>) {
        self.message = Some((m.into(), false, std::time::Instant::now()));
    }

    fn error(&mut self, m: impl Into<String>) {
        self.message = Some((m.into(), true, std::time::Instant::now()));
    }

    /// Re-render every few seconds: relative times, fading messages, pause countdown.
    pub fn start_ticking(&mut self, cx: &mut Context<Self>) {
        let t = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        self.tasks.push(t);
    }

    /// Run `fut` on the engine's runtime; `done` gets its result on the UI thread.
    fn run<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        fut: impl Future<Output = Result<T, String>> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let Some(e) = self.engine.clone() else { return };
        self.busy += 1;
        cx.notify();
        let h = e.spawn(fut);
        cx.spawn(async move |this, cx| {
            let r = h.await;
            let _ = this.update(cx, |this, cx| {
                this.busy -= 1;
                match r {
                    Ok(Ok(v)) => done(this, v, cx),
                    Ok(Err(m)) => this.error(m),
                    Err(_) => this.error("Something went wrong (see the log)."),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Decide the first screen.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.engine.clone() else {
            self.screen = Screen::Setup;
            return;
        };
        if !e.core.is_signed_in() {
            self.screen = Screen::Setup;
            return;
        }
        let core = e.core.clone();
        self.busy += 1;
        let h = e.spawn(async move { core.device_state().await });
        cx.spawn(async move |this, cx| {
            let r = h.await;
            let _ = this.update(cx, |this, cx| {
                this.busy -= 1;
                match r {
                    Ok(Ok(DeviceState::Active)) => this.enter_active(cx),
                    Ok(Ok(DeviceState::Pending)) => this.enter_pending(cx),
                    Ok(Ok(DeviceState::Revoked)) => {
                        this.error("This computer was removed from your devices. Sign in again to use it.");
                        this.screen = Screen::Setup;
                    }
                    // Offline: work from what's stored; the health strip shows the problem.
                    _ => this.enter_active(cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn enter_active(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.engine.clone() else { return };
        self.screen = Screen::Home;
        self.me = e.core.user_id().ok().flatten();
        e.start_background();
        if !self.status_watch {
            self.status_watch = true;
            let mut rx = e.status();
            cx.spawn(async move |this, cx| {
                loop {
                    let s = rx.borrow_and_update().clone();
                    if this.update(cx, |this, cx| this.on_status(s, cx)).is_err() {
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        if !self.transfer_watch {
            self.transfer_watch = true;
            let mut rx = e.transfers.subscribe();
            let t = e.transfers.clone();
            cx.spawn(async move |this, cx| {
                let mut done_seen = 0usize;
                loop {
                    let list = t.list();
                    let done = list.iter().filter(|x| x.direction == Direction::Receive && matches!(x.phase, Phase::Done { .. })).count();
                    let reload = done != done_seen;
                    done_seen = done;
                    if this.update(cx, |this, cx| this.on_transfers(list, reload, cx)).is_err() {
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                    // Progress comes in bursts: at most a few redraws a second.
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    rx.borrow_and_update();
                }
            })
            .detach();
        }
        self.load_zones(cx);
    }

    fn on_transfers(&mut self, list: Vec<Transfer>, reload: bool, cx: &mut Context<Self>) {
        for t in &list {
            if t.direction == Direction::Receive
                && let Phase::Failed(why) = &t.phase
                && !self.transfers.iter().any(|o| o.request_id == t.request_id && o.phase == t.phase)
                && why != "cancelled"
            {
                self.error(format!("Couldn't get {}: {why}", t.name));
            }
        }
        self.transfers = list;
        if reload && let Screen::Zone(z) = self.screen.clone() {
            self.load_entries(&z);
        }
        cx.notify();
    }

    fn download(&mut self, zone: ZoneId, entry: EntryId, cx: &mut Context<Self>) {
        let Some(e) = self.engine.clone() else { return };
        let h = e.download(zone, entry);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(_)) = h.await {
                let _ = this.update(cx, |this, cx| {
                    this.info("Saved in Downloads/ShareZone.");
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn decide(&mut self, id: RequestId, yes: bool, cx: &mut Context<Self>) {
        let Some(e) = self.engine.clone() else { return };
        let h = e.decide(id, yes);
        cx.spawn(async move |this, cx| {
            if let Ok(Err(why)) = h.await {
                let _ = this.update(cx, |this, cx| {
                    this.error(format!("Not sent: {why}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn set_prefs(&mut self, p: TransferPrefs, cx: &mut Context<Self>) {
        if let Some(e) = &self.engine
            && let Err(x) = e.transfers.set_prefs(p)
        {
            self.error(format!("Couldn't save: {x}"));
        }
        cx.notify();
    }

    fn on_status(&mut self, s: Status, cx: &mut Context<Self>) {
        let changed = s.generation != self.last_generation;
        self.last_generation = s.generation;
        self.tray.send_replace(TrayState {
            active: true,
            paused: s.paused_until.is_some(),
            pending_devices: s.pending_devices.len(),
            problem: match &s.server {
                Some(Err(e)) => Some(e.clone()),
                _ => None,
            },
        });
        self.status = s;
        if changed {
            self.load_identities();
            self.load_zones(cx);
            match self.screen.clone() {
                Screen::Zone(z) => self.load_entries(&z),
                Screen::Devices => self.load_devices(cx),
                _ => {}
            }
        }
        cx.notify();
    }

    fn load_zones(&mut self, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(cx, async move { core.zones().await.map_err(err) }, |this, zones, _| {
            this.zones = zones;
            this.load_identities();
        });
    }

    fn load_identities(&mut self) {
        self.identities = self.engine.as_ref().and_then(|e| e.core.new_identities().ok()).unwrap_or_default();
    }

    fn load_entries(&mut self, zone: &ZoneId) {
        let Some(e) = self.engine.as_ref() else { return };
        let mut entries: Vec<CachedEntry> = e.core.entries(zone).unwrap_or_default();
        entries.sort_by_key(|e| std::cmp::Reverse(e.created_at));
        let mut thumbs = HashMap::new();
        for en in &entries {
            if let Some(i) = self.thumbs.get(&en.entry_id).cloned().or_else(|| en.thumb.as_deref().and_then(image_of)) {
                thumbs.insert(en.entry_id, i);
            }
        }
        self.downloaded = entries
            .iter()
            .filter_map(|en| Some((en.entry_id, PathBuf::from(e.core.store().download_path(&en.entry_id).ok().flatten()?))))
            .filter(|(_, p)| p.exists())
            .collect();
        self.thumbs = thumbs;
        self.entries = entries;
        self.publish = e.core.store().zone_publish(zone).unwrap_or(true);
        self.auto_pull = e.core.store().auto_pull(zone).unwrap_or(false);
    }

    fn load_devices(&mut self, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(cx, async move { core.own_devices().await.map_err(err) }, |this, d, _| this.devices = d);
    }

    fn navigate(&mut self, s: Screen, cx: &mut Context<Self>) {
        self.approving = None;
        self.revoking = None;
        self.confirm_signout = false;
        self.signout_offline = false;
        self.show_members = false;
        self.removing = None;
        match &s {
            Screen::Zone(z) => {
                self.load_entries(z);
                let (core, z2) = (self.engine.as_ref().map(|e| e.core.clone()), *z);
                if let Some(core) = core {
                    self.run(cx, async move { core.sync_zone(&z2).await.map_err(err) }, move |this, _, _| {
                        if this.screen == Screen::Zone(z2) {
                            this.load_entries(&z2);
                        }
                        this.load_identities();
                    });
                }
            }
            Screen::Devices => self.load_devices(cx),
            Screen::Home => self.load_zones(cx),
            _ => {}
        }
        self.screen = s;
        cx.notify();
    }

    // ------------------------------------------------------------------------- setup

    fn submit_setup(&mut self, cx: &mut Context<Self>) {
        let mut server = self.in_server.read(cx).text().trim().trim_end_matches('/').to_string();
        if !server.contains("://") {
            server = format!("https://{server}");
        }
        let user = self.in_user.read(cx).text().trim().to_string();
        let pass = self.in_pass.read(cx).text();
        let device = self.in_device.read(cx).text().trim().to_string();
        let invite = self.invite_mode.then(|| invite_token(&self.in_invite.read(cx).text()));
        if user.is_empty() || pass.is_empty() || device.is_empty() || invite.as_ref().is_some_and(|t| t.is_empty()) {
            self.error("Please fill in every field.");
            cx.notify();
            return;
        }
        self.message = None;
        self.busy += 1;
        cx.notify();
        let (paths, keys) = (self.paths.clone(), self.keys);
        let existing = self.engine.take();
        // Opening may wait for the keyring to be unlocked: off the UI thread.
        let task = cx.background_executor().spawn(async move {
            let e = match existing {
                Some(e) if e.server == server => e,
                other => {
                    drop(other);
                    Engine::wipe(&paths);
                    match Engine::open(paths, &server, keys) {
                        Ok(e) => e,
                        Err(x) => return (None, Err(format!("Couldn't open the local data: {x}"))),
                    }
                }
            };
            let core = e.core.clone();
            let r = e.block_on(async move {
                if let Some(token) = invite {
                    core.redeem_invite(&token, &user, &pass).await.map_err(err)?;
                }
                core.login(&user, &pass, &device, THIS_PLATFORM).await.map_err(err)
            });
            (Some(e), r)
        });
        cx.spawn(async move |this, cx| {
            let (e, r) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy -= 1;
                this.engine = e;
                if matches!(r, Ok(DeviceState::Active | DeviceState::Pending)) {
                    this.sync_autostart();
                }
                match r {
                    Ok(DeviceState::Active) => this.enter_active(cx),
                    Ok(DeviceState::Pending) => this.enter_pending(cx),
                    Ok(DeviceState::Revoked) => this.error("This device was revoked."),
                    Err(m) => this.error(m),
                }
                this.in_pass.update(cx, |i, cx| i.set_text("", cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn enter_pending(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.engine.clone() else { return };
        self.screen = Screen::Pending;
        self.qr = qr_image(&e.core.link_qr_payload());
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let core = e.core.clone();
                let st = e.spawn(async move { core.device_state().await }).await;
                let go = this.update(cx, |this, cx| {
                    if this.screen != Screen::Pending {
                        return false;
                    }
                    match st {
                        Ok(Ok(DeviceState::Active)) => {
                            this.info("This computer was approved.");
                            this.enter_active(cx);
                            cx.notify();
                            false
                        }
                        Ok(Ok(DeviceState::Revoked)) => {
                            this.error("The request was declined.");
                            this.screen = Screen::Setup;
                            cx.notify();
                            false
                        }
                        _ => true,
                    }
                });
                if !go.unwrap_or(false) {
                    break;
                }
            }
        });
        self.tasks.push(task);
    }

    /// Keep the autostart entry in line with the setting (and the program's current path).
    /// Only for the real profile: a SHAREZONE_HOME profile must not touch it.
    fn sync_autostart(&self) {
        if let Some(e) = &self.engine
            && self.paths.media_root.is_none()
            && let Err(x) = platform::set_autostart(e.settings().autostart)
        {
            tracing::warn!("setting autostart failed: {x}");
        }
    }

    /// The person confirmed the fingerprint: trust their new devices, then catch up.
    fn confirm_identity(&mut self, n: NewIdentity, cx: &mut Context<Self>) {
        let Some(e) = self.engine.clone() else { return };
        match e.core.confirm_identity(&n.user_id, &n.anchor) {
            Ok(()) => {
                self.info("Confirmed. Their new devices get access at the next sync.");
                e.send(Cmd::SyncNow);
            }
            Err(x) => self.error(err(x)),
        }
        self.load_identities();
        cx.notify();
    }

    /// Ask before signing out; what it means depends on whether there is another device.
    fn ask_sign_out(&mut self, cx: &mut Context<Self>) {
        self.confirm_signout = true;
        self.signout_offline = false;
        self.only_device = None;
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(cx, async move { Ok(core.is_only_device().await) }, |this, only, _| match only {
            Ok(only) => this.only_device = Some(only),
            Err(CoreError::Api(e)) if e.is_unreachable() => this.signout_offline = this.confirm_signout,
            Err(_) => {}
        });
    }

    /// Sign out: tell the server, wipe the local state and start over in a fresh process (the
    /// engine's background work holds the old state). If the server can't be told, only with
    /// `anyway`: it would go on counting this computer as one of the user's devices.
    fn sign_out(&mut self, anyway: bool, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        let Some(e) = self.engine.clone() else { return };
        let (keyring, host) = (matches!(e.key_source(), KeySource::Keyring), sharezone_desktop::engine::keys::host_of(&e.server));
        self.run(
            cx,
            async move {
                // Revokes this computer (its zones change their keys), then ends the session.
                let r = core.sign_out().await.map_err(err);
                if r.is_err() && !anyway {
                    return Ok(None);
                }
                // The wrapping key is useless once the database is wiped: don't leave it behind.
                let forgot = if keyring { sharezone_desktop::engine::keys::forget(&host).await.map(|_| ()) } else { Ok(()) };
                Ok(Some((r, forgot)))
            },
            |this, done, cx| {
                let Some((r, forgot)) = done else {
                    this.signout_offline = true;
                    return;
                };
                if let Err(e) = r {
                    tracing::warn!("logout failed: {e}");
                }
                if let Err(e) = forgot {
                    tracing::warn!("removing the keyring item failed: {e}");
                }
                // Signed out, there is nothing to start at login; signing in adds it again.
                if this.paths.media_root.is_none() {
                    let _ = platform::set_autostart(false);
                }
                Engine::wipe(&this.paths);
                platform::release_instance(&this.paths.socket());
                tray::remove();
                if let Ok(exe) = std::env::current_exe() {
                    let keep: Vec<_> = std::env::args_os().skip(1).filter(|a| a == "--no-keyring").collect();
                    let _ = std::process::Command::new(exe).args(keep).arg("--after").arg(std::process::id().to_string()).spawn();
                }
                cx.quit();
            },
        );
    }

    // ------------------------------------------------------------------------- actions

    pub fn handle(&mut self, m: UiMsg, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        match m {
            UiMsg::Share(paths) => {
                // Explorer starts the program once per selected file: those launches arrive
                // together and belong together.
                match (&mut self.pending_share, self.shared_at) {
                    (Some(p), Some(t)) if t.elapsed() < Duration::from_secs(3) => {
                        for f in paths {
                            if !p.contains(&f) {
                                p.push(f);
                            }
                        }
                    }
                    (p, _) => *p = Some(paths),
                }
                self.shared_at = Some(std::time::Instant::now());
                if matches!(self.screen, Screen::Zone(_) | Screen::Devices | Screen::Settings) {
                    self.navigate(Screen::Home, cx);
                }
            }
            UiMsg::SyncNow => {
                if let Some(e) = engine {
                    e.send(Cmd::SyncNow)
                }
            }
            UiMsg::Pause(d) => {
                if let Some(e) = engine {
                    e.send(Cmd::Pause(d))
                }
            }
            UiMsg::Resume => {
                if let Some(e) = engine {
                    e.send(Cmd::Resume)
                }
            }
            UiMsg::Show | UiMsg::Quit => {}
        }
        cx.notify();
    }

    fn share(&mut self, zone: ZoneId, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(e) = self.engine.as_ref() else { return };
        let n = paths.iter().filter(|p| p.is_file()).count();
        if n == 0 {
            self.error("Only files can be shared (not folders).");
        } else {
            e.send(Cmd::Share { zone, paths });
            self.info(format!("Sharing {n} file(s)…"));
        }
        cx.notify();
    }

    fn pick_files(&mut self, zone: ZoneId, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some("Share".into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| this.share(zone, paths, cx));
            }
        })
        .detach();
    }

    fn add_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Watch this folder".into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    let Some(e) = this.engine.clone() else { return };
                    let mut s = e.settings();
                    for p in paths {
                        if s.folders.iter().any(|f| p.starts_with(&f.path) || f.path.starts_with(&p)) {
                            this.error("That folder is already watched (or inside / around one that is).");
                        } else if let Some(f) = Folder::new(p, Role::Media) {
                            s.folders.push(f);
                            this.info("Folder added. Files added from now on are shared.");
                        }
                    }
                    e.set_settings(s);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn create_zone(&mut self, cx: &mut Context<Self>) {
        let name = self.in_zone.read(cx).text().trim().to_string();
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        if name.is_empty() {
            return;
        }
        self.run(cx, async move { core.create_zone(&name).await.map_err(err) }, |this, id, cx| {
            this.in_zone.update(cx, |i, cx| i.set_text("", cx));
            this.load_zones(cx);
            this.navigate(Screen::Zone(id), cx);
        });
    }

    fn invite(&mut self, zone: ZoneId, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(
            cx,
            async move {
                let req = CreateInviteReq { role: GlobalRole::User, zone_id: Some(zone), zone_role: Some(ZoneRole::Member), expires_in_hours: None };
                core.api().create_invite(&req).await.map_err(err)
            },
            |this, r, cx| {
                let text = format!("Join my ShareZone: install the app, choose \"I have an invite\" and paste this:\nsharezone:invite:{}", r.token);
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                this.info("Invite copied to the clipboard. Send it to the person you want to add; admit them here once they joined.");
            },
        );
    }

    fn admit(&mut self, zone: ZoneId, user: UserId, role: ZoneRole, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(cx, async move { core.add_member(&zone, &user, role).await.map_err(err) }, |this, _, cx| this.load_zones(cx));
    }

    fn set_role(&mut self, zone: ZoneId, user: UserId, role: ZoneRole, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(cx, async move { core.set_role(&zone, &user, role).await.map_err(err) }, |this, _, cx| this.load_zones(cx));
    }

    fn remove_member(&mut self, zone: ZoneId, user: UserId, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.removing = None;
        self.run(cx, async move { core.remove_member(&zone, &user).await.map_err(err) }, |this, _, cx| {
            this.info("Removed; the zone's key was changed.");
            this.load_zones(cx);
        });
    }

    fn rename_zone(&mut self, zone: ZoneId, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        let name = self.in_rename.read(cx).text().trim().to_string();
        if name.is_empty() {
            return;
        }
        self.run(cx, async move { core.rename_zone(&zone, &name).await.map_err(err) }, |this, _, cx| {
            this.in_rename.update(cx, |i, cx| i.set_text("", cx));
            this.load_zones(cx);
        });
    }

    fn set_zone_strip_gps(&mut self, zone: ZoneId, on: bool, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(cx, async move { core.set_zone_strip_gps(&zone, on).await.map_err(err) }, |this, _, cx| this.load_zones(cx));
    }

    fn set_expiry(&mut self, zone: ZoneId, days: u32, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(
            cx,
            async move {
                let patch = ZoneSettingsPatch { expiry_days: Some(days), ..Default::default() };
                core.api().patch_zone_settings(&zone, &patch).await.map_err(err).map(|_| ())
            },
            |this, _, cx| this.load_zones(cx),
        );
    }

    fn approve(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(cx, async move { core.approve_device(&id, &name).await.map_err(err) }, |this, _, cx| {
            this.approving = None;
            this.info("Device approved.");
            this.load_devices(cx);
        });
    }

    fn revoke(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(core) = self.engine.as_ref().map(|e| e.core.clone()) else { return };
        self.run(cx, async move { core.revoke_device(&id).await.map_err(err) }, |this, _, cx| {
            this.revoking = None;
            this.info("Device revoked.");
            this.load_devices(cx);
        });
    }
}

// ----------------------------------------------------------------------------- rendering

impl Root {
    fn render_setup(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let invite = self.invite_mode;
        let tab = |id: &'static str, text: &'static str, active: bool| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(ACCENT_SOFT)).text_color(rgb(ACCENT)).font_weight(FontWeight::SEMIBOLD))
                .when(!active, |d| d.text_color(rgb(MUTED)))
                .child(text)
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .key_context("Setup")
            .on_action(cx.listener(|this, _: &Submit, _, cx| this.submit_setup(cx)))
            .child(
                card()
                    .w(px(420.))
                    .gap_3()
                    .child(heading("Welcome to ShareZone"))
                    .child(label("Share new photos, screenshots and downloads with the people in your zones, end-to-end encrypted."))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(tab("tab-signin", "Sign in", !invite).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.invite_mode = false;
                                cx.notify()
                            })))
                            .child(tab("tab-invite", "I have an invite", invite).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.invite_mode = true;
                                cx.notify()
                            }))),
                    )
                    .when(invite, |d| d.child(field("Invite", &self.in_invite)))
                    .child(field(if invite { "Choose a username" } else { "Username" }, &self.in_user))
                    .child(field(if invite { "Choose a password" } else { "Password" }, &self.in_pass))
                    .child(field("This computer's name", &self.in_device))
                    .child(field("Server", &self.in_server))
                    .child(
                        div().flex().justify_end().child(
                            button("setup-go", if invite { "Create account" } else { "Sign in" }, true)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit_setup(cx))),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_pending(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (code, fp) = self.engine.as_ref().map(|e| (e.core.link_code(), e.core.fingerprint())).unwrap_or_default();
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                card()
                    .w(px(460.))
                    .gap_3()
                    .items_center()
                    .child(heading("Approve this computer"))
                    .child(label("On a device that is already signed in (your phone), open Devices and scan this code, or compare the code and fingerprint below."))
                    .when_some(self.qr.clone(), |d, q| d.child(img(q).size(px(220.))))
                    .child(div().text_2xl().font_family(self.mono_font.clone()).font_weight(FontWeight::SEMIBOLD).child(code))
                    .child(div().text_sm().font_family(self.mono_font.clone()).text_color(rgb(MUTED)).child(format!("Fingerprint {fp}")))
                    .child(label("Waiting for approval…"))
                    .child(label("No signed-in device left? Ask whoever runs your server to reset your devices, then sign in again."))
                    // Not approved yet, so nothing depends on the server hearing of it.
                    .child(button("pending-cancel", "Use another account", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.sign_out(true, cx)))),
            )
            .into_any_element()
    }

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let item = |id: SharedString, text: String, active: bool| {
            div()
                .id(gpui::ElementId::Name(id))
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .when(active, |d| d.bg(rgb(CARD)).text_color(rgb(ACCENT)).font_weight(FontWeight::SEMIBOLD))
                .when(!active, |d| d.text_color(rgb(TEXT)).hover(|s| s.bg(rgb(0xdfe3e7))))
                .child(text)
        };
        let mut zones = div().flex().flex_col().gap_0p5();
        for z in &self.zones {
            let id = z.id;
            zones = zones.child(
                item(format!("zone-{id}").into(), z.settings.name.clone(), self.screen == Screen::Zone(id))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.navigate(Screen::Zone(id), cx))),
            );
        }
        let pending = self.status.pending_devices.len();
        div()
            .w(px(220.))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(SIDEBAR))
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("brand")
                    .cursor_pointer()
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ACCENT))
                    .child("ShareZone")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.navigate(Screen::Home, cx))),
            )
            .child(item("nav-home".into(), "Overview".into(), self.screen == Screen::Home).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.navigate(Screen::Home, cx))))
            .child(label("ZONES"))
            .child(zones)
            .child(div().flex_1())
            .child(
                item("nav-devices".into(), if pending > 0 { format!("Devices ({pending} waiting)") } else { "Devices".into() }, self.screen == Screen::Devices)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.navigate(Screen::Devices, cx))),
            )
            .child(item("nav-settings".into(), "Settings".into(), self.screen == Screen::Settings).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.navigate(Screen::Settings, cx))))
            .into_any_element()
    }

    fn render_health(&mut self, cx: &mut Context<Self>) -> Div {
        let s = &self.status;
        let mut c = card().child(div().font_weight(FontWeight::SEMIBOLD).child("Status"));
        c = c.child(match &s.key_storage {
            Some(KeyStorage::Keyring) => health(true, format!("Device key protected by {}", platform::KEY_STORE)),
            Some(KeyStorage::Plain(r)) => health(false, format!("Device key not protected by {} ({r})", platform::KEY_STORE)),
            None => health(false, "Device key: unknown"),
        });
        for f in &s.folders {
            let name = f.path.display().to_string();
            c = c.child(match &f.state {
                WatchState::Watching => health(true, format!("Watching {name}")),
                WatchState::Polling(r) => health(false, format!("{name}: checked every 5 minutes ({r})")),
                WatchState::Missing => health(false, format!("{name}: not available (unmounted or missing); its files are kept")),
            });
        }
        c = c.child(if self.tray_ok { health(true, "Runs in the tray when the window is closed") } else { health(false, "No tray available: closing the window quits ShareZone") });
        c = c.child(match &s.server {
            _ if s.syncing => health(true, "Syncing…"),
            Some(Ok(())) => health(true, format!("Connected · synced {}", s.last_sync.map(ago).unwrap_or_default())),
            Some(Err(e)) => health(false, format!("Server problem: {e}")),
            None => health(true, "Not synced yet"),
        });
        if s.background {
            c = c.child(if s.live { health(true, "Requests for files arrive right away") } else { health(false, "Reconnecting to the server's live updates…") });
        }
        let paused = s.paused_until;
        c.child(
            div()
                .flex()
                .gap_2()
                .pt_1()
                .child(button("sync-now", "Sync now", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.handle(UiMsg::SyncNow, cx))))
                .when(paused.is_none(), |d| d.child(button("pause", "Pause sharing for 1 hour", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.handle(UiMsg::Pause(Some(Duration::from_secs(3600))), cx)))))
                .when_some(paused, |d, until| {
                    let left = if until == i64::MAX { "until resumed".to_string() } else { format!("{} more min", ((until - sharezone_core::store::now_ms()) / 60_000).max(1)) };
                    d.child(div().text_sm().text_color(rgb(WARN)).py_1p5().child(format!("Sharing paused ({left})"))).child(button("resume", "Resume", true).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.handle(UiMsg::Resume, cx))))
                }),
        )
    }

    fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div().flex().flex_col().gap_4().child(heading("Overview"));
        if let Some(paths) = self.pending_share.clone() {
            let choose = card().child(div().font_weight(FontWeight::SEMIBOLD).child(format!("Share {} file(s) to which zone?", paths.len())));
            let mut row = div().flex().flex_wrap().gap_2();
            for z in self.zones.iter().filter(|z| z.my_role != ZoneRole::Viewer) {
                let (id, p) = (z.id, paths.clone());
                row = row.child(button(format!("share-{id}"), z.settings.name.clone(), true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.pending_share = None;
                    this.share(id, p.clone(), cx);
                })));
            }
            row = row.child(button("share-cancel", "Cancel", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.pending_share = None;
                cx.notify();
            })));
            col = col.child(choose.child(row));
        }
        let mut zones = div().flex().flex_wrap().gap_3();
        for z in &self.zones {
            let id = z.id;
            let role = z.my_role.as_str();
            zones = zones.child(
                card()
                    .id(gpui::ElementId::Name(format!("card-{id}").into()))
                    .w(px(220.))
                    .cursor_pointer()
                    .hover(|s| s.border_color(rgb(ACCENT)))
                    .child(div().font_weight(FontWeight::SEMIBOLD).overflow_hidden().text_ellipsis().whitespace_nowrap().child(z.settings.name.clone()))
                    .child(label(format!("{} member(s) · you are {role}", z.members.len())))
                    .when(!z.pending_members.is_empty() && z.my_role == ZoneRole::Owner, |d| {
                        d.child(div().text_xs().text_color(rgb(WARN)).child(format!("{} waiting to join", z.pending_members.len())))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.navigate(Screen::Zone(id), cx))),
            );
        }
        if self.zones.is_empty() {
            zones = zones.child(label("You're not in a zone yet. Create one, or ask someone for an invite."));
        }
        col.child(zones)
            .child(
                card()
                    .key_context("CreateZone")
                    .on_action(cx.listener(|this, _: &Submit, _, cx| this.create_zone(cx)))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("New zone"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().child(self.in_zone.clone()))
                            .child(button("create-zone", "Create", true).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.create_zone(cx)))),
                    ),
            )
            .child(self.render_health(cx))
            .into_any_element()
    }

    fn render_zone(&mut self, zone: ZoneId, cx: &mut Context<Self>) -> AnyElement {
        let Some(z) = self.zones.iter().find(|z| z.id == zone).cloned() else {
            return label("This zone is gone.").into_any_element();
        };
        let owner = z.my_role == ZoneRole::Owner;
        let can_post = z.my_role != ZoneRole::Viewer;
        let visible: Vec<&CachedEntry> = self.entries.iter().filter(|e| e.problem.is_none() && e.meta.is_some()).collect();
        let hidden = self.entries.len() - visible.len();
        let me = self.engine.as_ref().map(|e| e.core.device_id());

        let mut header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().child(heading(z.settings.name.clone())).child(label(format!("{} member(s) · you are {} · entries expire after {} days", z.members.len(), z.my_role.as_str(), z.settings.expiry_days))));
        if can_post {
            header = header
                .child(button("add-files", "Add files…", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.pick_files(zone, cx))))
                .child(button("invite", "Invite", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.invite(zone, cx))));
        }
        header = header.child(button("members", if self.show_members { "Hide members" } else { "Members" }, false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.show_members = !this.show_members;
            cx.notify();
        })));

        let mut col = div().flex().flex_col().gap_4().child(header);
        if can_post {
            col = col.child(toggle("publish", "Share new files from this computer", self.publish).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(e) = &this.engine {
                    let _ = e.core.store().set_zone_publish(&zone, !this.publish);
                    this.publish = !this.publish;
                    if this.publish {
                        e.send(Cmd::SyncNow);
                    }
                }
                cx.notify();
            })));
        }
        col = col.child(toggle("auto-pull", "Download new files automatically (follows the metered and battery rules)", self.auto_pull).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            if let Some(e) = &this.engine {
                let _ = e.core.store().set_auto_pull(&zone, !this.auto_pull);
                this.auto_pull = !this.auto_pull;
                if this.auto_pull {
                    e.send(Cmd::SyncNow);
                }
            }
            cx.notify();
        })));
        if owner {
            for p in &z.pending_members {
                let (user, role) = (p.user_id, p.role);
                col = col.child(
                    card().flex_row().items_center().child(div().flex_1().text_sm().child(format!("{} wants to join as {}", p.username, p.role.as_str()))).child(
                        button(format!("admit-{user}"), "Admit", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.admit(zone, user, role, cx))),
                    ),
                );
            }
        }
        if self.show_members {
            let mut m = card().child(div().font_weight(FontWeight::SEMIBOLD).child("Members"));
            for mem in &z.members {
                let me = Some(mem.user_id) == self.me;
                let mut row = div().flex().items_center().gap_2().child(div().flex_1().text_sm().child(format!("{} · {}{}", mem.username, mem.role.as_str(), if me { " (you)" } else { "" })));
                if owner && !me {
                    let user = mem.user_id;
                    if self.removing == Some(user) {
                        row = row
                            .child(div().text_xs().text_color(rgb(ERROR)).child("Remove? The zone's key changes."))
                            .child(button(format!("rm-yes-{user}"), "Remove", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_member(zone, user, cx))))
                            .child(button(format!("rm-no-{user}"), "Cancel", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.removing = None;
                                cx.notify();
                            })));
                    } else {
                        for r in [ZoneRole::Owner, ZoneRole::Member, ZoneRole::Viewer].into_iter().filter(|r| *r != mem.role) {
                            row = row.child(
                                button(format!("role-{user}-{}", r.as_str()), format!("Make {}", r.as_str()), false)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_role(zone, user, r, cx))),
                            );
                        }
                        row = row.child(button(format!("rm-{user}"), "Remove", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.removing = Some(user);
                            cx.notify();
                        })));
                    }
                }
                m = m.child(row);
            }
            if owner {
                m = m.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(260.)).child(self.in_rename.clone()))
                        .child(button("rename", "Rename zone", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.rename_zone(zone, cx)))),
                );
                let strip = z.settings.strip_gps_default;
                m = m.child(toggle("zone-strip-gps", "Ask everyone to remove location data from photos they share here", strip).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_zone_strip_gps(zone, !strip, cx))));
            } else if z.settings.strip_gps_default {
                m = m.child(label("The owner asks members to remove location data from photos; this computer does."));
            }
            if owner {
                let mut row = div().flex().items_center().gap_2().child(label("Entries expire after"));
                for d in [1u32, 7, 30] {
                    row = row.child(
                        button(format!("exp-{d}"), format!("{d} day{}", if d == 1 { "" } else { "s" }), z.settings.expiry_days == d)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_expiry(zone, d, cx))),
                    );
                }
                m = m.child(row);
            }
            col = col.child(m);
        }
        if hidden > 0 {
            col = col.child(label(format!("{hidden} item(s) can't be shown yet (waiting for a key, or from a device that isn't verified).")));
        }
        let mut grid = div().flex().flex_wrap().gap_3();
        for e in &visible {
            let meta = e.meta.as_ref().expect("filtered");
            let mine = Some(&e.source_device) == me.as_ref();
            let thumb: AnyElement = match self.thumbs.get(&e.entry_id) {
                Some(i) => img(i.clone()).w(px(140.)).h(px(140.)).rounded_md().object_fit(ObjectFit::Cover).into_any_element(),
                None => div()
                    .w(px(140.))
                    .h(px(140.))
                    .rounded_md()
                    .bg(rgb(0xe6e9ed))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(meta.kind.as_str().replace('_', " "))
                    .into_any_element(),
            };
            grid = grid.child(
                div()
                    .w(px(140.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(thumb)
                    .child(div().text_xs().overflow_hidden().text_ellipsis().whitespace_nowrap().child(meta.name.clone()))
                    .child(div().text_xs().text_color(rgb(MUTED)).child(format!("{} · {}", if mine { "from this computer" } else { "from another device" }, ago(e.created_at))))
                    .when(!mine, |d| d.child(self.entry_action(zone, e.entry_id, cx))),
            );
        }
        if visible.is_empty() {
            grid = grid.child(label(if can_post {
                "Nothing here yet. New photos, videos, screenshots and downloads from members' devices show up here. Drop files here to share them."
            } else {
                "Nothing here yet."
            }));
        }
        col.child(grid)
            .when(can_post, |d| {
                d.on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| this.share(zone, paths.paths().to_vec(), cx)))
                    .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(rgb(ACCENT_SOFT)))
            })
            .into_any_element()
    }

    /// Download, progress (click stops it), open, or retry, for an entry from another device.
    fn entry_action(&self, zone: ZoneId, entry: EntryId, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = self.transfers.iter().filter(|t| t.entry_id == entry && t.direction == Direction::Receive).max_by_key(|t| t.updated_at);
        let link = |id: String, text: String| div().id(SharedString::from(id)).text_xs().text_color(rgb(ACCENT)).cursor_pointer().child(text);
        match t.map(|t| (&t.phase, t)) {
            Some((Phase::Requesting | Phase::Waiting(_) | Phase::Transferring, t)) => {
                let text = match &t.phase {
                    Phase::Waiting(w) => format!("{w} · stop"),
                    Phase::Transferring if t.total > 0 => format!("Receiving {} % · stop", t.done * 100 / t.total),
                    _ => "Asking the other device… · stop".into(),
                };
                let id = t.request_id;
                link(format!("act-{entry}"), text).on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                    if let Some(e) = &this.engine {
                        e.cancel_transfer(id);
                    }
                }))
            }
            _ if self.downloaded.contains_key(&entry) => {
                let path = self.downloaded[&entry].clone();
                link(format!("act-{entry}"), "On this computer · open".into()).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.open_with_system(&path)))
            }
            Some((Phase::Failed(_), _)) => link(format!("act-{entry}"), "Failed · try again".into()).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.download(zone, entry, cx))),
            _ => link(format!("act-{entry}"), "Download".into()).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.download(zone, entry, cx))),
        }
    }

    /// Requests waiting for this computer's decision ("ask" policy).
    fn render_asks(&self, cx: &mut Context<Self>) -> Option<Div> {
        let asks: Vec<&Transfer> = self.transfers.iter().filter(|t| t.direction == Direction::Send && t.phase == Phase::Ask).collect();
        if asks.is_empty() {
            return None;
        }
        let mut col = div().flex().flex_col().gap_2().mb_4();
        for t in asks {
            let id = t.request_id;
            let who = if t.peer.is_empty() { "Another device".to_string() } else { t.peer.clone() };
            col = col.child(
                card()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_sm().child(format!("{who} wants {}", t.name)))
                    .child(button(format!("send-{id}"), "Send", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.decide(id, true, cx))))
                    .child(button(format!("decline-{id}"), "Decline", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.decide(id, false, cx)))),
            );
        }
        Some(col)
    }

    /// Members who started over with new devices: trusted only after comparing fingerprints.
    fn render_identities(&self, cx: &mut Context<Self>) -> Option<Div> {
        let mut col = div().flex().flex_col().gap_2().pb_4();
        let mut any = false;
        for n in self.identities.iter().filter(|n| !self.identities_later.contains(&n.anchor)) {
            // Only people this user still shares a zone with.
            let Some(name) = self.zones.iter().flat_map(|z| &z.members).find(|m| m.user_id == n.user_id).map(|m| m.username.clone()) else { continue };
            any = true;
            let (yes, later) = (n.clone(), n.anchor.clone());
            col = col.child(
                card()
                    .border_color(rgb(WARN))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("Is this really {name}?")))
                    .child(div().text_sm().child(format!(
                        "{name} signed in on a new device, and all their earlier ones are gone. Until you confirm it, it gets nothing from you. Ask {name}, in person or on the phone, for the account fingerprint under Devices. It must be exactly:"
                    )))
                    .child(div().text_lg().font_family(self.mono_font.clone()).child(n.fingerprint.clone()))
                    .when(n.skipped > 0, |c| {
                        c.child(label(format!("They started over more than once. This also accepts {} earlier device(s) of theirs that you never confirmed, for changes made back then.", n.skipped)))
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button(format!("identity-yes-{later}"), "It's the same: confirm", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.confirm_identity(yes.clone(), cx))))
                            .child(button(format!("identity-later-{later}"), "Not now", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.identities_later.push(later.clone());
                                cx.notify();
                            }))),
                    ),
            );
        }
        any.then_some(col)
    }

    fn render_devices(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div().flex().flex_col().gap_4().child(heading("Your devices")).child(label(
            "Every device holds its own key. A new device can only read your zones after one of your devices approves it: compare the code and fingerprint it shows.",
        ));
        if let Some(fp) = self.engine.as_ref().and_then(|e| e.core.account_fingerprint()) {
            col = col.child(
                card()
                    .child(div().text_sm().child("Account fingerprint"))
                    .child(div().text_sm().font_family(self.mono_font.clone()).child(fp))
                    .child(label("The same on all your devices. If you ever start over without any of them, people in your zones ask you for it.")),
            );
        }
        for d in self.devices.clone() {
            let id = d.info.id.clone();
            let pending = d.info.state == DeviceState::Pending;
            let mut c = card()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(d.info.name.clone()))
                        .child(label(format!("{:?} · {}{}", d.info.platform, d.info.state.as_str(), if d.is_this_device { " · this computer" } else { "" })))
                        .when(!d.trusted && !pending, |x| x.child(div().text_xs().text_color(rgb(ERROR)).child("not verified")))
                        .child(div().flex_1())
                        .when(pending && self.approving.as_deref() != Some(id.as_str()), |x| {
                            let id = id.clone();
                            x.child(button(format!("approve-{id}"), "Approve…", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.approving = Some(id.clone());
                                cx.notify();
                            })))
                        })
                        .when(!d.is_this_device && d.info.state != DeviceState::Revoked && self.revoking.as_deref() != Some(id.as_str()), |x| {
                            let id = id.clone();
                            x.child(button(format!("revoke-{id}"), "Revoke…", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.revoking = Some(id.clone());
                                cx.notify();
                            })))
                        }),
                )
                .child(label(format!("Last seen {}", ago(d.info.last_seen))));
            if self.approving.as_deref() == Some(id.as_str()) {
                let (id2, name) = (id.clone(), d.info.name.clone());
                c = c
                    .child(div().text_sm().child("Does the new device show exactly this code and fingerprint?"))
                    .child(div().text_2xl().font_family(self.mono_font.clone()).font_weight(FontWeight::SEMIBOLD).child(d.link_code.clone()))
                    .child(div().text_sm().font_family(self.mono_font.clone()).child(format!("Fingerprint {}", d.fingerprint)))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button("approve-yes", "They match: approve", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.approve(id2.clone(), name.clone(), cx))))
                            .child(button("approve-no", "Cancel", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.approving = None;
                                cx.notify();
                            }))),
                    );
            }
            if self.revoking.as_deref() == Some(id.as_str()) {
                let id2 = id.clone();
                c = c.child(div().text_sm().text_color(rgb(ERROR)).child("Revoke this device? It loses access to all your zones and can't be approved again.")).child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button("revoke-yes", "Revoke", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.revoke(id2.clone(), cx))))
                        .child(button("revoke-no", "Cancel", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.revoking = None;
                            cx.notify();
                        }))),
                );
            }
            col = col.child(c);
        }
        col.into_any_element()
    }

    fn render_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.engine.clone() else { return div().into_any_element() };
        let s = e.settings();
        let mut folders = card().child(div().font_weight(FontWeight::SEMIBOLD).child("Watched folders")).child(label(
            "New photos, videos and screenshots in these folders (and everything new in Downloads) are shared with the zones you turned sharing on for. Files that were already there are not.",
        ));
        for f in &s.folders {
            let fid = f.id.clone();
            folders = folders.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_sm().child(f.path.display().to_string()))
                    .child(label(match f.role {
                        Role::Media => "photos & videos",
                        Role::Downloads => "all files",
                    }))
                    .child(button(format!("rm-{fid}"), "Remove", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(e) = &this.engine {
                            let mut s = e.settings();
                            s.folders.retain(|f| f.id != fid);
                            e.set_settings(s);
                        }
                        cx.notify();
                    }))),
            );
        }
        folders = folders.child(div().flex().child(button("add-folder", "Add folder…", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.add_folder(cx)))));

        let autostart = s.autostart;
        let notifications = s.notifications;
        let general = card()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("General"))
            .child(toggle("autostart", "Start ShareZone in the tray when I log in", autostart).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(e) = this.engine.clone() {
                    let mut s = e.settings();
                    s.autostart = !autostart;
                    if this.paths.media_root.is_some() {
                        this.info("This is a separate profile (SHAREZONE_HOME): it is never started at login.");
                    } else if let Err(x) = platform::set_autostart(s.autostart) {
                        this.error(format!("Couldn't change autostart: {x}"));
                    }
                    e.set_settings(s);
                }
                cx.notify();
            })))
            .child(toggle("notifications", "Notify me about devices waiting for approval and requests to confirm", notifications).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(e) = &this.engine {
                    let mut s = e.settings();
                    s.notifications = !notifications;
                    e.set_settings(s);
                }
                cx.notify();
            })))
            ;

        let prefs = e.transfers.prefs().unwrap_or_default();
        let mut policy = div().flex().items_center().gap_2().child(label("When another device asks for a file:"));
        for (p, text) in [(RequestPolicy::OwnAuto, "Ask only for other people"), (RequestPolicy::AlwaysAsk, "Always ask"), (RequestPolicy::AlwaysAuto, "Never ask")] {
            policy = policy.child(button(format!("policy-{}", p.as_str()), text, prefs.policy == p).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_prefs(TransferPrefs { policy: p, ..prefs }, cx))));
        }
        let sending = card()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Sending and receiving"))
            .child(policy)
            .child(toggle("wifi-only", "Don't send files on a metered connection", prefs.wifi_only).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_prefs(TransferPrefs { wifi_only: !prefs.wifi_only, ..prefs }, cx)
            })))
            .child(toggle("low-battery", "Don't send files when the battery is low", prefs.pause_on_low_battery).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_prefs(TransferPrefs { pause_on_low_battery: !prefs.pause_on_low_battery, ..prefs }, cx)
            })))
            .child(toggle("strip-gps", "Remove location data from JPEG photos shared from now on", prefs.strip_gps).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_prefs(TransferPrefs { strip_gps: !prefs.strip_gps, ..prefs }, cx)
            })))
            .child(label(format!(
                "Requests reach this computer while ShareZone runs (in the tray too); when it doesn't, they fail right away as \"offline\". Files you download are saved in {}.",
                e.paths.received().display()
            )));

        let account = card()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Account"))
            .child(label(format!("Signed in to {} as this computer", e.server)))
            .child(label(format!("This computer's fingerprint {}", e.core.fingerprint())))
            .child(label(format!("Data: {} · Log: {}", self.paths.db().display(), self.paths.log().display())))
            .child(if self.confirm_signout {
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().text_sm().text_color(rgb(ERROR)).child(if self.signout_offline {
                        "The server can't be reached, so it would go on counting this computer as your device. If you have no other one, you couldn't sign in again without help from whoever runs the server. Better try again later."
                    } else if self.only_device == Some(true) {
                        "This is your only device. You can sign in again later, but other people in your zones then have to confirm you, and what is listed in zones where you're alone is lost (the files stay). To avoid that, sign in on another device first. Sign out and delete this computer's data?"
                    } else {
                        "Sign out? This computer is removed from your devices and its data deleted; you'll need approval again."
                    }))
                    .child({
                        let offline = self.signout_offline;
                        button("signout-yes", if offline { "Sign out anyway" } else { "Sign out" }, true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.sign_out(offline, cx)))
                    })
                    .child(button("signout-no", "Cancel", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.confirm_signout = false;
                        this.signout_offline = false;
                        cx.notify();
                    })))
            } else {
                div().flex().child(button("signout", "Sign out…", false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.ask_sign_out(cx))))
            });
        div().flex().flex_col().gap_4().child(heading("Settings")).child(folders).child(sending).child(general).child(account).into_any_element()
    }
}

impl Render for Root {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.message.as_ref().is_some_and(|(_, is_err, at)| !is_err && at.elapsed() > Duration::from_secs(8)) {
            self.message = None;
        }
        let banner = self.message.clone().map(|(m, is_err, _)| {
            div()
                .id("banner")
                .mx_6()
                .mt_4()
                .px_3()
                .py_2()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .bg(rgb(if is_err { 0xfde8e7 } else { ACCENT_SOFT }))
                .text_color(rgb(if is_err { ERROR } else { ACCENT }))
                .child(format!("{m}   ✕"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.message = None;
                    cx.notify();
                }))
        });
        let busy = self.busy > 0;
        let full_screen = matches!(self.screen, Screen::Setup | Screen::Pending | Screen::Loading);
        let (mut outer_banner, inner_banner) = if full_screen { (banner, None) } else { (None, banner) };
        let body: AnyElement = match self.screen.clone() {
            Screen::Loading => div().size_full().flex().items_center().justify_center().child(label("Starting…")).into_any_element(),
            Screen::Setup => self.render_setup(cx),
            Screen::Pending => self.render_pending(cx),
            screen => {
                let (asks, identities) = (self.render_asks(cx), self.render_identities(cx));
                let content = match screen {
                    Screen::Zone(z) => self.render_zone(z, cx),
                    Screen::Devices => self.render_devices(cx),
                    Screen::Settings => self.render_settings(cx),
                    _ => self.render_home(cx),
                };
                let content = div().children(asks).children(identities).child(content);
                div()
                    .size_full()
                    .flex()
                    .child(self.render_sidebar(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .children(inner_banner)
                            .child(div().id("content").flex_1().overflow_y_scroll().p_6().child(content)),
                    )
                    .into_any_element()
            }
        };
        div()
            .size_full()
            .font_family(self.ui_font.clone())
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .flex()
            .flex_col()
            .relative()
            .children(outer_banner.take())
            .child(div().flex_1().min_h_0().child(body))
            .when(busy, |d| d.child(div().absolute().top_2().right_3().text_xs().text_color(rgb(MUTED)).child("Working…")))
    }
}

/// Open the window, or bring it to the front.
pub fn show_window(root: &Entity<Root>, cx: &mut App) {
    if let Some(h) = root.read(cx).window
        && h.update(cx, |_, w, _| w.activate_window()).is_ok()
    {
        return;
    }
    let bounds = gpui::Bounds::centered(None, size(px(1000.), px(680.)), cx);
    let r = root.clone();
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some(platform::APP_ID.into()),
            titlebar: Some(gpui::TitlebarOptions { title: Some("ShareZone".into()), ..Default::default() }),
            window_min_size: Some(size(px(720.), px(480.))),
            ..Default::default()
        },
        move |_, _| r,
    );
    let root = root.clone();
    cx.spawn(async move |cx| {
        let h = opening.await?;
        cx.update(|cx| {
            root.update(cx, |r, _| r.window = Some(h));
            cx.activate(true);
        });
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}
