//! ShareZone on a machine without a screen: a command-line device, a terminal UI, and a
//! background service it can manage for itself (not the ShareZone server).
//!
//! Run without arguments for the terminal UI.

mod config;
mod daemon;
mod device;
mod scan;
mod service;
mod tui;
mod update;

use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};

use config::{Config, DEFAULT_SERVER, Folder, Paths};

#[derive(Parser)]
#[command(name = "sharezone-cli", version, about = "ShareZone on a machine without a screen")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// The terminal UI (also the default without a command).
    Tui,
    /// Sign this device in. The password is read from standard input, so it can be piped.
    Login {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        user: String,
        /// The name other devices show for this one.
        #[arg(long)]
        name: String,
    },
    /// Show the account, the device and the watched folders.
    Status,
    /// Publish new files from the watched folders and sync the zones, once.
    Sync,
    /// Approve a pending device of yours by its code.
    Approve { code: String },
    /// Watched folders.
    Folders {
        #[command(subcommand)]
        cmd: FolderCmd,
    },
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
}

#[derive(Subcommand)]
enum FolderCmd {
    List,
    /// Share new files from a folder to a zone (zone id). Files already there are not shared.
    Add { path: PathBuf, zone: String },
    Remove { path: PathBuf },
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

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::resolve()?;
    let mut cfg = Config::load(&paths)?;
    match cli.cmd.unwrap_or(Cmd::Tui) {
        Cmd::Tui => tui::run(paths, cfg).await?,
        Cmd::Login { server, user, name } => {
            if std::io::stdin().is_terminal() {
                bail!("pipe the password in, for example: printf '%s' \"$PASSWORD\" | sharezone-cli login ...");
            }
            let mut password = String::new();
            std::io::stdin().read_to_string(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            let state = device::login(&paths, &mut cfg, &server, &user, password, &name).await?;
            println!("signed in; this device is {}", state.as_str());
            if state.as_str() == "pending" {
                println!("approve it from another of your devices (sharezone-cli approve <code>, or the apps)");
            }
        }
        Cmd::Status => status(&paths, &cfg).await?,
        Cmd::Sync => {
            let core = device::open(&paths, &cfg)?;
            let (published, synced) = device::scan_and_sync(&paths, &cfg, &core).await?;
            println!("published {published} new file(s); {synced} zone(s) synced");
        }
        Cmd::Approve { code } => {
            let core = device::open(&paths, &cfg)?;
            println!("approved {}", device::approve_by_code(&core, &code).await?);
        }
        Cmd::Folders { cmd } => match cmd {
            FolderCmd::List => {
                for f in &cfg.folders {
                    println!("{}  →  zone {}", f.path.display(), f.zone);
                }
                if cfg.folders.is_empty() {
                    println!("no folders watched");
                }
            }
            FolderCmd::Add { path, zone } => {
                let folder = Folder { path: std::fs::canonicalize(&path)?, zone: zone.clone() };
                if cfg.folders.contains(&folder) {
                    bail!("that folder is already watched for this zone");
                }
                let core = device::open(&paths, &cfg)?;
                let mut seen = config::load_seen(&paths);
                scan::scan_folder(&core, &folder, &mut seen, true)?;
                config::save_seen(&paths, &seen)?;
                cfg.folders.push(folder);
                cfg.save(&paths)?;
                println!("watching it; files added from now on are shared");
            }
            FolderCmd::Remove { path } => {
                let path = std::fs::canonicalize(&path).unwrap_or(path);
                let before = cfg.folders.len();
                cfg.folders.retain(|f| f.path != path);
                if cfg.folders.len() == before {
                    bail!("that folder isn't watched");
                }
                cfg.save(&paths)?;
                println!("no longer watched");
            }
        },
        Cmd::Daemon => daemon::run(&paths).await?,
        Cmd::Update { check, rollback } => {
            if rollback {
                if update::rollback(&paths)? {
                    println!("back to the previous program");
                } else {
                    println!("nothing to roll back to");
                }
            } else if check {
                match update::check().await? {
                    Some(tag) => println!("{tag} is available; run sharezone-cli update"),
                    None => println!("up to date ({})", sharezone_update::CURRENT),
                }
            } else {
                match update::install(&paths).await? {
                    Some(v) => println!("updated to {v}"),
                    None => println!("up to date ({})", sharezone_update::CURRENT),
                }
            }
        }
        Cmd::Service { cmd } => {
            let lines = match cmd {
                ServiceCmd::Install => service::install(&paths, &cfg)?,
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
            for l in lines {
                println!("{l}");
            }
        }
    }
    Ok(())
}

async fn status(paths: &Paths, cfg: &Config) -> Result<()> {
    println!("server: {}", cfg.server);
    println!("signed in as: {}", cfg.username.as_deref().unwrap_or("nobody"));
    if cfg.username.is_some() {
        let core = device::open(paths, cfg)?;
        println!("device: {}", core.device_state().await?.as_str());
        println!("zones: {}", core.zones().await?.len());
    }
    println!("watched folders: {}", cfg.folders.len());
    let (enabled, active) = service::state(paths);
    println!("service: starts at login {enabled}, running {active}");
    Ok(())
}
