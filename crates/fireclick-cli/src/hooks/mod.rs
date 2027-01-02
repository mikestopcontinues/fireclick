use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use fc_ai::{evaluate_command_guardrails, evaluate_diff_guardrails, should_extract_turn};
#[cfg(test)]
use fc_core::EntryKind;
use fc_core::{
    Entry, Layer, Link, LinkRelation, LlmMode, NewSession, RuleEffect, TargetKind, TurnInput,
    glob_matches, normalize_rel_path, parse_transcript_jsonl,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::runtime::{
    AppRuntime, CliError, StopWorkerJob, canonical_git_repo_root_if_worktree_container,
    collapse_worktree_container_roots, decision_dag_and_roles_default_enabled, delta_l0_enabled,
    env_flag_truthy, exp_overlap_leases_lenses_enabled, exp_r1_consensus_enabled,
    exp_subtractive_diet_enabled, infer_risk_review_lens, is_non_project_ambient_dir,
    is_plugin_install_dir, is_plugin_install_dir_path, is_subprocess_guarded,
    knowledge_v2_default_enabled, lease_guard_default_enabled, resolve_effective_cwd,
    resolve_git_repo_root_for_path,
};

mod capture;
mod compaction_spool;
mod guardrails;
mod remote_bridge;
mod session_flags;
mod skill_delivery;
mod stop_worker;
mod workspace_routing;

use self::capture::{
    capture_explicit_user_corrections, capture_needs_you_decisions_from_reply_atomic,
    close_session_auto_captured_needs_you, extract_inline_stop_generation_id, flatten_json_text,
    format_turns_excerpt, is_global_guardrail_authorized_override, record_inline_stop_commit,
    resolve_inline_stop_new_turns, strip_line_comments, truncate_chars_safe,
};
use self::compaction_spool::{
    CheckpointScanResult, CompactionOutcome, CompactionTrigger, ObligationDiscovery,
    SessionHookState, SessionSkillState, SkillDrainState, StagedSkillDelivery, StagedSkillQueue,
    StateLoadResult, TranscriptCompactionEvidence, TurnAdvanceMode,
    active_trusted_catalog_roots_for_config, canonical_prompt_hash,
    collect_antigravity_transcript_evidence, collect_shared_checkpoint_obligations,
    detect_new_antigravity_checkpoint_with_lens, filter_eligible_staged_skills,
    has_pending_compaction, inspect_file_exists, is_valid_sha256_hex,
    is_valid_staged_skill_delivery, load_json_state_validated, merge_drifted_snapshot,
    payload_transcript_path, prune_ineligible_staged_skills, prune_stale_staged_skills_by_epoch,
    push_staged_antigravity_update, reconcile_session_compaction,
    reconcile_stateless_early_return_compaction, reconcile_tool_event_transcript_compaction,
    render_verified_staged_skill_delivery, reset_session_brief_state_on_compaction,
    resolve_current_skill_drain_state, resolve_current_skill_epoch, staged_delivery_commitment,
};
use self::guardrails::{
    MultiRootMatch, collect_raw_paths, direct_tool_targets_repo_config,
    direct_tool_targets_user_config, extract_cmd_string_from_args,
    extract_shell_command_if_shell_tool, extract_tool_workdir, handle_post_tool_use,
    handle_pre_tool_use, inspect_tool_workspace_paths, is_mutating_file_tool,
    is_posix_env_var_name, resolve_path_kernel_like, resolve_sibling_worktree_paths,
    shell_command_has_unanchored_operands, shell_command_mutates_fireclick_config,
    shell_tool_response_failed, snapshot_fireclick_config_hashes, split_shell_items,
};
use self::remote_bridge::{
    append_remote_sync_error_log, apply_remote_brief_delta, drain_remote_outbox_for_cfg,
    extract_remote_kb_brief, handle_trusted_remote_hook, is_remote_stop_push_allowed,
    mark_foreign_on_other_remote_roots, spawn_detached_remote_outbox_drain,
};
use self::stop_worker::handle_stop;

pub use self::remote_bridge::drain_remote_outbox_for_workspace;
pub use self::stop_worker::{execute_stop_job, run_after_stop_worker_file};

use self::session_flags::{
    ArchiveAckOutcome, SessionStateLock, acquire_session_state_lock_at,
    classify_transcript_ingest_outcome, detach_background_process_group,
    drain_grok_brief_committed, entry_brief_fp, extract_brief_entry_key, has_foreign_flag,
    has_non_self_sibling_foreign_taint, has_touched_flag, is_antigravity_subagent_transcript,
    is_ephemeral_subagent_stop, mark_foreign_flag, mark_sibling_taint_flag, mark_touched_flag,
    prune_stale_hook_states, record_full_brief_surfaced_entries, session_state_tag,
    should_spawn_detached_worker, stop_output_with_ack, workspace_touch_flag_path,
};
#[cfg(test)]
use self::skill_delivery::record_manually_read_skills;
use self::skill_delivery::{
    PendingTier1Skill, StagedSkillPayload, commit_tier1_skills, finalize_turn_delivery,
    is_valid_skill_key, prepare_post_tool_tier1_skills, prepare_turn_skill_nudges,
    read_live_skill_file_bounded, resolve_trusted_skill_identity_from_disk,
    resolve_validated_manual_skill_reads, score_to_hundredths,
};
#[cfg(test)]
use self::workspace_routing::advise_subagent_model_route_with_live_clis;
use self::workspace_routing::{
    MultiWorkspaceContext, advise_subagent_model_route, canonicalize_or_existing_ancestor_hook,
    collect_session_workspace_roots, extract_effective_tool_names, extract_explicit_exec_cwd,
    extract_hook_cwd, extract_prompt_text, extract_raw_prompt_text, extract_session_id,
    extract_tool_args, extract_tool_name, format_antigravity_inject, format_context_output,
    format_deny_output, format_pre_tool_advisory_output, infer_git_repo_from_payload,
    infer_git_repo_from_prompt_text, infer_workspace_from_tool_payload,
    inspect_multi_workspace_session_activity, inspect_multi_workspace_session_activity_ext,
    is_inside_git_repo, lookup_ambient_session_repo_redirect,
    mark_foreign_workspace_touched_on_roots, neutral_allow_output, pick_turn_workspace_root,
    record_ambient_session_repo_redirect, record_session_peer_heartbeat,
    resolve_physical_workspace_root,
};
pub(crate) use self::workspace_routing::{
    infer_git_repo_from_mcp_args, lookup_ambient_session_repo_redirect_for_mcp,
};

const GROK_ADDITIONAL_CONTEXT_CAP: usize = 9_500;

const STOP_EXCERPT_MAX_CHARS: usize = 12_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookTarget {
    ClaudeCode,
    Codex,
    Grok,
    Antigravity,
    Pi,
}

impl HookTarget {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude-code" | "claude" | "claudecode" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "grok" => Some(Self::Grok),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "pi" | "pi-roam" | "roam" => Some(Self::Pi),
            _ => None,
        }
    }

    pub const fn harness_id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HookEventKind {
    SessionStart,
    TurnStart,
    PreToolUse,
    PostToolUse,
    Stop,
    Unknown,
}

