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
    #[serde(default)]
    last_inline_stop_digest: Option<String>,
    #[serde(default)]
    turn_epoch: u64,
    #[serde(default)]
    last_inline_stop_epoch: u64,
    /// Monotonic session-touch flag that survives compaction (`surfaced_files.clear()`) and
    /// non-Knowledge workspaces so multi-workspace remote disclosure guards never miss prior
    /// activity in a sibling root (R6-C1).
    #[serde(default)]
    ever_touched_workspace: bool,
    /// Monotonic flag set whenever any tool hook dispatched to this workspace observes an
    /// absolute path or shell reference outside this workspace root (e.g. `--cwd /ws/remote_a`
    /// reading `/ws/local_b/secret.txt`), poisoning remote L2 disclosure for this session (R6-C1).
    #[serde(default)]
    foreign_workspace_touched: bool,
    /// Set once a `MessagesAuto` or `Cumulative` Stop confirms this harness delivers cumulative
    /// conversation arrays, blocking full-history duplication on retries or empty turns (R6-M8).
    #[serde(default)]
    inline_stop_confirmed_cumulative: bool,
    /// Bounded ring of recently committed inline Stop event IDs to reject out-of-order replays
    /// (e.g. delayed redelivery of Stop #1 after Stop #2 — R6-M8).
    #[serde(default)]
    recent_inline_stop_events: Vec<String>,
}

fn workspace_state_tag(workspace_root: &Path) -> String {
    fc_core::short_sha256_hex(&fc_core::canonical_workspace_key(workspace_root))
}

fn session_state_tag(session_id: &str) -> String {
    fc_core::short_sha256_hex(session_id)
}

fn foreign_touch_flag_path(store_dir: &Path, workspace_root: &Path, session_id: &str) -> PathBuf {
    store_dir.join(format!(
        "hook-foreign-{}-{}.flag",
        workspace_state_tag(workspace_root),
        sanitize_slug(session_id)
    ))
}

/// Collision-free dot-delimited sibling-taint flag filename using fixed-length hex hashes for
/// `(workspace_root, session_id, active_root)` so session names sharing suffixes (e.g.
/// `project-review` vs `review`) can NEVER collide (R10-M1).
fn sibling_touch_flag_path(
    store_dir: &Path,
    workspace_root: &Path,
    active_root: &Path,
    session_id: &str,
) -> PathBuf {
    store_dir.join(format!(
        "hook-sibling.{}.{}.{}.flag",
        workspace_state_tag(workspace_root),
        session_state_tag(session_id),
        workspace_state_tag(active_root),
    ))
}

fn workspace_touch_flag_path(store_dir: &Path, workspace_root: &Path, session_id: &str) -> PathBuf {
    store_dir.join(format!(
        "hook-touched-{}-{}.flag",
        workspace_state_tag(workspace_root),
        sanitize_slug(session_id)
    ))
}

/// Monotonically additive, permanent, race-free session disclosure taint partitioned by
/// `(session_id, workspace_root)` (R6-H2 + R7-H1 + R9-H1).
/// Persists BOTH a non-expiring exclusive flag file AND a permanent row in `sessions.db`'s
/// `session_disclosure_taint` table so taint survives concurrent `hook-state-*.json` saves AND
/// 7-day ephemeral cache pruning while keeping linked worktrees strictly isolated!
fn mark_foreign_flag(store_dir: &Path, workspace_root: &Path, session_id: &str) {
    let _ = fs::create_dir_all(store_dir);
    let path = foreign_touch_flag_path(store_dir, workspace_root, session_id);
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path);
    let ws_key = fc_core::canonical_workspace_key(workspace_root);
    if let Ok(sessions) = fc_core::SessionArchive::open(&store_dir.join("sessions.db")) {
        let _ = sessions.record_disclosure_taint(session_id, &ws_key, "foreign_workspace_activity");
    }
}

/// Records sibling-activity taint on `other_workspace_root` caused by activity in `active_root`,
/// isolated per linked worktree so touching linked worktree X taints Y without self-blocking X
/// (R6-H1 + R9-H1).
fn mark_sibling_taint_flag(
    store_dir: &Path,
    other_workspace_root: &Path,
    active_root: &Path,
    session_id: &str,
) {
    let _ = fs::create_dir_all(store_dir);
    let path = sibling_touch_flag_path(store_dir, other_workspace_root, active_root, session_id);
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path);
    let other_key = fc_core::canonical_workspace_key(other_workspace_root);
    let active_key = fc_core::canonical_workspace_key(active_root);
    let reason = format!("sibling_workspace:{active_key}");
    if let Ok(sessions) = fc_core::SessionArchive::open(&store_dir.join("sessions.db")) {
        let _ = sessions.record_disclosure_taint(session_id, &other_key, &reason);
    }
}

fn mark_touched_flag(store_dir: &Path, workspace_root: &Path, session_id: &str) {
    let _ = fs::create_dir_all(store_dir);
    let path = workspace_touch_flag_path(store_dir, workspace_root, session_id);
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path);
    let ws_key = fc_core::canonical_workspace_key(workspace_root);
    if let Ok(sessions) = fc_core::SessionArchive::open(&store_dir.join("sessions.db")) {
        let _ = sessions.record_workspace_touch(session_id, &ws_key);
    }
}

fn has_any_sibling_flag(
    store_dir: &Path,
    workspace_root: &Path,
    session_id: &str,
    exclude_active_root: Option<&Path>,
) -> bool {
    let prefix = format!(
        "hook-sibling.{}.{}.",
        workspace_state_tag(workspace_root),
        session_state_tag(session_id)
    );
    let excluded_tag = exclude_active_root.map(workspace_state_tag);
    let Ok(entries) = fs::read_dir(store_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        if let Some(rest) = s.strip_prefix(&prefix)
            && let Some(active_tag) = rest.strip_suffix(".flag")
            && !active_tag.is_empty()
            && !active_tag.contains('.')
        {
            if excluded_tag.as_deref() == Some(active_tag) {
                continue;
            }
            return true;
        }
    }
    false
}

fn has_foreign_flag(store_dir: &Path, workspace_root: &Path, session_id: &str) -> bool {
    if foreign_touch_flag_path(store_dir, workspace_root, session_id).is_file() {
        return true;
    }
    if has_any_sibling_flag(store_dir, workspace_root, session_id, None) {
        return true;
    }
    let db_path = store_dir.join("sessions.db");
    let ws_key = fc_core::canonical_workspace_key(workspace_root);
    db_path.is_file()
        && fc_core::SessionArchive::open_read_only(&db_path).is_ok_and(|s| {
            s.is_disclosure_tainted(session_id, &ws_key)
                .unwrap_or(false)
        })
}

/// Returns `true` iff `other_root` carries a foreign disclosure taint that was NOT caused solely
/// by sibling activity in `self_root` (R9-H1: allows `[X, Y]` Stop for X when Y was only
/// sibling-tainted by X, while still blocking if Y recorded independent foreign activity!).
fn has_non_self_sibling_foreign_taint(
    store_dir: &Path,
    other_root: &Path,
    self_root: &Path,
    session_id: &str,
) -> bool {
    if foreign_touch_flag_path(store_dir, other_root, session_id).is_file() {
        return true;
    }
    if has_any_sibling_flag(store_dir, other_root, session_id, Some(self_root)) {
        return true;
    }
    let db_path = store_dir.join("sessions.db");
    if !db_path.is_file() {
        return false;
    }
    let other_key = fc_core::canonical_workspace_key(other_root);
    let self_reason = format!(
        "sibling_workspace:{}",
        fc_core::canonical_workspace_key(self_root)
    );
    fc_core::SessionArchive::open_read_only(&db_path).is_ok_and(|s| {
        s.disclosure_taint_reason(session_id, &other_key)
            .ok()
            .flatten()
            .is_some_and(|r| r != self_reason)
    })
}

fn has_touched_flag(store_dir: &Path, workspace_root: &Path, session_id: &str) -> bool {
    if workspace_touch_flag_path(store_dir, workspace_root, session_id).is_file() {
        return true;
    }
    let db_path = store_dir.join("sessions.db");
    let ws_key = fc_core::canonical_workspace_key(workspace_root);
    db_path.is_file()
        && fc_core::SessionArchive::open_read_only(&db_path)
            .is_ok_and(|s| s.has_workspace_touch(session_id, &ws_key).unwrap_or(false))
}

