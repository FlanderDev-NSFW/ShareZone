//! The commands that have to do with the zones. What a script may want is on standard output, the
//! rest on standard error.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use sharezone_accountless::{
    hub::{Pairing, Phase, Prefs, Stage, ZoneView},
    join::{Link, Purpose},
    phrase,
    zone::Person,
};
use sharezone_core::RequestPolicy;
use sharezone_proto::{EntryId, ZoneId, ZoneRole};

use crate::client::Client;
use crate::paths::{Paths, expand, host_name};
use crate::text::{self, clean};
use crate::wire::{File, Given, InviteAs, Request, State, ZoneChange};
use crate::{Cmd, FolderCmd, PhraseCmd, RequestCmd, Role, Setting, Switch, ZoneCmd, daemon, node, service};

pub const SERVER_HELP: &str = "https://github.com/FlanderDev-NSFW/ShareZone#your-own-server";

/// What has to be ended when the user stops the command.
#[derive(Clone, Copy)]
enum Under {
    Pairing(u64),
    Download(EntryId),
}

struct Ctx {
    c: Client,
    paths: Paths,
    under: Mutex<Option<Under>>,
}

pub async fn run(paths: &Paths, cmd: Cmd) -> Result<()> {
    // The way out if the data is damaged: nothing can be opened then.
    let client = match (Client::open(paths, false).await, &cmd) {
        (Err(e), Cmd::ForgetEverything { anyway: true, yes }) => return wreck(paths, e, *yes).await,
        (r, _) => r?,
    };
    let x = Ctx { c: client, paths: paths.clone(), under: Mutex::new(None) };
    let r = tokio::select! {
        r = x.run(cmd) => r,
        _ = daemon::stopped() => Err(anyhow!("Stopped.")),
    };
    if r.is_err() {
        x.undo().await;
    }
    x.c.close().await;
    r
}

async fn wreck(paths: &Paths, why: anyhow::Error, yes: bool) -> Result<()> {
    eprintln!("{why:#}");
    let Some(_lock) = node::lock(paths)? else { bail!("Stop the service first: sharezone-cli service stop") };
    sure("Delete everything about your zones here? The others can't be told.", yes).await?;
    node::wipe(paths)?;
    println!("Deleted.");
    Ok(())
}

/// A line from the keyboard or a pipe; `None` at its end.
async fn line() -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    // Not one of the runtime's threads: it would hold up the end of the program.
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = tx.send(std::io::stdin().read_line(&mut s).ok().filter(|n| *n > 0).map(|_| s));
    });
    rx.await.ok()?.map(|s| s.trim().to_string())
}

fn keyboard() -> bool {
    std::io::stdin().is_terminal()
}

async fn yes(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    line().await.is_some_and(|a| matches!(a.to_lowercase().as_str(), "y" | "yes"))
}

async fn sure(question: &str, already: bool) -> Result<()> {
    if already {
        return Ok(());
    }
    if !keyboard() {
        bail!("{question}\nIf so, add --yes.");
    }
    if yes(question).await { Ok(()) } else { bail!("Nothing was changed.") }
}

async fn words() -> Result<String> {
    if keyboard() {
        eprintln!("Your recovery phrase, all twelve words in one line:");
    }
    let w = line().await.context("the recovery phrase is missing: it's read from standard input")?;
    phrase::key(&w).map_err(|e| anyhow!("{}", sharezone_accountless::hub::explain(&e)))?;
    Ok(w)
}

fn on(s: Switch) -> bool {
    s == Switch::On
}

pub fn find_zone<'a>(st: &'a State, what: &str) -> Result<&'a ZoneView> {
    let by = what.trim().to_lowercase();
    let id = by.replace('-', "");
    let named: Vec<&ZoneView> = st.zones.iter().filter(|z| z.settings.name.trim().to_lowercase() == by).collect();
    let hit = if named.is_empty() { st.zones.iter().filter(|z| id.len() >= 4 && z.id.simple().to_string().starts_with(&id)).collect() } else { named };
    match hit[..] {
        [z] => Ok(z),
        [] if st.me.is_none() => bail!("This device isn't set up yet. Run: sharezone-cli join <link>, or sharezone-cli setup --name <your name>"),
        [] if st.zones.is_empty() => bail!("You're not in a zone yet. Run: sharezone-cli zones create <name>, or sharezone-cli join <link>"),
        [] => bail!("There is no zone “{what}”. Yours: {}", list(st.zones.iter().map(|z| z.settings.name.clone()))),
        _ => bail!("Several zones are called that. Use the code instead of the name: {}", list(hit.iter().map(|z| text::zone_id(&z.id)))),
    }
}

fn list(all: impl Iterator<Item = String>) -> String {
    all.collect::<Vec<_>>().join(", ")
}

