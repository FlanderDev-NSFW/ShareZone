//! The screens, drawn into memory, and what the keys lead to.

use std::collections::{BTreeMap, HashSet};

use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use sharezone_accountless::{log::Settings, zone::Shared};
use sharezone_core::{EntryKind, EntryMeta, store::now_ms};
use uuid::Uuid;

use super::*;

const LINK: &str = "sharezone:join:AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCdEfGhIjKlMnOpQrStUvWxYz01234";

fn person(name: &str, role: ZoneRole, me: bool, devices: &[&str]) -> Person {
    Person {
        member: name.into(),
        name: name.into(),
        mark: None,
        role,
        devices: devices.iter().map(|d| (format!("{d}-0123456789"), d.to_string())).collect::<BTreeMap<_, _>>(),
        me,
        removers: vec![],
        can_remove: !me,
    }
}

fn zone(name: &str, role: ZoneRole) -> ZoneView {
    let people = vec![person("Anna", role, true, &["box", "Pixel"]), person("Bob", ZoneRole::Member, false, &["Bob's phone"])];
    ZoneView {
        id: Uuid::new_v4(),
        settings: Settings { name: name.into(), days: 7, strip_gps: false },
        people,
        role: Some(role),
        is_in: true,
        leaving: false,
        device: "box-0123456789".into(),
        here: HashSet::from(["box-0123456789".to_string(), "Bob's phone-0123456789".into()]),
        last_contact: Some(now_ms()),
        notice: None,
        words_missing: false,
        problem: None,
    }
}

fn state() -> State {
    State { seen: 1, me: Some(("Anna".into(), "box".into())), zones: vec![zone("Home", ZoneRole::Owner), zone("Work", ZoneRole::Viewer)], server: "https://sz.example".into(), ..Default::default() }
}

fn app(st: State) -> App {
    App::new(st, ("enabled".into(), "active".into()))
}

fn file(z: &ZoneView, name: &str, device: &str) -> File {
    let meta = EntryMeta { name: name.into(), size: 2_500_000, mime: "image/jpeg".into(), kind: EntryKind::Photo, blake3: "ab".repeat(32), taken_at: None };
    let shared = Shared { device: format!("{device}-0123456789"), member: z.people[1].member.clone(), entry: Uuid::new_v4(), meta, preview: None, at: now_ms() - 600_000, until: now_ms() + 86_400_000 };
    File { shared, mine: device == "box", path: None }
}

fn pairing(zone: Option<ZoneId>, purpose: Purpose, stage: Stage) -> Pairing {
    Pairing { id: 7, zone, purpose, link: LINK.into(), until: now_ms() + 3_610_000, who: None, stage }
}

fn sized(a: &App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| a.draw(f)).unwrap();
    let b = t.backend().buffer();
    (0..h).map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>().trim_end().to_string() + "\n").collect()
}

fn screen(a: &App) -> String {
    sized(a, 100, 30)
}

