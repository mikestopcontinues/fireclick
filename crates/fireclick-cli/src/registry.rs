use fc_core::Layer;
use serde_json::{Map, Value, json};

use crate::runtime::{exp_p5_anchor_refs_enabled, exp_task_slices_verify_enabled};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSafety {
    ReadOnly,
    Mutating,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExposure {
    LocalExplicit,
    Adaptive,
    RemotePersonal,
    InternalRpc,
}

#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub safety: ToolSafety,
    pub idempotent: bool,
    pub layer: Option<Layer>,
    pub requires_vault: bool,
    pub exposures: &'static [ToolExposure],
}

pub const TOOL_REGISTRY: &[ToolSpec] = &[
    ToolSpec {
        name: "fc_vault_search",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: true,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_vault_read",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: true,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_vault_inbox_write",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_vault: true,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_kb_brief",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_kb_query",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[
            ToolExposure::LocalExplicit,
            ToolExposure::Adaptive,
            ToolExposure::RemotePersonal,
        ],
    },
    ToolSpec {
        name: "fc_kb_record",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_kb_supersede",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_kb_check",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit],
    },
    ToolSpec {
        name: "fc_decide",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[
            ToolExposure::LocalExplicit,
            ToolExposure::Adaptive,
            ToolExposure::RemotePersonal,
        ],
    },
    ToolSpec {
        name: "fc_doctor",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: None,
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_sessions_list",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_sessions_search",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[
            ToolExposure::LocalExplicit,
            ToolExposure::Adaptive,
            ToolExposure::RemotePersonal,
        ],
    },
    ToolSpec {
        name: "fc_sessions_read",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_status",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: None,
        requires_vault: false,
        exposures: &[
            ToolExposure::LocalExplicit,
            ToolExposure::Adaptive,
            ToolExposure::RemotePersonal,
            ToolExposure::InternalRpc,
        ],
    },
    ToolSpec {
        name: "fc_task_upsert",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Tasks),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::RemotePersonal],
    },
    ToolSpec {
        name: "fc_task_transition",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Tasks),
        requires_vault: false,
        exposures: &[
            ToolExposure::LocalExplicit,
            ToolExposure::Adaptive,
            ToolExposure::RemotePersonal,
        ],
    },
    ToolSpec {
        name: "fc_task_claim",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::Adaptive],
    },
    ToolSpec {
        name: "fc_task_context",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_batch",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: None,
        requires_vault: false,
        exposures: &[ToolExposure::Adaptive, ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_code",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: None,
        requires_vault: false,
        exposures: &[ToolExposure::Adaptive, ToolExposure::InternalRpc],
    },
    // Hidden authenticated remote/CLI RPCs (callable via tools/call, omitted from consumer tools/list).
    ToolSpec {
        name: "fc_kb_ref",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_kb_withdraw",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_task_list",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_vault: false,
        exposures: &[ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_task_show",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_vault: false,
        exposures: &[ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_task_brief",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Tasks),
        requires_vault: false,
        exposures: &[ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_sessions_ingest",
        safety: ToolSafety::Mutating,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::InternalRpc],
    },
];

pub fn lookup_tool_spec(name: &str) -> Option<&'static ToolSpec> {
    TOOL_REGISTRY.iter().find(|t| t.name == name)
}

pub fn is_read_only_tool(name: &str) -> bool {
    lookup_tool_spec(name).is_some_and(|t| t.safety == ToolSafety::ReadOnly)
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
            None => match name {
                "fc_search" => (true, true),
                _ => (false, false),
            },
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

pub fn remote_server_instructions(layers: &[Layer], include_vault: bool) -> String {
    let has_kb = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);
    match (has_kb, include_vault, has_tasks) {
        (true, true, _) => "Personal memory, Markdown notes vault, and conversation archive for the authenticated user. Retrieval & capture playbook: (1) Query `fc_vault_search` or `fc_kb_query` before answering questions about the user's background, preferences, projects, health, recipes, or prior decisions; (2) Read full context with `fc_vault_read` (`rel_path`) or `fc_sessions_read` (`session_id`); (3) Save durable user facts, preferences, and decisions via `fc_kb_record` (or update existing entries via `fc_kb_supersede`); (4) Draft long-form notes into `_inbox/` via `fc_vault_inbox_write` (human-authored vault directories are read-only).".to_string(),
        (true, false, true) => "Persistent knowledge, decision, task, and redacted session memory store for the authenticated workspace. Query `fc_kb_query` / `fc_status` before acting, record durable facts, decisions, and rules via `fc_kb_record` / `fc_kb_supersede`, and keep cross-session task transitions current.".to_string(),
        (true, false, false) => "Persistent memory and redacted session archive for the authenticated user. Query `fc_kb_query` / `fc_sessions_search` for user preferences, facts, standing rules, and past transcripts; capture new durable facts or updates via `fc_kb_record` / `fc_kb_supersede`.".to_string(),
        (false, _, true) => "Dependency-tracked task store for the authenticated workspace. Provides status inspection, creation, and state transitions across cross-session tasks.".to_string(),
        (false, _, false) => "Authenticated remote memory endpoint.".to_string(),
    }
}

pub fn build_vault_tool_schemas() -> Vec<Value> {
    vec![
        build_tool_schema_entry(
            "fc_vault_search",
            "Hybrid FTS5 + BGE semantic search across the Markdown notes vault AND structured L1 memories.",
            &["query"],
            props_from_json(json!({
                "query": { "type": "string", "description": "Natural-language or keyword search query." },
                "folder": { "type": "string", "description": "Optional top-level or nested folder prefix filter (e.g. 'recipes', 'health')." },
                "tags": { "type": "array", "items": { "type": "string" } },
                "limit": { "type": "integer", "description": "Maximum chunks to return (default 10)." },
                "include_memories": { "type": "boolean", "description": "Also return matching structured L1 facts/decisions/rules (default true)." }
            })),
        ),
        build_tool_schema_entry(
            "fc_vault_read",
            "Read a Markdown note (or a specific section heading) from the notes vault, along with its tags, outgoing wikilinks, and incoming backlinks.",
            &["path"],
            props_from_json(json!({
                "path": { "type": "string", "description": "Vault-relative Markdown path (e.g. 'recipes/sweet-potato-cookies.md')." },
                "heading": { "type": "string", "description": "Optional H2/H3 heading name to read only that section." },
                "max_chars": { "type": "integer", "description": "Maximum characters to return (default 24000)." }
            })),
        ),
        build_tool_schema_entry(
            "fc_vault_inbox_write",
            "Create or append a drafted Markdown note inside the agent-writable inbox (`_inbox/`) or agent directory (`_agent/`). Human-owned directories are read-only.",
            &["title", "content"],
            props_from_json(json!({
                "title": { "type": "string", "description": "Note title or relative path inside `_inbox/`." },
                "content": { "type": "string", "description": "Markdown content to write." },
                "append": { "type": "boolean", "description": "Append to an existing inbox note instead of creating a new file (default false)." }
            })),
        ),
    ]
}

pub fn build_explicit_tool_schemas(layers: &[Layer], include_vault: bool) -> Vec<Value> {
    let slices_mode = exp_task_slices_verify_enabled();
    let rule_effect_desc = "For rules: 'verify' = semantic diff guardrail allowing compliant edits while blocking violations (use for code/security invariants); 'guide' = advisory brief note; 'block' = freeze paths against ALL edits (pass freeze_paths=true or explicit applies_to path glob).";

    let mut tools = Vec::new();
    for spec in TOOL_REGISTRY {
        if !spec.exposures.contains(&ToolExposure::LocalExplicit) {
            continue;
        }
        if let Some(req_layer) = spec.layer
            && !layers.contains(&req_layer)
        {
            continue;
        }
        if spec.requires_vault && !include_vault {
            continue;
        }
        if spec.name == "fc_task_context" && !slices_mode {
            continue;
        }
        match spec.name {
            "fc_vault_search" | "fc_vault_read" | "fc_vault_inbox_write" => {
                if let Some(v) = build_vault_tool_schemas()
                    .into_iter()
                    .find(|t| t["name"].as_str() == Some(spec.name))
                {
                    tools.push(v);
                }
            }
            "fc_kb_brief" => tools.push(build_tool_schema_entry(
                "fc_kb_brief",
                "Fetch a token-budgeted L0/L1 knowledge brief scoped to a prompt, file, or subagent role (`director`, `worker`, `critic`).",
                &[],
                props_from_json(json!({
                    "query": { "type": "string", "description": "Optional task or prompt query." },
                    "file": { "type": "string", "description": "Optional workspace-relative file path." },
                    "role": { "type": "string", "enum": ["director", "worker", "critic"], "description": "Optional role-scoped brief (`worker` for bounded task slice, `critic` for single-lens fresh-context review)." },
                    "task_id": { "type": "string", "description": "Optional task ID for `worker` or `critic` role briefs." },
                    "lens": { "type": "string", "enum": ["security", "skeptic", "verifier"], "description": "Optional primary review lens for `critic` role." },
                    "max_tokens": { "type": "integer", "description": "Maximum brief token budget (default 1200)." }
                })),
            )),
            "fc_kb_query" => {
                if exp_p5_anchor_refs_enabled() {
                    tools.push(build_tool_schema_entry(
                        "fc_kb_query",
                        "Search L1 facts, decisions, and rules across the current project + lower-ranked global user memory (or peek at sibling projects via `project='<slug>'` / `scope='all'`, or slice `#anchor` sections via `mode='ref'`).",
                        &["query"],
                        props_from_json(json!({
                            "query": { "type": "string" },
                            "mode": { "type": "string", "enum": ["query", "brief", "check", "ref"] },
                            "anchor": { "type": "string" },
                            "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                            "scope": { "type": "string", "description": "Optional scope: 'project' (local only), 'user'/'global' (global user store only), 'all' (federated peek across current project, global user store, and non-isolated sibling projects), or a tag/path filter." },
                            "project": { "type": "string", "description": "Optional sibling project slug or project_id to peek read-only (e.g. 'cosmo')." },
                            "tags": { "type": "array", "items": { "type": "string" } },
                            "limit": { "type": "integer" },
                            "rerank": { "type": "boolean" }
                        })),
                    ));
                } else {
                    tools.push(build_tool_schema_entry(
                        "fc_kb_query",
                        "Search L1 facts, decisions, and rules using hybrid FTS5 + embeddings across the current project + lower-ranked global user memory, or peek at sibling projects (`project` / `scope='all'`).",
                        &["query"],
                        props_from_json(json!({
                            "query": { "type": "string" },
                            "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                            "scope": { "type": "string", "description": "Optional scope: 'project', 'user'/'global', 'all', or a tag/path filter." },
                            "project": { "type": "string", "description": "Optional sibling project slug or project_id to peek read-only." },
                            "tags": { "type": "array", "items": { "type": "string" } },
                            "limit": { "type": "integer" },
                            "rerank": { "type": "boolean" }
                        })),
                    ));
                }
            }
            "fc_kb_record" => tools.push(build_tool_schema_entry(
                "fc_kb_record",
                "Record a durable L1 fact, decision, or rule with provenance and optional file/symbol anchors. Pass `scope='user'` to store in the global user store across projects.",
                &["kind", "title", "body"],
                props_from_json(json!({
                    "id": { "type": "string" },
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"] },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "scope": { "type": "string", "description": "'project' (default, workspace store) or 'user'/'global' (global user store shared across projects, never exported to repo entries.jsonl)." },
                    "authority": {
                        "type": "string",
                        "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"]
                    },
                    "confidence": { "type": "string", "enum": ["verified", "plausible", "assumed"] },
                    "rule_effect": { "type": "string", "enum": ["guide", "verify", "block"], "description": rule_effect_desc },
                    "freeze_paths": { "type": "boolean", "description": "Set true ONLY when rule_effect='block' should unconditionally freeze target paths against all edits." },
                    "source_quote": { "type": "string" },
                    "applies_to": { "type": "string" },
                    "always_include": { "type": "boolean" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "anchors": { "type": "array", "items": { "type": "string" }, "description": "Use 'file:<relpath>' or 'symbol:<relpath>#<SymbolName>'." }
                })),
            )),
            "fc_kb_supersede" => tools.push(build_tool_schema_entry(
                "fc_kb_supersede",
                "Supersede an outdated L1 entry while preserving revision history and propagating staleness.",
                &["id", "title", "body"],
                props_from_json(json!({
                    "id": { "type": "string" },
                    "new_id": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "authority": {
                        "type": "string",
                        "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"]
                    },
                    "rule_effect": { "type": "string", "enum": ["guide", "verify", "block"], "description": rule_effect_desc },
                    "source_quote": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "anchors": { "type": "array", "items": { "type": "string" }, "description": "Use 'file:<relpath>' or 'symbol:<relpath>#<SymbolName>'." }
                })),
            )),
            "fc_kb_check" => tools.push(build_tool_schema_entry(
                "fc_kb_check",
                "Check all file/symbol git-diff anchors and propagate staleness to dependent tasks.",
                &[],
                props_from_json(json!({
                    "fix": { "type": "boolean", "description": "Verify drifted entries via DecisionEngine and refresh valid anchors." }
                })),
            )),
            "fc_decide" => tools.push(build_tool_schema_entry(
                "fc_decide",
                "Open an architectural decision question, store a conditional Horizon pre-answer (`action='preanswer'`), answer an open decision, record 5-kind structured rejection memory (`action='reject'`), or list active decisions.",
                &["action"],
                props_from_json(json!({
                    "action": { "type": "string", "enum": ["open", "preanswer", "answer", "reject", "list"] },
                    "rejection_kind": { "type": "string", "enum": ["permanent", "transient", "owner_call", "not_ours", "already_fixed"] },
                    "retry_after_utc": { "type": "string" },
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "recommended": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" } },
                    "requires": { "type": "array", "items": { "type": "string" }, "description": "Parent open decision IDs that must be answered before surfacing this contingent decision in Needs you." },
                    "pre_answer": { "type": "string", "description": "Conditional human pre-answer auto-consumed while linked `uses` premises hold." },
                    "uses": { "type": "array", "items": { "type": "string" }, "description": "Premise entry IDs this pre-answer depends on." },
                    "anchors": { "type": "array", "items": { "type": "string" } },
                    "answer": { "type": "string" },
                    "source_quote": { "type": "string" }
                })),
            )),
            "fc_doctor" => tools.push(build_tool_schema_entry(
                "fc_doctor",
                "Inspect live machine capabilities, model caches, auth sources, global/project memory config, optional L2 friction telemetry (`friction=true`), and empty store pruning (`prune_empty=true`).",
                &[],
                props_from_json(json!({
                    "friction": { "type": "boolean", "description": "When true, mine local redacted L2 sessions.db + store.db for user corrections, guardrail bounces, failure episodes, stalled >24h tasks, and candidate clean-room eval stubs." },
                    "limit": { "type": "integer", "description": "Maximum items per friction category (default 10)." },
                    "prune_empty": { "type": "boolean", "description": "When true, remove 0-entry/0-task/0-vault/0-session empty store directories and dead registry entries." },
                    "dry_run": { "type": "boolean", "description": "When true with prune_empty, report candidate empty stores without deleting them." }
                })),
            )),
            "fc_sessions_list" => tools.push(build_tool_schema_entry(
                "fc_sessions_list",
                "List archived L2 sessions visible in this project.",
                &[],
                props_from_json(json!({
                    "harness": { "type": "string" },
                    "since": { "type": "string" },
                    "until": { "type": "string" },
                    "limit": { "type": "integer" },
                    "access_scope": { "type": "string", "enum": ["none", "self_lineage", "same_project"] }
                })),
            )),
            "fc_sessions_search" => tools.push(build_tool_schema_entry(
                "fc_sessions_search",
                "Full-text search (or structured failure/resolution episode query via `episodes_only=true`) across the secret-redacted L2 session archive.",
                &[],
                props_from_json(json!({
                    "query": { "type": "string" },
                    "episodes_only": { "type": "boolean", "description": "When true, return structured failure/resolution episode facets instead of raw turn snippets." },
                    "unresolved_only": { "type": "boolean" },
                    "harness": { "type": "string" },
                    "limit": { "type": "integer" },
                    "access_scope": { "type": "string", "enum": ["none", "self_lineage", "same_project"] }
                })),
            )),
            "fc_sessions_read" => tools.push(build_tool_schema_entry(
                "fc_sessions_read",
                "Read verbatim redacted turns from an archived L2 session.",
                &["session_id"],
                props_from_json(json!({
                    "session_id": { "type": "string" },
                    "from_seq": { "type": "integer" },
                    "to_seq": { "type": "integer" },
                    "access_scope": { "type": "string", "enum": ["none", "self_lineage", "same_project"] }
                })),
            )),
            "fc_status" if layers.contains(&Layer::Tasks) => tools.push(build_tool_schema_entry(
                "fc_status",
                "Return the constant-re-entry frontier (Needs-you decisions, Horizon pre-answers, Stale entries/tasks, In-progress, Ready tasks), optional workstream filter (`stream`), optional 1-call cold-start repo orientation (`orient=true`), or focused task context (`task_id`).",
                &[],
                props_from_json(json!({
                    "task_id": { "type": "string", "description": "Optional task ID for a focused execution context and Git worktree slice." },
                    "mode": { "type": "string", "enum": ["frontier", "wake", "validate", "portfolio"], "description": "Optional mode (`validate` checks Markdown links/GitHub #anchors/symlinks/stale statuses; `portfolio` triages multi-repo Waiting-on-you vs Stalled >24h vs Blocked-external)." },
                    "scan_dir": { "type": "string", "description": "Optional parent directory to scan when `mode='portfolio'`." },
                    "remotes": { "type": "array", "items": { "type": "string" }, "description": "Optional remote Streamable HTTP MCP URLs to sync when `mode='portfolio'`." },
                    "live": { "type": "boolean", "description": "Optional `gh` liveness probe when `mode='portfolio'`." },
                    "stream": { "type": "string", "description": "Optional workstream filter for multi-project peer isolation." },
                    "orient": { "type": "boolean", "description": "When true, include one-time bounded cold-start repo orientation (`files`, `README.md`, `docs/plan.md`)." }
                })),
            )),
            "fc_task_upsert" => tools.push(build_tool_schema_entry(
                "fc_task_upsert",
                "Create or update a dependency-tracked cross-session task with requires blockers, uses evidence links, optional kind, and optional stream.",
                &[],
                props_from_json(json!({
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "spec": { "type": "string" },
                    "done_when": { "type": "string" },
                    "owner": { "type": "string" },
                    "kind": { "type": "string", "enum": ["research", "decision", "design", "build", "review", "verify", "delivery"] },
                    "stream": { "type": "string", "description": "Optional workstream slug for multi-project peer isolation (e.g. 'checkout-v2')." },
                    "not_before_utc": { "type": "string", "description": "Optional ISO-8601 UTC observation gate before which task cannot be closed done." },
                    "requires": { "type": "array", "items": { "type": "string" } },
                    "uses": { "type": "array", "items": { "type": "string" } },
                    "claim_paths": { "type": "array", "items": { "type": "string" } },
                    "replace_links": { "type": "boolean", "description": "When true, replace existing requires/uses links instead of merging." }
                })),
            )),
            "fc_task_transition" => tools.push(build_tool_schema_entry(
                "fc_task_transition",
                "Transition or execute compound task bookends (`begin` with `id='next_ready'`, `'all_ready'`, or explicit ID to claim/reclaim expired lease + inline premises & file snippets; `finish` with `verified_by` + optional `chain_next_ready=true` / `next_id` to close & chain within stream; or `block`, `recheck`, `cancel`).",
                &["id", "status"],
                props_from_json(json!({
                    "id": { "type": "string", "description": "Task ID, 'next_ready', or 'all_ready' (parallel disjoint ready fan-out) with status='begin'." },
                    "status": {
                        "type": "string",
                        "enum": ["begin", "start", "in_progress", "block", "blocked", "recheck", "finish", "done", "cancel", "canceled"]
                    },
                    "owner": { "type": "string" },
                    "stream": { "type": "string", "description": "Optional workstream filter for `next_ready`, `all_ready`, or `chain_next_ready`." },
                    "orient": { "type": "boolean" },
                    "waiting_on": { "type": "string" },
                    "recheck_note": { "type": "string" },
                    "verified_by": { "type": "string" },
                    "next_id": { "type": "string", "description": "Optional next task ID to immediately `begin` upon `finish`." },
                    "chain_next_ready": { "type": "boolean", "description": "When true on `finish`/`done`, atomically begins the next ready task in the same call." },
                    "reason": { "type": "string" },
                    "force": { "type": "boolean" },
                    "claim_paths": { "type": "array", "items": { "type": "string" } }
                })),
            )),
            "fc_task_claim" => tools.push(build_tool_schema_entry(
                "fc_task_claim",
                "Claim workspace file globs (and acquire an active subtree lease) on an active task so parallel worktree agents receive overlap protection.",
                &["id", "claim_paths"],
                props_from_json(json!({
                    "id": { "type": "string" },
                    "owner": { "type": "string" },
                    "claim_paths": { "type": "array", "items": { "type": "string" } },
                    "lease_ttl_secs": { "type": "integer", "description": "Optional SQLite subtree lease TTL in seconds (default 1800)." }
                })),
            )),
            "fc_task_context" => tools.push(build_tool_schema_entry(
                "fc_task_context",
                "Fetch a single task's self-contained execution slice: spec, done_when, reopened-from-done status, requires blockers, full uses premises + anchor drift, sibling path claims, and active git worktrees/branches.",
                &["id"],
                props_from_json(json!({
                    "id": { "type": "string", "description": "Task ID to inspect." }
                })),
            )),
            _ => {}
        }
    }

    attach_mcp_tool_annotations(&mut tools);
    tools
}

