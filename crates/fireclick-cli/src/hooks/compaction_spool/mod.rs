use super::{
    BTreeMap, BTreeSet, Deserialize, Path, PathBuf, Serialize, SessionStateLock,
    StagedSkillPayload, Value, acquire_session_state_lock_at, fs, is_valid_skill_key,
    read_live_skill_file_bounded, resolve_trusted_skill_identity_from_disk, score_to_hundredths,
    session_state_tag,
};

mod fingerprint;
mod spool;

#[cfg(test)]
pub(super) use self::fingerprint::detect_new_antigravity_checkpoint;
use self::fingerprint::{
    CheckpointFingerprint, MIN_SPLIT_CHECKPOINT_BYTES, SplitSeenRelation,
    best_split_relation_against_seen,
};
pub(super) use self::fingerprint::{
    CheckpointScanResult, TranscriptCompactionEvidence, collect_antigravity_transcript_evidence,
    detect_new_antigravity_checkpoint_with_lens,
};
pub(super) use self::spool::{
    CompactionOutcome, CompactionTrigger, ObligationDiscovery, StateLoadResult, TurnAdvanceMode,
    collect_shared_checkpoint_obligations, has_pending_compaction, inspect_file_exists,
    is_valid_sha256_hex, load_json_state_validated, payload_transcript_path,
    reconcile_session_compaction, reconcile_stateless_early_return_compaction,
    reconcile_tool_event_transcript_compaction, resolve_current_skill_drain_state,
    resolve_current_skill_epoch,
};
use self::spool::{
    PendingCheckpointAnchor, apply_pending_compaction_locked, deserialize_required_opt_string,
    deserialize_required_opt_struct, is_valid_spool_event_filename, parse_checkpoint_identity,
    parse_pending_checkpoint_anchor,
};

/// Policy-bound staged skill delivery kept separate from ordinary KB/task notices so every drain
/// revalidates compaction epoch, authoritative session delivery commitment (`content_hash`),
/// live source file freshness (`canonical_path`), manual-read consumption, live `auto_inject`
/// policy, and active trusted catalog root membership, then regenerates the exact delivery text
/// directly from verified live disk source (R21-H3 + R22-H3 + R25-H4 + R26-H4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StagedSkillDelivery {
    pub(super) epoch: u64,
    pub(super) skill_key: String,
    pub(super) content_hash: String,
    pub(super) catalog_root: String,
    pub(super) canonical_path: String,
    pub(super) payload: StagedSkillPayload,
}

pub(super) fn is_valid_staged_skill_delivery<const EXPECTED_TIER: u8>(
    d: &StagedSkillDelivery,
) -> bool {
    let payload_ok = match (&d.payload, EXPECTED_TIER) {
        (
            StagedSkillPayload::Tier1 {
                reason,
                max_total_chars,
            },
            1,
        ) => {
            !reason.trim().is_empty()
                && reason.len() <= fc_core::skills::MAX_TIER1_REASON_BYTES
                && !reason.chars().any(char::is_control)
                && (240..=24_000).contains(max_total_chars)
        }
        (StagedSkillPayload::Tier2 { score_hundredths }, 2) => *score_hundredths <= 100,
        _ => false,
    };
    payload_ok
        && is_valid_skill_key(&d.skill_key)
        && !d.content_hash.trim().is_empty()
        && d.content_hash != "read_file"
        && !d.catalog_root.trim().is_empty()
        && !d.canonical_path.trim().is_empty()
        && Path::new(&d.canonical_path).is_absolute()
}

/// Cryptographic commitment stored in `SessionSkillState::injected_skills[skill_key]` binding the
/// exact staged `content_hash` AND historical selection metadata (`reason` + `max_total_chars` for
/// Tier-1; `score_hundredths` for Tier-2) so in-domain staged metadata edits cannot bypass the
/// original selection commitment (R27-L1).
pub(super) fn staged_delivery_commitment(
    content_hash: &str,
    payload: &StagedSkillPayload,
) -> String {
    match payload {
        StagedSkillPayload::Tier1 {
            reason,
            max_total_chars,
        } => {
            let meta_tag = fc_core::short_sha256_hex(&format!("tier1|{reason}|{max_total_chars}"));
            format!("{content_hash}#t1:{meta_tag}")
        }
        StagedSkillPayload::Tier2 { score_hundredths } => {
            format!("{content_hash}#t2:{score_hundredths:03}")
        }
    }
}

/// Independently validated policy-bound skill staging queue embedded in `SessionHookState`
/// (R23-H3 + R26-H4). Malformed, missing-field, unknown-field, reserved-hash, wrong-tier,
/// out-of-range, non-array, or duplicate staged skill records fail CLOSED for this skill queue
/// (`items` emptied) WITHOUT invalidating the surrounding `SessionHookState` or blocking unrelated
/// ordinary KB/task notices from draining durably.
#[derive(Debug, Clone, Default)]
pub(super) struct StagedSkillQueue<const EXPECTED_TIER: u8> {
    pub(super) items: Vec<StagedSkillDelivery>,
}