#[track_caller]
fn shows(a: &App, all: &[&str]) {
    let s = screen(a);
    // Boxes and line breaks in between don't matter.
    let flat = s.replace(['│', '\n'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    all.iter().for_each(|w| assert!(flat.contains(w), "no {w:?} in:\n{s}"));
}

fn press(a: &mut App, keys: &str) -> Option<Do> {
    let mut last = None;
    for c in keys.chars() {
        let code = match c {
            '\n' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            '\x1b' => KeyCode::Esc,
            '↓' => KeyCode::Down,
            '→' => KeyCode::Right,
            c => KeyCode::Char(c),
        };
        last = a.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    last
}

#[test]
fn first_start() {
    let mut a = app(State { server: "https://sz.example".into(), ..Default::default() });
    shows(&a, &["Welcome to ShareZone", "I'm new here", "I use ShareZone on another device", "I lost my devices"]);
    press(&mut a, "↓\n");
    shows(&a, &["Your name", "This device's name"]);
    press(&mut a, "\n\n");
    shows(&a, &["Your name: please fill it in."]);
    press(&mut a, "\tAnna\t\n");
    shows(&a, &["Your recovery phrase", " 1. ", "12. ", "y I've written them down"]);
    let Mode::Phrase { words, .. } = &a.mode else { panic!() };
    let given = words.clone();
    assert_eq!(press(&mut a, "x"), None, "only a clear yes");
    let Some(Do::Call(Request::Setup { name, words, .. }, _)) = press(&mut a, "y") else { panic!("not set up") };
    assert_eq!((name.as_str(), &words), ("Anna", &given));

    // Another device of mine: only that kind of link.
    let mut a = app(State::default());
    press(&mut a, "\n");
    a.paste("sharezone:join:nonsense\n");
    press(&mut a, "\t\n");
    shows(&a, &["This isn't a complete ShareZone link."]);
    // The rest can be looked at before.
    press(&mut a, "\x1b\x1b7");
    shows(&a, &["Background service", "Running: active"]);
    press(&mut a, "2n");
    shows(&a, &["isn't set up yet: press w"]);
}

#[test]
fn from_the_version_with_accounts() {
    let folders = vec![Folder { id: "1".into(), path: "/srv/photos".into(), zone: None }];
    let mut a = app(State { old: true, folders: folders.clone(), ..Default::default() });
    press(&mut a, "\x1b");
    shows(&a, &["This version works without accounts", "sharezone-cli join <link>", "is kept, but nothing in them is shared until you choose a zone", "neither used nor deleted"]);
    let mut a = app(State { old: true, folders, ..state() });
    shows(&a, &["have no zone (any more)", "press 5"]);
    press(&mut a, "5");
    shows(&a, &["/srv/photos → no zone: nothing in it is shared", "t choose a zone"]);
    // Work is only for looking, so there's nothing to choose.
    let home = a.st.zones[0].id;
    assert_eq!(press(&mut a, "t"), Some(Do::Call(Request::TakeFolders(home), Then::Took)));
}

#[test]
fn overview_and_zones() {
    let mut st = state();
    st.zones[1].problem = Some("connection refused".into());
    let mut a = app(st);
    shows(&a, &["Anna, on “box”", "“Home” owner · 2 people · connected", "“Work” can only look", "the server can't be reached", "for others you're asked", "only while this window is open"]);
    press(&mut a, "2");
    shows(&a, &["› Home", "1 of the others active now", "Files stay listed for 7 days."]);
    press(&mut a, "x");
    shows(&a, &["You're its only owner", "y yes · n no"]);
    assert_eq!(press(&mut a, "n"), None);
    let home = a.st.zones[0].id;
    press(&mut a, "x");
    assert_eq!(press(&mut a, "y"), Some(Do::Call(Request::Leave(home), say("You have left."))));
    press(&mut a, "e");
    shows(&a, &["Rename it…", "Files stay listed for 7 days: change…"]);
    press(&mut a, "\x1b↓e");
    assert!(!screen(&a).contains("Rename"), "not an owner there");
    press(&mut a, "\x1bi");
    shows(&a, &["A device of mine"]);
    assert!(!screen(&a).contains("Someone who shares, too"));
}

#[test]
fn files() {
    let mut a = app(state());
    let z = a.st.zones[0].clone();
    a.files = vec![file(&z, "beach.jpg", "Bob's phone"), file(&z, "evil\x1b[2J.jpg", "Bob's phone"), file(&z, "mine.jpg", "box")];
    press(&mut a, "3");
    shows(&a, &["Files in “Home” (zone 1 of 2)", "beach.jpg 2.5 MB Bob (Bob's phone) 10 min ago", "mine.jpg 2.5 MB this device", "shared"]);
    let entry = a.files[0].shared.entry;
    assert_eq!(press(&mut a, "\n"), Some(Do::Call(Request::Get { zone: z.id, entry }, Then::Got)));
    let t = |phase, done| Transfer { id: 3, zone: z.id, entry, name: "beach.jpg".into(), who: "Bob".into(), phase, done, total: 2_500_000 };
    a.st.transfers = vec![t(Phase::Moving, 1_000_000)];
    shows(&a, &["40 %"]);
    assert_eq!(press(&mut a, "\n"), None, "it runs already");
    a.st.transfers = vec![t(Phase::Failed("the other device isn't online".into()), 0)];
    shows(&a, &["failed", "the other device isn't online"]);
    press(&mut a, "x");
    a.st.transfers.clear();
    press(&mut a, "↓x");
    shows(&a, &["Only the device that shares a file can take it back."]);
    press(&mut a, "↓x");
    shows(&a, &["Stop sharing mine.jpg?"]);
    press(&mut a, "\x1b→");
    shows(&a, &["Files in “Work”", "Nothing is shared here right now."]);
}

#[test]
fn people() {
    let mut a = app(state());
    a.st.zones[0].people.push(Person { can_remove: false, removers: vec!["Anna's sister".into()], ..person("Carl", ZoneRole::Owner, false, &["Carl's PC"]) });
    press(&mut a, "4");
    shows(&a, &["Anna · owner (you)", "box (this device)", "Pixel, not active right now", "Bob · member"]);
    press(&mut a, "x");
    shows(&a, &["That's you."]);
    press(&mut a, "↓↓↓r");
    shows(&a, &["What may Bob do?", "Can only look and get files"]);
    assert!(!screen(&a).contains("Member: sees"), "he's that already");
    let home = a.st.zones[0].id;
    assert_eq!(press(&mut a, "↓\n"), Some(Do::Call(Request::SetRole { zone: home, member: "Bob".into(), role: ZoneRole::Viewer }, say("Changed."))));
    press(&mut a, "x");
    shows(&a, &["Remove Bob from “Home” with all their devices?"]);
    press(&mut a, "n↓↓x");
    shows(&a, &["Only Anna's sister can do that."]);
}

#[test]
fn inviting() {
    let mut a = app(state());
    let home = a.st.zones[0].id;
    press(&mut a, "2i");
    shows(&a, &["Whom do you want to add to “Home”?", "Someone who shares, too"]);
    assert_eq!(press(&mut a, "\n"), Some(Do::Call(Request::Invite { zone: home, kind: InviteAs::Member }, Then::Pairing)));
    a.hear(Msg::Answer(Then::Pairing, Ok(json!(7))));
    let with = |a: &App, stage| State { pairings: vec![pairing(Some(home), Purpose::Person, stage)], ..a.st.clone() };
    let st = with(&a, Stage::Waiting);
    assert_eq!(a.update(st), None);
    shows(&a, &["Invite someone to “Home”", "Works once, for 60 min", "l show the link"]);
    // The code is next to the text, also in a small window; if it doesn't fit, that's said.
    for (w, h) in [(100, 30), (80, 24)] {
        let s = sized(&a, w, h);
        assert!(s.contains('▀') && s.contains("take it back"), "{s}");
    }
    assert!(sized(&a, 60, 20).contains("make the window larger"));
    assert_eq!(press(&mut a, "l"), Some(Do::ShowLink(LINK.into())));
    // Going on with something else.
    press(&mut a, "\x1b");
    shows(&a, &["An invitation is open: press !"]);
    press(&mut a, "q");
    assert!(!a.quit, "it would end with this window");
    let st = with(&a, Stage::Compare { who: "Bob\x1b[2J".into(), device: "Pixel".into(), code: "012345".into() });
    a.update(st);
    shows(&a, &["Someone opened your link: press !"]);
    assert_eq!(press(&mut a, "y"), None, "not before it was seen");
    press(&mut a, "!");
    shows(&a, &["Is this really Bob�[2J?", "012 345", "y it's the same", "n it's different"]);
    assert_eq!(press(&mut a, "\n"), None, "only a clear yes");
    assert_eq!(press(&mut a, "y"), Some(Do::Call(Request::Confirm("012345".into()), say("Letting them in…"))));
    let mut st = with(&a, Stage::Done(home));
    st.pairings[0].who = Some("Bob".into());
    assert_eq!(a.update(st), Some(Do::Call(Request::Cancel(7), Then::Nothing)));
    shows(&a, &["Bob is in “Home” now.", "› Home"]);
    assert!(!screen(&a).contains("press !"), "nothing to do any more");
    a.hear(Msg::Lost("The service ended meanwhile. Try again.".into()));
    shows(&a, &["The service ended"]);
    let st = a.st.clone();
    a.hear(Msg::State(Box::new(st)));
    assert!(!screen(&a).contains("The service ended"));
}

#[test]
fn joining() {
    let mut a = app(State::default());
    a.hear(Msg::Answer(Then::Pairing, Ok(json!(7))));
    let with = |stage| State { pairings: vec![pairing(None, Purpose::Device, stage)], ..Default::default() };
    a.update(with(Stage::Compare { who: String::new(), device: String::new(), code: "012345".into() }));
    shows(&a, &["Your other device has to show exactly the same number", "012 345", "x cancel"]);
    assert_eq!(press(&mut a, "y"), None, "the other side decides");
    a.update(with(Stage::Failed("The other side said no.".into())));
    shows(&a, &["That didn't work.", "The other side said no."]);
    assert_eq!(press(&mut a, "\n"), Some(Do::Call(Request::Cancel(7), say(""))));
    // And one that works, for someone with folders from before.
    a.hear(Msg::Answer(Then::Pairing, Ok(json!(7))));
    a.update(with(Stage::Waiting));
    let mut st = state();
    st.pairings = with(Stage::Done(st.zones[0].id)).pairings;
    st.folders = vec![Folder { id: "1".into(), path: "/srv/photos".into(), zone: None }];
    assert!(a.update(st).is_some());
    shows(&a, &["This device has all your zones now. Your watched folders from before wait for a zone: press 5."]);
}

#[test]
fn someone_wants_a_file() {
    let mut a = app(state());
    let z = a.st.zones[0].id;
    a.st.transfers = vec![Transfer { id: 9, zone: z, entry: Uuid::new_v4(), name: "beach.jpg".into(), who: "Bob (Pixel)".into(), phase: Phase::Question, done: 0, total: 0 }];
    shows(&a, &["Bob (Pixel) wants beach.jpg: press ! to answer"]);
    assert_eq!(press(&mut a, "y"), None);
    press(&mut a, "!");
    shows(&a, &["Bob (Pixel) wants beach.jpg.", "y send it"]);
    assert_eq!(press(&mut a, "y"), Some(Do::Call(Request::Decide { id: 9, yes: true }, say("They get the file."))));
    press(&mut a, "!");
    let st = State { transfers: vec![], ..a.st.clone() };
    a.update(st);
    shows(&a, &["They no longer wait for the file."]);
}

#[test]
fn settings_and_folders() {
    let mut a = app(state());
    press(&mut a, "6");
    shows(&a, &["When another device wants a file", "Hide this machine's IP address from others: off", "https://sz.example", "Forget everything…"]);
    press(&mut a, "\n");
    shows(&a, &["Never ask: everyone in a zone gets its files"]);
    let always = Prefs { policy: RequestPolicy::AlwaysAuto, ..a.st.prefs };
    assert_eq!(press(&mut a, "↓↓\n"), Some(Do::Call(Request::Prefs(always), say("Changed."))));
    press(&mut a, "↓↓↓↓↓\n");
    shows(&a, &["This device leaves all zones and forgets everything", "Your other devices stay in."]);
    assert_eq!(press(&mut a, "y"), Some(Do::Call(Request::Forget { anyway: false }, Then::Forgotten)));
    a.hear(Msg::Answer(Then::Forgotten, Ok(json!(false))));
    shows(&a, &["Forget everything anyway?"]);

    let mut a = app(state());
    press(&mut a, "5a");
    shows(&a, &["Watch a folder"]);
    a.paste("/nowhere/at/all");
    press(&mut a, "\n");
    shows(&a, &["The folder can't be opened"]);
    a.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    a.paste("/tmp");
    let home = a.st.zones[0].id;
    let Some(Do::Call(Request::AddFolder { zone, .. }, _)) = press(&mut a, "\n") else { panic!() };
    assert_eq!(zone, home);
}

#[test]
fn any_size_will_do() {
    let mut a = app(state());
    let z = a.st.zones[0].clone();
    a.files = vec![file(&z, "x.jpg", "box")];
    for tab in "1234567".chars() {
        press(&mut a, &tab.to_string());
        for (w, h) in [(1, 1), (10, 5), (40, 12), (300, 100)] {
            sized(&a, w, h);
        }
    }
    press(&mut a, "2e");
    sized(&a, 1, 1);
}

#[test]
fn another_recovery_phrase() {
    let mut a = app(state());
    press(&mut a, "6↓↓↓↓\n");
    shows(&a, &["Your recovery phrase", "12. ", "The old ones go on working"]);
    let Mode::Phrase { words, .. } = &a.mode else { panic!() };
    let given = words.clone();
    assert_eq!(press(&mut a, "y"), Some(Do::Call(Request::NewWords(given), Then::Words)));
    a.hear(Msg::Answer(Then::Words, Ok(serde_json::json!(["Work"]))));
    shows(&a, &["not in: Work"]);

    // On another device.
    let q = WordsQuestion { id: "ab".into(), made_on: "phone".into(), zones: vec!["Home".into(), "Work".into()] };
    let mut a = app(State { words: vec![q], ..state() });
    shows(&a, &["A new recovery phrase was made on another device: press !"]);
    press(&mut a, "!");
    shows(&a, &["made on your device “phone”, for “Home”, “Work”", "Was that you?"]);
    assert!(matches!(press(&mut a, "n"), Some(Do::Call(Request::AnswerWords { id, yes: false }, _)) if id == "ab"));

    let mut st = state();
    st.zones[0].words_missing = true;
    st.zones[1].notice = Some("The mailbox is full.".into());
    shows(&app(st), &["doesn't bring you back into this zone", "The mailbox is full."]);
}
