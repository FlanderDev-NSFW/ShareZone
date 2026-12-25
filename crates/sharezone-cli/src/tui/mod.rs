//! The terminal UI (ratatui). What it shows is a [`State`] from whoever has the zones open; what
//! it does are the same requests that the commands make. While no service runs, it does the
//! service's work itself.
//!
//! [`App`] knows nothing of all that: keys go in, things to do come out. So it can be tested
//! without a terminal.

mod draw;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::execute;
use serde_json::Value;
use sharezone_accountless::{
    hub::{Pairing, Phase, Prefs, Stage, Transfer, WordsQuestion, ZoneView, explain},
    join::{Link, Purpose},
    phrase,
    zone::Person,
};
use sharezone_core::RequestPolicy;
use sharezone_proto::{ZoneId, ZoneRole};
use tokio::sync::{mpsc, watch};

use crate::client::Client;
use crate::cmd::{cant, forget_text, leave_text};
use crate::paths::{Paths, expand, host_name};
use crate::text::{self, clean};
use crate::wire::{File, Folder, Given, InviteAs, Request, State, ZoneChange};
use crate::{daemon, service, update};

const TABS: [&str; 7] = ["Overview", "Zones", "Files", "People", "Folders", "Settings", "Service"];
const OVERVIEW: usize = 0;
const ZONES: usize = 1;
const FILES: usize = 2;
const PEOPLE: usize = 3;
const FOLDERS: usize = 4;
const SETTINGS: usize = 5;

/// What was asked for in a form.
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    New,
    Device,
    Lost,
    Zone,
    Link,
    /// A link that needs the recovery phrase, too.
    Words(String),
    Folder(ZoneId),
    Share(ZoneId),
    Rename(ZoneId),
    Days(ZoneId),
    Server,
}

