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
mod stop_worker;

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

/// Strictly typed staging metadata regenerated from live verified `SKILL.md` bytes at delivery
/// time — ZERO independently serialized skill prose is persisted on disk (R26-H4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum StagedSkillPayload {
    Tier1 {
        reason: String,
        max_total_chars: usize,
    },
    Tier2 {
        score_hundredths: u8,
    },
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
        session_state_tag(session_id)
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
        session_state_tag(session_id)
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
    let active_tag = session_state_tag(active_session_id);
    let active_ws_tag = workspace_state_tag(workspace_root);
    let active_hook = format!("hook-state-{active_ws_tag}-{active_tag}.json");
    let active_shown = format!("shown-digests-{active_tag}.json");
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

/// Fail-closed streaming classifier for Antigravity subagent JSONL transcripts: streams the entire
/// file line-by-line via `BufReader` and returns `true` ONLY when every non-empty line parses as
/// valid JSON, valid AGY step structure (`step_index` / `stepIndex`) with affirmative step-0
/// `SYSTEM_MESSAGE` is present, and ZERO `USER_INPUT` / `USER_EXPLICIT` steps appear anywhere in
/// the complete file.
fn is_antigravity_subagent_transcript(transcript_path: &Path) -> bool {
    let Ok(file) = fs::File::open(transcript_path) else {
        return false;
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();

    let mut saw_any_line = false;
    let mut saw_agy_step = false;
    let mut saw_step0_system_message = false;

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return false,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        saw_any_line = true;
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            // Fail closed (treat as parent / inconclusive) if ANY line fails to parse.
            return false;
        };
        let Some(obj) = val.as_object() else {
            return false;
        };
        let step_idx = obj
            .get("step_index")
            .or_else(|| obj.get("stepIndex"))
            .and_then(Value::as_u64);
        if step_idx.is_some() {
            saw_agy_step = true;
        }
        let step_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if step_type == "USER_INPUT"
            || step_type == "CORTEX_STEP_TYPE_USER_INPUT"
            || obj.get("source").and_then(Value::as_str) == Some("USER_EXPLICIT")
            || obj
                .get("userInput")
                .and_then(|u| u.get("source"))
                .and_then(Value::as_str)
                == Some("USER_EXPLICIT")
            || obj
                .get("user_input")
                .and_then(|u| u.get("source"))
                .and_then(Value::as_str)
                == Some("USER_EXPLICIT")
        {
            return false;
        }
        if step_idx == Some(0)
            && matches!(
                step_type,
                "SYSTEM_MESSAGE" | "CORTEX_STEP_TYPE_SYSTEM_MESSAGE"
            )
        {
            saw_step0_system_message = true;
        }
    }

    saw_any_line && saw_agy_step && saw_step0_system_message
}

fn extract_brief_entry_key(line: &str) -> Option<String> {
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            break;
        };
        let token = &after[..close];
        if let Some((kind, id)) = token.split_once(':')
            && matches!(kind, "rule" | "decision" | "fact" | "task" | "lease")
            && !id.is_empty()
            && !id.chars().any(char::is_whitespace)
        {
            return Some(format!("{kind}:{id}"));
        }
        rest = &after[close + 1..];
    }
    None
}

fn entry_brief_fp(e: &Entry) -> String {
    format!(
        "{}:{}:{}",
        e.updated_at,
        e.open_decision,
        e.anchors.iter().any(|a| a.drifted)
    )
}

fn record_full_brief_surfaced_entries(
    brief: &str,
    entries: &[Entry],
    surfaced: &mut BTreeMap<String, String>,
) {
    for e in entries {
        // `BriefUpdate` already skips `always_include` entries and unanchored entries that never
        // match file touches; avoid duplicating them into `hook-state-*.json` on SessionStart.
        if e.always_include || e.anchors.is_empty() {
            continue;
        }
        let marker = format!("- [{}:{}] (", e.kind.as_str(), e.id);
        if brief.contains(&marker) {
            surfaced.insert(e.id.clone(), entry_brief_fp(e));
        }
    }
}

impl SessionHookState {
    fn path(store_dir: &Path, workspace_root: &Path, session_id: &str) -> PathBuf {
        let ws_tag = workspace_state_tag(workspace_root);
        let sess_tag = session_state_tag(session_id);
        store_dir.join(format!("hook-state-{ws_tag}-{sess_tag}.json"))
    }

    fn validate_persisted(&self) -> bool {
        if self.last_prompt.is_some() != self.last_prompt_hash.is_some() {
            return false;
        }
        if let Some(ref hash) = self.last_prompt_hash
            && !is_valid_sha256_hex(hash)
        {
            return false;
        }
        if (self.last_checkpoint_offset > 0) != self.last_checkpoint_tail_hash.is_some() {
            return false;
        }
        if let Some(ref tail_hash) = self.last_checkpoint_tail_hash
            && !is_valid_sha256_hex(tail_hash)
        {
            return false;
        }
        // Policy-bound skill queues (`staged_antigravity_skills` and `staged_grok_skills`) are
        // strictly validated independently inside `StagedSkillQueue::deserialize` so corrupt
        // skill entries fail closed without blocking independent ordinary KB/task notices (R23-H3).
        true
    }

