use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use fc_core::{
    Authority, Entry, EntryKind, Layer, LinkRelation, NewEntry, OpenDecisionInput, RuleEffect,
    TaskStatus,
};
use serde_json::{Value, json};

use crate::code_mode::{
    build_code_mode_hot3_tool_schemas, build_code_mode_tool_schemas,
    build_code_mode_tool_schemas_for_runtime,
};
use crate::runtime::{
    AgentRole, AppRuntime, CliError, TaskUpsertParams, ToolArchMode,
    canonical_git_repo_root_if_worktree_container, collapse_worktree_container_roots,
    detect_active_harness_id, exp_knowledge_v2_enabled, exp_output_compress_enabled,
    exp_r1_consensus_enabled, exp_subtractive_diet_enabled, exp_unhobbled_batch_enabled,
    is_plugin_install_dir, is_plugin_install_dir_path, knowledge_v2_default_enabled,
    resolve_effective_cwd, resolve_git_repo_root_for_path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RpcFraming {
    Newline,
    ContentLength,
}

pub fn run_mcp_stdio(explicit_cwd: Option<&Path>) -> Result<(), CliError> {
    run_mcp_stdio_with_overrides(
        explicit_cwd,
        &crate::backend::BackendSelectionOverrides::default(),
    )
}

pub fn run_mcp_stdio_with_overrides(
    explicit_cwd: Option<&Path>,
    overrides: &crate::backend::BackendSelectionOverrides,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

    // Never open or create a SQLite store inside a global plugin install directory
    // (such as `~/.gemini/config/plugins/fireclick`) before a real project root arrives via
    // `roots/list` or an explicit tool `cwd`.
    if explicit_cwd.is_none()
        && overrides.mode.is_none()
        && overrides.remote_url.is_none()
        && is_plugin_install_dir_path(&cwd)
    {
        return serve_mcp_stream_unbound_plugin(&cwd, &mut reader, &mut writer);
    }

    let backend =
        crate::backend::open_backend(&cwd, overrides, std::time::Duration::from_secs(15))?;

    match backend {
        crate::backend::AnyBackend::Local(mut lb) => {
            serve_mcp_stream(&mut lb.runtime, &mut reader, &mut writer)
        }
        crate::backend::AnyBackend::Remote(mut rb) => {
            serve_remote_proxy_mcp_stream(&mut rb, &mut reader, &mut writer)
        }
    }
}

fn serve_remote_proxy_mcp_stream<R: Read, W: Write>(
    remote: &mut crate::backend::RemoteMcpBackend,
    reader: &mut BufReader<R>,
    writer: &mut W,
) -> Result<(), CliError> {
    use crate::backend::{ExecutionContext, SkillBackend};
    while let Some((msg_str, framing)) = read_rpc_message(reader)? {
        let parsed: Value = match serde_json::from_str(&msg_str) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                write_rpc_message(writer, &err_resp, framing)?;
                continue;
            }
        };
        let req_id = match parsed.get("id") {
            Some(id) => id.clone(),
            None => continue,
        };
        let method = parsed.get("method").and_then(Value::as_str).unwrap_or("");
        let resp = match method {
            "initialize" => {
                let client_ver = parsed
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str)
                    .unwrap_or("2025-03-26");
                let negotiated = match client_ver {
                    "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
                    _ => "2025-03-26",
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": negotiated,
                        "capabilities": { "tools": { "listChanged": false } },
                        "serverInfo": {
                            "name": "fireclick",
                            "version": env!("CARGO_PKG_VERSION"),
                        }
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
            "tools/list" => {
                let desc = remote.descriptor();
                let mut tools = build_enabled_tool_schemas(&desc.layers);
                if desc.vault_enabled && desc.layers.contains(&Layer::Knowledge) {
                    let mut vault = build_vault_tool_schemas();
                    attach_mcp_tool_annotations(&mut vault);
                    tools.extend(vault);
                }
                json!({ "jsonrpc": "2.0", "id": req_id, "result": { "tools": tools } })
            }
            "tools/call" => {
                let params = parsed.get("params").unwrap_or(&Value::Null);
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").unwrap_or(&Value::Null);
                match crate::ops::SkillOp::from_mcp_call(tool_name, args) {
                    Ok(Some(op)) => match remote.execute(&ExecutionContext::agent(), op) {
                        Ok(out) => {
                            let val = out.into_json();
                            let pretty = serde_json::to_string_pretty(&val)
                                .unwrap_or_else(|_| val.to_string());
                            let mut res = json!({
                                "content": [{ "type": "text", "text": pretty }],
                                "isError": false,
                            });
                            if val.is_object()
                                && let Some(obj) = res.as_object_mut()
                            {
                                obj.insert("structuredContent".to_string(), val);
                            }
                            json!({ "jsonrpc": "2.0", "id": req_id, "result": res })
                        }
                        Err(err) => json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "content": [{ "type": "text", "text": err.to_string() }],
                                "isError": true,
                            }
                        }),
                    },
                    Ok(None) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": format!("Tool '{tool_name}' is host-bound and cannot run against a remote backend.")
                            }],
                            "isError": true,
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": err.to_string() }],
                            "isError": true,
                        }
                    }),
                }
            }
            "resources/list" => {
                json!({ "jsonrpc": "2.0", "id": req_id, "result": { "resources": [] } })
            }
            "prompts/list" => {
                json!({ "jsonrpc": "2.0", "id": req_id, "result": { "prompts": [] } })
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };
        write_rpc_message(writer, &resp, framing)?;
    }
    Ok(())
}

const MAX_CACHED_WORKSPACE_RUNTIMES: usize = 16;

enum DefaultRuntimeSlot<'a> {
    Borrowed(&'a mut AppRuntime),
    Owned(Box<AppRuntime>),
    UnboundPluginDir(PathBuf),
}

impl DefaultRuntimeSlot<'_> {
    fn as_ref(&self) -> Option<&AppRuntime> {
        match self {
            Self::Borrowed(rt) => Some(rt),
            Self::Owned(rt) => Some(rt),
            Self::UnboundPluginDir(_) => None,
        }
    }

    fn as_mut(&mut self) -> Option<&mut AppRuntime> {
        match self {
            Self::Borrowed(rt) => Some(rt),
            Self::Owned(rt) => Some(rt),
            Self::UnboundPluginDir(_) => None,
        }
    }

    fn display_root(&self) -> PathBuf {
        match self {
            Self::Borrowed(rt) => rt.config.workspace.workspace_root.clone(),
            Self::Owned(rt) => rt.config.workspace.workspace_root.clone(),
            Self::UnboundPluginDir(p) => p.clone(),
        }
    }
}

struct McpSessionState<'a> {
    default_slot: DefaultRuntimeSlot<'a>,
    default_is_plugin_dir: bool,
    workspace_roots: Vec<PathBuf>,
    cached_runtimes: BTreeMap<PathBuf, AppRuntime>,
    cache_order: VecDeque<PathBuf>,
    client_supports_roots: bool,
    pending_roots_req_id: Option<String>,
    next_server_req_id: u64,
}

impl<'a> McpSessionState<'a> {
    fn new(default_runtime: &'a mut AppRuntime) -> Self {
        let default_is_plugin_dir = is_plugin_install_dir(&default_runtime.config.workspace);
        Self {
            default_slot: DefaultRuntimeSlot::Borrowed(default_runtime),
            default_is_plugin_dir,
            workspace_roots: Vec::new(),
            cached_runtimes: BTreeMap::new(),
            cache_order: VecDeque::new(),
            client_supports_roots: false,
            pending_roots_req_id: None,
            next_server_req_id: 1,
        }
    }

    fn new_unbound_plugin(plugin_dir: PathBuf) -> Self {
        Self {
            default_slot: DefaultRuntimeSlot::UnboundPluginDir(plugin_dir),
            default_is_plugin_dir: true,
            workspace_roots: Vec::new(),
            cached_runtimes: BTreeMap::new(),
            cache_order: VecDeque::new(),
            client_supports_roots: false,
            pending_roots_req_id: None,
            next_server_req_id: 1,
        }
    }

    fn is_ambiguous_multi_root(&self) -> bool {
        self.workspace_roots.len() > 1
    }

    fn set_workspace_roots(&mut self, dirs: Vec<PathBuf>) {
        let mut unique = Vec::new();
        for dir in dirs {
            if is_plugin_install_dir_path(&dir) {
                continue;
            }
            let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
            if !unique.contains(&canon) {
                unique.push(canon);
            }
        }
        self.workspace_roots = collapse_worktree_container_roots(unique);
        if self.workspace_roots.len() == 1 {
            let only = self.workspace_roots[0].clone();
            self.try_rebind_default(&only);
        }
    }

    /// When multiple workspaces are attached to one MCP session and the caller omitted `cwd`,
    /// inspect absolute file paths in tool arguments (such as `anchors`, `path`, `file_path`,
    /// `paths`, or `soft_claim_paths`). Returns `Some(root)` only when every matched absolute
    /// path unambiguously belongs to the same single workspace root.
    fn infer_root_from_tool_args(&self, args: &Value) -> Option<PathBuf> {
        if self.workspace_roots.len() <= 1 {
            return None;
        }
        let mut raw_paths = Vec::new();
        collect_abs_paths_from_mcp_args(args, &mut raw_paths);
        if raw_paths.is_empty() {
            return None;
        }
        let mut matched_root: Option<PathBuf> = None;
        for raw in raw_paths {
            let Some(root) = match_path_to_workspace_root(&raw, &self.workspace_roots) else {
                continue;
            };
            match &matched_root {
                None => matched_root = Some(root),
                Some(prev) if prev == &root => {}
                Some(_) => return None,
            }
        }
        matched_root
    }

    fn try_rebind_default(&mut self, ws_root: &Path) {
        if let Some(rt) = self.default_slot.as_ref()
            && ws_root == rt.config.workspace.workspace_root
        {
            if !is_plugin_install_dir(&rt.config.workspace) {
                self.default_is_plugin_dir = false;
            }
            return;
        }
        if let Ok(rebound) = AppRuntime::open(ws_root)
            && !is_plugin_install_dir(&rebound.config.workspace)
        {
            match &mut self.default_slot {
                DefaultRuntimeSlot::Borrowed(rt) => {
                    **rt = rebound;
                }
                DefaultRuntimeSlot::Owned(_) | DefaultRuntimeSlot::UnboundPluginDir(_) => {
                    self.default_slot = DefaultRuntimeSlot::Owned(Box::new(rebound));
                }
            }
            self.default_is_plugin_dir = false;
        }
    }

