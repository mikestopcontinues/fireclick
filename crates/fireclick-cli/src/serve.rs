use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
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

use crate::mcp::dispatch_mcp_payload;
use crate::runtime::{AppRuntime, CliError, resolve_effective_cwd};

const ACCESS_TOKEN_TTL_SECS: i64 = 86_400 * 7; // 7 days (refreshable up to 90 days)
const REFRESH_TOKEN_TTL_SECS: i64 = 86_400 * 90;
const AUTH_CODE_TTL_SECS: i64 = 180;
const PENDING_FLOW_TTL_SECS: i64 = 600;
const MAX_DYNAMIC_CLIENTS: usize = 128;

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
    #[arg(long, default_value = "FIRECLICK_MCP_BEARER_TOKEN")]
    pub bearer_token_env: String,

    /// Path to a `0600` file holding an optional static admin bearer token.
    #[arg(long, env = "FIRECLICK_MCP_BEARER_TOKEN_FILE")]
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

    /// Additional allowed OAuth redirect URI or HTTPS prefix (Gemini callbacks are enabled by default).
    #[arg(long = "allow-redirect-uri")]
    pub allow_redirect_uris: Vec<String>,

    /// Enable Markdown vault tools (`fc_vault_search`, `fc_vault_read`, `fc_vault_inbox_write`).
    #[arg(long, default_value_t = true)]
    pub enable_vault: bool,

    /// Run a non-destructive Markdown vault index pass on startup before accepting requests.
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

#[derive(Debug, Clone, Copy)]
struct RemoteSessionState {
    created_at: i64,
    l0_brief_sent: bool,
}

#[derive(Clone)]
pub struct ServerState {
    runtime: Arc<Mutex<AppRuntime>>,
    oauth: Arc<Mutex<OAuthStore>>,
    mcp_sessions: Arc<Mutex<HashMap<String, RemoteSessionState>>>,
    public_base_url: String,
    oidc: Option<OidcUpstreamConfig>,
    static_bearer_sha256: Option<String>,
    allowed_redirect_uris: Vec<String>,
    insecure_no_auth: bool,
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
    expires_at: i64,
}

#[derive(Debug, Clone)]
struct AuthCodeRow {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    subject: String,
    expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::struct_field_names)]
struct OidcDiscoveryDoc {
    authorization_endpoint: String,
    token_endpoint: String,
    userinfo_endpoint: Option<String>,
}

pub fn run_serve_command(explicit_cwd: Option<&Path>, args: &ServeArgs) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let bind_addr: SocketAddr = args
        .bind
        .parse()
        .map_err(|e| CliError::Usage(format!("invalid --bind address '{}': {e}", args.bind)))?;

    let mut runtime = AppRuntime::open(&cwd)?;
    if args.enable_vault {
        runtime.config.vault.enabled = true;
    }
    if args.index_on_start {
        let _ = runtime.vault_index_command(false, false)?;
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
        oauth_store.upsert_static_client(static_cid, &secret_hash, &allowed_redirect_uris)?;
    }

    let state = ServerState {
        runtime: Arc::new(Mutex::new(runtime)),
        oauth: Arc::new(Mutex::new(oauth_store)),
        mcp_sessions: Arc::new(Mutex::new(HashMap::new())),
        public_base_url: public_base_url.clone(),
        oidc,
        static_bearer_sha256,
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
        let app = build_router(state);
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
            "scopes_supported": ["mcp", "offline_access"],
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
            "scopes_supported": ["mcp", "offline_access", "openid", "profile"],
            "authorization_response_iss_parameter_supported": true,
        }),
    )
}