    fn try_load(store_dir: &Path, workspace_root: &Path, session_id: &str) -> Result<Self, ()> {
        let p = Self::path(store_dir, workspace_root, session_id);
        let mut st = match load_json_state_validated::<Self>(&p, Self::validate_persisted) {
            StateLoadResult::Loaded(loaded) => loaded,
            StateLoadResult::NotFound => Self::default(),
            StateLoadResult::Unreadable => return Err(()),
        };
        st.cached_path = Some(p);
        Ok(st)
    }

    #[cfg(test)]
    fn load(store_dir: &Path, workspace_root: &Path, session_id: &str) -> Self {
        Self::try_load(store_dir, workspace_root, session_id).unwrap_or_default()
    }

    /// Computes `(ws_tag, sess_tag)` ONCE using the complete-session digest, acquires the
    /// exclusive per-workspace kernel advisory lock (`File::try_lock`), and strictly loads
    /// `SessionHookState` distinguishing genuine `NotFound` from unreadable/incomplete/corrupt
    /// existing snapshots (never overwriting — R14-H2 + R15-H2 + R22-H2).
    fn load_locked(
        store_dir: &Path,
        workspace_root: &Path,
        session_id: &str,
    ) -> (Self, Option<SessionStateLock>) {
        let ws_tag = workspace_state_tag(workspace_root);
        let sess_tag = session_state_tag(session_id);
        let lock_path = store_dir.join(format!(".hook-state-{ws_tag}.lock"));
        let lock = acquire_session_state_lock_at(store_dir, &lock_path);
        let state_path = store_dir.join(format!("hook-state-{ws_tag}-{sess_tag}.json"));
        let mut st = match load_json_state_validated::<Self>(&state_path, Self::validate_persisted)
        {
            StateLoadResult::Loaded(mut loaded) => {
                loaded.lock_held = lock.is_some();
                loaded.state_unreadable = false;
                loaded
            }
            StateLoadResult::NotFound => Self {
                lock_held: lock.is_some(),
                state_unreadable: false,
                ..Self::default()
            },
            StateLoadResult::Unreadable => Self {
                lock_held: false,
                state_unreadable: true,
                ..Self::default()
            },
        };
        st.cached_path = Some(state_path);
        (st, lock)
    }

    /// Persists `SessionHookState` atomically ONLY when `self.lock_held` is true.
    /// Returns `true` iff the state was durably written and renamed onto disk.
    fn save(&self, store_dir: &Path, workspace_root: &Path, session_id: &str) -> bool {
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
            last_prompt_hash: Option<&'a str>,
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
            last_checkpoint_offset: u64,
            last_checkpoint_inode: u64,
            last_checkpoint_tail_hash: Option<&'a str>,
            remote_surfaced_entries: RedactedStrMap<'a>,
            remote_alerts_digest: Option<Cow<'a, str>>,
            brief_update_surfaced_fps: RedactedStrMap<'a>,
            workspace_stack_fingerprint: Option<&'a fc_core::WorkspaceStackFingerprint>,
            last_brief_compaction_epoch: u64,
            staged_antigravity_skills: &'a [StagedSkillDelivery],
            staged_grok_skills: &'a [StagedSkillDelivery],
            config_hashes_snapshot: RedactedStrMap<'a>,
            #[serde(skip_serializing_if = "<[fc_core::Entry]>::is_empty")]
            cached_remote_guardrails: &'a [fc_core::Entry],
        }

        if !self.lock_held || self.state_unreadable {
            return false;
        }
        let _ = fs::create_dir_all(store_dir);
        let owned_path;
        let p: &Path = if let Some(ref cached) = self.cached_path {
            cached.as_path()
        } else {
            owned_path = Self::path(store_dir, workspace_root, session_id);
            owned_path.as_path()
        };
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
            last_prompt_hash: self.last_prompt_hash.as_deref(),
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
            last_checkpoint_offset: self.last_checkpoint_offset,
            last_checkpoint_inode: self.last_checkpoint_inode,
            last_checkpoint_tail_hash: self.last_checkpoint_tail_hash.as_deref(),
            remote_surfaced_entries: RedactedStrMap(&self.remote_surfaced_entries),
            remote_alerts_digest: self
                .remote_alerts_digest
                .as_deref()
                .map(fc_core::redact_secrets_cow),
            brief_update_surfaced_fps: RedactedStrMap(&self.brief_update_surfaced_fps),
            workspace_stack_fingerprint: self.workspace_stack_fingerprint.as_ref(),
            last_brief_compaction_epoch: self.last_brief_compaction_epoch,
            staged_antigravity_skills: self.staged_antigravity_skills.as_slice(),
            staged_grok_skills: self.staged_grok_skills.as_slice(),
            config_hashes_snapshot: RedactedStrMap(&self.config_hashes_snapshot),
            cached_remote_guardrails: self.cached_remote_guardrails.as_slice(),
        };
        if let Ok(serialized) = serde_json::to_string(&view) {
            let mut tmp = p.as_os_str().to_os_string();
            tmp.push(".tmp");
            let tmp_path = PathBuf::from(tmp);
            if fs::write(&tmp_path, serialized).is_ok() {
                if fs::rename(&tmp_path, p).is_ok() {
                    return true;
                }
                let _ = fs::remove_file(&tmp_path);
            }
        }
        false
    }
}

