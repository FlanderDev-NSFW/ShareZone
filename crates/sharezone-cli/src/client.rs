//! The way to the zones for commands and the terminal UI: through the service if it runs (or
//! whichever program has them open), otherwise by opening them here.

use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::RwLock;
use tokio::time::Instant;

use crate::node::{self, Node};
use crate::paths::Paths;
use crate::wire::{Greeting, Request, State, VERSION};

/// Another command may be at work; they usually don't take long.
const PATIENCE: Duration = Duration::from_secs(20);
const GREETING: Duration = Duration::from_secs(5);
/// How long to look for news when the zones were just opened.
const NEWS: Duration = Duration::from_secs(8);

enum Way {
    Here(Arc<Node>),
    Socket,
}

pub struct Client {
    paths: Paths,
    /// Goes on watching the folders while it's open (the terminal UI).
    works: bool,
    way: RwLock<Option<Way>>,
}

impl Client {
    pub async fn open(paths: &Paths, works: bool) -> Result<Client> {
        let c = Client { paths: paths.clone(), works, way: RwLock::new(None) };
        c.reopen().await?;
        Ok(c)
    }

    async fn reopen(&self) -> Result<()> {
        let mut way = self.way.write().await;
        if let Some(Way::Here(_)) = *way {
            return Ok(());
        }
        let start = Instant::now();
        loop {
            if greeted(&self.paths).await?.is_some() {
                *way = Some(Way::Socket);
                return Ok(());
            }
            if let Some(lock) = node::lock(&self.paths)? {
                let node = Node::open(&self.paths, lock, false).await?;
                if self.works {
                    node.work();
                }
                *way = Some(Way::Here(node));
                return Ok(());
            }
            if start.elapsed() > PATIENCE {
                bail!("Another sharezone-cli has the zones open, but doesn't answer. Is one still running? (sharezone-cli service restart, if it's the service)");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Whether this program has the zones open itself: what it started ends with it.
    pub async fn here(&self) -> bool {
        matches!(*self.way.read().await, Some(Way::Here(_)))
    }

    /// For a command that opened the zones just now.
    pub async fn look_for_news(&self) {
        if self.here().await {
            let _ = tokio::time::timeout(NEWS, self.ask(Request::News)).await;
        }
    }

    pub async fn call<T: DeserializeOwned>(&self, r: Request) -> Result<T> {
        serde_json::from_value(self.ask(r).await?).map_err(|_| other_version("another version"))
    }

    pub async fn state(&self) -> Result<State> {
        self.call(Request::State).await
    }

    pub async fn ask(&self, r: Request) -> Result<Value> {
        let mut tried = false;
        loop {
            let here = match &*self.way.read().await {
                Some(Way::Here(n)) => Some(n.clone()),
                _ => None,
            };
            if let Some(n) = here {
                return n.handle(r).await.map_err(anyhow::Error::msg);
            }
            match greeted(&self.paths).await? {
                Some(conn) => return exchange(conn, &r).await,
                None if tried => bail!("The service has just ended. Try again."),
                // It ended since; from now on it's done here.
                None => self.reopen().await?,
            }
            tried = true;
        }
    }

    /// Do something with the service: it can only open the zones once this program lets go of them.
    /// `starts`: wait until it answers.
    pub async fn hand_over<T: Send + 'static>(&self, starts: bool, f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
        let mut way = self.way.write().await;
        if let Some(Way::Here(n)) = way.take() {
            n.close().await;
        }
        let r = tokio::task::spawn_blocking(f).await?;
        for _ in 0..50 {
            if !starts || self.paths.test || r.is_err() || matches!(greeted(&self.paths).await, Ok(Some(_))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        r
    }

    /// Let go of the zones, so that the service can open them.
    pub async fn close(&self) {
        if let Some(Way::Here(n)) = self.way.write().await.take() {
            n.close().await;
        }
    }
}

fn other_version(theirs: &str) -> anyhow::Error {
    anyhow!("The service that runs is {theirs}, and this program is {VERSION}. Restart it: sharezone-cli service restart")
}

/// Connect to whoever has the zones open. `None`: nobody.
async fn greeted(paths: &Paths) -> Result<Option<BufReader<UnixStream>>> {
    let conn = match UnixStream::connect(paths.socket()).await {
        Ok(c) => c,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => return Ok(None),
        Err(e) => return Err(e).context("reaching the service"),
    };
    let mut conn = BufReader::new(conn);
    let mut line = String::new();
    match tokio::time::timeout(GREETING, conn.read_line(&mut line)).await {
        // It's just ending.
        Ok(Ok(0) | Err(_)) => return Ok(None),
        Ok(Ok(_)) => {}
        Err(_) => bail!("The service doesn't answer. Restart it: sharezone-cli service restart"),
    }
    match serde_json::from_str::<Greeting>(&line) {
        Ok(g) if g.sharezone_cli == VERSION => Ok(Some(conn)),
        Ok(g) => Err(other_version(&crate::text::clean(&g.sharezone_cli))),
        Err(_) => Err(other_version("another version")),
    }
}

async fn exchange(mut conn: BufReader<UnixStream>, r: &Request) -> Result<Value> {
    let gone = "The service ended meanwhile. Try again.";
    conn.write_all(format!("{}\n", serde_json::to_string(r).context("a name isn't valid text")?).as_bytes()).await.context(gone)?;
    let mut line = String::new();
    if conn.read_line(&mut line).await.context(gone)? == 0 {
        bail!(gone);
    }
    let r: std::result::Result<Value, String> = serde_json::from_str(&line).map_err(|_| other_version("another version"))?;
    r.map_err(anyhow::Error::msg)
}
