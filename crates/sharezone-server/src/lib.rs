//! ShareZone server: accounts, devices, zones, encrypted listings, transfer requests,
//! Web Push wake-ups and a WebSocket event stream. File bytes never pass through here
//! (transfers use iroh; the iroh relay is a separate process).

pub mod auth;
pub mod db;
pub mod error;
pub mod events;
pub mod mailbox;
pub mod presence;
pub mod push;
pub mod routes;
pub mod util;

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::Router;
use sharezone_proto::{API_PREFIX, GlobalRole};
use tokio::net::TcpListener;

use crate::{db::Db, events::Hub, presence::Presence};

#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    pub db_path: PathBuf,
    /// Prefix rewrites applied to push endpoint URLs before posting, e.g.
    /// `https://push.flander.dev` -> `http://ntfy:80` (post over the Docker network, not Cloudflare).
    pub push_rewrites: Vec<(String, String)>,
    /// How long a source device has to acknowledge a request before it counts as offline.
    pub ack_timeout: Duration,
    /// Where to write the first-run setup invite token (in addition to the log).
    pub setup_invite_file: Option<PathBuf>,
    /// `false`: only pass on what concerns files (DESIGN.md §14). Lists stay on the devices,
    /// requests and addresses in memory, and lists stored earlier are erased at the start.
    pub store_lists: bool,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let push_rewrites = env("SZ_PUSH_REWRITE")
            .map(|s| {
                s.split(',')
                    .filter_map(|pair| pair.split_once('=').map(|(a, b)| (a.trim().to_string(), b.trim().to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let store_lists = match env("SZ_LISTS").as_deref() {
            None | Some("server") => true,
            Some("devices") => false,
            Some(other) => anyhow::bail!("SZ_LISTS must be 'server' or 'devices', not {other:?}"),
        };
        Ok(Config {
            store_lists,
            bind: env("SZ_BIND").unwrap_or_else(|| "0.0.0.0:8080".into()).parse()?,
            db_path: env("SZ_DB").unwrap_or_else(|| "/data/sharezone.db".into()).into(),
            push_rewrites,
            ack_timeout: Duration::from_millis(env("SZ_ACK_TIMEOUT_MS").map(|v| v.parse()).transpose()?.unwrap_or(15_000)),
            setup_invite_file: env("SZ_SETUP_INVITE_FILE").map(PathBuf::from),
        })
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub hub: Hub,
    pub cfg: Arc<Config>,
    pub http: reqwest::Client,
    /// username -> (failures, window start ms) for login throttling.
    pub login_failures: Arc<Mutex<HashMap<String, (u32, i64)>>>,
    pub presence: Presence,
    /// For zones without accounts (docs/ACCOUNTLESS.md).
    pub mailbox: mailbox::Server,
}

impl AppState {
    pub fn new(cfg: Config) -> anyhow::Result<Self> {
        let db = Db::open(&cfg.db_path, cfg.store_lists)?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("sharezone-server/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(AppState { db, hub: Hub::new(), cfg: Arc::new(cfg), http, login_failures: Default::default(), presence: Presence::default(), mailbox: mailbox::Server::new(Default::default()) })
    }
}

pub fn app(state: AppState) -> Router {
    let mailbox = state.mailbox.router();
    Router::new()
        .nest(API_PREFIX, routes::router())
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024))
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
        // Not traced: which mailboxes belong together is nobody's business.
        .nest(mailbox::PREFIX, mailbox)
}

/// Create a one-time admin invite if the server has no users yet. Returns the token if created.
pub async fn bootstrap(state: &AppState) -> anyhow::Result<Option<String>> {
    let token = util::random_token();
    let hash = util::sha256_hex(token.as_bytes());
    let created = state
        .db
        .call(move |c| {
            let users: i64 = c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
            if users > 0 {
                return Ok(false);
            }
            let now = util::now_ms();
            // Replace any earlier unused setup invite so only the newest token works.
            c.execute("DELETE FROM invites WHERE created_by IS NULL AND used_by IS NULL", [])?;
            c.execute(
                "INSERT INTO invites(token_hash, created_by, role, created_at, expires_at) VALUES (?1, NULL, ?2, ?3, ?4)",
                rusqlite::params![hash, GlobalRole::Admin.as_str(), now, now + 7 * 24 * 3600 * 1000],
            )?;
            Ok(true)
        })
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if !created {
        return Ok(None);
    }
    tracing::warn!("no users yet: one-time ADMIN SETUP INVITE (valid 7 days): {token}");
    if let Some(path) = &state.cfg.setup_invite_file
        && let Err(e) = std::fs::write(path, format!("{token}\n"))
    {
        tracing::warn!("could not write setup invite to {}: {e}", path.display());
    }
    Ok(Some(token))
}

/// Bind, bootstrap, start background tasks and serve until the process ends.
pub async fn run(cfg: Config) -> anyhow::Result<()> {
    let listener = TcpListener::bind(cfg.bind).await?;
    let state = AppState::new(cfg)?;
    serve(state, listener).await
}

pub async fn serve(state: AppState, listener: TcpListener) -> anyhow::Result<()> {
    bootstrap(&state).await?;
    tokio::spawn(routes::janitor(state.clone()));
    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(listener, app(state)).await?;
    Ok(())
}