impl<const EXPECTED_TIER: u8> StagedSkillQueue<EXPECTED_TIER> {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, StagedSkillDelivery> {
        self.items.iter()
    }

    pub(super) fn as_slice(&self) -> &[StagedSkillDelivery] {
        &self.items
    }

    pub(super) fn push(&mut self, item: StagedSkillDelivery) {
        self.items.push(item);
    }

    pub(super) fn retain<F: FnMut(&StagedSkillDelivery) -> bool>(&mut self, f: F) {
        self.items.retain(f);
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn take_items(&mut self) -> Vec<StagedSkillDelivery> {
        std::mem::take(&mut self.items)
    }

    pub(super) fn replace_items(
        &mut self,
        items: Vec<StagedSkillDelivery>,
    ) -> Vec<StagedSkillDelivery> {
        std::mem::replace(&mut self.items, items)
    }

    pub(super) fn from_items(items: Vec<StagedSkillDelivery>) -> Self {
        Self { items }
    }
}

impl<const EXPECTED_TIER: u8> Serialize for StagedSkillQueue<EXPECTED_TIER> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.items.serialize(serializer)
    }
}

impl<'de, const EXPECTED_TIER: u8> Deserialize<'de> for StagedSkillQueue<EXPECTED_TIER> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(deserializer)?;
        let Some(arr) = raw.as_array() else {
            return Ok(Self::default());
        };
        let mut parsed = Vec::with_capacity(arr.len());
        let mut seen_keys: BTreeSet<(u64, String)> = BTreeSet::new();
        for elem in arr {
            let Ok(item) = serde_json::from_value::<StagedSkillDelivery>(elem.clone()) else {
                return Ok(Self::default());
            };
            if !is_valid_staged_skill_delivery::<EXPECTED_TIER>(&item)
                || !seen_keys.insert((item.epoch, item.skill_key.clone()))
            {
                return Ok(Self::default());
            }
            parsed.push(item);
        }
        Ok(Self { items: parsed })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionHookState {
    pub(super) onboarding_shown: bool,
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) staged_grok_brief: Option<String>,
    pub(super) staged_antigravity_updates: Vec<String>,
    pub(super) surfaced_files: BTreeSet<String>,
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) last_prompt: Option<String>,
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) last_prompt_hash: Option<String>,
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) last_brief_digest: Option<String>,
    pub(super) surfaced_risk_lenses: BTreeSet<String>,
    pub(super) edited_files: BTreeSet<String>,
    pub(super) prompt_l2_scouted: bool,
    pub(super) stop_drain_reminded: bool,
    pub(super) validation_gate_nudges: u8,
    pub(super) known_task_ids: BTreeSet<String>,
    pub(super) active_streams: BTreeSet<String>,
    pub(super) initial_brief_delivered: bool,
    pub(super) surfaced_entry_fps: BTreeMap<String, String>,
    pub(super) surfaced_task_fps: BTreeMap<String, String>,
    pub(super) surfaced_drifted_ids: BTreeSet<String>,
    pub(super) surfaced_claim_overlaps: BTreeSet<String>,
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) last_inline_stop_digest: Option<String>,
    pub(super) turn_epoch: u64,
    pub(super) last_inline_stop_epoch: u64,
    /// Monotonic session-touch flag that survives compaction (`surfaced_files.clear()`) and
    /// non-Knowledge workspaces so multi-workspace remote disclosure guards never miss prior
    /// activity in a sibling root (R6-C1).
    pub(super) ever_touched_workspace: bool,
    /// Monotonic flag set whenever any tool hook dispatched to this workspace observes an
    /// absolute path or shell reference outside this workspace root (e.g. `--cwd /ws/remote_a`
    /// reading `/ws/local_b/secret.txt`), poisoning remote L2 disclosure for this session (R6-C1).
    pub(super) foreign_workspace_touched: bool,
    /// Set once a `MessagesAuto` or `Cumulative` Stop confirms this harness delivers cumulative
    /// conversation arrays, blocking full-history duplication on retries or empty turns (R6-M8).
    pub(super) inline_stop_confirmed_cumulative: bool,
    /// Bounded ring of recently committed inline Stop event IDs to reject out-of-order replays
    /// (e.g. delayed redelivery of Stop #1 after Stop #2 — R6-M8).
    pub(super) recent_inline_stop_events: Vec<String>,
    /// Byte offset already scanned in Antigravity `transcriptPath` for `CHECKPOINT` compaction steps.
    pub(super) last_checkpoint_offset: u64,
    /// File inode paired with `last_checkpoint_offset` so transcript replacement resets scanning.
    pub(super) last_checkpoint_inode: u64,
    /// `short_sha256_hex` of the trailing `<= 64` bytes immediately preceding `last_checkpoint_offset`
    /// so same-inode truncate-and-regrow resets the cursor to byte 0 cleanly.
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) last_checkpoint_tail_hash: Option<String>,
    /// Previously surfaced remote brief entry hashes (`kind:id -> block_sha256`) for entry-level
    /// remote mount delta delivery.
    pub(super) remote_surfaced_entries: BTreeMap<String, String>,
    /// Digest of non-entry remote brief alert/contradiction banners so changes trigger full fallback.
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) remote_alerts_digest: Option<String>,
    /// Fingerprints of entries already rendered in full (either in the Turn-0 brief or in a prior
    /// `PostToolUse` `Knowledge Brief Update`) so multi-anchor entries never re-inject redundantly.
    pub(super) brief_update_surfaced_fps: BTreeMap<String, String>,
    /// Cached workspace stack fingerprint (refreshed on `SessionStart`, lazily computed otherwise).
    #[serde(deserialize_with = "deserialize_required_opt_struct")]
    pub(super) workspace_stack_fingerprint: Option<fc_core::WorkspaceStackFingerprint>,
    /// Last shared `SessionSkillState::compaction_epoch` for which this workspace actually
    /// delivered a full post-compaction brief / hot-resume capsule (R12-H4). Kept strictly
    /// per-workspace so an intervening `PostToolUse` or sibling workspace flushing the shared
    /// compaction epoch can never consume this workspace's outstanding full-brief obligation.
    pub(super) last_brief_compaction_epoch: u64,
    /// Policy-bound staged skill context blocks for Antigravity, revalidated independently on
    /// load and drain against compaction epoch, `auto_inject`, and active catalog roots (R23-H3).
    pub(super) staged_antigravity_skills: StagedSkillQueue<1>,
    /// Policy-bound staged Tier-2 skill nudges for Grok, revalidated independently on load and
    /// PreToolUse drain against compaction epoch, `auto_inject`, and active catalog roots (R23-H3).
    pub(super) staged_grok_skills: StagedSkillQueue<2>,
    /// Runtime-only witness that the exclusive per-workspace kernel lock (`acquire_session_state_lock_at`)
    /// is currently held for this state instance. `SessionHookState::save` refuses to write when
    /// `false` so lock timeouts or unlocked callbacks can never overwrite concurrent state.
    #[serde(skip)]
    pub(super) lock_held: bool,
    /// Runtime-only flag set when an existing `hook-state-*.json` snapshot failed to read or
    /// parse (distinct from genuine `NotFound`), preventing any overwrite or false authority.
    #[serde(skip)]
    pub(super) state_unreadable: bool,
    /// Cached `hook-state-<ws_tag>-<slug>.json` path computed once during `load_locked` so `save`
    /// avoids redundant `fs::canonicalize`, SHA-256, and `sanitize_slug` heap allocations.
    #[serde(skip)]
    pub(super) cached_path: Option<PathBuf>,
    /// SHA-256 snapshots of existing `.fireclick/config*.toml` files captured in `PreToolUse`
    /// before shell commands run, verified in `PostToolUse` to catch indirect/obfuscated mutations.
    #[serde(default)]
    pub(super) config_hashes_snapshot: BTreeMap<String, String>,
    /// Cached active project guardrails fetched from the remote Space backend during `TurnStart`
    /// so trusted-remote `PreToolUse` hooks enforce both remote project rules and machine-local
    /// global guardrails with zero per-tool network latency.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) cached_remote_guardrails: Vec<fc_core::Entry>,
}