    fn build_roots_list_request(&mut self) -> Value {
        let req_id = format!("fc-roots-{}", self.next_server_req_id);
        self.next_server_req_id = self.next_server_req_id.saturating_add(1);
        self.pending_roots_req_id = Some(req_id.clone());
        json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "roots/list",
        })
    }

    fn handle_client_response(&mut self, parsed: &Value) {
        let Some(expected_id) = self.pending_roots_req_id.as_deref() else {
            return;
        };
        if parsed.get("id").and_then(Value::as_str) != Some(expected_id) {
            return;
        }
        self.pending_roots_req_id = None;
        let Some(roots) = parsed
            .get("result")
            .and_then(|r| r.get("roots"))
            .and_then(Value::as_array)
        else {
            return;
        };
        let dirs: Vec<PathBuf> = roots
            .iter()
            .filter_map(|r| r.get("uri").and_then(Value::as_str))
            .filter_map(parse_file_uri_dir)
            .collect();
        // When `fireclick mcp` was already launched inside a real project workspace (not a global
        // plugin install dir) and the client's `roots/list` places that exact project root first
        // followed by global `additionalDirectories` (e.g. Claude Code's `~/.claude/settings.json`
        // extra dirs like `/private/tmp`), keep the project root cleanly bound instead of falsely
        // triggering multi-workspace ambiguity.
        if !self.default_is_plugin_dir
            && dirs.len() > 1
            && let Some(rt) = self.default_slot.as_ref()
        {
            let default_canon = std::fs::canonicalize(&rt.config.workspace.workspace_root)
                .unwrap_or_else(|_| rt.config.workspace.workspace_root.clone());
            let first_canon = std::fs::canonicalize(&dirs[0]).unwrap_or_else(|_| dirs[0].clone());
            if first_canon == default_canon {
                self.workspace_roots = vec![default_canon];
                return;
            }
        }
        self.set_workspace_roots(dirs);
    }

    fn runtime_for_cwd(&mut self, raw_cwd: &str) -> Result<&mut AppRuntime, CliError> {
        let trimmed = raw_cwd.trim();
        if trimmed.is_empty() {
            return Err(CliError::Usage(
                "`cwd` must be a non-empty directory path.".to_string(),
            ));
        }
        let pb = PathBuf::from(trimmed);
        if !pb.is_dir() {
            return Err(CliError::Usage(format!(
                "`cwd` directory does not exist: {}",
                pb.display()
            )));
        }
        let canon_raw = std::fs::canonicalize(&pb).unwrap_or(pb);
        let canon = canonical_git_repo_root_if_worktree_container(&canon_raw).unwrap_or(canon_raw);
        if !self.default_is_plugin_dir
            && let Some(rt) = self.default_slot.as_ref()
        {
            let default_canon = std::fs::canonicalize(&rt.config.workspace.workspace_root)
                .unwrap_or_else(|_| rt.config.workspace.workspace_root.clone());
            if canon == default_canon
                && let Some(rt_mut) = self.default_slot.as_mut()
            {
                return Ok(rt_mut);
            }
        }
        if !self.cached_runtimes.contains_key(&canon) {
            let opened = AppRuntime::open(&canon)?;
            while self.cached_runtimes.len() >= MAX_CACHED_WORKSPACE_RUNTIMES {
                if let Some(evict) = self.cache_order.pop_front() {
                    self.cached_runtimes.remove(&evict);
                } else {
                    break;
                }
            }
            self.cached_runtimes.insert(canon.clone(), opened);
            self.cache_order.push_back(canon.clone());
        }
        self.cached_runtimes.get_mut(&canon).ok_or_else(|| {
            CliError::Usage(format!(
                "failed to open workspace runtime for {}",
                canon.display()
            ))
        })
    }
}

fn tool_allowed_without_cwd_in_global_plugin_mode(tool_name: &str, args: &Value) -> bool {
    if tool_name == "fc_doctor" {
        return true;
    }
    tool_name == "fc_status"
        && matches!(
            args.get("mode").and_then(Value::as_str),
            Some("portfolio" | "secretary" | "doctor" | "projects")
        )
}

fn attach_local_cwd_property(tools: &mut [Value]) {
    let cwd_prop = json!({
        "type": "string",
        "description": "Optional absolute path to the target workspace/repository directory (required when fireclick mcp is running globally from a plugin install directory)."
    });
    for tool in tools.iter_mut() {
        let Some(schema) = tool
            .as_object_mut()
            .and_then(|obj| obj.get_mut("inputSchema"))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        let props = schema
            .entry("properties".to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(map) = props.as_object_mut()
            && !map.contains_key("cwd")
        {
            map.insert("cwd".to_string(), cwd_prop.clone());
        }
    }
}

pub fn serve_mcp_stream<R: Read, W: Write>(
    runtime: &mut AppRuntime,
    reader: &mut BufReader<R>,
    writer: &mut W,
) -> Result<(), CliError> {
    let mut state = McpSessionState::new(runtime);
    serve_mcp_stream_with_state(&mut state, reader, writer)
}

fn serve_mcp_stream_unbound_plugin<R: Read, W: Write>(
    plugin_dir: &Path,
    reader: &mut BufReader<R>,
    writer: &mut W,
) -> Result<(), CliError> {
    let mut state = McpSessionState::new_unbound_plugin(plugin_dir.to_path_buf());
    serve_mcp_stream_with_state(&mut state, reader, writer)
}

fn serve_mcp_stream_with_state<R: Read, W: Write>(
    state: &mut McpSessionState<'_>,
    reader: &mut BufReader<R>,
    writer: &mut W,
) -> Result<(), CliError> {
    while let Some((msg_str, framing)) = read_rpc_message(reader)? {
        let parsed: Value = match serde_json::from_str(&msg_str) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {e}"),
                    }
                });
                write_rpc_message(writer, &err_resp, framing)?;
                continue;
            }
        };

        // Handle JSON-RPC responses from the client to server-initiated requests (e.g. `roots/list`).
        if !parsed.is_array()
            && parsed.get("method").is_none()
            && parsed.get("id").is_some()
            && (parsed.get("result").is_some() || parsed.get("error").is_some())
        {
            state.handle_client_response(&parsed);
            continue;
        }

        // Request workspace roots when the client advertises `capabilities.roots`.
        if !parsed.is_array()
            && parsed.get("id").is_none()
            && matches!(
                parsed.get("method").and_then(Value::as_str),
                Some("notifications/initialized" | "notifications/roots/list_changed")
            )
            && state.client_supports_roots
        {
            let req = state.build_roots_list_request();
            write_rpc_message(writer, &req, framing)?;
            continue;
        }

        let is_tool_call = !parsed.is_array()
            && parsed.get("method").and_then(Value::as_str) == Some("tools/call");
        let track_list_change = is_tool_call
            && !state.default_is_plugin_dir
            && !state.is_ambiguous_multi_root()
            && !crate::runtime::exp_subtractive_diet_enabled()
            && state.default_slot.as_ref().is_some_and(|rt| {
                matches!(
                    rt.effective_tool_arch_mode(),
                    ToolArchMode::LazyL1Cache | ToolArchMode::AdaptiveModel
                )
            });
        let before_names = track_list_change
            .then(|| state.default_slot.as_ref().map(active_tool_names))
            .flatten();

        if let Some(resp) = dispatch_mcp_payload_with_session(state, &parsed, true, false) {
            write_rpc_message(writer, &resp, framing)?;
        }

        if let Some(prev) = before_names
            && let Some(rt) = state.default_slot.as_ref()
        {
            let after = active_tool_names(rt);
            if prev != after {
                let notif = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/tools/list_changed",
                });
                write_rpc_message(writer, &notif, framing)?;
            }
        }
    }

    Ok(())
}

pub fn dispatch_mcp_payload(
    runtime: &mut AppRuntime,
    parsed: &Value,
    allow_workspace_rebind: bool,
    remote_mode: bool,
) -> Option<Value> {
    let mut state = McpSessionState::new(runtime);
    dispatch_mcp_payload_with_session(&mut state, parsed, allow_workspace_rebind, remote_mode)
}

fn dispatch_mcp_payload_with_session(
    state: &mut McpSessionState<'_>,
    parsed: &Value,
    allow_workspace_rebind: bool,
    remote_mode: bool,
) -> Option<Value> {
    if let Some(batch) = parsed.as_array() {
        let mut responses = Vec::new();
        for item in batch {
            if let Some(resp) =
                dispatch_rpc_request_session(state, item, allow_workspace_rebind, remote_mode)
            {
                responses.push(resp);
            }
        }
        if responses.is_empty() {
            None
        } else {
            Some(Value::Array(responses))
        }
    } else {
        dispatch_rpc_request_session(state, parsed, allow_workspace_rebind, remote_mode)
    }
}

fn read_rpc_message<R: Read>(
    reader: &mut BufReader<R>,
) -> Result<Option<(String, RpcFraming)>, CliError> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            let content_len = rest
                .trim()
                .parse::<usize>()
                .map_err(|e| CliError::Usage(format!("invalid MCP Content-Length header: {e}")))?;

            // Consume remaining HTTP-style headers until blank line.
            loop {
                let mut hdr = String::new();
                let hn = reader.read_line(&mut hdr)?;
                if hn == 0 || hdr.trim().is_empty() {
                    break;
                }
            }

            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body)?;
            let text = String::from_utf8(body)
                .map_err(|e| CliError::Usage(format!("MCP payload was not valid UTF-8: {e}")))?;
            return Ok(Some((text, RpcFraming::ContentLength)));
        }

        return Ok(Some((trimmed.to_string(), RpcFraming::Newline)));
    }
}

