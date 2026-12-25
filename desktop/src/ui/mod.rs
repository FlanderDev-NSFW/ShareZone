//! The window (DESIGN.md §12.3): the first start, home with the health strip, zone, settings.
//! One `Root` entity lives for the whole process; closing the window only drops the window, so
//! reopening it from the tray shows the same state.

mod files;
pub mod input;
mod pages;
mod pairing;
mod theme;
pub mod tray;
mod widgets;
mod zone;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Image, PathPromptOptions, SharedString, Task, Window, WindowBounds, WindowHandle, WindowOptions, div, prelude::*, px,
    size,
};
use sharezone_accountless::hub::{Hub, Pairing, Phase, Prefs, Stage, Transfer, WordsQuestion, ZoneView, explain};
use sharezone_accountless::zone::Shared;
use sharezone_desktop::engine::{Cmd, Engine, Folder, KeySource, Paths, Role, Status};
use sharezone_desktop::platform;
use sharezone_proto::{EntryId, ZoneId};
use tokio::sync::watch;
use zeroize::Zeroizing;

use files::{Gallery, View};
use input::TextInput;
use theme::*;
use tray::TrayState;
use widgets::*;

/// How to set up a server.
pub const SERVER_HELP: &str = "https://github.com/FlanderDev-NSFW/ShareZone#your-own-server";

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
    /// This computer's data can't be opened.
    Broken,
    Welcome,
    Home,
    Zone(ZoneId),
    Settings,
}

/// Ways to begin.
enum Start {
    New,
    /// To be written down.
    Phrase(Zeroizing<String>),
    OtherDevice,
    LostDevices,
}

/// What's open at the top of a zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Panel {
    Invite,
    People,
    Settings,
}

/// Something that is only done after a second click.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Sure {
    Remove(String),
    RemoveDevice(String),
    Leave,
    StartOver,
    /// The server couldn't be told.
    StartOverAnyway,
}

pub struct Root {
    paths: Paths,
    keys: KeySource,
    pub engine: Option<Arc<Engine>>,
    pub window: Option<WindowHandle<Root>>,
    tray_ok: bool,
    tray: watch::Sender<TrayState>,
    screen: Screen,
    status: Status,
    zones: Vec<ZoneView>,
    /// Zones that can't be opened, and why.
    broken: Vec<(ZoneId, String)>,
    /// The open zone's files, newest first.
    files: Vec<Shared>,
    thumbs: HashMap<EntryId, Arc<Image>>,
    /// New files of this computer are shared in the open zone.
    publish: bool,
    /// New files of the open zone are downloaded automatically.
    auto_pull: bool,
    busy: usize,
    /// Text, is-error, when shown (info messages fade after a few seconds).
    message: Option<(String, bool, std::time::Instant)>,
    start: Start,
    /// The user says that they wrote the phrase down.
    written: bool,
    /// Other recovery words than before, to be written down.
    new_words: Option<Zeroizing<String>>,
    /// Those that were made on other devices, and since when the question is there.
    words_questions: Vec<(WordsQuestion, std::time::Instant)>,
    /// A link was opened for which the recovery phrase is missing.
    needs_words: bool,
    in_name: Entity<TextInput>,
    in_device: Entity<TextInput>,
    in_link: Entity<TextInput>,
    in_words: Entity<TextInput>,
    in_server: Entity<TextInput>,
    in_zone: Entity<TextInput>,
    in_rename: Entity<TextInput>,
    panel: Option<Panel>,
    sure: Option<Sure>,
    /// Invitations from here and links opened here.
    pairings: Vec<Pairing>,
    qrs: HashMap<u64, Arc<Image>>,
    pending_share: Option<Vec<PathBuf>>,
    /// When the last of them were handed over.
    shared_at: Option<std::time::Instant>,
    tasks: Vec<Task<()>>,
    ui_font: SharedString,
    mono_font: SharedString,
    /// Downloads and questions, refreshed when they change.
    transfers: Vec<Transfer>,
    /// When questions (and codes to compare) came up, by id.
    appeared: HashMap<u64, std::time::Instant>,
    /// Where files of the open zone are on this computer (downloaded, or its own).
    local: HashMap<EntryId, PathBuf>,
    /// How many files of the open zone are listed.
    shown: usize,
    gallery: Option<Gallery>,
    gallery_focus: FocusHandle,
    /// Files decoded for the gallery: the open one and its neighbors.
    views: HashMap<EntryId, View>,
}

