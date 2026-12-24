//! A scriptable "second device" for testing the apps against a development server.
//!
//! `cargo run -p sharezone-core --example devsim -- <server> <state.db> <command> [args]`
//!
//! Commands:
//!   redeem <token> <user> <password>     create an account from an invite
//!   login <user> <password> <name>       sign this simulated device in
//!   devices                              list this user's devices (pending ones with link codes)
//!   signout                              revoke this device (delete the state db afterwards)
//!   account                              the account fingerprint, and members who started over
//!   confirm                              confirm all of those (DESIGN.md §5.6)
//!   approve <code-or-id-or-qr>           approve a pending device of this user
//!   create-zone <name>                   prints the zone id
//!   zones                                list zones (pending members included)
//!   invite <zone> <role>                 prints an invite token for a new account
//!   admit <zone> <username> [role]       add a user who redeemed a zone invite
//!   publish <zone> <file> [thumb]        publish a local file to one zone (thumb: a small WebP)
//!   sync                                 sync every zone
//!   list <zone>                          entries of a zone
//!   download <zone> <entry> <dir>        request a file and save it in <dir> (M4)
//!   serve <seconds>                      answer requests for files this device published
//!   policy <own_auto|always_ask|always_auto> [wifi_only]
//!
//! Transfers here are direct only (no relay): the other device must be on the same network.
//!
//! Never point this at production: it creates accounts and zones.
//! Entry names are printed only for files named `sz-test*`, so a test run against a real phone
//! never prints the names of that person's own files.

use std::{path::Path, sync::Arc, time::Duration};

use sharezone_core::{
    Conditions, Core, DetectOutcome, DetectedFile, EntryKind, PathOpener, RequestPolicy, TransferConfig, TransferPrefs, Transfers,
    events::{self, StreamEvent},
    store::now_ms,
};
use sharezone_proto::{CreateInviteReq, GlobalRole, Platform, ZoneRole};
use uuid::Uuid;

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn arg(a: &[String], i: usize, what: &str) -> Result<String, String> {
    a.get(i).cloned().ok_or_else(|| format!("missing {what}"))
}