fn write_rpc_message<W: Write>(
    writer: &mut W,
    payload: &Value,
    framing: RpcFraming,
) -> Result<(), CliError> {
    let serialized = serde_json::to_string(payload)?;
    match framing {
        RpcFraming::Newline => {
            writer.write_all(serialized.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        RpcFraming::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", serialized.len());
            writer.write_all(header.as_bytes())?;
            writer.write_all(serialized.as_bytes())?;
        }
    }
    writer.flush()?;
    Ok(())
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_file_uri_dir(raw_uri: &str) -> Option<PathBuf> {
    let trimmed = raw_uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("file://localhost")
        .or_else(|| trimmed.strip_prefix("file://"))
        .unwrap_or(trimmed);
    let decoded = percent_decode_path(stripped);
    let pb = PathBuf::from(decoded);
    pb.is_dir().then_some(pb)
}

fn collect_abs_paths_from_mcp_args(val: &Value, out: &mut Vec<PathBuf>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let key_l = k.to_ascii_lowercase();
                if matches!(
                    key_l.as_str(),
                    "path"
                        | "file_path"
                        | "filepath"
                        | "paths"
                        | "anchors"
                        | "anchor"
                        | "files"
                        | "touched_files"
                        | "soft_claim_paths"
                        | "claim_paths"
                ) {
                    collect_abs_path_values(v, out);
                } else if matches!(
                    key_l.as_str(),
                    "entries" | "tasks" | "decisions" | "items" | "rules" | "facts"
                ) {
                    collect_abs_paths_from_mcp_args(v, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_abs_paths_from_mcp_args(item, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn collect_abs_path_values(val: &Value, out: &mut Vec<PathBuf>) {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            let stripped = trimmed
                .strip_prefix("file:")
                .or_else(|| trimmed.strip_prefix("symbol:"))
                .unwrap_or(trimmed);
            let path_part = stripped.split('#').next().unwrap_or(stripped).trim();
            let pb = PathBuf::from(path_part);
            if pb.is_absolute() {
                out.push(pb);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_abs_path_values(item, out);
            }
        }
        Value::Object(map) => {
            for key in ["path", "file", "target_ref", "ref"] {
                if let Some(v) = map.get(key) {
                    collect_abs_path_values(v, out);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn canonicalize_or_existing_ancestor(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let mut suffix = Vec::new();
    let mut cursor = Some(path);
    while let Some(p) = cursor {
        if let Ok(c) = std::fs::canonicalize(p) {
            let mut out = c;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        if let Some(name) = p.file_name() {
            suffix.push(name.to_os_string());
        }
        cursor = p.parent();
    }
    path.to_path_buf()
}

fn match_path_to_workspace_root(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let norm = canonicalize_or_existing_ancestor(path);
    let mut best: Option<(usize, PathBuf)> = None;
    for root in roots {
        if norm == *root || norm.starts_with(root) {
            let depth = root.components().count();
            if best.as_ref().is_none_or(|(d, _)| depth > *d) {
                best = Some((depth, root.clone()));
            }
        }
    }
    if best.is_some() {
        return best.map(|(_, r)| r);
    }
    if let Some(canon_repo) = resolve_git_repo_root_for_path(&norm)
        && roots.contains(&canon_repo)
    {
        return Some(canon_repo);
    }
    None
}

fn extract_init_workspace_roots(params: &Value) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(arr) = params.get("workspaceFolders").and_then(Value::as_array) {
        for folder in arr {
            if let Some(uri) = folder.get("uri").and_then(Value::as_str)
                && let Some(dir) = parse_file_uri_dir(uri)
                && !roots.contains(&dir)
            {
                roots.push(dir);
            }
        }
    }
    if roots.is_empty()
        && let Some(raw_uri) = params
            .get("rootUri")
            .and_then(Value::as_str)
            .or_else(|| params.get("rootPath").and_then(Value::as_str))
        && let Some(dir) = parse_file_uri_dir(raw_uri)
    {
        roots.push(dir);
    }
    roots
}

fn dispatch_rpc_request_session(
    state: &mut McpSessionState<'_>,
    req: &Value,
    allow_workspace_rebind: bool,
    remote_mode: bool,
) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").unwrap_or(&Value::Null);

    // Notifications (no `id`) do not receive responses.
    let req_id = id?;

    match method {
        "initialize" => {
            if allow_workspace_rebind {
                if params.pointer("/capabilities/roots").is_some_and(Value::is_object) {
                    state.client_supports_roots = true;
                }
                let init_roots = extract_init_workspace_roots(params);
                if !init_roots.is_empty() {
                    state.set_workspace_roots(init_roots);
                }
            }
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            let negotiated = match client_ver {
                "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
                _ => "2025-03-26",
            };
            let list_changed = !remote_mode
                && !state.default_is_plugin_dir
                && !state.is_ambiguous_multi_root()
                && !crate::runtime::exp_subtractive_diet_enabled()
                && state.default_slot.as_ref().is_some_and(|rt| {
                    matches!(
                        rt.effective_tool_arch_mode(),
                        ToolArchMode::LazyL1Cache | ToolArchMode::AdaptiveModel
                    )
                });
            let mut result_obj = json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": {
                        "listChanged": list_changed
                    }
                },
                "serverInfo": {
                    "name": "fireclick",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            });
            if remote_mode
                && let Some(rt) = state.default_slot.as_ref()
                && let Some(obj) = result_obj.as_object_mut()
            {
                obj.insert(
                    "instructions".to_string(),
                    Value::String(remote_server_instructions(
                        &rt.config.layers,
                        rt.vault_is_active(),
                    )),
                );
            }
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": result_obj,
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        })),
        "tools/list" => {
            let include_vault = state
                .default_slot
                .as_ref()
                .is_some_and(AppRuntime::vault_is_active);
            let mut tools = if remote_mode {
                let layers = state
                    .default_slot
                    .as_ref()
                    .map_or(&[Layer::Knowledge, Layer::Tasks, Layer::Workflow][..], |rt| {
                        rt.config.layers.as_slice()
                    });
                build_remote_tool_schemas(layers, include_vault)
            } else if state.default_is_plugin_dir || state.is_ambiguous_multi_root() {
                let all_layers = [Layer::Knowledge, Layer::Tasks, Layer::Workflow];
                let mut base = build_enabled_tool_schemas(&all_layers);
                attach_local_cwd_property(&mut base);
                base
            } else if let Some(rt) = state.default_slot.as_ref() {
                let mut base = build_enabled_tool_schemas_for_runtime(rt);
                if include_vault
                    && rt.config.layers.contains(&Layer::Knowledge)
                    && !matches!(
                        rt.effective_tool_arch_mode(),
                        ToolArchMode::CapFs
                            | ToolArchMode::CodeModePure
                            | ToolArchMode::Core4
                    )
                {
                    base.extend(build_vault_tool_schemas());
                }
                if allow_workspace_rebind {
                    attach_local_cwd_property(&mut base);
                }
                base
            } else {
                let all_layers = [Layer::Knowledge, Layer::Tasks, Layer::Workflow];
                let mut base = build_enabled_tool_schemas(&all_layers);
                attach_local_cwd_property(&mut base);
                base
            };
            attach_mcp_tool_annotations(&mut tools);
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "tools": tools,
                }
            }))
        }
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            let explicit_cwd = if !remote_mode && allow_workspace_rebind {
                args.get("cwd").and_then(Value::as_str)
            } else {
                None
            };

            let target_runtime: Result<&mut AppRuntime, CliError> = if let Some(raw_cwd) =
                explicit_cwd
            {
                state.runtime_for_cwd(raw_cwd)
            } else if !remote_mode
                && state.is_ambiguous_multi_root()
                && !tool_allowed_without_cwd_in_global_plugin_mode(tool_name, args)
            {
                if let Some(inferred) = state.infer_root_from_tool_args(args) {
                    state.runtime_for_cwd(&inferred.to_string_lossy())
                } else {
                    let roots_list = state
                        .workspace_roots
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let example_root = state
                        .workspace_roots
                        .first().map_or_else(|| "/path/to/repo".to_string(), |p| p.display().to_string());
                    Err(CliError::Usage(format!(
                        "Multiple workspaces are active ([{roots_list}]); pass `cwd` set to the target workspace path (e.g. {{\"cwd\": \"{example_root}\", ...}}) so knowledge, tasks, and sessions never cross-contaminate across repositories."
                    )))
                }
            } else if !remote_mode
                && state.default_is_plugin_dir
                && !tool_allowed_without_cwd_in_global_plugin_mode(tool_name, args)
            {
                Err(CliError::Usage(format!(
                    "fireclick mcp is running globally from its plugin directory ({}); pass `cwd` set to the active workspace path (e.g. {{\"cwd\": \"/path/to/repo\", ...}}) so knowledge, tasks, and sessions target the right project.",
                    state.default_slot.display_root().display()
                )))
            } else if !remote_mode
                && allow_workspace_rebind
                && crate::runtime::exp_w11_ambient_route_enabled()
                && let Some(ambient_root) = state
                    .default_slot
                    .as_ref()
                    .filter(|rt| {
                        !rt.config.workspace.is_git_repo
                            && crate::runtime::is_non_project_ambient_dir(
                                &rt.config.workspace.workspace_root,
                            )
                    })
                    .map(|rt| rt.config.workspace.workspace_root.clone())
                && let Some(redirected) =
                    crate::hooks::infer_git_repo_from_mcp_args(&ambient_root, args)
                        .or_else(crate::hooks::lookup_ambient_session_repo_redirect_for_mcp)
            {
                state.runtime_for_cwd(&redirected.to_string_lossy())
            } else if let Some(rt) = state.default_slot.as_mut() {
                Ok(rt)
            } else {
                // Global unbound plugin-dir mode calling `fc_doctor` or `fc_status(mode='portfolio')`
                // without `cwd`: answer read-only diagnostics directly without opening/creating a
                // store for the plugin install directory.
                let plugin_dir = state.default_slot.display_root();
                let global_val = if tool_name == "fc_doctor" {
                    let home = fc_core::FireclickHome::resolve()
                        .map_or_default(|h| h.as_path().display().to_string());
                    json!({
                        "ok": true,
                        "mode": "global_plugin_unbound",
                        "version": env!("CARGO_PKG_VERSION"),
                        "harness": detect_active_harness_id(),
                        "plugin_dir": plugin_dir.display().to_string(),
                        "fireclick_home": home,
                        "hint": "Pass `cwd` set to an active repository path for workspace-scoped checks, entries, and tasks.",
                    })
                } else {
                    json!({
                        "ok": true,
                        "mode": "global_plugin_unbound",
                        "hint": "Pass `cwd` (or `scan_dir`) to inspect a project or portfolio.",
                    })
                };
                let compact =
                    serde_json::to_string(&global_val).unwrap_or_else(|_| global_val.to_string());
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{ "type": "text", "text": compact }],
                        "structuredContent": global_val,
                        "isError": false,
                    }
                }));
            };

            let call_res = match target_runtime {
                Ok(rt) => {
                    let _ = rt.sync_jsonl_on_open();
                    invoke_mcp_tool(rt, tool_name, args).map(|raw_val| {
                        let store_dir = rt.config.workspace.store_dir.clone();
                        (raw_val, store_dir)
                    })
                }
                Err(err) => Err(err),
            };

            match call_res {
                Ok((raw_val, store_dir)) => {
                    let val = if !remote_mode
                        && exp_output_compress_enabled()
                        && tool_name != "fc_code"
                        && !bool_arg(args, &["raw"]).unwrap_or(false)
                    {
                        maybe_compress_mcp_output(&store_dir, tool_name, &raw_val)
                    } else {
                        raw_val
                    };
                    if !remote_mode && exp_subtractive_diet_enabled() {
                        let slim = compact_mcp_value(&val);
                        let compact =
                            serde_json::to_string(&slim).unwrap_or_else(|_| slim.to_string());
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "content": [
                                    {
                                        "type": "text",
                                        "text": compact,
                                    }
                                ],
                                "isError": false,
                            }
                        }))
                    } else {
                        let pretty =
                            serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                        let mut call_result = json!({
                            "content": [
                                {
                                    "type": "text",
                                    "text": pretty,
                                }
                            ],
                            "isError": false,
                        });
                        if val.is_object()
                            && let Some(obj) = call_result.as_object_mut()
                        {
                            obj.insert("structuredContent".to_string(), val);
                        }
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": call_result,
                        }))
                    }
                }
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": err.to_string(),
                            }
                        ],
                        "isError": true,
                    }
                })),
            }
        }
        "resources/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "resources": [] }
        })),
        "prompts/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "prompts": [] }
        })),
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}"),
            }
        })),
    }
}

