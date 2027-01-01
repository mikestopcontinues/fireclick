use std::env;

use fc_core::TurnInput;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::runtime::CliError;

/// Identifies whether an operation originated from an automated coding agent or a direct human operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerOrigin {
    Agent,
    HumanOperator,
}

impl CallerOrigin {
    pub fn detect_cli_default() -> Self {
        // Harness environment variables are authoritative and MUST win over `FIRECLICK_CALLER`
        // so an automated agent inside a coding harness can never spoof `FIRECLICK_CALLER=human`.
        for key in [
            "CLAUDECODE",
            "CLAUDE_CODE_SESSION_ID",
            "CODEX_SANDBOX",
            "CODEX_THREAD_ID",
            "GROK_SESSION_ID",
            "ANTIGRAVITY_CONVERSATION_ID",
            "PI_SESSION_ID",
            "FIRECLICK_HARNESS",
            "FIRECLICK_SUBPROCESS",
        ] {
            if env::var(key).is_ok_and(|v| !v.trim().is_empty()) {
                return Self::Agent;
            }
        }
        if let Ok(explicit) = env::var("FIRECLICK_CALLER") {
            match explicit.trim().to_ascii_lowercase().as_str() {
                "agent" | "mcp" | "subagent" => return Self::Agent,
                "human" | "operator" | "user" => return Self::HumanOperator,
                _ => {}
            }
        }
        Self::HumanOperator
    }
}

/// Canonical command algebra covering all portable `fireclick` operations across CLI, stdio MCP,
/// Streamable HTTP `/mcp`, `fc_code`, and lifecycle hooks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SkillOp {
    Doctor {
        friction: bool,
        limit: usize,
        prune_empty: bool,
        dry_run: bool,
    },
    Status {
        stream: Option<String>,
        orient: bool,
        task_id: Option<String>,
        mode: Option<String>,
        scan_dir: Option<String>,
        stall_hours: Option<u64>,
        live: bool,
        all: bool,
        fix: bool,
        session_id: Option<String>,
        remotes: Vec<String>,
    },
    Search {
        payload: Value,
    },
    SpaceInfo,
    Sync {
        pull_models: bool,
    },
    KbBrief {
        query: String,
        files: Vec<String>,
        role: Option<String>,
        task_id: Option<String>,
        lens: Option<String>,
        max_tokens: usize,
        stream: Option<String>,
        holder: Option<String>,
        audience: Option<String>,
    },
    KbCheck {
        fix: bool,
    },
    KbQuery {
        query: String,
        mode: Option<String>,
        anchor: Option<String>,
        kind: Option<String>,
        scope: Option<String>,
        project: Option<String>,
        tags: Vec<String>,
        files: Vec<String>,
        limit: usize,
        include_drifted: bool,
        rerank: Option<bool>,
    },
    KbGet {
        ids: Vec<String>,
    },
    KbReanchor {
        id: String,
        anchors: Vec<String>,
    },
    KbRef {
        spec: String,
        anchor: Option<String>,
    },
    KbRecord {
        id: Option<String>,
        kind: String,
        title: String,
        body: String,
        authority: Option<String>,
        confidence: Option<String>,
        rule_effect: Option<String>,
        #[serde(default)]
        freeze_paths: bool,
        #[serde(default)]
        release_when: Option<String>,
        source_quote: Option<String>,
        #[serde(default)]
        applies_to: Vec<String>,
        #[serde(default)]
        always_include: bool,
        scope: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        anchors: Vec<String>,
        #[serde(default)]
        links: Vec<String>,
    },
    KbSupersede {
        id: String,
        new_id: Option<String>,
        title: String,
        body: String,
        kind: Option<String>,
        authority: Option<String>,
        rule_effect: Option<String>,
        #[serde(default)]
        freeze_paths: Option<bool>,
        #[serde(default)]
        release_when: Option<String>,
        source_quote: Option<String>,
        #[serde(default)]
        applies_to: Vec<String>,
        always_include: Option<bool>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        anchors: Vec<String>,
    },
    KbWithdraw {
        id: String,
    },
    Decide {
        action: String,
        id: Option<String>,
        title: Option<String>,
        body: Option<String>,
        recommended: Option<String>,
        options: Vec<String>,
        requires: Vec<String>,
        pre_answer: Option<String>,
        uses: Vec<String>,
        anchors: Vec<String>,
        tags: Vec<String>,
        answer: Option<String>,
        source_quote: Option<String>,
        authority: Option<String>,
        rejection_kind: Option<String>,
        retry_after_utc: Option<String>,
        open_only: bool,
    },
    TaskUpsert {
        id: Option<String>,
        title: Option<String>,
        body: Option<String>,
        done_when: Option<String>,
        owner: Option<String>,
        kind: Option<String>,
        stream: Option<String>,
        not_before_utc: Option<String>,
        requires: Vec<String>,
        uses: Vec<String>,
        claim_paths: Vec<String>,
        replace_links: bool,
        source_quote: Option<String>,
    },
    TaskTransition {
        id: String,
        status: String,
        owner: Option<String>,
        stream: Option<String>,
        orient: bool,
        waiting_on: Option<String>,
        recheck_note: Option<String>,
        verified_by: Option<String>,
        next_id: Option<String>,
        chain_next_ready: Option<bool>,
        show: Vec<String>,
        reason: Option<String>,
        force: bool,
        claim_paths: Vec<String>,
        session_id: Option<String>,
        lease_ttl_secs: Option<u64>,
    },
    TaskClaim {
        id: String,
        owner: Option<String>,
        claim_paths: Vec<String>,
        session_id: Option<String>,
        lease_ttl_secs: Option<u64>,
    },
    TaskList {
        status: Option<String>,
    },
    TaskShow {
        id: String,
    },
    TaskContext {
        id: String,
    },
    TaskBrief {
        id: String,
        stream: Option<String>,
        holder: Option<String>,
        lens: Option<String>,
    },
    Batch {
        payload: Value,
    },
    Code {
        code: String,
    },
    SessionsList {
        harness: Option<String>,
        since: Option<String>,
        until: Option<String>,
        limit: usize,
        access_scope: Option<String>,
        caller_session_id: Option<String>,
    },
    SessionsSearch {
        query: String,
        episodes_only: bool,
        unresolved_only: bool,
        kind: Option<String>,
        harness: Option<String>,
        sort_by: Option<String>,
        limit: usize,
        access_scope: Option<String>,
        caller_session_id: Option<String>,
    },
    SessionsRead {
        session_id: String,
        from_seq: usize,
        to_seq: Option<usize>,
        access_scope: Option<String>,
        caller_session_id: Option<String>,
    },
    SessionsIngest {
        session_id: String,
        harness: String,
        title: Option<String>,
        turns: Vec<TurnInput>,
        #[serde(default)]
        from_turn: Option<usize>,
        #[serde(default)]
        delivery_id: Option<String>,
    },
    DocsIndex {
        pull_models: bool,
        sync_projection: bool,
    },
    DocsSearch {
        query: String,
        folder: Option<String>,
        tags: Vec<String>,
        limit: usize,
        include_memories: bool,
    },
    DocsRead {
        path: String,
        heading: Option<String>,
        max_chars: Option<usize>,
    },
    DocsInboxWrite {
        title: String,
        content: String,
        append: bool,
    },
    SkillsSearch {
        query: String,
        limit: usize,
    },
}

