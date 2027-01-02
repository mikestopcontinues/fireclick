use super::{
    BTreeMap, BTreeSet, BufRead, BufReader, Command, Duration, Entry, GROK_ADDITIONAL_CONTEXT_CAP,
    HookEventKind, HookTarget, Instant, Path, PathBuf, Serialize, SessionHookState,
    SkillDrainState, StagedSkillDelivery, StagedSkillQueue, StateLoadResult, SystemTime, Value,
    active_trusted_catalog_roots_for_config, env, env_flag_truthy, fs, has_pending_compaction,
    is_subprocess_guarded, is_valid_sha256_hex, json, load_json_state_validated,
    neutral_allow_output, render_verified_staged_skill_delivery, resolve_current_skill_drain_state,
    truncate_chars_safe,
};

pub(super) const HOOK_STATE_PRUNE_AGE_SECS: u64 = 7 * 24 * 60 * 60;

pub(super) fn workspace_state_tag(workspace_root: &Path) -> String {
    fc_core::short_sha256_hex(&fc_core::canonical_workspace_key(workspace_root))
}

pub(super) fn session_state_tag(session_id: &str) -> String {
    fc_core::short_sha256_hex(session_id)
}

pub(super) fn foreign_touch_flag_path(
    store_dir: &Path,
    workspace_root: &Path,
    session_id: &str,
) -> PathBuf {
    store_dir.join(format!(
        "hook-foreign-{}-{}.flag",
        workspace_state_tag(workspace_root),
        session_state_tag(session_id)
    ))
}

/// Collision-free dot-delimited sibling-taint flag filename using fixed-length hex hashes for
/// `(workspace_root, session_id, active_root)` so session names sharing suffixes (e.g.
/// `project-review` vs `review`) can NEVER collide (R10-M1).
pub(super) fn sibling_touch_flag_path(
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

pub(super) fn workspace_touch_flag_path(
    store_dir: &Path,
    workspace_root: &Path,
    session_id: &str,
) -> PathBuf {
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
pub(super) fn mark_foreign_flag(store_dir: &Path, workspace_root: &Path, session_id: &str) {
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
pub(super) fn mark_sibling_taint_flag(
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

pub(super) fn mark_touched_flag(store_dir: &Path, workspace_root: &Path, session_id: &str) {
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

pub(super) fn has_any_sibling_flag(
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

pub(super) fn has_foreign_flag(store_dir: &Path, workspace_root: &Path, session_id: &str) -> bool {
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
pub(super) fn has_non_self_sibling_foreign_taint(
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

pub(super) fn has_touched_flag(store_dir: &Path, workspace_root: &Path, session_id: &str) -> bool {
    if workspace_touch_flag_path(store_dir, workspace_root, session_id).is_file() {
        return true;
    }
    let db_path = store_dir.join("sessions.db");
    let ws_key = fc_core::canonical_workspace_key(workspace_root);
    db_path.is_file()
        && fc_core::SessionArchive::open_read_only(&db_path)
            .is_ok_and(|s| s.has_workspace_touch(session_id, &ws_key).unwrap_or(false))
}

pub(super) fn prune_stale_hook_states(
    store_dir: &Path,
    workspace_root: &Path,
    active_session_id: &str,
) {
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

pub(super) fn is_ephemeral_subagent_stop(payload: &Value) -> bool {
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
pub(super) fn is_antigravity_subagent_transcript(transcript_path: &Path) -> bool {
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

pub(super) fn extract_brief_entry_key(line: &str) -> Option<String> {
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

pub(super) fn entry_brief_fp(e: &Entry) -> String {
    format!(
        "{}:{}:{}",
        e.updated_at,
        e.open_decision,
        e.anchors.iter().any(|a| a.drifted)
    )
}

pub(super) fn record_full_brief_surfaced_entries(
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

    pub(super) fn try_load(
        store_dir: &Path,
        workspace_root: &Path,
        session_id: &str,
    ) -> Result<Self, ()> {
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
    pub(super) fn load(store_dir: &Path, workspace_root: &Path, session_id: &str) -> Self {
        Self::try_load(store_dir, workspace_root, session_id).unwrap_or_default()
    }

    /// Computes `(ws_tag, sess_tag)` ONCE using the complete-session digest, acquires the
    /// exclusive per-workspace kernel advisory lock (`File::try_lock`), and strictly loads
    /// `SessionHookState` distinguishing genuine `NotFound` from unreadable/incomplete/corrupt
    /// existing snapshots (never overwriting — R14-H2 + R15-H2 + R22-H2).
    pub(super) fn load_locked(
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
    pub(super) fn save(&self, store_dir: &Path, workspace_root: &Path, session_id: &str) -> bool {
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
pub(super) fn drain_grok_brief_committed(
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

pub(super) struct SessionStateLock {
    /// Open file descriptor holding the OS-enforced exclusive advisory lock (`flock` /
    /// `LockFileEx`). Never unlinked, so concurrent waiters always contend on the same inode and
    /// kernel cleanup guarantees immediate unlock even on `SIGKILL`.
    _file: fs::File,
}

/// Acquires an exclusive OS-enforced advisory lock (`std::fs::File::try_lock`) around
/// `SessionHookState` load -> mutate -> save so concurrent hook callbacks serialize cleanly and
/// never lose skill turn/session budget reservations. Bounded wait (`<= 150 ms`) so hooks never
/// stall indefinitely.
pub(super) fn acquire_session_state_lock_at(
    store_dir: &Path,
    lock_path: &Path,
) -> Option<SessionStateLock> {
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
