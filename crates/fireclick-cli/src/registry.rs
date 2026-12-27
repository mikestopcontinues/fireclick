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
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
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
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_kb_brief",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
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
            ToolExposure::InternalRpc,
        ],
    },
    ToolSpec {
        name: "fc_kb_record",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_kb_supersede",
        safety: ToolSafety::Mutating,
        idempotent: false,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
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
            ToolExposure::InternalRpc,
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
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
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
            ToolExposure::InternalRpc,
        ],
    },
    ToolSpec {
        name: "fc_sessions_read",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
    },
    ToolSpec {
        name: "fc_search",
        safety: ToolSafety::ReadOnly,
        idempotent: true,
        layer: Some(Layer::Knowledge),
        requires_vault: false,
        exposures: &[ToolExposure::Adaptive, ToolExposure::RemotePersonal],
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
        exposures: &[ToolExposure::LocalExplicit, ToolExposure::InternalRpc],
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
            ToolExposure::InternalRpc,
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
        exposures: &[
            ToolExposure::Adaptive,
            ToolExposure::RemotePersonal,
            ToolExposure::InternalRpc,
        ],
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
        (true, true, _) => "Personal memory, Markdown notes vault, and conversation archive for the authenticated user (4 core tools). Retrieval & capture playbook: (1) Query `fc_search` (`target: 'vault'` default searches Markdown notes + structured memories together; `target: 'kb'` with `mode: 'brief'` fetches an overview brief; `target: 'sessions'` searches or reads archived conversations) before answering questions about the user's background, preferences, projects, health, recipes, or prior decisions; (2) Read full note context via `fc_vault_read` (`path` from `rel_path`); (3) Save or update durable memories, answer/open decisions, or draft notes into `_inbox/` via `fc_batch` (`entry`, `supersede`, `decision`, `vault_inbox` — human-authored vault folders outside `_inbox/` are read-only); (4) Check open decisions or cross-project status via `fc_status`.".to_string(),
        (true, false, true) => "Persistent knowledge, decision, task, and redacted session memory store for the authenticated workspace (3 core tools). Inspect status/frontier via `fc_status`, search memories/briefs/sessions via `fc_search`, and record/supersede entries, decisions, or task updates via `fc_batch`.".to_string(),
        (true, false, false) => "Persistent memory and redacted session archive for the authenticated user (3 core tools). Query `fc_search` for user preferences, facts, standing rules, overview briefs (`mode: 'brief'`), and past transcripts (`target: 'sessions'`), inspect open decisions via `fc_status`, and capture durable facts or updates via `fc_batch`.".to_string(),
        (false, _, true) => "Dependency-tracked task store for the authenticated workspace. Inspect tasks via `fc_status` and create or transition tasks via `fc_batch`.".to_string(),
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
    let has_kb = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);
    let mut tools = Vec::new();

    if has_kb {
        let search_targets = if include_vault {
            json!(["vault", "kb", "sessions"])
        } else {
            json!(["kb", "sessions"])
        };
        let search_desc = if include_vault {
            "Search the user's Markdown notes vault and structured personal memories (default `target: 'vault'` searches both together), fetch a token-budgeted overview brief (`target: 'kb', mode: 'brief'`), or search/list/read archived past conversations (`target: 'sessions'`). Returns matching vault chunks (`rel_path`), structured memory entries (`id`), or session excerpts (`session_id`)."
        } else {
            "Search structured personal/workspace memories (`target: 'kb'`, default), fetch a token-budgeted overview brief (`mode: 'brief'`), or search/list/read archived conversation transcripts (`target: 'sessions'`)."
        };
        let mut search_props = props_from_json(json!({
            "target": {
                "type": "string",
                "enum": search_targets,
                "description": if include_vault {
                    "Search target: 'vault' (default: Markdown vault notes + structured memories), 'kb' (structured memories or overview brief), or 'sessions' (redacted archived conversations)."
                } else {
                    "Search target: 'kb' (default: structured memories or overview brief) or 'sessions' (redacted archived conversations)."
                }
            },
            "query": { "type": "string", "description": "Natural-language or keyword search query." },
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
            "harness": { "type": "string", "description": "Optional source client filter for sessions (for example, 'claude' or 'codex')." },
            "since": { "type": "string", "description": "Optional start date filter for sessions in ISO 8601 format (YYYY-MM-DD)." },
            "until": { "type": "string", "description": "Optional end date filter for sessions in ISO 8601 format (YYYY-MM-DD)." },
            "max_tokens": { "type": "integer", "description": "Maximum brief token budget when mode is 'brief' (default 1200)." },
            "limit": { "type": "integer", "description": "Maximum results to return (default 10)." }
        }));
        if include_vault {
            search_props.insert(
                "folder".to_string(),
                json!({ "type": "string", "description": "Optional vault folder prefix filter (for example, 'recipes' or 'health')." }),
            );
            search_props.insert(
                "include_memories".to_string(),
                json!({ "type": "boolean", "description": "Include matching structured facts, decisions, and rules alongside vault chunks (default true)." }),
            );
        }
        tools.push(build_tool_schema_entry(
            "fc_search",
            search_desc,
            &[],
            search_props,
        ));

        if include_vault {
            tools.push(build_tool_schema_entry(
                "fc_vault_read",
                "Read the full Markdown text (or a specific section heading) of a note in the vault, along with its tags and backlinks. Pass the exact vault-relative 'path' returned in 'rel_path' by 'fc_search'.",
                &["path"],
                props_from_json(json!({
                    "path": { "type": "string", "description": "Vault-relative Markdown file path (for example, 'recipes/sourdough.md')." },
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
            if include_vault {
                batch_props.insert(
                    "vault_inbox".to_string(),
                    json!({
                        "type": "object",
                        "required": ["title", "content"],
                        "description": "Create or append a drafted Markdown note inside the user's '_inbox/' directory in the notes vault (folders outside '_inbox/' are read-only).",
                        "properties": {
                            "title": { "type": "string", "description": "Note title or relative filename inside '_inbox/' (for example, 'weekly-meal-plan')." },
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
                    "status": { "type": "string", "enum": ["begin", "block", "recheck", "finish", "cancel"] },
                    "owner": { "type": "string" },
                    "waiting_on": { "type": "string" },
                    "recheck_note": { "type": "string" },
                    "verified_by": { "type": "string" }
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
        let batch_desc = match (has_kb, include_vault, has_tasks) {
            (true, true, true) => {
                "Record or update durable memories (`entry` / `supersede`), open or answer decisions (`decision`), draft Markdown notes into `_inbox/` (`vault_inbox`), or create/transition tasks (`task` / `transition`) in one atomic call."
            }
            (true, true, false) => {
                "Record or update durable personal memories (`entry` / `supersede`), open or answer decisions (`decision`), or draft Markdown notes into `_inbox/` (`vault_inbox`) in one atomic call."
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
                "enum": ["frontier", "secretary"],
                "description": "Inspection mode: 'frontier' (default: open decisions, stale premises, and tasks for this store) or 'secretary' (cross-project open decisions)."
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
            "Inspect open decisions, stale premises, cross-project secretary triage (`mode: 'secretary'`), and tracked tasks (when enabled).",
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
    fn remote_and_explicit_schemas_have_zero_empty_properties_and_curated_4_remote_tools() {
        let remote_personal = build_remote_tool_schemas(&[Layer::Knowledge], true);
        let names: Vec<&str> = remote_personal
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec!["fc_search", "fc_vault_read", "fc_batch", "fc_status"],
            "Expected curated 4-tool personal-memory/vault remote surface"
        );

        let remote_no_vault = build_remote_tool_schemas(&[Layer::Knowledge, Layer::Tasks], false);
        let no_vault_names: Vec<&str> = remote_no_vault
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            no_vault_names,
            vec!["fc_search", "fc_batch", "fc_status"],
            "Expected curated 3-tool non-vault remote surface (no fc_vault_read or fc_code)"
        );

        for name in [
            "fc_code",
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
                "Internal/local tool {name} must not leak into consumer remote tools/list"
            );
            assert!(
                lookup_tool_spec(name).is_some(),
                "Tool {name} must remain registered in TOOL_REGISTRY"
            );
        }

        let explicit =
            build_explicit_tool_schemas(&[Layer::Knowledge, Layer::Tasks, Layer::Workflow], true);
        for tool in remote_personal
            .iter()
            .chain(remote_no_vault.iter())
            .chain(explicit.iter())
        {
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