fn shown(name: &str) -> &str {
    if name.starts_with("sz-test") { name } else { "<not a test file>" }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (server, db, cmd) = (arg(&a, 0, "server")?, arg(&a, 1, "state db")?, arg(&a, 2, "command")?);
    let c = Arc::new(Core::open(Some(Path::new(&db)), &server)?);
    let transfers = |dir: &str| Transfers::new(c.clone(), TransferConfig { relay_url: None, download_dir: dir.into() }, Arc::new(PathOpener));
    // Lets syncs swap lists directly if the server doesn't store them.
    let _swaps = transfers("/nonexistent");
    let zone = |i: usize| -> Result<Uuid, Box<dyn std::error::Error>> { Ok(Uuid::parse_str(&arg(&a, i, "zone id")?)?) };
    match cmd.as_str() {
        "redeem" => println!("user {}", c.redeem_invite(&arg(&a, 3, "token")?, &arg(&a, 4, "user")?, &arg(&a, 5, "password")?).await?),
        "login" => println!("device {} is {}", &c.device_id()[..12], c.login(&arg(&a, 3, "user")?, &arg(&a, 4, "password")?, &arg(&a, 5, "name")?, Platform::Linux).await?.as_str()),
        "devices" => {
            for d in c.own_devices().await? {
                println!("{} {:8} {:8} code {} trusted={} {}{}", &d.info.id[..12], d.info.state.as_str(), d.info.platform.as_str(), d.link_code, d.trusted, d.info.name,
                    if d.is_this_device { " (this)" } else { "" });
            }
        }
        "signout" => c.sign_out().await?,
        "account" | "confirm" => {
            println!("account {}", c.account_fingerprint().unwrap_or_default());
            for n in c.new_identities()? {
                println!("{} started over: {} (skipped {})", n.user_id, n.fingerprint, n.skipped);
                if cmd == "confirm" {
                    c.confirm_identity(&n.user_id, &n.anchor)?;
                }
            }
        }
        "approve" => {
            let want = arg(&a, 3, "code, id or QR payload")?;
            let target = if want.len() == 6 && want.chars().all(|ch| ch.is_ascii_digit()) {
                let matches: Vec<_> = c.own_devices().await?.into_iter().filter(|d| d.info.state.as_str() == "pending" && d.link_code == want).collect();
                match matches.as_slice() {
                    [one] => one.info.id.clone(),
                    [] => return Err("no pending device shows that code".into()),
                    _ => return Err("several pending devices show that code: use the QR payload".into()),
                }
            } else {
                want
            };
            c.approve_device(&target, "approved by devsim").await?;
            println!("approved");
        }
        "create-zone" => println!("{}", c.create_zone(&arg(&a, 3, "name")?).await?),
        "zones" => {
            for z in c.zones().await? {
                let pend: Vec<_> = z.pending_members.iter().map(|m| m.username.as_str()).collect();
                println!("{} {:20} epoch {} role {} members {} pending {:?}", z.id, z.settings.name, z.current_epoch, z.my_role.as_str(), z.members.len(), pend);
            }
        }
        "invite" => {
            let role = ZoneRole::parse(&arg(&a, 4, "role")?).ok_or("bad role")?;
            let r = c.api().create_invite(&CreateInviteReq { role: GlobalRole::User, zone_id: Some(zone(3)?), zone_role: Some(role), expires_in_hours: None }).await?;
            println!("{}", r.token);
        }
        "admit" => {
            let z = zone(3)?;
            let name = arg(&a, 4, "username")?;
            let info = c.api().zone(&z).await?;
            let p = info.pending_members.iter().find(|m| m.username == name).ok_or("no such pending member")?;
            let role = a.get(5).and_then(|r| ZoneRole::parse(r)).unwrap_or(p.role);
            c.add_member(&z, &p.user_id, role).await?;
            println!("admitted {name} as {}", role.as_str());
        }
        "publish" => {
            let z = zone(3)?;
            let path = arg(&a, 4, "file")?;
            let bytes = std::fs::read(&path)?;
            let name = Path::new(&path).file_name().unwrap().to_string_lossy().to_string();
            let mime = if name.ends_with(".jpg") || name.ends_with(".jpeg") { "image/jpeg" } else if name.ends_with(".png") { "image/png" } else { "application/octet-stream" };
            let f = DetectedFile {
                volume: sharezone_core::store::SHARED_VOLUME.into(),
                media_id: now_ms(),
                uri: path.clone(),
                name,
                size: bytes.len() as u64,
                mime: mime.into(),
                kind: if mime.starts_with("image/") { EntryKind::Photo } else { EntryKind::Other },
                taken_at: None,
                added_at: now_ms(),
            };
            let (DetectOutcome::New(id) | DetectOutcome::Known(id)) = c.store().record_detected(&f)?;
            if let Some(t) = a.get(5) {
                c.store().set_thumbnail(id, &std::fs::read(t)?)?;
            }
            c.store().set_hash(id, &sharezone_crypto::hash::blake3(&bytes))?;
            c.store().queue_publication(id, &z)?;
            println!("{:?}", c.sync_zone(&z).await?);
        }
        "sync" => {
            for (z, r) in c.sync_all().await? {
                println!("{z}: {r:?}");
            }
        }
        "list" => {
            let z = zone(3)?;
            c.sync_zone(&z).await?;
            for e in c.entries(&z)? {
                match (&e.meta, &e.problem) {
                    (Some(m), None) => println!("{} {:24} {:>9} B {:16} thumb {} from {}", e.entry_id, shown(&m.name), m.size, m.kind.as_str(),
                        e.thumb.as_ref().map_or(0, |t| t.len()), &e.source_device[..12]),
                    (_, p) => println!("{} problem: {:?}", e.entry_id, p),
                }
            }
        }
        "download" => {
            let (z, entry, dir) = (zone(3)?, Uuid::parse_str(&arg(&a, 4, "entry id")?)?, arg(&a, 5, "folder")?);
            c.sync_zone(&z).await?;
            let t = transfers(&dir);
            let started = std::time::Instant::now();
            let path = t.download(&z, &entry).await?;
            let size = std::fs::metadata(&path)?.len();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            println!("saved {} ({size} B) in {:.1} s", shown(&name), started.elapsed().as_secs_f64());
        }
        "serve" => {
            let secs: u64 = arg(&a, 3, "seconds")?.parse()?;
            let t = transfers("/nonexistent");
            t.go_online().await?;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(events::run(c.clone(), tx));
            for id in t.incoming_requests().await? {
                println!("open request {id}: {:?}", t.serve(&id, Conditions::default()).await);
            }
            let deadline = tokio::time::sleep(Duration::from_secs(secs));
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    _ = &mut deadline => break,
                    ev = rx.recv() => match ev {
                        Some(StreamEvent::Event(e)) => if let Some(id) = t.on_event(&e) {
                            let t = t.clone();
                            tokio::spawn(async move { println!("request {id}: {:?}", t.serve(&id, Conditions::default()).await) });
                        },
                        Some(other) => {
                            println!("events: {other:?}");
                            if matches!(other, StreamEvent::Connected { .. }) {
                                c.sync_all().await?;
                            }
                        }
                        None => break,
                    },
                }
            }
        }
        "policy" => {
            let policy = RequestPolicy::parse(&arg(&a, 3, "policy")?).ok_or("unknown policy")?;
            let t = transfers("/nonexistent");
            t.set_prefs(TransferPrefs { policy, wifi_only: a.get(4).is_some_and(|x| x == "wifi_only"), ..TransferPrefs::default() })?;
            println!("{:?}", t.prefs()?);
        }
        _ => return Err(format!("unknown command {cmd}").into()),
    }
    Ok(())
}