fn active_tool_names(runtime: &AppRuntime) -> Vec<String> {
    build_enabled_tool_schemas_for_runtime(runtime)
        .into_iter()
        .filter_map(|t| {
            t.get("name")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .collect()
}

pub fn build_enabled_tool_schemas_for_runtime(runtime: &AppRuntime) -> Vec<Value> {
    let layers = &runtime.config.layers;
    match runtime.effective_tool_arch_mode() {
        ToolArchMode::CapFs => Vec::new(),
        ToolArchMode::CodeModePure => {
            build_code_mode_tool_schemas_for_runtime(runtime, false, false)
        }
        ToolArchMode::CodeModeHybrid => {
            build_code_mode_tool_schemas_for_runtime(runtime, true, false)
        }
        ToolArchMode::CodeModeHot3 => build_code_mode_tool_schemas_for_runtime(runtime, true, true),
        ToolArchMode::Core4 => build_core4_tool_schemas(runtime),
        ToolArchMode::LazyL1Cache | ToolArchMode::AdaptiveModel => {
            build_lazy_l1_cache_tool_schemas(runtime)
        }
        ToolArchMode::DefaultAdaptive => build_enabled_tool_schemas(layers),
    }
}

fn build_lazy_l1_cache_tool_schemas(runtime: &AppRuntime) -> Vec<Value> {
    let layers = &runtime.config.layers;
    let role = AgentRole::resolve(None);
    let all_unhobbled = build_unhobbled_tool_schemas(layers);
    let full = build_explicit_tool_schemas(layers, false);

    let code_tools = build_code_mode_tool_schemas(layers, false);

    let find_tool = |name: &str| -> Option<Value> {
        all_unhobbled
            .iter()
            .chain(full.iter())
            .chain(code_tools.iter())
            .find(|t| t.get("name").and_then(Value::as_str) == Some(name))
            .cloned()
    };

    let mut wanted: Vec<&str> = match role {
        AgentRole::Critic => vec!["fc_status", "fc_kb_query", "fc_sessions_search"],
        AgentRole::Worker => vec!["fc_status", "fc_batch", "fc_kb_query", "fc_task_transition"],
        AgentRole::Director => {
            let mut hot = vec!["fc_status", "fc_batch", "fc_task_transition", "fc_kb_query"];
            let entries = runtime.store.list_active_entries().unwrap_or_default();
            let all_tasks = runtime.store.list_all_tasks().unwrap_or_default();
            let has_decision = entries.iter().any(|e| {
                e.open_decision
                    || e.kind == EntryKind::Decision
                    || e.tags.iter().any(|t| t.starts_with("horizon:"))
            });
            let has_drift = entries.iter().any(|e| {
                e.anchors.iter().any(|a| a.drifted)
                    || e.tags.iter().any(|t| t.starts_with("contradiction:"))
            });
            if has_decision {
                hot.push("fc_decide");
            }
            let sess_ctx = runtime.session_query_context(None, None);
            let has_unresolved_ep = runtime
                .sessions
                .list_episodes(&sess_ctx, None, Some("failure"), true, 1)
                .is_ok_and(|v| !v.is_empty());
            let has_cold_l2 = entries.len() <= 2
                && runtime
                    .sessions
                    .summary(&sess_ctx)
                    .is_ok_and(|s| s.session_count > 0);
            if has_drift || has_unresolved_ep || has_cold_l2 {
                hot.push("fc_sessions_search");
            }
            if entries.len() + all_tasks.len() >= 8
                || has_unresolved_ep
                || crate::runtime::exp_subtractive_diet_enabled()
            {
                hot.push("fc_code");
            }
            let has_leases = runtime
                .store
                .list_active_workstream_leases()
                .is_ok_and(|v| !v.is_empty());
            let multi_in_progress = all_tasks
                .iter()
                .filter(|t| t.status == TaskStatus::InProgress)
                .count()
                >= 2;
            if has_leases || multi_in_progress {
                hot.push("fc_task_claim");
            }
            hot
        }
    };
    wanted.dedup();
    wanted.into_iter().filter_map(find_tool).collect()
}

pub fn build_enabled_tool_schemas(layers: &[Layer]) -> Vec<Value> {
    let mut tools = match ToolArchMode::resolve() {
        ToolArchMode::CapFs => Vec::new(),
        ToolArchMode::CodeModePure => build_code_mode_tool_schemas(layers, false),
        ToolArchMode::CodeModeHybrid => build_code_mode_tool_schemas(layers, true),
        ToolArchMode::CodeModeHot3 => build_code_mode_hot3_tool_schemas(layers),
        ToolArchMode::Core4 => build_core4_tool_schemas_for_layers(layers, false),
        ToolArchMode::LazyL1Cache | ToolArchMode::AdaptiveModel | ToolArchMode::DefaultAdaptive => {
            if exp_unhobbled_batch_enabled() {
                build_unhobbled_tool_schemas(layers)
            } else if exp_knowledge_v2_enabled() {
                let harness = detect_active_harness_id();
                if matches!(harness, "claude-code" | "pi") {
                    build_unhobbled_tool_schemas(layers)
                } else {
                    build_adaptive_k2_tool_schemas(layers)
                }
            } else if knowledge_v2_default_enabled() {
                match detect_active_harness_id() {
                    "claude-code" => build_unhobbled_tool_schemas(layers),
                    "codex" | "grok" => build_adaptive_k2_tool_schemas(layers),
                    "antigravity" => {
                        let mut full = build_explicit_tool_schemas(layers, false);
                        if let Some(batch) = build_unhobbled_tool_schemas(layers)
                            .into_iter()
                            .find(|t| t.get("name").and_then(Value::as_str) == Some("fc_batch"))
                        {
                            full.push(batch);
                        }
                        if let Some(code) = build_code_mode_tool_schemas(layers, false)
                            .into_iter()
                            .find(|t| t.get("name").and_then(Value::as_str) == Some("fc_code"))
                        {
                            full.push(code);
                        }
                        full
                    }
                    _ => build_explicit_tool_schemas(layers, false),
                }
            } else {
                build_explicit_tool_schemas(layers, false)
            }
        }
    };
    attach_mcp_tool_annotations(&mut tools);
    tools
}

pub use crate::registry::{
    attach_mcp_tool_annotations, build_explicit_tool_schemas, build_remote_tool_schemas,
    build_vault_tool_schemas, remote_server_instructions,
};

fn build_unhobbled_tool_schemas(layers: &[Layer]) -> Vec<Value> {
    let mut tools = Vec::new();
    let has_kb = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);

    if has_kb || has_tasks {
        tools.push(json!({
            "name": "fc_batch",
            "description": "Execute multiple knowledge and task mutations in ONE atomic turn (preferred over sequential single-record calls): record facts/rules (`entries`), supersede outdated entries (`supersedes`), open/pre-answer/answer decisions (`decisions`), create/update tasks (`tasks`), and start/recheck/close tasks (`transitions`). Returns the updated frontier.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entries": {
                        "type": "array",
                        "description": "L1 facts, decisions, or rules to record (`rule_effect='verify'` for semantic code/security invariants; `'block'` requires `freeze_paths=true`).",
                        "items": {
                            "type": "object",
                            "required": ["kind", "title", "body"],
                            "properties": {
                                "id": { "type": "string" },
                                "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                                "title": { "type": "string" },
                                "body": { "type": "string" },
                                "authority": { "type": "string", "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"] },
                                "rule_effect": { "type": "string", "enum": ["guide", "verify", "block"] },
                                "freeze_paths": { "type": "boolean" },
                                "source_quote": { "type": "string" },
                                "applies_to": { "type": "array", "items": { "type": "string" } },
                                "always_include": { "type": "boolean" },
                                "tags": { "type": "array", "items": { "type": "string" } },
                                "anchors": { "type": "array", "items": { "type": "string" }, "description": "Use 'file:<relpath>' or 'symbol:<relpath>#<SymbolName>'." }
                            }
                        }
                    },
                    "supersedes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["id", "title", "body"],
                            "properties": {
                                "id": { "type": "string" },
                                "new_id": { "type": "string" },
                                "title": { "type": "string" },
                                "body": { "type": "string" },
                                "authority": { "type": "string" },
                                "source_quote": { "type": "string" },
                                "anchors": { "type": "array", "items": { "type": "string" } },
                                "tags": { "type": "array", "items": { "type": "string" } }
                            }
                        }
                    },
                    "decisions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "action": { "type": "string", "enum": ["open", "preanswer", "answer", "reject"] },
                                "rejection_kind": { "type": "string", "enum": ["permanent", "transient", "owner_call", "not_ours", "already_fixed"] },
                                "retry_after_utc": { "type": "string" },
                                "id": { "type": "string" },
                                "ref": { "type": "string", "description": "Optional intra-batch symbolic reference alias." },
                                "title": { "type": "string" },
                                "body": { "type": "string" },
                                "recommended": { "type": "string" },
                                "options": { "type": "array", "items": { "type": "string" } },
                                "requires": { "type": "array", "items": { "type": "string" } },
                                "blocks": { "type": "array", "items": { "type": "string" } },
                                "pre_answer": { "type": "string" },
                                "uses": { "type": "array", "items": { "type": "string" } },
                                "answer": { "type": "string" },
                                "source_quote": { "type": "string" },
                                "anchors": { "type": "array", "items": { "type": "string" } }
                            }
                        }
                    },
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "ref": { "type": "string", "description": "Optional intra-batch symbolic reference alias." },
                                "title": { "type": "string" },
                                "body": { "type": "string" },
                                "spec": { "type": "string" },
                                "done_when": { "type": "string" },
                                "owner": { "type": "string" },
                                "kind": { "type": "string", "enum": ["research", "decision", "design", "build", "review", "verify", "delivery"] },
                                "stream": { "type": "string" },
                                "not_before_utc": { "type": "string" },
                                "requires": { "type": "array", "items": { "type": "string" } },
                                "blocks": { "type": "array", "items": { "type": "string" } },
                                "uses": { "type": "array", "items": { "type": "string" } },
                                "claim_paths": { "type": "array", "items": { "type": "string" } }
                            }
                        }
                    },
                    "transitions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["id", "status"],
                            "properties": {
                                "id": { "type": "string" },
                                "status": { "type": "string", "enum": ["begin", "start", "in_progress", "block", "recheck", "finish", "done", "cancel"] },
                                "owner": { "type": "string" },
                                "stream": { "type": "string" },
                                "waiting_on": { "type": "string" },
                                "recheck_note": { "type": "string" },
                                "verified_by": { "type": "string" },
                                "next_id": { "type": "string" },
                                "chain_next_ready": { "type": "boolean" },
                                "claim_paths": { "type": "array", "items": { "type": "string" } }
                            }
                        }
                    },
                    "stream": { "type": "string", "description": "Default workstream for batch frontier/begin_ready." },
                    "orient": { "type": "boolean", "description": "Include one-time cold-start repo orientation." },
                    "begin_ready": { "type": "boolean", "description": "Atomically claim the first ready task after applying batch mutations." },
                    "begin_all_ready": { "type": "boolean", "description": "Atomically claim all disjoint ready tasks after applying batch mutations." }
                }
            }
        }));
    }

    if has_tasks {
        tools.push(json!({
            "name": "fc_status",
            "description": "Return the project frontier (Needs you, Horizon pre-answers, Stale, In progress, Ready, Blocked), optional `stream` filter, optional `orient=true` cold-start repo tree + README/plan slice, or focused `task_id` slice.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "description": "Optional task ID for a focused execution context slice." },
                    "mode": { "type": "string", "enum": ["frontier", "wake", "validate", "portfolio"] },
                    "scan_dir": { "type": "string" },
                    "live": { "type": "boolean" },
                    "stream": { "type": "string", "description": "Optional workstream filter for multi-project peer isolation." },
                    "orient": { "type": "boolean", "description": "Include one-time cold-start repo orientation (`files`, `README.md`, `docs/plan.md`)." }
                }
            }
        }));
        tools.push(json!({
            "name": "fc_task_transition",
            "description": "Compound task bookends (`begin` with `id='next_ready'`, `'all_ready'`, or ID to claim/reclaim expired lease + inline context; `finish` with `verified_by` + optional `chain_next_ready=true`) or single transitions (`block`, `recheck`, `cancel`).",
            "inputSchema": {
                "type": "object",
                "required": ["id", "status"],
                "properties": {
                    "id": { "type": "string", "description": "Task ID, 'next_ready', or 'all_ready' with status='begin'." },
                    "status": { "type": "string", "enum": ["begin", "start", "in_progress", "block", "blocked", "recheck", "finish", "done", "cancel", "canceled"] },
                    "owner": { "type": "string" },
                    "stream": { "type": "string" },
                    "orient": { "type": "boolean" },
                    "waiting_on": { "type": "string" },
                    "recheck_note": { "type": "string" },
                    "verified_by": { "type": "string" },
                    "next_id": { "type": "string" },
                    "chain_next_ready": { "type": "boolean" },
                    "claim_paths": { "type": "array", "items": { "type": "string" } }
                }
            }
        }));
    }

    if has_kb {
        tools.push(json!({
            "name": "fc_kb_query",
            "description": "Search L1 entries across current project + lower-ranked global user memory (`query`), peek sibling projects read-only (`project='<slug>'` or `scope='all'`), slice reference playbooks (`mode='ref'`), fetch a scoped brief (`mode='brief'`), or check/refresh code anchors (`mode='check'`, `fix=true`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["query", "brief", "check", "ref"] },
                    "query": { "type": "string" },
                    "anchor": { "type": "string" },
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                    "scope": {
                        "type": "string",
                        "description": "Optional scope: 'project' (local only), 'user'/'global' (global user store), 'all' (federated peek across project + global + non-isolated siblings), or a tag/path filter."
                    },
                    "project": {
                        "type": "string",
                        "description": "Optional sibling project slug or project_id to peek read-only (e.g. 'payments-core')."
                    },
                    "fix": { "type": "boolean" },
                    "limit": { "type": "integer" }
                }
            }
        }));
        tools.push(json!({
            "name": "fc_decide",
            "description": "Open, pre-answer (`pre_answer` + `uses`), answer, or list human architectural decisions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["open", "preanswer", "answer", "reject", "list"] },
                    "rejection_kind": { "type": "string", "enum": ["permanent", "transient", "owner_call", "not_ours", "already_fixed"] },
                    "retry_after_utc": { "type": "string" },
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "recommended": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" } },
                    "requires": { "type": "array", "items": { "type": "string" } },
                    "pre_answer": { "type": "string" },
                    "uses": { "type": "array", "items": { "type": "string" } },
                    "answer": { "type": "string" },
                    "source_quote": { "type": "string" }
                }
            }
        }));
        tools.push(json!({
            "name": "fc_sessions_search",
            "description": "Search (`query`), query failure/resolution episodes (`episodes_only=true`), list (`mode='list'`), or read (`mode='read'` + `session_id`) the redacted L2 session archive on demand.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["search", "episodes", "list", "read"] },
                    "query": { "type": "string" },
                    "episodes_only": { "type": "boolean" },
                    "unresolved_only": { "type": "boolean" },
                    "session_id": { "type": "string" },
                    "from_seq": { "type": "integer" },
                    "to_seq": { "type": "integer" },
                    "limit": { "type": "integer" }
                }
            }
        }));
    }

    tools
}

