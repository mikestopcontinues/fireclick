use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64_URL;
use fc_core::{
    BackendMode, FireclickHome, Layer, ProjectionFormat, SecretSource, WorkspaceKind,
    normalize_remote_base_url, resolve_secret_with_options, store_secret_with_options,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ops::{CallerOrigin, SkillOp, SkillOut};
use crate::runtime::CliError;

use super::{BackendDescriptor, ExecutionContext, SpaceAdapter, is_serve_process_active};

// ---------------------------------------------------------------------------
// RemoteSpaceAdapter: Typed HTTPS `/v1/space` + OAuth 2.1 Storage Adapter
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceOpRequest {
    pub op: SkillOp,
    #[serde(default)]
    pub caller: Option<CallerOrigin>,
    #[serde(default = "default_true")]
    pub enforce_layer_gates: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredRemoteOAuthBundle {
    pub origin: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub token_endpoint: String,
    pub access_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    pub expires_at: i64,
}

pub struct RemoteSpaceAdapter {
    home: FireclickHome,
    base_url: String,
    space_op_url: String,
    space_info_url: String,
    origin_key: String,
    descriptor: BackendDescriptor,
    descriptor_refreshed: bool,
    client: reqwest::Client,
}

impl RemoteSpaceAdapter {
    pub fn new(
        home: FireclickHome,
        raw_url: &str,
        fallback_layers: Vec<Layer>,
        fallback_docs_enabled: bool,
        timeout: Duration,
    ) -> Result<Self, CliError> {
        let (base_url, origin_key) = validate_and_normalize_remote_base_url(raw_url)?;
        let space_op_url = format!("{base_url}/v1/space");
        let space_info_url = format!("{base_url}/v1/space/info");
        let client = fc_ai::build_http_client(Duration::from_secs(10).min(timeout), timeout);
        let descriptor = BackendDescriptor {
            mode: BackendMode::Remote,
            target: base_url.clone(),
            space_kind: WorkspaceKind::Project,
            project_id: String::new(),
            layers: fallback_layers,
            docs_enabled: fallback_docs_enabled,
            projection_format: ProjectionFormat::None,
            projection_dir: ".fireclick".to_string(),
        };
        Ok(Self {
            home,
            base_url,
            space_op_url,
            space_info_url,
            origin_key,
            descriptor,
            descriptor_refreshed: false,
            client,
        })
    }

    pub fn refresh_descriptor(&mut self) -> Result<&BackendDescriptor, CliError> {
        let val = self.get_json(&self.space_info_url)?;
        if let Ok(mut remote_desc) = serde_json::from_value::<BackendDescriptor>(val) {
            remote_desc.mode = BackendMode::Remote;
            remote_desc.target.clone_from(&self.base_url);
            self.descriptor = remote_desc;
            self.descriptor_refreshed = true;
        }
        Ok(&self.descriptor)
    }

    fn resolve_access_token(&self, force_refresh: bool) -> Result<Option<String>, CliError> {
        // 1. Explicit environment bearer token (`FIRECLICK_MCP_BEARER_TOKEN`) — strictly disabled
        //    inside a running `fireclick serve` process so server credentials can never leak outbound.
        if !is_serve_process_active()
            && let Ok(tok) = std::env::var("FIRECLICK_MCP_BEARER_TOKEN")
        {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed.to_string()));
            }
        }

        let allow_keychain = std::env::var("FIRECLICK_NO_KEYCHAIN").ok().as_deref() != Some("1");

        // 2. Origin-bound static bearer credential (`remote_bearer_<slug>_<sha256>`)
        let bearer_key = origin_secret_account("remote_bearer", &self.origin_key);
        if let Some(sec) =
            resolve_secret_with_options(&bearer_key, &self.home, None, &|_| None, allow_keychain)?
            && !sec.expose().trim().is_empty()
        {
            return Ok(Some(sec.expose().trim().to_string()));
        }

        // 3. Origin-bound OAuth 2.1 + PKCE token bundle (`remote_oauth_<slug>_<sha256>`)
        let oauth_key = origin_secret_account("remote_oauth", &self.origin_key);
        if let Some(sec) =
            resolve_secret_with_options(&oauth_key, &self.home, None, &|_| None, allow_keychain)?
            && let Ok(bundle) = serde_json::from_str::<StoredRemoteOAuthBundle>(sec.expose())
        {
            let now = unix_now();
            let needs_refresh =
                force_refresh || (bundle.expires_at > 0 && now + 60 >= bundle.expires_at);
            if needs_refresh
                && let Some(ref rt) = bundle.refresh_token
                && !rt.trim().is_empty()
            {
                let refreshed = self.refresh_oauth_bundle(&bundle, rt, sec.source)?;
                return Ok(Some(refreshed.access_token));
            }
            return Ok(Some(bundle.access_token));
        }

        Ok(None)
    }

    fn refresh_oauth_bundle(
        &self,
        bundle: &StoredRemoteOAuthBundle,
        refresh_token: &str,
        prev_source: SecretSource,
    ) -> Result<StoredRemoteOAuthBundle, CliError> {
        // Serialize concurrent refresh attempts per origin across client processes so two
        // processes never race and burn each other's single-use rotating refresh token.
        let _lock = acquire_oauth_refresh_lock(&self.home, &self.origin_key);
        let allow_keychain = std::env::var("FIRECLICK_NO_KEYCHAIN").ok().as_deref() != Some("1");
        let oauth_key = origin_secret_account("remote_oauth", &self.origin_key);
        if let Ok(Some(latest_sec)) =
            resolve_secret_with_options(&oauth_key, &self.home, None, &|_| None, allow_keychain)
            && let Ok(latest) = serde_json::from_str::<StoredRemoteOAuthBundle>(latest_sec.expose())
            && latest.access_token != bundle.access_token
            && (latest.expires_at == 0 || unix_now() + 60 < latest.expires_at)
        {
            return Ok(latest);
        }

        let mut form_ser = url::form_urlencoded::Serializer::new(String::new());
        form_ser
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", refresh_token)
            .append_pair("client_id", &bundle.client_id);
        if let Some(ref csec) = bundle.client_secret
            && !csec.trim().is_empty()
        {
            form_ser.append_pair("client_secret", csec);
        }
        let form = form_ser.finish();

        let req = self
            .client
            .post(&bundle.token_endpoint)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form.into_bytes());

        let tok_json: Value = fc_ai::block_on_io(async move {
            let resp = req
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| format!("send:{e}"))?;
            resp.json::<Value>()
                .await
                .map_err(|e| format!("json:{e}"))
        })
        .map_err(|e| {
            if let Some(rest) = e.strip_prefix("json:") {
                CliError::Usage(format!(
                    "Remote backend OAuth refresh returned malformed JSON: {rest}"
                ))
            } else {
                let rest = e.strip_prefix("send:").unwrap_or(&e);
                CliError::Usage(format!(
                    "Remote backend OAuth token refresh failed ({}): {rest}; run `fireclick auth login --remote {}` or pass `--backend local` to use local store.",
                    bundle.token_endpoint, self.base_url
                ))
            }
        })?;
        let access_token = tok_json["access_token"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                CliError::Usage("Remote backend OAuth refresh missing `access_token`".into())
            })?
            .to_string();
        let next_refresh = tok_json["refresh_token"]
            .as_str()
            .map(ToString::to_string)
            .or_else(|| bundle.refresh_token.clone());
        let expires_in = tok_json["expires_in"].as_i64().unwrap_or(3600);
        let updated = StoredRemoteOAuthBundle {
            origin: self.origin_key.clone(),
            client_id: bundle.client_id.clone(),
            client_secret: bundle.client_secret.clone(),
            token_endpoint: bundle.token_endpoint.clone(),
            access_token,
            refresh_token: next_refresh,
            expires_at: unix_now() + expires_in,
        };
        let serialized = serde_json::to_string(&updated)?;
        let prefer_keychain = prev_source == SecretSource::Keychain;
        store_secret_with_options(&self.home, &oauth_key, &serialized, prefer_keychain)?;
        Ok(updated)
    }

    fn get_json(&self, url: &str) -> Result<Value, CliError> {
        let token_opt = self.resolve_access_token(false)?;
        match self.send_json_once(url, None, token_opt.as_deref()) {
            Err(RemoteHttpErr::Unauthorized) => {
                if let Ok(Some(refreshed_tok)) = self.resolve_access_token(true) {
                    return self
                        .send_json_once(url, None, Some(&refreshed_tok))
                        .map_err(|e| self.map_remote_err(e));
                }
                Err(self.map_remote_err(RemoteHttpErr::Unauthorized))
            }
            Err(other) => Err(self.map_remote_err(other)),
            Ok(ok) => Ok(ok),
        }
    }

    fn post_json(&self, url: &str, payload: &Value) -> Result<Value, CliError> {
        let token_opt = self.resolve_access_token(false)?;
        match self.send_json_once(url, Some(payload), token_opt.as_deref()) {
            Err(RemoteHttpErr::Unauthorized) => {
                if let Ok(Some(refreshed_tok)) = self.resolve_access_token(true) {
                    return self
                        .send_json_once(url, Some(payload), Some(&refreshed_tok))
                        .map_err(|e| self.map_remote_err(e));
                }
                Err(self.map_remote_err(RemoteHttpErr::Unauthorized))
            }
            Err(other) => Err(self.map_remote_err(other)),
            Ok(ok) => Ok(ok),
        }
    }

    fn send_json_once(
        &self,
        url: &str,
        body_opt: Option<&Value>,
        bearer: Option<&str>,
    ) -> Result<Value, RemoteHttpErr> {
        let mut req = if let Some(payload) = body_opt {
            let body_bytes =
                serde_json::to_vec(payload).map_err(|e| RemoteHttpErr::Other(e.to_string()))?;
            self.client
                .post(url)
                .header("Content-Type", "application/json")
                .body(body_bytes)
        } else {
            self.client.get(url)
        };
        req = req.header("Accept", "application/json");
        if let Some(tok) = bearer {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }

        fc_ai::block_on_io(async move {
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) => return Ok(Err(RemoteHttpErr::Unreachable(e.to_string()))),
            };
            let status = resp.status().as_u16();
            if status == 401 {
                return Ok(Err(RemoteHttpErr::Unauthorized));
            }
            if status == 403 {
                let text = resp.text().await.unwrap_or_default();
                return Ok(Err(RemoteHttpErr::Forbidden(text)));
            }
            if !(200..300).contains(&status) {
                let text = resp.text().await.unwrap_or_default();
                if let Ok(err_json) = serde_json::from_str::<Value>(&text)
                    && let Some(msg) = err_json.get("error").and_then(Value::as_str)
                {
                    return Ok(Err(RemoteHttpErr::Other(msg.to_string())));
                }
                return Ok(Err(RemoteHttpErr::Other(format!(
                    "HTTP status {status}: {text}"
                ))));
            }
            match resp.json::<Value>().await {
                Ok(json_val) => Ok(Ok(json_val)),
                Err(e) => Ok(Err(RemoteHttpErr::Other(format!(
                    "invalid JSON response: {e}"
                )))),
            }
        })
        .unwrap_or_else(|e| Err(RemoteHttpErr::Unreachable(e)))
    }

    fn map_remote_err(&self, err: RemoteHttpErr) -> CliError {
        match err {
            RemoteHttpErr::Unauthorized => CliError::Usage(format!(
                "Remote backend unauthorized ({}): run `fireclick auth login --remote {}` (or set `FIRECLICK_MCP_BEARER_TOKEN`), or pass `--backend local` to use local store.",
                self.base_url, self.base_url
            )),
            RemoteHttpErr::Forbidden(detail) => CliError::Usage(format!(
                "Remote backend forbidden ({}): {detail} — re-authenticate with `fireclick auth login --remote {}` to obtain `space` adapter scope.",
                self.base_url, self.base_url
            )),
            RemoteHttpErr::Unreachable(cause) => CliError::Usage(format!(
                "Remote backend unreachable ({}): {cause}; pass `--backend local` to use local store.",
                self.base_url
            )),
            RemoteHttpErr::Other(cause) => {
                CliError::Usage(format!("Remote backend error ({}): {cause}", self.base_url))
            }
        }
    }
}

