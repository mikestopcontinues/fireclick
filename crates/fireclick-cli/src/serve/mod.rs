mod handlers;
mod oauth;
mod rate_limit;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use clap::Args;
use serde_json::{Value, json};
use tower_http::limit::RequestBodyLimitLayer;

use crate::runtime::{AppRuntime, CliError, resolve_effective_cwd};

use self::handlers::{
    handle_mcp_delete, handle_mcp_get, handle_mcp_post, handle_space_info, handle_space_op,
};
use self::oauth::{
    OAuthStore, default_gemini_redirect_uris, handle_auth_server_metadata, handle_oauth_authorize,
    handle_oauth_callback, handle_oauth_register, handle_oauth_token,
    handle_protected_resource_metadata, resolve_oidc_config, resolve_secret_from_file_or_env,
    sha256_hex,
};
use self::rate_limit::{
    KeyedRateLimiter, OAUTH_AUTHORIZE_BURST, OAUTH_AUTHORIZE_REFILL_PER_SEC,
    OAUTH_MAX_RATE_LIMIT_KEYS, OAUTH_REGISTER_BURST, OAUTH_REGISTER_REFILL_PER_SEC,
    OAUTH_TOKEN_BURST, OAUTH_TOKEN_REFILL_PER_SEC, rate_limit_exceeded_response,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CONCURRENT_REQUESTS: usize = 64;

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
pub(in crate::serve) struct RemoteSessionState {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::serve) created_at: i64,
    pub(in crate::serve) last_active_at: i64,
    pub(in crate::serve) owner_token_hash: String,
    pub(in crate::serve) l0_brief_sent: bool,
}

#[derive(Clone)]
pub struct ServerState {
    pub(in crate::serve) runtime: Arc<Mutex<AppRuntime>>,
    pub(in crate::serve) oauth: Arc<Mutex<OAuthStore>>,
    pub(in crate::serve) mcp_sessions: Arc<Mutex<HashMap<String, RemoteSessionState>>>,
    pub(in crate::serve) request_semaphore: Arc<tokio::sync::Semaphore>,
    oauth_register_limiter: Arc<Mutex<KeyedRateLimiter>>,
    oauth_authorize_limiter: Arc<Mutex<KeyedRateLimiter>>,
    oauth_token_limiter: Arc<Mutex<KeyedRateLimiter>>,
    pub(in crate::serve) public_base_url: String,
    pub(in crate::serve) oidc: Option<OidcUpstreamConfig>,
    pub(in crate::serve) static_bearer_sha256: Option<String>,
    pub(in crate::serve) space_enrollment_sha256: Option<String>,
    pub(in crate::serve) allowed_redirect_uris: Vec<String>,
    pub(in crate::serve) insecure_no_auth: bool,
}

impl ServerState {
    pub(in crate::serve) fn check_register_rate_limit(&self, key: &str) -> Result<(), Response> {
        self.oauth_register_limiter
            .lock()
            .map_or(Ok(()), |mut lim| lim.try_take(key))
            .map_err(rate_limit_exceeded_response)
    }

    pub(in crate::serve) fn check_authorize_rate_limit(&self, key: &str) -> Result<(), Response> {
        self.oauth_authorize_limiter
            .lock()
            .map_or(Ok(()), |mut lim| lim.try_take(key))
            .map_err(rate_limit_exceeded_response)
    }

    pub(in crate::serve) fn check_token_rate_limit(&self, key: &str) -> Result<(), Response> {
        self.oauth_token_limiter
            .lock()
            .map_or(Ok(()), |mut lim| lim.try_take(key))
            .map_err(rate_limit_exceeded_response)
    }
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

pub(in crate::serve) fn json_response(status: StatusCode, body: &Value) -> Response {
    let payload = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = (status, payload).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

pub(in crate::serve) fn json_no_store_response(status: StatusCode, body: &Value) -> Response {
    let mut resp = json_response(status, body);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub(in crate::serve) fn oauth_error(
    status: StatusCode,
    error: &str,
    description: &str,
) -> Response {
    json_no_store_response(
        status,
        &json!({
            "error": error,
            "error_description": description,
        }),
    )
}