/// Entrypoint for `fireclick hook <target>`. Fails open (`Ok(None)` / neutral allow) on malformed input
/// so coding sessions are never broken by hook I/O glitches, while strictly enforcing configured guardrails.
pub fn handle_hook(
    target: HookTarget,
    explicit_cwd: Option<&Path>,
) -> Result<Option<String>, CliError> {
    if is_subprocess_guarded() {
        return Ok(None);
    }

    let mut raw_stdin = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw_stdin);
    handle_hook_with_stdin(target, explicit_cwd, &raw_stdin)
}

pub fn handle_hook_with_stdin(
    target: HookTarget,
    explicit_cwd: Option<&Path>,
    raw_stdin: &str,
) -> Result<Option<String>, CliError> {
    if is_subprocess_guarded() {
        return Ok(None);
    }

    let payload: Value = if raw_stdin.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(raw_stdin) {
            Ok(v) => v,
            Err(_) => return Ok(neutral_allow_output(target, HookEventKind::Unknown)),
        }
    };

    let (event_kind, raw_event_name) = classify_hook_event(&payload);
    let payload_mw = collect_session_workspace_roots(None, &payload);
    let workspace_paths = payload_mw.roots.clone();
    let session_id = extract_session_id(&payload);

    // Multi-workspace routing: when a harness attaches >=2 workspace roots (e.g. Antigravity
    // multi-folder project), route tool hooks by touched file path, annotate Turn/Session briefs
    // with all active roots, and never dump ambiguous cross-repo Stop extractions into root[0].
    if explicit_cwd.is_none() && workspace_paths.len() > 1 {
        return handle_multi_workspace_hook(
            target,
            event_kind,
            &raw_event_name,
            &session_id,
            &payload,
            &payload_mw,
        );
    }

    let hook_cwd = workspace_paths
        .first()
        .cloned()
        .or_else(|| extract_hook_cwd(&payload));
    let mut cwd = resolve_effective_cwd(explicit_cwd, hook_cwd.as_deref());

    // Never open or create a SQLite store inside a global plugin install directory
    // (such as `~/.gemini/config/plugins/fireclick`).
    if is_plugin_install_dir_path(&cwd) {
        return Ok(neutral_allow_output(target, event_kind));
    }

    // If single cwd is a non-Git worktree container (e.g. `~/Code/cosmo-worktrees`), route directly
    // to its canonical Git repository root.
    if explicit_cwd.is_none()
        && let Some(canon_repo) = canonical_git_repo_root_if_worktree_container(&cwd)
    {
        cwd = canon_repo;
    }

    // When a single non-Git parent or ambient scratch directory (e.g. `$HOME`, `~/Code`, or
    // Antigravity `outside-of-project` scratch dir) runs hooks against a single real Git repo,
    // route directly to that repo so briefs, tasks, guardrails, and L2 archive stay on the repo.
    let w11_ambient_enabled = crate::runtime::exp_w11_ambient_route_enabled();
    let allow_ambient_override =
        explicit_cwd.is_none() || (w11_ambient_enabled && is_non_project_ambient_dir(&cwd));
    if allow_ambient_override && !is_inside_git_repo(&cwd) {
        let ambient = is_non_project_ambient_dir(&cwd);
        if matches!(
            event_kind,
            HookEventKind::PreToolUse | HookEventKind::PostToolUse
        ) && let Some(target_repo) =
            infer_git_repo_from_payload(&cwd, &payload, ambient, w11_ambient_enabled)
        {
            if ambient {
                record_ambient_session_repo_redirect(&cwd, &session_id, &target_repo);
            }
            cwd = target_repo;
        } else if w11_ambient_enabled
            && ambient
            && matches!(
                event_kind,
                HookEventKind::SessionStart | HookEventKind::TurnStart
            )
            && let Some(target_repo) = infer_git_repo_from_prompt_text(&cwd, &payload)
        {
            record_ambient_session_repo_redirect(&cwd, &session_id, &target_repo);
            cwd = target_repo;
        } else if ambient
            && matches!(
                event_kind,
                HookEventKind::SessionStart | HookEventKind::TurnStart | HookEventKind::Stop
            )
            && let Some(redirected) = lookup_ambient_session_repo_redirect(&cwd, &session_id)
        {
            cwd = redirected;
        }
    }

    // R6-C1 + R7-C1: Always include `explicit_cwd` alongside payload roots (and track any
    // unresolved/unmounted declared roots), and record cross-workspace sibling taint BEFORE
    // routing decisions or lazy `GlobalUser` early returns so `--cwd B` on an uninitialized
    // `GlobalUser` sibling still taints remote sibling A!
    let effective_mw = collect_session_workspace_roots(Some(&cwd), &payload);
    if effective_mw.is_multi()
        && matches!(
            event_kind,
            HookEventKind::PreToolUse | HookEventKind::PostToolUse
        )
    {
        mark_foreign_on_other_remote_roots(&effective_mw.roots, &cwd, &session_id);
    }
    // R10-C4: Preserve payload-declared workspace membership through the Stop disclosure gate
    // even when routing collapsed to a single root!
    let mw_ctx_opt = (effective_mw.is_multi()
        || (event_kind == HookEventKind::Stop
            && (!effective_mw.payload_roots.is_empty()
                || effective_mw.payload_has_unresolved_roots)))
        .then_some(&effective_mw);
    dispatch_hook_for_root(
        &cwd,
        target,
        event_kind,
        &raw_event_name,
        &session_id,
        &payload,
        mw_ctx_opt,
        false,
    )
}

