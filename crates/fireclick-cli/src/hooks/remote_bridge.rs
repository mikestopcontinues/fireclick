use super::{
    ArchiveAckOutcome, BTreeMap, BTreeSet, CheckpointScanResult, CliError, Command,
    CompactionOutcome, CompactionTrigger, Duration, GROK_ADDITIONAL_CONTEXT_CAP, HookEventKind,
    HookTarget, Layer, MultiWorkspaceContext, NewSession, ObligationDiscovery, Path, PathBuf,
    SessionHookState, SessionSkillState, Stdio, TranscriptCompactionEvidence, TurnAdvanceMode,
    Value, canonical_prompt_hash, classify_transcript_ingest_outcome,
    collect_antigravity_transcript_evidence, collect_shared_checkpoint_obligations,
    delta_l0_enabled, detach_background_process_group, detect_new_antigravity_checkpoint_with_lens,
    direct_tool_targets_repo_config, direct_tool_targets_user_config, drain_grok_brief_committed,
    env, extract_brief_entry_key, extract_explicit_exec_cwd, extract_inline_stop_generation_id,
    extract_prompt_text, extract_shell_command_if_shell_tool, extract_tool_args, extract_tool_name,
    format_context_output, format_deny_output, format_pre_tool_advisory_output, fs,
    has_foreign_flag, has_pending_compaction, inspect_file_exists,
    inspect_multi_workspace_session_activity_ext, inspect_tool_workspace_paths,
    is_compaction_or_resume_event, is_mutating_file_tool, mark_foreign_flag,
    mark_sibling_taint_flag, mark_touched_flag, neutral_allow_output, payload_transcript_path,
    prune_stale_hook_states, prune_stale_staged_skills_by_epoch, push_staged_antigravity_update,
    reconcile_session_compaction, reconcile_stateless_early_return_compaction,
    reconcile_tool_event_transcript_compaction, record_inline_stop_commit,
    reset_session_brief_state_on_compaction, resolve_current_skill_epoch,
    resolve_inline_stop_new_turns, resolve_physical_workspace_root, resolve_sibling_worktree_paths,
    resolve_validated_manual_skill_reads, shell_command_mutates_fireclick_config,
    should_spawn_detached_worker, snapshot_fireclick_config_hashes, stop_output_with_ack,
    truncate_chars_safe,
};

pub(super) fn extract_remote_brief_alerts_digest(rb_text: &str) -> String {
    let mut alert_lines: Vec<&str> = Vec::new();
    let mut in_alert_section = false;
    let mut in_entry = false;

    for line in rb_text.lines() {
        let trimmed = line.trim();
        if line.starts_with("## ") || line.starts_with("# ") {
            in_entry = false;
            let low = trimmed.to_ascii_lowercase();
            in_alert_section = line.starts_with("## ")
                && (low.contains("contradiction")
                    || low.contains("conflict")
                    || low.contains("warning")
                    || low.contains("alert")
                    || low.contains("caution"));
            if in_alert_section {
                alert_lines.push(trimmed);
            }
            continue;
        }
        if in_alert_section {
            if !trimmed.is_empty() {
                alert_lines.push(trimmed);
            }
            continue;
        }
        if line.starts_with("- ") && extract_brief_entry_key(line).is_some() {
            in_entry = true;
            continue;
        }
        if !in_entry
            && (trimmed.starts_with("> [!")
                || trimmed.starts_with("[fc_")
                || trimmed.contains("[CONTRADICTION]")
                || trimmed.starts_with("WARNING:")
                || trimmed.starts_with("ALERT:"))
        {
            alert_lines.push(trimmed);
        }
    }

    if alert_lines.is_empty() {
        String::new()
    } else {
        fc_core::short_sha256_hex(&alert_lines.join("\n"))
    }
}

pub(super) fn parse_remote_brief_entry_blocks(rb_text: &str) -> Vec<(String, String)> {
    let mut order: Vec<String> = Vec::new();
    let mut blocks_by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut in_overflow_section = false;
    let mut cur_key: Option<String> = None;
    let mut cur_lines: Vec<&str> = Vec::new();

    let flush = |key_opt: &mut Option<String>,
                 lines: &mut Vec<&str>,
                 order: &mut Vec<String>,
                 map: &mut BTreeMap<String, Vec<String>>| {
        if let Some(key) = key_opt.take() {
            let block = lines.join("\n").trim_end().to_string();
            if !block.is_empty() {
                if !map.contains_key(&key) {
                    order.push(key.clone());
                }
                map.entry(key).or_default().push(block);
            }
        }
        lines.clear();
    };

    for line in rb_text.lines() {
        if line.starts_with("## ") || line.starts_with("# ") {
            flush(&mut cur_key, &mut cur_lines, &mut order, &mut blocks_by_key);
            in_overflow_section = line.trim_end().eq_ignore_ascii_case("## Also in store");
            continue;
        }
        if in_overflow_section {
            continue;
        }
        if line.starts_with("- ") {
            if let Some(key) = extract_brief_entry_key(line) {
                flush(&mut cur_key, &mut cur_lines, &mut order, &mut blocks_by_key);
                cur_key = Some(key);
                cur_lines.push(line);
                continue;
            }
            if line.starts_with("- ... (") {
                flush(&mut cur_key, &mut cur_lines, &mut order, &mut blocks_by_key);
                continue;
            }
        }
        if cur_key.is_some() {
            cur_lines.push(line);
        }
    }
    flush(&mut cur_key, &mut cur_lines, &mut order, &mut blocks_by_key);

    order
        .into_iter()
        .filter_map(|k| blocks_by_key.remove(&k).map(|parts| (k, parts.join("\n"))))
        .collect()
}

/// Strictly extracts the string `"brief"` payload from a remote `/v1/space` `KbBrief` response,
/// rejecting wrong `SkillOut` variants, missing `"brief"`, or non-string `"brief"` fields (R14-M3).
pub(super) fn extract_remote_kb_brief(out: &crate::ops::SkillOut) -> Option<&str> {
    if let crate::ops::SkillOut::KbBrief(val) = out {
        val.get("brief").and_then(Value::as_str)
    } else {
        None
    }
}

