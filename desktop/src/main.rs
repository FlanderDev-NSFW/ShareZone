//! `sharezone`: the desktop app for Linux and Windows (DESIGN.md §12). One process: window,
//! tray, engine.
//!
//!     sharezone                 open the window (or bring the running one to the front)
//!     sharezone --background    start in the tray (autostart)
//!     sharezone --share FILE…   share files (asks which zone); bare FILE arguments too
//!     sharezone --quit          ask the running one to exit
//!     sharezone --no-keyring    keep the keys without the keyring / Credential Manager
//!
//! `SHAREZONE_HOME=<dir>` keeps all state under one folder (a second profile, tests).

// A window program: no console opens with it (a terminal it was started from still gets output).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ui;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use gpui::{App, AppContext, Entity, QuitMode};
use gpui_platform::application;
use sharezone_desktop::engine::{Engine, KeySource, Paths};
use sharezone_desktop::platform::{self, Request};
use tokio::sync::{mpsc, watch};
use tracing_subscriber::fmt::writer::MakeWriterExt;

use ui::{Root, UiMsg, tray};

struct Args {
    background: bool,
    no_keyring: bool,
    quit: bool,
    update: bool,
    update_check: bool,
    /// Started again by one that deleted its data: the process to wait for.
    after: Option<u32>,
    share: Vec<PathBuf>,
}

fn args() -> Args {
    let mut a = Args { background: false, no_keyring: false, quit: false, update: false, update_check: false, after: None, share: Vec::new() };
    let mut sharing = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--background") => a.background = true,
            Some("--no-keyring") => a.no_keyring = true,
            Some("--quit") => a.quit = true,
            Some("--update") => a.update = true,
            Some("--update-check") => a.update_check = true,
            Some("--after") => a.after = args.next().and_then(|p| p.to_str()?.parse().ok()),
            Some("--share") => sharing = true,
            Some("--help" | "-h") => {
                println!("usage: sharezone [--background | --quit] [--no-keyring] [--share FILE…] [--update-check | --update]");
                std::process::exit(0);
            }
            // Files from a launcher ("Open with ShareZone", %F) are shared like --share.
            _ if sharing || !arg.to_string_lossy().starts_with('-') => {
                a.share.push(std::path::absolute(PathBuf::from(&arg)).unwrap_or_else(|_| PathBuf::from(&arg)))
            }
            _ => {
                eprintln!("unknown argument: {}", arg.to_string_lossy());
                std::process::exit(2);
            }
        }
    }
    a
}

fn init_logging(paths: &Paths) {
    let log = paths.log();
    // One previous log is kept.
    if std::fs::metadata(&log).is_ok_and(|m| m.len() > 5 << 20) {
        let _ = std::fs::rename(&log, log.with_extension("log.1"));
    }
    let filter = tracing_subscriber::EnvFilter::try_from_env("SHAREZONE_LOG").unwrap_or_else(|_| "info,gpui=warn,wgpu=warn,naga=warn,zbus=warn".into());
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&log).map(std::sync::Mutex::new);
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false);
    match file {
        Ok(f) if std::io::stderr().is_terminal() => builder.with_writer(f.and(std::io::stderr)).init(),
        Ok(f) => builder.with_writer(f).init(),
        Err(_) => builder.with_writer(std::io::stderr).init(),
    }
}

fn main() -> anyhow::Result<()> {
    let args = args();
    let paths = std::env::var_os("SHAREZONE_HOME").filter(|h| !h.is_empty()).map(|h| Paths::under(Path::new(&h))).unwrap_or_else(Paths::user);
    paths.create()?;
    if args.update || args.update_check {
        return sharezone_desktop::update::headless(args.update, &paths.data);
    }
    if let Some(pid) = args.after {
        platform::wait_for_exit(pid);
    }
    init_logging(&paths);
    sharezone_desktop::update::check_in_background();

    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiMsg>();
    let request = match (args.quit, args.share.is_empty()) {
        (true, _) => Request::Quit,
        (_, true) => Request::Show,
        _ => Request::Share(args.share.clone()),
    };
    let from_others = ui_tx.clone();
    let Some(_instance) = platform::single_instance(&paths.socket(), &request, move |r| {
        let _ = from_others.send(match r {
            Request::Show => UiMsg::Show,
            Request::Share(p) => UiMsg::Share(p),
            Request::Quit => UiMsg::Quit,
        });
    })?
    else {
        // Handed over to the running instance.
        return Ok(());
    };
    if args.quit {
        return Ok(()); // nothing was running
    }
    tracing::info!("starting (version {})", env!("CARGO_PKG_VERSION"));

    let keys = if args.no_keyring { KeySource::Plain } else { KeySource::Keyring };
    let (engine, startup_error) = match Engine::open(paths.clone(), keys) {
        Ok(e) => (Some(e), None),
        Err(e) => {
            tracing::error!("opening this computer's data failed: {e}");
            (None, Some(format!("{e}. If {} is locked, unlock it and try again.", platform::KEY_STORE)))
        }
    };
    let known = engine.as_ref().is_some_and(|e| e.hub.me().is_some());

    platform::register_app();
    let (tray_tx, tray_rx) = watch::channel(tray::TrayState::default());
    let tray_ok = tray::spawn(ui_tx.clone(), tray_rx);
    let background = args.background && known && tray_ok;
    let initial_share = (!args.share.is_empty()).then_some(args.share);
    let socket = paths.socket();

    application().run(move |cx: &mut App| {
        cx.set_quit_mode(QuitMode::Explicit);
        ui::input::bind_keys(cx);
        let root = cx.new(|cx| Root::new(cx, paths, keys, engine, tray_ok, tray_tx, startup_error));
        root.update(cx, |r, cx| {
            r.start(cx);
            r.start_ticking(cx);
            if let Some(p) = initial_share {
                r.handle(UiMsg::Share(p), cx);
            }
        });
        if !background {
            ui::show_window(&root, cx);
        }
        let r = root.clone();
        cx.on_window_closed(move |cx, _| {
            if !tray_ok {
                quit(&r, cx);
            }
        })
        .detach();
        let r = root.clone();
        cx.spawn(async move |cx| {
            while let Some(m) = ui_rx.recv().await {
                cx.update(|cx| match m {
                    UiMsg::Show => ui::show_window(&r, cx),
                    UiMsg::Quit => {
                        platform::release_instance(&socket);
                        tray::remove();
                        quit(&r, cx);
                    }
                    m @ UiMsg::Share(_) => {
                        r.update(cx, |r, cx| r.handle(m, cx));
                        ui::show_window(&r, cx);
                    }
                    m => r.update(cx, |r, cx| r.handle(m, cx)),
                });
            }
        })
        .detach();
    });
    Ok(())
}

/// Tell the others that this computer is off now, then end.
fn quit(root: &Entity<Root>, cx: &mut App) {
    let Some(e) = root.read(cx).engine.clone() else { return cx.quit() };
    let bye = cx.background_executor().spawn(async move { e.shut_down() });
    cx.spawn(async move |cx| {
        bye.await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}