enum RemoteHttpErr {
    Unauthorized,
    Forbidden(String),
    Unreachable(String),
    Other(String),
}

impl SpaceAdapter for RemoteSpaceAdapter {
    fn descriptor(&self) -> &BackendDescriptor {
        &self.descriptor
    }

    fn execute(&mut self, ctx: &ExecutionContext, op: SkillOp) -> Result<SkillOut, CliError> {
        let is_kb_brief_op = matches!(op, SkillOp::KbBrief { .. });
        let expects_brief_str = matches!(op, SkillOp::KbBrief { role: None, .. });
        let req_body = serde_json::to_value(SpaceOpRequest {
            op,
            caller: Some(ctx.caller),
            enforce_layer_gates: ctx.enforce_layer_gates,
        })?;
        let resp_json = self.post_json(&self.space_op_url, &req_body)?;
        if resp_json.get("ok").and_then(Value::as_bool) == Some(false) {
            let msg = resp_json
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("remote space operation failed");
            return Err(CliError::Usage(msg.to_string()));
        }
        let out_val = resp_json.get("out").cloned().ok_or_else(|| {
            CliError::Usage("Remote /v1/space response missing `out` field".into())
        })?;
        let mut out: SkillOut = serde_json::from_value(out_val).map_err(|e| {
            CliError::Usage(format!("Remote /v1/space returned malformed SkillOut: {e}"))
        })?;
        if is_kb_brief_op {
            if let SkillOut::KbBrief(ref val) = out {
                if expects_brief_str && val.get("brief").and_then(Value::as_str).is_none() {
                    return Err(CliError::Usage(
                        "Remote /v1/space returned malformed kb_brief payload (expected string `brief` field)".into(),
                    ));
                }
            } else {
                return Err(CliError::Usage(
                    "Remote /v1/space returned unexpected SkillOut variant for kb_brief".into(),
                ));
            }
        }
        if let SkillOut::Doctor(ref mut doc) = out
            && let Some(obj) = doc.as_object_mut()
        {
            obj.insert(
                "backend".to_string(),
                json!({
                    "mode": "remote",
                    "target": self.base_url,
                    "origin": self.origin_key,
                }),
            );
        }
        Ok(out)
    }
}