/// Session-scoped skill delivery and deduplication state stored under `<fireclick_home>/stores/user/`
/// so multi-workspace sessions share turn/session budgets, dedup sets, and compaction epochs across
/// attached roots while keeping project knowledge and disclosure taint strictly isolated per repo.
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionSkillState {
    pub(super) injected_skills: BTreeMap<String, String>,
    /// Canonical lowercase skill keys explicitly read by the agent (e.g. via `read_file` on a
    /// trusted `SKILL.md` or `fc_skills_read`) in the current compaction epoch. Tracked
    /// independently from `injected_skills` so a successful manual read AFTER Tier-1/Tier-2
    /// staging supersedes undelivered staged guidance at drain time (R21-H3).
    pub(super) manually_read_skills: BTreeSet<String>,
    pub(super) injected_skill_count: usize,
    pub(super) injected_skill_count_this_turn: usize,
    pub(super) turn_epoch: u64,
    pub(super) compaction_epoch: u64,
    /// True once ANY Antigravity observer (local, configured-remote, or stateless) has baselined
    /// or established a transcript for this shared session ID, so first-time sibling workspaces
    /// can distinguish historical checkpoints from newly introduced compactions (R19-H1).
    pub(super) transcript_baselined: bool,
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) last_checkpoint_identity: Option<String>,
    /// Full set of checkpoint identities (`{inode}:{offset}:{short_sha256}`) already baselined
    /// or committed during this session so truncating and restoring an earlier transcript prefix
    /// can never replay a previously consumed checkpoint as a new compaction (R20-H3).
    pub(super) seen_checkpoint_identities: BTreeSet<String>,
    /// Zero-plaintext, prefix-stable cryptographic fingerprints keyed by exact checkpoint identity
    /// (`seen_checkpoint_identities`), enabling exact prefix discrimination without redaction
    /// drift or silent long-record truncation (R23-H1 + R23-H2).
    pub(super) seen_checkpoint_fingerprints: BTreeMap<String, CheckpointFingerprint>,
    /// Transcript anchor captured when an explicit compaction committed while a `CHECKPOINT`
    /// record was still incomplete (`{inode}:{offset}:{raw_len}:{raw_sha256}`) or not yet flushed
    /// (`{inode}:{offset}`), so completing that exact record correlates instead of double-committing.
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) pending_explicit_checkpoint_anchor: Option<String>,
    /// Full cryptographic fingerprint paired 1:1 with `pending_explicit_checkpoint_anchor` when
    /// it holds a split checkpoint anchor (`None` for initial transcript anchors or when unset).
    #[serde(deserialize_with = "deserialize_required_opt_struct")]
    pub(super) pending_split_fingerprint: Option<CheckpointFingerprint>,
    /// Explicitly modeled unresolved split checkpoint when bounded prefix evidence against an
    /// already-seen longer checkpoint at the same `(inode, offset)` is neither proven prefix nor
    /// proven diverged (R23-H1). While `Some`, stale staged skill deliveries are withheld and new
    /// auto-injections pause until the split completes or proves divergence.
    #[serde(deserialize_with = "deserialize_required_opt_struct")]
    pub(super) unresolved_split_anchor: Option<CheckpointFingerprint>,
    /// Validated manual `SKILL.md` reads recorded while `unresolved_split_anchor` is active;
    /// carried atomically into the newly committed epoch if the unresolved split resolves to a
    /// new replacement checkpoint, or discarded if it resolves as a replay or different checkpoint.
    pub(super) pending_unresolved_manual_reads: BTreeSet<String>,
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) last_prompt: Option<String>,
    /// Canonical SHA-256 hex digest of trimmed raw prompt text so on-disk secret redaction
    /// of `last_prompt` never breaks turn-identity equality checks (R11-H2).
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) last_prompt_hash: Option<String>,
    /// Spool event filenames (`<nanos>-<pid>-<seq>.json`) already durably applied to this
    /// `SessionSkillState` so failed spool unlinks or crashes between state save and event
    /// removal never double-apply non-idempotent observations (R13-H2).
    pub(super) consumed_spool_events: BTreeSet<String>,
    #[serde(skip)]
    pub(super) lock_held: bool,
    /// Runtime-only flag set when an existing `skill-session-*.json` snapshot failed to read or
    /// parse (distinct from genuine `NotFound`), preventing snapshot overwrite, spool deletion,
    /// or budget evaluation against fabricated defaults (R14-H2 + R15-H2 + R16-H1).
    #[serde(skip)]
    pub(super) state_unreadable: bool,
    #[serde(skip)]
    pub(super) cached_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct SkillDrainState {
    /// True ONLY when an authoritative persisted `skill-session-<tag>.json` snapshot exists
    /// (distinguishing an established epoch-0 session from a deleted/missing snapshot — R22-H3).
    pub(super) session_exists: bool,
    /// True when an unresolved split checkpoint is pending in shared `SessionSkillState`:
    /// prohibits stale staged skill deliveries until the split proves replay or replacement (R23-H1).
    pub(super) has_unresolved_split: bool,
    pub(super) compaction_epoch: u64,
    pub(super) injected_skills: BTreeMap<String, String>,
    pub(super) manually_read_skills: BTreeSet<String>,
}

