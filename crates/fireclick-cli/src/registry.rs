use fc_core::Layer;
use serde_json::{Map, Value, json};

use crate::ops::SkillOp;
use crate::runtime::CliError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSafety {
    ReadOnly,
    Mutating,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessProfile {
    CodingCore4,
    CodeModeHot3,
    ConsumerPersonal,
    SpaceAdapterRpc,
}

#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub safety: ToolSafety,
    pub idempotent: bool,
    pub layer: Option<Layer>,
    pub requires_docs: bool,
}

pub const TOOL_REGISTRY: &[ToolSpec] = &[
    ToolSpec {
        name: "fc_docs_index",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: true,
    },
    ToolSpec {
        name: "fc_docs_search",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: true,
    },
    ToolSpec {
        name: "fc_docs_read",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: true,
    },
    ToolSpec {
        name: "fc_docs_inbox_write",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_docs: true,
    },
    ToolSpec {
        name: "fc_space_info",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: None,
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_sync",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: None,
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_brief",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_query",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_get",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_reanchor",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_record",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_supersede",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_check",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_ref",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_kb_withdraw",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_decide",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_doctor",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: None,
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_sessions_list",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_sessions_search",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_sessions_read",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_sessions_ingest",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_search",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_skills_search",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_status",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: None,
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_task_upsert",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Tasks),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_task_transition",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Tasks),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_task_claim",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_task_list",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_task_show",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_task_context",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_task_brief",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_batch",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: None,
        requires_docs: false,
    },
    ToolSpec {
        name: "fc_code",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: None,
        requires_docs: false,
    },
];

pub fn lookup_tool_spec(name: &str) -> Option<&'static ToolSpec> {
    TOOL_REGISTRY.iter().find(|t| t.name == name)
}

pub fn is_read_only_tool(name: &str) -> bool {
    lookup_tool_spec(name).is_some_and(|t| t.safety == ToolSafety::ReadOnly)
}

/// Post-normalization authorization gate enforced on every decoded `SkillOp` (including nested
/// sub-operations inside `fc_search`, `fc_status`, and `fc_batch`) before touching any store.
pub fn authorize_op(
    profile: AccessProfile,
    op: &SkillOp,
    layers: &[Layer],
    docs_enabled: bool,
) -> Result<(), CliError> {
    match profile {
        AccessProfile::CodingCore4 | AccessProfile::CodeModeHot3 => Ok(()),
        AccessProfile::SpaceAdapterRpc => authorize_space_adapter_rpc_op(op),
        AccessProfile::ConsumerPersonal => authorize_consumer_personal_op(op, layers, docs_enabled),
    }
}

fn authorize_space_adapter_rpc_op(op: &SkillOp) -> Result<(), CliError> {
    match op {
        SkillOp::Doctor { prune_empty, .. } if *prune_empty => Err(CliError::Usage(
            "[fc_authz] Host-wide store pruning (`prune_empty`) is not permitted over /v1/space RPC"
                .into(),
        )),
        SkillOp::Status {
            mode,
            scan_dir,
            remotes,
            ..
        } if scan_dir.is_some()
            || !remotes.is_empty()
            || mode.as_deref().is_some_and(|m| {
                matches!(
                    m.trim().to_ascii_lowercase().as_str(),
                    "portfolio" | "secretary" | "projects"
                )
            }) =>
        {
            Err(CliError::Usage(
                "[fc_authz] Host-wide portfolio/secretary/projects operations are not permitted over /v1/space RPC; run them locally on the client"
                    .into(),
            ))
        }
        SkillOp::Batch { payload } => {
            if let Some(obj) = payload.as_object() {
                if obj.get("secretary_answer").is_some_and(|v| !v.is_null()) {
                    return Err(CliError::Usage(
                        "[fc_authz] Cross-project `secretary_answer` is not permitted over /v1/space RPC"
                            .into(),
                    ));
                }
                for entry_item in collect_batch_items(obj, "entry", "entries") {
                    if let Some(sc) =
                        first_non_empty_str(entry_item, &["scope", "scope_path", "scopePath"])
                            .map(|s| s.to_ascii_lowercase())
                        && !matches!(sc.as_str(), "project" | "local")
                    {
                        return Err(CliError::Usage(format!(
                            "[fc_authz] Cross-store scope '{sc}' is not permitted over /v1/space RPC"
                        )));
                    }
                }
            }
            Ok(())
        }
        SkillOp::Search { payload } => {
            if let Some(target) =
                first_non_empty_str(payload, &["target"]).map(|s| s.to_ascii_lowercase())
                && matches!(target.as_str(), "skills" | "skill")
            {
                return Err(CliError::Usage(
                    "[fc_authz] Host skill catalog search is not permitted over /v1/space RPC"
                        .into(),
                ));
            }
            if first_non_empty_str(payload, &["project", "project_id", "projectId"]).is_some() {
                return Err(CliError::Usage(
                    "[fc_authz] Cross-project peek is not permitted over /v1/space RPC".into(),
                ));
            }
            if let Some(sc) = first_non_empty_str(payload, &["scope", "scope_path", "scopePath"])
                .map(|s| s.to_ascii_lowercase())
                && !matches!(sc.as_str(), "project" | "local")
            {
                return Err(CliError::Usage(format!(
                    "[fc_authz] Cross-store scope '{sc}' is not permitted over /v1/space RPC"
                )));
            }
            Ok(())
        }
        SkillOp::SkillsSearch { .. } => Err(CliError::Usage(
            "[fc_authz] Host skill catalog search is not permitted over /v1/space RPC".into(),
        )),
        SkillOp::KbQuery { scope, project, .. } => {
            if project.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                return Err(CliError::Usage(
                    "[fc_authz] Cross-project peek is not permitted over /v1/space RPC".into(),
                ));
            }
            if let Some(sc) = scope.as_deref().map(|s| s.trim().to_ascii_lowercase())
                && !sc.is_empty()
                && !matches!(sc.as_str(), "project" | "local")
            {
                return Err(CliError::Usage(format!(
                    "[fc_authz] Cross-store scope '{sc}' is not permitted over /v1/space RPC"
                )));
            }
            Ok(())
        }
        SkillOp::KbRecord { scope, .. } => {
            if let Some(sc) = scope.as_deref().map(|s| s.trim().to_ascii_lowercase())
                && !sc.is_empty()
                && !matches!(sc.as_str(), "project" | "local")
            {
                return Err(CliError::Usage(format!(
                    "[fc_authz] Cross-store scope '{sc}' is not permitted over /v1/space RPC"
                )));
            }
            Ok(())
        }
        SkillOp::Doctor { .. }
        | SkillOp::Status { .. }
        | SkillOp::SpaceInfo
        | SkillOp::Sync { .. }
        | SkillOp::KbBrief { .. }
        | SkillOp::KbCheck { .. }
        | SkillOp::KbGet { .. }
        | SkillOp::KbReanchor { .. }
        | SkillOp::KbRef { .. }
        | SkillOp::KbSupersede { .. }
        | SkillOp::KbWithdraw { .. }
        | SkillOp::Decide { .. }
        | SkillOp::TaskUpsert { .. }
        | SkillOp::TaskTransition { .. }
        | SkillOp::TaskClaim { .. }
        | SkillOp::TaskList { .. }
        | SkillOp::TaskShow { .. }
        | SkillOp::TaskContext { .. }
        | SkillOp::TaskBrief { .. }
        | SkillOp::Code { .. }
        | SkillOp::SessionsList { .. }
        | SkillOp::SessionsSearch { .. }
        | SkillOp::SessionsRead { .. }
        | SkillOp::SessionsIngest { .. }
        | SkillOp::DocsIndex { .. }
        | SkillOp::DocsSearch { .. }
        | SkillOp::DocsRead { .. }
        | SkillOp::DocsInboxWrite { .. } => Ok(()),
    }
}

