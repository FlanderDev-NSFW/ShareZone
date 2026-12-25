//! Hearing of news at once: a WebSocket on which the server says that something was put into one
//! of the zone's mailboxes. What it is, the device then reads as usual, so nothing depends on
//! this; without it, news comes with the next [`Online::sync`]. One connection per zone: the
//! server isn't told that two zones belong to the same device.

use std::{
    collections::BTreeSet,
    sync::{Arc, Weak},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use iroh::Watcher;
use sharezone_proto::mailbox::{NEWS, Named, PREFIX, WATCHING};
use tokio::{net::TcpStream, task::JoinHandle, time::Instant};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config, tungstenite::Message};

use crate::{
    Error,
    mailbox::Mailbox,
    transfer::Online,
};

/// The server pings every 30 s; silence for this long means the connection is dead.
const SILENCE: Duration = Duration::from_secs(75);
const STEP: Duration = Duration::from_secs(20);
const MAX_PAUSE: Duration = Duration::from_secs(60);
/// Look anyway from time to time.
const ANYWAY: Duration = Duration::from_secs(300);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Stays connected until it's dropped.
pub struct Live(JoinHandle<()>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Online {
    /// Stay up to date as long as the result is kept, e.g. while the app is visible. Waits for
    /// changes with [`Online::changes`].
    pub fn live(self: &Arc<Self>) -> Live {
        Live(tokio::spawn(stay(Arc::downgrade(self))))
    }
}

/// One mailbox of its own, for whoever waits for something in it.
pub(crate) struct Bell(Socket);

impl Bell {
    pub async fn hang(mailbox: &Mailbox) -> Result<Bell, String> {
        let mut ws = dial(mailbox.server()).await?;
        ws.send(Message::text(serde_json::to_string(&[mailbox.watch()]).expect("plain data"))).await.map_err(|e| e.to_string())?;
        while hear(&mut ws).await? != WATCHING {}
        Ok(Bell(ws))
    }

    /// Can be dropped and called again.
    pub async fn ring(&mut self) -> Result<(), String> {
        while hear(&mut self.0).await? != NEWS {}
        Ok(())
    }
}

/// `at`: the server's address, [`PREFIX`] included.
async fn dial(at: &str) -> Result<Socket, String> {
    let url = format!("{at}/live").replacen("http", "ws", 1);
    let tls = Connector::Rustls(Arc::new(sharezone_core::tls_config()));
    let connecting = connect_async_tls_with_config(url, None, false, Some(tls));
    Ok(tokio::time::timeout(STEP, connecting).await.map_err(|_| "connecting takes too long")?.map_err(|e| e.to_string())?.0)
}

async fn stay(on: Weak<Online>) {
    let mut pause = Duration::from_secs(1);
    while on.strong_count() > 0 {
        let started = Instant::now();
        if let Err(e) = connected(&on).await {
            tracing::debug!("live updates: {e}");
            if let Some(on) = on.upgrade() {
                on.trouble(Some(e));
            }
        }
        if started.elapsed() > MAX_PAUSE {
            pause = Duration::from_secs(1);
        }
        // Not everyone at the same moment after the server was away.
        tokio::time::sleep(pause.mul_f64(0.5 + rand::random::<f64>())).await;
        pause = (pause * 2).min(MAX_PAUSE);
    }
}

/// `Ok` only once the zone isn't in use any more.
async fn connected(on: &Weak<Online>) -> Result<(), String> {
    let Some(this) = on.upgrade() else { return Ok(()) };
    let at = format!("{}{PREFIX}", this.server().await);
    let mut addr = this.endpoint().watch_addr();
    drop(this);
    let mut ws = dial(&at).await?;
    let mut watched = BTreeSet::new();
    // What the server named since the last look.
    let mut named = None;
    loop {
        {
            let Some(this) = on.upgrade() else { return Ok(()) };
            // After every new zone key there's another mailbox. First watch, then read: this way
            // nothing falls in between.
            loop {
                let (addresses, watch) = this.watch().await;
                if addresses != watched {
                    ws.send(Message::text(serde_json::to_string(&watch).expect("plain data"))).await.map_err(|e| e.to_string())?;
                    until(&mut ws, WATCHING, &mut named).await?;
                    this.named(named.take(), true).await;
                    watched = addresses;
                }
                match this.sync().await {
                    // A new connection wouldn't help.
                    Ok(()) | Err(Error::Full | Error::Outdated) => {}
                    Err(e) => return Err(e.to_string()),
                }
                if this.watch().await.0 == watched {
                    break;
                }
            }
        }
        let anyway = tokio::time::sleep(ANYWAY);
        let mut everything = false;
        tokio::select! {
            r = until(&mut ws, NEWS, &mut named) => r?,
            // Another network: the others have to know.
            r = addr.updated() => { r.map_err(|e| e.to_string())?; }
            _ = anyway => everything = true,
        }
        // News rarely comes alone. And if something is missing that several could add, whoever
        // comes first does it.
        tokio::time::sleep(Duration::from_millis(50 + rand::random::<u64>() % 350)).await;
        while let Ok(r) = tokio::time::timeout(Duration::ZERO, until(&mut ws, NEWS, &mut named)).await {
            r?;
        }
        if let Some(this) = on.upgrade() {
            let new = named.take().unwrap_or_default();
            this.named((!everything).then_some(new), false).await;
        }
    }
}

/// Waits for `what`, and collects the names that come before it.
async fn until(ws: &mut Socket, what: &str, named: &mut Option<BTreeSet<String>>) -> Result<(), String> {
    loop {
        let m = hear(ws).await?;
        if m == what {
            return Ok(());
        }
        if let Ok(n) = serde_json::from_str::<Named>(&m) {
            named.get_or_insert_default().extend(n.addresses);
        }
    }
}

async fn hear(ws: &mut Socket) -> Result<String, String> {
    loop {
        match tokio::time::timeout(SILENCE, ws.next()).await {
            Err(_) => return Err("no sign of life from the server".into()),
            Ok(None | Some(Ok(Message::Close(_)))) => return Err("closed by the server".into()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(Message::Text(t)))) => return Ok(t.to_string()),
            // Pings are answered while reading.
            Ok(Some(Ok(_))) => {}
        }
    }
}