/// Applies entry-level delta filtering for remote mount briefs so subsequent turns emit only
/// newly ranked or modified entries (`# Knowledge Brief Delta`) rather than re-dumping the full
/// remote brief on every prompt. Falls back to the full remote brief whenever no entry blocks
/// parsed or non-entry `## Contradictions` / alert banners changed, and records ONLY entries
/// actually delivered (never skipped overflow).
pub(super) fn apply_remote_brief_delta(
    state: &mut SessionHookState,
    rb_text: &str,
    is_session_start: bool,
    is_compaction_or_resume: bool,
) -> Option<String> {
    const MAX_REMOTE_DELTA_ITEMS: usize = 8;
    const MAX_REMOTE_DELTA_CHARS: usize = 2_400;

    let rb_fp = format!("remote:{}", fc_core::short_sha256_hex(rb_text));
    let parsed_blocks = parse_remote_brief_entry_blocks(rb_text);
    let alerts_digest = extract_remote_brief_alerts_digest(rb_text);

    if !delta_l0_enabled()
        || is_session_start
        || is_compaction_or_resume
        || !state.initial_brief_delivered
    {
        if is_session_start || is_compaction_or_resume {
            state.remote_surfaced_entries.clear();
        }
        for (key, block) in &parsed_blocks {
            state
                .remote_surfaced_entries
                .insert(key.clone(), fc_core::short_sha256_hex(block));
        }
        state.remote_alerts_digest = Some(alerts_digest);
        state.initial_brief_delivered = true;
        state.last_brief_digest = Some(rb_fp);
        return Some(rb_text.to_string());
    }

    if state.last_brief_digest.as_deref() == Some(rb_fp.as_str()) {
        return None;
    }

    let alerts_changed = state.remote_alerts_digest.as_deref() != Some(alerts_digest.as_str());
    if parsed_blocks.is_empty() || alerts_changed {
        for (key, block) in &parsed_blocks {
            state
                .remote_surfaced_entries
                .insert(key.clone(), fc_core::short_sha256_hex(block));
        }
        state.remote_alerts_digest = Some(alerts_digest);
        state.last_brief_digest = Some(rb_fp);
        return Some(rb_text.to_string());
    }

    let mut changed: Vec<(String, String, String)> = Vec::new();
    for (key, block) in parsed_blocks {
        let block_hash = fc_core::short_sha256_hex(&block);
        if state.remote_surfaced_entries.get(&key).map(String::as_str) != Some(block_hash.as_str())
        {
            changed.push((key, block_hash, block));
        }
    }

    if changed.is_empty() {
        state.last_brief_digest = Some(rb_fp);
        return None;
    }

    let mut out = String::from("# Knowledge Brief Delta\n");
    let mut emitted = 0usize;
    let total_changed = changed.len();
    for (key, block_hash, block) in changed {
        if emitted >= MAX_REMOTE_DELTA_ITEMS
            || (emitted > 0 && out.chars().count() + block.chars().count() > MAX_REMOTE_DELTA_CHARS)
        {
            break;
        }
        out.push_str(&block);
        out.push('\n');
        state.remote_surfaced_entries.insert(key, block_hash);
        emitted += 1;
    }
    let remaining = total_changed.saturating_sub(emitted);
    if remaining > 0 {
        // Keep `last_brief_digest` unset so undelivered overflow entries are NOT masked if the
        // same remote brief repeats on the next turn.
        state.last_brief_digest = None;
        out.push_str(&format!(
            "- ... (+{remaining} more newly ranked/updated entries; run `fc_search({{ target:'kb' }})` to inspect)\n"
        ));
    } else {
        state.last_brief_digest = Some(rb_fp);
    }
    Some(out.trim_end().to_string())
}