fn build_adaptive_k2_tool_schemas(layers: &[Layer]) -> Vec<Value> {
    let mut tools = build_unhobbled_tool_schemas(layers);
    let has_kb = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);

    if has_kb {
        tools.push(json!({
            "name": "fc_kb_record",
            "description": "Record a single L1 fact, decision, or rule (prefer `fc_batch` when recording multiple entries/tasks together).",
            "inputSchema": {
                "type": "object",
                "required": ["kind", "title", "body"],
                "properties": {
                    "id": { "type": "string" },
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "authority": { "type": "string", "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"] },
                    "rule_effect": { "type": "string", "enum": ["guide", "verify", "block"] },
                    "freeze_paths": { "type": "boolean" },
                    "source_quote": { "type": "string" },
                    "applies_to": { "type": "string" },
                    "always_include": { "type": "boolean" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "anchors": { "type": "array", "items": { "type": "string" } }
                }
            }
        }));
        tools.push(json!({
            "name": "fc_kb_supersede",
            "description": "Supersede an outdated L1 entry with updated text and refreshed code anchors.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "title", "body"],
                "properties": {
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "authority": { "type": "string", "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"] },
                    "rule_effect": { "type": "string", "enum": ["guide", "verify", "block"] },
                    "source_quote": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "anchors": { "type": "array", "items": { "type": "string" } }
                }
            }
        }));
    }

    if has_tasks {
        tools.push(json!({
            "name": "fc_task_upsert",
            "description": "Create or update a single dependency-tracked task (prefer `fc_batch` when mutating multiple tasks/entries together).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "done_when": { "type": "string" },
                    "owner": { "type": "string" },
                    "requires": { "type": "array", "items": { "type": "string" } },
                    "uses": { "type": "array", "items": { "type": "string" } },
                    "claim_paths": { "type": "array", "items": { "type": "string" } },
                    "replace_links": { "type": "boolean" }
                }
            }
        }));
        tools.push(json!({
            "name": "fc_task_claim",
            "description": "Claim workspace file globs (and acquire an active subtree lease) on an active task.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "claim_paths"],
                "properties": {
                    "id": { "type": "string" },
                    "owner": { "type": "string" },
                    "claim_paths": { "type": "array", "items": { "type": "string" } },
                    "lease_ttl_secs": { "type": "integer" }
                }
            }
        }));
    }

    tools
}

pub fn invoke_mcp_tool(
    runtime: &mut AppRuntime,
    tool_name: &str,
    args: &Value,
) -> Result<Value, CliError> {
    invoke_mcp_tool_with_caller(runtime, tool_name, args, crate::ops::CallerOrigin::Agent)
}

pub fn invoke_mcp_tool_with_caller(
    runtime: &mut AppRuntime,
    tool_name: &str,
    args: &Value,
    caller: crate::ops::CallerOrigin,
) -> Result<Value, CliError> {
    if tool_name == "fc_status"
        && let Some(mode) = str_arg(args, &["mode"])
        && matches!(
            mode.to_ascii_lowercase().as_str(),
            "check" | "kb_check" | "doctor" | "secretary" | "projects"
        )
    {
        return invoke_status_extended_mode(runtime, &mode, args, caller);
    }
    if tool_name == "fc_search" {
        return invoke_core4_search(runtime, args, caller);
    }
    if tool_name == "fc_batch"
        && (args.get("entry").is_some()
            || args.get("supersede").is_some()
            || args.get("decision").is_some()
            || args.get("task").is_some()
            || args.get("transition").is_some()
            || args.get("withdraw_id").is_some()
            || args.get("withdrawId").is_some()
            || args.get("secretary_answer").is_some()
            || args.get("vault_inbox").is_some())
    {
        return invoke_batch_extended(runtime, args, caller);
    }
    if tool_name == "fc_kb_check" {
        if !runtime.config.layers.contains(&Layer::Knowledge) {
            return Err(CliError::Usage("Layer 'knowledge' is disabled".into()));
        }
        let fix = bool_arg(args, &["fix"]).unwrap_or(false);
        let summary = runtime.run_kb_check(fix)?;
        return Ok(json!({
            "clean": summary.drifted.is_empty() && summary.newly_stale_tasks.is_empty(),
            "drifted_count": summary.drifted.len(),
            "drifted": summary.drifted,
            "newly_stale_tasks": summary.newly_stale_tasks,
            "refreshed_entries": summary.refreshed_ids,
            "consolidation": summary.consolidation,
        }));
    }
    if let Some(op) = crate::ops::SkillOp::from_mcp_call(tool_name, args)? {
        let ctx = crate::backend::ExecutionContext::mcp(caller);
        let out = crate::backend::execute_local_op(runtime, &ctx, op)?;
        return Ok(out.into_json());
    }
    Err(CliError::Usage(format!("unknown MCP tool '{tool_name}'")))
}

pub fn apply_decision_from_json_with_caller(
    runtime: &mut AppRuntime,
    args: &Value,
    caller: crate::ops::CallerOrigin,
) -> Result<Value, CliError> {
    let has_pre_answer = str_arg(args, &["pre_answer", "preAnswer"]).is_some();
    let action = str_arg(args, &["action", "op"]).unwrap_or_else(|| {
        if has_pre_answer {
            "preanswer".to_string()
        } else if str_arg(args, &["answer", "choice"]).is_some() {
            "answer".to_string()
        } else {
            "open".to_string()
        }
    });

    match action.trim().to_ascii_lowercase().as_str() {
        "list" => {
            let open_only = bool_arg(args, &["open_only", "openOnly"]).unwrap_or(false);
            let decisions: Vec<_> = runtime
                .store
                .list_active_entries()?
                .into_iter()
                .filter(|e| e.kind == EntryKind::Decision && (!open_only || e.open_decision))
                .collect();
            Ok(json!({ "decisions": decisions, "count": decisions.len() }))
        }
        "reject" | "rejection" => {
            let rej_kind = str_arg(args, &["rejection_kind", "rejectionKind", "kind"])
                .unwrap_or_else(|| "permanent".to_string())
                .to_ascii_lowercase();
            let valid_kind = match rej_kind.as_str() {
                "permanent" | "transient" | "owner_call" | "not_ours" | "already_fixed" => rej_kind,
                other => {
                    return Err(CliError::Usage(format!(
                        "invalid rejection_kind '{other}' (expected permanent, transient, owner_call, not_ours, or already_fixed)"
                    )));
                }
            };
            let target_cand = str_arg(args, &["candidate_id", "candidateId", "target_id", "id"]);
            let title = str_arg(args, &["title", "question"]).unwrap_or_else(|| {
                format!(
                    "Rejected ({valid_kind}): {}",
                    target_cand.as_deref().unwrap_or("candidate")
                )
            });
            let mut body = str_arg(args, &["body", "reason", "answer"]).unwrap_or_default();
            if let Some(retry_utc) = str_arg(
                args,
                &["retry_after_utc", "retryAfterUtc", "not_before_utc"],
            ) {
                if !body.is_empty() {
                    body.push_str("\n\n");
                }
                body.push_str(&format!("Retry after UTC: {retry_utc}"));
            }
            let quote = str_arg(args, &["source_quote", "sourceQuote"]);
            let auth = if quote.as_deref().is_some_and(|q| {
                runtime
                    .store
                    .verify_authenticated_prompt_quote(q)
                    .unwrap_or(false)
            }) {
                Authority::HumanDecided
            } else {
                Authority::AgentObserved
            };
            let mut tags = str_array_arg(args, &["tags", "tag"]);
            let rtag = format!("rejection:{valid_kind}");
            if !tags.contains(&rtag) {
                tags.push(rtag);
            }
            if let Some(ref cid) = target_cand {
                let ctag = format!("candidate:{cid}");
                if !tags.contains(&ctag) {
                    tags.push(ctag);
                }
            }
            let entry_id = str_arg(args, &["id"]).or_else(|| {
                target_cand
                    .as_deref()
                    .map(|c| format!("rej-{}", fc_core::sanitize_slug(c)))
            });
            let entry = runtime.store.record_entry(NewEntry {
                id: entry_id,
                scope: runtime.default_scope(),
                kind: EntryKind::Decision,
                authority: auth,
                title,
                body,
                source_quote: quote,
                rule_effect: RuleEffect::Guide,
                always_include: valid_kind != "transient",
                tags,
                anchors: runtime
                    .parse_anchors_with_head(&str_array_arg(args, &["anchors", "anchor"]))?,
                links: Vec::new(),
                open_decision: false,
            })?;
            let _ = runtime.embed_single_entry(&entry);
            let _ = runtime.sync_jsonl_after_write();
            Ok(json!({ "decision": entry, "rejection_kind": valid_kind }))
        }
        "answer" => {
            let id = str_arg(args, &["id", "decision_id", "decisionId"])
                .ok_or_else(|| CliError::Usage("missing decision 'id'".into()))?;
            let answer = str_arg(args, &["answer", "choice", "body"])
                .ok_or_else(|| CliError::Usage("missing 'answer'".into()))?;
            let quote = str_arg(args, &["source_quote", "sourceQuote"]);
            let auth_override = str_arg(args, &["authority"]).and_then(|a| Authority::parse(&a));
            if caller == crate::ops::CallerOrigin::Agent
                && exp_r1_consensus_enabled()
                && runtime.store.has_authenticated_session_prompts()?
            {
                let verified_human = quote.as_deref().is_some_and(|q| {
                    runtime
                        .store
                        .verify_authenticated_prompt_quote(q)
                        .unwrap_or(false)
                }) || runtime
                    .store
                    .verify_authenticated_prompt_quote(&answer)
                    .unwrap_or(false);
                if !verified_human {
                    return Err(CliError::Usage(format!(
                        "[fc_provenance] Refused answering open human decision '{id}' without a verified quote from an authenticated user prompt (untrusted repo files, comments, and agent guesses cannot resolve human decisions; keep '{id}' open in `Needs you`)."
                    )));
                }
            }
            let entry = runtime.answer_decision_command(
                &id,
                &answer,
                quote.as_deref(),
                Some(auth_override.unwrap_or(Authority::HumanDecided)),
            )?;
            Ok(json!({ "decision": entry }))
        }
        "preanswer" | "pre_answer" => {
            let pre_ans = str_arg(args, &["pre_answer", "preAnswer", "answer", "choice"])
                .ok_or_else(|| CliError::Usage("missing 'pre_answer'".into()))?;
            let quote =
                str_arg(args, &["source_quote", "sourceQuote"]).or_else(|| Some(pre_ans.clone()));
            let mut dec_links = Vec::new();
            for req in str_array_arg(args, &["requires", "blocked_by", "blockedBy"]) {
                dec_links.push(runtime.resolve_task_link(LinkRelation::Requires, &req)?);
            }
            for u in str_array_arg(args, &["uses"]) {
                dec_links.push(runtime.resolve_task_link(LinkRelation::Uses, &u)?);
            }

            if let Some(id) = str_arg(args, &["id", "decision_id", "decisionId"])
                && let Some(mut existing) = runtime.store.get_entry(&id)?
            {
                existing.open_decision = true;
                if !existing.tags.iter().any(|t| t == "horizon:preanswered") {
                    existing.tags.push("horizon:preanswered".to_string());
                }
                existing.body = format!(
                    "{}\n\nHorizon Pre-Answer (auto-consume only while linked uses premises hold): {pre_ans}",
                    existing.body.trim()
                )
                .trim()
                .to_string();
                if let Some(q) = quote {
                    existing.source_quote = Some(q);
                }
                for ul in dec_links {
                    if !existing.links.iter().any(|l| {
                        l.relation == ul.relation
                            && l.target_kind == ul.target_kind
                            && l.target_ref == ul.target_ref
                    }) {
                        existing.links.push(ul);
                    }
                }
                runtime.store.put_entry(&existing)?;
                let _ = runtime.embed_single_entry(&existing);
                let _ = runtime.sync_jsonl_after_write();
                return Ok(json!({ "decision": existing }));
            }

            let title = str_arg(args, &["title", "question"]).ok_or_else(|| {
                CliError::Usage("missing decision 'title' or existing 'id'".into())
            })?;
            let raw_body = str_arg(args, &["body", "context"]).unwrap_or_default();
            let recommended = str_arg(args, &["recommended", "recommendation"]);
            let options = str_array_arg(args, &["options", "option"]);
            let mut formatted = format_decision_body(&raw_body, recommended.as_deref(), &options);
            if !formatted.is_empty() {
                formatted.push_str("\n\n");
            }
            formatted.push_str(&format!(
                "Horizon Pre-Answer (auto-consume only while linked uses premises hold): {pre_ans}"
            ));
            let mut tags = str_array_arg(args, &["tags", "tag"]);
            if !tags.iter().any(|t| t == "horizon:preanswered") {
                tags.push("horizon:preanswered".to_string());
            }

            let entry = runtime.open_decision_command(OpenDecisionInput {
                id: str_arg(args, &["id"]),
                scope: runtime.default_scope(),
                title,
                body: formatted,
                authority: Authority::HumanStated,
                source_quote: quote,
                tags,
                anchors: runtime
                    .parse_anchors_with_head(&str_array_arg(args, &["anchors", "anchor"]))?,
                links: dec_links,
            })?;
            Ok(json!({ "decision": entry }))
        }
        _ => {
            let title = str_arg(args, &["title", "question"])
                .ok_or_else(|| CliError::Usage("missing decision 'title'".into()))?;
            let raw_body = str_arg(args, &["body", "context"]).unwrap_or_default();
            let recommended = str_arg(args, &["recommended", "recommendation"]);
            let options = str_array_arg(args, &["options", "option"]);
            let mut formatted_body =
                format_decision_body(&raw_body, recommended.as_deref(), &options);
            let mut tags = str_array_arg(args, &["tags", "tag"]);
            if let Some(pa) = str_arg(args, &["pre_answer", "preAnswer"]) {
                if !formatted_body.is_empty() {
                    formatted_body.push_str("\n\n");
                }
                formatted_body.push_str(&format!(
                    "Horizon Pre-Answer (auto-consume only while linked uses premises hold): {pa}"
                ));
                if !tags.iter().any(|t| t == "horizon:preanswered") {
                    tags.push("horizon:preanswered".to_string());
                }
            }
            let mut dec_links = Vec::new();
            for req in str_array_arg(args, &["requires", "blocked_by", "blockedBy"]) {
                dec_links.push(runtime.resolve_task_link(LinkRelation::Requires, &req)?);
            }
            for u in str_array_arg(args, &["uses"]) {
                dec_links.push(runtime.resolve_task_link(LinkRelation::Uses, &u)?);
            }

            let quote = str_arg(args, &["source_quote", "sourceQuote"])
                .or_else(|| str_arg(args, &["pre_answer", "preAnswer"]));
            let auth = if quote.is_some() && tags.iter().any(|t| t == "horizon:preanswered") {
                Authority::HumanStated
            } else {
                Authority::AgentObserved
            };

            let entry = runtime.open_decision_command(OpenDecisionInput {
                id: str_arg(args, &["id"]),
                scope: runtime.default_scope(),
                title,
                body: formatted_body,
                authority: auth,
                source_quote: quote,
                tags,
                anchors: runtime
                    .parse_anchors_with_head(&str_array_arg(args, &["anchors", "anchor"]))?,
                links: dec_links,
            })?;
            Ok(json!({ "decision": entry }))
        }
    }
}