const CONSUMER_ALLOWED_TRANSITION_KEYS: &[&str] = &[
    "id",
    "task_id",
    "taskId",
    "status",
    "waiting_on",
    "waitingOn",
    "verified_by",
    "verifiedBy",
    "recheck_note",
    "recheckNote",
    "reason",
];

fn first_non_empty_str(val: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = val.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

const CONSUMER_FORBIDDEN_BATCH_KEYS: &[&str] = &[
    "secretary_answer",
    "withdraw_id",
    "withdrawId",
    "withdraw_ids",
    "withdrawIds",
    "reanchor",
    "reanchors",
    "finish_id",
    "finishId",
    "validation",
    "validations",
    "begin_ready",
    "beginReady",
    "begin_all_ready",
    "beginAllReady",
];

fn authorize_consumer_personal_op(
    op: &SkillOp,
    layers: &[Layer],
    docs_enabled: bool,
) -> Result<(), CliError> {
    let has_kb = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);

    match op {
        SkillOp::Search { payload } => {
            if !has_kb {
                return Err(CliError::Usage(
                    "[fc_authz] Layer 'knowledge' is disabled on this workspace".into(),
                ));
            }
            if first_non_empty_str(payload, &["project", "project_id", "projectId"]).is_some() {
                return Err(CliError::Usage(
                    "[fc_authz] Cross-project peek is not permitted on the consumer /mcp gateway"
                        .into(),
                ));
            }
            if let Some(scope) = first_non_empty_str(payload, &["scope", "scope_path", "scopePath"])
                .map(|s| s.to_ascii_lowercase())
                && !matches!(scope.as_str(), "project" | "local")
            {
                return Err(CliError::Usage(format!(
                    "[fc_authz] Cross-store scope '{scope}' is not permitted on the consumer /mcp gateway"
                )));
            }
            if let Some(target) = payload
                .get("target")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
            {
                match target.as_str() {
                    "kb" | "brief" | "sessions" | "l2" | "session_read" => {}
                    "docs" => {
                        if !docs_enabled {
                            return Err(CliError::Usage(
                                "[fc_authz] Document search is disabled on this workspace".into(),
                            ));
                        }
                    }
                    other => {
                        return Err(CliError::Usage(format!(
                            "[fc_authz] Search target '{other}' is not permitted on the consumer /mcp gateway"
                        )));
                    }
                }
            }
            if let Some(mode) = payload
                .get("mode")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                && !matches!(
                    mode.as_str(),
                    "" | "search" | "query" | "brief" | "list" | "read"
                )
            {
                return Err(CliError::Usage(format!(
                    "[fc_authz] Search mode '{mode}' is not permitted on the consumer /mcp gateway"
                )));
            }
            Ok(())
        }
        SkillOp::DocsRead { .. } => {
            if !has_kb || !docs_enabled {
                return Err(CliError::Usage(
                    "[fc_authz] Document reading is disabled on this workspace".into(),
                ));
            }
            Ok(())
        }
        SkillOp::Status {
            mode,
            task_id,
            scan_dir,
            remotes,
            ..
        } => {
            if scan_dir.is_some() || !remotes.is_empty() {
                return Err(CliError::Usage(
                    "[fc_authz] Portfolio/host scans are not permitted on the consumer /mcp gateway"
                        .into(),
                ));
            }
            if let Some(m) = mode.as_deref().map(|s| s.trim().to_ascii_lowercase())
                && !m.is_empty()
                && m != "frontier"
            {
                return Err(CliError::Usage(format!(
                    "[fc_authz] Status mode '{m}' is not permitted on the consumer /mcp gateway"
                )));
            }
            if task_id.is_some() && !has_tasks {
                return Err(CliError::Usage(
                    "[fc_authz] Layer 'tasks' is disabled on this workspace".into(),
                ));
            }
            Ok(())
        }
        SkillOp::Batch { payload } => {
            let Some(obj) = payload.as_object() else {
                return Err(CliError::Usage(
                    "[fc_authz] fc_batch payload must be a JSON object".into(),
                ));
            };
            for key in CONSUMER_FORBIDDEN_BATCH_KEYS {
                if obj.get(*key).is_some_and(|v| !v.is_null()) {
                    return Err(CliError::Usage(format!(
                        "[fc_authz] Batch key '{key}' is not permitted on the consumer /mcp gateway"
                    )));
                }
            }
            if obj.get("docs_inbox").is_some_and(|v| !v.is_null()) && (!has_kb || !docs_enabled) {
                return Err(CliError::Usage(
                    "[fc_authz] docs_inbox is disabled on this workspace".into(),
                ));
            }
            for kb_key in [
                "entry",
                "entries",
                "supersede",
                "supersedes",
                "decision",
                "decisions",
            ] {
                if obj.get(kb_key).is_some_and(|v| !v.is_null()) && !has_kb {
                    return Err(CliError::Usage(
                        "[fc_authz] Layer 'knowledge' is disabled on this workspace".into(),
                    ));
                }
            }
            // Reject any non-project scope writes inside entries on consumer gateway (closed allowlist).
            for entry_item in collect_batch_items(obj, "entry", "entries") {
                if let Some(sc) =
                    first_non_empty_str(entry_item, &["scope", "scope_path", "scopePath"])
                        .map(|s| s.to_ascii_lowercase())
                    && !matches!(sc.as_str(), "project" | "local")
                {
                    return Err(CliError::Usage(format!(
                        "[fc_authz] Cross-store scope '{sc}' is not permitted on the consumer /mcp gateway"
                    )));
                }
            }
            // Enforce closed decision action set (`open` | `answer` | `list`) on consumer gateway.
            for dec_item in collect_batch_items(obj, "decision", "decisions") {
                if first_non_empty_str(dec_item, &["pre_answer", "preAnswer"]).is_some() {
                    return Err(CliError::Usage(
                        "[fc_authz] Decision pre_answer is not permitted on the consumer /mcp gateway"
                            .into(),
                    ));
                }
                if let Some(act) =
                    first_non_empty_str(dec_item, &["action", "op"]).map(|s| s.to_ascii_lowercase())
                    && !matches!(act.as_str(), "open" | "answer" | "list")
                {
                    return Err(CliError::Usage(format!(
                        "[fc_authz] Decision action '{act}' is not permitted on the consumer /mcp gateway"
                    )));
                }
            }
            for task_key in ["task", "tasks", "transition", "transitions"] {
                if obj.get(task_key).is_some_and(|v| !v.is_null()) && !has_tasks {
                    return Err(CliError::Usage(
                        "[fc_authz] Layer 'tasks' is disabled on this workspace".into(),
                    ));
                }
            }
            // Enforce closed consumer transition key allowlist and status enum (rejecting `force`,
            // `show`/`read_back`, automatic selectors, compound `begin`/`finish`, leases, and chaining).
            for tr_item in collect_batch_items(obj, "transition", "transitions") {
                let Some(tr_obj) = tr_item.as_object() else {
                    return Err(CliError::Usage(
                        "[fc_authz] transition item must be a JSON object".into(),
                    ));
                };
                for key in tr_obj.keys() {
                    if !CONSUMER_ALLOWED_TRANSITION_KEYS.contains(&key.as_str()) {
                        return Err(CliError::Usage(format!(
                            "[fc_authz] Transition field '{key}' is not permitted on the consumer /mcp gateway"
                        )));
                    }
                }
                if let Some(tid) = first_non_empty_str(tr_item, &["id", "task_id", "taskId"])
                    .map(|s| s.to_ascii_lowercase())
                    && matches!(
                        tid.as_str(),
                        "next_ready" | "next-ready" | "auto" | "all_ready" | "all-ready"
                    )
                {
                    return Err(CliError::Usage(format!(
                        "[fc_authz] Automatic task selector '{tid}' is not permitted on the consumer /mcp gateway"
                    )));
                }
                let Some(st) =
                    first_non_empty_str(tr_item, &["status"]).map(|s| s.to_ascii_lowercase())
                else {
                    return Err(CliError::Usage(
                        "[fc_authz] Transition requires an explicit 'status'".into(),
                    ));
                };
                if !matches!(
                    st.as_str(),
                    "open"
                        | "in_progress"
                        | "start"
                        | "blocked"
                        | "block"
                        | "done"
                        | "complete"
                        | "recheck"
                        | "cancel"
                        | "canceled"
                ) {
                    return Err(CliError::Usage(format!(
                        "[fc_authz] Transition status '{st}' is not permitted on the consumer /mcp gateway"
                    )));
                }
            }
            Ok(())
        }
        other @ (SkillOp::Doctor { .. }
        | SkillOp::SpaceInfo
        | SkillOp::Sync { .. }
        | SkillOp::KbBrief { .. }
        | SkillOp::KbCheck { .. }
        | SkillOp::KbQuery { .. }
        | SkillOp::KbGet { .. }
        | SkillOp::KbReanchor { .. }
        | SkillOp::KbRef { .. }
        | SkillOp::KbRecord { .. }
        | SkillOp::KbSupersede { .. }
        | SkillOp::KbWithdraw { .. }
        | SkillOp::Decide { .. }
        | SkillOp::TaskUpsert { .. }
        | SkillOp::TaskTransition { .. }
        | SkillOp::TaskClaim { .. }
        | SkillOp::TaskList { .. }
        | SkillOp::TaskShow { .. }
        | SkillOp::TaskContext { .. }
        | SkillOp::TaskBrief { .. }
        | SkillOp::Code { .. }
        | SkillOp::SessionsList { .. }
        | SkillOp::SessionsSearch { .. }
        | SkillOp::SessionsRead { .. }
        | SkillOp::SessionsIngest { .. }
        | SkillOp::DocsIndex { .. }
        | SkillOp::DocsSearch { .. }
        | SkillOp::DocsInboxWrite { .. }
        | SkillOp::SkillsSearch { .. }) => {
            let (tool_name, _) = other.to_mcp_call();
            Err(CliError::Usage(format!(
                "[fc_authz] Operation '{tool_name}' is not permitted on the consumer /mcp gateway"
            )))
        }
    }
}

