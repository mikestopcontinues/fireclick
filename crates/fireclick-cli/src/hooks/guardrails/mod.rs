use super::{
    AppRuntime, BTreeMap, BTreeSet, CliError, Entry, GROK_ADDITIONAL_CONTEXT_CAP, HookEventKind,
    HookTarget, Layer, Path, PathBuf, PendingTier1Skill, RuleEffect, SessionHookState,
    SessionSkillState, SkillDrainState, StagedSkillDelivery, StagedSkillPayload, Value,
    advise_subagent_model_route, commit_tier1_skills, decision_dag_and_roles_default_enabled,
    drain_grok_brief_committed, entry_brief_fp, env, env_flag_truthy, evaluate_command_guardrails,
    evaluate_diff_guardrails, exp_overlap_leases_lenses_enabled, exp_r1_consensus_enabled,
    extract_explicit_exec_cwd, extract_tool_args, extract_tool_name, flatten_json_text,
    format_context_output, format_deny_output, format_pre_tool_advisory_output, fs,
    infer_risk_review_lens, inspect_file_exists, is_global_guardrail_authorized_override,
    is_valid_staged_skill_delivery, knowledge_v2_default_enabled, lease_guard_default_enabled,
    mark_foreign_flag, neutral_allow_output, normalize_rel_path, prepare_post_tool_tier1_skills,
    prune_ineligible_staged_skills, push_staged_antigravity_update,
    reconcile_tool_event_transcript_compaction, record_session_peer_heartbeat,
    resolve_validated_manual_skill_reads, strip_line_comments, truncate_chars_safe,
    workspace_touch_flag_path,
};

mod config_tamper;
mod eval;
mod shell_parse;

pub(super) use self::config_tamper::is_whole_tree_git_stage_or_commit;
pub(super) use self::config_tamper::{
    direct_tool_targets_projection_store, direct_tool_targets_repo_config,
    direct_tool_targets_sqlite_store, direct_tool_targets_user_config,
    shell_command_mutates_fireclick_config, shell_command_mutates_projection_store,
    shell_command_mutates_sqlite_store, shell_command_spoofs_fireclick_caller_or_flags,
    snapshot_fireclick_config_hashes,
};
use self::config_tamper::{find_foreign_dirty_git_paths, verify_fireclick_config_hashes};
pub(super) use self::eval::extract_proposed_edit_content;
pub(super) use self::eval::{
    DeterministicGuardrailCtx, evaluate_deterministic_tool_and_shell_guardrails,
    evaluate_frozen_file_edit_guardrails,
};
use self::eval::{format_guardrail_deny_reason, format_guardrail_warn_advisory, rule_matches_path};
use self::shell_parse::is_linked_git_worktree;
pub(super) use self::shell_parse::{
    MultiRootMatch, collect_raw_paths, extract_cmd_string_from_args,
    extract_shell_command_if_shell_tool, extract_tool_workdir, inspect_tool_workspace_paths,
    is_mutating_file_tool, is_posix_env_var_name, resolve_path_kernel_like,
    resolve_sibling_worktree_paths, shell_command_has_unanchored_operands, split_shell_items,
};
#[cfg(test)]
pub(super) use self::shell_parse::{
    expand_shell_braces, inspect_shell_command_segments, push_shell_token_candidates,
    visit_raw_tool_paths,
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
