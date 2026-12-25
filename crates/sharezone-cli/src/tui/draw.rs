//! What the app looks like.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, List, ListItem, ListState, Paragraph, Row as TableRow, Table, TableState, Tabs, Wrap};
use sharezone_accountless::hub::{Pairing, Phase, Stage};
use sharezone_core::RequestPolicy;

use super::{App, FILES, FOLDERS, Form, Mode, OVERVIEW, PEOPLE, Row, SETTINGS, TABS, ZONES};
use crate::text::{self, clean};

const BAD: Color = Color::Red;
const WARN: Color = Color::Yellow;

fn bold(s: impl Into<String>) -> Line<'static> {
    Line::from(s.into()).bold()
}

fn wrapped(lines: Vec<Line<'static>>) -> Paragraph<'static> {
    Paragraph::new(lines).wrap(Wrap { trim: false })
}

fn list<'a>(items: Vec<ListItem<'a>>, title: String) -> List<'a> {
    List::new(items).block(Block::bordered().title(title)).highlight_style(Modifier::REVERSED).highlight_symbol("› ")
}

fn on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

impl App {
    pub(super) fn draw(&self, f: &mut Frame) {
        if let Mode::Pairing(id) = self.mode {
            return self.draw_pairing(f, self.pairing(id));
        }
        let banner = self.banner();
        let said = wrapped(vec![Line::from(clean(&self.said.0))]).style(if self.said.1 { Style::new().fg(BAD) } else { Style::new() });
        let said_lines = if self.said.0.is_empty() { 0 } else { said.line_count(f.area().width).min(4) as u16 };
        let [head, top, body, note, foot] =
            Layout::vertical([Constraint::Length(3), Constraint::Length(banner.is_some() as u16), Constraint::Min(0), Constraint::Length(said_lines), Constraint::Length(1)]).areas(f.area());
        let tabs = Tabs::new(TABS.iter().enumerate().map(|(i, t)| format!("{} {t}", i + 1))).select(self.tab).divider("").block(Block::bordered().title(" ShareZone ")).highlight_style(Modifier::BOLD | Modifier::REVERSED);
        f.render_widget(tabs, head);
        if let Some(b) = banner {
            f.render_widget(Paragraph::new(b).style(Style::new().fg(Color::Black).bg(WARN)), top);
        }
        match self.tab {
            OVERVIEW => self.draw_overview(f, body),
            ZONES => self.draw_zones(f, body),
            FILES => self.draw_files(f, body),
            PEOPLE => self.draw_people(f, body),
            FOLDERS => self.draw_folders(f, body),
            SETTINGS => self.draw_settings(f, body),
            _ => self.draw_service(f, body),
        }
        f.render_widget(said, note);
        f.render_widget(Paragraph::new(self.help()).style(Modifier::DIM), foot);
        match &self.mode {
            Mode::Normal | Mode::Pairing(_) => {}
            Mode::Form(form) => draw_form(f, form, &self.said),
            Mode::Pick { title, items, sel } => {
                let rows: Vec<ListItem> = items.iter().map(|(t, _)| ListItem::new(t.clone())).collect();
                let wide = items.iter().map(|(t, _)| t.chars().count()).max().unwrap_or(0).max(title.chars().count() + 2) as u16 + 6;
                let area = popup(f, wide, rows.len() as u16 + 2);
                f.render_stateful_widget(list(rows, format!(" {title} ")), area, &mut ListState::default().with_selected(Some(*sel)));
            }
            Mode::Sure { text, .. } => popup_text(f, "", vec![Line::from(text.clone()), Line::default(), bold("y yes · n no")]),
            Mode::Question(id) => {
                let Some(t) = self.question(*id) else { return };
                let text = format!("{} wants {}.", clean(&t.who), clean(&t.name));
                popup_text(f, " Someone wants a file ", vec![Line::from(text), Line::default(), bold("y send it · n decline · Esc later")]);
            }
            Mode::Words(q) => popup_text(f, " New recovery phrase ", vec![Line::from(text::words_question(q)), Line::from("If not, someone has that device: it is removed from these zones."), Line::default(), bold("y it was me · n it wasn't · Esc later")]),
            Mode::Phrase { words, names } => {
                let words: Vec<&str> = words.split(' ').collect();
                let mut lines = vec![Line::from("Write these twelve words down and keep them somewhere safe. If you ever lose all your devices, they bring you back into your zones."), Line::default()];
                for (i, row) in words.chunks(3).enumerate() {
                    let cells = row.iter().enumerate().map(|(j, w)| format!("{:>2}. {w:<12}", i * 3 + j + 1));
                    lines.push(bold(cells.collect::<String>()));
                }
                lines.push(Line::default());
                lines.push(Line::from("They are shown only now, and nobody can look them up for you. Whoever has them can take your place."));
                if names.is_none() {
                    lines.push(Line::from("The old ones go on working for whoever has them."));
                }
                lines.push(Line::default());
                lines.push(bold("y I've written them down · Esc back"));
                popup_text(f, " Your recovery phrase ", lines);
            }
        }
    }