pub fn build_remote_tool_schemas(layers: &[Layer], include_vault: bool) -> Vec<Value> {
    let mut tools = Vec::new();
    for spec in TOOL_REGISTRY {
        if !spec.exposures.contains(&ToolExposure::RemotePersonal) {
            continue;
        }
        if let Some(req_layer) = spec.layer
            && !layers.contains(&req_layer)
        {
            continue;
        }
        if spec.requires_vault && !include_vault {
            continue;
        }
        match spec.name {
            "fc_vault_search" => tools.push(build_tool_schema_entry(
                "fc_vault_search",
                "Search the user's Markdown notes vault and structured personal memories using hybrid keyword and semantic search. Query this whenever answering questions about the user's background, preferences, projects, notes, recipes, health, or past decisions. Returns matching vault chunks (with their vault-relative 'rel_path') and structured memory entries (with their 'id').",
                &["query"],
                props_from_json(json!({
                    "query": { "type": "string", "description": "Natural-language or keyword search query." },
                    "folder": { "type": "string", "description": "Optional vault folder prefix filter (for example, 'recipes' or 'health')." },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional tag filters." },
                    "limit": { "type": "integer", "description": "Maximum chunks to return (default 10, capped at 50)." },
                    "include_memories": { "type": "boolean", "description": "Include matching structured facts, decisions, and rules alongside vault chunks (default true)." }
                })),
            )),
            "fc_vault_read" => tools.push(build_tool_schema_entry(
                "fc_vault_read",
                "Read the full Markdown text (or a specific section heading) of a note in the vault, along with its tags and backlinks. Pass the exact vault-relative 'path' returned in 'rel_path' by 'fc_vault_search'.",
                &["path"],
                props_from_json(json!({
                    "path": { "type": "string", "description": "Vault-relative Markdown file path (for example, 'recipes/sourdough.md')." },
                    "heading": { "type": "string", "description": "Optional H2 or H3 section heading text to read only that section." },
                    "max_chars": { "type": "integer", "description": "Maximum characters to return (default 24000)." }
                })),
            )),
            "fc_vault_inbox_write" => tools.push(build_tool_schema_entry(
                "fc_vault_inbox_write",
                "Create or append a drafted Markdown note inside the user's '_inbox/' directory in the notes vault. Human-authored vault folders outside '_inbox/' and '_agent/' are read-only. Returns the written vault-relative path.",
                &["title", "content"],
                props_from_json(json!({
                    "title": { "type": "string", "description": "Note title or relative filename inside '_inbox/' (for example, 'weekly-meal-plan')." },
                    "content": { "type": "string", "description": "Complete Markdown body to write or append." },
                    "append": { "type": "boolean", "description": "Set true to append to an existing inbox note instead of creating a new file (default false)." }
                })),
            )),
            "fc_kb_brief" => tools.push(build_tool_schema_entry(
                "fc_kb_brief",
                "Retrieve a token-budgeted overview brief of the user's core profile, standing rules, active decisions, and top memories, optionally focused on a topic 'query'.",
                &[],
                props_from_json(json!({
                    "query": { "type": "string", "description": "Optional topic or question to focus the memory brief." },
                    "max_tokens": { "type": "integer", "description": "Maximum brief token budget (default 1200)." }
                })),
            )),
            "fc_kb_query" => tools.push(build_tool_schema_entry(
                "fc_kb_query",
                "Search structured memory entries (facts, decisions, and standing rules) by keyword, semantic similarity, kind, or tags. Returns matching entries with their 'id', 'kind', 'title', 'body', and 'authority'.",
                &["query"],
                props_from_json(json!({
                    "query": { "type": "string", "description": "Natural-language or keyword search string." },
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"], "description": "Optional entry kind filter." },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional tag filters." },
                    "limit": { "type": "integer", "description": "Maximum entries to return (default 10)." }
                })),
            )),
            "fc_kb_record" => tools.push(build_tool_schema_entry(
                "fc_kb_record",
                "Record a new durable fact, user preference, decision, or standing rule into structured memory. Use 'fc_kb_supersede' instead when updating an existing memory entry.",
                &["kind", "title", "body"],
                props_from_json(json!({
                    "kind": { "type": "string", "enum": ["fact", "decision", "rule"], "description": "Memory entry kind." },
                    "title": { "type": "string", "description": "Concise summary title for the memory." },
                    "body": { "type": "string", "description": "Self-contained detail text for the memory." },
                    "id": { "type": "string", "description": "Optional stable slug identifier." },
                    "authority": {
                        "type": "string",
                        "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"],
                        "description": "Provenance level ('human_stated' or 'human_decided' when directly stated by the user)."
                    },
                    "confidence": { "type": "string", "enum": ["verified", "plausible", "assumed"], "description": "Confidence level (default 'verified')." },
                    "source_quote": { "type": "string", "description": "Optional verbatim user quote supporting this memory." },
                    "always_include": { "type": "boolean", "description": "Set true only for core standing rules that belong in every overview brief." },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional topic tags." }
                })),
            )),
            "fc_kb_supersede" => tools.push(build_tool_schema_entry(
                "fc_kb_supersede",
                "Update and replace an outdated structured memory entry while preserving revision history. Pass the exact entry 'id' returned by 'fc_kb_query' or 'fc_vault_search'.",
                &["id", "title", "body"],
                props_from_json(json!({
                    "id": { "type": "string", "description": "Existing memory entry 'id' to supersede." },
                    "title": { "type": "string", "description": "Updated summary title." },
                    "body": { "type": "string", "description": "Updated detail text." },
                    "authority": {
                        "type": "string",
                        "enum": ["human_decided", "human_stated", "agent_observed", "agent_inferred"],
                        "description": "Provenance level for the updated entry."
                    },
                    "source_quote": { "type": "string", "description": "Optional verbatim user quote supporting the update." },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional replacement topic tags." }
                })),
            )),
            "fc_decide" => tools.push(build_tool_schema_entry(
                "fc_decide",
                "List open decisions ('action': 'list'), record a new open decision ('action': 'open' with 'title' and 'body'), or record an answer to an open decision ('action': 'answer' with 'id' and 'answer').",
                &["action"],
                props_from_json(json!({
                    "action": { "type": "string", "enum": ["open", "answer", "list"], "description": "Decision operation to perform." },
                    "id": { "type": "string", "description": "Decision entry 'id' (required when 'action' is 'answer')." },
                    "title": { "type": "string", "description": "Decision question title (required when 'action' is 'open')." },
                    "body": { "type": "string", "description": "Context and trade-offs for an open decision." },
                    "recommended": { "type": "string", "description": "Recommended option label when opening a decision." },
                    "options": { "type": "array", "items": { "type": "string" }, "description": "Candidate options when opening a decision." },
                    "answer": { "type": "string", "description": "Chosen decision resolution text when 'action' is 'answer'." },
                    "source_quote": { "type": "string", "description": "Optional verbatim user quote confirming the answer." }
                })),
            )),
            "fc_sessions_search" => tools.push(build_tool_schema_entry(
                "fc_sessions_search",
                "Full-text search across archived past chat and coding conversation transcripts. Returns matching 'session_id' values, turn numbers, and redacted text excerpts.",
                &["query"],
                props_from_json(json!({
                    "query": { "type": "string", "description": "Keywords or phrase to find in past conversations." },
                    "harness": { "type": "string", "description": "Optional source client filter (for example, 'claude' or 'codex')." },
                    "limit": { "type": "integer", "description": "Maximum matching turn excerpts to return (default 10)." }
                })),
            )),
            "fc_sessions_list" => tools.push(build_tool_schema_entry(
                "fc_sessions_list",
                "List archived chat and coding sessions with their 'session_id', timestamps, client source, and turn counts.",
                &[],
                props_from_json(json!({
                    "harness": { "type": "string", "description": "Optional source client filter (for example, 'claude' or 'codex')." },
                    "since": { "type": "string", "description": "Optional start date filter in ISO 8601 format (YYYY-MM-DD)." },
                    "until": { "type": "string", "description": "Optional end date filter in ISO 8601 format (YYYY-MM-DD)." },
                    "limit": { "type": "integer", "description": "Maximum sessions to return (default 20)." }
                })),
            )),
            "fc_sessions_read" => tools.push(build_tool_schema_entry(
                "fc_sessions_read",
                "Read verbatim redacted turns from an archived conversation session. Pass the exact 'session_id' returned by 'fc_sessions_search' or 'fc_sessions_list'.",
                &["session_id"],
                props_from_json(json!({
                    "session_id": { "type": "string", "description": "Archived 'session_id' to inspect." },
                    "from_seq": { "type": "integer", "description": "Optional starting turn sequence number (0-indexed, default 0)." },
                    "to_seq": { "type": "integer", "description": "Optional ending turn sequence number (inclusive, default from_seq + 50)." }
                })),
            )),
            "fc_status" if layers.contains(&Layer::Tasks) => tools.push(build_tool_schema_entry(
                "fc_status",
                "Return open decisions, stale premises, in-progress tasks, and ready tasks, or pass 'task_id' to inspect a single task.",
                &[],
                props_from_json(json!({
                    "task_id": { "type": "string", "description": "Optional task 'id' to inspect in detail." }
                })),
            )),
            "fc_task_upsert" => tools.push(build_tool_schema_entry(
                "fc_task_upsert",
                "Create or update a dependency-tracked task with optional 'requires' blockers and 'uses' evidence links.",
                &["title"],
                props_from_json(json!({
                    "id": { "type": "string", "description": "Optional stable task 'id' when updating an existing task." },
                    "title": { "type": "string", "description": "Short imperative task outcome." },
                    "body": { "type": "string", "description": "Task context and specification." },
                    "done_when": { "type": "string", "description": "Explicit completion and verification criteria." },
                    "owner": { "type": "string", "description": "Optional assignee identifier." },
                    "requires": { "type": "array", "items": { "type": "string" }, "description": "Task or open-decision IDs that must finish first." },
                    "uses": { "type": "array", "items": { "type": "string" }, "description": "Memory entry IDs this task relies on." }
                })),
            )),
            "fc_task_transition" => tools.push(build_tool_schema_entry(
                "fc_task_transition",
                "Transition a task's lifecycle state ('begin', 'block', 'recheck', 'finish', or 'cancel').",
                &["id", "status"],
                props_from_json(json!({
                    "id": { "type": "string", "description": "Task 'id' from 'fc_status', or 'next_ready' when 'status' is 'begin'." },
                    "status": {
                        "type": "string",
                        "enum": ["begin", "block", "recheck", "finish", "cancel"],
                        "description": "Target lifecycle transition."
                    },
                    "owner": { "type": "string", "description": "Optional owner identifier." },
                    "waiting_on": { "type": "string", "description": "Blocker summary when 'status' is 'block'." },
                    "recheck_note": { "type": "string", "description": "Verification note when 'status' is 'recheck'." },
                    "verified_by": { "type": "string", "description": "Verification evidence summary when 'status' is 'finish'." }
                })),
            )),
            _ => {}
        }
    }
    attach_mcp_tool_annotations(&mut tools);
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_and_explicit_schemas_have_zero_empty_properties_and_curated_11_remote_tools() {
        let remote_personal = build_remote_tool_schemas(&[Layer::Knowledge], true);
        assert_eq!(
            remote_personal.len(),
            11,
            "Expected curated 11 personal-memory/vault/session tools on remote personal consumer surface"
        );
        for name in [
            "fc_sessions_ingest",
            "fc_kb_withdraw",
            "fc_task_list",
            "fc_task_show",
            "fc_task_brief",
            "fc_doctor",
        ] {
            assert!(
                !remote_personal
                    .iter()
                    .any(|t| t["name"].as_str() == Some(name)),
                "InternalRpc tool {name} must not leak into consumer remote tools/list"
            );
            assert!(
                lookup_tool_spec(name).is_some(),
                "InternalRpc tool {name} must be registered in TOOL_REGISTRY"
            );
        }

        let explicit =
            build_explicit_tool_schemas(&[Layer::Knowledge, Layer::Tasks, Layer::Workflow], true);
        for tool in remote_personal.iter().chain(explicit.iter()) {
            let schema = &tool["inputSchema"];
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                assert!(
                    !props.is_empty(),
                    "Tool {} emitted forbidden empty properties object",
                    tool["name"]
                );
            }
            if let Some(req) = schema.get("required").and_then(Value::as_array) {
                assert!(
                    !req.is_empty(),
                    "Tool {} emitted forbidden empty required array",
                    tool["name"]
                );
            }
            assert!(
                tool["annotations"]["readOnlyHint"].is_boolean()
                    && tool["annotations"]["destructiveHint"].is_boolean(),
                "Tool {} missing safety annotations",
                tool["name"]
            );
        }
    }
}