fn find_person<'a>(z: &'a ZoneView, who: &str) -> Result<&'a Person> {
    let by = who.trim().to_lowercase();
    let exact = z.people.iter().find(|p| p.label().to_lowercase() == by);
    let named: Vec<&Person> = z.people.iter().filter(|p| p.name.trim().to_lowercase() == by).collect();
    match (exact, &named[..]) {
        (Some(p), _) => Ok(p),
        (None, [p]) => Ok(p),
        (None, []) => bail!("There is no “{who}” in “{}”. In it: {}", z.settings.name, list(z.people.iter().map(Person::label))),
        _ => bail!("Several people are called that. Use one of: {}", list(named.iter().map(|p| format!("“{}”", p.label())))),
    }
}

fn find_file<'a>(all: &'a [(ZoneId, File)], what: &str) -> Result<&'a (ZoneId, File)> {
    let id = what.to_lowercase();
    let mut hit: Vec<&(ZoneId, File)> = all.iter().filter(|(_, f)| f.shared.meta.name == what).collect();
    if hit.is_empty() {
        hit = all.iter().filter(|(_, f)| text::file_id(&f.shared.entry) == id || f.shared.entry.to_string() == id).collect();
    }
    match hit[..] {
        [f] => Ok(f),
        [] => bail!("No file “{what}” is shared. See: sharezone-cli files"),
        _ => bail!("Several files are called that. Use the code instead of the name: {}", list(hit.iter().map(|(_, f)| text::file_id(&f.shared.entry)))),
    }
}

impl Ctx {
    async fn undo(&self) {
        let under = *self.under.lock().unwrap();
        match under {
            Some(Under::Pairing(id)) => drop(self.c.ask(Request::Cancel(id)).await),
            Some(Under::Download(entry)) => {
                let running = self.c.state().await.ok().and_then(|s| s.transfers.into_iter().find(|t| t.entry == entry && t.phase != Phase::Question));
                if let Some(t) = running {
                    let _ = self.c.ask(Request::Stop(t.id)).await;
                }
            }
            None => {}
        }
    }

    fn under(&self, u: Option<Under>) {
        *self.under.lock().unwrap() = u;
    }

    /// What's known now, and, if the zones were just opened for this, what's new.
    async fn fresh(&self) -> Result<State> {
        self.c.look_for_news().await;
        self.c.state().await
    }

    async fn files(&self, st: &State, zone: Option<&str>) -> Result<Vec<(ZoneId, File)>> {
        let zones: Vec<ZoneId> = match zone {
            Some(z) => vec![find_zone(st, z)?.id],
            None => st.zones.iter().map(|z| z.id).collect(),
        };
        let mut all = vec![];
        for z in zones {
            all.extend(self.c.call::<Vec<File>>(Request::Files(z)).await?.into_iter().map(|f| (z, f)));
        }
        Ok(all)
    }

