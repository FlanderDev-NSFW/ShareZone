//! Try zones without accounts by hand, in three terminals:
//!
//! ```text
//! cargo run -p sharezone-accountless --example demo -- server
//! cargo run -p sharezone-accountless --example demo -- create Home Anna
//! cargo run -p sharezone-accountless --example demo -- join <link> Bob
//! ```
//!
//! Nothing is kept: a device is gone when its program ends.

use std::{io::Write, time::Duration};

use qrcode::{QrCode, render::unicode::Dense1x2};
use sharezone_accountless::{
    join::{Invite, Join, Kind, Link},
    server::{Limits, Server},
    zone::Zone,
};
use sharezone_crypto::DeviceKey;
use sharezone_proto::ZoneRole;

const SERVER: &str = "127.0.0.1:8791";
const WAIT: Duration = Duration::from_secs(600);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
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
        ["create", zone, name] => {
            let mut z = Zone::create(&format!("http://{SERVER}"), zone, name, &phrase)?;
            z.sync().await?;
            let mut invite = Invite::new(&z, Kind::Person(ZoneRole::Member), WAIT)?;
            let link = invite.link.to_string();
            println!("{}\n{link}\n", QrCode::new(&link).map_err(|e| e.to_string())?.render::<Dense1x2>().build());
            let (who, code) = invite.wait().await?;
            print!("{who} wants to join. Do they see {code}? [y/N] ");
            std::io::stdout().flush()?;
            let answer = tokio::task::spawn_blocking(|| std::io::stdin().lines().next()).await?.transpose()?;
            if answer.as_deref() != Some("y") {
                return Err("not let in".into());
            }
            invite.confirm(&mut z).await?;
            show(&z);
        }
        ["join", link, name] => {
            let mut j = Join::start(&link.parse::<Link>()?, name, WAIT).await?;
            println!("Compare: {}", j.code(&phrase).await?);
            show(&j.finish().await?);
        }
        _ => return Err("server | create <zone> <your name> | join <link> <your name>".into()),
    }
    Ok(())
}

fn show(z: &Zone) {
    println!("In “{}”:", z.log.name());
    for m in z.log.state().members.values() {
        println!("  {:?}: {}", m.role, m.devices.values().cloned().collect::<Vec<_>>().join(", "));
    }
    println!("Zone key: {}…", &z.current().expect("in the zone").0[..12]);
}
