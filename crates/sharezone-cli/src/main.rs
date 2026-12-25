//! ShareZone on a machine without a screen: commands, a terminal UI, and a background service it
//! can manage for itself (not the ShareZone server).
//!
//! Run without arguments for the terminal UI.

mod client;
mod cmd;
mod daemon;
mod node;
mod paths;
mod scan;
mod service;
mod text;
mod tui;
mod update;
mod wire;

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};

use paths::Paths;
use wire::InviteAs;

#[derive(Parser)]
#[command(name = "sharezone-cli", version, about = "ShareZone on a machine without a screen. Without a command: the terminal UI")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// The terminal UI (also the default without a command).
    Tui,
    /// Start as a new person, with a recovery phrase. Not needed for another device of yours: `join` is enough there.
    Setup {
        /// Your name, as the people in your zones see it.
        #[arg(long)]
        name: String,
        /// This device's name [default: the host name].
        #[arg(long)]
        device: Option<String>,
        /// You have a recovery phrase already; it's asked for, or read from standard input.
        #[arg(long)]
        phrase: bool,
    },
    /// Your recovery phrase: make a new one, or say whether one made on another device was you.
    Phrase {
        #[command(subcommand)]
        cmd: Option<PhraseCmd>,
    },
    /// Open a link that someone, or another device of yours, made for you.
    Join {
        link: String,
        /// This device's name, if it isn't set up yet [default: the host name].
        #[arg(long)]
        device: Option<String>,
        /// Your name, if this device isn't set up yet and you lost your others.
        #[arg(long)]
        name: Option<String>,
    },
    /// Who you are here, zones, folders, and whether everything works.
    Status,
    /// Your zones.
    Zones {
        #[command(subcommand)]
        cmd: Option<ZoneCmd>,
    },
    /// Make a link for a zone, and let in whoever opens it once you have compared a number.
    Invite {
        zone: String,
        #[arg(long = "as", value_enum)]
        kind: InviteAs,
        /// Only print the link; the service waits. See `invitations` and `confirm`.
        #[arg(long)]
        detach: bool,
    },
    /// Invitations that are under way.
    Invitations {
        /// Take one back, or refuse who opened it, by its number in the list.
        #[arg(long, value_name = "NR")]
        cancel: Option<u64>,
    },
    /// Let in who opened a link from here: with the six digits that THEY see.
    Confirm { number: String },
    /// Who is in your zones (or one), with which devices.
    People { zone: Option<String> },
    /// Make someone an owner or a member, or let them only look.
    Role {
        zone: String,
        person: String,
        #[arg(value_enum)]
        role: Role,
    },
    /// Remove someone from a zone, or a device of yours.
    Remove {
        zone: String,
        #[arg(required_unless_present = "device")]
        person: Option<String>,
        /// A device of yours instead.
        #[arg(long, conflicts_with = "person")]
        device: Option<String>,
        /// Don't ask.
        #[arg(long)]
        yes: bool,
    },
    /// Leave a zone, or take one off the list that you're no longer in.
    Leave {
        zone: String,
        /// Don't ask.
        #[arg(long)]
        yes: bool,
    },
    /// What is shared in your zones (or one).
    Files { zone: Option<String> },
    /// Get a file, by its name or the code before it in `files`. Prints where it is then.
    Get {
        file: String,
        #[arg(long)]
        zone: Option<String>,
    },
    /// Share files with a zone. They stay where they are.
    Share {
        zone: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Stop sharing a file of this device.
    Unshare {
        file: String,
        #[arg(long)]
        zone: Option<String>,
    },
    /// Who wants files from here and waits for an answer.
    Requests {
        #[command(subcommand)]
        cmd: Option<RequestCmd>,
    },
    /// Folders whose new files are shared.
    Folders {
        #[command(subcommand)]
        cmd: Option<FolderCmd>,
    },
    /// Show the settings of this device, or change one.
    Settings {
        #[arg(value_enum, requires = "value")]
        key: Option<Setting>,
        /// requests: own, ask or always; server: an address; the others: on or off.
        value: Option<String>,
    },
    /// Look into the folders and for news now.
    Sync,
    /// Run in the foreground (what the service runs).
    Daemon,
    /// Update this program from the GitHub release (checksum checked; the service restarts).
    Update {
        /// Only check whether a newer release exists.
        #[arg(long)]
        check: bool,
        /// Put back the program kept by the last update.
        #[arg(long, conflicts_with = "check")]
        rollback: bool,
    },
    /// The background service for this device.
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// Leave all zones with this device and delete everything about them here.
    ForgetEverything {
        /// Don't ask.
        #[arg(long)]
        yes: bool,
        /// Even if the others can't be told.
        #[arg(long)]
        anyway: bool,
    },
    /// Until 0.6 there were accounts.
    #[command(hide = true, alias = "approve")]
    Login {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        _rest: Vec<String>,
    },
}

