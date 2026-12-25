//! ShareZone server: blind mailboxes, through which the devices of a zone leave each other sealed
//! messages (docs/ACCOUNTLESS.md §3). It has no accounts and no database, and knows neither
//! people, devices nor zones. Files never pass through here: devices send them directly or
//! through the iroh relay, a separate process.

pub mod mailbox;

use std::net::SocketAddr;

use anyhow::Context;
use axum::{
    Json, Router,
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use sharezone_proto::mailbox::PREFIX;
use tokio::net::TcpListener;

use crate::mailbox::{Limits, Server};

#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    /// If there are any, only who has one of them can use this server. They are part of the
    /// address that zones are made with (`https://example.org/<code>`), so links carry them along.
    pub access: Access,
    pub limits: Limits,
}

#[derive(Clone, Default)]
pub struct Access(pub Vec<String>);

/// Not for the log.
impl std::fmt::Debug for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} code(s)", self.0.len())
    }
}

impl std::str::FromStr for Access {
    type Err = anyhow::Error;

    /// Separated by commas: a new one can be added before an old one goes.
    fn from_str(s: &str) -> anyhow::Result<Access> {
        let codes: Vec<String> = s.split(',').map(str::trim).filter(|c| !c.is_empty()).map(String::from).collect();
        for c in &codes {
            let ok = (12..=64).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            anyhow::ensure!(ok, "an access code needs 12 to 64 letters, digits, - or _");
        }
        Ok(Access(codes))
    }
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let mut limits = Limits::default();
        if let Some(mb) = env("SZ_MEMORY_MB") {
            limits.total_bytes = mb.parse::<usize>().context("SZ_MEMORY_MB")? << 20;
        }
        Ok(Config {
            bind: env("SZ_BIND").unwrap_or_else(|| "0.0.0.0:8080".into()).parse().context("SZ_BIND")?,
            access: env("SZ_ACCESS_CODE").unwrap_or_default().parse().context("SZ_ACCESS_CODE")?,
            limits,
        })
    }
}

pub fn app(access: &Access, mailboxes: &Server) -> Router {
    let closed = !access.0.is_empty();
    // Nothing here logs requests: which mailboxes belong together is nobody's business.
    let mut app = Router::new().route("/health", get(async || Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))));
    if closed {
        for c in &access.0 {
            app = app.nest(&format!("/{c}{PREFIX}"), mailboxes.router());
        }
    } else {
        app = app.nest(PREFIX, mailboxes.router());
    }
    app.fallback(async move |uri: Uri| nothing_here(uri.path(), closed))
}

fn nothing_here(path: &str, closed: bool) -> Response {
    // Apps before 0.7 show the message.
    if path.starts_with("/api/v1/") {
        let message = "This server works without accounts now. Please update ShareZone.";
        return (StatusCode::GONE, Json(json!({ "code": "gone", "message": message }))).into_response();
    }
    if closed && path.contains(PREFIX) { StatusCode::FORBIDDEN } else { StatusCode::NOT_FOUND }.into_response()
}

/// Serve until the process ends.
pub async fn run(cfg: Config) -> anyhow::Result<()> {
    serve(&cfg, TcpListener::bind(cfg.bind).await?).await
}

pub async fn serve(cfg: &Config, listener: TcpListener) -> anyhow::Result<()> {
    tracing::info!("listening on {}", listener.local_addr()?);
    if cfg.access.0.is_empty() {
        tracing::info!("no SZ_ACCESS_CODE: whoever knows the address can use this server for their zones");
    }
    axum::serve(listener, app(&cfg.access, &Server::new(cfg.limits.clone()))).await?;
    Ok(())
}