    /// What waits for the user.
    fn banner(&self) -> Option<String> {
        let first = self.questions().next();
        if let Some(t) = first {
            return Some(format!(" {} wants {}: press ! to answer", clean(&t.who), clean(&t.name)));
        }
        if !self.st.words.is_empty() {
            return Some(" A new recovery phrase was made on another device: press ! to answer".into());
        }
        if self.opened().next().is_some() {
            return Some(" Someone opened your link: press ! to compare the number".into());
        }
        self.unfinished().next().map(|p| match (&p.stage, p.zone) {
            (Stage::Failed(_), _) => " A link didn't work: press ! to see why".into(),
            (_, Some(_)) => " An invitation is open: press ! to see it".into(),
            _ => " A link is being opened: press ! to see it".into(),
        })
    }

    fn help(&self) -> &'static str {
        match (self.tab, self.st.me.is_some()) {
            (0..=5, false) => "w set up · 1–7 or Tab · q quit",
            (OVERVIEW, _) => "l open a link · n new zone · s sync now · u update · 1–7 or Tab · q quit",
            (ZONES, _) => "i invite · n new · l open a link · e change · x leave · q quit",
            (FILES, _) => "←→ zone · Enter get · a share a file · x stop sharing or getting · q quit",
            (PEOPLE, _) => "←→ zone · i invite · r role · x remove · q quit",
            (FOLDERS, _) if self.st.homeless() > 0 => "a add · d remove · t choose a zone for those without one · q quit",
            (FOLDERS, _) => "a add · d remove · q quit",
            (SETTINGS, _) => "↑↓ choose · Enter change · q quit",
            _ => "i install · u uninstall · t start · o stop · R restart · l logs · q quit",
        }
    }

    fn draw_overview(&self, f: &mut Frame, area: Rect) {
        let st = &self.st;
        let mut lines = vec![];
        match &st.me {
            Some((name, device)) => lines.push(bold(format!("{}, on “{}”", clean(name), clean(device)))),
            None if st.old => lines.extend(text::moved_on(st.homeless()).into_iter().map(|l| Line::from(l).fg(WARN))),
            None => lines.push(bold("Not set up yet: press w")),
        }
        lines.push(Line::default());
        for z in &st.zones {
            let away = z.problem.is_some() && z.is_in;
            let state = if z.is_in { format!(" · {}", text::server_state(z)) } else { String::new() };
            lines.push(Line::from(vec![Span::from(format!("“{}”", clean(&z.settings.name))).bold(), Span::from(format!(" {}{state}", text::standing(z))).fg(if away { WARN } else { Color::Reset })]));
            lines.extend(text::warnings(z).into_iter().map(|w| Line::from(format!("  {w}")).fg(WARN)));
        }
        lines.extend(st.broken.iter().map(|(_, why)| Line::from(format!("A zone can't be opened: {why}")).fg(BAD)));
        if st.zones.is_empty() && st.me.is_some() {
            lines.push(Line::from("You're not in a zone yet. Make one (n), or open a link that someone sent you (l)."));
        }
        lines.push(Line::default());
        lines.push(Line::from(match st.folders.len() {
            0 => "No watched folders.".to_string(),
            1 => "1 watched folder.".into(),
            n => format!("{n} watched folders."),
        }));
        if st.homeless() > 0 && st.me.is_some() {
            lines.push(Line::from("Some of them have no zone (any more), and nothing in them is shared: press 5.").fg(WARN));
        }
        let policy = format!("Requests for files: {}.", text::policy(st.prefs.policy));
        lines.push(Line::from(policy));
        if st.prefs.policy != RequestPolicy::AlwaysAuto {
            lines.push(Line::from("If nobody watches this machine, they stay unanswered: see Settings.").dim());
        }
        lines.push(Line::default());
        lines.push(if st.service {
            Line::from("The service runs: files are shared and handed out also when this window is closed.")
        } else {
            Line::from("The service doesn't run: files are shared and handed out only while this window is open. Press 7 to install it.").fg(WARN)
        });
        f.render_widget(wrapped(lines).block(Block::bordered().title(format!(" ShareZone {} ", crate::wire::VERSION))), area);
    }

    fn draw_zones(&self, f: &mut Frame, area: Rect) {
        let [left, right] = Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(area);
        let items = self.st.zones.iter().map(|z| ListItem::new(clean(&z.settings.name))).collect();
        f.render_stateful_widget(list(items, " Zones ".into()), left, &mut ListState::default().with_selected(self.here().map(|_| self.zone)));
        let Some(z) = self.here() else {
            let text = "Make a zone and invite others or your own devices, or open a link that someone sent you.";
            return f.render_widget(wrapped(vec![Line::from(text)]).block(Block::bordered()), right);
        };
        let mut lines = vec![Line::from(text::standing(z))];
        if z.is_in {
            let active = z.people.iter().filter(|p| !p.me && p.devices.keys().any(|d| z.here.contains(d))).count();
            if active > 0 {
                lines.push(Line::from(format!("{active} of the others active now")));
            }
            lines.push(Line::from(text::server_state(z)).fg(if z.problem.is_some() { WARN } else { Color::Reset }));
            lines.extend(text::warnings(z).into_iter().map(|w| Line::from(w).fg(WARN)));
            lines.push(Line::default());
            lines.push(Line::from(format!("Files stay listed for {}.", text::days(z.settings.days))));
            if z.settings.strip_gps {
                lines.push(Line::from("Location data is taken out of photos."));
            }
            lines.push(Line::from(if self.st.auto_get.contains(&z.id) { "New files are got by themselves here." } else { "Files are got only when you ask for them." }));
        } else if !z.leaving {
            lines.push(Line::from("Someone removed you or this device. Files you got are still here. Press x to take it off the list."));
        }
        lines.push(Line::default());
        lines.push(Line::from(format!("Code: {}", text::zone_id(&z.id))).dim());
        f.render_widget(wrapped(lines).block(Block::bordered().title(format!(" {} ", clean(&z.settings.name)))), right);
    }

    /// The zone's name, for the tabs that show one at a time.
    fn title(&self, what: &str) -> String {
        match self.here() {
            Some(z) if self.st.zones.len() > 1 => format!(" {what} “{}” (zone {} of {}) ", clean(&z.settings.name), self.zone + 1, self.st.zones.len()),
            Some(z) => format!(" {what} “{}” ", clean(&z.settings.name)),
            None => " No zone yet ".into(),
        }
    }

    fn draw_files(&self, f: &mut Frame, area: Rect) {
        let block = Block::bordered().title(self.title("Files in"));
        if self.files.is_empty() {
            return f.render_widget(wrapped(vec![Line::from("Nothing is shared here right now.")]).block(block), area);
        }
        let z = self.here();
        let rows = self.files.iter().map(|x| {
            let state = match self.download(x).map(|t| (&t.phase, t.done * 100 / t.total.max(1))) {
                Some((Phase::Asking | Phase::Question, _)) => Cell::from("asking"),
                Some((Phase::Moving, p)) => Cell::from(format!("{p} %")),
                Some((Phase::Failed(_), _)) => Cell::from("failed").fg(BAD),
                None if x.mine => Cell::from("shared"),
                None if x.path.is_some() => Cell::from("here"),
                None => Cell::from(""),
            };
            let who = z.map(|z| clean(&z.whose(&x.shared.device))).unwrap_or_default();
            TableRow::new([Cell::from(clean(&x.shared.meta.name)), Cell::from(text::size(x.shared.meta.size)), Cell::from(who), Cell::from(text::when(x.shared.at)), state])
        });
        let wide = [Constraint::Fill(3), Constraint::Length(7), Constraint::Fill(2), Constraint::Length(12), Constraint::Length(6)];
        let table = Table::new(rows, wide).block(block).row_highlight_style(Modifier::REVERSED);
        let at = self.sel[FILES].min(self.files.len() - 1);
        let why = self.download(&self.files[at]).and_then(|t| match &t.phase {
            Phase::Failed(why) => Some(why),
            _ => None,
        });
        let [top, bottom] = Layout::vertical([Constraint::Min(0), Constraint::Length(if why.is_some() { 2 } else { 0 })]).areas(area);
        f.render_stateful_widget(table, top, &mut TableState::default().with_selected(Some(at)));
        if let Some(why) = why {
            f.render_widget(wrapped(vec![Line::from(clean(why)).fg(BAD)]), bottom);
        }
    }

    fn draw_people(&self, f: &mut Frame, area: Rect) {
        let z = self.here();
        let rows = self.rows();
        let items = rows.iter().map(|r| match r {
            Row::Person(p) => ListItem::new(Line::from(vec![Span::from(clean(&p.label())).bold(), Span::from(format!(" · {}{}", text::role(p.role), if p.me { " (you)" } else { "" }))])),
            Row::Device(_, id, name) => {
                let (this, here) = z.map(|z| (z.device == *id, z.here.contains(*id))).unwrap_or_default();
                ListItem::new(format!("    {}{}", clean(name), if this { " (this device)" } else if here { "" } else { ", not active right now" }))
            }
        });
        let items: Vec<ListItem> = items.collect();
        let at = (!items.is_empty()).then(|| self.sel[PEOPLE].min(items.len() - 1));
        f.render_stateful_widget(list(items, self.title("People in")), area, &mut ListState::default().with_selected(at));
    }

    fn draw_folders(&self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self.st.folders.iter().map(|x| {
            let zone = match x.zone.map(|z| self.st.zone(&z)) {
                Some(Some(z)) if z.can_share() => Span::from(format!("“{}”", clean(&z.settings.name))),
                Some(Some(z)) => Span::from(format!("“{}”, but you can't share there", clean(&z.settings.name))).fg(WARN),
                _ => Span::from("no zone: nothing in it is shared").fg(WARN),
            };
            ListItem::new(Line::from(vec![Span::from(format!("{} → ", text::path(&x.path))), zone]))
        }).collect();
        let [top, rest] = Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(area);
        f.render_widget(wrapped(vec![Line::from("Files added to these folders are shared, once they haven't changed for two minutes. Files that were there before are not.").dim()]), top);
        if items.is_empty() {
            return f.render_widget(Paragraph::new("No folders watched.").block(Block::bordered().title(" Watched folders ")), rest);
        }
        let at = self.sel[FOLDERS].min(items.len() - 1);
        f.render_stateful_widget(list(items, " Watched folders ".into()), rest, &mut ListState::default().with_selected(Some(at)));
    }

    fn draw_settings(&self, f: &mut Frame, area: Rect) {
        let p = self.st.prefs;
        let two = |a: &str, b: String| ListItem::new(vec![bold(a), Line::from(format!("  {b}")).dim()]);
        let items = vec![
            two("When another device wants a file from here", text::policy(p.policy).to_string()),
            two(&format!("Take location data out of photos: {}", on_off(p.strip_gps)), "for photos shared from now on".into()),
            two(&format!("Hide this machine's IP address from others: {}", on_off(p.relay_only)), "slower: everything goes through the server, still encrypted".into()),
            two("Server for new zones", if self.st.server.is_empty() { "none yet: you or someone you know runs it".into() } else { clean(&self.st.server) }),
            two("New recovery phrase…", "if you lost the old one".into()),
            two("Forget everything…", "leave all zones with this device and delete everything about them here".into()),
        ];
        f.render_stateful_widget(list(items, " Settings of this device ".into()), area, &mut ListState::default().with_selected(Some(self.sel[SETTINGS])));
    }

    fn draw_service(&self, f: &mut Frame, area: Rect) {
        let mut lines = vec![
            Line::from(format!("Running: {}", self.svc.1)),
            Line::from(format!("Starts at login: {}", self.svc.0)),
            Line::default(),
            Line::from("The service shares new files from the watched folders and hands out files, also when nobody is here. i installs and starts it, u removes it. It has nothing to do with the ShareZone server.").dim(),
            Line::default(),
        ];
        // The latest are at the end.
        let room = area.height.saturating_sub(lines.len() as u16 + 4) as usize;
        lines.extend(self.svc_lines.iter().skip(self.svc_lines.len().saturating_sub(room)).map(|l| Line::from(clean(l))));
        f.render_widget(wrapped(lines).block(Block::bordered().title(" Background service ")), area);
    }

    // ------------------------------------------------------------- links

    /// The whole screen, so that there's room for the code.
    fn draw_pairing(&self, f: &mut Frame, p: Option<&Pairing>) {
        let area = f.area();
        let Some(p) = p else { return f.render_widget("One moment…", area) };
        let ours = p.zone.is_some();
        let zone = p.zone.and_then(|z| self.st.zone(&z)).map(|z| clean(&z.settings.name)).unwrap_or_default();
        let end = |keys: &str| vec![Line::default(), bold(keys.to_string())];
        let mut lines = match &p.stage {
            Stage::Waiting if ours => {
                let (head, what) = text::invitation(p, &zone);
                let runs = if self.st.service { "the service runs" } else { "this window is open" };
                let mut l = vec![bold(head), Line::default(), Line::from(what), Line::default(), Line::from(format!("Works once, for {}, and only while {runs}.", text::when(p.until)))];
                l.extend(end("l show the link to copy it"));
                l.push(bold("x take it back"));
                l.push(bold("Esc go on in the background"));
                return self.draw_qr(f, &p.link, l);
            }
            Stage::Waiting => vec![bold("Opening the link…"), Line::default(), Line::from("ShareZone has to run on the other side.")].into_iter().chain(end("x cancel · Esc go on in the background")).collect(),
            Stage::Compare { code, .. } => {
                let (head, what) = match text::compare(p).filter(|_| ours) {
                    Some((head, what, _)) => (head, what),
                    None => ("Compare this number".into(), text::compare_there(p).into()),
                };
                let mut l = vec![bold(head), Line::default(), Line::from(what), Line::default(), Line::from(format!("  {}  ", text::number(code))).bold().reversed()];
                l.extend(end(if ours { "y it's the same: let them in · n it's different" } else { "Waiting for the other side… · x cancel" }));
                l
            }
            Stage::Working => vec![bold(if ours { "Letting the other side in…" } else { "Getting the zone…" })],
            Stage::Done(_) => vec![bold("Done.")].into_iter().chain(end("Enter go on")).collect(),
            Stage::Failed(why) => vec![bold("That didn't work."), Line::default(), Line::from(clean(why)).fg(BAD)].into_iter().chain(end("Enter go on")).collect(),
        };
        if !self.said.0.is_empty() && self.said.1 {
            lines.push(Line::from(clean(&self.said.0)).fg(BAD));
        }
        let box_ = Block::bordered().title(" ShareZone ");
        f.render_widget(wrapped(lines).block(box_), area);
    }

    fn draw_qr(&self, f: &mut Frame, link: &str, mut lines: Vec<Line<'static>>) {
        let qr = text::qr(link);
        let (w, h) = (qr.first().map_or(0, |l| l.chars().count()) as u16, qr.len() as u16);
        let area = f.area();
        if area.width < w + 30 || area.height < h {
            lines.push(Line::default());
            lines.push(Line::from(format!("For a QR code, make the window larger (at least {} × {h}).", w + 30)).dim());
            return f.render_widget(wrapped(lines).block(Block::bordered().title(" ShareZone ")), area);
        }
        let [left, _, right] = Layout::horizontal([Constraint::Length(w), Constraint::Length(2), Constraint::Min(0)]).areas(area);
        let colors = Style::new().fg(Color::Black).bg(Color::White);
        f.render_widget(Paragraph::new(qr.into_iter().map(Line::from).collect::<Vec<_>>()).style(colors), Rect { height: h, ..left });
        f.render_widget(wrapped(lines), right);
    }
}