impl SkillOp {
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Doctor { .. }
                | Self::Status { .. }
                | Self::Search { .. }
                | Self::SpaceInfo
                | Self::KbBrief { .. }
                | Self::KbQuery { .. }
                | Self::KbGet { .. }
                | Self::KbRef { .. }
                | Self::TaskList { .. }
                | Self::TaskShow { .. }
                | Self::TaskContext { .. }
                | Self::TaskBrief { .. }
                | Self::SessionsList { .. }
                | Self::SessionsSearch { .. }
                | Self::SessionsRead { .. }
                | Self::DocsSearch { .. }
                | Self::DocsRead { .. }
                | Self::SkillsSearch { .. }
        )
    }

    pub fn to_mcp_call(&self) -> (String, Value) {
        match self {
            Self::Doctor {
                friction,
                limit,
                prune_empty,
                dry_run,
            } => {
                let mut m = Map::new();
                m.insert("friction".to_string(), Value::Bool(*friction));
                m.insert("limit".to_string(), json!(limit));
                if *prune_empty {
                    m.insert("prune_empty".to_string(), Value::Bool(true));
                }
                if *dry_run {
                    m.insert("dry_run".to_string(), Value::Bool(true));
                }
                ("fc_doctor".to_string(), Value::Object(m))
            }
            Self::Status {
                stream,
                orient,
                task_id,
                mode,
                scan_dir,
                stall_hours,
                live,
                all,
                fix,
                session_id,
                remotes,
            } => {
                let mut m = Map::new();
                insert_opt_str(&mut m, "stream", stream.as_deref());
                m.insert("orient".to_string(), Value::Bool(*orient));
                insert_opt_str(&mut m, "task_id", task_id.as_deref());
                insert_opt_str(&mut m, "mode", mode.as_deref());
                insert_opt_str(&mut m, "scan_dir", scan_dir.as_deref());
                if let Some(sh) = stall_hours {
                    m.insert("stall_hours".to_string(), json!(sh));
                }
                m.insert("live".to_string(), Value::Bool(*live));
                if *all {
                    m.insert("all".to_string(), Value::Bool(true));
                }
                if *fix {
                    m.insert("fix".to_string(), Value::Bool(true));
                }
                insert_opt_str(&mut m, "session_id", session_id.as_deref());
                if !remotes.is_empty() {
                    m.insert("remotes".to_string(), json!(remotes));
                }
                ("fc_status".to_string(), Value::Object(m))
            }
            Self::Search { payload } => ("fc_search".to_string(), payload.clone()),
            Self::SpaceInfo => ("fc_space_info".to_string(), Value::Object(Map::new())),
            Self::Sync { pull_models } => {
                let mut m = Map::new();
                if *pull_models {
                    m.insert("pull_models".to_string(), Value::Bool(true));
                }
                ("fc_sync".to_string(), Value::Object(m))
            }
            Self::KbBrief {
                query,
                files,
                role,
                task_id,
                lens,
                max_tokens,
                stream,
                holder,
                audience,
            } => {
                let mut m = Map::new();
                m.insert("query".to_string(), Value::String(query.clone()));
                if !files.is_empty() {
                    m.insert("files".to_string(), json!(files));
                }
                insert_opt_str(&mut m, "role", role.as_deref());
                insert_opt_str(&mut m, "task_id", task_id.as_deref());
                insert_opt_str(&mut m, "lens", lens.as_deref());
                m.insert("max_tokens".to_string(), json!(max_tokens));
                insert_opt_str(&mut m, "stream", stream.as_deref());
                insert_opt_str(&mut m, "holder", holder.as_deref());
                insert_opt_str(&mut m, "audience", audience.as_deref());
                ("fc_kb_brief".to_string(), Value::Object(m))
            }
            Self::KbCheck { fix } => {
                let mut m = Map::new();
                if *fix {
                    m.insert("fix".to_string(), Value::Bool(true));
                }
                ("fc_kb_check".to_string(), Value::Object(m))
            }
            Self::KbQuery {
                query,
                mode,
                anchor,
                kind,
                scope,
                project,
                tags,
                files,
                limit,
                include_drifted,
                rerank,
            } => {
                let mut m = Map::new();
                m.insert("query".to_string(), Value::String(query.clone()));
                insert_opt_str(&mut m, "mode", mode.as_deref());
                insert_opt_str(&mut m, "anchor", anchor.as_deref());
                insert_opt_str(&mut m, "kind", kind.as_deref());
                insert_opt_str(&mut m, "scope", scope.as_deref());
                insert_opt_str(&mut m, "project", project.as_deref());
                if !tags.is_empty() {
                    m.insert("tags".to_string(), json!(tags));
                }
                if !files.is_empty() {
                    m.insert("files".to_string(), json!(files));
                }
                m.insert("limit".to_string(), json!(limit));
                m.insert("include_drifted".to_string(), Value::Bool(*include_drifted));
                if let Some(rr) = rerank {
                    m.insert("rerank".to_string(), Value::Bool(*rr));
                }
                ("fc_kb_query".to_string(), Value::Object(m))
            }
            Self::KbGet { ids } => ("fc_kb_get".to_string(), json!({ "ids": ids })),
            Self::KbReanchor { id, anchors } => (
                "fc_kb_reanchor".to_string(),
                json!({ "id": id, "anchors": anchors }),
            ),
            Self::KbRef { spec, anchor } => {
                let mut m = Map::new();
                m.insert("spec".to_string(), Value::String(spec.clone()));
                insert_opt_str(&mut m, "anchor", anchor.as_deref());
                ("fc_kb_ref".to_string(), Value::Object(m))
            }
            Self::KbRecord {
                id,
                kind,
                title,
                body,
                authority,
                confidence,
                rule_effect,
                freeze_paths,
                release_when,
                source_quote,
                applies_to,
                always_include,
                scope,
                tags,
                anchors,
                links,
            } => {
                let mut m = Map::new();
                insert_opt_str(&mut m, "id", id.as_deref());
                m.insert("kind".to_string(), Value::String(kind.clone()));
                m.insert("title".to_string(), Value::String(title.clone()));
                m.insert("body".to_string(), Value::String(body.clone()));
                insert_opt_str(&mut m, "authority", authority.as_deref());
                insert_opt_str(&mut m, "confidence", confidence.as_deref());
                insert_opt_str(&mut m, "rule_effect", rule_effect.as_deref());
                m.insert("freeze_paths".to_string(), Value::Bool(*freeze_paths));
                insert_opt_str(&mut m, "release_when", release_when.as_deref());
                insert_opt_str(&mut m, "source_quote", source_quote.as_deref());
                if !applies_to.is_empty() {
                    m.insert("applies_to".to_string(), json!(applies_to));
                }
                m.insert("always_include".to_string(), Value::Bool(*always_include));
                insert_opt_str(&mut m, "scope", scope.as_deref());
                if !tags.is_empty() {
                    m.insert("tags".to_string(), json!(tags));
                }
                if !anchors.is_empty() {
                    m.insert("anchors".to_string(), json!(anchors));
                }
                if !links.is_empty() {
                    m.insert("links".to_string(), json!(links));
                }
                ("fc_kb_record".to_string(), Value::Object(m))
            }
            Self::KbSupersede {
                id,
                new_id,
                title,
                body,
                kind,
                authority,
                rule_effect,
                freeze_paths,
                release_when,
                source_quote,
                applies_to,
                always_include,
                tags,
                anchors,
            } => {
                let mut m = Map::new();
                m.insert("id".to_string(), Value::String(id.clone()));
                insert_opt_str(&mut m, "new_id", new_id.as_deref());
                m.insert("title".to_string(), Value::String(title.clone()));
                m.insert("body".to_string(), Value::String(body.clone()));
                insert_opt_str(&mut m, "kind", kind.as_deref());
                insert_opt_str(&mut m, "authority", authority.as_deref());
                insert_opt_str(&mut m, "rule_effect", rule_effect.as_deref());
                if let Some(fp) = freeze_paths {
                    m.insert("freeze_paths".to_string(), Value::Bool(*fp));
                }
                insert_opt_str(&mut m, "release_when", release_when.as_deref());
                insert_opt_str(&mut m, "source_quote", source_quote.as_deref());
                if !applies_to.is_empty() {
                    m.insert("applies_to".to_string(), json!(applies_to));
                }
                if let Some(ai) = always_include {
                    m.insert("always_include".to_string(), Value::Bool(*ai));
                }
                if !tags.is_empty() {
                    m.insert("tags".to_string(), json!(tags));
                }
                if !anchors.is_empty() {
                    m.insert("anchors".to_string(), json!(anchors));
                }
                ("fc_kb_supersede".to_string(), Value::Object(m))
            }
            Self::KbWithdraw { id } => ("fc_kb_withdraw".to_string(), json!({ "id": id })),
            Self::Decide {
                action,
                id,
                title,
                body,
                recommended,
                options,
                requires,
                pre_answer,
                uses,
                anchors,
                tags,
                answer,
                source_quote,
                authority,
                rejection_kind,
                retry_after_utc,
                open_only,
            } => {
                let mut m = Map::new();
                m.insert("action".to_string(), Value::String(action.clone()));
                insert_opt_str(&mut m, "id", id.as_deref());
                insert_opt_str(&mut m, "title", title.as_deref());
                insert_opt_str(&mut m, "body", body.as_deref());
                insert_opt_str(&mut m, "recommended", recommended.as_deref());
                if !options.is_empty() {
                    m.insert("options".to_string(), json!(options));
                }
                if !requires.is_empty() {
                    m.insert("requires".to_string(), json!(requires));
                }
                insert_opt_str(&mut m, "pre_answer", pre_answer.as_deref());
                if !uses.is_empty() {
                    m.insert("uses".to_string(), json!(uses));
                }
                if !anchors.is_empty() {
                    m.insert("anchors".to_string(), json!(anchors));
                }
                if !tags.is_empty() {
                    m.insert("tags".to_string(), json!(tags));
                }
                insert_opt_str(&mut m, "answer", answer.as_deref());
                insert_opt_str(&mut m, "source_quote", source_quote.as_deref());
                insert_opt_str(&mut m, "authority", authority.as_deref());
                insert_opt_str(&mut m, "rejection_kind", rejection_kind.as_deref());
                insert_opt_str(&mut m, "retry_after_utc", retry_after_utc.as_deref());
                m.insert("open_only".to_string(), Value::Bool(*open_only));
                ("fc_decide".to_string(), Value::Object(m))
            }
            Self::TaskUpsert {
                id,
                title,
                body,
                done_when,
                owner,
                kind,
                stream,
                not_before_utc,
                requires,
                uses,
                claim_paths,
                replace_links,
                source_quote,
            } => {
                let mut m = Map::new();
                insert_opt_str(&mut m, "id", id.as_deref());
                insert_opt_str(&mut m, "title", title.as_deref());
                insert_opt_str(&mut m, "body", body.as_deref());
                insert_opt_str(&mut m, "done_when", done_when.as_deref());
                insert_opt_str(&mut m, "owner", owner.as_deref());
                insert_opt_str(&mut m, "kind", kind.as_deref());
                insert_opt_str(&mut m, "stream", stream.as_deref());
                insert_opt_str(&mut m, "not_before_utc", not_before_utc.as_deref());
                if !requires.is_empty() {
                    m.insert("requires".to_string(), json!(requires));
                }
                if !uses.is_empty() {
                    m.insert("uses".to_string(), json!(uses));
                }
                if !claim_paths.is_empty() {
                    m.insert("claim_paths".to_string(), json!(claim_paths));
                }
                m.insert("replace_links".to_string(), Value::Bool(*replace_links));
                insert_opt_str(&mut m, "source_quote", source_quote.as_deref());
                ("fc_task_upsert".to_string(), Value::Object(m))
            }
            Self::TaskTransition {
                id,
                status,
                owner,
                stream,
                orient,
                waiting_on,
                recheck_note,
                verified_by,
                next_id,
                chain_next_ready,
                show,
                reason,
                force,
                claim_paths,
                session_id,
                lease_ttl_secs,
            } => {
                let mut m = Map::new();
                m.insert("id".to_string(), Value::String(id.clone()));
                m.insert("status".to_string(), Value::String(status.clone()));
                insert_opt_str(&mut m, "owner", owner.as_deref());
                insert_opt_str(&mut m, "stream", stream.as_deref());
                m.insert("orient".to_string(), Value::Bool(*orient));
                insert_opt_str(&mut m, "waiting_on", waiting_on.as_deref());
                insert_opt_str(&mut m, "recheck_note", recheck_note.as_deref());
                insert_opt_str(&mut m, "verified_by", verified_by.as_deref());
                insert_opt_str(&mut m, "next_id", next_id.as_deref());
                if let Some(cnr) = chain_next_ready {
                    m.insert("chain_next_ready".to_string(), Value::Bool(*cnr));
                }
                if !show.is_empty() {
                    m.insert("show".to_string(), json!(show));
                }
                insert_opt_str(&mut m, "reason", reason.as_deref());
                m.insert("force".to_string(), Value::Bool(*force));
                if !claim_paths.is_empty() {
                    m.insert("claim_paths".to_string(), json!(claim_paths));
                }
                insert_opt_str(&mut m, "session_id", session_id.as_deref());
                if let Some(ttl) = lease_ttl_secs {
                    m.insert("lease_ttl_secs".to_string(), json!(ttl));
                }
                ("fc_task_transition".to_string(), Value::Object(m))
            }
            Self::TaskClaim {
                id,
                owner,
                claim_paths,
                session_id,
                lease_ttl_secs,
            } => {
                let mut m = Map::new();
                m.insert("id".to_string(), Value::String(id.clone()));
                insert_opt_str(&mut m, "owner", owner.as_deref());
                m.insert("claim_paths".to_string(), json!(claim_paths));
                insert_opt_str(&mut m, "session_id", session_id.as_deref());
                if let Some(ttl) = lease_ttl_secs {
                    m.insert("lease_ttl_secs".to_string(), json!(ttl));
                }
                ("fc_task_claim".to_string(), Value::Object(m))
            }
            Self::TaskList { status } => {
                let mut m = Map::new();
                insert_opt_str(&mut m, "status", status.as_deref());
                ("fc_task_list".to_string(), Value::Object(m))
            }
            Self::TaskShow { id } => ("fc_task_show".to_string(), json!({ "id": id })),
            Self::TaskContext { id } => ("fc_task_context".to_string(), json!({ "id": id })),
            Self::TaskBrief {
                id,
                stream,
                holder,
                lens,
            } => {
                let mut m = Map::new();
                m.insert("id".to_string(), Value::String(id.clone()));
                insert_opt_str(&mut m, "stream", stream.as_deref());
                insert_opt_str(&mut m, "holder", holder.as_deref());
                insert_opt_str(&mut m, "lens", lens.as_deref());
                ("fc_task_brief".to_string(), Value::Object(m))
            }
            Self::Batch { payload } => ("fc_batch".to_string(), payload.clone()),
            Self::Code { code } => ("fc_code".to_string(), json!({ "code": code })),
            Self::SessionsList {
                harness,
                since,
                until,
                limit,
                access_scope,
                caller_session_id,
            } => {
                let mut m = Map::new();
                insert_opt_str(&mut m, "harness", harness.as_deref());
                insert_opt_str(&mut m, "since", since.as_deref());
                insert_opt_str(&mut m, "until", until.as_deref());
                m.insert("limit".to_string(), json!(limit));
                insert_opt_str(&mut m, "access_scope", access_scope.as_deref());
                insert_opt_str(&mut m, "caller_session_id", caller_session_id.as_deref());
                ("fc_sessions_list".to_string(), Value::Object(m))
            }
            Self::SessionsSearch {
                query,
                episodes_only,
                unresolved_only,
                kind,
                harness,
                sort_by,
                limit,
                access_scope,
                caller_session_id,
            } => {
                let mut m = Map::new();
                m.insert("query".to_string(), Value::String(query.clone()));
                m.insert("episodes_only".to_string(), Value::Bool(*episodes_only));
                m.insert("unresolved_only".to_string(), Value::Bool(*unresolved_only));
                insert_opt_str(&mut m, "kind", kind.as_deref());
                insert_opt_str(&mut m, "harness", harness.as_deref());
                insert_opt_str(&mut m, "sort_by", sort_by.as_deref());
                m.insert("limit".to_string(), json!(limit));
                insert_opt_str(&mut m, "access_scope", access_scope.as_deref());
                insert_opt_str(&mut m, "caller_session_id", caller_session_id.as_deref());
                ("fc_sessions_search".to_string(), Value::Object(m))
            }
            Self::SessionsRead {
                session_id,
                from_seq,
                to_seq,
                access_scope,
                caller_session_id,
            } => {
                let mut m = Map::new();
                m.insert("session_id".to_string(), Value::String(session_id.clone()));
                m.insert("from_seq".to_string(), json!(from_seq));
                if let Some(ts) = to_seq {
                    m.insert("to_seq".to_string(), json!(ts));
                }
                insert_opt_str(&mut m, "access_scope", access_scope.as_deref());
                insert_opt_str(&mut m, "caller_session_id", caller_session_id.as_deref());
                ("fc_sessions_read".to_string(), Value::Object(m))
            }
            Self::SessionsIngest {
                session_id,
                harness,
                title,
                turns,
                from_turn,
                delivery_id,
            } => {
                let mut m = Map::new();
                m.insert("session_id".to_string(), Value::String(session_id.clone()));
                m.insert("harness".to_string(), Value::String(harness.clone()));
                insert_opt_str(&mut m, "title", title.as_deref());
                m.insert(
                    "turns".to_string(),
                    serde_json::to_value(turns).unwrap_or_else(|_| json!([])),
                );
                if let Some(ft) = from_turn {
                    m.insert("from_turn".to_string(), json!(ft));
                }
                insert_opt_str(&mut m, "delivery_id", delivery_id.as_deref());
                ("fc_sessions_ingest".to_string(), Value::Object(m))
            }
            Self::DocsIndex {
                pull_models,
                sync_projection,
            } => {
                let mut m = Map::new();
                if *pull_models {
                    m.insert("pull_models".to_string(), Value::Bool(true));
                }
                if *sync_projection {
                    m.insert("sync_projection".to_string(), Value::Bool(true));
                }
                ("fc_docs_index".to_string(), Value::Object(m))
            }
            Self::DocsSearch {
                query,
                folder,
                tags,
                limit,
                include_memories,
            } => {
                let mut m = Map::new();
                m.insert("query".to_string(), Value::String(query.clone()));
                insert_opt_str(&mut m, "folder", folder.as_deref());
                if !tags.is_empty() {
                    m.insert("tags".to_string(), json!(tags));
                }
                m.insert("limit".to_string(), json!(limit));
                m.insert(
                    "include_memories".to_string(),
                    Value::Bool(*include_memories),
                );
                ("fc_docs_search".to_string(), Value::Object(m))
            }
            Self::DocsRead {
                path,
                heading,
                max_chars,
            } => {
                let mut m = Map::new();
                m.insert("path".to_string(), Value::String(path.clone()));
                insert_opt_str(&mut m, "heading", heading.as_deref());
                if let Some(mc) = max_chars {
                    m.insert("max_chars".to_string(), json!(mc));
                }
                ("fc_docs_read".to_string(), Value::Object(m))
            }
            Self::DocsInboxWrite {
                title,
                content,
                append,
            } => (
                "fc_docs_inbox_write".to_string(),
                json!({
                    "title": title,
                    "content": content,
                    "append": append,
                }),
            ),
            Self::SkillsSearch { query, limit } => (
                "fc_skills_search".to_string(),
                json!({
                    "query": query,
                    "limit": limit,
                }),
            ),
        }
    }

    pub fn from_mcp_call(tool_name: &str, args: &Value) -> Result<Option<Self>, CliError> {
        match tool_name {
            "fc_doctor" => Ok(Some(Self::Doctor {
                friction: bool_arg(args, &["friction", "mine_friction", "include_friction"])
                    .unwrap_or(false),
                limit: usize_arg(args, &["limit"]).unwrap_or(10),
                prune_empty: bool_arg(args, &["prune_empty", "pruneEmpty"]).unwrap_or(false),
                dry_run: bool_arg(args, &["dry_run", "dryRun"]).unwrap_or(false),
            })),
            "fc_status" => Ok(Some(Self::Status {
                stream: str_arg(args, &["stream"]),
                orient: bool_arg(args, &["orient", "include_orient"]).unwrap_or(false),
                task_id: str_arg(args, &["task_id", "taskId"]),
                mode: str_arg(args, &["mode"]),
                scan_dir: str_arg(args, &["scan_dir", "scanDir", "scan"]),
                stall_hours: usize_arg(args, &["stall_hours", "stallHours"])
                    .and_then(|n| u64::try_from(n).ok()),
                live: bool_arg(args, &["live"]).unwrap_or(false),
                all: bool_arg(args, &["all"]).unwrap_or(false),
                fix: bool_arg(args, &["fix"]).unwrap_or(false),
                session_id: str_arg(args, &["session_id", "sessionId"]),
                remotes: str_array_arg(args, &["remotes", "remote_urls", "remoteUrls"]),
            })),
            "fc_search" => Ok(Some(Self::Search {
                payload: args.clone(),
            })),
            "fc_space_info" => Ok(Some(Self::SpaceInfo)),
            "fc_sync" => Ok(Some(Self::Sync {
                pull_models: bool_arg(args, &["pull_models", "pullModels"]).unwrap_or(false),
            })),
            "fc_kb_brief" => Ok(Some(Self::KbBrief {
                query: str_arg_keep_empty(args, &["query", "prompt"]).unwrap_or_default(),
                files: str_array_arg(args, &["files", "file", "file_path", "filePath"]),
                role: str_arg(args, &["role"]),
                task_id: str_arg(args, &["task_id", "taskId"]),
                lens: str_arg(args, &["lens"]),
                max_tokens: usize_arg(args, &["max_tokens", "maxTokens"]).unwrap_or(1200),
                stream: str_arg(args, &["stream"]),
                holder: str_arg(args, &["holder", "lease_holder", "leaseHolder"]),
                audience: str_arg(args, &["audience"]),
            })),
            "fc_kb_check" => Ok(Some(Self::KbCheck {
                fix: bool_arg(args, &["fix"]).unwrap_or(false),
            })),
            "fc_kb_query" => Ok(Some(Self::KbQuery {
                query: str_arg_keep_empty(args, &["query", "q", "doc", "ref"]).unwrap_or_default(),
                mode: str_arg(args, &["mode"]),
                anchor: str_arg(args, &["anchor", "section"]),
                kind: str_arg(args, &["kind"]),
                scope: str_arg(args, &["scope", "scope_path", "scopePath"]),
                project: str_arg(args, &["project", "project_id", "projectId"]),
                tags: str_array_arg(args, &["tags", "tag"]),
                files: str_array_arg(args, &["files", "file"]),
                limit: usize_arg(args, &["limit"]).unwrap_or(20),
                include_drifted: bool_arg(args, &["include_drifted", "includeDrifted"])
                    .unwrap_or(false),
                rerank: bool_arg(args, &["rerank"]),
            })),
            "fc_kb_get" => {
                let mut ids = str_array_arg(args, &["ids"]);
                for single in str_array_arg(args, &["id"]) {
                    if !ids.contains(&single) {
                        ids.push(single);
                    }
                }
                if ids.is_empty() {
                    return Err(CliError::Usage("missing entry 'id' or 'ids'".into()));
                }
                Ok(Some(Self::KbGet { ids }))
            }
            "fc_kb_reanchor" => Ok(Some(Self::KbReanchor {
                id: str_arg(args, &["id", "entry_id", "entryId"])
                    .ok_or_else(|| CliError::Usage("missing entry 'id'".into()))?,
                anchors: str_array_arg(args, &["anchors", "anchor"]),
            })),
            "fc_kb_ref" => Ok(Some(Self::KbRef {
                spec: str_arg(args, &["spec", "query", "doc"]).unwrap_or_else(|| "index".into()),
                anchor: str_arg(args, &["anchor", "section"]),
            })),
            "fc_kb_record" => {
                let mut links = str_array_arg(args, &["links", "link"]);
                for u in str_array_arg(args, &["uses"]) {
                    if !links.contains(&u) {
                        links.push(u);
                    }
                }
                Ok(Some(Self::KbRecord {
                    id: str_arg(args, &["id"]),
                    kind: str_arg(args, &["kind"]).unwrap_or_else(|| "fact".into()),
                    title: str_arg_keep_empty(args, &["title"])
                        .ok_or_else(|| CliError::Usage("missing 'title'".into()))?,
                    body: str_arg_keep_empty(args, &["body", "content"])
                        .ok_or_else(|| CliError::Usage("missing 'body'".into()))?,
                    authority: str_arg(args, &["authority"]),
                    confidence: str_arg(args, &["confidence"]),
                    rule_effect: str_arg(args, &["rule_effect", "ruleEffect"]),
                    freeze_paths: bool_arg(args, &["freeze_paths", "freezePaths"]).unwrap_or(false),
                    release_when: str_arg(args, &["release_when", "releaseWhen"]),
                    source_quote: str_arg(args, &["source_quote", "sourceQuote"]),
                    applies_to: str_array_arg(args, &["applies_to", "appliesTo"]),
                    always_include: bool_arg(args, &["always_include", "alwaysInclude"])
                        .unwrap_or(false),
                    scope: str_arg(args, &["scope", "scope_path", "scopePath"]),
                    tags: str_array_arg(args, &["tags", "tag"]),
                    anchors: str_array_arg(args, &["anchors", "anchor"]),
                    links,
                }))
            }
            "fc_kb_supersede" => Ok(Some(Self::KbSupersede {
                id: str_arg(args, &["id", "target_id", "targetId", "supersedes"])
                    .ok_or_else(|| CliError::Usage("missing target entry 'id'".into()))?,
                new_id: str_arg(args, &["new_id", "newId"]),
                title: str_arg_keep_empty(args, &["title"])
                    .ok_or_else(|| CliError::Usage("missing 'title'".into()))?,
                body: str_arg_keep_empty(args, &["body", "content"])
                    .ok_or_else(|| CliError::Usage("missing 'body'".into()))?,
                kind: str_arg(args, &["kind"]),
                authority: str_arg(args, &["authority"]),
                rule_effect: str_arg(args, &["rule_effect", "ruleEffect"]),
                freeze_paths: bool_arg(args, &["freeze_paths", "freezePaths"]),
                release_when: str_arg_keep_empty(args, &["release_when", "releaseWhen"]),
                source_quote: str_arg(args, &["source_quote", "sourceQuote"]),
                applies_to: str_array_arg(args, &["applies_to", "appliesTo"]),
                always_include: bool_arg(args, &["always_include", "alwaysInclude"]),
                tags: str_array_arg(args, &["tags", "tag"]),
                anchors: str_array_arg(args, &["anchors", "anchor"]),
            })),
            "fc_kb_withdraw" => Ok(Some(Self::KbWithdraw {
                id: str_arg(args, &["id"])
                    .ok_or_else(|| CliError::Usage("missing entry 'id'".into()))?,
            })),
            "fc_decide" => Ok(Some(Self::Decide {
                action: str_arg(args, &["action"]).unwrap_or_else(|| "open".into()),
                id: str_arg(args, &["id"]),
                title: str_arg(args, &["title", "question"]),
                body: str_arg(args, &["body", "context"]),
                recommended: str_arg(args, &["recommended", "recommendation"]),
                options: str_array_arg(args, &["options", "option"]),
                requires: str_array_arg(args, &["requires", "blocked_by", "blockedBy"]),
                pre_answer: str_arg(args, &["pre_answer", "preAnswer"]),
                uses: str_array_arg(args, &["uses"]),
                anchors: str_array_arg(args, &["anchors", "anchor"]),
                tags: str_array_arg(args, &["tags", "tag"]),
                answer: str_arg(args, &["answer", "choice"]),
                source_quote: str_arg(args, &["source_quote", "sourceQuote"]),
                authority: str_arg(args, &["authority"]),
                rejection_kind: str_arg(args, &["rejection_kind", "rejectionKind", "kind"]),
                retry_after_utc: str_arg(args, &["retry_after_utc", "retryAfterUtc"]),
                open_only: bool_arg(args, &["open_only", "openOnly"]).unwrap_or(false),
            })),
            "fc_task_upsert" => Ok(Some(Self::TaskUpsert {
                id: str_arg(args, &["id"]),
                title: str_arg(args, &["title"]),
                body: str_arg(args, &["body", "description", "spec"]),
                done_when: str_arg(args, &["done_when", "doneWhen"]),
                owner: str_arg(args, &["owner"]),
                kind: str_arg(args, &["kind"]),
                stream: str_arg(args, &["stream"]),
                not_before_utc: str_arg(args, &["not_before_utc", "notBeforeUtc"]),
                requires: str_array_arg(args, &["requires", "blocked_by", "blockedBy"]),
                uses: str_array_arg(args, &["uses"]),
                claim_paths: str_array_arg(
                    args,
                    &["claim_paths", "claimPaths", "claim_path", "claimPath"],
                ),
                replace_links: bool_arg(args, &["replace_links", "replaceLinks"]).unwrap_or(false),
                source_quote: str_arg(args, &["source_quote", "sourceQuote"]),
            })),
            "fc_task_transition" => {
                let status = str_arg(args, &["status", "action", "transition"])
                    .ok_or_else(|| CliError::Usage("missing 'status'".into()))?;
                let id = str_arg(args, &["id", "task_id", "taskId"]).unwrap_or_else(|| {
                    if status.eq_ignore_ascii_case("begin") {
                        "next_ready".to_string()
                    } else {
                        String::new()
                    }
                });
                if id.is_empty() {
                    return Err(CliError::Usage("missing task 'id'".into()));
                }
                Ok(Some(Self::TaskTransition {
                    id,
                    status,
                    owner: str_arg(args, &["owner"]),
                    stream: str_arg(args, &["stream"]),
                    orient: bool_arg(args, &["orient", "include_orient"]).unwrap_or(false),
                    waiting_on: str_arg(args, &["waiting_on", "waitingOn"]),
                    recheck_note: str_arg(args, &["recheck_note", "recheckNote"]),
                    verified_by: str_arg(args, &["verified_by", "verifiedBy"]),
                    next_id: str_arg(args, &["next_id", "nextId"]),
                    chain_next_ready: bool_arg(args, &["chain_next_ready", "chainNextReady"]),
                    show: str_array_arg(args, &["show", "read_back", "readBack"]),
                    reason: str_arg(args, &["reason"]),
                    force: bool_arg(args, &["force"]).unwrap_or(false),
                    claim_paths: str_array_arg(
                        args,
                        &["claim_paths", "claimPaths", "claim_path", "claimPath"],
                    ),
                    session_id: str_arg(args, &["session_id", "sessionId"]),
                    lease_ttl_secs: usize_arg(args, &["lease_ttl_secs", "leaseTtlSecs"])
                        .and_then(|n| u64::try_from(n).ok()),
                }))
            }
            "fc_task_claim" => Ok(Some(Self::TaskClaim {
                id: str_arg(args, &["id", "task_id", "taskId"])
                    .ok_or_else(|| CliError::Usage("missing task 'id'".into()))?,
                owner: str_arg(args, &["owner"]),
                claim_paths: str_array_arg(
                    args,
                    &["claim_paths", "claimPaths", "paths", "claim_path", "path"],
                ),
                session_id: str_arg(args, &["session_id", "sessionId"]),
                lease_ttl_secs: usize_arg(args, &["lease_ttl_secs", "leaseTtlSecs"])
                    .and_then(|n| u64::try_from(n).ok()),
            })),
            "fc_task_list" => Ok(Some(Self::TaskList {
                status: str_arg(args, &["status"]),
            })),
            "fc_task_show" => Ok(Some(Self::TaskShow {
                id: str_arg(args, &["id", "task_id", "taskId"])
                    .ok_or_else(|| CliError::Usage("missing task 'id'".into()))?,
            })),
            "fc_task_context" => Ok(Some(Self::TaskContext {
                id: str_arg(args, &["id", "task_id", "taskId"])
                    .ok_or_else(|| CliError::Usage("missing task 'id'".into()))?,
            })),
            "fc_task_brief" => Ok(Some(Self::TaskBrief {
                id: str_arg(args, &["id", "task_id", "taskId"])
                    .unwrap_or_else(|| "all_ready".into()),
                stream: str_arg(args, &["stream"]),
                holder: str_arg(args, &["holder", "lease_holder"]),
                lens: str_arg(args, &["lens"]),
            })),
            "fc_batch" => Ok(Some(Self::Batch {
                payload: args.clone(),
            })),
            "fc_code" => Ok(Some(Self::Code {
                code: str_arg_keep_empty(args, &["code", "script"]).unwrap_or_default(),
            })),
            "fc_sessions_list" => Ok(Some(Self::SessionsList {
                harness: str_arg(args, &["harness"]),
                since: str_arg(args, &["since"]),
                until: str_arg(args, &["until"]),
                limit: usize_arg(args, &["limit"]).unwrap_or(25),
                access_scope: str_arg(args, &["access_scope", "accessScope"]),
                caller_session_id: str_arg(args, &["caller_session_id", "session_id", "sessionId"]),
            })),
            "fc_sessions_search" => {
                let mode = str_arg(args, &["mode"]).map(|m| m.to_ascii_lowercase());
                if mode.as_deref() == Some("list") {
                    return Self::from_mcp_call("fc_sessions_list", args);
                }
                if mode.as_deref() == Some("read") {
                    return Self::from_mcp_call("fc_sessions_read", args);
                }
                let episodes_only = bool_arg(args, &["episodes_only", "episodesOnly"])
                    .unwrap_or(false)
                    || mode.as_deref() == Some("episodes");
                if !episodes_only
                    && str_arg_keep_empty(args, &["query", "q"]).is_none()
                    && str_arg(args, &["session_id", "sessionId"]).is_some()
                {
                    return Self::from_mcp_call("fc_sessions_read", args);
                }
                Ok(Some(Self::SessionsSearch {
                    query: str_arg_keep_empty(args, &["query", "q"]).unwrap_or_default(),
                    episodes_only,
                    unresolved_only: bool_arg(args, &["unresolved_only", "unresolvedOnly"])
                        .unwrap_or(false),
                    kind: str_arg(args, &["kind"]),
                    harness: str_arg(args, &["harness"]),
                    sort_by: str_arg(args, &["sort_by", "sortBy", "order"]),
                    limit: usize_arg(args, &["limit"]).unwrap_or(20),
                    access_scope: str_arg(args, &["access_scope", "accessScope"]),
                    caller_session_id: str_arg(
                        args,
                        &["caller_session_id", "session_id", "sessionId"],
                    ),
                }))
            }
            "fc_sessions_read" => Ok(Some(Self::SessionsRead {
                session_id: str_arg(args, &["session_id", "sessionId", "id"])
                    .ok_or_else(|| CliError::Usage("missing 'session_id'".into()))?,
                from_seq: usize_arg(args, &["from_seq", "fromSeq", "from_turn"]).unwrap_or(0),
                to_seq: usize_arg(args, &["to_seq", "toSeq", "to_turn"]),
                access_scope: str_arg(args, &["access_scope", "accessScope"]),
                caller_session_id: str_arg(args, &["caller_session_id", "callerSessionId"]),
            })),
            "fc_sessions_ingest" => {
                let session_id = str_arg(args, &["session_id", "sessionId"])
                    .ok_or_else(|| CliError::Usage("missing 'session_id'".into()))?;
                let harness = str_arg(args, &["harness"]).unwrap_or_else(|| "cli".into());
                let title = str_arg(args, &["title"]);
                let turns: Vec<TurnInput> = args
                    .get("turns")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let from_turn = usize_arg(args, &["from_turn", "fromTurn"]);
                let delivery_id = str_arg(args, &["delivery_id", "deliveryId"]);
                Ok(Some(Self::SessionsIngest {
                    session_id,
                    harness,
                    title,
                    turns,
                    from_turn,
                    delivery_id,
                }))
            }
            "fc_docs_index" => Ok(Some(Self::DocsIndex {
                pull_models: bool_arg(args, &["pull_models", "pullModels"]).unwrap_or(false),
                sync_projection: bool_arg(args, &["sync_projection", "syncProjection"])
                    .unwrap_or(false),
            })),
            "fc_docs_search" => Ok(Some(Self::DocsSearch {
                query: str_arg_keep_empty(args, &["query"])
                    .ok_or_else(|| CliError::Usage("missing 'query'".into()))?,
                folder: str_arg(args, &["folder", "folder_prefix", "dir"]),
                tags: str_array_arg(args, &["tags", "tag"]),
                limit: usize_arg(args, &["limit"]).unwrap_or(10),
                include_memories: bool_arg(args, &["include_memories", "include_l1"])
                    .unwrap_or(true),
            })),
            "fc_docs_read" => Ok(Some(Self::DocsRead {
                path: str_arg(args, &["path", "rel_path", "file"])
                    .ok_or_else(|| CliError::Usage("missing 'path'".into()))?,
                heading: str_arg(args, &["heading", "section"]),
                max_chars: usize_arg(args, &["max_chars", "maxChars"]),
            })),
            "fc_docs_inbox_write" => Ok(Some(Self::DocsInboxWrite {
                title: str_arg(args, &["title", "path", "file"])
                    .ok_or_else(|| CliError::Usage("missing 'title' or 'path'".into()))?,
                content: str_arg_keep_empty(args, &["content", "body", "markdown"])
                    .ok_or_else(|| CliError::Usage("missing 'content'".into()))?,
                append: bool_arg(args, &["append"]).unwrap_or(false),
            })),
            "fc_skills_search" => Ok(Some(Self::SkillsSearch {
                query: str_arg_keep_empty(args, &["query", "q"]).unwrap_or_default(),
                limit: usize_arg(args, &["limit"]).unwrap_or(8).clamp(1, 50),
            })),
            _ => Ok(None),
        }
    }
}

