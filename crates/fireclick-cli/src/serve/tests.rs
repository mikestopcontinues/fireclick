use super::oauth::*;
use super::rate_limit::*;
use super::*;
use axum::body::Bytes;
use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use fc_core::db::DbConn as Connection;
use fc_core::fc_params as params;
use fc_core::{FireclickHome, ResolvedConfig};
use std::fs;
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
    let long_notes = "Stretch and fold every 30 minutes during the first two hours.\n".repeat(90);
    fs::write(
        vault_dir.join("recipes/sourdough.md"),
        format!("# Country Sourdough\n\nFerment bulk dough at 78F for 4 hours.\n\n{long_notes}"),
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
        .body(r#"{"op":{"op":"batch","payload":{"task":{"id":"t-clean","title":"Clean task"}}}}"#)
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
