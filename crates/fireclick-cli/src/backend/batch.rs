use fc_core::{Entry, Layer, Link, LinkRelation, TargetKind};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ops::{CallerOrigin, SkillOp};
use crate::runtime::{AppRuntime, CliError, TaskUpsertParams};

use super::ExecutionContext;
use super::decisions::apply_decision_from_json_with_ctx;
use super::local_ops::execute_local_op;

const ALLOWED_BATCH_KEYS: &[&str] = &[
    "cwd",
    "raw",
    "session_id",
    "sessionId",
    "stream",
    "orient",
    "include_orient",
    "entry",
    "entries",
    "supersede",
    "supersedes",
    "reanchor",
    "reanchors",
    "decision",
    "decisions",
    "task",
    "tasks",
    "transition",
    "transitions",
    "validation",
    "validations",
    "withdraw_id",
    "withdrawId",
    "withdraw_ids",
    "withdrawIds",
    "docs_inbox",
    "secretary_answer",
    "begin_ready",
    "beginReady",
    "begin_all_ready",
    "beginAllReady",
    "finish_id",
    "finishId",
    "verified_by",
    "verifiedBy",
    "show",
    "holder",
    "owner",
    "role",
];

/// Transactional batch executor wrapping all SQLite mutations in one named SQLite `SAVEPOINT`
/// (rolling back cleanly on any error) and deferring projection export until after commit.
pub fn execute_batch_op(
    runtime: &mut AppRuntime,
    ctx: &ExecutionContext,
    args: &Value,
) -> Result<Value, CliError> {
    let Some(args_obj) = args.as_object() else {
        return Err(CliError::Usage(
            "[fc_batch] payload must be a JSON object".into(),
        ));
    };
    let mut unknown_keys: Vec<&str> = args_obj
        .keys()
        .map(String::as_str)
        .filter(|k| !ALLOWED_BATCH_KEYS.contains(k))
        .collect();
    if !unknown_keys.is_empty() {
        unknown_keys.sort_unstable();
        return Err(CliError::Usage(format!(
            "[fc_batch] Unknown top-level key(s): [{}]. Valid `fc_batch` keys: cwd, stream, orient, entry/entries, supersede/supersedes, reanchor/reanchors, decision/decisions, task/tasks, transition/transitions, validation/validations, withdraw_id/withdraw_ids, docs_inbox, secretary_answer, begin_ready/begin_all_ready, finish_id, verified_by, show, holder, owner, role.",
            unknown_keys.join(", ")
        )));
    }

    let batch_ctx = match str_arg(args, &["session_id", "sessionId"]) {
        Some(sid) => ctx.with_session_id(Some(sid)),
        None => ctx.clone(),
    };
    let ctx = &batch_ctx;

    let knowledge_on =
        !ctx.enforce_layer_gates || runtime.config.layers.contains(&Layer::Knowledge);
    let tasks_on = !ctx.enforce_layer_gates || runtime.config.layers.contains(&Layer::Tasks);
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
    if let Some(single) = args.get("entry")
        && single.is_object()
    {
        entries_vec.push(single.clone());
    }
    let mut supersedes_vec: Vec<Value> = args
        .get("supersedes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(single) = args.get("supersede")
        && single.is_object()
    {
        supersedes_vec.push(single.clone());
    }
    let mut reanchors_vec: Vec<Value> = args
        .get("reanchors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(single) = args.get("reanchor")
        && single.is_object()
    {
        reanchors_vec.push(single.clone());
    }
    let mut decisions_vec: Vec<Value> = args
        .get("decisions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(single) = args.get("decision")
        && single.is_object()
    {
        decisions_vec.push(single.clone());
    }
    let mut tasks_vec: Vec<Value> = args
        .get("tasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(single) = args.get("task")
        && single.is_object()
    {
        tasks_vec.push(single.clone());
    }
    let mut transitions_vec: Vec<Value> = args
        .get("transitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(single) = args.get("transition")
        && single.is_object()
    {
        transitions_vec.push(single.clone());
    }
    if let Some(fid) = str_arg(args, &["finish_id", "finishId"]) {
        let mut finish_tr = serde_json::Map::new();
        finish_tr.insert("id".to_string(), Value::String(fid));
        finish_tr.insert("status".to_string(), Value::String("finish".to_string()));
        if let Some(vb) = str_arg(args, &["verified_by", "verifiedBy"]) {
            finish_tr.insert("verified_by".to_string(), Value::String(vb));
        }
        if let Some(ow) = str_arg(args, &["owner"]) {
            finish_tr.insert("owner".to_string(), Value::String(ow));
        }
        let show_items = str_array_arg(args, &["show"]);
        if !show_items.is_empty() {
            finish_tr.insert("show".to_string(), json!(show_items));
        }
        transitions_vec.push(Value::Object(finish_tr));
    }
    let mut validations_vec: Vec<Value> = args
        .get("validations")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(single_val) = args.get("validation")
        && single_val.is_object()
    {
        validations_vec.push(single_val.clone());
    }
    let mut withdraw_ids_vec: Vec<String> = str_array_arg(args, &["withdraw_ids", "withdrawIds"]);
    if let Some(single_wid) = str_arg(args, &["withdraw_id", "withdrawId"])
        && !withdraw_ids_vec.contains(&single_wid)
    {
        withdraw_ids_vec.push(single_wid);
    }
    let docs_inbox = args.get("docs_inbox").filter(|v| v.is_object()).cloned();
    let secretary_answer = args
        .get("secretary_answer")
        .and_then(Value::as_object)
        .cloned();

    let begin_all = bool_arg(args, &["begin_all_ready", "beginAllReady"]).unwrap_or(false)
        || str_arg(args, &["begin_ready", "beginReady"])
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "all" | "all_ready"));
    let begin_one = bool_arg(args, &["begin_ready", "beginReady"]).unwrap_or(false);

    let has_any_op = !entries_vec.is_empty()
        || !supersedes_vec.is_empty()
        || !reanchors_vec.is_empty()
        || !decisions_vec.is_empty()
        || !tasks_vec.is_empty()
        || !transitions_vec.is_empty()
        || !validations_vec.is_empty()
        || !withdraw_ids_vec.is_empty()
        || docs_inbox.is_some()
        || secretary_answer.is_some()
        || begin_all
        || begin_one
        || batch_orient;
    if !has_any_op {
        return Err(CliError::Usage(
            "[fc_batch] Empty no-op batch: supply at least one mutation (`entry`/`entries`, `supersede`/`supersedes`, `reanchor`/`reanchors`, `decision`/`decisions`, `task`/`tasks`, `transition`/`transitions`, `validation`/`validations`, `withdraw_id`/`withdraw_ids`, `docs_inbox`, `secretary_answer`) or `begin_ready: true` / `orient: true`. Use `fc_status` to read the frontier without mutating."
                .into(),
        ));
    }

    if !knowledge_on
        && (!entries_vec.is_empty()
            || !supersedes_vec.is_empty()
            || !reanchors_vec.is_empty()
            || !decisions_vec.is_empty()
            || !withdraw_ids_vec.is_empty()
            || docs_inbox.is_some())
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

    for item in &mut reanchors_vec {
        let resolved_id = str_arg(item, &["id", "entry_id", "entryId"]).map(|raw| {
            let r = resolve_batch_symbolic_ref(&raw, &ref_map);
            strip_link_prefix(&r).to_string()
        });
        if let Some(obj) = item.as_object_mut()
            && let Some(id_val) = resolved_id
        {
            obj.insert("id".to_string(), Value::String(id_val));
        }
    }

    // Preflight transactional & authorization boundary checks BEFORE starting a SQLite SAVEPOINT:
    // 1. Cross-project `secretary_answer` requires host-admin + human operator capability and
    //    cannot share a SQLite transaction with local workspace mutations or filesystem writes.
    let has_sqlite_batch_work = !entries_vec.is_empty()
        || !supersedes_vec.is_empty()
        || !reanchors_vec.is_empty()
        || !decisions_vec.is_empty()
        || !tasks_vec.is_empty()
        || !transitions_vec.is_empty()
        || !validations_vec.is_empty()
        || !withdraw_ids_vec.is_empty()
        || !extra_requires.is_empty()
        || begin_all
        || begin_one;
    if let Some(ref sec) = secretary_answer {
        if !knowledge_on {
            return Err(CliError::Usage("Layer 'knowledge' is disabled".into()));
        }
        if !ctx.allow_host_admin
            || ctx.single_workspace_only
            || ctx.caller != CallerOrigin::HumanOperator
        {
            return Err(CliError::Usage(
                "[fc_authz] Cross-project `secretary_answer` requires a local HumanOperator caller and is not permitted over server RPC or from automated agents"
                    .into(),
            ));
        }
        if has_sqlite_batch_work || docs_inbox.is_some() || runtime.in_transaction {
            return Err(CliError::Usage(
                "[fc_tx] Cannot combine cross-project `secretary_answer` with local mutations, `docs_inbox`, or an outer `fc_code` SAVEPOINT; invoke `secretary_answer` in its own call."
                    .into(),
            ));
        }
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
        let sec_out = crate::secretary::secretary_answer_decision(
            &runtime.home,
            project,
            decision_id,
            answer,
        )?;
        return Ok(json!({
            "recorded_entries": [],
            "superseded_entries": [],
            "decisions": [],
            "upserted_tasks": [],
            "recorded_validations": [],
            "transitioned_tasks": [],
            "notes": [],
            "secretary_answer": sec_out,
            "frontier": Value::Null,
        }));
    }

    // 2. Filesystem `docs_inbox` writes cannot participate in a SQLite SAVEPOINT rollback
    //    (reject combining `docs_inbox` with SQLite mutations or an outer `fc_code` SAVEPOINT).
    if let Some(ref inbox_val) = docs_inbox {
        if has_sqlite_batch_work || runtime.in_transaction {
            return Err(CliError::Usage(
                "[fc_tx] Cannot combine filesystem `docs_inbox` writes with SQLite mutations or an outer `fc_code` SAVEPOINT; invoke `docs_inbox` in its own standalone `fc_batch` call."
                    .into(),
            ));
        }
        let inbox_op = SkillOp::from_mcp_call("fc_docs_inbox_write", inbox_val)?
            .ok_or_else(|| CliError::Usage("invalid docs_inbox payload".into()))?;
        let out = execute_local_op(runtime, ctx, inbox_op)?.into_json();
        return Ok(json!({
            "recorded_entries": [],
            "superseded_entries": [],
            "decisions": [],
            "upserted_tasks": [],
            "recorded_validations": [],
            "transitioned_tasks": [],
            "notes": [],
            "docs_inbox": out,
            "frontier": Value::Null,
        }));
    }

    // 3. Parse EVERY batch item into typed `SkillOp` ONCE before preflight & transaction so
    //    store-target classification and execution can never disagree on field aliases.
    let mut parsed_entries: Vec<SkillOp> = Vec::with_capacity(entries_vec.len());
    for item in &entries_vec {
        let op = SkillOp::from_mcp_call("fc_kb_record", item)?
            .ok_or_else(|| CliError::Usage("invalid batch entry item".into()))?;
        parsed_entries.push(op);
    }
    let mut parsed_supersedes: Vec<SkillOp> = Vec::with_capacity(supersedes_vec.len());
    for item in &supersedes_vec {
        let op = SkillOp::from_mcp_call("fc_kb_supersede", item)?
            .ok_or_else(|| CliError::Usage("invalid batch supersede item".into()))?;
        parsed_supersedes.push(op);
    }
    let mut parsed_reanchors: Vec<SkillOp> = Vec::with_capacity(reanchors_vec.len());
    for item in &reanchors_vec {
        let op = SkillOp::from_mcp_call("fc_kb_reanchor", item)?
            .ok_or_else(|| CliError::Usage("invalid batch reanchor item".into()))?;
        parsed_reanchors.push(op);
    }
    let mut parsed_tasks: Vec<SkillOp> = Vec::with_capacity(tasks_vec.len());
    for item in &tasks_vec {
        let op = SkillOp::from_mcp_call("fc_task_upsert", item)?
            .ok_or_else(|| CliError::Usage("invalid batch task item".into()))?;
        parsed_tasks.push(op);
    }
    let mut parsed_transitions: Vec<SkillOp> = Vec::with_capacity(transitions_vec.len());
    for item in &transitions_vec {
        let op = SkillOp::from_mcp_call("fc_task_transition", item)?
            .ok_or_else(|| CliError::Usage("invalid batch transition item".into()))?;
        parsed_transitions.push(op);
    }

    // 4. Enforce single-SQLite-store atomicity on project workspaces directly over parsed ops.
    if !runtime.config.workspace.is_global_user() {
        let mut user_store_ops = 0usize;
        let mut project_store_ops = 0usize;
        let user_ro = runtime.open_user_store_read_only();

        for op in &parsed_entries {
            if let SkillOp::KbRecord { scope, .. } = op
                && runtime.parse_scope(scope.as_deref()).kind == fc_core::ScopeKind::User
            {
                user_store_ops += 1;
            } else {
                project_store_ops += 1;
            }
        }
        for op in &parsed_supersedes {
            let tid = if let SkillOp::KbSupersede { id, .. } = op {
                id.as_str()
            } else {
                ""
            };
            let in_local = !tid.is_empty() && runtime.store.get_entry(tid)?.is_some();
            let in_user = !ctx.single_workspace_only
                && !tid.is_empty()
                && !in_local
                && user_ro
                    .as_ref()
                    .and_then(|us| us.get_entry(tid).ok().flatten())
                    .is_some();
            if in_user {
                user_store_ops += 1;
            } else {
                project_store_ops += 1;
            }
        }
        for wid in &withdraw_ids_vec {
            let in_local = runtime.store.get_entry(wid)?.is_some();
            let in_user = !ctx.single_workspace_only
                && !in_local
                && user_ro
                    .as_ref()
                    .and_then(|us| us.get_entry(wid).ok().flatten())
                    .is_some();
            if in_user {
                user_store_ops += 1;
            } else {
                project_store_ops += 1;
            }
        }
        project_store_ops += parsed_reanchors.len()
            + decisions_vec.len()
            + parsed_tasks.len()
            + parsed_transitions.len()
            + validations_vec.len()
            + extra_requires.len()
            + usize::from(begin_all || begin_one);

        if user_store_ops > 0 && project_store_ops > 0 {
            return Err(CliError::Usage(
                "[fc_tx] Mixed-store atomic batch rejected: cannot mix global user-store mutations (`scope='user'` or global supersede/withdraw) with project-store mutations in one transactional `fc_batch`. Split global and project writes into separate calls."
                    .into(),
            ));
        }
        if user_store_ops > 1 || (user_store_ops > 0 && runtime.in_transaction) {
            return Err(CliError::Usage(
                "[fc_tx] Cannot combine multiple cross-connection global user-store mutations inside a single project `fc_batch` or outer `fc_code` SAVEPOINT; run one global mutation per call (or run directly in GlobalUser)."
                    .into(),
            ));
        }

        // Single standalone global user-store op from a project workspace: execute directly
        // outside `runtime.store`'s savepoint so `in_transaction` doesn't falsely block it.
        if user_store_ops == 1 && project_store_ops == 0 {
            let mut recorded_entries = Vec::new();
            let mut notes = Vec::new();
            let mut superseded_entries = Vec::new();
            let mut withdrawn_entry: Option<Value> = None;
            if let Some(op) = parsed_entries.into_iter().next() {
                let res = execute_local_op(runtime, ctx, op)?.into_json();
                if let Some(n) = res.get("note").and_then(Value::as_str) {
                    notes.push(n.to_string());
                }
                if let Some(ent_val) = res.get("entry")
                    && let Ok(ent) = serde_json::from_value::<Entry>(ent_val.clone())
                {
                    recorded_entries.push(ent);
                }
            } else if let Some(op) = parsed_supersedes.into_iter().next() {
                let res = execute_local_op(runtime, ctx, op)?.into_json();
                if let Some(n) = res.get("note").and_then(Value::as_str) {
                    notes.push(n.to_string());
                }
                superseded_entries.push(res);
            } else if let Some(wid) = withdraw_ids_vec.into_iter().next() {
                let res =
                    execute_local_op(runtime, ctx, SkillOp::KbWithdraw { id: wid })?.into_json();
                withdrawn_entry = Some(res);
            }
            let mut resp = json!({
                "recorded_entries": recorded_entries,
                "superseded_entries": superseded_entries,
                "reanchored_entries": [],
                "decisions": [],
                "upserted_tasks": [],
                "recorded_validations": [],
                "transitioned_tasks": [],
                "notes": notes,
                "frontier": Value::Null,
            });
            if let Some(w) = withdrawn_entry
                && let Some(obj) = resp.as_object_mut()
            {
                obj.insert("withdrawn".to_string(), w);
            }
            return Ok(resp);
        }
    }

    // Wrap all project-store mutations inside one named SQLite SAVEPOINT so partial failures roll back atomically.
    let savepoint = runtime.store.begin_named_savepoint()?;
    let prev_defer = runtime.defer_projection_sync;
    let prev_in_tx = runtime.in_transaction;
    runtime.defer_projection_sync = true;
    runtime.in_transaction = true;

    let tx_outcome: Result<Value, CliError> = (|| {
        let mut recorded_entries = Vec::new();
        let mut notes = Vec::new();
        let mut superseded_entries = Vec::new();
        let mut reanchored_entries = Vec::new();
        let mut decision_results = Vec::new();
        let mut upserted_tasks = Vec::new();
        let mut transitioned_tasks = Vec::new();
        let mut withdrawn_entries: Vec<Value> = Vec::new();

        for op in parsed_entries {
            let res = execute_local_op(runtime, ctx, op)?.into_json();
            if let Some(n) = res.get("note").and_then(Value::as_str) {
                notes.push(n.to_string());
            }
            if let Some(ent_val) = res.get("entry")
                && let Ok(ent) = serde_json::from_value::<Entry>(ent_val.clone())
            {
                recorded_entries.push(ent);
            }
        }

        for op in parsed_supersedes {
            let res = execute_local_op(runtime, ctx, op)?.into_json();
            if let Some(n) = res.get("note").and_then(Value::as_str) {
                notes.push(n.to_string());
            }
            superseded_entries.push(res);
        }

        for op in parsed_reanchors {
            let res = execute_local_op(runtime, ctx, op)?.into_json();
            reanchored_entries.push(res);
        }

        for wid in &withdraw_ids_vec {
            let res = execute_local_op(runtime, ctx, SkillOp::KbWithdraw { id: wid.clone() })?
                .into_json();
            withdrawn_entries.push(res);
        }

        for op in parsed_tasks {
            let res = execute_local_op(runtime, ctx, op)?.into_json();
            upserted_tasks.push(res);
        }

        for item in &decisions_vec {
            let res = apply_decision_from_json_with_ctx(runtime, item, ctx)?;
            decision_results.push(res);
        }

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
            } else if knowledge_on && runtime.store.get_entry(&target_id)?.is_some() {
                let mut resolved_links = Vec::with_capacity(deps.len());
                for dep in deps {
                    resolved_links.push(runtime.resolve_task_link(LinkRelation::Requires, &dep)?);
                }
                let _ = runtime
                    .store
                    .append_entry_links_atomic(&target_id, &resolved_links)?;
            }
        }

        let mut recorded_validations = Vec::new();
        for item in &validations_vec {
            let mut resolved_item = item.clone();
            if let Some(raw_tid) = str_arg(item, &["task_id", "taskId"]) {
                let r = resolve_batch_symbolic_ref(&raw_tid, &ref_map);
                let bare = strip_link_prefix(&r).to_string();
                if let Some(obj) = resolved_item.as_object_mut() {
                    obj.insert("task_id".to_string(), Value::String(bare));
                }
            }
            let run = runtime.record_validation_run_from_json(&resolved_item)?;
            recorded_validations.push(run);
        }

        for op in parsed_transitions {
            let res = execute_local_op(runtime, ctx, op)?.into_json();
            transitioned_tasks.push(res);
        }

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

        let mut resp = json!({
            "recorded_entries": recorded_entries,
            "superseded_entries": superseded_entries,
            "reanchored_entries": reanchored_entries,
            "decisions": decision_results,
            "upserted_tasks": upserted_tasks,
            "recorded_validations": recorded_validations,
            "transitioned_tasks": transitioned_tasks,
            "notes": notes,
        });
        if !withdrawn_entries.is_empty()
            && let Some(obj) = resp.as_object_mut()
        {
            if withdrawn_entries.len() == 1 {
                obj.insert("withdrawn".to_string(), withdrawn_entries[0].clone());
            }
            obj.insert(
                "withdrawn_entries".to_string(),
                Value::Array(withdrawn_entries),
            );
        }
        if let Some(b) = begun
            && let Some(obj) = resp.as_object_mut()
        {
            obj.insert("begun".to_string(), b);
        }
        Ok(resp)
    })();

    runtime.defer_projection_sync = prev_defer;
    runtime.in_transaction = prev_in_tx;

    let mut resp = match tx_outcome {
        Ok(val) => {
            runtime.store.release_named_savepoint(&savepoint)?;
            val
        }
        Err(err) => {
            let _ = runtime.store.rollback_named_savepoint(&savepoint);
            return Err(err);
        }
    };

    let proj_warn = runtime.sync_projection_committed_warning();
    let frontier = if tasks_on {
        runtime
            .frontier_status_json_for_stream(batch_stream.as_deref(), batch_orient, None)
            .map_or(Value::Null, |(_, v)| v)
    } else {
        Value::Null
    };
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("frontier".to_string(), frontier);
        if let Some(w) = proj_warn {
            obj.insert("projection_warning".to_string(), Value::String(w.clone()));
            if let Some(arr) = obj.get_mut("notes").and_then(Value::as_array_mut) {
                arr.push(Value::String(w));
            }
        }
    }

    Ok(resp)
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

pub(super) fn str_arg(args: &Value, keys: &[&str]) -> Option<String> {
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

pub(super) fn bool_arg(args: &Value, keys: &[&str]) -> Option<bool> {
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

pub(super) fn str_array_arg(args: &Value, keys: &[&str]) -> Vec<String> {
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

pub(super) fn sha256_hex_str(s: &str) -> String {
    let digest = Sha256::digest(s.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(super) fn parse_cli_link(raw: &str) -> Option<Link> {
    let mut parts = raw.trim().splitn(3, ':');
    let rel = LinkRelation::parse(parts.next()?)?;
    let kind = TargetKind::parse(parts.next()?)?;
    let target_ref = parts.next()?.trim().to_string();
    if target_ref.is_empty() {
        return None;
    }
    Some(Link {
        relation: rel,
        target_kind: kind,
        target_ref,
    })
}