/// Canonical structured result algebra owning both JSON wire serialization (`structuredContent` / `--json`)
/// and terminal human rendering (`render_human()`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "out", content = "payload", rename_all = "snake_case")]
pub enum SkillOut {
    Doctor(Value),
    Status(Value),
    Search(Value),
    SpaceInfo(Value),
    Sync(Value),
    KbBrief(Value),
    KbCheck(Value),
    KbQuery(Value),
    KbGet(Value),
    KbReanchor(Value),
    KbRef(Value),
    KbRecord(Value),
    KbSupersede(Value),
    KbWithdraw(Value),
    Decide(Value),
    TaskUpsert(Value),
    TaskTransition(Value),
    TaskClaim(Value),
    TaskList(Value),
    TaskShow(Value),
    TaskContext(Value),
    TaskBrief(Value),
    Batch(Value),
    Code(Value),
    SessionsList(Value),
    SessionsSearch(Value),
    SessionsRead(Value),
    SessionsIngest(Value),
    DocsIndex(Value),
    DocsSearch(Value),
    DocsRead(Value),
    DocsInboxWrite(Value),
    SkillsSearch(Value),
}

impl SkillOut {
    pub fn into_json(self) -> Value {
        match self {
            Self::Doctor(v)
            | Self::Status(v)
            | Self::Search(v)
            | Self::SpaceInfo(v)
            | Self::Sync(v)
            | Self::KbBrief(v)
            | Self::KbCheck(v)
            | Self::KbQuery(v)
            | Self::KbGet(v)
            | Self::KbReanchor(v)
            | Self::KbRef(v)
            | Self::KbRecord(v)
            | Self::KbSupersede(v)
            | Self::KbWithdraw(v)
            | Self::Decide(v)
            | Self::TaskUpsert(v)
            | Self::TaskTransition(v)
            | Self::TaskClaim(v)
            | Self::TaskList(v)
            | Self::TaskShow(v)
            | Self::TaskContext(v)
            | Self::TaskBrief(v)
            | Self::Batch(v)
            | Self::Code(v)
            | Self::SessionsList(v)
            | Self::SessionsSearch(v)
            | Self::SessionsRead(v)
            | Self::SessionsIngest(v)
            | Self::DocsIndex(v)
            | Self::DocsSearch(v)
            | Self::DocsRead(v)
            | Self::DocsInboxWrite(v)
            | Self::SkillsSearch(v) => v,
        }
    }