impl Root {
    pub fn new(cx: &mut Context<Self>, paths: Paths, keys: KeySource, engine: Option<Arc<Engine>>, tray_ok: bool, tray: watch::Sender<TrayState>, startup_error: Option<String>) -> Self {
        let server = Engine::saved_server(&paths).unwrap_or_default();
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
            broken: Vec::new(),
            files: Vec::new(),
            thumbs: HashMap::new(),
            publish: true,
            auto_pull: false,
            busy: 0,
            message: startup_error.map(|e| (e, true, std::time::Instant::now())),
            start: Start::New,
            written: false,
            new_words: None,
            words_questions: Vec::new(),
            needs_words: false,
            in_name: cx.new(|cx| TextInput::new(cx, "What others see, for example Anna", "")),
            in_device: cx.new(|cx| TextInput::new(cx, "Name of this computer", &device)),
            in_link: cx.new(|cx| TextInput::new(cx, "Paste the link here", "")),
            in_words: cx.new(|cx| TextInput::new(cx, "The twelve words", "")),
            in_server: cx.new(|cx| TextInput::new(cx, "For example https://zones.example.org", &server)),
            in_zone: cx.new(|cx| TextInput::new(cx, "For example Family", "")),
            in_rename: cx.new(|cx| TextInput::new(cx, "New name", "")),
            panel: None,
            sure: None,
            pairings: Vec::new(),
            qrs: HashMap::new(),
            pending_share: None,
            shared_at: None,
            tasks: Vec::new(),
            ui_font: fonts.0,
            mono_font: fonts.1,
            transfers: Vec::new(),
            appeared: HashMap::new(),
            local: HashMap::new(),
            shown: files::PAGE,
            gallery: None,
            gallery_focus: cx.focus_handle(),
            views: HashMap::new(),
        }
    }

    fn info(&mut self, m: impl Into<String>) {
        self.message = Some((m.into(), false, std::time::Instant::now()));
    }

    fn error(&mut self, m: impl Into<String>) {
        self.message = Some((m.into(), true, std::time::Instant::now()));
    }

    fn hub(&self) -> Option<Arc<Hub>> {
        self.engine.as_ref().map(|e| e.hub.clone())
    }

    fn zone(&self, id: &ZoneId) -> Option<&ZoneView> {
        self.zones.iter().find(|z| z.id == *id)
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

    /// [`Root::run`] with something that the zones do.
    fn ask<T: Send + 'static, F>(&mut self, cx: &mut Context<Self>, f: impl FnOnce(Arc<Hub>) -> F, done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static)
    where
        F: Future<Output = sharezone_accountless::Result<T>> + Send + 'static,
    {
        let Some(hub) = self.hub() else { return };
        // What went wrong before has nothing to do with this.
        self.message.take_if(|(_, is_err, _)| *is_err);
        let fut = f(hub);
        self.run(cx, async move { fut.await.map_err(|e| explain(&e)) }, done);
    }

    /// Decide the first screen.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.engine.clone() else {
            self.screen = Screen::Broken;
            return;
        };
        self.screen = Screen::Welcome;
        self.watch(e.status(), Self::on_status, cx);
        self.watch(e.hub.news(), Self::on_news, cx);
        self.watch(e.hub.progress(), Self::on_progress, cx);
        self.enter(cx);
    }

    /// Once it's known who is using this.
    fn enter(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.engine.clone().filter(|e| e.hub.me().is_some()) else { return };
        if self.screen == Screen::Welcome {
            self.screen = Screen::Home;
            self.start = Start::New;
            self.sync_autostart();
            e.start_background();
        }
        self.on_news(cx);
    }

    /// Try again to open this computer's data.
    fn open_again(&mut self, cx: &mut Context<Self>) {
        let (paths, keys) = (self.paths.clone(), self.keys);
        self.message = None;
        self.busy += 1;
        // This may wait for the key store to be unlocked: off the UI thread.
        let task = cx.background_executor().spawn(async move { Engine::open(paths, keys) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy -= 1;
                match r {
                    Ok(e) => {
                        this.engine = Some(e);
                        this.start(cx);
                    }
                    Err(e) => this.error(format!("Still not possible: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Call `f` now and whenever something was sent, but at most a few times a second.
    fn watch<T: Send + Sync + 'static>(&self, mut rx: watch::Receiver<T>, f: fn(&mut Self, &mut Context<Self>), cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                drop(rx.borrow_and_update());
                if this.update(cx, |this, cx| {
                    f(this, cx);
                    cx.notify();
                }).is_err() || rx.changed().await.is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(200)).await;
            }
        })
        .detach();
    }

    fn on_status(&mut self, _: &mut Context<Self>) {
        let Some(e) = &self.engine else { return };
        self.status = e.status().borrow().clone();
        self.load_switches();
        self.update_tray();
    }

    fn on_news(&mut self, cx: &mut Context<Self>) {
        let Some(hub) = self.hub() else { return };
        self.zones = hub.zones();
        self.zones.sort_by_key(|z| (z.settings.name.to_lowercase(), z.id));
        self.broken = hub.broken();
        let before = std::mem::take(&mut self.words_questions);
        let since = |q: &WordsQuestion| before.iter().find(|(b, _)| b.id == q.id).map_or_else(std::time::Instant::now, |(_, t)| *t);
        self.words_questions = hub.words_questions().into_iter().map(|q| (since(&q), q)).map(|(t, q)| (q, t)).collect();
        if let Screen::Zone(z) = self.screen {
            if self.zone(&z).is_none() {
                self.navigate(Screen::Home, cx);
            } else {
                self.load_files(&z);
            }
        }
        if self.screen == Screen::Welcome && hub.me().is_some() {
            self.enter(cx);
        }
        self.update_tray();
    }

    fn on_progress(&mut self, cx: &mut Context<Self>) {
        let Some(hub) = self.hub() else { return };
        let before = std::mem::replace(&mut self.transfers, hub.transfers());
        for t in &self.transfers {
            if let Phase::Failed(why) = &t.phase
                && !before.iter().any(|o| o.id == t.id && o.phase == t.phase)
            {
                self.message = Some((format!("Couldn't get {}: {why}", t.name), true, std::time::Instant::now()));
            }
        }
        self.on_pairings(&hub, cx);
        let questions = self.transfers.iter().filter(|t| t.phase == Phase::Question).map(|t| t.id);
        let codes = self.pairings.iter().filter(|p| matches!(p.stage, Stage::Compare { .. })).map(|p| p.id);
        let now = std::time::Instant::now();
        self.appeared = questions.chain(codes).map(|id| (id, self.appeared.get(&id).copied().unwrap_or(now))).collect();
        self.update_tray();
    }

    fn update_tray(&self) {
        let questions = self.transfers.iter().filter(|t| t.phase == Phase::Question).count();
        let codes = self.pairings.iter().filter(|p| p.zone.is_some() && matches!(p.stage, Stage::Compare { .. })).count();
        self.tray.send_replace(TrayState {
            active: self.hub().is_some_and(|h| h.me().is_some()),
            paused: self.status.paused_until.is_some(),
            waiting: questions + codes + self.words_questions.len(),
            problem: self.zones.iter().find_map(|z| z.problem.is_some().then(|| "The server can't be reached".to_string())),
        });
    }

    fn load_switches(&mut self) {
        if let (Screen::Zone(z), Some(hub)) = (&self.screen, self.hub()) {
            self.publish = hub.store.zone_publish(z).unwrap_or(true);
            self.auto_pull = hub.store.auto_pull(z).unwrap_or(false);
        }
    }

    fn load_files(&mut self, zone: &ZoneId) {
        let Some(hub) = self.hub() else { return };
        self.files = hub.files(zone);
        let mut old = std::mem::take(&mut self.thumbs);
        for f in &self.files {
            let picture = old.remove(&f.entry).or_else(|| image_of(&hub.preview(zone, f.preview.as_ref()?)?));
            if let Some(i) = picture {
                self.thumbs.insert(f.entry, i);
            }
        }
        self.local = hub.local(zone, &self.files);
        self.load_switches();
    }

    fn navigate(&mut self, s: Screen, cx: &mut Context<Self>) {
        self.sure = None;
        self.new_words = None;
        self.close_gallery(cx);
        if self.screen != s {
            self.panel = None;
            self.shown = files::PAGE;
        }
        self.screen = s;
        if let Screen::Zone(z) = self.screen {
            self.load_files(&z);
        }
        cx.notify();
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

    fn download(&mut self, entry: EntryId, cx: &mut Context<Self>) {
        let (Some(e), Screen::Zone(zone)) = (self.engine.clone(), &self.screen) else { return };
        let h = e.download(*zone, entry);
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

    /// A question moves the page down when it comes up. A click that was meant for something else
    /// mustn't answer it.
    fn was_seen(&self, id: u64) -> bool {
        self.appeared.get(&id).is_some_and(|t| t.elapsed() > Duration::from_millis(800))
    }

    fn decide(&mut self, id: u64, yes: bool) {
        if !self.was_seen(id) {
            return;
        }
        if self.hub().is_some_and(|h| !h.decide(id, yes)) && yes {
            self.error("They have given up meanwhile.");
        }
    }

    fn set_prefs(&mut self, p: Prefs, cx: &mut Context<Self>) {
        self.ask(cx, |hub| async move { hub.set_prefs(p).await }, |_, _, _| {});
    }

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
                if matches!(self.screen, Screen::Zone(_) | Screen::Settings) {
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
            self.info(format!("Sharing {}…", files(n)));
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
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.engine.as_ref().map(|e| e.settings().theme).unwrap_or_default();
        set_dark(wants_dark(theme, window.appearance()));
        if self.message.as_ref().is_some_and(|(_, is_err, at)| !is_err && at.elapsed() > Duration::from_secs(8)) {
            self.message = None;
        }
        let banner = self.message.clone().map(|(m, is_err, _)| {
            div()
                .id("banner")
                .max_w(px(640.))
                .shadow_lg()
                .occlude()
                .px_3()
                .py_2()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .bg(rgb(if is_err { ERROR_SOFT } else { ACCENT_SOFT }))
                .text_color(rgb(if is_err { ERROR } else { ACCENT }))
                .child(format!("{m}   ✕"))
                .on_click(click(cx, |this, _| this.message = None))
        });
        let busy = self.busy > 0;
        // Over the gallery, messages belong to it.
        let (banner, gallery_banner) = if self.gallery.is_some() { (None, banner) } else { (banner, None) };
        let gallery = self.render_gallery(gallery_banner, window, cx);
        let body: AnyElement = match self.screen.clone() {
            Screen::Loading => div().size_full().flex().items_center().justify_center().child(label("Starting…")).into_any_element(),
            Screen::Broken => self.render_broken(cx),
            Screen::Welcome => self.render_welcome(cx),
            screen => {
                let (asks, pairings) = (self.render_asks(cx), self.render_pairings(cx));
                let content = match screen {
                    Screen::Zone(z) => self.render_zone(z, cx),
                    Screen::Settings => self.render_settings(cx),
                    _ => self.render_home(cx),
                };
                let content = div().children(asks).children(pairings).child(content);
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
                            // Its own id per screen: each one starts at the top.
                            .child(div().id(SharedString::from(format!("content-{:?}", self.screen))).flex_1().overflow_y_scroll().p_6().child(content)),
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
            .child(div().flex_1().min_h_0().child(body))
            // Above the page: one that comes or goes mustn't move what is about to be clicked.
            .children(banner.map(|b| div().absolute().bottom_4().left_0().right_0().px_6().flex().justify_center().child(b)))
            .children(gallery)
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
        move |window, cx| {
            // "Same as the system" follows along while the window is open.
            let on_change = r.downgrade();
            window
                .observe_window_appearance(move |_, cx| {
                    let _ = on_change.update(cx, |_, cx| cx.notify());
                })
                .detach();
            // The window goes to the tray; the pictures needn't stay in memory.
            let on_close = r.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = on_close.update(cx, |r, cx| r.close_gallery(cx));
                true
            });
            r
        },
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
