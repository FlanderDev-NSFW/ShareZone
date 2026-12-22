//! The terminal UI (ratatui). Tabs: Overview, Zones, Folders, Devices, Service.
//!
//! Network calls happen only on an explicit key press (or a refresh), so the screen stays
//! responsive; each one shows "working…" first.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use ratatui::{DefaultTerminal, Frame};
use sharezone_core::{CachedEntry, Core, OwnDevice};
use sharezone_proto::ZoneInfo;

use crate::config::{Config, DEFAULT_SERVER, Folder, Paths};
use crate::{device, scan, service, update};

const TABS: [&str; 5] = ["Overview", "Zones", "Folders", "Devices", "Service"];

enum Mode {
    Normal,
    Setup { fields: [String; 4], focus: usize },
    Prompt { kind: Prompt, label: &'static str, buf: String },
}

#[derive(Clone, Copy)]
enum Prompt {
    NewZone,
    FolderPath,
    ApproveCode,
}

/// Work the UI asks for; run after the screen has been drawn once more.
enum Action {
    None,
    Sync,
    Refresh,
    Login { server: String, user: String, password: String, name: String },
    NewZone(String),
    AddFolder(String),
    RemoveFolder,
    Approve(String),
    Service(&'static str),
    Update,
}

pub struct App {
    paths: Paths,
    cfg: Config,
    core: Option<Arc<Core>>,
    tab: usize,
    zones: Vec<ZoneInfo>,
    zone_sel: usize,
    entries: Vec<CachedEntry>,
    devices: Vec<OwnDevice>,
    dev_sel: usize,
    folder_sel: usize,
    folder_zone: usize,
    device_state: String,
    fingerprint: String,
    svc: (String, String),
    svc_lines: Vec<String>,
    mode: Mode,
    msg: String,
    quit: bool,
    last_svc: Instant,
}

pub async fn run(paths: Paths, cfg: Config) -> Result<()> {
    let mut app = App::new(paths, cfg);
    app.connect().await;
    let mut term = ratatui::init();
    let result = app.event_loop(&mut term).await;
    ratatui::restore();
    result
}

impl App {
    fn new(paths: Paths, cfg: Config) -> Self {
        let svc = service::state(&paths);
        Self {
            paths,
            cfg,
            core: None,
            tab: 0,
            zones: vec![],
            zone_sel: 0,
            entries: vec![],
            devices: vec![],
            dev_sel: 0,
            folder_sel: 0,
            folder_zone: 0,
            device_state: "not signed in".into(),
            fingerprint: String::new(),
            svc,
            svc_lines: vec![],
            mode: Mode::Normal,
            msg: String::new(),
            quit: false,
            last_svc: Instant::now(),
        }
    }

    /// Open the device if it's set up; otherwise show the sign-in form.
    async fn connect(&mut self) {
        if self.cfg.username.is_some() {
            match device::open(&self.paths, &self.cfg) {
                Ok(core) if core.is_signed_in() => {
                    self.core = Some(core);
                    self.refresh().await;
                    return;
                }
                Ok(_) => {}
                Err(e) => self.msg = format!("{e:#}"),
            }
        }
        self.mode = Mode::Setup {
            fields: [
                if self.cfg.server.is_empty() { DEFAULT_SERVER.to_string() } else { self.cfg.server.clone() },
                self.cfg.username.clone().unwrap_or_default(),
                String::new(),
                self.cfg.device_name.clone().unwrap_or_else(default_device_name),
            ],
            focus: 1,
        };
    }