/// Validates a remote Fireclick server URL (enforcing `https://` for all external hosts and
/// permitting `http://` exclusively for RFC 8252 loopback `127.0.0.1`, `localhost`, `[::1]`),
/// returning `(normalized_base_url, normalized_origin_key)`.
pub fn validate_and_normalize_remote_base_url(raw: &str) -> Result<(String, String), CliError> {
    let cleaned = normalize_remote_base_url(raw);
    let parsed = url::Url::parse(&cleaned).map_err(|e| {
        CliError::Usage(format!(
            "invalid remote URL '{raw}': {e} (expected `https://host` or loopback `http://127.0.0.1:<port>`)"
        ))
    })?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let is_loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1");
    if scheme != "https" && !(scheme == "http" && is_loopback) {
        return Err(CliError::Usage(format!(
            "insecure remote URL '{raw}': `https://` is required for all non-loopback remote endpoints"
        )));
    }
    let origin_key = match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    };
    let base_url = parsed.as_str().trim_end_matches('/').to_string();
    Ok((base_url, origin_key))
}

pub fn remote_auth_status(home: &FireclickHome, raw_url: &str) -> Result<Value, CliError> {
    let (base_url, origin_key) = validate_and_normalize_remote_base_url(raw_url)?;
    if std::env::var("FIRECLICK_MCP_BEARER_TOKEN").is_ok_and(|s| !s.trim().is_empty()) {
        return Ok(json!({
            "url": base_url,
            "origin": origin_key,
            "configured": true,
            "kind": "bearer",
            "source": "environment",
        }));
    }
    let allow_keychain = std::env::var("FIRECLICK_NO_KEYCHAIN").ok().as_deref() != Some("1");
    let bearer_key = origin_secret_account("remote_bearer", &origin_key);
    if let Some(sec) =
        resolve_secret_with_options(&bearer_key, home, None, &|_| None, allow_keychain)?
    {
        return Ok(json!({
            "url": base_url,
            "origin": origin_key,
            "configured": true,
            "kind": "bearer",
            "source": format!("{:?}", sec.source).to_ascii_lowercase(),
        }));
    }
    let oauth_key = origin_secret_account("remote_oauth", &origin_key);
    if let Some(sec) =
        resolve_secret_with_options(&oauth_key, home, None, &|_| None, allow_keychain)?
        && let Ok(bundle) = serde_json::from_str::<StoredRemoteOAuthBundle>(sec.expose())
    {
        return Ok(json!({
            "url": base_url,
            "origin": origin_key,
            "configured": true,
            "kind": "oauth2",
            "client_id": bundle.client_id,
            "expires_at": bundle.expires_at,
            "expired": bundle.expires_at > 0 && unix_now() >= bundle.expires_at,
            "has_refresh_token": bundle.refresh_token.is_some(),
            "source": format!("{:?}", sec.source).to_ascii_lowercase(),
        }));
    }
    Ok(json!({
        "url": base_url,
        "origin": origin_key,
        "configured": false,
    }))
}

