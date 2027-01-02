use super::{
    AppRuntime, BTreeSet, Deserialize, Duration, GROK_ADDITIONAL_CONTEXT_CAP, HookEventKind,
    HookTarget, Path, PathBuf, Serialize, SessionHookState, SessionSkillState, StagedSkillDelivery,
    StagedSkillQueue, Value, active_trusted_catalog_roots_for_config, env,
    extract_shell_command_if_shell_tool, extract_tool_args, extract_tool_name,
    filter_eligible_staged_skills, format_context_output, fs, is_posix_env_var_name,
    is_valid_staged_skill_delivery, neutral_allow_output, prune_ineligible_staged_skills,
    resolve_current_skill_drain_state, shell_tool_response_failed, split_shell_items,
    staged_delivery_commitment, truncate_chars_safe,
};

/// Strictly typed staging metadata regenerated from live verified `SKILL.md` bytes at delivery
/// time — ZERO independently serialized skill prose is persisted on disk (R26-H4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum StagedSkillPayload {
    Tier1 {
        reason: String,
        max_total_chars: usize,
    },
    Tier2 {
        score_hundredths: u8,
    },
}

pub(super) fn ensure_workspace_stack_fingerprint<'a>(
    runtime: &AppRuntime,
    state: &'a mut SessionHookState,
) -> &'a fc_core::WorkspaceStackFingerprint {
    state.workspace_stack_fingerprint.get_or_insert_with(|| {
        fc_core::detect_workspace_stack_fingerprint(&runtime.config.workspace.workspace_root)
    })
}

pub(super) fn stage_grok_context(state: &mut SessionHookState, content: &str, append: bool) {
    let combined = if append
        && let Some(prev) = state.staged_grok_brief.as_deref()
        && !prev.trim().is_empty()
    {
        format!("{prev}\n\n{content}")
    } else {
        content.to_string()
    };
    state.staged_grok_brief = Some(truncate_chars_safe(&combined, GROK_ADDITIONAL_CONTEXT_CAP));
}