fn collect_batch_items<'a>(
    obj: &'a Map<String, Value>,
    single_key: &str,
    plural_key: &str,
) -> Vec<&'a Value> {
    let mut out = Vec::new();
    if let Some(arr) = obj.get(plural_key).and_then(Value::as_array) {
        out.extend(arr.iter());
    }
    if let Some(single) = obj.get(single_key)
        && single.is_object()
    {
        out.push(single);
    }
    out
}

/// Structurally builds an MCP `inputSchema` object that never emits empty `"properties": {}` or `"required": []`.
pub fn build_tool_schema_entry(
    name: &str,
    description: &str,
    required: &[&str],
    properties: Map<String, Value>,
) -> Value {
    let mut schema = Map::new();
    schema.insert("type".to_string(), Value::String("object".to_string()));
    if !required.is_empty() {
        schema.insert(
            "required".to_string(),
            Value::Array(
                required
                    .iter()
                    .map(|r| Value::String((*r).to_string()))
                    .collect(),
            ),
        );
    }
    if !properties.is_empty() {
        schema.insert("properties".to_string(), Value::Object(properties));
    }
    json!({
        "name": name,
        "description": description,
        "inputSchema": Value::Object(schema),
    })
}

fn props_from_json(val: Value) -> Map<String, Value> {
    if let Value::Object(m) = val {
        m
    } else {
        Map::new()
    }
}

pub fn attach_mcp_tool_annotations(tools: &mut [Value]) {
    for tool in tools.iter_mut() {
        let Some(name) = tool.get("name").and_then(Value::as_str) else {
            continue;
        };
        let (is_ro, is_idemp) = match lookup_tool_spec(name) {
            Some(spec) => (spec.safety == ToolSafety::ReadOnly, spec.idempotent),
            None => (false, false),
        };
        if let Some(obj) = tool.as_object_mut() {
            if let Some(schema) = obj.get_mut("inputSchema").and_then(Value::as_object_mut) {
                if schema
                    .get("properties")
                    .and_then(Value::as_object)
                    .is_some_and(Map::is_empty)
                {
                    schema.remove("properties");
                }
                if schema
                    .get("required")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    schema.remove("required");
                }
            }
            obj.insert(
                "annotations".to_string(),
                json!({
                    "readOnlyHint": is_ro,
                    "destructiveHint": !is_ro,
                    "idempotentHint": is_idemp,
                    "openWorldHint": false,
                }),
            );
        }
    }
}

