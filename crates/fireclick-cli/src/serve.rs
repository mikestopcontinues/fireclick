use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as BASE64_URL};
use clap::Args;
use fc_core::db::{DbConn as Connection, DbError, OptionalRowExt as _};
use fc_core::fc_params as params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower_http::limit::RequestBodyLimitLayer;

use crate::backend::{ExecutionContext, SpaceOpRequest, descriptor_for_runtime, execute_local_op};
use crate::mcp::dispatch_consumer_mcp_payload;
use crate::ops::CallerOrigin;
use crate::registry::{AccessProfile, authorize_op};
use crate::runtime::{AppRuntime, CliError, resolve_effective_cwd};

const ACCESS_TOKEN_TTL_SECS: i64 = 86_400 * 7; // 7 days (refreshable up to 90 days)
const REFRESH_TOKEN_TTL_SECS: i64 = 86_400 * 90;
const AUTH_CODE_TTL_SECS: i64 = 180;
const PENDING_FLOW_TTL_SECS: i64 = 600;
const MAX_DYNAMIC_CLIENTS: usize = 128;
const MAX_TOTAL_OAUTH_CLIENTS: usize = 256;
const MAX_PENDING_OAUTH_FLOWS: usize = 1_024;
const OAUTH_MAX_RATE_LIMIT_KEYS: usize = 1_024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CONCURRENT_REQUESTS: usize = 64;
const OAUTH_REGISTER_BURST: f64 = 20.0;
const OAUTH_REGISTER_REFILL_PER_SEC: f64 = 10.0 / 60.0; // 10 req/min
const OAUTH_AUTHORIZE_BURST: f64 = 30.0;
const OAUTH_AUTHORIZE_REFILL_PER_SEC: f64 = 20.0 / 60.0; // 20 req/min
const OAUTH_TOKEN_BURST: f64 = 60.0;
const OAUTH_TOKEN_REFILL_PER_SEC: f64 = 30.0 / 60.0; // 30 req/min
const MAX_OIDC_RESPONSE_BYTES: usize = 1024 * 1024;

struct TokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last_refill: std::time::Instant,
}

impl TokenBucket {
    fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            tokens: capacity,
            capacity,
            refill_per_sec,
            last_refill: std::time::Instant::now(),
        }
    }

    fn try_take(&mut self) -> Result<(), u64> {
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            let needed = (1.0 - self.tokens).max(0.0);
            let wait_secs = (needed / self.refill_per_sec).ceil();
            Err(if wait_secs.is_finite() && wait_secs >= 1.0 {
                let s = format!("{wait_secs:.0}");
                s.parse::<u64>().unwrap_or(1)
            } else {
                1
            })
        }
    }
}

struct KeyedRateLimiter {
    buckets: HashMap<String, (TokenBucket, u64)>,
    max_keys: usize,
    capacity: f64,
    refill_per_sec: f64,
    seq: u64,
}

impl KeyedRateLimiter {
    fn new(max_keys: usize, capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            buckets: HashMap::new(),
            max_keys,
            capacity,
            refill_per_sec,
            seq: 0,
        }
    }

    fn try_take(&mut self, key: &str) -> Result<(), u64> {
        self.seq = self.seq.saturating_add(1);
        let seq = self.seq;
        if let Some((bucket, last_used)) = self.buckets.get_mut(key) {
            *last_used = seq;
            return bucket.try_take();
        }
        if self.buckets.len() >= self.max_keys
            && let Some(evict_key) = self
                .buckets
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
        {
            self.buckets.remove(&evict_key);
        }
        let mut bucket = TokenBucket::new(self.capacity, self.refill_per_sec);
        let res = bucket.try_take();
        self.buckets.insert(key.to_string(), (bucket, seq));
        res
    }
}

struct OptionalPeerAddr(Option<SocketAddr>);

impl<S> axum::extract::FromRequestParts<S> for OptionalPeerAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        std::future::ready(Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0),
        )))
    }
}

fn parse_xff_ip(raw: &str) -> Option<std::net::IpAddr> {
    if let Ok(ip) = raw.parse::<std::net::IpAddr>() {
        return Some(ip);
    }
    if let Ok(sock) = raw.parse::<SocketAddr>() {
        return Some(sock.ip());
    }
    None
}

fn extract_caller_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    let peer_ip = peer.map(|a| a.ip());
    // Trust forwarding headers ONLY when the direct TCP peer is loopback (e.g. local Caddy/cloudflared).
    if peer_ip.is_some_and(|ip| ip.is_loopback()) {
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            // Walk from the RIGHTMOST proxy-appended entry only, skipping trusted loopback proxy
            // hops and stopping immediately at any unparseable entry so a malformed rightmost
            // entry can never fall back left onto a client-spoofed address.
            for entry in xff
                .split(',')
                .rev()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                match parse_xff_ip(entry) {
                    Some(ip) if ip.is_loopback() => {}
                    Some(ip) => return ip.to_string(),
                    None => break,
                }
            }
        }
        if let Some(real_ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(parse_xff_ip)
        {
            return real_ip.to_string();
        }
    }
    peer_ip.map_or_else(|| "direct".to_string(), |ip| ip.to_string())
}

fn rate_limit_exceeded_response(retry_after: u64) -> Response {
    let mut resp = oauth_error(
        StatusCode::TOO_MANY_REQUESTS,
        "slow_down",
        "OAuth endpoint rate limit exceeded; retry shortly",
    );
    if let Ok(hv) = HeaderValue::from_str(&retry_after.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, hv);
    }
    resp
}

enum OAuthInsertError {
    CapacityFull,
    #[allow(dead_code)]
    Db(DbError),
}

impl From<DbError> for OAuthInsertError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

#[derive(Debug, Clone, Args)]
pub struct ServeArgs {
    /// Socket address to listen on (keep loopback `127.0.0.1:<port>` behind reverse proxies).
    #[arg(long, default_value = "127.0.0.1:8789", env = "FIRECLICK_SERVE_BIND")]
    pub bind: String,

    /// Externally reachable HTTPS base URL (e.g. `https://memory.example.com`).
    #[arg(long, env = "FIRECLICK_PUBLIC_URL")]
    pub public_url: Option<String>,

    /// Upstream OpenID Connect issuer URL (e.g. Authelia `https://auth.example.com`).
    #[arg(long, env = "FIRECLICK_OIDC_ISSUER")]
    pub oidc_issuer: Option<String>,

    /// Upstream OIDC client ID registered for this memory server.
    #[arg(long, env = "FIRECLICK_OIDC_CLIENT_ID")]
    pub oidc_client_id: Option<String>,

    /// Environment variable holding the upstream OIDC client secret.
    #[arg(long, default_value = "FIRECLICK_OIDC_CLIENT_SECRET")]
    pub oidc_client_secret_env: String,

    /// Path to a `0600` file holding the upstream OIDC client secret (preferred over env on servers).
    #[arg(long, env = "FIRECLICK_OIDC_CLIENT_SECRET_FILE")]
    pub oidc_client_secret_file: Option<PathBuf>,

    /// Require the authenticated OIDC user to belong to this group (e.g. `admins`).
    #[arg(long, env = "FIRECLICK_OIDC_REQUIRED_GROUP")]
    pub oidc_required_group: Option<String>,

    /// Optional explicit OIDC username / `sub` allowlist pin.
    #[arg(long, env = "FIRECLICK_OIDC_ALLOWED_SUB")]
    pub oidc_allowed_sub: Option<String>,

    /// Environment variable holding an optional static admin bearer token.
    #[arg(long, default_value = "FIRECLICK_SERVE_BEARER_TOKEN")]
    pub bearer_token_env: String,

    /// Path to a `0600` file holding an optional static admin bearer token.
    #[arg(long, env = "FIRECLICK_SERVE_BEARER_TOKEN_FILE")]
    pub bearer_token_file: Option<PathBuf>,

    /// Optional pre-provisioned confidential OAuth client ID (for clients like Gemini manual OAuth entry).
    #[arg(long, env = "FIRECLICK_OAUTH_CLIENT_ID")]
    pub oauth_client_id: Option<String>,

    /// Environment variable holding the pre-provisioned OAuth client secret.
    #[arg(long, default_value = "FIRECLICK_OAUTH_CLIENT_SECRET")]
    pub oauth_client_secret_env: String,

    /// Path to a `0600` file holding the pre-provisioned OAuth client secret.
    #[arg(long, env = "FIRECLICK_OAUTH_CLIENT_SECRET_FILE")]
    pub oauth_client_secret_file: Option<PathBuf>,

    /// Optional pre-provisioned confidential OAuth client ID authorized for `/v1/space` loopback CLI access.
    #[arg(long, env = "FIRECLICK_SPACE_OAUTH_CLIENT_ID")]
    pub space_oauth_client_id: Option<String>,

    /// Environment variable holding the pre-provisioned Space OAuth client secret.
    #[arg(long, default_value = "FIRECLICK_SPACE_OAUTH_CLIENT_SECRET")]
    pub space_oauth_client_secret_env: String,

    /// Path to a `0600` file holding the pre-provisioned Space OAuth client secret.
    #[arg(long, env = "FIRECLICK_SPACE_OAUTH_CLIENT_SECRET_FILE")]
    pub space_oauth_client_secret_file: Option<PathBuf>,

    /// Environment variable holding an optional RFC 7591 enrollment token authorizing `space` scope during DCR.
    #[arg(long, default_value = "FIRECLICK_SPACE_ENROLLMENT_TOKEN")]
    pub space_enrollment_token_env: String,

    /// Path to a `0600` file holding an optional RFC 7591 enrollment token authorizing `space` scope during DCR.
    #[arg(long, env = "FIRECLICK_SPACE_ENROLLMENT_TOKEN_FILE")]
    pub space_enrollment_token_file: Option<PathBuf>,

    /// Additional allowed OAuth redirect URI or HTTPS prefix (Gemini callbacks are enabled by default).
    #[arg(long = "allow-redirect-uri")]
    pub allow_redirect_uris: Vec<String>,

    /// Enable Markdown document tools (`fc_search` target `docs`, `fc_docs_read`, `docs_inbox`).
    #[arg(long, default_value_t = true)]
    pub enable_docs: bool,

    /// Run a non-destructive Markdown document index pass on startup before accepting requests.
    #[arg(long)]
    pub index_on_start: bool,

    /// Explicitly permit unauthenticated loopback testing (refused on non-loopback binds).
    #[arg(long)]
    pub insecure_no_auth: bool,
}

#[derive(Debug, Clone)]
pub struct OidcUpstreamConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub required_group: Option<String>,
    pub allowed_sub: Option<String>,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
}

#[derive(Debug, Clone)]
struct RemoteSessionState {
    #[cfg_attr(not(test), allow(dead_code))]
    created_at: i64,
    last_active_at: i64,
    owner_token_hash: String,
    l0_brief_sent: bool,
}

#[derive(Clone)]
pub struct ServerState {
    runtime: Arc<Mutex<AppRuntime>>,
    oauth: Arc<Mutex<OAuthStore>>,
    mcp_sessions: Arc<Mutex<HashMap<String, RemoteSessionState>>>,
    request_semaphore: Arc<tokio::sync::Semaphore>,
    oauth_register_limiter: Arc<Mutex<KeyedRateLimiter>>,
    oauth_authorize_limiter: Arc<Mutex<KeyedRateLimiter>>,
    oauth_token_limiter: Arc<Mutex<KeyedRateLimiter>>,
    public_base_url: String,
    oidc: Option<OidcUpstreamConfig>,
    static_bearer_sha256: Option<String>,
    space_enrollment_sha256: Option<String>,
    allowed_redirect_uris: Vec<String>,
    insecure_no_auth: bool,
}

impl ServerState {
    fn check_register_rate_limit(&self, key: &str) -> Result<(), Response> {
        self.oauth_register_limiter
            .lock()
            .map_or(Ok(()), |mut lim| lim.try_take(key))
            .map_err(rate_limit_exceeded_response)
    }

    fn check_authorize_rate_limit(&self, key: &str) -> Result<(), Response> {
        self.oauth_authorize_limiter
            .lock()
            .map_or(Ok(()), |mut lim| lim.try_take(key))
            .map_err(rate_limit_exceeded_response)
    }

    fn check_token_rate_limit(&self, key: &str) -> Result<(), Response> {
        self.oauth_token_limiter
            .lock()
            .map_or(Ok(()), |mut lim| lim.try_take(key))
            .map_err(rate_limit_exceeded_response)
    }
}

struct OAuthStore {
    conn: Connection,
}

#[derive(Debug, Clone)]
struct PendingFlowRow {
    client_id: String,
    redirect_uri: String,
    client_state: String,
    client_code_challenge: String,
    upstream_code_verifier: String,
    scopes: String,
    expires_at: i64,
}

#[derive(Debug, Clone)]
struct AuthCodeRow {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    subject: String,
    scopes: String,
    expires_at: i64,
}

#[derive(Debug, Clone)]
struct AuthGrant {
    scopes: String,
    is_admin: bool,
    owner_token_hash: String,
}

impl AuthGrant {
    fn has_scope(&self, required: &str) -> bool {
        self.scopes.split_whitespace().any(|s| s == required)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::struct_field_names)]
struct OidcDiscoveryDoc {
    authorization_endpoint: String,
    token_endpoint: String,
    userinfo_endpoint: Option<String>,
}

pub fn run_serve_command(explicit_cwd: Option<&Path>, args: &ServeArgs) -> Result<(), CliError> {
    crate::backend::mark_serve_process_active();
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let bind_addr: SocketAddr = args
        .bind
        .parse()
        .map_err(|e| CliError::Usage(format!("invalid --bind address '{}': {e}", args.bind)))?;

    // R2-H1 & R2-M7: Refuse binding `fireclick serve` to `GlobalUser` or a remote-mounted
    // workspace BEFORE opening any local runtime.
    let home = fc_core::FireclickHome::resolve()?;
    let pre_cfg = fc_core::ResolvedConfig::load_for_home(&cwd, &home, &|k| std::env::var(k).ok())?;
    if pre_cfg.workspace.is_global_user() {
        return Err(CliError::Usage(format!(
            "refusing to start `fireclick serve` on GlobalUser (`{}`): create `.fireclick/config.toml` in a dedicated project or personal document workspace first so consumer /mcp and /v1/space never bind to global coding preferences.",
            cwd.display()
        )));
    }
    if pre_cfg.backend.mode == fc_core::BackendMode::Remote {
        return Err(CliError::Usage(format!(
            "refusing to start `fireclick serve` on remote-mounted workspace `{}` ({}): `serve` must run on the authoritative local host.",
            cwd.display(),
            pre_cfg.backend.url.as_deref().unwrap_or("<remote>")
        )));
    }

    // R6-H9: Construct `AppRuntime` directly from the already-validated `pre_cfg` snapshot so a
    // concurrent marker removal between validation and opening can never silently bind `GlobalUser`.
    let mut runtime = AppRuntime::open_from_resolved_config(home, pre_cfg)?;
    // Enforce strict single-workspace isolation on the server runtime itself so NO brief renderer,
    // query, or nested Code Mode call can ever disclose host-local GlobalUser memory (R3-H1).
    runtime.suppress_global_memory = true;
    if args.enable_docs {
        runtime.config.docs.enabled = true;
    }
    if args.index_on_start {
        let _ = runtime.docs_index_command(false, false)?;
    }

    let public_base_url = args
        .public_url
        .as_deref()
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| format!("http://{bind_addr}"));

    let static_bearer_sha256 =
        resolve_secret_from_file_or_env(args.bearer_token_file.as_deref(), &args.bearer_token_env)?
            .map(|tok| sha256_hex(tok.as_bytes()));
    let space_enrollment_sha256 = resolve_secret_from_file_or_env(
        args.space_enrollment_token_file.as_deref(),
        &args.space_enrollment_token_env,
    )?
    .map(|tok| sha256_hex(tok.as_bytes()));

    let oidc = resolve_oidc_config(args)?;

    if args.insecure_no_auth && !bind_addr.ip().is_loopback() {
        return Err(CliError::Usage(
            "--insecure-no-auth is permitted only on loopback bind addresses".to_string(),
        ));
    }
    if !args.insecure_no_auth && oidc.is_none() && static_bearer_sha256.is_none() {
        return Err(CliError::Usage(
            "refusing to start unauthenticated MCP server: configure OIDC (--oidc-issuer + --oidc-client-id + secret), set a bearer token, or pass --insecure-no-auth on loopback".to_string(),
        ));
    }

    let oauth_db_path = runtime.config.workspace.store_dir.join("oauth.db");
    let oauth_store = OAuthStore::open(&oauth_db_path)?;

    let mut allowed_redirect_uris = default_gemini_redirect_uris();
    for extra in &args.allow_redirect_uris {
        let trimmed = extra.trim();
        if !trimmed.is_empty() && !allowed_redirect_uris.iter().any(|u| u == trimmed) {
            allowed_redirect_uris.push(trimmed.to_string());
        }
    }

    if let Some(static_cid) = args
        .oauth_client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let secret = resolve_secret_from_file_or_env(
            args.oauth_client_secret_file.as_deref(),
            &args.oauth_client_secret_env,
        )?
        .ok_or_else(|| {
            CliError::Usage(format!(
                "--oauth-client-id '{}' requires --oauth-client-secret-file or {}",
                static_cid, args.oauth_client_secret_env
            ))
        })?;
        let secret_hash = sha256_hex(secret.as_bytes());
        oauth_store.upsert_static_client(
            static_cid,
            &secret_hash,
            &allowed_redirect_uris,
            false,
        )?;
    }

    if let Some(space_cid) = args
        .space_oauth_client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let secret = resolve_secret_from_file_or_env(
            args.space_oauth_client_secret_file.as_deref(),
            &args.space_oauth_client_secret_env,
        )?
        .ok_or_else(|| {
            CliError::Usage(format!(
                "--space-oauth-client-id '{}' requires --space-oauth-client-secret-file or {}",
                space_cid, args.space_oauth_client_secret_env
            ))
        })?;
        let secret_hash = sha256_hex(secret.as_bytes());
        let loopback_only = vec![
            "http://127.0.0.1/".to_string(),
            "http://localhost/".to_string(),
            "http://[::1]/".to_string(),
        ];
        oauth_store.upsert_static_client(space_cid, &secret_hash, &loopback_only, true)?;
    }

    let state = ServerState {
        runtime: Arc::new(Mutex::new(runtime)),
        oauth: Arc::new(Mutex::new(oauth_store)),
        mcp_sessions: Arc::new(Mutex::new(HashMap::new())),
        request_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS)),
        oauth_register_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
            OAUTH_MAX_RATE_LIMIT_KEYS,
            OAUTH_REGISTER_BURST,
            OAUTH_REGISTER_REFILL_PER_SEC,
        ))),
        oauth_authorize_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
            OAUTH_MAX_RATE_LIMIT_KEYS,
            OAUTH_AUTHORIZE_BURST,
            OAUTH_AUTHORIZE_REFILL_PER_SEC,
        ))),
        oauth_token_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
            OAUTH_MAX_RATE_LIMIT_KEYS,
            OAUTH_TOKEN_BURST,
            OAUTH_TOKEN_REFILL_PER_SEC,
        ))),
        public_base_url: public_base_url.clone(),
        oidc,
        static_bearer_sha256,
        space_enrollment_sha256,
        allowed_redirect_uris,
        insecure_no_auth: args.insecure_no_auth,
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(bind_addr).await?;
        let local = listener.local_addr()?;
        eprintln!("fireclick serve listening on http://{local} (public: {public_base_url}/mcp)");
        let app = build_router(state).into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
        Ok::<(), CliError>(())
    })
}