    async fn run(&self, cmd: Cmd) -> Result<()> {
        match cmd {
            Cmd::Setup { name, device, phrase } => self.setup(name, device, phrase).await,
            Cmd::Phrase { cmd } => self.phrase(cmd).await,
            Cmd::Join { link, device, name } => self.join(&link, device, name).await,
            Cmd::Status => self.status().await,
            Cmd::Zones { cmd } => self.zones(cmd.unwrap_or(ZoneCmd::List)).await,
            Cmd::Invite { zone, kind, detach } => self.invite(&zone, kind, detach).await,
            Cmd::Invitations { cancel } => self.invitations(cancel).await,
            Cmd::Confirm { number } => {
                let number: String = number.chars().filter(char::is_ascii_digit).collect();
                let st = self.c.state().await?;
                let p = st.pairings.iter().find(|p| p.zone.is_some() && matches!(&p.stage, Stage::Compare { code, .. } if *code == number));
                self.c.ask(Request::Confirm(number)).await?;
                let done = self.until_done(p.context("the invitation is gone")?.id).await?;
                self.welcome(&done).await
            }
            Cmd::People { zone } => {
                let st = self.fresh().await?;
                let zones = match &zone {
                    Some(z) => vec![find_zone(&st, z)?],
                    None => st.zones.iter().collect(),
                };
                zones.into_iter().for_each(people);
                Ok(())
            }
            Cmd::Role { zone, person, role } => {
                let st = self.fresh().await?;
                let z = find_zone(&st, &zone)?;
                let p = find_person(z, &person)?;
                may_change(z, p)?;
                let role = match role {
                    Role::Owner => ZoneRole::Owner,
                    Role::Member => ZoneRole::Member,
                    Role::Viewer => ZoneRole::Viewer,
                };
                self.c.ask(Request::SetRole { zone: z.id, member: p.member.clone(), role }).await?;
                println!("{}: {}", clean(&p.label()), text::role(role));
                Ok(())
            }
            Cmd::Remove { zone, person, device, yes } => {
                let st = self.fresh().await?;
                let z = find_zone(&st, &zone)?;
                if let Some(d) = device {
                    return self.remove_device(z, &d, yes).await;
                }
                let p = find_person(z, &person.unwrap_or_default())?;
                may_change(z, p)?;
                let who = clean(&p.label());
                sure(&format!("Remove {who} from “{}” with all their devices? They keep what they have already, but see nothing new.", clean(&z.settings.name)), yes).await?;
                self.c.ask(Request::Remove { zone: z.id, member: p.member.clone() }).await?;
                println!("{who} is no longer in this zone.");
                Ok(())
            }
            Cmd::Leave { zone, yes } => {
                let st = self.fresh().await?;
                let z = find_zone(&st, &zone)?;
                if z.is_in {
                    sure(&leave_text(z), yes).await?;
                }
                self.c.ask(Request::Leave(z.id)).await?;
                let left = self.c.state().await?;
                println!("{}", if left.zone(&z.id).is_some() { "You have left. The others hear of it as soon as the server can be reached, while the service runs." } else { "The zone is no longer on this device." });
                Ok(())
            }
            Cmd::Files { zone } => {
                let st = self.fresh().await?;
                for (z, f) in self.files(&st, zone.as_deref()).await? {
                    let z = st.zone(&z).context("the zone is gone")?;
                    let place = match &f.path {
                        Some(p) if !f.mine => format!(", here: {}", text::path(p)),
                        _ => String::new(),
                    };
                    println!("{}  {:>7}  {} · {}, from {}, {}, listed for {}{place}", text::file_id(&f.shared.entry), text::size(f.shared.meta.size), clean(&f.shared.meta.name), clean(&z.settings.name), clean(&z.whose(&f.shared.device)), text::when(f.shared.at), text::when(f.shared.until));
                }
                Ok(())
            }
            Cmd::Get { file, zone } => self.get(&file, zone.as_deref()).await,
            Cmd::Share { zone, files } => self.share(&zone, files).await,
            Cmd::Unshare { file, zone } => {
                let st = self.fresh().await?;
                let mine: Vec<_> = self.files(&st, zone.as_deref()).await?.into_iter().filter(|(_, f)| f.mine).collect();
                let (_, f) = find_file(&mine, &file)?;
                self.c.ask(Request::Unshare(f.shared.entry)).await?;
                println!("{} is no longer shared. It stays where it is.", clean(&f.shared.meta.name));
                Ok(())
            }
            Cmd::Requests { cmd } => self.requests(cmd.unwrap_or(RequestCmd::List)).await,
            Cmd::Folders { cmd } => self.folders(cmd.unwrap_or(FolderCmd::List)).await,
            Cmd::Settings { key, value } => self.settings(key, value).await,
            Cmd::Sync => {
                let n: usize = self.c.call(Request::Sync).await?;
                println!("shared {n} new file(s)");
                Ok(())
            }
            Cmd::ForgetEverything { yes, anyway } => {
                let st = self.c.state().await?;
                sure(&forget_text(&st), yes).await?;
                if !self.c.call::<bool>(Request::Forget { anyway }).await? {
                    bail!("This device has left your zones, but the others can't be told while the server can't be reached. Nothing is deleted yet: run this again later. With --anyway it's deleted without telling them.");
                }
                println!("Everything about your zones is deleted here. Files you got are still in {}.", text::path(&st.received));
                Ok(())
            }
            Cmd::Tui | Cmd::Daemon | Cmd::Update { .. } | Cmd::Service { .. } | Cmd::Login { .. } => unreachable!("done in main"),
        }
    }

    // ------------------------------------------------------------ this device

    async fn setup(&self, name: String, device: Option<String>, again: bool) -> Result<()> {
        let st = self.c.state().await?;
        if let Some((n, d)) = st.me.filter(|_| !st.zones.is_empty()) {
            bail!("This device is set up already: {n}, on “{d}”.");
        }
        let device = device.unwrap_or_else(host_name);
        let w = if again { words().await? } else { self.show_new().await? };
        self.c.ask(Request::Setup { name: name.clone(), device: device.clone(), words: w }).await?;
        eprintln!("You are {}, and this device is “{}”. Next: sharezone-cli zones create <name>, or sharezone-cli join <link>", clean(&name), clean(&device));
        Ok(())
    }

    async fn show_new(&self) -> Result<String> {
        let w = phrase::new().to_string();
        eprintln!("Your recovery phrase. If you ever lose all your devices, it brings you back into your zones.\nWrite it down and keep it safe: it's shown only now, and whoever has it can take your place.\n");
        w.split(' ').collect::<Vec<_>>().chunks(4).for_each(|l| println!("  {}", l.join(" ")));
        eprintln!();
        if keyboard() && std::io::stderr().is_terminal() && !yes("Have you written it down?").await {
            bail!("Nothing was changed. The next time, it will be another phrase.");
        }
        Ok(w)
    }