/// Interactive RFC 8252 Loopback OAuth 2.1 + PKCE login flow (`fireclick auth login --remote <url>`).
/// Supplying a server-issued `--enrollment-token` (RFC 7591 Initial Access Token) or a
/// pre-provisioned confidential `--client-id` + `--client-secret` authorizes `space` scope.
#[allow(clippy::too_many_arguments)]
pub fn run_remote_oauth_login(
    home: &FireclickHome,
    raw_url: &str,
    bearer_token: Option<&str>,
    enrollment_token: Option<&str>,
    preprovisioned_client_id: Option<&str>,
    preprovisioned_client_secret: Option<&str>,
    file_only: bool,
) -> Result<Value, CliError> {
    let (base_url, origin_key) = validate_and_normalize_remote_base_url(raw_url)?;

    if let Some(tok) = bearer_token.map(str::trim).filter(|t| !t.is_empty()) {
        let bearer_key = origin_secret_account("remote_bearer", &origin_key);
        let src = store_secret_with_options(home, &bearer_key, tok, !file_only)?;
        return Ok(json!({
            "authenticated": true,
            "kind": "bearer",
            "origin": origin_key,
            "url": base_url,
            "source": format!("{src:?}").to_ascii_lowercase(),
        }));
    }

    let client = fc_ai::build_http_client(Duration::from_secs(10), Duration::from_secs(15));

    // 1. Discover Protected Resource -> Authorization Server metadata (falling back cleanly to origin/.well-known/oauth-authorization-server).
    let prm_url = format!("{origin_key}/.well-known/oauth-protected-resource");
    let prm_req = client.get(&prm_url);
    let auth_server_base = match fc_ai::block_on_io(async move {
        let r = prm_req
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| e.to_string())?;
        Ok::<Value, String>(r.json::<Value>().await.unwrap_or(Value::Null))
    }) {
        Ok(doc) => doc["authorization_servers"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map_or_else(
                || origin_key.clone(),
                |s| s.trim_end_matches('/').to_string(),
            ),
        Err(_) => origin_key.clone(),
    };

    let as_meta_url = format!("{auth_server_base}/.well-known/oauth-authorization-server");
    let meta_req = client.get(&as_meta_url);
    let meta: Value = fc_ai::block_on_io(async move {
        let r = meta_req
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| format!("send:{e}"))?;
        r.json::<Value>().await.map_err(|e| format!("json:{e}"))
    })
    .map_err(|e| {
        if let Some(rest) = e.strip_prefix("json:") {
            CliError::Usage(format!("invalid OAuth metadata JSON: {rest}"))
        } else {
            let rest = e.strip_prefix("send:").unwrap_or(&e);
            CliError::Usage(format!(
                "failed to discover OAuth 2.1 metadata at {as_meta_url}: {rest}"
            ))
        }
    })?;

    let registration_endpoint = meta["registration_endpoint"]
        .as_str()
        .ok_or_else(|| CliError::Usage("OAuth server missing `registration_endpoint`".into()))?;
    let authorization_endpoint = meta["authorization_endpoint"]
        .as_str()
        .ok_or_else(|| CliError::Usage("OAuth server missing `authorization_endpoint`".into()))?;
    let token_endpoint = meta["token_endpoint"]
        .as_str()
        .ok_or_else(|| CliError::Usage("OAuth server missing `token_endpoint`".into()))?
        .to_string();

    // 2. Bind ephemeral RFC 8252 loopback listener (`http://127.0.0.1:<port>/callback`).
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let local_port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{local_port}/callback");

    // 3. Use pre-provisioned confidential Space client if supplied, otherwise dynamically register.
    let (client_id, client_secret) = if let Some(cid) = preprovisioned_client_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let csec = preprovisioned_client_secret
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        (cid.to_string(), csec)
    } else {
        let reg_body = serde_json::to_vec(&json!({
            "client_name": "fireclick-cli",
            "redirect_uris": [&redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        }))?;
        let mut reg_req = client
            .post(registration_endpoint)
            .header("Content-Type", "application/json")
            .body(reg_body);
        if let Some(enroll_tok) = enrollment_token.map(str::trim).filter(|s| !s.is_empty()) {
            reg_req = reg_req.header("Authorization", format!("Bearer {enroll_tok}"));
        }
        let reg_json: Value = fc_ai::block_on_io(async move {
            let r = reg_req
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| format!("send:{e}"))?;
            r.json::<Value>().await.map_err(|e| format!("json:{e}"))
        })
        .map_err(|e| {
            if let Some(rest) = e.strip_prefix("json:") {
                CliError::Usage(format!("invalid registration response JSON: {rest}"))
            } else {
                let rest = e.strip_prefix("send:").unwrap_or(&e);
                CliError::Usage(format!("OAuth dynamic client registration failed: {rest}"))
            }
        })?;
        let cid = reg_json["client_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CliError::Usage("OAuth registration missing `client_id`".into()))?
            .to_string();
        (cid, None)
    };

    // 4. Generate PKCE S256 verifier + challenge + state.
    let verifier = random_url_safe(32)?;
    let challenge = pkce_s256(&verifier);
    let state = random_url_safe(18)?;

    let mut auth_url = url::Url::parse(authorization_endpoint)
        .map_err(|e| CliError::Usage(format!("invalid authorization_endpoint URL: {e}")))?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", "mcp space offline_access")
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    let auth_url_str = auth_url.to_string();

    if let Ok(hook_file) = std::env::var("FIRECLICK_OAUTH_AUTH_URL_FILE")
        && !hook_file.trim().is_empty()
    {
        let _ = std::fs::write(hook_file.trim(), &auth_url_str);
    }
    if std::env::var("FIRECLICK_NO_BROWSER").ok().as_deref() == Some("1") {
        eprintln!("Open this URL to authorize fireclick:\n  {auth_url_str}");
    } else {
        open_system_browser(&auth_url_str);
    }

    // 5. Wait for loopback OAuth redirect callback and exchange authorization_code.
    let (mut stream, _) = listener.accept()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut req_buf = [0_u8; 4096];
    let n = stream.read(&mut req_buf)?;
    let req_line = String::from_utf8_lossy(&req_buf[..n]);
    let first_line = req_line.lines().next().unwrap_or("");
    let path_and_query = first_line.split_whitespace().nth(1).unwrap_or("/");
    let cb_url = url::Url::parse(&format!("http://127.0.0.1:{local_port}{path_and_query}"))
        .map_err(|e| CliError::Usage(format!("malformed loopback callback request: {e}")))?;

    let mut code_opt: Option<String> = None;
    let mut state_opt: Option<String> = None;
    let mut err_opt: Option<String> = None;
    for (k, v) in cb_url.query_pairs() {
        match k.as_ref() {
            "code" => code_opt = Some(v.into_owned()),
            "state" => state_opt = Some(v.into_owned()),
            "error" => err_opt = Some(v.into_owned()),
            _ => {}
        }
    }

    if let Some(err_code) = err_opt {
        let _ = stream.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nAuthorization denied.\n",
        );
        return Err(CliError::Usage(format!(
            "OAuth authorization failed: {err_code}"
        )));
    }
    if state_opt.as_deref() != Some(state.as_str()) {
        let _ = stream.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nState mismatch.\n",
        );
        return Err(CliError::Usage(
            "OAuth callback CSRF state mismatch".to_string(),
        ));
    }
    let code = code_opt
        .filter(|c| !c.is_empty())
        .ok_or_else(|| CliError::Usage("OAuth callback missing `code`".into()))?;
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nfireclick authorized! You may close this tab.\n",
    );

    let mut form_ser = url::form_urlencoded::Serializer::new(String::new());
    form_ser
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", &code)
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("code_verifier", &verifier);
    if let Some(ref csec) = client_secret {
        form_ser.append_pair("client_secret", csec);
    }
    let form = form_ser.finish();
    let tok_req = client
        .post(&token_endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form.into_bytes());
    let tok_json: Value = fc_ai::block_on_io(async move {
        let r = tok_req
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| format!("send:{e}"))?;
        r.json::<Value>().await.map_err(|e| format!("json:{e}"))
    })
    .map_err(|e| {
        if let Some(rest) = e.strip_prefix("json:") {
            CliError::Usage(format!("invalid OAuth token JSON: {rest}"))
        } else {
            let rest = e.strip_prefix("send:").unwrap_or(&e);
            CliError::Usage(format!("OAuth token exchange failed: {rest}"))
        }
    })?;
    let access_token = tok_json["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::Usage("OAuth token response missing `access_token`".into()))?
        .to_string();
    let refresh_token = tok_json["refresh_token"].as_str().map(ToString::to_string);
    let expires_in = tok_json["expires_in"].as_i64().unwrap_or(3600);

    let bundle = StoredRemoteOAuthBundle {
        origin: origin_key.clone(),
        client_id: client_id.clone(),
        client_secret,
        token_endpoint,
        access_token,
        refresh_token,
        expires_at: unix_now() + expires_in,
    };
    let serialized = serde_json::to_string(&bundle)?;
    let oauth_key = origin_secret_account("remote_oauth", &origin_key);
    let src = store_secret_with_options(home, &oauth_key, &serialized, !file_only)?;

    Ok(json!({
        "authenticated": true,
        "kind": "oauth2",
        "origin": origin_key,
        "url": base_url,
        "client_id": client_id,
        "expires_at": bundle.expires_at,
        "source": format!("{src:?}").to_ascii_lowercase(),
    }))
}