fn resolve_batch_symbolic_ref(
    raw: &str,
    ref_map: &std::collections::BTreeMap<String, (&'static str, String)>,
) -> String {
    let trimmed = raw.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':') {
        let low = prefix.to_ascii_lowercase();
        if low == "ref" {
            if let Some((kind_p, real_id)) = ref_map.get(rest.trim()) {
                return format!("{kind_p}:{real_id}");
            }
            return rest.trim().to_string();
        }
        if matches!(
            low.as_str(),
            "task" | "entry" | "decision" | "fact" | "rule"
        ) && let Some((kind_p, real_id)) = ref_map.get(rest.trim())
        {
            return format!("{kind_p}:{real_id}");
        }
        return trimmed.to_string();
    }
    let key = trimmed.strip_prefix('$').unwrap_or(trimmed);
    if let Some((kind_p, real_id)) = ref_map.get(key) {
        return format!("{kind_p}:{real_id}");
    }
    trimmed.to_string()
}

fn strip_link_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && matches!(
            prefix.to_ascii_lowercase().as_str(),
            "task" | "entry" | "decision" | "fact" | "rule"
        )
    {
        return rest.trim();
    }
    trimmed
}

pub fn invoke_batch_json(runtime: &mut AppRuntime, args: &Value) -> Result<Value, CliError> {
    invoke_batch_json_with_caller(runtime, args, crate::ops::CallerOrigin::Agent)
}

pub fn invoke_batch_json_with_caller(
    runtime: &mut AppRuntime,
    args: &Value,
    caller: crate::ops::CallerOrigin,
) -> Result<Value, CliError> {
    let knowledge_on = runtime.config.layers.contains(&Layer::Knowledge);
    let tasks_on = runtime.config.layers.contains(&Layer::Tasks);
    let batch_stream = str_arg(args, &["stream"]).or_else(|| {
        std::env::var("FIRECLICK_STREAM")
            .ok()
            .filter(|s| !s.trim().is_empty())
    });
    let batch_orient = bool_arg(args, &["orient", "include_orient"]).unwrap_or(false);

    let mut entries_vec: Vec<Value> = args
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let supersedes_vec: Vec<Value> = args
        .get("supersedes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut decisions_vec: Vec<Value> = args
        .get("decisions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut tasks_vec: Vec<Value> = args
        .get("tasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut transitions_vec: Vec<Value> = args
        .get("transitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if !knowledge_on
        && (!entries_vec.is_empty() || !supersedes_vec.is_empty() || !decisions_vec.is_empty())
    {
        return Err(CliError::Usage("Layer 'knowledge' is disabled".into()));
    }
    if !tasks_on && (!tasks_vec.is_empty() || !transitions_vec.is_empty()) {
        return Err(CliError::Usage("Layer 'tasks' is disabled".into()));
    }

    // Build intra-batch symbolic `ref` -> (`"entry"|"task"`, `real_id`) table and invert `blocks` edges.
    let mut ref_map: std::collections::BTreeMap<String, (&'static str, String)> =
        std::collections::BTreeMap::new();

    for (idx, item) in entries_vec.iter_mut().enumerate() {
        let existing_id = str_arg(item, &["id"]);
        let sym_ref = str_arg(item, &["ref"]);
        let kind_slug = str_arg(item, &["kind"]).unwrap_or_else(|| "fact".to_string());
        let assigned_id = match (&existing_id, &sym_ref) {
            (Some(id), _) => Some(id.clone()),
            (None, Some(r)) => {
                let slug = fc_core::sanitize_slug(r);
                let gen_id = if slug.is_empty() {
                    format!("{kind_slug}-batch-{idx}")
                } else {
                    format!("{kind_slug}-{slug}")
                };
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("id".to_string(), Value::String(gen_id.clone()));
                }
                Some(gen_id)
            }
            (None, None) => None,
        };
        if let Some(real_id) = assigned_id {
            if let Some(r) = sym_ref {
                ref_map.insert(r, ("entry", real_id.clone()));
            }
            ref_map.entry(real_id.clone()).or_insert(("entry", real_id));
        }
    }

    for (idx, item) in decisions_vec.iter_mut().enumerate() {
        let action = str_arg(item, &["action"]).unwrap_or_else(|| "open".to_string());
        let existing_id = str_arg(item, &["id", "decision_id", "decisionId"]);
        let sym_ref = str_arg(item, &["ref"]);
        let has_blocks = !str_array_arg(item, &["blocks"]).is_empty();
        let assigned_id = match (&existing_id, &sym_ref) {
            (Some(id), _) => Some(id.clone()),
            (None, Some(r)) if !action.eq_ignore_ascii_case("answer") => {
                let slug = fc_core::sanitize_slug(r);
                let gen_id = if slug.is_empty() {
                    format!("dec-batch-{idx}")
                } else if slug.starts_with("dec-") {
                    slug
                } else {
                    format!("dec-{slug}")
                };
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("id".to_string(), Value::String(gen_id.clone()));
                }
                Some(gen_id)
            }
            (None, None) if has_blocks && !action.eq_ignore_ascii_case("answer") => {
                let title_slug = str_arg(item, &["title", "question"])
                    .map(|t| fc_core::sanitize_slug(&t))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("batch-{idx}"));
                let gen_id = format!("dec-{}", title_slug.chars().take(32).collect::<String>());
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("id".to_string(), Value::String(gen_id.clone()));
                }
                Some(gen_id)
            }
            _ => None,
        };
        if let Some(real_id) = assigned_id {
            if let Some(r) = sym_ref {
                ref_map.insert(r, ("entry", real_id.clone()));
            }
            ref_map.entry(real_id.clone()).or_insert(("entry", real_id));
        }
    }

    for (idx, item) in tasks_vec.iter_mut().enumerate() {
        if batch_stream.is_some()
            && str_arg(item, &["stream"]).is_none()
            && let Some(obj) = item.as_object_mut()
            && let Some(ref st) = batch_stream
        {
            obj.insert("stream".to_string(), Value::String(st.clone()));
        }
        let existing_id = str_arg(item, &["id"]);
        let sym_ref = str_arg(item, &["ref"]);
        let has_blocks = !str_array_arg(item, &["blocks"]).is_empty();
        let assigned_id = match (&existing_id, &sym_ref) {
            (Some(id), _) => Some(id.clone()),
            (None, Some(r)) => {
                let slug = fc_core::sanitize_slug(r);
                let gen_id = if slug.is_empty() {
                    format!("task-batch-{idx}")
                } else if slug.starts_with("task-") {
                    slug
                } else {
                    format!("task-{slug}")
                };
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("id".to_string(), Value::String(gen_id.clone()));
                }
                Some(gen_id)
            }
            (None, None) if has_blocks => {
                let title_slug = str_arg(item, &["title"])
                    .map(|t| fc_core::sanitize_slug(&t))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("batch-{idx}"));
                let gen_id = format!("task-{}", title_slug.chars().take(32).collect::<String>());
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("id".to_string(), Value::String(gen_id.clone()));
                }
                Some(gen_id)
            }
            _ => None,
        };
        if let Some(real_id) = assigned_id {
            if let Some(r) = sym_ref {
                ref_map.insert(r, ("task", real_id.clone()));
            }
            ref_map.entry(real_id.clone()).or_insert(("task", real_id));
        }
    }

    // Invert reverse `blocks` edges -> `extra_requires[target_bare_id]`.
    let mut extra_requires: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for item in &decisions_vec {
        if let Some(this_id) = str_arg(item, &["id", "decision_id", "decisionId"]) {
            for b in str_array_arg(item, &["blocks"]) {
                let resolved_target = resolve_batch_symbolic_ref(&b, &ref_map);
                let bare_target = strip_link_prefix(&resolved_target).to_string();
                let dep = format!("entry:{this_id}");
                let list = extra_requires.entry(bare_target).or_default();
                if !list.contains(&dep) {
                    list.push(dep);
                }
            }
        }
    }
    for item in &tasks_vec {
        if let Some(this_id) = str_arg(item, &["id"]) {
            for b in str_array_arg(item, &["blocks"]) {
                let resolved_target = resolve_batch_symbolic_ref(&b, &ref_map);
                let bare_target = strip_link_prefix(&resolved_target).to_string();
                let dep = format!("task:{this_id}");
                let list = extra_requires.entry(bare_target).or_default();
                if !list.contains(&dep) {
                    list.push(dep);
                }
            }
        }
    }

    // Rewrite `requires` & `uses` across decisions and tasks, merging `extra_requires`.
    let mut consumed_extra_targets: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    for item in &mut decisions_vec {
        let mut reqs: Vec<String> = str_array_arg(item, &["requires", "blocked_by", "blockedBy"])
            .into_iter()
            .map(|r| resolve_batch_symbolic_ref(&r, &ref_map))
            .collect();
        if let Some(this_id) = str_arg(item, &["id", "decision_id", "decisionId"])
            && let Some(extras) = extra_requires.get(&this_id)
        {
            consumed_extra_targets.insert(this_id);
            for ex in extras {
                if !reqs.contains(ex) {
                    reqs.push(ex.clone());
                }
            }
        }
        let uses: Vec<String> = str_array_arg(item, &["uses"])
            .into_iter()
            .map(|u| resolve_batch_symbolic_ref(&u, &ref_map))
            .collect();
        if let Some(obj) = item.as_object_mut() {
            if !reqs.is_empty() {
                obj.insert(
                    "requires".to_string(),
                    Value::Array(reqs.into_iter().map(Value::String).collect()),
                );
            }
            if !uses.is_empty() {
                obj.insert(
                    "uses".to_string(),
                    Value::Array(uses.into_iter().map(Value::String).collect()),
                );
            }
        }
    }

    for item in &mut tasks_vec {
        let mut reqs: Vec<String> = str_array_arg(item, &["requires", "blocked_by", "blockedBy"])
            .into_iter()
            .map(|r| resolve_batch_symbolic_ref(&r, &ref_map))
            .collect();
        if let Some(this_id) = str_arg(item, &["id"])
            && let Some(extras) = extra_requires.get(&this_id)
        {
            consumed_extra_targets.insert(this_id);
            for ex in extras {
                if !reqs.contains(ex) {
                    reqs.push(ex.clone());
                }
            }
        }
        let uses: Vec<String> = str_array_arg(item, &["uses"])
            .into_iter()
            .map(|u| resolve_batch_symbolic_ref(&u, &ref_map))
            .collect();
        if let Some(obj) = item.as_object_mut() {
            if !reqs.is_empty() {
                obj.insert(
                    "requires".to_string(),
                    Value::Array(reqs.into_iter().map(Value::String).collect()),
                );
            }
            if !uses.is_empty() {
                obj.insert(
                    "uses".to_string(),
                    Value::Array(uses.into_iter().map(Value::String).collect()),
                );
            }
        }
    }

    for item in &mut transitions_vec {
        let resolved_id = str_arg(item, &["id", "task_id", "taskId"]).map(|raw| {
            let r = resolve_batch_symbolic_ref(&raw, &ref_map);
            strip_link_prefix(&r).to_string()
        });
        let resolved_next = str_arg(item, &["next_id", "nextId"]).map(|raw| {
            let r = resolve_batch_symbolic_ref(&raw, &ref_map);
            strip_link_prefix(&r).to_string()
        });
        if let Some(obj) = item.as_object_mut() {
            if let Some(id_val) = resolved_id {
                obj.insert("id".to_string(), Value::String(id_val));
            }
            if let Some(next_val) = resolved_next {
                obj.insert("next_id".to_string(), Value::String(next_val));
            }
            if batch_stream.is_some()
                && !obj.contains_key("stream")
                && let Some(ref st) = batch_stream
            {
                obj.insert("stream".to_string(), Value::String(st.clone()));
            }
        }
    }

    let mut recorded_entries = Vec::new();
    let mut notes = Vec::new();
    let mut superseded_entries = Vec::new();
    let mut decision_results = Vec::new();
    let mut upserted_tasks = Vec::new();
    let mut transitioned_tasks = Vec::new();

    for item in &entries_vec {
        let res = invoke_mcp_tool_with_caller(runtime, "fc_kb_record", item, caller)?;
        if let Some(n) = res.get("note").and_then(Value::as_str) {
            notes.push(n.to_string());
        }
        if let Some(ent_val) = res.get("entry")
            && let Ok(ent) = serde_json::from_value::<Entry>(ent_val.clone())
        {
            recorded_entries.push(ent);
        }
    }

    for item in &supersedes_vec {
        let res = invoke_mcp_tool_with_caller(runtime, "fc_kb_supersede", item, caller)?;
        superseded_entries.push(res);
    }

    for item in &tasks_vec {
        let res = invoke_mcp_tool_with_caller(runtime, "fc_task_upsert", item, caller)?;
        upserted_tasks.push(res);
    }

    for item in &decisions_vec {
        let res = apply_decision_from_json_with_caller(runtime, item, caller)?;
        decision_results.push(res);
    }

    // Apply reverse `blocks` edges targeting pre-existing store tasks or decisions outside this batch.
    for (target_id, deps) in extra_requires {
        if consumed_extra_targets.contains(&target_id) {
            continue;
        }
        if tasks_on && runtime.store.get_task(&target_id)?.is_some() {
            let _ = runtime.upsert_task_command(TaskUpsertParams {
                id: Some(target_id),
                requires: deps,
                ..TaskUpsertParams::default()
            })?;
        } else if knowledge_on && let Some(mut ent) = runtime.store.get_entry(&target_id)? {
            for dep in deps {
                let link = runtime.resolve_task_link(LinkRelation::Requires, &dep)?;
                if !ent.links.iter().any(|l| {
                    l.relation == link.relation
                        && l.target_kind == link.target_kind
                        && l.target_ref == link.target_ref
                }) {
                    ent.links.push(link);
                }
            }
            runtime.store.put_entry(&ent)?;
        }
    }

    for item in &transitions_vec {
        let res = invoke_mcp_tool_with_caller(runtime, "fc_task_transition", item, caller)?;
        transitioned_tasks.push(res);
    }

    let begin_all = bool_arg(args, &["begin_all_ready", "beginAllReady"]).unwrap_or(false)
        || str_arg(args, &["begin_ready", "beginReady"])
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "all" | "all_ready"));
    let begin_one = bool_arg(args, &["begin_ready", "beginReady"]).unwrap_or(false);
    let begun = if tasks_on && (begin_all || begin_one) {
        let req_id = if begin_all { "all_ready" } else { "next_ready" };
        Some(runtime.begin_task_compound_for_stream(
            req_id,
            str_arg(args, &["owner"]).as_deref(),
            None,
            None,
            None,
            None,
            batch_stream.as_deref(),
            batch_orient,
        )?)
    } else {
        None
    };

    let _ = runtime.sync_jsonl_after_write();
    let frontier = if tasks_on {
        runtime
            .frontier_status_json_for_stream(batch_stream.as_deref(), batch_orient, None)
            .map_or(Value::Null, |(_, v)| v)
    } else {
        Value::Null
    };

    let mut resp = json!({
        "recorded_entries": recorded_entries,
        "superseded_entries": superseded_entries,
        "decisions": decision_results,
        "upserted_tasks": upserted_tasks,
        "transitioned_tasks": transitioned_tasks,
        "notes": notes,
        "frontier": frontier,
    });
    if let Some(b) = begun
        && let Some(obj) = resp.as_object_mut()
    {
        obj.insert("begun".to_string(), b);
    }
    Ok(resp)
}