    async fn phrase(&self, cmd: Option<PhraseCmd>) -> Result<()> {
        let st = self.fresh().await?;
        if st.me.is_none() {
            bail!("This device isn't set up yet. Run: sharezone-cli join <link>, or sharezone-cli setup --name <your name>");
        }
        match cmd {
            None => {
                st.words.iter().for_each(|q| println!("{}\n  sharezone-cli phrase accept, or sharezone-cli phrase refuse", text::words_question(q)));
                for z in st.zones.iter().filter(|z| z.words_missing) {
                    println!("Your recovery phrase doesn't bring you back into “{}”.", clean(&z.settings.name));
                }
                println!("Your recovery phrase isn't kept anywhere. If you lost it: sharezone-cli phrase new");
                Ok(())
            }
            Some(PhraseCmd::New) => {
                let words = self.show_new().await?;
                let failed: Vec<String> = self.c.call(Request::NewWords(words)).await?;
                if !failed.is_empty() {
                    bail!("It works in your other zones, but not in: {}. Try again.", list(failed.iter().map(|z| clean(z))));
                }
                eprintln!("It works in all your zones now. Your other devices ask whether it was you: say yes there. The old phrase goes on working for whoever has it.");
                Ok(())
            }
            Some(answer) => {
                let yes = matches!(answer, PhraseCmd::Accept);
                if st.words.is_empty() {
                    bail!("There is no new recovery phrase from another device.");
                }
                for q in st.words {
                    println!("{}", text::words_question(&q));
                    self.c.ask(Request::AnswerWords { id: q.id, yes }).await?;
                }
                println!("{}", if yes { "Accepted. It's used from now on." } else { "Refused. It doesn't work, and the device that made it is no longer in these zones." });
                Ok(())
            }
        }
    }

    async fn status(&self) -> Result<()> {
        let st = self.fresh().await?;
        println!("ShareZone {}", crate::wire::VERSION);
        match &st.me {
            Some((name, device)) => println!("You: {}, on “{}”", clean(name), clean(device)),
            None if st.old => text::moved_on(st.homeless()).iter().for_each(|l| println!("{l}")),
            None => println!("Not set up yet. As another device of yours: sharezone-cli join <link>. As a new person: sharezone-cli setup --name <your name>"),
        }
        let (enabled, active) = service::state(&self.paths);
        let here = self.c.here().await;
        println!("Service: {active}, at login: {enabled}{}", match (st.service, active.as_str()) {
            (true, _) => "",
            (false, "active") if here => ". It doesn't answer; is it an older version? Restart it: sharezone-cli service restart",
            (false, "active") => ", but waits: another sharezone-cli has the zones open",
            _ => ". Without it, others can't get files from here, and new files in folders aren't shared",
        });
        for z in &st.zones {
            println!("Zone “{}”: {}{}", clean(&z.settings.name), text::standing(z), if z.is_in { format!(" · {}", text::server_state(z)) } else { String::new() });
            text::warnings(z).iter().for_each(|w| println!("  {w}"));
        }
        st.words.iter().for_each(|q| println!("{} Answer with: sharezone-cli phrase accept, or sharezone-cli phrase refuse", text::words_question(q)));
        for (id, why) in &st.broken {
            println!("Zone {} can't be opened: {why}", text::zone_id(id));
        }
        folders(&st);
        println!("Requests for files: {}.", text::policy(st.prefs.policy));
        if st.prefs.policy != RequestPolicy::AlwaysAuto && st.zones.iter().any(|z| z.people.len() > 1) {
            println!("  Someone has to answer within two minutes, in the terminal UI or with: sharezone-cli requests\n  For a machine that nobody watches: sharezone-cli settings requests always");
        }
        let asks = st.transfers.iter().filter(|t| t.phase == Phase::Question).count();
        if asks > 0 {
            println!("{asks} request(s) wait for an answer now: sharezone-cli requests");
        }
        if st.pairings.iter().any(|p| p.zone.is_some()) {
            println!("There are open invitations: sharezone-cli invitations");
        }
        Ok(())
    }