    async fn event_loop(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        loop {
            term.draw(|f| self.draw(f))?;
            if self.quit {
                return Ok(());
            }
            if event::poll(Duration::from_millis(200))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        let action = self.on_key(key);
                        if !matches!(action, Action::None) {
                            self.msg = "working…".into();
                            term.draw(|f| self.draw(f))?;
                            self.perform(action).await;
                        }
                    }
                }
            }
            if self.last_svc.elapsed() > Duration::from_secs(5) {
                self.svc = service::state(&self.paths);
                self.last_svc = Instant::now();
            }
        }
    }

    // ---------------------------------------------------------------- actions

    async fn perform(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Refresh => {
                self.refresh().await;
                self.msg = "refreshed".into();
            }
            Action::Sync => {
                let r = match self.core.clone() {
                    Some(core) => device::scan_and_sync(&self.paths, &self.cfg, &core).await.map(|(p, s)| format!("published {p} new file(s); {s} zone(s) synced")),
                    None => Err(anyhow::anyhow!("sign in first")),
                };
                self.report(r);
                self.refresh().await;
            }
            Action::Login { server, user, password, name } => {
                match device::login(&self.paths, &mut self.cfg, &server, &user, &password, &name).await {
                    Ok(state) => {
                        self.core = device::open(&self.paths, &self.cfg).ok();
                        self.msg = if state.as_str() == "pending" {
                            "signed in; this device waits for approval from another of your devices".into()
                        } else {
                            "signed in".into()
                        };
                        self.mode = Mode::Normal;
                        self.refresh().await;
                    }
                    Err(e) => {
                        self.msg = format!("{e:#}");
                        self.mode = Mode::Setup { fields: [server, user, String::new(), name], focus: 2 };
                    }
                }
            }
            Action::NewZone(name) => {
                let r = match self.core.clone() {
                    Some(core) => core.create_zone(&name).await.map(|_| "zone created".to_string()).map_err(Into::into),
                    None => Err(anyhow::anyhow!("sign in first")),
                };
                self.report(r);
                self.refresh().await;
            }
            Action::AddFolder(path) => {
                let r = self.add_folder(&path);
                self.report(r);
            }
            Action::RemoveFolder => {
                if self.folder_sel < self.cfg.folders.len() {
                    self.cfg.folders.remove(self.folder_sel);
                    self.folder_sel = self.folder_sel.saturating_sub(1);
                    let r = self.cfg.save(&self.paths).map(|_| "no longer watched".to_string());
                    self.report(r);
                }
            }
            Action::Approve(code) => {
                let r = match self.core.clone() {
                    Some(core) => device::approve_by_code(&core, &code).await.map(|n| format!("approved {n}")),
                    None => Err(anyhow::anyhow!("sign in first")),
                };
                self.report(r);
                self.refresh().await;
            }
            Action::Update => {
                let r = update::install(&self.paths).await;
                self.msg = match r {
                    Ok(Some(v)) => format!("updated to {v}; quit and start sharezone-cli again to use it"),
                    Ok(None) => format!("up to date ({})", sharezone_update::CURRENT),
                    Err(e) => format!("{e:#}"),
                };
            }
            Action::Service(verb) => {
                let r = match verb {
                    "install" => service::install(&self.paths, &self.cfg),
                    "uninstall" => service::uninstall(&self.paths),
                    "logs" => service::logs(&self.paths),
                    v => service::control(&self.paths, v),
                };
                match r {
                    Ok(lines) => {
                        self.msg = lines.first().cloned().unwrap_or_default();
                        self.svc_lines = lines;
                    }
                    Err(e) => {
                        self.msg = format!("{e:#}");
                        self.svc_lines.clear();
                    }
                }
                self.svc = service::state(&self.paths);
                self.last_svc = Instant::now();
            }
        }
    }

    fn add_folder(&mut self, raw: &str) -> Result<String> {
        let Some(zone) = self.zones.get(self.folder_zone) else {
            anyhow::bail!("create a zone first");
        };
        let expanded = match raw.strip_prefix("~/") {
            Some(rest) => std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest),
            None => std::path::PathBuf::from(raw),
        };
        let path = std::fs::canonicalize(&expanded)?;
        if !path.is_dir() {
            anyhow::bail!("that isn't a folder");
        }
        let folder = Folder { path, zone: zone.id.to_string() };
        if self.cfg.folders.contains(&folder) {
            anyhow::bail!("that folder is already watched for this zone");
        }
        let core = self.core.clone().ok_or_else(|| anyhow::anyhow!("sign in first"))?;
        let mut seen = crate::config::load_seen(&self.paths);
        scan::scan_folder(&core, &folder, &mut seen, true)?;
        crate::config::save_seen(&self.paths, &seen)?;
        self.cfg.folders.push(folder);
        self.cfg.save(&self.paths)?;
        Ok("watching it; files added from now on are shared".into())
    }

    fn report(&mut self, r: Result<String>) {
        self.msg = match r {
            Ok(m) => m,
            Err(e) => format!("{e:#}"),
        };
    }

    async fn refresh(&mut self) {
        let Some(core) = self.core.clone() else { return };
        match core.zones().await {
            Ok(z) => self.zones = z,
            Err(e) => self.msg = format!("{e:#}"),
        }
        if let Ok(devs) = core.own_devices().await {
            self.devices = devs;
        }
        self.device_state = core.device_state().await.map(|s| s.as_str().to_string()).unwrap_or_else(|_| "unknown".into());
        self.fingerprint = core.account_fingerprint().unwrap_or_default();
        self.zone_sel = self.zone_sel.min(self.zones.len().saturating_sub(1));
        self.folder_zone = self.folder_zone.min(self.zones.len().saturating_sub(1));
        self.load_entries();
    }

    /// Entries of the selected zone, from the local copy (no network).
    fn load_entries(&mut self) {
        self.entries = match (self.core.as_ref(), self.zones.get(self.zone_sel)) {
            (Some(core), Some(z)) => core.entries(&z.id).unwrap_or_default(),
            _ => vec![],
        };
    }

    // ---------------------------------------------------------------- keys

    fn on_key(&mut self, key: KeyEvent) -> Action {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return Action::None;
        }
        match &mut self.mode {
            Mode::Setup { fields, focus } => match key.code {
                KeyCode::Esc => {
                    if self.core.is_some() {
                        self.mode = Mode::Normal;
                    }
                }
                KeyCode::Tab | KeyCode::Down => *focus = (*focus + 1) % 4,
                KeyCode::BackTab | KeyCode::Up => *focus = (*focus + 3) % 4,
                KeyCode::Backspace => {
                    fields[*focus].pop();
                }
                KeyCode::Char(c) => fields[*focus].push(c),
                KeyCode::Enter => {
                    if *focus < 3 {
                        *focus += 1;
                    } else {
                        let [server, user, password, name] = fields.clone();
                        self.mode = Mode::Normal;
                        return Action::Login { server, user, password, name };
                    }
                }
                _ => {}
            },
            Mode::Prompt { kind, buf, .. } => match key.code {
                KeyCode::Esc => self.mode = Mode::Normal,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => buf.push(c),
                KeyCode::Enter => {
                    let (kind, text) = (*kind, buf.trim().to_string());
                    self.mode = Mode::Normal;
                    if text.is_empty() {
                        return Action::None;
                    }
                    return match kind {
                        Prompt::NewZone => Action::NewZone(text),
                        Prompt::FolderPath => Action::AddFolder(text),
                        Prompt::ApproveCode => Action::Approve(text),
                    };
                }
                _ => {}
            },
            Mode::Normal => return self.on_normal_key(key),
        }
        Action::None
    }

    fn on_normal_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Char('q') => {
                self.quit = true;
                return Action::None;
            }
            KeyCode::Char(c @ '1'..='5') => {
                self.tab = c as usize - '1' as usize;
                return Action::None;
            }
            KeyCode::Tab => {
                self.tab = (self.tab + 1) % TABS.len();
                return Action::None;
            }
            _ => {}
        }
        let (up, down) = (key.code == KeyCode::Up, key.code == KeyCode::Down);
        match self.tab {
            0 => match key.code {
                KeyCode::Char('r') => return Action::Refresh,
                KeyCode::Char('s') if self.core.is_some() => return Action::Sync,
                KeyCode::Char('u') => return Action::Update,
                _ => {}
            },
            1 => {
                if up && self.zone_sel > 0 {
                    self.zone_sel -= 1;
                    self.load_entries();
                } else if down && self.zone_sel + 1 < self.zones.len() {
                    self.zone_sel += 1;
                    self.load_entries();
                }
                match key.code {
                    KeyCode::Char('n') if self.core.is_some() => self.mode = Mode::Prompt { kind: Prompt::NewZone, label: "New zone name", buf: String::new() },
                    KeyCode::Char('s') if self.core.is_some() => return Action::Sync,
                    KeyCode::Char('r') => return Action::Refresh,
                    _ => {}
                }
            }
            2 => {
                if up {
                    self.folder_sel = self.folder_sel.saturating_sub(1);
                } else if down && self.folder_sel + 1 < self.cfg.folders.len() {
                    self.folder_sel += 1;
                }
                match key.code {
                    KeyCode::Left if self.folder_zone > 0 => self.folder_zone -= 1,
                    KeyCode::Right if self.folder_zone + 1 < self.zones.len() => self.folder_zone += 1,
                    KeyCode::Char('a') if self.core.is_some() => self.mode = Mode::Prompt { kind: Prompt::FolderPath, label: "Folder to share from", buf: String::new() },
                    KeyCode::Char('d') if !self.cfg.folders.is_empty() => return Action::RemoveFolder,
                    KeyCode::Char('s') if self.core.is_some() => return Action::Sync,
                    _ => {}
                }
            }
            3 => {
                if up {
                    self.dev_sel = self.dev_sel.saturating_sub(1);
                } else if down && self.dev_sel + 1 < self.devices.len() {
                    self.dev_sel += 1;
                }
                match key.code {
                    KeyCode::Char('a') if self.core.is_some() => self.mode = Mode::Prompt { kind: Prompt::ApproveCode, label: "Code shown on the new device", buf: String::new() },
                    KeyCode::Char('r') => return Action::Refresh,
                    _ => {}
                }
            }
            _ => {
                let verb = match key.code {
                    KeyCode::Char('i') => "install",
                    KeyCode::Char('u') => "uninstall",
                    KeyCode::Char('t') => "start",
                    KeyCode::Char('o') => "stop",
                    KeyCode::Char('R') => "restart",
                    KeyCode::Char('l') => "logs",
                    KeyCode::Char('s') => {
                        self.svc = service::state(&self.paths);
                        return Action::None;
                    }
                    _ => return Action::None,
                };
                return Action::Service(verb);
            }
        }
        Action::None
    }

    // ---------------------------------------------------------------- drawing

    fn draw(&self, f: &mut Frame) {
        let [head, body, prompt, foot] = Layout::vertical([Constraint::Length(3), Constraint::Min(0), Constraint::Length(1), Constraint::Length(1)]).areas(f.area());
        let tabs = Tabs::new(TABS.iter().enumerate().map(|(i, t)| format!("{} {t}", i + 1)))
            .select(self.tab)
            .block(Block::bordered().title(" ShareZone "))
            .highlight_style(Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED));
        f.render_widget(tabs, head);
        match self.tab {
            0 => self.draw_overview(f, body),
            1 => self.draw_zones(f, body),
            2 => self.draw_folders(f, body),
            3 => self.draw_devices(f, body),
            _ => self.draw_service(f, body),
        }
        if let Mode::Prompt { label, buf, .. } = &self.mode {
            f.render_widget(Paragraph::new(format!("{label}: {buf}▏")).style(Style::new().add_modifier(Modifier::BOLD)), prompt);
        }
        let help = match self.tab {
            0 => "r refresh · s sync now · u check for and install an update",
            1 => "↑↓ zone · n new zone · s sync now · r refresh",
            2 => "↑↓ folder · ←→ zone for new folders · a add · d remove · s sync now",
            3 => "↑↓ device · a approve (code) · r refresh",
            _ => "i install · u uninstall · t start · o stop · R restart · l logs · s status",
        };
        f.render_widget(Paragraph::new(format!("{help} · 1–5 tabs · q quit   {}", self.msg)), foot);
        if let Mode::Setup { fields, focus } = &self.mode {
            draw_setup(f, fields, *focus);
        }
    }

    fn draw_overview(&self, f: &mut Frame, area: Rect) {
        let signed = self.cfg.username.clone().unwrap_or_else(|| "nobody".into());
        let lines = vec![
            Line::from(format!("Server: {}", self.cfg.server)),
            Line::from(format!("Signed in as: {signed}")),
            Line::from(format!("Device: {} · {}", self.cfg.device_name.clone().unwrap_or_default(), self.device_state)),
            Line::from(format!("Account fingerprint: {}", if self.fingerprint.is_empty() { "—" } else { &self.fingerprint })),
            Line::from(format!("Zones: {}", self.zones.len())),
            Line::from(format!("Watched folders: {}", self.cfg.folders.len())),
            Line::from(format!("Service: starts at login {}, running {}", self.svc.0, self.svc.1)),
            Line::from(""),
            Line::from("Files you add to a watched folder are shared to its zone. The service does this while it runs; this window only needs to be open to change settings."),
        ];
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::bordered().title(" Overview ")), area);
    }

    fn draw_zones(&self, f: &mut Frame, area: Rect) {
        let [left, right] = Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(area);
        let items: Vec<ListItem> = self
            .zones
            .iter()
            .map(|z| ListItem::new(format!("{} · {} · {} member(s)", z.settings.name, z.my_role.as_str(), z.members.len())))
            .collect();
        let mut state = ListState::default().with_selected((!self.zones.is_empty()).then_some(self.zone_sel));
        f.render_stateful_widget(list(items, " Zones "), left, &mut state);
        let me = self.core.as_ref().map(|c| c.device_id());
        let rows: Vec<ListItem> = self
            .entries
            .iter()
            .map(|e| match (&e.meta, &e.problem) {
                (Some(m), None) => {
                    let from = if Some(&e.source_device) == me.as_ref() { "this device".to_string() } else { short(&e.source_device) };
                    ListItem::new(format!("{} · {} B · {} · from {from}", m.name, m.size, m.kind.as_str()))
                }
                (_, problem) => ListItem::new(format!("(can't be shown: {})", problem.clone().unwrap_or_default())),
            })
            .collect();
        let rows = if rows.is_empty() { vec![ListItem::new("Nothing shared in this zone yet.")] } else { rows };
        f.render_widget(List::new(rows).block(Block::bordered().title(" Entries ")), right);
    }

    fn draw_folders(&self, f: &mut Frame, area: Rect) {
        let [top, rest] = Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(area);
        let zone = self.zones.get(self.folder_zone).map(|z| z.settings.name.clone()).unwrap_or_else(|| "no zone".into());
        f.render_widget(Paragraph::new(format!("New folders share to: {zone}   (←/→ to change)")).block(Block::bordered()), top);
        let items: Vec<ListItem> = self
            .cfg
            .folders
            .iter()
            .map(|folder| {
                let name = self.zones.iter().find(|z| z.id.to_string() == folder.zone).map(|z| z.settings.name.clone()).unwrap_or_else(|| "zone not found".into());
                ListItem::new(format!("{}  →  {name}", folder.path.display()))
            })
            .collect();
        let items = if items.is_empty() { vec![ListItem::new("No folders watched. Press a to add one.")] } else { items };
        let mut state = ListState::default().with_selected((!self.cfg.folders.is_empty()).then_some(self.folder_sel));
        f.render_stateful_widget(list(items, " Watched folders "), rest, &mut state);
    }

    fn draw_devices(&self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .devices
            .iter()
            .map(|d| {
                let mut s = format!("{} · {} · {}", d.info.name, d.info.platform.as_str(), d.info.state.as_str());
                if d.is_this_device {
                    s.push_str(" · this device");
                }
                if !d.trusted {
                    s.push_str(" · not verified");
                }
                if d.info.state.as_str() == "pending" {
                    s.push_str(&format!(" · code {}", d.link_code));
                }
                ListItem::new(s)
            })
            .collect();
        let items = if items.is_empty() { vec![ListItem::new("No devices yet.")] } else { items };
        let mut state = ListState::default().with_selected((!self.devices.is_empty()).then_some(self.dev_sel));
        f.render_stateful_widget(list(items, " Your devices "), area, &mut state);
    }

    fn draw_service(&self, f: &mut Frame, area: Rect) {
        let mut lines = vec![
            Line::from(format!("Starts at login: {}", self.svc.0)),
            Line::from(format!("Running: {}", self.svc.1)),
            Line::from(""),
            Line::from("i installs and starts it, u removes it. It runs `sharezone-cli daemon`; it doesn't touch the ShareZone server."),
            Line::from(""),
        ];
        lines.extend(self.svc_lines.iter().map(|l| Line::from(l.clone())));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::bordered().title(" Background service ")), area);
    }
}

fn list<'a>(items: Vec<ListItem<'a>>, title: &'a str) -> List<'a> {
    List::new(items)
        .block(Block::bordered().title(title))
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol("› ")
}

fn draw_setup(f: &mut Frame, fields: &[String; 4], focus: usize) {
    let labels = ["Server", "Username", "Password", "Device name"];
    let area = centered(f.area(), 70, 14);
    f.render_widget(Clear, area);
    let mut lines: Vec<Line> = vec![Line::from("Sign this device in. The password is only kept in memory."), Line::from("")];
    for (i, (label, value)) in labels.iter().zip(fields.iter()).enumerate() {
        let shown = if i == 2 { "•".repeat(value.chars().count()) } else { value.clone() };
        let marker = if i == focus { "›" } else { " " };
        lines.push(Line::from(format!("{marker} {label:<12} {shown}{}", if i == focus { "▏" } else { "" })));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("Tab/↑↓ moves · Enter continues, and signs in on the last field"));
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::bordered().title(" Sign in ")), area);
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

fn short(id: &str) -> String {
    id.chars().take(12).collect()
}

fn default_device_name() -> String {
    std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "this computer".into())
}