pub fn build_router(state: ServerState) -> Router {
    Router::new()
        .route("/healthz", get(handle_healthz))
        .route(
            "/.well-known/oauth-protected-resource",
            get(handle_protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(handle_protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(handle_auth_server_metadata),
        )
        .route(
            "/.well-known/openid-configuration",
            get(handle_auth_server_metadata),
        )
        .route("/oauth/register", post(handle_oauth_register))
        .route("/oauth/authorize", get(handle_oauth_authorize))
        .route("/oauth/callback", get(handle_oauth_callback))
        .route("/oauth/token", post(handle_oauth_token))
        .route(
            "/mcp",
            post(handle_mcp_post)
                .get(handle_mcp_get)
                .delete(handle_mcp_delete),
        )
        .route("/v1/space/info", get(handle_space_info))
        .route("/v1/space", post(handle_space_op))
        .layer(RequestBodyLimitLayer::new(4 * 1024 * 1024))
        .with_state(state)
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn handle_healthz() -> impl IntoResponse {
    let version = std::env::var("FIRECLICK_VERSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    let commit = std::env::var("FIRECLICK_COMMIT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| option_env!("FIRECLICK_COMMIT").map(ToString::to_string))
        .unwrap_or_else(|| "unknown".to_string());
    json_response(
        StatusCode::OK,
        &json!({
            "status": "ok",
            "version": version,
            "commit": commit,
        }),
    )
}

async fn handle_protected_resource_metadata(State(state): State<ServerState>) -> impl IntoResponse {
    let base = &state.public_base_url;
    json_response(
        StatusCode::OK,
        &json!({
            "resource": format!("{base}/mcp"),
            "authorization_servers": [base],
            "bearer_methods_supported": ["header"],
            "scopes_supported": ["mcp", "space", "offline_access"],
        }),
    )
}

async fn handle_auth_server_metadata(State(state): State<ServerState>) -> impl IntoResponse {
    let base = &state.public_base_url;
    json_response(
        StatusCode::OK,
        &json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/oauth/authorize"),
            "token_endpoint": format!("{base}/oauth/token"),
            "registration_endpoint": format!("{base}/oauth/register"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
            "scopes_supported": ["mcp", "space", "offline_access", "openid", "profile"],
            "authorization_response_iss_parameter_supported": true,
        }),
    )
}

async fn handle_oauth_register(
    State(state): State<ServerState>,
    OptionalPeerAddr(peer): OptionalPeerAddr,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller_ip = extract_caller_ip(&headers, peer);
    if let Err(resp) = state.check_register_rate_limit(&caller_ip) {
        return resp;
    }
    let Ok(payload) = parse_json_bytes_rejecting_duplicate_keys(&body) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "invalid JSON body",
        );
    };

    let Some(redirect_arr) = payload.get("redirect_uris").and_then(Value::as_array) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uris array is required",
        );
    };

    let mut redirect_uris = Vec::new();
    for item in redirect_arr {
        let Some(uri) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uris entries must be non-empty strings",
            );
        };
        if !is_redirect_uri_allowed(uri, &state.allowed_redirect_uris) {
            log_rejected_redirect_uri("oauth/register", uri);
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uri is not in the server's allowlist",
            );
        }
        redirect_uris.push(uri.to_string());
    }

    if redirect_uris.is_empty() {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "at least one redirect_uri is required",
        );
    }

    let client_name = payload
        .get("client_name")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let auth_method = payload
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .unwrap_or("none");
    if !matches!(
        auth_method,
        "client_secret_basic" | "client_secret_post" | "none"
    ) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "unsupported token_endpoint_auth_method (allowed: none, client_secret_post, client_secret_basic)",
        );
    }

    let Ok(client_id) = random_token_url_safe(24) else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "RNG failure",
        );
    };
    let client_secret = if auth_method == "none" {
        None
    } else {
        match random_token_url_safe(32) {
            Ok(sec) => Some(sec),
            Err(_) => {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "RNG failure",
                );
            }
        }
    };
    let secret_hash = client_secret.as_deref().map(|s| sha256_hex(s.as_bytes()));
    let now = unix_now();
    // R2-H2: `space` scope eligibility is strictly server-controlled via an RFC 7591
    // Initial Access Token (`Authorization: Bearer <enrollment_or_admin_token>`) + loopback-only
    // redirect URIs. Self-declared `client_name` / metadata alone NEVER elevates privilege.
    let provided_reg_bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.strip_prefix("Bearer ")
                .or_else(|| raw.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_valid_enrollment_bearer = provided_reg_bearer.is_some_and(|tok| {
        let h = sha256_hex(tok.as_bytes());
        state
            .space_enrollment_sha256
            .as_deref()
            .is_some_and(|expected| constant_time_eq(h.as_bytes(), expected.as_bytes()))
            || state
                .static_bearer_sha256
                .as_deref()
                .is_some_and(|expected| constant_time_eq(h.as_bytes(), expected.as_bytes()))
    });
    let allow_space_scope = has_valid_enrollment_bearer
        && !redirect_uris.is_empty()
        && redirect_uris.iter().all(|u| is_loopback_redirect_uri(u));

    {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "store lock poisoned",
            );
        };
        match store.register_client(
            &client_id,
            secret_hash.as_deref(),
            &redirect_uris,
            client_name.as_deref(),
            allow_space_scope,
            now,
        ) {
            Ok(()) => {}
            Err(OAuthInsertError::CapacityFull) => {
                return oauth_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "slow_down",
                    "OAuth client registration capacity reached; retry later",
                );
            }
            Err(OAuthInsertError::Db(_)) => {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "failed to persist client",
                );
            }
        }
    }

    let mut resp = json!({
        "client_id": client_id,
        "client_id_issued_at": now,
        "redirect_uris": redirect_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": auth_method,
    });
    if let Some(name) = client_name
        && let Some(obj) = resp.as_object_mut()
    {
        obj.insert("client_name".to_string(), Value::String(name));
    }
    if let Some(sec) = client_secret
        && let Some(obj) = resp.as_object_mut()
    {
        obj.insert("client_secret".to_string(), Value::String(sec));
        obj.insert("client_secret_expires_at".to_string(), json!(0));
    }

    json_no_store_response(StatusCode::CREATED, &resp)
}

async fn handle_oauth_authorize(
    State(state): State<ServerState>,
    OptionalPeerAddr(peer): OptionalPeerAddr,
    headers: HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    let caller_ip = extract_caller_ip(&headers, peer);
    if let Err(resp) = state.check_authorize_rate_limit(&caller_ip) {
        return resp;
    }
    let Some(ref oidc) = state.oidc else {
        return oauth_error(
            StatusCode::NOT_IMPLEMENTED,
            "unsupported_response_type",
            "interactive OAuth requires --oidc-issuer configuration",
        );
    };

    let response_type = params.get("response_type").map_or("", String::as_str);
    if response_type != "code" {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_response_type",
            "response_type must be 'code'",
        );
    }

    let Some(client_id) = params
        .get("client_id")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
    else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "missing client_id",
        );
    };
    let Some(redirect_uri) = params
        .get("redirect_uri")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
    else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "missing redirect_uri",
        );
    };
    let client_state = params.get("state").cloned().unwrap_or_default();
    let code_challenge = params
        .get("code_challenge")
        .map(String::as_str)
        .map_or("", str::trim);
    if !code_challenge.is_empty() {
        let method = params
            .get("code_challenge_method")
            .map_or("S256", String::as_str);
        if method != "S256" {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "code_challenge_method must be S256",
            );
        }
    }

    if !is_redirect_uri_allowed(redirect_uri, &state.allowed_redirect_uris) {
        log_rejected_redirect_uri("oauth/authorize", redirect_uri);
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "disallowed redirect_uri",
        );
    }

    // Validate dynamic/static client registration; reject unregistered clients and require PKCE
    // code_challenge unless the client is registered confidential (and always when requesting `space`).
    let client_allows_space = {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "lock error",
            );
        };
        match store.client_allows_redirect(client_id, redirect_uri) {
            Ok(Some(true)) => {}
            Ok(Some(false)) => {
                log_rejected_redirect_uri("oauth/authorize(client_mismatch)", redirect_uri);
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_redirect_uri",
                    "redirect_uri does not match registered client",
                );
            }
            Ok(None) => {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_client",
                    "unknown client_id; register via /oauth/register first",
                );
            }
            Err(_) => {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "db error",
                );
            }
        }
        if code_challenge.is_empty() {
            match store.client_has_secret(client_id) {
                Ok(true) => {}
                Ok(false) => {
                    return oauth_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "PKCE code_challenge is required for public clients",
                    );
                }
                Err(_) => {
                    return oauth_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "db error",
                    );
                }
            }
        }
        match store.client_allows_space_scope(client_id) {
            Ok(v) => v,
            Err(_) => {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "db error",
                );
            }
        }
    };

    let (Ok(flow_id), Ok(upstream_state), Ok(upstream_verifier)) = (
        random_token_url_safe(24),
        random_token_url_safe(24),
        random_token_url_safe(32),
    ) else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "RNG error",
        );
    };
    let upstream_challenge = pkce_s256_challenge(&upstream_verifier);
    let expires_at = unix_now() + PENDING_FLOW_TTL_SECS;
    let granted_scopes = resolve_granted_oauth_scope(
        params.get("scope").map(String::as_str),
        redirect_uri,
        client_allows_space,
        !code_challenge.is_empty(),
    );

    {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "lock error",
            );
        };
        match store.insert_pending_flow(
            &flow_id,
            client_id,
            redirect_uri,
            &client_state,
            code_challenge,
            &upstream_state,
            &upstream_verifier,
            &granted_scopes,
            expires_at,
        ) {
            Ok(()) => {}
            Err(OAuthInsertError::CapacityFull) => {
                return oauth_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "slow_down",
                    "too many pending authorization flows; retry shortly",
                );
            }
            Err(OAuthInsertError::Db(_)) => {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "failed to save flow",
                );
            }
        }
    }

    let callback_uri = format!("{}/oauth/callback", state.public_base_url);
    let Ok(mut target_url) = url::Url::parse(&oidc.authorization_endpoint) else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "invalid upstream OIDC URL",
        );
    };
    target_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &oidc.client_id)
        .append_pair("redirect_uri", &callback_uri)
        .append_pair("scope", "openid profile email groups")
        .append_pair("state", &upstream_state)
        .append_pair("code_challenge", &upstream_challenge)
        .append_pair("code_challenge_method", "S256");

    Redirect::temporary(target_url.as_str()).into_response()
}

async fn handle_oauth_callback(
    State(state): State<ServerState>,
    OptionalPeerAddr(peer): OptionalPeerAddr,
    headers: HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    let caller_ip = extract_caller_ip(&headers, peer);
    if let Err(resp) = state.check_authorize_rate_limit(&caller_ip) {
        return resp;
    }
    let Some(oidc) = state.oidc.clone() else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "OIDC not configured",
        );
    };

    if let Some(err) = params.get("error") {
        return oauth_error(
            StatusCode::FORBIDDEN,
            err,
            "upstream identity provider denied login",
        );
    }

    let Some(upstream_code) = params.get("code").cloned().filter(|s| !s.is_empty()) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "missing upstream code",
        );
    };
    let Some(upstream_state) = params.get("state").cloned().filter(|s| !s.is_empty()) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "missing upstream state",
        );
    };

    let flow = {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "lock error",
            );
        };
        match store.consume_pending_flow(&upstream_state) {
            Ok(Some(f)) => f,
            Ok(None) => {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "unknown or expired state",
                );
            }
            Err(_) => {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "db error",
                );
            }
        }
    };

    if flow.expires_at < unix_now() {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "authorization flow expired",
        );
    }

    let callback_uri = format!("{}/oauth/callback", state.public_base_url);
    let verifier = flow.upstream_code_verifier.clone();
    let subject =
        match verify_upstream_oidc_code(&oidc, &upstream_code, &callback_uri, &verifier).await {
            Ok(sub) => sub,
            Err((code, msg)) => return oauth_error(code, "access_denied", &msg),
        };

    let Ok(downstream_code) = random_token_url_safe(32) else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "RNG error",
        );
    };
    let code_hash = sha256_hex(downstream_code.as_bytes());
    let code_exp = unix_now() + AUTH_CODE_TTL_SECS;

    {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "lock error",
            );
        };
        if store
            .insert_auth_code(
                &code_hash,
                &flow.client_id,
                &flow.redirect_uri,
                &flow.client_code_challenge,
                &subject,
                &flow.scopes,
                code_exp,
            )
            .is_err()
        {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "db error",
            );
        }
    }

    let Ok(mut redir) = url::Url::parse(&flow.redirect_uri) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "malformed redirect_uri",
        );
    };
    {
        let mut qp = redir.query_pairs_mut();
        qp.append_pair("code", &downstream_code);
        if !flow.client_state.is_empty() {
            qp.append_pair("state", &flow.client_state);
        }
        qp.append_pair("iss", &state.public_base_url);
    }
    Redirect::temporary(redir.as_str()).into_response()
}

async fn handle_oauth_token(
    State(state): State<ServerState>,
    OptionalPeerAddr(peer): OptionalPeerAddr,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let params = parse_token_request_params(&headers, &body);
    let grant_type = params.get("grant_type").map_or("", String::as_str);

    let (basic_client_id, basic_client_secret) = extract_basic_auth_client(&headers);
    let client_id = params
        .get("client_id")
        .cloned()
        .or(basic_client_id)
        .unwrap_or_default();
    let client_secret = params.get("client_secret").cloned().or(basic_client_secret);

    let caller_ip = extract_caller_ip(&headers, peer);
    let mut client_verified = false;
    let mut secret_invalid = false;
    // If client registered a secret via DCR, verify it in constant time.
    if !client_id.is_empty() {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "lock error",
            );
        };
        match store.verify_client_secret(&client_id, client_secret.as_deref()) {
            Ok(true) => {
                client_verified = true;
            }
            Ok(false) => {
                secret_invalid = true;
            }
            Err(_) => {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "db error",
                );
            }
        }
    }

    // Key verified registered clients by `client_id` so anonymous registration/spam bursts
    // never block legitimate logins or `refresh_token` exchanges; unknown/unauthenticated
    // callers are rate-limited by IP.
    let rate_key = if client_verified {
        format!("client:{client_id}")
    } else {
        format!("ip:{caller_ip}")
    };
    if let Err(resp) = state.check_token_rate_limit(&rate_key) {
        return resp;
    }
    if secret_invalid {
        return oauth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "invalid client_secret",
        );
    }

    match grant_type {
        "authorization_code" => {
            let Some(code) = params
                .get("code")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "missing code");
            };
            let verifier = params
                .get("code_verifier")
                .map(String::as_str)
                .map_or("", str::trim);
            let redirect_uri = params.get("redirect_uri").map_or("", String::as_str);

            let (Ok(access_token), Ok(refresh_token)) =
                (random_token_url_safe(32), random_token_url_safe(32))
            else {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "RNG failure",
                );
            };
            let now = unix_now();
            let code_hash = sha256_hex(code.as_bytes());
            let access_hash = sha256_hex(access_token.as_bytes());
            let refresh_hash = sha256_hex(refresh_token.as_bytes());

            let exchange_res = {
                let Ok(store) = state.oauth.lock() else {
                    return oauth_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "lock error",
                    );
                };
                store.exchange_auth_code_atomic(
                    &code_hash,
                    &client_id,
                    client_secret.as_deref(),
                    redirect_uri,
                    verifier,
                    &access_hash,
                    &refresh_hash,
                    now,
                )
            };
            match exchange_res {
                Ok(scopes) => json_no_store_response(
                    StatusCode::OK,
                    &json!({
                        "access_token": access_token,
                        "token_type": "Bearer",
                        "expires_in": ACCESS_TOKEN_TTL_SECS,
                        "refresh_token": refresh_token,
                        "scope": scopes,
                    }),
                ),
                Err((status, err_code, desc)) => oauth_error(status, err_code, desc),
            }
        }
        "refresh_token" => {
            let Some(refresh_tok) = params
                .get("refresh_token")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "missing refresh_token",
                );
            };
            let (Ok(access_token), Ok(new_refresh_token)) =
                (random_token_url_safe(32), random_token_url_safe(32))
            else {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "RNG failure",
                );
            };
            let now = unix_now();
            let refresh_hash = sha256_hex(refresh_tok.as_bytes());
            let access_hash = sha256_hex(access_token.as_bytes());
            let new_refresh_hash = sha256_hex(new_refresh_token.as_bytes());

            let exchange_res = {
                let Ok(store) = state.oauth.lock() else {
                    return oauth_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "lock error",
                    );
                };
                store.exchange_refresh_token_atomic(
                    &refresh_hash,
                    &client_id,
                    client_secret.as_deref(),
                    &access_hash,
                    &new_refresh_hash,
                    now,
                )
            };
            match exchange_res {
                Ok(scopes) => json_no_store_response(
                    StatusCode::OK,
                    &json!({
                        "access_token": access_token,
                        "token_type": "Bearer",
                        "expires_in": ACCESS_TOKEN_TTL_SECS,
                        "refresh_token": new_refresh_token,
                        "scope": scopes,
                    }),
                ),
                Err((status, err_code, desc)) => oauth_error(status, err_code, desc),
            }
        }
        _ => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "supported grant_types: authorization_code, refresh_token",
        ),
    }
}

fn sanitize_rpc_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "-".to_string()
    } else {
        cleaned
    }
}

fn summarize_rpc_request_labels(parsed: &Value) -> (String, Option<String>) {
    if let Some(arr) = parsed.as_array() {
        let methods: Vec<String> = arr
            .iter()
            .filter_map(|item| item.get("method").and_then(Value::as_str))
            .take(8)
            .map(sanitize_rpc_label)
            .collect();
        let joined = if methods.is_empty() {
            "batch".to_string()
        } else {
            format!("batch({})", methods.join(","))
        };
        return (joined, None);
    }
    let method = parsed
        .get("method")
        .and_then(Value::as_str)
        .map_or_else(|| "-".to_string(), sanitize_rpc_label);
    let tool = (method == "tools/call")
        .then(|| {
            parsed
                .get("params")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .map(sanitize_rpc_label)
        })
        .flatten();
    (method, tool)
}