    pub fn as_json(&self) -> &Value {
        match self {
            Self::Doctor(v)
            | Self::Status(v)
            | Self::Search(v)
            | Self::SpaceInfo(v)
            | Self::Sync(v)
            | Self::KbBrief(v)
            | Self::KbCheck(v)
            | Self::KbQuery(v)
            | Self::KbGet(v)
            | Self::KbReanchor(v)
            | Self::KbRef(v)
            | Self::KbRecord(v)
            | Self::KbSupersede(v)
            | Self::KbWithdraw(v)
            | Self::Decide(v)
            | Self::TaskUpsert(v)
            | Self::TaskTransition(v)
            | Self::TaskClaim(v)
            | Self::TaskList(v)
            | Self::TaskShow(v)
            | Self::TaskContext(v)
            | Self::TaskBrief(v)
            | Self::Batch(v)
            | Self::Code(v)
            | Self::SessionsList(v)
            | Self::SessionsSearch(v)
            | Self::SessionsRead(v)
            | Self::SessionsIngest(v)
            | Self::DocsIndex(v)
            | Self::DocsSearch(v)
            | Self::DocsRead(v)
            | Self::DocsInboxWrite(v)
            | Self::SkillsSearch(v) => v,
        }
    }

    pub fn from_mcp_response(tool_name: &str, val: Value) -> Result<Self, CliError> {
        match tool_name {
            "fc_doctor" => Ok(Self::Doctor(val)),
            "fc_status" => Ok(Self::Status(val)),
            "fc_search" => Ok(Self::Search(val)),
            "fc_space_info" => Ok(Self::SpaceInfo(val)),
            "fc_sync" => Ok(Self::Sync(val)),
            "fc_kb_brief" => Ok(Self::KbBrief(val)),
            "fc_kb_check" => Ok(Self::KbCheck(val)),
            "fc_kb_query" => Ok(Self::KbQuery(val)),
            "fc_kb_get" => Ok(Self::KbGet(val)),
            "fc_kb_reanchor" => Ok(Self::KbReanchor(val)),
            "fc_kb_ref" => Ok(Self::KbRef(val)),
            "fc_kb_record" => Ok(Self::KbRecord(val)),
            "fc_kb_supersede" => Ok(Self::KbSupersede(val)),
            "fc_kb_withdraw" => Ok(Self::KbWithdraw(val)),
            "fc_decide" => Ok(Self::Decide(val)),
            "fc_task_upsert" => Ok(Self::TaskUpsert(val)),
            "fc_task_transition" => Ok(Self::TaskTransition(val)),
            "fc_task_claim" => Ok(Self::TaskClaim(val)),
            "fc_task_list" => Ok(Self::TaskList(val)),
            "fc_task_show" => Ok(Self::TaskShow(val)),
            "fc_task_context" => Ok(Self::TaskContext(val)),
            "fc_task_brief" => Ok(Self::TaskBrief(val)),
            "fc_batch" => Ok(Self::Batch(val)),
            "fc_code" => Ok(Self::Code(val)),
            "fc_sessions_list" => Ok(Self::SessionsList(val)),
            "fc_sessions_search" => Ok(Self::SessionsSearch(val)),
            "fc_sessions_read" => Ok(Self::SessionsRead(val)),
            "fc_sessions_ingest" => Ok(Self::SessionsIngest(val)),
            "fc_docs_index" => Ok(Self::DocsIndex(val)),
            "fc_docs_search" => Ok(Self::DocsSearch(val)),
            "fc_docs_read" => Ok(Self::DocsRead(val)),
            "fc_docs_inbox_write" => Ok(Self::DocsInboxWrite(val)),
            "fc_skills_search" => Ok(Self::SkillsSearch(val)),
            other => Err(CliError::Usage(format!(
                "cannot decode SkillOut for unknown tool '{other}'"
            ))),
        }
    }