/// Verifies at delivery time that a staged skill delivery corresponds to an authoritative
/// persisted session delivery (`session_exists`, no unresolved split, matching `compaction_epoch`,
/// exact committed `content_hash`, live source file inside its exact active trusted `catalog_root`
/// matching `content_hash` and `skill_key`, NOT manually read in this epoch, live `auto_inject`
/// enabled, and closed-domain Tier-1 reason / bounded Tier-2 score), and REGENERATES the exact
/// delivery text directly from verified live disk bytes (ZERO persisted prose — R21-H3 + R22-H3 +
/// R25-H4 + R26-H4).
pub(super) fn render_verified_staged_skill_delivery(
    item: &StagedSkillDelivery,
    drain_state: &SkillDrainState,
    auto_inject: bool,
    semantic_min_score: f64,
    allowed_roots: &BTreeSet<String>,
) -> Option<String> {
    let expected_commitment = staged_delivery_commitment(&item.content_hash, &item.payload);
    if !auto_inject
        || !drain_state.session_exists
        || drain_state.has_unresolved_split
        || item.epoch != drain_state.compaction_epoch
        || drain_state.manually_read_skills.contains(&item.skill_key)
        || drain_state
            .injected_skills
            .get(&item.skill_key)
            .map(String::as_str)
            != Some(expected_commitment.as_str())
        || !allowed_roots.contains(&item.catalog_root)
    {
        return None;
    }
    let p = Path::new(&item.canonical_path);
    let canon = fs::canonicalize(p).ok()?;
    if canon.to_string_lossy() != item.canonical_path {
        return None;
    }
    let (live_text, live_hash) = read_live_skill_file_bounded(&canon)?;
    if live_hash != item.content_hash {
        return None;
    }
    let single_root = BTreeSet::from([item.catalog_root.clone()]);
    let (live_name, live_key, live_globs) =
        resolve_trusted_skill_identity_from_disk(p, &canon, &live_text, &single_root)?;
    if live_key != item.skill_key {
        return None;
    }
    match &item.payload {
        StagedSkillPayload::Tier1 {
            reason,
            max_total_chars,
        } => {
            if !fc_core::skills::is_allowed_tier1_reason_for_skill(reason, &live_name, &live_globs)
                || !(240..=24_000).contains(max_total_chars)
            {
                return None;
            }
            fc_core::skills::render_tier1_skill_context_from_live_text(
                &live_name,
                &item.canonical_path,
                &live_text,
                reason,
                200,
                *max_total_chars,
            )
        }
        StagedSkillPayload::Tier2 { score_hundredths } => {
            let min_score_hundredths = score_to_hundredths(semantic_min_score);
            if *score_hundredths > 100 || *score_hundredths < min_score_hundredths {
                return None;
            }
            let score = f64::from(*score_hundredths) / 100.0;
            Some(fc_core::skills::render_tier2_skill_nudge_from_live_text(
                &live_name,
                &item.canonical_path,
                &live_text,
                score,
            ))
        }
    }
}