    async fn settings(&self, key: Option<Setting>, value: Option<String>) -> Result<()> {
        let st = self.c.state().await?;
        let p = st.prefs;
        let word = |b: bool| if b { "on" } else { "off" };
        let (Some(key), Some(value)) = (key, value) else {
            println!("requests: {} ({})", match p.policy {
                RequestPolicy::OwnAuto => "own",
                RequestPolicy::AlwaysAsk => "ask",
                RequestPolicy::AlwaysAuto => "always",
            }, text::policy(p.policy));
            println!("strip-location: {} (location data is taken out of photos shared from now on)", word(p.strip_gps));
            println!("relay-only: {} (others don't learn this machine's IP address; slower)", word(p.relay_only));
            println!("server: {} (for new zones)", if st.server.is_empty() { "none yet" } else { &st.server });
            return Ok(());
        };
        let switch = || match value.as_str() {
            "on" => Ok(true),
            "off" => Ok(false),
            _ => Err(anyhow!("on or off?")),
        };
        let r = match key {
            Setting::Server => Request::Server(value),
            Setting::StripLocation => Request::Prefs(Prefs { strip_gps: switch()?, ..p }),
            Setting::RelayOnly => Request::Prefs(Prefs { relay_only: switch()?, ..p }),
            Setting::Requests => {
                let policy = match value.as_str() {
                    "own" => RequestPolicy::OwnAuto,
                    "ask" => RequestPolicy::AlwaysAsk,
                    "always" => RequestPolicy::AlwaysAuto,
                    _ => bail!("own, ask or always?"),
                };
                println!("requests: {}", text::policy(policy));
                Request::Prefs(Prefs { policy, ..p })
            }
        };
        self.c.ask(r).await.map(drop)
    }

    // ------------------------------------------------------------ zones

    async fn zones(&self, cmd: ZoneCmd) -> Result<()> {
        match cmd {
            ZoneCmd::List => {
                let st = self.fresh().await?;
                if st.zones.is_empty() {
                    eprintln!("You're not in a zone yet.");
                }
                for z in &st.zones {
                    let auto = if st.auto_get.contains(&z.id) { " · new files are got by themselves" } else { "" };
                    println!("{}  {} · {} · files stay listed for {}{auto}", text::zone_id(&z.id), clean(&z.settings.name), text::standing(z), text::days(z.settings.days));
                }
                Ok(())
            }
            ZoneCmd::Create { name, server } => {
                let st = self.c.state().await?;
                if st.me.is_none() {
                    bail!("This device isn't set up yet. Run first: sharezone-cli setup --name <your name>");
                }
                let server = server.unwrap_or(st.server);
                if server.trim().is_empty() {
                    bail!("Which server? Add --server <address>. It passes messages on, and you or someone you know runs it. How to set one up: {SERVER_HELP}");
                }
                let id: ZoneId = self.c.call(Request::Create { name, server: server.clone() }).await?;
                println!("{}", text::zone_id(&id));
                self.c.look_for_news().await;
                let st = self.c.state().await?;
                if st.zone(&id).is_some_and(|z| z.problem.is_some()) {
                    eprintln!("The zone is there, but the server {} can't be reached. Is the address right?", clean(&server));
                }
                Ok(())
            }
            ZoneCmd::Set { zone, name, days, strip_location, auto_get } => {
                let st = self.fresh().await?;
                let z = find_zone(&st, &zone)?;
                let change = ZoneChange { name, days, strip_gps: strip_location.map(on), auto_get: auto_get.map(on) };
                if change == ZoneChange::default() {
                    bail!("What should change? --name, --days, --strip-location or --auto-get");
                }
                let all = change.name.is_some() || change.days.is_some() || change.strip_gps.is_some();
                if all && !z.owner() {
                    bail!("Only owners can change that.");
                }
                self.c.ask(Request::Change { zone: z.id, change }).await.map(drop)
            }
        }
    }

    async fn remove_device(&self, z: &ZoneView, name: &str, already: bool) -> Result<()> {
        let me = z.people.first().filter(|p| p.me).context("you're no longer in this zone")?;
        let hit: Vec<_> = me.devices.iter().filter(|(id, n)| **id != z.device && (n.trim().to_lowercase() == name.trim().to_lowercase() || (name.len() >= 6 && id.starts_with(name)))).collect();
        let (id, name) = match hit[..] {
            [one] => one,
            [] => bail!("You have no other device “{name}” in this zone. For this one: sharezone-cli forget-everything"),
            _ => bail!("Several devices are called that. Use the code instead of the name: {}", list(hit.iter().map(|(id, _)| id[..8].to_string()))),
        };
        sure(&format!("Remove your device “{}” from “{}”?", clean(name), clean(&z.settings.name)), already).await?;
        self.c.ask(Request::RemoveDevice { zone: z.id, device: id.clone() }).await?;
        println!("Removed from this zone. If you lost it, do the same in your other zones.");
        Ok(())
    }

    // ------------------------------------------------------------ links

    async fn pairing(&self, id: u64) -> Result<(State, Pairing)> {
        let st = self.c.state().await?;
        let p = st.pairings.iter().find(|p| p.id == id).cloned().context("It was taken back.")?;
        Ok((st, p))
    }