    pub fn render_human(&self) -> String {
        match self {
            Self::Doctor(doc) => render_doctor_human_str(doc),
            Self::Status(val) => render_status_human_str(val),
            Self::Search(val)
            | Self::SpaceInfo(val)
            | Self::Sync(val)
            | Self::KbCheck(val)
            | Self::DocsIndex(val) => format!("{}\n", pretty_json(val)),
            Self::KbBrief(val) => val["brief"]
                .as_str()
                .or_else(|| val["subagent_brief"].as_str())
                .map_or_else(|| pretty_json(val), ToString::to_string),
            Self::KbQuery(val) => {
                if let Some(content) = val.get("content").and_then(Value::as_str) {
                    return format!("{content}\n");
                }
                let Some(hits) = val.get("results").and_then(Value::as_array) else {
                    return format!("{}\n", pretty_json(val));
                };
                if hits.is_empty() {
                    return "No matching entries.\n".to_string();
                }
                let mut out = String::new();
                for h in hits {
                    let kind = h["entry"]["kind"].as_str().unwrap_or("fact");
                    let id = h["entry"]["id"].as_str().unwrap_or("");
                    let score = h["score"].as_f64().unwrap_or(0.0);
                    let title = h["entry"]["title"].as_str().unwrap_or("");
                    let body = h["entry"]["body"].as_str().unwrap_or("");
                    out.push_str(&format!(
                        "- [{kind}:{id}] (score={score:.3}) {title}\n  {body}\n"
                    ));
                }
                out
            }
            Self::KbGet(val) => {
                let Some(entries) = val.get("entries").and_then(Value::as_array) else {
                    return format!("{}\n", pretty_json(val));
                };
                let missing: Vec<&str> = val
                    .get("missing_ids")
                    .and_then(Value::as_array)
                    .map_or_default(|a| a.iter().filter_map(Value::as_str).collect());
                if entries.is_empty() {
                    if !missing.is_empty() {
                        return format!("No entries found (missing: {}).\n", missing.join(", "));
                    }
                    return "No entries found.\n".to_string();
                }
                let mut out = String::new();
                for e in entries {
                    let kind = e["kind"].as_str().unwrap_or("fact");
                    let id = e["id"].as_str().unwrap_or("");
                    let auth = e["authority"].as_str().unwrap_or("");
                    let status = e["status"].as_str().unwrap_or("active");
                    let title = e["title"].as_str().unwrap_or("");
                    let body = e["body"].as_str().unwrap_or("");
                    out.push_str(&format!(
                        "- [{kind}:{id}] ({auth}, {status}) {title}\n  {body}\n"
                    ));
                }
                if !missing.is_empty() {
                    out.push_str(&format!("Missing IDs: {}\n", missing.join(", ")));
                }
                out
            }
            Self::KbReanchor(val) => {
                let id = val["entry"]["id"].as_str().unwrap_or("");
                let title = val["entry"]["title"].as_str().unwrap_or("");
                let count = val["entry"]["anchors"].as_array().map_or(0, Vec::len);
                append_projection_warning(
                    format!("Reanchored {id} ({title}) with {count} anchor(s)\n"),
                    val,
                )
            }
            Self::KbRef(val) => {
                if let Some(content) = val.get("content").and_then(Value::as_str) {
                    format!("{content}\n")
                } else {
                    format!("{}\n", pretty_json(val))
                }
            }
            Self::KbRecord(val) => {
                let kind = val["entry"]["kind"].as_str().unwrap_or("fact");
                let id = val["entry"]["id"].as_str().unwrap_or("");
                let title = val["entry"]["title"].as_str().unwrap_or("");
                let mut out = format!("Recorded [{kind}] {id} — {title}\n");
                if let Some(note) = val.get("note").and_then(Value::as_str) {
                    out.push_str(&format!("Note: {note}\n"));
                }
                append_projection_warning(out, val)
            }
            Self::KbSupersede(val) => {
                let old_id = val["superseded_id"].as_str().unwrap_or("");
                let new_id = val["entry"]["id"].as_str().unwrap_or("");
                let title = val["entry"]["title"].as_str().unwrap_or("");
                append_projection_warning(
                    format!("Superseded {old_id} -> {new_id} ({title})\n"),
                    val,
                )
            }
            Self::KbWithdraw(val) => {
                let id = val["entry"]["id"].as_str().unwrap_or("");
                append_projection_warning(format!("Withdrew {id}\n"), val)
            }
            Self::Decide(val) => {
                if let Some(decisions) = val.get("decisions").and_then(Value::as_array) {
                    if decisions.is_empty() {
                        return "No decisions found.\n".to_string();
                    }
                    let mut out = String::new();
                    for d in decisions {
                        let open = d["open_decision"].as_bool().unwrap_or(false);
                        let state = if open { "OPEN" } else { "ANSWERED" };
                        let id = d["id"].as_str().unwrap_or("");
                        let title = d["title"].as_str().unwrap_or("");
                        out.push_str(&format!("- [{state}] {id} — {title}\n"));
                    }
                    return out;
                }
                if let Some(dec) = val.get("decision") {
                    let id = dec["id"].as_str().unwrap_or("");
                    let title = dec["title"].as_str().unwrap_or("");
                    let open = dec["open_decision"].as_bool().unwrap_or(false);
                    let base = if open {
                        format!("Opened decision {id} — {title}\n")
                    } else {
                        format!("Answered decision {id} — {title}\n")
                    };
                    return append_projection_warning(base, val);
                }
                format!("{}\n", pretty_json(val))
            }
            Self::TaskUpsert(val) => {
                let st = val["task"]["status"].as_str().unwrap_or("open");
                let id = val["task"]["id"].as_str().unwrap_or("");
                let title = val["task"]["title"].as_str().unwrap_or("");
                append_projection_warning(format!("Task [{st}] {id} — {title}\n"), val)
            }
            Self::TaskTransition(val) => {
                let task = &val["task"];
                if !task.is_object() {
                    return format!("{}\n", pretty_json(val));
                }
                let id = task["id"].as_str().unwrap_or("");
                let title = task["title"].as_str().unwrap_or("");
                let st = task["status"].as_str().unwrap_or("");
                let base = match st {
                    "in_progress" => format!("Started task {id} — {title}\n"),
                    "blocked" => {
                        let wo = task["waiting_on"].as_str();
                        format!("Blocked task {id} — waiting on {wo:?}\n")
                    }
                    "done" => format!("Completed task {id} — {title}\n"),
                    "canceled" => format!("Canceled task {id}\n"),
                    _ => format!("Rechecked task {id} — status is now {st}\n"),
                };
                append_projection_warning(base, val)
            }
            Self::TaskClaim(val) => {
                let id = val["task"]["id"].as_str().unwrap_or("");
                let claims: Vec<&str> = val["task"]["soft_claim_paths"]
                    .as_array()
                    .map_or_default(|arr| arr.iter().filter_map(Value::as_str).collect());
                append_projection_warning(format!("Claimed {claims:?} on task {id}\n"), val)
            }
            Self::TaskList(val) => {
                let Some(tasks) = val["tasks"].as_array() else {
                    return "No tasks found.\n".to_string();
                };
                if tasks.is_empty() {
                    return "No tasks found.\n".to_string();
                }
                let mut out = String::new();
                for t in tasks {
                    let st = t["status"].as_str().unwrap_or("open");
                    let id = t["id"].as_str().unwrap_or("");
                    let title = t["title"].as_str().unwrap_or("");
                    out.push_str(&format!("- [{st}] {id} — {title}\n"));
                }
                out
            }
            Self::TaskShow(val) => {
                let t = &val["task"];
                format!(
                    "Task: {} [{}]\nTitle: {}\nSpec: {}\nDone when: {}\n",
                    t["id"].as_str().unwrap_or(""),
                    t["status"].as_str().unwrap_or(""),
                    t["title"].as_str().unwrap_or(""),
                    t["spec"].as_str().unwrap_or(""),
                    t["done_when"].as_str().unwrap_or(""),
                )
            }
            Self::TaskContext(val) | Self::Batch(val) | Self::Code(val) => {
                format!("{}\n", pretty_json(val))
            }
            Self::TaskBrief(val) => {
                if let Some(md) = val
                    .get("subagent_brief")
                    .or_else(|| val.get("brief"))
                    .and_then(Value::as_str)
                {
                    format!("{md}\n")
                } else {
                    format!("{}\n", pretty_json(val))
                }
            }
            Self::SessionsList(val) => {
                let Some(list) = val["sessions"].as_array() else {
                    return "No archived sessions found.\n".to_string();
                };
                if list.is_empty() {
                    return "No archived sessions found.\n".to_string();
                }
                let mut out = String::new();
                for m in list {
                    out.push_str(&format!(
                        "- {} ({}, {} turns, updated {})\n",
                        m["session_id"].as_str().unwrap_or(""),
                        m["harness"].as_str().unwrap_or(""),
                        m["turn_count"].as_u64().unwrap_or(0),
                        m["updated_at"].as_str().unwrap_or(""),
                    ));
                }
                out
            }
            Self::SessionsSearch(val) => {
                if val["episodes_only"].as_bool().unwrap_or(false) {
                    let Some(eps) = val["episodes"].as_array() else {
                        return "No matching session episodes.\n".to_string();
                    };
                    if eps.is_empty() {
                        return "No matching session episodes.\n".to_string();
                    }
                    let mut out = String::new();
                    for ep in eps {
                        out.push_str(&format!(
                            "- [{}:{}] {}#t{} (resolved={}) {}\n",
                            ep["episode_id"].as_str().unwrap_or(""),
                            ep["kind"].as_str().unwrap_or(""),
                            ep["session_id"].as_str().unwrap_or(""),
                            ep["turn_index"].as_u64().unwrap_or(0),
                            ep["resolved"].as_bool().unwrap_or(false),
                            ep["summary"].as_str().unwrap_or(""),
                        ));
                    }
                    return out;
                }
                let Some(hits) = val["hits"].as_array() else {
                    return "No matching session turns.\n".to_string();
                };
                if hits.is_empty() {
                    return "No matching session turns.\n".to_string();
                }
                let mut out = String::new();
                for h in hits {
                    out.push_str(&format!(
                        "- {}:{} [{}] {}\n  {}\n",
                        h["session_id"].as_str().unwrap_or(""),
                        h["turn_index"].as_u64().unwrap_or(0),
                        h["role"].as_str().unwrap_or(""),
                        h["score"].as_f64().unwrap_or(0.0),
                        h["snippet"].as_str().unwrap_or(""),
                    ));
                }
                out
            }
            Self::SessionsRead(val) => {
                let sid = val["session_id"].as_str().unwrap_or("");
                let Some(turns) = val["turns"].as_array() else {
                    return format!("No turns found for session {sid}.\n");
                };
                if turns.is_empty() {
                    return format!("No turns found for session {sid}.\n");
                }
                let mut out = String::new();
                for t in turns {
                    out.push_str(&format!(
                        "[turn {} | {}]\n{}\n\n",
                        t["turn_index"].as_u64().unwrap_or(0),
                        t["role"].as_str().unwrap_or(""),
                        t["content"].as_str().unwrap_or(""),
                    ));
                }
                out
            }
            Self::SessionsIngest(val) => format!(
                "Archived session {} ({} turns)\n",
                val["session"]["session_id"].as_str().unwrap_or(""),
                val["session"]["turn_count"].as_u64().unwrap_or(0),
            ),
            Self::DocsSearch(out) => {
                let mut buf = String::new();
                if let Some(hits) = out["docs_hits"].as_array() {
                    buf.push_str(&format!("Document hits ({}):\n", hits.len()));
                    for h in hits {
                        buf.push_str(&format!(
                            "- [{}] {} (score {:.4})\n  {}\n",
                            h["rel_path"].as_str().unwrap_or(""),
                            h["heading_path"].as_str().unwrap_or(""),
                            h["score"].as_f64().unwrap_or(0.0),
                            h["excerpt"].as_str().unwrap_or("").replace('\n', " "),
                        ));
                    }
                }
                if let Some(mem) = out["memory_entries"].as_array()
                    && !mem.is_empty()
                {
                    buf.push_str(&format!("\nStructured L1 memory hits ({}):\n", mem.len()));
                    for m in mem {
                        buf.push_str(&format!(
                            "- [{}] {}\n",
                            m["entry"]["id"].as_str().unwrap_or(""),
                            m["entry"]["title"].as_str().unwrap_or(""),
                        ));
                    }
                }
                buf
            }
            Self::DocsRead(view) => format!(
                "# {} ({})\nTags: {} | Outgoing: {} | Backlinks: {}\n\n{}\n",
                view["title"].as_str().unwrap_or(""),
                view["rel_path"].as_str().unwrap_or(""),
                view["tags"],
                view["outgoing_links"],
                view["backlinks"],
                view["content"].as_str().unwrap_or(""),
            ),
            Self::DocsInboxWrite(out) => format!(
                "Wrote {} ({} bytes, {}).\n",
                out["rel_path"].as_str().unwrap_or(""),
                out["bytes_written"].as_u64().unwrap_or(0),
                out["mode"].as_str().unwrap_or("created"),
            ),
            Self::SkillsSearch(val) => {
                let Some(skills) = val.get("skills").and_then(Value::as_array) else {
                    return format!("{}\n", pretty_json(val));
                };
                if skills.is_empty() {
                    return "No matching skills found.\n".to_string();
                }
                let mut out = String::new();
                for s in skills {
                    let name = s["name"].as_str().unwrap_or("");
                    let source = s["source"].as_str().unwrap_or("user_catalog");
                    let score = s["score"].as_f64().unwrap_or(0.0);
                    let desc = s["description"].as_str().unwrap_or("");
                    let path = s["path"].as_str().unwrap_or("");
                    out.push_str(&format!(
                        "- [{source}] {name} (score={score:.3}) — {desc}\n  {path}\n"
                    ));
                }
                out
            }
        }
    }
}