pub fn remote_server_instructions(layers: &[Layer], include_docs: bool) -> String {
    let has_kb = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);
    match (has_kb, include_docs, has_tasks) {
        (true, true, true) => "Persistent memory, indexed Markdown documents, tracked tasks, and conversation archive for the authenticated user (4 core tools). Playbook: (1) Query `fc_search` (`target: 'docs'` default searches Markdown documents + structured memories together; `target: 'kb'` with `mode: 'brief'` fetches an overview brief; `target: 'sessions'` searches or reads archived conversations); (2) Read full document context via `fc_docs_read` (`path` from `rel_path`); (3) Save or update memories, decisions, tasks, or draft notes into `_inbox/` via `fc_batch` (`entry`, `supersede`, `decision`, `task`, `transition`, `docs_inbox` — human-owned document folders outside `_inbox/` are read-only); (4) Check open decisions and tracked tasks via `fc_status`.".to_string(),
        (true, true, false) => "Persistent memory, indexed Markdown documents, and conversation archive for the authenticated user (4 core tools). Playbook: (1) Query `fc_search` (`target: 'docs'` default searches Markdown documents + structured memories together; `target: 'kb'` with `mode: 'brief'` fetches an overview brief; `target: 'sessions'` searches or reads archived conversations); (2) Read full document context via `fc_docs_read` (`path` from `rel_path`); (3) Save or update durable memories, open/answer decisions, or draft notes into `_inbox/` via `fc_batch` (`entry`, `supersede`, `decision`, `docs_inbox` — human-owned folders outside `_inbox/` are read-only); (4) Check open decisions via `fc_status`.".to_string(),
        (true, false, true) => "Persistent knowledge, decision, task, and redacted session memory store for the authenticated workspace (3 core tools). Inspect status/frontier via `fc_status`, search memories/briefs/sessions via `fc_search`, and record/supersede entries, decisions, or task updates via `fc_batch`.".to_string(),
        (true, false, false) => "Persistent memory and redacted session archive for the authenticated user (3 core tools). Query `fc_search` for user preferences, facts, standing rules, overview briefs (`mode: 'brief'`), and past transcripts (`target: 'sessions'`), inspect open decisions via `fc_status`, and capture durable facts or updates via `fc_batch`.".to_string(),
        (false, _, true) => "Dependency-tracked task store for the authenticated workspace. Inspect tasks via `fc_status` and create or transition tasks via `fc_batch`.".to_string(),
        (false, _, false) => "Authenticated remote memory endpoint.".to_string(),
    }
}

pub fn build_docs_tool_schemas() -> Vec<Value> {
    vec![
        build_tool_schema_entry(
            "fc_docs_search",
            "Hybrid FTS5 + BGE semantic search across indexed workspace Markdown documents AND structured L1 memories.",
            &["query"],
            props_from_json(json!({
                "query": { "type": "string", "description": "Natural-language or keyword search query." },
                "folder": { "type": "string", "description": "Optional top-level or nested folder prefix filter." },
                "tags": { "type": "array", "items": { "type": "string" } },
                "limit": { "type": "integer", "description": "Maximum chunks to return (default 10)." },
                "include_memories": { "type": "boolean", "description": "Also return matching structured L1 facts/decisions/rules (default true)." }
            })),
        ),
        build_tool_schema_entry(
            "fc_docs_read",
            "Read a Markdown document (or a specific section heading) from the workspace, along with its tags, outgoing links, and incoming backlinks.",
            &["path"],
            props_from_json(json!({
                "path": { "type": "string", "description": "Workspace-relative Markdown path." },
                "heading": { "type": "string", "description": "Optional H2/H3 heading name to read only that section." },
                "max_chars": { "type": "integer", "description": "Maximum characters to return (default 24000)." }
            })),
        ),
        build_tool_schema_entry(
            "fc_docs_inbox_write",
            "Create or append a drafted Markdown note inside the agent-writable inbox (`_inbox/`). Human-owned directories and managed projection directories are read-only.",
            &["title", "content"],
            props_from_json(json!({
                "title": { "type": "string", "description": "Note title or relative path inside `_inbox/`." },
                "content": { "type": "string", "description": "Markdown content to write." },
                "append": { "type": "boolean", "description": "Append to an existing inbox note instead of creating a new file (default false)." }
            })),
        ),
    ]
}