/// Single configuration-first hook dispatcher shared by single-root, ambient-redirect, and
/// multi-workspace paths. Resolves `ResolvedConfig` BEFORE constructing `AppRuntime` so:
/// 1. Uninitialized `GlobalUser` directories never materialize `stores/user/store.db`.
/// 2. Plugin install directories never create stores.
/// 3. Trusted remote-mounted workspaces NEVER open a local `AppRuntime`, NEVER import/export
///    local projections, and NEVER create local project `store.db`.
#[allow(clippy::too_many_arguments)]
fn dispatch_hook_for_root(
    cwd: &Path,
    target: HookTarget,
    event_kind: HookEventKind,
    raw_event_name: &str,
    session_id: &str,
    payload: &Value,
    multi_workspace_ctx: Option<&MultiWorkspaceContext>,
    skip_l1_extract: bool,
) -> Result<Option<String>, CliError> {
    if is_plugin_install_dir_path(cwd) {
        return Ok(neutral_allow_output(target, event_kind));
    }

    // R7-C1: Ensure remote sibling taint is always recorded on multi-workspace tool events
    // BEFORE any lazy `GlobalUser` early return!
    if let Some(ctx) = multi_workspace_ctx
        && ctx.is_multi()
        && matches!(
            event_kind,
            HookEventKind::PreToolUse | HookEventKind::PostToolUse
        )
    {
        mark_foreign_on_other_remote_roots(&ctx.roots, cwd, session_id);
    }

    if let Ok(home) = fc_core::FireclickHome::resolve()
        && let Ok(cfg) = fc_core::ResolvedConfig::load_for_home(cwd, &home, &|k| env::var(k).ok())
    {
        if cfg.workspace.is_global_user() && !cfg.workspace.store_db_path.is_file() {
            reconcile_stateless_early_return_compaction(
                &home,
                &cfg.skills,
                target,
                event_kind,
                raw_event_name,
                session_id,
                payload,
            );
            return Ok(neutral_allow_output(target, event_kind));
        }
        if is_plugin_install_dir(&cfg.workspace) {
            return Ok(neutral_allow_output(target, event_kind));
        }
        // Configuration-first layer gate: never construct `AppRuntime`, create local SQLite
        // databases, or import projections for workspaces with `layers = []` (local OR remote),
        // while still reconciling shared session compaction.
        if cfg.layers.is_empty() {
            reconcile_stateless_early_return_compaction(
                &home,
                &cfg.skills,
                target,
                event_kind,
                raw_event_name,
                session_id,
                payload,
            );
            return Ok(neutral_allow_output(target, event_kind));
        }
        if cfg.backend.mode == fc_core::BackendMode::Remote
            && cfg.backend.url_trusted
            && cfg.backend.url.is_some()
        {
            return handle_trusted_remote_hook(
                &home,
                &cfg,
                cwd,
                target,
                event_kind,
                raw_event_name,
                session_id,
                payload,
                multi_workspace_ctx,
            );
        }
    }

    let Ok(mut runtime) = AppRuntime::open(cwd) else {
        return Ok(neutral_allow_output(target, HookEventKind::Unknown));
    };
    if is_plugin_install_dir(&runtime.config.workspace) {
        return Ok(neutral_allow_output(target, event_kind));
    }

    handle_hook_with_runtime_opts(
        &mut runtime,
        cwd,
        target,
        payload,
        multi_workspace_ctx,
        skip_l1_extract,
    )
}

fn handle_multi_workspace_hook(
    target: HookTarget,
    event_kind: HookEventKind,
    raw_event_name: &str,
    session_id: &str,
    payload: &Value,
    mw_ctx: &MultiWorkspaceContext,
) -> Result<Option<String>, CliError> {
    let workspace_paths = &mw_ctx.roots;
    match event_kind {
        HookEventKind::PreToolUse | HookEventKind::PostToolUse => {
            let target_root = match infer_workspace_from_tool_payload(payload, workspace_paths) {
                MultiRootMatch::Unique(root) => Some(root),
                MultiRootMatch::Ambiguous => {
                    // R6-C1: An ambiguous multi-root tool call touched multiple roots — taint
                    // session hook states so Stop can never misclassify it as single-root!
                    mark_foreign_workspace_touched_on_roots(workspace_paths, session_id);
                    return Ok(neutral_allow_output(target, event_kind));
                }
                MultiRootMatch::None => {
                    let (edited, touched) =
                        inspect_multi_workspace_session_activity(workspace_paths, session_id);
                    if edited.len() == 1 {
                        Some(edited[0].clone())
                    } else if edited.is_empty() && touched.len() == 1 {
                        Some(touched[0].clone())
                    } else {
                        None
                    }
                }
            };
            let Some(root) = target_root else {
                // R8-C1: An unattributable multi-workspace tool event could have touched ANY
                // attached sibling — conservatively taint attached remote roots before returning!
                mark_foreign_workspace_touched_on_roots(workspace_paths, session_id);
                return Ok(neutral_allow_output(target, event_kind));
            };
            // R6-H1: Immediately record a race-free foreign-activity flag on every OTHER attached
            // remote workspace BEFORE dispatching to `root`, so even an uninitialized `GlobalUser`
            // sibling (which stays lazy and creates zero files under `stores/user/`) taints any
            // remote sibling against cross-workspace transcript disclosure!
            mark_foreign_on_other_remote_roots(workspace_paths, &root, session_id);
            dispatch_hook_for_root(
                &root,
                target,
                event_kind,
                raw_event_name,
                session_id,
                payload,
                Some(mw_ctx),
                false,
            )
        }
        HookEventKind::SessionStart | HookEventKind::TurnStart => {
            let chosen = pick_turn_workspace_root(payload, workspace_paths, session_id);
            dispatch_hook_for_root(
                &chosen,
                target,
                event_kind,
                raw_event_name,
                session_id,
                payload,
                Some(mw_ctx),
                false,
            )
        }
        HookEventKind::Stop => {
            let (edited, touched) =
                inspect_multi_workspace_session_activity(workspace_paths, session_id);
            // R3-H9 + R4-H1 + R6-C1: Determine transcript disclosure eligibility from the COMPLETE
            // touched-root set (`edited ∪ read ∪ ever_touched`) AND unresolved-root status BEFORE
            // preferring an edited root. A session that edited remote workspace A and read local
            // workspace B has `touched.len() == 2` and MUST NOT disclose its shared transcript to A!
            if touched.len() == 1 && !mw_ctx.has_unresolved_roots {
                return dispatch_hook_for_root(
                    &touched[0],
                    target,
                    event_kind,
                    raw_event_name,
                    session_id,
                    payload,
                    Some(mw_ctx),
                    false,
                );
            }
            // Cross-repo or untargeted multi-workspace session (`touched.len() != 1` or unresolved):
            // 1. NEVER push a shared multi-workspace transcript to any remote destination server.
            // 2. For local roots only, archive L2 locally and skip speculative L1 auto-extraction.
            let active_roots = if edited.is_empty() { touched } else { edited };
            let home_opt = fc_core::FireclickHome::resolve().ok();
            for root in active_roots {
                if let Some(ref home) = home_opt
                    && let Ok(cfg) =
                        fc_core::ResolvedConfig::load_for_home(&root, home, &|k| env::var(k).ok())
                    && cfg.backend.mode == fc_core::BackendMode::Remote
                {
                    append_remote_sync_error_log(
                        &cfg.workspace.store_dir,
                        &format!(
                            "skipped remote L2 push for multi-workspace session={session_id} touching multiple roots (preventing cross-destination transcript disclosure)"
                        ),
                    );
                    continue;
                }
                let _ = dispatch_hook_for_root(
                    &root,
                    target,
                    event_kind,
                    raw_event_name,
                    session_id,
                    payload,
                    Some(mw_ctx),
                    true,
                );
            }
            Ok(neutral_allow_output(target, event_kind))
        }
        HookEventKind::Unknown => Ok(neutral_allow_output(target, event_kind)),
    }
}