fn pretty_json(val: &Value) -> String {
    serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
}

fn append_projection_warning(mut out: String, val: &Value) -> String {
    if let Some(warn) = val.get("projection_warning").and_then(Value::as_str)
        && !warn.trim().is_empty()
    {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("Warning (projection): {warn}\n"));
    }
    out
}

fn render_doctor_human_str(doc: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "fireclick v{}\n",
        doc["version"].as_str().unwrap_or("0.1.0")
    ));
    out.push_str(&format!(
        "Workspace: {} (project_id: {})\n",
        doc["workspace"]["root"].as_str().unwrap_or("."),
        doc["workspace"]["project_id"].as_str().unwrap_or("unknown")
    ));
    if let Some(b) = doc.get("backend") {
        out.push_str(&format!(
            "Backend: {} ({})\n",
            b["mode"].as_str().unwrap_or("local"),
            b["target"].as_str().unwrap_or("local")
        ));
    }
    out.push_str(&format!("Layers: {}\n", doc["layers"]));
    out.push_str(&format!(
        "Projection: {} (dir: {})\n",
        doc["projection"]["format"].as_str().unwrap_or("none"),
        doc["projection"]["dir"].as_str().unwrap_or(".fireclick")
    ));
    out.push_str(&format!(
        "macOS FoundationModels: {}\n",
        doc["macos_foundation_models"]["available"]
    ));
    out.push_str(&format!(
        "Local Candle bge-small-en-v1.5 cached: {} ({})\n",
        doc["local_embedder"]["available"],
        doc["local_embedder"]["cache_dir"].as_str().unwrap_or("")
    ));
    out.push_str(&format!(
        "Local Candle bge-reranker-base cached: {} ({})\n",
        doc["local_reranker"]["available"],
        doc["local_reranker"]["cache_dir"].as_str().unwrap_or("")
    ));
    out.push_str(&format!(
        "Decision Engine: provider={}, model={}, mode={}\n",
        doc["decision_engine"]["configured_provider"]
            .as_str()
            .unwrap_or("auto"),
        doc["decision_engine"]["configured_model"]
            .as_str()
            .unwrap_or(""),
        doc["decision_engine"]["mode"].as_str().unwrap_or("auto")
    ));
    out.push_str(&format!(
        "Counts: {} active entries, {} tasks, {} archived sessions ({} turns)\n",
        doc["counts"]["active_entries"],
        doc["counts"]["tasks"],
        doc["counts"]["archived_sessions"],
        doc["counts"]["archived_turns"]
    ));
    if let Some(sk) = doc.get("skills") {
        out.push_str(&format!(
            "Skills catalog: {} indexed ({} embedded, {} missing, auto_inject={}, healthy={})\n",
            sk["indexed_count"],
            sk["embedded_count"],
            sk["stale_or_missing_embeddings"],
            sk["auto_inject"],
            sk["healthy"],
        ));
    }
    if let Some(ih) = doc.get("install_health")
        && let Ok(parsed) = serde_json::from_value::<crate::update::HostInstallHealth>(ih.clone())
    {
        out.push_str(&crate::update::render_install_health_human(&parsed));
    }
    if let Some(ft) = doc.get("friction_telemetry") {
        let corr = ft["user_corrections"].as_array().map_or(0, Vec::len);
        let gate = ft["guardrail_and_gate_bounces"]
            .as_array()
            .map_or(0, Vec::len);
        let eps = ft["unresolved_failure_episodes"]
            .as_array()
            .map_or(0, Vec::len);
        let stalled = ft["stalled_tasks_over_24h"].as_array().map_or(0, Vec::len);
        out.push_str(&format!(
            "Field Friction Telemetry: {corr} user corrections, {gate} guardrail/gate bounces, {eps} unresolved failure episodes, {stalled} stalled >24h tasks\n"
        ));
        if let Some(stubs) = ft["suggested_eval_stubs"].as_array() {
            for st in stubs {
                out.push_str(&format!(
                    "  -> Candidate eval stub [{}]: {}\n",
                    st["slug"].as_str().unwrap_or(""),
                    st["rationale"].as_str().unwrap_or("")
                ));
            }
        }
    }
    out
}