fn draw_form(f: &mut Frame, form: &Form, said: &(String, bool)) {
    let mut lines = vec![Line::from(form.about), Line::default()];
    let label = form.fields.iter().map(|(l, _)| l.chars().count()).max().unwrap_or(0);
    let wide = 76u16.min(f.area().width);
    let room = (wide as usize).saturating_sub(label + 8);
    for (i, (l, v)) in form.fields.iter().enumerate() {
        let here = i == form.focus;
        // The end is what's being typed.
        let shown: String = v.chars().skip(v.chars().count().saturating_sub(room)).collect();
        let line = Line::from(format!("{} {l:<label$}  {shown}{}", if here { "›" } else { " " }, if here { "▏" } else { "" }));
        lines.push(if here { line.bold() } else { line });
    }
    if said.1 {
        lines.extend([Line::default(), Line::from(clean(&said.0)).fg(BAD)]);
    }
    lines.extend([Line::default(), Line::from(if form.fields.len() > 1 { "Tab next · Ctrl+U empty · Enter go on · Esc back" } else { "Ctrl+U empty · Enter go on · Esc back" }).dim()]);
    popup_text(f, &format!(" {} ", form.title), lines);
}

fn popup_text(f: &mut Frame, title: &str, lines: Vec<Line<'static>>) {
    let wide = 76u16.min(f.area().width);
    let p = wrapped(lines).block(Block::bordered().title(title.to_string()));
    let area = popup(f, wide, p.line_count(wide.saturating_sub(2)) as u16);
    f.render_widget(p, area);
}

fn popup(f: &mut Frame, w: u16, h: u16) -> Rect {
    let a = f.area();
    let (w, h) = (w.min(a.width), h.min(a.height));
    let r = Rect::new((a.width - w) / 2, (a.height - h) / 2, w, h);
    f.render_widget(Clear, r);
    r
}