async fn handle_oauth_register(State(state): State<ServerState>, body: Bytes) -> Response {
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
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

    {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "store lock poisoned",
            );
        };
        if store
            .register_client(
                &client_id,
                secret_hash.as_deref(),
                &redirect_uris,
                client_name.as_deref(),
                now,
            )
            .is_err()
        {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "failed to persist client",
            );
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
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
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

    // Validate dynamic/static client registration; require PKCE code_challenge unless client is registered confidential.
    {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "lock error",
            );
        };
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
        match store.client_allows_redirect(client_id, redirect_uri) {
            Ok(Some(false)) => {
                log_rejected_redirect_uri("oauth/authorize(client_mismatch)", redirect_uri);
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_redirect_uri",
                    "redirect_uri does not match registered client",
                );
            }
            Err(_) => {
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "db error",
                );
            }
            Ok(Some(true) | None) => {}
        }
    }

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

    {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "lock error",
            );
        };
        if store
            .insert_pending_flow(
                &flow_id,
                client_id,
                redirect_uri,
                &client_state,
                code_challenge,
                &upstream_state,
                &upstream_verifier,
                expires_at,
            )
            .is_err()
        {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "failed to save flow",
            );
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
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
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
            Ok(true) => {}
            Ok(false) => {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "invalid client_secret",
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

            let code_hash = sha256_hex(code.as_bytes());
            let (row, has_confidential_secret, secret_valid) = {
                let Ok(store) = state.oauth.lock() else {
                    return oauth_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "lock error",
                    );
                };
                let r = match store.consume_auth_code(&code_hash) {
                    Ok(Some(r)) => r,
                    Ok(None) => {
                        return oauth_error(
                            StatusCode::BAD_REQUEST,
                            "invalid_grant",
                            "invalid or used code",
                        );
                    }
                    Err(_) => {
                        return oauth_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "server_error",
                            "db error",
                        );
                    }
                };
                let has_sec = store.client_has_secret(&r.client_id).unwrap_or(false);
                let sec_ok = store
                    .verify_client_secret(&r.client_id, client_secret.as_deref())
                    .unwrap_or(false);
                (r, has_sec, sec_ok)
            };

            if !secret_valid {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "invalid client_secret",
                );
            }
            if row.expires_at < unix_now() {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "authorization code expired",
                );
            }
            if !client_id.is_empty() && row.client_id != client_id {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "client_id mismatch",
                );
            }
            if !redirect_uri.is_empty() && row.redirect_uri != redirect_uri {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "redirect_uri mismatch",
                );
            }

            if !row.code_challenge.is_empty() {
                if verifier.is_empty() {
                    return oauth_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "missing code_verifier",
                    );
                }
                let computed_challenge = pkce_s256_challenge(verifier);
                if !constant_time_eq(computed_challenge.as_bytes(), row.code_challenge.as_bytes()) {
                    return oauth_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "PKCE verification failed",
                    );
                }
            } else if !has_confidential_secret || client_id.is_empty() {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "missing code_verifier",
                );
            }

            issue_token_pair(&state, &row.client_id, &row.subject)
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
            let refresh_hash = sha256_hex(refresh_tok.as_bytes());
            let (verified, secret_valid) = {
                let Ok(store) = state.oauth.lock() else {
                    return oauth_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "lock error",
                    );
                };
                let pair = match store.consume_refresh_token(&refresh_hash, unix_now()) {
                    Ok(Some(pair)) => pair,
                    Ok(None) => {
                        return oauth_error(
                            StatusCode::BAD_REQUEST,
                            "invalid_grant",
                            "invalid or expired refresh_token",
                        );
                    }
                    Err(_) => {
                        return oauth_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "server_error",
                            "db error",
                        );
                    }
                };
                let sec_ok = store
                    .verify_client_secret(&pair.0, client_secret.as_deref())
                    .unwrap_or(false);
                (pair, sec_ok)
            };
            if !secret_valid {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "invalid client_secret",
                );
            }
            if !client_id.is_empty() && verified.0 != client_id {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "client_id mismatch",
                );
            }
            issue_token_pair(&state, &verified.0, &verified.1)
        }
        _ => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "supported grant_types: authorization_code, refresh_token",
        ),
    }
}