/// Dedicated zero-local-AppRuntime hook path for trusted remote-mounted workspaces.
/// Never opens local `store.db`, never runs local projection import/export, and never falls back
/// to mutating local project SQLite on remote timeouts.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_trusted_remote_hook(
    home: &fc_core::FireclickHome,
    cfg: &fc_core::ResolvedConfig,
    invocation_cwd: &Path,
    target: HookTarget,
    event_kind: HookEventKind,
    raw_event_name: &str,
    session_id: &str,
    payload: &Value,
    multi_workspace_ctx: Option<&MultiWorkspaceContext>,
) -> Result<Option<String>, CliError> {
    let _harness_guard = crate::runtime::push_active_harness_override(match target {
        HookTarget::ClaudeCode => "claude-code",
        HookTarget::Codex => "codex",
        HookTarget::Grok => "grok",
        HookTarget::Antigravity => "antigravity",
        HookTarget::Pi => "pi",
    });

    let has_knowledge = cfg.layers.contains(&Layer::Knowledge);
    let has_tasks = cfg.layers.contains(&Layer::Tasks);
    let has_workflow = cfg.layers.contains(&Layer::Workflow);
    if !has_knowledge && !has_tasks && !has_workflow {
        reconcile_stateless_early_return_compaction(
            home,
            &cfg.skills,
            target,
            event_kind,
            raw_event_name,
            session_id,
            payload,
        );
        return Ok(neutral_allow_output(target, event_kind));
    }

    let Some(ref raw_url) = cfg.backend.url else {
        return Ok(neutral_allow_output(target, event_kind));
    };

    let (mut state, _remote_state_lock) = SessionHookState::load_locked(
        &cfg.workspace.store_dir,
        &cfg.workspace.workspace_root,
        session_id,
    );

    match event_kind {
        HookEventKind::SessionStart | HookEventKind::TurnStart => {
            let is_session_start = event_kind == HookEventKind::SessionStart;
            let prompt = extract_prompt_text(payload);
            if let Some(ref p_text) = prompt
                && let Some(p_hash) = canonical_prompt_hash(p_text)
            {
                state.last_prompt_hash = Some(p_hash);
                state.last_prompt = Some(fc_core::redact_secrets(p_text));
            }
            if target == HookTarget::Grok && is_session_start {
                if is_compaction_or_resume_event(payload, raw_event_name) {
                    let no_manual = BTreeSet::new();
                    match reconcile_session_compaction(
                        home,
                        session_id,
                        CompactionTrigger::Explicit,
                        &TranscriptCompactionEvidence::default(),
                        prompt.as_deref(),
                        TurnAdvanceMode::NotTurnStart,
                        &no_manual,
                    ) {
                        CompactionOutcome::CommittedNew { epoch }
                        | CompactionOutcome::DuplicateCheckpoint { epoch, .. }
                        | CompactionOutcome::NotCompaction { epoch, .. } => {
                            reset_session_brief_state_on_compaction(&mut state);
                            prune_stale_staged_skills_by_epoch(&mut state, epoch);
                        }
                        CompactionOutcome::PersistFailed { .. } => {
                            // Withhold, never discard, staged skills while epoch is unresolved.
                            reset_session_brief_state_on_compaction(&mut state);
                        }
                    }
                }
                let _ = state.save(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
                return Ok(None);
            }
            let explicit_compaction = is_compaction_or_resume_event(payload, raw_event_name);
            let inv_num = payload
                .get("invocationNum")
                .or_else(|| payload.get("invocation_num"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let turn_mode = TurnAdvanceMode::from_hook(target, is_session_start, inv_num);
            let prev_cp_offset = state.last_checkpoint_offset;
            let prev_cp_inode = state.last_checkpoint_inode;
            let prev_cp_tail_hash = state.last_checkpoint_tail_hash.clone();
            let tp_buf = (target == HookTarget::Antigravity)
                .then(|| payload_transcript_path(payload))
                .flatten();
            let tp_ref = tp_buf.as_deref();
            let (obligations, obligations_indeterminate) = if tp_ref.is_some() {
                match collect_shared_checkpoint_obligations(home, session_id, tp_ref) {
                    ObligationDiscovery::Complete(ob) => (Some(ob), false),
                    ObligationDiscovery::Indeterminate => (None, true),
                }
            } else {
                (None, false)
            };
            let scan = if tp_ref.is_some() && !obligations_indeterminate {
                detect_new_antigravity_checkpoint_with_lens(
                    payload,
                    &mut state.last_checkpoint_offset,
                    &mut state.last_checkpoint_inode,
                    &mut state.last_checkpoint_tail_hash,
                    obligations.as_ref(),
                )
            } else {
                CheckpointScanResult::default()
            };
            let mut checkpoint_offset_changed = scan.state_changed;
            let transcript_evidence = if tp_ref.is_some() && !obligations_indeterminate {
                collect_antigravity_transcript_evidence(
                    payload,
                    scan,
                    explicit_compaction,
                    obligations.as_ref(),
                )
            } else {
                TranscriptCompactionEvidence::default()
            };
            let trigger =
                CompactionTrigger::from_hook(target, is_session_start, explicit_compaction);
            let has_session_file =
                inspect_file_exists(&SessionSkillState::path(home, session_id)).unwrap_or(true);
            let has_pending = has_pending_compaction(home, session_id);
            let should_reconcile_turn = turn_mode.is_turn_start()
                && (cfg.skills.auto_inject || has_session_file || has_pending);
            let needs_reconcile = explicit_compaction
                || !transcript_evidence.observed_complete_cps.is_empty()
                || transcript_evidence.has_transcript
                || should_reconcile_turn
                || has_pending;
            let remote_compaction_outcome = if obligations_indeterminate {
                CompactionOutcome::PersistFailed { observed_epoch: 0 }
            } else if needs_reconcile {
                let no_manual = BTreeSet::new();
                reconcile_session_compaction(
                    home,
                    session_id,
                    trigger,
                    &transcript_evidence,
                    prompt.as_deref(),
                    turn_mode,
                    &no_manual,
                )
            } else {
                match resolve_current_skill_epoch(home, session_id) {
                    Ok(epoch) => CompactionOutcome::NotCompaction {
                        epoch,
                        advanced_turn: false,
                    },
                    Err(()) => CompactionOutcome::PersistFailed { observed_epoch: 0 },
                }
            };
            let is_new_compaction = matches!(
                remote_compaction_outcome,
                CompactionOutcome::CommittedNew { .. }
            );
            let is_compaction_or_resume = explicit_compaction || is_new_compaction;
            let mut remote_resolved_epoch: Option<u64> = None;
            match remote_compaction_outcome {
                CompactionOutcome::CommittedNew { epoch } => {
                    remote_resolved_epoch = Some(epoch);
                    reset_session_brief_state_on_compaction(&mut state);
                    prune_stale_staged_skills_by_epoch(&mut state, epoch);
                }
                CompactionOutcome::DuplicateCheckpoint { epoch, .. }
                | CompactionOutcome::NotCompaction { epoch, .. } => {
                    remote_resolved_epoch = Some(epoch);
                    if is_compaction_or_resume {
                        reset_session_brief_state_on_compaction(&mut state);
                    }
                    prune_stale_staged_skills_by_epoch(&mut state, epoch);
                }
                CompactionOutcome::PersistFailed { .. } => {
                    // Never acknowledge an uncommitted checkpoint cursor; withhold (retain)
                    // staged skills until epoch reconciliation succeeds.
                    state.last_checkpoint_offset = prev_cp_offset;
                    state.last_checkpoint_inode = prev_cp_inode;
                    state.last_checkpoint_tail_hash = prev_cp_tail_hash;
                    checkpoint_offset_changed = false;
                    if is_compaction_or_resume {
                        reset_session_brief_state_on_compaction(&mut state);
                    }
                }
            }
            let needs_post_compaction_brief =
                remote_resolved_epoch.is_some_and(|ep| ep > state.last_brief_compaction_epoch);
            if needs_post_compaction_brief {
                reset_session_brief_state_on_compaction(&mut state);
            }
            if !has_knowledge && !has_tasks {
                if let Some(ep) = remote_resolved_epoch {
                    state.last_brief_compaction_epoch = state.last_brief_compaction_epoch.max(ep);
                }
                if is_compaction_or_resume
                    || checkpoint_offset_changed
                    || needs_post_compaction_brief
                {
                    let _ = state.save(
                        &cfg.workspace.store_dir,
                        &cfg.workspace.workspace_root,
                        session_id,
                    );
                }
                return Ok(neutral_allow_output(target, event_kind));
            }
            if target == HookTarget::Antigravity
                && !is_session_start
                && !is_new_compaction
                && !needs_post_compaction_brief
                && inv_num > 0
            {
                if checkpoint_offset_changed {
                    state.save(
                        &cfg.workspace.store_dir,
                        &cfg.workspace.workspace_root,
                        session_id,
                    );
                }
                return Ok(Some("{}".to_string()));
            }
            if !is_session_start {
                state.turn_epoch = state.turn_epoch.saturating_add(1);
            }
            let query_str = prompt.as_deref().unwrap_or("");
            let mut refreshed_remote_guardrails: Option<Vec<fc_core::Entry>> = None;
            let remote_attempt = crate::backend::RemoteSpaceAdapter::new(
                home.clone(),
                raw_url,
                cfg.layers.clone(),
                cfg.docs.enabled,
                std::time::Duration::from_millis(1_200),
            )
            .and_then(|mut rb| {
                use crate::backend::SpaceAdapter as _;
                let brief_out = rb.execute(
                    &crate::backend::ExecutionContext::agent(),
                    crate::ops::SkillOp::KbBrief {
                        query: query_str.to_string(),
                        files: Vec::new(),
                        role: None,
                        task_id: None,
                        lens: None,
                        max_tokens: 1_200,
                        stream: None,
                        holder: None,
                        audience: None,
                    },
                )?;
                if let Ok(crate::ops::SkillOut::KbQuery(q_val)) = rb.execute(
                    &crate::backend::ExecutionContext::agent(),
                    crate::ops::SkillOp::KbQuery {
                        query: String::new(),
                        kind: None,
                        mode: None,
                        anchor: None,
                        scope: Some("project".to_string()),
                        project: None,
                        tags: Vec::new(),
                        files: Vec::new(),
                        limit: 100,
                        include_drifted: true,
                        rerank: Some(false),
                    },
                ) && let Some(arr) = q_val.get("entries")
                    && let Ok(entries) = serde_json::from_value::<Vec<fc_core::Entry>>(arr.clone())
                {
                    let active_guardrails: Vec<fc_core::Entry> = entries
                        .into_iter()
                        .filter(|e| {
                            e.status == fc_core::EntryStatus::Active
                                && e.rule_effect.is_active_guardrail()
                        })
                        .collect();
                    refreshed_remote_guardrails = Some(active_guardrails);
                }
                Ok(brief_out)
            });
            if let Some(grs) = refreshed_remote_guardrails {
                state.cached_remote_guardrails = grs;
            }

            let (mut brief, remote_brief_ok) = if let Ok(out) = remote_attempt
                && let Some(rb_text) = extract_remote_kb_brief(&out)
            {
                let Some(delivered) = apply_remote_brief_delta(
                    &mut state,
                    rb_text,
                    is_session_start,
                    is_compaction_or_resume || needs_post_compaction_brief,
                ) else {
                    if let Some(ep) = remote_resolved_epoch {
                        state.last_brief_compaction_epoch =
                            state.last_brief_compaction_epoch.max(ep);
                    }
                    state.save(
                        &cfg.workspace.store_dir,
                        &cfg.workspace.workspace_root,
                        session_id,
                    );
                    return Ok(neutral_allow_output(target, HookEventKind::TurnStart));
                };
                (delivered, true)
            } else {
                // Read-only warning on remote failure: NEVER fall back to opening local SQLite or
                // exporting stale local projections, and NEVER advance `last_brief_compaction_epoch`
                // until a real remote brief is retrieved and delivered (R13-M1).
                (
                    format!(
                        "[fc_remote_warning] Remote workspace backend ({raw_url}) unreachable within 1200ms hook budget; local fallback suppressed to avoid stale split-brain state. Run `fireclick auth login --remote {raw_url}` or check connectivity."
                    ),
                    false,
                )
            };

            if let Some(ctx) = multi_workspace_ctx
                && ctx.roots.len() > 1
            {
                let root_list = ctx
                    .roots
                    .iter()
                    .map(|r| r.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                let notice = format!(
                    "[fc_multi_workspace] Multiple workspaces attached ([{root_list}]). Brief below is scoped to remote workspace `{}`; always pass explicit `cwd` on fireclick MCP calls so memories and tasks stay strictly isolated per workspace.\n\n",
                    cfg.workspace.workspace_root.display()
                );
                brief = format!("{notice}{brief}");
            }

            if remote_brief_ok && let Some(ep) = remote_resolved_epoch {
                state.last_brief_compaction_epoch = state.last_brief_compaction_epoch.max(ep);
            }

            if target == HookTarget::Grok {
                state.staged_grok_brief =
                    Some(truncate_chars_safe(&brief, GROK_ADDITIONAL_CONTEXT_CAP));
                let _ = state.save(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
                return Ok(None);
            }
            state.save(
                &cfg.workspace.store_dir,
                &cfg.workspace.workspace_root,
                session_id,
            );
            let event_label = if raw_event_name.is_empty() {
                if is_session_start {
                    "SessionStart"
                } else {
                    "UserPromptSubmit"
                }
            } else {
                raw_event_name
            };
            Ok(format_context_output(target, event_label, &brief))
        }
        HookEventKind::PreToolUse => {
            let no_manual = BTreeSet::new();
            let (_, mut state_dirty) = reconcile_tool_event_transcript_compaction(
                home, target, session_id, payload, &mut state, &no_manual,
            );
            let tool_name = extract_tool_name(payload);
            let tool_args = extract_tool_args(payload);
            let expanded_mounts = fc_core::expand_mount_roots(&cfg.mounts, &|k| env::var(k).ok());
            let checked = inspect_tool_workspace_paths(
                &cfg.workspace.workspace_root,
                invocation_cwd,
                extract_explicit_exec_cwd(payload).as_deref(),
                tool_args,
                multi_workspace_ctx.map(|c| c.roots.as_slice()),
                &expanded_mounts,
            );
            let primary_paths = checked.in_workspace;
            if (!primary_paths.is_empty() || checked.touched_workspace_via_cmd)
                && !state.ever_touched_workspace
            {
                state.ever_touched_workspace = true;
                state_dirty = true;
                mark_touched_flag(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
            }
            if checked.saw_foreign_path {
                mark_foreign_flag(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
                if !state.foreign_workspace_touched {
                    state.foreign_workspace_touched = true;
                    state_dirty = true;
                }
            }
            let mutating = is_mutating_file_tool(&tool_name, tool_args);

            // Expand verified sibling Git worktree targets BEFORE `.fireclick/config*.toml`
            // protection and machine-local global user Block guardrails while keeping
            // `checked.saw_foreign_path` and `state.edited_files` isolated to the primary root.
            let sibling_wt_hits: Vec<(PathBuf, String)> = if cfg.workspace.is_git_repo
                && (checked.saw_foreign_path || primary_paths.is_empty())
            {
                resolve_sibling_worktree_paths(
                    &cfg.workspace.workspace_root,
                    invocation_cwd,
                    extract_explicit_exec_cwd(payload).as_deref(),
                    tool_args,
                    &expanded_mounts,
                )
            } else {
                Vec::new()
            };
            let has_any_targets = !primary_paths.is_empty() || !sibling_wt_hits.is_empty();

            // Protect `.fireclick/config*.toml`, global `~/.agents/fireclick/config.toml`,
            // projection stores, and Fireclick provenance env vars from direct agent tampering
            // across primary checkout and sibling worktrees.
            let user_cfg_path = home.config_path();
            let stores_root = home.as_path().join("stores");
            let user_proj_path = cfg.user_projection_path.as_deref();
            let proj_dir = cfg.projection.dir.as_str();
            let shell_cmd = extract_shell_command_if_shell_tool(&tool_name, tool_args);
            let effective_shell_cwd =
                extract_explicit_exec_cwd(payload).unwrap_or_else(|| invocation_cwd.to_path_buf());
            if cfg.guardrails.enforce_blocks
                && let Some(ref shell_cmd) = shell_cmd
            {
                if let Some(spoofed_var) =
                    super::guardrails::shell_command_spoofs_fireclick_caller_or_flags(shell_cmd)
                {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    let reason = format!(
                        "[fc_guardrail] Blocked shell attempt to bypass Fireclick provenance or admin control `{spoofed_var}`: agents cannot escalate to `human` caller origin, invoke internal/config mutators, or disable security invariants."
                    );
                    return Ok(Some(format_deny_output(target, &reason)));
                }
                if let Some(cfg_path) =
                    shell_command_mutates_fireclick_config(shell_cmd, Some(&user_cfg_path))
                {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    let reason = format!(
                        "[fc_guardrail] Blocked shell mutation targeting protected configuration file `{cfg_path}`: repository configuration and guardrails must be updated by the user or `fireclick config`."
                    );
                    return Ok(Some(format_deny_output(target, &reason)));
                }
                if let Some(proj_hit) = super::guardrails::shell_command_mutates_projection_store(
                    shell_cmd,
                    &cfg.workspace.workspace_root,
                    &effective_shell_cwd,
                    proj_dir,
                    user_proj_path,
                ) {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    let reason = format!(
                        "[fc_guardrail] Blocked shell mutation targeting Fireclick projection store `{proj_hit}`: agents must update knowledge and tasks via `fc_batch` / `fireclick kb` (never by directly editing projection files)."
                    );
                    return Ok(Some(format_deny_output(target, &reason)));
                }
                if let Some(db_hit) = super::guardrails::shell_command_mutates_sqlite_store(
                    shell_cmd,
                    &cfg.workspace.store_dir,
                    &stores_root,
                ) {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    let reason = format!(
                        "[fc_guardrail] Blocked shell mutation targeting Fireclick SQLite store `{db_hit}`: agents must mutate state only through `fc_batch` / `fireclick kb`."
                    );
                    return Ok(Some(format_deny_output(target, &reason)));
                }
                if snapshot_fireclick_config_hashes(
                    &cfg.workspace.workspace_root,
                    &user_cfg_path,
                    &mut state,
                ) {
                    state_dirty = true;
                }
            }
            if mutating && cfg.guardrails.enforce_blocks {
                if let Some(rel_path) = direct_tool_targets_repo_config(
                    Some(tool_args),
                    invocation_cwd,
                    &primary_paths,
                    &sibling_wt_hits,
                ) {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    let reason = format!(
                        "[fc_guardrail] Blocked direct agent edit to protected configuration file `{rel_path}`: repository configuration and guardrails must be updated by the user or `fireclick config`."
                    );
                    return Ok(Some(format_deny_output(target, &reason)));
                }
                if direct_tool_targets_user_config(Some(tool_args), invocation_cwd, &user_cfg_path)
                {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    let reason = "[fc_guardrail] Blocked direct agent edit to protected user configuration file `config.toml`: global configuration and guardrails must be updated by the user or `fireclick config`.".to_string();
                    return Ok(Some(format_deny_output(target, &reason)));
                }
                if let Some(proj_hit) = super::guardrails::direct_tool_targets_projection_store(
                    Some(tool_args),
                    invocation_cwd,
                    &primary_paths,
                    &sibling_wt_hits,
                    proj_dir,
                    user_proj_path,
                ) {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    let reason = format!(
                        "[fc_guardrail] Blocked direct agent edit to Fireclick projection store `{proj_hit}`: agents must update knowledge and tasks via `fc_batch` / `fireclick kb` (never by directly editing projection files)."
                    );
                    return Ok(Some(format_deny_output(target, &reason)));
                }
                if super::guardrails::direct_tool_targets_sqlite_store(
                    Some(tool_args),
                    invocation_cwd,
                    &cfg.workspace.store_dir,
                    &stores_root,
                ) {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    let reason = "[fc_guardrail] Blocked direct agent edit to Fireclick SQLite store: agents must mutate state only through `fc_batch` / `fireclick kb`.".to_string();
                    return Ok(Some(format_deny_output(target, &reason)));
                }
            }

            // Evaluate BOTH cached remote project guardrails AND machine-local global user
            // guardrails (`tool:`, `cmd:`/`action:`, frozen-path shell writes, and `freeze_paths`
            // file edits) across BOTH primary checkout and verified sibling worktrees.
            let mut advisories: Vec<String> = Vec::new();
            let mut combined_rules: Vec<fc_core::Entry> = state.cached_remote_guardrails.clone();
            if cfg.memory.enforce_global_guardrails
                && cfg.workspace.user_store_db_path.is_file()
                && let Ok(user_store) =
                    fc_core::KnowledgeStore::open_read_only(&cfg.workspace.user_store_db_path)
                && let Ok(global_rules) = user_store.list_active_guardrail_rules()
            {
                combined_rules.extend(global_rules);
            }
            if !combined_rules.is_empty() {
                let det_ctx = super::guardrails::DeterministicGuardrailCtx {
                    tool_name: &tool_name,
                    tool_args,
                    shell_cmd: shell_cmd.as_deref(),
                    workspace_root: &cfg.workspace.workspace_root,
                    effective_shell_cwd: &effective_shell_cwd,
                    enforce_blocks: cfg.guardrails.enforce_blocks,
                };
                if let Some(deny_reason) =
                    super::guardrails::evaluate_deterministic_tool_and_shell_guardrails(
                        &combined_rules,
                        &det_ctx,
                        &mut advisories,
                    )
                {
                    if state_dirty {
                        state.save(
                            &cfg.workspace.store_dir,
                            &cfg.workspace.workspace_root,
                            session_id,
                        );
                    }
                    return Ok(Some(format_deny_output(target, &deny_reason)));
                }
                if mutating && has_any_targets {
                    for rel_path in primary_paths
                        .iter()
                        .map(String::as_str)
                        .chain(sibling_wt_hits.iter().map(|(_, rel)| rel.as_str()))
                    {
                        if let Some(deny_reason) =
                            super::guardrails::evaluate_frozen_file_edit_guardrails(
                                &combined_rules,
                                rel_path,
                                cfg.guardrails.enforce_blocks,
                                &mut advisories,
                            )
                        {
                            if state_dirty {
                                state.save(
                                    &cfg.workspace.store_dir,
                                    &cfg.workspace.workspace_root,
                                    session_id,
                                );
                            }
                            return Ok(Some(format_deny_output(target, &deny_reason)));
                        }
                    }
                }
            }

            if mutating && !primary_paths.is_empty() {
                for rel_path in &primary_paths {
                    if !rel_path.is_empty() {
                        state.edited_files.insert(rel_path.clone());
                        state_dirty = true;
                    }
                }
            }
            if target == HookTarget::Antigravity && !advisories.is_empty() {
                let joined = advisories.join("\n\n");
                push_staged_antigravity_update(&mut state.staged_antigravity_updates, &joined);
                state_dirty = true;
            }
            if state_dirty {
                state.save(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
            }

            // Deliver any staged Grok brief on the first allowed PreToolUse ONLY after lock-owned
            // persistence succeeds so a write failure or contention never replays or drops it.
            if target == HookTarget::Grok
                && let Some(staged) = drain_grok_brief_committed(
                    home,
                    &cfg.skills,
                    &mut state,
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                )
            {
                advisories.insert(0, staged);
            }
            if advisories.is_empty() || target == HookTarget::Antigravity {
                return Ok(neutral_allow_output(target, HookEventKind::PreToolUse));
            }
            let joined = advisories.join("\n\n");
            let capped = if target == HookTarget::Grok {
                truncate_chars_safe(&joined, GROK_ADDITIONAL_CONTEXT_CAP)
            } else {
                joined
            };
            Ok(Some(format_pre_tool_advisory_output(target, &capped)))
        }
        HookEventKind::PostToolUse => {
            let manual_read_skills =
                resolve_validated_manual_skill_reads(home, &cfg.skills, payload);
            let (_, mut state_dirty) = reconcile_tool_event_transcript_compaction(
                home,
                target,
                session_id,
                payload,
                &mut state,
                &manual_read_skills,
            );
            let tool_args = extract_tool_args(payload);
            let expanded_mounts = fc_core::expand_mount_roots(&cfg.mounts, &|k| env::var(k).ok());
            let checked = inspect_tool_workspace_paths(
                &cfg.workspace.workspace_root,
                invocation_cwd,
                extract_explicit_exec_cwd(payload).as_deref(),
                tool_args,
                multi_workspace_ctx.map(|c| c.roots.as_slice()),
                &expanded_mounts,
            );
            if !checked.in_workspace.is_empty() || checked.touched_workspace_via_cmd {
                if !state.ever_touched_workspace {
                    state.ever_touched_workspace = true;
                    state_dirty = true;
                }
                mark_touched_flag(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
                for rel_path in checked.in_workspace {
                    if !rel_path.is_empty() {
                        state.surfaced_files.insert(rel_path);
                        state_dirty = true;
                    }
                }
            }
            if checked.saw_foreign_path {
                mark_foreign_flag(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
                if !state.foreign_workspace_touched {
                    state.foreign_workspace_touched = true;
                    state_dirty = true;
                }
            }
            if state_dirty {
                state.save(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
            }
            Ok(neutral_allow_output(target, HookEventKind::PostToolUse))
        }
        HookEventKind::Stop => {
            let require_archive_ack = payload
                .get("require_archive_ack")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let stop_active = payload
                .get("stop_hook_active")
                .or_else(|| payload.get("stopHookActive"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if stop_active || !has_knowledge {
                return Ok(stop_output_with_ack(
                    target,
                    require_archive_ack,
                    ArchiveAckOutcome::Disabled,
                    None,
                ));
            }
            // R4-H1 + R5-H1 + R6-C1 + R6-H1 + R6-H2: Enforce multi-workspace, payload-membership,
            // and race-free foreign-flag disclosure eligibility at the remote disclosure boundary!
            if let Err(reason) = is_remote_stop_push_allowed(
                &cfg.workspace.workspace_root,
                &cfg.workspace.store_dir,
                &state,
                multi_workspace_ctx,
                session_id,
            ) {
                append_remote_sync_error_log(
                    &cfg.workspace.store_dir,
                    &format!("blocked remote L2 push for session={session_id}: {reason}"),
                );
                return Ok(stop_output_with_ack(
                    target,
                    require_archive_ack,
                    ArchiveAckOutcome::Disabled,
                    None,
                ));
            }
            let sess_title = payload
                .get("title")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .or_else(|| {
                    state
                        .last_prompt
                        .as_deref()
                        .map(|p| truncate_chars_safe(p, 80))
                })
                .map(|t| fc_core::redact_secrets(&t));
            let build_meta = || {
                let mut meta = NewSession::work(
                    session_id.to_string(),
                    cfg.workspace.project_id.clone(),
                    target.harness_id(),
                );
                meta.title.clone_from(&sess_title);
                meta
            };
            let dest_url = fc_core::normalize_remote_base_url(raw_url);
            let ws_key = fc_core::canonical_workspace_key(&cfg.workspace.workspace_root);
            let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
            let transcript_path = payload
                .get("transcript_path")
                .or_else(|| payload.get("transcriptPath"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Path::new)
                .filter(|p| p.is_file());

            let stop_generation_id = extract_inline_stop_generation_id(payload);
            let generation_key = stop_generation_id.as_deref().map(|g| format!("gen:{g}"));
            let mut generation_committed_in_tx = false;
            let mut archive_outcome: Option<ArchiveAckOutcome> = None;
            let mut handled_by_transcript = false;
            if let Some(tp) = transcript_path {
                match sessions.ingest_transcript_incremental_with_remote_outbox(
                    build_meta(),
                    tp,
                    &ws_key,
                    &dest_url,
                    generation_key.as_deref(),
                ) {
                    Ok(inc) => {
                        let (handled, outcome) = classify_transcript_ingest_outcome(&inc);
                        handled_by_transcript = handled;
                        archive_outcome = outcome;
                        if !inc.ingested_turns.is_empty() && generation_key.is_some() {
                            generation_committed_in_tx = true;
                        }
                    }
                    Err(err) => {
                        append_remote_sync_error_log(
                            &cfg.workspace.store_dir,
                            &format!(
                                "remote stop atomic transcript+outbox enqueue rolled back for session={session_id}: {err}"
                            ),
                        );
                        // Cursor stayed rolled back inside SQLite; next Stop retries cleanly.
                        handled_by_transcript = true;
                        archive_outcome = Some(ArchiveAckOutcome::Failed);
                    }
                }
            }
            if !handled_by_transcript {
                let plan = resolve_inline_stop_new_turns(&sessions, session_id, payload, &state);
                if plan.turns.is_empty() {
                    archive_outcome = Some(if plan.already_committed {
                        ArchiveAckOutcome::AlreadyCommitted
                    } else {
                        ArchiveAckOutcome::NoopEmpty
                    });
                } else {
                    let event_key_opt = plan
                        .dedup_key
                        .as_deref()
                        .filter(|k| k.starts_with("evt:") || k.starts_with("epoch:"));
                    // R7-M1 + R8-M2 + R7-H1a: Claim `event_key`, register `generation_key`, AND
                    // slice cumulative suffixes inside ONE `BEGIN IMMEDIATE` transaction alongside
                    // turn + outbox writes!
                    match sessions.ingest_inline_stop_with_remote_outbox(
                        build_meta(),
                        &plan.turns,
                        &ws_key,
                        &dest_url,
                        event_key_opt,
                        generation_key.as_deref(),
                        plan.commit_mode,
                    ) {
                        Ok(Some(_)) => {
                            if generation_key.is_some() {
                                generation_committed_in_tx = true;
                            }
                            record_inline_stop_commit(
                                &mut state,
                                plan.dedup_key,
                                plan.confirmed_cumulative,
                            );
                            state.save(
                                &cfg.workspace.store_dir,
                                &cfg.workspace.workspace_root,
                                session_id,
                            );
                            archive_outcome = Some(ArchiveAckOutcome::Committed);
                        }
                        Ok(None) => {
                            archive_outcome = Some(ArchiveAckOutcome::AlreadyCommitted);
                        }
                        Err(err) => {
                            archive_outcome = Some(ArchiveAckOutcome::Failed);
                            append_remote_sync_error_log(
                                &cfg.workspace.store_dir,
                                &format!(
                                    "remote stop inline enqueue failed for session={session_id}: {err}"
                                ),
                            );
                        }
                    }
                }
            }
            let mut archive_outcome = archive_outcome.unwrap_or(ArchiveAckOutcome::NoopEmpty);
            if archive_outcome != ArchiveAckOutcome::Failed
                && !generation_committed_in_tx
                && let Some(ref gen_id) = stop_generation_id
                && sessions
                    .ensure_inline_stop_generation_seq(session_id, gen_id)
                    .is_err()
            {
                archive_outcome = ArchiveAckOutcome::Failed;
            }
            prune_stale_hook_states(
                &cfg.workspace.store_dir,
                &cfg.workspace.workspace_root,
                session_id,
            );
            if archive_outcome != ArchiveAckOutcome::Failed
                && sessions
                    .count_remote_outbox_by_status_for_workspace(&ws_key, "pending")
                    .unwrap_or(0)
                    > 0
            {
                spawn_detached_remote_outbox_drain(&cfg.workspace.workspace_root);
            }
            Ok(stop_output_with_ack(
                target,
                require_archive_ack,
                archive_outcome,
                None,
            ))
        }
        HookEventKind::Unknown => Ok(neutral_allow_output(target, HookEventKind::Unknown)),
    }
}

/// Drains all pending rows for `cwd` from `<store_dir>/sessions.db`'s durable `remote_l2_outbox`
/// table in strict workspace-partitioned FIFO order using transactional owner-bound row leases
/// (R3-H10, R3-M2, R3-M3, R4-H6, R4-M7).
pub fn drain_remote_outbox_for_workspace(cwd: &Path) -> Result<(), CliError> {
    let home = fc_core::FireclickHome::resolve()?;
    let cfg = fc_core::ResolvedConfig::load_for_home(cwd, &home, &|k| env::var(k).ok())?;
    if cfg.backend.mode == fc_core::BackendMode::Remote
        && cfg.backend.url_trusted
        && let Some(ref raw_url) = cfg.backend.url
    {
        return drain_remote_outbox_for_cfg(&home, &cfg, raw_url);
    }
    let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
    let ws_key = fc_core::canonical_workspace_key(&cfg.workspace.workspace_root);
    let reason = format!(
        "workspace {} is no longer a trusted remote mount (mode={:?})",
        cfg.workspace.workspace_root.display(),
        cfg.backend.mode
    );
    let quarantined = sessions.quarantine_all_pending_remote_outbox(&ws_key, &reason)?;
    if quarantined > 0 {
        append_remote_sync_error_log(&cfg.workspace.store_dir, &reason);
    }
    Ok(())
}

pub(super) fn deliver_remote_outbox_row(
    home: &fc_core::FireclickHome,
    cfg: &fc_core::ResolvedConfig,
    raw_url: &str,
    row: &fc_core::RemoteOutboxRow,
) -> Result<(), CliError> {
    use crate::backend::{ExecutionContext, RemoteSpaceAdapter, SpaceAdapter};
    use crate::ops::SkillOp;

    if row.turns.is_empty() {
        return Ok(());
    }
    let redacted_turns = fc_core::redact_turns(&row.turns);
    let redacted_title = row.title.as_deref().map(fc_core::redact_secrets);
    let mut rb = RemoteSpaceAdapter::new(
        home.clone(),
        raw_url,
        cfg.layers.clone(),
        cfg.docs.enabled,
        std::time::Duration::from_secs(10),
    )?;
    rb.execute(
        &ExecutionContext::agent(),
        SkillOp::SessionsIngest {
            session_id: row.session_id.clone(),
            harness: row.harness.clone(),
            title: redacted_title,
            turns: redacted_turns,
            from_turn: Some(row.from_turn),
            delivery_id: Some(row.delivery_id.clone()),
        },
    )?;
    Ok(())
}

pub(super) fn drain_remote_outbox_for_cfg(
    home: &fc_core::FireclickHome,
    cfg: &fc_core::ResolvedConfig,
    raw_url: &str,
) -> Result<(), CliError> {
    const CLAIM_LEASE_SECS: i64 = 45;
    let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
    let ws_key = fc_core::canonical_workspace_key(&cfg.workspace.workspace_root);
    let owner_id = format!(
        "pid-{}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    );
    let mut busy_waits = 0u32;

    loop {
        match sessions.claim_next_remote_outbox_job(&ws_key, &owner_id, CLAIM_LEASE_SECS)? {
            fc_core::RemoteOutboxClaim::Empty => return Ok(()),
            fc_core::RemoteOutboxClaim::Busy => {
                busy_waits += 1;
                if busy_waits >= 30 {
                    // Another live worker actively holds an unexpired SQLite lease on the head row.
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            fc_core::RemoteOutboxClaim::Job(row) => {
                busy_waits = 0;
                // R4-H6 + R5-H6: Re-resolve originating workspace's current trusted destination
                // before EVERY network delivery, failing CLOSED on configuration resolution errors
                // (releasing claim cleanly for retry; NEVER falling back to stale `cfg`/`raw_url`!).
                let live_cfg = match fc_core::ResolvedConfig::load_for_home(
                    &cfg.workspace.workspace_root,
                    home,
                    &|k| env::var(k).ok(),
                ) {
                    Ok(c) => c,
                    Err(err) => {
                        let err_msg = format!(
                            "failed to revalidate workspace mount config before remote delivery: {err}"
                        );
                        let retained = sessions
                            .release_remote_outbox_job(row.seq, &owner_id, &err_msg)
                            .unwrap_or(false);
                        append_remote_sync_error_log(
                            &cfg.workspace.store_dir,
                            &format!(
                                "released remote outbox seq={} session={} (retained={retained}): {err_msg}",
                                row.seq, row.session_id
                            ),
                        );
                        return Err(CliError::Core(err));
                    }
                };
                let current_dest_opt = if live_cfg.backend.mode == fc_core::BackendMode::Remote
                    && live_cfg.backend.url_trusted
                {
                    live_cfg
                        .backend
                        .url
                        .as_deref()
                        .map(fc_core::normalize_remote_base_url)
                } else {
                    None
                };
                let row_dest = fc_core::normalize_remote_base_url(&row.destination_url);
                let Some(current_dest) = current_dest_opt else {
                    let reason = format!(
                        "[mount_removed] workspace '{}' is no longer a trusted remote mount",
                        cfg.workspace.workspace_root.display()
                    );
                    if !sessions.quarantine_remote_outbox_job(row.seq, &owner_id, &reason)? {
                        append_remote_sync_error_log(
                            &cfg.workspace.store_dir,
                            &format!(
                                "lost outbox lease before quarantining seq={} owner={owner_id}",
                                row.seq
                            ),
                        );
                        return Ok(());
                    }
                    append_remote_sync_error_log(
                        &cfg.workspace.store_dir,
                        &format!(
                            "quarantined remote outbox seq={} session={}: {reason}",
                            row.seq, row.session_id
                        ),
                    );
                    continue;
                };
                if row_dest != current_dest {
                    let reason = format!(
                        "[destination_mismatch] queued for '{row_dest}' but workspace is now mounted to '{current_dest}'"
                    );
                    if !sessions.quarantine_remote_outbox_job(row.seq, &owner_id, &reason)? {
                        append_remote_sync_error_log(
                            &cfg.workspace.store_dir,
                            &format!(
                                "lost outbox lease before quarantining mismatched seq={} owner={owner_id}",
                                row.seq
                            ),
                        );
                        return Ok(());
                    }
                    append_remote_sync_error_log(
                        &cfg.workspace.store_dir,
                        &format!(
                            "quarantined remote outbox seq={} session={}: {reason}",
                            row.seq, row.session_id
                        ),
                    );
                    continue;
                }
                let _ = raw_url;
                match deliver_remote_outbox_row(home, &live_cfg, &current_dest, &row) {
                    Ok(()) => {
                        if !sessions.complete_remote_outbox_job(row.seq, &owner_id)? {
                            append_remote_sync_error_log(
                                &cfg.workspace.store_dir,
                                &format!(
                                    "lost outbox lease before completing seq={} session={} owner={owner_id}; stopping drain",
                                    row.seq, row.session_id
                                ),
                            );
                            return Ok(());
                        }
                    }
                    Err(err) => {
                        let retained = sessions
                            .release_remote_outbox_job(row.seq, &owner_id, &err.to_string())
                            .unwrap_or(false);
                        if !retained {
                            append_remote_sync_error_log(
                                &cfg.workspace.store_dir,
                                &format!(
                                    "lost outbox lease before releasing failed seq={} session={} owner={owner_id}",
                                    row.seq, row.session_id
                                ),
                            );
                        }
                        append_remote_sync_error_log(
                            &cfg.workspace.store_dir,
                            &format!(
                                "sessions_ingest failed for session={} seq={} delivery_id={} url={}: {err}",
                                row.session_id, row.seq, row.delivery_id, current_dest
                            ),
                        );
                        // Preserve strict FIFO session order: stop draining on first delivery failure.
                        return Err(err);
                    }
                }
            }
        }
    }
}

pub(super) fn append_remote_sync_error_log(store_dir: &Path, message: &str) {
    let _ = fs::create_dir_all(store_dir);
    let log_path = store_dir.join("remote-sync.log");
    let ts = jiff::Timestamp::now();
    let line = format!("[{ts}] {message}\n");
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write as _;
        let _ = f.write_all(line.as_bytes());
    }
}

/// Spawns a detached background worker to drain durable pending rows from `sessions.db`'s
/// `remote_l2_outbox`. Spawning is purely an optimization: durable rows stay safely committed in
/// SQLite even if process lookup or spawning fails (R3-H10, R2-M9).
pub(super) fn spawn_detached_remote_outbox_drain(workspace_root: &Path) {
    if !should_spawn_detached_worker() {
        return;
    }
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.arg("worker")
        .arg("--drain-remote-outbox")
        .arg(workspace_root)
        .env("FIRECLICK_SUBPROCESS", "1")
        .env("FABRIKIT_KB_SUBPROCESS", "1")
        .env("FABRIKIT_PI_KB_SUBPROCESS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach_background_process_group(&mut cmd);
    let _ = cmd.spawn();
}

/// Marks a race-free sibling-workspace taint on every OTHER attached remote workspace whenever a
/// multi-workspace tool hook routes to `active_root` (R6-H1 + R6-H2 + R8-M4 + R9-H1).
/// Keyed by `(session_id, other_workspace_root)` with reason `"sibling_workspace:<active_root>"`
/// so two linked Git worktrees X and Y sharing one `store_dir`/`sessions.db` NEVER self-taint X
/// while still blocking Y (and blocking X if Y is also touched or independently tainted)!
pub(super) fn mark_foreign_on_other_remote_roots(
    roots: &[PathBuf],
    active_root: &Path,
    session_id: &str,
) {
    let Ok(home) = fc_core::FireclickHome::resolve() else {
        return;
    };
    let expanded_mounts = fc_core::load_expanded_mount_roots(&home, &|k| env::var(k).ok());
    let active_phys = resolve_physical_workspace_root(active_root, &expanded_mounts);
    for other in roots {
        let other_phys = resolve_physical_workspace_root(other, &expanded_mounts);
        if other_phys == active_phys {
            continue;
        }
        if let Ok(cfg) = fc_core::ResolvedConfig::load_for_home(other, &home, &|k| env::var(k).ok())
            && !cfg.workspace.is_global_user()
            && cfg.backend.mode == fc_core::BackendMode::Remote
        {
            let cfg_phys = fs::canonicalize(&cfg.workspace.workspace_root)
                .unwrap_or_else(|_| cfg.workspace.workspace_root.clone());
            if cfg_phys == active_phys {
                continue;
            }
            mark_sibling_taint_flag(
                &cfg.workspace.store_dir,
                &cfg_phys,
                &active_phys,
                session_id,
            );
        }
    }
}

/// Authoritative fail-closed remote Stop disclosure gate shared by `handle_trusted_remote_hook`
/// and `handle_stop` (R4-H1 + R5-H1 + R6-C1 + R6-H1 + R6-H2 + R9-H1).
pub(super) fn is_remote_stop_push_allowed(
    workspace_root: &Path,
    store_dir: &Path,
    state: &SessionHookState,
    multi_workspace_ctx: Option<&MultiWorkspaceContext>,
    session_id: &str,
) -> Result<(), String> {
    if state.foreign_workspace_touched || has_foreign_flag(store_dir, workspace_root, session_id) {
        return Err(
            "session touched a file or command outside this remote workspace; blocking cross-workspace transcript disclosure".to_string(),
        );
    }
    let Some(ctx) = multi_workspace_ctx else {
        return Ok(());
    };
    let canon_self =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    // R6-C1: If the harness payload explicitly declared workspace root(s), verify that the target
    // remote workspace is actually included in the harness's declared set!
    if !ctx.payload_roots.is_empty() || ctx.payload_has_unresolved_roots {
        let expanded_mounts = fc_core::FireclickHome::resolve()
            .map_or_default(|h| fc_core::load_expanded_mount_roots(&h, &|k| env::var(k).ok()));
        let payload_includes_self = ctx.payload_roots.iter().any(|r| {
            let cr = fs::canonicalize(r).unwrap_or_else(|_| r.clone());
            cr == canon_self
                || (cr.starts_with(&canon_self)
                    && resolve_physical_workspace_root(&cr, &expanded_mounts) == canon_self)
        });
        if !payload_includes_self {
            return Err(format!(
                "harness Stop payload workspace declaration does not include remote target '{}'; blocking cross-workspace transcript disclosure",
                canon_self.display()
            ));
        }
    }
    if !ctx.is_multi() {
        return Ok(());
    }
    if ctx.has_unresolved_roots {
        return Err(
            "multi-workspace session includes unresolved/unmounted sibling root(s); failing closed on remote L2 push".to_string(),
        );
    }
    let (_edited, touched, any_non_self_foreign) =
        inspect_multi_workspace_session_activity_ext(&ctx.roots, session_id, Some(&canon_self));
    if any_non_self_foreign {
        return Err(
            "multi-workspace session recorded cross-workspace tool activity; blocking remote L2 push"
                .to_string(),
        );
    }
    let sole_matching_root = touched.len() == 1
        && fs::canonicalize(&touched[0]).unwrap_or_else(|_| touched[0].clone()) == canon_self;
    if !sole_matching_root {
        return Err(format!(
            "multi-workspace touched roots ({}) do not uniquely match target '{}'",
            touched.len(),
            canon_self.display()
        ));
    }
    Ok(())
}