/// Regenerates all verified eligible staged skill deliveries from live disk source against the
/// authoritative shared session drain state, live `auto_inject` setting, and active trusted
/// catalog roots.
pub(super) fn filter_eligible_staged_skills(
    items: Vec<StagedSkillDelivery>,
    drain_state: &SkillDrainState,
    auto_inject: bool,
    semantic_min_score: f64,
    allowed_roots: &BTreeSet<String>,
) -> Vec<String> {
    if !auto_inject
        || !drain_state.session_exists
        || drain_state.has_unresolved_split
        || items.is_empty()
    {
        return Vec::new();
    }
    items
        .into_iter()
        .filter_map(|d| {
            render_verified_staged_skill_delivery(
                &d,
                drain_state,
                auto_inject,
                semantic_min_score,
                allowed_roots,
            )
        })
        .collect()
}

pub(super) fn active_trusted_catalog_roots_for_config(
    home: &fc_core::FireclickHome,
    skills_cfg: &fc_core::SkillsConfig,
) -> BTreeSet<String> {
    crate::references::candidate_trusted_skill_dirs(home, skills_cfg)
        .into_iter()
        .filter(|(_, k)| k.trusted_for_auto_inject())
        .map(|(p, _)| fs::canonicalize(&p).unwrap_or(p).display().to_string())
        .collect()
}

/// Prunes obsolete staged skill deliveries from `state` against the resolved `current_compaction_epoch`
/// while preserving ordinary KB/task notices untouched.
pub(super) fn prune_stale_staged_skills_by_epoch(
    state: &mut SessionHookState,
    current_compaction_epoch: u64,
) -> bool {
    let agy_before = state.staged_antigravity_skills.len();
    state
        .staged_antigravity_skills
        .retain(|d| d.epoch == current_compaction_epoch);
    let grok_before = state.staged_grok_skills.len();
    state
        .staged_grok_skills
        .retain(|d| d.epoch == current_compaction_epoch);
    state.staged_antigravity_skills.len() != agy_before
        || state.staged_grok_skills.len() != grok_before
}

/// Prunes staged skill deliveries whose epoch is stale OR whose `skill_key` was manually read in
/// this `PostToolUse` callback (used when only epoch + immediate manual reads are known).
pub(super) fn prune_staged_skills_by_epoch_and_manual(
    state: &mut SessionHookState,
    current_compaction_epoch: u64,
    manual_read_skills: &BTreeSet<String>,
) -> bool {
    let agy_before = state.staged_antigravity_skills.len();
    state.staged_antigravity_skills.retain(|d| {
        d.epoch == current_compaction_epoch && !manual_read_skills.contains(&d.skill_key)
    });
    let grok_before = state.staged_grok_skills.len();
    state.staged_grok_skills.retain(|d| {
        d.epoch == current_compaction_epoch && !manual_read_skills.contains(&d.skill_key)
    });
    state.staged_antigravity_skills.len() != agy_before
        || state.staged_grok_skills.len() != grok_before
}