    /// Until it's in another stage than waiting.
    async fn opened(&self, id: u64) -> Result<Pairing> {
        loop {
            let (st, p) = self.pairing(id).await?;
            match &p.stage {
                Stage::Failed(why) => bail!("{why}"),
                Stage::Waiting => drop(self.c.ask(Request::Wait(st.seen)).await?),
                _ => return Ok(p),
            }
        }
    }

    async fn until_done(&self, id: u64) -> Result<Pairing> {
        loop {
            let (st, p) = self.pairing(id).await?;
            match &p.stage {
                Stage::Failed(why) => bail!("{why}"),
                Stage::Done(_) => {
                    // Off the list.
                    self.c.ask(Request::Cancel(id)).await?;
                    self.under(None);
                    return Ok(p);
                }
                _ => drop(self.c.ask(Request::Wait(st.seen)).await?),
            }
        }
    }

    /// For the inviter, at the end.
    async fn welcome(&self, p: &Pairing) -> Result<()> {
        if p.purpose == Purpose::Device {
            self.c.ask(Request::Linked).await?;
            println!("Your other device has all your zones now.");
        } else {
            println!("{} is in the zone now.", clean(p.who.as_deref().unwrap_or("The other side")));
        }
        Ok(())
    }

    async fn invite(&self, zone: &str, kind: InviteAs, detach: bool) -> Result<()> {
        let st = self.fresh().await?;
        let z = find_zone(&st, zone)?;
        if matches!(kind, InviteAs::Member | InviteAs::Viewer) && !z.owner() {
            bail!("Only owners can invite other people.");
        }
        if detach && self.c.here().await {
            bail!("--detach needs something that waits for the other side: start the service (sharezone-cli service install).");
        }
        let id: u64 = self.c.call(Request::Invite { zone: z.id, kind }).await?;
        self.under(Some(Under::Pairing(id)));
        let (_, p) = self.pairing(id).await?;
        let (head, what) = text::invitation(&p, &clean(&z.settings.name));
        eprintln!("{head}. {what}\n");
        println!("{}", p.link);
        if std::io::stdout().is_terminal() {
            println!();
            text::qr(&p.link).iter().for_each(|l| println!("\x1b[30;107m{l}\x1b[0m"));
        }
        if detach {
            self.under(None);
            eprintln!("\nWorks once, for {}. When it was opened: sharezone-cli invitations", text::when(p.until));
            return Ok(());
        }
        eprintln!("\nWorks once, for {}, while this command waits. Ctrl+C takes it back.", text::when(p.until));
        let p = self.opened(id).await?;
        let (head, what, code) = text::compare(&p).context("it was confirmed elsewhere")?;
        eprintln!("\n{head}\n{what}\n");
        println!("  {}", text::number(code));
        eprintln!();
        let same = if keyboard() {
            yes("Is it the same?").await
        } else {
            // Nobody can type this in advance.
            eprintln!("Type the number that they see:");
            line().await.is_some_and(|a| a.chars().filter(char::is_ascii_digit).eq(code.chars()))
        };
        if !same {
            bail!("Not let in. The link no longer works; make a new one if you want to try again.");
        }
        self.c.ask(Request::Confirm(code.to_string())).await?;
        self.welcome(&self.until_done(id).await?).await
    }

    async fn invitations(&self, cancel: Option<u64>) -> Result<()> {
        let st = self.c.state().await?;
        if let Some(id) = cancel {
            if !st.pairings.iter().any(|p| p.id == id) {
                bail!("There is no invitation {id}.");
            }
            self.c.ask(Request::Cancel(id)).await?;
            println!("Taken back.");
            return Ok(());
        }
        for p in st.pairings.iter().filter(|p| p.zone.is_some()) {
            let zone = p.zone.and_then(|z| st.zone(&z)).map(|z| clean(&z.settings.name)).unwrap_or_default();
            let what = match (&p.stage, text::compare(p)) {
                (_, Some((head, text, code))) => format!("{head} {text}\n    {}\n  If so: sharezone-cli confirm <the number they see>. If not: sharezone-cli invitations --cancel {}", text::number(code), p.id),
                (Stage::Waiting, _) => format!("waits for someone to open it, for {} more\n  {}", text::when(p.until), p.link),
                (Stage::Failed(why), _) => clean(why),
                (Stage::Done(_), _) => format!("{} is in now", clean(p.who.as_deref().unwrap_or("the other side"))),
                _ => "letting them in".into(),
            };
            println!("{}  {}: {what}", p.id, text::invitation(p, &zone).0);
        }
        Ok(())
    }

