//! Typed client for the REST API (DESIGN.md §6.1). Thin: no crypto or policy here, just the wire.

use std::sync::{Arc, RwLock};

use reqwest::{Method, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use sharezone_proto::*;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The server answered with an error status (`code` is the server's machine-readable code).
    #[error("{status}: {message} ({code})")]
    Http { status: u16, code: String, message: String },
    #[error("network: {0}")]
    Transport(String),
    #[error("unexpected response: {0}")]
    Decode(String),
}

impl ApiError {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// No answer from ShareZone itself: no connection, or only a proxy in front of it answers
    /// (Cloudflare reports a server that is switched off as a 5xx).
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Transport(_) | Self::Http { status: 500.., .. })
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// HTTPS client config: ring crypto and the bundled Mozilla root store.
///
/// rustls deprecates its ring provider for lacking post-quantum key exchange, but iroh (the
/// transport) also uses ring and ring is what's proven on Android; aws-lc-rs would add a second
/// C crypto library to the APK. Entry contents are end-to-end encrypted regardless; revisit when
/// moving to PQ TLS (DESIGN.md §11).
#[allow(deprecated)]
pub(crate) fn tls_config() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

#[derive(Clone)]
pub struct Api {
    base: String,
    http: reqwest::Client,
    token: Arc<RwLock<Option<String>>>,
}

impl Api {
    /// `server` is the origin, e.g. `https://sharezone.flander.dev`.
    pub fn new(server: &str) -> ApiResult<Self> {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(tls_config())
            .user_agent(concat!("sharezone-core/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        Ok(Self { base: format!("{}{API_PREFIX}", server.trim_end_matches('/')), http, token: Default::default() })
    }

    /// `wss://…/api/v1/events` (or `ws://` for a plain-HTTP test server), after `since` if given.
    pub fn events_url(&self, since: Option<i64>) -> String {
        let base = if let Some(rest) = self.base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            self.base.clone()
        };
        match since {
            Some(c) => format!("{base}/events?since={c}"),
            None => format!("{base}/events"),
        }
    }

    pub fn set_token(&self, token: Option<String>) {
        *self.token.write().unwrap() = token;
    }

    pub fn token(&self) -> Option<String> {
        self.token.read().unwrap().clone()
    }

    async fn send<T: DeserializeOwned>(&self, method: Method, path: &str, query: &[(&str, String)], body: Option<&(impl Serialize + ?Sized)>) -> ApiResult<T> {
        let mut rb = self.http.request(method, format!("{}{path}", self.base));
        if !query.is_empty() {
            rb = rb.query(query);
        }
        if let Some(t) = self.token() {
            rb = rb.bearer_auth(t);
        }
        if let Some(b) = body {
            rb = rb.json(b);
        }
        let resp = rb.send().await.map_err(|e| ApiError::Transport(e.to_string()))?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| ApiError::Transport(e.to_string()))?;
        if !status.is_success() {
            let (code, message) = match serde_json::from_slice::<sharezone_proto::ApiError>(&bytes) {
                Ok(e) => (e.code, e.error),
                Err(_) => ("http".into(), String::from_utf8_lossy(&bytes).chars().take(200).collect()),
            };
            return Err(ApiError::Http { status: status.as_u16(), code, message });
        }
        let bytes = if status == StatusCode::NO_CONTENT || bytes.is_empty() { &b"null"[..] } else { &bytes[..] };
        serde_json::from_slice(bytes).map_err(|e| ApiError::Decode(e.to_string()))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> ApiResult<T> {
        self.send(Method::GET, path, query, None::<&()>).await
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, body: &(impl Serialize + ?Sized)) -> ApiResult<T> {
        self.send(Method::POST, path, &[], Some(body)).await
    }

    async fn put<T: DeserializeOwned>(&self, path: &str, body: &(impl Serialize + ?Sized)) -> ApiResult<T> {
        self.send(Method::PUT, path, &[], Some(body)).await
    }

    async fn delete(&self, path: &str) -> ApiResult<()> {
        self.send::<serde_json::Value>(Method::DELETE, path, &[], None::<&()>).await.map(|_| ())
    }

    // ------------------------------------------------------------ health, invites, auth

    pub async fn health(&self) -> ApiResult<HealthResp> {
        self.get("/health", &[]).await
    }

    pub async fn create_invite(&self, req: &CreateInviteReq) -> ApiResult<CreateInviteResp> {
        self.post("/invites", req).await
    }

    pub async fn redeem_invite(&self, token: &str, req: &RedeemInviteReq) -> ApiResult<RedeemInviteResp> {
        self.post(&format!("/invites/{}/redeem", path_segment(token)), req).await
    }

    pub async fn login(&self, req: &LoginReq) -> ApiResult<LoginResp> {
        self.post("/auth/login", req).await
    }

    pub async fn session(&self, req: &SessionReq) -> ApiResult<SessionResp> {
        self.post("/auth/session", req).await
    }

    pub async fn logout(&self) -> ApiResult<()> {
        self.delete("/auth/session").await
    }

    pub async fn me(&self) -> ApiResult<MeResp> {
        self.get("/me", &[]).await
    }

    // ------------------------------------------------------------ admin

    pub async fn admin_users(&self) -> ApiResult<Vec<UserInfo>> {
        self.get("/admin/users", &[]).await
    }

    pub async fn admin_patch_user(&self, user: &UserId, req: &PatchUserReq) -> ApiResult<UserInfo> {
        self.send(Method::PATCH, &format!("/admin/users/{user}"), &[], Some(req)).await
    }

    // ------------------------------------------------------------ devices

    pub async fn my_devices(&self) -> ApiResult<Vec<DeviceInfo>> {
        self.get("/devices", &[]).await
    }

    pub async fn approve_device(&self, device: &str, cert: &SignedCertificate) -> ApiResult<DeviceInfo> {
        self.post(&format!("/devices/{}/approve", path_segment(device)), cert).await
    }

    pub async fn revoke_device(&self, device: &str) -> ApiResult<DeviceInfo> {
        self.post(&format!("/devices/{}/revoke", path_segment(device)), &()).await
    }

    pub async fn put_push(&self, req: &PushEndpointReq) -> ApiResult<()> {
        self.put("/devices/me/push", req).await
    }

    pub async fn delete_push(&self) -> ApiResult<()> {
        self.delete("/devices/me/push").await
    }

    pub async fn put_addr(&self, addr: &DeviceAddr) -> ApiResult<()> {
        self.put("/devices/me/addr", addr).await
    }

    pub async fn device_addr(&self, device: &str) -> ApiResult<DeviceAddr> {
        self.get(&format!("/devices/{}/addr", path_segment(device)), &[]).await
    }

    // ------------------------------------------------------------ zones

    pub async fn create_zone(&self, req: &CreateZoneReq) -> ApiResult<ZoneInfo> {
        self.post("/zones", req).await
    }

    pub async fn zones(&self) -> ApiResult<Vec<ZoneInfo>> {
        self.get("/zones", &[]).await
    }

    pub async fn zone(&self, zone: &ZoneId) -> ApiResult<ZoneInfo> {
        self.get(&format!("/zones/{zone}"), &[]).await
    }

    pub async fn delete_zone(&self, zone: &ZoneId) -> ApiResult<()> {
        self.delete(&format!("/zones/{zone}")).await
    }

    pub async fn patch_zone_settings(&self, zone: &ZoneId, patch: &ZoneSettingsPatch) -> ApiResult<ZoneInfo> {
        self.send(Method::PATCH, &format!("/zones/{zone}/settings"), &[], Some(patch)).await
    }

    pub async fn roster(&self, zone: &ZoneId, since: u64) -> ApiResult<Vec<SignedRosterOp>> {
        self.get(&format!("/zones/{zone}/roster"), &[("since", since.to_string())]).await
    }

    pub async fn append_roster(&self, zone: &ZoneId, op: &SignedRosterOp) -> ApiResult<SignedRosterOp> {
        self.post(&format!("/zones/{zone}/roster"), op).await
    }

    pub async fn zone_devices(&self, zone: &ZoneId) -> ApiResult<Vec<ZoneDevice>> {
        self.get(&format!("/zones/{zone}/devices"), &[]).await
    }

    /// All devices (any state) of users who signed the zone's roster: certificate chains for
    /// verifying the log after signers were revoked.
    pub async fn zone_signers(&self, zone: &ZoneId) -> ApiResult<Vec<DeviceInfo>> {
        self.get(&format!("/zones/{zone}/signers"), &[]).await
    }

    pub async fn put_keys(&self, zone: &ZoneId, req: &PutKeysReq) -> ApiResult<()> {
        self.put(&format!("/zones/{zone}/keys"), req).await
    }

    pub async fn my_keys(&self, zone: &ZoneId) -> ApiResult<Vec<KeyEnvelope>> {
        self.get(&format!("/zones/{zone}/keys/mine"), &[]).await
    }

    // ------------------------------------------------------------ entries

    pub async fn post_entries(&self, zone: &ZoneId, entries: Vec<NewEntry>) -> ApiResult<PostEntriesResp> {
        self.post(&format!("/zones/{zone}/entries"), &PostEntriesReq { entries }).await
    }

    pub async fn entries(&self, zone: &ZoneId, since: i64, limit: u32, thumbs: bool) -> ApiResult<EntriesPage> {
        self.get(
            &format!("/zones/{zone}/entries"),
            &[("since", since.to_string()), ("limit", limit.to_string()), ("thumbs", thumbs.to_string())],
        )
        .await
    }

    pub async fn delete_entry(&self, zone: &ZoneId, entry: &EntryId) -> ApiResult<()> {
        self.delete(&format!("/zones/{zone}/entries/{entry}")).await
    }

    /// This device has news for `devices`, which it couldn't reach. Returns those online now.
    pub async fn put_waiting(&self, zone: &ZoneId, devices: Vec<DeviceId>) -> ApiResult<Vec<DeviceId>> {
        let r: WaitingResp = self.put(&format!("/zones/{zone}/waiting"), &WaitingReq { devices }).await?;
        Ok(r.online)
    }

    // ------------------------------------------------------------ requests

    pub async fn create_request(&self, entry: &EntryId, listed: ListedAt) -> ApiResult<RequestInfo> {
        self.post("/requests", &CreateRequestReq { entry_id: *entry, listed: Some(listed) }).await
    }

    /// `role`: `Some("incoming")`, `Some("outgoing")` or both.
    pub async fn requests(&self, role: Option<&str>, active_only: bool) -> ApiResult<Vec<RequestInfo>> {
        let mut q = vec![("active", active_only.to_string())];
        if let Some(r) = role {
            q.push(("role", r.to_string()));
        }
        self.get("/requests", &q).await
    }

    pub async fn request(&self, id: &RequestId) -> ApiResult<RequestInfo> {
        self.get(&format!("/requests/{id}"), &[]).await
    }

    pub async fn ack_request(&self, id: &RequestId) -> ApiResult<RequestInfo> {
        self.post(&format!("/requests/{id}/ack"), &()).await
    }

    pub async fn decide_request(&self, id: &RequestId, accept: bool) -> ApiResult<RequestInfo> {
        self.post(&format!("/requests/{id}/decision"), &DecisionReq { accept }).await
    }

    pub async fn request_status(&self, id: &RequestId, status: RequestStatus, detail: Option<String>) -> ApiResult<RequestInfo> {
        self.post(&format!("/requests/{id}/status"), &StatusReq { status, detail }).await
    }
}

/// Invite tokens and device ids are base64url / hex, but never trust input inside a URL path.
fn path_segment(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect()
}