fn render_status_human_str(val: &Value) -> String {
    if val.get("project_id").is_none() {
        return format!("{}\n", pretty_json(val));
    }
    let mut out = String::new();
    out.push_str(&format!(
        "Project: {}\n",
        val["project_id"].as_str().unwrap_or("")
    ));

    if let Some(arr) = val["needs_you"].as_array().filter(|a| !a.is_empty()) {
        out.push_str("\nNeeds you:\n");
        for d in arr {
            out.push_str(&format!(
                "- [{}] {}\n",
                d["id"].as_str().unwrap_or(""),
                d["title"].as_str().unwrap_or("")
            ));
        }
    }

    let stale_tasks = val["stale"].as_array();
    let drifted_arr = val["drifted_entries"].as_array();
    if stale_tasks.is_some_and(|a| !a.is_empty()) || drifted_arr.is_some_and(|a| !a.is_empty()) {
        out.push_str("\nStale:\n");
        if let Some(st) = stale_tasks {
            for t in st {
                out.push_str(&format!(
                    "- [task:{}] {}\n",
                    t["id"].as_str().unwrap_or(""),
                    t["title"].as_str().unwrap_or("")
                ));
            }
        }
        if let Some(dr) = drifted_arr {
            for e in dr {
                out.push_str(&format!(
                    "- [entry:{}] {}\n",
                    e["id"].as_str().unwrap_or(""),
                    e["title"].as_str().unwrap_or("")
                ));
            }
        }
    }

    if let Some(arr) = val["in_progress"].as_array().filter(|a| !a.is_empty()) {
        out.push_str("\nIn progress:\n");
        for t in arr {
            out.push_str(&format!(
                "- [{}] {}\n",
                t["id"].as_str().unwrap_or(""),
                t["title"].as_str().unwrap_or("")
            ));
        }
    }

    if let Some(arr) = val["ready"].as_array().filter(|a| !a.is_empty()) {
        out.push_str("\nReady:\n");
        for t in arr {
            out.push_str(&format!(
                "- [{}] {}\n",
                t["id"].as_str().unwrap_or(""),
                t["title"].as_str().unwrap_or("")
            ));
        }
    }

    if let Some(arr) = val["blocked"].as_array().filter(|a| !a.is_empty()) {
        out.push_str("\nBlocked:\n");
        for t in arr {
            out.push_str(&format!(
                "- [{}] {}\n",
                t["id"].as_str().unwrap_or(""),
                t["title"].as_str().unwrap_or("")
            ));
        }
    }

    if val["knowledge_only"].as_bool() == Some(true) {
        out.push_str(&format!(
            "\nActive entries: {} (facts={}, decisions={}, rules={}) | Archived sessions: {} ({} turns) | Docs: {}\n",
            val["active_entries_count"].as_u64().unwrap_or(0),
            val["entries_by_kind"]["fact"].as_u64().unwrap_or(0),
            val["entries_by_kind"]["decision"].as_u64().unwrap_or(0),
            val["entries_by_kind"]["rule"].as_u64().unwrap_or(0),
            val["archived_sessions"].as_u64().unwrap_or(0),
            val["archived_turns"].as_u64().unwrap_or(0),
            if val["docs_enabled"].as_bool() == Some(true) {
                "enabled"
            } else {
                "disabled"
            },
        ));
    } else {
        out.push_str(&format!(
            "\nCompleted tasks: {}\n",
            val["done_count"].as_u64().unwrap_or(0)
        ));
    }
    out
}

