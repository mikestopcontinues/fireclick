use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as BASE64_URL};
use fc_core::db::{DbConn as Connection, DbError, OptionalRowExt as _};
use fc_core::fc_params as params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::runtime::CliError;

use super::rate_limit::{OptionalPeerAddr, extract_caller_ip};
use super::{
    OidcUpstreamConfig, ServeArgs, ServerState, json_no_store_response, json_response, oauth_error,
};

const ACCESS_TOKEN_TTL_SECS: i64 = 86_400 * 7; // 7 days (refreshable up to 90 days)
const REFRESH_TOKEN_TTL_SECS: i64 = 86_400 * 90;
const AUTH_CODE_TTL_SECS: i64 = 180;
pub(super) const PENDING_FLOW_TTL_SECS: i64 = 600;
pub(super) const MAX_DYNAMIC_CLIENTS: usize = 128;
pub(super) const MAX_TOTAL_OAUTH_CLIENTS: usize = 256;
pub(super) const MAX_PENDING_OAUTH_FLOWS: usize = 1_024;
const MAX_OIDC_RESPONSE_BYTES: usize = 1024 * 1024;

pub(super) enum OAuthInsertError {
    CapacityFull,
    #[allow(dead_code)]
    Db(DbError),
}

impl From<DbError> for OAuthInsertError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

pub(super) struct OAuthStore {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) conn: Connection,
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
pub(super) struct AuthCodeRow {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    subject: String,
    scopes: String,
    expires_at: i64,
}

#[derive(Debug, Clone)]
pub(super) struct AuthGrant {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) scopes: String,
    pub(super) is_admin: bool,
    pub(super) owner_token_hash: String,
}

impl AuthGrant {
    pub(super) fn has_scope(&self, required: &str) -> bool {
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

pub(super) async fn handle_protected_resource_metadata(
    State(state): State<ServerState>,
) -> impl IntoResponse {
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

pub(super) async fn handle_auth_server_metadata(
    State(state): State<ServerState>,
) -> impl IntoResponse {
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

pub(super) async fn handle_oauth_register(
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

pub(super) async fn handle_oauth_authorize(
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

pub(super) async fn handle_oauth_callback(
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

pub(super) async fn handle_oauth_token(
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

pub(super) fn authorize_request(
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

pub(super) fn resolve_granted_oauth_scope(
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
    pub(super) fn open(path: &Path) -> Result<Self, CliError> {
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

    pub(super) fn upsert_static_client(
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

    pub(super) fn register_client(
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

    pub(super) fn client_allows_redirect(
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

    pub(super) fn client_allows_space_scope(&self, client_id: &str) -> Result<bool, DbError> {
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

    pub(super) fn client_has_secret(&self, client_id: &str) -> Result<bool, DbError> {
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

    pub(super) fn verify_client_secret(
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
    pub(super) fn insert_pending_flow(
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
    pub(super) fn insert_auth_code(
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
    pub(super) fn exchange_auth_code_atomic(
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
    pub(super) fn consume_auth_code(
        &self,
        code_sha256: &str,
    ) -> Result<Option<AuthCodeRow>, DbError> {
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
    pub(super) fn insert_token_pair(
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

    pub(super) fn validate_access_token(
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
    pub(super) fn consume_refresh_token(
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

pub(super) fn resolve_oidc_config(
    args: &ServeArgs,
) -> Result<Option<OidcUpstreamConfig>, CliError> {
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

pub(super) fn default_gemini_redirect_uris() -> Vec<String> {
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

pub(super) fn is_redirect_uri_allowed(candidate: &str, allowlist: &[String]) -> bool {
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

pub(super) fn resolve_secret_from_file_or_env(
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

pub(super) fn parse_json_bytes_rejecting_duplicate_keys(body: &[u8]) -> Result<Value, String> {
    let raw = std::str::from_utf8(body).map_err(|e| format!("invalid UTF-8 JSON body: {e}"))?;
    fc_core::parse_json_value_rejecting_duplicate_keys(raw)
}

pub(super) fn parse_token_request_params(
    headers: &HeaderMap,
    body: &Bytes,
) -> BTreeMap<String, String> {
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

pub(super) fn extract_basic_auth_client(headers: &HeaderMap) -> (Option<String>, Option<String>) {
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

pub(super) fn pkce_s256_challenge(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    BASE64_URL.encode(hasher.finalize())
}

pub(super) fn random_token_url_safe(num_bytes: usize) -> Result<String, getrandom::Error> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf)?;
    Ok(BASE64_URL.encode(buf))
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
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

pub(super) fn unix_now() -> i64 {
    jiff::Timestamp::now().as_second()
}