    async fn join(&self, link: &str, device: Option<String>, name: Option<String>) -> Result<()> {
        let parsed: Link = link.parse().map_err(|_| anyhow!("This isn't a complete ShareZone link."))?;
        let st = self.c.state().await?;
        let mut w = None;
        match (parsed.purpose, &st.me) {
            (Purpose::Person, None) => bail!("This link is for a new person. Say first who you are: sharezone-cli setup --name <your name>\nIf this is just another device of yours, make the link on a device you have: “Invite”, then “A device of mine”."),
            (Purpose::Recover, me) => {
                eprintln!("This link brings back someone who lost their devices.");
                let name = match (me, name) {
                    (None, None) => bail!("Say your name, too: sharezone-cli join <link> --name <your name>"),
                    (None, n) => n,
                    _ => None,
                };
                let typed = words().await?;
                if let Some(name) = name {
                    self.c.ask(Request::Setup { name, device: device.clone().unwrap_or_else(host_name), words: typed.clone() }).await?;
                }
                w = Some(typed);
            }
            _ => {}
        }
        let device = device.or_else(|| st.me.is_none().then(host_name));
        let id: u64 = self.c.call(Request::Join { link: link.into(), device, words: w }).await?;
        self.under(Some(Under::Pairing(id)));
        eprintln!("Opening the link. ShareZone has to run on the other side…");
        let p = self.opened(id).await?;
        if let Stage::Compare { code, .. } = &p.stage {
            eprintln!("\n{}\n", text::compare_there(&p));
            println!("  {}", text::number(code));
            eprintln!("\nWaiting for the other side…");
        }
        let Stage::Done(zone) = self.until_done(id).await?.stage else { bail!("it ended halfway") };
        let st = self.c.state().await?;
        let zones = list(st.zones.iter().filter(|z| z.id == zone || p.purpose == Purpose::Device).map(|z| format!("“{}”", clean(&z.settings.name))));
        println!("You're in {zones} now.");
        let homeless = st.homeless();
        if homeless > 0 {
            eprintln!("{homeless} folder(s) from before wait for a zone: sharezone-cli folders take-over <zone>");
        }
        if !st.service {
            eprintln!("To keep it up to date and share new files: sharezone-cli service install");
        }
        Ok(())
    }

    // ------------------------------------------------------------ files