fn insert_opt_str(map: &mut Map<String, Value>, key: &str, val: Option<&str>) {
    if let Some(s) = val {
        map.insert(key.to_string(), Value::String(s.to_string()));
    }
}

fn str_arg(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn str_arg_keep_empty(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    None
}

fn bool_arg(args: &Value, keys: &[&str]) -> Option<bool> {
    for k in keys {
        if let Some(v) = args.get(*k) {
            if let Some(b) = v.as_bool() {
                return Some(b);
            }
            if let Some(s) = v.as_str() {
                match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => return Some(true),
                    "false" | "0" | "no" => return Some(false),
                    _ => {}
                }
            }
        }
    }
    None
}

fn usize_arg(args: &Value, keys: &[&str]) -> Option<usize> {
    for k in keys {
        if let Some(v) = args.get(*k) {
            if let Some(n) = v.as_u64() {
                return usize::try_from(n).ok();
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<usize>()
            {
                return Some(n);
            }
        }
    }
    None
}

fn str_array_arg(args: &Value, keys: &[&str]) -> Vec<String> {
    for k in keys {
        if let Some(v) = args.get(*k) {
            if let Some(arr) = v.as_array() {
                return arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
            }
            if let Some(s) = v.as_str() {
                return s
                    .split(',')
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(ToString::to_string)
                    .collect();
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_portable_skill_op_roundtrips_through_mcp_wire_representation() {
        let samples = vec![
            SkillOp::Doctor {
                friction: true,
                limit: 7,
                prune_empty: true,
                dry_run: true,
            },
            SkillOp::Status {
                stream: Some("billing-v2".into()),
                orient: true,
                task_id: None,
                mode: None,
                scan_dir: None,
                stall_hours: Some(24),
                live: false,
                all: false,
                fix: false,
                session_id: Some("sess-1".into()),
                remotes: vec!["https://hub.example.com/mcp".into()],
            },
            SkillOp::Search {
                payload: json!({ "target": "kb", "query": "proration" }),
            },
            SkillOp::SpaceInfo,
            SkillOp::Sync { pull_models: false },
            SkillOp::KbBrief {
                query: "proration".into(),
                files: vec!["src/money.ts".into()],
                role: Some("worker".into()),
                task_id: Some("task-1".into()),
                lens: None,
                max_tokens: 900,
                stream: None,
                holder: None,
                audience: Some("coding".into()),
            },
            SkillOp::KbCheck { fix: true },
            SkillOp::KbQuery {
                query: "BigInt".into(),
                mode: None,
                anchor: None,
                kind: Some("rule".into()),
                scope: Some("all".into()),
                project: Some("cosmo".into()),
                tags: vec!["currency".into()],
                files: vec![],
                limit: 10,
                include_drifted: false,
                rerank: Some(true),
            },
            SkillOp::KbGet {
                ids: vec!["rule-money".into(), "dec-1".into()],
            },
            SkillOp::KbReanchor {
                id: "rule-money".into(),
                anchors: vec!["file:src/money.ts".into()],
            },
            SkillOp::KbRef {
                spec: "empirical-analysis#false-zeros".into(),
                anchor: None,
            },
            SkillOp::KbRecord {
                id: Some("rule-money".into()),
                kind: "rule".into(),
                title: "Use BigInt".into(),
                body: "Integer cents only.".into(),
                authority: Some("agent_observed".into()),
                confidence: Some("verified".into()),
                rule_effect: Some("gate".into()),
                freeze_paths: false,
                release_when: Some("Migration complete".into()),
                source_quote: None,
                applies_to: vec!["action:prod_deploy".into()],
                always_include: false,
                scope: None,
                tags: vec!["money".into()],
                anchors: vec!["file:src/money.ts".into()],
                links: vec![],
            },
            SkillOp::KbSupersede {
                id: "rule-money".into(),
                new_id: None,
                title: "Use BigInt v2".into(),
                body: "Strict integer cents.".into(),
                kind: None,
                authority: None,
                rule_effect: Some("block".into()),
                freeze_paths: Some(true),
                release_when: None,
                source_quote: None,
                applies_to: vec![],
                always_include: Some(true),
                tags: vec!["money".into()],
                anchors: vec![],
            },
            SkillOp::KbWithdraw {
                id: "rule-old".into(),
            },
            SkillOp::Decide {
                action: "reject".into(),
                id: Some("dec-1".into()),
                title: Some("Skip float fallback".into()),
                body: Some("Floats lose precision.".into()),
                recommended: None,
                options: vec![],
                requires: vec![],
                pre_answer: None,
                uses: vec![],
                anchors: vec![],
                tags: vec![],
                answer: None,
                source_quote: None,
                authority: None,
                rejection_kind: Some("permanent".into()),
                retry_after_utc: None,
                open_only: false,
            },
            SkillOp::TaskUpsert {
                id: Some("task-1".into()),
                title: Some("Implement proration".into()),
                body: Some("Exact half-up BigInt".into()),
                done_when: Some("npm test passes".into()),
                owner: Some("director".into()),
                kind: Some("build".into()),
                stream: Some("billing-v2".into()),
                not_before_utc: None,
                requires: vec![],
                uses: vec!["rule-money".into()],
                claim_paths: vec!["src/money.ts".into()],
                replace_links: false,
                source_quote: None,
            },
            SkillOp::TaskTransition {
                id: "task-1".into(),
                status: "finish".into(),
                owner: Some("director".into()),
                stream: Some("billing-v2".into()),
                orient: false,
                waiting_on: None,
                recheck_note: None,
                verified_by: Some("npm test 8/8 pass".into()),
                next_id: None,
                chain_next_ready: Some(true),
                show: vec!["src/money.ts".into()],
                reason: None,
                force: false,
                claim_paths: vec![],
                session_id: Some("s1".into()),
                lease_ttl_secs: Some(1800),
            },
            SkillOp::TaskClaim {
                id: "task-1".into(),
                owner: Some("director".into()),
                claim_paths: vec!["src/**".into()],
                session_id: Some("s1".into()),
                lease_ttl_secs: Some(900),
            },
            SkillOp::TaskList {
                status: Some("open".into()),
            },
            SkillOp::TaskShow {
                id: "task-1".into(),
            },
            SkillOp::TaskContext {
                id: "task-1".into(),
            },
            SkillOp::TaskBrief {
                id: "all_ready".into(),
                stream: Some("billing-v2".into()),
                holder: Some("parent".into()),
                lens: None,
            },
            SkillOp::Batch {
                payload: json!({ "entries": [] }),
            },
            SkillOp::Code {
                code: "return fc.status();".into(),
            },
            SkillOp::SessionsList {
                harness: Some("claude".into()),
                since: None,
                until: None,
                limit: 15,
                access_scope: Some("same_project".into()),
                caller_session_id: None,
            },
            SkillOp::SessionsSearch {
                query: "COBALT".into(),
                episodes_only: false,
                unresolved_only: false,
                kind: None,
                harness: Some("claude".into()),
                sort_by: Some("newest".into()),
                limit: 10,
                access_scope: Some("same_project".into()),
                caller_session_id: None,
            },
            SkillOp::SessionsRead {
                session_id: "sess-1".into(),
                from_seq: 0,
                to_seq: Some(25),
                access_scope: Some("same_project".into()),
                caller_session_id: None,
            },
            SkillOp::SessionsIngest {
                session_id: "sess-99".into(),
                harness: "claude".into(),
                title: Some("Audit".into()),
                turns: vec![TurnInput {
                    role: "user".into(),
                    content: "Hello".into(),
                    tool_name: None,
                    file_paths: vec![],
                    signal_class: "prompt".into(),
                    timestamp: None,
                }],
                from_turn: Some(0),
                delivery_id: Some("deliv-1".into()),
            },
            SkillOp::DocsIndex {
                pull_models: false,
                sync_projection: true,
            },
            SkillOp::DocsSearch {
                query: "sourdough".into(),
                folder: Some("recipes".into()),
                tags: vec!["bread".into()],
                limit: 5,
                include_memories: true,
            },
            SkillOp::DocsRead {
                path: "recipes/sourdough.md".into(),
                heading: Some("Bulk Fermentation".into()),
                max_chars: Some(4000),
            },
            SkillOp::DocsInboxWrite {
                title: "weekly-bake".into(),
                content: "# Weekly Bake\n".into(),
                append: false,
            },
            SkillOp::SkillsSearch {
                query: "svelte runes".into(),
                limit: 8,
            },
        ];

        assert_eq!(samples.len(), 33);
        for op in samples {
            let (tool_name, args) = op.to_mcp_call();
            let decoded = SkillOp::from_mcp_call(&tool_name, &args).expect("valid parse");
            assert_eq!(
                decoded.as_ref(),
                Some(&op),
                "Roundtrip mismatch for tool {tool_name} with args {args}"
            );
        }

        // Empty-string `release_when: ""` on `fc_kb_supersede` MUST survive MCP round-trip (so
        // callers can explicitly clear release criteria), and legacy wire JSON omitting
        // `applies_to`/`freeze_paths`/`release_when` MUST deserialize cleanly.
        let clear_op = SkillOp::from_mcp_call(
            "fc_kb_supersede",
            &json!({ "id": "g1", "title": "T", "body": "B", "release_when": "" }),
        )
        .expect("valid parse");
        assert!(matches!(
            clear_op,
            Some(SkillOp::KbSupersede {
                release_when: Some(ref s),
                ..
            }) if s.is_empty()
        ));
        let legacy_wire: SkillOp = serde_json::from_value(json!({
            "op": "kb_supersede",
            "id": "k1",
            "new_id": null,
            "title": "T",
            "body": "B",
            "kind": null,
            "authority": null,
            "rule_effect": null,
            "source_quote": null,
            "always_include": null,
            "tags": [],
            "anchors": []
        }))
        .expect("legacy KbSupersede wire JSON without applies_to/freeze_paths/release_when must deserialize");
        assert!(matches!(
            legacy_wire,
            SkillOp::KbSupersede {
                freeze_paths: None,
                release_when: None,
                ref applies_to,
                ..
            } if applies_to.is_empty()
        ));
    }
}
