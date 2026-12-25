//! Try zones without accounts by hand, in three terminals on one computer:
//!
//! ```text
//! cargo run -p sharezone-accountless --example demo -- server
//! cargo run -p sharezone-accountless --example demo -- create Home Anna <folder>
//! cargo run -p sharezone-accountless --example demo -- join <link> Bob <other folder>
//! ```
//!
//! Each side shares the files that are directly in its folder. Type a file's number to get it; it
//! lands in `received` in there. The other side is asked first. Zones and keys aren't kept: a
//! device is gone when its program ends.

use std::{io::Write, path::Path, time::Duration};

use qrcode::{QrCode, render::unicode::Dense1x2};
use sharezone_accountless::{
    join::{Invite, Join, Kind, Link},
    server::{Limits, Server},
    transfer::{Ask, Config, Online},
    zone::{Shared, Zone},
};
use sharezone_core::RequestPolicy;
use sharezone_crypto::DeviceKey;
use sharezone_proto::ZoneRole;
use tokio::sync::mpsc::{self, UnboundedReceiver};

type Any = Box<dyn std::error::Error>;

const SERVER: &str = "127.0.0.1:8791";
const WAIT: Duration = Duration::from_secs(600);

#[tokio::main]
async fn main() -> Result<(), Any> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A real app shows this once as words.
    let phrase = DeviceKey::generate().id();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["server"] => {
            println!("Mailboxes on http://{SERVER}, in memory only.");
            let server = Server::new(Limits::default());
            let app = server.router();
            tokio::spawn(async move {
                let mut last = String::new();
                loop {
                    let boxes: Vec<String> = server.dump().iter().map(|(a, items)| format!("  {}…  {:?} bytes", &a[..12], items.iter().map(|i| i.len()).collect::<Vec<_>>())).collect();
                    let now = boxes.join("\n");
                    if now != last {
                        println!("All this server knows:\n{now}\n");
                        last = now;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
            axum::serve(tokio::net::TcpListener::bind(SERVER).await?, app).await?;
        }
        ["create", zone, name, folder] => {
            let mut lines = lines();
            let mut z = Zone::create(&format!("http://{SERVER}"), zone, name, &phrase)?;
            z.sync().await?;
            let mut invite = Invite::new(&z, Kind::Person(ZoneRole::Member), WAIT)?;
            let link = invite.link.to_string();
            println!("{}\n{link}\n", QrCode::new(&link).map_err(|e| e.to_string())?.render::<Dense1x2>().build());
            let (who, code) = invite.wait().await?;
            print!("{who} wants to join. Do they see {code}? [y/N] ");
            std::io::stdout().flush()?;
            if lines.recv().await.as_deref() != Some("y") {
                return Err("not let in".into());
            }
            invite.confirm(&mut z).await?;
            run(z, folder.as_ref(), lines).await?;
        }
        ["join", link, name, folder] => {
            let mut j = Join::start(&link.parse::<Link>()?, name, WAIT).await?;
            println!("Compare: {}", j.code(&phrase).await?);
            run(j.finish().await?, folder.as_ref(), lines()).await?;
        }
        _ => return Err("server | create <zone> <your name> <folder> | join <link> <your name> <folder>".into()),
    }
    Ok(())
}

fn lines() -> UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || std::io::stdin().lines().map_while(Result::ok).try_for_each(|l| tx.send(l.trim().into())));
    rx
}

/// Share what's in the folder and get what the others share.
async fn run(z: Zone, folder: &Path, mut lines: UnboundedReceiver<String>) -> Result<(), Any> {
    println!("In “{}”:", z.log.name());
    for m in z.log.state().members.values() {
        println!("  {:?}: {}", m.role, m.devices.values().cloned().collect::<Vec<_>>().join(", "));
    }
    let me = z.key.id();
    let cfg = Config { relay_url: None, relay_only: false, download_dir: folder.join("received"), policy: RequestPolicy::OwnAuto, disk: None };
    let (on, mut asks) = Online::start(z, cfg).await?;
    for f in std::fs::read_dir(folder)?.filter_map(Result::ok).filter(|f| f.path().is_file()) {
        on.offer(&f.path(), Duration::from_secs(86400)).await?;
    }
    let (mut shown, mut waiting): (Vec<Shared>, Option<Ask>) = (vec![], None);
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if let Err(e) = on.sync().await {
                    println!("{e}");
                }
                let now: Vec<Shared> = on.files().into_iter().filter(|f| f.device != me).collect();
                if now != shown {
                    println!("Shared by others:");
                    now.iter().enumerate().for_each(|(i, f)| println!("  {}: {} ({} bytes)", i + 1, f.meta.name, f.meta.size));
                    shown = now;
                }
            }
            Some(a) = asks.recv(), if waiting.is_none() => {
                println!("{} wants {}. Send it? [y/n]", a.who, a.file);
                waiting = Some(a);
            }
            line = lines.recv() => {
                let Some(line) = line else { break };
                if let Some(a) = waiting.take() {
                    let _ = a.answer.send(line == "y");
                } else if let Some(f) = line.parse::<usize>().ok().and_then(|n| shown.get(n.wrapping_sub(1))).cloned() {
                    let on = on.clone();
                    tokio::spawn(async move {
                        match on.get(&f.device, &f.entry, &|_| {}).await {
                            Ok(p) => println!("Saved as {}", p.display()),
                            Err(e) => println!("{}: {e}", f.meta.name),
                        }
                    });
                }
            }
        }
    }
    on.stop().await;
    Ok(())
}
