//! ShareZone server: blind mailboxes, through which the devices of a zone leave each other sealed
//! messages (docs/ACCOUNTLESS.md §3). It has no accounts and no database, and knows neither
//! people, devices nor zones. Files never pass through here: devices send them directly or
//! through the iroh relay, a separate process.

pub mod limits;
pub mod mailbox;

use std::{net::SocketAddr, sync::Arc};

use anyhow::Context;
use axum::{
    Json, Router,
    http::{HeaderMap, HeaderName, StatusCode, Uri, header::AUTHORIZATION},
    middleware::from_fn_with_state,
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use sharezone_proto::mailbox::PREFIX;
use tokio::net::TcpListener;

use crate::{limits::Limiter, mailbox::{Limits, Server}};

#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    /// If there are any, only who has one of them can use this server. They are part of the
    /// address that zones are made with (`https://example.org/<code>`), so links carry them along.
    pub access: Access,
    pub limits: Limits,
    /// What one network address may leave here, see [`Limiter`].
    pub ip_bytes: usize,
    /// The header in which the proxy in front says whom a request comes from. Without one it's
    /// whoever connects.
    pub client_ip: Option<HeaderName>,
}

#[derive(Clone, Default)]
pub struct Access(pub Vec<String>);

impl Access {
    /// Whether these are the headers of someone who may use the relay, too.
    fn may_relay(&self, headers: &HeaderMap) -> bool {
        let code = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "));
        self.0.is_empty() || self.0.iter().any(|c| Some(c.as_str()) == code)
    }
}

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
        let access: Access = env("SZ_ACCESS_CODE").unwrap_or_default().parse().context("SZ_ACCESS_CODE")?;
        // Who has a code is trusted that far.
        let usual = if access.0.is_empty() { limits.total_bytes / 8 } else { 0 };
        Ok(Config {
            ip_bytes: env("SZ_IP_MB").map(|mb| mb.parse::<usize>().context("SZ_IP_MB")).transpose()?.map_or(usual, |mb| mb << 20),
            client_ip: env("SZ_CLIENT_IP").map(|h| h.parse().context("SZ_CLIENT_IP")).transpose()?,
            bind: env("SZ_BIND").unwrap_or_else(|| "0.0.0.0:8080".into()).parse().context("SZ_BIND")?,
            access,
            limits,
        })
    }
}

pub fn app(access: &Access, mailboxes: &Server, limiter: Arc<Limiter>) -> Router {
    let closed = !access.0.is_empty();
    let relay = access.clone();
    // Nothing here logs requests: which mailboxes belong together is nobody's business.
    let mut app = Router::new().route("/health", get(async || Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))));
    if closed {
        for c in &access.0 {
            app = app.nest(&format!("/{c}{PREFIX}"), mailboxes.router());
        }
    } else {
        app = app.nest(PREFIX, mailboxes.router());
    }
    // The proxy asks this before it lets someone through to the relay.
    app.route("/relay-allowed", get(async move |h: HeaderMap| if relay.may_relay(&h) { StatusCode::NO_CONTENT } else { StatusCode::FORBIDDEN }))
        .fallback(async move |uri: Uri| nothing_here(uri.path(), closed))
        .layer(from_fn_with_state(limiter, limits::check))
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
    let limiter = Limiter::new(cfg.ip_bytes, cfg.client_ip.as_ref().map(|h| h.to_string()));
    let app = app(&cfg.access, &Server::new(cfg.limits.clone()), limiter);
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}