fn rpc_response_has_error(resp: Option<&Value>) -> bool {
    let Some(val) = resp else {
        return false;
    };
    if val.get("error").is_some() {
        return true;
    }
    val.get("result")
        .and_then(|r| r.get("isError"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

async fn handle_space_info(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if let Err(challenge) = authorize_request(&state, &headers, "space") {
        return challenge;
    }
    let Ok(permit) = state.request_semaphore.clone().try_acquire_owned() else {
        return json_no_store_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "ok": false, "error": "Server overloaded; retry shortly" }),
        );
    };
    let rt_arc = Arc::clone(&state.runtime);
    let res = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let Ok(rt) = rt_arc.lock() else {
            return Err("runtime mutex poisoned".to_string());
        };
        serde_json::to_value(descriptor_for_runtime(&rt)).map_err(|e| e.to_string())
    })
    .await;

    match res {
        Ok(Ok(desc_val)) => json_no_store_response(StatusCode::OK, &desc_val),
        _ => json_no_store_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "ok": false, "error": "Internal runtime error" }),
        ),
    }
}

fn should_run_code_in_subprocess() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_str()?;
    if stem == "fireclick" { Some(exe) } else { None }
}

fn run_code_in_subprocess(
    exe: &Path,
    ws_root: &Path,
    grant_is_admin: bool,
    exec_ctx: &ExecutionContext,
    code: &str,
) -> Result<Result<crate::ops::SkillOut, String>, String> {
    use std::io::{Read as _, Write as _};
    use std::process::{Command, Stdio};
    use std::sync::mpsc::{self, RecvTimeoutError};

    if code.len() > crate::code_mode::MAX_SCRIPT_BYTES {
        return Ok(Err(format!(
            "[fc_code_limit] Script size {} bytes exceeds {} byte limit",
            code.len(),
            crate::code_mode::MAX_SCRIPT_BYTES
        )));
    }
    let timeout = crate::code_mode::effective_exec_timeout(!grant_is_admin);
    let caller_str = match exec_ctx.caller {
        CallerOrigin::HumanOperator => "human_operator",
        CallerOrigin::Agent => "agent",
    };
    let mut cmd = Command::new(exe);
    cmd.arg("--cwd")
        .arg(ws_root)
        .arg("internal-exec-code")
        .arg("--caller")
        .arg(caller_str);
    if grant_is_admin {
        cmd.arg("--admin");
    }
    if !exec_ctx.enforce_layer_gates {
        cmd.arg("--no-layer-gates");
    }
    for harness_var in [
        "CLAUDECODE",
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_SANDBOX",
        "CODEX_THREAD_ID",
        "GROK_SESSION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
        "PI_SESSION_ID",
        "FIRECLICK_HARNESS",
    ] {
        cmd.env_remove(harness_var);
    }
    cmd.env("FIRECLICK_SUBPROCESS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn Code Mode sandbox process: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let payload = code.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
            let _ = stdin.flush();
        });
    }
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut sink = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut sink) {
                if n == 0 {
                    break;
                }
            }
        });
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "sandbox process missing stdout".to_string())?;
    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, std::io::Error>>();
    let max_stdout = crate::code_mode::MAX_RESULT_BYTES * 2;
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout
            .take(max_stdout as u64 + 1)
            .read_to_end(&mut buf)
            .map(|_| buf);
        let _ = tx.send(res);
    });

    match rx.recv_timeout(timeout) {
        Ok(Ok(bytes)) => {
            if bytes.len() > max_stdout {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(Err(
                    "[fc_code_limit] sandbox output exceeded size limit".to_string()
                ));
            }
            let status = child
                .wait()
                .map_err(|e| format!("failed to wait on sandbox process: {e}"))?;
            if !status.success() {
                return Ok(Err(
                    "[fc_code] sandbox process terminated (timeout or resource limit)".to_string(),
                ));
            }
            let parsed: Value = serde_json::from_slice(&bytes)
                .map_err(|e| format!("invalid JSON from sandbox process: {e}"))?;
            if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
                let out_val = parsed
                    .get("out")
                    .cloned()
                    .ok_or_else(|| "sandbox response missing `out`".to_string())?;
                let out: crate::ops::SkillOut = serde_json::from_value(out_val)
                    .map_err(|e| format!("invalid SkillOut from sandbox process: {e}"))?;
                Ok(Ok(out))
            } else {
                let msg = parsed
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("[fc_code] sandbox process error")
                    .to_string();
                Ok(Err(msg))
            }
        }
        Ok(Err(e)) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!("sandbox stdout read failed: {e}"))
        }
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
            let _ = child.kill();
            let _ = child.wait();
            Ok(Err(
                "[fc_code] sandbox process terminated (timeout or resource limit)".to_string(),
            ))
        }
    }
}

async fn handle_space_op(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let grant = match authorize_request(&state, &headers, "space") {
        Ok(g) => g,
        Err(challenge) => return challenge,
    };
    let Ok(permit) = state.request_semaphore.clone().try_acquire_owned() else {
        return json_no_store_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "ok": false, "error": "Server overloaded; retry shortly" }),
        );
    };

    let started = std::time::Instant::now();
    let req: SpaceOpRequest = match parse_json_bytes_rejecting_duplicate_keys(&body)
        .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!(
                "fireclick serve: space op=parse_error status=400 is_error=true duration_ms={}",
                started.elapsed().as_millis()
            );
            return json_no_store_response(
                StatusCode::BAD_REQUEST,
                &json!({ "ok": false, "error": format!("Invalid SpaceOpRequest JSON: {e}") }),
            );
        }
    };

    let op_label = sanitize_rpc_label(&req.op.to_mcp_call().0);
    // Derive operator privilege strictly from server grant tier: `/v1/space` is strictly
    // single-workspace with host-admin disabled, and OAuth `space` tokens can never escalate
    // to `HumanOperator` or disable layer gates via caller-supplied RPC fields.
    let exec_ctx = ExecutionContext::space_rpc(
        grant.is_admin,
        req.caller.unwrap_or(CallerOrigin::Agent),
        req.enforce_layer_gates,
    );

    let rt_arc = Arc::clone(&state.runtime);
    let dispatch_res = tokio::time::timeout(
        REQUEST_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let Ok(mut rt) = rt_arc.lock() else {
                return Err("runtime mutex poisoned".to_string());
            };
            // Reconcile any external human edits to workspace projection files before executing
            // operations so server writes never overwrite live edits or resurrect withdrawals.
            if let Err(err) = rt.sync_projection_on_open() {
                return Ok(Err(err.to_string()));
            }
            if let Err(err) = authorize_op(
                AccessProfile::SpaceAdapterRpc,
                &req.op,
                &rt.config.layers,
                rt.docs_is_active(),
            ) {
                return Ok(Err(err.to_string()));
            }
            if let crate::ops::SkillOp::Code { ref code } = req.op
                && let Some(exe) = should_run_code_in_subprocess()
            {
                let ws_root = rt.config.workspace.workspace_root.clone();
                let outcome =
                    run_code_in_subprocess(&exe, &ws_root, grant.is_admin, &exec_ctx, code);
                if matches!(outcome, Ok(Ok(_))) {
                    let _ = rt.sync_projection_on_open();
                }
                return outcome;
            }
            match execute_local_op(&mut rt, &exec_ctx, req.op) {
                Ok(out) => Ok(Ok(out)),
                Err(err) => Ok(Err(err.to_string())),
            }
        }),
    )
    .await;

    let elapsed_ms = started.elapsed().as_millis();
    match dispatch_res {
        Ok(Ok(Ok(Ok(out)))) => {
            eprintln!(
                "fireclick serve: space op={op_label} status=200 is_error=false duration_ms={elapsed_ms}"
            );
            json_no_store_response(StatusCode::OK, &json!({ "ok": true, "out": out }))
        }
        Ok(Ok(Ok(Err(msg)))) => {
            eprintln!(
                "fireclick serve: space op={op_label} status=200 is_error=true duration_ms={elapsed_ms}"
            );
            json_no_store_response(StatusCode::OK, &json!({ "ok": false, "error": msg }))
        }
        Err(_timeout) => {
            eprintln!(
                "fireclick serve: space op={op_label} status=504 is_error=true duration_ms={elapsed_ms}"
            );
            json_no_store_response(
                StatusCode::GATEWAY_TIMEOUT,
                &json!({ "ok": false, "error": "Request timed out" }),
            )
        }
        _ => {
            eprintln!(
                "fireclick serve: space op={op_label} status=500 is_error=true duration_ms={elapsed_ms}"
            );
            json_no_store_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "ok": false, "error": "Internal runtime error" }),
            )
        }
    }
}

async fn handle_mcp_post(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let grant = match authorize_request(&state, &headers, "mcp") {
        Ok(g) => g,
        Err(challenge) => return challenge,
    };
    let Ok(permit) = state.request_semaphore.clone().try_acquire_owned() else {
        return json_no_store_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32000, "message": "Server overloaded; retry shortly" }
            }),
        );
    };

    let started = std::time::Instant::now();
    let parsed: Value = match parse_json_bytes_rejecting_duplicate_keys(&body) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "fireclick serve: mcp method=parse_error status=400 is_error=true duration_ms={}",
                started.elapsed().as_millis()
            );
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {e}"),
                    }
                }),
            );
        }
    };

    let (rpc_method, rpc_tool) = summarize_rpc_request_labels(&parsed);

    let is_init = parsed.get("method").and_then(Value::as_str) == Some("initialize")
        || parsed.as_array().is_some_and(|arr| {
            arr.iter()
                .any(|item| item.get("method").and_then(Value::as_str) == Some("initialize"))
        });

    let mut session_header_to_set: Option<String> = None;
    if is_init {
        if let Ok(sid) = random_token_url_safe(18) {
            let now = unix_now();
            if let Ok(mut map) = state.mcp_sessions.lock() {
                if map.len() >= 1_024 {
                    let cutoff = now - 86_400;
                    map.retain(|_, st| st.last_active_at >= cutoff);
                    while map.len() >= 1_024 {
                        let oldest_key = map
                            .iter()
                            .min_by_key(|(_, st)| st.last_active_at)
                            .map(|(k, _)| k.clone());
                        if let Some(k) = oldest_key {
                            map.remove(&k);
                        } else {
                            break;
                        }
                    }
                }
                map.insert(
                    sid.clone(),
                    RemoteSessionState {
                        created_at: now,
                        last_active_at: now,
                        owner_token_hash: grant.owner_token_hash.clone(),
                        l0_brief_sent: false,
                    },
                );
            }
            session_header_to_set = Some(sid);
        }
    } else if let Some(existing_sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        let valid_owner = state.mcp_sessions.lock().is_ok_and(|mut map| {
            let Some(st) = map.get_mut(existing_sid) else {
                return false;
            };
            if st.owner_token_hash != grant.owner_token_hash {
                return false;
            }
            st.last_active_at = unix_now();
            true
        });
        if !valid_owner {
            let req_id = parsed.get("id").cloned().unwrap_or(Value::Null);
            eprintln!(
                "fireclick serve: mcp method={rpc_method} status=404 is_error=true reason=unknown_session duration_ms={}",
                started.elapsed().as_millis()
            );
            return json_response(
                StatusCode::NOT_FOUND,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32001,
                        "message": "Unknown or expired MCP session; re-initialize to refresh server capabilities and tool list."
                    }
                }),
            );
        }
        session_header_to_set = Some(existing_sid.to_string());
    }

    let is_brief_search = rpc_tool.as_deref() == Some("fc_search")
        && parsed
            .get("params")
            .and_then(|p| p.get("arguments"))
            .is_some_and(|a| {
                a.get("mode")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.eq_ignore_ascii_case("brief"))
                    || a.get("target")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t.eq_ignore_ascii_case("brief"))
            });

    let eligible_for_first_call_brief = rpc_method == "tools/call"
        && !is_brief_search
        && rpc_tool
            .as_deref()
            .is_some_and(|t| t != "fc_kb_brief" && crate::registry::is_read_only_tool(t));
    let brief_sid = if eligible_for_first_call_brief {
        session_header_to_set.clone()
    } else {
        None
    };

    let rt_arc = Arc::clone(&state.runtime);
    let sessions_arc = Arc::clone(&state.mcp_sessions);
    let dispatch_res = tokio::time::timeout(
        REQUEST_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let Ok(mut rt) = rt_arc.lock() else {
                return Err("runtime mutex poisoned");
            };
            let mut resp = dispatch_consumer_mcp_payload(&mut rt, &parsed);
            if let Some(sid) = brief_sid
                && let Some(ref mut resp_val) = resp
                && !rpc_response_has_error(Some(resp_val))
            {
                let already_sent = sessions_arc
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&sid).map(|st| st.l0_brief_sent))
                    .unwrap_or(true);
                if !already_sent
                    && let Ok(brief) = rt.run_personal_chat_brief(300)
                    && !brief.trim().is_empty()
                    && let Some(content_arr) = resp_val
                        .get_mut("result")
                        .and_then(|r| r.get_mut("content"))
                        .and_then(Value::as_array_mut)
                {
                    let should_insert = sessions_arc.lock().is_ok_and(|mut map| {
                        let Some(entry) = map.get_mut(&sid) else {
                            return false;
                        };
                        if entry.l0_brief_sent {
                            false
                        } else {
                            entry.l0_brief_sent = true;
                            true
                        }
                    });
                    if should_insert {
                        content_arr.insert(
                            0,
                            json!({
                                "type": "text",
                                "text": format!("[standing_brief]\n{}", brief.trim()),
                            }),
                        );
                    }
                }
            }
            Ok(resp)
        }),
    )
    .await;

    let maybe_resp = match dispatch_res {
        Ok(Ok(Ok(r))) => r,
        Err(_timeout) => {
            eprintln!(
                "fireclick serve: mcp method={rpc_method} status=504 is_error=true duration_ms={}",
                started.elapsed().as_millis()
            );
            return json_response(
                StatusCode::GATEWAY_TIMEOUT,
                &json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32000, "message": "Request timed out" }
                }),
            );
        }
        _ => {
            eprintln!(
                "fireclick serve: mcp method={rpc_method} status=500 is_error=true duration_ms={}",
                started.elapsed().as_millis()
            );
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32603, "message": "Internal runtime error" }
                }),
            );
        }
    };

    let is_err = rpc_response_has_error(maybe_resp.as_ref());
    let mut response = match maybe_resp {
        Some(val) => json_no_store_response(StatusCode::OK, &val),
        None => StatusCode::ACCEPTED.into_response(),
    };

    let status_code = response.status().as_u16();
    let elapsed_ms = started.elapsed().as_millis();
    if let Some(tool_label) = rpc_tool {
        eprintln!(
            "fireclick serve: mcp method={rpc_method} tool={tool_label} status={status_code} is_error={is_err} duration_ms={elapsed_ms}"
        );
    } else {
        eprintln!(
            "fireclick serve: mcp method={rpc_method} status={status_code} is_error={is_err} duration_ms={elapsed_ms}"
        );
    }

    if let Some(sid) = session_header_to_set
        && let Ok(hv) = HeaderValue::from_str(&sid)
    {
        response.headers_mut().insert("mcp-session-id", hv);
    }
    response
}

async fn handle_mcp_get(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if let Err(challenge) = authorize_request(&state, &headers, "mcp") {
        return challenge;
    }
    // Per MCP Streamable HTTP (2025-03-26 §2.2), servers without standalone push SSE return 405 Method Not Allowed.
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

async fn handle_mcp_delete(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    let grant = match authorize_request(&state, &headers, "mcp") {
        Ok(g) => g,
        Err(challenge) => return challenge,
    };
    if let Some(sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok())
        && let Ok(mut map) = state.mcp_sessions.lock()
    {
        if let Some(st) = map.get(sid) {
            if st.owner_token_hash != grant.owner_token_hash {
                return StatusCode::NOT_FOUND.into_response();
            }
            map.remove(sid);
        } else {
            return StatusCode::NOT_FOUND.into_response();
        }
    }
    StatusCode::OK.into_response()
}

fn authorize_request(
    state: &ServerState,
    headers: &HeaderMap,
    required_scope: &str,
) -> Result<AuthGrant, Response> {
    if state.insecure_no_auth {
        return Ok(AuthGrant {
            scopes: "mcp space offline_access".to_string(),
            is_admin: true,
            owner_token_hash: "insecure".to_string(),
        });
    }

    let raw_auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let Some(token) = raw_auth
        .strip_prefix("Bearer ")
        .or_else(|| raw_auth.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return Err(unauthorized_mcp_challenge(&state.public_base_url));
    };

    let token_hash = sha256_hex(token.as_bytes());
    if let Some(ref static_hash) = state.static_bearer_sha256
        && constant_time_eq(token_hash.as_bytes(), static_hash.as_bytes())
    {
        return Ok(AuthGrant {
            scopes: "mcp space offline_access".to_string(),
            is_admin: true,
            owner_token_hash: token_hash,
        });
    }

    if let Ok(store) = state.oauth.lock()
        && let Ok(Some(scopes)) = store.validate_access_token(&token_hash, unix_now())
    {
        let grant = AuthGrant {
            scopes,
            is_admin: false,
            owner_token_hash: token_hash,
        };
        if !grant.has_scope(required_scope) {
            return Err(forbidden_insufficient_scope(
                &state.public_base_url,
                required_scope,
            ));
        }
        return Ok(grant);
    }

    Err(unauthorized_mcp_challenge(&state.public_base_url))
}

fn forbidden_insufficient_scope(public_base_url: &str, required_scope: &str) -> Response {
    let www_auth = format!(
        "Bearer error=\"insufficient_scope\", scope=\"{required_scope}\", resource_metadata=\"{public_base_url}/.well-known/oauth-protected-resource\""
    );
    let mut resp = json_no_store_response(
        StatusCode::FORBIDDEN,
        &json!({
            "error": "insufficient_scope",
            "error_description": format!("Bearer token lacks required '{required_scope}' scope"),
        }),
    );
    if let Ok(hv) = HeaderValue::from_str(&www_auth) {
        resp.headers_mut().insert(header::WWW_AUTHENTICATE, hv);
    }
    resp
}

fn is_loopback_redirect_uri(uri: &str) -> bool {
    let Ok(parsed) = url::Url::parse(uri) else {
        return false;
    };
    parsed.scheme() == "http"
        && matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
        )
}

fn resolve_granted_oauth_scope(
    requested: Option<&str>,
    redirect_uri: &str,
    client_allows_space: bool,
    has_pkce_challenge: bool,
) -> String {
    let wants_space = requested.is_some_and(|raw| raw.split_whitespace().any(|s| s == "space"));
    if wants_space
        && client_allows_space
        && has_pkce_challenge
        && is_loopback_redirect_uri(redirect_uri)
    {
        "mcp space offline_access".to_string()
    } else {
        "mcp offline_access".to_string()
    }
}

