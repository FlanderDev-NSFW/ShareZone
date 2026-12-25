//! Real sharezone-cli processes on a throwaway server: with and without the service, everything
//! that a script or someone over ssh would do.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};

use sharezone_server::{Config, serve};

/// A server in this process, which can go away with everything it has in memory.
struct Server {
    rt: Option<tokio::runtime::Runtime>,
    addr: std::net::SocketAddr,
}

impl Server {
    fn start() -> Server {
        let mut s = Server { rt: None, addr: "127.0.0.1:0".parse().unwrap() };
        s.come();
        s
    }

    fn come(&mut self) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let cfg = Config { bind: self.addr, access: Default::default(), limits: Default::default(), ip_bytes: 0, client_ip: None };
        self.addr = rt.block_on(async {
            let l = loop {
                match tokio::net::TcpListener::bind(cfg.bind).await {
                    Ok(l) => break l,
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            };
            let addr = l.local_addr().unwrap();
            tokio::spawn(async move { serve(&cfg, l).await });
            addr
        });
        self.rt = Some(rt);
    }

    fn go(&mut self) {
        self.rt.take().unwrap().shutdown_background();
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

/// One machine.
struct Box_ {
    dir: tempfile::TempDir,
    service: Option<Running>,
}

struct Out {
    ok: bool,
    out: String,
    err: String,
}

impl Box_ {
    fn new() -> Box_ {
        Box_ { dir: tempfile::tempdir().unwrap(), service: None }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sharezone-cli"));
        c.args(args).env("SHAREZONE_CLI_HOME", self.path("home")).env("SHAREZONE_LOG", "info,iroh=error").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        c
    }

    fn any(&self, args: &[&str]) -> Out {
        let o = self.command(args).output().unwrap();
        Out { ok: o.status.success(), out: String::from_utf8(o.stdout).unwrap(), err: String::from_utf8(o.stderr).unwrap() }
    }

    #[track_caller]
    fn run(&self, args: &[&str]) -> String {
        let o = self.any(args);
        assert!(o.ok, "{args:?}: {}{}", o.out, o.err);
        o.out
    }

    /// Returns why.
    #[track_caller]
    fn fails(&self, args: &[&str]) -> String {
        let o = self.any(args);
        assert!(!o.ok, "{args:?} worked: {}", o.out);
        o.err
    }

    fn start(&self, args: &[&str]) -> Running {
        let mut child = self.command(args).stdin(Stdio::piped()).spawn().unwrap();
        let (tx, lines) = channel();
        let (out, err): (Box<dyn Read + Send>, Box<dyn Read + Send>) = (Box::new(child.stdout.take().unwrap()), Box::new(child.stderr.take().unwrap()));
        for r in [out, err] {
            let tx = tx.clone();
            std::thread::spawn(move || BufReader::new(r).lines().map_while(Result::ok).try_for_each(|l| tx.send(l)));
        }
        Running { child, lines, heard: vec![] }
    }

    fn start_service(&mut self) {
        let mut d = self.start(&["daemon"]);
        d.line("started, version");
        self.service = Some(d);
    }

    fn stop_service(&mut self) {
        let mut d = self.service.take().unwrap();
        d.stop();
    }

    /// A file that hasn't changed for a while.
    fn file(&self, name: &str, content: &str) -> PathBuf {
        let p = self.path(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
        old(&p);
        p
    }

    #[track_caller]
    fn until(&self, args: &[&str], what: &str) -> String {
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let o = self.any(args);
            if o.out.contains(what) {
                return o.out;
            }
            assert!(Instant::now() < end, "{args:?} never said {what:?}, but: {}{}", o.out, o.err);
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// Get a file from a device whose service has just started: until that has said where it is,
    /// it isn't online for the others, though its files are listed.
    #[track_caller]
    fn get(&self, name: &str) -> String {
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let o = self.any(&["get", name]);
            if o.ok {
                return std::fs::read_to_string(o.out.trim()).unwrap();
            }
            assert!(o.err.contains("isn't online") && Instant::now() < end, "{name}: {}{}", o.out, o.err);
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    #[track_caller]
    fn setup(&self, name: &str) -> String {
        let words: Vec<String> = self.run(&["setup", "--name", name, "--device", &format!("{name}-box")]).split_whitespace().map(String::from).collect();
        assert_eq!(words.len(), 12);
        words.join(" ")
    }
}

fn old(p: &Path) {
    std::fs::File::options().write(true).open(p).unwrap().set_modified(SystemTime::now() - Duration::from_secs(300)).unwrap();
}

struct Running {
    child: Child,
    lines: Receiver<String>,
    heard: Vec<String>,
}

impl Running {
    /// Wait for a line with this in it.
    #[track_caller]
    fn line(&mut self, what: &str) -> String {
        self.find(what, |l| l.contains(what))
    }

    #[track_caller]
    fn find(&mut self, what: &str, is: impl Fn(&str) -> bool) -> String {
        loop {
            match self.lines.recv_timeout(Duration::from_secs(40)) {
                Ok(l) => {
                    self.heard.push(l.clone());
                    if is(&l) {
                        return l;
                    }
                }
                Err(_) => panic!("no {what:?} in: {:#?}", self.heard),
            }
        }
    }

    #[track_caller]
    fn number(&mut self) -> String {
        self.find("a number", |l| l.trim().len() == 7 && l.trim().chars().all(|c| c.is_ascii_digit() || c == ' ')).trim().to_string()
    }

    fn type_(&mut self, s: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{s}").unwrap();
    }

    fn end(&mut self) -> bool {
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if let Some(s) = self.child.try_wait().unwrap() {
                self.heard.extend(self.lines.iter());
                return s.success();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("still running: {:#?}", self.heard);
    }

    /// As systemd does it.
    fn stop(&mut self) {
        let kill = Command::new("kill").arg(self.child.id().to_string()).status().unwrap();
        assert!(kill.success() && self.end(), "{:#?}", self.heard);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `by` invites, `new` opens the link, and both compare the number.
#[track_caller]
fn bring(by: &Box_, zone: &str, kind: &str, new: &Box_, more: &[&str], phrase: Option<&str>) {
    let mut i = by.start(&["invite", zone, "--as", kind]);
    let link = i.line("sharezone:join:");
    let mut j = new.start(&[&["join", &link], more].concat());
    if let Some(p) = phrase {
        j.type_(p);
    }
    let (a, b) = (i.number(), j.number());
    assert_eq!(a, b);
    i.type_(&b);
    assert!(i.end(), "{:#?}", i.heard);
    assert!(j.end(), "{:#?}", j.heard);
}

#[test]
fn a_service_and_someone_else() {
    let server = Server::start();
    let mut anna = Box_::new();
    let bob = Box_::new();

    // The service waits until there's something to do, and commands go through it.
    anna.start_service();
    assert!(anna.run(&["status"]).contains("Not set up yet"));
    assert!(anna.fails(&["zones", "create", "Home", "--server", &server.url()]).contains("isn't set up"));
    for (p, mode) in [("home/data", 0o700), ("home/data/socket", 0o600), ("home/data/zones.db", 0o600), ("home/data/index.db", 0o600)] {
        assert_eq!(std::fs::metadata(anna.path(p)).unwrap().permissions().mode() & 0o777, mode, "{p}");
    }
    anna.setup("Anna");
    // There's no server that would be right for everyone.
    assert!(anna.fails(&["zones", "create", "Home"]).contains("Which server?"));
    assert!(anna.run(&["settings"]).contains("server: none yet"));
    anna.run(&["zones", "create", "Home", "--server", &server.url()]);
    assert!(anna.run(&["zones"]).contains("Home · owner · only you"));
    assert!(anna.fails(&["setup", "--name", "Someone"]).contains("already"));

    assert!(bob.fails(&["join", "sharezone:join:abc"]).contains("complete"));
    bob.setup("Bob");
    bring(&anna, "home", "member", &bob, &[], None);
    let people = anna.run(&["people", "Home"]);
    assert!(people.contains("Anna · owner (you)") && people.contains("Bob · member"), "{people}");

    // New files only, once nothing writes to them any more, and not those with temporary names.
    anna.file("pics/before.jpg", "there before");
    let folder = anna.path("pics");
    anna.run(&["folders", "add", folder.to_str().unwrap(), "Home"]);
    assert!(anna.fails(&["folders", "add", folder.to_str().unwrap(), "Home"]).contains("already"));
    anna.file("pics/sub/new.txt", "hello from Anna");
    anna.file("pics/movie.mkv.part", "half");
    std::fs::write(anna.path("pics/writing.txt"), "still being written").unwrap();
    assert_eq!(anna.run(&["sync"]), "shared 1 new file(s)\n");
    assert_eq!(anna.run(&["sync"]), "shared 0 new file(s)\n");
    let files = bob.until(&["files"], "new.txt");
    assert!(files.contains("from Anna (Anna-box)") && files.lines().count() == 1, "{files}");

    // Bob isn't Anna: someone has to say yes.
    let status = anna.run(&["status"]);
    assert!(status.contains("for others you're asked") && status.contains("settings requests always"), "{status}");
    for (answer, ok) in [("deny", false), ("allow", true)] {
        let mut get = bob.start(&["get", "new.txt"]);
        let ask = anna.until(&["requests"], "Bob (Bob-box) wants new.txt");
        anna.run(&["requests", answer, ask.split_whitespace().next().unwrap()]);
        assert_eq!(get.end(), ok, "{:#?}", get.heard);
        if ok {
            assert_eq!(std::fs::read_to_string(get.heard.last().unwrap()).unwrap(), "hello from Anna");
        }
    }
    assert!(anna.fails(&["requests", "allow", "1"]).contains("no longer"));
    anna.run(&["settings", "requests", "always"]);
    let two = anna.file("two.txt", "by hand");
    assert!(anna.run(&["share", "Home", two.to_str().unwrap()]).starts_with("shared 1"));
    assert!(anna.run(&["share", "Home", two.to_str().unwrap()]).starts_with("shared 0"));
    assert!(anna.fails(&["share", "Home", "/nowhere/x"]).contains("no such file"));
    bob.until(&["files"], "two.txt");
    let got = bob.run(&["get", "two.txt"]);
    assert_eq!(std::fs::read_to_string(got.trim()).unwrap(), "by hand");
    assert_eq!(bob.run(&["get", "two.txt"]), got, "it's there already");

    // Renamed: still the same file. Deleted: gone for the others, too. By itself, within one round.
    std::fs::rename(anna.path("pics/sub/new.txt"), anna.path("pics/renamed.txt")).unwrap();
    assert_eq!(anna.run(&["sync"]), "shared 0 new file(s)\n");
    assert!(bob.run(&["files"]).contains("new.txt"));
    std::fs::remove_file(anna.path("pics/renamed.txt")).unwrap();
    old(&anna.path("pics/writing.txt"));
    let files = bob.until(&["files"], "writing.txt");
    assert!(!files.contains("new.txt"), "{files}");
    anna.run(&["unshare", "two.txt"]);
    assert!(!bob.run(&["files"]).contains("two.txt") && two.exists());

    // Looking only.
    assert!(bob.fails(&["role", "Home", "Anna", "viewer"]).contains("Only owners"));
    assert!(bob.fails(&["invite", "Home", "--as", "member"]).contains("Only owners"));
    anna.run(&["role", "Home", "Bob", "viewer"]);
    bob.until(&["zones"], "can only look");
    let mine = bob.file("mine.txt", "from Bob");
    assert!(bob.fails(&["share", "Home", mine.to_str().unwrap()]).contains("only look"));
    assert!(bob.fails(&["folders", "add", bob.dir.path().to_str().unwrap(), "Home"]).contains("only look"));

    // Invitations in the background, confirmed with the number that the other side sees.
    let carl = Box_::new();
    carl.setup("Carl");
    let link = anna.run(&["invite", "Home", "--as", "viewer", "--detach"]);
    assert!(anna.run(&["invitations"]).contains(link.trim()));
    let mut j = carl.start(&["join", link.trim()]);
    let number = j.number().replace(' ', "");
    assert!(anna.until(&["invitations"], "Is this really Carl?").contains("confirm"));
    let wrong = format!("{:06}", (number.parse::<u32>().unwrap() + 1) % 1_000_000);
    assert!(anna.fails(&["confirm", &wrong]).contains("Nobody"));
    assert!(anna.run(&["confirm", &number]).contains("Carl is in the zone now"));
    assert!(j.end());
    assert_eq!(anna.run(&["invitations"]), "");

    assert!(anna.fails(&["remove", "Home", "Bob"]).contains("--yes"));
    anna.run(&["remove", "Home", "Bob", "--yes"]);
    bob.until(&["zones"], "no longer in it");
    bob.run(&["leave", "Home", "--yes"]);
    assert_eq!(bob.run(&["zones"]), "");

    anna.stop_service();
    assert!(!anna.path("home/data/socket").exists());
    // The same without it.
    let status = anna.run(&["status"]);
    assert!(status.contains("Zone “Home”: owner") && status.contains("Without it"), "{status}");
}

#[test]
fn my_devices_and_losing_them() {
    let server = Server::start();
    let (mut anna, bob, laptop) = (Box_::new(), Box_::new(), Box_::new());
    let phrase = anna.setup("Anna");
    for z in ["Home", "Work"] {
        anna.run(&["zones", "create", z, "--server", &server.url()]);
    }
    bob.setup("Bob");
    // Neither side has a service: the commands do it all.
    bring(&anna, "Home", "member", &bob, &[], None);

    // Another number: not let in.
    let mut i = anna.start(&["invite", "Home", "--as", "device"]);
    let link = i.line("sharezone:join:");
    // A new machine needs nothing but the link.
    let mut j = laptop.start(&["join", &link, "--device", "laptop"]);
    j.number();
    i.number();
    i.type_("yes");
    assert!(!i.end() && !j.end());
    assert!(j.heard.iter().any(|l| l.contains("said no")), "{:#?}", j.heard);

    bring(&anna, "Home", "device", &laptop, &["--device", "laptop"], None);
    let zones = laptop.run(&["zones"]);
    assert!(zones.contains("Home · owner · 2 people") && zones.contains("Work · owner · only you"), "{zones}");
    assert!(laptop.run(&["status"]).contains("You: Anna, on “laptop”"));
    assert_eq!(laptop.run(&["settings"]).lines().find(|l| l.starts_with("server")).unwrap(), format!("server: {} (for new zones)", server.url()));

    // My own devices don't ask.
    let f = anna.file("a.txt", "mine");
    anna.run(&["share", "Work", f.to_str().unwrap()]);
    anna.start_service();
    laptop.until(&["files"], "a.txt");
    assert_eq!(laptop.get("a.txt"), "mine");
    anna.stop_service();
    assert!(laptop.fails(&["remove", "Home", "--device", "laptop", "--yes"]).contains("no other device"));

    // The paper with the words is lost, so she makes new ones.
    let shown = laptop.run(&["phrase", "new"]);
    let new_phrase = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(new_phrase.split(' ').count() == 12 && new_phrase != phrase, "{shown}");
    anna.until(&["phrase"], "made on your device “laptop”, for “Home”, “Work”");
    assert!(anna.run(&["phrase", "accept"]).contains("Accepted"));
    assert!(anna.fails(&["phrase", "accept"]).contains("no new recovery phrase"));
    bob.run(&["sync"]);

    // All lost. Bob is still there, and Anna has her twelve words.
    let new = Box_::new();
    bring(&bob, "Home", "recover", &new, &["--name", "Anna", "--device", "new"], Some(&new_phrase));
    let people = new.run(&["people"]);
    assert!(people.contains("Home · owner") && people.contains("new (this device)") && !people.contains("laptop"), "{people}");
    laptop.until(&["zones"], "Home · you're no longer in it");

    // Forgetting everything: only once the others know.
    laptop.run(&["forget-everything", "--yes"]);
    assert!(laptop.run(&["status"]).contains("Not set up yet"));
    let people = anna.until(&["people", "Work"], "Anna-box");
    assert!(!people.contains("laptop"), "{people}");
}

#[test]
fn without_the_server_and_from_the_old_version() {
    let mut server = Server::start();
    let (mut anna, bob) = (Box_::new(), Box_::new());
    // What the version with accounts left.
    let (pics, docs) = (anna.path("pics"), anna.path("docs"));
    anna.file("pics/before.jpg", "before");
    std::fs::create_dir_all(&docs).unwrap();
    let old_config = format!(
        r#"{{"server":"{}","username":"anna","device_name":"box","policy":"always_auto","folders":[{{"path":{pics:?},"zone":"0197-old"}},{{"path":{docs:?},"zone":"0197-old"}}]}}"#,
        server.url()
    );
    let left = [("home/config/config.json", old_config.as_str()), ("home/data/state.db", "not to be opened"), ("home/data/seen.json", "[]")];
    left.iter().for_each(|(p, c)| drop(anna.file(p, c)));

    anna.start_service();
    let log = anna.service.as_mut().unwrap();
    log.line("without accounts");
    log.line("2 watched folders are kept");
    let status = anna.run(&["status"]);
    assert!(status.contains("set this machine up once more") && status.contains("nothing yet") && status.contains("everyone in a zone gets its files without asking"), "{status}");
    assert!(anna.fails(&["login", "--user", "anna"]).contains("no accounts any more"));
    anna.setup("Anna");
    // The server from before.
    anna.run(&["zones", "create", "Home"]);
    anna.file("pics/meanwhile.jpg", "not shared: no zone was chosen yet");
    assert_eq!(anna.run(&["folders", "take-over", "Home"]), "2 folder(s): files added from now on are shared with “Home”.\n");
    anna.file("pics/after.jpg", "after");
    anna.file("docs/after.pdf", "after, too");
    assert_eq!(anna.run(&["sync"]), "shared 2 new file(s)\n");
    for (p, c) in left {
        assert_eq!(std::fs::read_to_string(anna.path(p)).unwrap(), c, "{p} is as it was");
    }
    bob.setup("Bob");
    bring(&anna, "Home", "member", &bob, &[], None);
    let files = bob.until(&["files"], "after.pdf");
    assert!(files.contains("after.jpg") && files.lines().count() == 2, "{files}");

    server.go();
    anna.until(&["status"], "the server can't be reached");
    anna.file("pics/away.jpg", "while the server was away");
    let late = anna.file("late.txt", "by hand");
    anna.run(&["share", "Home", late.to_str().unwrap()]);
    anna.fails(&["sync"]);
    let mut i = anna.start(&["invite", "Home", "--as", "device"]);
    i.line("sharezone:join:");
    // The folders survive a restart of the service, and what waits to be told, too.
    anna.stop_service();
    assert!(!i.end());
    anna.start_service();
    server.come();
    let files = bob.until(&["files"], "away.jpg");
    assert!(files.contains("late.txt"), "{files}");
    assert_eq!(bob.get("away.jpg"), "while the server was away");

    server.go();
    assert!(bob.fails(&["forget-everything", "--yes"]).contains("Nothing is deleted yet"));
    bob.run(&["forget-everything", "--yes", "--anyway"]);
    assert!(bob.run(&["status"]).contains("Not set up yet"));
}

#[test]
fn a_service_of_another_version() {
    let x = Box_::new();
    std::fs::create_dir_all(x.path("home/data")).unwrap();
    let l = std::os::unix::net::UnixListener::bind(x.path("home/data/socket")).unwrap();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let _ = c.unwrap().write_all(b"{\"sharezone_cli\":\"9.9.9\"}\n");
        }
    });
    let why = x.fails(&["zones"]);
    assert!(why.contains("9.9.9") && why.contains("sharezone-cli service restart"), "{why}");
}