pub(super) struct PendingTurnNudge {
    key: String,
    content_hash: String,
    catalog_root: String,
    canonical_path: String,
    score_hundredths: u8,
    line: String,
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn score_to_hundredths(score: f64) -> u8 {
    let clamped = score.clamp(0.0, 1.0);
    (clamped * 100.0).round().clamp(0.0, 100.0) as u8
}

/// Computes eligible Tier-2 skill nudge candidates WITHOUT mutating `skill_state` yet, so callers
/// can check remaining harness output budgets (e.g. Grok's 10k cap) and confirm durable persistence
/// before charging `injected_skills` / turn / session counters.
pub(super) fn prepare_turn_skill_nudges(
    runtime: &AppRuntime,
    skill_state: &SessionSkillState,
    prompt: Option<&str>,
    is_new_prompt: bool,
    is_session_start: bool,
    is_subagent_start: bool,
) -> Vec<PendingTurnNudge> {
    if !runtime.config.skills.auto_inject
        || !skill_state.lock_held
        || skill_state.state_unreadable
        || skill_state.unresolved_split_anchor.is_some()
        || is_session_start
        || is_subagent_start
        || !is_new_prompt
        || runtime.config.skills.max_inject_per_turn == 0
        || skill_state.injected_skill_count >= runtime.config.skills.max_inject_per_session
    {
        return Vec::new();
    }

    let prompt_text = prompt.map_or("", str::trim);
    if prompt_text.chars().count() < 8 {
        return Vec::new();
    }
    let word_count = prompt_text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .count();
    if word_count < 2 {
        return Vec::new();
    }

    let turn_remaining = runtime
        .config
        .skills
        .max_inject_per_turn
        .saturating_sub(skill_state.injected_skill_count_this_turn);
    let session_remaining = runtime
        .config
        .skills
        .max_inject_per_session
        .saturating_sub(skill_state.injected_skill_count);
    let remaining = turn_remaining.min(session_remaining);
    if remaining == 0 {
        return Vec::new();
    }

    let per_turn = runtime.config.skills.max_inject_per_turn;
    // Strictly read-only, bounded-deadline snapshot read (zero directory walks, zero SQLite writes;
    // triggers lease-protected background refresh when stale or unembedded).
    let Ok((hits, needs_bg)) = runtime.search_skills_hook_snapshot(
        prompt_text,
        per_turn.saturating_add(4),
        Duration::from_millis(250),
    ) else {
        return Vec::new();
    };
    if needs_bg {
        runtime.spawn_background_skill_indexer();
    }

    let min_score = runtime.config.skills.semantic_min_score;
    // In degraded pure-lexical (`fts5-only`) mode without vector embeddings, require a stricter
    // corroborated score ceiling (`>= max(min_score, 0.75)`) so mundane prompts never trigger
    // unrelated automatic nudges.
    let lexical_nudge_floor = min_score.max(0.75);
    let mut out: Vec<PendingTurnNudge> = Vec::new();
    for hit in hits {
        if out.len() >= remaining {
            break;
        }
        let threshold = if hit.vector_similarity.is_some() {
            min_score
        } else {
            lexical_nudge_floor
        };
        if !hit.source.trusted_for_auto_inject() || hit.score < threshold {
            continue;
        }
        let Some(key) = normalize_manual_skill_key(&hit.name) else {
            continue;
        };
        if skill_state.injected_skills.contains_key(&key)
            || skill_state.manually_read_skills.contains(&key)
            || out.iter().any(|p| p.key == key)
        {
            continue;
        }
        // Verify live canonical file content hash AND trusted catalog membership match the
        // catalog row before authorizing automatic Tier-2 delivery so stale renamed/deleted/
        // unlinked/corrupt entries never bypass manual-read suppression (R24-H7 + R25-H4).
        let hit_path = Path::new(&hit.path);
        let Ok(canon) = fs::canonicalize(hit_path) else {
            runtime.spawn_background_skill_indexer();
            continue;
        };
        let Some((live_text, live_hash)) = read_live_skill_file_bounded(&canon) else {
            runtime.spawn_background_skill_indexer();
            continue;
        };
        let single_root = BTreeSet::from([hit.catalog_root.clone()]);
        if canon.to_string_lossy() != hit.path
            || live_hash != hit.content_hash
            || resolve_trusted_skill_key_from_disk(hit_path, &canon, &live_text, &single_root)
                .as_deref()
                != Some(key.as_str())
        {
            runtime.spawn_background_skill_indexer();
            continue;
        }
        let score_hundredths = score_to_hundredths(hit.score);
        out.push(PendingTurnNudge {
            key,
            content_hash: hit.content_hash.clone(),
            catalog_root: hit.catalog_root.clone(),
            canonical_path: hit.path.clone(),
            score_hundredths,
            line: fc_core::skills::render_tier2_skill_nudge_from_live_text(
                &hit.name,
                &hit.path,
                &live_text,
                f64::from(score_hundredths) / 100.0,
            ),
        });
    }
    out
}

/// Renders only complete Tier-2 nudges that fit inside `max_total_chars` (returning the rendered
/// section plus the exact subset of candidates to charge ONLY after persistence succeeds).
pub(super) fn select_nudges_for_budget<'a>(
    pending: &'a [PendingTurnNudge],
    max_total_chars: Option<usize>,
) -> Option<(String, Vec<&'a PendingTurnNudge>)> {
    if pending.is_empty() {
        return None;
    }
    let header = "# Skill Suggestions";
    let mut selected: Vec<&'a PendingTurnNudge> = Vec::new();
    let mut used = header.chars().count();
    for cand in pending {
        let line_chars = cand.line.chars().count().saturating_add(1); // leading '\n'
        if let Some(cap) = max_total_chars
            && used.saturating_add(line_chars) > cap
        {
            continue;
        }
        used = used.saturating_add(line_chars);
        selected.push(cand);
    }
    if selected.is_empty() {
        return None;
    }
    let body = selected
        .iter()
        .map(|c| c.line.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Some((format!("{header}\n{body}"), selected))
}

pub(super) fn commit_turn_nudges(
    home: &fc_core::FireclickHome,
    session_id: &str,
    skill_state: &mut SessionSkillState,
    selected: &[&PendingTurnNudge],
) -> bool {
    if selected.is_empty() {
        return true;
    }
    if !skill_state.lock_held {
        return false;
    }
    let prev_skills = skill_state.injected_skills.clone();
    let prev_count = skill_state.injected_skill_count;
    let prev_turn = skill_state.injected_skill_count_this_turn;
    let prev_turn_epoch = skill_state.turn_epoch;
    if skill_state.turn_epoch == 0 {
        skill_state.turn_epoch = 1;
    }
    for cand in selected {
        let commitment = staged_delivery_commitment(
            &cand.content_hash,
            &StagedSkillPayload::Tier2 {
                score_hundredths: cand.score_hundredths,
            },
        );
        skill_state
            .injected_skills
            .insert(cand.key.clone(), commitment);
        skill_state.injected_skill_count = skill_state.injected_skill_count.saturating_add(1);
        skill_state.injected_skill_count_this_turn =
            skill_state.injected_skill_count_this_turn.saturating_add(1);
    }
    if skill_state.save(home, session_id) {
        true
    } else {
        skill_state.injected_skills = prev_skills;
        skill_state.injected_skill_count = prev_count;
        skill_state.injected_skill_count_this_turn = prev_turn;
        skill_state.turn_epoch = prev_turn_epoch;
        false
    }
}

/// Centralized lock-owned turn delivery: computes remaining Grok budget BEFORE charging Tier-2
/// nudges, requires durable persistence of workspace state (`staged_antigravity_updates`,
/// `staged_antigravity_skills`, `staged_grok_brief`, `staged_grok_skills`) and session skill state
/// BEFORE emitting staged context or nudges, revalidates staged skills against live policy/roots
/// at drain time, and rolls back cleanly on lock contention or write failure.
#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_turn_delivery(
    runtime: &AppRuntime,
    state: &mut SessionHookState,
    skill_state: &mut SessionSkillState,
    target: HookTarget,
    session_id: &str,
    event_label: &str,
    base_parts: Vec<String>,
    drain_agy: bool,
    pending_nudges: &[PendingTurnNudge],
    grok_append: bool,
    compaction_unresolved: bool,
    ack_brief_epoch: Option<u64>,
) -> Option<String> {
    // Never reconstruct an authoritative drain state from marker absence after a known compaction
    // persistence failure (e.g., unwritable `stores/user/` directory — R12-H1 + R21-H3).
    let resolved_drain = if compaction_unresolved {
        Err(())
    } else {
        resolve_current_skill_drain_state(&runtime.home, session_id)
    };
    if let Ok(ref drain_state) = resolved_drain {
        prune_ineligible_staged_skills(state, drain_state);
    }
    // While the drain state is unresolved (`resolved_drain.is_err()`), withhold (retain) staged
    // Antigravity skills rather than discarding them so an eligible delivery survives lock
    // contention when the deferred observation turns out to be a no-op (R11-H1).
    let drain_agy_updates = drain_agy && target == HookTarget::Antigravity && state.lock_held;
    let drain_agy_skills = drain_agy_updates
        && matches!(resolved_drain, Ok(ref d) if d.session_exists && !d.has_unresolved_split);
    let drained_agy_updates = if drain_agy_updates {
        std::mem::take(&mut state.staged_antigravity_updates)
    } else {
        Vec::new()
    };
    let drained_agy_skills_raw = if drain_agy_skills {
        state.staged_antigravity_skills.take_items()
    } else {
        Vec::new()
    };
    let drained_agy_skills: Vec<String> =
        if let (false, Ok(drain_state)) = (drained_agy_skills_raw.is_empty(), &resolved_drain) {
            let allowed_roots = runtime.active_trusted_catalog_roots();
            filter_eligible_staged_skills(
                drained_agy_skills_raw.clone(),
                drain_state,
                runtime.config.skills.auto_inject,
                runtime.config.skills.semantic_min_score,
                &allowed_roots,
            )
        } else {
            Vec::new()
        };

    let pre_nudge_text = base_parts.join("\n\n");

    let grok_prev_chars = if target == HookTarget::Grok {
        let kb_chars = if grok_append {
            state
                .staged_grok_brief
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map_or(0, |s| s.chars().count().saturating_add(2))
        } else {
            0
        };
        let skill_chars = if state.staged_grok_skills.is_empty() {
            0
        } else {
            // Conservative upper-bound estimate per queued 2-line suggestion; exact live-regenerated
            // length and overflow deferral are enforced at PreToolUse drain time (R26-H4).
            let body_chars: usize = state.staged_grok_skills.len().saturating_mul(320);
            "# Skill Suggestions"
                .len()
                .saturating_add(body_chars)
                .saturating_add(2)
        };
        kb_chars.saturating_add(skill_chars)
    } else {
        0
    };
    let nudge_budget = if target == HookTarget::Grok {
        let used = grok_prev_chars.saturating_add(pre_nudge_text.chars().count());
        let sep = if pre_nudge_text.is_empty() { 0 } else { 2 };
        Some(GROK_ADDITIONAL_CONTEXT_CAP.saturating_sub(used.saturating_add(sep)))
    } else {
        None
    };

    let nudge_selection = select_nudges_for_budget(pending_nudges, nudge_budget);
    let prev_brief_epoch = state.last_brief_compaction_epoch;
    if !compaction_unresolved && let Some(ep) = ack_brief_epoch {
        state.last_brief_compaction_epoch = state.last_brief_compaction_epoch.max(ep);
    }

    if target == HookTarget::Grok {
        let selected_for_commit: Vec<&PendingTurnNudge> =
            if let Some((_, ref sel)) = nudge_selection {
                sel.clone()
            } else {
                Vec::new()
            };
        if pre_nudge_text.trim().is_empty() && selected_for_commit.is_empty() {
            if !state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            ) {
                state.last_brief_compaction_epoch = prev_brief_epoch;
            }
            return None;
        }
        let prev_grok_brief = state.staged_grok_brief.clone();
        let prev_grok_skills = state.staged_grok_skills.clone();
        if !pre_nudge_text.trim().is_empty() {
            stage_grok_context(state, pre_nudge_text.trim(), grok_append);
        }
        let mut admitted_for_commit: Vec<&PendingTurnNudge> = Vec::new();
        for cand in &selected_for_commit {
            let delivery = StagedSkillDelivery {
                epoch: skill_state.compaction_epoch,
                skill_key: cand.key.clone(),
                content_hash: cand.content_hash.clone(),
                catalog_root: cand.catalog_root.clone(),
                canonical_path: cand.canonical_path.clone(),
                payload: StagedSkillPayload::Tier2 {
                    score_hundredths: cand.score_hundredths,
                },
            };
            if !is_valid_staged_skill_delivery::<2>(&delivery) {
                continue;
            }
            if !state
                .staged_grok_skills
                .iter()
                .any(|d| d.epoch == delivery.epoch && d.skill_key == delivery.skill_key)
            {
                state.staged_grok_skills.push(delivery);
                admitted_for_commit.push(cand);
            }
        }
        if state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        ) {
            // Only charge nudges if state persistence succeeded; if skill_state persistence fails,
            // revert staged_grok_skills while keeping any ordinary staged_grok_brief intact.
            if !admitted_for_commit.is_empty()
                && !commit_turn_nudges(&runtime.home, session_id, skill_state, &admitted_for_commit)
            {
                state.staged_grok_skills = prev_grok_skills;
                let _ = state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
            }
        } else {
            state.last_brief_compaction_epoch = prev_brief_epoch;
            state.staged_grok_brief = prev_grok_brief;
            state.staged_grok_skills = prev_grok_skills;
        }
        return None;
    }

    // Non-Grok targets (Claude, Codex, Antigravity, Pi):
    let ws_saved = state.save(
        &runtime.config.workspace.store_dir,
        &runtime.config.workspace.workspace_root,
        session_id,
    );
    let mut emit_parts: Vec<String> = base_parts;
    if ws_saved {
        emit_parts.extend(drained_agy_updates);
        emit_parts.extend(drained_agy_skills);
    } else {
        // Restore undrained Antigravity items and brief acknowledgment when persistence failed
        // so staged items are neither lost nor replayed and brief delivery is not falsely acked.
        state.last_brief_compaction_epoch = prev_brief_epoch;
        if !drained_agy_updates.is_empty() {
            state.staged_antigravity_updates = drained_agy_updates;
        }
        if !drained_agy_skills_raw.is_empty() {
            state.staged_antigravity_skills = StagedSkillQueue::from_items(drained_agy_skills_raw);
        }
    }

    if let Some((nudge_block, selected)) = nudge_selection
        && commit_turn_nudges(&runtime.home, session_id, skill_state, &selected)
    {
        emit_parts.push(nudge_block);
    }

    if emit_parts.is_empty() {
        return neutral_allow_output(target, HookEventKind::TurnStart);
    }
    let final_text = emit_parts.join("\n\n");
    format_context_output(target, event_label, final_text.trim())
}