struct Form {
    kind: Kind,
    title: &'static str,
    about: &'static str,
    fields: Vec<(&'static str, String)>,
    focus: usize,
}

/// Something to do later, after a choice or a question.
#[derive(Debug, Clone, PartialEq)]
enum Act {
    Form(Kind),
    Sure(String, Request, String),
    Call(Request, Then),
}

/// What to do with the answer.
#[derive(Debug, Clone, PartialEq)]
enum Then {
    Say(String),
    /// It's the number of an invitation or an opened link: show it.
    Pairing,
    Nothing,
    Next(Request, Box<Then>),
    Got,
    Shared,
    Took,
    Words,
    Forgotten,
}

/// What the program around has to do.
#[derive(Debug, Clone, PartialEq)]
enum Do {
    Call(Request, Then),
    Service(&'static str),
    Update,
    /// On an empty screen, where it can be copied.
    ShowLink(String),
}

enum Mode {
    Normal,
    Form(Form),
    Pick { title: String, items: Vec<(String, Act)>, sel: usize },
    Sure { text: String, act: Request, said: String },
    /// The new recovery phrase. With names: before anything is set up.
    Phrase { words: String, names: Option<(String, String)> },
    /// Whether that was the user; see [`State::words`].
    Words(WordsQuestion),
    Pairing(u64),
    Question(u64),
}

/// A line on the People tab.
enum Row<'a> {
    Person(&'a Person),
    /// The person, and the device's id and name.
    Device(&'a Person, &'a str, &'a str),
}

struct App {
    st: State,
    /// Of the zone that's selected.
    files: Vec<File>,
    svc: (String, String),
    svc_lines: Vec<String>,
    tab: usize,
    zone: usize,
    sel: [usize; TABS.len()],
    mode: Mode,
    /// And whether it's bad news.
    said: (String, bool),
    quit: bool,
    /// Invitations and opened links that were shown here: when they're done, that's said, and
    /// they go off the list. Others belong to a command that waits for them.
    known: HashSet<u64>,
    /// The zones can't be reached right now, which is what `said` says.
    lost: bool,
    /// `q` was pressed, and something would end with this program.
    warned: bool,
}

enum Msg {
    State(Box<State>),
    Files(ZoneId, Vec<File>),
    /// The zones can't be reached; it's tried again.
    Lost(String),
    Answer(Then, Result<Value>),
    Service(Result<Vec<String>>),
    ServiceState((String, String)),
    Update(Result<Option<String>>),
    Stop,
}

pub async fn run(paths: Paths) -> Result<()> {
    let client = Arc::new(Client::open(&paths, true).await?);
    let first = client.state().await?;
    let svc = service::state(&paths);
    let mut term = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let r = Loop::new(paths, client.clone(), App::new(first, svc)).run(&mut term).await;
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    client.close().await;
    r
}

// ------------------------------------------------------------------------- around the app

struct Loop {
    paths: Paths,
    client: Arc<Client>,
    app: App,
    tx: mpsc::UnboundedSender<Msg>,
    rx: mpsc::UnboundedReceiver<Msg>,
    /// Whose files to show.
    zone: watch::Sender<Option<ZoneId>>,
}

impl Loop {
    fn new(paths: Paths, client: Arc<Client>, app: App) -> Loop {
        let (tx, rx) = mpsc::unbounded_channel();
        Loop { paths, client, app, tx, rx, zone: watch::Sender::new(None) }
    }

    async fn run(mut self, term: &mut DefaultTerminal) -> Result<()> {
        tokio::spawn(follow(self.client.clone(), self.tx.clone(), self.zone.subscribe()));
        let (tx, paths) = (self.tx.clone(), self.paths.clone());
        tokio::spawn(async move {
            loop {
                let p = paths.clone();
                if let Ok(s) = tokio::task::spawn_blocking(move || service::state(&p)).await {
                    let _ = tx.send(Msg::ServiceState(s));
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        let (tx, client) = (self.tx.clone(), self.client.clone());
        tokio::spawn(async move {
            daemon::stopped().await;
            let _ = tx.send(Msg::Stop);
            // Once the terminal is gone (ssh lost the connection), reading from it never ends,
            // and the service couldn't have the zones.
            tokio::time::sleep(Duration::from_secs(1)).await;
            client.close().await;
            std::process::exit(1);
        });
        loop {
            let zone = self.app.here().map(|z| z.id);
            self.zone.send_if_modified(|z| std::mem::replace(z, zone) != zone);
            term.draw(|f| self.app.draw(f))?;
            // All at once: a link that's pasted comes as a hundred keys.
            let mut wait = Duration::from_millis(100);
            while event::poll(wait)? {
                wait = Duration::ZERO;
                let todo = match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => self.app.on_key(k),
                    Event::Paste(s) => {
                        self.app.paste(&s);
                        None
                    }
                    _ => None,
                };
                if let Some(d) = todo {
                    self.perform(d, term);
                }
            }
            while let Ok(m) = self.rx.try_recv() {
                if let Some(d) = self.app.hear(m) {
                    self.perform(d, term);
                }
            }
            if self.app.quit {
                return Ok(());
            }
        }
    }

    fn perform(&mut self, d: Do, term: &mut DefaultTerminal) {
        let (client, tx, paths) = (self.client.clone(), self.tx.clone(), self.paths.clone());
        match d {
            Do::Call(r, then) => drop(tokio::spawn(async move { tx.send(Msg::Answer(then, client.ask(r).await)) })),
            Do::Service(verb) => {
                tokio::spawn(async move {
                    let p = paths.clone();
                    let r = match verb {
                        "logs" => tokio::task::spawn_blocking(move || service::logs(&p)).await.unwrap_or_else(|e| Err(e.into())),
                        "install" => client.hand_over(true, move || service::install(&p)).await,
                        "uninstall" => client.hand_over(false, move || service::uninstall(&p)).await,
                        _ => client.hand_over(verb != "stop", move || service::control(&p, verb)).await,
                    };
                    let _ = tx.send(Msg::Service(r));
                    let _ = tx.send(Msg::ServiceState(service::state(&paths)));
                });
            }
            Do::Update => drop(tokio::spawn(async move { tx.send(Msg::Update(update::install(&paths).await)) })),
            Do::ShowLink(link) => {
                let _ = execute!(std::io::stdout(), DisableBracketedPaste);
                ratatui::restore();
                println!("\n{link}\n\nPress Enter to go back.");
                let _ = std::io::stdin().read_line(&mut String::new());
                *term = ratatui::init();
                let _ = execute!(std::io::stdout(), EnableBracketedPaste);
            }
        }
    }
}

/// Keeps the app up to date.
async fn follow(client: Arc<Client>, tx: mpsc::UnboundedSender<Msg>, mut zone: watch::Receiver<Option<ZoneId>>) {
    let mut seen = 0;
    loop {
        tokio::select! {
            // The first time it answers at once.
            r = client.call::<()>(Request::Wait(seen)) => if let Err(e) = r {
                let _ = tx.send(Msg::Lost(format!("{e:#}")));
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            },
            _ = zone.changed() => {}
        }
        let Ok(st) = client.state().await else { continue };
        let changed = std::mem::replace(&mut seen, st.seen) != st.seen;
        let now = *zone.borrow_and_update();
        if let Some(z) = now
            && let Ok(files) = client.call(Request::Files(z)).await
        {
            let _ = tx.send(Msg::Files(z, files));
        }
        if tx.send(Msg::State(Box::new(st))).is_err() {
            return;
        }
        if changed {
            // During a download, there's something new all the time.
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
}

// ------------------------------------------------------------------------- the app

fn typed(k: &Kind) -> Form {
    let (title, about, labels): (_, _, &[&'static str]) = match k {
        Kind::New => ("I'm new here", "Only the people in your zones see these names.", &["Your name", "This device's name"]),
        Kind::Device => ("Another device of mine", "On your other device, open any zone and choose “Invite”, then “A device of mine”. All your zones come along.", &["Link", "This device's name"]),
        Kind::Lost => ("I lost my devices", "You need your recovery phrase, and a link from anyone in your zone: “Invite”, then “Someone who lost their devices”.", &["Your name", "This device's name", "Recovery phrase", "Link"]),
        Kind::Zone => ("New zone", "The server passes messages on, and can't read them. You or someone you know runs it. How to set one up: github.com/FlanderDev-NSFW/ShareZone", &["Name", "Server"]),
        Kind::Link => ("Open a link", "From someone's invitation, or from another device of yours.", &["Link"]),
        Kind::Words(_) => ("Your recovery phrase", "This link brings back someone who lost their devices. It needs the twelve words, too.", &["Recovery phrase"]),
        Kind::Folder(_) => ("Watch a folder", "Files added from now on are shared, once they haven't changed for two minutes. Files that are there already are not.", &["Folder"]),
        Kind::Share(_) => ("Share a file", "It stays where it is.", &["File"]),
        Kind::Rename(_) => ("Rename the zone", "For everyone in it.", &["Name"]),
        Kind::Days(_) => ("How long files stay listed", "For files shared from now on, by everyone.", &["Days"]),
        Kind::Server => ("Server for new zones", "The zones you're in stay where they are.", &["Address"]),
    };
    Form { kind: k.clone(), title, about, fields: labels.iter().map(|l| (*l, String::new())).collect(), focus: 0 }
}

fn say(s: impl Into<String>) -> Then {
    Then::Say(s.into())
}

impl App {
    fn new(st: State, svc: (String, String)) -> App {
        let mut app = App {
            files: vec![],
            svc,
            svc_lines: vec![],
            tab: OVERVIEW,
            zone: 0,
            sel: Default::default(),
            mode: Mode::Normal,
            said: Default::default(),
            quit: false,
            known: Default::default(),
            lost: false,
            warned: false,
            st,
        };
        if app.st.me.is_none() {
            app.welcome();
        }
        app
    }

    /// The zone that's selected.
    fn here(&self) -> Option<&ZoneView> {
        self.st.zones.get(self.zone)
    }

    fn pairing(&self, id: u64) -> Option<&Pairing> {
        self.st.pairings.iter().find(|p| p.id == id)
    }

    fn question(&self, id: u64) -> Option<&Transfer> {
        self.questions().find(|t| t.id == id)
    }

    fn questions(&self) -> impl Iterator<Item = &Transfer> {
        self.st.transfers.iter().filter(|t| t.phase == Phase::Question)
    }

    /// Invitations that someone has opened.
    fn opened(&self) -> impl Iterator<Item = &Pairing> {
        self.st.pairings.iter().filter(|p| p.zone.is_some() && matches!(p.stage, Stage::Compare { .. }))
    }

    /// Invitations and opened links that still need something, or tell why they failed.
    fn unfinished(&self) -> impl Iterator<Item = &Pairing> {
        self.st.pairings.iter().filter(|p| !matches!(p.stage, Stage::Done(_)))
    }

    /// The download of a file, if it runs or failed.
    fn download(&self, f: &File) -> Option<&Transfer> {
        self.st.transfers.iter().find(|t| t.entry == f.shared.entry && t.phase != Phase::Question)
    }

    fn rows(&self) -> Vec<Row<'_>> {
        let people = self.here().map(|z| z.people.as_slice()).unwrap_or_default();
        people.iter().flat_map(|p| std::iter::once(Row::Person(p)).chain(p.devices.iter().map(move |(id, n)| Row::Device(p, id, n)))).collect()
    }

    fn info(&mut self, s: impl Into<String>) {
        self.said = (s.into(), false);
    }

    fn error(&mut self, s: impl Into<String>) {
        self.said = (s.into(), true);
    }

    // --------------------------------------------------------------- news

    fn hear(&mut self, m: Msg) -> Option<Do> {
        match m {
            Msg::Stop => self.quit = true,
            Msg::Lost(why) => {
                self.lost = true;
                self.error(why);
            }
            Msg::ServiceState(s) => self.svc = s,
            Msg::Files(z, f) if self.here().is_some_and(|h| h.id == z) => self.files = f,
            Msg::Files(..) => {}
            Msg::State(st) => {
                if std::mem::take(&mut self.lost) {
                    self.said = Default::default();
                }
                return self.update(*st);
            }
            Msg::Service(Ok(lines)) => {
                self.said = Default::default();
                self.svc_lines = lines;
            }
            Msg::Service(Err(e)) => self.error(format!("{e:#}")),
            Msg::Update(r) => match r {
                Ok(Some(v)) => self.info(format!("Updated to {v}. Quit and start sharezone-cli again to use it.")),
                Ok(None) => self.info(format!("Up to date ({}).", sharezone_update::CURRENT)),
                Err(e) => self.error(format!("{e:#}")),
            },
            Msg::Answer(_, Err(e)) => self.error(format!("{e:#}")),
            Msg::Answer(then, Ok(v)) => return self.answer(then, v),
        }
        None
    }

    fn answer(&mut self, then: Then, v: Value) -> Option<Do> {
        match then {
            Then::Say(s) => self.info(s),
            Then::Nothing => {}
            Then::Next(r, then) => return Some(Do::Call(r, *then)),
            Then::Pairing => {
                if let Some(id) = v.as_u64() {
                    self.known.insert(id);
                    self.said = Default::default();
                    self.mode = Mode::Pairing(id);
                }
            }
            Then::Got => self.info(format!("Saved as {}", clean(v.as_str().unwrap_or_default()))),
            Then::Took => self.info(format!("{v} folder(s): files added from now on are shared.")),
            Then::Shared => match serde_json::from_value::<Given>(v) {
                Ok(Given { failed, .. }) if !failed.is_empty() => self.error(format!("{}: {}", text::path(&failed[0].0), failed[0].1)),
                Ok(Given { shared: 0, .. }) => self.info("It's shared there already."),
                _ => self.info("Shared."),
            },
            Then::Words => match serde_json::from_value::<Vec<String>>(v) {
                Ok(failed) if !failed.is_empty() => self.error(format!("It works in your other zones, but not in: {}. Try again.", clean(&failed.join(", ")))),
                _ => self.info("It works in all your zones now. Your other devices ask whether it was you: say yes there."),
            },
            Then::Forgotten if v == Value::Bool(false) => {
                let text = "This device has left your zones, but the others can't be told while the server can't be reached. Better try again later: otherwise they go on seeing this device until someone removes it. Forget everything anyway?";
                self.mode = Mode::Sure { text: text.into(), act: Request::Forget { anyway: true }, said: String::new() };
            }
            Then::Forgotten => self.forgotten(),
        }
        None
    }

    fn forgotten(&mut self) {
        (self.zone, self.sel, self.files) = (0, Default::default(), vec![]);
        self.info("Everything about your zones is deleted here.");
    }

    fn update(&mut self, st: State) -> Option<Do> {
        let zone = self.here().map(|z| z.id);
        let was_new = self.st.me.is_none();
        let shown = match self.mode {
            Mode::Pairing(id) => self.pairing(id).map(|p| p.id),
            _ => None,
        };
        self.st = st;
        // Zones come and go; stay with the one that's selected.
        self.zone = zone.and_then(|id| self.st.zones.iter().position(|z| z.id == id)).unwrap_or(self.zone).min(self.st.zones.len().saturating_sub(1));
        if self.here().map(|z| z.id) != zone {
            self.files.clear();
        }
        if was_new && self.st.me.is_some() && matches!(self.mode, Mode::Pick { .. } | Mode::Form(_)) {
            // It was set up elsewhere meanwhile.
            self.mode = Mode::Normal;
        }
        if shown.is_some_and(|id| self.pairing(id).is_none()) {
            self.mode = Mode::Normal;
        }
        if matches!(self.mode, Mode::Question(id) if self.question(id).is_none()) {
            self.mode = Mode::Normal;
            self.info("They no longer wait for the file.");
        }
        let done = self.st.pairings.iter().find(|p| matches!(p.stage, Stage::Done(_)) && self.known.contains(&p.id)).cloned()?;
        self.known.remove(&done.id);
        if shown == Some(done.id) {
            self.mode = Mode::Normal;
        }
        if matches!(self.mode, Mode::Normal) {
            self.arrived(&done);
        }
        Some(Do::Call(Request::Cancel(done.id), Then::Nothing))
    }

    fn arrived(&mut self, p: &Pairing) {
        let Stage::Done(zone) = p.stage else { return };
        let name = self.st.zone(&zone).map(|z| clean(&z.settings.name)).unwrap_or_default();
        if p.zone.is_some() {
            return self.info(match p.purpose {
                Purpose::Device => "Your other device has all your zones now.".to_string(),
                _ => format!("{} is in “{name}” now.", clean(p.who.as_deref().unwrap_or("The other side"))),
            });
        }
        self.zone = self.st.zones.iter().position(|z| z.id == zone).unwrap_or(0);
        self.files.clear();
        self.tab = ZONES;
        let what = if p.purpose == Purpose::Device { "This device has all your zones now.".into() } else { format!("You're in “{name}” now.") };
        let more = if self.st.homeless() > 0 { " Your watched folders from before wait for a zone: press 5." } else { "" };
        self.info(format!("{what}{more}"));
    }

    // --------------------------------------------------------------- keys

    fn paste(&mut self, s: &str) {
        if let Mode::Form(f) = &mut self.mode {
            f.fields[f.focus].1.extend(s.trim().chars().map(|c| if c.is_control() { ' ' } else { c }));
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> Option<Do> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match (key.code, &mut self.mode) {
                (KeyCode::Char('c'), _) => self.quit = true,
                (KeyCode::Char('u'), Mode::Form(f)) => f.fields[f.focus].1.clear(),
                _ => {}
            }
            return None;
        }
        match &mut self.mode {
            Mode::Normal => return self.on_normal_key(key.code),
            Mode::Form(f) => {
                let n = f.fields.len();
                match key.code {
                    KeyCode::Esc => {
                        self.mode = Mode::Normal;
                        if self.st.me.is_none() {
                            self.welcome();
                        }
                    }
                    KeyCode::Tab | KeyCode::Down => f.focus = (f.focus + 1) % n,
                    KeyCode::BackTab | KeyCode::Up => f.focus = (f.focus + n - 1) % n,
                    KeyCode::Backspace => drop(f.fields[f.focus].1.pop()),
                    KeyCode::Char(c) => f.fields[f.focus].1.push(c),
                    KeyCode::Enter if f.focus + 1 < n => f.focus += 1,
                    KeyCode::Enter => return self.submit(),
                    _ => {}
                }
            }
            Mode::Pick { items, sel, .. } => match key.code {
                KeyCode::Esc => self.mode = Mode::Normal,
                KeyCode::Up => *sel = sel.saturating_sub(1),
                KeyCode::Down => *sel = (*sel + 1).min(items.len() - 1),
                KeyCode::Enter => {
                    let act = items.swap_remove(*sel).1;
                    return self.act(act);
                }
                _ => {}
            },
            Mode::Sure { act, said, .. } => match key.code {
                KeyCode::Char('y') => {
                    let (act, said) = (act.clone(), std::mem::take(said));
                    self.mode = Mode::Normal;
                    let then = if matches!(act, Request::Forget { .. }) { Then::Forgotten } else { say(said) };
                    return self.act(Act::Call(act, then));
                }
                KeyCode::Char('n') | KeyCode::Esc => self.mode = Mode::Normal,
                _ => {}
            },
            Mode::Phrase { words, names } => match key.code {
                KeyCode::Char('y') => {
                    let words = std::mem::take(words);
                    let act = match names.take() {
                        Some((name, device)) => Act::Call(Request::Setup { name, device, words }, say("Welcome. Make a zone (n), or open a link that someone sent you (l).")),
                        None => Act::Call(Request::NewWords(words), Then::Words),
                    };
                    self.mode = Mode::Normal;
                    return self.act(act);
                }
                KeyCode::Esc if names.is_some() => self.welcome(),
                KeyCode::Esc => self.mode = Mode::Normal,
                _ => {}
            },
            Mode::Words(q) => {
                let id = q.id.clone();
                let yes = match key.code {
                    KeyCode::Char('y') => true,
                    KeyCode::Char('n') => false,
                    KeyCode::Esc => {
                        self.mode = Mode::Normal;
                        return None;
                    }
                    _ => return None,
                };
                self.mode = Mode::Normal;
                let said = if yes { "It's used from now on." } else { "It doesn't work, and the device that made it is no longer in these zones." };
                return self.act(Act::Call(Request::AnswerWords { id, yes }, say(said)));
            }
            Mode::Question(id) => {
                let id = *id;
                let yes = match key.code {
                    KeyCode::Char('y') => true,
                    KeyCode::Char('n') => false,
                    KeyCode::Esc => {
                        self.mode = Mode::Normal;
                        return None;
                    }
                    _ => return None,
                };
                self.mode = Mode::Normal;
                return self.act(Act::Call(Request::Decide { id, yes }, say(if yes { "They get the file." } else { "Declined." })));
            }
            Mode::Pairing(id) => {
                let id = *id;
                return self.on_pairing_key(id, key.code);
            }
        }
        None
    }

    fn on_pairing_key(&mut self, id: u64, key: KeyCode) -> Option<Do> {
        let Some(p) = self.pairing(id).cloned() else {
            if key == KeyCode::Esc {
                self.mode = Mode::Normal;
            }
            return None;
        };
        let ours = p.zone.is_some();
        let cancel = |said: &str| Act::Call(Request::Cancel(id), say(said));
        let act = match (&p.stage, key) {
            (Stage::Compare { code, .. }, KeyCode::Char('y')) if ours => return self.act(Act::Call(Request::Confirm(code.clone()), say("Letting them in…"))),
            (Stage::Compare { .. }, KeyCode::Char('n')) if ours => cancel("Not let in. The link no longer works."),
            (Stage::Waiting, KeyCode::Char('l')) if ours => return Some(Do::ShowLink(p.link)),
            (Stage::Waiting | Stage::Compare { .. }, KeyCode::Char('x')) => cancel("Taken back."),
            (Stage::Failed(_) | Stage::Done(_), KeyCode::Enter | KeyCode::Esc) => cancel(""),
            (_, KeyCode::Esc) => {
                self.mode = Mode::Normal;
                if matches!(p.stage, Stage::Waiting) {
                    self.info("It goes on in the background; press ! to come back to it.");
                }
                return None;
            }
            _ => return None,
        };
        self.mode = Mode::Normal;
        self.known.remove(&id);
        self.act(act)
    }

    fn act(&mut self, a: Act) -> Option<Do> {
        match a {
            Act::Form(k) => {
                let mut f = typed(&k);
                let z = self.here();
                for (label, value) in &mut f.fields {
                    match (*label, &k) {
                        ("This device's name", _) => *value = host_name(),
                        ("Server" | "Address", _) => *value = self.st.server.clone(),
                        ("Name", Kind::Rename(_)) => *value = z.map(|z| clean(&z.settings.name)).unwrap_or_default(),
                        ("Days", _) => *value = z.map(|z| z.settings.days.to_string()).unwrap_or_default(),
                        _ => {}
                    }
                }
                self.mode = Mode::Form(f);
                None
            }
            Act::Sure(text, act, said) => {
                self.mode = Mode::Sure { text, act, said };
                None
            }
            Act::Call(r, then) => {
                if !matches!(self.mode, Mode::Pairing(_)) {
                    self.mode = Mode::Normal;
                    self.info("One moment…");
                }
                Some(Do::Call(r, then))
            }
        }
    }

    fn welcome(&mut self) {
        let item = |t: &str, k| (t.to_string(), Act::Form(k));
        let items = vec![item("I use ShareZone on another device", Kind::Device), item("I'm new here", Kind::New), item("I lost my devices", Kind::Lost)];
        self.mode = Mode::Pick { title: "Welcome to ShareZone".into(), items, sel: 0 };
    }

    fn pick(&mut self, title: impl Into<String>, items: Vec<(String, Act)>) {
        self.mode = Mode::Pick { title: title.into(), items, sel: 0 };
    }

    /// Choose one of the zones that this device may share with, if there's a choice.
    fn pick_zone(&mut self, title: &str, act: impl Fn(ZoneId) -> Act) -> Option<Do> {
        let mut items: Vec<(String, Act)> = self.st.zones.iter().filter(|z| z.can_share()).map(|z| (clean(&z.settings.name), act(z.id))).collect();
        match items.len() {
            0 => {
                self.error("There's no zone yet that you can share with.");
                None
            }
            1 => self.act(items.remove(0).1),
            _ => {
                self.pick(title, items);
                None
            }
        }
    }

    fn submit(&mut self) -> Option<Do> {
        let Mode::Form(f) = &self.mode else { return None };
        let v: Vec<String> = f.fields.iter().map(|(_, v)| v.trim().to_string()).collect();
        if let Some((label, _)) = f.fields.iter().find(|(_, v)| v.trim().is_empty()) {
            let what = format!("{label}: please fill it in.");
            self.error(what);
            return None;
        }
        let kind = f.kind.clone();
        let purpose = |l: &str| l.parse::<Link>().map(|l| l.purpose);
        let join = |link: &str, device: Option<&str>, words: Option<&str>| Request::Join { link: link.into(), device: device.map(Into::into), words: words.map(Into::into) };
        let to_words = |w: &str| phrase::key(w).map(drop).map_err(|e| explain(&e));
        const BAD: &str = "This isn't a complete ShareZone link.";
        let change = |zone, change| (Request::Change { zone, change }, say("Changed."));
        let r = match kind {
            Kind::New => {
                self.mode = Mode::Phrase { words: phrase::new().to_string(), names: Some((v[0].clone(), v[1].clone())) };
                self.said = Default::default();
                return None;
            }
            Kind::Device => match purpose(&v[0]) {
                Ok(Purpose::Device) => Ok((join(&v[0], Some(&v[1]), None), Then::Pairing)),
                Ok(_) => Err("This link isn't for one of your own devices. On your other device, choose “Invite”, then “A device of mine”.".to_string()),
                Err(_) => Err(BAD.into()),
            },
            Kind::Lost => match (purpose(&v[3]), to_words(&v[2])) {
                (_, Err(e)) => Err(e),
                (Ok(Purpose::Recover), _) => {
                    let setup = Request::Setup { name: v[0].clone(), device: v[1].clone(), words: v[2].clone() };
                    Ok((setup, Then::Next(join(&v[3], None, Some(&v[2])), Box::new(Then::Pairing))))
                }
                (Ok(_), _) => Err("Ask someone in your zone for a link: “Invite”, then “Someone who lost their devices”.".into()),
                (Err(_), _) => Err(BAD.into()),
            },
            Kind::Link => match purpose(&v[0]) {
                Ok(Purpose::Recover) => return self.act(Act::Form(Kind::Words(v[0].clone()))),
                Ok(_) => Ok((join(&v[0], None, None), Then::Pairing)),
                Err(_) => Err(BAD.into()),
            },
            Kind::Words(link) => to_words(&v[0]).map(|()| (join(&link, None, Some(&v[0])), Then::Pairing)),
            Kind::Zone => Ok((Request::Create { name: v[0].clone(), server: v[1].clone() }, say("The zone is there. Press i to invite someone, or a device of yours."))),
            Kind::Folder(zone) => match std::fs::canonicalize(expand(&v[0])) {
                Ok(path) if path.is_dir() => Ok((Request::AddFolder { path, zone }, say("Watching it: files added from now on are shared."))),
                Ok(_) => Err("That isn't a folder.".into()),
                Err(e) => Err(format!("The folder can't be opened: {e}")),
            },
            Kind::Share(zone) => match std::path::absolute(expand(&v[0])) {
                Ok(path) => Ok((Request::Share { zone, paths: vec![path] }, Then::Shared)),
                Err(e) => Err(e.to_string()),
            },
            Kind::Rename(zone) => Ok(change(zone, ZoneChange { name: Some(v[0].clone()), ..Default::default() })),
            Kind::Days(zone) => match v[0].parse::<u32>() {
                Ok(d @ 1..=365) => Ok(change(zone, ZoneChange { days: Some(d), ..Default::default() })),
                _ => Err("A number of days from 1 to 365.".into()),
            },
            Kind::Server => Ok((Request::Server(v[0].clone()), say("New zones are made there."))),
        };
        match r {
            Ok((r, then)) => self.act(Act::Call(r, then)),
            Err(why) => {
                self.error(why);
                None
            }
        }
    }

    /// The questions of others come first, then invitations.
    fn attend(&mut self) {
        let next = self.questions().next().map(|t| Mode::Question(t.id)).or_else(|| self.st.words.first().cloned().map(Mode::Words)).or_else(|| self.opened().next().or(self.unfinished().next()).map(|p| Mode::Pairing(p.id)));
        if let Some(m) = next {
            if let Mode::Pairing(id) = m {
                self.known.insert(id);
            }
            self.mode = m;
            self.said = Default::default();
        }
    }

    fn on_normal_key(&mut self, key: KeyCode) -> Option<Do> {
        self.said = Default::default();
        self.warned &= key == KeyCode::Char('q');
        match key {
            KeyCode::Char('q') if self.warned || self.st.service || self.unfinished().next().is_none() => {
                self.quit = true;
                return None;
            }
            KeyCode::Char('q') => {
                self.warned = true;
                self.error("Your invitation ends when you quit. Press q again to quit anyway.");
                return None;
            }
            KeyCode::Char('!') => {
                self.attend();
                return None;
            }
            KeyCode::Char(c @ '1'..='7') => {
                self.tab = c as usize - '1' as usize;
                return None;
            }
            KeyCode::Tab => {
                self.tab = (self.tab + 1) % TABS.len();
                return None;
            }
            KeyCode::BackTab => {
                self.tab = (self.tab + TABS.len() - 1) % TABS.len();
                return None;
            }
            KeyCode::Up | KeyCode::Down => {
                let n = match self.tab {
                    ZONES => self.st.zones.len(),
                    FILES => self.files.len(),
                    PEOPLE => self.rows().len(),
                    FOLDERS => self.st.folders.len(),
                    SETTINGS => 6,
                    _ => 0,
                };
                let at = if self.tab == ZONES { &mut self.zone } else { &mut self.sel[self.tab] };
                *at = if key == KeyCode::Up { at.saturating_sub(1) } else { (*at + 1).min(n.saturating_sub(1)) };
                if self.tab == ZONES {
                    self.another_zone();
                }
                return None;
            }
            KeyCode::Left | KeyCode::Right if matches!(self.tab, FILES | PEOPLE) => {
                self.zone = if key == KeyCode::Left { self.zone.saturating_sub(1) } else { (self.zone + 1).min(self.st.zones.len().saturating_sub(1)) };
                self.another_zone();
                return None;
            }
            _ => {}
        }
        let KeyCode::Char(c) = key else {
            return if key == KeyCode::Enter { self.on_letter('\n') } else { None };
        };
        self.on_letter(c)
    }

    fn another_zone(&mut self) {
        self.files.clear();
        (self.sel[FILES], self.sel[PEOPLE]) = (0, 0);
    }

    fn on_letter(&mut self, c: char) -> Option<Do> {
        if self.tab == TABS.len() - 1 {
            return Some(Do::Service(match c {
                'i' => "install",
                'u' => "uninstall",
                't' => "start",
                'o' => "stop",
                'R' => "restart",
                'l' => "logs",
                _ => return None,
            }))
            .inspect(|_| self.info("One moment…"));
        }
        if self.st.me.is_none() {
            match (self.tab, c) {
                (OVERVIEW, 'u') => {}
                (_, 'w' | '\n') => {
                    self.welcome();
                    return None;
                }
                _ => {
                    self.error("This device isn't set up yet: press w.");
                    return None;
                }
            }
        }
        match (self.tab, c) {
            (OVERVIEW, 'u') => {
                self.info("Looking for an update…");
                Some(Do::Update)
            }
            (OVERVIEW, 's') => self.act(Act::Call(Request::Sync, say("Up to date."))),
            (OVERVIEW | ZONES, 'l') => self.act(Act::Form(Kind::Link)),
            (OVERVIEW | ZONES, 'n') => self.act(Act::Form(Kind::Zone)),
            (ZONES | PEOPLE, 'i') => {
                self.invite();
                None
            }
            (ZONES, 'e') => {
                self.edit_zone();
                None
            }
            (ZONES, 'x') => {
                let z = self.here()?.clone();
                match z.is_in {
                    true => self.act(Act::Sure(leave_text(&z), Request::Leave(z.id), "You have left.".into())),
                    false => self.act(Act::Call(Request::Leave(z.id), say("Off the list."))),
                }
            }
            (FILES, _) => self.on_file_letter(c),
            (PEOPLE, _) => {
                self.on_person_letter(c);
                None
            }
            (FOLDERS, 'a') => self.pick_zone("Share its new files with which zone?", |z| Act::Form(Kind::Folder(z))),
            (FOLDERS, 't') if self.st.homeless() > 0 => self.pick_zone("Share new files from them with which zone?", |z| Act::Call(Request::TakeFolders(z), Then::Took)),
            (FOLDERS, 'd') => {
                let Folder { path, zone, .. } = self.st.folders.get(self.sel[FOLDERS])?.clone();
                self.act(Act::Call(Request::RemoveFolder { path, zone }, say("No longer watched. What was shared from it stays shared.")))
            }
            (SETTINGS, '\n' | ' ') => self.change_setting(),
            _ => None,
        }
    }

    fn invite(&mut self) {
        let Some(z) = self.here().filter(|z| z.is_in) else { return self.error("Make a zone first: press 2, then n.") };
        let (id, owner, name) = (z.id, z.owner(), clean(&z.settings.name));
        let item = |t: &str, kind| (t.to_string(), Act::Call(Request::Invite { zone: id, kind }, Then::Pairing));
        let mut items = vec![];
        if owner {
            items.push(item("Someone who shares, too", InviteAs::Member));
            items.push(item("Someone who only looks and gets files", InviteAs::Viewer));
        }
        items.push(item("A device of mine: it gets all my zones", InviteAs::Device));
        items.push(item("Someone who lost their devices and has their recovery phrase", InviteAs::Recover));
        self.pick(format!("Whom do you want to add to “{name}”?"), items);
    }

    fn edit_zone(&mut self) {
        let Some(z) = self.here() else { return };
        let (id, s) = (z.id, z.settings.clone());
        let auto = self.st.auto_get.contains(&id);
        let change = |c| Act::Call(Request::Change { zone: id, change: c }, say("Changed."));
        let mut items = vec![(format!("Get new files by itself on this device: turn {}", if auto { "off" } else { "on" }), change(ZoneChange { auto_get: Some(!auto), ..Default::default() }))];
        if z.owner() {
            items.push(("Rename it…".into(), Act::Form(Kind::Rename(id))));
            items.push((format!("Files stay listed for {}: change…", text::days(s.days)), Act::Form(Kind::Days(id))));
            let c = ZoneChange { strip_gps: Some(!s.strip_gps), ..Default::default() };
            items.push((format!("Take location data out of everyone's photos: turn {}", if s.strip_gps { "off" } else { "on" }), change(c)));
        }
        self.pick(format!("“{}”", clean(&s.name)), items);
    }

    fn on_file_letter(&mut self, c: char) -> Option<Do> {
        if c == 'a' {
            return self.pick_zone("Share a file with which zone?", |z| Act::Form(Kind::Share(z)));
        }
        let f = self.files.get(self.sel[FILES])?.clone();
        let (zone, entry, running) = (self.here()?.id, f.shared.entry, self.download(&f).cloned());
        match (c, running) {
            ('\n', _) if f.path.is_some() => self.info(format!("It's here: {}", f.path.map(|p| text::path(&p)).unwrap_or_default())),
            ('\n', Some(t)) if !matches!(t.phase, Phase::Failed(_)) => {}
            ('\n', _) => return self.act(Act::Call(Request::Get { zone, entry }, Then::Got)),
            ('x', Some(t)) => return self.act(Act::Call(Request::Stop(t.id), say("Stopped."))),
            ('x', _) if f.mine => return self.act(Act::Sure(format!("Stop sharing {}? It stays on this device.", clean(&f.shared.meta.name)), Request::Unshare(entry), "No longer shared.".into())),
            ('x', _) => self.error("Only the device that shares a file can take it back."),
            _ => {}
        }
        None
    }

    fn on_person_letter(&mut self, c: char) {
        let Some(z) = self.here() else { return };
        let (zone, zone_name, this) = (z.id, clean(&z.settings.name), z.device.clone());
        let rows = self.rows();
        let act = match (rows.get(self.sel[PEOPLE]), c) {
            (Some(Row::Device(p, id, name)), 'x') if p.me && *id != this => {
                Ok(Act::Sure(format!("Remove your device “{}” from “{zone_name}”?", clean(name)), Request::RemoveDevice { zone, device: id.to_string() }, "Removed from this zone. If you lost it, do the same in your other zones.".into()))
            }
            (Some(Row::Device(p, ..)), 'x') if p.me => Err("That's this device. To leave everything: 6, then “Forget everything”.".to_string()),
            (Some(Row::Person(p) | Row::Device(p, ..)), 'x' | 'r') if p.me => Err("That's you. To leave the zone: press 2, then x.".into()),
            (Some(Row::Person(p) | Row::Device(p, ..)), 'x' | 'r') if !p.can_remove => Err(if z.owner() { clean(&cant(p)) } else { "Only owners can do that.".into() }),
            (Some(Row::Person(p) | Row::Device(p, ..)), 'x') => {
                let who = clean(&p.label());
                Ok(Act::Sure(format!("Remove {who} from “{zone_name}” with all their devices? They keep what they have already, but see nothing new."), Request::Remove { zone, member: p.member.clone() }, format!("{who} is no longer in this zone.")))
            }
            (Some(Row::Person(p) | Row::Device(p, ..)), 'r') => {
                let who = clean(&p.label());
                let item = |t: &str, role| (t.to_string(), Act::Call(Request::SetRole { zone, member: p.member.clone(), role }, say("Changed.")));
                let all = [("Owner: can invite and remove people", ZoneRole::Owner), ("Member: sees and shares files", ZoneRole::Member), ("Can only look and get files", ZoneRole::Viewer)];
                let items = all.into_iter().filter(|(_, r)| *r != p.role).map(|(t, r)| item(t, r)).collect();
                return self.pick(format!("What may {who} do?"), items);
            }
            _ => return,
        };
        match act {
            Ok(a) => drop(self.act(a)),
            Err(e) => self.error(e),
        }
    }

    fn change_setting(&mut self) -> Option<Do> {
        let p = self.st.prefs;
        let set = |p: Prefs| Act::Call(Request::Prefs(p), say("Changed."));
        match self.sel[SETTINGS] {
            0 => {
                let item = |t: &str, policy| (t.to_string(), set(Prefs { policy, ..p }));
                let items = vec![
                    item("Ask me, but not for my own devices", RequestPolicy::OwnAuto),
                    item("Always ask me", RequestPolicy::AlwaysAsk),
                    item("Never ask: everyone in a zone gets its files (for a machine that nobody watches)", RequestPolicy::AlwaysAuto),
                ];
                self.pick("When another device wants a file from here", items);
                None
            }
            1 => self.act(set(Prefs { strip_gps: !p.strip_gps, ..p })),
            2 => self.act(set(Prefs { relay_only: !p.relay_only, ..p })),
            3 => self.act(Act::Form(Kind::Server)),
            4 if self.st.me.is_none() => None,
            4 => {
                self.mode = Mode::Phrase { words: phrase::new().to_string(), names: None };
                None
            }
            _ => self.act(Act::Sure(forget_text(&self.st), Request::Forget { anyway: false }, String::new())),
        }
    }
}