fn prune_stale_hook_states(store_dir: &Path, workspace_root: &Path, active_session_id: &str) {
    let active_slug = sanitize_slug(active_session_id);
    let active_ws_tag = workspace_state_tag(workspace_root);
    let active_hook = format!("hook-state-{active_ws_tag}-{active_slug}.json");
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
        // R7-H1: Prune ONLY ephemeral brief/UI JSON caches — NEVER prune disclosure taint or
        // workspace-touch records, which must persist for the lifetime of the archived session!
        let is_ephemeral_json = (name_s.starts_with("hook-state-")
            || name_s.starts_with("shown-digests-"))
            && Path::new(name_s)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if !is_ephemeral_json {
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
    fn path(store_dir: &Path, workspace_root: &Path, session_id: &str) -> PathBuf {
        let ws_tag = workspace_state_tag(workspace_root);
        let slug = sanitize_slug(session_id);
        store_dir.join(format!("hook-state-{ws_tag}-{slug}.json"))
    }

    fn load(store_dir: &Path, workspace_root: &Path, session_id: &str) -> Self {
        let p = Self::path(store_dir, workspace_root, session_id);
        fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self, store_dir: &Path, workspace_root: &Path, session_id: &str) {
        use std::borrow::Cow;
        struct RedactedStrSlice<'a>(&'a [String]);
        impl serde::Serialize for RedactedStrSlice<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq as _;
                let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
                for item in self.0 {
                    seq.serialize_element(&fc_core::redact_secrets_cow(item))?;
                }
                seq.end()
            }
        }
        struct RedactedStrSet<'a>(&'a BTreeSet<String>);
        impl serde::Serialize for RedactedStrSet<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq as _;
                let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
                for item in self.0 {
                    seq.serialize_element(&fc_core::redact_secrets_cow(item))?;
                }
                seq.end()
            }
        }
        struct RedactedStrMap<'a>(&'a BTreeMap<String, String>);
        impl serde::Serialize for RedactedStrMap<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap as _;
                let mut map = serializer.serialize_map(Some(self.0.len()))?;
                for (k, v) in self.0 {
                    map.serialize_entry(
                        &fc_core::redact_secrets_cow(k),
                        &fc_core::redact_secrets_cow(v),
                    )?;
                }
                map.end()
            }
        }
        #[derive(Serialize)]
        struct RedactedHookStateView<'a> {
            onboarding_shown: bool,
            staged_grok_brief: Option<Cow<'a, str>>,
            staged_antigravity_updates: RedactedStrSlice<'a>,
            surfaced_files: RedactedStrSet<'a>,
            last_prompt: Option<Cow<'a, str>>,
            last_brief_digest: Option<Cow<'a, str>>,
            surfaced_risk_lenses: RedactedStrSet<'a>,
            edited_files: RedactedStrSet<'a>,
            prompt_l2_scouted: bool,
            stop_drain_reminded: bool,
            validation_gate_nudges: u8,
            known_task_ids: RedactedStrSet<'a>,
            active_streams: RedactedStrSet<'a>,
            initial_brief_delivered: bool,
            surfaced_entry_fps: RedactedStrMap<'a>,
            surfaced_task_fps: RedactedStrMap<'a>,
            surfaced_drifted_ids: RedactedStrSet<'a>,
            surfaced_claim_overlaps: RedactedStrSet<'a>,
            last_inline_stop_digest: Option<Cow<'a, str>>,
            turn_epoch: u64,
            last_inline_stop_epoch: u64,
            ever_touched_workspace: bool,
            foreign_workspace_touched: bool,
            inline_stop_confirmed_cumulative: bool,
            recent_inline_stop_events: RedactedStrSlice<'a>,
        }

        let _ = fs::create_dir_all(store_dir);
        let ws_tag = workspace_state_tag(workspace_root);
        let slug = sanitize_slug(session_id);
        let p = store_dir.join(format!("hook-state-{ws_tag}-{slug}.json"));
        // R3-H7 + R4-M1: Redact EVERY persisted string field and collection directly at the
        // serialization boundary with zero extra heap allocations when strings contain no secrets.
        let view = RedactedHookStateView {
            onboarding_shown: self.onboarding_shown,
            staged_grok_brief: self
                .staged_grok_brief
                .as_deref()
                .map(fc_core::redact_secrets_cow),
            staged_antigravity_updates: RedactedStrSlice(&self.staged_antigravity_updates),
            surfaced_files: RedactedStrSet(&self.surfaced_files),
            last_prompt: self.last_prompt.as_deref().map(fc_core::redact_secrets_cow),
            last_brief_digest: self
                .last_brief_digest
                .as_deref()
                .map(fc_core::redact_secrets_cow),
            surfaced_risk_lenses: RedactedStrSet(&self.surfaced_risk_lenses),
            edited_files: RedactedStrSet(&self.edited_files),
            prompt_l2_scouted: self.prompt_l2_scouted,
            stop_drain_reminded: self.stop_drain_reminded,
            validation_gate_nudges: self.validation_gate_nudges,
            known_task_ids: RedactedStrSet(&self.known_task_ids),
            active_streams: RedactedStrSet(&self.active_streams),
            initial_brief_delivered: self.initial_brief_delivered,
            surfaced_entry_fps: RedactedStrMap(&self.surfaced_entry_fps),
            surfaced_task_fps: RedactedStrMap(&self.surfaced_task_fps),
            surfaced_drifted_ids: RedactedStrSet(&self.surfaced_drifted_ids),
            surfaced_claim_overlaps: RedactedStrSet(&self.surfaced_claim_overlaps),
            last_inline_stop_digest: self
                .last_inline_stop_digest
                .as_deref()
                .map(fc_core::redact_secrets_cow),
            turn_epoch: self.turn_epoch,
            last_inline_stop_epoch: self.last_inline_stop_epoch,
            ever_touched_workspace: self.ever_touched_workspace,
            foreign_workspace_touched: self.foreign_workspace_touched,
            inline_stop_confirmed_cumulative: self.inline_stop_confirmed_cumulative,
            recent_inline_stop_events: RedactedStrSlice(&self.recent_inline_stop_events),
        };
        if let Ok(serialized) = serde_json::to_string(&view) {
            let tmp = store_dir.join(format!(
                ".hook-state-{ws_tag}-{slug}.tmp.{}",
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
            return Ok(neutral_allow_output(target, event_kind));
        }
        if is_plugin_install_dir(&cfg.workspace) {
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

/// Dedicated zero-local-AppRuntime hook path for trusted remote-mounted workspaces.
/// Never opens local `store.db`, never runs local projection import/export, and never falls back
/// to mutating local project SQLite on remote timeouts.
#[allow(clippy::too_many_arguments)]
fn handle_trusted_remote_hook(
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
        return Ok(neutral_allow_output(target, event_kind));
    }

    let Some(ref raw_url) = cfg.backend.url else {
        return Ok(neutral_allow_output(target, event_kind));
    };

    let mut state = SessionHookState::load(
        &cfg.workspace.store_dir,
        &cfg.workspace.workspace_root,
        session_id,
    );

    match event_kind {
        HookEventKind::SessionStart | HookEventKind::TurnStart => {
            if !has_knowledge && !has_tasks {
                return Ok(neutral_allow_output(target, event_kind));
            }
            let is_session_start = event_kind == HookEventKind::SessionStart;
            let prompt = extract_prompt_text(payload);
            if let Some(ref p_text) = prompt
                && !p_text.trim().is_empty()
            {
                state.last_prompt = Some(fc_core::redact_secrets(p_text));
            }
            if target == HookTarget::Grok && is_session_start {
                state.save(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
                return Ok(None);
            }
            if target == HookTarget::Antigravity && !is_session_start {
                let inv_num = payload
                    .get("invocationNum")
                    .or_else(|| payload.get("invocation_num"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if inv_num > 1 {
                    return Ok(Some("{}".to_string()));
                }
            }
            if !is_session_start {
                state.turn_epoch = state.turn_epoch.saturating_add(1);
            }
            let is_compaction_or_resume = is_compaction_or_resume_event(payload, raw_event_name);
            if is_compaction_or_resume {
                state.last_brief_digest = None;
                state.initial_brief_delivered = false;
            }
            let query_str = prompt.as_deref().unwrap_or("");
            let remote_attempt = crate::backend::RemoteSpaceAdapter::new(
                home.clone(),
                raw_url,
                cfg.layers.clone(),
                cfg.docs.enabled,
                std::time::Duration::from_millis(1_200),
            )
            .and_then(|mut rb| {
                use crate::backend::SpaceAdapter as _;
                rb.execute(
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
                )
            });

            let mut brief = if let Ok(out) = remote_attempt {
                let rb_text = out.as_json()["brief"].as_str().unwrap_or("").to_string();
                let rb_fp = format!("remote:{}", fc_core::short_sha256_hex(&rb_text));
                if delta_l0_enabled()
                    && !is_session_start
                    && !is_compaction_or_resume
                    && state.last_brief_digest.as_deref() == Some(rb_fp.as_str())
                {
                    state.save(
                        &cfg.workspace.store_dir,
                        &cfg.workspace.workspace_root,
                        session_id,
                    );
                    return Ok(neutral_allow_output(target, HookEventKind::TurnStart));
                }
                state.initial_brief_delivered = true;
                state.last_brief_digest = Some(rb_fp);
                rb_text
            } else {
                // Read-only warning on remote failure: NEVER fall back to opening local SQLite or
                // exporting stale local projections.
                format!(
                    "[fc_remote_warning] Remote workspace backend ({raw_url}) unreachable within 1200ms hook budget; local fallback suppressed to avoid stale split-brain state. Run `fireclick auth login --remote {raw_url}` or check connectivity."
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

            if target == HookTarget::Grok {
                state.staged_grok_brief =
                    Some(truncate_chars_safe(&brief, GROK_ADDITIONAL_CONTEXT_CAP));
                state.save(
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
            let target_paths = checked.in_workspace;
            let mut state_dirty = false;
            if (!target_paths.is_empty() || checked.touched_workspace_via_cmd)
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

            // Protect `.fireclick/config*.toml` from direct agent file-tool tampering.
            if mutating && cfg.guardrails.enforce_blocks {
                for rel_path in &target_paths {
                    if matches!(
                        rel_path.as_str(),
                        ".fireclick/config.toml" | ".fireclick/config.local.toml"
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
                }
            }

            // Evaluate machine-local global user Block guardrails read-only when enabled.
            if mutating
                && cfg.guardrails.enforce_blocks
                && cfg.memory.enforce_global_guardrails
                && !target_paths.is_empty()
                && cfg.workspace.user_store_db_path.is_file()
                && let Ok(user_store) =
                    fc_core::KnowledgeStore::open_read_only(&cfg.workspace.user_store_db_path)
                && let Ok(global_rules) = user_store.list_active_guardrail_rules()
            {
                for rel_path in &target_paths {
                    if let Some(rule) = global_rules.iter().find(|e| {
                        e.rule_effect == RuleEffect::Block && rule_matches_path(e, rel_path)
                    }) {
                        if state_dirty {
                            state.save(
                                &cfg.workspace.store_dir,
                                &cfg.workspace.workspace_root,
                                session_id,
                            );
                        }
                        let reason = format!(
                            "[fc_guardrail] Blocked edit to `{rel_path}` by rule `{}` ({}) [global user guardrail]: {}",
                            rule.id, rule.title, rule.body
                        );
                        return Ok(Some(format_deny_output(target, &reason)));
                    }
                }
            }

            if mutating && !target_paths.is_empty() {
                for rel_path in &target_paths {
                    if !rel_path.is_empty() {
                        state.edited_files.insert(rel_path.clone());
                        state_dirty = true;
                    }
                }
            }
            if state_dirty {
                state.save(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
            }

            // Deliver any staged Grok brief on the first PreToolUse.
            if target == HookTarget::Grok
                && let Some(staged) = state.staged_grok_brief.take()
            {
                state.save(
                    &cfg.workspace.store_dir,
                    &cfg.workspace.workspace_root,
                    session_id,
                );
                let capped = truncate_chars_safe(&staged, GROK_ADDITIONAL_CONTEXT_CAP);
                return Ok(Some(format_pre_tool_advisory_output(target, &capped)));
            }
            Ok(neutral_allow_output(target, HookEventKind::PreToolUse))
        }
        HookEventKind::PostToolUse => {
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
            let mut state_dirty = false;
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
            let stop_active = payload
                .get("stop_hook_active")
                .or_else(|| payload.get("stopHookActive"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if stop_active || !has_knowledge {
                return Ok(neutral_allow_output(target, HookEventKind::Stop));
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
                return Ok(neutral_allow_output(target, HookEventKind::Stop));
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

            let mut handled_by_transcript = false;
            if let Some(tp) = transcript_path {
                match sessions.ingest_transcript_incremental_with_remote_outbox(
                    build_meta(),
                    tp,
                    &ws_key,
                    &dest_url,
                ) {
                    Ok(inc) => {
                        if !inc.ingested_turns.is_empty()
                            || inc.cursor.turn_seq > 0
                            || inc.bytes_read > 0
                        {
                            handled_by_transcript = true;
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
                    }
                }
            }
            if !handled_by_transcript {
                let plan = resolve_inline_stop_new_turns(&sessions, session_id, payload, &state);
                if !plan.turns.is_empty() {
                    let event_key_opt = plan
                        .dedup_key
                        .as_deref()
                        .filter(|k| k.starts_with("evt:") || k.starts_with("epoch:"));
                    // R7-M1 + R8-M2: Claim `event_key` AND slice cumulative suffixes inside ONE
                    // `BEGIN IMMEDIATE` transaction alongside turn + outbox writes!
                    match sessions.ingest_inline_stop_with_remote_outbox(
                        build_meta(),
                        &plan.turns,
                        &ws_key,
                        &dest_url,
                        event_key_opt,
                        plan.commit_mode,
                    ) {
                        Ok(Some(_)) => {
                            record_inline_stop_commit(
                                &sessions,
                                session_id,
                                &mut state,
                                plan.dedup_key,
                                plan.confirmed_cumulative,
                            );
                            state.save(
                                &cfg.workspace.store_dir,
                                &cfg.workspace.workspace_root,
                                session_id,
                            );
                        }
                        Ok(None) => {}
                        Err(err) => {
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
            prune_stale_hook_states(
                &cfg.workspace.store_dir,
                &cfg.workspace.workspace_root,
                session_id,
            );
            if sessions
                .count_remote_outbox_by_status_for_workspace(&ws_key, "pending")
                .unwrap_or(0)
                > 0
            {
                spawn_detached_remote_outbox_drain(&cfg.workspace.workspace_root);
            }
            Ok(neutral_allow_output(target, HookEventKind::Stop))
        }
        HookEventKind::Unknown => Ok(neutral_allow_output(target, HookEventKind::Unknown)),
    }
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
    if !has_knowledge && !has_tasks && !has_workflow {
        return Ok(neutral_allow_output(target, event_kind));
    }

    let session_id = extract_session_id(payload);
    let mut state = SessionHookState::load(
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
            if !runtime.config.workspace.is_global_user() {
                let _ = runtime.store.record_prompt(Some(session_id), p_text);
            }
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
        state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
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
            state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
            return Ok(Some(format_antigravity_inject(&drained)));
        }
    }
    if !is_session_start {
        state.turn_epoch = state.turn_epoch.saturating_add(1);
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

    let is_trusted_remote = runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && runtime.config.backend.url.is_some();

    if !is_session_start
        && !is_trusted_remote
        && !runtime.config.workspace.is_global_user()
        && prompt.as_deref().is_some_and(|p| !p.trim().is_empty())
        && crate::runtime::exp_w12_stop_decision_capture_enabled()
    {
        close_session_auto_captured_needs_you(runtime, session_id);
    }

    if !is_trusted_remote
        && !runtime.config.workspace.is_global_user()
        && crate::runtime::exp_w12_correction_gate_enabled()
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
        state.save(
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
                let _ = runtime.sync_projection_after_write();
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
                state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
                return Ok(Some(format_antigravity_inject(
                    &staged_updates.join("\n\n"),
                )));
            }
            if needs_first_prompt_l2_scout {
                state.prompt_l2_scouted = true;
                state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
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
            state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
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
            state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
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
            if let Ok(out) = remote_attempt {
                let rb_text = out.as_json()["brief"].as_str().unwrap_or("").to_string();
                let rb_fp = format!("remote:{}", fc_core::short_sha256_hex(&rb_text));
                if delta_l0_enabled()
                    && !is_session_start
                    && !is_compaction_or_resume
                    && state.staged_antigravity_updates.is_empty()
                    && state.last_brief_digest.as_deref() == Some(rb_fp.as_str())
                {
                    state.save(
                        &runtime.config.workspace.store_dir,
                        &runtime.config.workspace.workspace_root,
                        session_id,
                    );
                    return Ok(neutral_allow_output(target, HookEventKind::TurnStart));
                }
                remote_brief_served = true;
                state.initial_brief_delivered = true;
                state.last_brief_digest = Some(rb_fp);
                rb_text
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

    if delta_l0_enabled() && !remote_brief_served {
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
        state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
        return Ok(None);
    }

    state.save(
        &runtime.config.workspace.store_dir,
        &runtime.config.workspace.workspace_root,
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

fn handle_pre_tool_use(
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
fn handle_pre_tool_use_inner(
    runtime: &mut AppRuntime,
    invocation_cwd: &Path,
    state: &mut SessionHookState,
    state_dirty: &mut bool,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    multi_workspace_roots: Option<&[PathBuf]>,
) -> Result<Option<String>, CliError> {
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
    let target_paths = checked.in_workspace;
    if (!target_paths.is_empty() || checked.touched_workspace_via_cmd)
        && !state.ever_touched_workspace
    {
        state.ever_touched_workspace = true;
        *state_dirty = true;
        if !runtime.config.workspace.is_global_user() {
            let ws_key = fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
            let ws_tag = fc_core::short_sha256_hex(&ws_key);
            let _ = fs::create_dir_all(&runtime.config.workspace.store_dir);
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(runtime.config.workspace.store_dir.join(format!(
                    "hook-touched-{ws_tag}-{}.flag",
                    sanitize_slug(session_id)
                )));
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

    // 0b. On trusted remote-mounted workspaces, still enforce machine-local global user Block
    // guardrails and deliver staged Grok briefs without touching local project SQLite.
    if runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
    {
        if mutating
            && runtime.config.guardrails.enforce_blocks
            && runtime.config.memory.enforce_global_guardrails
            && !target_paths.is_empty()
            && let Some(user_store) = runtime.open_user_store_read_only()
            && let Ok(global_rules) = user_store.list_active_guardrail_rules()
        {
            for rel_path in &target_paths {
                if let Some(rule) = global_rules
                    .iter()
                    .find(|e| e.rule_effect == RuleEffect::Block && rule_matches_path(e, rel_path))
                {
                    let reason = format!(
                        "[fc_guardrail] Blocked edit to `{rel_path}` by rule `{}` ({}) [global user guardrail]: {}",
                        rule.id, rule.title, rule.body
                    );
                    return Ok(Some(format_deny_output(target, &reason)));
                }
            }
        }
        if target == HookTarget::Grok
            && let Some(staged) = state.staged_grok_brief.take()
        {
            *state_dirty = true;
            let capped = truncate_chars_safe(&staged, GROK_ADDITIONAL_CONTEXT_CAP);
            return Ok(Some(format_pre_tool_advisory_output(target, &capped)));
        }
        return Ok(neutral_allow_output(target, HookEventKind::PreToolUse));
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
        *state_dirty = true;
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
                *state_dirty = true;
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
        return Ok(neutral_allow_output(target, HookEventKind::PreToolUse));
    }

    let joined = advisories.join("\n\n");
    if target == HookTarget::Antigravity {
        state.staged_antigravity_updates.push(joined);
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

fn handle_post_tool_use(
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
    let mut touch_dirty = false;
    if (!checked.in_workspace.is_empty() || checked.touched_workspace_via_cmd)
        && !state.ever_touched_workspace
    {
        state.ever_touched_workspace = true;
        touch_dirty = true;
        if !runtime.config.workspace.is_global_user() {
            let ws_key = fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
            let ws_tag = fc_core::short_sha256_hex(&ws_key);
            let _ = fs::create_dir_all(&runtime.config.workspace.store_dir);
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(runtime.config.workspace.store_dir.join(format!(
                    "hook-touched-{ws_tag}-{}.flag",
                    sanitize_slug(session_id)
                )));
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
        state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
        if live_intake_notices.is_empty() {
            return Ok(neutral_allow_output(target, HookEventKind::PostToolUse));
        }
        let combined = live_intake_notices.join("\n\n");
        return Ok(format_context_output(target, "PostToolUse", &combined));
    }

    let target_paths = checked.in_workspace;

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
                let _ = runtime.sync_projection_after_write();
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
        state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
        return Ok(neutral_allow_output(target, HookEventKind::PostToolUse));
    }

    let combined = notices.join("\n\n");
    if target == HookTarget::Antigravity {
        state.staged_antigravity_updates.push(combined);
        state.save(
            &runtime.config.workspace.store_dir,
            &runtime.config.workspace.workspace_root,
            session_id,
        );
        return Ok(Some("{}".to_string()));
    }

    state.save(
        &runtime.config.workspace.store_dir,
        &runtime.config.workspace.workspace_root,
        session_id,
    );
    Ok(format_context_output(target, "PostToolUse", &combined))
}

fn handle_stop(
    runtime: &mut AppRuntime,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    multi_workspace_ctx: Option<&MultiWorkspaceContext>,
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

    // GlobalUser (`~/.agents/fireclick/stores/user/`) is strictly curated: never run passive Stop
    // extraction, `Needs you` auto-capture, or L2 archival from unconfigured `$HOME`/scratch dirs.
    if runtime.config.workspace.is_global_user() {
        return neutral_allow_output(target, HookEventKind::Stop);
    }

    let is_trusted_remote = runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && runtime.config.backend.url.is_some();

    // Phase 15 bounded diff-SHA validation gate (`<= 2` nudges per session):
    // never fires on read-only turns (`edited_files.is_empty()`), Tier-0 trivial edits,
    // remote-mounted workspaces, or ephemeral subagent/critic stops.
    if !is_trusted_remote
        && crate::runtime::exp_p15_validation_gate_enabled()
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
                state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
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
    if !is_trusted_remote
        && crate::runtime::exp_r3_consensus_enabled()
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
    if !is_trusted_remote
        && crate::runtime::exp_r3_consensus_enabled()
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
            state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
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

    let mut remote_enqueued_atomically = false;
    let remote_push_url: Option<String> = if runtime.config.backend.mode
        == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && let Some(ref raw_url) = runtime.config.backend.url
    {
        match is_remote_stop_push_allowed(
            &runtime.config.workspace.workspace_root,
            &runtime.config.workspace.store_dir,
            state,
            multi_workspace_ctx,
            session_id,
        ) {
            Ok(()) => Some(fc_core::normalize_remote_base_url(raw_url)),
            Err(reason) => {
                append_remote_sync_error_log(
                    &runtime.config.workspace.store_dir,
                    &format!(
                        "blocked remote L2 push in handle_stop for session={session_id}: {reason}"
                    ),
                );
                None
            }
        }
    } else {
        None
    };

    let mut ingested_delta: Option<(usize, usize, Vec<TurnInput>)> = None;
    let mut handled_by_transcript = false;

    if let Some(tp) = transcript_path {
        if let Some(ref dest_url) = remote_push_url {
            let ws_key = fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
            if let Ok(res) = runtime
                .sessions
                .ingest_transcript_incremental_with_remote_outbox(
                    build_meta(),
                    tp,
                    &ws_key,
                    dest_url,
                )
                && (!res.ingested_turns.is_empty() || res.cursor.turn_seq > 0 || res.bytes_read > 0)
            {
                handled_by_transcript = true;
                if !res.ingested_turns.is_empty() {
                    remote_enqueued_atomically = true;
                    ingested_delta = Some((res.from_turn, res.to_turn, res.ingested_turns));
                }
            }
        } else if let Ok(res) = runtime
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
    }

    if !handled_by_transcript {
        let plan = resolve_inline_stop_new_turns(&runtime.sessions, session_id, payload, state);
        if !plan.turns.is_empty() {
            let event_key_opt = plan
                .dedup_key
                .as_deref()
                .filter(|k| k.starts_with("evt:") || k.starts_with("epoch:"));
            // R7-M1 + R8-M2: Claim `event_key` AND slice cumulative suffixes inside the SAME
            // `BEGIN IMMEDIATE` transaction as turn ingestion (+ remote outbox enqueue)!
            if let Some(ref dest_url) = remote_push_url {
                let ws_key =
                    fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
                if let Ok(Some((from_turn, to_turn, _))) =
                    runtime.sessions.ingest_inline_stop_with_remote_outbox(
                        build_meta(),
                        &plan.turns,
                        &ws_key,
                        dest_url,
                        event_key_opt,
                        plan.commit_mode,
                    )
                {
                    record_inline_stop_commit(
                        &runtime.sessions,
                        session_id,
                        state,
                        plan.dedup_key,
                        plan.confirmed_cumulative,
                    );
                    state.save(
                        &runtime.config.workspace.store_dir,
                        &runtime.config.workspace.workspace_root,
                        session_id,
                    );
                    remote_enqueued_atomically = true;
                    ingested_delta = Some((from_turn, to_turn, fc_core::redact_turns(&plan.turns)));
                }
            } else if let Ok(Some((from_turn, to_turn, redacted_turns))) =
                runtime.sessions.ingest_inline_stop_idempotent(
                    build_meta(),
                    &plan.turns,
                    event_key_opt,
                    plan.commit_mode,
                )
            {
                record_inline_stop_commit(
                    &runtime.sessions,
                    session_id,
                    state,
                    plan.dedup_key,
                    plan.confirmed_cumulative,
                );
                state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
                ingested_delta = Some((from_turn, to_turn, redacted_turns));
            }
        }
    }

    prune_stale_hook_states(
        &runtime.config.workspace.store_dir,
        &runtime.config.workspace.workspace_root,
        session_id,
    );

    if let Some((from_turn, to_turn, new_turns)) = ingested_delta {
        let _ = runtime.store.remove_active_session(session_id);
        let should_push_remote = remote_push_url.is_some();
        if should_push_remote && remote_enqueued_atomically {
            spawn_detached_remote_outbox_drain(&runtime.config.workspace.workspace_root);
            return neutral_allow_output(target, HookEventKind::Stop);
        }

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
            let redacted_turns = fc_core::redact_turns(&new_turns);
            let excerpt = fc_core::redact_secrets(&format_turns_excerpt(
                &redacted_turns,
                STOP_EXCERPT_MAX_CHARS,
            ));
            let redacted_title = sess_title.as_deref().map(fc_core::redact_secrets);
            if !excerpt.trim().is_empty() || should_push_remote {
                if should_push_remote {
                    if let Some(ref raw_url) = runtime.config.backend.url {
                        let dest_url = fc_core::normalize_remote_base_url(raw_url);
                        let ws_key = fc_core::canonical_workspace_key(
                            &runtime.config.workspace.workspace_root,
                        );
                        let _ = runtime.sessions.enqueue_remote_outbox(
                            &ws_key,
                            &dest_url,
                            session_id,
                            target.harness_id(),
                            redacted_title.as_deref(),
                            from_turn,
                            to_turn,
                            &redacted_turns,
                            None,
                        );
                        spawn_detached_remote_outbox_drain(
                            &runtime.config.workspace.workspace_root,
                        );
                    }
                } else {
                    let job = StopWorkerJob {
                        cwd: runtime.config.workspace.workspace_root.clone(),
                        session_id: session_id.to_string(),
                        from_turn,
                        to_turn,
                        transcript_excerpt: excerpt,
                        harness: Some(target.harness_id().to_string()),
                        title: redacted_title,
                        remote_turns: Vec::new(),
                        destination_url: None,
                        delivery_id: None,
                        seq: 0,
                    };
                    if runtime.config.llm.mode == LlmMode::Sync
                        || env_flag_truthy("FIRECLICK_SYNC_STOP")
                    {
                        let _ = execute_stop_job(runtime, &job);
                    } else {
                        spawn_detached_stop_worker(&runtime.config.workspace.store_dir, &job);
                    }
                }
            }
        }
    }

    if !skip_l1_extract && !is_trusted_remote && knowledge_v2_default_enabled() {
        let prev_defer = runtime.defer_projection_sync;
        runtime.defer_projection_sync = true;
        let _ = runtime.consolidate_agent_entries();
        runtime.defer_projection_sync = prev_defer;
    }

    // Wave 12 deterministic Stop decision auto-capture (zero LLM cost): preserves full-context
    // `Needs you` items (and overnight held decisions) in SQLite so context survives compaction and restarts.
    if !skip_l1_extract
        && !is_trusted_remote
        && crate::runtime::exp_w12_stop_decision_capture_enabled()
    {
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
    let raw = match fs::read_to_string(job_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(e) => return Err(CliError::Io(e)),
    };
    let job: StopWorkerJob = serde_json::from_str(&raw)?;
    let is_remote_job = job.destination_url.is_some() || !job.remote_turns.is_empty();

    if let Ok(home) = fc_core::FireclickHome::resolve()
        && let Ok(cfg) =
            fc_core::ResolvedConfig::load_for_home(&job.cwd, &home, &|k| env::var(k).ok())
    {
        if cfg.backend.mode == fc_core::BackendMode::Remote
            && cfg.backend.url_trusted
            && let Some(ref raw_url) = cfg.backend.url
        {
            let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
            let ws_key = fc_core::canonical_workspace_key(&cfg.workspace.workspace_root);
            if !job.remote_turns.is_empty() {
                let job_dest = job.destination_url.as_deref().map_or_else(
                    || fc_core::normalize_remote_base_url(raw_url),
                    fc_core::normalize_remote_base_url,
                );
                let _ = sessions.enqueue_remote_outbox(
                    &ws_key,
                    &job_dest,
                    &job.session_id,
                    job.harness.as_deref().unwrap_or("cli"),
                    job.title.as_deref(),
                    job.from_turn,
                    job.to_turn,
                    &job.remote_turns,
                    job.delivery_id.as_deref(),
                )?;
            }
            let _ = fs::remove_file(job_path);
            return drain_remote_outbox_for_cfg(&home, &cfg, raw_url);
        }

        if is_remote_job {
            let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
            let ws_key = fc_core::canonical_workspace_key(&cfg.workspace.workspace_root);
            if !job.remote_turns.is_empty() {
                let job_dest = job.destination_url.as_deref().map_or_else(
                    || "unknown-remote".to_string(),
                    fc_core::normalize_remote_base_url,
                );
                let _ = sessions.enqueue_remote_outbox(
                    &ws_key,
                    &job_dest,
                    &job.session_id,
                    job.harness.as_deref().unwrap_or("cli"),
                    job.title.as_deref(),
                    job.from_turn,
                    job.to_turn,
                    &job.remote_turns,
                    job.delivery_id.as_deref(),
                );
            }
            let reason = format!(
                "workspace {} is no longer a trusted remote mount (mode={:?})",
                cfg.workspace.workspace_root.display(),
                cfg.backend.mode
            );
            let _ = sessions.quarantine_all_pending_remote_outbox(&ws_key, &reason);
            let _ = fs::remove_file(job_path);
            append_remote_sync_error_log(&cfg.workspace.store_dir, &reason);
            return Err(CliError::Usage(format!(
                "[fc_remote_outbox] Quarantined remote L2 job: {reason}"
            )));
        }
    }

    let mut runtime = AppRuntime::open(&job.cwd)?;
    runtime.defer_projection_sync = true;
    let res = execute_stop_job(&mut runtime, &job);
    if res.is_ok() {
        let _ = fs::remove_file(job_path);
    }
    res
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

fn deliver_remote_outbox_row(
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

fn drain_remote_outbox_for_cfg(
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

fn append_remote_sync_error_log(store_dir: &Path, message: &str) {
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

pub fn execute_stop_job(runtime: &mut AppRuntime, job: &StopWorkerJob) -> Result<(), CliError> {
    let is_trusted_remote = runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && runtime.config.backend.url.is_some();

    if is_trusted_remote {
        if let Some(ref raw_url) = runtime.config.backend.url {
            let ws_key = fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
            if !job.remote_turns.is_empty() {
                let dest = job.destination_url.as_deref().map_or_else(
                    || fc_core::normalize_remote_base_url(raw_url),
                    fc_core::normalize_remote_base_url,
                );
                let _ = runtime.sessions.enqueue_remote_outbox(
                    &ws_key,
                    &dest,
                    &job.session_id,
                    job.harness.as_deref().unwrap_or("cli"),
                    job.title.as_deref(),
                    job.from_turn,
                    job.to_turn,
                    &job.remote_turns,
                    job.delivery_id.as_deref(),
                )?;
            }
            drain_remote_outbox_for_cfg(&runtime.home, &runtime.config, raw_url)?;
        }
        return Ok(());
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

/// Spawns a detached background worker to drain durable pending rows from `sessions.db`'s
/// `remote_l2_outbox`. Spawning is purely an optimization: durable rows stay safely committed in
/// SQLite even if process lookup or spawning fails (R3-H10, R2-M9).
fn spawn_detached_remote_outbox_drain(workspace_root: &Path) {
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let _ = Command::new(exe)
        .arg("worker")
        .arg("--drain-remote-outbox")
        .arg(workspace_root)
        .env("FIRECLICK_SUBPROCESS", "1")
        .env("FABRIKIT_KB_SUBPROCESS", "1")
        .env("FABRIKIT_PI_KB_SUBPROCESS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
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

#[derive(Debug, Clone, Default)]
struct MultiWorkspaceContext {
    roots: Vec<PathBuf>,
    has_unresolved_roots: bool,
    /// Roots explicitly declared by the harness payload (`workspacePaths` / `cwd` / `workspaceRoot`),
    /// kept distinct from CLI `--cwd` so mismatched Stop declarations can never bypass disclosure
    /// checks even after prior remote activity (R6-C1).
    payload_roots: Vec<PathBuf>,
    payload_has_unresolved_roots: bool,
}

impl MultiWorkspaceContext {
    fn is_multi(&self) -> bool {
        self.roots.len() > 1 || self.has_unresolved_roots
    }
}

/// Zero-subprocess physical workspace root resolver shared by routing, multi-workspace
/// normalization, and disclosure checks (R8-M4 + R9-C4 + R9-M2).
fn resolve_physical_workspace_root(dir: &Path, expanded_mounts: &[PathBuf]) -> PathBuf {
    fc_core::resolve_physical_workspace_root_fast(dir, expanded_mounts)
}

/// Collects all declared workspace roots across `explicit_cwd`, `workspacePaths`, `cwd`, and
/// `workspaceRoot`. Preserves raw whitespace-padded paths, separates payload-declared roots from
/// CLI `--cwd`, tracks unresolved/unmounted roots (R6-C1), and normalizes same-worktree
/// subdirectories (e.g. `/ws/A/src` -> `/ws/A`, R8-M4) with ZERO extra Git subprocesses (R9-M2)!
fn collect_session_workspace_roots(
    explicit_cwd: Option<&Path>,
    payload: &Value,
) -> MultiWorkspaceContext {
    let mut out = Vec::new();
    let mut payload_out = Vec::new();
    let mut has_unresolved_roots = false;
    let mut payload_has_unresolved_roots = false;

    if let Some(ec) = explicit_cwd
        && !is_plugin_install_dir_path(ec)
    {
        if ec.is_dir() {
            let canon = fs::canonicalize(ec).unwrap_or_else(|_| ec.to_path_buf());
            if !out.contains(&canon) {
                out.push(canon);
            }
        } else {
            has_unresolved_roots = true;
        }
    }

    let mut push_payload_raw = |raw: &str| {
        if raw.is_empty() || raw.chars().all(char::is_whitespace) {
            return;
        }
        let raw_pb = PathBuf::from(raw);
        let pb = if raw_pb.is_dir() {
            raw_pb
        } else {
            PathBuf::from(raw.trim())
        };
        if is_plugin_install_dir_path(&pb) {
            return;
        }
        if pb.is_dir() {
            let canon = fs::canonicalize(&pb).unwrap_or(pb);
            if !out.contains(&canon) {
                out.push(canon.clone());
            }
            if !payload_out.contains(&canon) {
                payload_out.push(canon);
            }
        } else {
            has_unresolved_roots = true;
            payload_has_unresolved_roots = true;
        }
    };

    if let Some(arr) = payload.get("workspacePaths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_payload_raw(s);
            }
        }
    }
    for key in ["cwd", "workspaceRoot"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            push_payload_raw(s);
        }
    }

    // R8-M4 + R9-M2: When >=2 distinct canonical directories appear, normalize them via the
    // zero-subprocess pure-filesystem resolver (`resolve_physical_workspace_root_fast`) reading
    // `[mounts]` at most ONCE so same-worktree subdirectories collapse with 0 extra `git` forks!
    if out.len() > 1 {
        let expanded_mounts = fc_core::FireclickHome::resolve()
            .map_or_default(|h| fc_core::load_expanded_mount_roots(&h, &|k| env::var(k).ok()));
        let mut norm_out = Vec::with_capacity(out.len());
        let mut mapped_cache: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
        for p in out {
            let phys = resolve_physical_workspace_root(&p, &expanded_mounts);
            mapped_cache.insert(p, phys.clone());
            if !norm_out.contains(&phys) {
                norm_out.push(phys);
            }
        }
        out = norm_out;
        let mut norm_payload = Vec::with_capacity(payload_out.len());
        for p in payload_out {
            let phys = mapped_cache
                .get(&p)
                .cloned()
                .unwrap_or_else(|| resolve_physical_workspace_root(&p, &expanded_mounts));
            if !norm_payload.contains(&phys) {
                norm_payload.push(phys);
            }
        }
        payload_out = norm_payload;
    }

    MultiWorkspaceContext {
        roots: collapse_worktree_container_roots(out),
        has_unresolved_roots,
        payload_roots: collapse_worktree_container_roots(payload_out),
        payload_has_unresolved_roots,
    }
}

fn mark_foreign_workspace_touched_on_roots(roots: &[PathBuf], session_id: &str) {
    let Ok(home) = fc_core::FireclickHome::resolve() else {
        return;
    };
    for root in roots {
        let Ok(cfg) = fc_core::ResolvedConfig::load_for_home(root, &home, &|k| env::var(k).ok())
        else {
            continue;
        };
        if cfg.workspace.is_global_user() {
            continue;
        }
        mark_foreign_flag(
            &cfg.workspace.store_dir,
            &cfg.workspace.workspace_root,
            session_id,
        );
        let mut st = SessionHookState::load(
            &cfg.workspace.store_dir,
            &cfg.workspace.workspace_root,
            session_id,
        );
        if !st.foreign_workspace_touched {
            st.foreign_workspace_touched = true;
            st.save(
                &cfg.workspace.store_dir,
                &cfg.workspace.workspace_root,
                session_id,
            );
        }
    }
}

/// Marks a race-free sibling-workspace taint on every OTHER attached remote workspace whenever a
/// multi-workspace tool hook routes to `active_root` (R6-H1 + R6-H2 + R8-M4 + R9-H1).
/// Keyed by `(session_id, other_workspace_root)` with reason `"sibling_workspace:<active_root>"`
/// so two linked Git worktrees X and Y sharing one `store_dir`/`sessions.db` NEVER self-taint X
/// while still blocking Y (and blocking X if Y is also touched or independently tainted)!
fn mark_foreign_on_other_remote_roots(roots: &[PathBuf], active_root: &Path, session_id: &str) {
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
fn is_remote_stop_push_allowed(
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

/// Matches a resolved path to the deepest attached workspace root in `roots` that ACTUALLY owns
/// the path under [`fc_core::is_path_owned_by_workspace`] (R9-C4: a file inside an unattached
/// nested child workspace beneath a parent root will NOT falsely attribute to the parent!).
fn match_resolved_path_to_workspace_roots(
    norm: &Path,
    roots: &[PathBuf],
    expanded_mounts: &[PathBuf],
) -> Option<PathBuf> {
    let mut best: Option<(usize, PathBuf)> = None;
    for root in roots {
        let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if (norm == canon_root || norm.starts_with(&canon_root))
            && fc_core::is_path_owned_by_workspace(norm, &canon_root, expanded_mounts)
        {
            let depth = canon_root.components().count();
            if best.as_ref().is_none_or(|(d, _)| depth > *d) {
                best = Some((depth, root.clone()));
            }
        }
    }
    best.map(|(_, r)| r)
}

fn match_path_to_workspace_roots(
    raw: &str,
    roots: &[PathBuf],
    expanded_mounts: &[PathBuf],
) -> Option<PathBuf> {
    let pb = PathBuf::from(raw);
    if !pb.is_absolute() {
        return None;
    }
    let norm = resolve_path_kernel_like(Path::new("/"), &pb);
    match_resolved_path_to_workspace_roots(&norm, roots, expanded_mounts)
}

fn infer_workspace_from_tool_payload(payload: &Value, roots: &[PathBuf]) -> MultiRootMatch {
    let tool_args = extract_tool_args(payload);
    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let expanded_mounts = fc_core::FireclickHome::resolve()
        .map_or_default(|h| fc_core::load_expanded_mount_roots(&h, &|k| env::var(k).ok()));

    // R8-C1 + R8-C3 + R11-C3: Use the single explicit execution-directory extractor (`payload.cwd`,
    // never workspace attachment metadata) BEFORE multi-root routing!
    let payload_exec_cwd = extract_explicit_exec_cwd(payload);
    let tool_workdir = extract_tool_workdir(tool_args);
    let effective_exec_cwd: Option<PathBuf> =
        match (tool_workdir.as_deref(), payload_exec_cwd.as_deref()) {
            (Some(twd), Some(pcwd)) => Some(resolve_path_kernel_like(pcwd, twd)),
            (Some(twd), None) if twd.is_absolute() => {
                Some(resolve_path_kernel_like(Path::new("/"), twd))
            }
            (None, Some(pcwd)) if pcwd.is_absolute() => {
                Some(resolve_path_kernel_like(Path::new("/"), pcwd))
            }
            _ => None,
        };

    // R9-C1: Reject mixed attributable + unattributable operands! If `tool_workdir` or `payload.cwd`
    // is declared, it must resolve cleanly into an attached root; if ANY structured path operand
    // cannot be attributed (e.g. relative path without execution base, or path outside all roots /
    // inside a nested unattached workspace), IMMEDIATELY return `MultiRootMatch::Ambiguous`!
    let mut matched: Option<PathBuf> = None;
    let mut merge_match = |root: PathBuf| -> bool {
        match &matched {
            None => {
                matched = Some(root);
                true
            }
            Some(prev) if prev == &root => true,
            Some(_) => false,
        }
    };

    if tool_workdir.is_some() {
        let Some(ref base) = effective_exec_cwd else {
            return MultiRootMatch::Ambiguous;
        };
        let Some(root) = match_resolved_path_to_workspace_roots(base, roots, &expanded_mounts)
        else {
            return MultiRootMatch::Ambiguous;
        };
        if !merge_match(root) {
            return MultiRootMatch::Ambiguous;
        }
    }

    for raw in &raw_paths {
        let p = Path::new(raw);
        let root_opt = if p.is_absolute() {
            match_path_to_workspace_roots(raw, roots, &expanded_mounts)
        } else if let Some(ref base) = effective_exec_cwd {
            let resolved = resolve_path_kernel_like(base, p);
            match_resolved_path_to_workspace_roots(&resolved, roots, &expanded_mounts)
        } else {
            None
        };
        let Some(root) = root_opt else {
            // R9-C1: Never silently ignore an unattributable operand just because another operand
            // matched an attached workspace!
            return MultiRootMatch::Ambiguous;
        };
        if !merge_match(root) {
            return MultiRootMatch::Ambiguous;
        }
    }

    // Also inspect shell command strings (`CommandLine` / `command` / `cmd`).
    let cmd_opt = extract_cmd_string_from_args(tool_args);
    if let Some(ref cmd_str) = cmd_opt {
        if let Some(ref base) = effective_exec_cwd {
            let Some(base_root) =
                match_resolved_path_to_workspace_roots(base, roots, &expanded_mounts)
            else {
                return MultiRootMatch::Ambiguous;
            };
            if !merge_match(base_root) {
                return MultiRootMatch::Ambiguous;
            }
            // Check whether `cmd_str` mentions any OTHER attached root.
            for root in roots {
                if matched.as_ref() == Some(root) {
                    continue;
                }
                let root_s = root.to_string_lossy();
                if !root_s.is_empty() && cmd_str.contains(root_s.as_ref()) {
                    return MultiRootMatch::Ambiguous;
                }
            }
        } else {
            // Without a declared execution directory in a multi-workspace session, a shell command
            // is ONLY uniquely attributable if it hits exactly ONE attached root AND has zero
            // relative/dynamic/directory-changing operands that depend on an unknown cwd!
            let mut cmd_hits = Vec::new();
            for root in roots {
                let root_s = root.to_string_lossy();
                if !root_s.is_empty() && cmd_str.contains(root_s.as_ref()) {
                    cmd_hits.push(root.clone());
                }
            }
            if cmd_hits.len() != 1
                || shell_command_has_unanchored_operands(cmd_str, &cmd_hits[0], &expanded_mounts)
            {
                return MultiRootMatch::Ambiguous;
            }
            if !merge_match(cmd_hits.remove(0)) {
                return MultiRootMatch::Ambiguous;
            }
        }
    }

    if let Some(root) = matched {
        return MultiRootMatch::Unique(root);
    }

    // If an explicit execution directory (`payload.cwd`) matches a unique attached root,
    // attribute the tool event to that root instead of dropping it silently (R8-C1).
    if let Some(ref base) = effective_exec_cwd {
        return match match_resolved_path_to_workspace_roots(base, roots, &expanded_mounts) {
            Some(root) => MultiRootMatch::Unique(root),
            None => MultiRootMatch::Ambiguous,
        };
    }

    if !raw_paths.is_empty() || cmd_opt.is_some() || tool_workdir.is_some() {
        return MultiRootMatch::Ambiguous;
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
        let _ = runtime.sync_projection_after_write();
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
        let _ = runtime.sync_projection_after_write();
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
        let _ = runtime.sync_projection_after_write();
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
    let (edited, touched, _) =
        inspect_multi_workspace_session_activity_ext(roots, session_id, None);
    (edited, touched)
}

fn inspect_multi_workspace_session_activity_ext(
    roots: &[PathBuf],
    session_id: &str,
    target_self: Option<&Path>,
) -> (Vec<PathBuf>, Vec<PathBuf>, bool) {
    let Ok(home) = fc_core::FireclickHome::resolve() else {
        return (Vec::new(), Vec::new(), false);
    };
    let canon_target = target_self.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let mut edited = Vec::new();
    let mut touched = Vec::new();
    let mut any_foreign = false;
    for root in roots {
        let (store_dir, ws_root) =
            fc_core::ResolvedConfig::load_for_home(root, &home, &|k| env::var(k).ok()).map_or_else(
                |_| {
                    let res = fc_core::WorkspaceResolution::resolve(root, &home);
                    (res.store_dir, res.workspace_root)
                },
                |cfg| (cfg.workspace.store_dir, cfg.workspace.workspace_root),
            );
        let canon_ws = fs::canonicalize(&ws_root).unwrap_or(ws_root);
        let state = SessionHookState::load(&store_dir, &canon_ws, session_id);
        let root_has_foreign = match canon_target.as_deref() {
            Some(self_ws) if canon_ws != self_ws => {
                state.foreign_workspace_touched
                    || has_non_self_sibling_foreign_taint(
                        &store_dir, &canon_ws, self_ws, session_id,
                    )
            }
            _ => {
                state.foreign_workspace_touched
                    || has_foreign_flag(&store_dir, &canon_ws, session_id)
            }
        };
        if root_has_foreign {
            any_foreign = true;
        }
        if !state.edited_files.is_empty() {
            edited.push(root.clone());
            touched.push(root.clone());
        } else if !state.surfaced_files.is_empty()
            || state.ever_touched_workspace
            || has_touched_flag(&store_dir, &canon_ws, session_id)
        {
            touched.push(root.clone());
        }
    }
    (edited, touched, any_foreign)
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

/// Extracts ONLY an explicitly declared execution directory (`payload.cwd`), keeping workspace
/// attachment metadata (`workspacePaths`, `workspaceRoot`) strictly separate so a singleton
/// `workspacePaths: ["/A"]` can NEVER override an explicit `--cwd /A/sub` invocation directory
/// (R11-C3).
fn extract_explicit_exec_cwd(payload: &Value) -> Option<PathBuf> {
    let s = payload.get("cwd").and_then(Value::as_str)?;
    if s.is_empty() || s.chars().all(char::is_whitespace) {
        return None;
    }
    let raw_pb = PathBuf::from(s);
    if raw_pb.is_dir() {
        Some(raw_pb)
    } else {
        Some(PathBuf::from(s.trim()))
    }
}

fn extract_hook_cwd(payload: &Value) -> Option<PathBuf> {
    let to_path = |s: &str| -> Option<PathBuf> {
        if s.is_empty() || s.chars().all(char::is_whitespace) {
            return None;
        }
        let raw_pb = PathBuf::from(s);
        if raw_pb.is_dir() {
            Some(raw_pb)
        } else {
            Some(PathBuf::from(s.trim()))
        }
    };
    for key in ["cwd", "workspaceRoot"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str)
            && let Some(pb) = to_path(s)
        {
            return Some(pb);
        }
    }
    if let Some(first) = payload
        .get("workspacePaths")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        && let Some(pb) = to_path(first)
    {
        return Some(pb);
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

struct WorkspaceToolPaths {
    in_workspace: Vec<String>,
    saw_foreign_path: bool,
    touched_workspace_via_cmd: bool,
}

/// Resolves `raw` relative to `base` walking components left-to-right: resolves symlinks on
/// every existing prefix AND collapses `..` components before checking containment so neither
/// `/ws/A/../B/private.txt`, `/ws/A/symlink_to_B/private.txt`, nor relative `../B/private.txt`
/// can bypass workspace containment (R6-C2).
fn resolve_path_kernel_like(base: &Path, raw: &Path) -> PathBuf {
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

fn is_benign_system_shell_path(resolved: &Path) -> bool {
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

fn extract_cmd_string_from_args(tool_args: &Value) -> Option<String> {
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
struct ShellToken {
    text: String,
    is_redir_target: bool,
    is_heredoc_delim: bool,
    was_quoted: bool,
    has_non_home_dollar: bool,
    has_ansic_quote: bool,
    has_unquoted_glob: bool,
    has_unquoted_brace: bool,
    has_unquoted_tilde: bool,
}

#[derive(Debug)]
struct ParsedShell {
    segments: Vec<Vec<ShellToken>>,
    has_subshell: bool,
    has_heredoc: bool,
    has_extglob: bool,
}

fn is_literal_home_var_at_start(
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

fn is_bash_named_fd_token(tok: &str) -> bool {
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
fn split_shell_items(cmd: &str) -> ParsedShell {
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
const UNANCHORED_SAFE_PATH_COMMANDS: &[&str] = &[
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

fn is_clean_absolute_unanchored_path(s: &str) -> bool {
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
fn shell_command_has_unanchored_operands(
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
fn extract_tool_workdir(tool_args: &Value) -> Option<PathBuf> {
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

fn is_posix_env_var_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn expand_shell_home_or_path(raw: &str, home_dir: Option<&Path>) -> Option<PathBuf> {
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
fn push_shell_token_candidates(raw_tok: &str, seg_base: &Path, out: &mut Vec<String>) {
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
fn expand_shell_braces(input: &str, limit: usize) -> Option<Vec<String>> {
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
fn glob_component_matches(pattern: &str, name: &str) -> bool {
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

fn walk_glob_components(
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
fn inspect_glob_path_candidate(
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
fn inspect_single_path_candidate(
    candidate_str: &str,
    tok: &ShellToken,
    seg_base: &Path,
    home_dir: Option<&Path>,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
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
fn inspect_shell_command_segments(
    cmd: &str,
    initial_base: &Path,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    depth: u8,
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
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
fn inspect_tool_workspace_paths(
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
        );
    }

    WorkspaceToolPaths {
        in_workspace,
        saw_foreign_path,
        touched_workspace_via_cmd,
    }
}

/// Returns `Some(rel_path)` iff `candidate` resolves strictly inside `canon_ws` AND is owned by
/// `canon_ws` (not inside any nested child workspace) AFTER expanding all `..` segments and
/// symlinks with zero whitespace trimming on structured path arguments (R6-C2 + R7-C2 + R7-H5 +
/// R8-H1 + R9-C4).
fn relativize_to_workspace_checked(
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
                // R7-H5 + R8-H1: Preserve EVERY non-empty structured filesystem path byte-for-byte
                // (including trailing-space and whitespace-only Unix filenames like `" "`)!
                if let Some(s) = map.get(key).and_then(Value::as_str)
                    && !s.is_empty()
                {
                    out.push(s.to_string());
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

enum InlineStopTurns {
    Empty,
    Cumulative(Vec<TurnInput>),
    MessagesAuto(Vec<TurnInput>),
    Incremental(Vec<TurnInput>),
}

fn extract_inline_stop_event_id(payload: &Value) -> Option<String> {
    // R6-M8: Only accept genuine stable event/turn/message/request/response/step IDs as
    // idempotency keys — NEVER volatile delivery timestamps (`timestamp`/`created_at`) that
    // change on retries of an already-committed cumulative payload.
    for key in [
        "event_id",
        "eventId",
        "turn_id",
        "turnId",
        "message_id",
        "messageId",
        "request_id",
        "requestId",
        "response_id",
        "responseId",
        "step_id",
        "stepId",
    ] {
        if let Some(v) = payload.get(key) {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(format!("{key}:{s}"));
            }
            if let Some(n) = v.as_i64() {
                return Some(format!("{key}:{n}"));
            }
            if let Some(n) = v.as_u64() {
                return Some(format!("{key}:{n}"));
            }
        }
    }
    None
}

fn record_inline_stop_commit(
    sessions: &fc_core::SessionArchive,
    session_id: &str,
    state: &mut SessionHookState,
    dedup_key: Option<String>,
    confirmed_cumulative: bool,
) {
    if confirmed_cumulative {
        state.inline_stop_confirmed_cumulative = true;
    }
    if let Some(key) = dedup_key {
        if key.starts_with("evt:") {
            // R6-M2: Persist committed event ID durably in `sessions.db` with zero 32-event cap!
            let _ = sessions.record_inline_stop_event(session_id, &key);
            if !state.recent_inline_stop_events.contains(&key) {
                if state.recent_inline_stop_events.len() >= 32 {
                    state.recent_inline_stop_events.remove(0);
                }
                state.recent_inline_stop_events.push(key.clone());
            }
        }
        state.last_inline_stop_digest = Some(key);
    }
    state.last_inline_stop_epoch = state.turn_epoch;
}

fn collect_inline_stop_turns(payload: &Value, fallback_prompt: Option<&str>) -> InlineStopTurns {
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
            let mode_str = payload
                .get("messages_mode")
                .or_else(|| payload.get("messagesMode"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());
            let explicit_incremental = payload
                .get("incremental")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || mode_str.as_deref() == Some("incremental")
                || payload.get("hook_event_name").and_then(Value::as_str) == Some("agent_end");
            let explicit_cumulative = mode_str.as_deref() == Some("cumulative");
            if explicit_incremental {
                return InlineStopTurns::Incremental(parsed);
            }
            if explicit_cumulative {
                return InlineStopTurns::Cumulative(parsed);
            }
            return InlineStopTurns::MessagesAuto(parsed);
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
    if fallback.is_empty() {
        InlineStopTurns::Empty
    } else {
        InlineStopTurns::Incremental(fallback)
    }
}

struct InlineStopCommitPlan {
    turns: Vec<TurnInput>,
    dedup_key: Option<String>,
    confirmed_cumulative: bool,
    commit_mode: fc_core::InlineStopCommitMode,
}

/// Resolves an inline Stop payload into a transactional commit plan whose cumulative/prefix
/// slicing executes INSIDE `BEGIN IMMEDIATE` (R8-M2), so concurrent overlapping cumulative Stops
/// with distinct event IDs can never duplicate turns or outbox rows!
fn resolve_inline_stop_new_turns(
    sessions: &fc_core::SessionArchive,
    session_id: &str,
    payload: &Value,
    state: &SessionHookState,
) -> InlineStopCommitPlan {
    let empty_plan = |confirmed: bool| InlineStopCommitPlan {
        turns: Vec::new(),
        dedup_key: None,
        confirmed_cumulative: confirmed,
        commit_mode: fc_core::InlineStopCommitMode::Incremental,
    };
    let event_id = extract_inline_stop_event_id(payload);
    let compute_incremental_dedup = |redacted: &[TurnInput]| -> Option<String> {
        if let Some(ref eid) = event_id {
            return Some(format!("evt:{eid}"));
        }
        let digest =
            serde_json::to_string(redacted).map_or_default(|s| fc_core::short_sha256_hex(&s));
        if digest.is_empty() {
            return None;
        }
        if state.turn_epoch > 0 {
            Some(format!("epoch:{}:{digest}", state.turn_epoch))
        } else {
            Some(format!("digest:{digest}"))
        }
    };
    let is_committed_event = |key: &Option<String>| -> bool {
        let Some(k) = key.as_deref() else {
            return false;
        };
        state.last_inline_stop_digest.as_deref() == Some(k)
            || (k.starts_with("evt:")
                && (state.recent_inline_stop_events.iter().any(|e| e == k)
                    || sessions
                        .has_inline_stop_event(session_id, k)
                        .unwrap_or(false)))
    };

    match collect_inline_stop_turns(payload, state.last_prompt.as_deref()) {
        InlineStopTurns::Empty => empty_plan(false),
        InlineStopTurns::Cumulative(inline_turns) => {
            let redacted_all = fc_core::redact_turns(&inline_turns);
            let key = compute_incremental_dedup(&redacted_all);
            if event_id.is_some() && is_committed_event(&key) {
                return empty_plan(true);
            }
            // R8-M2: Pass the FULL cumulative snapshot and let `BEGIN IMMEDIATE` slice against
            // `live_existing` atomically so concurrent cumulative Stops never duplicate overlaps!
            InlineStopCommitPlan {
                turns: redacted_all,
                dedup_key: key,
                confirmed_cumulative: true,
                commit_mode: fc_core::InlineStopCommitMode::Cumulative,
            }
        }
        InlineStopTurns::MessagesAuto(inline_turns) => {
            let redacted_all = fc_core::redact_turns(&inline_turns);
            let key = compute_incremental_dedup(&redacted_all);
            if event_id.is_some() && is_committed_event(&key) {
                return empty_plan(state.inline_stop_confirmed_cumulative);
            }
            let existing_count = sessions.session_turn_count(session_id).unwrap_or(0);
            if existing_count == 0 {
                return InlineStopCommitPlan {
                    turns: redacted_all,
                    dedup_key: key,
                    confirmed_cumulative: false,
                    commit_mode: fc_core::InlineStopCommitMode::AutoPrefixSlice {
                        confirmed_cumulative: false,
                    },
                };
            }
            let prefix_matches = sessions
                .turns_match_stored_prefix(session_id, &inline_turns)
                .unwrap_or(false);
            if inline_turns.len() > existing_count && prefix_matches {
                return InlineStopCommitPlan {
                    turns: redacted_all,
                    dedup_key: key,
                    confirmed_cumulative: true,
                    commit_mode: fc_core::InlineStopCommitMode::AutoPrefixSlice {
                        confirmed_cumulative: true,
                    },
                };
            }
            if prefix_matches && inline_turns.len() <= existing_count {
                if state.inline_stop_confirmed_cumulative
                    || inline_turns.len() < existing_count
                    || inline_turns.len() > 2
                {
                    return empty_plan(state.inline_stop_confirmed_cumulative);
                }
                let new_epoch = state.turn_epoch > state.last_inline_stop_epoch;
                let new_event = event_id.is_some() && !is_committed_event(&key);
                if !new_epoch && !new_event {
                    return empty_plan(false);
                }
            } else if is_committed_event(&key) {
                return empty_plan(state.inline_stop_confirmed_cumulative);
            }
            InlineStopCommitPlan {
                turns: redacted_all,
                dedup_key: key,
                confirmed_cumulative: state.inline_stop_confirmed_cumulative,
                commit_mode: fc_core::InlineStopCommitMode::AutoPrefixSlice {
                    confirmed_cumulative: state.inline_stop_confirmed_cumulative,
                },
            }
        }
        InlineStopTurns::Incremental(inc_turns) => {
            let redacted = fc_core::redact_turns(&inc_turns);
            let key = compute_incremental_dedup(&redacted);
            if is_committed_event(&key) {
                return empty_plan(false);
            }
            InlineStopCommitPlan {
                turns: redacted,
                dedup_key: key,
                confirmed_cumulative: false,
                commit_mode: fc_core::InlineStopCommitMode::Incremental,
            }
        }
    }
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

    #[test]
    fn unicode_shell_tokens_never_panic_during_attribution_or_containment() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root_a = tmp.path().join("ws-a");
        let root_b = tmp.path().join("ws-b");
        fs::create_dir_all(&root_a).expect("mkdir a");
        fs::create_dir_all(&root_b).expect("mkdir b");
        let roots = vec![root_a.clone(), root_b];
        let abs_a = root_a.join("README.md");

        let unicode_cases = [
            format!("cat -é {}", abs_a.display()),
            format!("grep -é/x {}", abs_a.display()),
            format!("grep -🔥/x {}", abs_a.display()),
            format!("grep -Finf日本語/file {}", abs_a.display()),
            format!("cat --opt=café {}", abs_a.display()),
            format!("cd café && false && cd naïve; cat -ü {}", abs_a.display()),
            "bash -lc 'cat -é -🔥 --=ü 👩‍💻/x'".to_string(),
            "-é".to_string(),
            "-🔥".to_string(),
            "-aé".to_string(),
            "-éa/b".to_string(),
            "ENV_VAR=café/x cat -ü".to_string(),
        ];

        for cmd in &unicode_cases {
            let _ = shell_command_has_unanchored_operands(cmd, &root_a, &[]);
            let mut cands = Vec::new();
            for tokens in split_shell_items(cmd).segments {
                for tok in tokens {
                    push_shell_token_candidates(&tok.text, &root_a, &mut cands);
                }
            }
            let payload = json!({
                "hook_event_name": "PostToolUse",
                "session_id": "unicode-test",
                "workspacePaths": [roots[0].display().to_string(), roots[1].display().to_string()],
                "tool_name": "Bash",
                "tool_input": { "command": cmd }
            });
            let _ = infer_workspace_from_tool_payload(&payload, &roots);
            let _ = inspect_tool_workspace_paths(
                &root_a,
                &root_a,
                None,
                &payload["tool_input"],
                Some(&roots),
                &[],
            );
        }

        // Control: `-n` single ASCII flag with absolute file in A stays uniquely attributable;
        // relative executables, nested `sh -c`, CWD-scanning `grep -r`, globs, and Zsh `< 123>`
        // MUST all be rejected as unanchored!
        assert!(!shell_command_has_unanchored_operands(
            &format!("cat -n {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(!shell_command_has_unanchored_operands(
            &format!("cat 2>/dev/null {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("grep -fpatterns {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("cat -é {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("cat -- -n {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("cat < -n; cat {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("ls; cat {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("grep -f -n {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("ls < {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("ls -l < {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("< {} ls", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("cat 123 < {} {}", abs_a.display(), abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("cat '123'<{} {}", abs_a.display(), abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("cat \\123<{} {}", abs_a.display(), abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("cat < 123>/dev/null {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("./run.sh {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("sh -c '/bin/cat {}; cat private.txt'", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("grep -r {}", abs_a.display()),
            &root_a,
            &[],
        ));
        assert!(shell_command_has_unanchored_operands(
            &format!("cat {}/*.txt", root_a.display()),
            &root_a,
            &[],
        ));
        // R16-M1 & R16-L1: brace-embedded non-default tilde and Bash 3.2/4+ padded range!
        let mut saw_foreign_brace_tilde = false;
        let mut touched_brace_tilde = false;
        inspect_shell_command_segments(
            "cat {~-,.}/private.txt",
            &root_a,
            &root_a,
            &[],
            0,
            &mut saw_foreign_brace_tilde,
            &mut touched_brace_tilde,
        );
        assert!(saw_foreign_brace_tilde);
        let padded_expanded = expand_shell_braces("b32_{01..02}", 64).expect("brace range");
        assert!(padded_expanded.contains(&"b32_01".to_string()));
        assert!(padded_expanded.contains(&"b32_1".to_string()));
        assert!(padded_expanded.contains(&"b32_02".to_string()));
        assert!(padded_expanded.contains(&"b32_2".to_string()));
    }
}
