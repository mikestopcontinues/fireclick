use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use fc_ai::{evaluate_diff_guardrails, should_extract_turn};
use fc_core::{
    AnchorKind, Entry, EntryKind, Layer, Link, LinkRelation, LlmMode, NewSession, RuleEffect,
    TargetKind, TurnInput, glob_matches, normalize_rel_path, parse_transcript_jsonl, sanitize_slug,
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

const GROK_ADDITIONAL_CONTEXT_CAP: usize = 9_500;
const STOP_EXCERPT_MAX_CHARS: usize = 12_000;
const HOOK_STATE_PRUNE_AGE_SECS: u64 = 7 * 24 * 60 * 60;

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
            "pi" => Some(Self::Pi),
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SessionHookState {
    #[serde(default)]
    onboarding_shown: bool,
    #[serde(default)]
    staged_grok_brief: Option<String>,
    #[serde(default)]
    staged_antigravity_updates: Vec<String>,
    #[serde(default)]
    surfaced_files: BTreeSet<String>,
    #[serde(default)]
    last_prompt: Option<String>,
    #[serde(default)]
    last_brief_digest: Option<String>,
    #[serde(default)]
    surfaced_risk_lenses: BTreeSet<String>,
    #[serde(default)]
    edited_files: BTreeSet<String>,
    #[serde(default)]
    prompt_l2_scouted: bool,
    #[serde(default)]
    stop_drain_reminded: bool,
    #[serde(default)]
    validation_gate_nudges: u8,
    #[serde(default)]
    known_task_ids: BTreeSet<String>,
    #[serde(default)]
    active_streams: BTreeSet<String>,
    #[serde(default)]
    initial_brief_delivered: bool,
    #[serde(default)]
    surfaced_entry_fps: BTreeMap<String, String>,
    #[serde(default)]
    surfaced_task_fps: BTreeMap<String, String>,
    #[serde(default)]
    surfaced_drifted_ids: BTreeSet<String>,
    #[serde(default)]
    surfaced_claim_overlaps: BTreeSet<String>,
}

fn prune_stale_hook_states(store_dir: &Path, active_session_id: &str) {
    let active_slug = sanitize_slug(active_session_id);
    let active_hook = format!("hook-state-{active_slug}.json");
    let active_shown = format!("shown-digests-{active_slug}.json");
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(HOOK_STATE_PRUNE_AGE_SECS))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let Ok(entries) = fs::read_dir(store_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_s) = name.to_str() else {
            continue;
        };
        if name_s == active_hook || name_s == active_shown {
            continue;
        }
        let is_ephemeral_state = (name_s.starts_with("hook-state-")
            || name_s.starts_with("shown-digests-"))
            && Path::new(name_s)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if !is_ephemeral_state {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && let Ok(mtime) = meta.modified()
            && mtime < cutoff
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn is_ephemeral_subagent_stop(payload: &Value) -> bool {
    for key in [
        "parent_session_id",
        "parentSessionId",
        "parentConversationId",
        "parent_conversation_id",
        "agent_type",
        "subagent_type",
    ] {
        if payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }
    env::var("FIRECLICK_ROLE")
        .is_ok_and(|r| matches!(r.trim().to_ascii_lowercase().as_str(), "worker" | "critic"))
}

impl SessionHookState {
    fn path(store_dir: &Path, session_id: &str) -> PathBuf {
        let slug = sanitize_slug(session_id);
        store_dir.join(format!("hook-state-{slug}.json"))
    }

    fn load(store_dir: &Path, session_id: &str) -> Self {
        let p = Self::path(store_dir, session_id);
        fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self, store_dir: &Path, session_id: &str) {
        let _ = fs::create_dir_all(store_dir);
        let p = Self::path(store_dir, session_id);
        if let Ok(serialized) = serde_json::to_string(self) {
            let tmp = store_dir.join(format!(
                ".hook-state-{}.tmp.{}",
                sanitize_slug(session_id),
                std::process::id()
            ));
            if fs::write(&tmp, serialized).is_ok() {
                let _ = fs::rename(&tmp, p);
            }
        }
    }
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

    let (event_kind, _) = classify_hook_event(&payload);
    let workspace_paths = extract_hook_workspace_paths(&payload);
    let session_id = extract_session_id(&payload);

    // Multi-workspace routing: when a harness attaches >=2 workspace roots (e.g. Antigravity
    // multi-folder project), route tool hooks by touched file path, annotate Turn/Session briefs
    // with all active roots, and never dump ambiguous cross-repo Stop extractions into root[0].
    if explicit_cwd.is_none() && workspace_paths.len() > 1 {
        return handle_multi_workspace_hook(
            target,
            event_kind,
            &session_id,
            &payload,
            &workspace_paths,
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

    let Ok(mut runtime) = AppRuntime::open(&cwd) else {
        return Ok(neutral_allow_output(target, HookEventKind::Unknown));
    };
    if is_plugin_install_dir(&runtime.config.workspace) {
        return Ok(neutral_allow_output(target, event_kind));
    }

    handle_hook_with_runtime_opts(&mut runtime, target, &payload, None, false)
}

fn handle_multi_workspace_hook(
    target: HookTarget,
    event_kind: HookEventKind,
    session_id: &str,
    payload: &Value,
    workspace_paths: &[PathBuf],
) -> Result<Option<String>, CliError> {
    match event_kind {
        HookEventKind::PreToolUse | HookEventKind::PostToolUse => {
            let target_root = match infer_workspace_from_tool_payload(payload, workspace_paths) {
                MultiRootMatch::Unique(root) => Some(root),
                MultiRootMatch::Ambiguous => {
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
                return Ok(neutral_allow_output(target, event_kind));
            };
            let Ok(mut runtime) = AppRuntime::open(&root) else {
                return Ok(neutral_allow_output(target, event_kind));
            };
            if is_plugin_install_dir(&runtime.config.workspace) {
                return Ok(neutral_allow_output(target, event_kind));
            }
            handle_hook_with_runtime_opts(
                &mut runtime,
                target,
                payload,
                Some(workspace_paths),
                false,
            )
        }
        HookEventKind::SessionStart | HookEventKind::TurnStart => {
            let chosen = pick_turn_workspace_root(payload, workspace_paths, session_id);
            let Ok(mut runtime) = AppRuntime::open(&chosen) else {
                return Ok(neutral_allow_output(target, event_kind));
            };
            if is_plugin_install_dir(&runtime.config.workspace) {
                return Ok(neutral_allow_output(target, event_kind));
            }
            handle_hook_with_runtime_opts(
                &mut runtime,
                target,
                payload,
                Some(workspace_paths),
                false,
            )
        }
        HookEventKind::Stop => {
            let (edited, touched) =
                inspect_multi_workspace_session_activity(workspace_paths, session_id);
            if edited.len() == 1 {
                if let Ok(mut runtime) = AppRuntime::open(&edited[0])
                    && !is_plugin_install_dir(&runtime.config.workspace)
                {
                    return handle_hook_with_runtime_opts(
                        &mut runtime,
                        target,
                        payload,
                        Some(workspace_paths),
                        false,
                    );
                }
                return Ok(neutral_allow_output(target, event_kind));
            }
            if edited.is_empty() && touched.len() == 1 {
                if let Ok(mut runtime) = AppRuntime::open(&touched[0])
                    && !is_plugin_install_dir(&runtime.config.workspace)
                {
                    return handle_hook_with_runtime_opts(
                        &mut runtime,
                        target,
                        payload,
                        Some(workspace_paths),
                        false,
                    );
                }
                return Ok(neutral_allow_output(target, event_kind));
            }
            // Cross-repo or untargeted multi-workspace session: archive L2 only for actually
            // touched roots and skip speculative L1 auto-extraction so memories from one repo
            // never contaminate another repo's store.
            let active_roots = if edited.is_empty() { touched } else { edited };
            for root in active_roots {
                if let Ok(mut runtime) = AppRuntime::open(&root)
                    && !is_plugin_install_dir(&runtime.config.workspace)
                {
                    let _ = handle_hook_with_runtime_opts(
                        &mut runtime,
                        target,
                        payload,
                        Some(workspace_paths),
                        true,
                    );
                }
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
    handle_hook_with_runtime_opts(runtime, target, payload, None, false)
}

fn handle_hook_with_runtime_opts(
    runtime: &mut AppRuntime,
    target: HookTarget,
    payload: &Value,
    multi_workspace_roots: Option<&[PathBuf]>,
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
    if !has_knowledge && !has_tasks && !has_workflow {
        return Ok(neutral_allow_output(target, event_kind));
    }

    let session_id = extract_session_id(payload);
    let mut state = SessionHookState::load(&runtime.config.workspace.store_dir, &session_id);

    match event_kind {
        HookEventKind::SessionStart => handle_turn_or_session_start(
            runtime,
            &mut state,
            target,
            &session_id,
            payload,
            true,
            &raw_event_name,
            multi_workspace_roots,
        ),
        HookEventKind::TurnStart => handle_turn_or_session_start(
            runtime,
            &mut state,
            target,
            &session_id,
            payload,
            false,
            &raw_event_name,
            multi_workspace_roots,
        ),
        HookEventKind::PreToolUse => {
            handle_pre_tool_use(runtime, &mut state, target, &session_id, payload)
        }
        HookEventKind::PostToolUse => {
            handle_post_tool_use(runtime, &mut state, target, &session_id, payload)
        }
        HookEventKind::Stop => Ok(handle_stop(
            runtime,
            &mut state,
            target,
            &session_id,
            payload,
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
    if !runtime.config.layers.contains(&Layer::Knowledge)
        && !runtime.config.layers.contains(&Layer::Tasks)
    {
        return Ok(neutral_allow_output(
            target,
            if is_session_start {
                HookEventKind::SessionStart
            } else {
                HookEventKind::TurnStart
            },
        ));
    }

    let prompt = extract_prompt_text(payload);
    if let Some(ref p_text) = prompt
        && !p_text.trim().is_empty()
    {
        let same_as_last = state.last_prompt.as_deref() == Some(p_text.as_str());
        if !same_as_last {
            let _ = runtime.store.record_prompt(Some(session_id), p_text);
            state.last_prompt = Some(p_text.clone());
        }
    }
    if crate::runtime::exp_p5_streams_intake_enabled()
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
        state.save(&runtime.config.workspace.store_dir, session_id);
        return Ok(None);
    }

    // On Antigravity, PreInvocation fires before every model step in a multi-step turn; only emit full brief on
    // SessionStart or invocationNum <= 1 (or when staged mid-session updates exist).
    if target == HookTarget::Antigravity && !is_session_start {
        let inv_num = payload
            .get("invocationNum")
            .or_else(|| payload.get("invocation_num"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if inv_num > 1 {
            if state.staged_antigravity_updates.is_empty() {
                return Ok(Some("{}".to_string()));
            }
            let drained = std::mem::take(&mut state.staged_antigravity_updates).join("\n\n");
            state.save(&runtime.config.workspace.store_dir, session_id);
            return Ok(Some(format_antigravity_inject(&drained)));
        }
    }

    let prompt_asks_for_config = prompt.as_deref().is_some_and(|p| {
        let lower = p.to_ascii_lowercase();
        lower.contains("fireclick") || lower.contains("configure") || lower.contains("onboard")
    });

    let zero_ceremony_diet =
        exp_subtractive_diet_enabled() || crate::runtime::exp_p5_tier0_topology_enabled();

    let is_compaction_or_resume = is_compaction_or_resume_event(payload, raw_event_name);
    let capsule_mode = crate::runtime::exp_w11_compact_capsule_mode();
    let resume_capsule = if capsule_mode != crate::runtime::CompactCapsuleMode::Off
        && (is_compaction_or_resume
            || (is_session_start && runtime.workspace_has_dirty_git_files()))
    {
        runtime.render_post_compaction_resume_capsule(
            capsule_mode == crate::runtime::CompactCapsuleMode::Symbol,
        )
    } else {
        None
    };

    if !is_session_start
        && prompt.as_deref().is_some_and(|p| !p.trim().is_empty())
        && crate::runtime::exp_w12_stop_decision_capture_enabled()
    {
        close_session_auto_captured_needs_you(runtime, session_id);
    }

    if crate::runtime::exp_w12_correction_gate_enabled()
        && let Some(ref p_text) = prompt
    {
        capture_explicit_user_corrections(runtime, p_text);
    }

    let mut cached_active_peers_block: Option<Option<String>> = None;
    let mut get_active_peers_block = |rt: &AppRuntime| -> Option<String> {
        if !crate::runtime::exp_w11_peer_presence_enabled() {
            return None;
        }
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
        && !runtime.has_nonempty_brief_signal()
        && get_active_peers_block(runtime).is_none()
    {
        state.save(&runtime.config.workspace.store_dir, session_id);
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
        prune_stale_hook_states(&runtime.config.workspace.store_dir, session_id);
    }

    if is_compaction_or_resume
        && (decision_dag_and_roles_default_enabled() || knowledge_v2_default_enabled())
    {
        state.last_brief_digest = None;
        state.initial_brief_delivered = false;
        state.surfaced_entry_fps.clear();
        state.surfaced_task_fps.clear();
        state.surfaced_drifted_ids.clear();
        state.surfaced_claim_overlaps.clear();
        state.surfaced_files.clear();
        state.prompt_l2_scouted = false;
        let shown_path = runtime
            .config
            .workspace
            .store_dir
            .join(format!("shown-digests-{}.json", sanitize_slug(session_id)));
        let _ = fs::remove_file(shown_path);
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
        && !is_compaction_or_resume
    {
        if runtime.config.workspace.is_git_repo {
            let drifted = runtime
                .store
                .mark_drifted_anchors_fast(&runtime.config.workspace.workspace_root)
                .unwrap_or_default();
            let newly_stale = runtime.store.materialize_stale_tasks().unwrap_or_default();
            if !drifted.is_empty() || !newly_stale.is_empty() {
                let _ = runtime.sync_jsonl_after_write();
            }
        }
        let current_fp = runtime.compute_state_fingerprint();
        let staged_updates = if target == HookTarget::Antigravity {
            std::mem::take(&mut state.staged_antigravity_updates)
        } else {
            Vec::new()
        };
        if state.last_brief_digest.as_deref() == Some(current_fp.as_str()) {
            if !staged_updates.is_empty() {
                state.save(&runtime.config.workspace.store_dir, session_id);
                return Ok(Some(format_antigravity_inject(
                    &staged_updates.join("\n\n"),
                )));
            }
            if needs_first_prompt_l2_scout {
                state.prompt_l2_scouted = true;
                state.save(&runtime.config.workspace.store_dir, session_id);
                let sess_ctx = runtime.session_query_context(None, Some(session_id.to_string()));
                let q_str = prompt.as_deref().unwrap_or("");
                if let Some(scout_delta) =
                    runtime.render_l2_cold_start_scout_block(q_str, &sess_ctx)
                {
                    let event_label = if raw_event_name.is_empty() {
                        "UserPromptSubmit"
                    } else {
                        raw_event_name
                    };
                    return Ok(format_context_output(
                        target,
                        event_label,
                        scout_delta.trim(),
                    ));
                }
            }
            state.save(&runtime.config.workspace.store_dir, session_id);
            return Ok(neutral_allow_output(target, HookEventKind::TurnStart));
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
            if !staged_updates.is_empty() {
                delta_parts.extend(staged_updates);
            }
            let (e_fps, t_fps, d_ids) = runtime.snapshot_brief_state();
            state.surfaced_entry_fps = e_fps;
            state.surfaced_task_fps = t_fps;
            state.surfaced_drifted_ids = d_ids;
            state.last_brief_digest = Some(current_fp);
            state.save(&runtime.config.workspace.store_dir, session_id);
            if delta_parts.is_empty() {
                return Ok(neutral_allow_output(target, HookEventKind::TurnStart));
            }
            let combined = delta_parts.join("\n\n");
            let event_label = if raw_event_name.is_empty() {
                "UserPromptSubmit"
            } else {
                raw_event_name
            };
            return Ok(format_context_output(target, event_label, combined.trim()));
        }

        if !staged_updates.is_empty() {
            state.staged_antigravity_updates = staged_updates;
        }
    }

    let query_str = prompt.as_deref().unwrap_or("");
    if !query_str.trim().is_empty() {
        state.prompt_l2_scouted = true;
    }
    let is_subagent_start = matches!(raw_event_name.trim(), "SubagentStart" | "subagent_start");
    let mut brief = if runtime.config.backend.mode == fc_core::BackendMode::Remote {
        if !runtime.config.backend.url_trusted {
            let mut local_brief =
                runtime.run_kb_brief(query_str, &[], 1_200, show_onboarding, true)?;
            local_brief.push_str(
                "\n\n[fc_security] Ignored untrusted repository `backend.url` in hook; run `fireclick config trust-remote` to authorize remote memory sync.\n",
            );
            local_brief
        } else if let Some(ref raw_url) = runtime.config.backend.url {
            use crate::backend::{ExecutionContext, RemoteMcpBackend, SkillBackend};
            use crate::ops::SkillOp;
            let remote_attempt = RemoteMcpBackend::new(
                runtime.home.clone(),
                raw_url,
                runtime.config.layers.clone(),
                runtime.vault_is_active(),
                std::time::Duration::from_millis(450),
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
                    },
                )
            });
            if let Ok(out) = remote_attempt {
                let rb_text = out.as_json()["brief"].as_str().unwrap_or("").to_string();
                let rb_fp = format!("remote:{}", fc_core::short_sha256_hex(&rb_text));
                if delta_l0_enabled()
                    && !is_session_start
                    && !is_compaction_or_resume
                    && state.staged_antigravity_updates.is_empty()
                    && state.last_brief_digest.as_deref() == Some(rb_fp.as_str())
                {
                    state.save(&runtime.config.workspace.store_dir, session_id);
                    return Ok(neutral_allow_output(target, HookEventKind::TurnStart));
                }
                state.last_brief_digest = Some(rb_fp);
                rb_text
            } else {
                let mut fallback =
                    runtime.run_kb_brief(query_str, &[], 1_200, show_onboarding, true)?;
                fallback.push_str(
                    "\n\n[fc_remote_warning] Remote backend unreachable within 450ms hook budget; served local brief.\n",
                );
                fallback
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

    if delta_l0_enabled() {
        let (e_fps, t_fps, d_ids) = runtime.snapshot_brief_state();
        state.surfaced_entry_fps = e_fps;
        state.surfaced_task_fps = t_fps;
        state.surfaced_drifted_ids = d_ids;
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

    if target == HookTarget::Antigravity && !state.staged_antigravity_updates.is_empty() {
        let updates = std::mem::take(&mut state.staged_antigravity_updates).join("\n\n");
        brief.push_str("\n\n");
        brief.push_str(&updates);
    }

    if target == HookTarget::Grok {
        state.staged_grok_brief = Some(truncate_chars_safe(&brief, GROK_ADDITIONAL_CONTEXT_CAP));
        state.save(&runtime.config.workspace.store_dir, session_id);
        return Ok(None);
    }

    state.save(&runtime.config.workspace.store_dir, session_id);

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

fn handle_pre_tool_use(
    runtime: &mut AppRuntime,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
) -> Result<Option<String>, CliError> {
    let tool_name = extract_tool_name(payload);
    let tool_args = extract_tool_args(payload);
    let target_paths = extract_workspace_rel_paths(
        &runtime.config.workspace.workspace_root,
        extract_hook_cwd(payload).as_deref(),
        tool_args,
    );
    let mutating = is_mutating_file_tool(&tool_name, tool_args);

    // 0. Protect `.fireclick/config*.toml` from direct agent file-tool tampering when enforcement is active.
    if mutating && runtime.config.guardrails.enforce_blocks {
        for rel_path in &target_paths {
            if matches!(
                rel_path.as_str(),
                ".fireclick/config.toml" | ".fireclick/config.local.toml"
            ) {
                let reason = format!(
                    "[fc_guardrail] Blocked direct agent edit to protected configuration file `{rel_path}`: repository configuration and guardrails must be updated by the user or `fireclick config`."
                );
                return Ok(Some(format_deny_output(target, &reason)));
            }
        }
    }

    // 1. Evaluate `RuleEffect::Block` and `RuleEffect::Verify` guardrails on mutating file edits.
    if mutating && runtime.config.layers.contains(&Layer::Knowledge) && !target_paths.is_empty() {
        let mut guardrail_entries = runtime.store.list_active_guardrail_rules()?;
        if runtime.config.memory.enforce_global_guardrails
            && let Some(user_store) = runtime.open_user_store_read_only()
            && let Ok(global_rules) = user_store.list_active_guardrail_rules()
            && !global_rules.is_empty()
        {
            // Security monotonicity: only human-authorized local entries may shadow a global block/verify guardrail.
            let human_local_rules: Vec<Entry> = guardrail_entries
                .iter()
                .filter(|e| {
                    matches!(
                        e.authority,
                        fc_core::Authority::HumanDecided | fc_core::Authority::HumanStated
                    )
                })
                .cloned()
                .collect();
            for rule in global_rules {
                if !fc_core::is_global_entry_shadowed_by_local(&rule, &human_local_rules) {
                    guardrail_entries.push(rule);
                }
            }
        }

        for rel_path in &target_paths {
            // 1a. Deterministic `RuleEffect::Block` path rules.
            let block_rules: Vec<&Entry> = guardrail_entries
                .iter()
                .filter(|e| e.rule_effect == RuleEffect::Block && rule_matches_path(e, rel_path))
                .collect();

            if let Some(rule) = block_rules.first()
                && runtime.config.guardrails.enforce_blocks
            {
                let scope_note = if rule.scope.kind == fc_core::ScopeKind::User {
                    " [global user guardrail]"
                } else {
                    ""
                };
                let reason = format!(
                    "[fc_guardrail] Blocked edit to `{rel_path}` by rule `{}` ({}){scope_note}: {}",
                    rule.id, rule.title, rule.body
                );
                return Ok(Some(format_deny_output(target, &reason)));
            }

            // 1b. Semantic `RuleEffect::Verify` rules via System-1 DecisionEngine.
            let verify_rules: Vec<Entry> = guardrail_entries
                .iter()
                .filter(|e| {
                    e.rule_effect == RuleEffect::Verify && rule_applies_or_global(e, rel_path)
                })
                .cloned()
                .collect();

            if !verify_rules.is_empty() {
                let proposed_text = extract_proposed_edit_content(
                    &runtime.config.workspace.workspace_root,
                    rel_path,
                    tool_args,
                );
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
                        &verify_rules,
                        threshold,
                    ) && let Some((viol_id, prob)) = violations.first()
                        && runtime.config.guardrails.enforce_blocks
                    {
                        let title = verify_rules
                            .iter()
                            .find(|r| &r.id == viol_id)
                            .map_or(viol_id.as_str(), |r| r.title.as_str());
                        let body = verify_rules
                            .iter()
                            .find(|r| &r.id == viol_id)
                            .map_or("", |r| r.body.as_str());
                        let reason = format!(
                            "[fc_guardrail] Semantic guardrail `{viol_id}` ({title}, p={prob:.2}) blocked edit to `{rel_path}`: {body} (To resolve: align the edit with this invariant, or if the rule is outdated/drifted or superseded by the live user, call `fc_kb_supersede`; never search outside the workspace.)"
                        );
                        return Ok(Some(format_deny_output(target, &reason)));
                    }
                }
            }
        }
    }

    // 2. Collect soft-claim overlap advisories (and enforce earlier-claim-leads SQLite subtree leases under W2).
    let mut advisories: Vec<String> = Vec::new();
    if crate::runtime::exp_w13_subagent_route_hook_enabled()
        && let Some(route_hint) =
            advise_subagent_model_route(runtime, &tool_name, tool_args, payload)
    {
        advisories.push(route_hint);
    }
    if target == HookTarget::Grok
        && let Some(staged) = state.staged_grok_brief.take()
    {
        advisories.push(staged);
    }

    if mutating && runtime.config.layers.contains(&Layer::Workflow) {
        let in_isolated_worktree = is_linked_git_worktree(&runtime.config.workspace.workspace_root);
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
            for rel_path in &target_paths {
                if rel_path.starts_with(".worktrees/") {
                    continue;
                }
                let lease_conflicts = runtime.store.check_lease_overlap(
                    current_owner.as_deref(),
                    Some(session_id),
                    rel_path,
                )?;
                if let Some(lc) = lease_conflicts.first() {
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
        for rel_path in &target_paths {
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
                advisories.push(format!(
                    "[fc_claim_overlap] `{}` is soft-claimed by in-progress task `{}` ({}) owned by `{}` (pattern `{}`). Coordinate before overwriting.",
                    c.file_path, c.task_id, c.task_title, c.owner, c.matched_pattern
                ));
            }
        }
    }

    if crate::runtime::exp_w11_peer_presence_enabled() {
        record_session_peer_heartbeat(runtime, target, session_id, &target_paths);
        if mutating
            && !target_paths.is_empty()
            && let Ok(peers) = runtime.store.list_active_peer_sessions(session_id, 1_800)
        {
            for peer in peers {
                for rp in &target_paths {
                    if peer.recent_paths.iter().any(|pp| pp == rp) {
                        advisories.push(format!(
                            "[fc_peer_presence] Live sibling session `{}` ({} on branch `{}`) recently touched `{}`. Inspect its worktree/branch before overwriting.",
                            peer.session_id, peer.harness, peer.branch, rp
                        ));
                    }
                }
            }
        }
    }

    if mutating {
        for rel_path in &target_paths {
            if !rel_path.is_empty() {
                state.edited_files.insert(rel_path.clone());
            }
        }
    }

    // 3. Explicit-path Git staging/commit guard (`exp_r1_consensus_enabled`): block whole-tree `git add -A`/`.`
    //    or `git commit -a` when foreign uncommitted paths exist outside this session's edited write-set.
    if exp_r1_consensus_enabled()
        && runtime.config.workspace.is_git_repo
        && runtime.config.guardrails.enforce_blocks
        && let Some(shell_cmd) = extract_shell_command_if_shell_tool(&tool_name, tool_args)
        && is_whole_tree_git_stage_or_commit(&shell_cmd)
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

    if advisories.is_empty() {
        state.save(&runtime.config.workspace.store_dir, session_id);
        return Ok(neutral_allow_output(target, HookEventKind::PreToolUse));
    }

    let joined = advisories.join("\n\n");
    if target == HookTarget::Antigravity {
        state.staged_antigravity_updates.push(joined);
        state.save(&runtime.config.workspace.store_dir, session_id);
        return Ok(Some("{\"decision\":\"allow\"}".to_string()));
    }

    state.save(&runtime.config.workspace.store_dir, session_id);
    let capped = if target == HookTarget::Grok {
        truncate_chars_safe(&joined, GROK_ADDITIONAL_CONTEXT_CAP)
    } else {
        joined
    };
    Ok(Some(format_pre_tool_advisory_output(target, &capped)))
}

fn handle_post_tool_use(
    runtime: &mut AppRuntime,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
) -> Result<Option<String>, CliError> {
    let tool_name = extract_tool_name(payload);
    let tool_args = extract_tool_args(payload);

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

    if !runtime.config.layers.contains(&Layer::Knowledge) {
        if live_intake_notices.is_empty() {
            state.save(&runtime.config.workspace.store_dir, session_id);
            return Ok(neutral_allow_output(target, HookEventKind::PostToolUse));
        }
        let combined = live_intake_notices.join("\n\n");
        state.save(&runtime.config.workspace.store_dir, session_id);
        return Ok(format_context_output(target, "PostToolUse", &combined));
    }

    let target_paths = extract_workspace_rel_paths(
        &runtime.config.workspace.workspace_root,
        extract_hook_cwd(payload).as_deref(),
        tool_args,
    );

    let mut notices: Vec<String> = live_intake_notices;

    // 2. Check symbol & file anchor drift (and W2 risk-selected single review lens) after mutating tools.
    if is_mutating_file_tool(&tool_name, tool_args) {
        for rel_path in &target_paths {
            let norm = normalize_rel_path(rel_path);
            if !norm.is_empty() {
                state.edited_files.insert(norm);
            }
        }
        if runtime.config.workspace.is_git_repo {
            let drifted = runtime.store.mark_drifted_anchors_for_paths(
                &runtime.config.workspace.workspace_root,
                &target_paths,
            )?;
            let _ = runtime.store.materialize_stale_tasks();
            if !drifted.is_empty() {
                let _ = runtime.sync_jsonl_after_write();
            }
            for rep in drifted {
                let norm_anchor = normalize_rel_path(&rep.anchor.path);
                if target_paths.is_empty() || target_paths.iter().any(|tp| tp == &norm_anchor) {
                    notices.push(format!(
                        "[fc_anchor_drift] Entry `{}` drifted at `{}`. Verify and refresh or supersede before relying on it.",
                        rep.entry_id,
                        rep.anchor.display_spec()
                    ));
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
                    fs::read_to_string(runtime.config.workspace.workspace_root.join(rel)).ok()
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
                !e.always_include
                    && !e.anchors.iter().any(|a| a.drifted)
                    && newly_touched.iter().any(|tp| rule_matches_path(e, tp))
            })
            .collect();

        if !scoped.is_empty() {
            let mut sec = format!(
                "# Knowledge Brief Update (touched: {})\n",
                newly_touched.join(", ")
            );
            for e in scoped.iter().take(8) {
                sec.push_str(&format!(
                    "- [{}:{}] ({}) {}\n  {}\n",
                    e.kind.as_str(),
                    e.id,
                    e.authority.as_str(),
                    e.title,
                    e.body
                ));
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
                                "[fc_l2_episode] Prior unresolved failure on `{}` (@ {}#t{}): {} (read `fc_sessions_read` before repeating).",
                                newly_touched.join(", "),
                                ep.session_id,
                                ep.turn_index,
                                ep.summary
                            ));
                        break;
                    }
                }
            }
        }
    }

    if notices.is_empty() {
        state.save(&runtime.config.workspace.store_dir, session_id);
        return Ok(neutral_allow_output(target, HookEventKind::PostToolUse));
    }

    let combined = notices.join("\n\n");
    if target == HookTarget::Antigravity {
        state.staged_antigravity_updates.push(combined);
        state.save(&runtime.config.workspace.store_dir, session_id);
        return Ok(Some("{}".to_string()));
    }

    state.save(&runtime.config.workspace.store_dir, session_id);
    Ok(format_context_output(target, "PostToolUse", &combined))
}

fn handle_stop(
    runtime: &mut AppRuntime,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    skip_l1_extract: bool,
) -> Option<String> {
    let stop_active = payload
        .get("stop_hook_active")
        .or_else(|| payload.get("stopHookActive"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if stop_active {
        return neutral_allow_output(target, HookEventKind::Stop);
    }

    // Phase 15 bounded diff-SHA validation gate (`<= 2` nudges per session):
    // never fires on read-only turns (`edited_files.is_empty()`), Tier-0 trivial edits,
    // or ephemeral subagent/critic stops.
    if crate::runtime::exp_p15_validation_gate_enabled()
        && !state.edited_files.is_empty()
        && !is_ephemeral_subagent_stop(payload)
        && state.validation_gate_nudges < 2
        && runtime.config.workspace.is_git_repo
    {
        let fp = runtime.workspace_diff_fingerprint();
        if fp.tier == fc_core::ValidationTier::Tier1 {
            let passed = runtime
                .store
                .latest_validation_for_diff(&fp.diff_sha, None)
                .ok()
                .flatten()
                .is_some_and(|r| {
                    r.verdict == fc_core::ValidationVerdict::Pass
                        && r.critical_count == 0
                        && r.high_count == 0
                        && r.data_check_evidence.trim().len() >= 12
                        && r.systemic_root_cause.trim().len() >= 12
                });
            if !passed {
                state.validation_gate_nudges = state.validation_gate_nudges.saturating_add(1);
                state.save(&runtime.config.workspace.store_dir, session_id);
                let reason = format!(
                    "[fc_validation_gate] Current workspace diff `{}` crosses Tier-1 threshold ({} lines, {} non-test source file(s), high_risk={}) without a matching independent Validator PASS. Dispatch a fresh-context Validator (`fc_search({{ target:'kb', mode:'brief', role:'critic', lens:'code' }})`) to verify systemic bug-class prevention + live data/system health, fix any Critical/High issues (triaging Medium/Low), and record the PASS via `fc_batch({{ validation: {{ kind:'code', diff_sha:'{}', verdict:'pass', critical:0, high:0, validator_model:'...', systemic_root_cause:'...', data_check_evidence:'...' }} }})` before finishing (nudge {}/2).",
                    fp.diff_sha,
                    fp.changed_lines,
                    fp.changed_source_files.len(),
                    fp.touches_high_risk,
                    fp.diff_sha,
                    state.validation_gate_nudges,
                );
                return Some(
                    json!({
                        "decision": "block",
                        "reason": reason,
                    })
                    .to_string(),
                );
            }
        }
    }

    // One-shot scope-bound ready-task drain & unclosed-task reminder (`scope-bound-ready-drain`):
    // remind AT MOST ONCE per session ONLY for tasks owned by this session, overlapping files edited
    // in this session, or when the session prompt explicitly requested draining ready/backlog work —
    // never hijacking narrow unrelated edits or another peer session's `in_progress` task.
    if crate::runtime::exp_r3_consensus_enabled()
        && !state.stop_drain_reminded
        && !state.edited_files.is_empty()
        && runtime.config.layers.contains(&Layer::Tasks)
        && matches!(
            target,
            HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok
        )
        && crate::runtime::exp_p5_streams_intake_enabled()
    {
        runtime.refresh_external_intake();
    }
    if crate::runtime::exp_r3_consensus_enabled()
        && !state.stop_drain_reminded
        && !state.edited_files.is_empty()
        && runtime.config.layers.contains(&Layer::Tasks)
        && matches!(
            target,
            HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok
        )
        && let Ok((summary, _)) = runtime.frontier_status_json()
    {
        let caller_owner = env::var("FIRECLICK_OWNER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| session_id.to_string());
        let prompt_lower = state
            .last_prompt
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let prompt_requests_drain = [
            "ready task",
            "ready work",
            "all ready",
            "remaining task",
            "remaining ready",
            "drain",
            "backlog",
            "frontier",
        ]
        .iter()
        .any(|kw| prompt_lower.contains(kw));

        let task_overlaps_edits = |t: &fc_core::TaskRecord| -> bool {
            let text_hay = format!("{} {} {}", t.title, t.spec, t.done_when).to_ascii_lowercase();
            state.edited_files.iter().any(|ef| {
                let norm_ef = normalize_rel_path(ef);
                let base = norm_ef.rsplit('/').next().unwrap_or(norm_ef.as_str());
                let claim_hit = t.soft_claim_paths.iter().any(|cp| {
                    let ncp = normalize_rel_path(cp);
                    ncp == norm_ef || glob_matches(&ncp, &norm_ef) || glob_matches(&norm_ef, &ncp)
                });
                let link_hit = t.links.iter().any(|l| {
                    l.target_kind == TargetKind::File && {
                        let nlp = normalize_rel_path(&l.target_ref);
                        nlp == norm_ef
                            || glob_matches(&nlp, &norm_ef)
                            || glob_matches(&norm_ef, &nlp)
                    }
                });
                let text_hit = !norm_ef.is_empty()
                    && (text_hay.contains(&norm_ef.to_ascii_lowercase())
                        || (base.len() >= 5 && text_hay.contains(&base.to_ascii_lowercase())));
                claim_hit || link_hit || text_hit
            })
        };

        let mut inferred_streams: BTreeSet<String> = state.active_streams.clone();
        if crate::runtime::exp_p5_streams_intake_enabled() {
            if let Ok(env_st) = env::var("FIRECLICK_STREAM")
                && !env_st.trim().is_empty()
            {
                inferred_streams.insert(env_st.trim().to_string());
            }
            if let Ok(all_tasks) = runtime.store.list_all_tasks() {
                for t in &all_tasks {
                    if let Some(ref st) = t.stream
                        && !st.trim().is_empty()
                        && (task_overlaps_edits(t)
                            || (matches!(
                                t.status,
                                fc_core::TaskStatus::InProgress | fc_core::TaskStatus::Done
                            ) && t.owner.as_deref().is_some_and(|ow| {
                                let ow_t = ow.trim();
                                ow_t == "agent"
                                    || fc_core::same_owner_tree(ow_t, &caller_owner)
                                    || fc_core::same_owner_tree(ow_t, session_id)
                            })))
                    {
                        inferred_streams.insert(st.trim().to_string());
                    }
                }
            }
        }

        let is_owned_by_distinct_peer = |t: &fc_core::TaskRecord| -> bool {
            if !crate::runtime::exp_p5_streams_intake_enabled() {
                return false;
            }
            match t.owner.as_deref().map(str::trim) {
                None | Some("" | "agent") => false,
                Some(ow) => {
                    !fc_core::same_owner_tree(ow, &caller_owner)
                        && !fc_core::same_owner_tree(ow, session_id)
                        && !task_overlaps_edits(t)
                }
            }
        };

        let is_in_active_stream = |t: &fc_core::TaskRecord| -> bool {
            if !crate::runtime::exp_p5_streams_intake_enabled() || inferred_streams.is_empty() {
                return true;
            }
            match t.stream.as_deref().map(str::trim) {
                None | Some("") => true,
                Some(st) => inferred_streams.contains(st),
            }
        };

        let scoped_ready: Vec<&str> = summary
            .ready
            .iter()
            .filter(|t| {
                !is_owned_by_distinct_peer(t)
                    && is_in_active_stream(t)
                    && (prompt_requests_drain || task_overlaps_edits(t))
            })
            .map(|t| t.id.as_str())
            .take(5)
            .collect();

        let scoped_prog: Vec<&str> = summary
            .in_progress
            .iter()
            .filter(|t| {
                let owned_by_self = match t.owner.as_deref().map(str::trim) {
                    None | Some("") => false,
                    Some("agent") => prompt_requests_drain || task_overlaps_edits(t),
                    Some(ow) => {
                        fc_core::same_owner_tree(ow, &caller_owner)
                            || fc_core::same_owner_tree(ow, session_id)
                    }
                };
                let unowned_or_generic =
                    matches!(t.owner.as_deref().map(str::trim), None | Some("" | "agent"));
                owned_by_self
                    || (unowned_or_generic && (prompt_requests_drain || task_overlaps_edits(t)))
            })
            .map(|t| t.id.as_str())
            .take(5)
            .collect();

        if !scoped_ready.is_empty() || !scoped_prog.is_empty() {
            state.stop_drain_reminded = true;
            state.save(&runtime.config.workspace.store_dir, session_id);
            let edited_list: Vec<&str> = state
                .edited_files
                .iter()
                .map(String::as_str)
                .take(4)
                .collect();
            let reason = format!(
                "[fc_drain_check] You modified workspace files ([{}]) while authorized/overlapping tracked task(s) remain open (ready=[{}], in_progress=[{}]). Transition completed tasks to `done` (`fc_task_transition` `status='finish'`, `verified_by=...`) or `blocked` (`waiting_on=...`) before ending the turn.",
                edited_list.join(", "),
                scoped_ready.join(", "),
                scoped_prog.join(", ")
            );
            return Some(
                json!({
                    "decision": "block",
                    "reason": reason,
                })
                .to_string(),
            );
        }
    }

    if !runtime.config.layers.contains(&Layer::Knowledge) {
        return neutral_allow_output(target, HookEventKind::Stop);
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
        });

    let build_meta = || {
        let mut meta = NewSession::work(
            session_id.to_string(),
            runtime.config.workspace.project_id.clone(),
            target.harness_id(),
        );
        meta.title.clone_from(&sess_title);
        meta
    };

    // O(1) incremental byte-offset tail ingestion when a transcript file path is present.
    let transcript_path = payload
        .get("transcript_path")
        .or_else(|| payload.get("transcriptPath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .filter(|p| p.is_file());

    let mut ingested_delta: Option<(usize, usize, Vec<TurnInput>)> = None;
    let mut handled_by_transcript = false;

    if let Some(tp) = transcript_path
        && let Ok(res) = runtime
            .sessions
            .ingest_transcript_incremental(build_meta(), tp)
    {
        // Only fall back to inline payload messages if the transcript file was genuinely empty (0 turns ever).
        if !res.ingested_turns.is_empty() || res.cursor.turn_seq > 0 || res.bytes_read > 0 {
            handled_by_transcript = true;
            if !res.ingested_turns.is_empty() {
                ingested_delta = Some((res.from_turn, res.to_turn, res.ingested_turns));
            }
        }
    }

    if !handled_by_transcript {
        let inline_turns = collect_inline_stop_turns(payload, state.last_prompt.as_deref());
        if !inline_turns.is_empty() {
            let existing_count = runtime.sessions.session_turn_count(session_id).unwrap_or(0);
            let new_turns: &[TurnInput] = if inline_turns.len() > existing_count {
                &inline_turns[existing_count..]
            } else if existing_count == 0 {
                &inline_turns
            } else {
                &[]
            };
            if !new_turns.is_empty() {
                let from_turn = existing_count;
                let to_turn = existing_count + new_turns.len().saturating_sub(1);
                let _ = runtime.sessions.ingest_session(build_meta(), new_turns);
                ingested_delta = Some((from_turn, to_turn, new_turns.to_vec()));
            }
        }
    }

    prune_stale_hook_states(&runtime.config.workspace.store_dir, session_id);

    if let Some((from_turn, to_turn, new_turns)) = ingested_delta {
        let _ = runtime.store.remove_active_session(session_id);
        let should_push_remote = runtime.config.backend.mode == fc_core::BackendMode::Remote
            && runtime.config.backend.url_trusted
            && runtime.config.backend.url.is_some();

        // Never run speculative passive L1 extraction in ambient non-project dirs (`$HOME`, `/tmp`,
        // scratch dirs) or ephemeral subagent/worker stops, which otherwise accumulate noisy
        // `agent_inferred` observations. Explicit MCP/CLI `fc_kb_record` still works everywhere.
        let suppress_ambient_extract = (!runtime.config.workspace.is_git_repo
            && is_non_project_ambient_dir(&runtime.config.workspace.workspace_root))
            || is_ephemeral_subagent_stop(payload);

        // Trigger L1 passive extraction (and/or async remote L2 push) without blocking Stop (<5ms).
        if (!skip_l1_extract
            && !suppress_ambient_extract
            && runtime.config.llm.mode != LlmMode::Off)
            || should_push_remote
        {
            let excerpt = format_turns_excerpt(&new_turns, STOP_EXCERPT_MAX_CHARS);
            if !excerpt.trim().is_empty() || should_push_remote {
                let job = StopWorkerJob {
                    cwd: runtime.config.workspace.workspace_root.clone(),
                    session_id: session_id.to_string(),
                    from_turn,
                    to_turn,
                    transcript_excerpt: excerpt,
                    harness: Some(target.harness_id().to_string()),
                    title: sess_title,
                    remote_turns: if should_push_remote {
                        new_turns
                    } else {
                        Vec::new()
                    },
                };

                if (runtime.config.llm.mode == LlmMode::Sync
                    || env_flag_truthy("FIRECLICK_SYNC_STOP"))
                    && !should_push_remote
                {
                    let _ = execute_stop_job(runtime, &job);
                } else {
                    spawn_detached_stop_worker(&runtime.config.workspace.store_dir, &job);
                }
            }
        }
    }

    if !skip_l1_extract && knowledge_v2_default_enabled() {
        let prev_defer = runtime.defer_jsonl_sync;
        runtime.defer_jsonl_sync = true;
        let _ = runtime.consolidate_agent_entries();
        runtime.defer_jsonl_sync = prev_defer;
    }

    // Wave 12 deterministic Stop decision auto-capture (zero LLM cost): preserves full-context
    // `Needs you` items (and overnight held decisions) in SQLite so context survives compaction and restarts.
    if !skip_l1_extract && crate::runtime::exp_w12_stop_decision_capture_enabled() {
        let last_msg = payload
            .get("last_assistant_message")
            .or_else(|| payload.get("lastAssistantMessage"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !last_msg.trim().is_empty() {
            capture_needs_you_decisions_from_reply(
                runtime,
                session_id,
                last_msg,
                state.last_prompt.as_deref(),
            );
        }
    }

    neutral_allow_output(target, HookEventKind::Stop)
}

pub fn run_after_stop_worker_file(job_path: &Path) -> Result<(), CliError> {
    let raw = fs::read_to_string(job_path)?;
    let _ = fs::remove_file(job_path);
    let job: StopWorkerJob = serde_json::from_str(&raw)?;
    let mut runtime = AppRuntime::open(&job.cwd)?;
    // Passive background Stop extraction stores `agent_inferred` observations in local SQLite
    // without asynchronously dirtying tracked `.fireclick/entries.jsonl` in the working tree.
    runtime.defer_jsonl_sync = true;
    execute_stop_job(&mut runtime, &job)
}

pub fn execute_stop_job(runtime: &mut AppRuntime, job: &StopWorkerJob) -> Result<(), CliError> {
    if !job.remote_turns.is_empty()
        && runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && let Some(ref raw_url) = runtime.config.backend.url
    {
        use crate::backend::{ExecutionContext, RemoteMcpBackend, SkillBackend};
        use crate::ops::SkillOp;
        if let Ok(mut rb) = RemoteMcpBackend::new(
            runtime.home.clone(),
            raw_url,
            runtime.config.layers.clone(),
            runtime.vault_is_active(),
            std::time::Duration::from_secs(10),
        ) {
            let _ = rb.execute(
                &ExecutionContext::agent(),
                SkillOp::SessionsIngest {
                    session_id: job.session_id.clone(),
                    harness: job.harness.clone().unwrap_or_else(|| "cli".to_string()),
                    title: job.title.clone(),
                    turns: job.remote_turns.clone(),
                },
            );
        }
    }

    if runtime.config.llm.mode == LlmMode::Off {
        if knowledge_v2_default_enabled() {
            let _ = runtime.consolidate_agent_entries();
        }
        return Ok(());
    }

    // Consolidate near-duplicate agent entries without running `materialize_stale_tasks()` post-teardown
    // (which would falsely reopen `done` tasks after the session's own final `git commit`).
    if knowledge_v2_default_enabled() {
        let _ = runtime.consolidate_agent_entries();
    }

    let decision_engine = runtime.resolve_decision_engine(false);
    let (worth_extracting, _) = should_extract_turn(&*decision_engine, &job.transcript_excerpt)?;
    if !worth_extracting {
        return Ok(());
    }

    let Some(extractor) = runtime.resolve_session_extractor() else {
        return Ok(());
    };
    let proposed = extractor.extract(&job.transcript_excerpt)?;
    if proposed.is_empty() {
        return Ok(());
    }

    let evidence = Link {
        relation: LinkRelation::Evidence,
        target_kind: TargetKind::SessionTurn,
        target_ref: format!("{}:{}-{}", job.session_id, job.from_turn, job.to_turn),
    };
    let _ = runtime.record_proposed_entries(proposed, Some(&evidence))?;
    if knowledge_v2_default_enabled() {
        let _ = runtime.consolidate_agent_entries();
    }
    Ok(())
}

fn spawn_detached_stop_worker(store_dir: &Path, job: &StopWorkerJob) {
    let _ = fs::create_dir_all(store_dir);
    let job_path = store_dir.join(format!(
        "pending-stop-{}-{}-{}.json",
        sanitize_slug(&job.session_id),
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    let Ok(serialized) = serde_json::to_string(job) else {
        return;
    };
    if fs::write(&job_path, serialized).is_err() {
        return;
    }
    let Ok(exe) = env::current_exe() else {
        let _ = fs::remove_file(&job_path);
        return;
    };
    let spawned = Command::new(exe)
        .arg("worker")
        .arg("--after-stop")
        .arg(&job_path)
        .env("FIRECLICK_SUBPROCESS", "1")
        .env("FABRIKIT_KB_SUBPROCESS", "1")
        .env("FABRIKIT_PI_KB_SUBPROCESS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if spawned.is_err() {
        let _ = fs::remove_file(&job_path);
    }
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

fn is_linked_git_worktree(workspace_root: &Path) -> bool {
    workspace_root.join(".git").is_file()
}

fn extract_shell_command_if_shell_tool(tool_name: &str, tool_args: &Value) -> Option<String> {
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

fn is_whole_tree_git_stage_or_commit(shell_cmd: &str) -> bool {
    for seg in shell_cmd.split([';', '\n']) {
        for sub in seg.split("&&") {
            let toks: Vec<&str> = sub.split_whitespace().collect();
            let Some(git_pos) = toks.iter().position(|t| *t == "git") else {
                continue;
            };
            let rest = &toks[git_pos + 1..];
            // Skip `-C <dir>` if present
            let rest = if rest.len() >= 2 && rest[0] == "-C" {
                &rest[2..]
            } else {
                rest
            };
            if rest.is_empty() {
                continue;
            }
            if rest[0] == "add"
                && rest[1..]
                    .iter()
                    .any(|a| matches!(*a, "-A" | "--all" | "." | "./" | "-u" | "--update"))
            {
                return true;
            }
            if rest[0] == "commit"
                && rest[1..].iter().any(|a| {
                    *a == "-a"
                        || *a == "--all"
                        || (a.starts_with('-')
                            && !a.starts_with("--")
                            && a.chars().skip(1).any(|c| c == 'a'))
                })
            {
                return true;
            }
        }
    }
    false
}

fn find_foreign_dirty_git_paths(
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
enum MultiRootMatch {
    None,
    Unique(PathBuf),
    Ambiguous,
}

fn canonicalize_or_existing_ancestor_hook(path: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(path) {
        return c;
    }
    let mut suffix = Vec::new();
    let mut cursor = Some(path);
    while let Some(p) = cursor {
        if let Ok(c) = fs::canonicalize(p) {
            let mut out = c;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        if let Some(name) = p.file_name() {
            suffix.push(name.to_os_string());
        }
        cursor = p.parent();
    }
    path.to_path_buf()
}

fn is_inside_git_repo(dir: &Path) -> bool {
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    canon.ancestors().any(|anc| anc.join(".git").exists())
}

fn extract_hook_workspace_paths(payload: &Value) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_dir = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let pb = PathBuf::from(trimmed);
        if !pb.is_dir() || is_plugin_install_dir_path(&pb) {
            return;
        }
        let canon = fs::canonicalize(&pb).unwrap_or(pb);
        if !out.contains(&canon) {
            out.push(canon);
        }
    };

    if let Some(arr) = payload.get("workspacePaths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_dir(s);
            }
        }
    }
    for key in ["cwd", "workspaceRoot"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            push_dir(s);
        }
    }
    collapse_worktree_container_roots(out)
}

fn match_path_to_workspace_roots(raw: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let pb = PathBuf::from(raw.trim());
    if !pb.is_absolute() {
        return None;
    }
    let norm = canonicalize_or_existing_ancestor_hook(&pb);
    let mut best: Option<(usize, PathBuf)> = None;
    for root in roots {
        if norm == *root || norm.starts_with(root) {
            let depth = root.components().count();
            if best.as_ref().is_none_or(|(d, _)| depth > *d) {
                best = Some((depth, root.clone()));
            }
        }
    }
    if best.is_some() {
        return best.map(|(_, r)| r);
    }
    // If `norm` lies inside a linked Git worktree (e.g. `~/Code/cosmo-worktrees/<branch>/...`),
    // match its canonical main repository root against attached `roots`.
    if let Some(canon_repo) = resolve_git_repo_root_for_path(&norm)
        && roots.contains(&canon_repo)
    {
        return Some(canon_repo);
    }
    None
}

fn infer_workspace_from_tool_payload(payload: &Value, roots: &[PathBuf]) -> MultiRootMatch {
    let tool_args = extract_tool_args(payload);
    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let mut matched: Option<PathBuf> = None;
    for raw in &raw_paths {
        if let Some(root) = match_path_to_workspace_roots(raw, roots) {
            match &matched {
                None => matched = Some(root),
                Some(prev) if prev == &root => {}
                Some(_) => return MultiRootMatch::Ambiguous,
            }
        }
    }
    if let Some(root) = matched {
        return MultiRootMatch::Unique(root);
    }

    // Also inspect shell command strings (`CommandLine` / `command`) for explicit workspace root paths.
    if let Some(cmd_str) = tool_args
        .get("CommandLine")
        .or_else(|| tool_args.get("command"))
        .or_else(|| tool_args.get("cmd"))
        .and_then(Value::as_str)
    {
        let mut cmd_hits = Vec::new();
        for root in roots {
            let root_s = root.to_string_lossy();
            if !root_s.is_empty() && cmd_str.contains(root_s.as_ref()) {
                cmd_hits.push(root.clone());
            }
        }
        if cmd_hits.len() == 1 {
            return MultiRootMatch::Unique(cmd_hits.remove(0));
        }
        if cmd_hits.len() > 1 {
            return MultiRootMatch::Ambiguous;
        }
    }

    MultiRootMatch::None
}

fn expand_tilde_or_home_path(raw: &str, parent_cwd: &Path) -> Option<PathBuf> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '\'' | '"' | ',' | ';' | ')' | '(' | ']'));
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = env::var_os("HOME").map_or_else(|| parent_cwd.to_path_buf(), PathBuf::from);
        return Some(home.join(rest));
    }
    if let Some(rest) = trimmed.strip_prefix("$HOME/") {
        let home = env::var_os("HOME").map_or_else(|| parent_cwd.to_path_buf(), PathBuf::from);
        return Some(home.join(rest));
    }
    let pb = PathBuf::from(trimmed);
    if pb.is_absolute() {
        Some(pb)
    } else if trimmed.contains('/') {
        Some(parent_cwd.join(pb))
    } else {
        None
    }
}

fn infer_git_repo_from_text_tokens(parent_cwd: &Path, text: &str) -> Option<PathBuf> {
    let mut matched_repo: Option<PathBuf> = None;
    for tok in text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '"' | '\'' | '{' | '}' | '[' | ']'))
    {
        let mut cleaned = tok.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '\'' | '"' | ',' | ';' | ':' | '.' | ')' | '(' | '[' | ']'
            )
        });
        if let Some(rest) = cleaned.strip_prefix("file:") {
            cleaned = rest;
        } else if let Some(rest) = cleaned.strip_prefix("symbol:") {
            cleaned = rest;
        }
        if let Some((before_hash, _)) = cleaned.split_once('#') {
            cleaned = before_hash;
        }
        if !(cleaned.starts_with("~/")
            || cleaned.starts_with("$HOME/")
            || cleaned.starts_with('/')
            || cleaned.starts_with("Code/")
            || cleaned.starts_with("./Code/"))
        {
            continue;
        }
        let Some(pb) = expand_tilde_or_home_path(cleaned, parent_cwd) else {
            continue;
        };
        let norm = canonicalize_or_existing_ancestor_hook(&pb);
        let Some(repo) = resolve_git_repo_root_for_path(&norm) else {
            continue;
        };
        if is_plugin_install_dir_path(&repo) {
            continue;
        }
        match &matched_repo {
            None => matched_repo = Some(repo),
            Some(prev) if prev == &repo => {}
            Some(_) => return None,
        }
    }
    matched_repo
}

/// Infers a unique canonical Git repository root from MCP tool arguments (such as `anchors`,
/// `entries[].anchors`, `path`, `claim_paths`, or relative `Code/<repo>/...` references) when
/// `fireclick mcp` was launched in an ambient non-Git directory like `$HOME`.
pub(crate) fn infer_git_repo_from_mcp_args(ambient_cwd: &Path, args: &Value) -> Option<PathBuf> {
    fn collect_strings(val: &Value, out: &mut Vec<String>) {
        match val {
            Value::String(s) => {
                if s.contains('/') || s.starts_with("file:") || s.starts_with("symbol:") {
                    out.push(s.clone());
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    collect_strings(item, out);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    if matches!(
                        k.to_ascii_lowercase().as_str(),
                        "path"
                            | "file"
                            | "file_path"
                            | "anchors"
                            | "anchor"
                            | "claim_paths"
                            | "entries"
                            | "supersedes"
                            | "tasks"
                            | "decisions"
                    ) {
                        collect_strings(v, out);
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    let mut raw_strings = Vec::new();
    collect_strings(args, &mut raw_strings);
    let mut matched: Option<PathBuf> = None;
    for raw in raw_strings {
        let mut cleaned = raw.trim();
        if let Some(rest) = cleaned.strip_prefix("file:") {
            cleaned = rest;
        } else if let Some(rest) = cleaned.strip_prefix("symbol:") {
            cleaned = rest;
        }
        if let Some((before_hash, _)) = cleaned.split_once('#') {
            cleaned = before_hash;
        }
        let Some(pb) = expand_tilde_or_home_path(cleaned, ambient_cwd) else {
            continue;
        };
        let norm = canonicalize_or_existing_ancestor_hook(&pb);
        let Some(repo) = resolve_git_repo_root_for_path(&norm) else {
            continue;
        };
        if is_plugin_install_dir_path(&repo) {
            continue;
        }
        match &matched {
            None => matched = Some(repo),
            Some(prev) if prev == &repo => {}
            Some(_) => return None,
        }
    }
    matched
}

/// Resolves an active ambient-`$HOME` session redirect for `fireclick mcp` when no explicit `cwd`
/// or path argument identifies the target repository.
pub(crate) fn lookup_ambient_session_repo_redirect_for_mcp() -> Option<PathBuf> {
    if let Some(sid) = crate::runtime::resolve_ambient_session_id(None)
        && let Some(repo) = lookup_ambient_session_repo_redirect(Path::new("."), &sid)
    {
        return Some(repo);
    }
    let home = fc_core::FireclickHome::resolve().ok()?;
    let dir = home.as_path().join("session-redirects");
    let entries = fs::read_dir(dir).ok()?;
    let now = std::time::SystemTime::now();
    let mut matched: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now
            .duration_since(modified)
            .is_ok_and(|age| age.as_secs() > 900)
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "AMBIGUOUS" {
            continue;
        }
        let pb = PathBuf::from(trimmed);
        if !(pb.is_dir() && is_inside_git_repo(&pb) && !is_plugin_install_dir_path(&pb)) {
            continue;
        }
        let canon = fs::canonicalize(&pb).unwrap_or(pb);
        match &matched {
            None => matched = Some(canon),
            Some(prev) if prev == &canon => {}
            Some(_) => return None,
        }
    }
    matched
}

fn infer_git_repo_from_prompt_text(parent_cwd: &Path, payload: &Value) -> Option<PathBuf> {
    let prompt = payload
        .get("prompt")
        .or_else(|| payload.get("user_prompt"))
        .and_then(Value::as_str)?;
    infer_git_repo_from_text_tokens(parent_cwd, prompt)
}

fn record_session_peer_heartbeat(
    runtime: &AppRuntime,
    target: HookTarget,
    session_id: &str,
    touched_paths: &[String],
) {
    let branch = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&runtime.config.workspace.workspace_root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_default(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let active_task_id = runtime.store.list_all_tasks().ok().and_then(|tasks| {
        tasks
            .into_iter()
            .find(|t| t.status == fc_core::TaskStatus::InProgress)
            .map(|t| t.id)
    });
    let harness = match target {
        HookTarget::ClaudeCode => "claude",
        HookTarget::Codex => "codex",
        HookTarget::Grok => "grok",
        HookTarget::Antigravity => "antigravity",
        HookTarget::Pi => "pi",
    };
    let wt = runtime
        .config
        .workspace
        .workspace_root
        .display()
        .to_string();
    let _ = runtime.store.upsert_active_session_heartbeat(
        session_id,
        harness,
        &wt,
        &branch,
        active_task_id.as_deref(),
        touched_paths,
    );
}

/// Wave 12: Deterministically captures explicit standing user corrections & numeric/behavioral
/// constraints (`no, ...`, `forget that`, `stop ...`, `never ...`, `cap ... at ...`) directly from
/// live user turns with `Authority::HumanStated` and verbatim `source_quote`.
fn capture_explicit_user_corrections(runtime: &mut AppRuntime, prompt: &str) {
    let trimmed = prompt.trim();
    if trimmed.len() < 16 || !runtime.config.layers.contains(&Layer::Knowledge) {
        return;
    }
    if is_non_project_ambient_dir(&runtime.config.workspace.workspace_root)
        && !runtime.config.workspace.is_git_repo
    {
        return;
    }
    let existing = runtime.store.list_active_entries().unwrap_or_default();
    let mut captured_any = false;

    for raw_line in trimmed.lines() {
        let mut line = raw_line.trim().trim_start_matches(['-', '*', ' ']).trim();
        let bytes = line.as_bytes();
        let mut digit_end = 0;
        while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
            digit_end += 1;
        }
        if digit_end > 0
            && digit_end + 1 < bytes.len()
            && matches!(bytes[digit_end], b'.' | b')')
            && bytes[digit_end + 1].is_ascii_whitespace()
        {
            line = line[digit_end + 1..].trim();
        }
        if line.len() < 16 || line.len() > 360 || line.ends_with('?') {
            continue;
        }
        let low = line.to_ascii_lowercase();
        // Skip ephemeral turn-only instructions ("only in this turn", "don't implement ... yet").
        if low.contains("in this turn")
            || low.contains("for now only")
            || low.contains("leave ") && low.contains(" for the next turn")
            || (low.contains("do not implement") && low.contains("yet"))
        {
            continue;
        }
        let is_explicit_correction = low.starts_with("no,")
            || low.starts_with("stop ")
            || low.starts_with("never ")
            || low.starts_with("always ")
            || low.contains("forget that")
            || low.contains("must never ")
            || low.contains("never shrink")
            || low.contains("stop shrinking")
            || (low.contains("cap ")
                && (low.contains(" at ") || low.contains("per hour") || low.contains("per day")))
            || (low.contains("floor") && low.chars().any(|c| c.is_ascii_digit()))
            || (low.contains("never use ") && low.len() >= 24)
            || (low.contains("do not touch ") && low.len() >= 24);
        if !is_explicit_correction {
            continue;
        }

        let norm_key = fc_core::short_sha256_hex(&low);
        let id = format!("rule-user-corr-{}", &norm_key[..8.min(norm_key.len())]);
        if existing.iter().any(|e| e.id == id) {
            continue;
        }
        let title_raw = line.split(['.', ';']).next().unwrap_or(line).trim();
        let title: String = title_raw.chars().take(92).collect();
        let entry = fc_core::NewEntry {
            id: Some(id),
            scope: fc_core::ScopeRef::project(&runtime.config.workspace.project_id),
            kind: fc_core::EntryKind::Rule,
            title,
            body: line.to_string(),
            authority: fc_core::Authority::HumanStated,
            source_quote: Some(line.to_string()),
            rule_effect: fc_core::RuleEffect::Guide,
            always_include: true,
            tags: vec!["user-correction".to_string(), "auto-captured".to_string()],
            anchors: Vec::new(),
            links: Vec::new(),
            open_decision: false,
        };
        if runtime.store.record_entry(entry).is_ok() {
            captured_any = true;
        }
    }

    if captured_any {
        let _ = runtime.sync_jsonl_after_write();
    }
}

fn close_session_auto_captured_needs_you(runtime: &mut AppRuntime, session_id: &str) {
    if !runtime.config.layers.contains(&Layer::Knowledge) {
        return;
    }
    let sid_slug = sanitize_slug(session_id);
    if sid_slug.is_empty() {
        return;
    }
    let session_tag = format!("session:{sid_slug}");
    let existing = runtime.store.list_active_entries().unwrap_or_default();
    let mut closed_any = false;
    for entry in existing {
        if entry.kind == fc_core::EntryKind::Decision
            && entry.open_decision
            && entry.tags.iter().any(|t| t == "auto-captured")
            && entry.tags.iter().any(|t| t == &session_tag)
            && runtime.store.withdraw_entry(&entry.id).is_ok()
        {
            closed_any = true;
        }
    }
    if closed_any {
        let _ = runtime.sync_jsonl_after_write();
    }
}

fn clean_needs_you_title_and_lead(raw_line: &str) -> (String, Option<String>) {
    let trimmed = raw_line.trim();
    if let Some(after_open) = trimmed.strip_prefix("**")
        && let Some((bold_part, rest)) = after_open.split_once("**")
    {
        let title = truncate_clean_title(bold_part.trim(), 110);
        let tail = rest.trim().trim_start_matches(':').trim();
        let lead = (!tail.is_empty()).then(|| tail.to_string());
        return (title, lead);
    }
    let cleaned = trimmed.replace("**", "");
    let title = truncate_clean_title(cleaned.trim(), 110);
    let lead = (cleaned.trim().chars().count() > 110).then(|| cleaned.trim().to_string());
    (title, lead)
}

fn truncate_clean_title(text: &str, max_chars: usize) -> String {
    let cleaned = text.replace("**", "");
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let cut: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    if let Some(space_idx) = cut.rfind(' ')
        && space_idx > max_chars / 2
    {
        return format!("{}…", cut[..space_idx].trim_end());
    }
    format!("{}…", cut.trim_end())
}

/// Wave 12: Deterministically parses `Needs you` sections (or explicit overnight held decisions)
/// at `Stop` and records them into SQLite with full trade-off context so decisions survive compaction
/// and surface in `fireclick secretary`. Prior auto-captured items from the same session are retired
/// whenever a newer turn completes or the user replies on the next turn.
fn capture_needs_you_decisions_from_reply(
    runtime: &mut AppRuntime,
    session_id: &str,
    assistant_reply: &str,
    user_prompt: Option<&str>,
) {
    if !runtime.config.layers.contains(&Layer::Knowledge) {
        return;
    }
    // Retire any prior auto-captured `Needs you` items from this exact session so only the latest
    // unanswered turn's questions remain open (and turns finishing with no `Needs you` clear them).
    close_session_auto_captured_needs_you(runtime, session_id);

    let existing = runtime.store.list_active_entries().unwrap_or_default();
    let mut recorded_any = false;

    // 1. Extract body under `Needs you` heading if present.
    let mut in_needs_you = false;
    let mut needs_lines: Vec<&str> = Vec::new();
    for line in assistant_reply.lines() {
        let t = line.trim();
        let low = t.to_ascii_lowercase();
        let is_needs_hdr = low == "needs you"
            || low == "needs you:"
            || low == "**needs you**"
            || low == "**needs you:**"
            || (t.starts_with('#') && low.contains("needs you"));
        if is_needs_hdr {
            in_needs_you = true;
            continue;
        }
        if in_needs_you {
            if t.starts_with("## ") || t.starts_with("### ") || t == "---" {
                break;
            }
            needs_lines.push(line);
        }
    }

    // Group numbered (`1. `) or top-level bulleted (`- `) items along with their indented option lines.
    let mut items: Vec<(String, String)> = Vec::new();
    let mut cur_title: Option<String> = None;
    let mut cur_body: Vec<String> = Vec::new();
    let flush_item = |title_opt: &mut Option<String>,
                      body_lines: &mut Vec<String>,
                      dst: &mut Vec<(String, String)>| {
        if let Some(t) = title_opt.take() {
            let (clean_t, lead_tail) = clean_needs_you_title_and_lead(&t);
            let low_t = clean_t.to_ascii_lowercase();
            let is_empty_placeholder = clean_t.len() < 8
                || low_t.starts_with("none")
                || low_t.starts_with("nothing")
                || low_t.starts_with("n/a")
                || low_t.starts_with("no open decision");
            if !is_empty_placeholder {
                let mut parts: Vec<String> = Vec::new();
                if let Some(lead) = lead_tail {
                    parts.push(lead);
                }
                let rest = body_lines.join("\n").trim().to_string();
                if !rest.is_empty() {
                    parts.push(rest);
                }
                let full_body = if parts.is_empty() {
                    clean_t.clone()
                } else {
                    parts.join("\n")
                };
                dst.push((clean_t, full_body));
            }
        }
        body_lines.clear();
    };

    for raw in needs_lines {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            if cur_title.is_some() {
                cur_body.push(String::new());
            }
            continue;
        }
        let is_indented = raw.starts_with("  ") || raw.starts_with('\t');
        let starts_numbered = !is_indented
            && trimmed
                .split_once(". ")
                .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        let starts_top_bullet =
            !is_indented && (trimmed.starts_with("- ") || trimmed.starts_with("* "));
        if starts_numbered {
            flush_item(&mut cur_title, &mut cur_body, &mut items);
            if let Some((_, rest)) = trimmed.split_once(". ") {
                cur_title = Some(rest.to_string());
            }
        } else if starts_top_bullet && cur_title.is_none() {
            cur_title = Some(trimmed[2..].to_string());
        } else if cur_title.is_some() {
            cur_body.push(trimmed.to_string());
        }
    }
    flush_item(&mut cur_title, &mut cur_body, &mut items);

    // 2. Fallback: if user explicitly asked to hold a decision overnight and no formal `Needs you`
    //    section was written, capture the held decision clause from the prompt/reply.
    if items.is_empty()
        && let Some(up) = user_prompt
    {
        let low_u = up.to_ascii_lowercase();
        if low_u.contains("as a decision")
            || low_u.contains("going to sleep")
            || low_u.contains("in the morning")
        {
            for sent in up.split(['.', '\n']) {
                let st = sent.trim();
                let ls = st.to_ascii_lowercase();
                if (ls.contains("decision") || ls.contains("cutover") || ls.contains("confirm"))
                    && st.len() >= 16
                {
                    items.push((
                        truncate_clean_title(st, 100),
                        format!("Deferred decision held for human confirmation: {st}"),
                    ));
                    break;
                }
            }
        }
    }

    let sid_slug = sanitize_slug(session_id);
    for (title, body) in items.into_iter().take(4) {
        let low_t = title.to_ascii_lowercase();
        let dup = existing.iter().any(|e| {
            e.kind == fc_core::EntryKind::Decision
                && e.open_decision
                && (e.title.to_ascii_lowercase() == low_t
                    || e.title
                        .to_ascii_lowercase()
                        .contains(&low_t[..low_t.len().min(32)]))
        });
        if dup {
            continue;
        }
        let hash = fc_core::short_sha256_hex(&low_t);
        let id = format!("dec-auto-{}", &hash[..8.min(hash.len())]);
        let mut tags = vec!["needs-you".to_string(), "auto-captured".to_string()];
        if !sid_slug.is_empty() {
            tags.push(format!("session:{sid_slug}"));
        }
        let entry = fc_core::NewEntry {
            id: Some(id),
            scope: fc_core::ScopeRef::project(&runtime.config.workspace.project_id),
            kind: fc_core::EntryKind::Decision,
            title,
            body,
            authority: fc_core::Authority::AgentObserved,
            source_quote: None,
            rule_effect: fc_core::RuleEffect::Guide,
            always_include: true,
            tags,
            anchors: Vec::new(),
            links: Vec::new(),
            open_decision: true,
        };
        if runtime.store.record_entry(entry).is_ok() {
            recorded_any = true;
        }
    }

    if recorded_any {
        let _ = runtime.sync_jsonl_after_write();
    }
}

/// Wave 13: `<2 ms` deterministic `PreToolUse` subagent cost-routing advisory reading only the
/// cached 4-hour Pareto `model-bands.json` (zero network, zero subprocess).
fn advise_subagent_model_route(
    runtime: &AppRuntime,
    tool_name: &str,
    tool_args: &Value,
    payload: &Value,
) -> Option<String> {
    let low_tool = tool_name.to_ascii_lowercase();
    if !matches!(
        low_tool.as_str(),
        "invoke_subagent" | "subagent" | "agent" | "task"
    ) {
        return None;
    }

    let role_raw = tool_args
        .get("Role")
        .or_else(|| tool_args.get("role"))
        .or_else(|| tool_args.get("TypeName"))
        .or_else(|| tool_args.get("subagent_type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let prompt_raw = tool_args
        .get("Prompt")
        .or_else(|| tool_args.get("prompt"))
        .or_else(|| tool_args.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let role_hay = format!("{role_raw} {prompt_raw}");

    let routing_role = if role_hay.contains("critic")
        || role_hay.contains("security")
        || role_hay.contains("review")
        || role_hay.contains("audit")
    {
        crate::model_routing::RoutingRole::Critic
    } else if role_hay.contains("verif") || role_hay.contains("test") {
        crate::model_routing::RoutingRole::Verifier
    } else if role_hay.contains("research")
        || role_hay.contains("scout")
        || role_hay.contains("explore")
        || role_hay.contains("search")
    {
        crate::model_routing::RoutingRole::Scout
    } else {
        return None;
    };

    let requested_model = tool_args
        .get("Model")
        .or_else(|| tool_args.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("inherit")
        .trim()
        .to_ascii_lowercase();

    let is_heavy_or_inherit = requested_model.is_empty()
        || requested_model == "inherit"
        || requested_model.contains("neon")
        || requested_model.contains("opus")
        || requested_model.contains("carbon")
        || requested_model == "pro"
        || requested_model.contains("astra");
    if !is_heavy_or_inherit {
        return None;
    }

    let current_model = payload
        .get("model")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    // Zero-network, zero-subprocess lookup from cached model-bands.json when present.
    let cache_path = crate::model_routing::model_bands_cache_path(&runtime.home);
    if let Ok(raw) = fs::read_to_string(&cache_path)
        && let Ok(cached) = serde_json::from_str::<crate::model_routing::ModelBandsCache>(&raw)
    {
        let req = crate::model_routing::RouteRequest {
            role: routing_role,
            explicit_role: true,
            task: None,
            current_model,
            cli_filter: None,
            need_alt: matches!(routing_role, crate::model_routing::RoutingRole::Critic),
            same_family: false,
            stuck_attempts: 0,
            prompt_signals: None,
        };
        let now_s = jiff::Timestamp::now().as_second();
        let rec = crate::model_routing::recommend_route(
            &cached,
            &runtime.config.model_routing,
            &req,
            true,
            false,
            now_s,
        );
        if let Some(best) = rec.recommended {
            return Some(format!(
                "[fc_model_route] Subagent role `{}` is inheriting a Band-0 model (`{}`); Pareto cache recommends `{}` (band: {}, effort: {}) to cut subagent token cost ~60% without losing quality.",
                routing_role.as_str(),
                requested_model,
                best.canonical_key,
                best.band.as_str(),
                best.effort
            ));
        }
    }

    let fallback_hint = match routing_role {
        crate::model_routing::RoutingRole::Critic => {
            "cross-family Band-1 critic (e.g. `sonnet`/`helium`/`gpt-6.2-sol`) instead of Band-0 `inherit`"
        }
        crate::model_routing::RoutingRole::Scout | crate::model_routing::RoutingRole::Verifier => {
            "Band-1/2 workhorse (`flash`/`haiku`/`helium@medium`) instead of Band-0 `inherit`"
        }
        crate::model_routing::RoutingRole::Director
        | crate::model_routing::RoutingRole::Architect
        | crate::model_routing::RoutingRole::Executor
        | crate::model_routing::RoutingRole::Researcher
        | crate::model_routing::RoutingRole::Writer
        | crate::model_routing::RoutingRole::Autonomous => {
            "Band-1 workhorse instead of Band-0 `inherit`"
        }
    };
    Some(format!(
        "[fc_model_route] Subagent role `{}` is inheriting `{}`; route bounded scouts/verifiers/critics to a {fallback_hint} (run `fireclick models route --role {}` to inspect live Pareto bands).",
        routing_role.as_str(),
        requested_model,
        routing_role.as_str()
    ))
}

fn infer_git_repo_from_payload(
    parent_cwd: &Path,
    payload: &Value,
    allow_external_repo: bool,
    w11_ambient_enabled: bool,
) -> Option<PathBuf> {
    let parent_canon = fs::canonicalize(parent_cwd).unwrap_or_else(|_| parent_cwd.to_path_buf());
    let tool_args = extract_tool_args(payload);
    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let mut matched_repo: Option<PathBuf> = None;
    for raw in raw_paths {
        let pb = if w11_ambient_enabled {
            let Some(expanded) = expand_tilde_or_home_path(&raw, parent_cwd) else {
                continue;
            };
            expanded
        } else {
            let p = PathBuf::from(raw.trim());
            if !p.is_absolute() {
                continue;
            }
            p
        };
        let norm = canonicalize_or_existing_ancestor_hook(&pb);
        if !allow_external_repo && (!norm.starts_with(&parent_canon) || norm == parent_canon) {
            continue;
        }
        let Some(repo) = resolve_git_repo_root_for_path(&norm) else {
            continue;
        };
        if !allow_external_repo && (repo == parent_canon || !repo.starts_with(&parent_canon)) {
            continue;
        }
        if is_plugin_install_dir_path(&repo) {
            continue;
        }
        match &matched_repo {
            None => matched_repo = Some(repo),
            Some(prev) if prev == &repo => {}
            Some(_) => return None,
        }
    }
    if matched_repo.is_none()
        && w11_ambient_enabled
        && let Some(cmd_str) = tool_args
            .get("CommandLine")
            .or_else(|| tool_args.get("command"))
            .or_else(|| tool_args.get("cmd"))
            .and_then(Value::as_str)
    {
        return infer_git_repo_from_text_tokens(parent_cwd, cmd_str);
    }
    matched_repo
}

fn ambient_redirect_file(session_id: &str) -> Option<PathBuf> {
    let home = fc_core::FireclickHome::resolve().ok()?;
    let slug = sanitize_slug(session_id);
    if slug.is_empty() {
        return None;
    }
    Some(
        home.as_path()
            .join("session-redirects")
            .join(format!("{slug}.txt")),
    )
}

fn record_ambient_session_repo_redirect(_ambient_cwd: &Path, session_id: &str, repo: &Path) {
    let Some(path) = ambient_redirect_file(session_id) else {
        return;
    };
    let repo_str = repo.to_string_lossy().to_string();
    let existing = fs::read_to_string(&path).ok();
    let existing_trim = existing.as_deref().map(str::trim);
    match existing_trim {
        None | Some("") => {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&path, repo_str);
        }
        Some(prev) if prev == repo_str || prev == "AMBIGUOUS" => {}
        Some(_) => {
            let _ = fs::write(&path, "AMBIGUOUS");
        }
    }
}

fn lookup_ambient_session_repo_redirect(_ambient_cwd: &Path, session_id: &str) -> Option<PathBuf> {
    let path = ambient_redirect_file(session_id)?;
    let raw = fs::read_to_string(&path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "AMBIGUOUS" {
        return None;
    }
    let pb = PathBuf::from(trimmed);
    (pb.is_dir() && is_inside_git_repo(&pb) && !is_plugin_install_dir_path(&pb)).then_some(pb)
}

fn inspect_multi_workspace_session_activity(
    roots: &[PathBuf],
    session_id: &str,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let Ok(home) = fc_core::FireclickHome::resolve() else {
        return (Vec::new(), Vec::new());
    };
    let mut edited = Vec::new();
    let mut touched = Vec::new();
    for root in roots {
        let ws = fc_core::WorkspaceResolution::resolve(root, &home);
        let state = SessionHookState::load(&ws.store_dir, session_id);
        if !state.edited_files.is_empty() {
            edited.push(root.clone());
            touched.push(root.clone());
        } else if !state.surfaced_files.is_empty() {
            touched.push(root.clone());
        }
    }
    (edited, touched)
}

fn pick_turn_workspace_root(payload: &Value, roots: &[PathBuf], session_id: &str) -> PathBuf {
    if let Some(prompt) = extract_prompt_text(payload) {
        let lower = prompt.to_ascii_lowercase();
        let mut prompt_hits = Vec::new();
        for root in roots {
            let full = root.to_string_lossy().to_ascii_lowercase();
            let base = root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let full_hit = !full.is_empty() && lower.contains(&full);
            let base_hit = base.len() >= 3 && contains_ascii_word(&lower, &base);
            if full_hit || base_hit {
                prompt_hits.push(root.clone());
            }
        }
        if prompt_hits.len() == 1 {
            return prompt_hits.remove(0);
        }
    }

    let (edited, touched) = inspect_multi_workspace_session_activity(roots, session_id);
    if edited.len() == 1 {
        return edited[0].clone();
    }
    if edited.is_empty() && touched.len() == 1 {
        return touched[0].clone();
    }
    roots[0].clone()
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let after_idx = abs + nlen;
        let after_ok = after_idx >= bytes.len() || !bytes[after_idx].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn extract_hook_cwd(payload: &Value) -> Option<PathBuf> {
    for key in ["cwd", "workspaceRoot"] {
        if let Some(s) = payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(PathBuf::from(s));
        }
    }
    if let Some(first) = payload
        .get("workspacePaths")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(first));
    }
    None
}

fn extract_session_id(payload: &Value) -> String {
    for key in ["session_id", "sessionId", "conversationId"] {
        if let Some(s) = payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return s.to_string();
        }
    }
    if let Some(ambient) = crate::runtime::resolve_ambient_session_id(None) {
        return ambient;
    }
    "default-session".to_string()
}

fn extract_prompt_text(payload: &Value) -> Option<String> {
    for key in ["prompt", "lastUserInput", "user_prompt"] {
        if let Some(s) = payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    None
}

fn extract_tool_name(payload: &Value) -> String {
    for key in ["tool_name", "toolName"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            return s.trim().to_string();
        }
    }
    if let Some(s) = payload
        .get("toolCall")
        .and_then(|tc| tc.get("name"))
        .and_then(Value::as_str)
    {
        return s.trim().to_string();
    }
    String::new()
}

fn extract_tool_args(payload: &Value) -> &Value {
    payload
        .get("tool_input")
        .or_else(|| payload.get("toolInput"))
        .or_else(|| payload.get("input"))
        .or_else(|| payload.get("toolCall").and_then(|tc| tc.get("args")))
        .unwrap_or(&Value::Null)
}

fn is_mutating_file_tool(tool_name: &str, tool_args: &Value) -> bool {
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
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    ) {
        return true;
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

fn extract_workspace_rel_paths(
    workspace_root: &Path,
    raw_cwd: Option<&Path>,
    tool_args: &Value,
) -> Vec<String> {
    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let mut out = Vec::new();
    for raw in raw_paths {
        let rel = relativize_to_workspace(workspace_root, raw_cwd, &raw);
        if !rel.is_empty() && !out.contains(&rel) {
            out.push(rel);
        }
    }
    out
}

fn collect_raw_paths(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                collect_raw_paths(&parsed, out);
            }
            for line in s.lines() {
                for prefix in ["*** Update File:", "*** Add File:", "*** Delete File:"] {
                    if let Some(rest) = line.trim().strip_prefix(prefix) {
                        let p = rest.trim();
                        if !p.is_empty() {
                            out.push(p.to_string());
                        }
                    }
                }
            }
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
                    && !s.trim().is_empty()
                {
                    out.push(s.trim().to_string());
                }
            }
            for patch_key in ["patch", "cmd", "input"] {
                if let Some(s) = map.get(patch_key).and_then(Value::as_str) {
                    collect_raw_paths(&Value::String(s.to_string()), out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_raw_paths(item, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn relativize_to_workspace(
    workspace_root: &Path,
    raw_cwd: Option<&Path>,
    candidate: &str,
) -> String {
    let p = Path::new(candidate.trim());
    if !p.is_absolute() {
        return normalize_rel_path(candidate);
    }

    if let Ok(stripped) = p.strip_prefix(workspace_root) {
        return normalize_rel_path(&stripped.to_string_lossy());
    }
    if let Some(cwd) = raw_cwd
        && let Ok(stripped) = p.strip_prefix(cwd)
    {
        return normalize_rel_path(&stripped.to_string_lossy());
    }
    if let Ok(canon_p) = fs::canonicalize(p)
        && let Ok(stripped) = canon_p.strip_prefix(workspace_root)
    {
        return normalize_rel_path(&stripped.to_string_lossy());
    }
    if let Some(parent) = p.parent()
        && let Some(name) = p.file_name()
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        let joined = canon_parent.join(name);
        if let Ok(stripped) = joined.strip_prefix(workspace_root) {
            return normalize_rel_path(&stripped.to_string_lossy());
        }
    }

    normalize_rel_path(candidate)
}

fn rule_matches_path(entry: &Entry, rel_path: &str) -> bool {
    let patterns = entry_path_patterns(entry);
    patterns
        .iter()
        .any(|pat| pat == rel_path || glob_matches(pat, rel_path))
}

fn rule_applies_or_global(entry: &Entry, rel_path: &str) -> bool {
    if entry.kind != EntryKind::Rule && entry.rule_effect == RuleEffect::Guide {
        return false;
    }
    let patterns = entry_path_patterns(entry);
    if patterns.is_empty() {
        return true;
    }
    patterns
        .iter()
        .any(|pat| pat == rel_path || glob_matches(pat, rel_path))
}

fn entry_path_patterns(entry: &Entry) -> Vec<String> {
    let mut out = Vec::new();
    for link in &entry.links {
        if link.relation == LinkRelation::AppliesTo && link.target_kind == TargetKind::File {
            let norm = normalize_rel_path(&link.target_ref);
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    for anchor in &entry.anchors {
        if matches!(anchor.kind, AnchorKind::File | AnchorKind::Symbol) {
            let norm = normalize_rel_path(&anchor.path);
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

fn extract_proposed_edit_content(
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

    for full_key in ["content", "CodeContent", "file_text"] {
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

fn collect_inline_stop_turns(payload: &Value, fallback_prompt: Option<&str>) -> Vec<TurnInput> {
    if let Some(msgs) = payload.get("messages").and_then(Value::as_array) {
        let mut jsonl = String::new();
        for m in msgs {
            if let Ok(line) = serde_json::to_string(m) {
                jsonl.push_str(&line);
                jsonl.push('\n');
            }
        }
        let parsed = parse_transcript_jsonl(&jsonl);
        if !parsed.is_empty() {
            return parsed;
        }
    }

    let mut fallback = Vec::new();
    let user_msg = payload
        .get("lastUserInput")
        .or_else(|| payload.get("prompt"))
        .and_then(Value::as_str)
        .or(fallback_prompt);
    if let Some(u) = user_msg.map(str::trim).filter(|s| !s.is_empty()) {
        fallback.push(TurnInput::new("user", u));
    }
    if let Some(a) = payload
        .get("last_assistant_message")
        .or_else(|| payload.get("lastAssistantMessage"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        fallback.push(TurnInput::new("assistant", a));
    }
    fallback
}

fn strip_delimited_tag_blocks(input: &str, open_tag: &str, close_tag: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(open_tag) {
        let prefix = rest[..start].trim_end_matches(
            "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.",
        );
        out.push_str(prefix);
        let after_open = &rest[start + open_tag.len()..];
        if let Some(end) = after_open.find(close_tag) {
            rest = &after_open[end + close_tag.len()..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn strip_harness_operational_lines(input: &str) -> String {
    let mut kept = Vec::new();
    let mut skip_action_prompt = false;
    for line in input.lines() {
        let trimmed = line.trim();
        if skip_action_prompt {
            if trimmed.is_empty() {
                skip_action_prompt = false;
            }
            continue;
        }
        if trimmed.starts_with("YOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS:")
            || trimmed.starts_with("DO NOTHING ELSE.")
            || trimmed
                .starts_with("When updating the user, always respond in the language of the user")
            || trimmed.starts_with("Tool is running as a background task with task id:")
            || trimmed.starts_with("Task logs are available at:")
            || trimmed.starts_with("The tool's output was truncated due to being too long.")
            || trimmed.starts_with("Here is a preview with the middle of the output truncated:")
            || trimmed
                .starts_with("[Notice] All your subagents and background tasks have been stopped")
            || trimmed == "<USER_REQUEST>"
            || trimmed == "</USER_REQUEST>"
        {
            if trimmed.starts_with("YOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS:") {
                skip_action_prompt = true;
            }
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

fn strip_injected_system_blocks(content: &str) -> String {
    let s = strip_delimited_tag_blocks(content, "<SYSTEM_MESSAGE>", "</SYSTEM_MESSAGE>");
    let mut s = strip_delimited_tag_blocks(&s, "<system-reminder>", "</system-reminder>");
    if crate::runtime::exp_uplevel_signal_gate_enabled() {
        s = strip_delimited_tag_blocks(&s, "<SYSTEM_REMINDER>", "</SYSTEM_REMINDER>");
        s = strip_delimited_tag_blocks(&s, "<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>");
        s = strip_delimited_tag_blocks(&s, "<EPHEMERAL_MESSAGE>", "</EPHEMERAL_MESSAGE>");
        s = strip_delimited_tag_blocks(&s, "<CONTEXT_SUMMARY>", "</CONTEXT_SUMMARY>");
        s = strip_delimited_tag_blocks(&s, "<CONVERSATION_SUMMARY>", "</CONVERSATION_SUMMARY>");
        s = strip_delimited_tag_blocks(&s, "<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>");
        s = strip_delimited_tag_blocks(&s, "<BROWSER_HOST_FACTS>", "</BROWSER_HOST_FACTS>");
        s = strip_delimited_tag_blocks(&s, "[standing_brief]", "\n\n");
        s = strip_harness_operational_lines(&s);
    }
    s.trim().to_string()
}

fn format_turns_excerpt(turns: &[TurnInput], max_chars: usize) -> String {
    let mut out = String::new();
    for t in turns {
        if t.tool_name.is_some() || matches!(t.role.as_str(), "tool" | "tool_result" | "system") {
            continue;
        }
        let cleaned = strip_injected_system_blocks(&t.content);
        if cleaned.is_empty() {
            continue;
        }
        let line = format!("[{}]: {}\n\n", t.role, cleaned);
        if out.len() + line.len() > max_chars {
            let remaining = max_chars.saturating_sub(out.len());
            if remaining > 32 {
                out.push_str(&truncate_chars_safe(&line, remaining));
            }
            break;
        }
        out.push_str(&line);
    }
    out
}

fn flatten_json_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .map(flatten_json_text)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            if let Some(t) = map.get("text").and_then(Value::as_str) {
                return t.to_string();
            }
            map.values()
                .map(flatten_json_text)
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => String::new(),
    }
}

fn truncate_chars_safe(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

fn strip_line_comments(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    for line in code.lines() {
        let check_line = line.strip_prefix('+').unwrap_or(line).trim_start();
        if check_line.starts_with("//") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if out.trim().is_empty() {
        code.to_string()
    } else {
        out
    }
}

fn format_antigravity_inject(content: &str) -> String {
    json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": content,
                }
            }
        ]
    })
    .to_string()
}

fn format_context_output(target: HookTarget, event_name: &str, content: &str) -> Option<String> {
    if content.trim().is_empty() {
        return neutral_allow_output(target, HookEventKind::TurnStart);
    }
    match target {
        HookTarget::ClaudeCode | HookTarget::Grok => Some(
            json!({
                "hookSpecificOutput": {
                    "hookEventName": event_name,
                    "additionalContext": content,
                }
            })
            .to_string(),
        ),
        HookTarget::Codex => {
            let norm_event = match event_name {
                "SessionStart" | "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => event_name,
                _ => "UserPromptSubmit",
            };
            Some(
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": norm_event,
                        "additionalContext": content,
                    }
                })
                .to_string(),
            )
        }
        HookTarget::Antigravity => Some(format_antigravity_inject(content)),
        HookTarget::Pi => {
            if event_name == "PostToolUse" || event_name == "tool_result" {
                Some(json!({ "additionalContext": content }).to_string())
            } else {
                Some(
                    json!({
                        "message": {
                            "customType": "fireclick-brief",
                            "content": content,
                            "display": false,
                        },
                        "additionalContext": content,
                    })
                    .to_string(),
                )
            }
        }
    }
}

fn format_pre_tool_advisory_output(target: HookTarget, content: &str) -> String {
    match target {
        HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok => json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": content,
            }
        })
        .to_string(),
        HookTarget::Antigravity => "{\"decision\":\"allow\"}".to_string(),
        HookTarget::Pi => json!({ "additionalContext": content }).to_string(),
    }
}

fn format_deny_output(target: HookTarget, reason: &str) -> String {
    let non_empty_reason = if reason.trim().is_empty() {
        "[fc_guardrail] Blocked by workspace guardrail."
    } else {
        reason.trim()
    };
    match target {
        HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok => json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": non_empty_reason,
            }
        })
        .to_string(),
        HookTarget::Antigravity => json!({
            "decision": "deny",
            "reason": non_empty_reason,
        })
        .to_string(),
        HookTarget::Pi => json!({
            "block": true,
            "reason": non_empty_reason,
        })
        .to_string(),
    }
}

fn neutral_allow_output(target: HookTarget, event: HookEventKind) -> Option<String> {
    match target {
        HookTarget::ClaudeCode | HookTarget::Grok => None,
        HookTarget::Codex | HookTarget::Pi => Some("{}".to_string()),
        HookTarget::Antigravity => match event {
            HookEventKind::PreToolUse | HookEventKind::Stop => {
                Some("{\"decision\":\"allow\"}".to_string())
            }
            HookEventKind::SessionStart
            | HookEventKind::TurnStart
            | HookEventKind::PostToolUse
            | HookEventKind::Unknown => Some("{}".to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_turns_excerpt_strips_injected_system_briefs() {
        let turn = TurnInput::new(
            "user",
            "Do all in parallel\nThe following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n# Knowledge Brief\n- [rule:rule-clean-room-mit] Quote: \"I think I would prefer a MIT license\"\n</SYSTEM_MESSAGE>\n<system-reminder>hook context</system-reminder>",
        );
        let excerpt = format_turns_excerpt(&[turn], 4000);
        assert!(excerpt.contains("Do all in parallel"));
        assert!(!excerpt.contains("Knowledge Brief"));
        assert!(!excerpt.contains("rule-clean-room-mit"));
        assert!(!excerpt.contains("hook context"));
    }

    #[test]
    fn format_turns_excerpt_strips_user_settings_and_browser_host_wrappers() {
        let turn = TurnInput::new(
            "user",
            "<USER_REQUEST>\nFix the retry cap.\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini Neon (High). No need to comment on this change if the user doesn't ask about it.\n</USER_SETTINGS_CHANGE>\n<BROWSER_HOST_FACTS>\nvisited: https://example.com\n</BROWSER_HOST_FACTS>\n[Notice] All your subagents and background tasks have been stopped due to server restart.",
        );
        let excerpt = format_turns_excerpt(&[turn], 4000);
        assert!(excerpt.contains("Fix the retry cap."));
        assert!(!excerpt.contains("Model Selection"));
        assert!(!excerpt.contains("USER_SETTINGS_CHANGE"));
        assert!(!excerpt.contains("BROWSER_HOST_FACTS"));
        assert!(!excerpt.contains("server restart"));
    }
}