/// Atomically drains and persists `state.staged_grok_brief` and policy-bound
/// `state.staged_grok_skills` ONLY when `state.lock_held` is true and persistence succeeds.
/// Every staged skill nudge is revalidated against the current shared compaction epoch, live
/// `auto_inject` policy, and active trusted catalog roots so revoked skills are dropped while
/// unrelated KB briefs survive intact.
fn drain_grok_brief_committed(
    home: &fc_core::FireclickHome,
    skills_cfg: &fc_core::SkillsConfig,
    state: &mut SessionHookState,
    store_dir: &Path,
    workspace_root: &Path,
    session_id: &str,
) -> Option<String> {
    // First flush any session-wide deferred spool transition regardless of whether workspace state
    // is locked or staged content remains (fast stat no-op in the uncontended case).
    let pending_flushed_drain: Option<Result<SkillDrainState, ()>> =
        if has_pending_compaction(home, session_id) {
            Some(resolve_current_skill_drain_state(home, session_id))
        } else {
            None
        };
    if !state.lock_held || state.state_unreadable {
        return None;
    }
    let has_kb = state.staged_grok_brief.is_some();
    let has_skills = !state.staged_grok_skills.is_empty();
    if !has_kb && !has_skills {
        return None;
    }
    // Resolve drain state (epoch + manual-read consumption) BEFORE draining `staged_grok_skills`:
    // while unresolved due to ongoing lock contention, withhold (retain) staged skills while still
    // allowing ordinary KB briefs to drain cleanly (R11-H1 + R21-H3).
    let skill_drain = if has_skills {
        Some(
            pending_flushed_drain
                .unwrap_or_else(|| resolve_current_skill_drain_state(home, session_id)),
        )
    } else {
        None
    };
    let can_drain_skills =
        matches!(skill_drain, Some(Ok(ref d)) if d.session_exists && !d.has_unresolved_split);
    if !has_kb && !can_drain_skills {
        return None;
    }

    // Compute what fits completely within `GROK_ADDITIONAL_CONTEXT_CAP` BEFORE mutating
    // `state.staged_grok_skills`, preserving any eligible overflow suggestions in the queue for
    // the next `PreToolUse` drain instead of silently truncating committed suggestions (R12-M1).
    let kb_part = state
        .staged_grok_brief
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars_safe(s, GROK_ADDITIONAL_CONTEXT_CAP));
    let kb_chars = kb_part.as_ref().map_or(0, |s| s.chars().count());
    let sep_kb = if kb_chars > 0 { 2 } else { 0 };
    let remaining_for_skills =
        GROK_ADDITIONAL_CONTEXT_CAP.saturating_sub(kb_chars.saturating_add(sep_kb));
    let header_len = "# Skill Suggestions\n".len();

    let mut emit_skills: Vec<String> = Vec::new();
    let mut defer_skills: Vec<StagedSkillDelivery> = Vec::new();
    if let Some(Ok(ref drain_state)) = skill_drain {
        let allowed_roots = active_trusted_catalog_roots_for_config(home, skills_cfg);
        let mut used_skill_chars = 0usize;
        for d in state.staged_grok_skills.iter() {
            let Some(rendered) = render_verified_staged_skill_delivery(
                d,
                drain_state,
                skills_cfg.auto_inject,
                skills_cfg.semantic_min_score,
                &allowed_roots,
            ) else {
                continue;
            };
            let item_chars = rendered.chars().count();
            let needed = if emit_skills.is_empty() {
                header_len.saturating_add(item_chars)
            } else {
                1usize.saturating_add(item_chars)
            };
            if used_skill_chars.saturating_add(needed) <= remaining_for_skills {
                used_skill_chars = used_skill_chars.saturating_add(needed);
                emit_skills.push(rendered);
            } else if kb_chars == 0 && emit_skills.is_empty() {
                // Edge guard: if there is no KB brief at all and a single suggestion exceeds the
                // full 9500-char cap on its own, emit it truncated rather than wedging forever.
                emit_skills.push(truncate_chars_safe(
                    &rendered,
                    GROK_ADDITIONAL_CONTEXT_CAP.saturating_sub(header_len),
                ));
                used_skill_chars = GROK_ADDITIONAL_CONTEXT_CAP;
            } else {
                defer_skills.push(d.clone());
            }
        }
    }

    let prev_kb = state.staged_grok_brief.take();
    let prev_skills = if can_drain_skills {
        Some(state.staged_grok_skills.replace_items(defer_skills))
    } else {
        None
    };
    if !state.save(store_dir, workspace_root, session_id) {
        state.staged_grok_brief = prev_kb;
        if let Some(ps) = prev_skills {
            state.staged_grok_skills = StagedSkillQueue::from_items(ps);
        }
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(kb) = kb_part {
        parts.push(kb);
    }
    if !emit_skills.is_empty() {
        parts.push(format!("# Skill Suggestions\n{}", emit_skills.join("\n")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(truncate_chars_safe(
            &parts.join("\n\n"),
            GROK_ADDITIONAL_CONTEXT_CAP,
        ))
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

struct SessionStateLock {
    /// Open file descriptor holding the OS-enforced exclusive advisory lock (`flock` /
    /// `LockFileEx`). Never unlinked, so concurrent waiters always contend on the same inode and
    /// kernel cleanup guarantees immediate unlock even on `SIGKILL`.
    _file: fs::File,
}

/// Acquires an exclusive OS-enforced advisory lock (`std::fs::File::try_lock`) around
/// `SessionHookState` load -> mutate -> save so concurrent hook callbacks serialize cleanly and
/// never lose skill turn/session budget reservations. Bounded wait (`<= 150 ms`) so hooks never
/// stall indefinitely.
fn acquire_session_state_lock_at(store_dir: &Path, lock_path: &Path) -> Option<SessionStateLock> {
    if !store_dir.is_dir() {
        let _ = fs::create_dir_all(store_dir);
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(150);
    loop {
        match file.try_lock() {
            Ok(()) => return Some(SessionStateLock { _file: file }),
            Err(fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            Err(fs::TryLockError::Error(_)) => return None,
        }
    }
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

fn ensure_workspace_stack_fingerprint<'a>(
    runtime: &AppRuntime,
    state: &'a mut SessionHookState,
) -> &'a fc_core::WorkspaceStackFingerprint {
    state.workspace_stack_fingerprint.get_or_insert_with(|| {
        fc_core::detect_workspace_stack_fingerprint(&runtime.config.workspace.workspace_root)
    })
}

fn stage_grok_context(state: &mut SessionHookState, content: &str, append: bool) {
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

struct PendingTurnNudge {
    key: String,
    content_hash: String,
    catalog_root: String,
    canonical_path: String,
    score_hundredths: u8,
    line: String,
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn score_to_hundredths(score: f64) -> u8 {
    let clamped = score.clamp(0.0, 1.0);
    (clamped * 100.0).round().clamp(0.0, 100.0) as u8
}

/// Computes eligible Tier-2 skill nudge candidates WITHOUT mutating `skill_state` yet, so callers
/// can check remaining harness output budgets (e.g. Grok's 10k cap) and confirm durable persistence
/// before charging `injected_skills` / turn / session counters.
fn prepare_turn_skill_nudges(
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
fn select_nudges_for_budget<'a>(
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

fn commit_turn_nudges(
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
fn finalize_turn_delivery(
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

fn normalize_manual_skill_key(raw_name: &str) -> Option<String> {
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

fn is_valid_skill_key(key: &str) -> bool {
    normalize_manual_skill_key(key).as_deref() == Some(key)
}

#[cfg(test)]
fn insert_manual_skill_read(skill_state: &mut SessionSkillState, raw_name: &str) -> bool {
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

fn collect_skill_read_paths(val: &Value, out: &mut Vec<String>) {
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

fn extract_fc_code_skill_reads(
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

fn post_tool_response_succeeded(payload: &Value) -> bool {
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
fn shell_flag_takes_value(cmd_base: &str, flag: &str) -> bool {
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

fn collect_shell_file_read_skill_paths(cmd: &str, out_paths: &mut Vec<String>) {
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

fn expand_read_path_for_catalog(raw: &str) -> PathBuf {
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

fn extract_manual_skill_read_candidates(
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
fn resolve_trusted_skill_identity_from_disk(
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

fn resolve_trusted_skill_key_from_disk(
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
fn read_live_skill_file_bounded(canon: &Path) -> Option<(String, String)> {
    let meta = fs::metadata(canon).ok()?;
    if !meta.is_file() || meta.len() > fc_core::skills::MAX_SKILL_FILE_BYTES {
        return None;
    }
    let text = fs::read_to_string(canon).ok()?;
    let hash = fc_core::skills::skill_content_hash(&text);
    Some((text, hash))
}

fn resolve_manual_skill_read_keys(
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
fn resolve_validated_manual_skill_reads(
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
fn record_manually_read_skills(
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

struct PendingTier1Skill {
    key: String,
    content_hash: String,
    catalog_root: String,
    canonical_path: String,
    reason: String,
    max_total_chars: usize,
    block: String,
}

fn prepare_post_tool_tier1_skills(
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

fn commit_tier1_skills(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArchiveAckOutcome {
    Committed,
    AlreadyCommitted,
    NoopEmpty,
    Disabled,
    Failed,
}

impl ArchiveAckOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::AlreadyCommitted => "already_committed",
            Self::NoopEmpty => "noop",
            Self::Disabled => "disabled",
            Self::Failed => "failed",
        }
    }
}

/// Maps an incremental transcript read result to `(handled_by_transcript, archive_outcome)`
/// using durable record consumption rather than raw `bytes_read`, so an incomplete trailing UTF-8
/// or JSONL write NEVER receives a false `already_committed` acknowledgment.
pub(super) fn classify_transcript_ingest_outcome(
    res: &fc_core::IncrementalIngestResult,
) -> (bool, Option<ArchiveAckOutcome>) {
    if res.had_incomplete_tail {
        return (true, Some(ArchiveAckOutcome::Failed));
    }
    if !res.ingested_turns.is_empty() {
        return (true, Some(ArchiveAckOutcome::Committed));
    }
    if res.cursor.turn_seq > 0 || res.consumed_bytes > 0 {
        return (true, Some(ArchiveAckOutcome::AlreadyCommitted));
    }
    (false, None)
}

/// Composes durable archival status orthogonally with any computed Stop validation/drain block
/// so an archive failure NEVER discards an already-computed policy block or its nudge reason.
pub(super) fn stop_output_with_ack(
    target: HookTarget,
    require_archive_ack: bool,
    outcome: ArchiveAckOutcome,
    block_output: Option<String>,
) -> Option<String> {
    if !require_archive_ack {
        return block_output.or_else(|| neutral_allow_output(target, HookEventKind::Stop));
    }
    if let Some(block_json) = block_output {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&block_json)
            && let Some(obj) = parsed.as_object_mut()
        {
            obj.insert(
                "fireclick_archive_ack".to_string(),
                Value::String(outcome.as_str().to_string()),
            );
            return Some(parsed.to_string());
        }
        return Some(block_json);
    }
    Some(json!({ "fireclick_archive_ack": outcome.as_str() }).to_string())
}

/// Shared fail-closed gate for detached background hook workers (`--after-stop` and
/// `--drain-remote-outbox`), preventing nested recursion and respecting `FIRECLICK_NO_BG_WORKERS`.
pub(super) fn should_spawn_detached_worker() -> bool {
    !is_subprocess_guarded() && !env_flag_truthy("FIRECLICK_NO_BG_WORKERS")
}

#[cfg(unix)]
pub(super) fn detach_background_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(unix))]
pub(super) fn detach_background_process_group(_cmd: &mut Command) {}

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
        let (mut st, _lock) = SessionHookState::load_locked(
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

fn is_read_only_tools_allowlist(tool_args: &Value) -> bool {
    let Some(arr) = tool_args.get("tools").and_then(Value::as_array) else {
        return false;
    };
    let names: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        return false;
    }
    !names.iter().any(|name| {
        matches!(
            name.as_str(),
            "bash"
                | "shell"
                | "run_command"
                | "edit"
                | "write"
                | "write_file"
                | "edit_file"
                | "apply_patch"
                | "notebook_edit"
                | "codemode"
        ) || name.ends_with("__write")
            || name.ends_with("__edit")
            || name.ends_with("__bash")
            || name.ends_with("__exec")
    })
}

fn split_alnum_tokens(raw: &str) -> Vec<&str> {
    raw.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .collect()
}

fn has_any_token(tokens: &[&str], targets: &[&str]) -> bool {
    tokens.iter().any(|tok| targets.contains(tok))
}

fn has_adjacent_tokens(tokens: &[&str], first: &str, second: &str) -> bool {
    tokens.windows(2).any(|w| w[0] == first && w[1] == second)
}

fn classify_subagent_routing_role(tool_args: &Value) -> Option<crate::model_routing::RoutingRole> {
    const CRITIC_TOKENS: &[&str] = &[
        "critic",
        "critics",
        "validator",
        "validators",
        "auditor",
        "auditors",
        "reviewer",
        "reviewers",
        "review",
        "reviews",
        "audit",
        "audits",
        "security",
        "skeptic",
        "skeptics",
    ];
    const APEX_ROLE_TOKENS: &[&str] = &[
        "architect",
        "architects",
        "architecture",
        "planner",
        "planners",
        "director",
        "directors",
        "lead",
        "leads",
    ];
    const VERIFIER_TOKENS: &[&str] = &[
        "verifier",
        "verifiers",
        "verify",
        "verification",
        "tester",
        "testers",
        "test",
        "tests",
        "testing",
        "qa",
        "probe",
        "probes",
    ];
    const SCOUT_TOKENS: &[&str] = &[
        "research",
        "researcher",
        "researchers",
        "scout",
        "scouts",
        "explore",
        "explorer",
        "explorers",
        "search",
        "survey",
        "readonly",
    ];
    const EXECUTOR_TOKENS: &[&str] = &[
        "worker",
        "workers",
        "executor",
        "executors",
        "implement",
        "implementer",
        "implementers",
        "editor",
        "editors",
        "builder",
        "builders",
        "fixer",
        "fixers",
        "engineer",
        "engineers",
    ];

    let type_name_raw = tool_args
        .get("TypeName")
        .or_else(|| tool_args.get("subagent_type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(type_name_raw.as_str(), "browser" | "image-generator") {
        return None;
    }

    let role_raw = tool_args
        .get("Role")
        .or_else(|| tool_args.get("role"))
        .or_else(|| tool_args.get("name"))
        .or_else(|| tool_args.get("TypeName"))
        .or_else(|| tool_args.get("subagent_type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let prompt_raw = tool_args
        .get("Prompt")
        .or_else(|| tool_args.get("prompt"))
        .or_else(|| tool_args.get("description"))
        .or_else(|| tool_args.get("task"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();

    let role_tokens = split_alnum_tokens(&role_raw);
    let prompt_tokens = split_alnum_tokens(&prompt_raw);

    // Strong token-boundary role matches take precedence so incidental prompt words (e.g.
    // "preview-worker", "implement-critical-fix", "leaderboard") never misclassify the role.
    if has_any_token(&role_tokens, CRITIC_TOKENS) {
        return Some(crate::model_routing::RoutingRole::Critic);
    }
    if has_any_token(&role_tokens, APEX_ROLE_TOKENS) {
        return None;
    }
    if has_any_token(&role_tokens, VERIFIER_TOKENS) {
        return Some(crate::model_routing::RoutingRole::Verifier);
    }
    if has_any_token(&role_tokens, SCOUT_TOKENS)
        || has_adjacent_tokens(&role_tokens, "read", "only")
    {
        return Some(crate::model_routing::RoutingRole::Scout);
    }
    if has_any_token(&role_tokens, EXECUTOR_TOKENS) {
        return Some(crate::model_routing::RoutingRole::Executor);
    }

    // Fall back to prompt classification for generic roles (e.g. TypeName="self" or generic Task).
    if has_any_token(&prompt_tokens, CRITIC_TOKENS) {
        Some(crate::model_routing::RoutingRole::Critic)
    } else if is_read_only_tools_allowlist(tool_args) {
        Some(crate::model_routing::RoutingRole::Scout)
    } else if has_any_token(&prompt_tokens, VERIFIER_TOKENS) {
        Some(crate::model_routing::RoutingRole::Verifier)
    } else if has_any_token(&prompt_tokens, SCOUT_TOKENS)
        || has_adjacent_tokens(&prompt_tokens, "read", "only")
    {
        Some(crate::model_routing::RoutingRole::Scout)
    } else {
        Some(crate::model_routing::RoutingRole::Executor)
    }
}

fn active_cli_for_hook_target(target: HookTarget) -> &'static str {
    match target {
        HookTarget::Antigravity => "agy",
        HookTarget::ClaudeCode => "claude",
        HookTarget::Codex => "codex",
        HookTarget::Grok => "grok",
        HookTarget::Pi => "pi",
    }
}

/// Wave 13: `<2 ms` deterministic `PreToolUse` subagent cost-routing advisory reading only the
/// cached 4-hour Pareto `model-bands.json` via the shared provenance-validated cache loader
/// (zero network, zero subprocess).
fn advise_subagent_model_route(
    runtime: &AppRuntime,
    target: HookTarget,
    tool_name: &str,
    tool_args: &Value,
    payload: &Value,
) -> Option<String> {
    advise_subagent_model_route_with_live_clis(runtime, target, tool_name, tool_args, payload, None)
}

fn advise_subagent_model_route_with_live_clis(
    runtime: &AppRuntime,
    target: HookTarget,
    tool_name: &str,
    tool_args: &Value,
    payload: &Value,
    live_clis_override: Option<&[crate::model_routing::DetectedCli]>,
) -> Option<String> {
    let low_tool = tool_name.to_ascii_lowercase();
    if !matches!(
        low_tool.as_str(),
        "invoke_subagent" | "subagent" | "agent" | "task" | "pi__subagents__tools__spawn"
    ) {
        return None;
    }

    let routing_role = classify_subagent_routing_role(tool_args)?;

    let requested_model_raw = tool_args.get("Model").or_else(|| tool_args.get("model"));
    let requested_model = match requested_model_raw {
        Some(Value::String(s)) => s.trim().to_ascii_lowercase(),
        Some(Value::Object(obj)) => obj
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase(),
        Some(Value::Null) | None => "inherit".to_string(),
        Some(_) => String::new(),
    };

    // Use token boundaries so e.g. `mini` never matches inside `gemini` and `sol` never matches
    // inside unrelated model names.
    let req_tokens = split_alnum_tokens(&requested_model);
    let is_already_affordable = has_any_token(
        &req_tokens,
        &[
            "flash",
            "flashlite",
            "haiku",
            "luna",
            "helium",
            "hydrogen",
            "sonnet",
            "sol",
            "mini",
        ],
    );
    if is_already_affordable {
        return None;
    }

    let is_heavy_or_inherit = req_tokens.is_empty()
        || req_tokens == ["inherit"]
        || has_any_token(
            &req_tokens,
            &["neon", "opus", "fable", "carbon", "astra", "mythos", "pro"],
        );
    if !is_heavy_or_inherit {
        return None;
    }

    let current_model = payload
        .get("model")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    // An explicit cross-family Band-0 critic (e.g. GPT-6.3 Astra from a Gemini parent) is already
    // well-routed; only advise when inheriting or staying in the same family.
    if matches!(routing_role, crate::model_routing::RoutingRole::Critic)
        && !requested_model.is_empty()
        && requested_model != "inherit"
        && let Some(ref cur) = current_model
    {
        let req_fam = crate::model_routing::infer_model_family(&requested_model);
        let cur_fam = crate::model_routing::infer_model_family(cur);
        if req_fam != "other" && cur_fam != "other" && !req_fam.eq_ignore_ascii_case(&cur_fam) {
            return None;
        }
    }

    // Zero-network, zero-subprocess lookup using the shared provenance-validated cache loader.
    // Lazily probe PATH only AFTER confirming this is an eligible subagent spawn inheriting Band-0.
    let owned_live_clis;
    let live_clis = if let Some(clis) = live_clis_override {
        clis
    } else {
        owned_live_clis =
            crate::model_routing::discover_local_clis(&runtime.config.model_routing, false);
        &owned_live_clis
    };
    let now_s = jiff::Timestamp::now().as_second();
    let (cached, cache_hit, stale_fallback) =
        crate::model_routing::load_cached_model_bands_with_live_clis(
            &runtime.config,
            &runtime.home,
            live_clis,
            now_s,
        );
    if !cached.variants.is_empty() {
        let provider_health = crate::model_routing::load_provider_health(&runtime.home);
        let active_cli = active_cli_for_hook_target(target);
        let initial_cli_filter =
            if matches!(routing_role, crate::model_routing::RoutingRole::Critic) {
                // Critics need cross-family models; only multi-family `pi` stays scoped to itself.
                if matches!(target, HookTarget::Pi) {
                    Some("pi".to_string())
                } else {
                    None
                }
            } else {
                Some(active_cli.to_string())
            };
        let build_req =
            |cli_filter: Option<String>, any_family: bool| crate::model_routing::RouteRequest {
                role: routing_role,
                explicit_role: true,
                task: None,
                current_model: current_model.clone(),
                cli_filter,
                provider_filter: None,
                need_alt: matches!(routing_role, crate::model_routing::RoutingRole::Critic),
                same_family: false,
                any_family,
                stuck_attempts: 0,
                prompt_signals: None,
            };
        let route_ctx = crate::model_routing::RouteContext {
            health: Some(&provider_health),
            active_harness: Some(target.harness_id()),
            cache_hit,
            stale_fallback,
            now_epoch_s: now_s,
            catalog_pool: false,
            require_tools: true,
        };
        let mut rec = crate::model_routing::recommend_route_with_context(
            &cached,
            &runtime.config.model_routing,
            &build_req(initial_cli_filter.clone(), false),
            route_ctx,
        );
        if rec.recommended.is_none() && initial_cli_filter.is_some() {
            // First try cap-gated cross-CLI open-frontier routing (respects `auto_cheap_cap_per_1m`).
            rec = crate::model_routing::recommend_route_with_context(
                &cached,
                &runtime.config.model_routing,
                &build_req(None, false),
                route_ctx,
            );
            // If the active harness CLI itself is in active cooldown AND paid failover is not
            // disabled (`auto_cheap_cap_per_1m > 0.0`), allow an advisory cross-CLI failover hint
            // to a healthy installed CLI (e.g. `claude` in cooldown -> healthy `codex`).
            let now_u64 = u64::try_from(now_s.max(0)).unwrap_or(0);
            if rec.recommended.is_none()
                && runtime.config.model_routing.auto_cheap_cap_per_1m > 0.0
                && provider_health
                    .active_cooldown(active_cli, now_u64)
                    .is_some()
            {
                rec = crate::model_routing::recommend_route_with_context(
                    &cached,
                    &runtime.config.model_routing,
                    &build_req(None, true),
                    route_ctx,
                );
            }
        }
        if let Some(best) = rec.recommended {
            let launch_detail = best.available_via.first().map_or_else(
                || format!("`{}`", best.canonical_key),
                |opt| {
                    if opt.model_arg.eq_ignore_ascii_case(&best.canonical_key) {
                        format!("`{}` (via `{}`)", best.canonical_key, opt.cli)
                    } else {
                        format!(
                            "`{}` (via `{}`: `{}`)",
                            best.canonical_key, opt.cli, opt.model_arg
                        )
                    }
                },
            );
            return Some(format!(
                "[fc_model_route] Subagent role `{}` is inheriting a Band-0 model (`{}`); Pareto cache recommends {launch_detail} (band: {}, effort: {}) to cut subagent token cost ~60% without losing quality.",
                routing_role.as_str(),
                requested_model,
                best.band.as_str(),
                best.effort
            ));
        }
    }

    let fallback_hint = match routing_role {
        crate::model_routing::RoutingRole::Critic => {
            "cross-family Band-0/1 critic via `fireclick models route --role critic` instead of same-family `inherit`"
        }
        crate::model_routing::RoutingRole::Scout => {
            "Band-2 scout (`flash`/`haiku`/`gpt-6-luna`) instead of Band-0 `inherit`"
        }
        crate::model_routing::RoutingRole::Verifier
        | crate::model_routing::RoutingRole::Executor => {
            "Band-1 workhorse (`Gemini Helium (High)`/`sonnet`/`gpt-6.1-sol`) instead of Band-0 `inherit`"
        }
        crate::model_routing::RoutingRole::Director
        | crate::model_routing::RoutingRole::Architect
        | crate::model_routing::RoutingRole::Researcher
        | crate::model_routing::RoutingRole::Writer
        | crate::model_routing::RoutingRole::Autonomous => {
            "Band-1 workhorse instead of Band-0 `inherit`"
        }
    };
    Some(format!(
        "[fc_model_route] Subagent role `{}` is inheriting `{}`; route bounded subagents to a {fallback_hint} (run `fireclick models route --role {}` to inspect live Pareto bands).",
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
    if session_id.trim().is_empty() {
        return None;
    }
    let home = fc_core::FireclickHome::resolve().ok()?;
    let tag = session_state_tag(session_id);
    Some(
        home.as_path()
            .join("session-redirects")
            .join(format!("{tag}.txt")),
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
        let Ok(state) = SessionHookState::try_load(&store_dir, &canon_ws, session_id) else {
            // Fail closed on unreadable/corrupt sibling hook-state snapshots for disclosure safety.
            any_foreign = true;
            continue;
        };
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

fn extract_raw_prompt_text(payload: &Value) -> Option<&str> {
    for key in ["prompt", "lastUserInput", "user_prompt"] {
        if let Some(s) = payload
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(s);
        }
    }
    None
}

fn extract_prompt_text(payload: &Value) -> Option<String> {
    extract_raw_prompt_text(payload).map(|s| s.trim().to_string())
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

/// Extracts candidate effective tool identifiers for `tool:<glob>` matching.
/// For direct tools, yields `[tool_name]`. For wrapper tools like Antigravity's `call_mcp_tool`,
/// also unwraps nested `ServerName`/`ToolName` (or `server_name`/`tool_name`/`name`) so rules
/// written as `tool:mcp__cloudflare__*`, `tool:mcp_cloudflare_*`, or `tool:deploy_worker` match
/// identically across Claude Code, Codex, Grok, Pi, and Antigravity.
pub(super) fn extract_effective_tool_names(tool_name: &str, tool_args: &Value) -> Vec<String> {
    let trimmed = tool_name.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.eq_ignore_ascii_case("call_mcp_tool") {
        return vec![trimmed.to_string()];
    }
    let mut out = vec![trimmed.to_string()];
    let inner_tool = ["ToolName", "toolName", "tool_name", "tool", "name"]
        .iter()
        .find_map(|k| tool_args.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let inner_server = ["ServerName", "serverName", "server_name", "server"]
        .iter()
        .find_map(|k| tool_args.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(t) = inner_tool {
        out.push(t.to_string());
        if let Some(s) = inner_server {
            out.push(format!("mcp__{s}__{t}"));
            out.push(format!("mcp_{s}_{t}"));
        }
    }
    out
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
mod tests;
