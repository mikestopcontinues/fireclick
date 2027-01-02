use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::backend::{ExecutionContext, SpaceOpRequest, descriptor_for_runtime, execute_local_op};
use crate::mcp::dispatch_consumer_mcp_payload;
use crate::ops::CallerOrigin;
use crate::registry::{AccessProfile, authorize_op};

use super::oauth::{
    authorize_request, parse_json_bytes_rejecting_duplicate_keys, random_token_url_safe, unix_now,
};
use super::{
    REQUEST_TIMEOUT, RemoteSessionState, ServerState, json_no_store_response, json_response,
};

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

pub(super) async fn handle_space_info(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> Response {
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

pub(super) async fn handle_space_op(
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

pub(super) async fn handle_mcp_post(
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

pub(super) async fn handle_mcp_get(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> Response {
    if let Err(challenge) = authorize_request(&state, &headers, "mcp") {
        return challenge;
    }
    // Per MCP Streamable HTTP (2025-03-26 §2.2), servers without standalone push SSE return 405 Method Not Allowed.
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

pub(super) async fn handle_mcp_delete(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> Response {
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