/// Dispatches a parsed hook JSON payload against an already-open `AppRuntime`.
/// Useful for deterministic in-process profiling and allocation/SQL-read canary tests.
pub fn handle_hook_with_runtime(
    runtime: &mut AppRuntime,
    target: HookTarget,
    payload: &Value,
) -> Result<Option<String>, CliError> {
    // R6-C1: Derive multi-workspace context directly from payload + runtime workspace root so
    // even direct callers of `handle_hook_with_runtime` cannot bypass remote disclosure guards.
    let ws_root = runtime.config.workspace.workspace_root.clone();
    let mw_ctx = collect_session_workspace_roots(Some(&ws_root), payload);
    let (ek_peek, _) = classify_hook_event(payload);
    let mw_opt = (mw_ctx.is_multi()
        || (ek_peek == HookEventKind::Stop
            && (!mw_ctx.payload_roots.is_empty() || mw_ctx.payload_has_unresolved_roots)))
        .then_some(&mw_ctx);
    handle_hook_with_runtime_opts(runtime, &ws_root, target, payload, mw_opt, false)
}

fn handle_hook_with_runtime_opts(
    runtime: &mut AppRuntime,
    invocation_cwd: &Path,
    target: HookTarget,
    payload: &Value,
    multi_workspace_ctx: Option<&MultiWorkspaceContext>,
    skip_l1_extract: bool,
) -> Result<Option<String>, CliError> {
    let _harness_guard = crate::runtime::push_active_harness_override(match target {
        HookTarget::ClaudeCode => "claude-code",
        HookTarget::Codex => "codex",
        HookTarget::Grok => "grok",
        HookTarget::Antigravity => "antigravity",
        HookTarget::Pi => "pi",
    });
    let has_knowledge = runtime.config.layers.contains(&Layer::Knowledge);
    let has_tasks = runtime.config.layers.contains(&Layer::Tasks);
    let has_workflow = runtime.config.layers.contains(&Layer::Workflow);

    let (event_kind, raw_event_name) = classify_hook_event(payload);
    let session_id = extract_session_id(payload);
    if !has_knowledge && !has_tasks && !has_workflow {
        reconcile_stateless_early_return_compaction(
            &runtime.home,
            &runtime.config.skills,
            target,
            event_kind,
            &raw_event_name,
            &session_id,
            payload,
        );
        return Ok(neutral_allow_output(target, event_kind));
    }
    let (mut state, _state_lock) = SessionHookState::load_locked(
        &runtime.config.workspace.store_dir,
        &runtime.config.workspace.workspace_root,
        &session_id,
    );
    let mw_roots = multi_workspace_ctx.map(|c| c.roots.as_slice());

    match event_kind {
        HookEventKind::SessionStart => handle_turn_or_session_start(
            runtime,
            &mut state,
            target,
            &session_id,
            payload,
            true,
            &raw_event_name,
            mw_roots,
        ),
        HookEventKind::TurnStart => handle_turn_or_session_start(
            runtime,
            &mut state,
            target,
            &session_id,
            payload,
            false,
            &raw_event_name,
            mw_roots,
        ),
        HookEventKind::PreToolUse => handle_pre_tool_use(
            runtime,
            invocation_cwd,
            &mut state,
            target,
            &session_id,
            payload,
            mw_roots,
        ),
        HookEventKind::PostToolUse => handle_post_tool_use(
            runtime,
            invocation_cwd,
            &mut state,
            target,
            &session_id,
            payload,
            mw_roots,
        ),
        HookEventKind::Stop => Ok(handle_stop(
            runtime,
            &mut state,
            target,
            &session_id,
            payload,
            multi_workspace_ctx,
            skip_l1_extract,
        )),
        HookEventKind::Unknown => Ok(neutral_allow_output(target, event_kind)),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_turn_or_session_start(
    runtime: &mut AppRuntime,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    is_session_start: bool,
    raw_event_name: &str,
    multi_workspace_roots: Option<&[PathBuf]>,
) -> Result<Option<String>, CliError> {
    let has_knowledge_or_tasks = runtime.config.layers.contains(&Layer::Knowledge)
        || runtime.config.layers.contains(&Layer::Tasks);
    let has_staged_agy = target == HookTarget::Antigravity
        && (!state.staged_antigravity_updates.is_empty()
            || !state.staged_antigravity_skills.is_empty());
    if !has_knowledge_or_tasks && !runtime.config.skills.auto_inject && !has_staged_agy {
        let event_kind = if is_session_start {
            HookEventKind::SessionStart
        } else {
            HookEventKind::TurnStart
        };
        reconcile_stateless_early_return_compaction(
            &runtime.home,
            &runtime.config.skills,
            target,
            event_kind,
            raw_event_name,
            session_id,
            payload,
        );
        return Ok(neutral_allow_output(target, event_kind));
    }

    // Layer 1 — Workspace Stack Fingerprint (`SessionStart`):
    // Always refresh the workspace stack fingerprint without dumping stack skills at Turn 0,
    // and check catalog freshness read-only (< 1ms) before spawning a lease-protected background
    // indexer when auto-injection is enabled.
    if is_session_start {
        state.workspace_stack_fingerprint = Some(fc_core::detect_workspace_stack_fingerprint(
            &runtime.config.workspace.workspace_root,
        ));
        if runtime.config.skills.auto_inject && runtime.skill_catalog_needs_background_refresh() {
            runtime.spawn_background_skill_indexer();
        }
    }

    let prompt = extract_prompt_text(payload);
    if let Some(ref p_text) = prompt
        && let Some(p_hash) = canonical_prompt_hash(p_text)
    {
        let same_as_last = if let Some(prev_hash) = state.last_prompt_hash.as_deref() {
            prev_hash == p_hash
        } else {
            state.last_prompt.as_deref() == Some(fc_core::redact_secrets_cow(p_text).as_ref())
        };
        if !same_as_last {
            if has_knowledge_or_tasks && !runtime.config.workspace.is_global_user() {
                let _ = runtime.store.record_prompt(Some(session_id), p_text);
            }
            state.last_prompt_hash = Some(p_hash);
            state.last_prompt = Some(fc_core::redact_secrets_cow(p_text).into_owned());
        }
    }
    if has_knowledge_or_tasks
        && crate::runtime::exp_p5_streams_intake_enabled()
        && let Ok(all_tasks) = runtime.store.list_all_tasks()
    {
        for t in all_tasks {
            state.known_task_ids.insert(t.id);
        }
        if let Ok(env_st) = env::var("FIRECLICK_STREAM")
            && !env_st.trim().is_empty()
        {
            state.active_streams.insert(env_st.trim().to_string());
        }
    }

    // Grok SessionStart is UI-only; UserPromptSubmit discards stdout on allow, so stage brief for 1st PreToolUse.
    if target == HookTarget::Grok && is_session_start {
        if is_compaction_or_resume_event(payload, raw_event_name) {
            let no_manual = BTreeSet::new();
            match reconcile_session_compaction(
                &runtime.home,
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
                    reset_session_brief_state_on_compaction(state);
                    prune_stale_staged_skills_by_epoch(state, epoch);
                }
                CompactionOutcome::PersistFailed { .. } => {
                    // Withhold, never discard, staged skills while epoch is unresolved.
                    reset_session_brief_state_on_compaction(state);
                }
            }
            let shown_path = runtime.config.workspace.store_dir.join(format!(
                "shown-digests-{}.json",
                session_state_tag(session_id)
            ));
            let _ = fs::remove_file(shown_path);
        }
        let _ = state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
        return Ok(None);
    }

    // Scan newly appended bytes of Antigravity `transcriptPath` for `"type":"CHECKPOINT"` BEFORE
    // the mid-turn `inv_num` fast-exit, and reconcile the shared session compaction transition
    // immediately so duplicate checkpoints vs newly committed transitions vs lock-contended
    // persistence failures are handled uniformly everywhere below.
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
        match collect_shared_checkpoint_obligations(&runtime.home, session_id, tp_ref) {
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
    let trigger = CompactionTrigger::from_hook(target, is_session_start, explicit_compaction);
    let has_session_file =
        inspect_file_exists(&SessionSkillState::path(&runtime.home, session_id)).unwrap_or(true);
    let has_pending = has_pending_compaction(&runtime.home, session_id);
    let should_reconcile_turn = turn_mode.is_turn_start()
        && (runtime.config.skills.auto_inject || has_session_file || has_pending);
    let needs_reconcile = explicit_compaction
        || !transcript_evidence.observed_complete_cps.is_empty()
        || transcript_evidence.has_transcript
        || should_reconcile_turn
        || has_pending;
    let compaction_outcome = if obligations_indeterminate {
        CompactionOutcome::PersistFailed { observed_epoch: 0 }
    } else if needs_reconcile {
        let no_manual = BTreeSet::new();
        reconcile_session_compaction(
            &runtime.home,
            session_id,
            trigger,
            &transcript_evidence,
            prompt.as_deref(),
            turn_mode,
            &no_manual,
        )
    } else {
        match resolve_current_skill_epoch(&runtime.home, session_id) {
            Ok(epoch) => CompactionOutcome::NotCompaction {
                epoch,
                advanced_turn: false,
            },
            Err(()) => CompactionOutcome::PersistFailed { observed_epoch: 0 },
        }
    };
    let is_new_compaction = matches!(compaction_outcome, CompactionOutcome::CommittedNew { .. });
    let is_compaction_or_resume = explicit_compaction || is_new_compaction;
    let compaction_advanced_turn = matches!(
        compaction_outcome,
        CompactionOutcome::DuplicateCheckpoint {
            advanced_turn: true,
            ..
        } | CompactionOutcome::NotCompaction {
            advanced_turn: true,
            ..
        }
    );
    let mut compaction_persist_failed = false;
    let resolved_compaction_epoch: Option<u64> = match compaction_outcome {
        CompactionOutcome::CommittedNew { epoch }
        | CompactionOutcome::DuplicateCheckpoint { epoch, .. }
        | CompactionOutcome::NotCompaction { epoch, .. } => Some(epoch),
        CompactionOutcome::PersistFailed { .. } => {
            compaction_persist_failed = true;
            None
        }
    };
    if compaction_persist_failed {
        // Never acknowledge an uncommitted checkpoint cursor when shared persistence failed,
        // and never permanently discard staged skills while epoch eligibility is unresolved (R11-H1).
        state.last_checkpoint_offset = prev_cp_offset;
        state.last_checkpoint_inode = prev_cp_inode;
        state.last_checkpoint_tail_hash = prev_cp_tail_hash;
        checkpoint_offset_changed = false;
    }

    // Separate durable shared epoch commitment from workspace-specific brief delivery (R12-H4):
    // if shared `compaction_epoch` advanced beyond this workspace's last delivered brief epoch
    // (e.g., flushed by an intervening `PostToolUse` or sibling workspace), this workspace MUST
    // still deliver its full post-compaction brief even on an `invocationNum > 0` retry!
    let needs_post_compaction_brief =
        resolved_compaction_epoch.is_some_and(|ep| ep > state.last_brief_compaction_epoch);
    let needs_full_compaction_refresh = is_compaction_or_resume || needs_post_compaction_brief;

    // On Antigravity, `invocationNum` is 0-indexed per turn (`0` = turn start, `>= 1` = mid-turn
    // model steps). Skip full brief / remote round-trips when `!is_new_compaction`,
    // `!needs_post_compaction_brief`, and `inv_num > 0`, draining any staged mid-session updates
    // and policy-revalidated skills instead.
    if target == HookTarget::Antigravity
        && !is_session_start
        && !is_new_compaction
        && !needs_post_compaction_brief
        && inv_num > 0
    {
        let resolved_drain = if compaction_persist_failed {
            Err(())
        } else {
            resolve_current_skill_drain_state(&runtime.home, session_id)
        };
        let pruned = if let Ok(ref drain_state) = resolved_drain {
            prune_ineligible_staged_skills(state, drain_state)
        } else {
            // Withhold (retain) staged skills while drain state is unresolved (R11-H1 + R21-H3).
            false
        };
        let can_drain_skills = matches!(resolved_drain, Ok(ref d) if d.session_exists && !d.has_unresolved_split)
            && !state.staged_antigravity_skills.is_empty();
        if (state.staged_antigravity_updates.is_empty() && !can_drain_skills)
            || !state.lock_held
            || state.state_unreadable
        {
            if checkpoint_offset_changed || pruned {
                let _ = state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
            }
            return Ok(Some("{}".to_string()));
        }
        let pending_updates = std::mem::take(&mut state.staged_antigravity_updates);
        let pending_skills = if can_drain_skills {
            state.staged_antigravity_skills.take_items()
        } else {
            Vec::new()
        };
        if state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        ) {
            let mut emit = pending_updates;
            if let (false, Ok(drain_state)) = (pending_skills.is_empty(), &resolved_drain) {
                let allowed_roots = runtime.active_trusted_catalog_roots();
                emit.extend(filter_eligible_staged_skills(
                    pending_skills,
                    drain_state,
                    runtime.config.skills.auto_inject,
                    runtime.config.skills.semantic_min_score,
                    &allowed_roots,
                ));
            }
            if emit.is_empty() {
                return Ok(Some("{}".to_string()));
            }
            return Ok(Some(format_antigravity_inject(&emit.join("\n\n"))));
        }
        // Persistence failed — restore pending items and emit nothing so staged items never replay.
        state.staged_antigravity_updates = pending_updates;
        if can_drain_skills {
            state.staged_antigravity_skills = StagedSkillQueue::from_items(pending_skills);
        }
        return Ok(Some("{}".to_string()));
    }

    if needs_full_compaction_refresh {
        if decision_dag_and_roles_default_enabled() || knowledge_v2_default_enabled() {
            reset_session_brief_state_on_compaction(state);
            let shown_path = runtime.config.workspace.store_dir.join(format!(
                "shown-digests-{}.json",
                session_state_tag(session_id)
            ));
            let _ = fs::remove_file(shown_path);
        }
        if let Some(epoch) = resolved_compaction_epoch {
            prune_stale_staged_skills_by_epoch(state, epoch);
        }
    }

    // Avoid contending a second time on `.skill-session.lock` if compaction already hit contention
    // or on `SessionStart` (which never emits turn skill nudges and already reconciled compaction).
    let need_skill_state =
        runtime.config.skills.auto_inject && !compaction_persist_failed && !is_session_start;
    let (mut skill_state, _skill_state_lock) = if need_skill_state {
        SessionSkillState::load_locked(&runtime.home, session_id)
    } else {
        (
            SessionSkillState::try_load(&runtime.home, session_id).unwrap_or_default(),
            None,
        )
    };
    if need_skill_state && (!skill_state.lock_held || skill_state.state_unreadable) {
        compaction_persist_failed = true;
    }

    if !is_session_start {
        state.turn_epoch = state.turn_epoch.saturating_add(1);
    }

    let is_subagent_start = matches!(raw_event_name.trim(), "SubagentStart" | "subagent_start");
    // All compaction, transcript-baseline, and user-turn transitions are now reconciled
    // exclusively in `reconcile_session_compaction` above (R20-H2), eliminating any local-only
    // second pass.
    let skill_is_new_prompt = compaction_advanced_turn
        || (is_new_compaction
            && !is_session_start
            && prompt.as_deref().is_some_and(|p| !p.trim().is_empty()));
    let ack_brief_epoch = if compaction_persist_failed {
        None
    } else {
        resolved_compaction_epoch
    };
    let pending_turn_nudges = prepare_turn_skill_nudges(
        runtime,
        &skill_state,
        prompt.as_deref(),
        skill_is_new_prompt,
        is_session_start,
        is_subagent_start,
    );

    let default_event_label = if raw_event_name.is_empty() {
        if is_session_start {
            "SessionStart"
        } else {
            "UserPromptSubmit"
        }
    } else {
        raw_event_name
    };

    if !has_knowledge_or_tasks {
        if is_session_start {
            if let Some(ep) = ack_brief_epoch {
                state.last_brief_compaction_epoch = state.last_brief_compaction_epoch.max(ep);
            }
            let _ = state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
            return Ok(neutral_allow_output(target, HookEventKind::SessionStart));
        }
        return Ok(finalize_turn_delivery(
            runtime,
            state,
            &mut skill_state,
            target,
            session_id,
            default_event_label,
            Vec::new(),
            true,
            &pending_turn_nudges,
            true,
            compaction_persist_failed,
            ack_brief_epoch,
        ));
    }

    let prompt_asks_for_config = prompt.as_deref().is_some_and(|p| {
        let lower = p.to_ascii_lowercase();
        lower.contains("fireclick") || lower.contains("configure") || lower.contains("onboard")
    });

    let zero_ceremony_diet =
        exp_subtractive_diet_enabled() || crate::runtime::exp_p5_tier0_topology_enabled();

    let capsule_mode = crate::runtime::exp_w11_compact_capsule_mode();
    let resume_capsule = if capsule_mode != crate::runtime::CompactCapsuleMode::Off
        && (needs_full_compaction_refresh
            || (is_session_start && runtime.workspace_has_dirty_git_files()))
    {
        runtime.render_post_compaction_resume_capsule(
            capsule_mode == crate::runtime::CompactCapsuleMode::Symbol,
        )
    } else {
        None
    };

    let is_trusted_remote = runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && runtime.config.backend.url.is_some();

    if !is_session_start
        && !is_trusted_remote
        && !runtime.config.workspace.is_global_user()
        && prompt.as_deref().is_some_and(|p| !p.trim().is_empty())
    {
        close_session_auto_captured_needs_you(runtime, session_id);
    }

    if !is_trusted_remote
        && !runtime.config.workspace.is_global_user()
        && let Some(raw_p_text) = extract_raw_prompt_text(payload)
    {
        capture_explicit_user_corrections(runtime, raw_p_text);
    }

    let mut cached_active_peers_block: Option<Option<String>> = None;
    let mut get_active_peers_block = |rt: &AppRuntime| -> Option<String> {
        cached_active_peers_block
            .get_or_insert_with(|| rt.render_active_peers_block(session_id))
            .clone()
    };

    // Zero-ceremony empty-workspace fast path: emit 0 hook bytes when
    // no entries, tasks, leases, non-default worktrees, or unresolved L2 failure episodes exist
    // (unless the user explicitly asked about configuring/onboarding `fireclick`).
    if zero_ceremony_diet
        && runtime.config.backend.mode != fc_core::BackendMode::Remote
        && !prompt_asks_for_config
        && !crate::runtime::exp_p15_validation_gate_enabled()
        && !crate::runtime::exp_p15_mode2_arbiter_enabled()
        && resume_capsule.is_none()
        && state.staged_antigravity_updates.is_empty()
        && state.staged_antigravity_skills.is_empty()
        && !runtime.has_nonempty_brief_signal()
        && get_active_peers_block(runtime).is_none()
    {
        if !pending_turn_nudges.is_empty() {
            return Ok(finalize_turn_delivery(
                runtime,
                state,
                &mut skill_state,
                target,
                session_id,
                default_event_label,
                Vec::new(),
                false,
                &pending_turn_nudges,
                true,
                compaction_persist_failed,
                ack_brief_epoch,
            ));
        }
        if let Some(ep) = ack_brief_epoch {
            state.last_brief_compaction_epoch = state.last_brief_compaction_epoch.max(ep);
        }
        let _ = state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
        let ek = if is_session_start {
            HookEventKind::SessionStart
        } else {
            HookEventKind::TurnStart
        };
        return Ok(neutral_allow_output(target, ek));
    }

    let show_onboarding = runtime.config.is_unconfigured
        && !state.onboarding_shown
        && (!zero_ceremony_diet || prompt_asks_for_config);
    if show_onboarding {
        state.onboarding_shown = true;
    }

    if is_session_start {
        prune_stale_hook_states(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
    }

    let needs_first_prompt_l2_scout = crate::runtime::exp_l2_scout_enabled()
        && !is_session_start
        && !state.prompt_l2_scouted
        && prompt.as_deref().is_some_and(|p| !p.trim().is_empty());

    // Delta-only intra-session L0 re-delivery (`M2` / `K2`): on non-SessionStart, non-compaction turns
    // after the initial full brief has already been delivered in this session:
    // - If project state has not changed, skip re-injecting completely (0 bytes).
    // - If project state changed (e.g. sibling session entry, task status, or newly drifted anchor),
    //   emit ONLY a compact `# Knowledge Brief Delta` instead of re-dumping the entire L0 brief +
    //   static contract on every turn or subagent wakeup.
    if delta_l0_enabled()
        && runtime.config.backend.mode != fc_core::BackendMode::Remote
        && !is_session_start
        && !needs_full_compaction_refresh
    {
        if runtime.config.workspace.is_git_repo {
            let _ = runtime
                .store
                .mark_drifted_anchors_fast(&runtime.config.workspace.workspace_root);
            let _ = runtime.store.materialize_stale_tasks();
        }
        let current_fp = runtime.compute_state_fingerprint();
        if state.last_brief_digest.as_deref() == Some(current_fp.as_str()) {
            let mut unchanged_parts: Vec<String> = Vec::new();
            if needs_first_prompt_l2_scout {
                state.prompt_l2_scouted = true;
                let sess_ctx = runtime.session_query_context(None, Some(session_id.to_string()));
                let q_str = prompt.as_deref().unwrap_or("");
                if let Some(scout_delta) =
                    runtime.render_l2_cold_start_scout_block(q_str, &sess_ctx)
                {
                    unchanged_parts.push(scout_delta.trim().to_string());
                }
            }
            return Ok(finalize_turn_delivery(
                runtime,
                state,
                &mut skill_state,
                target,
                session_id,
                default_event_label,
                unchanged_parts,
                true,
                &pending_turn_nudges,
                true,
                compaction_persist_failed,
                ack_brief_epoch,
            ));
        }

        if state.initial_brief_delivered {
            let mut delta_parts: Vec<String> = Vec::new();
            if let Some(delta) = runtime.render_mid_session_delta_brief(
                &state.surfaced_entry_fps,
                &state.surfaced_task_fps,
                &state.surfaced_drifted_ids,
            ) {
                delta_parts.push(delta);
            }
            let (e_fps, t_fps, d_ids) = runtime.snapshot_brief_state();
            state.surfaced_entry_fps = e_fps;
            state.surfaced_task_fps = t_fps;
            merge_drifted_snapshot(&mut state.surfaced_drifted_ids, d_ids);
            state.last_brief_digest = Some(current_fp);
            return Ok(finalize_turn_delivery(
                runtime,
                state,
                &mut skill_state,
                target,
                session_id,
                default_event_label,
                delta_parts,
                true,
                &pending_turn_nudges,
                true,
                compaction_persist_failed,
                ack_brief_epoch,
            ));
        }
    }

    let query_str = prompt.as_deref().unwrap_or("");
    if !query_str.trim().is_empty() {
        state.prompt_l2_scouted = true;
    }
    let mut remote_brief_served = false;
    let mut brief = if runtime.config.backend.mode == fc_core::BackendMode::Remote {
        if !runtime.config.backend.url_trusted {
            let mut local_brief =
                runtime.run_kb_brief(query_str, &[], 1_200, show_onboarding, true)?;
            local_brief.push_str(
                "\n\n[fc_security] Ignored untrusted repository `backend.url` in hook; configure `[mounts]` in `~/.agents/fireclick/config.toml` or run `fireclick config trust-remote` to authorize remote sync.\n",
            );
            local_brief
        } else if let Some(ref raw_url) = runtime.config.backend.url {
            use crate::backend::{ExecutionContext, RemoteSpaceAdapter, SpaceAdapter};
            use crate::ops::SkillOp;
            let remote_attempt = RemoteSpaceAdapter::new(
                runtime.home.clone(),
                raw_url,
                runtime.config.layers.clone(),
                runtime.docs_is_active(),
                std::time::Duration::from_millis(1_200),
            )
            .and_then(|mut rb| {
                rb.execute(
                    &ExecutionContext::agent(),
                    SkillOp::KbBrief {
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
                )
            });
            if let Ok(out) = remote_attempt
                && let Some(rb_text) = extract_remote_kb_brief(&out)
            {
                let delivered = apply_remote_brief_delta(
                    state,
                    rb_text,
                    is_session_start,
                    needs_full_compaction_refresh,
                );
                let Some(delivered_text) = delivered else {
                    return Ok(finalize_turn_delivery(
                        runtime,
                        state,
                        &mut skill_state,
                        target,
                        session_id,
                        default_event_label,
                        Vec::new(),
                        true,
                        &pending_turn_nudges,
                        true,
                        compaction_persist_failed,
                        ack_brief_epoch,
                    ));
                };
                remote_brief_served = true;
                delivered_text
            } else {
                format!(
                    "[fc_remote_warning] Remote backend ({raw_url}) unreachable within 1200ms hook budget; local fallback suppressed to avoid stale split-brain state."
                )
            }
        } else {
            runtime.run_kb_brief(query_str, &[], 1_200, show_onboarding, true)?
        }
    } else if is_subagent_start {
        let sub_type = payload
            .get("agent_type")
            .or_else(|| payload.get("subagent_type"))
            .or_else(|| payload.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let (sub_role, sub_lens) = if sub_type.contains("security") {
            ("critic", Some("security"))
        } else if sub_type.contains("skeptic") {
            ("critic", Some("skeptic"))
        } else if sub_type.contains("verifier") || sub_type.contains("critic") {
            ("critic", Some("verifier"))
        } else {
            ("worker", None)
        };
        let sub_task_id = payload
            .get("task_id")
            .or_else(|| payload.get("taskId"))
            .and_then(Value::as_str);
        runtime.run_kb_brief_with_role(
            query_str,
            &[],
            800,
            false,
            true,
            Some(sub_role),
            sub_task_id,
            sub_lens,
        )?
    } else {
        runtime.run_kb_brief(query_str, &[], 1_200, show_onboarding, true)?
    };

    if delta_l0_enabled() && !is_trusted_remote {
        let (e_fps, t_fps, d_ids) = runtime.snapshot_brief_state();
        state.surfaced_entry_fps = e_fps;
        state.surfaced_task_fps = t_fps;
        merge_drifted_snapshot(&mut state.surfaced_drifted_ids, d_ids);
        if let Ok(active_entries) = runtime.store.list_active_entries() {
            record_full_brief_surfaced_entries(
                &brief,
                &active_entries,
                &mut state.brief_update_surfaced_fps,
            );
        }
        state.initial_brief_delivered = true;
        state.last_brief_digest = Some(runtime.compute_state_fingerprint());
    }

    if let Some(capsule) = resume_capsule {
        brief = format!("{capsule}\n\n{brief}");
    }

    if let Some(peers_block) = get_active_peers_block(runtime) {
        brief.push_str("\n\n");
        brief.push_str(&peers_block);
    }

    if let Some(roots) = multi_workspace_roots
        && roots.len() > 1
    {
        let root_list = roots
            .iter()
            .map(|r| r.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let notice = format!(
            "[fc_multi_workspace] Multiple workspaces attached ([{root_list}]). Brief below is scoped to `{}`; always pass explicit `cwd` on fireclick MCP calls so memories and tasks stay strictly isolated per repo.\n\n",
            runtime.config.workspace.workspace_root.display()
        );
        brief = format!("{notice}{brief}");
    }

    let final_ack_brief_epoch = if is_trusted_remote && !remote_brief_served {
        None
    } else {
        ack_brief_epoch
    };
    Ok(finalize_turn_delivery(
        runtime,
        state,
        &mut skill_state,
        target,
        session_id,
        default_event_label,
        vec![brief],
        true,
        &pending_turn_nudges,
        false,
        compaction_persist_failed,
        final_ack_brief_epoch,
    ))
}

fn classify_hook_event(payload: &Value) -> (HookEventKind, String) {
    let raw = payload
        .get("hook_event_name")
        .and_then(Value::as_str)
        .or_else(|| payload.get("hookEventName").and_then(Value::as_str))
        .or_else(|| payload.get("type").and_then(Value::as_str))
        .map(ToString::to_string)
        .or_else(|| env::var("GROK_HOOK_EVENT").ok())
        .unwrap_or_default();

    let kind = match raw.trim() {
        "SessionStart" | "session_start" | "SubagentStart" | "subagent_start" => {
            HookEventKind::SessionStart
        }
        "UserPromptSubmit" | "user_prompt_submit" | "PreInvocation" | "pre_invocation"
        | "before_agent_start" => HookEventKind::TurnStart,
        "PreToolUse" | "pre_tool_use" | "tool_call" => HookEventKind::PreToolUse,
        "PostToolUse" | "post_tool_use" | "tool_result" | "PostInvocation" => {
            HookEventKind::PostToolUse
        }
        "Stop" | "stop" | "agent_end" | "session_shutdown" => HookEventKind::Stop,
        _ => HookEventKind::Unknown,
    };

    (kind, raw)
}

fn is_compaction_or_resume_event(payload: &Value, raw_event_name: &str) -> bool {
    if raw_event_name.to_ascii_lowercase().contains("compact") {
        return true;
    }
    for key in ["source", "trigger", "reason"] {
        if let Some(val) = payload.get(key).and_then(Value::as_str) {
            let norm = val.trim().to_ascii_lowercase();
            if matches!(
                norm.as_str(),
                "compact" | "compaction" | "resume" | "clear" | "post_compact"
            ) {
                return true;
            }
        }
    }
    if let Some(prompt) = payload
        .get("prompt")
        .or_else(|| payload.get("user_prompt"))
        .or_else(|| payload.get("lastUserInput"))
        .or_else(|| payload.get("last_user_input"))
        .and_then(Value::as_str)
    {
        let low = prompt.to_ascii_lowercase();
        if low.contains("# resuming from a compaction")
            || low.contains("<context_summary>")
            || low.contains("after context compaction")
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