/// Prunes staged skill deliveries against an authoritative shared `SkillDrainState` (skipping
/// pruning when `!drain_state.session_exists` or `drain_state.has_unresolved_split` so uncertain
/// states withhold rather than drop — R22-H3 + R23-H1).
pub(super) fn prune_ineligible_staged_skills(
    state: &mut SessionHookState,
    drain_state: &SkillDrainState,
) -> bool {
    if !drain_state.session_exists || drain_state.has_unresolved_split {
        return false;
    }
    let agy_before = state.staged_antigravity_skills.len();
    state.staged_antigravity_skills.retain(|d| {
        let expected = staged_delivery_commitment(&d.content_hash, &d.payload);
        d.epoch == drain_state.compaction_epoch
            && !drain_state.manually_read_skills.contains(&d.skill_key)
            && drain_state
                .injected_skills
                .get(&d.skill_key)
                .map(String::as_str)
                == Some(expected.as_str())
    });
    let grok_before = state.staged_grok_skills.len();
    state.staged_grok_skills.retain(|d| {
        let expected = staged_delivery_commitment(&d.content_hash, &d.payload);
        d.epoch == drain_state.compaction_epoch
            && !drain_state.manually_read_skills.contains(&d.skill_key)
            && drain_state
                .injected_skills
                .get(&d.skill_key)
                .map(String::as_str)
                == Some(expected.as_str())
    });
    state.staged_antigravity_skills.len() != agy_before
        || state.staged_grok_skills.len() != grok_before
}

/// Privacy-preserving canonical prompt identity (full SHA-256 hex of trimmed raw prompt text)
/// so on-disk secret redaction never breaks turn-identity equality checks (R11-H2).
pub(super) fn canonical_prompt_hash(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(fc_core::config::sha256_hex(trimmed))
    }
}

