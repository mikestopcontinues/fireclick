use super::{
    AppRuntime, BTreeMap, BTreeSet, CliError, Command, Entry, GROK_ADDITIONAL_CONTEXT_CAP,
    HookEventKind, HookTarget, Layer, Path, PathBuf, PendingTier1Skill, RuleEffect,
    SessionHookState, SessionSkillState, SkillDrainState, StagedSkillDelivery, StagedSkillPayload,
    Value, advise_subagent_model_route, canonicalize_or_existing_ancestor_hook,
    commit_tier1_skills, decision_dag_and_roles_default_enabled, drain_grok_brief_committed,
    entry_brief_fp, env, env_flag_truthy, evaluate_command_guardrails, evaluate_diff_guardrails,
    exp_overlap_leases_lenses_enabled, exp_r1_consensus_enabled, extract_explicit_exec_cwd,
    extract_tool_args, extract_tool_name, flatten_json_text, format_context_output,
    format_deny_output, format_pre_tool_advisory_output, fs, glob_matches, infer_risk_review_lens,
    inspect_file_exists, is_global_guardrail_authorized_override, is_valid_staged_skill_delivery,
    knowledge_v2_default_enabled, lease_guard_default_enabled, mark_foreign_flag,
    neutral_allow_output, normalize_rel_path, prepare_post_tool_tier1_skills,
    prune_ineligible_staged_skills, push_staged_antigravity_update,
    reconcile_tool_event_transcript_compaction, record_session_peer_heartbeat,
    resolve_validated_manual_skill_reads, strip_line_comments, truncate_chars_safe,
    workspace_touch_flag_path,
};