pub(super) fn normalize_manual_skill_key(raw_name: &str) -> Option<String> {
    let cleaned = raw_name
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim();
    if cleaned.is_empty()
        || cleaned.starts_with('.')
        || cleaned.eq_ignore_ascii_case("synced")
        || cleaned.eq_ignore_ascii_case(".trash")
        || cleaned.contains('/')
        || cleaned.contains('\\')
    {
        return None;
    }
    Some(cleaned.to_ascii_lowercase())
}

pub(super) fn is_valid_skill_key(key: &str) -> bool {
    normalize_manual_skill_key(key).as_deref() == Some(key)
}

#[cfg(test)]
pub(super) fn insert_manual_skill_read(
    skill_state: &mut SessionSkillState,
    raw_name: &str,
) -> bool {
    let Some(key) = normalize_manual_skill_key(raw_name) else {
        return false;
    };
    let mut changed = skill_state.manually_read_skills.insert(key.clone());
    if let std::collections::btree_map::Entry::Vacant(e) = skill_state.injected_skills.entry(key) {
        e.insert("read_file".to_string());
        changed = true;
    }
    changed
}

pub(super) fn collect_skill_read_paths(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(s)
                && matches!(parsed, Value::Object(_) | Value::Array(_))
            {
                collect_skill_read_paths(&parsed, out);
            } else if !s.trim().is_empty() {
                out.push(s.clone());
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_skill_read_paths(item, out);
            }
        }
        Value::Object(map) => {
            for key in [
                "path",
                "Path",
                "file_path",
                "filePath",
                "AbsolutePath",
                "absolute_path",
                "TargetFile",
                "target_file",
                "paths",
                "files",
            ] {
                if let Some(v) = map.get(key) {
                    collect_skill_read_paths(v, out);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

pub(super) fn extract_fc_code_skill_reads(
    code: &str,
    out_names: &mut Vec<String>,
    out_paths: &mut Vec<String>,
) {
    let mut rest = code;
    while let Some(idx) = rest.find("fc.skills.read(") {
        let after = rest[idx + "fc.skills.read(".len()..].trim_start();
        let mut chars = after.chars();
        if let Some(quote @ ('\'' | '"' | '`')) = chars.next() {
            let quoted = chars.as_str();
            if let Some(end) = quoted.find(quote) {
                let candidate = quoted[..end].trim();
                if !candidate.is_empty() {
                    out_names.push(candidate.to_string());
                }
                rest = &quoted[end + 1..];
                continue;
            }
        }
        rest = after;
    }

    for tok in code.split(|c: char| {
        c.is_whitespace() || matches!(c, '\'' | '"' | '`' | '(' | ')' | ',' | ';' | '{' | '}')
    }) {
        if tok.len() >= 8
            && tok
                .rsplit(['/', '\\'])
                .next()
                .is_some_and(|f| f.eq_ignore_ascii_case("SKILL.md"))
        {
            out_paths.push(tok.to_string());
        }
    }
}

pub(super) fn post_tool_response_succeeded(payload: &Value) -> bool {
    if shell_tool_response_failed(payload) {
        return false;
    }
    for container in [
        Some(payload),
        payload.get("tool_response"),
        payload.get("toolResult"),
        payload.get("tool_result"),
        payload.get("response"),
    ]
    .into_iter()
    .flatten()
    {
        let Some(obj) = container.as_object() else {
            continue;
        };
        if obj.get("is_error").and_then(Value::as_bool) == Some(true)
            || obj.get("isError").and_then(Value::as_bool) == Some(true)
            || obj.get("ok").and_then(Value::as_bool) == Some(false)
            || obj.get("success").and_then(Value::as_bool) == Some(false)
        {
            return false;
        }
        if obj
            .get("error")
            .is_some_and(|e| !e.is_null() && e.as_str().is_none_or(|s| !s.trim().is_empty()))
        {
            return false;
        }
    }
    true
}

/// Command-specific shell option arity so boolean flags like `rg -n` or `cat -n` never consume
/// the following pattern or file operand as a flag value.
pub(super) fn shell_flag_takes_value(cmd_base: &str, flag: &str) -> bool {
    match cmd_base {
        "rg" | "grep" => matches!(
            flag,
            "-e" | "-f"
                | "--regexp"
                | "--file"
                | "-m"
                | "--max-count"
                | "-A"
                | "-B"
                | "-C"
                | "-g"
                | "--glob"
                | "-t"
                | "--type"
                | "-T"
                | "--type-not"
                | "--color"
                | "--label"
                | "--include"
                | "--exclude"
        ),
        "head" | "tail" => matches!(flag, "-n" | "-c" | "--lines" | "--bytes"),
        "sed" => matches!(flag, "-e" | "-f" | "--expression" | "--file"),
        "awk" => matches!(flag, "-f" | "-F" | "-v"),
        "nl" => matches!(
            flag,
            "-b" | "-d" | "-f" | "-h" | "-i" | "-l" | "-n" | "-s" | "-v" | "-w"
        ),
        "bat" => matches!(
            flag,
            "-r" | "-l" | "-H" | "--line-range" | "--language" | "--theme" | "--style" | "--tabs"
        ),
        _ => false,
    }
}

pub(super) fn collect_shell_file_read_skill_paths(cmd: &str, out_paths: &mut Vec<String>) {
    let parsed = split_shell_items(cmd);
    for seg in &parsed.segments {
        let mut idx = 0usize;
        let mut cmd_base = "";
        while idx < seg.len() {
            if seg[idx].is_redir_target {
                idx += 1;
                continue;
            }
            let t = seg[idx].text.as_str();
            if t.split_once('=')
                .is_some_and(|(lhs, _)| is_posix_env_var_name(lhs))
            {
                idx += 1;
                continue;
            }
            let base = Path::new(t)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(t);
            if matches!(base, "env" | "command" | "builtin" | "nohup" | "time") {
                idx += 1;
                continue;
            }
            cmd_base = base;
            idx += 1;
            break;
        }
        // Strictly recognize file-display/search utilities — NEVER general interpreters (`node`,
        // `python`, `ruby`, `perl`) where `node -e '0' path/SKILL.md` passes paths as unused argv.
        let is_read_seg = matches!(
            cmd_base,
            "cat"
                | "head"
                | "tail"
                | "less"
                | "more"
                | "sed"
                | "awk"
                | "bat"
                | "nl"
                | "rg"
                | "grep"
        );
        if !is_read_seg {
            continue;
        }
        // Segment-local file-operand attribution with command-specific option arity: skip option
        // values and positional pattern/program operands for `rg`/`grep`/`sed`/`awk` without
        // swallowing real files after boolean flags like `rg -n` or `cat -n`.
        let takes_positional_program = matches!(cmd_base, "rg" | "grep" | "sed" | "awk");
        let mut has_explicit_expr_flag = false;
        let mut seen_positional_program = false;
        let mut skip_next_arg = false;
        let mut after_double_dash = false;
        for tok in seg.iter().skip(idx) {
            if tok.is_redir_target {
                continue;
            }
            let raw = tok.text.trim();
            if skip_next_arg {
                skip_next_arg = false;
                continue;
            }
            if !after_double_dash && raw == "--" {
                after_double_dash = true;
                continue;
            }
            if !after_double_dash && raw.starts_with('-') && raw.len() > 1 {
                if shell_flag_takes_value(cmd_base, raw) {
                    if matches!(
                        (cmd_base, raw),
                        (
                            "rg" | "grep" | "sed",
                            "-e" | "-f" | "--regexp" | "--expression" | "--file"
                        ) | ("awk", "-f")
                    ) {
                        has_explicit_expr_flag = true;
                    }
                    skip_next_arg = true;
                } else if matches!(cmd_base, "rg" | "grep" | "sed")
                    && (raw.starts_with("--regexp=")
                        || raw.starts_with("--expression=")
                        || raw.starts_with("--file=")
                        || (raw.starts_with("-e") && raw.len() > 2)
                        || (raw.starts_with("-f") && raw.len() > 2))
                {
                    has_explicit_expr_flag = true;
                }
                continue;
            }
            if takes_positional_program && !has_explicit_expr_flag && !seen_positional_program {
                seen_positional_program = true;
                continue;
            }
            if raw.len() >= 8
                && raw
                    .rsplit(['/', '\\'])
                    .next()
                    .is_some_and(|f| f.eq_ignore_ascii_case("SKILL.md"))
            {
                out_paths.push(raw.to_string());
            }
        }
    }
}

pub(super) fn expand_read_path_for_catalog(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

pub(super) fn extract_manual_skill_read_candidates(
    tool_name: &str,
    args: &Value,
) -> (Vec<String>, Vec<String>) {
    let lower = tool_name.trim().to_ascii_lowercase();
    let base_tool = lower.rsplit("__").next().unwrap_or(lower.as_str());

    let mut candidate_paths: Vec<String> = Vec::new();
    let mut candidate_names: Vec<String> = Vec::new();

    match base_tool {
        "fc_skills_read" => {
            if let Some(map) = args.as_object() {
                for key in ["name", "skill", "skill_name"] {
                    if let Some(s) = map.get(key).and_then(Value::as_str) {
                        candidate_names.push(s.to_string());
                    }
                }
            }
            collect_skill_read_paths(args, &mut candidate_paths);
        }
        "fc_search" => {
            if let Some(map) = args.as_object()
                && map.get("target").and_then(Value::as_str).is_some_and(|t| {
                    matches!(
                        t.trim().to_ascii_lowercase().as_str(),
                        "skill_read" | "skills_read"
                    )
                })
            {
                for key in ["name", "skill", "skill_name", "query"] {
                    if let Some(s) = map.get(key).and_then(Value::as_str) {
                        candidate_names.push(s.to_string());
                    }
                }
                collect_skill_read_paths(args, &mut candidate_paths);
            }
        }
        "read_file" | "read" | "view_file" | "view_file_outline" | "cat" | "read_document" => {
            collect_skill_read_paths(args, &mut candidate_paths);
        }
        "fc_code" => {
            if let Some(code) = args
                .get("code")
                .or_else(|| args.get("script"))
                .and_then(Value::as_str)
            {
                extract_fc_code_skill_reads(code, &mut candidate_names, &mut candidate_paths);
            }
        }
        "bash" | "shell" | "run_command" | "exec_command" | "command" | "execute_command" => {
            if let Some(cmd) = extract_shell_command_if_shell_tool(base_tool, args) {
                collect_shell_file_read_skill_paths(&cmd, &mut candidate_paths);
            }
        }
        _ => {}
    }

    (candidate_names, candidate_paths)
}

/// Bounded direct canonical resolution for a trusted `SKILL.md` inside an active trusted catalog
/// root when `skills.db` is temporarily unavailable/locked OR a newly added skill has not yet been
/// indexed (R22-H4). Uses the exact `fc_core::skills::parse_skill_markdown` frontmatter name
/// precedence (`fm.name` before folder name) and NEVER falls back to untrusted paths outside
/// `allowed_roots`.
pub(super) fn resolve_trusted_skill_identity_from_disk(
    expanded: &Path,
    canon: &Path,
    live_text: &str,
    allowed_roots: &BTreeSet<String>,
) -> Option<(String, String, Vec<String>)> {
    if !canon.is_file() {
        return None;
    }
    let valid_dir_name = |name: &str| -> bool {
        let trimmed = name.trim();
        !trimmed.is_empty()
            && !trimmed.starts_with('.')
            && !trimmed.eq_ignore_ascii_case("synced")
            && !trimmed.eq_ignore_ascii_case(".trash")
    };

    let mut matched_dir_name: Option<String> = None;
    // 1. Direct canonical child `<trusted_root>/<dir_name>/SKILL.md`.
    if canon
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("SKILL.md"))
        && let Some(skill_dir) = canon.parent()
        && let Some(parent_root) = skill_dir.parent()
        && allowed_roots.contains(&parent_root.display().to_string())
        && let Some(dir_name) = skill_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
        && valid_dir_name(&dir_name)
    {
        matched_dir_name = Some(dir_name);
    }
    // 2. Symlinked skill entry accessed via `<trusted_root>/<dir_name>/SKILL.md` (including when
    //    `SKILL.md` itself symlinks to a differently-named file such as `guide.md`).
    if matched_dir_name.is_none()
        && expanded
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("SKILL.md"))
        && let Some(exp_skill_dir) = expanded.parent()
        && let Some(exp_root) = exp_skill_dir.parent()
        && let Ok(canon_exp_root) = fs::canonicalize(exp_root)
        && allowed_roots.contains(&canon_exp_root.display().to_string())
        && let Some(dir_name) = exp_skill_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
        && valid_dir_name(&dir_name)
    {
        let expected_entry = canon_exp_root.join(&dir_name).join("SKILL.md");
        if fs::canonicalize(&expected_entry).is_ok_and(|p| p == canon) {
            matched_dir_name = Some(dir_name);
        }
    }
    // 3. Symlinked skill entry accessed via its canonical target path outside `<trusted_root>`.
    if matched_dir_name.is_none() {
        for root_str in allowed_roots {
            let Ok(rd) = fs::read_dir(Path::new(root_str)) else {
                continue;
            };
            for ent in rd.flatten() {
                let dir_name = ent.file_name().to_string_lossy().to_string();
                if !valid_dir_name(&dir_name) {
                    continue;
                }
                let candidate = ent.path().join("SKILL.md");
                if fs::canonicalize(&candidate).is_ok_and(|p| p == canon) {
                    matched_dir_name = Some(dir_name);
                    break;
                }
            }
            if matched_dir_name.is_some() {
                break;
            }
        }
    }

    let dir_name = matched_dir_name?;
    let (fm, _body, _preview) = fc_core::skills::parse_skill_markdown(live_text);
    let effective_name = fm.name.unwrap_or(dir_name);
    let key = normalize_manual_skill_key(&effective_name)?;
    Some((effective_name, key, fm.globs))
}

pub(super) fn resolve_trusted_skill_key_from_disk(
    expanded: &Path,
    canon: &Path,
    live_text: &str,
    allowed_roots: &BTreeSet<String>,
) -> Option<String> {
    resolve_trusted_skill_identity_from_disk(expanded, canon, live_text, allowed_roots)
        .map(|(_, key, _)| key)
}

/// Reads a bounded valid UTF-8 `SKILL.md` file (matching `fc_core::skills::MAX_SKILL_FILE_BYTES`)
/// and computes its canonical versioned `skill_content_hash` once so manual-read resolution can
/// cryptographically verify catalog freshness before trusting indexed skill names (R23-H4).
pub(super) fn read_live_skill_file_bounded(canon: &Path) -> Option<(String, String)> {
    let meta = fs::metadata(canon).ok()?;
    if !meta.is_file() || meta.len() > fc_core::skills::MAX_SKILL_FILE_BYTES {
        return None;
    }
    let text = fs::read_to_string(canon).ok()?;
    let hash = fc_core::skills::skill_content_hash(&text);
    Some((text, hash))
}

pub(super) fn resolve_manual_skill_read_keys(
    home: Option<&fc_core::FireclickHome>,
    allowed_roots: Option<&BTreeSet<String>>,
    candidate_names: &[String],
    candidate_paths: &[String],
) -> BTreeSet<String> {
    let mut resolved = BTreeSet::new();
    let ro_catalog = (!candidate_paths.is_empty())
        .then(|| {
            let db_path = home?.user_skills_db_path();
            db_path
                .is_file()
                .then(|| {
                    fc_core::SkillCatalogStore::open_read_only_bounded(
                        &db_path,
                        Duration::from_millis(20),
                        true,
                    )
                    .ok()
                })
                .flatten()
        })
        .flatten();

    for name in candidate_names {
        if let Some(key) = normalize_manual_skill_key(name) {
            resolved.insert(key);
        }
    }
    for path in candidate_paths {
        let expanded = expand_read_path_for_catalog(path);
        let canon_opt = fs::canonicalize(&expanded).ok();
        let canon_for_db = canon_opt.as_ref().unwrap_or(&expanded);
        let canon_str = canon_for_db.display().to_string();
        let live_file = canon_opt.as_deref().and_then(read_live_skill_file_bounded);
        let mut matched_catalog = false;
        // Accept a `skills.db` hit ONLY when the live file's canonical content hash matches the
        // indexed `rec.content_hash`, routing stale renamed/edited files through the live trusted
        // frontmatter parser (R23-H4).
        if let (Some(store), Some((_, live_hash))) = (ro_catalog.as_ref(), live_file.as_ref())
            && let Ok(Some(rec)) = store.get_skill_by_canonical_path(&canon_str)
            && allowed_roots.is_none_or(|roots| roots.contains(&rec.catalog_root))
            && rec.content_hash == *live_hash
            && let Some(key) = normalize_manual_skill_key(&rec.name)
        {
            resolved.insert(key);
            matched_catalog = true;
        }
        if !matched_catalog {
            if let Some(roots) = allowed_roots {
                if let (Some(canon), Some((live_text, _))) =
                    (canon_opt.as_deref(), live_file.as_ref())
                    && let Some(key) =
                        resolve_trusted_skill_key_from_disk(&expanded, canon, live_text, roots)
                {
                    resolved.insert(key);
                }
            } else if let Some(skill_name) = fc_core::extract_skill_name_from_read_path(path)
                && let Some(key) = normalize_manual_skill_key(&skill_name)
            {
                // Unit-test fallback when no catalog DB or root set is provided.
                resolved.insert(key);
            }
        }
    }

    resolved
}

/// Resolves validated canonical lowercase skill keys from a successful `PostToolUse` payload
/// strictly read-only (zero session lock acquisition; returns empty with zero disk I/O on
/// unrelated tool calls) so callers can persist them atomically with any checkpoint transition
/// inside `reconcile_session_compaction` (R21-H1 + R21-H3).
pub(super) fn resolve_validated_manual_skill_reads(
    home: &fc_core::FireclickHome,
    skills_cfg: &fc_core::SkillsConfig,
    payload: &Value,
) -> BTreeSet<String> {
    if !post_tool_response_succeeded(payload) {
        return BTreeSet::new();
    }
    let tool_name = extract_tool_name(payload);
    let tool_args = extract_tool_args(payload);
    if tool_args.is_null() {
        return BTreeSet::new();
    }
    let (candidate_names, candidate_paths) =
        extract_manual_skill_read_candidates(&tool_name, tool_args);
    if candidate_names.is_empty() && candidate_paths.is_empty() {
        return BTreeSet::new();
    }
    let allowed_roots = active_trusted_catalog_roots_for_config(home, skills_cfg);
    resolve_manual_skill_read_keys(
        Some(home),
        Some(&allowed_roots),
        &candidate_names,
        &candidate_paths,
    )
}

#[cfg(test)]
pub(super) fn record_manually_read_skills(
    home: Option<&fc_core::FireclickHome>,
    allowed_roots: Option<&BTreeSet<String>>,
    payload: &Value,
    tool_name: &str,
    tool_args: Option<&Value>,
    skill_state: &mut SessionSkillState,
) -> bool {
    let Some(args) = tool_args else {
        return false;
    };
    // Only record manual-read suppression when the tool actually succeeded (never suppress on
    // failed reads, non-zero shell exits, or metadata/delete commands).
    if !post_tool_response_succeeded(payload) {
        return false;
    }
    let (candidate_names, candidate_paths) = extract_manual_skill_read_candidates(tool_name, args);
    if candidate_names.is_empty() && candidate_paths.is_empty() {
        return false;
    }
    let keys =
        resolve_manual_skill_read_keys(home, allowed_roots, &candidate_names, &candidate_paths);
    let mut changed = false;
    for key in keys {
        if insert_manual_skill_read(skill_state, &key) {
            changed = true;
        }
    }
    changed
}

pub(super) struct PendingTier1Skill {
    pub(super) key: String,
    pub(super) content_hash: String,
    pub(super) catalog_root: String,
    pub(super) canonical_path: String,
    pub(super) reason: String,
    pub(super) max_total_chars: usize,
    pub(super) block: String,
}

pub(super) fn prepare_post_tool_tier1_skills(
    runtime: &AppRuntime,
    state: &mut SessionHookState,
    skill_state: &SessionSkillState,
    target_paths: &[String],
    max_total_chars: Option<usize>,
) -> Vec<PendingTier1Skill> {
    if !runtime.config.skills.auto_inject
        || !skill_state.lock_held
        || skill_state.state_unreadable
        || skill_state.unresolved_split_anchor.is_some()
        || target_paths.is_empty()
        || runtime.config.skills.max_inject_per_turn == 0
        || skill_state.injected_skill_count >= runtime.config.skills.max_inject_per_session
    {
        return Vec::new();
    }

    let turn_remaining = runtime
        .config
        .skills
        .max_inject_per_turn
        .saturating_sub(skill_state.injected_skill_count_this_turn);
    let session_remaining = runtime
        .config
        .skills
        .max_inject_per_session
        .saturating_sub(skill_state.injected_skill_count);
    let remaining = turn_remaining.min(session_remaining);
    if remaining == 0 {
        return Vec::new();
    }

    let _ = ensure_workspace_stack_fingerprint(runtime, state);
    // Strictly read-only, zero-directory-walk snapshot read (< 1ms).
    let Ok((trusted_skills, needs_bg)) = runtime.list_trusted_skills_hook_snapshot() else {
        return Vec::new();
    };
    if needs_bg {
        runtime.spawn_background_skill_indexer();
    }
    if trusted_skills.is_empty() {
        return Vec::new();
    }

    let matches = {
        let fp = ensure_workspace_stack_fingerprint(runtime, state);
        fc_core::match_deterministic_skills_for_files(target_paths, fp, &trusted_skills)
    };
    if matches.is_empty() {
        return Vec::new();
    }

    let mut remaining_chars = max_total_chars.unwrap_or(24_000);
    let mut rendered: Vec<PendingTier1Skill> = Vec::new();
    for m in matches {
        if rendered.len() >= remaining {
            break;
        }
        let Some(key) = normalize_manual_skill_key(&m.skill.name) else {
            continue;
        };
        if skill_state.injected_skills.contains_key(&key)
            || skill_state.manually_read_skills.contains(&key)
            || rendered.iter().any(|r| r.key == key)
        {
            continue;
        }
        // Verify live canonical file content hash AND trusted catalog membership match the
        // catalog row before authorizing automatic Tier-1 delivery so stale renamed/deleted/
        // unlinked/corrupt entries never bypass manual-read suppression (R24-H7 + R25-H4).
        let skill_path = Path::new(&m.skill.canonical_path);
        let Ok(canon) = fs::canonicalize(skill_path) else {
            runtime.spawn_background_skill_indexer();
            continue;
        };
        let Some((live_text, live_hash)) = read_live_skill_file_bounded(&canon) else {
            runtime.spawn_background_skill_indexer();
            continue;
        };
        let single_root = BTreeSet::from([m.skill.catalog_root.clone()]);
        if canon.to_string_lossy() != m.skill.canonical_path
            || live_hash != m.skill.content_hash
            || resolve_trusted_skill_key_from_disk(skill_path, &canon, &live_text, &single_root)
                .as_deref()
                != Some(key.as_str())
        {
            runtime.spawn_background_skill_indexer();
            continue;
        }
        let sep_overhead = if rendered.is_empty() { 0 } else { 2 };
        let block_budget = remaining_chars.saturating_sub(sep_overhead);
        if block_budget < 240 {
            // Do not truncate or commit delivery state for skills that cannot fit completely.
            break;
        }
        if let Some(block) = fc_core::skills::render_tier1_skill_context_from_live_text(
            &m.skill.name,
            &m.skill.canonical_path,
            &live_text,
            &m.reason,
            200,
            block_budget,
        ) {
            let block_len = block.chars().count();
            if block_len + sep_overhead > remaining_chars {
                continue;
            }
            remaining_chars = remaining_chars.saturating_sub(block_len + sep_overhead);
            rendered.push(PendingTier1Skill {
                key,
                content_hash: m.skill.content_hash,
                catalog_root: m.skill.catalog_root,
                canonical_path: m.skill.canonical_path,
                reason: m.reason,
                max_total_chars: block_budget,
                block,
            });
        }
    }
    rendered
}

pub(super) fn commit_tier1_skills(
    home: &fc_core::FireclickHome,
    session_id: &str,
    skill_state: &mut SessionSkillState,
    pending: &[PendingTier1Skill],
) -> bool {
    if pending.is_empty() {
        return true;
    }
    if !skill_state.lock_held {
        return false;
    }
    let prev_skills = skill_state.injected_skills.clone();
    let prev_count = skill_state.injected_skill_count;
    let prev_turn = skill_state.injected_skill_count_this_turn;
    let prev_turn_epoch = skill_state.turn_epoch;
    if skill_state.turn_epoch == 0 {
        skill_state.turn_epoch = 1;
    }
    for item in pending {
        let commitment = staged_delivery_commitment(
            &item.content_hash,
            &StagedSkillPayload::Tier1 {
                reason: item.reason.clone(),
                max_total_chars: item.max_total_chars,
            },
        );
        skill_state
            .injected_skills
            .insert(item.key.clone(), commitment);
        skill_state.injected_skill_count = skill_state.injected_skill_count.saturating_add(1);
        skill_state.injected_skill_count_this_turn =
            skill_state.injected_skill_count_this_turn.saturating_add(1);
    }
    if skill_state.save(home, session_id) {
        true
    } else {
        skill_state.injected_skills = prev_skills;
        skill_state.injected_skill_count = prev_count;
        skill_state.injected_skill_count_this_turn = prev_turn;
        skill_state.turn_epoch = prev_turn_epoch;
        false
    }
}