#[derive(Subcommand)]
enum PhraseCmd {
    /// For when you lost the old one. That goes on working for whoever has it.
    New,
    /// It was you who made one on another device.
    Accept,
    /// It wasn't. The device that made it is removed from your zones.
    Refuse,
}

#[derive(Subcommand)]
enum ZoneCmd {
    List,
    /// Start a zone. You're its first owner.
    Create {
        name: String,
        /// The server that passes messages on; it can't read them. You or someone you know runs it [default: the last one used].
        #[arg(long)]
        server: Option<String>,
    },
    /// Change a zone. All but --auto-get count for everyone, and only owners can change them.
    Set {
        zone: String,
        #[arg(long)]
        name: Option<String>,
        /// How many days files stay listed, for files shared from now on.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=365))]
        days: Option<u32>,
        /// Take location data out of photos before they are shared here.
        #[arg(long, value_enum)]
        strip_location: Option<Switch>,
        /// Get new files by itself, on this device.
        #[arg(long, value_enum)]
        auto_get: Option<Switch>,
    },
}

#[derive(Subcommand)]
enum FolderCmd {
    List,
    /// Share new files from a folder with a zone. Files already there are not shared.
    Add { path: String, zone: String },
    Remove {
        path: String,
        /// Only for this zone.
        zone: Option<String>,
    },
    /// Share new files from the folders that have no zone (any more) with this one.
    TakeOver { zone: String },
}

#[derive(Subcommand)]
enum RequestCmd {
    List,
    /// Send the file.
    Allow { nr: u64 },
    Deny { nr: u64 },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Start at login, and right away.
    Install,
    /// Stop, disable and remove the service.
    Uninstall,
    Start,
    Stop,
    Restart,
    Status,
    /// The last lines of its log.
    Logs,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Role {
    Owner,
    Member,
    Viewer,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Switch {
    On,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Setting {
    /// Who gets files without asking.
    Requests,
    /// Take location data out of photos shared from now on.
    StripLocation,
    /// Everything through the relay, so that others don't learn this machine's IP address.
    RelayOnly,
    /// The server for new zones.
    Server,
}

#[tokio::main]
async fn main() {
    let r = run(Cli::parse().cmd.unwrap_or(Cmd::Tui)).await;
    if let Err(e) = &r {
        format!("{e:#}").lines().for_each(|l| eprintln!("{}", text::clean(l)));
    }
    // Not waiting for a thread that still reads from the keyboard.
    std::process::exit(r.is_err() as i32);
}

async fn run(c: Cmd) -> Result<()> {
    let paths = Paths::resolve()?;
    match c {
        Cmd::Tui => tui::run(paths).await,
        Cmd::Daemon => daemon::run(&paths).await,
        Cmd::Update { check, rollback } => update(&paths, check, rollback).await,
        Cmd::Service { cmd } => {
            let lines = match cmd {
                ServiceCmd::Install => service::install(&paths)?,
                ServiceCmd::Uninstall => service::uninstall(&paths)?,
                ServiceCmd::Start => service::control(&paths, "start")?,
                ServiceCmd::Stop => service::control(&paths, "stop")?,
                ServiceCmd::Restart => service::control(&paths, "restart")?,
                ServiceCmd::Status => {
                    let (enabled, active) = service::state(&paths);
                    vec![format!("starts at login: {enabled}"), format!("running: {active}")]
                }
                ServiceCmd::Logs => service::logs(&paths)?,
            };
            lines.iter().for_each(|l| println!("{l}"));
            Ok(())
        }
        Cmd::Login { .. } => bail!("There are no accounts any more, so nobody signs in or gets approved.\n{}", text::moved_on(0)[1]),
        c => cmd::run(&paths, c).await,
    }
}

async fn update(paths: &Paths, check: bool, rollback: bool) -> Result<()> {
    let current = || format!("up to date ({})", sharezone_update::CURRENT);
    println!("{}", match (check, rollback) {
        (_, true) if update::rollback(paths)? => "back to the previous program".into(),
        (_, true) => "nothing to roll back to".into(),
        (true, _) => update::check().await?.map_or_else(current, |tag| format!("{tag} is available; run sharezone-cli update")),
        _ => update::install(paths).await?.map_or_else(current, |v| format!("updated to {v}")),
    });
    Ok(())
}