fn unauthorized_mcp_challenge(public_base_url: &str) -> Response {
    let www_auth = format!(
        "Bearer resource_metadata=\"{public_base_url}/.well-known/oauth-protected-resource\""
    );
    let mut resp = json_no_store_response(
        StatusCode::UNAUTHORIZED,
        &json!({
            "error": "unauthorized",
            "error_description": "Bearer token required",
        }),
    );
    if let Ok(hv) = HeaderValue::from_str(&www_auth) {
        resp.headers_mut().insert(header::WWW_AUTHENTICATE, hv);
    }
    resp
}

impl OAuthStore {
    fn open(path: &Path) -> Result<Self, CliError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(fc_core::CoreError::from)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS oauth_clients (
                 client_id TEXT PRIMARY KEY,
                 client_secret_sha256 TEXT,
                 redirect_uris_json TEXT NOT NULL,
                 client_name TEXT,
                 allow_space_scope INTEGER NOT NULL DEFAULT 0,
                 is_static INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS oauth_pending_flows (
                 flow_id TEXT PRIMARY KEY,
                 client_id TEXT NOT NULL,
                 redirect_uri TEXT NOT NULL,
                 client_state TEXT NOT NULL,
                 client_code_challenge TEXT NOT NULL,
                 upstream_state TEXT NOT NULL UNIQUE,
                 upstream_code_verifier TEXT NOT NULL,
                 scopes TEXT NOT NULL DEFAULT 'mcp offline_access',
                 expires_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS oauth_auth_codes (
                 code_sha256 TEXT PRIMARY KEY,
                 client_id TEXT NOT NULL,
                 redirect_uri TEXT NOT NULL,
                 code_challenge TEXT NOT NULL,
                 subject TEXT NOT NULL,
                 scopes TEXT NOT NULL DEFAULT 'mcp offline_access',
                 expires_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS oauth_tokens (
                 token_sha256 TEXT PRIMARY KEY,
                 kind TEXT NOT NULL,
                 client_id TEXT NOT NULL,
                 subject TEXT NOT NULL,
                 scopes TEXT NOT NULL DEFAULT 'mcp offline_access',
                 expires_at INTEGER NOT NULL,
                 created_at INTEGER NOT NULL
             );",
        )
        .map_err(fc_core::CoreError::from)?;
        ensure_allow_space_scope_column(&conn).map_err(fc_core::CoreError::from)?;
        ensure_is_static_column(&conn).map_err(fc_core::CoreError::from)?;
        for table in ["oauth_pending_flows", "oauth_auth_codes", "oauth_tokens"] {
            ensure_scopes_column(&conn, table).map_err(fc_core::CoreError::from)?;
        }
        Ok(Self { conn })
    }

    fn upsert_static_client(
        &self,
        client_id: &str,
        secret_sha256: &str,
        redirect_uris: &[String],
        allow_space_scope: bool,
    ) -> Result<(), fc_core::CoreError> {
        let uris_json = serde_json::to_string(redirect_uris).unwrap_or_else(|_| "[]".to_string());
        let allow_space: i64 = i64::from(
            allow_space_scope
                && !redirect_uris.is_empty()
                && redirect_uris.iter().all(|u| is_loopback_redirect_uri(u)),
        );
        self.conn
            .execute(
                "INSERT INTO oauth_clients (client_id, client_secret_sha256, redirect_uris_json, client_name, allow_space_scope, is_static, created_at)
                 VALUES (?1, ?2, ?3, 'static', ?4, 1, ?5)
                 ON CONFLICT(client_id) DO UPDATE SET
                   client_secret_sha256 = excluded.client_secret_sha256,
                   redirect_uris_json = excluded.redirect_uris_json,
                   allow_space_scope = excluded.allow_space_scope,
                   is_static = 1",
                params![client_id, secret_sha256, uris_json, allow_space, unix_now()],
            )
            .map_err(fc_core::CoreError::from)?;
        Ok(())
    }

    fn register_client(
        &self,
        client_id: &str,
        secret_sha256: Option<&str>,
        redirect_uris: &[String],
        client_name: Option<&str>,
        allow_space_scope: bool,
        now: i64,
    ) -> Result<(), OAuthInsertError> {
        let is_public = secret_sha256.is_none();
        let mut total_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))?;
        let mut public_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM oauth_clients WHERE client_secret_sha256 IS NULL",
            [],
            |r| r.get(0),
        )?;

        if usize::try_from(total_count).unwrap_or(0) >= MAX_TOTAL_OAUTH_CLIENTS
            || (is_public && usize::try_from(public_count).unwrap_or(0) >= MAX_DYNAMIC_CLIENTS)
        {
            // Never evict static clients or clients holding active unexpired tokens or auth codes.
            // Reclaim stale unused public clients first when only the public cap is hit, and
            // stale unused clients of BOTH types when the total client cap is reached so anonymous
            // confidential registrations cannot permanently lock out registration.
            let stale_cutoff = now - PENDING_FLOW_TTL_SECS;
            if is_public && usize::try_from(public_count).unwrap_or(0) >= MAX_DYNAMIC_CLIENTS {
                let _ = self.conn.execute(
                    "DELETE FROM oauth_clients WHERE client_id IN (
                        SELECT c.client_id FROM oauth_clients c
                        WHERE c.client_secret_sha256 IS NULL
                          AND c.is_static = 0
                          AND c.created_at < ?1
                          AND NOT EXISTS (
                              SELECT 1 FROM oauth_tokens t
                              WHERE t.client_id = c.client_id AND t.expires_at > ?2
                          )
                          AND NOT EXISTS (
                              SELECT 1 FROM oauth_auth_codes a
                              WHERE a.client_id = c.client_id AND a.expires_at > ?2
                          )
                        ORDER BY c.created_at ASC LIMIT 16
                     )",
                    params![stale_cutoff, now],
                );
            }
            total_count = self
                .conn
                .query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))?;
            if usize::try_from(total_count).unwrap_or(0) >= MAX_TOTAL_OAUTH_CLIENTS {
                let _ = self.conn.execute(
                    "DELETE FROM oauth_clients WHERE client_id IN (
                        SELECT c.client_id FROM oauth_clients c
                        WHERE c.is_static = 0
                          AND c.created_at < ?1
                          AND NOT EXISTS (
                              SELECT 1 FROM oauth_tokens t
                              WHERE t.client_id = c.client_id AND t.expires_at > ?2
                          )
                          AND NOT EXISTS (
                              SELECT 1 FROM oauth_auth_codes a
                              WHERE a.client_id = c.client_id AND a.expires_at > ?2
                          )
                        ORDER BY c.created_at ASC LIMIT 16
                     )",
                    params![stale_cutoff, now],
                );
            }
            total_count = self
                .conn
                .query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))?;
            public_count = self.conn.query_row(
                "SELECT COUNT(*) FROM oauth_clients WHERE client_secret_sha256 IS NULL",
                [],
                |r| r.get(0),
            )?;
        }

        if usize::try_from(total_count).unwrap_or(0) >= MAX_TOTAL_OAUTH_CLIENTS
            || (is_public && usize::try_from(public_count).unwrap_or(0) >= MAX_DYNAMIC_CLIENTS)
        {
            return Err(OAuthInsertError::CapacityFull);
        }

        let uris_json = serde_json::to_string(redirect_uris).unwrap_or_else(|_| "[]".to_string());
        let allow_space_i64: i64 = i64::from(allow_space_scope);
        self.conn.execute(
            "INSERT INTO oauth_clients (client_id, client_secret_sha256, redirect_uris_json, client_name, allow_space_scope, is_static, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
            params![client_id, secret_sha256, uris_json, client_name, allow_space_i64, now],
        )?;
        Ok(())
    }

    fn client_allows_redirect(
        &self,
        client_id: &str,
        redirect_uri: &str,
    ) -> Result<Option<bool>, DbError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT redirect_uris_json FROM oauth_clients WHERE client_id = ?1",
                params![client_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw.map(|j| {
            let list: Vec<String> = serde_json::from_str(&j).unwrap_or_default();
            is_redirect_uri_allowed(redirect_uri, &list)
        }))
    }

    fn client_allows_space_scope(&self, client_id: &str) -> Result<bool, DbError> {
        let flag: Option<i64> = self
            .conn
            .query_row(
                "SELECT allow_space_scope FROM oauth_clients WHERE client_id = ?1",
                params![client_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(flag == Some(1))
    }

    fn client_has_secret(&self, client_id: &str) -> Result<bool, DbError> {
        let stored: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT client_secret_sha256 FROM oauth_clients WHERE client_id = ?1",
                params![client_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(matches!(stored, Some(Some(ref h)) if !h.is_empty()))
    }

    fn verify_client_secret(
        &self,
        client_id: &str,
        provided_secret: Option<&str>,
    ) -> Result<bool, DbError> {
        let stored: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT client_secret_sha256 FROM oauth_clients WHERE client_id = ?1",
                params![client_id],
                |r| r.get(0),
            )
            .optional()?;
        match stored {
            None => Ok(false),
            Some(None) => Ok(provided_secret.is_none()),
            Some(Some(expected_hash)) => {
                let Some(sec) = provided_secret else {
                    return Ok(false);
                };
                let actual = sha256_hex(sec.as_bytes());
                Ok(constant_time_eq(
                    actual.as_bytes(),
                    expected_hash.as_bytes(),
                ))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_pending_flow(
        &self,
        flow_id: &str,
        client_id: &str,
        redirect_uri: &str,
        client_state: &str,
        client_code_challenge: &str,
        upstream_state: &str,
        upstream_code_verifier: &str,
        scopes: &str,
        expires_at: i64,
    ) -> Result<(), OAuthInsertError> {
        let _ = self.conn.execute(
            "DELETE FROM oauth_pending_flows WHERE expires_at < ?1",
            params![unix_now()],
        );
        let pending_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM oauth_pending_flows", [], |r| r.get(0))?;
        if usize::try_from(pending_count).unwrap_or(0) >= MAX_PENDING_OAUTH_FLOWS {
            return Err(OAuthInsertError::CapacityFull);
        }
        self.conn.execute(
            "INSERT INTO oauth_pending_flows (
                flow_id, client_id, redirect_uri, client_state,
                client_code_challenge, upstream_state, upstream_code_verifier, scopes, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                flow_id,
                client_id,
                redirect_uri,
                client_state,
                client_code_challenge,
                upstream_state,
                upstream_code_verifier,
                scopes,
                expires_at
            ],
        )?;
        Ok(())
    }

    fn consume_pending_flow(
        &self,
        upstream_state: &str,
    ) -> Result<Option<PendingFlowRow>, DbError> {
        self.conn
            .query_row(
                "DELETE FROM oauth_pending_flows
                 WHERE upstream_state = ?1
                 RETURNING client_id, redirect_uri, client_state, client_code_challenge,
                           upstream_code_verifier, scopes, expires_at",
                params![upstream_state],
                |r| {
                    Ok(PendingFlowRow {
                        client_id: r.get(0)?,
                        redirect_uri: r.get(1)?,
                        client_state: r.get(2)?,
                        client_code_challenge: r.get(3)?,
                        upstream_code_verifier: r.get(4)?,
                        scopes: r.get(5)?,
                        expires_at: r.get(6)?,
                    })
                },
            )
            .optional()
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_auth_code(
        &self,
        code_sha256: &str,
        client_id: &str,
        redirect_uri: &str,
        code_challenge: &str,
        subject: &str,
        scopes: &str,
        expires_at: i64,
    ) -> Result<(), DbError> {
        let _ = self.conn.execute(
            "DELETE FROM oauth_auth_codes WHERE expires_at < ?1",
            params![unix_now()],
        );
        self.conn.execute(
            "INSERT INTO oauth_auth_codes (
                code_sha256, client_id, redirect_uri, code_challenge, subject, scopes, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                code_sha256,
                client_id,
                redirect_uri,
                code_challenge,
                subject,
                scopes,
                expires_at
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn exchange_auth_code_atomic(
        &self,
        code_sha256: &str,
        req_client_id: &str,
        client_secret: Option<&str>,
        redirect_uri: &str,
        verifier: &str,
        access_hash: &str,
        refresh_hash: &str,
        now: i64,
    ) -> Result<String, (StatusCode, &'static str, &'static str)> {
        if self.conn.execute("SAVEPOINT oauth_exch_code", []).is_err() {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "db error",
            ));
        }
        let outcome: Result<String, (StatusCode, &'static str, &'static str)> = (|| {
            let row = self
                .conn
                .query_row(
                    "SELECT client_id, redirect_uri, code_challenge, subject, scopes, expires_at
                     FROM oauth_auth_codes WHERE code_sha256 = ?1",
                    params![code_sha256],
                    |r| {
                        Ok(AuthCodeRow {
                            client_id: r.get(0)?,
                            redirect_uri: r.get(1)?,
                            code_challenge: r.get(2)?,
                            subject: r.get(3)?,
                            scopes: r.get(4)?,
                            expires_at: r.get(5)?,
                        })
                    },
                )
                .optional()
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "db error",
                    )
                })?
                .ok_or((
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "invalid or used code",
                ))?;

            let has_sec = self.client_has_secret(&row.client_id).map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "db error",
                )
            })?;
            let sec_ok = self
                .verify_client_secret(&row.client_id, client_secret)
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "db error",
                    )
                })?;
            if !sec_ok {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "invalid client_secret",
                ));
            }
            if row.expires_at < now {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "authorization code expired",
                ));
            }
            if !req_client_id.is_empty() && row.client_id != req_client_id {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "client_id mismatch",
                ));
            }
            if (!row.redirect_uri.is_empty() || !redirect_uri.is_empty())
                && row.redirect_uri != redirect_uri
            {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "redirect_uri mismatch",
                ));
            }
            if !row.code_challenge.is_empty() {
                if verifier.is_empty() {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "missing code_verifier",
                    ));
                }
                let computed = pkce_s256_challenge(verifier);
                if !constant_time_eq(computed.as_bytes(), row.code_challenge.as_bytes()) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "PKCE verification failed",
                    ));
                }
            } else if !has_sec || req_client_id.is_empty() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "missing code_verifier",
                ));
            }

            let deleted = self
                .conn
                .execute(
                    "DELETE FROM oauth_auth_codes WHERE code_sha256 = ?1",
                    params![code_sha256],
                )
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "db error",
                    )
                })?;
            if deleted != 1 {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "invalid or used code",
                ));
            }
            self.insert_token_pair(
                access_hash,
                refresh_hash,
                &row.client_id,
                &row.subject,
                &row.scopes,
                now + ACCESS_TOKEN_TTL_SECS,
                now + REFRESH_TOKEN_TTL_SECS,
                now,
            )
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "failed to persist tokens",
                )
            })?;
            Ok(row.scopes)
        })();
        match outcome {
            Ok(scopes) => {
                if self
                    .conn
                    .execute("RELEASE SAVEPOINT oauth_exch_code", [])
                    .is_err()
                {
                    let _ = self
                        .conn
                        .execute("ROLLBACK TO SAVEPOINT oauth_exch_code", []);
                    let _ = self.conn.execute("RELEASE SAVEPOINT oauth_exch_code", []);
                    return Err((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "failed to commit token exchange",
                    ));
                }
                Ok(scopes)
            }
            Err(e) => {
                let _ = self
                    .conn
                    .execute("ROLLBACK TO SAVEPOINT oauth_exch_code", []);
                let _ = self.conn.execute("RELEASE SAVEPOINT oauth_exch_code", []);
                Err(e)
            }
        }
    }

    fn exchange_refresh_token_atomic(
        &self,
        refresh_sha256: &str,
        req_client_id: &str,
        client_secret: Option<&str>,
        access_hash: &str,
        new_refresh_hash: &str,
        now: i64,
    ) -> Result<String, (StatusCode, &'static str, &'static str)> {
        if self
            .conn
            .execute("SAVEPOINT oauth_exch_refresh", [])
            .is_err()
        {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "db error",
            ));
        }
        let outcome: Result<String, (StatusCode, &'static str, &'static str)> = (|| {
            let (cid, subject, scopes): (String, String, String) = self
                .conn
                .query_row(
                    "SELECT client_id, subject, scopes FROM oauth_tokens
                     WHERE token_sha256 = ?1 AND kind = 'refresh' AND expires_at >= ?2",
                    params![refresh_sha256, now],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "db error",
                    )
                })?
                .ok_or((
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "invalid or expired refresh_token",
                ))?;

            let sec_ok = self
                .verify_client_secret(&cid, client_secret)
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "db error",
                    )
                })?;
            if !sec_ok {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "invalid client_secret",
                ));
            }
            if !req_client_id.is_empty() && cid != req_client_id {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "client_id mismatch",
                ));
            }
            let deleted = self
                .conn
                .execute(
                    "DELETE FROM oauth_tokens WHERE token_sha256 = ?1 AND kind = 'refresh'",
                    params![refresh_sha256],
                )
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "db error",
                    )
                })?;
            if deleted != 1 {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "invalid or expired refresh_token",
                ));
            }
            self.insert_token_pair(
                access_hash,
                new_refresh_hash,
                &cid,
                &subject,
                &scopes,
                now + ACCESS_TOKEN_TTL_SECS,
                now + REFRESH_TOKEN_TTL_SECS,
                now,
            )
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "failed to persist tokens",
                )
            })?;
            Ok(scopes)
        })();
        match outcome {
            Ok(scopes) => {
                if self
                    .conn
                    .execute("RELEASE SAVEPOINT oauth_exch_refresh", [])
                    .is_err()
                {
                    let _ = self
                        .conn
                        .execute("ROLLBACK TO SAVEPOINT oauth_exch_refresh", []);
                    let _ = self
                        .conn
                        .execute("RELEASE SAVEPOINT oauth_exch_refresh", []);
                    return Err((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "failed to commit refresh exchange",
                    ));
                }
                Ok(scopes)
            }
            Err(e) => {
                let _ = self
                    .conn
                    .execute("ROLLBACK TO SAVEPOINT oauth_exch_refresh", []);
                let _ = self
                    .conn
                    .execute("RELEASE SAVEPOINT oauth_exch_refresh", []);
                Err(e)
            }
        }
    }

    #[cfg(test)]
    fn consume_auth_code(&self, code_sha256: &str) -> Result<Option<AuthCodeRow>, DbError> {
        self.conn
            .query_row(
                "DELETE FROM oauth_auth_codes
                 WHERE code_sha256 = ?1
                 RETURNING client_id, redirect_uri, code_challenge, subject, scopes, expires_at",
                params![code_sha256],
                |r| {
                    Ok(AuthCodeRow {
                        client_id: r.get(0)?,
                        redirect_uri: r.get(1)?,
                        code_challenge: r.get(2)?,
                        subject: r.get(3)?,
                        scopes: r.get(4)?,
                        expires_at: r.get(5)?,
                    })
                },
            )
            .optional()
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_token_pair(
        &self,
        access_hash: &str,
        refresh_hash: &str,
        client_id: &str,
        subject: &str,
        scopes: &str,
        access_expires_at: i64,
        refresh_expires_at: i64,
        now: i64,
    ) -> Result<(), DbError> {
        self.conn.execute("SAVEPOINT oauth_issue_pair", [])?;
        let res = (|| -> Result<(), DbError> {
            let _ = self.conn.execute(
                "DELETE FROM oauth_tokens WHERE expires_at < ?1",
                params![now],
            );
            self.conn.execute(
                "INSERT INTO oauth_tokens (token_sha256, kind, client_id, subject, scopes, expires_at, created_at)
                 VALUES (?1, 'access', ?2, ?3, ?4, ?5, ?6)",
                params![access_hash, client_id, subject, scopes, access_expires_at, now],
            )?;
            self.conn.execute(
                "INSERT INTO oauth_tokens (token_sha256, kind, client_id, subject, scopes, expires_at, created_at)
                 VALUES (?1, 'refresh', ?2, ?3, ?4, ?5, ?6)",
                params![refresh_hash, client_id, subject, scopes, refresh_expires_at, now],
            )?;
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.conn
                    .execute("RELEASE SAVEPOINT oauth_issue_pair", [])?;
                Ok(())
            }
            Err(err) => {
                let _ = self
                    .conn
                    .execute("ROLLBACK TO SAVEPOINT oauth_issue_pair", []);
                let _ = self.conn.execute("RELEASE SAVEPOINT oauth_issue_pair", []);
                Err(err)
            }
        }
    }

    fn validate_access_token(
        &self,
        token_sha256: &str,
        now: i64,
    ) -> Result<Option<String>, DbError> {
        let found: Option<String> = self
            .conn
            .query_row(
                "SELECT scopes FROM oauth_tokens
                 WHERE token_sha256 = ?1 AND kind = 'access' AND expires_at >= ?2",
                params![token_sha256, now],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found)
    }

    #[cfg(test)]
    fn consume_refresh_token(
        &self,
        token_sha256: &str,
        now: i64,
    ) -> Result<Option<(String, String, String)>, DbError> {
        self.conn
            .query_row(
                "DELETE FROM oauth_tokens
                 WHERE token_sha256 = ?1 AND kind = 'refresh' AND expires_at >= ?2
                 RETURNING client_id, subject, scopes",
                params![token_sha256, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
    }
}

fn ensure_allow_space_scope_column(conn: &Connection) -> Result<(), DbError> {
    let mut stmt = conn.prepare("PRAGMA table_info(oauth_clients)")?;
    let mut has_col = false;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let col_name: String = row.get(1)?;
        if col_name == "allow_space_scope" {
            has_col = true;
            break;
        }
    }
    if !has_col {
        conn.execute(
            "ALTER TABLE oauth_clients ADD COLUMN allow_space_scope INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

fn ensure_is_static_column(conn: &Connection) -> Result<(), DbError> {
    let mut stmt = conn.prepare("PRAGMA table_info(oauth_clients)")?;
    let mut has_col = false;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let col_name: String = row.get(1)?;
        if col_name == "is_static" {
            has_col = true;
            break;
        }
    }
    if !has_col {
        conn.execute(
            "ALTER TABLE oauth_clients ADD COLUMN is_static INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

fn ensure_scopes_column(conn: &Connection, table: &str) -> Result<(), DbError> {
    let pragma_sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma_sql)?;
    let mut has_scopes = false;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let col_name: String = row.get(1)?;
        if col_name == "scopes" {
            has_scopes = true;
            break;
        }
    }
    if !has_scopes {
        let alter_sql = format!(
            "ALTER TABLE {table} ADD COLUMN scopes TEXT NOT NULL DEFAULT 'mcp offline_access'"
        );
        conn.execute(&alter_sql, [])?;
    }
    Ok(())
}

fn resolve_oidc_config(args: &ServeArgs) -> Result<Option<OidcUpstreamConfig>, CliError> {
    let Some(raw_issuer) = args
        .oidc_issuer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let issuer = raw_issuer.trim_end_matches('/').to_string();
    let client_id = args
        .oidc_client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CliError::Usage("--oidc-client-id is required when --oidc-issuer is set".to_string())
        })?
        .to_string();
    let client_secret = resolve_secret_from_file_or_env(
        args.oidc_client_secret_file.as_deref(),
        &args.oidc_client_secret_env,
    )?
    .ok_or_else(|| {
        CliError::Usage(format!(
            "OIDC client secret missing: provide --oidc-client-secret-file or set {}",
            args.oidc_client_secret_env
        ))
    })?;

    let discovery_url = format!("{issuer}/.well-known/openid-configuration");
    let discovered: Option<OidcDiscoveryDoc> =
        match fc_ai::try_build_http_client(Duration::from_secs(5), Duration::from_secs(10)) {
            Ok(http_client) => {
                let disc_req = http_client.get(&discovery_url);
                fc_ai::block_on_io(async move {
                    let resp = disc_req
                        .send()
                        .await
                        .and_then(reqwest::Response::error_for_status)
                        .map_err(|e| e.to_string())?;
                    let bytes =
                        fc_ai::read_response_bytes_limited(resp, MAX_OIDC_RESPONSE_BYTES).await?;
                    serde_json::from_slice::<OidcDiscoveryDoc>(&bytes).map_err(|e| e.to_string())
                })
                .ok()
            }
            Err(_) => None,
        };

    let (authorization_endpoint, token_endpoint, userinfo_endpoint) = match discovered {
        Some(doc) => (
            doc.authorization_endpoint,
            doc.token_endpoint,
            doc.userinfo_endpoint
                .unwrap_or_else(|| format!("{issuer}/api/oidc/userinfo")),
        ),
        None => (
            format!("{issuer}/api/oidc/authorization"),
            format!("{issuer}/api/oidc/token"),
            format!("{issuer}/api/oidc/userinfo"),
        ),
    };

    Ok(Some(OidcUpstreamConfig {
        issuer,
        client_id,
        client_secret,
        required_group: args
            .oidc_required_group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        allowed_sub: args
            .oidc_allowed_sub
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        authorization_endpoint,
        token_endpoint,
        userinfo_endpoint,
    }))
}

async fn verify_upstream_oidc_code(
    oidc: &OidcUpstreamConfig,
    code: &str,
    callback_uri: &str,
    code_verifier: &str,
) -> Result<String, (StatusCode, String)> {
    // RFC 6749 §2.3.1: use client_secret_basic only; never send client_secret in both Basic auth and form body
    // (Ory Fosite / Authelia strictly rejects dual client authentication methods).
    let form_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", code)
        .append_pair("redirect_uri", callback_uri)
        .append_pair("code_verifier", code_verifier)
        .finish();

    let encoded_id: String =
        url::form_urlencoded::byte_serialize(oidc.client_id.as_bytes()).collect();
    let encoded_secret: String =
        url::form_urlencoded::byte_serialize(oidc.client_secret.as_bytes()).collect();
    let basic = BASE64_STD.encode(format!("{encoded_id}:{encoded_secret}"));
    let client = fc_ai::try_build_http_client(Duration::from_secs(5), Duration::from_secs(15))
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to initialize upstream OIDC HTTP client".to_string(),
            )
        })?;
    let token_resp = client
        .post(&oidc.token_endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Authorization", format!("Basic {basic}"))
        .body(form_body.into_bytes())
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "upstream OIDC token exchange failed".to_string(),
            )
        })?;

    let token_bytes = fc_ai::read_response_bytes_limited(token_resp, MAX_OIDC_RESPONSE_BYTES)
        .await
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "upstream OIDC token response exceeded limit or failed".to_string(),
            )
        })?;
    let token_json: Value = serde_json::from_slice(&token_bytes).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "invalid upstream OIDC token JSON".to_string(),
        )
    })?;

    let access_token = token_json
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "missing access_token from upstream OIDC".to_string(),
            )
        })?;

    let userinfo_resp = client
        .get(&oidc.userinfo_endpoint)
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "upstream OIDC userinfo lookup failed".to_string(),
            )
        })?;

    let userinfo_bytes = fc_ai::read_response_bytes_limited(userinfo_resp, MAX_OIDC_RESPONSE_BYTES)
        .await
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "upstream OIDC userinfo response exceeded limit or failed".to_string(),
            )
        })?;
    let userinfo: Value = serde_json::from_slice(&userinfo_bytes).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "invalid upstream OIDC userinfo JSON".to_string(),
        )
    })?;

    let username = userinfo
        .get("preferred_username")
        .and_then(Value::as_str)
        .or_else(|| userinfo.get("sub").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    let sub = userinfo
        .get("sub")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    if username.is_empty() && sub.is_empty() {
        return Err((
            StatusCode::FORBIDDEN,
            "upstream userinfo missing identity subject".to_string(),
        ));
    }

    if let Some(ref req_group) = oidc.required_group {
        let in_group = userinfo
            .get("groups")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(|g| g == req_group));
        if !in_group {
            return Err((
                StatusCode::FORBIDDEN,
                "authenticated user is not in required group".to_string(),
            ));
        }
    }

    if let Some(ref allowed) = oidc.allowed_sub
        && username != *allowed
        && sub != allowed
    {
        return Err((
            StatusCode::FORBIDDEN,
            "authenticated user is not allowed for this memory store".to_string(),
        ));
    }

    Ok(if username.is_empty() {
        sub.to_string()
    } else {
        username
    })
}