fn origin_secret_account(prefix: &str, origin_key: &str) -> String {
    format!(
        "{prefix}_{}_{}",
        fc_core::sanitize_slug(origin_key),
        fc_core::short_sha256_hex(origin_key)
    )
}

struct RefreshLockGuard {
    path: std::path::PathBuf,
}

impl Drop for RefreshLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn acquire_oauth_refresh_lock(home: &FireclickHome, origin_key: &str) -> Option<RefreshLockGuard> {
    let locks_dir = home.as_path().join("locks");
    let _ = std::fs::create_dir_all(&locks_dir);
    let lock_path = locks_dir.join(format!(
        "oauth-refresh-{}.lock",
        fc_core::short_sha256_hex(origin_key)
    ));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                return Some(RefreshLockGuard { path: lock_path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = std::fs::metadata(&lock_path)
                    && let Ok(modified) = meta.modified()
                    && modified
                        .elapsed()
                        .is_ok_and(|age| age > Duration::from_secs(30))
                {
                    let _ = std::fs::remove_file(&lock_path);
                    continue;
                }
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    }
}

fn open_system_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(not(target_os = "macos"))]
    let cmd = "xdg-open";
    let _ = Command::new(cmd)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn random_url_safe(byte_len: usize) -> Result<String, CliError> {
    let mut bytes = vec![0_u8; byte_len];
    getrandom::fill(&mut bytes).map_err(|e| CliError::Usage(format!("OS CSPRNG failure: {e}")))?;
    Ok(BASE64_URL.encode(&bytes))
}

fn pkce_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    BASE64_URL.encode(digest)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}