/// Canonical 4-action Core4 tool schema builder for all local coding harnesses (Antigravity,
/// Claude Code, Codex, Grok, Pi). Single source of truth shared across local and remote mounts.
pub fn build_core4_tool_schemas(layers: &[Layer], include_docs: bool) -> Vec<Value> {
    let has_kb = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);
    let mut tools = Vec::new();

    tools.push(build_tool_schema_entry(
        "fc_status",
        "Inspect workspace frontier (open decisions, stale premises, ready/in-progress/blocked tasks), cold-start orientation (`orient: true`), specific task context (`task_id`), living-doc validation (`mode: 'validate'`), cross-repo portfolio (`mode: 'portfolio'`), cross-project secretary triage (`mode: 'secretary'`), anchor drift check (`mode: 'check'`), diagnostics (`mode: 'doctor'`), or project registry (`mode: 'projects'`).",
        &[],
        props_from_json(json!({
            "mode": {
                "type": "string",
                "enum": ["frontier", "wake", "validate", "portfolio", "secretary", "check", "doctor", "projects"],
                "description": "Status mode (default 'frontier')."
            },
            "stream": { "type": "string", "description": "Optional project stream filter." },
            "orient": { "type": "boolean", "description": "Include one-time repository orientation map + README/plan summary." },
            "task_id": { "type": "string", "description": "Inspect one specific task's full spec, dependencies, and linked rules." },
            "scan_dir": { "type": "string", "description": "Directory to scan in mode='portfolio'." },
            "stall_hours": { "type": "integer", "description": "Stall threshold in hours for mode='portfolio'." },
            "live": { "type": "boolean", "description": "Enable live check in mode='portfolio'." },
            "all": { "type": "boolean", "description": "Include all open decisions (including older) in mode='secretary'." },
            "fix": { "type": "boolean", "description": "Auto-refresh anchors in mode='check'." },
            "session_id": { "type": "string" },
            "remotes": { "type": "array", "items": { "type": "string" } }
        })),
    ));

    if has_kb {
        let mut targets = vec!["kb", "sessions", "ref", "brief", "session_read", "skills"];
        if include_docs {
            targets.insert(0, "docs");
        }
        let mut search_props = props_from_json(json!({
            "target": {
                "type": "string",
                "enum": targets,
                "description": if include_docs {
                    "Search target: 'docs' (default: Markdown docs + L1 memories), 'kb' (L1 entries), 'skills' (local skill catalog hybrid search), 'ref' (on-demand playbook '#anchor'), 'brief' (L0 brief), 'sessions' (L2 search/list/episodes), or 'session_read' (read archived session turns)."
                } else {
                    "Search target: 'kb' (default: L1 entries), 'skills' (local skill catalog hybrid search), 'ref' (on-demand playbook '#anchor'), 'brief' (L0 brief), 'sessions' (L2 search/list/episodes), or 'session_read' (read archived session turns)."
                }
            },
            "query": { "type": "string", "description": "Natural-language, keyword, or '<doc>#<anchor>' query." },
            "id": { "type": "string", "description": "Exact L1 entry ID for direct lookup when target='kb'." },
            "ids": { "type": "array", "items": { "type": "string" }, "description": "Exact L1 entry IDs for direct lookup when target='kb' (bypasses fuzzy/FTS search)." },
            "mode": {
                "type": "string",
                "enum": ["search", "query", "brief", "ref", "check", "list", "read", "episodes"],
                "description": "Optional sub-mode."
            },
            "anchor": { "type": "string" },
            "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
            "scope": { "type": "string", "description": "'project' (default), 'user'/'global', or 'all' (federated sibling peek)." },
            "project": { "type": "string", "description": "Named sibling project slug/id for read-only peek." },
            "role": { "type": "string", "description": "Optional brief role ('director', 'worker', 'critic') when fetching a brief." },
            "lens": { "type": "string", "description": "Optional brief lens ('code', 'research', or configured domain lens)." },
            "tags": { "type": "array", "items": { "type": "string" } },
            "files": { "type": "array", "items": { "type": "string" } },
            "session_id": { "type": "string" },
            "from_seq": { "type": "integer" },
            "to_seq": { "type": "integer" },
            "harness": { "type": "string" },
            "sort_by": { "type": "string", "enum": ["relevance", "newest"] },
            "episodes_only": { "type": "boolean" },
            "unresolved_only": { "type": "boolean" },
            "include_drifted": { "type": "boolean" },
            "rerank": { "type": "boolean" },
            "max_tokens": { "type": "integer" },
            "limit": { "type": "integer" }
        }));
        if include_docs {
            search_props.insert(
                "folder".to_string(),
                json!({ "type": "string", "description": "Optional folder prefix filter when searching docs." }),
            );
            search_props.insert(
                "path".to_string(),
                json!({ "type": "string", "description": "Relative document path when target='docs' and mode='read'." }),
            );
            search_props.insert(
                "heading".to_string(),
                json!({ "type": "string", "description": "Optional H2/H3 section heading when reading a document." }),
            );
            search_props.insert("max_chars".to_string(), json!({ "type": "integer" }));
            search_props.insert(
                "include_memories".to_string(),
                json!({ "type": "boolean", "description": "Include matching L1 entries alongside document chunks (default true)." }),
            );
        }
        tools.push(build_tool_schema_entry(
            "fc_search",
            "Unified read-only search across L1 knowledge (with global user memory and sibling project peeks), local skill catalogs (`target: 'skills'`), on-demand `#anchor` playbooks, L0 briefs, L2 redacted session archives, and indexed Markdown documents.",
            &[],
            search_props,
        ));
    }

    if has_kb || has_tasks {
        let mut batch_props = Map::new();
        if has_kb {
            let entry_schema = json!({
                "type": "object",
                "required": ["kind", "title", "body"],
                "properties": {
                    "id": { "type": "string" },
                    "ref": { "type": "string" },
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "authority": { "type": "string", "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"] },
                    "confidence": { "type": "string", "enum": ["verified", "plausible", "assumed"] },
                    "rule_effect": { "type": "string", "enum": ["guide", "warn", "gate", "block"], "description": "4-level ladder: 'guide' (context only), 'warn' (advisory, never blocks), 'gate' (temporary hold with release_when; blocks until lifted), 'block' (permanent invariant; requires verified live human provenance)." },
                    "freeze_paths": { "type": "boolean", "description": "Unconditionally deny file edits and shell mutations on anchored/applies_to file paths." },
                    "release_when": { "type": "string", "description": "Explicit release criteria for a conditional 'gate' hold." },
                    "source_quote": { "type": "string" },
                    "applies_to": { "type": "array", "items": { "type": "string" }, "description": "Target scopes: file globs (`src/**` or `file:...`), shell commands (`cmd:cf deploy*`), action presets (`action:prod_deploy|remote_db_write|force_push|external_send|spend_money`), or tools (`tool:mcp__*`)." },
                    "always_include": { "type": "boolean" },
                    "scope": { "type": "string", "description": "'project' (default) or 'user'/'global'." },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "anchors": { "type": "array", "items": { "type": "string" } },
                    "links": { "type": "array", "items": { "type": "string" } }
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
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                    "authority": { "type": "string", "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"] },
                    "rule_effect": { "type": "string", "enum": ["guide", "warn", "gate", "block"] },
                    "freeze_paths": { "type": "boolean" },
                    "release_when": { "type": "string" },
                    "source_quote": { "type": "string" },
                    "applies_to": { "type": "array", "items": { "type": "string" } },
                    "always_include": { "type": "boolean" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "anchors": { "type": "array", "items": { "type": "string" } }
                }
            });
            let reanchor_schema = json!({
                "type": "object",
                "required": ["id", "anchors"],
                "description": "Mechanically update code anchors on an existing L1 entry (allowed on `human_decided`; preserves title, body, authority, and source_quote untouched).",
                "properties": {
                    "id": { "type": "string" },
                    "anchors": { "type": "array", "items": { "type": "string" } }
                }
            });
            let decision_schema = json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["open", "answer", "preanswer", "reject", "list"] },
                    "id": { "type": "string" },
                    "ref": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "recommended": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" } },
                    "requires": { "type": "array", "items": { "type": "string" } },
                    "blocks": { "type": "array", "items": { "type": "string" } },
                    "uses": { "type": "array", "items": { "type": "string" } },
                    "anchors": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "answer": { "type": "string" },
                    "pre_answer": { "type": "string" },
                    "source_quote": { "type": "string" },
                    "authority": { "type": "string" },
                    "rejection_kind": { "type": "string", "enum": ["permanent", "transient", "owner_call", "not_ours", "already_fixed"] },
                    "retry_after_utc": { "type": "string" },
                    "open_only": { "type": "boolean" }
                }
            });
            batch_props.insert("entry".to_string(), entry_schema.clone());
            batch_props.insert(
                "entries".to_string(),
                json!({ "type": "array", "items": entry_schema }),
            );
            batch_props.insert("supersede".to_string(), supersede_schema.clone());
            batch_props.insert(
                "supersedes".to_string(),
                json!({ "type": "array", "items": supersede_schema }),
            );
            batch_props.insert("reanchor".to_string(), reanchor_schema.clone());
            batch_props.insert(
                "reanchors".to_string(),
                json!({ "type": "array", "items": reanchor_schema }),
            );
            batch_props.insert("decision".to_string(), decision_schema.clone());
            batch_props.insert(
                "decisions".to_string(),
                json!({ "type": "array", "items": decision_schema }),
            );
            batch_props.insert(
                "withdraw_id".to_string(),
                json!({ "type": "string", "description": "Withdraw an obsolete L1 entry by id." }),
            );
            batch_props.insert(
                "withdraw_ids".to_string(),
                json!({ "type": "array", "items": { "type": "string" }, "description": "Withdraw multiple obsolete L1 entries by id." }),
            );
            batch_props.insert(
                "session_id".to_string(),
                json!({ "type": "string", "description": "Optional active session ID to disambiguate live human provenance when multiple sessions run concurrently." }),
            );
            batch_props.insert(
                "secretary_answer".to_string(),
                json!({
                    "type": "object",
                    "required": ["project", "decision_id", "answer"],
                    "properties": {
                        "project": { "type": "string" },
                        "decision_id": { "type": "string" },
                        "answer": { "type": "string" }
                    }
                }),
            );
            if include_docs {
                batch_props.insert(
                    "docs_inbox".to_string(),
                    json!({
                        "type": "object",
                        "required": ["title", "content"],
                        "description": "Create or append a drafted Markdown note inside `_inbox/` (human-owned folders and managed projection dirs are read-only).",
                        "properties": {
                            "title": { "type": "string" },
                            "content": { "type": "string" },
                            "append": { "type": "boolean" }
                        }
                    }),
                );
            }
        }
        if has_tasks {
            let task_schema = json!({
                "type": "object",
                "required": ["title"],
                "properties": {
                    "id": { "type": "string" },
                    "ref": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "done_when": { "type": "string" },
                    "owner": { "type": "string" },
                    "kind": { "type": "string", "enum": ["research", "decision", "design", "build", "review", "verify", "delivery"] },
                    "stream": { "type": "string" },
                    "not_before_utc": { "type": "string" },
                    "requires": { "type": "array", "items": { "type": "string" } },
                    "blocks": { "type": "array", "items": { "type": "string" } },
                    "uses": { "type": "array", "items": { "type": "string" } },
                    "claim_paths": { "type": "array", "items": { "type": "string" } },
                    "replace_links": { "type": "boolean" }
                }
            });
            let transition_schema = json!({
                "type": "object",
                "required": ["id", "status"],
                "properties": {
                    "id": { "type": "string" },
                    "status": { "type": "string", "enum": ["begin", "start", "in_progress", "block", "recheck", "finish", "done", "cancel"] },
                    "owner": { "type": "string" },
                    "stream": { "type": "string" },
                    "orient": { "type": "boolean" },
                    "waiting_on": { "type": "string" },
                    "recheck_note": { "type": "string" },
                    "verified_by": { "type": "string" },
                    "next_id": { "type": "string" },
                    "chain_next_ready": { "type": "boolean" },
                    "reason": { "type": "string" },
                    "force": { "type": "boolean" },
                    "claim_paths": { "type": "array", "items": { "type": "string" } },
                    "session_id": { "type": "string" },
                    "lease_ttl_secs": { "type": "integer" }
                }
            });
            let validation_schema = json!({
                "type": "object",
                "required": ["kind", "verdict"],
                "properties": {
                    "task_id": { "type": "string" },
                    "kind": { "type": "string", "enum": ["code", "research"] },
                    "round": { "type": "integer" },
                    "verdict": { "type": "string", "enum": ["pass", "fail"] },
                    "critical": { "type": "integer" },
                    "high": { "type": "integer" },
                    "medium": { "type": "integer" },
                    "low": { "type": "integer" },
                    "diff_sha": { "type": "string" },
                    "validator_model": { "type": "string" },
                    "systemic_root_cause": { "type": "string" },
                    "data_check_evidence": { "type": "string" },
                    "triaged_medium_low": { "type": "array", "items": { "type": "object" } },
                    "findings": { "type": "array", "items": { "type": "object" } }
                }
            });
            batch_props.insert("task".to_string(), task_schema.clone());
            batch_props.insert(
                "tasks".to_string(),
                json!({ "type": "array", "items": task_schema }),
            );
            batch_props.insert("transition".to_string(), transition_schema.clone());
            batch_props.insert(
                "transitions".to_string(),
                json!({ "type": "array", "items": transition_schema }),
            );
            batch_props.insert("validation".to_string(), validation_schema.clone());
            batch_props.insert(
                "validations".to_string(),
                json!({ "type": "array", "items": validation_schema }),
            );
            batch_props.insert("begin_ready".to_string(), json!({ "type": "boolean" }));
            batch_props.insert("begin_all_ready".to_string(), json!({ "type": "boolean" }));
            batch_props.insert("finish_id".to_string(), json!({ "type": "string" }));
            batch_props.insert("verified_by".to_string(), json!({ "type": "string" }));
            batch_props.insert(
                "show".to_string(),
                json!({ "type": "array", "items": { "type": "string" } }),
            );
            batch_props.insert("holder".to_string(), json!({ "type": "string" }));
            batch_props.insert("role".to_string(), json!({ "type": "string" }));
            batch_props.insert("next_id".to_string(), json!({ "type": "string" }));
            batch_props.insert("chain_next_ready".to_string(), json!({ "type": "boolean" }));
            batch_props.insert("stream".to_string(), json!({ "type": "string" }));
            batch_props.insert("orient".to_string(), json!({ "type": "boolean" }));
            batch_props.insert("owner".to_string(), json!({ "type": "string" }));
        }
        tools.push(build_tool_schema_entry(
            "fc_batch",
            "Transactionally apply single or batched SQLite mutations (entries, supersedes, reanchors, decisions, tasks, transitions, validations, withdraw_id/withdraw_ids, secretary_answer) inside one atomic SQLite savepoint, or run a standalone `docs_inbox` Markdown note draft (cannot be combined with SQLite mutations in the same call).",
            &[],
            batch_props,
        ));
    }

    if let Some(code_tool) = crate::code_mode::build_code_mode_tool_schemas(layers, false)
        .into_iter()
        .next()
    {
        tools.push(code_tool);
    }

    attach_mcp_tool_annotations(&mut tools);
    tools
}