    async fn get(&self, what: &str, zone: Option<&str>) -> Result<()> {
        let st = self.fresh().await?;
        let all = self.files(&st, zone).await?;
        let (zone, f) = find_file(&all, what)?;
        if let Some(p) = &f.path {
            print_path(p);
            return Ok(());
        }
        let entry = f.shared.entry;
        self.under(Some(Under::Download(entry)));
        let (tty, mut asked) = (std::io::stderr().is_terminal(), false);
        let get = self.c.call::<PathBuf>(Request::Get { zone: *zone, entry });
        tokio::pin!(get);
        let r = loop {
            tokio::select! {
                r = &mut get => break r,
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
            let Some(t) = self.c.state().await?.transfers.into_iter().find(|t| t.entry == entry && t.phase != Phase::Question) else { continue };
            match t.phase {
                Phase::Asking if !std::mem::replace(&mut asked, true) => eprintln!("Asking {}…", clean(&t.who)),
                Phase::Moving if tty => eprint!("\r\x1b[K{} of {}", text::size(t.done), text::size(t.total)),
                _ => {}
            }
        };
        if tty {
            eprint!("\r\x1b[K");
        }
        print_path(&r?);
        self.under(None);
        Ok(())
    }

    async fn share(&self, zone: &str, files: Vec<PathBuf>) -> Result<()> {
        let st = self.fresh().await?;
        let z = find_zone(&st, zone)?;
        let paths = files.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>()?;
        let g: Given = self.c.call(Request::Share { zone: z.id, paths }).await?;
        println!("shared {} file(s) with “{}”", g.shared, clean(&z.settings.name));
        if g.already > 0 {
            eprintln!("{} shared there already", g.already);
        }
        if g.shared > 0 && !self.c.state().await?.service {
            eprintln!("The others see it now, but can only get it while the service or the terminal UI runs here.");
        }
        for (p, why) in &g.failed {
            eprintln!("{}: {why}", text::path(p));
        }
        if g.failed.is_empty() { Ok(()) } else { bail!("{} file(s) not shared", g.failed.len()) }
    }

    async fn requests(&self, cmd: RequestCmd) -> Result<()> {
        let (id, yes) = match cmd {
            RequestCmd::List => {
                for t in self.c.state().await?.transfers.iter().filter(|t| t.phase == Phase::Question) {
                    println!("{}  {} wants {}", t.id, clean(&t.who), clean(&t.name));
                }
                return Ok(());
            }
            RequestCmd::Allow { nr } => (nr, true),
            RequestCmd::Deny { nr } => (nr, false),
        };
        if !self.c.state().await?.transfers.iter().any(|t| t.id == id && t.phase == Phase::Question) || !self.c.call::<bool>(Request::Decide { id, yes }).await? {
            bail!("They no longer wait for this file.");
        }
        Ok(())
    }

    async fn folders(&self, cmd: FolderCmd) -> Result<()> {
        let st = self.c.state().await?;
        match cmd {
            FolderCmd::List if st.folders.is_empty() => println!("no folders watched"),
            FolderCmd::List => folders(&st),
            FolderCmd::Add { path, zone } => {
                let path = std::fs::canonicalize(expand(&path)).with_context(|| format!("the folder {path}"))?;
                if !path.is_dir() {
                    bail!("That isn't a folder.");
                }
                let zone = find_zone(&st, &zone)?.id;
                self.c.ask(Request::AddFolder { path, zone }).await?;
                println!("Watching it: files added from now on are shared.");
                self.hint().await;
            }
            FolderCmd::Remove { path, zone } => {
                let typed = expand(&path);
                let path = std::fs::canonicalize(&typed).unwrap_or(typed);
                let zone = zone.map(|z| find_zone(&st, &z).map(|z| z.id)).transpose()?;
                self.c.ask(Request::RemoveFolder { path, zone }).await?;
                println!("No longer watched. What was shared from it stays shared.");
            }
            FolderCmd::TakeOver { zone } => {
                let zone = find_zone(&st, &zone)?;
                let n: usize = self.c.call(Request::TakeFolders(zone.id)).await?;
                println!("{n} folder(s): files added from now on are shared with “{}”.", clean(&zone.settings.name));
                self.hint().await;
            }
        }
        Ok(())
    }

    async fn hint(&self) {
        if self.c.state().await.is_ok_and(|s| !s.service) {
            eprintln!("That needs the service: sharezone-cli service install");
        }
    }
}

fn may_change(z: &ZoneView, p: &Person) -> Result<()> {
    if p.me {
        bail!("That's you. To leave: sharezone-cli leave");
    }
    if !z.owner() {
        bail!("Only owners can do that.");
    }
    if !p.can_remove {
        bail!("{}", cant(p));
    }
    Ok(())
}

/// Exactly, for scripts; in a terminal, the name does no harm.
fn print_path(p: &Path) {
    if std::io::stdout().is_terminal() { println!("{}", text::path(p)) } else { println!("{}", p.display()) }
}

/// Why an owner can't do anything about someone.
pub fn cant(p: &Person) -> String {
    match p.removers.is_empty() {
        true => format!("{} started this zone, so nobody can remove them.", p.label()),
        false => format!("Only {} can do that.", p.removers.join(" or ")),
    }
}

pub fn leave_text(z: &ZoneView) -> String {
    let others = z.people.len() > 1;
    let last_owner = z.owner() && z.people.iter().filter(|p| p.role == ZoneRole::Owner).count() == 1;
    let name = clean(&z.settings.name);
    match (others, last_owner) {
        (false, _) => format!("Leave “{name}”? Nobody else is in it: it's gone then. Your files stay on your devices."),
        (_, true) => format!("Leave “{name}”? You're its only owner. Without one, nobody can invite or remove people, or change settings, ever again. Better make someone else an owner first."),
        _ => format!("Leave “{name}”? You leave with all your devices, and your files are no longer listed there. To come back, you need a new invitation."),
    }
}

pub fn forget_text(st: &State) -> String {
    let alone = list(st.zones.iter().filter(|z| z.is_in && z.people.first().is_some_and(|p| p.me && p.devices.len() == 1)).map(|z| clean(&z.settings.name)));
    let more = if alone.is_empty() { "Your other devices stay in.".into() } else { format!("It is your only device in {alone}: you'd be out of it, too.") };
    format!("This device leaves all zones and forgets everything about them, watched folders included. {more} Your files stay. Go on?")
}

fn people(z: &ZoneView) {
    println!("{} · {}", clean(&z.settings.name), text::standing(z));
    for p in &z.people {
        println!("  {} · {}{}", clean(&p.label()), text::role(p.role), if p.me { " (you)" } else { "" });
        for (d, name) in &p.devices {
            println!("    {}  {}{}", &d[..8], clean(name), if *d == z.device { " (this device)" } else if z.here.contains(d) { "" } else { ", not active right now" });
        }
    }
}

fn folders(st: &State) {
    for f in &st.folders {
        let zone = match f.zone.map(|z| st.zone(&z)) {
            Some(Some(z)) if z.can_share() => format!("“{}”", clean(&z.settings.name)),
            Some(Some(z)) => format!("“{}”, but you can't share there ({})", clean(&z.settings.name), text::standing(z)),
            Some(None) => "nothing: its zone is gone. Choose one: sharezone-cli folders take-over <zone>".into(),
            None => "nothing yet. Choose a zone: sharezone-cli folders take-over <zone>".into(),
        };
        let there = if f.path.is_dir() { "" } else { " (not there right now)" };
        println!("Folder {}{there} → {zone}", text::path(&f.path));
    }
}