fn default_gemini_redirect_uris() -> Vec<String> {
    vec![
        // Google / Gemini Connected Apps
        "https://vertexaisearch.cloud.google.com/oauth-redirect".to_string(),
        "https://oauth-redirect.googleusercontent.com/".to_string(),
        "https://oauth-redirect-sandbox.googleusercontent.com/".to_string(),
        "https://oauth-redirect-test.googleusercontent.com/".to_string(),
        "https://oauth-redirect-*.googleusercontent.com/".to_string(),
        "https://gemini.google.com/".to_string(),
        "https://*.google.com/".to_string(),
        // Anthropic / Claude (claude.ai, claude.com, Claude Desktop)
        "https://*.claude.ai/".to_string(),
        "https://*.claude.com/".to_string(),
        "claude://".to_string(),
        // OpenAI / ChatGPT & Codex (chatgpt.com, openai.com, Desktop)
        "https://*.chatgpt.com/".to_string(),
        "https://*.openai.com/".to_string(),
        "chatgpt://".to_string(),
        "codex://".to_string(),
        // xAI / Grok & Grok Build / Grok Bot
        "https://*.grok.com/".to_string(),
        "https://*.x.ai/".to_string(),
        "https://*.x.com/".to_string(),
        "grok://".to_string(),
        "grokbot://".to_string(),
        "sand://".to_string(),
        "cursor://".to_string(),
        // RFC 8252 §7.3 loopback callbacks for local CLI / desktop MCP clients
        "http://127.0.0.1/".to_string(),
        "http://localhost/".to_string(),
        "http://[::1]/".to_string(),
    ]
}

fn log_rejected_redirect_uri(endpoint: &str, candidate: &str) {
    if let Ok(parsed) = url::Url::parse(candidate) {
        let host = parsed.host_str().unwrap_or("<none>");
        eprintln!(
            "fireclick serve ({endpoint}): rejected redirect_uri {}://{}{}",
            parsed.scheme(),
            host,
            parsed.path()
        );
    } else {
        eprintln!("fireclick serve ({endpoint}): rejected malformed redirect_uri");
    }
}

fn is_known_native_app_scheme(scheme: &str) -> bool {
    matches!(
        scheme,
        "claude" | "chatgpt" | "codex" | "grok" | "grokbot" | "sand" | "cursor"
    )
}

fn is_redirect_uri_allowed(candidate: &str, allowlist: &[String]) -> bool {
    let Ok(parsed) = url::Url::parse(candidate) else {
        return false;
    };
    if parsed.fragment().is_some() {
        return false;
    }
    let scheme = parsed.scheme();
    let is_https = scheme == "https";
    let is_loopback_http =
        scheme == "http" && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    let is_native_scheme = is_known_native_app_scheme(scheme)
        && (!parsed.host_str().unwrap_or("").is_empty() || !parsed.path().is_empty());
    if !is_https && !is_loopback_http && !is_native_scheme {
        return false;
    }
    let host = parsed.host_str().unwrap_or("");

    allowlist.iter().any(|allowed| {
        if is_native_scheme
            && let Some(allowed_scheme) = allowed.strip_suffix("://")
            && allowed_scheme.eq_ignore_ascii_case(scheme)
        {
            return true;
        }
        if is_loopback_http
            && matches!(
                (allowed.trim_end_matches('/'), host),
                ("http://127.0.0.1", "127.0.0.1")
                    | ("http://localhost", "localhost")
                    | ("http://[::1]", "[::1]")
            )
        {
            return true;
        }
        if let Some(domain) = allowed
            .strip_prefix("https://*.")
            .and_then(|s| s.strip_suffix('/'))
        {
            return is_https
                && (host.eq_ignore_ascii_case(domain)
                    || (host.len() > domain.len()
                        && host
                            .to_ascii_lowercase()
                            .ends_with(&format!(".{}", domain.to_ascii_lowercase()))));
        }
        if let Some(rest) = allowed
            .strip_prefix("https://")
            .and_then(|s| s.strip_suffix('/'))
            && let Some((h_prefix, h_suffix)) = rest.split_once('*')
        {
            let lower = host.to_ascii_lowercase();
            if is_https
                && lower.len() >= h_prefix.len() + h_suffix.len()
                && lower.starts_with(&h_prefix.to_ascii_lowercase())
                && lower.ends_with(&h_suffix.to_ascii_lowercase())
            {
                let mid = &lower[h_prefix.len()..lower.len() - h_suffix.len()];
                return !mid.is_empty() && !mid.contains('.');
            }
            return false;
        }
        if allowed.ends_with('/') {
            candidate.starts_with(allowed)
        } else {
            candidate == allowed
        }
    })
}

fn resolve_secret_from_file_or_env(
    file_path: Option<&Path>,
    env_key: &str,
) -> Result<Option<String>, CliError> {
    if let Some(p) = file_path {
        let raw = fs::read_to_string(p).map_err(|e| {
            CliError::Usage(format!("unable to read secret file '{}': {e}", p.display()))
        })?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_string()));
        }
    }
    if let Ok(val) = std::env::var(env_key) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_string()));
        }
    }
    Ok(None)
}

fn parse_json_bytes_rejecting_duplicate_keys(body: &[u8]) -> Result<Value, String> {
    let raw = std::str::from_utf8(body).map_err(|e| format!("invalid UTF-8 JSON body: {e}"))?;
    fc_core::parse_json_value_rejecting_duplicate_keys(raw)
}

fn parse_token_request_params(headers: &HeaderMap, body: &Bytes) -> BTreeMap<String, String> {
    let ctype = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ctype.contains("application/json") {
        if let Ok(Value::Object(obj)) = parse_json_bytes_rejecting_duplicate_keys(body) {
            let mut out = BTreeMap::new();
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    out.insert(k, s.to_string());
                }
            }
            return out;
        }
        return BTreeMap::new();
    }

    url::form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn extract_basic_auth_client(headers: &HeaderMap) -> (Option<String>, Option<String>) {
    let Some(raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return (None, None);
    };
    let Some(b64) = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))
    else {
        return (None, None);
    };
    let Ok(decoded) = BASE64_STD.decode(b64.trim()) else {
        return (None, None);
    };
    let Ok(text) = String::from_utf8(decoded) else {
        return (None, None);
    };
    let Some((id, sec)) = text.split_once(':') else {
        return (None, None);
    };
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let decode_part = |s: &str| -> String {
        let bytes = s.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                out.push((hi << 4) | lo);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap_or_else(|_| s.to_string())
    };
    (Some(decode_part(id)), Some(decode_part(sec)))
}

fn pkce_s256_challenge(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    BASE64_URL.encode(hasher.finalize())
}

fn random_token_url_safe(num_bytes: usize) -> Result<String, getrandom::Error> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf)?;
    Ok(BASE64_URL.encode(buf))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn unix_now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let payload = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = (status, payload).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