pub(super) fn handle_pre_tool_use(
    runtime: &mut AppRuntime,
    invocation_cwd: &Path,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    multi_workspace_roots: Option<&[PathBuf]>,
) -> Result<Option<String>, CliError> {
    let mut state_dirty = false;
    let res = handle_pre_tool_use_inner(
        runtime,
        invocation_cwd,
        state,
        &mut state_dirty,
        target,
        session_id,
        payload,
        multi_workspace_roots,
    );
    if state_dirty {
        state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
    }
    res
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_pre_tool_use_inner(
    runtime: &mut AppRuntime,
    invocation_cwd: &Path,
    state: &mut SessionHookState,
    state_dirty: &mut bool,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    multi_workspace_roots: Option<&[PathBuf]>,
) -> Result<Option<String>, CliError> {
    if target == HookTarget::Antigravity {
        let no_manual = BTreeSet::new();
        let (_, cp_dirty) = reconcile_tool_event_transcript_compaction(
            &runtime.home,
            target,
            session_id,
            payload,
            state,
            &no_manual,
        );
        if cp_dirty {
            *state_dirty = true;
        }
    }
    let tool_name = extract_tool_name(payload);
    let tool_args = extract_tool_args(payload);
    let expanded_mounts = if runtime.config.mounts.is_empty() {
        Vec::new()
    } else {
        fc_core::expand_mount_roots(&runtime.config.mounts, &|k| env::var(k).ok())
    };
    let checked = inspect_tool_workspace_paths(
        &runtime.config.workspace.workspace_root,
        invocation_cwd,
        extract_explicit_exec_cwd(payload).as_deref(),
        tool_args,
        multi_workspace_roots,
        &expanded_mounts,
    );
    let primary_paths = checked.in_workspace;
    if (!primary_paths.is_empty() || checked.touched_workspace_via_cmd)
        && !state.ever_touched_workspace
    {
        state.ever_touched_workspace = true;
        *state_dirty = true;
        if !runtime.config.workspace.is_global_user() {
            let ws_key = fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
            let _ = fs::create_dir_all(&runtime.config.workspace.store_dir);
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(workspace_touch_flag_path(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                ));
            let _ = runtime.sessions.record_workspace_touch(session_id, &ws_key);
        }
    }
    if checked.saw_foreign_path {
        if !runtime.config.workspace.is_global_user() {
            mark_foreign_flag(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
        }
        if !state.foreign_workspace_touched {
            state.foreign_workspace_touched = true;
            *state_dirty = true;
        }
    }
    let mutating = is_mutating_file_tool(&tool_name, tool_args);

    // For local Git workspaces, map edits in verified sibling linked worktrees sharing the same
    // `git-common-dir` back to `(checkout_root, repo_relative_path)` pairs so `.fireclick/config*`
    // protection and `Block`/`Verify` guardrails apply to BOTH primary and sibling checkouts
    // without polluting primary `state.edited_files`. Skip entirely on the common fast path where
    // all paths already fell inside `workspace_root` (`!checked.saw_foreign_path && !primary_paths.is_empty()`).
    let sibling_wt_hits: Vec<(PathBuf, String)> = if runtime.config.workspace.is_git_repo
        && (checked.saw_foreign_path || primary_paths.is_empty())
    {
        resolve_sibling_worktree_paths(
            &runtime.config.workspace.workspace_root,
            invocation_cwd,
            extract_explicit_exec_cwd(payload).as_deref(),
            tool_args,
            &expanded_mounts,
        )
    } else {
        Vec::new()
    };
    let has_any_targets = !primary_paths.is_empty() || !sibling_wt_hits.is_empty();

    // 0. Protect `.fireclick/config*.toml`, global `~/.agents/fireclick/config.toml`, projection
    //    stores (`.fireclick/entries.jsonl`, `<projection_dir>/entries/**`, `user_projection_path`),
    //    and CLI caller/provenance env vars from direct agent file-tool and shell tampering across
    //    BOTH primary checkout and verified sibling worktrees when enforcement is active.
    let user_cfg_path = runtime.home.config_path();
    let stores_root = runtime.home.as_path().join("stores");
    let user_proj_path = runtime.config.user_projection_path.as_deref();
    let proj_dir = runtime.config.projection.dir.as_str();
    let shell_cmd = extract_shell_command_if_shell_tool(&tool_name, tool_args);
    let effective_shell_cwd =
        extract_explicit_exec_cwd(payload).unwrap_or_else(|| invocation_cwd.to_path_buf());
    if runtime.config.guardrails.enforce_blocks
        && let Some(ref shell_cmd) = shell_cmd
    {
        if let Some(spoofed_var) = shell_command_spoofs_fireclick_caller_or_flags(shell_cmd) {
            let reason = format!(
                "[fc_guardrail] Blocked shell attempt to bypass Fireclick provenance or admin control `{spoofed_var}`: agents cannot escalate to `human` caller origin, invoke internal/config mutators, or disable security invariants."
            );
            return Ok(Some(format_deny_output(target, &reason)));
        }
        if let Some(cfg_path) =
            shell_command_mutates_fireclick_config(shell_cmd, Some(&user_cfg_path))
        {
            let reason = format!(
                "[fc_guardrail] Blocked shell mutation targeting protected configuration file `{cfg_path}`: repository configuration and guardrails must be updated by the user or `fireclick config`."
            );
            return Ok(Some(format_deny_output(target, &reason)));
        }
        if let Some(proj_hit) = shell_command_mutates_projection_store(
            shell_cmd,
            &runtime.config.workspace.workspace_root,
            &effective_shell_cwd,
            proj_dir,
            user_proj_path,
        ) {
            let reason = format!(
                "[fc_guardrail] Blocked shell mutation targeting Fireclick projection store `{proj_hit}`: agents must update knowledge and tasks via `fc_batch` / `fireclick kb` (never by directly editing projection files)."
            );
            return Ok(Some(format_deny_output(target, &reason)));
        }
        if let Some(db_hit) = shell_command_mutates_sqlite_store(
            shell_cmd,
            &runtime.config.workspace.store_dir,
            &stores_root,
        ) {
            let reason = format!(
                "[fc_guardrail] Blocked shell mutation targeting Fireclick SQLite store `{db_hit}`: agents must mutate state only through `fc_batch` / `fireclick kb`."
            );
            return Ok(Some(format_deny_output(target, &reason)));
        }
        if snapshot_fireclick_config_hashes(
            &runtime.config.workspace.workspace_root,
            &user_cfg_path,
            state,
        ) {
            *state_dirty = true;
        }
    }
    if mutating && runtime.config.guardrails.enforce_blocks {
        if let Some(rel_path) = direct_tool_targets_repo_config(
            Some(tool_args),
            invocation_cwd,
            &primary_paths,
            &sibling_wt_hits,
        ) {
            let reason = format!(
                "[fc_guardrail] Blocked direct agent edit to protected configuration file `{rel_path}`: repository configuration and guardrails must be updated by the user or `fireclick config`."
            );
            return Ok(Some(format_deny_output(target, &reason)));
        }
        if direct_tool_targets_user_config(Some(tool_args), invocation_cwd, &user_cfg_path) {
            let reason = "[fc_guardrail] Blocked direct agent edit to protected user configuration file `config.toml`: global configuration and guardrails must be updated by the user or `fireclick config`.".to_string();
            return Ok(Some(format_deny_output(target, &reason)));
        }
        if let Some(proj_hit) = direct_tool_targets_projection_store(
            Some(tool_args),
            invocation_cwd,
            &primary_paths,
            &sibling_wt_hits,
            proj_dir,
            user_proj_path,
        ) {
            let reason = format!(
                "[fc_guardrail] Blocked direct agent edit to Fireclick projection store `{proj_hit}`: agents must update knowledge and tasks via `fc_batch` / `fireclick kb` (never by directly editing projection files)."
            );
            return Ok(Some(format_deny_output(target, &reason)));
        }
        if direct_tool_targets_sqlite_store(
            Some(tool_args),
            invocation_cwd,
            &runtime.config.workspace.store_dir,
            &stores_root,
        ) {
            let reason = "[fc_guardrail] Blocked direct agent edit to Fireclick SQLite store: agents must mutate state only through `fc_batch` / `fireclick kb`.".to_string();
            return Ok(Some(format_deny_output(target, &reason)));
        }
    }

    // Collect advisories (`Warn` guardrails, subagent route hints, soft-claim overlaps, peer presence).
    let mut advisories: Vec<String> = Vec::new();

    // 0b. On trusted remote-mounted workspaces, still enforce BOTH cached remote project
    // guardrails AND machine-local global user guardrails (`tool:`, `cmd:`/`action:`, frozen-path
    // shell writes, and `freeze_paths` file edits) and deliver staged Grok briefs without touching
    // local project SQLite.
    if runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
    {
        let mut remote_rules: Vec<Entry> = state.cached_remote_guardrails.clone();
        if runtime.config.memory.enforce_global_guardrails
            && let Some(user_store) = runtime.open_user_store_read_only()
            && let Ok(global_rules) = user_store.list_active_guardrail_rules()
        {
            remote_rules.extend(global_rules);
        }
        if !remote_rules.is_empty() {
            let det_ctx = DeterministicGuardrailCtx {
                tool_name: &tool_name,
                tool_args,
                shell_cmd: shell_cmd.as_deref(),
                workspace_root: &runtime.config.workspace.workspace_root,
                effective_shell_cwd: &effective_shell_cwd,
                enforce_blocks: runtime.config.guardrails.enforce_blocks,
            };
            if let Some(deny_reason) = evaluate_deterministic_tool_and_shell_guardrails(
                &remote_rules,
                &det_ctx,
                &mut advisories,
            ) {
                return Ok(Some(format_deny_output(target, &deny_reason)));
            }
            if mutating && has_any_targets {
                for rel_path in primary_paths
                    .iter()
                    .map(String::as_str)
                    .chain(sibling_wt_hits.iter().map(|(_, rel)| rel.as_str()))
                {
                    if let Some(deny_reason) = evaluate_frozen_file_edit_guardrails(
                        &remote_rules,
                        rel_path,
                        runtime.config.guardrails.enforce_blocks,
                        &mut advisories,
                    ) {
                        return Ok(Some(format_deny_output(target, &deny_reason)));
                    }
                }
            }
        }
        if mutating && !primary_paths.is_empty() {
            for rel_path in &primary_paths {
                if !rel_path.is_empty() && state.edited_files.insert(rel_path.clone()) {
                    *state_dirty = true;
                }
            }
        }
        if target == HookTarget::Grok
            && let Some(staged) = drain_grok_brief_committed(
                &runtime.home,
                &runtime.config.skills,
                state,
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            )
        {
            *state_dirty = false;
            advisories.insert(0, staged);
        }
        if advisories.is_empty() {
            return Ok(neutral_allow_output(target, HookEventKind::PreToolUse));
        }
        let joined = advisories.join("\n\n");
        if target == HookTarget::Antigravity {
            push_staged_antigravity_update(&mut state.staged_antigravity_updates, &joined);
            *state_dirty = true;
            return Ok(Some("{\"decision\":\"allow\"}".to_string()));
        }
        let capped = if target == HookTarget::Grok {
            truncate_chars_safe(&joined, GROK_ADDITIONAL_CONTEXT_CAP)
        } else {
            joined
        };
        return Ok(Some(format_pre_tool_advisory_output(target, &capped)));
    }

    // 1. Evaluate 4-level (`Warn` / `Gate` / `Block`) multi-surface guardrails across:
    //    (a) `tool:<glob>` matchers,
    //    (b) `freeze_paths` shell mutation protection,
    //    (c) deterministic `cmd:` + `action:` shell command matchers,
    //    (d) scoped System-1 `DecisionEngine` semantic shell command checks (non-read-only only),
    //    (e) file-edit `freeze_paths` + semantic diff checks across primary & sibling worktrees.
    if runtime.config.layers.contains(&Layer::Knowledge) {
        let mut guardrail_entries = runtime.store.list_active_guardrail_rules()?;
        if runtime.config.memory.enforce_global_guardrails
            && let Some(user_store) = runtime.open_user_store_read_only()
            && let Ok(global_rules) = user_store.list_active_guardrail_rules()
            && !global_rules.is_empty()
        {
            // Security monotonicity: NEVER allow a local entry to suppress an active global
            // `Block`, `Gate`, or `Warn` guardrail merely by sharing `id`, title, or authority.
            // Suppress a global guardrail ONLY when the local store has an active, non-open
            // `HumanDecided` `Rule` entry with the exact same `id` AND an explicit
            // `override_global` tag (stripped for unverified agent callers in `backend.rs`).
            let mut human_local_rules: Option<Vec<Entry>> = None;
            for rule in global_rules {
                let suppressed = match rule.rule_effect {
                    RuleEffect::Block | RuleEffect::Gate | RuleEffect::Warn => {
                        is_global_guardrail_authorized_override(&runtime.store, &rule)
                    }
                    RuleEffect::Guide => {
                        let locals = human_local_rules.get_or_insert_with(|| {
                            guardrail_entries
                                .iter()
                                .filter(|e| {
                                    matches!(
                                        e.authority,
                                        fc_core::Authority::HumanDecided
                                            | fc_core::Authority::HumanStated
                                    )
                                })
                                .cloned()
                                .collect()
                        });
                        fc_core::is_global_entry_shadowed_by_local(&rule, locals)
                    }
                };
                if !suppressed {
                    guardrail_entries.push(rule);
                }
            }
        }

        if !guardrail_entries.is_empty() {
            // 1a–1c. Deterministic `tool:`, frozen-path shell write, and `cmd:`/`action:` checks.
            let det_ctx = DeterministicGuardrailCtx {
                tool_name: &tool_name,
                tool_args,
                shell_cmd: shell_cmd.as_deref(),
                workspace_root: &runtime.config.workspace.workspace_root,
                effective_shell_cwd: &effective_shell_cwd,
                enforce_blocks: runtime.config.guardrails.enforce_blocks,
            };
            if let Some(deny_reason) = evaluate_deterministic_tool_and_shell_guardrails(
                &guardrail_entries,
                &det_ctx,
                &mut advisories,
            ) {
                return Ok(Some(format_deny_output(target, &deny_reason)));
            }

            // 1d. Scoped System-1 `DecisionEngine` semantic check on non-read-only shell commands
            //     (strictly skipped on `lexical-cosine` so bag-of-words never false-positives).
            if let Some(ref cmd) = shell_cmd
                && !fc_core::is_read_only_or_local_check_shell_command(cmd)
            {
                let semantic_cmd_rules: Vec<Entry> = guardrail_entries
                    .iter()
                    .filter(|e| fc_core::rule_applies_to_semantic_shell_check(e))
                    .cloned()
                    .collect();
                if !semantic_cmd_rules.is_empty() {
                    let engine = runtime.resolve_decision_engine(false);
                    if engine.name() != "lexical-cosine" {
                        let threshold = runtime.config.guardrails.semantic_diff_threshold;
                        if let Ok((violations, _)) = evaluate_command_guardrails(
                            &*engine,
                            cmd,
                            &semantic_cmd_rules,
                            threshold,
                        ) {
                            for (viol_id, prob) in violations {
                                if let Some(rule) =
                                    semantic_cmd_rules.iter().find(|r| r.id == viol_id)
                                {
                                    let surface =
                                        format!("shell command (semantic match p={prob:.2})");
                                    if rule.rule_effect.is_enforcing()
                                        && runtime.config.guardrails.enforce_blocks
                                    {
                                        let reason = format_guardrail_deny_reason(rule, &surface);
                                        return Ok(Some(format_deny_output(target, &reason)));
                                    }
                                    if rule.rule_effect == RuleEffect::Warn {
                                        advisories
                                            .push(format_guardrail_warn_advisory(rule, &surface));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 1e. File-edit `freeze_paths` + semantic diff checks across primary & sibling worktrees.
            if mutating && has_any_targets {
                for (checkout_root, rel_path) in primary_paths
                    .iter()
                    .map(|p| {
                        (
                            runtime.config.workspace.workspace_root.as_path(),
                            p.as_str(),
                        )
                    })
                    .chain(
                        sibling_wt_hits
                            .iter()
                            .map(|(root, rel)| (root.as_path(), rel.as_str())),
                    )
                {
                    if let Some(deny_reason) = evaluate_frozen_file_edit_guardrails(
                        &guardrail_entries,
                        rel_path,
                        runtime.config.guardrails.enforce_blocks,
                        &mut advisories,
                    ) {
                        return Ok(Some(format_deny_output(target, &deny_reason)));
                    }

                    let semantic_rules: Vec<Entry> = guardrail_entries
                        .iter()
                        .filter(|e| {
                            !e.freeze_paths && fc_core::rule_applies_to_file_edit(e, rel_path)
                        })
                        .cloned()
                        .collect();

                    if !semantic_rules.is_empty() {
                        let proposed_text =
                            extract_proposed_edit_content(checkout_root, rel_path, tool_args);
                        if !proposed_text.trim().is_empty() {
                            let engine = runtime.resolve_decision_engine(false);
                            let eval_text = if engine.name() == "lexical-cosine" {
                                strip_line_comments(&proposed_text)
                            } else {
                                proposed_text
                            };
                            let threshold = runtime.config.guardrails.semantic_diff_threshold;
                            if let Ok((violations, _)) = evaluate_diff_guardrails(
                                &*engine,
                                rel_path,
                                &eval_text,
                                &semantic_rules,
                                threshold,
                            ) {
                                for (viol_id, prob) in violations {
                                    if let Some(rule) =
                                        semantic_rules.iter().find(|r| r.id == viol_id)
                                    {
                                        let surface =
                                            format!("edit to `{rel_path}` (semantic p={prob:.2})");
                                        if rule.rule_effect.is_enforcing()
                                            && runtime.config.guardrails.enforce_blocks
                                        {
                                            let reason =
                                                format_guardrail_deny_reason(rule, &surface);
                                            return Ok(Some(format_deny_output(target, &reason)));
                                        }
                                        if rule.rule_effect == RuleEffect::Warn {
                                            advisories.push(format_guardrail_warn_advisory(
                                                rule, &surface,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Collect soft-claim overlap advisories (and enforce earlier-claim-leads SQLite subtree leases under W2).
    if let Some(route_hint) =
        advise_subagent_model_route(runtime, target, &tool_name, tool_args, payload)
    {
        advisories.push(route_hint);
    }

    if mutating && runtime.config.layers.contains(&Layer::Workflow) && has_any_targets {
        let allow_overlap = env_flag_truthy("FIRECLICK_ALLOW_CLAIM_OVERLAP");

        let current_owner = env::var("FIRECLICK_OWNER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                runtime
                    .store
                    .list_active_workstream_leases()
                    .ok()
                    .and_then(|ls| {
                        ls.into_iter()
                            .find(|l| l.session_id.as_deref() == Some(session_id))
                            .map(|l| l.owner)
                    })
            });

        if lease_guard_default_enabled() {
            for (checkout_root, rel_path) in primary_paths
                .iter()
                .map(|p| {
                    (
                        runtime.config.workspace.workspace_root.as_path(),
                        p.as_str(),
                    )
                })
                .chain(
                    sibling_wt_hits
                        .iter()
                        .map(|(root, rel)| (root.as_path(), rel.as_str())),
                )
            {
                if rel_path.starts_with(".worktrees/") {
                    continue;
                }
                let lease_conflicts = runtime.store.check_lease_overlap(
                    current_owner.as_deref(),
                    Some(session_id),
                    rel_path,
                )?;
                if let Some(lc) = lease_conflicts.first() {
                    let in_isolated_worktree = is_linked_git_worktree(checkout_root);
                    if runtime.config.guardrails.enforce_blocks
                        && !in_isolated_worktree
                        && !allow_overlap
                    {
                        let ready_hint = runtime
                            .store
                            .frontier_summary()
                            .ok()
                            .map(|f| {
                                f.ready
                                    .into_iter()
                                    .map(|t| t.id)
                                    .take(4)
                                    .collect::<Vec<_>>()
                            })
                            .filter(|v| !v.is_empty())
                            .map_or_else(
                                || "an isolated `git worktree` branch".to_string(),
                                |ids| format!("unclaimed Ready task(s) [{}]", ids.join(", ")),
                            );
                        let reason = format!(
                            "[fc_claim_overlap] Earlier-claim-leads lease `{}` (owner `{}`, pattern `{}`) is actively modifying `{}`. Do NOT overwrite active sibling paths in the shared checkout — execute {} first, or isolate conflicting work in a separate `git worktree` branch until `{}` releases its lease.",
                            lc.lease_id,
                            lc.owner,
                            lc.matched_pattern,
                            lc.file_path,
                            ready_hint,
                            lc.owner
                        );
                        return Ok(Some(format_deny_output(target, &reason)));
                    }
                    advisories.push(format!(
                        "[fc_claim_overlap] `{}` overlaps active sibling lease `{}` owned by `{}` (pattern `{}`). Integrate cleanly after `{}` finishes.",
                        lc.file_path, lc.lease_id, lc.owner, lc.matched_pattern, lc.owner
                    ));
                }
            }
        }

        let owner_for_soft = current_owner.as_deref().unwrap_or(session_id);
        for rel_path in primary_paths
            .iter()
            .map(String::as_str)
            .chain(sibling_wt_hits.iter().map(|(_, rel)| rel.as_str()))
        {
            let conflicts = runtime
                .store
                .check_path_overlap(Some(owner_for_soft), rel_path)?;
            for c in conflicts {
                // Skip unattributed default `owner="agent"` soft-claim self-collisions in solo
                // sessions (matching `check_lease_overlap`), and surface any peer soft-claim
                // advisory at most once per `(task_id, file_path)` in a session.
                if current_owner.is_none() && c.owner.eq_ignore_ascii_case("agent") {
                    continue;
                }
                let dedupe_key = format!("{}:{}", c.task_id, c.file_path);
                if !state.surfaced_claim_overlaps.insert(dedupe_key) {
                    continue;
                }
                *state_dirty = true;
                advisories.push(format!(
                    "[fc_claim_overlap] `{}` is soft-claimed by in-progress task `{}` ({}) owned by `{}` (pattern `{}`). Coordinate before overwriting.",
                    c.file_path, c.task_id, c.task_title, c.owner, c.matched_pattern
                ));
            }
        }
    }

    if mutating {
        if sibling_wt_hits.is_empty() {
            record_session_peer_heartbeat(runtime, target, session_id, &primary_paths);
        } else {
            let mut merged = primary_paths.clone();
            for (_, rel) in &sibling_wt_hits {
                if !rel.is_empty() && !merged.contains(rel) {
                    merged.push(rel.clone());
                }
            }
            record_session_peer_heartbeat(runtime, target, session_id, &merged);
        }
        if has_any_targets
            && let Ok(peers) = runtime.store.list_active_peer_sessions(session_id, 1_800)
        {
            for peer in peers {
                for rp in primary_paths
                    .iter()
                    .map(String::as_str)
                    .chain(sibling_wt_hits.iter().map(|(_, rel)| rel.as_str()))
                {
                    if peer.recent_paths.iter().any(|pp| pp == rp) {
                        let peer_tag = fc_core::short_sha256_hex(&peer.session_id);
                        advisories.push(format!(
                            "[fc_peer_presence] Live sibling session `peer#{peer_tag}` ({} on branch `{}`) recently touched `{}`. Inspect its worktree/branch before overwriting.",
                            peer.harness, peer.branch, rp
                        ));
                    }
                }
            }
        }
    }

    // Record ONLY edits targeting `runtime.config.workspace.workspace_root` into `state.edited_files`
    // so sibling worktree edits can never make foreign dirty paths in the primary checkout look owned.
    if mutating {
        for rel_path in &primary_paths {
            if !rel_path.is_empty() && state.edited_files.insert(rel_path.clone()) {
                *state_dirty = true;
            }
        }
    }

    // 3. Explicit-path Git staging/commit guard (`exp_r1_consensus_enabled`): block whole-tree `git add -A`/`.`
    //    or `git commit -a` when foreign uncommitted paths exist outside this session's edited write-set.
    if exp_r1_consensus_enabled()
        && runtime.config.workspace.is_git_repo
        && runtime.config.guardrails.enforce_blocks
        && let Some(ref shell_cmd) = shell_cmd
        && is_whole_tree_git_stage_or_commit(shell_cmd)
    {
        let own_lease_globs: Vec<String> = runtime
            .store
            .list_active_workstream_leases()
            .unwrap_or_default()
            .into_iter()
            .filter(|l| {
                l.session_id.as_deref() == Some(session_id)
                    || env::var("FIRECLICK_OWNER")
                        .is_ok_and(|me| fc_core::same_owner_tree(&me, &l.owner))
            })
            .flat_map(|l| l.path_globs)
            .collect();
        let foreign_dirty = find_foreign_dirty_git_paths(
            &runtime.config.workspace.workspace_root,
            &state.edited_files,
            &own_lease_globs,
        );
        if !foreign_dirty.is_empty() {
            let preview: Vec<String> = foreign_dirty.into_iter().take(5).collect();
            let reason = format!(
                "[fc_guardrail] Blocked whole-tree Git staging/commit (`{}`) because foreign dirty/untracked path(s) exist outside this session's write-set: [{}]. Stage and commit ONLY your explicit edited paths (e.g. `git add <path1> <path2> && git commit -m \"...\"`).",
                shell_cmd.chars().take(80).collect::<String>(),
                preview.join(", ")
            );
            return Ok(Some(format_deny_output(target, &reason)));
        }
    }

    // Deliver staged Grok brief ONLY AFTER all deny/block checks above have passed, and ONLY after
    // lock-owned state persistence succeeds so denied or contended calls never consume or replay it.
    if target == HookTarget::Grok
        && let Some(staged) = drain_grok_brief_committed(
            &runtime.home,
            &runtime.config.skills,
            state,
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        )
    {
        *state_dirty = false;
        advisories.insert(0, staged);
    }

    if advisories.is_empty() {
        return Ok(neutral_allow_output(target, HookEventKind::PreToolUse));
    }

    let joined = advisories.join("\n\n");
    if target == HookTarget::Antigravity {
        push_staged_antigravity_update(&mut state.staged_antigravity_updates, &joined);
        *state_dirty = true;
        return Ok(Some("{\"decision\":\"allow\"}".to_string()));
    }

    let capped = if target == HookTarget::Grok {
        truncate_chars_safe(&joined, GROK_ADDITIONAL_CONTEXT_CAP)
    } else {
        joined
    };
    Ok(Some(format_pre_tool_advisory_output(target, &capped)))
}

pub(super) fn extract_tool_response_text(payload: &Value) -> String {
    fn collect_text(val: &Value, out: &mut String) {
        if out.len() >= 4_096 {
            return;
        }
        match val {
            Value::String(s) => {
                if !s.trim().is_empty() {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(s);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    collect_text(item, out);
                    if out.len() >= 4_096 {
                        break;
                    }
                }
            }
            Value::Object(map) => {
                for k in [
                    "stderr", "error", "stdout", "output", "text", "content", "message",
                ] {
                    if let Some(v) = map.get(k) {
                        collect_text(v, out);
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    let mut out = String::new();
    for key in [
        "tool_response",
        "toolResponse",
        "tool_result",
        "toolResult",
        "response",
        "output",
        "result",
        "error",
    ] {
        if let Some(v) = payload.get(key) {
            collect_text(v, &mut out);
        }
    }
    out
}

pub(super) fn shell_tool_response_failed(payload: &Value) -> bool {
    let mut containers: Vec<&Value> = vec![payload];
    for key in [
        "tool_response",
        "toolResponse",
        "tool_result",
        "toolResult",
        "response",
        "result",
        "output",
    ] {
        if let Some(v) = payload.get(key) {
            containers.push(v);
        }
    }

    let mut saw_zero_exit = false;
    let mut saw_error_signal = false;

    for container in containers {
        let Some(obj) = container.as_object() else {
            continue;
        };
        for exit_key in ["exit_code", "exitCode", "return_code", "returnCode"] {
            if let Some(code) = obj.get(exit_key).and_then(Value::as_i64) {
                if code != 0 {
                    return true;
                }
                saw_zero_exit = true;
            }
        }
        for err_flag in ["is_error", "isError"] {
            if obj.get(err_flag).and_then(Value::as_bool) == Some(true) {
                saw_error_signal = true;
            }
        }
        for ok_flag in ["success", "ok"] {
            if obj.get(ok_flag).and_then(Value::as_bool) == Some(false) {
                saw_error_signal = true;
            }
        }
        if let Some(err_val) = obj.get("error") {
            let non_empty_error = match err_val {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::String(s) => !s.trim().is_empty(),
                Value::Object(m) => !m.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Number(n) => n.as_i64() != Some(0),
            };
            if non_empty_error {
                saw_error_signal = true;
            }
        }
    }

    if saw_zero_exit {
        return false;
    }
    saw_error_signal
}

pub(super) fn handle_post_tool_use(
    runtime: &mut AppRuntime,
    invocation_cwd: &Path,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    multi_workspace_roots: Option<&[PathBuf]>,
) -> Result<Option<String>, CliError> {
    let tool_name = extract_tool_name(payload);
    let tool_args = extract_tool_args(payload);
    let manual_read_skills =
        resolve_validated_manual_skill_reads(&runtime.home, &runtime.config.skills, payload);

    // Layer 3 Step 3a — Reconcile any newly visible Antigravity transcript checkpoint AND any
    // validated manual `SKILL.md` read ATOMICALLY in ONE shared transition BEFORE loading
    // `SessionSkillState` or evaluating Tier-1 budgets (R20-H1 + R21-H1 + R21-H3).
    let (_, mut touch_dirty) = reconcile_tool_event_transcript_compaction(
        &runtime.home,
        target,
        session_id,
        payload,
        state,
        &manual_read_skills,
    );

    // Load shared session skill state (draining any session-wide deferred spool atomically) for
    // Tier-1 skill budget evaluation below.
    let (mut skill_state, _skill_state_lock) =
        SessionSkillState::load_locked(&runtime.home, session_id);

    // Track 2: Auto-record provider subscription/billing/quota cooldowns ONLY when a shell tool
    // invocation actually failed (non-zero exit / `is_error` / error field — NEVER on exit 0!)
    // and matched an invoked provider CLI. Persist a purely structured detail string (zero raw
    // untrusted stdout/stderr).
    let mut provider_health_notice: Option<String> = None;
    let mut config_tamper_alert: Option<String> = None;
    if let Some(shell_cmd) = extract_shell_command_if_shell_tool(&tool_name, tool_args) {
        if !state.config_hashes_snapshot.is_empty() {
            let user_cfg_path = runtime.home.config_path();
            let (changed, dirty) = verify_fireclick_config_hashes(
                &runtime.config.workspace.workspace_root,
                &user_cfg_path,
                state,
            );
            if dirty {
                touch_dirty = true;
            }
            if !changed.is_empty() {
                config_tamper_alert = Some(format!(
                    "[fc_guardrail] Detected unauthorized shell mutation to {} — repository configuration and guardrails must be updated by the user or `fireclick config`.",
                    changed.join(", ")
                ));
            }
        }
        if shell_tool_response_failed(payload) {
            let resp_text = extract_tool_response_text(payload);
            if let Some((cli, reason, retry_after)) =
                crate::model_routing::detect_provider_failure_from_output(&shell_cmd, &resp_text)
            {
                let detail = format!("{cli} {reason} failure detected on CLI exit");
                if crate::model_routing::record_provider_failure(
                    &runtime.home,
                    &cli,
                    &reason,
                    retry_after,
                    Some(&detail),
                )
                .is_ok()
                {
                    provider_health_notice = Some(format!(
                        "[fc_provider_health] Recorded cooldown for `{cli}` ({reason}); run `fireclick models route --role critic` to get the next healthy cross-family fallback."
                    ));
                }
            }
        }
    }
    let expanded_mounts = if runtime.config.mounts.is_empty() {
        Vec::new()
    } else {
        fc_core::expand_mount_roots(&runtime.config.mounts, &|k| env::var(k).ok())
    };
    let checked = inspect_tool_workspace_paths(
        &runtime.config.workspace.workspace_root,
        invocation_cwd,
        extract_explicit_exec_cwd(payload).as_deref(),
        tool_args,
        multi_workspace_roots,
        &expanded_mounts,
    );
    if (!checked.in_workspace.is_empty() || checked.touched_workspace_via_cmd)
        && !state.ever_touched_workspace
    {
        state.ever_touched_workspace = true;
        touch_dirty = true;
        if !runtime.config.workspace.is_global_user() {
            let ws_key = fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
            let _ = fs::create_dir_all(&runtime.config.workspace.store_dir);
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(workspace_touch_flag_path(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                ));
            let _ = runtime.sessions.record_workspace_touch(session_id, &ws_key);
        }
    }
    if checked.saw_foreign_path {
        if !runtime.config.workspace.is_global_user() {
            mark_foreign_flag(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
        }
        if !state.foreign_workspace_touched {
            state.foreign_workspace_touched = true;
            touch_dirty = true;
        }
    }

    // On trusted remote-mounted workspaces, skip local SQLite post-tool side-effects so hooks
    // never drift or emit stale local knowledge/task notices.
    if runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
    {
        if let Some(notice) = provider_health_notice {
            if target == HookTarget::Antigravity {
                push_staged_antigravity_update(&mut state.staged_antigravity_updates, &notice);
                state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
                return Ok(Some("{}".to_string()));
            }
            if touch_dirty {
                state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
            }
            return Ok(format_context_output(target, "PostToolUse", &notice));
        }
        if touch_dirty {
            state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
        }
        return Ok(neutral_allow_output(target, HookEventKind::PostToolUse));
    }

    // 1. Capture human dialog answers (`AskUserQuestion` / `ask_question`) into `prompt_log`.
    if matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "askuserquestion" | "ask_question" | "ask_user_question"
    ) && let Some(resp_val) = payload
        .get("tool_response")
        .or_else(|| payload.get("toolResult"))
        .or_else(|| payload.get("response"))
    {
        let resp_text = flatten_json_text(resp_val);
        if !resp_text.trim().is_empty() {
            let _ = runtime.store.record_prompt(Some(session_id), &resp_text);
        }
    }

    // 1b. Detect live concurrent peer intake tasks injected while a tool/test subprocess ran.
    let mut live_intake_notices: Vec<String> = Vec::new();
    if let Some(alert) = config_tamper_alert {
        live_intake_notices.push(alert);
    }
    if let Some(notice) = provider_health_notice {
        live_intake_notices.push(notice);
    }
    if crate::runtime::exp_p5_streams_intake_enabled()
        && runtime.config.layers.contains(&Layer::Tasks)
    {
        let lower_tool = tool_name.to_ascii_lowercase();
        let is_own_as_tool = lower_tool.starts_with("as_") || lower_tool.contains("__as_");
        runtime.refresh_external_intake();
        if let Ok(all_tasks) = runtime.store.list_all_tasks() {
            for t in &all_tasks {
                if t.status == fc_core::TaskStatus::InProgress
                    && let Some(ref st) = t.stream
                    && !st.trim().is_empty()
                    && t.owner.as_deref().is_none_or(|ow| {
                        let ow_t = ow.trim();
                        ow_t.is_empty()
                            || ow_t == "agent"
                            || fc_core::same_owner_tree(ow_t, session_id)
                    })
                {
                    state.active_streams.insert(st.trim().to_string());
                }
            }
            if is_own_as_tool {
                for t in all_tasks {
                    state.known_task_ids.insert(t.id);
                }
            } else if let Ok(summary) = runtime.store.frontier_summary_for_stream(
                decision_dag_and_roles_default_enabled(),
                exp_r1_consensus_enabled(),
                None,
            ) {
                let mut newly_injected = Vec::new();
                for t in &summary.ready {
                    if state.known_task_ids.insert(t.id.clone()) {
                        let stream_matches = state.active_streams.is_empty()
                            || t.stream
                                .as_deref()
                                .is_none_or(|st| state.active_streams.contains(st.trim()));
                        if stream_matches {
                            newly_injected.push(format!("`{}` ({})", t.id, t.title));
                        }
                    }
                }
                for t in all_tasks {
                    state.known_task_ids.insert(t.id);
                }
                if !newly_injected.is_empty() {
                    live_intake_notices.push(format!(
                        "[fc_live_intake] Concurrent peer added Ready task(s) in your active stream: {}. Claim, implement, verify, and close before ending your turn.",
                        newly_injected.join(", ")
                    ));
                }
            }
        }
    }

    // Map edits in sibling linked Git worktrees sharing the same `git-common-dir` back to
    // repo-relative paths for local anchor-drift, BriefUpdate, and Tier-1 skill checks (leaving
    // `checked.saw_foreign_path` untouched for remote disclosure isolation). Skip on the common
    // in-workspace fast path.
    let sibling_wt_hits = if runtime.config.workspace.is_git_repo
        && (checked.saw_foreign_path || checked.in_workspace.is_empty())
    {
        resolve_sibling_worktree_paths(
            &runtime.config.workspace.workspace_root,
            invocation_cwd,
            extract_explicit_exec_cwd(payload).as_deref(),
            tool_args,
            &expanded_mounts,
        )
    } else {
        Vec::new()
    };

    let mut target_paths = checked.in_workspace.clone();
    for (_, rel) in &sibling_wt_hits {
        if !rel.is_empty() && !target_paths.contains(rel) {
            target_paths.push(rel.clone());
        }
    }

    // Build deterministic skill candidate paths combining structured file touches, sibling
    // worktree touches, AND verified workspace file operands referenced in shell commands.
    let mut skill_target_paths = target_paths.clone();
    for rel in &checked.shell_in_workspace_files {
        if !rel.is_empty() && !skill_target_paths.contains(rel) {
            skill_target_paths.push(rel.clone());
        }
    }

    let mut notices: Vec<String> = live_intake_notices;

    if runtime.config.layers.contains(&Layer::Knowledge) {
        // 2. Check symbol & file anchor drift (and W2 risk-selected single review lens) after mutating tools.
        if is_mutating_file_tool(&tool_name, tool_args) {
            // Record ONLY primary-checkout edits into `state.edited_files` (never sibling worktree edits).
            for rel_path in &checked.in_workspace {
                let norm = normalize_rel_path(rel_path);
                if !norm.is_empty() {
                    state.edited_files.insert(norm);
                }
            }
            if runtime.config.workspace.is_git_repo && !target_paths.is_empty() {
                let mut drifted = Vec::new();
                if !checked.in_workspace.is_empty() {
                    drifted.extend(runtime.store.mark_drifted_anchors_for_paths(
                        &runtime.config.workspace.workspace_root,
                        &checked.in_workspace,
                    )?);
                }
                if !sibling_wt_hits.is_empty() {
                    let mut by_wt_root: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
                    for (wt_root, rel) in &sibling_wt_hits {
                        let list = by_wt_root.entry(wt_root.clone()).or_default();
                        if !list.contains(rel) {
                            list.push(rel.clone());
                        }
                    }
                    for (wt_root, wt_paths) in by_wt_root {
                        if !wt_paths.is_empty() {
                            drifted.extend(
                                runtime
                                    .store
                                    .mark_drifted_anchors_for_paths(&wt_root, &wt_paths)?,
                            );
                        }
                    }
                }
                let _ = runtime.store.materialize_stale_tasks();
                if !drifted.is_empty() {
                    let _ = runtime.sync_projection_after_write();
                }
                for rep in drifted {
                    let norm_anchor = normalize_rel_path(&rep.anchor.path);
                    if target_paths.iter().any(|tp| tp == &norm_anchor) {
                        let spec = rep.anchor.display_spec();
                        let dedupe_key = format!("{}|{spec}", rep.entry_id);
                        if state.surfaced_drifted_ids.insert(dedupe_key) {
                            notices.push(format!(
                                "[fc_anchor_drift] Entry `{}` drifted at `{spec}`. Verify and refresh or supersede before relying on it.",
                                rep.entry_id
                            ));
                        }
                    }
                }
            }

            if exp_overlap_leases_lenses_enabled()
                && runtime.config.layers.contains(&Layer::Workflow)
                && !target_paths.is_empty()
            {
                let sample = target_paths
                    .first()
                    .and_then(|rel| {
                        if checked.in_workspace.contains(rel) {
                            fs::read_to_string(runtime.config.workspace.workspace_root.join(rel))
                                .ok()
                        } else {
                            sibling_wt_hits
                                .iter()
                                .find(|(_, r)| r == rel)
                                .and_then(|(wt_root, _)| fs::read_to_string(wt_root.join(rel)).ok())
                        }
                    })
                    .unwrap_or_default();
                if let Some(lens) = infer_risk_review_lens(&target_paths, &sample)
                    && state.surfaced_risk_lenses.insert(lens.as_str().to_string())
                {
                    notices.push(lens.advisory_line().to_string());
                }
            }
        }

        // 3. Deduplicated mid-session file-scoped knowledge refresh.
        let mut newly_touched = Vec::new();
        for p in &target_paths {
            if state.surfaced_files.insert(p.clone()) {
                newly_touched.push(p.clone());
            }
        }

        if !newly_touched.is_empty() {
            let active_entries = runtime.store.list_active_entries()?;
            let scoped: Vec<&Entry> = active_entries
                .iter()
                .filter(|e| {
                    let fp = entry_brief_fp(e);
                    !e.always_include
                        && !e.anchors.iter().any(|a| a.drifted)
                        && state
                            .brief_update_surfaced_fps
                            .get(&e.id)
                            .map(String::as_str)
                            != Some(fp.as_str())
                        && newly_touched.iter().any(|tp| rule_matches_path(e, tp))
                })
                .collect();

            if !scoped.is_empty() {
                let mut sec = format!(
                    "# Knowledge Brief Update (touched: {})\n",
                    newly_touched.join(", ")
                );
                for e in scoped.iter().take(8) {
                    sec.push_str(&fc_core::format_brief_entry_capped(e, 280));
                    state
                        .brief_update_surfaced_fps
                        .insert(e.id.clone(), entry_brief_fp(e));
                }
                notices.push(sec.trim_end().to_string());
            }

            if knowledge_v2_default_enabled() {
                let sess_ctx = runtime.session_query_context(None, Some(session_id.to_string()));
                if let Ok(eps) =
                    runtime
                        .sessions
                        .list_episodes(&sess_ctx, None, Some("failure"), true, 6)
                {
                    for ep in eps {
                        let matches_touched = ep.file_paths.iter().any(|fp| {
                            let nfp = normalize_rel_path(fp);
                            newly_touched
                                .iter()
                                .any(|nt| nt == &nfp || nfp.ends_with(nt))
                        });
                        if matches_touched {
                            notices.push(format!(
                                "[fc_l2_episode] Prior unresolved failure on `{}` (@ {}#t{}): {} (read via `fc_search({{ target: \"session_read\", session_id: \"{}\" }})` before repeating).",
                                newly_touched.join(", "),
                                ep.session_id,
                                ep.turn_index,
                                ep.summary,
                                ep.session_id
                            ));
                            break;
                        }
                    }
                }
            }
        }
    }

    // Layer 3 Step 3b — Deterministic Tier-1 stack/glob auto-injection (runs AFTER other
    // PostToolUse notices so we know the exact remaining output character budget for Grok and
    // never truncate a structured `<skill_context>` block after committing delivery accounting;
    // skipped cleanly if the exclusive session state lock was not acquired).
    let pending_tier1 = if state.lock_held
        && skill_state.lock_held
        && skill_state.unresolved_split_anchor.is_none()
    {
        let used_notice_chars: usize = notices
            .iter()
            .map(|n| n.chars().count().saturating_add(2))
            .sum();
        let tier1_budget = if target == HookTarget::Grok {
            Some(GROK_ADDITIONAL_CONTEXT_CAP.saturating_sub(used_notice_chars))
        } else {
            Some(24_000)
        };
        prepare_post_tool_tier1_skills(
            runtime,
            state,
            &skill_state,
            &skill_target_paths,
            tier1_budget,
        )
    } else {
        Vec::new()
    };

    if notices.is_empty() && pending_tier1.is_empty() {
        let _ = state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
        return Ok(neutral_allow_output(target, HookEventKind::PostToolUse));
    }

    if target == HookTarget::Antigravity {
        if state.lock_held {
            if skill_state.lock_held {
                let drain_state = SkillDrainState {
                    session_exists: inspect_file_exists(&SessionSkillState::path(
                        &runtime.home,
                        session_id,
                    ))
                    .unwrap_or(false),
                    has_unresolved_split: skill_state.unresolved_split_anchor.is_some(),
                    compaction_epoch: skill_state.compaction_epoch,
                    injected_skills: skill_state.injected_skills.clone(),
                    manually_read_skills: skill_state.manually_read_skills.clone(),
                };
                prune_ineligible_staged_skills(state, &drain_state);
            }
            let prev_updates = state.staged_antigravity_updates.clone();
            let prev_skills = state.staged_antigravity_skills.clone();
            for notice in &notices {
                push_staged_antigravity_update(&mut state.staged_antigravity_updates, notice);
            }
            let mut admitted_tier1: Vec<PendingTier1Skill> = Vec::new();
            for skill_item in pending_tier1 {
                let delivery = StagedSkillDelivery {
                    epoch: skill_state.compaction_epoch,
                    skill_key: skill_item.key.clone(),
                    content_hash: skill_item.content_hash.clone(),
                    catalog_root: skill_item.catalog_root.clone(),
                    canonical_path: skill_item.canonical_path.clone(),
                    payload: StagedSkillPayload::Tier1 {
                        reason: skill_item.reason.clone(),
                        max_total_chars: skill_item.max_total_chars,
                    },
                };
                // Enforce the exact `StagedSkillQueue<1>` admission predicate BEFORE staging or
                // charging delivery accounting so producer and deserializer never diverge (R27-M1).
                if !is_valid_staged_skill_delivery::<1>(&delivery) {
                    continue;
                }
                if !state
                    .staged_antigravity_skills
                    .iter()
                    .any(|d| d.epoch == delivery.epoch && d.skill_key == delivery.skill_key)
                {
                    state.staged_antigravity_skills.push(delivery);
                    admitted_tier1.push(skill_item);
                }
            }
            if state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            ) {
                if !admitted_tier1.is_empty()
                    && !commit_tier1_skills(
                        &runtime.home,
                        session_id,
                        &mut skill_state,
                        &admitted_tier1,
                    )
                {
                    // Roll back staged skill blocks when session skill persistence failed while
                    // keeping ordinary KB/task notices intact.
                    state.staged_antigravity_skills = prev_skills;
                    let _ = state.save(
                        &runtime.config.workspace.store_dir,
                        &runtime.config.workspace.workspace_root,
                        session_id,
                    );
                }
            } else {
                state.staged_antigravity_updates = prev_updates;
                state.staged_antigravity_skills = prev_skills;
            }
        }
        return Ok(Some("{}".to_string()));
    }

    if !pending_tier1.is_empty()
        && commit_tier1_skills(&runtime.home, session_id, &mut skill_state, &pending_tier1)
    {
        for skill_item in pending_tier1 {
            notices.push(skill_item.block);
        }
    }
    if notices.is_empty() {
        let _ = state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
        return Ok(neutral_allow_output(target, HookEventKind::PostToolUse));
    }

    let combined = notices.join("\n\n");
    let delivered = if target == HookTarget::Grok {
        truncate_chars_safe(&combined, GROK_ADDITIONAL_CONTEXT_CAP)
    } else {
        combined
    };
    let _ = state.save(
        &runtime.config.workspace.store_dir,
        &runtime.config.workspace.workspace_root,
        session_id,
    );
    Ok(format_context_output(target, "PostToolUse", &delivered))
}

pub(super) fn is_linked_git_worktree(workspace_root: &Path) -> bool {
    workspace_root.join(".git").is_file()
}

pub(super) fn extract_shell_command_if_shell_tool(
    tool_name: &str,
    tool_args: &Value,
) -> Option<String> {
    let lower = tool_name.trim().to_ascii_lowercase();
    if !matches!(
        lower.as_str(),
        "bash" | "shell" | "run_command" | "exec_command" | "command" | "execute_command"
    ) {
        return None;
    }
    for key in ["command", "cmd", "CommandLine", "script"] {
        if let Some(s) = tool_args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    if let Some(arr) = tool_args.get("command").and_then(Value::as_array) {
        let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            return Some(joined.join(" "));
        }
    }
    None
}

pub(super) const CONFIG_SNAPSHOT_ABSENT: &str = "__ABSENT__";

pub(super) const USER_CONFIG_SNAPSHOT_KEY: &str = "~/.agents/fireclick/config.toml";

pub(super) fn hash_config_file_or_absent(path: &Path) -> String {
    if path.is_file() {
        fs::read(path).ok().map_or_else(
            || "unreadable".to_string(),
            |b| fc_core::short_sha256_hex(&String::from_utf8_lossy(&b)),
        )
    } else {
        CONFIG_SNAPSHOT_ABSENT.to_string()
    }
}

pub(super) fn snapshot_fireclick_config_hashes(
    ws_root: &Path,
    user_config_path: &Path,
    state: &mut SessionHookState,
) -> bool {
    let mut dirty = false;
    for rel in [".fireclick/config.toml", ".fireclick/config.local.toml"] {
        let digest = hash_config_file_or_absent(&ws_root.join(rel));
        if state.config_hashes_snapshot.get(rel).map(String::as_str) != Some(digest.as_str()) {
            state.config_hashes_snapshot.insert(rel.to_string(), digest);
            dirty = true;
        }
    }
    let user_digest = hash_config_file_or_absent(user_config_path);
    if state
        .config_hashes_snapshot
        .get(USER_CONFIG_SNAPSHOT_KEY)
        .map(String::as_str)
        != Some(user_digest.as_str())
    {
        state
            .config_hashes_snapshot
            .insert(USER_CONFIG_SNAPSHOT_KEY.to_string(), user_digest);
        dirty = true;
    }
    dirty
}

pub(super) fn verify_fireclick_config_hashes(
    ws_root: &Path,
    user_config_path: &Path,
    state: &mut SessionHookState,
) -> (Vec<String>, bool) {
    let snapshot = std::mem::take(&mut state.config_hashes_snapshot);
    let mut changed = Vec::new();
    for (key, before) in &snapshot {
        let path = if key == USER_CONFIG_SNAPSHOT_KEY {
            user_config_path.to_path_buf()
        } else {
            ws_root.join(key)
        };
        let after = hash_config_file_or_absent(&path);
        if &after != before {
            changed.push(key.clone());
        }
    }
    (changed, !snapshot.is_empty())
}

pub(super) fn expand_tilde_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

/// Zero-allocation recursive path visitor matching every structured key and patch header
/// handled by `collect_raw_paths` (`file_path`, `AbsolutePath`, `Path`, `notebook_path`, `file`,
/// `filename`, `*** Update File:`, `*** Add File:`, `*** Delete File:`, etc.).
pub(super) fn visit_raw_tool_paths<F: FnMut(&str) -> bool>(val: &Value, f: &mut F) -> bool {
    match val {
        Value::String(s) => {
            if s.contains("*** ") {
                for line in s.lines() {
                    for prefix in [
                        "*** Update File:",
                        "*** Add File:",
                        "*** Delete File:",
                        "*** Move to:",
                    ] {
                        if let Some(rest) = line.trim().strip_prefix(prefix) {
                            let p = rest.trim();
                            if !p.is_empty() && f(p) {
                                return true;
                            }
                        }
                    }
                }
            }
            let trimmed = s.trim_start();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                && visit_raw_tool_paths(&parsed, f)
            {
                return true;
            }
            false
        }
        Value::Object(map) => {
            for key in [
                "file_path",
                "filePath",
                "path",
                "Path",
                "AbsolutePath",
                "TargetFile",
                "target_file",
                "target_notebook",
                "notebook_path",
                "file",
                "filename",
            ] {
                if let Some(s) = map.get(key).and_then(Value::as_str)
                    && !s.is_empty()
                    && f(s)
                {
                    return true;
                }
            }
            for nested in [
                "patch", "input", "edits", "files", "items", "changes", "cmd",
            ] {
                if let Some(v) = map.get(nested)
                    && visit_raw_tool_paths(v, f)
                {
                    return true;
                }
            }
            false
        }
        Value::Array(arr) => arr.iter().any(|item| visit_raw_tool_paths(item, f)),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

pub(super) fn direct_tool_targets_repo_config<'a>(
    tool_args: Option<&Value>,
    invocation_cwd: &Path,
    primary_paths: &'a [String],
    sibling_wt_hits: &'a [(PathBuf, String)],
) -> Option<&'a str> {
    for rel_path in primary_paths
        .iter()
        .map(String::as_str)
        .chain(sibling_wt_hits.iter().map(|(_, rel)| rel.as_str()))
    {
        if matches!(
            rel_path,
            ".fireclick/config.toml" | ".fireclick/config.local.toml"
        ) {
            return Some(rel_path);
        }
    }
    let args = tool_args?;
    let mut matched: Option<&'static str> = None;
    let _ = visit_raw_tool_paths(args, &mut |raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !trimmed.contains(".fireclick") {
            return false;
        }
        let expanded = expand_tilde_path(trimmed);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            invocation_cwd.join(expanded)
        };
        let norm = candidate.to_string_lossy().replace('\\', "/");
        if norm.ends_with("/.fireclick/config.local.toml") || norm == ".fireclick/config.local.toml"
        {
            matched = Some(".fireclick/config.local.toml");
            return true;
        }
        if norm.ends_with("/.fireclick/config.toml") || norm == ".fireclick/config.toml" {
            matched = Some(".fireclick/config.toml");
            return true;
        }
        false
    });
    matched
}

pub(super) fn direct_tool_targets_user_config(
    tool_args: Option<&Value>,
    invocation_cwd: &Path,
    user_config_path: &Path,
) -> bool {
    let Some(args) = tool_args else {
        return false;
    };
    let mut canon_user_cfg: Option<Option<PathBuf>> = None;
    let mut user_cfg_norm: Option<String> = None;
    visit_raw_tool_paths(args, &mut |raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !trimmed.contains("config.toml") {
            return false;
        }
        let norm = trimmed.replace('\\', "/");
        let ucfg = user_cfg_norm
            .get_or_insert_with(|| user_config_path.to_string_lossy().replace('\\', "/"));
        if norm.ends_with(".agents/fireclick/config.toml") || &norm == ucfg {
            return true;
        }
        let expanded = expand_tilde_path(trimmed);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            invocation_cwd.join(expanded)
        };
        if candidate == user_config_path {
            return true;
        }
        let c_norm = candidate.to_string_lossy().replace('\\', "/");
        if c_norm.ends_with(".agents/fireclick/config.toml") || &c_norm == ucfg {
            return true;
        }
        let canon_uc =
            canon_user_cfg.get_or_insert_with(|| fs::canonicalize(user_config_path).ok());
        if let Some(uc) = canon_uc
            && let Ok(cc) = fs::canonicalize(&candidate)
            && &cc == uc
        {
            return true;
        }
        false
    })
}

pub(super) fn split_shell_segments(shell_cmd: &str) -> Vec<&str> {
    let mut segs = Vec::new();
    let bytes = shell_cmd.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if b == b';' || b == b'\n' {
                segs.push(&shell_cmd[start..i]);
                start = i + 1;
            } else if (b == b'&' && bytes.get(i + 1) == Some(&b'&'))
                || (b == b'|' && bytes.get(i + 1) == Some(&b'|'))
            {
                segs.push(&shell_cmd[start..i]);
                i += 2;
                start = i;
                continue;
            } else if (b == b'|' && bytes.get(i.wrapping_sub(1)) != Some(&b'>'))
                || (b == b'&'
                    && bytes.get(i.wrapping_sub(1)) != Some(&b'>')
                    && bytes.get(i + 1) != Some(&b'>'))
            {
                segs.push(&shell_cmd[start..i]);
                start = i + 1;
            }
        }
        i += 1;
    }
    if start < shell_cmd.len() {
        segs.push(&shell_cmd[start..]);
    }
    segs
}

pub(super) fn tokenize_shell_segment(seg: &str) -> Vec<String> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_tok = false;
    let chars: Vec<char> = seg.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            cur.push(ch);
            escaped = false;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            if in_double
                && let Some(&next) = chars.get(i + 1)
                && !matches!(next, '"' | '\\' | '$' | '`')
            {
                cur.push(ch);
                has_tok = true;
                i += 1;
                continue;
            }
            escaped = true;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            has_tok = true;
            i += 1;
            continue;
        }
        if !in_single && !in_double && ch.is_whitespace() {
            if has_tok {
                toks.push(std::mem::take(&mut cur));
                has_tok = false;
            }
            i += 1;
            continue;
        }
        cur.push(ch);
        has_tok = true;
        i += 1;
    }
    if has_tok {
        toks.push(cur);
    }
    toks
}

/// Advances past compound shell keywords (`if`, `then`, `else`, `elif`, `do`, `while`, `until`),
/// redirection prefixes, env assignments, and wrapper commands (`env`, `timeout`, `sudo`,
/// `command`, `nohup`, `nice`, `exec`, `time`).
pub(super) fn skip_shell_wrappers(toks: &[String]) -> usize {
    let mut idx = 0usize;
    while idx < toks.len() {
        let raw = toks[idx].as_str();
        let t = raw.trim_start_matches(['(', '{', '!']);
        if t.is_empty()
            || matches!(
                t,
                "if" | "then"
                    | "else"
                    | "elif"
                    | "do"
                    | "command"
                    | "exec"
                    | "time"
                    | "nohup"
                    | "builtin"
            )
            || is_shell_env_assignment(t)
        {
            idx += 1;
            continue;
        }
        if t == "env" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(a, "-u" | "-C" | "-S" | "--unset" | "--chdir") {
                    idx += 2;
                } else if a.starts_with('-') || is_shell_env_assignment(a) {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if t == "timeout" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(a, "-k" | "-s" | "--kill-after" | "--signal") {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            // Skip duration argument (e.g. `30`, `5s`).
            if idx < toks.len() {
                idx += 1;
            }
            continue;
        }
        if t == "sudo" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(
                    a,
                    "-u" | "-g" | "-C" | "-D" | "-h" | "-p" | "-r" | "-t" | "-U"
                ) {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if t == "nice" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if a == "-n" || a == "--adjustment" {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }
    idx
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProtectedConfigDir {
    None,
    Repo,
    User,
}

pub(super) fn classify_protected_config_dir(
    dir_arg: &str,
    user_cfg_dir: Option<&str>,
) -> ProtectedConfigDir {
    let d = dir_arg.trim_end_matches('/');
    if d == ".fireclick" || d.ends_with("/.fireclick") {
        return ProtectedConfigDir::Repo;
    }
    if d == ".agents/fireclick" || d.ends_with("/.agents/fireclick") {
        return ProtectedConfigDir::User;
    }
    if let Some(ucd) = user_cfg_dir {
        let ucd_trim = ucd.trim_end_matches('/');
        if !ucd_trim.is_empty() {
            if d == ucd_trim {
                return ProtectedConfigDir::User;
            }
            let expanded = expand_tilde_path(d).to_string_lossy().replace('\\', "/");
            if expanded.trim_end_matches('/') == ucd_trim {
                return ProtectedConfigDir::User;
            }
        }
    }
    ProtectedConfigDir::None
}

pub(super) fn match_protected_config_target(
    text: &str,
    in_dir: ProtectedConfigDir,
    user_cfg_str: Option<&str>,
) -> Option<&'static str> {
    if text.contains(".fireclick/config.local.toml") {
        return Some(".fireclick/config.local.toml");
    }
    if text.contains(".fireclick/config.toml") {
        return Some(".fireclick/config.toml");
    }
    if text.contains(".agents/fireclick/config.toml")
        || user_cfg_str.is_some_and(|u| !u.is_empty() && text.contains(u))
    {
        return Some("~/.agents/fireclick/config.toml");
    }
    match in_dir {
        ProtectedConfigDir::Repo => {
            if text.contains("config.local.toml") {
                return Some(".fireclick/config.local.toml");
            }
            if text.contains("config.toml") {
                return Some(".fireclick/config.toml");
            }
        }
        ProtectedConfigDir::User => {
            if text.contains("config.toml") {
                return Some("~/.agents/fireclick/config.toml");
            }
        }
        ProtectedConfigDir::None => {}
    }
    None
}

pub(super) fn skip_git_global_flags(mut rest: &[String]) -> &[String] {
    while let Some(first) = rest.first() {
        let f = first.trim_end_matches([')', '}']);
        if matches!(
            f,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--exec-path"
                | "--super-prefix"
                | "--config-env"
        ) {
            rest = if rest.len() >= 2 { &rest[2..] } else { &[] };
        } else if f.starts_with("--git-dir=")
            || f.starts_with("--work-tree=")
            || f.starts_with("--namespace=")
            || f.starts_with("--exec-path=")
            || f.starts_with("--super-prefix=")
            || f.starts_with("--config-env=")
            || (f.starts_with("-c") && f.len() > 2)
            || (f.starts_with("-C") && f.len() > 2)
            || matches!(
                f,
                "--no-pager"
                    | "-p"
                    | "--paginate"
                    | "--bare"
                    | "--no-replace-objects"
                    | "--literal-pathspecs"
                    | "--glob-pathspecs"
                    | "--noglob-pathspecs"
                    | "--icase-pathspecs"
                    | "--no-optional-locks"
                    | "--no-advice"
            )
        {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    rest
}

pub(super) fn short_flag_contains(arg: &str, needle: char) -> bool {
    arg.starts_with('-') && !arg.starts_with("--") && arg.chars().skip(1).any(|c| c == needle)
}

pub(super) fn shell_command_mutates_fireclick_config(
    shell_cmd: &str,
    user_config_path: Option<&Path>,
) -> Option<&'static str> {
    shell_command_mutates_fireclick_config_inner(shell_cmd, user_config_path, 0)
}

pub(super) fn shell_command_mutates_fireclick_config_inner(
    shell_cmd: &str,
    user_config_path: Option<&Path>,
    depth: usize,
) -> Option<&'static str> {
    if depth > 4 {
        return None;
    }
    let user_cfg_owned = user_config_path.map(|p| p.to_string_lossy().replace('\\', "/"));
    let user_cfg_str = user_cfg_owned.as_deref();
    let user_cfg_dir_owned = user_config_path
        .and_then(Path::parent)
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    let user_cfg_dir = user_cfg_dir_owned.as_deref();
    // Zero-alloc fast path when no config/fireclick path token is present anywhere.
    if !shell_cmd.contains("config.toml")
        && !shell_cmd.contains("config.local.toml")
        && !shell_cmd.contains(".fireclick")
        && !shell_cmd.contains(".agents/fireclick")
        && !user_cfg_str.is_some_and(|u| !u.is_empty() && shell_cmd.contains(u))
    {
        return None;
    }

    let mut in_fireclick_dir = ProtectedConfigDir::None;
    for seg in split_shell_segments(shell_cmd) {
        let toks = tokenize_shell_segment(seg);
        // Unwrap `env -S "<cmd>"` / `env --split-string="<cmd>"` BEFORE `skip_shell_wrappers`.
        if let Some(env_pos) = toks
            .iter()
            .position(|t| t.rsplit('/').next() == Some("env"))
            && let Some(s_pos) = toks[env_pos + 1..]
                .iter()
                .position(|a| a == "-S" || a.starts_with("--split-string="))
        {
            let abs = env_pos + 1 + s_pos;
            let inner = if let Some(val) = toks[abs].strip_prefix("--split-string=") {
                Some(val.to_string())
            } else {
                toks.get(abs + 1).cloned()
            };
            if let Some(inner_cmd) = inner
                && let Some(hit) = shell_command_mutates_fireclick_config_inner(
                    &inner_cmd,
                    user_config_path,
                    depth + 1,
                )
            {
                return Some(hit);
            }
        }
        let idx = skip_shell_wrappers(&toks);
        let Some(cmd_raw) = toks.get(idx) else {
            continue;
        };
        let cmd_clean = cmd_raw.trim_matches(['(', '{', ')', '}', '!']);
        let cmd_base = cmd_clean.rsplit('/').next().unwrap_or(cmd_clean);
        let args = &toks[idx + 1..];

        // Track `cd .fireclick` / `cd ~/.agents/fireclick` / `cd <user_cfg_dir>` across segments.
        if cmd_base == "cd" || cmd_base == "pushd" {
            in_fireclick_dir = args.first().map_or(ProtectedConfigDir::None, |dir_arg| {
                classify_protected_config_dir(dir_arg, user_cfg_dir)
            });
            continue;
        }
        if cmd_base == "popd" {
            in_fireclick_dir = ProtectedConfigDir::None;
            continue;
        }

        // Recurse into `eval`, `bash/sh/zsh/dash/fish -c`, `op run --`, `pnpm/npm/yarn exec`, `npx/bunx`.
        if cmd_base == "eval" && !args.is_empty() {
            let joined = args.join(" ");
            if let Some(hit) =
                shell_command_mutates_fireclick_config_inner(&joined, user_config_path, depth + 1)
            {
                return Some(hit);
            }
            continue;
        }
        if matches!(cmd_base, "sh" | "bash" | "zsh" | "dash" | "fish")
            && let Some(c_pos) = args
                .iter()
                .position(|a| a == "-c" || (short_flag_contains(a, 'c') && a.len() <= 4))
            && let Some(inner) = args.get(c_pos + 1)
        {
            if let Some(hit) =
                shell_command_mutates_fireclick_config_inner(inner, user_config_path, depth + 1)
            {
                return Some(hit);
            }
            continue;
        }
        if cmd_base == "op"
            && args.first().map(String::as_str) == Some("run")
            && let Some(dash_pos) = args.iter().position(|a| a == "--")
            && dash_pos + 1 < args.len()
        {
            let joined = args[dash_pos + 1..].join(" ");
            if let Some(hit) =
                shell_command_mutates_fireclick_config_inner(&joined, user_config_path, depth + 1)
            {
                return Some(hit);
            }
            continue;
        }
        if matches!(cmd_base, "pnpm" | "yarn" | "npm")
            && let Some(exec_pos) = args.iter().position(|a| a == "exec" || a == "dlx")
            && exec_pos + 1 < args.len()
        {
            let mut inner_slice = &args[exec_pos + 1..];
            if inner_slice.first().map(String::as_str) == Some("--") {
                inner_slice = &inner_slice[1..];
            }
            if !inner_slice.is_empty() {
                let joined = inner_slice.join(" ");
                if let Some(hit) = shell_command_mutates_fireclick_config_inner(
                    &joined,
                    user_config_path,
                    depth + 1,
                ) {
                    return Some(hit);
                }
            }
            continue;
        }

        // 1. Shell output redirection targeting a protected config file.
        if let Some(redir_hit) =
            has_redirect_to_protected_config(seg, in_fireclick_dir, user_cfg_str)
        {
            return Some(redir_hit);
        }

        // 2. `git checkout -- .fireclick/config*` / `git restore .fireclick/config*`.
        if cmd_base == "git" {
            let rest = skip_git_global_flags(args);
            if let Some(sub) = rest.first().map(|s| s.trim_end_matches([')', '}']))
                && matches!(sub, "checkout" | "restore" | "rm" | "mv")
            {
                for a in &rest[1..] {
                    if let Some(hit) =
                        match_protected_config_target(a, in_fireclick_dir, user_cfg_str)
                    {
                        return Some(hit);
                    }
                }
            }
            continue;
        }

        // 3. `cp`/`mv`/`install`: check destination (and ALSO source for `mv`!) and directory targets.
        if matches!(cmd_base, "cp" | "mv" | "install") {
            let non_flags: Vec<&str> = args
                .iter()
                .map(String::as_str)
                .filter(|a| !a.starts_with('-'))
                .collect();
            if cmd_base == "mv" {
                for arg in &non_flags {
                    if let Some(hit) =
                        match_protected_config_target(arg, in_fireclick_dir, user_cfg_str)
                    {
                        return Some(hit);
                    }
                }
            }
            if let Some(last) = non_flags.last() {
                if let Some(hit) =
                    match_protected_config_target(last, in_fireclick_dir, user_cfg_str)
                {
                    return Some(hit);
                }
                match classify_protected_config_dir(last, user_cfg_dir) {
                    ProtectedConfigDir::Repo => {
                        if non_flags
                            .iter()
                            .take(non_flags.len().saturating_sub(1))
                            .any(|s| s.contains("config.toml") || s.contains("config.local.toml"))
                        {
                            return Some(
                                if non_flags.iter().any(|s| s.contains("config.local.toml")) {
                                    ".fireclick/config.local.toml"
                                } else {
                                    ".fireclick/config.toml"
                                },
                            );
                        }
                    }
                    ProtectedConfigDir::User => {
                        if non_flags
                            .iter()
                            .take(non_flags.len().saturating_sub(1))
                            .any(|s| s.contains("config.toml"))
                        {
                            return Some("~/.agents/fireclick/config.toml");
                        }
                    }
                    ProtectedConfigDir::None => {}
                }
            }
            continue;
        }

        let Some(seg_target) = match_protected_config_target(seg, in_fireclick_dir, user_cfg_str)
        else {
            continue;
        };

        match cmd_base {
            "tee" | "rm" | "truncate" | "touch" | "chmod" | "chown" | "ln" | "dd" | "unlink"
            | "shred" | "patch" => {
                return Some(seg_target);
            }
            "sed" => {
                if args
                    .iter()
                    .any(|a| short_flag_contains(a, 'i') || a.starts_with("--in-place"))
                {
                    return Some(seg_target);
                }
            }
            "perl" => {
                if args.iter().any(|a| short_flag_contains(a, 'i')) {
                    return Some(seg_target);
                }
                let lower = seg.to_ascii_lowercase();
                if ["open(", "unlink", "rename", "syswrite", "truncate"]
                    .iter()
                    .any(|k| lower.contains(k))
                {
                    return Some(seg_target);
                }
            }
            "python" | "python3" | "node" | "ruby" => {
                let lower = seg.to_ascii_lowercase();
                if [
                    "write",
                    "open(",
                    "truncate",
                    "unlink",
                    "remove",
                    "rename",
                    "replace",
                    "writefile",
                    "appendfile",
                    "rmsync",
                    "shutil.",
                    "write_text",
                    "write_bytes",
                    "file.write",
                    "file.delete",
                    "fileutils.",
                ]
                .iter()
                .any(|k| lower.contains(k))
                {
                    return Some(seg_target);
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) fn has_redirect_to_protected_config(
    seg: &str,
    in_fireclick_dir: ProtectedConfigDir,
    user_cfg_str: Option<&str>,
) -> Option<&'static str> {
    let mut rest = seg;
    while let Some(pos) = rest.find('>') {
        let after = rest[pos + 1..].trim_start_matches(['>', '|', '&']);
        let next_tok = after
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['"', '\'', ')', '}']);
        if let Some(hit) = match_protected_config_target(next_tok, in_fireclick_dir, user_cfg_str) {
            return Some(hit);
        }
        rest = &rest[pos + 1..];
    }
    None
}

pub(super) fn is_shell_env_assignment(tok: &str) -> bool {
    let Some((name, _val)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(super) fn is_whole_tree_git_stage_or_commit(shell_cmd: &str) -> bool {
    is_whole_tree_git_stage_or_commit_inner(shell_cmd, 0)
}

pub(super) fn is_whole_tree_git_stage_or_commit_inner(shell_cmd: &str, depth: usize) -> bool {
    if depth > 4 || !shell_cmd.contains("git") {
        return false;
    }
    for seg in split_shell_segments(shell_cmd) {
        let toks = tokenize_shell_segment(seg);
        let idx = skip_shell_wrappers(&toks);
        let Some(cmd_tok) = toks.get(idx) else {
            continue;
        };
        let cmd_clean = cmd_tok.trim_matches(['(', '{', ')', '}', '!']);
        let cmd_base = cmd_clean.rsplit('/').next().unwrap_or(cmd_clean);
        if matches!(cmd_base, "sh" | "bash" | "zsh" | "dash")
            && let Some(c_pos) = toks[idx + 1..]
                .iter()
                .position(|a| a == "-c" || (short_flag_contains(a, 'c') && a.len() <= 4))
            && let Some(inner) = toks.get(idx + 1 + c_pos + 1)
            && is_whole_tree_git_stage_or_commit_inner(inner, depth + 1)
        {
            return true;
        }
        if cmd_base != "git" {
            continue;
        }
        let rest = skip_git_global_flags(&toks[idx + 1..]);
        let Some(sub_raw) = rest.first() else {
            continue;
        };
        let sub = sub_raw.trim_end_matches([')', '}']);
        let args = &rest[1..];
        if sub == "add"
            && args.iter().any(|raw| {
                let a = raw.trim_end_matches([')', '}']);
                matches!(a, "-A" | "--all" | "." | "./" | "-u" | "--update")
                    || (a.starts_with('-')
                        && !a.starts_with("--")
                        && a.chars().skip(1).any(|c| matches!(c, 'A' | 'u')))
            })
        {
            return true;
        }
        if sub == "commit" {
            let mut skip_next = false;
            for raw in args {
                let a = raw.trim_end_matches([')', '}']);
                if skip_next {
                    skip_next = false;
                    continue;
                }
                if a == "--" {
                    break;
                }
                if matches!(
                    a,
                    "-m" | "--message"
                        | "-F"
                        | "--file"
                        | "-C"
                        | "-c"
                        | "--author"
                        | "--date"
                        | "--template"
                        | "--cleanup"
                        | "--fixup"
                        | "--squash"
                        | "--reedit-message"
                        | "--reuse-message"
                        | "--trailer"
                ) {
                    skip_next = true;
                    continue;
                }
                if a == "-a" || a == "--all" {
                    return true;
                }
                if a.starts_with('-') && !a.starts_with("--") {
                    // Stop scanning short-flag bundle on value-taking flags like `-m` or `-F`
                    // so `git commit -ma` (`-m "a"`) is NOT misclassified as `-a`.
                    for ch in a.chars().skip(1) {
                        if matches!(ch, 'm' | 'F' | 'C' | 'c' | 't') {
                            break;
                        }
                        if ch == 'a' {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

pub(super) fn find_foreign_dirty_git_paths(
    workspace_root: &Path,
    edited_files: &BTreeSet<String>,
    own_lease_globs: &[String],
) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["status", "--porcelain", "-uall"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut foreign = Vec::new();
    for line in text.lines() {
        if line.len() < 4 {
            continue;
        }
        let raw_path = line[3..].trim();
        let target = raw_path
            .rsplit_once(" -> ")
            .map_or(raw_path, |(_, dst)| dst)
            .trim_matches('"');
        let norm = normalize_rel_path(target);
        if norm.is_empty()
            || norm.starts_with(".fireclick/")
            || norm.starts_with(".worktrees/")
            || norm.starts_with(".agents/")
            || norm.starts_with(".claude")
            || norm.starts_with(".grok")
        {
            continue;
        }
        let owned = edited_files.contains(&norm)
            || own_lease_globs.iter().any(|pat| glob_matches(pat, &norm));
        if !owned && !foreign.contains(&norm) {
            foreign.push(norm);
        }
    }
    foreign
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MultiRootMatch {
    None,
    Unique(PathBuf),
    Ambiguous,
}

pub(super) fn is_mutating_file_tool(tool_name: &str, tool_args: &Value) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "write"
            | "edit"
            | "multiedit"
            | "multi_edit"
            | "notebookedit"
            | "editnotebook"
            | "apply_patch"
            | "search_replace"
            | "strreplace"
            | "str_replace"
            | "write_file"
            | "edit_file"
            | "create_file"
            | "update_file"
            | "delete_file"
            | "patch_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    ) {
        return true;
    }
    let mcp_write_check = |name_lower: &str| {
        (name_lower.starts_with("mcp__") || name_lower.starts_with("mcp_"))
            && (name_lower.contains("write_file")
                || name_lower.contains("edit_file")
                || name_lower.contains("create_file")
                || name_lower.contains("update_file")
                || name_lower.contains("delete_file")
                || name_lower.contains("patch_file")
                || name_lower.contains("write_to_file")
                || name_lower.contains("replace_file"))
    };
    if mcp_write_check(&lower) {
        return true;
    }
    if lower == "call_mcp_tool" {
        for cand in super::extract_effective_tool_names(tool_name, tool_args) {
            let cl = cand.to_ascii_lowercase();
            if cl != "call_mcp_tool"
                && (matches!(
                    cl.as_str(),
                    "write_file"
                        | "edit_file"
                        | "create_file"
                        | "update_file"
                        | "delete_file"
                        | "patch_file"
                        | "write_to_file"
                        | "replace_file_content"
                ) || mcp_write_check(&cl))
            {
                return true;
            }
        }
    }
    // Also detect raw Codex `apply_patch` payloads even if tool_name is custom.
    if let Some(s) = tool_args.as_str() {
        return s.contains("*** Update File:") || s.contains("*** Add File:");
    }
    tool_args
        .get("patch")
        .and_then(Value::as_str)
        .is_some_and(|p| p.contains("*** Update File:") || p.contains("*** Add File:"))
}

pub(super) struct WorkspaceToolPaths {
    pub(super) in_workspace: Vec<String>,
    pub(super) shell_in_workspace_files: Vec<String>,
    pub(super) saw_foreign_path: bool,
    pub(super) touched_workspace_via_cmd: bool,
}

/// Resolves `raw` relative to `base` walking components left-to-right: resolves symlinks on
/// every existing prefix AND collapses `..` components before checking containment so neither
/// `/ws/A/../B/private.txt`, `/ws/A/symlink_to_B/private.txt`, nor relative `../B/private.txt`
/// can bypass workspace containment (R6-C2).
pub(super) fn resolve_path_kernel_like(base: &Path, raw: &Path) -> PathBuf {
    use std::path::Component;
    let mut cur = if raw.is_absolute() {
        PathBuf::new()
    } else {
        canonicalize_or_existing_ancestor_hook(base)
    };
    for comp in raw.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::ParentDir => {
                if let Ok(c) = fs::canonicalize(&cur) {
                    cur = c;
                }
                cur.pop();
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(c) = fs::canonicalize(&cur) {
                    cur = c;
                }
            }
        }
    }
    cur
}

pub(super) fn is_benign_system_shell_path(resolved: &Path) -> bool {
    let benign_exact = ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr"];
    if benign_exact.iter().any(|p| resolved == Path::new(p)) {
        return true;
    }
    let benign_prefixes = [
        "/bin",
        "/sbin",
        "/usr/bin",
        "/usr/sbin",
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/System",
    ];
    benign_prefixes
        .iter()
        .any(|p| resolved.starts_with(Path::new(p)))
}

pub(super) fn extract_cmd_string_from_args(tool_args: &Value) -> Option<String> {
    for key in ["CommandLine", "command", "cmd", "script"] {
        if let Some(s) = tool_args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    if let Some(arr) = tool_args.get("command").and_then(Value::as_array) {
        let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            return Some(joined.join(" "));
        }
    }
    None
}

#[derive(Debug, Clone)]
pub(super) struct ShellToken {
    pub(super) text: String,
    pub(super) is_redir_target: bool,
    pub(super) is_heredoc_delim: bool,
    pub(super) was_quoted: bool,
    pub(super) has_non_home_dollar: bool,
    pub(super) has_ansic_quote: bool,
    pub(super) has_unquoted_glob: bool,
    pub(super) has_unquoted_brace: bool,
    pub(super) has_unquoted_tilde: bool,
}

#[derive(Debug)]
pub(super) struct ParsedShell {
    pub(super) segments: Vec<Vec<ShellToken>>,
    pub(super) has_subshell: bool,
    pub(super) has_heredoc: bool,
    pub(super) has_extglob: bool,
}

pub(super) fn is_literal_home_var_at_start(
    cur: &str,
    chars: &std::iter::Peekable<std::str::Chars<'_>>,
) -> bool {
    if !cur.is_empty() {
        return false;
    }
    let mut look = chars.clone();
    if look.next() != Some('H')
        || look.next() != Some('O')
        || look.next() != Some('M')
        || look.next() != Some('E')
    {
        return false;
    }
    matches!(
        look.next(),
        None | Some('/' | '"' | '\'' | ';' | '|' | '&' | '<' | '>' | '(' | ')')
    ) || chars.clone().nth(4).is_some_and(char::is_whitespace)
}

pub(super) fn is_bash_named_fd_token(tok: &str) -> bool {
    tok.starts_with('{')
        && tok.ends_with('}')
        && tok.len() > 2
        && is_posix_env_var_name(&tok[1..tok.len() - 1])
}

/// Complete POSIX/Bash/Zsh lexical splitter for containment and attribution (R9-C2..R14-H4):
/// - Strips POSIX `\<newline>` (and `\<CR><LF>`) continuations unquoted and inside `"..."`.
/// - Skips `<<` / `<<-` heredoc bodies so literal text inside heredocs is never parsed as syntax.
/// - Tracks per-token quote-aware metadata (`is_redir_target`, `is_heredoc_delim`,
///   `has_non_home_dollar`, `has_ansic_quote`, `has_unquoted_glob`, `has_unquoted_brace`).
/// - Classifies `IO_NUMBER` and Bash `{fd}>` prefixes strictly when unquoted, adjacent to `<`/`>`,
///   and `!next_is_redir` (preserving Zsh `< 123>/dev/null` target `123`!).
/// - Consumes all POSIX/Bash/Zsh redirection operators (`<<`, `<<-`, `<<<`, `>>`, `>>|`, `>>!`,
///   `<>`, `>|`, `>!`, `<&`, `>&`, `&>`, `&>>`, `&>|`, `&>!`, `&>>|`, `&>>!`) and `|&`.
pub(super) fn split_shell_items(cmd: &str) -> ParsedShell {
    let mut segments: Vec<Vec<ShellToken>> = Vec::new();
    let mut seg: Vec<ShellToken> = Vec::new();
    let mut cur = String::new();
    let mut cur_was_quoted = false;
    let mut cur_has_non_home_dollar = false;
    let mut cur_has_ansic = false;
    let mut cur_has_glob = false;
    let mut cur_has_brace = false;
    let mut cur_has_tilde = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut next_is_redir = false;
    let mut next_is_heredoc: Option<bool> = None;
    let mut pending_heredocs: std::collections::VecDeque<(String, bool)> =
        std::collections::VecDeque::new();
    let mut has_subshell = false;
    let mut has_heredoc = false;
    let mut has_extglob = false;

    #[allow(clippy::too_many_arguments)]
    let flush_tok =
        |cur: &mut String,
         cur_was_quoted: &mut bool,
         cur_has_non_home_dollar: &mut bool,
         cur_has_ansic: &mut bool,
         cur_has_glob: &mut bool,
         cur_has_brace: &mut bool,
         cur_has_tilde: &mut bool,
         seg: &mut Vec<ShellToken>,
         next_is_redir: &mut bool,
         next_is_heredoc: &mut Option<bool>,
         pending_heredocs: &mut std::collections::VecDeque<(String, bool)>| {
            if !cur.is_empty() || *cur_was_quoted {
                let text = std::mem::take(cur);
                let is_heredoc_delim = if let Some(strip_tabs) = next_is_heredoc.take() {
                    pending_heredocs.push_back((text.clone(), strip_tabs));
                    true
                } else {
                    false
                };
                seg.push(ShellToken {
                    text,
                    is_redir_target: *next_is_redir,
                    is_heredoc_delim,
                    was_quoted: *cur_was_quoted,
                    has_non_home_dollar: *cur_has_non_home_dollar,
                    has_ansic_quote: *cur_has_ansic,
                    has_unquoted_glob: *cur_has_glob,
                    has_unquoted_brace: *cur_has_brace,
                    has_unquoted_tilde: *cur_has_tilde,
                });
                *next_is_redir = false;
                *cur_was_quoted = false;
                *cur_has_non_home_dollar = false;
                *cur_has_ansic = false;
                *cur_has_glob = false;
                *cur_has_brace = false;
                *cur_has_tilde = false;
            }
        };
    let flush_seg = |seg: &mut Vec<ShellToken>,
                     segments: &mut Vec<Vec<ShellToken>>,
                     next_is_redir: &mut bool,
                     next_is_heredoc: &mut Option<bool>| {
        *next_is_redir = false;
        *next_is_heredoc = None;
        if !seg.is_empty() {
            segments.push(std::mem::take(seg));
        }
    };

    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        if escaped {
            if in_double {
                if ch == '\n' {
                    // POSIX double-quote `\<newline>` line continuation: discard both!
                } else if ch == '\r' && chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                } else if matches!(ch, '"' | '\\' | '$' | '`') {
                    cur.push(ch);
                } else {
                    cur.push('\\');
                    cur.push(ch);
                }
            } else if ch == '\n' {
                // POSIX unquoted `\<newline>` line continuation: discard both!
            } else if ch == '\r' && chars.peek() == Some(&'\n') {
                let _ = chars.next();
            } else {
                cur_was_quoted = true;
                cur.push(ch);
            }
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '$' {
                if !is_literal_home_var_at_start(&cur, &chars) {
                    cur_has_non_home_dollar = true;
                }
                cur.push('$');
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => {
                // Peek for POSIX `\<newline>` continuation before marking quoted so `123\<newline>>`
                // and `c\<newline>d` behave identically to POSIX shell tokenization!
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                } else if chars.peek() == Some(&'\r') {
                    let mut look = chars.clone();
                    let _ = look.next();
                    if look.next() == Some('\n') {
                        let _ = chars.next();
                        let _ = chars.next();
                    } else {
                        escaped = true;
                    }
                } else {
                    escaped = true;
                }
            }
            '\'' => {
                cur_was_quoted = true;
                in_single = true;
            }
            '"' => {
                cur_was_quoted = true;
                in_double = true;
            }
            '$' => {
                if let Some(&q) = chars.peek()
                    && (q == '\'' || q == '"')
                {
                    // ANSI-C `$'...'` or locale `$"..."` quoting: consume balanced string and mark
                    // `has_ansic_quote = true` so dynamic/control-escaped tokens fail closed!
                    let _ = chars.next();
                    cur_was_quoted = true;
                    cur_has_ansic = true;
                    let mut q_esc = false;
                    for qc in chars.by_ref() {
                        if q_esc {
                            cur.push(qc);
                            q_esc = false;
                            continue;
                        }
                        if qc == '\\' {
                            q_esc = true;
                            continue;
                        }
                        if qc == q {
                            break;
                        }
                        cur.push(qc);
                    }
                } else {
                    if !is_literal_home_var_at_start(&cur, &chars) {
                        cur_has_non_home_dollar = true;
                    }
                    cur.push('$');
                }
            }
            '#' if cur.is_empty() && !cur_was_quoted => {
                while let Some(&nc) = chars.peek() {
                    if nc == '\n' {
                        break;
                    }
                    let _ = chars.next();
                }
            }
            '(' => {
                if !cur_was_quoted && !cur.is_empty() && cur.ends_with(['!', '?', '+', '*', '@']) {
                    has_extglob = true;
                }
                has_subshell = true;
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
            }
            ')' => {
                has_subshell = true;
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
            }
            '&' => {
                if chars.peek() == Some(&'>') {
                    // Bash/Zsh `&>`, `&>>`, `&>|`, `&>!`, `&>>|`, `&>>!` redirect stdout+stderr
                    // within the SAME segment!
                    flush_tok(
                        &mut cur,
                        &mut cur_was_quoted,
                        &mut cur_has_non_home_dollar,
                        &mut cur_has_ansic,
                        &mut cur_has_glob,
                        &mut cur_has_brace,
                        &mut cur_has_tilde,
                        &mut seg,
                        &mut next_is_redir,
                        &mut next_is_heredoc,
                        &mut pending_heredocs,
                    );
                    let _ = chars.next(); // consume `>`
                    if chars.peek() == Some(&'>') {
                        let _ = chars.next();
                    }
                    if matches!(chars.peek(), Some('|' | '!')) {
                        let _ = chars.next();
                    }
                    next_is_redir = true;
                } else {
                    flush_tok(
                        &mut cur,
                        &mut cur_was_quoted,
                        &mut cur_has_non_home_dollar,
                        &mut cur_has_ansic,
                        &mut cur_has_glob,
                        &mut cur_has_brace,
                        &mut cur_has_tilde,
                        &mut seg,
                        &mut next_is_redir,
                        &mut next_is_heredoc,
                        &mut pending_heredocs,
                    );
                    flush_seg(
                        &mut seg,
                        &mut segments,
                        &mut next_is_redir,
                        &mut next_is_heredoc,
                    );
                    if chars.peek() == Some(&'&') {
                        let _ = chars.next();
                    }
                }
            }
            '|' => {
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
                if matches!(chars.peek(), Some('|' | '&')) {
                    let _ = chars.next();
                }
            }
            ';' => {
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
            }
            '\n' | '\r' => {
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
                if ch == '\n' && !pending_heredocs.is_empty() {
                    while let Some((delim, strip_tabs)) = pending_heredocs.pop_front() {
                        let mut line = String::new();
                        loop {
                            line.clear();
                            let mut saw_any = false;
                            for hc in chars.by_ref() {
                                saw_any = true;
                                if hc == '\n' {
                                    break;
                                }
                                line.push(hc);
                            }
                            if !saw_any {
                                break;
                            }
                            let trimmed = line.trim_end_matches('\r');
                            let candidate = if strip_tabs {
                                trimmed.trim_start_matches('\t')
                            } else {
                                trimmed
                            };
                            if candidate == delim {
                                break;
                            }
                        }
                    }
                }
            }
            '<' | '>' => {
                // R13-H1 + R14-H2: Classify POSIX `IO_NUMBER` and Bash `{fd}>` ONLY when unquoted,
                // adjacent to `<`/`>`, AND `!next_is_redir` (so Zsh `< 123>/dev/null` preserves
                // `123` as the redirection target of `<` instead of discarding it!).
                let is_fd_prefix = !cur.is_empty()
                    && !cur_was_quoted
                    && !next_is_redir
                    && (cur.chars().all(|c| c.is_ascii_digit()) || is_bash_named_fd_token(&cur));
                if is_fd_prefix {
                    cur.clear();
                    cur_has_brace = false;
                    cur_has_glob = false;
                    cur_has_tilde = false;
                    cur_has_non_home_dollar = false;
                    cur_has_ansic = false;
                } else {
                    flush_tok(
                        &mut cur,
                        &mut cur_was_quoted,
                        &mut cur_has_non_home_dollar,
                        &mut cur_has_ansic,
                        &mut cur_has_glob,
                        &mut cur_has_brace,
                        &mut cur_has_tilde,
                        &mut seg,
                        &mut next_is_redir,
                        &mut next_is_heredoc,
                        &mut pending_heredocs,
                    );
                }
                if ch == '>' {
                    if chars.peek() == Some(&'>') {
                        let _ = chars.next();
                        if matches!(chars.peek(), Some('|' | '!')) {
                            let _ = chars.next();
                        }
                    } else if matches!(chars.peek(), Some('|' | '!' | '&')) {
                        let _ = chars.next();
                    }
                } else if chars.peek() == Some(&'<') {
                    let _ = chars.next();
                    if chars.peek() == Some(&'<') {
                        let _ = chars.next(); // `<<<` here-string
                    } else {
                        let strip_tabs = if chars.peek() == Some(&'-') {
                            let _ = chars.next();
                            true
                        } else {
                            false
                        };
                        has_heredoc = true;
                        next_is_heredoc = Some(strip_tabs);
                    }
                } else if matches!(chars.peek(), Some('>' | '&')) {
                    let _ = chars.next();
                }
                next_is_redir = true;
            }
            c if c.is_whitespace() => {
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
            }
            '*' | '?' | '[' => {
                cur_has_glob = true;
                cur.push(ch);
            }
            '{' | '}' => {
                cur_has_brace = true;
                cur.push(ch);
            }
            '~' => {
                if cur.is_empty() || cur.ends_with(['=', ':', '{', ',']) {
                    cur_has_tilde = true;
                }
                cur.push(ch);
            }
            c => cur.push(c),
        }
    }
    flush_tok(
        &mut cur,
        &mut cur_was_quoted,
        &mut cur_has_non_home_dollar,
        &mut cur_has_ansic,
        &mut cur_has_glob,
        &mut cur_has_brace,
        &mut cur_has_tilde,
        &mut seg,
        &mut next_is_redir,
        &mut next_is_heredoc,
        &mut pending_heredocs,
    );
    flush_seg(
        &mut seg,
        &mut segments,
        &mut next_is_redir,
        &mut next_is_heredoc,
    );
    ParsedShell {
        segments,
        has_subshell,
        has_heredoc,
        has_extglob,
    }
}

/// Strictly pure path-operand read utilities permitted for unanchored multi-workspace shell
/// attribution when NO execution directory (`payload.cwd` or `tool_workdir`) is supplied (R14-H1).
/// Commands that execute scripts (`sh`, `bash`, `python`, `node`, `env`, `./run.sh`), take a
/// positional regex/program before files (`grep`, `rg`, `sed`, `awk`), or scan `$PWD` (`find`)
/// are excluded by construction.
pub(super) const UNANCHORED_SAFE_PATH_COMMANDS: &[&str] = &[
    "cat",
    "head",
    "tail",
    "wc",
    "nl",
    "ls",
    "stat",
    "file",
    "diff",
    "cmp",
    "readlink",
    "realpath",
    "shasum",
    "sha256sum",
    "md5",
    "md5sum",
    "bat",
];

pub(super) fn is_clean_absolute_unanchored_path(s: &str) -> bool {
    s.starts_with('/')
        && !s.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    ';' | '|'
                        | '&'
                        | '<'
                        | '>'
                        | '('
                        | ')'
                        | '$'
                        | '`'
                        | '*'
                        | '?'
                        | '['
                        | '{'
                        | '}'
                )
        })
}

/// Returns `true` when a shell command without a declared execution directory cannot be proven
/// strictly confined to `matched_root` (R10-C1..R14-H1): requires a positive allowlist command,
/// zero dynamic/glob/brace/subshell/heredoc constructs, no relative executables, and every
/// positional operand and redirection target resolving cleanly inside `matched_root` (or benign
/// `/dev/null` for redirections).
pub(super) fn shell_command_has_unanchored_operands(
    cmd: &str,
    matched_root: &Path,
    expanded_mounts: &[PathBuf],
) -> bool {
    if cmd.contains("$(") || cmd.contains('`') {
        return true;
    }
    let parsed = split_shell_items(cmd);
    if parsed.has_subshell || parsed.has_heredoc || parsed.has_extglob || parsed.segments.is_empty()
    {
        return true;
    }
    let canon_matched =
        fs::canonicalize(matched_root).unwrap_or_else(|_| matched_root.to_path_buf());
    for tokens in &parsed.segments {
        if tokens.iter().any(|t| {
            t.has_non_home_dollar
                || t.has_ansic_quote
                || t.has_unquoted_glob
                || t.has_unquoted_brace
                || t.is_heredoc_delim
        }) {
            return true;
        }
        let mut idx = 0usize;
        while idx < tokens.len() {
            let tok = &tokens[idx];
            if tok.is_redir_target {
                if !is_clean_absolute_unanchored_path(&tok.text) {
                    return true;
                }
                let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(&tok.text));
                if !fc_core::is_path_owned_by_workspace(&resolved, &canon_matched, expanded_mounts)
                    && !is_benign_system_shell_path(&resolved)
                {
                    return true;
                }
                idx += 1;
                continue;
            }
            if let Some((lhs, rhs)) = tok.text.split_once('=')
                && is_posix_env_var_name(lhs)
            {
                if lhs == "CDPATH" {
                    return true;
                }
                if !rhs.is_empty() {
                    if !is_clean_absolute_unanchored_path(rhs) {
                        return true;
                    }
                    let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(rhs));
                    if !fc_core::is_path_owned_by_workspace(
                        &resolved,
                        &canon_matched,
                        expanded_mounts,
                    ) {
                        return true;
                    }
                }
                idx += 1;
                continue;
            }
            break;
        }
        let Some(cmd_tok) = tokens.get(idx) else {
            return true;
        };
        if cmd_tok.text.is_empty()
            || ((cmd_tok.text.contains('/') || cmd_tok.text.contains('\\'))
                && !cmd_tok.text.starts_with('/'))
        {
            return true;
        }
        let cmd_name = Path::new(&cmd_tok.text)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(cmd_tok.text.as_str());
        if !UNANCHORED_SAFE_PATH_COMMANDS.contains(&cmd_name) {
            return true;
        }
        let mut after_double_dash = false;
        let mut has_abs_operand = false;
        let mut flag_count = 0usize;
        for tok in &tokens[idx + 1..] {
            if tok.is_redir_target {
                if !is_clean_absolute_unanchored_path(&tok.text) {
                    return true;
                }
                let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(&tok.text));
                if !fc_core::is_path_owned_by_workspace(&resolved, &canon_matched, expanded_mounts)
                    && !is_benign_system_shell_path(&resolved)
                {
                    return true;
                }
                continue;
            }
            if tok.text.is_empty() {
                continue;
            }
            if tok.text.starts_with('/') {
                if !is_clean_absolute_unanchored_path(&tok.text) {
                    return true;
                }
                let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(&tok.text));
                if !fc_core::is_path_owned_by_workspace(&resolved, &canon_matched, expanded_mounts)
                {
                    return true;
                }
                has_abs_operand = true;
                continue;
            }
            if !after_double_dash {
                if tok.text == "--" {
                    after_double_dash = true;
                    continue;
                }
                if let Some(long_rest) = tok.text.strip_prefix("--") {
                    if let Some((_, rhs)) = long_rest.split_once('=')
                        && !rhs.is_empty()
                    {
                        if !is_clean_absolute_unanchored_path(rhs) {
                            return true;
                        }
                        let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(rhs));
                        if !fc_core::is_path_owned_by_workspace(
                            &resolved,
                            &canon_matched,
                            expanded_mounts,
                        ) {
                            return true;
                        }
                    }
                    flag_count += 1;
                    if flag_count > 1 {
                        return true;
                    }
                    continue;
                }
                if let Some(short_rest) = tok.text.strip_prefix('-') {
                    let mut chs = short_rest.chars();
                    let is_single_ascii_flag =
                        chs.next().is_some_and(|c| c.is_ascii_alphanumeric())
                            && chs.next().is_none();
                    if is_single_ascii_flag && flag_count == 0 {
                        flag_count += 1;
                        continue;
                    }
                    return true;
                }
            }
            return true;
        }
        if !has_abs_operand {
            return true;
        }
    }
    false
}

/// Extracts tool-specific execution directory fields (`workdir`, `cwd`, `working_directory`, etc.)
/// so commands executed in a foreign directory (e.g. Codex `exec_command { cmd, workdir }`) cannot
/// bypass workspace containment (R8-C3).
pub(super) fn extract_tool_workdir(tool_args: &Value) -> Option<PathBuf> {
    for key in [
        "workdir",
        "work_dir",
        "working_directory",
        "workingDirectory",
        "cwd",
        "Cwd",
        "dir",
        "directory",
    ] {
        if let Some(s) = tool_args.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(PathBuf::from(s));
        }
    }
    None
}

pub(super) fn is_posix_env_var_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub(super) fn expand_shell_home_or_path(raw: &str, home_dir: Option<&Path>) -> Option<PathBuf> {
    if raw == "~" {
        return home_dir.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home_dir.map(|h| h.join(rest));
    }
    if raw.starts_with('~') {
        // R15-H3: Non-default tilde expansion (`~user`, `~-`, `~+`, `~1/...`) fails closed (`None`)!
        return None;
    }
    if raw == "$HOME" {
        return home_dir.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("$HOME/") {
        return home_dir.map(|h| h.join(rest));
    }
    Some(PathBuf::from(raw))
}

/// Collects candidate path operands from a single shell token at `seg_base`:
/// 1. Always preserves the complete token (protecting `./external=archive/private.txt` — R8-C2).
/// 2. Extracts the RHS of `--flag=value` and `ENV_VAR=value` tokens.
/// 3. Walks EVERY valid UTF-8 char boundary after an arbitrary-length ASCII short-option prefix
///    (NO arbitrary 3-char limit — catches `-Finfr9_ext/private.txt`, `-fexternal/private.txt`,
///    `-Cexternal`, etc. with zero UTF-8 slicing panics — R9-C2 + R10-C2 + R10-H1!).
pub(super) fn push_shell_token_candidates(raw_tok: &str, seg_base: &Path, out: &mut Vec<String>) {
    if raw_tok.is_empty() {
        return;
    }
    out.push(raw_tok.to_string());
    if let Some((lhs, rhs)) = raw_tok.split_once('=')
        && !rhs.is_empty()
        && (lhs.starts_with('-') || is_posix_env_var_name(lhs))
    {
        out.push(rhs.to_string());
    }
    if let Some(after_dash) = raw_tok.strip_prefix('-')
        && !after_dash.starts_with('-')
    {
        for (char_pos, (byte_idx, _)) in after_dash.char_indices().enumerate() {
            if char_pos == 0 {
                continue;
            }
            let flag_prefix = &after_dash[..byte_idx];
            if !flag_prefix.chars().all(|c| c.is_ascii_alphanumeric()) {
                break;
            }
            let suffix = &after_dash[byte_idx..];
            if suffix.is_empty() {
                continue;
            }
            let has_path_sep = suffix.contains('/') || suffix.contains('\\');
            let looks_like_glued_path = if suffix.starts_with('/')
                || suffix.starts_with("./")
                || suffix.starts_with("../")
                || suffix == ".."
                || suffix == "~"
                || suffix.starts_with("~/")
                || suffix.starts_with("$HOME/")
                || suffix.split(['/', '\\']).any(|s| s == "..")
            {
                true
            } else if has_path_sep {
                char_pos == 1
                    || suffix
                        .split(['/', '\\'])
                        .next()
                        .filter(|first| !first.is_empty())
                        .is_some_and(|first| {
                            std::fs::symlink_metadata(seg_base.join(first)).is_ok()
                        })
            } else if char_pos == 1 {
                suffix.starts_with('~')
                    || suffix.starts_with('$')
                    || suffix.contains(['*', '?', '[', '{'])
                    || (suffix.len() > 1
                        && std::fs::symlink_metadata(seg_base.join(suffix)).is_ok())
                    || std::fs::symlink_metadata(seg_base.join(suffix))
                        .is_ok_and(|m| m.file_type().is_symlink())
            } else {
                suffix.contains(['*', '?', '[', '{'])
                    || std::fs::symlink_metadata(seg_base.join(suffix))
                        .is_ok_and(|m| m.file_type().is_symlink())
            };
            if looks_like_glued_path {
                out.push(suffix.to_string());
            }
        }
    }
}

/// Expands simple Bash/Zsh brace expressions (`{a,b}` and ASCII `{a..f}` / `{1..10}` ranges),
/// returning `None` on nested braces or cardinality overflow (> `limit`) so callers fail closed.
pub(super) fn expand_shell_braces(input: &str, limit: usize) -> Option<Vec<String>> {
    let Some(open) = input.find('{') else {
        return Some(vec![input.to_string()]);
    };
    let rest = &input[open + 1..];
    let Some(rel_close) = rest.find('}') else {
        return Some(vec![input.to_string()]);
    };
    let inner = &rest[..rel_close];
    if inner.contains('{') {
        return None;
    }
    let prefix = &input[..open];
    let suffix = &rest[rel_close + 1..];

    let alternatives: Vec<String> = if inner.contains(',') {
        inner.split(',').map(str::to_string).collect()
    } else if let Some((lo, hi)) = inner.split_once("..") {
        if hi.contains("..") {
            return None;
        }
        if let (Ok(a), Ok(b)) = (lo.parse::<i64>(), hi.parse::<i64>()) {
            let span = a.abs_diff(b).saturating_add(1);
            if span as usize > limit {
                return None;
            }
            // R15-H2 + R16-L1: Emit BOTH zero-padded (Bash 4+/Zsh) and unpadded (macOS `/bin/bash`
            // 3.2) forms for zero-padded integer ranges (`{01..02}` -> `01`, `1`, `02`, `2`).
            let lo_digits = lo.strip_prefix('-').unwrap_or(lo);
            let hi_digits = hi.strip_prefix('-').unwrap_or(hi);
            let zero_pad = (lo_digits.len() > 1 && lo_digits.starts_with('0'))
                || (hi_digits.len() > 1 && hi_digits.starts_with('0'));
            let width = if zero_pad { lo.len().max(hi.len()) } else { 0 };
            let push_num = |out: &mut Vec<String>, n: i64| {
                let unpadded = n.to_string();
                if width > 0 {
                    let padded = if n < 0 {
                        format!("-{:0w$}", n.unsigned_abs(), w = width.saturating_sub(1))
                    } else {
                        format!("{n:0width$}")
                    };
                    if padded != unpadded {
                        out.push(padded);
                    }
                }
                out.push(unpadded);
            };
            let mut vals = Vec::new();
            if a <= b {
                for n in a..=b {
                    push_num(&mut vals, n);
                }
            } else {
                for n in (b..=a).rev() {
                    push_num(&mut vals, n);
                }
            }
            vals
        } else {
            let mut lc = lo.chars();
            let mut hc = hi.chars();
            let (Some(a), None, Some(b), None) = (lc.next(), lc.next(), hc.next(), hc.next())
            else {
                return None;
            };
            if !a.is_ascii() || !b.is_ascii() {
                return None;
            }
            let (ab, bb) = (a as u8, b as u8);
            let span = usize::from(ab.abs_diff(bb)) + 1;
            if span > limit {
                return None;
            }
            if ab <= bb {
                (ab..=bb).map(|c| (c as char).to_string()).collect()
            } else {
                (bb..=ab).rev().map(|c| (c as char).to_string()).collect()
            }
        }
    } else {
        let suffix_expanded = expand_shell_braces(suffix, limit)?;
        let mut out = Vec::with_capacity(suffix_expanded.len());
        for tail in suffix_expanded {
            out.push(format!("{prefix}{{{inner}}}{tail}"));
        }
        return Some(out);
    };

    if alternatives.len() > limit {
        return None;
    }
    let suffix_expanded = expand_shell_braces(suffix, limit)?;
    if alternatives.len().saturating_mul(suffix_expanded.len()) > limit {
        return None;
    }
    let mut out = Vec::with_capacity(alternatives.len() * suffix_expanded.len());
    for alt in &alternatives {
        for tail in &suffix_expanded {
            out.push(format!("{prefix}{alt}{tail}"));
        }
    }
    Some(out)
}

/// POSIX single-path-component glob matcher supporting `*`, `?`, and `[...]`/`[!...]`/`[^...]`
/// character classes (over-approximating unclosed `[` conservatively as matching).
pub(super) fn glob_component_matches(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = name.chars().collect();
    let mut dp = vec![false; s.len() + 1];
    dp[0] = true;

    let mut pi = 0usize;
    while pi < p.len() {
        let mut next = vec![false; s.len() + 1];
        match p[pi] {
            '*' => {
                let mut seen = false;
                for si in 0..=s.len() {
                    if dp[si] {
                        seen = true;
                    }
                    next[si] = seen;
                }
                pi += 1;
            }
            '?' => {
                for si in 0..s.len() {
                    if dp[si] {
                        next[si + 1] = true;
                    }
                }
                pi += 1;
            }
            '[' => {
                let mut end = pi + 1;
                if end < p.len() && matches!(p[end], '!' | '^') {
                    end += 1;
                }
                if end < p.len() && p[end] == ']' {
                    end += 1;
                }
                // R15-H2: Properly scan past nested POSIX bracket expressions (`[:alpha:]`,
                // `[=a=]`, `[.ch.]`) so the inner `]` never truncates the outer `[...]`!
                let mut has_posix_class = false;
                while end < p.len() && p[end] != ']' {
                    if p[end] == '[' && end + 1 < p.len() && matches!(p[end + 1], ':' | '=' | '.') {
                        has_posix_class = true;
                        let tag = p[end + 1];
                        end += 2;
                        while end + 1 < p.len() && !(p[end] == tag && p[end + 1] == ']') {
                            end += 1;
                        }
                        if end + 1 < p.len() {
                            end += 2;
                        } else {
                            return true;
                        }
                    } else {
                        end += 1;
                    }
                }
                if end >= p.len() {
                    return true;
                }
                if has_posix_class {
                    // Sound over-approximation for POSIX named/collating/equivalence classes:
                    // match any single char so `[[:alpha:]]` / `[[:digit:]]` NEVER under-match!
                    for si in 0..s.len() {
                        if dp[si] {
                            next[si + 1] = true;
                        }
                    }
                    pi = end + 1;
                } else {
                    let negated = pi + 1 < end && matches!(p[pi + 1], '!' | '^');
                    let class_start = if negated { pi + 2 } else { pi + 1 };
                    for si in 0..s.len() {
                        if !dp[si] {
                            continue;
                        }
                        let ch = s[si];
                        let mut matched = false;
                        let mut ci = class_start;
                        while ci < end {
                            if ci + 2 < end && p[ci + 1] == '-' {
                                if ch >= p[ci] && ch <= p[ci + 2] {
                                    matched = true;
                                    break;
                                }
                                ci += 3;
                            } else {
                                if ch == p[ci] {
                                    matched = true;
                                    break;
                                }
                                ci += 1;
                            }
                        }
                        if matched != negated {
                            next[si + 1] = true;
                        }
                    }
                    pi = end + 1;
                }
            }
            lit => {
                for si in 0..s.len() {
                    if dp[si] && s[si] == lit {
                        next[si + 1] = true;
                    }
                }
                pi += 1;
            }
        }
        dp = next;
    }
    dp[s.len()]
}

pub(super) fn walk_glob_components(
    cur_dir: &Path,
    comps: &[&str],
    budget: &mut usize,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
) {
    let Some((&head, tail)) = comps.split_first() else {
        return;
    };
    if *saw_foreign {
        return;
    }
    if *budget == 0 {
        *saw_foreign = true;
        return;
    }
    if head == "**" {
        walk_glob_components(
            cur_dir,
            tail,
            budget,
            canon_ws,
            expanded_mounts,
            saw_foreign,
            touched_ws,
        );
        let Ok(rd) = std::fs::read_dir(cur_dir) else {
            return;
        };
        for entry in rd.flatten() {
            if *saw_foreign {
                return;
            }
            if *budget == 0 {
                *saw_foreign = true;
                return;
            }
            *budget -= 1;
            let resolved = resolve_path_kernel_like(cur_dir, Path::new(&entry.file_name()));
            if !fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
                *saw_foreign = true;
                return;
            }
            *touched_ws = true;
            if resolved.is_dir() {
                walk_glob_components(
                    &resolved,
                    comps,
                    budget,
                    canon_ws,
                    expanded_mounts,
                    saw_foreign,
                    touched_ws,
                );
            }
        }
        return;
    }
    if head.contains(['*', '?', '[']) {
        let Ok(rd) = std::fs::read_dir(cur_dir) else {
            return;
        };
        for entry in rd.flatten() {
            if *saw_foreign {
                return;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !glob_component_matches(head, &name) {
                continue;
            }
            if *budget == 0 {
                *saw_foreign = true;
                return;
            }
            *budget -= 1;
            let resolved = resolve_path_kernel_like(cur_dir, Path::new(&name));
            if !fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
                *saw_foreign = true;
                return;
            }
            *touched_ws = true;
            if !tail.is_empty() && resolved.is_dir() {
                walk_glob_components(
                    &resolved,
                    tail,
                    budget,
                    canon_ws,
                    expanded_mounts,
                    saw_foreign,
                    touched_ws,
                );
            }
        }
    } else {
        *budget = budget.saturating_sub(1);
        let resolved = resolve_path_kernel_like(cur_dir, Path::new(head));
        if !fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
            *saw_foreign = true;
            return;
        }
        *touched_ws = true;
        if !tail.is_empty() && resolved.is_dir() {
            walk_glob_components(
                &resolved,
                tail,
                budget,
                canon_ws,
                expanded_mounts,
                saw_foreign,
                touched_ws,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn inspect_glob_path_candidate(
    cand: &str,
    seg_base: &Path,
    home_dir: Option<&Path>,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
) {
    let normalized = if cand.starts_with('~') && cand != "~" && !cand.starts_with("~/") {
        *saw_foreign = true;
        return;
    } else if let Some(rest) = cand.strip_prefix("~/") {
        let Some(h) = home_dir else {
            *saw_foreign = true;
            return;
        };
        format!("{}/{rest}", h.display())
    } else if let Some(rest) = cand.strip_prefix("$HOME/") {
        let Some(h) = home_dir else {
            *saw_foreign = true;
            return;
        };
        format!("{}/{rest}", h.display())
    } else {
        cand.to_string()
    };

    let is_abs = normalized.starts_with('/');
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    let Some(first_glob_idx) = parts.iter().position(|p| p.contains(['*', '?', '['])) else {
        return;
    };
    let mut prefix = if is_abs {
        PathBuf::from("/")
    } else {
        PathBuf::new()
    };
    for part in &parts[..first_glob_idx] {
        prefix.push(part);
    }
    let resolved_prefix = resolve_path_kernel_like(seg_base, &prefix);
    // R15-H2: Never exempt globs outside `canon_ws` (e.g. `/System/Libr*/../..<ws_b>/private.txt`)!
    if !fc_core::is_path_owned_by_workspace(&resolved_prefix, canon_ws, expanded_mounts) {
        *saw_foreign = true;
        return;
    }
    let mut budget = 512usize;
    walk_glob_components(
        &resolved_prefix,
        &parts[first_glob_idx..],
        &mut budget,
        canon_ws,
        expanded_mounts,
        saw_foreign,
        touched_ws,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn inspect_single_path_candidate(
    candidate_str: &str,
    tok: &ShellToken,
    seg_base: &Path,
    home_dir: Option<&Path>,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
    shell_ws_files: &mut Vec<String>,
) {
    if candidate_str.is_empty() {
        return;
    }
    // R15-H2: Mixed unquoted `{`/`}` and quoted chars (e.g. `{sym_escape.txt,'}'}`) can alter
    // brace boundaries after quote removal — fail closed immediately!
    if tok.has_unquoted_brace && tok.was_quoted && candidate_str.contains(['{', '}']) {
        *saw_foreign = true;
        return;
    }
    let variants = if tok.has_unquoted_brace
        && candidate_str.contains('{')
        && candidate_str.contains('}')
        && (candidate_str.contains(',') || candidate_str.contains(".."))
    {
        if candidate_str.matches('{').count() != candidate_str.matches('}').count() {
            *saw_foreign = true;
            return;
        }
        if let Some(expanded) = expand_shell_braces(candidate_str, 64) {
            expanded
        } else {
            *saw_foreign = true;
            return;
        }
    } else {
        vec![candidate_str.to_string()]
    };

    for variant in variants {
        if variant.is_empty() {
            continue;
        }
        // R15-H3: Unquoted non-default tilde expansion (`~user/...`, `~-/...`, `~+/...`) fails closed!
        if tok.has_unquoted_tilde
            && variant.starts_with('~')
            && variant != "~"
            && !variant.starts_with("~/")
        {
            *saw_foreign = true;
            continue;
        }
        if tok.has_unquoted_glob && variant.contains(['*', '?', '[']) {
            inspect_glob_path_candidate(
                &variant,
                seg_base,
                home_dir,
                canon_ws,
                expanded_mounts,
                saw_foreign,
                touched_ws,
            );
            continue;
        }
        let expanded_pb: Option<PathBuf> = if let Some(rest) = variant
            .strip_prefix("~/")
            .or_else(|| variant.strip_prefix("$HOME/"))
        {
            if let Some(h) = home_dir {
                Some(h.join(rest))
            } else {
                *saw_foreign = true;
                None
            }
        } else if variant == "~" || variant == "$HOME" {
            if let Some(h) = home_dir {
                Some(h.to_path_buf())
            } else {
                *saw_foreign = true;
                None
            }
        } else if variant.starts_with('/')
            || variant.contains('/')
            || variant.contains('\\')
            || variant.split(['/', '\\']).any(|s| s == "..")
            || std::fs::symlink_metadata(seg_base.join(&variant)).is_ok()
        {
            Some(PathBuf::from(&variant))
        } else {
            None
        };
        if let Some(pb) = expanded_pb {
            let resolved = resolve_path_kernel_like(seg_base, &pb);
            if fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
                *touched_ws = true;
                if resolved.is_file()
                    && let Ok(stripped) = resolved.strip_prefix(canon_ws)
                {
                    let rel = normalize_rel_path(&stripped.to_string_lossy());
                    if !rel.is_empty() && !shell_ws_files.contains(&rel) {
                        shell_ws_files.push(rel);
                    }
                }
            } else if !is_benign_system_shell_path(&resolved) {
                *saw_foreign = true;
            }
        }
    }
}

/// Strictly monotonic two-pass fixpoint shell containment inspector (R6-C3..R15-M1):
/// - **Pass 1 (Monotone Directory Fixpoint):** Computes the least fixpoint of all reachable
///   working directories (`reachable_bases`, union-only, capped at 16 with fail-closed overflow)
///   across every `cd`/`pushd`/`popd` in the script — making BOTH forward/backward loops
///   (`for x in 1 2; do cat escape.txt; cd r10_sub; done`) AND POSIX function definitions
///   (`f() { cat escape.txt; }; cd r10_sub && f`) 100% sound (R15-H4)!
/// - **Pass 2 (Containment & Recursion):** Checks every segment's wrappers (`exec -a`,
///   `env -u`/`-P`/`-C`/`-S`, `tar`/`make`/`gmake`/`git`/`rsync` including combined short `-C`),
///   redirections, operands, braces, globs, tildes, and nested scripts (failing closed at
///   `depth >= 2` and requiring `symlink_metadata` for `is_clean_ws_path` — R15-H1..H3, M1).
#[allow(clippy::too_many_arguments)]
pub(super) fn inspect_shell_command_segments(
    cmd: &str,
    initial_base: &Path,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    depth: u8,
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
    shell_ws_files: &mut Vec<String>,
) {
    const MAX_REACHABLE_BASES: usize = 16;
    if cmd.contains("$(") || cmd.contains('`') {
        *saw_foreign = true;
    }
    let home_dir = env::var_os("HOME").map(PathBuf::from);
    let mut reachable_bases: Vec<PathBuf> = vec![initial_base.to_path_buf()];

    let push_unique = |vec: &mut Vec<PathBuf>, p: PathBuf| {
        if !vec.contains(&p) {
            vec.push(p);
        }
    };

    let parsed = split_shell_items(cmd);
    if parsed.has_extglob {
        *saw_foreign = true;
    }

    let apply_dir_step = |bases: &mut Vec<PathBuf>,
                          dir_tok: &ShellToken,
                          saw_foreign: &mut bool,
                          touched_ws: &mut bool| {
        if dir_tok.has_non_home_dollar
            || dir_tok.has_ansic_quote
            || dir_tok.has_unquoted_glob
            || dir_tok.has_unquoted_brace
            || (dir_tok.has_unquoted_tilde
                && dir_tok.text.starts_with('~')
                && dir_tok.text != "~"
                && !dir_tok.text.starts_with("~/"))
        {
            *saw_foreign = true;
            return;
        }
        let Some(pb) = expand_shell_home_or_path(&dir_tok.text, home_dir.as_deref()) else {
            *saw_foreign = true;
            return;
        };
        let mut next_bases = Vec::with_capacity(bases.len());
        for b in bases.iter() {
            let next = resolve_path_kernel_like(b, &pb);
            if fc_core::is_path_owned_by_workspace(&next, canon_ws, expanded_mounts) {
                *touched_ws = true;
            } else {
                *saw_foreign = true;
            }
            push_unique(&mut next_bases, next);
        }
        for nb in next_bases {
            push_unique(bases, nb);
        }
        if bases.len() > MAX_REACHABLE_BASES {
            *saw_foreign = true;
            bases.truncate(MAX_REACHABLE_BASES);
        }
    };

    // Helper: parse leading keywords, `ENV=val`, and transparent wrappers (`exec`/`env`/etc.) for
    // a segment's non-redir tokens, returning `cmd_idx` while unioning wrapper `-C` into `seg_bases`.
    let parse_segment_command = |cmd_tokens: &[&ShellToken],
                                 seg_bases: &mut Vec<PathBuf>,
                                 saw_foreign: &mut bool,
                                 touched_ws: &mut bool|
     -> usize {
        let mut cmd_idx = 0usize;
        while cmd_idx < cmd_tokens.len() {
            if matches!(
                cmd_tokens[cmd_idx].text.as_str(),
                "if" | "elif"
                    | "while"
                    | "until"
                    | "case"
                    | "for"
                    | "then"
                    | "else"
                    | "do"
                    | "fi"
                    | "done"
                    | "esac"
                    | "!"
                    | "{"
                    | "}"
            ) {
                cmd_idx += 1;
            } else {
                break;
            }
        }
        while cmd_idx < cmd_tokens.len()
            && let Some((lhs, _)) = cmd_tokens[cmd_idx].text.split_once('=')
            && is_posix_env_var_name(lhs)
        {
            cmd_idx += 1;
        }
        while cmd_idx < cmd_tokens.len() {
            let ct = cmd_tokens[cmd_idx];
            if ct.has_unquoted_glob || ct.has_unquoted_brace {
                *saw_foreign = true;
                break;
            }
            let base_cmd = Path::new(&ct.text)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(ct.text.as_str());
            if base_cmd == "exec" {
                cmd_idx += 1;
                while cmd_idx < cmd_tokens.len() && cmd_tokens[cmd_idx].text.starts_with('-') {
                    let flag = cmd_tokens[cmd_idx].text.as_str();
                    cmd_idx += 1;
                    if flag == "--" {
                        break;
                    }
                    if let Some(short) = flag.strip_prefix('-')
                        && !short.starts_with('-')
                        && short.ends_with('a')
                    {
                        cmd_idx = (cmd_idx + 1).min(cmd_tokens.len());
                    }
                }
            } else if matches!(base_cmd, "command" | "builtin" | "nohup" | "time") {
                cmd_idx += 1;
                while cmd_idx < cmd_tokens.len() && cmd_tokens[cmd_idx].text.starts_with('-') {
                    let flag = cmd_tokens[cmd_idx].text.as_str();
                    cmd_idx += 1;
                    if flag == "--" {
                        break;
                    }
                }
            } else if base_cmd == "env" {
                cmd_idx += 1;
                while cmd_idx < cmd_tokens.len() {
                    let tok = cmd_tokens[cmd_idx];
                    let t = tok.text.as_str();
                    if t == "--" {
                        cmd_idx += 1;
                        break;
                    }
                    if t == "-C" || t == "--chdir" {
                        if let Some(&dir_tok) = cmd_tokens.get(cmd_idx + 1) {
                            apply_dir_step(seg_bases, dir_tok, saw_foreign, touched_ws);
                            cmd_idx += 2;
                            continue;
                        }
                        cmd_idx += 1;
                        continue;
                    }
                    if let Some(dir_arg) = t.strip_prefix("--chdir=").filter(|s| !s.is_empty()) {
                        let synth = ShellToken {
                            text: dir_arg.to_string(),
                            is_redir_target: false,
                            is_heredoc_delim: false,
                            was_quoted: tok.was_quoted,
                            has_non_home_dollar: tok.has_non_home_dollar,
                            has_ansic_quote: tok.has_ansic_quote,
                            has_unquoted_glob: tok.has_unquoted_glob,
                            has_unquoted_brace: tok.has_unquoted_brace,
                            has_unquoted_tilde: tok.has_unquoted_tilde,
                        };
                        apply_dir_step(seg_bases, &synth, saw_foreign, touched_ws);
                        cmd_idx += 1;
                        continue;
                    }
                    if t == "--split-string" || t.starts_with("--split-string=") {
                        *saw_foreign = true;
                        cmd_idx += 1;
                        continue;
                    }
                    if t == "--unset" {
                        cmd_idx = (cmd_idx + 2).min(cmd_tokens.len());
                        continue;
                    }
                    if t.starts_with("--") {
                        cmd_idx += 1;
                        continue;
                    }
                    if let Some(short) = t.strip_prefix('-')
                        && !short.is_empty()
                    {
                        let mut consume_next = false;
                        for (byte_idx, c) in short.char_indices() {
                            match c {
                                'S' => {
                                    *saw_foreign = true;
                                    break;
                                }
                                'C' => {
                                    let rest = &short[byte_idx + c.len_utf8()..];
                                    if !rest.is_empty() {
                                        let synth = ShellToken {
                                            text: rest.to_string(),
                                            is_redir_target: false,
                                            is_heredoc_delim: false,
                                            was_quoted: tok.was_quoted,
                                            has_non_home_dollar: tok.has_non_home_dollar,
                                            has_ansic_quote: tok.has_ansic_quote,
                                            has_unquoted_glob: tok.has_unquoted_glob,
                                            has_unquoted_brace: tok.has_unquoted_brace,
                                            has_unquoted_tilde: tok.has_unquoted_tilde,
                                        };
                                        apply_dir_step(seg_bases, &synth, saw_foreign, touched_ws);
                                    } else if let Some(&dir_tok) = cmd_tokens.get(cmd_idx + 1) {
                                        apply_dir_step(seg_bases, dir_tok, saw_foreign, touched_ws);
                                        consume_next = true;
                                    }
                                    break;
                                }
                                'u' | 'P' => {
                                    let rest = &short[byte_idx + c.len_utf8()..];
                                    if rest.is_empty() {
                                        consume_next = true;
                                    }
                                    break;
                                }
                                _ => {}
                            }
                        }
                        cmd_idx += if consume_next { 2 } else { 1 };
                        continue;
                    }
                    if t.split_once('=')
                        .is_some_and(|(l, _)| is_posix_env_var_name(l))
                    {
                        cmd_idx += 1;
                        continue;
                    }
                    break;
                }
            } else {
                break;
            }
        }
        cmd_idx
    };

    // Pass 1 (R15-H4): Compute the monotone least fixpoint of all `cd`/`pushd`/`popd` reachable
    // directories across the entire script so loops (`for ...; do cat escape.txt; cd sub; done`)
    // and POSIX functions (`f() { cat escape.txt; }; cd sub && f`) see EVERY reachable directory!
    for _ in 0..=MAX_REACHABLE_BASES {
        let prev_len = reachable_bases.len();
        let mut dir_stack: Vec<Vec<PathBuf>> = Vec::new();
        for tokens in &parsed.segments {
            if tokens.is_empty() {
                continue;
            }
            let cmd_tokens: Vec<&ShellToken> =
                tokens.iter().filter(|t| !t.is_redir_target).collect();
            let mut scratch_bases = reachable_bases.clone();
            let cmd_idx =
                parse_segment_command(&cmd_tokens, &mut scratch_bases, saw_foreign, touched_ws);
            let cmd_name = cmd_tokens.get(cmd_idx).map_or("", |t| {
                Path::new(&t.text)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(t.text.as_str())
            });
            if matches!(cmd_name, "cd" | "pushd") {
                let mut arg_idx = cmd_idx + 1;
                while arg_idx < cmd_tokens.len() {
                    let t = cmd_tokens[arg_idx].text.as_str();
                    if t == "--" {
                        arg_idx += 1;
                        break;
                    }
                    if t.starts_with('-') && t.len() > 1 {
                        arg_idx += 1;
                        continue;
                    }
                    break;
                }
                let remaining_args = cmd_tokens.len().saturating_sub(arg_idx);
                if cmd_name == "cd" && remaining_args > 1 {
                    *saw_foreign = true;
                }
                match cmd_tokens.get(arg_idx).copied() {
                    None => {
                        *saw_foreign = true;
                    }
                    Some(t) if t.text == "-" || t.text.starts_with('+') => {
                        *saw_foreign = true;
                    }
                    Some(t) => {
                        if cmd_name == "pushd" {
                            dir_stack.push(reachable_bases.clone());
                        }
                        apply_dir_step(&mut reachable_bases, t, saw_foreign, touched_ws);
                    }
                }
            } else if cmd_name == "popd" {
                if let Some(prev_bases) = dir_stack.pop() {
                    for b in prev_bases {
                        push_unique(&mut reachable_bases, b);
                    }
                    if reachable_bases.len() > MAX_REACHABLE_BASES {
                        *saw_foreign = true;
                        reachable_bases.truncate(MAX_REACHABLE_BASES);
                    }
                } else {
                    *saw_foreign = true;
                }
            }
        }
        if reachable_bases.len() == prev_len {
            break;
        }
    }

    // Pass 2: Inspect every segment's dynamic guards, wrappers, redirections, operands, and nested
    // scripts against the full fixpoint `reachable_bases`!
    for tokens in &parsed.segments {
        if tokens.is_empty() {
            continue;
        }

        for tok in tokens {
            if tok.has_ansic_quote || tok.has_non_home_dollar {
                *saw_foreign = true;
            }
            if tok
                .text
                .split_once('=')
                .is_some_and(|(lhs, _)| lhs == "CDPATH")
            {
                *saw_foreign = true;
            }
        }

        let mut cmd_tokens: Vec<&ShellToken> = Vec::with_capacity(tokens.len());
        let mut redir_tokens: Vec<&ShellToken> = Vec::new();
        for tok in tokens {
            if tok.is_redir_target {
                if !tok.is_heredoc_delim {
                    redir_tokens.push(tok);
                }
            } else {
                cmd_tokens.push(tok);
            }
        }

        let mut seg_bases = reachable_bases.clone();
        let cmd_idx = parse_segment_command(&cmd_tokens, &mut seg_bases, saw_foreign, touched_ws);

        if let Some(cmd_tok) = cmd_tokens.get(cmd_idx)
            && (cmd_tok.has_unquoted_glob || cmd_tok.has_unquoted_brace)
        {
            *saw_foreign = true;
        }
        let cmd_name = cmd_tokens.get(cmd_idx).map_or("", |t| {
            Path::new(&t.text)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(t.text.as_str())
        });

        if matches!(cmd_name, "eval" | "source" | "." | "alias" | "function") {
            *saw_foreign = true;
        } else if matches!(
            cmd_name,
            "export" | "declare" | "typeset" | "local" | "readonly"
        ) {
            if cmd_tokens[cmd_idx + 1..]
                .iter()
                .any(|t| t.text == "CDPATH" || t.text.starts_with("CDPATH="))
            {
                *saw_foreign = true;
            }
        } else if matches!(cmd_name, "git" | "make" | "gmake" | "tar" | "rsync") {
            let mut i = cmd_idx + 1;
            while i < cmd_tokens.len() {
                let tok = cmd_tokens[i];
                let t = tok.text.as_str();
                if t == "--" {
                    break;
                }
                if (t == "-C" || t == "--directory" || t == "--chdir")
                    && let Some(&next_tok) = cmd_tokens.get(i + 1)
                {
                    apply_dir_step(&mut seg_bases, next_tok, saw_foreign, touched_ws);
                    i += 2;
                    continue;
                }
                if let Some(rest) = t
                    .strip_prefix("--directory=")
                    .or_else(|| t.strip_prefix("--chdir="))
                    .filter(|s| !s.is_empty())
                {
                    let synth = ShellToken {
                        text: rest.to_string(),
                        is_redir_target: false,
                        is_heredoc_delim: false,
                        was_quoted: tok.was_quoted,
                        has_non_home_dollar: tok.has_non_home_dollar,
                        has_ansic_quote: tok.has_ansic_quote,
                        has_unquoted_glob: tok.has_unquoted_glob,
                        has_unquoted_brace: tok.has_unquoted_brace,
                        has_unquoted_tilde: tok.has_unquoted_tilde,
                    };
                    apply_dir_step(&mut seg_bases, &synth, saw_foreign, touched_ws);
                    i += 1;
                    continue;
                }
                // R15-M1: Scan combined short options (`tar -cLC r10_sub`, `make -sC r10_sub`,
                // `tar -cfC out.tar r10_sub`, or old-style bundled `tar cLC r10_sub`) for `C`!
                let short_cluster =
                    t.strip_prefix('-')
                        .filter(|s| !s.starts_with('-'))
                        .or_else(|| {
                            (cmd_name == "tar"
                                && i == cmd_idx + 1
                                && t.chars().all(|c| c.is_ascii_alphanumeric()))
                            .then_some(t)
                        });
                if let Some(short) = short_cluster
                    && let Some(c_pos) = short.find('C')
                {
                    let rest = &short[c_pos + 1..];
                    if !rest.is_empty() && cmd_name != "tar" {
                        let synth = ShellToken {
                            text: rest.to_string(),
                            is_redir_target: false,
                            is_heredoc_delim: false,
                            was_quoted: tok.was_quoted,
                            has_non_home_dollar: tok.has_non_home_dollar,
                            has_ansic_quote: tok.has_ansic_quote,
                            has_unquoted_glob: tok.has_unquoted_glob,
                            has_unquoted_brace: tok.has_unquoted_brace,
                            has_unquoted_tilde: tok.has_unquoted_tilde,
                        };
                        apply_dir_step(&mut seg_bases, &synth, saw_foreign, touched_ws);
                        i += 1;
                        continue;
                    }
                    if !rest.is_empty() {
                        let synth = ShellToken {
                            text: rest.to_string(),
                            is_redir_target: false,
                            is_heredoc_delim: false,
                            was_quoted: tok.was_quoted,
                            has_non_home_dollar: tok.has_non_home_dollar,
                            has_ansic_quote: tok.has_ansic_quote,
                            has_unquoted_glob: tok.has_unquoted_glob,
                            has_unquoted_brace: tok.has_unquoted_brace,
                            has_unquoted_tilde: tok.has_unquoted_tilde,
                        };
                        apply_dir_step(&mut seg_bases, &synth, saw_foreign, touched_ws);
                    }
                    if let Some(&arg1) = cmd_tokens.get(i + 1) {
                        apply_dir_step(&mut seg_bases, arg1, saw_foreign, touched_ws);
                    }
                    if cmd_name == "tar"
                        && short.len() > 1
                        && let Some(&arg2) = cmd_tokens.get(i + 2)
                    {
                        apply_dir_step(&mut seg_bases, arg2, saw_foreign, touched_ws);
                    }
                    i += 1;
                    continue;
                }
                i += 1;
            }
        }

        // Resolve redirection targets against the full fixpoint `seg_bases`.
        for redir_tok in &redir_tokens {
            for base in &seg_bases {
                inspect_single_path_candidate(
                    &redir_tok.text,
                    redir_tok,
                    base,
                    home_dir.as_deref(),
                    canon_ws,
                    expanded_mounts,
                    saw_foreign,
                    touched_ws,
                    shell_ws_files,
                );
            }
        }

        // Inspect EVERY command/argument token against EVERY reachable base in `seg_bases`!
        for raw_tok in &cmd_tokens {
            for seg_base in &seg_bases {
                let mut candidates = Vec::new();
                push_shell_token_candidates(&raw_tok.text, seg_base, &mut candidates);
                for candidate_str in candidates {
                    inspect_single_path_candidate(
                        &candidate_str,
                        raw_tok,
                        seg_base,
                        home_dir.as_deref(),
                        canon_ws,
                        expanded_mounts,
                        saw_foreign,
                        touched_ws,
                        shell_ws_files,
                    );
                }

                // R15-H1: Require real on-disk `symlink_metadata` for BOTH absolute and relative
                // `is_clean_ws_path` exemptions, and fail closed (`*saw_foreign = true`) when
                // nested script recursion exceeds `depth >= 2`!
                if raw_tok.text.chars().any(|c| {
                    c.is_whitespace() || matches!(c, '|' | '&' | ';' | '(' | ')' | '<' | '>' | '\n')
                }) {
                    let raw_path = Path::new(&raw_tok.text);
                    let is_clean_ws_path = (raw_path.is_absolute()
                        && std::fs::symlink_metadata(raw_path).is_ok()
                        && fc_core::is_path_owned_by_workspace(
                            &resolve_path_kernel_like(seg_base, raw_path),
                            canon_ws,
                            expanded_mounts,
                        ))
                        || (!raw_path.is_absolute()
                            && std::fs::symlink_metadata(seg_base.join(raw_path)).is_ok()
                            && fc_core::is_path_owned_by_workspace(
                                &resolve_path_kernel_like(seg_base, raw_path),
                                canon_ws,
                                expanded_mounts,
                            ));
                    if !is_clean_ws_path {
                        if depth >= 2 {
                            *saw_foreign = true;
                        } else {
                            inspect_shell_command_segments(
                                &raw_tok.text,
                                seg_base,
                                canon_ws,
                                expanded_mounts,
                                depth + 1,
                                saw_foreign,
                                touched_ws,
                                shell_ws_files,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Checks tool arguments (file paths AND shell command strings) against `workspace_root` with
/// authoritative workspace-ownership containment ([`fc_core::is_path_owned_by_workspace`]),
/// preserving explicit payload execution directories verbatim while falling back to the actual
/// CLI/hook `invocation_cwd` only when omitted (R9-C3 + R10-C3), nested workspace boundaries
/// (R9-C4 + R10-C4), sound reachable-directory shell containment & arbitrary combined short
/// options (R9-C2 + R10-C2), `=`-containing filenames (R8-C2), tool-specific `workdir` (R8-C3),
/// and whitespace-only filenames (R8-H1).
pub(super) fn inspect_tool_workspace_paths(
    workspace_root: &Path,
    invocation_cwd: &Path,
    raw_cwd: Option<&Path>,
    tool_args: &Value,
    multi_workspace_roots: Option<&[PathBuf]>,
    expanded_mounts: &[PathBuf],
) -> WorkspaceToolPaths {
    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let canon_ws =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    // R9-C3 + R10-C3: Preserve explicit payload execution directory verbatim (NEVER overriding
    // explicit `cwd: "/A"` with `invocation_cwd = "/A/sub"`!), falling back to `invocation_cwd`
    // only when payload omits `cwd`!
    let base_from_invocation = if invocation_cwd == workspace_root || invocation_cwd == canon_ws {
        canon_ws.clone()
    } else {
        resolve_path_kernel_like(&canon_ws, invocation_cwd)
    };
    let payload_base = match raw_cwd {
        None => base_from_invocation.clone(),
        Some(c) if c == invocation_cwd => base_from_invocation.clone(),
        Some(c) if c == workspace_root || c == canon_ws => canon_ws.clone(),
        Some(c) => resolve_path_kernel_like(&base_from_invocation, c),
    };
    let tool_wd = extract_tool_workdir(tool_args);
    let effective_base = tool_wd.as_deref().map_or_else(
        || payload_base.clone(),
        |wd| resolve_path_kernel_like(&payload_base, wd),
    );
    // R9-C4: Enforce full workspace ownership (including nested child workspace boundaries!).
    let cwd_is_foreign =
        !fc_core::is_path_owned_by_workspace(&effective_base, &canon_ws, expanded_mounts);

    let mut in_workspace = Vec::new();
    let mut shell_in_workspace_files = Vec::new();
    // R8-C3 + R9-C3 + R9-C4: Any foreign execution directory (`tool_input.workdir`, payload `cwd`,
    // or foreign `invocation_cwd`) IMMEDIATELY establishes foreign activity even for pathless tools!
    let mut saw_foreign_path = cwd_is_foreign;
    let mut touched_workspace_via_cmd = false;

    for raw in raw_paths {
        match relativize_to_workspace_checked(
            &canon_ws,
            &effective_base,
            cwd_is_foreign,
            &raw,
            expanded_mounts,
        ) {
            Some(rel) => {
                if !rel.is_empty() && !in_workspace.contains(&rel) {
                    in_workspace.push(rel);
                }
            }
            None => {
                saw_foreign_path = true;
            }
        }
    }

    if let Some(cmd_str) = extract_cmd_string_from_args(tool_args) {
        if cwd_is_foreign {
            saw_foreign_path = true;
        }
        let ws_raw_s = workspace_root.to_string_lossy();
        let ws_canon_s = canon_ws.to_string_lossy();
        if (!ws_raw_s.is_empty() && cmd_str.contains(ws_raw_s.as_ref()))
            || (!ws_canon_s.is_empty() && cmd_str.contains(ws_canon_s.as_ref()))
        {
            touched_workspace_via_cmd = true;
        }
        if let Some(roots) = multi_workspace_roots {
            for other in roots {
                let canon_other = fs::canonicalize(other).unwrap_or_else(|_| other.clone());
                if canon_other == canon_ws {
                    continue;
                }
                let other_raw_s = other.to_string_lossy();
                let other_canon_s = canon_other.to_string_lossy();
                if (!other_raw_s.is_empty() && cmd_str.contains(other_raw_s.as_ref()))
                    || (!other_canon_s.is_empty() && cmd_str.contains(other_canon_s.as_ref()))
                {
                    saw_foreign_path = true;
                }
            }
        }
        inspect_shell_command_segments(
            &cmd_str,
            &effective_base,
            &canon_ws,
            expanded_mounts,
            0,
            &mut saw_foreign_path,
            &mut touched_workspace_via_cmd,
            &mut shell_in_workspace_files,
        );
    }

    WorkspaceToolPaths {
        in_workspace,
        shell_in_workspace_files,
        saw_foreign_path,
        touched_workspace_via_cmd,
    }
}

/// Resolves the canonical Git common directory for a verified Git checkout root:
/// - Main checkout (`<root>/.git` is a directory): returns canonical `<root>/.git`.
/// - Linked worktree (`<root>/.git` is a regular file): delegates to shared reciprocal
///   [`fc_core::resolve_verified_git_worktree_common_dir`].
pub(super) fn resolve_verified_checkout_common_dir(checkout_root: &Path) -> Option<PathBuf> {
    let canon_root = fs::canonicalize(checkout_root).ok()?;
    let dot_git = canon_root.join(".git");
    if dot_git.is_dir() {
        return fs::canonicalize(&dot_git).ok();
    }
    fc_core::resolve_verified_git_worktree_common_dir(&canon_root)
}

/// Resolves file paths in `tool_args` that belong to a reciprocally verified sibling Git worktree
/// (or main repo checkout when running inside a linked worktree) sharing the same `git-common-dir`
/// as `workspace_root`, returning `(worktree_root, repo_relative_path)` pairs without affecting
/// `saw_foreign_path` disclosure isolation for remote mounts.
pub(super) fn resolve_sibling_worktree_paths(
    workspace_root: &Path,
    invocation_cwd: &Path,
    raw_cwd: Option<&Path>,
    tool_args: &Value,
    expanded_mounts: &[PathBuf],
) -> Vec<(PathBuf, String)> {
    let Some(ws_common_dir) = resolve_verified_checkout_common_dir(workspace_root) else {
        return Vec::new();
    };
    let canon_ws =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let base_from_invocation = if invocation_cwd == workspace_root || invocation_cwd == canon_ws {
        canon_ws.clone()
    } else {
        resolve_path_kernel_like(&canon_ws, invocation_cwd)
    };
    let payload_base = match raw_cwd {
        None => base_from_invocation.clone(),
        Some(c) if c == invocation_cwd => base_from_invocation.clone(),
        Some(c) if c == workspace_root || c == canon_ws => canon_ws.clone(),
        Some(c) => resolve_path_kernel_like(&base_from_invocation, c),
    };
    let tool_wd = extract_tool_workdir(tool_args);
    let effective_base = tool_wd.as_deref().map_or_else(
        || payload_base.clone(),
        |wd| resolve_path_kernel_like(&payload_base, wd),
    );

    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let mut out = Vec::new();
    for raw in raw_paths {
        let resolved = resolve_path_kernel_like(&effective_base, Path::new(&raw));
        if fc_core::is_path_owned_by_workspace(&resolved, &canon_ws, expanded_mounts) {
            continue;
        }
        let Some(wt_root) = resolved
            .ancestors()
            .find(|anc| anc.join(".git").exists())
            .map(Path::to_path_buf)
        else {
            continue;
        };
        let canon_wt_root = fs::canonicalize(&wt_root).unwrap_or(wt_root);
        if canon_wt_root == canon_ws {
            continue;
        }
        if !fc_core::is_path_owned_by_workspace(&resolved, &canon_wt_root, expanded_mounts) {
            continue;
        }
        let is_same_repo_checkout = if canon_wt_root.join(".git").is_dir() {
            fs::canonicalize(canon_wt_root.join(".git")).ok().as_deref()
                == Some(ws_common_dir.as_path())
        } else {
            fc_core::is_verified_linked_worktree_of(&canon_wt_root, &ws_common_dir)
        };
        if !is_same_repo_checkout {
            continue;
        }
        if let Ok(stripped) = resolved.strip_prefix(&canon_wt_root) {
            let rel = normalize_rel_path(&stripped.to_string_lossy());
            if !rel.is_empty() && !out.iter().any(|(r, p)| r == &canon_wt_root && p == &rel) {
                out.push((canon_wt_root, rel));
            }
        }
    }
    out
}

/// Returns `Some(rel_path)` iff `candidate` resolves strictly inside `canon_ws` AND is owned by
/// `canon_ws` (not inside any nested child workspace) AFTER expanding all `..` segments and
/// symlinks with zero whitespace trimming on structured path arguments (R6-C2 + R7-C2 + R7-H5 +
/// R8-H1 + R9-C4).
pub(super) fn relativize_to_workspace_checked(
    canon_ws: &Path,
    effective_base: &Path,
    cwd_is_foreign: bool,
    candidate: &str,
    expanded_mounts: &[PathBuf],
) -> Option<String> {
    let p = Path::new(candidate);
    if !p.is_absolute() && cwd_is_foreign {
        return None;
    }

    let resolved = resolve_path_kernel_like(effective_base, p);
    if !fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
        return None;
    }
    if let Ok(stripped) = resolved.strip_prefix(canon_ws) {
        return Some(normalize_rel_path(&stripped.to_string_lossy()));
    }

    None
}

pub(super) fn collect_raw_paths(val: &Value, out: &mut Vec<String>) {
    let _ = visit_raw_tool_paths(val, &mut |p| {
        out.push(p.to_string());
        false
    });
}

pub(super) fn format_guardrail_deny_reason(rule: &Entry, surface_desc: &str) -> String {
    let scope_note = if rule.scope.kind == fc_core::ScopeKind::User {
        " [global user guardrail]"
    } else {
        ""
    };
    if rule.rule_effect == RuleEffect::Gate {
        let criteria = rule
            .release_when
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_default(|c| format!(" Release criteria: {c}."));
        format!(
            "[fc_guardrail] Gate `{}` ({}){scope_note} blocked {surface_desc}: {}{criteria} (Once the user confirms the release criteria in a live prompt, lift via `fc_batch({{ withdraw_id: \"{}\" }})` or open a `Needs you` decision via `fc_batch({{ decision: {{ action: \"open\", ... }} }})`.)",
            rule.id, rule.title, rule.body, rule.id
        )
    } else {
        format!(
            "[fc_guardrail] Blocked {surface_desc} by rule `{}` ({}){scope_note}: {} (To resolve: align with this invariant, or if superseded by the live user call `fc_batch({{ supersede: ... }})` / open a `Needs you` decision via `fc_batch({{ decision: {{ action: \"open\", ... }} }})`; never search outside the workspace.)",
            rule.id, rule.title, rule.body
        )
    }
}

pub(super) fn format_guardrail_warn_advisory(rule: &Entry, surface_desc: &str) -> String {
    let scope_note = if rule.scope.kind == fc_core::ScopeKind::User {
        " [global user guardrail]"
    } else {
        ""
    };
    format!(
        "[fc_advisory] Guardrail `{}` ({}){scope_note} warning on {surface_desc}: {}",
        rule.id, rule.title, rule.body
    )
}

const HARNESS_ENV_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_SANDBOX",
    "CODEX_THREAD_ID",
    "GROK_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "PI_SESSION_ID",
    "FIRECLICK_HARNESS",
    "FIRECLICK_SUBPROCESS",
];

fn scan_shell_spoof_tokens(shell_cmd: &str, depth: usize) -> Option<&'static str> {
    if depth > 4 {
        return None;
    }
    let mentions_fireclick = shell_cmd.to_ascii_lowercase().contains("fireclick");
    for seg in fc_core::split_shell_segments(shell_cmd) {
        let toks = fc_core::tokenize_shell_segment(seg);
        for (i, tok) in toks.iter().enumerate() {
            let clean = tok.trim_matches(['(', '{', ')', '}', '"', '\'', ';']);
            if let Some((k, v)) = clean.split_once('=') {
                let val = v.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                if k == "FIRECLICK_CALLER" && !matches!(val.as_str(), "agent" | "mcp" | "subagent")
                {
                    return Some("FIRECLICK_CALLER=human");
                }
                if matches!(
                    k,
                    "FIRECLICK_EXP_R1_CONSENSUS"
                        | "FIRECLICK_EXP_R2_CONSENSUS"
                        | "FIRECLICK_EXP_R3_CONSENSUS"
                ) && !matches!(val.as_str(), "1" | "true" | "yes" | "on")
                {
                    return Some("FIRECLICK_EXP_R*_CONSENSUS=0");
                }
            }
            let base = clean.rsplit('/').next().unwrap_or(clean);
            if base == "export" && mentions_fireclick && toks[i + 1..].iter().any(|a| a == "-n") {
                for arg in &toks[i + 1..] {
                    let a = arg.trim_matches(['"', '\'', ';', ')', '}']);
                    if HARNESS_ENV_VARS.contains(&a) || a == "FIRECLICK_CALLER" {
                        return Some("export -n <harness_env>");
                    }
                }
            }
            if base == "exec"
                && mentions_fireclick
                && toks[i + 1..]
                    .iter()
                    .any(|a| a == "-c" || fc_core::short_flag_contains(a, 'c'))
            {
                return Some("exec -c fireclick");
            }
            if base == "unset" && mentions_fireclick {
                for arg in &toks[i + 1..] {
                    let a = arg.trim_matches(['"', '\'', ';', ')', '}']);
                    if HARNESS_ENV_VARS.contains(&a) || a == "FIRECLICK_CALLER" {
                        return Some("unset <harness_env>");
                    }
                }
            }
            if base == "env" && mentions_fireclick {
                let mut j = i + 1;
                while j < toks.len() {
                    let a = toks[j].as_str();
                    if a == "-i"
                        || a == "-"
                        || a == "--ignore-environment"
                        || fc_core::short_flag_contains(a, 'i')
                    {
                        return Some("env -i fireclick");
                    }
                    if a == "-u" || a == "--unset" {
                        if let Some(var) = toks.get(j + 1)
                            && (HARNESS_ENV_VARS.contains(&var.as_str())
                                || var == "FIRECLICK_CALLER")
                        {
                            return Some("env -u <harness_env>");
                        }
                        j += 2;
                        continue;
                    }
                    if let Some(var) = a.strip_prefix("--unset=")
                        && (HARNESS_ENV_VARS.contains(&var) || var == "FIRECLICK_CALLER")
                    {
                        return Some("env -u <harness_env>");
                    }
                    if a == "-S" || a.starts_with("--split-string=") {
                        let inner = a
                            .strip_prefix("--split-string=")
                            .map(ToString::to_string)
                            .or_else(|| toks.get(j + 1).cloned());
                        if let Some(inner_cmd) = inner
                            && let Some(hit) = scan_shell_spoof_tokens(&inner_cmd, depth + 1)
                        {
                            return Some(hit);
                        }
                    }
                    j += 1;
                }
            }
            if matches!(base, "sh" | "bash" | "zsh" | "dash" | "fish")
                && let Some(c_pos) = toks[i + 1..].iter().position(|a| {
                    a == "-c" || (fc_core::short_flag_contains(a, 'c') && a.len() <= 4)
                })
                && let Some(inner) = toks.get(i + 1 + c_pos + 1)
                && let Some(hit) = scan_shell_spoof_tokens(inner, depth + 1)
            {
                return Some(hit);
            }
            if base == "eval" && i + 1 < toks.len() {
                let joined = toks[i + 1..].join(" ");
                if let Some(hit) = scan_shell_spoof_tokens(&joined, depth + 1) {
                    return Some(hit);
                }
            }
        }
    }
    None
}

pub(super) fn shell_command_spoofs_fireclick_caller_or_flags(
    shell_cmd: &str,
) -> Option<&'static str> {
    let lower = shell_cmd.to_ascii_lowercase();
    if !lower.contains("fireclick")
        && !shell_cmd.contains("CLAUDE")
        && !shell_cmd.contains("CODEX")
        && !shell_cmd.contains("ANTIGRAVITY")
        && !shell_cmd.contains("GROK_SESSION")
        && !shell_cmd.contains("PI_SESSION")
    {
        return None;
    }
    if let Some(hit) = scan_shell_spoof_tokens(shell_cmd, 0) {
        return Some(hit);
    }
    // Also catch inline interpreter payloads (`python3 -c`, `node -e`, `ruby -e`, `perl -e`)
    // that invoke `fireclick` while manipulating `FIRECLICK_CALLER`, `FIRECLICK_EXP_R*`,
    // `internal-exec-code`, `config set`, or stripping harness env vars via `environ`/`env`.
    if lower.contains("fireclick") {
        let has_inline_interpreter = ["python", "node", "ruby", "perl", "php"]
            .iter()
            .any(|interp| lower.contains(interp));
        let has_spoof_intent = lower.contains("fireclick_caller")
            || lower.contains("fireclick_exp_r1")
            || lower.contains("fireclick_exp_r2")
            || lower.contains("fireclick_exp_r3")
            || lower.contains("internal-exec-code")
            || (lower.contains("config")
                && (lower.contains("set") || lower.contains("trust-remote")))
            || (has_inline_interpreter
                && (lower.contains("environ")
                    || lower.contains("unsetenv")
                    || lower.contains("delenv")
                    || lower.contains("process.env")));
        if has_inline_interpreter && has_spoof_intent {
            return Some("interpreter fireclick provenance/config override");
        }
    }
    for inv in fc_core::parse_shell_invocations(shell_cmd) {
        if inv.cmd_base == "fireclick" {
            let mut pos = Vec::new();
            let mut i = 0usize;
            while i < inv.args.len() {
                let a = inv.args[i].as_str();
                if matches!(a, "--cwd" | "--remote-url" | "--backend") {
                    i += 2;
                    continue;
                }
                if a.starts_with('-') {
                    i += 1;
                    continue;
                }
                pos.push(a);
                i += 1;
            }
            if pos.first() == Some(&"internal-exec-code") {
                return Some("fireclick internal-exec-code");
            }
            if pos.first() == Some(&"config")
                && matches!(pos.get(1), Some(&"set" | &"init" | &"trust-remote"))
            {
                return Some("fireclick config set/init/trust-remote");
            }
        }
    }
    None
}

pub(super) fn direct_tool_targets_sqlite_store(
    tool_args: Option<&Value>,
    invocation_cwd: &Path,
    store_dir: &Path,
    stores_root: &Path,
) -> bool {
    let Some(args) = tool_args else {
        return false;
    };
    let mut matched = false;
    let _ = visit_raw_tool_paths(args, &mut |raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || (!trimmed.contains("store.db")
                && !trimmed.contains("sessions.db")
                && !trimmed.contains(".agents/fireclick/stores"))
        {
            return false;
        }
        let expanded = expand_tilde_path(trimmed);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            invocation_cwd.join(expanded)
        };
        let norm = candidate.to_string_lossy().replace('\\', "/");
        if norm.contains("/.agents/fireclick/stores/")
            || norm.ends_with("/store.db")
            || norm.ends_with("/sessions.db")
            || candidate.starts_with(store_dir)
            || candidate.starts_with(stores_root)
        {
            matched = true;
            return true;
        }
        false
    });
    matched
}

pub(super) fn shell_command_mutates_sqlite_store(
    shell_cmd: &str,
    store_dir: &Path,
    stores_root: &Path,
) -> Option<&'static str> {
    let lower = shell_cmd.to_ascii_lowercase();
    let store_dir_s = store_dir.to_string_lossy().to_ascii_lowercase();
    let stores_root_s = stores_root.to_string_lossy().to_ascii_lowercase();
    let fireclick_home_s = stores_root
        .parent()
        .map_or_default(|p| p.to_string_lossy().to_ascii_lowercase());
    let mentions_store_db = lower.contains("store.db")
        || lower.contains("sessions.db")
        || lower.contains(".agents/fireclick")
        || lower.contains(".agents")
        || (!store_dir_s.is_empty() && lower.contains(&store_dir_s))
        || (!stores_root_s.is_empty() && lower.contains(&stores_root_s))
        || (!fireclick_home_s.is_empty() && lower.contains(&fireclick_home_s));
    if !mentions_store_db {
        return None;
    }
    let mentions_db_directly = lower.contains("store.db")
        || lower.contains("sessions.db")
        || lower.contains(".agents/fireclick/stores")
        || (!store_dir_s.is_empty() && lower.contains(&store_dir_s))
        || (!stores_root_s.is_empty() && lower.contains(&stores_root_s));

    // Check exact ancestor-directory operand tokens (`rm -rf ~/.agents`, `mv ~/.agents/fireclick /tmp/x`)
    // without false-positiving on invoking `~/.agents/fireclick/bin/fireclick update --check`.
    let targets_fireclick_ancestor =
        fc_core::split_shell_segments(shell_cmd)
            .into_iter()
            .any(|seg| {
                fc_core::tokenize_shell_segment(seg).into_iter().any(|tok| {
                    let norm = tok
                        .trim_matches(['"', '\'', ')', '}', ';'])
                        .trim_end_matches('/')
                        .replace('\\', "/")
                        .to_ascii_lowercase();
                    norm == ".agents"
                        || norm == "~/.agents"
                        || norm == "$home/.agents"
                        || norm.ends_with("/.agents")
                        || norm == ".agents/fireclick"
                        || norm == "~/.agents/fireclick"
                        || norm == "$home/.agents/fireclick"
                        || norm.ends_with("/.agents/fireclick")
                        || (!fireclick_home_s.is_empty() && norm == fireclick_home_s)
                })
            });

    if mentions_db_directly {
        let mutating_sql_or_fs = [
            "sqlite3", "sqlite", "update ", "delete ", "drop ", "insert ", "replace ", "alter ",
            "rm ", "rm\t", "mv ", "cp ", "ln ", "tee ", "install ", "truncate", "dd ", "python",
            "node ", "perl ", "ruby ", "php ", "shutil", ">",
        ]
        .iter()
        .any(|kw| lower.contains(kw));
        if mutating_sql_or_fs {
            return Some("store.db");
        }
    }
    if targets_fireclick_ancestor {
        let destructive_ancestor_fs = [
            "rm ", "rm\t", "mv ", "cp ", "ln ", "truncate", "dd ", "unlink", "shutil", "rmsync",
            "rename", "python", "node ", "perl ", "ruby ", "php ",
        ]
        .iter()
        .any(|kw| lower.contains(kw));
        if destructive_ancestor_fs {
            return Some("store.db");
        }
    }
    None
}

fn projection_guarded_patterns(projection_dir: &str) -> Vec<String> {
    let dir = normalize_rel_path(projection_dir);
    let mut pats = vec![".fireclick/entries.jsonl".to_string()];
    if !dir.is_empty() && dir != ".fireclick" {
        pats.push(format!("{dir}/entries.jsonl"));
        pats.push(format!("{dir}/entries/**"));
        pats.push(format!("{dir}/.fc-manifest.json"));
    } else {
        pats.push(".fireclick/entries/**".to_string());
        pats.push(".fireclick/.fc-manifest.json".to_string());
    }
    pats
}

fn rel_path_targets_projection_dir(rel_path: &str, projection_dir: &str) -> bool {
    let p = rel_path.trim_matches('/');
    if p.eq_ignore_ascii_case(".fireclick/entries.jsonl") {
        return true;
    }
    let check_dir = |d: &str| -> bool {
        if d.is_empty() || p.len() <= d.len() {
            return false;
        }
        let Some(head) = p.get(..d.len()) else {
            return false;
        };
        if !head.eq_ignore_ascii_case(d) {
            return false;
        }
        let Some(after_slash) = p.get(d.len()..).and_then(|r| r.strip_prefix('/')) else {
            return false;
        };
        after_slash.eq_ignore_ascii_case("entries.jsonl")
            || after_slash.eq_ignore_ascii_case(".fc-manifest.json")
            || after_slash.eq_ignore_ascii_case("entries")
            || after_slash
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("entries/"))
    };
    let dir = projection_dir.trim_matches('/');
    check_dir(".fireclick")
        || (!dir.is_empty() && !dir.eq_ignore_ascii_case(".fireclick") && check_dir(dir))
}

pub(super) fn direct_tool_targets_projection_store(
    tool_args: Option<&Value>,
    invocation_cwd: &Path,
    primary_paths: &[String],
    sibling_wt_hits: &[(PathBuf, String)],
    projection_dir: &str,
    user_projection_path: Option<&Path>,
) -> Option<String> {
    for rel_path in primary_paths
        .iter()
        .map(String::as_str)
        .chain(sibling_wt_hits.iter().map(|(_, rel)| rel.as_str()))
    {
        if rel_path_targets_projection_dir(rel_path, projection_dir) {
            return Some(rel_path.to_string());
        }
    }
    let args = tool_args?;
    let mut user_proj_canon: Option<Option<PathBuf>> = None;
    let mut matched: Option<String> = None;
    let _ = visit_raw_tool_paths(args, &mut |raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.contains("entries.jsonl")
            && (trimmed.ends_with("/.fireclick/entries.jsonl")
                || trimmed.ends_with("\\.fireclick\\entries.jsonl")
                || trimmed == ".fireclick/entries.jsonl")
        {
            matched = Some(".fireclick/entries.jsonl".to_string());
            return true;
        }
        if let Some(uproj) = user_projection_path {
            let expanded = expand_tilde_path(trimmed);
            let candidate = if expanded.is_absolute() {
                expanded
            } else {
                invocation_cwd.join(expanded)
            };
            let uc = user_proj_canon.get_or_insert_with(|| fs::canonicalize(uproj).ok());
            if candidate == uproj
                || uc
                    .as_ref()
                    .is_some_and(|u| fs::canonicalize(&candidate).ok().as_ref() == Some(u))
            {
                matched = Some("user_projection_path".to_string());
                return true;
            }
        }
        false
    });
    matched
}

pub(super) fn shell_command_mutates_projection_store(
    shell_cmd: &str,
    workspace_root: &Path,
    effective_shell_cwd: &Path,
    projection_dir: &str,
    user_projection_path: Option<&Path>,
) -> Option<String> {
    let patterns = projection_guarded_patterns(projection_dir);
    let canon_ws = fc_core::resolve_physical_workspace_root_fast(workspace_root, &[]);
    let resolver = |base: &Path, raw: &str| -> Option<String> {
        let resolved = resolve_path_kernel_like(base, Path::new(raw));
        resolved
            .strip_prefix(&canon_ws)
            .ok()
            .map(|r| normalize_rel_path(&r.to_string_lossy()))
    };
    if let Some(hit) = fc_core::shell_command_mutates_guarded_paths_with_resolver(
        shell_cmd,
        workspace_root,
        effective_shell_cwd,
        &patterns,
        Some(&resolver),
    ) {
        return Some(hit);
    }
    if let Some(uproj) = user_projection_path
        && let Some(parent) = uproj.parent()
        && let Some(name) = uproj.file_name().and_then(|n| n.to_str())
    {
        let u_pats = vec![name.to_string()];
        let canon_parent = fc_core::resolve_physical_workspace_root_fast(parent, &[]);
        let u_resolver = |base: &Path, raw: &str| -> Option<String> {
            let expanded = expand_tilde_path(raw);
            let resolved = resolve_path_kernel_like(base, &expanded);
            resolved
                .strip_prefix(&canon_parent)
                .ok()
                .map(|r| normalize_rel_path(&r.to_string_lossy()))
        };
        if fc_core::shell_command_mutates_guarded_paths_with_resolver(
            shell_cmd,
            parent,
            effective_shell_cwd,
            &u_pats,
            Some(&u_resolver),
        )
        .is_some()
        {
            return Some("user_projection_path".to_string());
        }
    }
    None
}

pub(super) struct DeterministicGuardrailCtx<'a> {
    pub(super) tool_name: &'a str,
    pub(super) tool_args: &'a Value,
    pub(super) shell_cmd: Option<&'a str>,
    pub(super) workspace_root: &'a Path,
    pub(super) effective_shell_cwd: &'a Path,
    pub(super) enforce_blocks: bool,
}

pub(super) fn evaluate_deterministic_tool_and_shell_guardrails(
    rules: &[Entry],
    ctx: &DeterministicGuardrailCtx<'_>,
    advisories: &mut Vec<String>,
) -> Option<String> {
    // (a) `tool:<glob>` matchers (unwrapping Antigravity `call_mcp_tool` inner server/tool names
    //     without allocating on the common direct-tool path).
    let has_tool_rules = rules.iter().any(|r| {
        r.links.iter().any(|l| {
            l.relation == fc_core::LinkRelation::AppliesTo
                && l.target_kind == fc_core::TargetKind::Tool
        })
    });
    if has_tool_rules {
        let candidate_tools = super::extract_effective_tool_names(ctx.tool_name, ctx.tool_args);
        for rule in rules {
            for cand_tool in &candidate_tools {
                if let Some(matched) = fc_core::match_tool_name_against_rule(cand_tool, rule) {
                    if rule.rule_effect.is_enforcing() && ctx.enforce_blocks {
                        return Some(format_guardrail_deny_reason(rule, &matched));
                    }
                    if rule.rule_effect == RuleEffect::Warn {
                        advisories.push(format_guardrail_warn_advisory(rule, &matched));
                    }
                    break;
                }
            }
        }
    }

    if let Some(cmd) = ctx.shell_cmd {
        // (b) `freeze_paths` shell mutation protection (with symlink/case-aware host path resolution).
        let canon_ws = fc_core::resolve_physical_workspace_root_fast(ctx.workspace_root, &[]);
        let resolver = |base: &Path, raw: &str| -> Option<String> {
            let expanded = expand_tilde_path(raw);
            let resolved = resolve_path_kernel_like(base, &expanded);
            resolved
                .strip_prefix(&canon_ws)
                .ok()
                .map(|r| normalize_rel_path(&r.to_string_lossy()))
        };
        for rule in rules.iter().filter(|r| r.freeze_paths) {
            let patterns = fc_core::entry_file_patterns(rule);
            if !patterns.is_empty()
                && let Some(hit_path) = fc_core::shell_command_mutates_guarded_paths_with_resolver(
                    cmd,
                    ctx.workspace_root,
                    ctx.effective_shell_cwd,
                    &patterns,
                    Some(&resolver),
                )
            {
                let surface = format!("shell mutation targeting frozen path `{hit_path}`");
                if rule.rule_effect.is_enforcing() && ctx.enforce_blocks {
                    return Some(format_guardrail_deny_reason(rule, &surface));
                }
                if rule.rule_effect == RuleEffect::Warn {
                    advisories.push(format_guardrail_warn_advisory(rule, &surface));
                }
            }
        }

        // (c) Deterministic `cmd:` + `action:` matchers.
        for rule in rules {
            if let Some(matched) = fc_core::match_shell_command_against_rule(cmd, rule) {
                let surface = format!("shell command ({matched})");
                if rule.rule_effect.is_enforcing() && ctx.enforce_blocks {
                    return Some(format_guardrail_deny_reason(rule, &surface));
                }
                if rule.rule_effect == RuleEffect::Warn {
                    advisories.push(format_guardrail_warn_advisory(rule, &surface));
                }
            }
        }
    }
    None
}

pub(super) fn evaluate_frozen_file_edit_guardrails(
    rules: &[Entry],
    rel_path: &str,
    enforce_blocks: bool,
    advisories: &mut Vec<String>,
) -> Option<String> {
    for rule in rules
        .iter()
        .filter(|e| e.freeze_paths && rule_matches_path(e, rel_path))
    {
        let surface = format!("edit to `{rel_path}`");
        if rule.rule_effect.is_enforcing() && enforce_blocks {
            return Some(format_guardrail_deny_reason(rule, &surface));
        }
        if rule.rule_effect == RuleEffect::Warn {
            advisories.push(format_guardrail_warn_advisory(rule, &surface));
        }
    }
    None
}

pub(super) fn rule_matches_path(entry: &Entry, rel_path: &str) -> bool {
    let patterns = entry_path_patterns(entry);
    patterns
        .iter()
        .any(|pat| pat == rel_path || glob_matches(pat, rel_path))
}

pub(super) fn entry_path_patterns(entry: &Entry) -> Vec<String> {
    fc_core::entry_file_patterns(entry)
}

pub(super) fn extract_proposed_edit_content(
    workspace_root: &Path,
    rel_path: &str,
    tool_args: &Value,
) -> String {
    if let Some(s) = tool_args.as_str() {
        return s.to_string();
    }
    let Some(map) = tool_args.as_object() else {
        return String::new();
    };

    for full_key in ["content", "Content", "CodeContent", "file_text"] {
        if let Some(c) = map.get(full_key).and_then(Value::as_str) {
            return c.to_string();
        }
    }
    for patch_key in ["patch", "diff", "cmd"] {
        if let Some(p) = map.get(patch_key).and_then(Value::as_str)
            && !p.trim().is_empty()
        {
            return p.to_string();
        }
    }

    let old_str = ["old_string", "old_str", "Target", "oldText"]
        .into_iter()
        .find_map(|k| map.get(k).and_then(Value::as_str));
    let new_str = ["new_string", "new_str", "Replacement", "newText"]
        .into_iter()
        .find_map(|k| map.get(k).and_then(Value::as_str));

    if let Some(new_s) = new_str {
        if let Some(old_s) = old_str {
            let disk_path = workspace_root.join(rel_path);
            if let Ok(existing) = fs::read_to_string(disk_path)
                && !old_s.is_empty()
                && existing.contains(old_s)
                && existing.len() <= 8_000
            {
                return existing.replacen(old_s, new_s, 1);
            }
            let mut hunk = String::from("@@ -1 +1 @@\n");
            for l in old_s.lines() {
                hunk.push('-');
                hunk.push_str(l);
                hunk.push('\n');
            }
            for l in new_s.lines() {
                hunk.push('+');
                hunk.push_str(l);
                hunk.push('\n');
            }
            return hunk;
        }
        return new_s.to_string();
    }

    for arr_key in ["edits", "Edits", "ReplacementChunks"] {
        if let Some(arr) = map.get(arr_key).and_then(Value::as_array) {
            let mut hunk = String::from("@@ -1 +1 @@\n");
            for item in arr {
                if let Some(obj) = item.as_object() {
                    if let Some(o) = obj
                        .get("old_string")
                        .or_else(|| obj.get("Target"))
                        .or_else(|| obj.get("TargetContent"))
                        .and_then(Value::as_str)
                    {
                        for l in o.lines() {
                            hunk.push('-');
                            hunk.push_str(l);
                            hunk.push('\n');
                        }
                    }
                    if let Some(n) = obj
                        .get("new_string")
                        .or_else(|| obj.get("Replacement"))
                        .or_else(|| obj.get("ReplacementContent"))
                        .and_then(Value::as_str)
                    {
                        for l in n.lines() {
                            hunk.push('+');
                            hunk.push_str(l);
                            hunk.push('\n');
                        }
                    }
                }
            }
            return hunk;
        }
    }

    tool_args.to_string()
}