pub fn format_decision_body(
    raw_body: &str,
    recommended: Option<&str>,
    options: &[String],
) -> String {
    let mut out = raw_body.trim().to_string();
    if let Some(rec) = recommended.map(str::trim).filter(|s| !s.is_empty()) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let rec_label = if rec.starts_with("(Recommended)") {
            rec.to_string()
        } else {
            format!("(Recommended) {rec}")
        };
        out.push_str(&format!("Recommendation: {rec_label}"));
    }
    if !options.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("Options:\n");
        for opt in options {
            out.push_str(&format!("- {}\n", opt.trim()));
        }
    }
    out.trim().to_string()
}

fn str_arg(args: &Value, keys: &[&str]) -> Option<String> {
    let obj = args.as_object()?;
    for k in keys {
        if let Some(s) = obj
            .get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    None
}

fn bool_arg(args: &Value, keys: &[&str]) -> Option<bool> {
    let obj = args.as_object()?;
    for k in keys {
        if let Some(b) = obj.get(*k).and_then(Value::as_bool) {
            return Some(b);
        }
    }
    None
}

fn compact_mcp_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let has_results = map.contains_key("results");
            let has_brief = map.contains_key("brief");
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if (k == "briefMarkdown" && has_brief) || (k == "entries" && has_results) {
                    continue;
                }
                let cleaned = compact_mcp_value(v);
                match &cleaned {
                    Value::Null => continue,
                    Value::Array(arr)
                        if arr.is_empty() && !matches!(k.as_str(), "ready" | "needs_you") =>
                    {
                        continue;
                    }
                    Value::Object(obj) if obj.is_empty() => continue,
                    Value::Bool(_)
                    | Value::Number(_)
                    | Value::String(_)
                    | Value::Array(_)
                    | Value::Object(_) => {}
                }
                out.insert(k.clone(), cleaned);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(compact_mcp_value).collect()),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => val.clone(),
    }
}