fn json_no_store_response(status: StatusCode, body: &Value) -> Response {
    let mut resp = json_response(status, body);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    json_no_store_response(
        status,
        &json!({
            "error": error,
            "error_description": description,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fc_core::{FireclickHome, ResolvedConfig};
    use tempfile::TempDir;

    #[tokio::test]
    async fn full_oauth21_pkce_dcr_oidc_and_streamable_http_mcp_lifecycle()
    -> Result<(), Box<dyn std::error::Error>> {
        // 1. Mock upstream OIDC server (simulating an Authelia OIDC provider at `auth.example.com` with `admins` group check)
        let active_oidc_groups = Arc::new(Mutex::new(vec!["admins".to_string()]));
        let groups_for_mock = Arc::clone(&active_oidc_groups);

        let mock_oidc = Router::new()
            .route(
                "/api/oidc/token",
                post(|headers: HeaderMap, body: Bytes| async move {
                    let params = parse_token_request_params(&headers, &body);
                    let has_basic = headers.contains_key(header::AUTHORIZATION);
                    if !has_basic || params.contains_key("client_secret") {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            &json!({
                                "error": "invalid_request",
                                "error_description": "RFC 6749 §2.3.1 requires single client_secret_basic method"
                            }),
                        );
                    }
                    json_response(
                        StatusCode::OK,
                        &json!({
                            "access_token": "upstream-oidc-tok-123",
                            "token_type": "Bearer"
                        }),
                    )
                }),
            )
            .route(
                "/api/oidc/userinfo",
                get(move || {
                    let grp = groups_for_mock
                        .lock()
                        .map_or_default(|g| g.clone());
                    async move {
                        json_response(
                            StatusCode::OK,
                            &json!({
                                "sub": "user-1",
                                "preferred_username": "owner",
                                "groups": grp,
                            }),
                        )
                    }
                }),
            );

        let oidc_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let oidc_addr = oidc_listener.local_addr()?;
        tokio::spawn(async move {
            let _ = axum::serve(oidc_listener, mock_oidc).await;
        });

        // 2. Temporary vault + isolated FIRECLICK_HOME
        let tmp = TempDir::new()?;
        let home_dir = tmp.path().join("home");
        let vault_dir = tmp.path().join("vault");
        fs::create_dir_all(vault_dir.join(".fireclick"))?;
        fs::write(
            vault_dir.join(".fireclick/config.toml"),
            "layers = [\"knowledge\", \"tasks\"]\n[docs]\nenabled = true\ninbox_dir = \"_inbox\"\nwritable_dirs = [\"_inbox\"]\n",
        )?;
        fs::create_dir_all(vault_dir.join("recipes"))?;
        fs::create_dir_all(vault_dir.join("_inbox"))?;
        let long_notes =
            "Stretch and fold every 30 minutes during the first two hours.\n".repeat(90);
        fs::write(
            vault_dir.join("recipes/sourdough.md"),
            format!(
                "# Country Sourdough\n\nFerment bulk dough at 78F for 4 hours.\n\n{long_notes}"
            ),
        )?;

        let fc_home = FireclickHome::from_path(&home_dir);
        let mut cfg = ResolvedConfig::load_for_home(&vault_dir, &fc_home, &|_| None)?;
        cfg.embeddings.provider = "deterministic".to_string();
        cfg.docs.enabled = true;
        cfg.layers = vec![fc_core::Layer::Knowledge, fc_core::Layer::Tasks];

        let store = fc_core::KnowledgeStore::open(&cfg.workspace.store_db_path)?;
        let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
        let mut rt = AppRuntime {
            home: fc_home,
            config: cfg,
            store,
            sessions,
            embed_warning: None,
            defer_projection_sync: false,
            in_transaction: false,
            suppress_global_memory: true,
            skill_catalog_cache: Mutex::new(None),
        };
        let _ = rt.docs_index_command(false, false)?;

        let mcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mcp_addr = mcp_listener.local_addr()?;
        let public_base = format!("http://{mcp_addr}");
        let oauth_store = OAuthStore::open(&tmp.path().join("oauth.db"))?;
        let space_enroll_tok = "server-space-enrollment-secret-42";
        // Pre-provision a static confidential Space OAuth client using the exact loopback list
        // registered by `run_serve_command` (`R3-M1`).
        let static_cid = "fireclick-mac-preprovisioned";
        let static_secret = "preprovisioned-client-secret-xyz";
        oauth_store.upsert_static_client(
            static_cid,
            &sha256_hex(static_secret.as_bytes()),
            &[
                "http://127.0.0.1/".to_string(),
                "http://localhost/".to_string(),
                "http://[::1]/".to_string(),
            ],
            true,
        )?;

        let state = ServerState {
            runtime: Arc::new(Mutex::new(rt)),
            oauth: Arc::new(Mutex::new(oauth_store)),
            mcp_sessions: Arc::new(Mutex::new(HashMap::new())),
            request_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            oauth_register_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_REGISTER_BURST,
                OAUTH_REGISTER_REFILL_PER_SEC,
            ))),
            oauth_authorize_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_AUTHORIZE_BURST,
                OAUTH_AUTHORIZE_REFILL_PER_SEC,
            ))),
            oauth_token_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_TOKEN_BURST,
                OAUTH_TOKEN_REFILL_PER_SEC,
            ))),
            public_base_url: public_base.clone(),
            oidc: Some(OidcUpstreamConfig {
                issuer: format!("http://{oidc_addr}"),
                client_id: "memory".to_string(),
                client_secret: "top-secret-oidc".to_string(),
                required_group: Some("admins".to_string()),
                allowed_sub: Some("owner".to_string()),
                authorization_endpoint: format!("http://{oidc_addr}/api/oidc/authorization"),
                token_endpoint: format!("http://{oidc_addr}/api/oidc/token"),
                userinfo_endpoint: format!("http://{oidc_addr}/api/oidc/userinfo"),
            }),
            static_bearer_sha256: None,
            space_enrollment_sha256: Some(sha256_hex(space_enroll_tok.as_bytes())),
            allowed_redirect_uris: default_gemini_redirect_uris(),
            insecure_no_auth: false,
        };

        tokio::spawn(async move {
            let _ = axum::serve(mcp_listener, build_router(state)).await;
        });

        let http = fc_ai::build_http_client(Duration::from_secs(5), Duration::from_secs(10));

        // 3. Unauthenticated POST /mcp returns 401 + RFC 9728 WWW-Authenticate resource_metadata
        let unauth_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Content-Type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await?;
        assert_eq!(unauth_resp.status().as_u16(), 401);

        // 4. Dynamic Client Registration rejects evil redirect_uri and accepts Gemini's redirect_uri
        let bad = http
            .post(format!("{public_base}/oauth/register"))
            .header("Content-Type", "application/json")
            .body(r#"{"redirect_uris":["https://evil.example/cb"]}"#)
            .send()
            .await?;
        assert_eq!(bad.status().as_u16(), 400);

        let good = http
            .post(format!("{public_base}/oauth/register"))
            .header("Content-Type", "application/json")
            .body(r#"{"client_name":"Gemini","redirect_uris":["https://vertexaisearch.cloud.google.com/oauth-redirect"],"token_endpoint_auth_method":"none"}"#)
            .send()
            .await?;
        assert_eq!(good.status().as_u16(), 201);
        let reg_body: Value = good.json().await?;
        let client_id = reg_body["client_id"].as_str().unwrap_or("").to_string();
        assert!(!client_id.is_empty());

        // 5. Full PKCE S256 authorize -> callback -> token exchange (+ non-admin group rejection check)
        let verifier = "gemini-pkce-verifier-0123456789abcdef0123456789abcdef";
        let challenge = pkce_s256_challenge(verifier);

        fc_ai::ensure_rustls_pq_provider();
        let no_redir_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;

        let auth_url = format!(
            "{public_base}/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri={}&state=gem-state-1&code_challenge={challenge}&code_challenge_method=S256",
            "https%3A%2F%2Fvertexaisearch.cloud.google.com%2Foauth-redirect"
        );
        let auth_resp = no_redir_client.get(&auth_url).send().await?;
        assert_eq!(auth_resp.status().as_u16(), 307);
        let loc = auth_resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let parsed_up = url::Url::parse(loc)?;
        let upstream_state = parsed_up
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map_or_default(|(_, v)| v.into_owned());

        // Negative control: non-admin user (e.g. `users`) is denied with 403
        if let Ok(mut g) = active_oidc_groups.lock() {
            *g = vec!["users".to_string()];
        }
        let denied_cb = no_redir_client
            .get(format!(
                "{public_base}/oauth/callback?code=up-code-1&state={upstream_state}"
            ))
            .send()
            .await?;
        assert_eq!(denied_cb.status().as_u16(), 403);

        // Restore `admins` group and run a fresh authorization flow
        if let Ok(mut g) = active_oidc_groups.lock() {
            *g = vec!["admins".to_string()];
        }
        let auth_resp2 = no_redir_client.get(&auth_url).send().await?;
        let loc2 = auth_resp2
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let upstream_state2 = url::Url::parse(loc2)?
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map_or_default(|(_, v)| v.into_owned());

        let cb_resp = no_redir_client
            .get(format!(
                "{public_base}/oauth/callback?code=up-code-2&state={upstream_state2}"
            ))
            .send()
            .await?;
        assert_eq!(cb_resp.status().as_u16(), 307);
        let gem_redir = cb_resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let downstream_code = url::Url::parse(gem_redir)?
            .query_pairs()
            .find(|(k, _)| k == "code")
            .map_or_default(|(_, v)| v.into_owned());

        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &downstream_code)
            .append_pair("client_id", &client_id)
            .append_pair(
                "redirect_uri",
                "https://vertexaisearch.cloud.google.com/oauth-redirect",
            )
            .append_pair("code_verifier", verifier)
            .finish();

        let tok_resp = http
            .post(format!("{public_base}/oauth/token"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form.into_bytes())
            .send()
            .await?;
        let tok_json: Value = tok_resp.json().await?;
        let access_token = tok_json["access_token"].as_str().unwrap_or("").to_string();
        assert!(!access_token.is_empty());

        // 6. Authenticated Streamable HTTP MCP: initialize (workspace-locked), tools/list (annotations), tools/call (vault search)
        let auth_hdr = format!("Bearer {access_token}");
        let init_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","rootUri":"file:///tmp"}}"#)
            .send()
            .await?;
        let session_id = init_resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing mcp-session-id header")?
            .to_string();
        let init_json: Value = init_resp.json().await?;
        assert_eq!(init_json["result"]["protocolVersion"], "2025-11-25");
        let instructions = init_json["result"]["instructions"].as_str().unwrap_or("");
        assert!(
            instructions.contains("indexed Markdown documents")
                && instructions.contains("fc_search")
                && instructions.contains("fc_docs_read")
                && instructions.contains("fc_batch"),
            "expected 4-tool remote server instructions, got: {instructions}"
        );
        assert_eq!(
            init_json["result"]["capabilities"]["tools"]["listChanged"],
            false
        );

        // Consumer OAuth token ("mcp offline_access") MUST get 403 Forbidden on /v1/space and /v1/space/info
        let forbidden_info = http
            .get(format!("{public_base}/v1/space/info"))
            .header("Authorization", &auth_hdr)
            .send()
            .await?;
        assert_eq!(forbidden_info.status().as_u16(), 403);
        let forbidden_op = http
            .post(format!("{public_base}/v1/space"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .body(r#"{"op":{"type":"space_info"}}"#)
            .send()
            .await?;
        assert_eq!(forbidden_op.status().as_u16(), 403);

        // Loopback CLI OAuth flow WITH server-controlled RFC 7591 enrollment token receives
        // `space` scope and succeeds on /v1/space.
        let cli_reg = http
            .post(format!("{public_base}/oauth/register"))
            .header("Authorization", format!("Bearer {space_enroll_tok}"))
            .header("Content-Type", "application/json")
            .body(r#"{"client_name":"fireclick-cli","redirect_uris":["http://127.0.0.1:43210/callback"],"token_endpoint_auth_method":"none"}"#)
            .send()
            .await?;
        assert_eq!(cli_reg.status().as_u16(), 201);
        let cli_reg_json: Value = cli_reg.json().await?;
        let cli_cid = cli_reg_json["client_id"].as_str().unwrap_or("").to_string();
        let cli_verifier = "cli-loopback-pkce-verifier-0123456789abcdef0123456789";
        let cli_challenge = pkce_s256_challenge(cli_verifier);
        let cli_auth_resp = no_redir_client
            .get(format!(
                "{public_base}/oauth/authorize?response_type=code&client_id={cli_cid}&redirect_uri={}&scope=mcp%20space%20offline_access&state=cli-s1&code_challenge={cli_challenge}&code_challenge_method=S256",
                "http%3A%2F%2F127.0.0.1%3A43210%2Fcallback"
            ))
            .send()
            .await?;
        assert_eq!(cli_auth_resp.status().as_u16(), 307);
        let cli_up_state = url::Url::parse(
            cli_auth_resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )?
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map_or_default(|(_, v)| v.into_owned());
        let cli_cb = no_redir_client
            .get(format!(
                "{public_base}/oauth/callback?code=up-cli-1&state={cli_up_state}"
            ))
            .send()
            .await?;
        let cli_code = url::Url::parse(
            cli_cb
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )?
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map_or_default(|(_, v)| v.into_owned());
        let cli_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &cli_code)
            .append_pair("client_id", &cli_cid)
            .append_pair("redirect_uri", "http://127.0.0.1:43210/callback")
            .append_pair("code_verifier", cli_verifier)
            .finish();
        let cli_tok_json: Value = http
            .post(format!("{public_base}/oauth/token"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(cli_form.into_bytes())
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(cli_tok_json["scope"], "mcp space offline_access");
        let cli_access = cli_tok_json["access_token"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let space_info_resp = http
            .get(format!("{public_base}/v1/space/info"))
            .header("Authorization", format!("Bearer {cli_access}"))
            .send()
            .await?;
        assert_eq!(space_info_resp.status().as_u16(), 200);
        let space_info_json: Value = space_info_resp.json().await?;
        assert_eq!(space_info_json["docs_enabled"], true);

        // H3: Unregistered client_id MUST be rejected on /oauth/authorize (400 invalid_client),
        // and non-CLI loopback apps MUST NOT receive `space` scope!
        let unreg_auth = no_redir_client
            .get(format!(
                "{public_base}/oauth/authorize?response_type=code&client_id=unregistered-cid&redirect_uri={}&scope=mcp%20space&code_challenge={cli_challenge}&code_challenge_method=S256",
                "http%3A%2F%2F127.0.0.1%3A43210%2Fcallback"
            ))
            .send()
            .await?;
        assert_eq!(
            unreg_auth.status().as_u16(),
            400,
            "unregistered client_id must be rejected on /oauth/authorize"
        );
        // R2-H2: Unauthenticated DCR declaring IDENTICAL `client_name: "fireclick-cli"` +
        // loopback redirect MUST NOT receive `space` scope (client metadata cannot elevate tier!).
        let other_loop_reg: Value = http
            .post(format!("{public_base}/oauth/register"))
            .header("Content-Type", "application/json")
            .body(r#"{"client_name":"fireclick-cli","redirect_uris":["http://127.0.0.1:43211/callback"],"token_endpoint_auth_method":"none"}"#)
            .send()
            .await?
            .json()
            .await?;
        let other_cid = other_loop_reg["client_id"].as_str().unwrap_or("");
        let other_auth = no_redir_client
            .get(format!(
                "{public_base}/oauth/authorize?response_type=code&client_id={other_cid}&redirect_uri={}&scope=mcp%20space%20offline_access&state=o1&code_challenge={cli_challenge}&code_challenge_method=S256",
                "http%3A%2F%2F127.0.0.1%3A43211%2Fcallback"
            ))
            .send()
            .await?;
        let other_up_state = url::Url::parse(
            other_auth
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )?
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map_or_default(|(_, v)| v.into_owned());
        let other_cb = no_redir_client
            .get(format!(
                "{public_base}/oauth/callback?code=up-other-1&state={other_up_state}"
            ))
            .send()
            .await?;
        let other_code = url::Url::parse(
            other_cb
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )?
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map_or_default(|(_, v)| v.into_owned());
        let other_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &other_code)
            .append_pair("client_id", other_cid)
            .append_pair("redirect_uri", "http://127.0.0.1:43211/callback")
            .append_pair("code_verifier", cli_verifier)
            .finish();
        let other_tok: Value = http
            .post(format!("{public_base}/oauth/token"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(other_form.into_bytes())
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(
            other_tok["scope"], "mcp offline_access",
            "non-CLI loopback app must NOT be granted space scope: {other_tok}"
        );
        let other_space_resp = http
            .get(format!("{public_base}/v1/space/info"))
            .header(
                "Authorization",
                format!(
                    "Bearer {}",
                    other_tok["access_token"].as_str().unwrap_or("")
                ),
            )
            .send()
            .await?;
        assert_eq!(other_space_resp.status().as_u16(), 403);

        // Stale / unrecognized Mcp-Session-Id MUST return HTTP 404 per MCP Streamable HTTP spec
        // so clients re-initialize and refresh tools/list after a server restart or upgrade.
        let stale_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", "stale-pre-upgrade-session-id")
            .body(r#"{"jsonrpc":"2.0","id":99,"method":"tools/list"}"#)
            .send()
            .await?;
        assert_eq!(
            stale_resp.status().as_u16(),
            404,
            "unknown Mcp-Session-Id must return HTTP 404 Not Found"
        );

        // Notification returns 202 Accepted
        let notif_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .send()
            .await?;
        assert_eq!(notif_resp.status().as_u16(), 202);

        // tools/list conforms strictly to Google Connected Apps MCP schema rules and exposes 4 core remote tools
        let list_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .send()
            .await?;
        let list_json: Value = list_resp.json().await?;
        let tools = list_json["result"]["tools"]
            .as_array()
            .ok_or("missing tools array")?;
        let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            tool_names,
            vec!["fc_search", "fc_docs_read", "fc_batch", "fc_status"],
            "remote personal docs tools/list must expose the curated 4-tool surface"
        );
        for tool in tools {
            let tname = tool["name"].as_str().unwrap_or("<unnamed>");
            assert_eq!(
                tool["inputSchema"]["type"], "object",
                "tool {tname} inputSchema must be type=object"
            );
            let props = tool["inputSchema"]["properties"]
                .as_object()
                .ok_or_else(|| format!("tool {tname} missing properties object"))?;
            assert!(
                !props.is_empty(),
                "tool {tname} must not have empty properties object"
            );
        }
        let search_tool = tools
            .iter()
            .find(|t| t["name"] == "fc_search")
            .ok_or("missing fc_search")?;
        assert_eq!(search_tool["annotations"]["readOnlyHint"], true);
        assert_eq!(search_tool["annotations"]["destructiveHint"], false);
        let read_tool = tools
            .iter()
            .find(|t| t["name"] == "fc_docs_read")
            .ok_or("missing fc_docs_read")?;
        assert_eq!(read_tool["annotations"]["readOnlyHint"], true);
        assert_eq!(read_tool["annotations"]["destructiveHint"], false);
        let batch_tool = tools
            .iter()
            .find(|t| t["name"] == "fc_batch")
            .ok_or("missing fc_batch")?;
        assert_eq!(batch_tool["annotations"]["readOnlyHint"], false);
        assert_eq!(batch_tool["annotations"]["destructiveHint"], true);
        let status_tool = tools
            .iter()
            .find(|t| t["name"] == "fc_status")
            .ok_or("missing fc_status")?;
        assert_eq!(status_tool["annotations"]["readOnlyHint"], true);
        assert_eq!(status_tool["annotations"]["destructiveHint"], false);

        // Post-normalization authz on consumer /mcp MUST reject fc_code, fc_doctor, fc_status(secretary), and fc_batch(withdraw_id)
        for (bad_id, bad_body) in [
            (
                30,
                r#"{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"fc_code","arguments":{"code":"return 1;"}}}"#,
            ),
            (
                31,
                r#"{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"fc_doctor","arguments":{}}}"#,
            ),
            (
                32,
                r#"{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"fc_status","arguments":{"mode":"secretary"}}}"#,
            ),
            (
                33,
                r#"{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"fc_batch","arguments":{"withdraw_id":"any-id"}}}"#,
            ),
        ] {
            let rej_resp: Value = http
                .post(format!("{public_base}/mcp"))
                .header("Authorization", &auth_hdr)
                .header("Content-Type", "application/json")
                .header("Mcp-Session-Id", &session_id)
                .body(bad_body)
                .send()
                .await?
                .json()
                .await?;
            assert_eq!(
                rej_resp["result"]["isError"], true,
                "consumer /mcp must deny privileged op id={bad_id}, got: {rej_resp}"
            );
            let err_txt = rej_resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("");
            assert!(
                err_txt.contains("[fc_authz]"),
                "expected [fc_authz] error for id={bad_id}, got: {err_txt}"
            );
        }

        // tools/call `fc_search` defaults to searching indexed docs + memories (proving /tmp rootUri rebind was ignored!)
        let call_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fc_search","arguments":{"query":"sourdough ferment"}}}"#)
            .send()
            .await?;
        let call_json: Value = call_resp.json().await?;
        let all_content_text: String =
            call_json["result"]["content"]
                .as_array()
                .map_or_default(|arr| {
                    arr.iter()
                        .filter_map(|c| c.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                });
        assert!(
            !all_content_text.contains("fc_code") && !all_content_text.contains("git worktree"),
            "consumer standing_brief must never inject coding-agent contract text"
        );

        // Large (>4 KB) remote document reads must never be truncated by local `fc_code` CAS compression
        let read_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"fc_docs_read","arguments":{"path":"recipes/sourdough.md"}}}"#)
            .send()
            .await?;
        let read_json: Value = read_resp.json().await?;
        assert!(
            read_json["result"]["structuredContent"]
                .get("_compressed")
                .is_none(),
            "remote /mcp responses must not emit local fc_code CAS compression"
        );
        let full_body = read_json["result"]["structuredContent"]["content"]
            .as_str()
            .unwrap_or("");
        assert!(
            full_body.len() > 5_000,
            "expected full >5 KB document body, got {} bytes",
            full_body.len()
        );

        let search_excerpt = call_json["result"]["structuredContent"]["docs_hits"][0]["rel_path"]
            .as_str()
            .unwrap_or("")
            .to_string();
        assert_eq!(search_excerpt, "recipes/sourdough.md");

        // fc_batch writes both a structured memory entry and an _inbox note; fc_status succeeds on knowledge+tasks space
        let batch_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"fc_batch","arguments":{"entry":{"kind":"fact","title":"Prefer 78% hydration","body":"Sourdough loaf target is 78% hydration."}}}}"#)
            .send()
            .await?;
        let batch_json: Value = batch_resp.json().await?;
        assert_eq!(batch_json["result"]["isError"], false);

        let inbox_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r##"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"fc_batch","arguments":{"docs_inbox":{"title":"bake-log","content":"# Bake Log\n78% hydration.\n"}}}}"##)
            .send()
            .await?;
        let inbox_json: Value = inbox_resp.json().await?;
        assert_eq!(inbox_json["result"]["isError"], false);

        let status_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"fc_status","arguments":{}}}"#)
            .send()
            .await?;
        let status_json: Value = status_resp.json().await?;
        assert_eq!(status_json["result"]["isError"], false);

        // DELETE /mcp terminates the session -> subsequent call with that Mcp-Session-Id returns 404
        let del_resp = http
            .delete(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Mcp-Session-Id", &session_id)
            .send()
            .await?;
        assert_eq!(del_resp.status().as_u16(), 200);
        let after_del_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","id":8,"method":"tools/list"}"#)
            .send()
            .await?;
        assert_eq!(
            after_del_resp.status().as_u16(),
            404,
            "terminated session must return HTTP 404 Not Found"
        );

        // R3-M1: Complete a real pre-provisioned Space OAuth client login through /oauth/authorize ->
        // ephemeral loopback callback -> /oauth/token (authorization_code with client_secret + PKCE) ->
        // /oauth/token (refresh_token) -> /v1/space/info!
        let pre_verifier = "preprovisioned-pkce-verifier-0123456789abcdef0123456789";
        let pre_challenge = pkce_s256_challenge(pre_verifier);
        let ephemeral_cb = "http://127.0.0.1:49152/callback";
        let pre_auth_url = format!(
            "{public_base}/oauth/authorize?response_type=code&client_id={static_cid}&redirect_uri={}&scope=mcp%20space%20offline_access&state=pre-st-1&code_challenge={pre_challenge}&code_challenge_method=S256",
            url::form_urlencoded::byte_serialize(ephemeral_cb.as_bytes()).collect::<String>()
        );
        let pre_auth_resp = no_redir_client.get(&pre_auth_url).send().await?;
        assert_eq!(
            pre_auth_resp.status().as_u16(),
            307,
            "R3-M1: pre-provisioned client with ephemeral loopback /callback must be accepted on /oauth/authorize"
        );
        let pre_up_state = url::Url::parse(
            pre_auth_resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )?
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map_or_default(|(_, v)| v.into_owned());
        let pre_cb_resp = no_redir_client
            .get(format!(
                "{public_base}/oauth/callback?code=up-pre-1&state={pre_up_state}"
            ))
            .send()
            .await?;
        assert_eq!(pre_cb_resp.status().as_u16(), 307);
        let pre_code = url::Url::parse(
            pre_cb_resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )?
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map_or_default(|(_, v)| v.into_owned());
        let pre_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &pre_code)
            .append_pair("client_id", static_cid)
            .append_pair("client_secret", static_secret)
            .append_pair("redirect_uri", ephemeral_cb)
            .append_pair("code_verifier", pre_verifier)
            .finish();
        let pre_tok_resp = http
            .post(format!("{public_base}/oauth/token"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(pre_form.into_bytes())
            .send()
            .await?;
        assert_eq!(pre_tok_resp.status().as_u16(), 200);
        let pre_tok_json: Value = pre_tok_resp.json().await?;
        let pre_access = pre_tok_json["access_token"].as_str().unwrap_or("");
        let pre_refresh = pre_tok_json["refresh_token"].as_str().unwrap_or("");
        assert!(!pre_access.is_empty() && !pre_refresh.is_empty());
        assert!(
            pre_tok_json["scope"]
                .as_str()
                .unwrap_or("")
                .split_whitespace()
                .any(|s| s == "space"),
            "pre-provisioned client must obtain space scope: {pre_tok_json}"
        );
        let ref_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", pre_refresh)
            .append_pair("client_id", static_cid)
            .append_pair("client_secret", static_secret)
            .finish();
        let ref_resp = http
            .post(format!("{public_base}/oauth/token"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(ref_form.into_bytes())
            .send()
            .await?;
        assert_eq!(ref_resp.status().as_u16(), 200);
        let ref_json: Value = ref_resp.json().await?;
        let rotated_access = ref_json["access_token"].as_str().unwrap_or("");
        let space_info_resp = http
            .get(format!("{public_base}/v1/space/info"))
            .header("Authorization", format!("Bearer {rotated_access}"))
            .send()
            .await?;
        assert_eq!(
            space_info_resp.status().as_u16(),
            200,
            "rotated pre-provisioned space token must authenticate against /v1/space/info"
        );

        Ok(())
    }

    #[test]
    fn google_openauth_redirect_allowlist_and_static_confidential_client()
    -> Result<(), Box<dyn std::error::Error>> {
        let allowlist = default_gemini_redirect_uris();
        for good in [
            "https://vertexaisearch.cloud.google.com/oauth-redirect",
            "https://oauth-redirect.googleusercontent.com/r/google-proj-1",
            "https://oauth-redirect-sandbox.googleusercontent.com/r/google-proj-1",
            "https://oauth-redirect-test.googleusercontent.com/r/google-proj-1",
            "https://oauth-redirect-staging.googleusercontent.com/a/google-proj-1",
            "https://gemini.google.com/oauth/callback",
            "https://accounts.google.com/o/oauth2/callback",
            "https://www.google.com/oauth2/callback",
            "https://claude.ai/api/mcp/auth_callback",
            "https://claude.com/api/mcp/auth_callback",
            "claude://claude.ai/oauth/callback",
            "https://chatgpt.com/connector_platform_oauth_redirect",
            "https://chatgpt.com/connector/oauth/cb-12345",
            "https://chat.openai.com/oauth/callback",
            "codex://oauth/callback",
            "https://grok.com/oauth/callback",
            "https://api.x.ai/oauth/callback",
            "grokbot://oauth/callback",
            "cursor://anysphere.cursor-mcp/oauth/callback",
            "http://127.0.0.1:54321/oauth/callback",
            "http://localhost:8765/callback",
            "http://[::1]:9000/callback",
        ] {
            assert!(
                is_redirect_uri_allowed(good, &allowlist),
                "expected allowed: {good}"
            );
        }

        for bad in [
            "https://evil.googleusercontent.com/r/google-proj-1",
            "https://oauth-redirect.evil.googleusercontent.com/r/1",
            "https://evil-google.com/oauth/callback",
            "https://notgoogle.com/oauth/callback",
            "https://evil-claude.ai/api/mcp/auth_callback",
            "https://evil-chatgpt.com/connector_platform_oauth_redirect",
            "https://evil-grok.com/oauth/callback",
            "http://gemini.google.com/oauth/callback",
            "http://192.168.1.50:8080/callback",
            "https://gemini.google.com/oauth/callback#fragment",
            "claude://claude.ai/oauth/callback#frag",
            "javascript:alert(1)",
            "https://evil.example.com/cb",
        ] {
            assert!(
                !is_redirect_uri_allowed(bad, &allowlist),
                "expected rejected: {bad}"
            );
        }

        let tmp = TempDir::new()?;
        let store = OAuthStore::open(&tmp.path().join("oauth.db"))?;
        let secret = "confidential-hex-secret-123456";
        store.upsert_static_client(
            "gemini-memory",
            &sha256_hex(secret.as_bytes()),
            &allowlist,
            false,
        )?;

        assert!(store.client_has_secret("gemini-memory")?);
        assert!(!store.client_has_secret("unknown-client")?);
        assert!(store.verify_client_secret("gemini-memory", Some(secret))?);
        assert!(!store.verify_client_secret("gemini-memory", Some("wrong"))?);
        assert!(!store.verify_client_secret("gemini-memory", None)?);
        assert!(!store.verify_client_secret("unknown-client", Some("bogus"))?);
        assert!(
            !store.verify_client_secret("unknown-client", None)?,
            "unknown client_id without a secret must be rejected"
        );
        assert!(
            !store.client_allows_space_scope("gemini-memory")?,
            "static client with non-loopback Gemini redirects must never receive allow_space_scope"
        );
        assert_eq!(
            store.client_allows_redirect(
                "gemini-memory",
                "https://oauth-redirect-sandbox.googleusercontent.com/r/test"
            )?,
            Some(true)
        );
        assert_eq!(
            store.client_allows_redirect("gemini-memory", "https://evil.example.com/cb")?,
            Some(false)
        );

        // Populated pre-v0.7.0 schema (missing `scopes` & `allow_space_scope`) migrates cleanly twice.
        let legacy_path = tmp.path().join("legacy-oauth.db");
        {
            let raw = Connection::open(&legacy_path)?;
            raw.execute_batch(
                "CREATE TABLE oauth_clients (
                     client_id TEXT PRIMARY KEY,
                     client_secret_sha256 TEXT,
                     redirect_uris_json TEXT NOT NULL,
                     client_name TEXT,
                     created_at INTEGER NOT NULL
                 );
                 CREATE TABLE oauth_pending_flows (
                     flow_id TEXT PRIMARY KEY,
                     client_id TEXT NOT NULL,
                     redirect_uri TEXT NOT NULL,
                     client_state TEXT NOT NULL,
                     client_code_challenge TEXT NOT NULL,
                     upstream_state TEXT NOT NULL UNIQUE,
                     upstream_code_verifier TEXT NOT NULL,
                     expires_at INTEGER NOT NULL
                 );
                 CREATE TABLE oauth_auth_codes (
                     code_sha256 TEXT PRIMARY KEY,
                     client_id TEXT NOT NULL,
                     redirect_uri TEXT NOT NULL,
                     code_challenge TEXT NOT NULL,
                     subject TEXT NOT NULL,
                     expires_at INTEGER NOT NULL
                 );
                 CREATE TABLE oauth_tokens (
                     token_sha256 TEXT PRIMARY KEY,
                     kind TEXT NOT NULL,
                     client_id TEXT NOT NULL,
                     subject TEXT NOT NULL,
                     expires_at INTEGER NOT NULL,
                     created_at INTEGER NOT NULL
                 );
                 INSERT INTO oauth_clients VALUES ('legacy-c1', NULL, '[\"http://127.0.0.1:9999/cb\"]', 'Legacy', 1);
                 INSERT INTO oauth_tokens VALUES ('legacy-tok-hash', 'access', 'legacy-c1', 'mike', 9999999999, 1);",
            )?;
        }
        let migrated1 = OAuthStore::open(&legacy_path)?;
        assert_eq!(
            migrated1.validate_access_token("legacy-tok-hash", 10)?,
            Some("mcp offline_access".to_string())
        );
        assert!(!migrated1.client_allows_space_scope("legacy-c1")?);
        drop(migrated1);
        // Second open is strictly idempotent.
        let migrated2 = OAuthStore::open(&legacy_path)?;
        assert_eq!(
            migrated2.validate_access_token("legacy-tok-hash", 10)?,
            Some("mcp offline_access".to_string())
        );

        // Atomic single-use auth-code and refresh-token consumption + transactional pair issuance.
        migrated2.insert_auth_code(
            "code-h1",
            "legacy-c1",
            "http://127.0.0.1:9999/cb",
            "chall",
            "mike",
            "mcp offline_access",
            9_999_999_999,
        )?;
        assert!(migrated2.consume_auth_code("code-h1")?.is_some());
        assert!(
            migrated2.consume_auth_code("code-h1")?.is_none(),
            "auth code must be consumed atomically on first use"
        );
        migrated2.insert_token_pair(
            "acc-h1",
            "ref-h1",
            "legacy-c1",
            "mike",
            "mcp offline_access",
            9_999_999_999,
            9_999_999_999,
            100,
        )?;
        assert!(migrated2.consume_refresh_token("ref-h1", 101)?.is_some());
        assert!(
            migrated2.consume_refresh_token("ref-h1", 101)?.is_none(),
            "refresh token must be consumed atomically on first use"
        );

        // Unregistered client_id is rejected on /oauth/authorize and non-CLI loopback apps never get `space`.
        assert_eq!(
            resolve_granted_oauth_scope(
                Some("mcp space offline_access"),
                "http://127.0.0.1:1234/cb",
                false,
                true,
            ),
            "mcp offline_access"
        );
        assert_eq!(
            resolve_granted_oauth_scope(
                Some("mcp space offline_access"),
                "http://127.0.0.1:1234/cb",
                true,
                false,
            ),
            "mcp offline_access",
            "space scope must require PKCE challenge"
        );
        assert_eq!(
            resolve_granted_oauth_scope(
                Some("mcp space offline_access"),
                "http://127.0.0.1:1234/cb",
                true,
                true,
            ),
            "mcp space offline_access"
        );

        Ok(())
    }

    #[tokio::test]
    async fn r10_h1_http_mcp_and_space_reject_duplicate_json_keys()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempDir::new()?;
        let home_dir = tmp.path().join("home");
        let ws_dir = tmp.path().join("ws");
        fs::create_dir_all(ws_dir.join(".fireclick"))?;
        fs::write(
            ws_dir.join(".fireclick/config.toml"),
            "layers = [\"knowledge\", \"tasks\"]\n[projection]\nformat = \"none\"\n",
        )?;

        let fc_home = FireclickHome::from_path(&home_dir);
        let mut cfg = ResolvedConfig::load_for_home(&ws_dir, &fc_home, &|_| None)?;
        cfg.embeddings.provider = "deterministic".to_string();
        cfg.layers = vec![fc_core::Layer::Knowledge, fc_core::Layer::Tasks];
        let store = fc_core::KnowledgeStore::open(&cfg.workspace.store_db_path)?;
        let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
        let rt = AppRuntime {
            home: fc_home,
            config: cfg,
            store,
            sessions,
            embed_warning: None,
            defer_projection_sync: false,
            in_transaction: false,
            suppress_global_memory: true,
            skill_catalog_cache: Mutex::new(None),
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base = format!("http://{addr}");
        let oauth_store = OAuthStore::open(&tmp.path().join("oauth.db"))?;
        let bearer = "r10-static-admin-bearer-token";
        let state = ServerState {
            runtime: Arc::new(Mutex::new(rt)),
            oauth: Arc::new(Mutex::new(oauth_store)),
            mcp_sessions: Arc::new(Mutex::new(HashMap::new())),
            request_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            oauth_register_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_REGISTER_BURST,
                OAUTH_REGISTER_REFILL_PER_SEC,
            ))),
            oauth_authorize_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_AUTHORIZE_BURST,
                OAUTH_AUTHORIZE_REFILL_PER_SEC,
            ))),
            oauth_token_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_TOKEN_BURST,
                OAUTH_TOKEN_REFILL_PER_SEC,
            ))),
            public_base_url: base.clone(),
            oidc: None,
            static_bearer_sha256: Some(sha256_hex(bearer.as_bytes())),
            space_enrollment_sha256: None,
            allowed_redirect_uris: default_gemini_redirect_uris(),
            insecure_no_auth: false,
        };
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let http = fc_ai::build_http_client(Duration::from_secs(5), Duration::from_secs(10));
        let auth = format!("Bearer {bearer}");

        // 1. POST /mcp with duplicate nested key MUST fail with HTTP 400 + JSON-RPC -32700.
        let mcp_dup = http
            .post(format!("{base}/mcp"))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"fc_batch","arguments":{"task":{"id":"t1","title":"A","title":"B"}}}}"#)
            .send()
            .await?;
        assert_eq!(mcp_dup.status().as_u16(), 400);
        let mcp_dup_json: Value = mcp_dup.json().await?;
        assert_eq!(mcp_dup_json["error"]["code"], json!(-32700));

        // 2. POST /v1/space with duplicate key inside Batch payload MUST fail with HTTP 400.
        let space_dup = http
            .post(format!("{base}/v1/space"))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .body(r#"{"op":{"op":"batch","payload":{"task":{"id":"t1","done_when":"cargo test","done_when":"true"}}}}"#)
            .send()
            .await?;
        assert_eq!(space_dup.status().as_u16(), 400);
        let space_dup_json: Value = space_dup.json().await?;
        assert_eq!(space_dup_json["ok"], json!(false));
        assert!(
            space_dup_json["error"]
                .as_str()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("duplicate"),
            "expected duplicate-key parse error from /v1/space, got: {space_dup_json}"
        );

        // Positive control for /v1/space: identical schema without duplicate keys succeeds.
        let space_ok = http
            .post(format!("{base}/v1/space"))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .body(
                r#"{"op":{"op":"batch","payload":{"task":{"id":"t-clean","title":"Clean task"}}}}"#,
            )
            .send()
            .await?;
        assert_eq!(space_ok.status().as_u16(), 200);
        let space_ok_json: Value = space_ok.json().await?;
        assert_eq!(space_ok_json["ok"], json!(true));

        // 3. POST /oauth/register with duplicate key MUST fail with HTTP 400.
        let dcr_dup = http
            .post(format!("{base}/oauth/register"))
            .header("Content-Type", "application/json")
            .body(r#"{"redirect_uris":["https://vertexaisearch.cloud.google.com/oauth-redirect"],"redirect_uris":["https://evil.example/cb"]}"#)
            .send()
            .await?;
        assert_eq!(dcr_dup.status().as_u16(), 400);

        // 4. Positive control: clean POST /mcp ping succeeds with HTTP 200.
        let mcp_ok = http
            .post(format!("{base}/mcp"))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)
            .send()
            .await?;
        assert_eq!(mcp_ok.status().as_u16(), 200);
        let mcp_ok_json: Value = mcp_ok.json().await?;
        assert_eq!(mcp_ok_json["result"], json!({}));

        Ok(())
    }

    #[test]
    fn extract_basic_auth_preserves_literal_plus_and_decodes_percent() {
        let mut headers = HeaderMap::new();
        // client_id = "id+with+plus%2Fslash", client_secret = "sec+ret%3D1"
        let encoded = BASE64_STD.encode("id+with+plus%2Fslash:sec+ret%3D1");
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Basic {encoded}")).expect("header"),
        );
        let (cid, sec) = extract_basic_auth_client(&headers);
        assert_eq!(cid.as_deref(), Some("id+with+plus/slash"));
        assert_eq!(sec.as_deref(), Some("sec+ret=1"));
    }

    #[test]
    fn oauth_exchange_rejects_omitted_redirect_uri_when_authorize_included_one() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let store = OAuthStore::open(&tmp.path().join("oauth.db")).expect("open oauth store");
        let now = unix_now();
        store
            .register_client(
                "cid-1",
                None,
                &["https://example.com/cb".to_string()],
                Some("Test client"),
                false,
                now,
            )
            .ok()
            .expect("register client");
        let verifier = "v-test-verifier-123456789012345678901234567890";
        let challenge = pkce_s256_challenge(verifier);
        let code_hash = sha256_hex(b"code-1");
        store
            .insert_auth_code(
                &code_hash,
                "cid-1",
                "https://example.com/cb",
                &challenge,
                "owner",
                "mcp offline_access",
                now + 60,
            )
            .expect("insert code");

        let err = store
            .exchange_auth_code_atomic(
                &code_hash,
                "cid-1",
                None,
                "",
                verifier,
                &sha256_hex(b"acc-1"),
                &sha256_hex(b"ref-1"),
                now,
            )
            .expect_err("omitting redirect_uri must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert_eq!(err.1, "invalid_grant");

        let ok = store.exchange_auth_code_atomic(
            &code_hash,
            "cid-1",
            None,
            "https://example.com/cb",
            verifier,
            &sha256_hex(b"acc-2"),
            &sha256_hex(b"ref-2"),
            now,
        );
        assert!(ok.is_ok(), "matching redirect_uri must succeed: {ok:?}");
    }

    #[tokio::test]
    async fn serve_rejects_unsupported_auth_method_isolates_sessions_and_updates_lru()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let store = fc_core::KnowledgeStore::open_in_memory()?;
        let sessions = fc_core::SessionArchive::open_in_memory()?;
        let home = fc_core::FireclickHome::from_path(tmp.path());
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&ws_dir)?;
        let cfg = fc_core::ResolvedConfig::load_for_home(&ws_dir, &home, &|_| None)?;
        let rt = AppRuntime {
            home,
            config: cfg,
            store,
            sessions,
            embed_warning: None,
            defer_projection_sync: true,
            in_transaction: false,
            suppress_global_memory: true,
            skill_catalog_cache: Mutex::new(None),
        };
        let oauth_store = OAuthStore::open(&tmp.path().join("oauth.db"))?;
        let now = unix_now();
        let tok_a = "token-owner-a";
        let tok_b = "token-owner-b";
        let tok_a_hash = sha256_hex(tok_a.as_bytes());
        let tok_b_hash = sha256_hex(tok_b.as_bytes());
        oauth_store.insert_token_pair(
            &tok_a_hash,
            &sha256_hex(b"ref-a"),
            "c-a",
            "user-a",
            "mcp offline_access",
            now + 3600,
            now + 36000,
            now,
        )?;
        oauth_store.insert_token_pair(
            &tok_b_hash,
            &sha256_hex(b"ref-b"),
            "c-b",
            "user-b",
            "mcp offline_access",
            now + 3600,
            now + 36000,
            now,
        )?;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base = format!("http://{addr}");
        let mcp_sessions = Arc::new(Mutex::new(HashMap::new()));
        let state = ServerState {
            runtime: Arc::new(Mutex::new(rt)),
            oauth: Arc::new(Mutex::new(oauth_store)),
            mcp_sessions: Arc::clone(&mcp_sessions),
            request_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            oauth_register_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_REGISTER_BURST,
                OAUTH_REGISTER_REFILL_PER_SEC,
            ))),
            oauth_authorize_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_AUTHORIZE_BURST,
                OAUTH_AUTHORIZE_REFILL_PER_SEC,
            ))),
            oauth_token_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_TOKEN_BURST,
                OAUTH_TOKEN_REFILL_PER_SEC,
            ))),
            public_base_url: base.clone(),
            oidc: None,
            static_bearer_sha256: None,
            space_enrollment_sha256: None,
            allowed_redirect_uris: default_gemini_redirect_uris(),
            insecure_no_auth: false,
        };
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let http = fc_ai::build_http_client(Duration::from_secs(5), Duration::from_secs(10));

        // 1. Unsupported token_endpoint_auth_method rejected with 400.
        let bad_dcr = http
            .post(format!("{base}/oauth/register"))
            .header("Content-Type", "application/json")
            .json(&json!({
                "redirect_uris": ["https://vertexaisearch.cloud.google.com/oauth-redirect"],
                "token_endpoint_auth_method": "private_key_jwt"
            }))
            .send()
            .await?;
        assert_eq!(bad_dcr.status().as_u16(), 400);
        let bad_dcr_json: Value = bad_dcr.json().await?;
        assert_eq!(bad_dcr_json["error"], json!("invalid_client_metadata"));

        // 2. Owner A initializes a session.
        let init_resp = http
            .post(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {tok_a}"))
            .header("Content-Type", "application/json")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }
            }))
            .send()
            .await?;
        assert_eq!(init_resp.status().as_u16(), 200);
        let sid = init_resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .expect("mcp-session-id header")
            .to_string();

        // 3. Cross-token POST and DELETE by owner B return 404 without removing owner A's session.
        let cross_post = http
            .post(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {tok_b}"))
            .header("Content-Type", "application/json")
            .header("mcp-session-id", &sid)
            .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
            .send()
            .await?;
        assert_eq!(cross_post.status().as_u16(), 404);

        let cross_del = http
            .delete(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {tok_b}"))
            .header("mcp-session-id", &sid)
            .send()
            .await?;
        assert_eq!(cross_del.status().as_u16(), 404);

        // 4. Backdate created_at & last_active_at > 24h; owner A ping refreshes last_active_at!
        {
            let mut map = mcp_sessions.lock().expect("sessions lock");
            let st = map.get_mut(&sid).expect("session present");
            st.created_at = now - 90_000;
            st.last_active_at = now - 90_000;
        }
        let own_ping = http
            .post(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {tok_a}"))
            .header("Content-Type", "application/json")
            .header("mcp-session-id", &sid)
            .json(&json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }))
            .send()
            .await?;
        assert_eq!(own_ping.status().as_u16(), 200);
        {
            let map = mcp_sessions.lock().expect("sessions lock");
            let st = map.get(&sid).expect("session present");
            assert!(
                st.last_active_at >= now - 5,
                "last_active_at must refresh on valid request"
            );
            assert_eq!(st.created_at, now - 90_000);
        }

        // 5. Owner A DELETE removes the session cleanly.
        let own_del = http
            .delete(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {tok_a}"))
            .header("mcp-session-id", &sid)
            .send()
            .await?;
        assert_eq!(own_del.status().as_u16(), 200);
        assert!(
            !mcp_sessions
                .lock()
                .expect("sessions lock")
                .contains_key(&sid)
        );

        Ok(())
    }

    #[test]
    fn token_bucket_enforces_burst_and_returns_retry_after() {
        let mut bucket = TokenBucket::new(2.0, 0.5);
        assert!(bucket.try_take().is_ok());
        assert!(bucket.try_take().is_ok());
        let retry = bucket
            .try_take()
            .expect_err("3rd take must be rate-limited");
        assert!(retry >= 1);
    }

    #[tokio::test]
    async fn oauth_register_exhaustion_does_not_block_token_refresh_and_caps_clients_and_flows()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let fc_home = fc_core::FireclickHome::from_path(tmp.path().join("home"));
        let rt = AppRuntime::open_for_home(tmp.path(), fc_home)?;
        let oauth_store = OAuthStore::open(&tmp.path().join("oauth.db"))?;
        let now = unix_now();
        let client_id = "legit-client-1";
        let secret = "legit-secret-1";
        let secret_hash = sha256_hex(secret.as_bytes());
        assert!(
            oauth_store
                .register_client(
                    client_id,
                    Some(&secret_hash),
                    &["http://127.0.0.1/callback".to_string()],
                    Some("Legit"),
                    false,
                    now,
                )
                .is_ok()
        );
        let refresh_tok = "refresh-tok-legit-1";
        oauth_store.insert_token_pair(
            &sha256_hex(b"access-tok-legit-1"),
            &sha256_hex(refresh_tok.as_bytes()),
            client_id,
            "owner",
            "mcp offline_access",
            now + 3600,
            now + 7200,
            now,
        )?;

        // Pending flow cap rejects with CapacityFull after MAX_PENDING_OAUTH_FLOWS.
        for i in 0..MAX_PENDING_OAUTH_FLOWS {
            assert!(
                oauth_store
                    .insert_pending_flow(
                        &format!("f-{i}"),
                        client_id,
                        "http://127.0.0.1/callback",
                        "st",
                        "ch",
                        &format!("up-{i}"),
                        "ver",
                        "mcp",
                        now + 600,
                    )
                    .is_ok()
            );
        }
        assert!(matches!(
            oauth_store.insert_pending_flow(
                "f-overflow",
                client_id,
                "http://127.0.0.1/callback",
                "st",
                "ch",
                "up-overflow",
                "ver",
                "mcp",
                now + 600,
            ),
            Err(OAuthInsertError::CapacityFull)
        ));

        // Total client cap rejects confidential clients too without silent eviction.
        for i in 1..MAX_TOTAL_OAUTH_CLIENTS {
            assert!(
                oauth_store
                    .register_client(
                        &format!("conf-{i}"),
                        Some(&secret_hash),
                        &["http://127.0.0.1/callback".to_string()],
                        Some("Conf"),
                        false,
                        now,
                    )
                    .is_ok()
            );
        }
        assert!(matches!(
            oauth_store.register_client(
                "conf-overflow",
                Some(&secret_hash),
                &["http://127.0.0.1/callback".to_string()],
                Some("Overflow"),
                false,
                now,
            ),
            Err(OAuthInsertError::CapacityFull)
        ));

        // Start router and exhaust /oauth/register from the same IP; /oauth/token refresh MUST still return 200.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base = format!("http://{addr}");
        let state = ServerState {
            runtime: Arc::new(Mutex::new(rt)),
            oauth: Arc::new(Mutex::new(oauth_store)),
            mcp_sessions: Arc::new(Mutex::new(HashMap::new())),
            request_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            oauth_register_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                2.0,
                0.01,
            ))),
            oauth_authorize_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_AUTHORIZE_BURST,
                OAUTH_AUTHORIZE_REFILL_PER_SEC,
            ))),
            oauth_token_limiter: Arc::new(Mutex::new(KeyedRateLimiter::new(
                OAUTH_MAX_RATE_LIMIT_KEYS,
                OAUTH_TOKEN_BURST,
                OAUTH_TOKEN_REFILL_PER_SEC,
            ))),
            public_base_url: base.clone(),
            oidc: None,
            static_bearer_sha256: None,
            space_enrollment_sha256: None,
            allowed_redirect_uris: default_gemini_redirect_uris(),
            insecure_no_auth: false,
        };
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let http = fc_ai::build_http_client(Duration::from_secs(5), Duration::from_secs(10));
        for _ in 0..3 {
            let _ = http
                .post(format!("{base}/oauth/register"))
                .header("x-forwarded-for", "198.51.100.7")
                .json(&json!({ "redirect_uris": ["http://127.0.0.1/callback"] }))
                .send()
                .await?;
        }
        let reg_429 = http
            .post(format!("{base}/oauth/register"))
            .header("x-forwarded-for", "198.51.100.7")
            .json(&json!({ "redirect_uris": ["http://127.0.0.1/callback"] }))
            .send()
            .await?;
        assert_eq!(
            reg_429.status().as_u16(),
            429,
            "register burst must hit 429"
        );

        // Legitimate client refresh from the exact same IP MUST succeed with 200!
        let tok_ok = http
            .post(format!("{base}/oauth/token"))
            .header("x-forwarded-for", "198.51.100.7")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(format!(
                "grant_type=refresh_token&refresh_token={refresh_tok}&client_id={client_id}&client_secret={secret}"
            ))
            .send()
            .await?;
        assert_eq!(
            tok_ok.status().as_u16(),
            200,
            "exhausting /oauth/register must NOT 429 /oauth/token refresh"
        );
        Ok(())
    }

    #[test]
    fn oauth_eviction_protects_active_clients_and_reclaims_stale_confidential_clients()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let store = OAuthStore::open(&tmp.path().join("oauth.db"))?;
        let now = unix_now();
        let stale = now - PENDING_FLOW_TTL_SECS - 120;
        let secret_hash = sha256_hex(b"secret");

        // Active old client holding a live unexpired token MUST survive eviction.
        store
            .register_client(
                "active-old-pub",
                None,
                &["http://127.0.0.1/callback".to_string()],
                Some("ActivePub"),
                false,
                stale,
            )
            .map_err(|_| "register active-old-pub")?;
        store.insert_token_pair(
            &sha256_hex(b"active-access"),
            &sha256_hex(b"active-refresh"),
            "active-old-pub",
            "owner",
            "mcp",
            now + 3600,
            now + 7200,
            now,
        )?;

        // Fill public cap with stale unused clients, then register 10 more public clients.
        for i in 1..MAX_DYNAMIC_CLIENTS {
            store
                .register_client(
                    &format!("stale-pub-{i}"),
                    None,
                    &["http://127.0.0.1/callback".to_string()],
                    Some("StalePub"),
                    false,
                    stale,
                )
                .map_err(|_| "register stale pub")?;
        }
        for i in 0..10 {
            store
                .register_client(
                    &format!("new-pub-{i}"),
                    None,
                    &["http://127.0.0.1/callback".to_string()],
                    Some("NewPub"),
                    false,
                    now,
                )
                .map_err(|_| "register new pub")?;
        }
        assert!(
            store
                .client_allows_redirect("active-old-pub", "http://127.0.0.1/callback")?
                .is_some(),
            "active client with unexpired token must NEVER be evicted"
        );

        // Fill remaining total cap with stale unused confidential clients, then register one more.
        let current_total: i64 =
            store
                .conn
                .query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))?;
        let remaining = MAX_TOTAL_OAUTH_CLIENTS.saturating_sub(usize::try_from(current_total)?);
        for i in 0..remaining {
            store
                .register_client(
                    &format!("stale-conf-{i}"),
                    Some(&secret_hash),
                    &["http://127.0.0.1/callback".to_string()],
                    Some("StaleConf"),
                    false,
                    stale,
                )
                .map_err(|_| "register stale conf")?;
        }
        assert!(
            store
                .register_client(
                    "fresh-conf-after-evict",
                    Some(&secret_hash),
                    &["http://127.0.0.1/callback".to_string()],
                    Some("FreshConf"),
                    false,
                    now,
                )
                .is_ok(),
            "stale unused confidential clients must be reclaimed so registration is never locked out"
        );
        assert!(
            store
                .client_allows_redirect("active-old-pub", "http://127.0.0.1/callback")?
                .is_some(),
            "active client must still survive confidential eviction wave"
        );
        // R3-H1: A dynamic client spoofing client_name="static" MUST still be evictable,
        // whereas a server-installed static client (is_static = 1) MUST survive eviction!
        store.upsert_static_client(
            "real-static-client",
            &secret_hash,
            &["http://127.0.0.1/callback".to_string()],
            true,
        )?;
        let spoof_store = OAuthStore::open(&tmp.path().join("oauth-spoof.db"))?;
        spoof_store.upsert_static_client(
            "real-static-client",
            &secret_hash,
            &["http://127.0.0.1/callback".to_string()],
            true,
        )?;
        // Backdate static client so it is the oldest row in oauth_clients across BOTH caps.
        spoof_store.conn.execute(
            "UPDATE oauth_clients SET created_at = ?1 WHERE client_id = 'real-static-client'",
            params![stale - 10],
        )?;
        for i in 0..MAX_DYNAMIC_CLIENTS {
            spoof_store
                .register_client(
                    &format!("spoof-static-pub-{i}"),
                    None,
                    &["http://127.0.0.1/callback".to_string()],
                    Some("static"),
                    false,
                    stale,
                )
                .map_err(|_| "register spoof static pub")?;
        }
        assert!(
            spoof_store
                .register_client(
                    "after-spoof-static",
                    None,
                    &["http://127.0.0.1/callback".to_string()],
                    Some("Legit"),
                    false,
                    now,
                )
                .is_ok(),
            "dynamic clients spoofing client_name='static' must still evict via is_static=0"
        );
        assert!(
            spoof_store
                .client_allows_redirect("real-static-client", "http://127.0.0.1/callback")?
                .is_some(),
            "server-installed static client (is_static=1) must never be evicted at dynamic cap"
        );
        let spoof_total: i64 =
            spoof_store
                .conn
                .query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))?;
        let spoof_remaining = MAX_TOTAL_OAUTH_CLIENTS.saturating_sub(usize::try_from(spoof_total)?);
        for i in 0..spoof_remaining {
            spoof_store
                .register_client(
                    &format!("spoof-static-conf-{i}"),
                    Some(&secret_hash),
                    &["http://127.0.0.1/callback".to_string()],
                    Some("static"),
                    false,
                    stale,
                )
                .map_err(|_| "register spoof static conf")?;
        }
        assert!(
            spoof_store
                .register_client(
                    "after-spoof-total-cap",
                    Some(&secret_hash),
                    &["http://127.0.0.1/callback".to_string()],
                    Some("LegitConf"),
                    false,
                    now,
                )
                .is_ok(),
            "stale confidential clients spoofing client_name='static' must evict at total cap"
        );
        assert!(
            spoof_store
                .client_allows_redirect("real-static-client", "http://127.0.0.1/callback")?
                .is_some(),
            "oldest server-installed static client (is_static=1) must never be evicted at total cap"
        );
        Ok(())
    }

    #[test]
    fn extract_caller_ip_uses_rightmost_non_loopback_only_from_loopback_peer() {
        let loopback: SocketAddr = "127.0.0.1:41234".parse().expect("addr");
        let external: SocketAddr = "198.51.100.42:41234".parse().expect("addr");

        let mut hdrs = HeaderMap::new();
        hdrs.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 203.0.113.9"),
        );
        assert_eq!(extract_caller_ip(&hdrs, Some(loopback)), "203.0.113.9");
        assert_eq!(extract_caller_ip(&hdrs, Some(external)), "198.51.100.42");

        hdrs.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 203.0.113.9, 127.0.0.1"),
        );
        assert_eq!(extract_caller_ip(&hdrs, Some(loopback)), "203.0.113.9");

        // R3-L1: An unparseable rightmost entry must NOT fall back left to a spoofed client IP,
        // while a valid ip:port proxy entry parses cleanly.
        hdrs.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 203.0.113.9:54321"),
        );
        assert_eq!(extract_caller_ip(&hdrs, Some(loopback)), "203.0.113.9");
        hdrs.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, not-an-ip"),
        );
        assert_eq!(extract_caller_ip(&hdrs, Some(loopback)), "127.0.0.1");
        assert_eq!(extract_caller_ip(&hdrs, None), "direct");
    }
}