/// Truncates `s` on a valid UTF-8 character boundary to at most `max_bytes` UTF-8 bytes (R13-L1).
pub(super) fn truncate_utf8_bytes_safe(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub(super) fn reset_session_brief_state_on_compaction(state: &mut SessionHookState) {
    state.last_brief_digest = None;
    state.initial_brief_delivered = false;
    state.surfaced_entry_fps.clear();
    state.brief_update_surfaced_fps.clear();
    state.surfaced_task_fps.clear();
    state.surfaced_drifted_ids.clear();
    state.surfaced_claim_overlaps.clear();
    state.surfaced_files.clear();
    state.remote_surfaced_entries.clear();
    state.remote_alerts_digest = None;
    state.prompt_l2_scouted = false;
    state.staged_grok_brief = None;
}

pub(super) fn merge_drifted_snapshot(
    surfaced_drifted_ids: &mut BTreeSet<String>,
    fresh_drifted_ids: BTreeSet<String>,
) {
    surfaced_drifted_ids.retain(|k| {
        k.split_once('|')
            .is_some_and(|(eid, _)| fresh_drifted_ids.contains(eid))
    });
    surfaced_drifted_ids.extend(fresh_drifted_ids);
}

pub(super) fn push_staged_antigravity_update(staged: &mut Vec<String>, update: &str) {
    let trimmed_full = update.trim();
    if trimmed_full.is_empty() {
        return;
    }
    if trimmed_full.starts_with("<skill_context ") && trimmed_full.ends_with("</skill_context>") {
        if !staged.iter().any(|s| s.trim() == trimmed_full) {
            staged.push(trimmed_full.to_string());
        }
        return;
    }

    let existing_lines: BTreeSet<String> = staged
        .iter()
        .flat_map(|s| s.lines())
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let mut kept_blocks: Vec<String> = Vec::new();
    let mut seen_new_lines: BTreeSet<String> = BTreeSet::new();

    for block in update.split("\n\n") {
        let trimmed_block = block.trim();
        if trimmed_block.is_empty()
            || staged.iter().any(|s| s.trim() == trimmed_block)
            || kept_blocks.iter().any(|b| b == trimmed_block)
        {
            continue;
        }
        if !trimmed_block.contains('\n') {
            if existing_lines.contains(trimmed_block)
                || !seen_new_lines.insert(trimmed_block.to_string())
            {
                continue;
            }
            kept_blocks.push(trimmed_block.to_string());
            continue;
        }
        let mut deduped_lines: Vec<&str> = Vec::new();
        for line in trimmed_block.lines() {
            let lt = line.trim();
            if lt.starts_with("[fc_")
                && (existing_lines.contains(lt) || !seen_new_lines.insert(lt.to_string()))
            {
                continue;
            }
            deduped_lines.push(line);
        }
        let rebuilt = deduped_lines.join("\n");
        let rebuilt_trimmed = rebuilt.trim();
        if !rebuilt_trimmed.is_empty() && !kept_blocks.iter().any(|b| b == rebuilt_trimmed) {
            kept_blocks.push(rebuilt_trimmed.to_string());
        }
    }

    if !kept_blocks.is_empty() {
        staged.push(kept_blocks.join("\n\n"));
    }
}

impl SessionSkillState {
    pub(super) fn dir(home: &fc_core::FireclickHome) -> PathBuf {
        home.as_path().join("stores/user")
    }

    pub(super) fn path(home: &fc_core::FireclickHome, session_id: &str) -> PathBuf {
        let tag = session_state_tag(session_id);
        Self::dir(home).join(format!("skill-session-{tag}.json"))
    }

    pub(super) fn validate_persisted(&self) -> bool {
        if self.injected_skill_count_this_turn > self.injected_skill_count {
            return false;
        }
        if self.injected_skill_count > self.injected_skills.len() {
            return false;
        }
        if self.compaction_epoch > self.turn_epoch {
            return false;
        }
        if self.injected_skills.keys().any(|k| k.trim().is_empty()) {
            return false;
        }
        if self
            .manually_read_skills
            .iter()
            .any(|k| !is_valid_skill_key(k) || !self.injected_skills.contains_key(k))
        {
            return false;
        }
        if (self.last_checkpoint_identity.is_some()
            || !self.seen_checkpoint_identities.is_empty()
            || self.pending_explicit_checkpoint_anchor.is_some()
            || self.pending_split_fingerprint.is_some()
            || self.unresolved_split_anchor.is_some())
            && !self.transcript_baselined
        {
            return false;
        }
        if self.last_checkpoint_identity.is_some() == self.seen_checkpoint_identities.is_empty() {
            return false;
        }
        if let Some(ref cp) = self.last_checkpoint_identity
            && (parse_checkpoint_identity(cp).is_none()
                || !self.seen_checkpoint_identities.contains(cp))
        {
            return false;
        }
        if self.seen_checkpoint_fingerprints.len() != self.seen_checkpoint_identities.len() {
            return false;
        }
        if self.seen_checkpoint_identities.iter().any(|cp| {
            let Some((inode, offset)) = parse_checkpoint_identity(cp) else {
                return true;
            };
            self.seen_checkpoint_fingerprints.get(cp).is_none_or(|fp| {
                !fp.is_valid_complete()
                    || fp.inode != inode
                    || fp.offset != offset
                    || fp.expected_complete_cp_id() != *cp
            })
        }) {
            return false;
        }
        match (
            self.pending_explicit_checkpoint_anchor.as_deref(),
            self.pending_split_fingerprint.as_ref(),
        ) {
            (None, None) => {}
            (Some(anchor), None) => match parse_pending_checkpoint_anchor(anchor) {
                Some(PendingCheckpointAnchor::Initial(_, _)) => {
                    if !self.seen_checkpoint_identities.is_empty() {
                        return false;
                    }
                }
                _ => return false,
            },
            (Some(anchor), Some(fp)) => match parse_pending_checkpoint_anchor(anchor) {
                Some(PendingCheckpointAnchor::Split(i, o, len, sha)) => {
                    if !fp.is_valid_split()
                        || fp.inode != i
                        || fp.offset != o
                        || fp.raw_len != len
                        || fp.raw_sha256 != sha
                        || best_split_relation_against_seen(fp, &self.seen_checkpoint_fingerprints)
                            != SplitSeenRelation::ProvenDiverged
                    {
                        return false;
                    }
                }
                _ => return false,
            },
            (None, Some(_)) => return false,
        }
        if let Some(ref unres) = self.unresolved_split_anchor {
            let valid_domain = if unres.raw_len < MIN_SPLIT_CHECKPOINT_BYTES {
                unres.is_valid_provisional()
                    && self
                        .seen_checkpoint_fingerprints
                        .values()
                        .any(|fp| fp.inode == unres.inode && fp.offset == unres.offset)
            } else {
                unres.is_valid_split()
            };
            if !valid_domain
                || self.pending_explicit_checkpoint_anchor.is_some()
                || self.pending_split_fingerprint.is_some()
                || best_split_relation_against_seen(unres, &self.seen_checkpoint_fingerprints)
                    == SplitSeenRelation::ExactCompleteReplay
            {
                return false;
            }
            if self.pending_unresolved_manual_reads.iter().any(|k| {
                !is_valid_skill_key(k)
                    || !self.manually_read_skills.contains(k)
                    || !self.injected_skills.contains_key(k)
            }) {
                return false;
            }
        } else if !self.pending_unresolved_manual_reads.is_empty() {
            return false;
        }
        if self.last_prompt.is_some() != self.last_prompt_hash.is_some() {
            return false;
        }
        if let Some(ref hash) = self.last_prompt_hash
            && !is_valid_sha256_hex(hash)
        {
            return false;
        }
        self.consumed_spool_events
            .iter()
            .all(|id| is_valid_spool_event_filename(id))
    }

    pub(super) fn try_load(home: &fc_core::FireclickHome, session_id: &str) -> Result<Self, ()> {
        let p = Self::path(home, session_id);
        let mut st = match load_json_state_validated::<Self>(&p, Self::validate_persisted) {
            StateLoadResult::Loaded(loaded) => loaded,
            StateLoadResult::NotFound => Self::default(),
            StateLoadResult::Unreadable => return Err(()),
        };
        st.cached_path = Some(p);
        Ok(st)
    }

    #[cfg(test)]
    pub(super) fn load(home: &fc_core::FireclickHome, session_id: &str) -> Self {
        Self::try_load(home, session_id).unwrap_or_default()
    }

    pub(super) fn load_locked_raw(
        home: &fc_core::FireclickHome,
        session_id: &str,
    ) -> (Self, Option<SessionStateLock>) {
        let dir = Self::dir(home);
        let lock_path = dir.join(".skill-session.lock");
        let lock = acquire_session_state_lock_at(&dir, &lock_path);
        let tag = session_state_tag(session_id);
        let state_path = dir.join(format!("skill-session-{tag}.json"));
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

    pub(super) fn load_locked(
        home: &fc_core::FireclickHome,
        session_id: &str,
    ) -> (Self, Option<SessionStateLock>) {
        let (mut st, lock) = Self::load_locked_raw(home, session_id);
        if st.lock_held
            && !st.state_unreadable
            && apply_pending_compaction_locked(&mut st, home, session_id, None).is_err()
        {
            // Fail closed when a deferred compaction still cannot be committed durably.
            st.lock_held = false;
        }
        (st, lock)
    }

    pub(super) fn set_prompt_identity(&mut self, hash: &str, redacted: Option<&str>) -> bool {
        let mut changed = false;
        if self.last_prompt_hash.as_deref() != Some(hash) {
            self.last_prompt_hash = Some(hash.to_string());
            changed = true;
        }
        if let Some(r) = redacted
            && self.last_prompt.as_deref() != Some(r)
        {
            self.last_prompt = Some(r.to_string());
            changed = true;
        }
        changed
    }

    pub(super) fn has_prompt(&self) -> bool {
        self.last_prompt_hash.is_some() || self.last_prompt.is_some()
    }

    pub(super) fn matches_prompt_hash(&self, hash: &str) -> bool {
        self.last_prompt_hash.as_deref() == Some(hash)
    }

    pub(super) fn reset_on_compaction(&mut self) {
        self.injected_skills.clear();
        self.manually_read_skills.clear();
        self.injected_skill_count = 0;
        self.injected_skill_count_this_turn = 0;
        self.compaction_epoch = self.compaction_epoch.saturating_add(1);
        self.turn_epoch = self.turn_epoch.saturating_add(1);
    }

    pub(super) fn save(&self, home: &fc_core::FireclickHome, session_id: &str) -> bool {
        if !self.lock_held || self.state_unreadable {
            return false;
        }
        let dir = Self::dir(home);
        if !dir.is_dir() && fs::create_dir_all(&dir).is_err() {
            return false;
        }
        let owned_path;
        let p: &Path = if let Some(ref cached) = self.cached_path {
            cached.as_path()
        } else {
            owned_path = Self::path(home, session_id);
            owned_path.as_path()
        };
        let redacted_prompt = self
            .last_prompt
            .as_deref()
            .map(|s| fc_core::redact_secrets_cow(s).into_owned());
        let snapshot = Self {
            injected_skills: self.injected_skills.clone(),
            manually_read_skills: self.manually_read_skills.clone(),
            injected_skill_count: self.injected_skill_count,
            injected_skill_count_this_turn: self.injected_skill_count_this_turn,
            turn_epoch: self.turn_epoch,
            compaction_epoch: self.compaction_epoch,
            transcript_baselined: self.transcript_baselined,
            last_checkpoint_identity: self.last_checkpoint_identity.clone(),
            seen_checkpoint_identities: self.seen_checkpoint_identities.clone(),
            seen_checkpoint_fingerprints: self.seen_checkpoint_fingerprints.clone(),
            pending_explicit_checkpoint_anchor: self.pending_explicit_checkpoint_anchor.clone(),
            pending_split_fingerprint: self.pending_split_fingerprint.clone(),
            unresolved_split_anchor: self.unresolved_split_anchor.clone(),
            pending_unresolved_manual_reads: self.pending_unresolved_manual_reads.clone(),
            last_prompt: redacted_prompt,
            last_prompt_hash: self.last_prompt_hash.clone(),
            consumed_spool_events: self.consumed_spool_events.clone(),
            lock_held: false,
            state_unreadable: false,
            cached_path: None,
        };
        if let Ok(serialized) = serde_json::to_string(&snapshot) {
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