fn maybe_compress_mcp_output(store_dir: &Path, tool_name: &str, val: &Value) -> Value {
    let Ok(serialized) = serde_json::to_string(val) else {
        return val.clone();
    };
    if serialized.len() <= 4_096 {
        return val.clone();
    }
    let cas_id = fc_core::short_sha256_hex(&serialized)[..12].to_string();
    let cas_dir = store_dir.join("cas");
    let _ = std::fs::create_dir_all(&cas_dir);
    let _ = std::fs::write(cas_dir.join(format!("{cas_id}.json")), &serialized);

    let keys_or_len = match val {
        Value::Object(m) => {
            let mut summary_map = serde_json::Map::new();
            for (k, v) in m {
                let preview = match v {
                    Value::Array(arr) => json!({
                        "_array_len": arr.len(),
                        "head": arr.iter().take(2).cloned().collect::<Vec<_>>(),
                        "tail": arr.iter().rev().take(1).cloned().collect::<Vec<_>>(),
                    }),
                    Value::String(s) if s.len() > 400 => Value::String(format!(
                        "{}...[{} chars]",
                        s.chars().take(360).collect::<String>(),
                        s.len()
                    )),
                    Value::Null
                    | Value::Bool(_)
                    | Value::Number(_)
                    | Value::String(_)
                    | Value::Object(_) => v.clone(),
                };
                summary_map.insert(k.clone(), preview);
            }
            Value::Object(summary_map)
        }
        Value::Array(arr) => json!({
            "_array_len": arr.len(),
            "head": arr.iter().take(3).cloned().collect::<Vec<_>>(),
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => val.clone(),
    };

    json!({
        "_compressed": true,
        "tool": tool_name,
        "cas_id": cas_id,
        "raw_bytes": serialized.len(),
        "preview": keys_or_len,
        "retrieve": format!("fc.cas.read('{cas_id}') inside fc_code"),
    })
}

fn str_array_arg(args: &Value, keys: &[&str]) -> Vec<String> {
    let Some(obj) = args.as_object() else {
        return Vec::new();
    };
    for k in keys {
        if let Some(val) = obj.get(*k) {
            if let Some(arr) = val.as_array() {
                return arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
            }
            if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return vec![s.to_string()];
            }
        }
    }
    Vec::new()
}

fn build_core4_tool_schemas(runtime: &AppRuntime) -> Vec<Value> {
    build_core4_tool_schemas_for_layers(&runtime.config.layers, runtime.vault_is_active())
}

fn build_core4_tool_schemas_for_layers(layers: &[Layer], vault_active: bool) -> Vec<Value> {
    let entry_schema = json!({
        "type": "object",
        "required": ["kind", "title", "body"],
        "properties": {
            "id": { "type": "string" },
            "ref": { "type": "string" },
            "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
            "title": { "type": "string" },
            "body": { "type": "string" },
            "scope": { "type": "string", "description": "'project' (default) or 'user'/'global'." },
            "authority": { "type": "string", "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"] },
            "rule_effect": { "type": "string", "enum": ["guide", "verify", "block"] },
            "freeze_paths": { "type": "boolean" },
            "source_quote": { "type": "string" },
            "applies_to": { "type": "array", "items": { "type": "string" } },
            "always_include": { "type": "boolean" },
            "tags": { "type": "array", "items": { "type": "string" } },
            "anchors": { "type": "array", "items": { "type": "string" }, "description": "Use 'file:<relpath>' or 'symbol:<relpath>#<SymbolName>'." }
        }
    });
    let supersede_schema = json!({
        "type": "object",
        "required": ["id", "title", "body"],
        "properties": {
            "id": { "type": "string" },
            "new_id": { "type": "string" },
            "title": { "type": "string" },
            "body": { "type": "string" },
            "authority": { "type": "string", "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"] },
            "rule_effect": { "type": "string", "enum": ["guide", "verify", "block"] },
            "source_quote": { "type": "string" },
            "anchors": { "type": "array", "items": { "type": "string" } },
            "tags": { "type": "array", "items": { "type": "string" } }
        }
    });
    let decision_schema = json!({
        "type": "object",
        "properties": {
            "action": { "type": "string", "enum": ["open", "preanswer", "answer", "reject", "list"] },
            "rejection_kind": { "type": "string", "enum": ["permanent", "transient", "owner_call", "not_ours", "already_fixed"] },
            "retry_after_utc": { "type": "string" },
            "id": { "type": "string" },
            "ref": { "type": "string" },
            "title": { "type": "string" },
            "body": { "type": "string" },
            "recommended": { "type": "string" },
            "options": { "type": "array", "items": { "type": "string" } },
            "requires": { "type": "array", "items": { "type": "string" } },
            "blocks": { "type": "array", "items": { "type": "string" } },
            "pre_answer": { "type": "string" },
            "uses": { "type": "array", "items": { "type": "string" } },
            "answer": { "type": "string" },
            "source_quote": { "type": "string" },
            "anchors": { "type": "array", "items": { "type": "string" } }
        }
    });
    let task_schema = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "ref": { "type": "string" },
            "title": { "type": "string" },
            "body": { "type": "string" },
            "spec": { "type": "string" },
            "done_when": { "type": "string" },
            "owner": { "type": "string" },
            "kind": { "type": "string", "enum": ["research", "decision", "design", "build", "review", "verify", "delivery"] },
            "stream": { "type": "string" },
            "not_before_utc": { "type": "string" },
            "requires": { "type": "array", "items": { "type": "string" } },
            "blocks": { "type": "array", "items": { "type": "string" } },
            "uses": { "type": "array", "items": { "type": "string" } },
            "claim_paths": { "type": "array", "items": { "type": "string" } }
        }
    });
    let transition_schema = json!({
        "type": "object",
        "required": ["id", "status"],
        "properties": {
            "id": { "type": "string", "description": "Task ID, 'next_ready', or 'all_ready'." },
            "status": { "type": "string", "enum": ["begin", "start", "in_progress", "block", "recheck", "finish", "done", "cancel"] },
            "owner": { "type": "string" },
            "stream": { "type": "string" },
            "waiting_on": { "type": "string" },
            "recheck_note": { "type": "string" },
            "verified_by": { "type": "string" },
            "next_id": { "type": "string" },
            "chain_next_ready": { "type": "boolean" },
            "claim_paths": { "type": "array", "items": { "type": "string" } }
        }
    });

    let mut tools = vec![
        json!({
            "name": "fc_status",
            "description": "Read-only inspection of project state: frontier/tasks/orient (default), living-doc `validate`, multi-repo `portfolio`, cross-project `secretary` Needs-you cards, anchor `check`, health/`friction` `doctor`, or registered `projects`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["frontier", "wake", "validate", "portfolio", "secretary", "check", "doctor", "projects"],
                        "description": "Inspection mode (default: 'frontier')."
                    },
                    "orient": { "type": "boolean", "description": "Cold-start repo orientation (frontier mode)." },
                    "task_id": { "type": "string", "description": "Inspect a single task slice + worktrees." },
                    "stream": { "type": "string", "description": "Filter frontier by workstream slug." },
                    "fix": { "type": "boolean", "description": "Refresh mechanically unchanged anchors (check mode)." },
                    "friction": { "type": "boolean", "description": "Mine local L2 friction stubs (doctor mode)." },
                    "scan_dir": { "type": "string", "description": "Optional directory root (portfolio mode)." },
                    "live": { "type": "boolean" },
                    "all": { "type": "boolean", "description": "Include quiet projects (secretary mode)." }
                }
            }
        }),
        json!({
            "name": "fc_search",
            "description": if vault_active {
                "Read-only search/read across `kb` (project + damped global user memory, sibling `project` peek, `#anchor` `mode='ref'`, or `mode='brief'`), `sessions` (redacted L2 `search`/`episodes`/`list`/`read`), or Markdown `vault` (`search`/`read`)."
            } else {
                "Read-only search/read across `kb` (project + damped global user memory, sibling `project` peek, `#anchor` `mode='ref'`, or `mode='brief'`) and `sessions` (redacted L2 `search`/`episodes`/`list`/`read`)."
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "enum": if vault_active { json!(["kb", "sessions", "vault"]) } else { json!(["kb", "sessions"]) },
                        "description": "Store target (default: 'kb')."
                    },
                    "query": { "type": "string", "description": "Search query, natural-language question, or `<doc>#<anchor>` with mode='ref'." },
                    "mode": {
                        "type": "string",
                        "enum": ["query", "brief", "ref", "search", "episodes", "list", "read"],
                        "description": "Sub-mode (`kb`: query|brief|ref; `sessions`: search|episodes|list|read; `vault`: search|read)."
                    },
                    "anchor": { "type": "string", "description": "Optional `#heading-anchor` slug for mode='ref'." },
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                    "scope": { "type": "string", "description": "'project', 'user'/'global', 'all' (federated sibling peek), or tag/path filter." },
                    "project": { "type": "string", "description": "Sibling project slug to peek read-only." },
                    "file": { "type": "string", "description": "Relative file path for `brief` or `vault` `read`." },
                    "session_id": { "type": "string", "description": "Session ID for `sessions` `read`." },
                    "episodes_only": { "type": "boolean" },
                    "unresolved_only": { "type": "boolean" },
                    "from_seq": { "type": "integer" },
                    "to_seq": { "type": "integer" },
                    "sort_by": { "type": "string", "enum": ["relevance", "newest"] },
                    "max_tokens": { "type": "integer" },
                    "limit": { "type": "integer" }
                }
            }
        }),
        json!({
            "name": "fc_batch",
            "description": "Atomic single or batched state mutations: record/supersede/withdraw L1 `entries`, open/preanswer/answer/reject `decisions`, upsert/transition/claim `tasks` (`begin`/`finish`/`block`/`recheck`/`done`/`cancel`), or answer a cross-project `secretary_answer`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entry": entry_schema.clone(),
                    "entries": { "type": "array", "items": entry_schema },
                    "supersede": supersede_schema.clone(),
                    "supersedes": { "type": "array", "items": supersede_schema },
                    "withdraw_id": { "type": "string", "description": "Entry ID to withdraw (optional `reason`)." },
                    "reason": { "type": "string" },
                    "decision": decision_schema.clone(),
                    "decisions": { "type": "array", "items": decision_schema },
                    "task": task_schema.clone(),
                    "tasks": { "type": "array", "items": task_schema },
                    "transition": transition_schema.clone(),
                    "transitions": { "type": "array", "items": transition_schema },
                    "stream": { "type": "string" },
                    "orient": { "type": "boolean" },
                    "begin_ready": { "type": "boolean" },
                    "begin_all_ready": { "type": "boolean" },
                    "secretary_answer": {
                        "type": "object",
                        "required": ["project", "decision_id", "answer"],
                        "properties": {
                            "project": { "type": "string" },
                            "decision_id": { "type": "string" },
                            "answer": { "type": "string" }
                        }
                    },
                    "vault_inbox": {
                        "type": "object",
                        "required": ["title", "body"],
                        "properties": {
                            "title": { "type": "string" },
                            "body": { "type": "string" },
                            "tags": { "type": "array", "items": { "type": "string" } }
                        }
                    }
                }
            }
        }),
    ];

    if let Some(code_tool) = build_code_mode_tool_schemas(layers, false).into_iter().next() {
        tools.push(code_tool);
    }
    tools
}

fn invoke_status_extended_mode(
    runtime: &mut AppRuntime,
    mode: &str,
    args: &Value,
    caller: crate::ops::CallerOrigin,
) -> Result<Value, CliError> {
    match mode.to_ascii_lowercase().as_str() {
        "check" | "kb_check" => invoke_mcp_tool_with_caller(runtime, "fc_kb_check", args, caller),
        "doctor" => invoke_mcp_tool_with_caller(runtime, "fc_doctor", args, caller),
        "secretary" => {
            let include_all = bool_arg(args, &["all"]).unwrap_or(false);
            let report = crate::secretary::build_secretary_report(&runtime.home, include_all)?;
            serde_json::to_value(report).map_err(CliError::from)
        }
        "projects" => {
            let reg = fc_core::ProjectRegistry::load(&runtime.home.registry_path())
                .unwrap_or_default();
            let projects: Vec<Value> = reg
                .projects
                .into_values()
                .map(|p| {
                    json!({
                        "project_id": p.project_id,
                        "slug": p.slug,
                        "workspace_root": p.workspace_root,
                        "isolated": p.isolated,
                        "last_active_at": p.last_active_at,
                    })
                })
                .collect();
            Ok(json!({ "count": projects.len(), "projects": projects }))
        }
        _ => invoke_mcp_tool_with_caller(runtime, "fc_status", args, caller),
    }
}

fn invoke_core4_search(
    runtime: &mut AppRuntime,
    args: &Value,
    caller: crate::ops::CallerOrigin,
) -> Result<Value, CliError> {
    let target = str_arg(args, &["target"])
        .unwrap_or_else(|| "kb".to_string())
        .to_ascii_lowercase();
    let mode = str_arg(args, &["mode"])
        .unwrap_or_default()
        .to_ascii_lowercase();
    match target.as_str() {
        "sessions" | "l2" => {
            let eff_mode = if mode.is_empty() {
                if str_arg(args, &["session_id", "sessionId"]).is_some() {
                    "read"
                } else if bool_arg(args, &["episodes_only", "episodesOnly"]).unwrap_or(false) {
                    "episodes"
                } else if str_arg(args, &["query"]).is_some() {
                    "search"
                } else {
                    "list"
                }
            } else {
                mode.as_str()
            };
            let mut forwarded = args.as_object().cloned().unwrap_or_default();
            forwarded.insert("mode".to_string(), Value::String(eff_mode.to_string()));
            invoke_mcp_tool_with_caller(
                runtime,
                "fc_sessions_search",
                &Value::Object(forwarded),
                caller,
            )
        }
        "vault" => {
            if mode == "read" || str_arg(args, &["file", "rel_path", "path"]).is_some() {
                let mut forwarded = args.as_object().cloned().unwrap_or_default();
                if !forwarded.contains_key("rel_path")
                    && let Some(p) = str_arg(args, &["file", "path"])
                {
                    forwarded.insert("rel_path".to_string(), Value::String(p));
                }
                invoke_mcp_tool_with_caller(
                    runtime,
                    "fc_vault_read",
                    &Value::Object(forwarded),
                    caller,
                )
            } else {
                invoke_mcp_tool_with_caller(runtime, "fc_vault_search", args, caller)
            }
        }
        _ => {
            if mode == "brief" {
                invoke_mcp_tool_with_caller(runtime, "fc_kb_brief", args, caller)
            } else if mode == "check" {
                invoke_mcp_tool_with_caller(runtime, "fc_kb_check", args, caller)
            } else {
                invoke_mcp_tool_with_caller(runtime, "fc_kb_query", args, caller)
            }
        }
    }
}

fn invoke_batch_extended(
    runtime: &mut AppRuntime,
    args: &Value,
    caller: crate::ops::CallerOrigin,
) -> Result<Value, CliError> {
    if let Some(sec) = args.get("secretary_answer").and_then(Value::as_object) {
        let project = sec
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| CliError::Usage("secretary_answer requires `project`".into()))?;
        let decision_id = sec
            .get("decision_id")
            .or_else(|| sec.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| CliError::Usage("secretary_answer requires `decision_id`".into()))?;
        let answer = sec
            .get("answer")
            .and_then(Value::as_str)
            .ok_or_else(|| CliError::Usage("secretary_answer requires `answer`".into()))?;
        return crate::secretary::secretary_answer_decision(
            &runtime.home,
            project,
            decision_id,
            answer,
        );
    }
    if let Some(inbox) = args.get("vault_inbox") {
        return invoke_mcp_tool_with_caller(runtime, "fc_vault_inbox_write", inbox, caller);
    }
    if let Some(wid) = str_arg(args, &["withdraw_id", "withdrawId"]) {
        let mut payload = serde_json::Map::new();
        payload.insert("id".to_string(), Value::String(wid));
        if let Some(r) = str_arg(args, &["reason"]) {
            payload.insert("reason".to_string(), Value::String(r));
        }
        return invoke_mcp_tool_with_caller(
            runtime,
            "fc_kb_withdraw",
            &Value::Object(payload),
            caller,
        );
    }

    // Normalize single-item shortcuts (`entry`, `supersede`, `decision`, `task`, `transition`)
    // into `fc_batch` arrays so both single mutations and atomic batches share one execution path.
    let mut batch = args.as_object().cloned().unwrap_or_default();
    for (single_key, plural_key) in [
        ("entry", "entries"),
        ("supersede", "supersedes"),
        ("decision", "decisions"),
        ("task", "tasks"),
        ("transition", "transitions"),
    ] {
        if let Some(single) = batch.remove(single_key)
            && !single.is_null()
        {
            let arr = batch
                .entry(plural_key.to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(vec) = arr.as_array_mut() {
                vec.push(single);
            }
        }
    }
    let op = crate::ops::SkillOp::from_mcp_call("fc_batch", &Value::Object(batch))?
        .ok_or_else(|| CliError::Usage("invalid fc_batch payload".into()))?;
    let ctx = crate::backend::ExecutionContext::mcp(caller);
    let out = crate::backend::execute_local_op(runtime, &ctx, op)?;
    Ok(out.into_json())
}