fn issue_token_pair(state: &ServerState, client_id: &str, subject: &str) -> Response {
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
    let access_hash = sha256_hex(access_token.as_bytes());
    let refresh_hash = sha256_hex(refresh_token.as_bytes());

    {
        let Ok(store) = state.oauth.lock() else {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "lock error",
            );
        };
        if store
            .insert_token(
                &access_hash,
                "access",
                client_id,
                subject,
                now + ACCESS_TOKEN_TTL_SECS,
                now,
            )
            .is_err()
            || store
                .insert_token(
                    &refresh_hash,
                    "refresh",
                    client_id,
                    subject,
                    now + REFRESH_TOKEN_TTL_SECS,
                    now,
                )
                .is_err()
        {
            return oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "failed to persist tokens",
            );
        }
    }

    json_no_store_response(
        StatusCode::OK,
        &json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": ACCESS_TOKEN_TTL_SECS,
            "refresh_token": refresh_token,
            "scope": "mcp offline_access",
        }),
    )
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

async fn handle_mcp_post(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(challenge) = authorize_mcp_request(&state, &headers) {
        return challenge;
    }

    let started = std::time::Instant::now();
    let parsed: Value = match serde_json::from_slice(&body) {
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

    let is_cli_client = headers
        .get("x-fireclick-client")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("cli"));

    let mut session_header_to_set: Option<String> = None;
    if is_init {
        if let Ok(sid) = random_token_url_safe(18) {
            if let Ok(mut map) = state.mcp_sessions.lock() {
                if map.len() >= 1_024 {
                    let cutoff = unix_now() - 86_400;
                    map.retain(|_, st| st.created_at >= cutoff);
                    while map.len() >= 1_024 {
                        let oldest_key = map
                            .iter()
                            .min_by_key(|(_, st)| st.created_at)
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
                        created_at: unix_now(),
                        l0_brief_sent: false,
                    },
                );
            }
            session_header_to_set = Some(sid);
        }
    } else if let Some(existing_sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        if !is_cli_client {
            let known = state
                .mcp_sessions
                .lock()
                .is_ok_and(|map| map.contains_key(existing_sid));
            if !known {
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
        }
        session_header_to_set = Some(existing_sid.to_string());
    }

    let is_brief_search = rpc_tool.as_deref() == Some("fc_search")
        && parsed
            .get("params")
            .and_then(|p| p.get("arguments"))
            .and_then(|a| a.get("mode"))
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("brief"));

    let should_inject_first_call_brief = !is_cli_client
        && rpc_method == "tools/call"
        && !is_brief_search
        && rpc_tool
            .as_deref()
            .is_some_and(|t| t != "fc_kb_brief" && crate::registry::is_read_only_tool(t))
        && session_header_to_set.as_deref().is_some_and(|sid| {
            if let Ok(mut map) = state.mcp_sessions.lock() {
                let entry = map.entry(sid.to_string()).or_insert(RemoteSessionState {
                    created_at: unix_now(),
                    l0_brief_sent: false,
                });
                if !entry.l0_brief_sent {
                    entry.l0_brief_sent = true;
                    return true;
                }
            }
            false
        });

    let rt_arc = Arc::clone(&state.runtime);
    let dispatch_res = tokio::task::spawn_blocking(move || {
        let Ok(mut rt) = rt_arc.lock() else {
            return Err("runtime mutex poisoned");
        };
        let mut resp = dispatch_mcp_payload(&mut rt, &parsed, false, true);
        if should_inject_first_call_brief
            && let Some(ref mut resp_val) = resp
            && !rpc_response_has_error(Some(resp_val))
            && let Ok(brief) =
                rt.run_kb_brief_with_role("", &[], 300, false, false, None, None, None)
            && !brief.trim().is_empty()
            && let Some(content_arr) = resp_val
                .get_mut("result")
                .and_then(|r| r.get_mut("content"))
                .and_then(Value::as_array_mut)
        {
            content_arr.insert(
                0,
                json!({
                    "type": "text",
                    "text": format!("[standing_brief]\n{}", brief.trim()),
                }),
            );
        }
        Ok(resp)
    })
    .await;

    let Ok(Ok(maybe_resp)) = dispatch_res else {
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
    if let Err(challenge) = authorize_mcp_request(&state, &headers) {
        return challenge;
    }
    // Per MCP Streamable HTTP (2025-03-26 §2.2), servers without standalone push SSE return 405 Method Not Allowed.
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

async fn handle_mcp_delete(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if let Err(challenge) = authorize_mcp_request(&state, &headers) {
        return challenge;
    }
    if let Some(sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok())
        && let Ok(mut map) = state.mcp_sessions.lock()
    {
        map.remove(sid);
    }
    StatusCode::OK.into_response()
}

fn authorize_mcp_request(state: &ServerState, headers: &HeaderMap) -> Result<(), Response> {
    if state.insecure_no_auth {
        return Ok(());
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
        return Ok(());
    }

    if let Ok(store) = state.oauth.lock()
        && store
            .validate_access_token(&token_hash, unix_now())
            .unwrap_or(false)
    {
        return Ok(());
    }

    Err(unauthorized_mcp_challenge(&state.public_base_url))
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
                 expires_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS oauth_auth_codes (
                 code_sha256 TEXT PRIMARY KEY,
                 client_id TEXT NOT NULL,
                 redirect_uri TEXT NOT NULL,
                 code_challenge TEXT NOT NULL,
                 subject TEXT NOT NULL,
                 expires_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS oauth_tokens (
                 token_sha256 TEXT PRIMARY KEY,
                 kind TEXT NOT NULL,
                 client_id TEXT NOT NULL,
                 subject TEXT NOT NULL,
                 expires_at INTEGER NOT NULL,
                 created_at INTEGER NOT NULL
             );",
        )
        .map_err(fc_core::CoreError::from)?;
        Ok(Self { conn })
    }

    fn upsert_static_client(
        &self,
        client_id: &str,
        secret_sha256: &str,
        redirect_uris: &[String],
    ) -> Result<(), fc_core::CoreError> {
        let uris_json = serde_json::to_string(redirect_uris).unwrap_or_else(|_| "[]".to_string());
        self.conn
            .execute(
                "INSERT INTO oauth_clients (client_id, client_secret_sha256, redirect_uris_json, client_name, created_at)
                 VALUES (?1, ?2, ?3, 'static', ?4)
                 ON CONFLICT(client_id) DO UPDATE SET
                   client_secret_sha256 = excluded.client_secret_sha256,
                   redirect_uris_json = excluded.redirect_uris_json",
                params![client_id, secret_sha256, uris_json, unix_now()],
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
        now: i64,
    ) -> Result<(), DbError> {
        let uris_json = serde_json::to_string(redirect_uris).unwrap_or_else(|_| "[]".to_string());
        self.conn.execute(
            "INSERT INTO oauth_clients (client_id, client_secret_sha256, redirect_uris_json, client_name, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![client_id, secret_sha256, uris_json, client_name, now],
        )?;
        // Cap dynamic public clients table size against unauthenticated registration spam without evicting confidential clients.
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM oauth_clients WHERE client_secret_sha256 IS NULL",
            [],
            |r| r.get(0),
        )?;
        if usize::try_from(count).unwrap_or(0) > MAX_DYNAMIC_CLIENTS {
            let _ = self.conn.execute(
                "DELETE FROM oauth_clients WHERE client_id IN (
                    SELECT client_id FROM oauth_clients WHERE client_secret_sha256 IS NULL ORDER BY created_at ASC LIMIT 16
                 )",
                [],
            );
        }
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
            None => Ok(provided_secret.is_none()),
            Some(None) => Ok(true),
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
        expires_at: i64,
    ) -> Result<(), DbError> {
        let _ = self.conn.execute(
            "DELETE FROM oauth_pending_flows WHERE expires_at < ?1",
            params![unix_now()],
        );
        self.conn.execute(
            "INSERT INTO oauth_pending_flows (
                flow_id, client_id, redirect_uri, client_state,
                client_code_challenge, upstream_state, upstream_code_verifier, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                flow_id,
                client_id,
                redirect_uri,
                client_state,
                client_code_challenge,
                upstream_state,
                upstream_code_verifier,
                expires_at
            ],
        )?;
        Ok(())
    }

    fn consume_pending_flow(
        &self,
        upstream_state: &str,
    ) -> Result<Option<PendingFlowRow>, DbError> {
        let row = self
            .conn
            .query_row(
                "SELECT client_id, redirect_uri, client_state, client_code_challenge,
                        upstream_code_verifier, expires_at
                 FROM oauth_pending_flows WHERE upstream_state = ?1",
                params![upstream_state],
                |r| {
                    Ok(PendingFlowRow {
                        client_id: r.get(0)?,
                        redirect_uri: r.get(1)?,
                        client_state: r.get(2)?,
                        client_code_challenge: r.get(3)?,
                        upstream_code_verifier: r.get(4)?,
                        expires_at: r.get(5)?,
                    })
                },
            )
            .optional()?;
        if row.is_some() {
            let _ = self.conn.execute(
                "DELETE FROM oauth_pending_flows WHERE upstream_state = ?1",
                params![upstream_state],
            );
        }
        Ok(row)
    }

    fn insert_auth_code(
        &self,
        code_sha256: &str,
        client_id: &str,
        redirect_uri: &str,
        code_challenge: &str,
        subject: &str,
        expires_at: i64,
    ) -> Result<(), DbError> {
        let _ = self.conn.execute(
            "DELETE FROM oauth_auth_codes WHERE expires_at < ?1",
            params![unix_now()],
        );
        self.conn.execute(
            "INSERT INTO oauth_auth_codes (
                code_sha256, client_id, redirect_uri, code_challenge, subject, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                code_sha256,
                client_id,
                redirect_uri,
                code_challenge,
                subject,
                expires_at
            ],
        )?;
        Ok(())
    }

    fn consume_auth_code(&self, code_sha256: &str) -> Result<Option<AuthCodeRow>, DbError> {
        let row = self
            .conn
            .query_row(
                "SELECT client_id, redirect_uri, code_challenge, subject, expires_at
                 FROM oauth_auth_codes WHERE code_sha256 = ?1",
                params![code_sha256],
                |r| {
                    Ok(AuthCodeRow {
                        client_id: r.get(0)?,
                        redirect_uri: r.get(1)?,
                        code_challenge: r.get(2)?,
                        subject: r.get(3)?,
                        expires_at: r.get(4)?,
                    })
                },
            )
            .optional()?;
        if row.is_some() {
            let _ = self.conn.execute(
                "DELETE FROM oauth_auth_codes WHERE code_sha256 = ?1",
                params![code_sha256],
            );
        }
        Ok(row)
    }

    fn insert_token(
        &self,
        token_sha256: &str,
        kind: &str,
        client_id: &str,
        subject: &str,
        expires_at: i64,
        now: i64,
    ) -> Result<(), DbError> {
        let _ = self.conn.execute(
            "DELETE FROM oauth_tokens WHERE expires_at < ?1",
            params![now],
        );
        self.conn.execute(
            "INSERT INTO oauth_tokens (token_sha256, kind, client_id, subject, expires_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![token_sha256, kind, client_id, subject, expires_at, now],
        )?;
        Ok(())
    }

    fn validate_access_token(&self, token_sha256: &str, now: i64) -> Result<bool, DbError> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT expires_at FROM oauth_tokens
                 WHERE token_sha256 = ?1 AND kind = 'access' AND expires_at >= ?2",
                params![token_sha256, now],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    fn consume_refresh_token(
        &self,
        token_sha256: &str,
        now: i64,
    ) -> Result<Option<(String, String)>, DbError> {
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT client_id, subject FROM oauth_tokens
                 WHERE token_sha256 = ?1 AND kind = 'refresh' AND expires_at >= ?2",
                params![token_sha256, now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if row.is_some() {
            let _ = self.conn.execute(
                "DELETE FROM oauth_tokens WHERE token_sha256 = ?1 AND kind = 'refresh'",
                params![token_sha256],
            );
        }
        Ok(row)
    }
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
    let http_client = fc_ai::build_http_client(Duration::from_secs(5), Duration::from_secs(10));
    let disc_req = http_client.get(&discovery_url);
    let discovered: Option<OidcDiscoveryDoc> = fc_ai::block_on_io(async move {
        let resp = disc_req
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| e.to_string())?;
        resp.json::<OidcDiscoveryDoc>()
            .await
            .map_err(|e| e.to_string())
    })
    .ok();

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
    let client = fc_ai::build_http_client(Duration::from_secs(5), Duration::from_secs(15));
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

    let token_json: Value = token_resp.json().await.map_err(|_| {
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

    let userinfo: Value = userinfo_resp.json().await.map_err(|_| {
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
                (allowed.as_str(), host),
                ("http://127.0.0.1/", "127.0.0.1")
                    | ("http://localhost/", "localhost")
                    | ("http://[::1]/", "[::1]")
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

fn parse_token_request_params(headers: &HeaderMap, body: &Bytes) -> BTreeMap<String, String> {
    let ctype = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ctype.contains("application/json")
        && let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body)
    {
        let mut out = BTreeMap::new();
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.insert(k, s.to_string());
            }
        }
        return out;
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
    let decode_part = |s: &str| -> String {
        url::form_urlencoded::parse(format!("v={s}").as_bytes())
            .next()
            .map_or_else(|| s.to_string(), |(_, v)| v.into_owned())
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
        cfg.vault.enabled = true;

        let store = fc_core::KnowledgeStore::open(&cfg.workspace.store_db_path)?;
        let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
        let mut rt = AppRuntime {
            home: fc_home,
            config: cfg,
            store,
            sessions,
            embed_warning: None,
            defer_jsonl_sync: false,
        };
        let _ = rt.vault_index_command(false, false)?;

        let mcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mcp_addr = mcp_listener.local_addr()?;
        let public_base = format!("http://{mcp_addr}");
        let oauth_store = OAuthStore::open(&tmp.path().join("oauth.db"))?;

        let state = ServerState {
            runtime: Arc::new(Mutex::new(rt)),
            oauth: Arc::new(Mutex::new(oauth_store)),
            mcp_sessions: Arc::new(Mutex::new(HashMap::new())),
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
            instructions.contains("Markdown notes vault")
                && instructions.contains("fc_search")
                && instructions.contains("fc_vault_read")
                && instructions.contains("fc_batch"),
            "expected 4-tool remote server instructions, got: {instructions}"
        );
        assert_eq!(
            init_json["result"]["capabilities"]["tools"]["listChanged"],
            false
        );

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
            vec!["fc_search", "fc_vault_read", "fc_batch", "fc_status"],
            "remote personal vault tools/list must expose the curated 4-tool surface"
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
            .find(|t| t["name"] == "fc_vault_read")
            .ok_or("missing fc_vault_read")?;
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

        // tools/call `fc_search` defaults to searching the pinned vault + memories (proving /tmp rootUri rebind was ignored!)
        let call_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fc_search","arguments":{"query":"sourdough ferment"}}}"#)
            .send()
            .await?;
        let call_json: Value = call_resp.json().await?;

        // Large (>4 KB) remote vault reads must never be truncated by local `fc_code` CAS compression
        let read_resp = http
            .post(format!("{public_base}/mcp"))
            .header("Authorization", &auth_hdr)
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &session_id)
            .body(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"fc_vault_read","arguments":{"path":"recipes/sourdough.md"}}}"#)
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
            "expected full >5 KB vault note body, got {} bytes",
            full_body.len()
        );

        let search_excerpt = call_json["result"]["structuredContent"]["vault_hits"][0]["rel_path"]
            .as_str()
            .unwrap_or("")
            .to_string();
        assert_eq!(search_excerpt, "recipes/sourdough.md");

        // fc_batch writes both a structured memory entry and an _inbox note; fc_status succeeds on knowledge-only vault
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
            .body(r##"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"fc_batch","arguments":{"vault_inbox":{"title":"bake-log","content":"# Bake Log\n78% hydration.\n"}}}}"##)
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
        store.upsert_static_client("gemini-memory", &sha256_hex(secret.as_bytes()), &allowlist)?;

        assert!(store.client_has_secret("gemini-memory")?);
        assert!(!store.client_has_secret("unknown-client")?);
        assert!(store.verify_client_secret("gemini-memory", Some(secret))?);
        assert!(!store.verify_client_secret("gemini-memory", Some("wrong"))?);
        assert!(!store.verify_client_secret("gemini-memory", None)?);
        assert!(!store.verify_client_secret("unknown-client", Some("bogus"))?);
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

        Ok(())
    }
}