/// Curated `ConsumerPersonal` tool surface for hookless remote clients (ChatGPT, Gemini Web/Mobile,
/// Claude.ai) served on `POST /mcp`. Enforced identically on both `tools/list` and `tools/call`.
pub fn build_remote_tool_schemas(layers: &[Layer], include_docs: bool) -> Vec<Value> {
    let has_kb = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);
    let mut tools = Vec::new();

    if has_kb {
        let search_targets = if include_docs {
            json!(["docs", "kb", "sessions"])
        } else {
            json!(["kb", "sessions"])
        };
        let search_desc = if include_docs {
            "Search indexed Markdown documents and structured memories (default `target: 'docs'` searches both together), fetch a token-budgeted overview brief (`target: 'kb', mode: 'brief'`), or search/list/read archived past conversations (`target: 'sessions'`). Returns matching document chunks (`rel_path`), structured memory entries (`id`), or session excerpts (`session_id`)."
        } else {
            "Search structured personal/workspace memories (`target: 'kb'`, default), fetch a token-budgeted overview brief (`mode: 'brief'`), or search/list/read archived conversation transcripts (`target: 'sessions'`)."
        };
        let mut search_props = props_from_json(json!({
            "target": {
                "type": "string",
                "enum": search_targets,
                "description": if include_docs {
                    "Search target: 'docs' (default: Markdown documents + structured memories), 'kb' (structured memories or overview brief), or 'sessions' (redacted archived conversations)."
                } else {
                    "Search target: 'kb' (default: structured memories or overview brief) or 'sessions' (redacted archived conversations)."
                }
            },
            "query": { "type": "string", "description": "Natural-language or keyword search query." },
            "id": { "type": "string", "description": "Exact memory entry ID for direct lookup when target is 'kb'." },
            "ids": { "type": "array", "items": { "type": "string" }, "description": "Exact memory entry IDs for direct lookup when target is 'kb'." },
            "mode": {
                "type": "string",
                "enum": ["search", "query", "brief", "list", "read"],
                "description": "Optional mode: 'brief' for an overview summary of core profile/rules, or 'search'/'list'/'read' for sessions."
            },
            "kind": {
                "type": "string",
                "enum": ["fact", "decision", "rule"],
                "description": "Optional memory entry kind filter when target is 'kb'."
            },
            "tags": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Optional tag filters."
            },
            "session_id": { "type": "string", "description": "Archived 'session_id' to read verbatim turns when target is 'sessions'." },
            "from_seq": { "type": "integer", "description": "Optional starting turn sequence number when reading a session (default 0)." },
            "to_seq": { "type": "integer", "description": "Optional ending turn sequence number when reading a session (inclusive)." },
            "harness": { "type": "string", "description": "Optional source client filter for sessions." },
            "since": { "type": "string", "description": "Optional start date filter for sessions in ISO 8601 format (YYYY-MM-DD)." },
            "until": { "type": "string", "description": "Optional end date filter for sessions in ISO 8601 format (YYYY-MM-DD)." },
            "max_tokens": { "type": "integer", "description": "Maximum brief token budget when mode is 'brief' (default 1200)." },
            "limit": { "type": "integer", "description": "Maximum results to return (default 10)." }
        }));
        if include_docs {
            search_props.insert(
                "folder".to_string(),
                json!({ "type": "string", "description": "Optional folder prefix filter." }),
            );
            search_props.insert(
                "include_memories".to_string(),
                json!({ "type": "boolean", "description": "Include matching structured facts, decisions, and rules alongside document chunks (default true)." }),
            );
        }
        tools.push(build_tool_schema_entry(
            "fc_search",
            search_desc,
            &[],
            search_props,
        ));

        if include_docs {
            tools.push(build_tool_schema_entry(
                "fc_docs_read",
                "Read the full Markdown text (or a specific section heading) of a document in the workspace, along with its tags and backlinks. Pass the exact workspace-relative 'path' returned in 'rel_path' by 'fc_search'.",
                &["path"],
                props_from_json(json!({
                    "path": { "type": "string", "description": "Workspace-relative Markdown file path." },
                    "heading": { "type": "string", "description": "Optional H2 or H3 section heading text to read only that section." },
                    "max_chars": { "type": "integer", "description": "Maximum characters to return (default 24000)." }
                })),
            ));
        }
    }

    if has_kb || has_tasks {
        let mut batch_props = Map::new();
        if has_kb {
            let entry_schema = json!({
                "type": "object",
                "required": ["kind", "title", "body"],
                "properties": {
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"], "description": "Memory entry kind." },
                    "title": { "type": "string", "description": "Concise summary title." },
                    "body": { "type": "string", "description": "Self-contained detail text." },
                    "id": { "type": "string", "description": "Optional stable slug identifier." },
                    "authority": {
                        "type": "string",
                        "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"],
                        "description": "Provenance level ('human_stated' or 'human_decided' when directly stated by the user)."
                    },
                    "confidence": { "type": "string", "enum": ["verified", "plausible", "assumed"] },
                    "source_quote": { "type": "string", "description": "Optional verbatim user quote supporting this memory." },
                    "always_include": { "type": "boolean", "description": "Set true only for core standing rules that belong in every overview brief." },
                    "tags": { "type": "array", "items": { "type": "string" } }
                }
            });
            let supersede_schema = json!({
                "type": "object",
                "required": ["id", "title", "body"],
                "properties": {
                    "id": { "type": "string", "description": "Existing memory entry 'id' to supersede." },
                    "title": { "type": "string", "description": "Updated summary title." },
                    "body": { "type": "string", "description": "Updated detail text." },
                    "authority": {
                        "type": "string",
                        "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"]
                    },
                    "source_quote": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } }
                }
            });
            let decision_schema = json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["open", "answer", "list"], "description": "Decision operation to perform." },
                    "id": { "type": "string", "description": "Decision entry 'id' (required when 'action' is 'answer')." },
                    "title": { "type": "string", "description": "Decision question title (required when 'action' is 'open')." },
                    "body": { "type": "string", "description": "Context and trade-offs for an open decision." },
                    "recommended": { "type": "string", "description": "Recommended option label when opening a decision." },
                    "options": { "type": "array", "items": { "type": "string" } },
                    "answer": { "type": "string", "description": "Chosen resolution text when 'action' is 'answer'." },
                    "source_quote": { "type": "string" }
                }
            });
            batch_props.insert("entry".to_string(), entry_schema.clone());
            batch_props.insert(
                "entries".to_string(),
                json!({ "type": "array", "items": entry_schema }),
            );
            batch_props.insert("supersede".to_string(), supersede_schema.clone());
            batch_props.insert(
                "supersedes".to_string(),
                json!({ "type": "array", "items": supersede_schema }),
            );
            batch_props.insert("decision".to_string(), decision_schema.clone());
            batch_props.insert(
                "decisions".to_string(),
                json!({ "type": "array", "items": decision_schema }),
            );
            if include_docs {
                batch_props.insert(
                    "docs_inbox".to_string(),
                    json!({
                        "type": "object",
                        "required": ["title", "content"],
                        "description": "Create or append a drafted Markdown note inside the workspace's '_inbox/' directory (folders outside '_inbox/' are read-only).",
                        "properties": {
                            "title": { "type": "string", "description": "Note title or relative filename inside '_inbox/'." },
                            "content": { "type": "string", "description": "Complete Markdown body to write or append." },
                            "append": { "type": "boolean", "description": "Set true to append to an existing inbox note (default false)." }
                        }
                    }),
                );
            }
        }
        if has_tasks {
            let task_schema = json!({
                "type": "object",
                "required": ["title"],
                "properties": {
                    "id": { "type": "string" },
                    "title": { "type": "string", "description": "Short imperative task outcome." },
                    "body": { "type": "string" },
                    "done_when": { "type": "string" },
                    "owner": { "type": "string" },
                    "requires": { "type": "array", "items": { "type": "string" } },
                    "uses": { "type": "array", "items": { "type": "string" } }
                }
            });
            let transition_schema = json!({
                "type": "object",
                "required": ["id", "status"],
                "properties": {
                    "id": { "type": "string" },
                    "status": { "type": "string", "enum": ["open", "in_progress", "blocked", "done", "recheck", "cancel"] },
                    "waiting_on": { "type": "string" },
                    "recheck_note": { "type": "string" },
                    "verified_by": { "type": "string" },
                    "reason": { "type": "string" }
                }
            });
            batch_props.insert("task".to_string(), task_schema.clone());
            batch_props.insert(
                "tasks".to_string(),
                json!({ "type": "array", "items": task_schema }),
            );
            batch_props.insert("transition".to_string(), transition_schema.clone());
            batch_props.insert(
                "transitions".to_string(),
                json!({ "type": "array", "items": transition_schema }),
            );
        }
        let batch_desc = match (has_kb, include_docs, has_tasks) {
            (true, true, true) => {
                "Record or update durable memories (`entry` / `supersede`), open or answer decisions (`decision`), or create/transition tasks (`task` / `transition`) in one atomic SQLite call; or draft a standalone Markdown note into `_inbox/` (`docs_inbox`, must be sent as its own call without SQLite mutations)."
            }
            (true, true, false) => {
                "Record or update durable memories (`entry` / `supersede`) or open/answer decisions (`decision`) in one atomic SQLite call; or draft a standalone Markdown note into `_inbox/` (`docs_inbox`, must be sent as its own call without SQLite mutations)."
            }
            (true, false, true) => {
                "Record or update durable memories (`entry` / `supersede`), open or answer decisions (`decision`), or create/transition tasks (`task` / `transition`) in one atomic call."
            }
            (true, false, false) => {
                "Record or update durable memories (`entry` / `supersede`) or open/answer decisions (`decision`) in one atomic call."
            }
            (false, _, true) => {
                "Create, update, or transition dependency-tracked tasks (`task` / `transition`) in one atomic call."
            }
            (false, _, false) => "Apply structured state updates.",
        };
        tools.push(build_tool_schema_entry(
            "fc_batch",
            batch_desc,
            &[],
            batch_props,
        ));

        let mut status_props = props_from_json(json!({
            "mode": {
                "type": "string",
                "enum": ["frontier"],
                "description": "Inspection mode: 'frontier' (open decisions, stale premises, and tracked tasks for this workspace)."
            }
        }));
        if has_tasks {
            status_props.insert(
                "task_id".to_string(),
                json!({ "type": "string", "description": "Optional task 'id' to inspect in detail." }),
            );
        }
        tools.push(build_tool_schema_entry(
            "fc_status",
            "Inspect open decisions, stale premises, and tracked tasks (when enabled) for this workspace.",
            &[],
            status_props,
        ));
    }

    attach_mcp_tool_annotations(&mut tools);
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_and_core4_schemas_have_zero_empty_properties_and_strict_consumer_authz() {
        let remote_personal = build_remote_tool_schemas(&[Layer::Knowledge, Layer::Tasks], true);
        let names: Vec<&str> = remote_personal
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec!["fc_search", "fc_docs_read", "fc_batch", "fc_status"],
            "Expected curated 4-tool personal-memory/docs remote surface"
        );

        let remote_no_docs = build_remote_tool_schemas(&[Layer::Knowledge, Layer::Tasks], false);
        let no_docs_names: Vec<&str> = remote_no_docs
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            no_docs_names,
            vec!["fc_search", "fc_batch", "fc_status"],
            "Expected curated 3-tool non-docs remote surface"
        );

        // ConsumerPersonal post-normalization authz must deny fc_code, fc_doctor, hidden status modes,
        // hidden batch keys, cross-project peeks, and disabled docs/tasks.
        let kb_only = [Layer::Knowledge];
        let kb_tasks = [Layer::Knowledge, Layer::Tasks];

        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Code { code: "1+1".into() },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Doctor {
                    friction: false,
                    limit: 10,
                    prune_empty: false,
                    dry_run: true,
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Status {
                    stream: None,
                    orient: false,
                    task_id: None,
                    mode: Some("secretary".into()),
                    scan_dir: None,
                    stall_hours: None,
                    live: false,
                    all: false,
                    fix: false,
                    session_id: None,
                    remotes: vec![],
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(authorize_op(
            AccessProfile::ConsumerPersonal,
            &SkillOp::Batch {
                payload: json!({ "secretary_answer": { "project": "p", "decision_id": "d", "answer": "a" } }),
            },
            &kb_tasks,
            true
        )
        .is_err());
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Batch {
                    payload: json!({ "withdraw_id": "fact-1" }),
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Batch {
                    payload: json!({ "reanchor": { "id": "rule-1", "anchors": ["file:src/lib.rs"] } }),
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::KbReanchor {
                    id: "rule-1".into(),
                    anchors: vec!["file:src/lib.rs".into()],
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::SpaceAdapterRpc,
                &SkillOp::KbReanchor {
                    id: "rule-1".into(),
                    anchors: vec!["file:src/lib.rs".into()],
                },
                &kb_tasks,
                true
            )
            .is_ok()
        );
        assert!(
            authorize_op(
                AccessProfile::SpaceAdapterRpc,
                &SkillOp::KbGet {
                    ids: vec!["rule-1".into()],
                },
                &kb_tasks,
                true
            )
            .is_ok()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Batch {
                    payload: json!({ "task": { "title": "Nope" } }),
                },
                &kb_only,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Search {
                    payload: json!({ "target": "kb", "project": "other-repo", "query": "secret" }),
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::SpaceAdapterRpc,
                &SkillOp::SkillsSearch {
                    query: "svelte".into(),
                    limit: 8,
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::SpaceAdapterRpc,
                &SkillOp::Search {
                    payload: json!({ "target": "skills", "query": "svelte" }),
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::SkillsSearch {
                    query: "svelte".into(),
                    limit: 8,
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Search {
                    payload: json!({ "target": "skills", "query": "svelte" }),
                },
                &kb_tasks,
                true
            )
            .is_err()
        );
        assert!(
            authorize_op(
                AccessProfile::CodingCore4,
                &SkillOp::SkillsSearch {
                    query: "svelte".into(),
                    limit: 8,
                },
                &kb_tasks,
                true
            )
            .is_ok()
        );

        // Allowed consumer calls pass cleanly.
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Search {
                    payload: json!({ "target": "docs", "query": "sourdough" }),
                },
                &kb_tasks,
                true
            )
            .is_ok()
        );
        assert!(
            authorize_op(
                AccessProfile::ConsumerPersonal,
                &SkillOp::Batch {
                    payload: json!({
                        "entry": { "kind": "fact", "title": "T", "body": "B" },
                        "docs_inbox": { "title": "idea", "content": "# Idea" },
                        "task": { "title": "Plan trip" }
                    }),
                },
                &kb_tasks,
                true
            )
            .is_ok()
        );

        for schema_list in [
            remote_personal,
            remote_no_docs,
            build_core4_tool_schemas(&[Layer::Knowledge, Layer::Tasks, Layer::Workflow], true),
        ] {
            for tool in schema_list {
                let input_schema = &tool["inputSchema"];
                if let Some(props) = input_schema.get("properties").and_then(Value::as_object) {
                    assert!(
                        !props.is_empty(),
                        "Tool {} emitted empty properties",
                        tool["name"]
                    );
                }
                if let Some(req) = input_schema.get("required").and_then(Value::as_array) {
                    assert!(
                        !req.is_empty(),
                        "Tool {} emitted empty required",
                        tool["name"]
                    );
                }
            }
        }
    }
}
