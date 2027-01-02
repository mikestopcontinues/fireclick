use super::super::{
    BTreeMap, BTreeSet, Deserialize, Duration, HookEventKind, HookTarget, Path, PathBuf, Read,
    Seek, SeekFrom, Serialize, SystemTime, Value, Write, env, extract_prompt_text, fs,
    is_compaction_or_resume_event, is_valid_skill_key, resolve_validated_manual_skill_reads,
    session_state_tag,
};
use super::fingerprint::{
    CheckpointFingerprint, CheckpointScanResult, JsonlCheckpointKind, MAX_CHECKPOINT_PREFIX_HASHES,
    MIN_SPLIT_CHECKPOINT_BYTES, PrefixRelation, SharedCheckpointObligations, SplitKind,
    SplitSeenRelation, TranscriptCompactionEvidence, TranscriptTailBoundary,
    best_split_relation_against_seen, build_checkpoint_fingerprint_from_file_tail,
    classify_jsonl_object_reader, collect_antigravity_transcript_evidence, compare_prefix,
    detect_new_antigravity_checkpoint_with_lens, file_inode_id,
    latest_antigravity_checkpoint_scan_with_lens, mandatory_checkpoint_stride_offsets,
};
use super::{
    SessionHookState, SessionSkillState, SkillDrainState, canonical_prompt_hash,
    prune_staged_skills_by_epoch_and_manual, reset_session_brief_state_on_compaction,
    truncate_utf8_bytes_safe,
};

pub(in crate::hooks) fn next_spool_event_filename() -> String {
    static SPOOL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let pid = std::process::id();
    let seq = SPOOL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{nanos:020}-{pid:010}-{seq:06}.json")
}

/// Ordered, typed session transition observation shared verbatim between immediate execution
/// (`reconcile_session_compaction`) and lock-free per-event deferred spool replay
/// (`apply_pending_compaction_locked`) so compaction transitions AND genuine prompt-turn budget
/// advancements execute through ONE pure step function in exact arrival order with full
/// multiplicity (R11-H3 + R12-H2 + R12-H3 + R13-H2 + R14-M1 + R16-H2).
/// Every field is explicitly serialized and strictly required on deserialization (ZERO
/// `#[serde(default)]` or `skip_serializing_if`) so omitting any single discriminator fails closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::hooks) struct CompactionObservation {
    /// Stable monotonic spool filename (`<nanos>-<pid>-<seq>.json`) assigned once at observation
    /// creation so every session-wide spool tier shares one idempotent consumed-event identity.
    pub(super) event_id: String,
    pub(super) explicit_compaction: bool,
    pub(super) has_transcript: bool,
    /// True ONLY for non-explicit Antigravity `SessionStart` callbacks against a readable
    /// transcript: baselines historical transcript/checkpoint state at epoch 0 iff the shared
    /// session is unestablished, and otherwise reconciles new checkpoints normally (R19-H1).
    pub(super) is_historical_baseline: bool,
    /// All complete `"type":"CHECKPOINT"` identities observed during this scan in strictly
    /// ascending transcript byte-offset order (empty when no complete checkpoint was seen).
    pub(super) observed_complete_cps: Vec<String>,
    /// Zero-plaintext, prefix-stable cryptographic fingerprints keyed identically to
    /// `observed_complete_cps` so split-checkpoint completion and same-offset replacement
    /// discrimination stay pure across immediate and spooled replay (R23-H1 + R23-H2).
    pub(super) observed_complete_cp_fingerprints: BTreeMap<String, CheckpointFingerprint>,
    /// Authoritative live transcript file boundary observed during this callback (`inode`,
    /// `complete_end`, `scanned_from_start`) so direct and spooled replay can deterministically
    /// discharge provisional checkpoint state on terminal non-checkpoint records (R26-H2).
    #[serde(deserialize_with = "deserialize_required_opt_struct")]
    pub(super) transcript_tail_boundary: Option<TranscriptTailBoundary>,
    /// Split checkpoint anchor (`{inode}:{line_start}:{raw_len}:{raw_sha256}`).
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) confirmed_split_anchor: Option<String>,
    /// Full cryptographic fingerprint paired 1:1 with `confirmed_split_anchor`.
    #[serde(deserialize_with = "deserialize_required_opt_struct")]
    pub(super) confirmed_split_fingerprint: Option<CheckpointFingerprint>,
    /// Classification of `confirmed_split_fingerprint` (`confirmed` vs `ambiguous`, R26-H1).
    #[serde(deserialize_with = "deserialize_required_opt_split_kind")]
    pub(super) split_kind: Option<SplitKind>,
    /// Initial transcript-backed explicit anchor (`{inode}:{complete_end}`) when no checkpoint
    /// exists yet (empty or ordinary-only transcript).
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) initial_transcript_anchor: Option<String>,
    /// Privacy-preserving canonical SHA-256 hex of trimmed prompt text (never raw secrets).
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) prompt_hash: Option<String>,
    /// UTF-8-safe 4 KiB redacted prompt preview persisted alongside `prompt_hash` for
    /// `SessionSkillState::last_prompt` (R13-L1).
    #[serde(deserialize_with = "deserialize_required_opt_string")]
    pub(super) prompt_redacted: Option<String>,
    /// True when this observation originated from a turn-start callback eligible to open a new
    /// user turn (`!is_session_start` and either non-Antigravity OR Antigravity `invocationNum == 0`).
    pub(super) is_turn_start: bool,
    /// True for non-Antigravity harnesses (`UserPromptSubmit`) where every turn-start callback
    /// opens a genuine new turn even if the prompt text repeats; false for Antigravity where
    /// `invocationNum == 0` retries are idempotent unless `prompt_hash` changed or it is turn 1.
    pub(super) always_advance_turn: bool,
    /// Validated canonical lowercase skill keys manually read in this `PostToolUse` callback,
    /// applied atomically AFTER compaction reconciliation so checkpoint + manual-read suppression
    /// survive lock contention in exact arrival order (R21-H1 + R21-H3).
    pub(super) manual_read_skills: BTreeSet<String>,
}

pub(in crate::hooks) fn is_valid_spool_event_filename(name: &str) -> bool {
    let b = name.as_bytes();
    // Exact format: `<20 digits>-<10 digits>-<6 digits>.json` (43 ASCII bytes)
    b.len() == 43
        && b[0..20].iter().all(u8::is_ascii_digit)
        && b[20] == b'-'
        && b[21..31].iter().all(u8::is_ascii_digit)
        && b[31] == b'-'
        && b[32..38].iter().all(u8::is_ascii_digit)
        && &b[38..43] == b".json"
}

pub(in crate::hooks) fn is_spool_tmp_filename(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(is_valid_spool_event_filename)
}

pub(in crate::hooks) fn is_committed_spool_filename(name: &str) -> bool {
    !name.starts_with('.')
        && Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

pub(in crate::hooks) fn parse_canonical_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0'))
    {
        return None;
    }
    s.parse::<u64>().ok()
}

pub(in crate::hooks) fn is_valid_short_sha256_hex(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(in crate::hooks) fn parse_checkpoint_identity(s: &str) -> Option<(u64, u64)> {
    let mut parts = s.split(':');
    let inode_s = parts.next()?;
    let offset_s = parts.next()?;
    let hash_s = parts.next()?;
    if parts.next().is_some() || !is_valid_short_sha256_hex(hash_s) {
        return None;
    }
    Some((
        parse_canonical_u64(inode_s)?,
        parse_canonical_u64(offset_s)?,
    ))
}

pub(in crate::hooks) fn parse_initial_transcript_anchor(s: &str) -> Option<(u64, u64)> {
    let (inode_s, offset_s) = s.split_once(':')?;
    if offset_s.contains(':') {
        return None;
    }
    Some((
        parse_canonical_u64(inode_s)?,
        parse_canonical_u64(offset_s)?,
    ))
}

pub(in crate::hooks) fn parse_split_checkpoint_anchor(s: &str) -> Option<(u64, u64, usize, &str)> {
    let mut parts = s.split(':');
    let inode_s = parts.next()?;
    let offset_s = parts.next()?;
    let len_s = parts.next()?;
    let sha_s = parts.next()?;
    if parts.next().is_some() || !is_valid_sha256_hex(sha_s) {
        return None;
    }
    let raw_len = usize::try_from(parse_canonical_u64(len_s)?).ok()?;
    if raw_len == 0 {
        return None;
    }
    Some((
        parse_canonical_u64(inode_s)?,
        parse_canonical_u64(offset_s)?,
        raw_len,
        sha_s,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::hooks) enum PendingCheckpointAnchor<'a> {
    Initial(u64, u64),
    Split(u64, u64, usize, &'a str),
}

pub(in crate::hooks) fn parse_pending_checkpoint_anchor(
    s: &str,
) -> Option<PendingCheckpointAnchor<'_>> {
    if let Some((inode, offset, raw_len, raw_sha256)) = parse_split_checkpoint_anchor(s) {
        Some(PendingCheckpointAnchor::Split(
            inode, offset, raw_len, raw_sha256,
        ))
    } else if let Some((inode, offset)) = parse_initial_transcript_anchor(s) {
        Some(PendingCheckpointAnchor::Initial(inode, offset))
    } else {
        None
    }
}

pub(in crate::hooks) fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::hooks) enum CompactionTrigger {
    /// Ordinary non-compaction callback (e.g., `PreInvocation` or `UserPromptSubmit`).
    Passive,
    /// Explicit compaction or resume callback (`source: "compact"` or `Compact`).
    Explicit,
    /// Non-explicit Antigravity `SessionStart` eligible to baseline historical transcript/checkpoint
    /// state at epoch 0 iff the shared session has not yet been established.
    HistoricalBaseline,
}

impl CompactionTrigger {
    pub(in crate::hooks) fn from_hook(
        target: HookTarget,
        is_session_start: bool,
        explicit_compaction: bool,
    ) -> Self {
        if explicit_compaction {
            Self::Explicit
        } else if target == HookTarget::Antigravity && is_session_start {
            Self::HistoricalBaseline
        } else {
            Self::Passive
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::hooks) enum TurnAdvanceMode {
    /// Not a turn-start callback (`SessionStart` or Antigravity `invocationNum > 0`).
    NotTurnStart,
    /// Antigravity `invocationNum == 0`: idempotent on identical prompt retries unless turn 1.
    IdempotentPrompt,
    /// Non-Antigravity `UserPromptSubmit`: every turn-start callback opens a new turn.
    AlwaysAdvance,
}

impl TurnAdvanceMode {
    pub(in crate::hooks) fn from_hook(
        target: HookTarget,
        is_session_start: bool,
        inv_num: u64,
    ) -> Self {
        if is_session_start || (target == HookTarget::Antigravity && inv_num > 0) {
            Self::NotTurnStart
        } else if target == HookTarget::Antigravity {
            Self::IdempotentPrompt
        } else {
            Self::AlwaysAdvance
        }
    }

    pub(in crate::hooks) fn is_turn_start(self) -> bool {
        !matches!(self, Self::NotTurnStart)
    }

    pub(super) fn always_advance_turn(self) -> bool {
        matches!(self, Self::AlwaysAdvance)
    }
}

impl CompactionObservation {
    pub(super) fn from_evidence(
        trigger: CompactionTrigger,
        evidence: &TranscriptCompactionEvidence,
        prompt: Option<&str>,
        turn_mode: TurnAdvanceMode,
        manual_read_skills: &BTreeSet<String>,
    ) -> Self {
        let explicit_compaction = trigger == CompactionTrigger::Explicit;
        let is_historical_baseline =
            trigger == CompactionTrigger::HistoricalBaseline && evidence.has_transcript;
        let (confirmed_split_fingerprint, split_kind) = match (
            evidence.split_checkpoint_fingerprint.as_ref(),
            evidence.split_kind,
        ) {
            (Some(fp), Some(kind)) => (Some(fp.clone()), Some(kind)),
            _ => (None, None),
        };
        let confirmed_split_anchor = confirmed_split_fingerprint
            .as_ref()
            .map(CheckpointFingerprint::format_split_anchor);
        let initial_transcript_anchor = if explicit_compaction
            && evidence.has_transcript
            && evidence.observed_complete_cps.is_empty()
            && confirmed_split_fingerprint.is_none()
        {
            evidence.tail_anchor.clone()
        } else {
            None
        };
        let effective_is_turn_start = if is_historical_baseline {
            false
        } else {
            turn_mode.is_turn_start()
        };
        let effective_always_advance = if evidence.has_transcript || !effective_is_turn_start {
            false
        } else {
            turn_mode.always_advance_turn()
        };
        let prompt_hash = prompt.and_then(canonical_prompt_hash);
        let prompt_redacted = if prompt_hash.is_some() {
            prompt.map(|p| {
                let redacted = fc_core::redact_secrets_cow(p);
                truncate_utf8_bytes_safe(&redacted, 4_096)
            })
        } else {
            None
        };
        Self {
            event_id: next_spool_event_filename(),
            explicit_compaction,
            has_transcript: evidence.has_transcript,
            is_historical_baseline,
            observed_complete_cps: evidence.observed_complete_cps.clone(),
            observed_complete_cp_fingerprints: evidence.observed_complete_cp_fingerprints.clone(),
            transcript_tail_boundary: evidence.tail_boundary,
            confirmed_split_anchor,
            confirmed_split_fingerprint,
            split_kind,
            initial_transcript_anchor,
            prompt_hash,
            prompt_redacted,
            is_turn_start: effective_is_turn_start,
            always_advance_turn: effective_always_advance,
            manual_read_skills: manual_read_skills.clone(),
        }
    }

    pub(super) fn has_compaction_signal(&self) -> bool {
        self.explicit_compaction
            || !self.observed_complete_cps.is_empty()
            || self.confirmed_split_fingerprint.is_some()
    }

    /// Strictly validates the full producible domain of `from_evidence()`, structurally parsing
    /// canonical checkpoint, cryptographic fingerprint, boundary, anchor, and manual-read skill
    /// identities before any spooled observation can be written or replayed (R14-M1 + R15-M1 +
    /// R16-H2 + R16-M1 + R19-H1 + R20-H2 + R20-H3 + R21-H1 + R22-H1 + R23-H1 + R23-H2 + R25-H3 +
    /// R26-H1 + R26-H2).
    pub(super) fn validate_for_spool(&self, filename: &str) -> bool {
        if !is_valid_spool_event_filename(filename) || self.event_id != filename {
            return false;
        }
        if self.prompt_hash.is_some() != self.prompt_redacted.is_some() {
            return false;
        }
        if let Some(ref hash) = self.prompt_hash
            && !is_valid_sha256_hex(hash)
        {
            return false;
        }
        if let Some(ref preview) = self.prompt_redacted
            && preview.len() > 4_096
        {
            return false;
        }
        if !self.is_turn_start && self.always_advance_turn {
            return false;
        }
        if self
            .manual_read_skills
            .iter()
            .any(|k| !is_valid_skill_key(k))
        {
            return false;
        }

        if self.observed_complete_cp_fingerprints.len() != self.observed_complete_cps.len() {
            return false;
        }
        let mut last_parsed_cp: Option<(u64, u64)> = None;
        for cp in &self.observed_complete_cps {
            let Some((inode, offset)) = parse_checkpoint_identity(cp) else {
                return false;
            };
            let Some(fp) = self.observed_complete_cp_fingerprints.get(cp) else {
                return false;
            };
            if !fp.is_valid_complete()
                || fp.inode != inode
                || fp.offset != offset
                || fp.expected_complete_cp_id() != *cp
            {
                return false;
            }
            if let Some((prev_inode, prev_min_next_offset)) = last_parsed_cp
                && (inode != prev_inode || offset < prev_min_next_offset)
            {
                return false;
            }
            let Some(raw_len_u64) = u64::try_from(fp.raw_len).ok() else {
                return false;
            };
            // Each complete JSONL record occupies at least `raw_len + 1` bytes (body + `\n`), so
            // any subsequent record in the same observation must start at or past `offset + raw_len + 1` (R25-H3).
            let Some(min_next_offset) = offset
                .checked_add(raw_len_u64)
                .and_then(|end| end.checked_add(1))
            else {
                return false;
            };
            last_parsed_cp = Some((inode, min_next_offset));
        }
        let parsed_split = match (
            self.confirmed_split_anchor.as_deref(),
            self.confirmed_split_fingerprint.as_ref(),
            self.split_kind,
        ) {
            (Some(anchor), Some(fp), Some(kind)) => {
                let Some((inode, offset, raw_len, raw_sha256)) =
                    parse_split_checkpoint_anchor(anchor)
                else {
                    return false;
                };
                let fp_valid = match kind {
                    SplitKind::Confirmed => fp.is_valid_split(),
                    SplitKind::Ambiguous => fp.is_valid_provisional(),
                };
                if !fp_valid
                    || fp.inode != inode
                    || fp.offset != offset
                    || fp.raw_len != raw_len
                    || fp.raw_sha256 != raw_sha256
                {
                    return false;
                }
                Some((inode, offset))
            }
            (None, None, None) => None,
            _ => return false,
        };
        let parsed_init = match self.initial_transcript_anchor.as_deref() {
            Some(anchor) => match parse_initial_transcript_anchor(anchor) {
                Some(parsed) => Some(parsed),
                None => return false,
            },
            None => None,
        };

        if !self.manual_read_skills.is_empty()
            && (self.is_historical_baseline
                || self.explicit_compaction
                || self.is_turn_start
                || self.always_advance_turn
                || self.prompt_hash.is_some()
                || parsed_init.is_some())
        {
            return false;
        }

        if !self.has_transcript {
            if self.is_historical_baseline
                || self.transcript_tail_boundary.is_some()
                || last_parsed_cp.is_some()
                || parsed_split.is_some()
                || parsed_init.is_some()
            {
                return false;
            }
            return !self.manual_read_skills.is_empty()
                || self.explicit_compaction
                || (self.is_turn_start
                    && (self.always_advance_turn || self.prompt_hash.is_some()));
        }

        let Some(boundary) = self.transcript_tail_boundary else {
            return false;
        };

        // Transcript-backed observations originate strictly from Antigravity, which never sets
        // `always_advance_turn = true` (R16-H2).
        if self.always_advance_turn {
            return false;
        }
        // Every observed complete checkpoint must fit within `(boundary.inode, 0..boundary.complete_end)`.
        if let Some((cp_inode, cp_min_next_offset)) = last_parsed_cp
            && (cp_inode != boundary.inode || cp_min_next_offset > boundary.complete_end)
        {
            return false;
        }
        // Any split tail must begin right at `(boundary.inode, boundary.complete_end)`, which also
        // enforces non-overlap with all complete checkpoints (R25-H3 + R26-H2).
        if let Some((sp_inode, sp_offset)) = parsed_split
            && (sp_inode != boundary.inode || sp_offset != boundary.complete_end)
        {
            return false;
        }
        if let Some((init_inode, init_offset)) = parsed_init
            && (init_inode != boundary.inode || init_offset != boundary.complete_end)
        {
            return false;
        }
        if self.is_historical_baseline {
            return !self.explicit_compaction && !self.is_turn_start && parsed_init.is_none();
        }
        if !self.explicit_compaction {
            return parsed_init.is_none();
        }

        // Explicit transcript-backed compaction MUST carry at least one structural checkpoint/anchor.
        if last_parsed_cp.is_none() && parsed_split.is_none() && parsed_init.is_none() {
            return false;
        }
        // `initial_transcript_anchor` is mutually exclusive with both complete and split checkpoints.
        if parsed_init.is_some() && (last_parsed_cp.is_some() || parsed_split.is_some()) {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::hooks) enum CompactionOutcome {
    /// A new compaction transition was durably committed to `SessionSkillState`.
    CommittedNew { epoch: u64 },
    /// All observed checkpoint records were already baselined or committed earlier; do NOT advance
    /// compaction epoch or prune current-epoch staged skills. `advanced_turn` reports whether a
    /// genuinely changed user prompt at turn start opened a fresh turn budget.
    DuplicateCheckpoint { epoch: u64, advanced_turn: bool },
    /// No compaction signal was present. `advanced_turn` reports whether a genuine user turn
    /// advanced `turn_epoch` during this reconciliation (R20-H2).
    NotCompaction { epoch: u64, advanced_turn: bool },
    /// Compaction or turn transition could not be durably committed (e.g., lock contention,
    /// unwritable state dir, or unreadable snapshot); checkpoint cursors MUST NOT advance and
    /// uncertain staged skill deliveries MUST be withheld (never emitted AND never discarded).
    PersistFailed { observed_epoch: u64 },
}

#[derive(Debug, Default)]
pub(in crate::hooks) struct CompactionStepOutcome {
    pub(super) committed_new: bool,
    pub(super) baselined_fresh: bool,
    pub(super) advanced_turn: bool,
    pub(super) dirty: bool,
    pub(super) evidence_incomplete: bool,
    pub(super) committed_checkpoints: Vec<String>,
    pub(super) committed_split: Option<CheckpointFingerprint>,
    pub(super) committed_initial_anchor: bool,
    pub(super) advanced_turn_prompt_hash: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::hooks) enum PendingFlushError {
    /// Unreadable, malformed, or conflicting spool/tier state, or missing required split
    /// prefix evidence that could not be cryptographically rehydrated from verified live bytes.
    IndeterminateBarrier,
    /// Spool validation succeeded, but persisting `SessionSkillState` or unlinking committed
    /// spool files failed (e.g. read-only directory).
    SaveOrCleanup,
}

#[derive(Debug)]
pub(in crate::hooks) enum ObligationDiscovery {
    Complete(SharedCheckpointObligations),
    Indeterminate,
}

pub(in crate::hooks) struct ValidatedSpoolBatch {
    pub(super) existing_dirs: Vec<PathBuf>,
    pub(super) tmp_files: Vec<PathBuf>,
    pub(super) to_apply: Vec<(String, Vec<PathBuf>, CompactionObservation)>,
    pub(super) already_committed: Vec<(String, Vec<PathBuf>)>,
}

#[derive(Debug, Default)]
pub(in crate::hooks) struct PendingFlushResult {
    pub(super) checkpoints: Vec<String>,
    pub(super) splits: Vec<CheckpointFingerprint>,
    pub(super) had_initial_anchor: bool,
    pub(super) advanced_turn_prompt_hashes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::hooks) enum PendingSpoolStatus {
    None,
    HasCommittedEvents,
    Unreadable,
}

#[derive(Debug)]
pub(in crate::hooks) enum StateLoadResult<T> {
    Loaded(T),
    NotFound,
    Unreadable,
}

#[derive(Debug)]
pub(in crate::hooks) enum SpoolTierDiscovery {
    Absent,
    Present(PathBuf),
    Inaccessible,
}

/// Zero-allocation strict deserializer for required `Option<String>` JSON fields: accepts explicit
/// `null` (`visit_unit`) or a JSON string (`visit_str`/`visit_string`), and REJECTS omitted keys
/// (because `serde`'s `MissingFieldDeserializer::deserialize_any` returns `missing field`, unlike
/// default `Option::deserialize` which silently defaults omitted keys to `None` — R16-H1 + R16-H2).
pub(in crate::hooks) fn deserialize_required_opt_string<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptStrVisitor;
    impl serde::de::Visitor<'_> for OptStrVisitor {
        type Value = Option<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a string or null")
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(Some(v.to_owned()))
        }
        fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
            Ok(Some(v))
        }
    }
    deserializer.deserialize_any(OptStrVisitor)
}

/// Zero-allocation strict deserializer for required `Option<T>` JSON object fields: accepts
/// explicit `null` or a JSON object deserializable as `T`, rejecting omitted keys.
pub(in crate::hooks) fn deserialize_required_opt_struct<'de, D, T>(
    deserializer: D,
) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    struct OptStructVisitor<T>(std::marker::PhantomData<T>);
    impl<'de, T: serde::de::DeserializeOwned> serde::de::Visitor<'de> for OptStructVisitor<T> {
        type Value = Option<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object or null")
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }
    deserializer.deserialize_any(OptStructVisitor(std::marker::PhantomData))
}

/// Zero-allocation strict deserializer for required `Option<SplitKind>` fields: accepts explicit
/// `null` or `"confirmed"` / `"ambiguous"`, rejecting omitted keys.
pub(in crate::hooks) fn deserialize_required_opt_split_kind<'de, D>(
    deserializer: D,
) -> Result<Option<SplitKind>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptSplitKindVisitor;
    impl serde::de::Visitor<'_> for OptSplitKindVisitor {
        type Value = Option<SplitKind>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("\"confirmed\", \"ambiguous\", or null")
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
            match v {
                "confirmed" => Ok(Some(SplitKind::Confirmed)),
                "ambiguous" => Ok(Some(SplitKind::Ambiguous)),
                _ => Err(E::custom("invalid split_kind")),
            }
        }
    }
    deserializer.deserialize_any(OptSplitKindVisitor)
}

pub(in crate::hooks) fn load_json_state_validated<T: serde::de::DeserializeOwned>(
    path: &Path,
    validate: impl FnOnce(&T) -> bool,
) -> StateLoadResult<T> {
    match fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<T>(&raw) {
            Ok(val) if validate(&val) => StateLoadResult::Loaded(val),
            Ok(_) | Err(_) => StateLoadResult::Unreadable,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => StateLoadResult::NotFound,
        Err(_) => StateLoadResult::Unreadable,
    }
}

pub(in crate::hooks) fn inspect_file_exists(path: &Path) -> Result<bool, ()> {
    match fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(()),
    }
}

/// Matches a complete checkpoint `(cp_id, cp_fp)` against a pending explicit anchor
/// (either an initial `{inode}:{offset}` anchor or a split `{inode}:{offset}:{raw_len}:{raw_sha256}`
/// anchor requiring cryptographic prefix containment — R23-H1 + R23-H2).
pub(in crate::hooks) fn checkpoint_matches_pending_anchor(
    cp_id: &str,
    cp_fp: &CheckpointFingerprint,
    anchor: &str,
    pending_split_fp: Option<&CheckpointFingerprint>,
) -> bool {
    let Some((cp_inode, cp_offset)) = parse_checkpoint_identity(cp_id) else {
        return false;
    };
    match parse_pending_checkpoint_anchor(anchor) {
        Some(PendingCheckpointAnchor::Initial(a_in, a_off)) => {
            cp_inode == a_in && cp_offset == a_off
        }
        Some(PendingCheckpointAnchor::Split(_, _, _, _)) => pending_split_fp
            .is_some_and(|p_fp| compare_prefix(p_fp, cp_fp) == PrefixRelation::ProvenPrefix),
        None => false,
    }
}

pub(in crate::hooks) fn payload_transcript_path(payload: &Value) -> Option<PathBuf> {
    payload
        .get("transcript_path")
        .or_else(|| payload.get("transcriptPath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Strictly discovers, parses, and validates ALL unconsumed committed spool events across every
/// spool tier. Shared verbatim between lock-free obligation discovery
/// (`collect_shared_checkpoint_obligations`) and committed replay
/// (`apply_pending_compaction_locked`) so any unreadable tier, malformed file, invalid schema, or
/// conflicting multi-tier copy fails closed identically in both paths (R30-H1).
pub(in crate::hooks) fn load_validated_spool_batch(
    home: &fc_core::FireclickHome,
    session_id: &str,
    consumed_spool_events: &BTreeSet<String>,
) -> Result<ValidatedSpoolBatch, ()> {
    let discovered_dirs = discover_all_spool_tiers(home, session_id)?;
    let mut existing_dirs: Vec<PathBuf> = Vec::new();
    let mut events_by_id: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut tmp_files: Vec<PathBuf> = Vec::new();

    for spool_dir in discovered_dirs {
        let entries = match fs::read_dir(&spool_dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(()),
        };
        existing_dirs.push(spool_dir);
        for entry in entries {
            let Ok(entry) = entry else {
                return Err(());
            };
            let name = entry.file_name().to_string_lossy().to_string();
            if is_spool_tmp_filename(&name) {
                tmp_files.push(entry.path());
            } else if is_committed_spool_filename(&name) {
                events_by_id.entry(name).or_default().push(entry.path());
            }
        }
    }

    let mut to_apply: Vec<(String, Vec<PathBuf>, CompactionObservation)> = Vec::new();
    let mut already_committed: Vec<(String, Vec<PathBuf>)> = Vec::new();
    for (name, paths) in events_by_id {
        if consumed_spool_events.contains(&name) {
            already_committed.push((name, paths));
            continue;
        }
        let mut canonical_obs: Option<CompactionObservation> = None;
        for path in &paths {
            let Ok(raw) = fs::read_to_string(path) else {
                return Err(());
            };
            let Ok(obs) = serde_json::from_str::<CompactionObservation>(&raw) else {
                return Err(());
            };
            if !obs.validate_for_spool(&name) {
                return Err(());
            }
            if let Some(ref prev) = canonical_obs {
                if prev != &obs {
                    return Err(());
                }
            } else {
                canonical_obs = Some(obs);
            }
        }
        let Some(obs) = canonical_obs else {
            return Err(());
        };
        to_apply.push((name, paths, obs));
    }

    Ok(ValidatedSpoolBatch {
        existing_dirs,
        tmp_files,
        to_apply,
        already_committed,
    })
}

/// Cryptographically rehydrates a missing split prefix hash (`required_len`) on `target_fp`
/// by sharing the live scanner's exact canonical JSONL record boundary, classifier, and
/// `build_checkpoint_fingerprint_from_file_tail` framing (R30-H1 + R31-H1): verifies the
/// preceding record separator (`offset == 0` or `file[offset - 1] == b'\n'`), the exact record
/// terminator (`\n` required for complete records, absent for incomplete split tails), canonical
/// `raw_len`, `inode`, `offset`, and `raw_sha256` before admitting `required_len`.
pub(in crate::hooks) fn rehydrate_fingerprint_for_anchor(
    transcript_path: &Path,
    target_fp: &mut CheckpointFingerprint,
    required_len: usize,
    is_complete_record: bool,
) -> bool {
    if required_len < MIN_SPLIT_CHECKPOINT_BYTES || required_len >= target_fp.raw_len {
        return false;
    }
    if target_fp.prefix_hashes.contains_key(&required_len) {
        return true;
    }
    let Ok(mut file) = fs::File::open(transcript_path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let cur_inode = file_inode_id(&meta);
    let file_len = meta.len();
    if cur_inode != target_fp.inode || target_fp.offset >= file_len {
        return false;
    }
    if target_fp.offset > 0 {
        let mut prev_byte = [0u8; 1];
        if file.seek(SeekFrom::Start(target_fp.offset - 1)).is_err()
            || file.read_exact(&mut prev_byte).is_err()
            || prev_byte[0] != b'\n'
        {
            return false;
        }
    }
    if file.seek(SeekFrom::Start(target_fp.offset)).is_err() {
        return false;
    }
    let mut buf = [0u8; 16_384];
    let mut scan_pos = target_fp.offset;
    let mut first_nl: Option<u64> = None;
    while scan_pos < file_len {
        let Ok(to_read) = usize::try_from((file_len - scan_pos).min(buf.len() as u64)) else {
            return false;
        };
        if file.read_exact(&mut buf[..to_read]).is_err() {
            return false;
        }
        if let Some(rel_nl) = buf[..to_read].iter().position(|&b| b == b'\n') {
            let Ok(rel_u64) = u64::try_from(rel_nl) else {
                return false;
            };
            first_nl = Some(scan_pos.saturating_add(rel_u64));
            break;
        }
        let Ok(read_u64) = u64::try_from(to_read) else {
            return false;
        };
        scan_pos = scan_pos.saturating_add(read_u64);
    }

    let slice_end = if is_complete_record {
        let Some(nl_pos) = first_nl else {
            return false;
        };
        nl_pos.saturating_add(1)
    } else {
        if first_nl.is_some() {
            return false;
        }
        file_len
    };

    if file.seek(SeekFrom::Start(target_fp.offset)).is_err() {
        return false;
    }
    let kind = classify_jsonl_object_reader(
        (&mut file).take(slice_end - target_fp.offset),
        is_complete_record,
    );
    let kind_ok = if is_complete_record {
        kind == JsonlCheckpointKind::Complete
    } else {
        kind != JsonlCheckpointKind::RuledOut
    };
    if !kind_ok {
        return false;
    }

    let extra = [required_len];
    let Some(rebuilt) = build_checkpoint_fingerprint_from_file_tail(
        &mut file,
        cur_inode,
        target_fp.offset,
        slice_end,
        Some(&extra),
    ) else {
        return false;
    };
    let valid_rebuilt = if is_complete_record {
        rebuilt.is_valid_complete()
    } else {
        rebuilt.is_valid_split()
    };
    if !valid_rebuilt
        || rebuilt.inode != target_fp.inode
        || rebuilt.offset != target_fp.offset
        || rebuilt.raw_len != target_fp.raw_len
        || rebuilt.raw_sha256 != target_fp.raw_sha256
    {
        return false;
    }
    let Some(req_hash) = rebuilt.prefix_hashes.get(&required_len).cloned() else {
        return false;
    };
    if target_fp.prefix_hashes.len() >= MAX_CHECKPOINT_PREFIX_HASHES {
        let mandatory: BTreeSet<usize> = mandatory_checkpoint_stride_offsets(target_fp.raw_len)
            .into_iter()
            .collect();
        let evict_key = target_fp
            .prefix_hashes
            .keys()
            .copied()
            .find(|k| *k != required_len && !mandatory.contains(k));
        if let Some(k) = evict_key {
            target_fp.prefix_hashes.remove(&k);
        } else {
            return false;
        }
    }
    target_fp.prefix_hashes.insert(required_len, req_hash);
    true
}

pub(in crate::hooks) fn rehydrate_observation_for_state(
    skill_state: &SessionSkillState,
    obs: &mut CompactionObservation,
    transcript_path: Option<&Path>,
) {
    let Some(tp) = transcript_path else {
        return;
    };
    let active_anchors: Vec<&CheckpointFingerprint> = skill_state
        .pending_split_fingerprint
        .iter()
        .chain(skill_state.unresolved_split_anchor.iter())
        .filter(|a| a.raw_len >= MIN_SPLIT_CHECKPOINT_BYTES)
        .collect();
    if active_anchors.is_empty() {
        return;
    }
    for anchor in active_anchors {
        for cp_id in &obs.observed_complete_cps {
            if let Some(cp_fp) = obs.observed_complete_cp_fingerprints.get_mut(cp_id)
                && cp_fp.inode == anchor.inode
                && cp_fp.offset == anchor.offset
                && cp_fp.raw_len > anchor.raw_len
                && compare_prefix(anchor, cp_fp) == PrefixRelation::Unresolved
            {
                let _ = rehydrate_fingerprint_for_anchor(tp, cp_fp, anchor.raw_len, true);
            }
        }
        if let Some(ref mut split_fp) = obs.confirmed_split_fingerprint
            && split_fp.inode == anchor.inode
            && split_fp.offset == anchor.offset
            && split_fp.raw_len > anchor.raw_len
            && compare_prefix(anchor, split_fp) == PrefixRelation::Unresolved
        {
            let _ = rehydrate_fingerprint_for_anchor(tp, split_fp, anchor.raw_len, false);
        }
    }
}

/// Returns true whenever `obs` attempts to resolve or extend a tracked active split anchor
/// (`raw_len >= MIN_SPLIT_CHECKPOINT_BYTES`) with a longer fingerprint at the exact same
/// `(inode, offset)` whose `prefix_hashes` lacks the decisive `anchor.raw_len` evidence
/// (`PrefixRelation::Unresolved`). Failing closed prevents under-evidenced completions or
/// extensions from consuming an unresolved split obligation (R30-H1).
pub(in crate::hooks) fn observation_lacks_required_split_evidence(
    skill_state: &SessionSkillState,
    obs: &CompactionObservation,
) -> bool {
    for anchor in skill_state
        .pending_split_fingerprint
        .iter()
        .chain(skill_state.unresolved_split_anchor.iter())
    {
        if anchor.raw_len < MIN_SPLIT_CHECKPOINT_BYTES {
            continue;
        }
        for cp_id in &obs.observed_complete_cps {
            if let Some(cp_fp) = obs.observed_complete_cp_fingerprints.get(cp_id)
                && cp_fp.inode == anchor.inode
                && cp_fp.offset == anchor.offset
                && cp_fp.raw_len > anchor.raw_len
                && compare_prefix(anchor, cp_fp) == PrefixRelation::Unresolved
            {
                return true;
            }
        }
        if let Some(ref split_fp) = obs.confirmed_split_fingerprint
            && split_fp.inode == anchor.inode
            && split_fp.offset == anchor.offset
            && split_fp.raw_len > anchor.raw_len
            && compare_prefix(anchor, split_fp) == PrefixRelation::Unresolved
        {
            return true;
        }
    }
    false
}

/// Lock-free discovery of shared checkpoint reconciliation obligations across `skill-session-*.json`
/// and all committed spool tiers (R23-H1 + R23-H2 + R24-H4 + R24-H5 + R29-H1 + R30-H1).
///
/// Shares strict spool validation (`load_validated_spool_batch`) and ordered transition replay
/// (`apply_compaction_observation_step`) with `apply_pending_compaction_locked`, returning an
/// explicit `ObligationDiscovery::Indeterminate` whenever persisted state or any spool tier/event
/// cannot be completely verified so callers NEVER build or spool degraded completion fingerprints.
pub(in crate::hooks) fn collect_shared_checkpoint_obligations(
    home: &fc_core::FireclickHome,
    session_id: &str,
    transcript_path: Option<&Path>,
) -> ObligationDiscovery {
    let Ok(persisted) = SessionSkillState::try_load(home, session_id) else {
        return ObligationDiscovery::Indeterminate;
    };
    let Ok(batch) = load_validated_spool_batch(home, session_id, &persisted.consumed_spool_events)
    else {
        return ObligationDiscovery::Indeterminate;
    };

    let mut out = SharedCheckpointObligations::default();
    if persisted.pending_explicit_checkpoint_anchor.is_some()
        || persisted.pending_split_fingerprint.is_some()
        || persisted.unresolved_split_anchor.is_some()
        || !batch.to_apply.is_empty()
        || !batch.already_committed.is_empty()
    {
        out.has_pending_or_unresolved = true;
    }

    let mut simulated_state = persisted.clone();
    let mut replayed_spool_obs: Vec<CompactionObservation> = Vec::new();
    for (name, _paths, mut obs) in batch.to_apply {
        rehydrate_observation_for_state(&simulated_state, &mut obs, transcript_path);
        let step = apply_compaction_observation_step(&mut simulated_state, &obs);
        if step.evidence_incomplete {
            return ObligationDiscovery::Indeterminate;
        }
        simulated_state.consumed_spool_events.insert(name);
        replayed_spool_obs.push(obs);
    }

    let mut record_fp = |fp: &CheckpointFingerprint| {
        if fp.raw_len >= MIN_SPLIT_CHECKPOINT_BYTES {
            let entry = out.split_lens.entry((fp.inode, fp.offset)).or_default();
            if !entry.contains(&fp.raw_len) {
                entry.push(fp.raw_len);
            }
        }
    };

    // 1. Reserve top priority strictly for effective surviving obligations from ordered replay.
    for fp in simulated_state.seen_checkpoint_fingerprints.values() {
        out.seen_checkpoint_locations.insert((fp.inode, fp.offset));
    }
    if let Some(ref fp) = simulated_state.pending_split_fingerprint {
        out.active_split_locations.insert((fp.inode, fp.offset));
        record_fp(fp);
    }
    if let Some(ref fp) = simulated_state.unresolved_split_anchor {
        out.active_split_locations.insert((fp.inode, fp.offset));
        record_fp(fp);
    }
    if simulated_state.pending_explicit_checkpoint_anchor.is_some()
        || simulated_state.pending_split_fingerprint.is_some()
        || simulated_state.unresolved_split_anchor.is_some()
    {
        out.has_pending_or_unresolved = true;
    }

    // 2. Append optional historical split lengths strictly after surviving active anchors.
    if let Some(ref fp) = persisted.pending_split_fingerprint {
        record_fp(fp);
    }
    if let Some(ref fp) = persisted.unresolved_split_anchor {
        record_fp(fp);
    }
    for obs in replayed_spool_obs.iter().rev() {
        if let Some(ref fp) = obs.confirmed_split_fingerprint {
            record_fp(fp);
        }
    }
    ObligationDiscovery::Complete(out)
}

pub(in crate::hooks) fn primary_pending_compaction_spool_dir(
    home: &fc_core::FireclickHome,
    session_id: &str,
) -> PathBuf {
    let tag = session_state_tag(session_id);
    SessionSkillState::dir(home).join(format!("pending-compaction-{tag}.d"))
}

pub(in crate::hooks) fn home_fallback_pending_compaction_spool_dir(
    home: &fc_core::FireclickHome,
    session_id: &str,
) -> PathBuf {
    let tag = session_state_tag(session_id);
    home.as_path().join(format!("pending-compaction-{tag}.d"))
}

/// Stable OS-level directory for the tertiary fallback tier, completely independent of per-callback
/// `TMPDIR` environment overrides on Unix so writer and reader processes always resolve the exact
/// same path (R15-H1).
pub(in crate::hooks) fn stable_tertiary_spool_root() -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from("/tmp")
    }
    #[cfg(not(unix))]
    {
        env::temp_dir()
    }
}

pub(in crate::hooks) fn canonicalize_home_strict(
    home: &fc_core::FireclickHome,
) -> Result<PathBuf, ()> {
    match fs::canonicalize(home.as_path()) {
        Ok(p) => Ok(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(home.as_path().to_path_buf()),
        Err(_) => Err(()),
    }
}

pub(in crate::hooks) fn discover_spool_tier_dir(dir: &Path) -> SpoolTierDiscovery {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SpoolTierDiscovery::Absent,
        Err(_) => SpoolTierDiscovery::Inaccessible,
        Ok(meta) if !meta.is_dir() => SpoolTierDiscovery::Inaccessible,
        Ok(_) => SpoolTierDiscovery::Present(dir.to_path_buf()),
    }
}

#[cfg(unix)]
pub(in crate::hooks) fn tertiary_spool_parent_and_uid(
    home: &fc_core::FireclickHome,
) -> Result<(PathBuf, u32), ()> {
    use std::os::unix::fs::MetadataExt as _;
    let canon_home = canonicalize_home_strict(home)?;
    let home_tag = fc_core::short_sha256_hex(&canon_home.to_string_lossy());
    let mut expected_uid = None;
    let mut cursor = Some(canon_home.as_path());
    while let Some(dir) = cursor {
        match fs::metadata(dir) {
            Ok(meta) => {
                expected_uid = Some(meta.uid());
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                cursor = dir.parent();
            }
            Err(_) => return Err(()),
        }
    }
    let uid = expected_uid.ok_or(())?;
    let parent = stable_tertiary_spool_root().join(format!("fc-spool-u{uid}-{home_tag}"));
    Ok((parent, uid))
}

/// Discovers the tertiary spool tier with explicit `Absent | Present | Inaccessible` semantics:
/// NEVER conflates unreadable/tampered parent directories with absence, and NEVER creates files on read.
pub(in crate::hooks) fn discover_tertiary_spool_dir(
    home: &fc_core::FireclickHome,
    session_id: &str,
) -> SpoolTierDiscovery {
    let tag = session_state_tag(session_id);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let Ok((parent, uid)) = tertiary_spool_parent_and_uid(home) else {
            return SpoolTierDiscovery::Inaccessible;
        };
        match fs::symlink_metadata(&parent) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => SpoolTierDiscovery::Absent,
            Err(_) => SpoolTierDiscovery::Inaccessible,
            Ok(meta) => {
                if !meta.file_type().is_dir() || meta.uid() != uid || (meta.mode() & 0o777) != 0o700
                {
                    return SpoolTierDiscovery::Inaccessible;
                }
                discover_spool_tier_dir(&parent.join(format!("pending-compaction-{tag}.d")))
            }
        }
    }
    #[cfg(not(unix))]
    {
        let Ok(canon_home) = canonicalize_home_strict(home) else {
            return SpoolTierDiscovery::Inaccessible;
        };
        let home_tag = fc_core::short_sha256_hex(&canon_home.to_string_lossy());
        let parent = stable_tertiary_spool_root().join(format!("fc-spool-{home_tag}"));
        match fs::symlink_metadata(&parent) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => SpoolTierDiscovery::Absent,
            Err(_) => SpoolTierDiscovery::Inaccessible,
            Ok(meta) if !meta.is_dir() => SpoolTierDiscovery::Inaccessible,
            Ok(_) => discover_spool_tier_dir(&parent.join(format!("pending-compaction-{tag}.d"))),
        }
    }
}

/// Lazily creates and verifies the private `0700` owner-verified tertiary spool parent ONLY when
/// BOTH primary (`stores/user`) AND secondary (`$FIRECLICK_HOME`) spool tiers fail to write.
pub(in crate::hooks) fn create_tertiary_spool_parent(
    home: &fc_core::FireclickHome,
) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
        let (parent, uid) = tertiary_spool_parent_and_uid(home).ok()?;
        match fs::symlink_metadata(&parent) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                if let Err(ce) = builder.create(&parent)
                    && ce.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return None;
                }
            }
            Err(_) => return None,
            Ok(_) => {}
        }
        let meta = fs::symlink_metadata(&parent).ok()?;
        if !meta.file_type().is_dir() || meta.uid() != uid || (meta.mode() & 0o777) != 0o700 {
            return None;
        }
        Some(parent)
    }
    #[cfg(not(unix))]
    {
        let canon_home = canonicalize_home_strict(home).ok()?;
        let home_tag = fc_core::short_sha256_hex(&canon_home.to_string_lossy());
        let parent = stable_tertiary_spool_root().join(format!("fc-spool-{home_tag}"));
        if !parent.is_dir() && fs::create_dir_all(&parent).is_err() {
            return None;
        }
        Some(parent)
    }
}

/// Discovers ALL three session-wide spool tiers strictly: returns `Err(())` immediately if ANY
/// tier is inaccessible or tampered (preventing premature receipt retirement or stale delivery — R15-H1).
pub(in crate::hooks) fn discover_all_spool_tiers(
    home: &fc_core::FireclickHome,
    session_id: &str,
) -> Result<Vec<PathBuf>, ()> {
    let tiers = [
        discover_spool_tier_dir(&primary_pending_compaction_spool_dir(home, session_id)),
        discover_spool_tier_dir(&home_fallback_pending_compaction_spool_dir(
            home, session_id,
        )),
        discover_tertiary_spool_dir(home, session_id),
    ];
    let mut present = Vec::new();
    for tier in tiers {
        match tier {
            SpoolTierDiscovery::Absent => {}
            SpoolTierDiscovery::Present(dir) => present.push(dir),
            SpoolTierDiscovery::Inaccessible => return Err(()),
        }
    }
    Ok(present)
}

/// Inspects ALL session-wide spool tiers (`stores/user`, `$FIRECLICK_HOME`, and stable private
/// `/tmp` fallback), distinguishing committed `.json` events from orphaned `.tmp` files and
/// surfacing any tier discovery or read error as `PendingSpoolStatus::Unreadable` (R14-H1/M2 + R15-H1).
pub(in crate::hooks) fn inspect_pending_compaction_status(
    home: &fc_core::FireclickHome,
    session_id: &str,
) -> PendingSpoolStatus {
    let Ok(dirs) = discover_all_spool_tiers(home, session_id) else {
        return PendingSpoolStatus::Unreadable;
    };
    let mut has_committed = false;
    for dir in dirs {
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return PendingSpoolStatus::Unreadable,
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return PendingSpoolStatus::Unreadable;
            };
            let name = entry.file_name().to_string_lossy().to_string();
            if is_committed_spool_filename(&name) {
                has_committed = true;
            }
        }
    }
    if has_committed {
        PendingSpoolStatus::HasCommittedEvents
    } else {
        PendingSpoolStatus::None
    }
}

pub(in crate::hooks) fn has_pending_compaction(
    home: &fc_core::FireclickHome,
    session_id: &str,
) -> bool {
    !matches!(
        inspect_pending_compaction_status(home, session_id),
        PendingSpoolStatus::None
    )
}

/// Pure single-step session compaction & turn-advancement transition shared identically by both
/// immediate execution (`reconcile_session_compaction`) and ordered lock-free spool replay
/// (`apply_pending_compaction_locked`).
pub(in crate::hooks) fn apply_compaction_observation_step(
    skill_state: &mut SessionSkillState,
    obs: &CompactionObservation,
) -> CompactionStepOutcome {
    let mut out = CompactionStepOutcome::default();
    if observation_lacks_required_split_evidence(skill_state, obs) {
        out.evidence_incomplete = true;
        return out;
    }
    let prev_turn_epoch = skill_state.turn_epoch;
    let prev_has_prompt = skill_state.has_prompt();
    let prev_prompt_matches = obs
        .prompt_hash
        .as_deref()
        .is_some_and(|h| skill_state.matches_prompt_hash(h));
    let prev_spent_this_turn = skill_state.injected_skill_count_this_turn > 0;

    // 0. Session-wide historical transcript baselining & establishment (R19-H1 + R20-H3):
    //    Only a genuinely unestablished session may baseline pre-existing historical checkpoints
    //    at epoch 0 (recording `transcript_baselined = true` and binding ALL historical
    //    `observed_complete_cps` into shared `seen_checkpoint_identities` / `last_checkpoint_identity`
    //    so sibling observers neither falsely compact unchanged historical transcripts nor replay
    //    earlier historical prefixes, while established sessions still commit new checkpoints).
    if obs.is_historical_baseline {
        let session_is_fresh = !skill_state.transcript_baselined
            && skill_state.compaction_epoch == 0
            && skill_state.turn_epoch == 0
            && skill_state.injected_skill_count == 0
            && skill_state.injected_skills.is_empty()
            && skill_state.last_checkpoint_identity.is_none()
            && skill_state.seen_checkpoint_identities.is_empty()
            && skill_state.pending_explicit_checkpoint_anchor.is_none()
            && skill_state.pending_split_fingerprint.is_none()
            && skill_state.unresolved_split_anchor.is_none()
            && !skill_state.has_prompt();
        if session_is_fresh {
            skill_state.transcript_baselined = true;
            for cp_id in &obs.observed_complete_cps {
                skill_state.seen_checkpoint_identities.insert(cp_id.clone());
                if let Some(fp) = obs.observed_complete_cp_fingerprints.get(cp_id) {
                    skill_state
                        .seen_checkpoint_fingerprints
                        .insert(cp_id.clone(), fp.clone());
                }
            }
            if let Some(last_cp) = obs.observed_complete_cps.last() {
                skill_state.last_checkpoint_identity = Some(last_cp.clone());
            }
            out.dirty = true;
            out.baselined_fresh = true;
            return out;
        }
        // Session is already established -> fall through to Step 0b/1 so newly introduced checkpoints
        // commit compaction while already-baselined/committed checkpoints stay idempotent.
    }

    // 0b. Independent transcript establishment (R20-H2): establishing `transcript_baselined` NEVER
    //     short-circuits Step 5 user-turn advancement!
    if obs.has_transcript && !skill_state.transcript_baselined {
        skill_state.transcript_baselined = true;
        out.dirty = true;
    }

    // 1. Reconcile all observed complete CHECKPOINT records against session-wide consumed
    //    checkpoint history (`seen_checkpoint_identities` / `seen_checkpoint_fingerprints`,
    //    R20-H3 + R22-H1 + R23-H1 + R23-H2).
    if !obs.observed_complete_cps.is_empty() {
        let unseen_cps: Vec<&str> = obs
            .observed_complete_cps
            .iter()
            .map(String::as_str)
            .filter(|cp| !skill_state.seen_checkpoint_identities.contains(*cp))
            .collect();
        if unseen_cps.is_empty() {
            // Every observed checkpoint was already baselined or committed earlier.
            // If an unresolved split anchor is waiting at the same `(inode, offset)` as an
            // observed seen complete checkpoint (and no split tail remains open there), resolve
            // it cleanly at the current epoch without advancing compaction (R23-H1 + R26-H2).
            if let Some(unres) = skill_state.unresolved_split_anchor.clone() {
                let mut matched_seen_cp: Option<(String, bool)> = None;
                for (cp_id, cp_fp) in &obs.observed_complete_cp_fingerprints {
                    if cp_fp.inode != unres.inode || cp_fp.offset != unres.offset {
                        continue;
                    }
                    let proven = compare_prefix(&unres, cp_fp) == PrefixRelation::ProvenPrefix;
                    matched_seen_cp = Some((cp_id.clone(), proven));
                    if proven {
                        break;
                    }
                }
                if let Some((cp_id, proven)) = matched_seen_cp {
                    if proven
                        && unres.raw_len >= MIN_SPLIT_CHECKPOINT_BYTES
                        && let Some(seen_fp) =
                            skill_state.seen_checkpoint_fingerprints.get_mut(&cp_id)
                        && unres.raw_len < seen_fp.raw_len
                        && seen_fp.prefix_hashes.len() < MAX_CHECKPOINT_PREFIX_HASHES
                    {
                        seen_fp
                            .prefix_hashes
                            .insert(unres.raw_len, unres.raw_sha256);
                    }
                    skill_state.unresolved_split_anchor = None;
                    skill_state.pending_unresolved_manual_reads.clear();
                    out.dirty = true;
                }
            }
        } else {
            // Reconcile every unseen complete CHECKPOINT as an ordered sequence of logical
            // transitions in transcript order (R28-H2): correlate any pending explicit anchor or
            // unresolved split strictly with its matching record, carry intervening manual reads
            // ONLY into that matching record's resulting epoch, and clear them again on any
            // subsequent independent checkpoint (advancing `compaction_epoch` and `turn_epoch` in
            // lockstep for each logical compaction).
            for cp_id in unseen_cps {
                let Some(cp_fp) = obs.observed_complete_cp_fingerprints.get(cp_id) else {
                    continue;
                };
                let matched_pending = skill_state
                    .pending_explicit_checkpoint_anchor
                    .as_deref()
                    .is_some_and(|a| {
                        checkpoint_matches_pending_anchor(
                            cp_id,
                            cp_fp,
                            a,
                            skill_state.pending_split_fingerprint.as_ref(),
                        )
                    });
                if matched_pending {
                    let mut stored_fp = cp_fp.clone();
                    if let Some(ref pend_fp) = skill_state.pending_split_fingerprint
                        && pend_fp.raw_len >= MIN_SPLIT_CHECKPOINT_BYTES
                        && pend_fp.raw_len < stored_fp.raw_len
                        && stored_fp.prefix_hashes.len() < MAX_CHECKPOINT_PREFIX_HASHES
                    {
                        stored_fp
                            .prefix_hashes
                            .insert(pend_fp.raw_len, pend_fp.raw_sha256.clone());
                    }
                    skill_state.last_checkpoint_identity = Some(cp_id.to_string());
                    skill_state
                        .seen_checkpoint_identities
                        .insert(cp_id.to_string());
                    skill_state
                        .seen_checkpoint_fingerprints
                        .insert(cp_id.to_string(), stored_fp);
                    skill_state.pending_explicit_checkpoint_anchor = None;
                    skill_state.pending_split_fingerprint = None;
                    out.dirty = true;
                    continue;
                }

                let mut stored_fp = cp_fp.clone();
                let carried_manual_reads =
                    if let Some(ref unres) = skill_state.unresolved_split_anchor {
                        match compare_prefix(unres, cp_fp) {
                            PrefixRelation::ProvenPrefix => {
                                if unres.raw_len >= MIN_SPLIT_CHECKPOINT_BYTES
                                    && unres.raw_len < stored_fp.raw_len
                                    && stored_fp.prefix_hashes.len() < MAX_CHECKPOINT_PREFIX_HASHES
                                {
                                    stored_fp
                                        .prefix_hashes
                                        .insert(unres.raw_len, unres.raw_sha256.clone());
                                }
                                std::mem::take(&mut skill_state.pending_unresolved_manual_reads)
                            }
                            PrefixRelation::Unresolved => {
                                std::mem::take(&mut skill_state.pending_unresolved_manual_reads)
                            }
                            PrefixRelation::ProvenDiverged => {
                                skill_state.pending_unresolved_manual_reads.clear();
                                BTreeSet::new()
                            }
                        }
                    } else {
                        skill_state.pending_unresolved_manual_reads.clear();
                        BTreeSet::new()
                    };

                skill_state.last_checkpoint_identity = Some(cp_id.to_string());
                skill_state
                    .seen_checkpoint_identities
                    .insert(cp_id.to_string());
                skill_state
                    .seen_checkpoint_fingerprints
                    .insert(cp_id.to_string(), stored_fp);
                skill_state.pending_explicit_checkpoint_anchor = None;
                skill_state.pending_split_fingerprint = None;
                skill_state.unresolved_split_anchor = None;
                skill_state.reset_on_compaction();
                for skill_key in carried_manual_reads {
                    skill_state.manually_read_skills.insert(skill_key.clone());
                    skill_state
                        .injected_skills
                        .insert(skill_key, "read_file".to_string());
                }
                out.committed_new = true;
                out.dirty = true;
                out.committed_checkpoints.push(cp_id.to_string());
            }
            if out.committed_new
                && let Some(hash) = obs.prompt_hash.as_deref()
            {
                skill_state.set_prompt_identity(hash, obs.prompt_redacted.as_deref());
            }
        }
    }

    // 2. Reconcile any split checkpoint observation (confirmed OR ambiguous rewrite of a tracked
    //    seen checkpoint location) using zero-plaintext cryptographic prefix conservation:
    //    - Passive callbacks (`!obs.explicit_compaction`) NEVER speculatively bump `compaction_epoch`
    //      on an incomplete record (so a duplicate-type override or non-checkpoint completion can
    //      never leave behind a phantom epoch advance — R26-H2); they hold provisional state in
    //      `unresolved_split_anchor` (withholding stale guidance and preserving intervening manual
    //      reads until completion proves replay, replacement, or non-checkpoint).
    //    - Ambiguous rewrites at known seen checkpoint locations (`SplitKind::Ambiguous`, even at
    //      1..19 bytes or late-`type` byte 128) likewise stay provisional in `unresolved_split_anchor`
    //      without premature epoch advancement (R26-H1).
    //    - Explicit `source: "compact"` on a confirmed `ProvenDiverged` split advances immediately
    //      and binds `pending_split_fingerprint` (preserving cross-workspace split correlation).
    if let (Some(split_fp), Some(split_kind)) =
        (obs.confirmed_split_fingerprint.as_ref(), obs.split_kind)
    {
        let allow_immediate_commit = obs.explicit_compaction && split_kind == SplitKind::Confirmed;
        let mut handled = false;
        // 2a. Preserve an already-accounted explicit `Initial(inode, offset)` anchor when the
        //     checkpoint starting at that exact location is observed mid-write (R27-H1).
        if skill_state.pending_split_fingerprint.is_none()
            && let Some(PendingCheckpointAnchor::Initial(init_in, init_off)) = skill_state
                .pending_explicit_checkpoint_anchor
                .as_deref()
                .and_then(parse_pending_checkpoint_anchor)
            && split_fp.inode == init_in
            && split_fp.offset == init_off
        {
            handled = true;
        }
        if !handled && let Some(ref pending_fp) = skill_state.pending_split_fingerprint {
            let compatible_extension = split_fp.inode == pending_fp.inode
                && split_fp.offset == pending_fp.offset
                && split_fp.raw_len >= pending_fp.raw_len
                && compare_prefix(pending_fp, split_fp) != PrefixRelation::ProvenDiverged;
            let compatible_subprefix = split_fp.inode == pending_fp.inode
                && split_fp.offset == pending_fp.offset
                && split_fp.raw_len < pending_fp.raw_len
                && compare_prefix(split_fp, pending_fp) != PrefixRelation::ProvenDiverged;
            if compatible_extension {
                if split_fp.raw_len > pending_fp.raw_len && split_fp.is_valid_split() {
                    let mut updated = split_fp.clone();
                    if pending_fp.raw_len >= MIN_SPLIT_CHECKPOINT_BYTES
                        && updated.prefix_hashes.len() < MAX_CHECKPOINT_PREFIX_HASHES
                    {
                        updated
                            .prefix_hashes
                            .insert(pending_fp.raw_len, pending_fp.raw_sha256.clone());
                    }
                    skill_state.pending_explicit_checkpoint_anchor =
                        Some(updated.format_split_anchor());
                    skill_state.pending_split_fingerprint = Some(updated);
                    out.dirty = true;
                }
                handled = true;
            } else if compatible_subprefix {
                handled = true;
            }
        }
        if !handled && let Some(unres) = skill_state.unresolved_split_anchor.clone() {
            let compatible_extension = split_fp.inode == unres.inode
                && split_fp.offset == unres.offset
                && split_fp.raw_len >= unres.raw_len
                && compare_prefix(&unres, split_fp) != PrefixRelation::ProvenDiverged;
            let compatible_subprefix = split_fp.inode == unres.inode
                && split_fp.offset == unres.offset
                && split_fp.raw_len < unres.raw_len
                && compare_prefix(split_fp, &unres) != PrefixRelation::ProvenDiverged;
            if compatible_extension {
                match best_split_relation_against_seen(
                    split_fp,
                    &skill_state.seen_checkpoint_fingerprints,
                ) {
                    SplitSeenRelation::ExactCompleteReplay
                        if split_kind == SplitKind::Confirmed =>
                    {
                        skill_state.unresolved_split_anchor = None;
                        skill_state.pending_unresolved_manual_reads.clear();
                        out.dirty = true;
                    }
                    SplitSeenRelation::ProvenDiverged if allow_immediate_commit => {
                        let carried =
                            std::mem::take(&mut skill_state.pending_unresolved_manual_reads);
                        skill_state.unresolved_split_anchor = None;
                        skill_state.pending_explicit_checkpoint_anchor =
                            Some(split_fp.format_split_anchor());
                        skill_state.pending_split_fingerprint = Some(split_fp.clone());
                        skill_state.reset_on_compaction();
                        for skill_key in carried {
                            skill_state.manually_read_skills.insert(skill_key.clone());
                            skill_state
                                .injected_skills
                                .insert(skill_key, "read_file".to_string());
                        }
                        if let Some(hash) = obs.prompt_hash.as_deref() {
                            skill_state.set_prompt_identity(hash, obs.prompt_redacted.as_deref());
                        }
                        out.committed_new = true;
                        out.dirty = true;
                        out.committed_split = Some(split_fp.clone());
                    }
                    SplitSeenRelation::ExactCompleteReplay
                    | SplitSeenRelation::ProvisionalPrefix
                    | SplitSeenRelation::ProvenDiverged => {
                        if split_fp.raw_len > unres.raw_len {
                            let mut updated = split_fp.clone();
                            if unres.raw_len >= MIN_SPLIT_CHECKPOINT_BYTES
                                && updated.prefix_hashes.len() < MAX_CHECKPOINT_PREFIX_HASHES
                            {
                                updated
                                    .prefix_hashes
                                    .insert(unres.raw_len, unres.raw_sha256);
                            }
                            skill_state.unresolved_split_anchor = Some(updated);
                            out.dirty = true;
                        }
                    }
                }
                handled = true;
            } else if compatible_subprefix {
                handled = true;
            }
        }
        if !handled {
            let rel = best_split_relation_against_seen(
                split_fp,
                &skill_state.seen_checkpoint_fingerprints,
            );
            match rel {
                SplitSeenRelation::ExactCompleteReplay if split_kind == SplitKind::Confirmed => {
                    if skill_state.unresolved_split_anchor.is_some() {
                        skill_state.unresolved_split_anchor = None;
                        skill_state.pending_unresolved_manual_reads.clear();
                        out.dirty = true;
                    }
                }
                SplitSeenRelation::ProvenDiverged if allow_immediate_commit => {
                    skill_state.unresolved_split_anchor = None;
                    skill_state.pending_unresolved_manual_reads.clear();
                    skill_state.pending_explicit_checkpoint_anchor =
                        Some(split_fp.format_split_anchor());
                    skill_state.pending_split_fingerprint = Some(split_fp.clone());
                    skill_state.reset_on_compaction();
                    if let Some(hash) = obs.prompt_hash.as_deref() {
                        skill_state.set_prompt_identity(hash, obs.prompt_redacted.as_deref());
                    }
                    out.committed_new = true;
                    out.dirty = true;
                    out.committed_split = Some(split_fp.clone());
                }
                SplitSeenRelation::ExactCompleteReplay
                | SplitSeenRelation::ProvisionalPrefix
                | SplitSeenRelation::ProvenDiverged => {
                    // Only start a brand-new `unresolved_split_anchor` when `split_fp` is
                    // `Confirmed` (`raw_len >= 20`) OR sits at a known seen checkpoint location;
                    // a diverged `Ambiguous` tail at a never-seen location must not start a new
                    // provisional anchor (it instead lets Step 2b discharge the replaced split).
                    let is_seen_location = skill_state
                        .seen_checkpoint_fingerprints
                        .values()
                        .any(|fp| fp.inode == split_fp.inode && fp.offset == split_fp.offset);
                    let can_start_provisional = split_kind == SplitKind::Confirmed
                        || (split_kind == SplitKind::Ambiguous && is_seen_location);
                    if can_start_provisional {
                        skill_state.pending_explicit_checkpoint_anchor = None;
                        skill_state.pending_split_fingerprint = None;
                        skill_state.unresolved_split_anchor = Some(split_fp.clone());
                        skill_state.pending_unresolved_manual_reads.clear();
                        out.dirty = true;
                    }
                }
            }
        }
    }

    // 2b. Terminal non-checkpoint / truncation / inode-swap resolution (R26-H2 + R27-H2):
    //     When an authoritative live transcript observation shows that the tracked split offset
    //     no longer holds a compatible active split tail (completed as a non-checkpoint line,
    //     ruled out by syntax/closed non-checkpoint/duplicate-type override, replaced by an
    //     unrelated ambiguous record at an unseen offset, truncated away, or inode swapped),
    //     discharge the provisional/split-pending anchor cleanly without advancing epoch.
    if let Some(boundary) = obs.transcript_tail_boundary {
        let is_compatible_open_tail = |tracked: &CheckpointFingerprint| -> bool {
            obs.confirmed_split_fingerprint.as_ref().is_some_and(|s| {
                s.inode == tracked.inode
                    && s.offset == tracked.offset
                    && (compare_prefix(tracked, s) != PrefixRelation::ProvenDiverged
                        || compare_prefix(s, tracked) != PrefixRelation::ProvenDiverged)
            })
        };
        if let Some(ref unres) = skill_state.unresolved_split_anchor {
            let same_tail_still_open = is_compatible_open_tail(unres);
            let location_terminated = !same_tail_still_open
                && (boundary.inode != unres.inode
                    || boundary.complete_end <= unres.offset
                    || boundary.scanned_from_start);
            if location_terminated {
                skill_state.unresolved_split_anchor = None;
                skill_state.pending_unresolved_manual_reads.clear();
                out.dirty = true;
            }
        }
        if let Some(ref pend) = skill_state.pending_split_fingerprint {
            let same_tail_still_open = is_compatible_open_tail(pend);
            let location_terminated = !same_tail_still_open
                && (boundary.inode != pend.inode
                    || boundary.complete_end <= pend.offset
                    || boundary.scanned_from_start);
            if location_terminated {
                skill_state.pending_split_fingerprint = None;
                skill_state.pending_explicit_checkpoint_anchor = None;
                out.dirty = true;
            }
        }
    }

    // 3. Transcript-backed explicit compaction when NO checkpoint record exists yet (empty or
    //    ordinary-only transcript): commit at most ONCE by binding `pending_explicit_checkpoint_anchor`,
    //    so repeated explicit retries against unchanged or appended ordinary records stay strictly
    //    idempotent (never advancing epoch 1 -> 2 -> 3 without a checkpoint!).
    if !out.committed_new
        && let Some(anchor) = obs.initial_transcript_anchor.as_deref()
        && skill_state.last_checkpoint_identity.is_none()
        && skill_state.seen_checkpoint_identities.is_empty()
        && skill_state.pending_explicit_checkpoint_anchor.is_none()
        && skill_state.pending_split_fingerprint.is_none()
        && skill_state.unresolved_split_anchor.is_none()
    {
        skill_state.pending_explicit_checkpoint_anchor = Some(anchor.to_string());
        skill_state.reset_on_compaction();
        if let Some(hash) = obs.prompt_hash.as_deref() {
            skill_state.set_prompt_identity(hash, obs.prompt_redacted.as_deref());
        }
        out.committed_new = true;
        out.dirty = true;
        out.committed_initial_anchor = true;
    }

    // 4. Transcript-less explicit compaction (Grok/Claude/Codex `source: "compact"` without
    //    `transcriptPath`): commit cleanly every time.
    if !out.committed_new && obs.explicit_compaction && !obs.has_transcript {
        skill_state.pending_explicit_checkpoint_anchor = None;
        skill_state.pending_split_fingerprint = None;
        skill_state.unresolved_split_anchor = None;
        skill_state.pending_unresolved_manual_reads.clear();
        skill_state.reset_on_compaction();
        if let Some(hash) = obs.prompt_hash.as_deref() {
            skill_state.set_prompt_identity(hash, obs.prompt_redacted.as_deref());
        }
        out.committed_new = true;
        out.dirty = true;
    }

    // 5. Genuine user-turn advancement (R12-H3 + R21-H2 + R29-M1):
    //    Derives turn admission strictly from canonical pre-step `skill_state` independently of
    //    callback-level checkpoint batching:
    //    - When no compaction committed (`!out.committed_new`), admits `always_advance_turn`, a
    //      genuinely new prompt (`prompt_changed`), or the very first turn (`is_first_turn`).
    //    - When a compaction DID commit (`out.committed_new`), a brand-new session
    //      (`prev_turn_epoch == 0`) already opened turn 1 via `reset_on_compaction()`, whereas
    //      an already-active session (`prev_turn_epoch > 0`) carrying a genuinely new user turn
    //      (`always_advance_turn || prompt_changed`) still advances `turn_epoch` identically to
    //      observing the turn start and compaction in separate callbacks.
    if obs.is_turn_start {
        let prompt_changed = obs.prompt_hash.as_deref().is_some_and(|_| {
            if prev_has_prompt {
                !prev_prompt_matches
            } else {
                !prev_spent_this_turn
            }
        });
        let is_first_turn = prev_turn_epoch == 0 && !prev_spent_this_turn;
        let should_advance_turn = if out.committed_new {
            prev_turn_epoch > 0 && (obs.always_advance_turn || prompt_changed)
        } else {
            obs.always_advance_turn || prompt_changed || is_first_turn
        };
        if should_advance_turn {
            skill_state.turn_epoch = skill_state.turn_epoch.saturating_add(1);
            skill_state.injected_skill_count_this_turn = 0;
            if let Some(hash) = obs.prompt_hash.as_deref() {
                skill_state.set_prompt_identity(hash, obs.prompt_redacted.as_deref());
                out.advanced_turn_prompt_hash = Some(hash.to_string());
            }
            out.advanced_turn = true;
            out.dirty = true;
        } else if !skill_state.has_prompt()
            && let Some(hash) = obs.prompt_hash.as_deref()
        {
            skill_state.set_prompt_identity(hash, obs.prompt_redacted.as_deref());
            out.dirty = true;
        }
    }

    // 6. Ordered manual skill-read consumption (R21-H1 + R21-H3 + R23-H1):
    //    Applied strictly AFTER Steps 0..4 compaction reconciliation so a `PostToolUse` carrying
    //    both a newly visible checkpoint and a successful manual `SKILL.md` read resets old
    //    epoch state first and records the manual read at the new epoch identically under
    //    uncontended execution and lock-contended spool replay. While `unresolved_split_anchor`
    //    is active, also mirrors manual reads into `pending_unresolved_manual_reads` so resolving
    //    to a new replacement checkpoint carries them cleanly into the new epoch.
    for skill_key in &obs.manual_read_skills {
        if skill_state.manually_read_skills.insert(skill_key.clone()) {
            out.dirty = true;
        }
        if !skill_state.injected_skills.contains_key(skill_key) {
            skill_state
                .injected_skills
                .insert(skill_key.clone(), "read_file".to_string());
            out.dirty = true;
        }
        if skill_state.unresolved_split_anchor.is_some()
            && skill_state
                .pending_unresolved_manual_reads
                .insert(skill_key.clone())
        {
            out.dirty = true;
        }
    }

    out
}

/// Writes a single immutable event file inside `spool_dir` using `create_new` + exclusive file
/// lock held across `write_all` + `rename`, guaranteeing any unlocked non-empty `.tmp` left behind
/// by an interrupted writer is provably abandoned and safe to reclaim (R12-H2 + R14-M2).
pub(in crate::hooks) fn write_spool_event_in_dir(
    spool_dir: &Path,
    base_name: &str,
    serialized: &str,
) -> Option<PathBuf> {
    let final_path = spool_dir.join(base_name);
    let tmp_path = spool_dir.join(format!(".{base_name}.tmp"));

    // Retry briefly on `NotFound` in case a concurrent flush removed the empty spool directory
    // between `create_dir_all` and `open`/`rename`.
    for _ in 0..3 {
        if !spool_dir.is_dir() && fs::create_dir_all(spool_dir).is_err() {
            return None;
        }
        let open_res = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path);
        match open_res {
            Ok(mut tmp_file) => {
                if tmp_file.lock().is_err()
                    || tmp_file.write_all(serialized.as_bytes()).is_err()
                    || tmp_file.flush().is_err()
                {
                    drop(tmp_file);
                    let _ = fs::remove_file(&tmp_path);
                    return None;
                }
                match fs::rename(&tmp_path, &final_path) {
                    Ok(()) => {
                        drop(tmp_file);
                        return Some(final_path);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        drop(tmp_file);
                        let _ = fs::remove_file(&tmp_path);
                    }
                    Err(_) => {
                        drop(tmp_file);
                        let _ = fs::remove_file(&tmp_path);
                        return None;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    None
}

/// Lock-free, per-event atomic spool writer across session-wide storage tiers (R12-H2 + R14-H1):
/// 1. Primary: `<fireclick_home>/stores/user/pending-compaction-<tag>.d/<event_id>`
/// 2. Secondary (when `stores/user` is read-only): `<fireclick_home>/pending-compaction-<tag>.d/<event_id>`
/// 3. Tertiary (when `$FIRECLICK_HOME` itself is read-only): private `0700` owner-verified temp dir.
///
/// Every workspace and stateless callback discovers and drains ALL tiers in global arrival order.
pub(in crate::hooks) fn record_pending_compaction_file(
    home: &fc_core::FireclickHome,
    session_id: &str,
    obs: &CompactionObservation,
) -> Option<PathBuf> {
    let base_name = if is_valid_spool_event_filename(&obs.event_id) {
        obs.event_id.clone()
    } else {
        next_spool_event_filename()
    };
    let mut stored_obs = obs.clone();
    stored_obs.event_id.clone_from(&base_name);
    if !stored_obs.validate_for_spool(&base_name) {
        return None;
    }
    let serialized = serde_json::to_string(&stored_obs).ok()?;

    let primary = primary_pending_compaction_spool_dir(home, session_id);
    if let Some(p) = write_spool_event_in_dir(&primary, &base_name, &serialized) {
        return Some(p);
    }
    let home_fb = home_fallback_pending_compaction_spool_dir(home, session_id);
    if let Some(p) = write_spool_event_in_dir(&home_fb, &base_name, &serialized) {
        return Some(p);
    }
    if let Some(temp_parent) = create_tertiary_spool_parent(home) {
        let tag = session_state_tag(session_id);
        let temp_dir = temp_parent.join(format!("pending-compaction-{tag}.d"));
        if let Some(p) = write_spool_event_in_dir(&temp_dir, &base_name, &serialized) {
            return Some(p);
        }
    }
    None
}

pub(in crate::hooks) fn record_pending_compaction(
    home: &fc_core::FireclickHome,
    session_id: &str,
    obs: &CompactionObservation,
) -> bool {
    record_pending_compaction_file(home, session_id, obs).is_some()
}

/// Safely reclaims abandoned spool `.tmp` files left behind by interrupted writers without ever
/// interfering with a live concurrent writer (which holds an exclusive lock from before the first
/// byte written through `fs::rename` completion — R14-M2).
pub(in crate::hooks) fn reclaim_abandoned_spool_tmps(tmp_paths: &[PathBuf]) {
    for tmp_path in tmp_paths {
        let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(tmp_path) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let Ok(meta) = file.metadata() else {
            continue;
        };
        let stale_empty = meta
            .modified()
            .ok()
            .and_then(|m| SystemTime::now().duration_since(m).ok())
            .is_some_and(|age| age >= Duration::from_secs(5));
        if meta.len() > 0 || stale_empty {
            let _ = fs::remove_file(tmp_path);
        }
    }
}

/// Flushes ALL deferred per-event spool files across every session-wide spool tier while holding
/// `.skill-session.lock`, using a strict 3-phase crash-safe protocol (R13-H2 + R14-H1/H2/M1/M2):
/// 1. Scan all tiers into global `BTreeMap<event_id, Vec<PathBuf>>`, reclaim abandoned `.tmp`
///    files, and strictly read, parse, AND semantically validate ALL unconsumed copies BEFORE
///    mutating state (failing closed on any unreadable, malformed, or conflicting copy).
/// 2. Apply unconsumed observations once in lexicographical arrival order via
///    `apply_compaction_observation_step`, record `event_id` atomically in
///    `skill_state.consumed_spool_events`, and save `SessionSkillState` durably.
/// 3. Unlink EVERY durable copy of each committed `event_id` across all tiers, pruning `event_id`
///    from `consumed_spool_events` ONLY once ALL copies are confirmed gone. If any unlink fails,
///    retain `consumed_spool_events` and return `Err(())` so retries stay 100% idempotent.
pub(in crate::hooks) fn apply_pending_compaction_locked(
    skill_state: &mut SessionSkillState,
    home: &fc_core::FireclickHome,
    session_id: &str,
    transcript_path: Option<&Path>,
) -> Result<PendingFlushResult, PendingFlushError> {
    if !skill_state.lock_held || skill_state.state_unreadable {
        return Err(PendingFlushError::IndeterminateBarrier);
    }

    let tertiary_root = stable_tertiary_spool_root();
    let cleanup_empty_spool_dirs = |dirs: &[PathBuf]| {
        for dir in dirs {
            if fs::remove_dir(dir).is_ok()
                && let Some(parent) = dir.parent()
                && parent.starts_with(&tertiary_root)
                && parent != tertiary_root.as_path()
            {
                let _ = fs::remove_dir(parent);
            }
        }
    };

    let mut res = PendingFlushResult::default();
    for _pass in 0..8 {
        // Phase 1: Strictly discover, parse, and validate ALL unconsumed events across all three
        // tiers via the exact same `load_validated_spool_batch` helper used by obligation discovery.
        let batch =
            load_validated_spool_batch(home, session_id, &skill_state.consumed_spool_events)
                .map_err(|()| PendingFlushError::IndeterminateBarrier)?;

        if !batch.tmp_files.is_empty() {
            reclaim_abandoned_spool_tmps(&batch.tmp_files);
        }

        if batch.to_apply.is_empty() && batch.already_committed.is_empty() {
            if !skill_state.consumed_spool_events.is_empty() {
                skill_state.consumed_spool_events.clear();
                let _ = skill_state.save(home, session_id);
            }
            cleanup_empty_spool_dirs(&batch.existing_dirs);
            return Ok(res);
        }

        // Phase 2: Apply unconsumed events atomically on a working copy (rehydrating any missing
        // split evidence from verified live transcript bytes, or failing closed on incomplete
        // evidence without mutating `skill_state`), then save state + `consumed_spool_events`.
        let mut cleanup_targets: Vec<(String, Vec<PathBuf>)> = batch.already_committed;
        if !batch.to_apply.is_empty() {
            let mut working_state = skill_state.clone();
            let mut pass_res = PendingFlushResult::default();
            for (name, paths, mut obs) in batch.to_apply {
                rehydrate_observation_for_state(&working_state, &mut obs, transcript_path);
                let step = apply_compaction_observation_step(&mut working_state, &obs);
                if step.evidence_incomplete {
                    return Err(PendingFlushError::IndeterminateBarrier);
                }
                pass_res.checkpoints.extend(step.committed_checkpoints);
                if let Some(split_fp) = step.committed_split {
                    pass_res.splits.push(split_fp);
                }
                if step.committed_initial_anchor {
                    pass_res.had_initial_anchor = true;
                }
                if let Some(ph) = step.advanced_turn_prompt_hash {
                    pass_res.advanced_turn_prompt_hashes.push(ph);
                }
                working_state.consumed_spool_events.insert(name.clone());
                cleanup_targets.push((name, paths));
            }
            if !working_state.save(home, session_id) {
                return Err(PendingFlushError::SaveOrCleanup);
            }
            *skill_state = working_state;
            res.checkpoints.extend(pass_res.checkpoints);
            res.splits.extend(pass_res.splits);
            res.had_initial_anchor |= pass_res.had_initial_anchor;
            res.advanced_turn_prompt_hashes
                .extend(pass_res.advanced_turn_prompt_hashes);
        }

        // Phase 3: Unlink EVERY copy of each committed event; prune `event_id` from
        // `consumed_spool_events` ONLY once ALL copies are confirmed gone (R14-H1).
        let mut cleanup_incomplete = false;
        let mut pruned_ids = false;
        for (name, paths) in cleanup_targets {
            let mut all_removed = true;
            for path in paths {
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => {
                        all_removed = false;
                        cleanup_incomplete = true;
                    }
                }
            }
            if all_removed && skill_state.consumed_spool_events.remove(&name) {
                pruned_ids = true;
            }
        }
        if pruned_ids {
            let _ = skill_state.save(home, session_id);
        }
        if cleanup_incomplete {
            return Err(PendingFlushError::SaveOrCleanup);
        }

        cleanup_empty_spool_dirs(&batch.existing_dirs);

        match inspect_pending_compaction_status(home, session_id) {
            PendingSpoolStatus::None => return Ok(res),
            PendingSpoolStatus::Unreadable => return Err(PendingFlushError::IndeterminateBarrier),
            PendingSpoolStatus::HasCommittedEvents => {
                // Concurrent writer dropped a new event file — drain in next pass.
            }
        }
    }
    match inspect_pending_compaction_status(home, session_id) {
        PendingSpoolStatus::None => Ok(res),
        PendingSpoolStatus::HasCommittedEvents => Err(PendingFlushError::SaveOrCleanup),
        PendingSpoolStatus::Unreadable => Err(PendingFlushError::IndeterminateBarrier),
    }
}

/// Resolves the authoritative shared session drain state (`session_exists`, `compaction_epoch`,
/// `injected_skills`, `manually_read_skills`), flushing any deferred session-wide spool first.
/// Returns `Err(())` (fail closed) if a pending transition cannot yet be committed OR if an
/// existing `skill-session-<tag>.json` snapshot is unreadable/corrupt (R14-H2 + R21-H3 + R22-H3).
pub(in crate::hooks) fn resolve_current_skill_drain_state(
    home: &fc_core::FireclickHome,
    session_id: &str,
) -> Result<SkillDrainState, ()> {
    match inspect_pending_compaction_status(home, session_id) {
        PendingSpoolStatus::None => {
            let p = SessionSkillState::path(home, session_id);
            match load_json_state_validated::<SessionSkillState>(
                &p,
                SessionSkillState::validate_persisted,
            ) {
                StateLoadResult::Loaded(st) => Ok(SkillDrainState {
                    session_exists: true,
                    has_unresolved_split: st.unresolved_split_anchor.is_some(),
                    compaction_epoch: st.compaction_epoch,
                    injected_skills: st.injected_skills,
                    manually_read_skills: st.manually_read_skills,
                }),
                StateLoadResult::NotFound => Ok(SkillDrainState {
                    session_exists: false,
                    has_unresolved_split: false,
                    compaction_epoch: 0,
                    injected_skills: BTreeMap::new(),
                    manually_read_skills: BTreeSet::new(),
                }),
                StateLoadResult::Unreadable => Err(()),
            }
        }
        PendingSpoolStatus::HasCommittedEvents => {
            let (skill_state, _lock) = SessionSkillState::load_locked(home, session_id);
            if skill_state.lock_held && !skill_state.state_unreadable {
                let exists = inspect_file_exists(&SessionSkillState::path(home, session_id))?;
                Ok(SkillDrainState {
                    session_exists: exists,
                    has_unresolved_split: skill_state.unresolved_split_anchor.is_some(),
                    compaction_epoch: skill_state.compaction_epoch,
                    injected_skills: skill_state.injected_skills,
                    manually_read_skills: skill_state.manually_read_skills,
                })
            } else {
                Err(())
            }
        }
        PendingSpoolStatus::Unreadable => Err(()),
    }
}

pub(in crate::hooks) fn resolve_current_skill_epoch(
    home: &fc_core::FireclickHome,
    session_id: &str,
) -> Result<u64, ()> {
    resolve_current_skill_drain_state(home, session_id).map(|st| st.compaction_epoch)
}

/// Shared session-level compaction, transcript-baseline, user-turn, and manual-read transition
/// used identically across local, trusted-remote, lazy `GlobalUser`, and layer-disabled hook
/// dispatch paths as the sole authority for shared session state (R19-H1 + R20-H1..H3 + R21-H1..H3).
pub(in crate::hooks) fn reconcile_session_compaction(
    home: &fc_core::FireclickHome,
    session_id: &str,
    trigger: CompactionTrigger,
    evidence: &TranscriptCompactionEvidence,
    prompt: Option<&str>,
    turn_mode: TurnAdvanceMode,
    manual_read_skills: &BTreeSet<String>,
) -> CompactionOutcome {
    let transcript_path = evidence.transcript_path.as_deref();
    let mut obs = CompactionObservation::from_evidence(
        trigger,
        evidence,
        prompt,
        turn_mode,
        manual_read_skills,
    );
    if !obs.has_compaction_signal()
        && !obs.has_transcript
        && !obs.is_turn_start
        && obs.manual_read_skills.is_empty()
    {
        return match resolve_current_skill_epoch(home, session_id) {
            Ok(epoch) => CompactionOutcome::NotCompaction {
                epoch,
                advanced_turn: false,
            },
            Err(()) => CompactionOutcome::PersistFailed { observed_epoch: 0 },
        };
    }
    if !obs.has_compaction_signal()
        && inspect_pending_compaction_status(home, session_id) == PendingSpoolStatus::None
        && let Ok(st) = SessionSkillState::try_load(home, session_id)
    {
        let transcript_ok = !obs.has_transcript
            || (st.transcript_baselined
                && st.unresolved_split_anchor.is_none()
                && st.pending_split_fingerprint.is_none());
        let turn_ok = !obs.is_turn_start
            || (!obs.always_advance_turn
                && st.turn_epoch > 0
                && obs
                    .prompt_hash
                    .as_deref()
                    .is_none_or(|h| st.has_prompt() && st.matches_prompt_hash(h)));
        let manual_reads_ok = obs.manual_read_skills.iter().all(|k| {
            st.manually_read_skills.contains(k)
                && st.injected_skills.contains_key(k)
                && (st.unresolved_split_anchor.is_none()
                    || st.pending_unresolved_manual_reads.contains(k))
        });
        if transcript_ok && turn_ok && manual_reads_ok {
            return CompactionOutcome::NotCompaction {
                epoch: st.compaction_epoch,
                advanced_turn: false,
            };
        }
    }

    let (mut skill_state, _skill_lock) = SessionSkillState::load_locked_raw(home, session_id);
    if !skill_state.lock_held || skill_state.state_unreadable {
        if !skill_state.state_unreadable || !obs.has_transcript {
            let _ = record_pending_compaction(home, session_id, &obs);
        }
        return CompactionOutcome::PersistFailed {
            observed_epoch: skill_state.compaction_epoch,
        };
    }

    let flush_res = match apply_pending_compaction_locked(
        &mut skill_state,
        home,
        session_id,
        transcript_path,
    ) {
        Ok(res) => res,
        Err(err) => {
            if !(err == PendingFlushError::IndeterminateBarrier && obs.has_transcript) {
                let _ = record_pending_compaction(home, session_id, &obs);
            }
            return CompactionOutcome::PersistFailed {
                observed_epoch: skill_state.compaction_epoch,
            };
        }
    };

    let prev_epoch = skill_state.compaction_epoch;
    rehydrate_observation_for_state(&skill_state, &mut obs, transcript_path);
    let step = apply_compaction_observation_step(&mut skill_state, &obs);
    if step.evidence_incomplete {
        return CompactionOutcome::PersistFailed {
            observed_epoch: prev_epoch,
        };
    }
    let mut committed_new_this_call = step.committed_new;
    let mut advanced_turn_this_call = step.advanced_turn;
    let mut dirty = step.dirty;

    // If an earlier lock-contended retry of THIS exact checkpoint/anchor was just committed by
    // `apply_pending_compaction_locked` above, surface `CommittedNew` (without double-advancing
    // `compaction_epoch`) so the caller refreshes briefs/cursors and avoids double-incrementing
    // `turn_epoch`.
    if !committed_new_this_call && !step.baselined_fresh && obs.has_compaction_signal() {
        let matched_flushed_cp = obs.observed_complete_cps.iter().any(|cp| {
            flush_res.checkpoints.iter().any(|c| c == cp)
                || obs
                    .observed_complete_cp_fingerprints
                    .get(cp)
                    .is_some_and(|cp_fp| {
                        flush_res
                            .splits
                            .iter()
                            .any(|sp| compare_prefix(sp, cp_fp) == PrefixRelation::ProvenPrefix)
                    })
        });
        let matched_flushed_split =
            obs.confirmed_split_fingerprint
                .as_ref()
                .is_some_and(|split_fp| {
                    flush_res.splits.iter().any(|sp| {
                        sp == split_fp
                            || compare_prefix(sp, split_fp) == PrefixRelation::ProvenPrefix
                            || compare_prefix(split_fp, sp) == PrefixRelation::ProvenPrefix
                    })
                });
        let matched_flushed_initial = obs.initial_transcript_anchor.is_some()
            && skill_state.last_checkpoint_identity.is_none()
            && skill_state.seen_checkpoint_identities.is_empty()
            && flush_res.had_initial_anchor;

        if matched_flushed_cp || matched_flushed_split || matched_flushed_initial {
            committed_new_this_call = true;
            if let Some(hash) = obs.prompt_hash.as_deref()
                && skill_state.set_prompt_identity(hash, obs.prompt_redacted.as_deref())
            {
                dirty = true;
            }
        }
    }
    if !committed_new_this_call
        && !advanced_turn_this_call
        && !step.baselined_fresh
        && obs.is_turn_start
        && obs.prompt_hash.as_deref().is_some_and(|h| {
            flush_res
                .advanced_turn_prompt_hashes
                .iter()
                .any(|fh| fh == h)
        })
    {
        advanced_turn_this_call = true;
    }

    if dirty && !skill_state.save(home, session_id) {
        let _ = record_pending_compaction(home, session_id, &obs);
        return CompactionOutcome::PersistFailed {
            observed_epoch: prev_epoch,
        };
    }

    if committed_new_this_call {
        CompactionOutcome::CommittedNew {
            epoch: skill_state.compaction_epoch,
        }
    } else if step.baselined_fresh || !obs.has_compaction_signal() {
        CompactionOutcome::NotCompaction {
            epoch: skill_state.compaction_epoch,
            advanced_turn: advanced_turn_this_call,
        }
    } else {
        CompactionOutcome::DuplicateCheckpoint {
            epoch: skill_state.compaction_epoch,
            advanced_turn: advanced_turn_this_call,
        }
    }
}

/// Reconciles any newly visible Antigravity `transcriptPath` checkpoint AND any validated manual
/// `SKILL.md` read atomically on `PreToolUse` / `PostToolUse` BEFORE loading `SessionSkillState`,
/// evaluating Tier-1 budgets, or draining/pruning staged deliveries (R20-H1 + R21-H1 + R21-H3).
pub(in crate::hooks) fn reconcile_tool_event_transcript_compaction(
    home: &fc_core::FireclickHome,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    state: &mut SessionHookState,
    manual_read_skills: &BTreeSet<String>,
) -> (CompactionOutcome, bool) {
    let prev_cp_offset = state.last_checkpoint_offset;
    let prev_cp_inode = state.last_checkpoint_inode;
    let prev_cp_tail_hash = state.last_checkpoint_tail_hash.clone();
    let tp_buf = (target == HookTarget::Antigravity)
        .then(|| payload_transcript_path(payload))
        .flatten();
    let tp_ref = tp_buf.as_deref();
    let obligations = if tp_ref.is_some() {
        match collect_shared_checkpoint_obligations(home, session_id, tp_ref) {
            ObligationDiscovery::Complete(ob) => Some(ob),
            ObligationDiscovery::Indeterminate => {
                return (
                    CompactionOutcome::PersistFailed { observed_epoch: 0 },
                    false,
                );
            }
        }
    } else {
        None
    };
    let scan = if tp_ref.is_some() {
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
    let mut dirty = scan.state_changed;
    let transcript_evidence = if tp_ref.is_some() {
        collect_antigravity_transcript_evidence(payload, scan, false, obligations.as_ref())
    } else {
        TranscriptCompactionEvidence::default()
    };
    if !transcript_evidence.has_transcript && manual_read_skills.is_empty() {
        return (
            CompactionOutcome::NotCompaction {
                epoch: 0,
                advanced_turn: false,
            },
            false,
        );
    }
    let outcome = reconcile_session_compaction(
        home,
        session_id,
        CompactionTrigger::Passive,
        &transcript_evidence,
        None,
        TurnAdvanceMode::NotTurnStart,
        manual_read_skills,
    );
    let prune_manual = |st: &mut SessionHookState, epoch: u64| -> bool {
        prune_staged_skills_by_epoch_and_manual(st, epoch, manual_read_skills)
    };
    match outcome {
        CompactionOutcome::CommittedNew { epoch } => {
            reset_session_brief_state_on_compaction(state);
            let _ = prune_manual(state, epoch);
            dirty = true;
        }
        CompactionOutcome::DuplicateCheckpoint { epoch, .. }
        | CompactionOutcome::NotCompaction { epoch, .. } => {
            if prune_manual(state, epoch) {
                dirty = true;
            }
            if epoch > state.last_brief_compaction_epoch {
                reset_session_brief_state_on_compaction(state);
                dirty = true;
            }
        }
        CompactionOutcome::PersistFailed { .. } => {
            state.last_checkpoint_offset = prev_cp_offset;
            state.last_checkpoint_inode = prev_cp_inode;
            state.last_checkpoint_tail_hash = prev_cp_tail_hash;
            dirty = false;
        }
    }
    (outcome, dirty)
}

/// Reconciles shared session compaction, turn advancement, and manual skill-read suppression
/// atomically on early-return dispatch paths (lazy `GlobalUser`, layer-disabled remote mounts,
/// layer-disabled local workspaces) without opening or creating project SQLite stores
/// (R19-H1 + R20-H1 + R20-H2 + R21-H1 + R21-H3).
pub(in crate::hooks) fn reconcile_stateless_early_return_compaction(
    home: &fc_core::FireclickHome,
    skills_cfg: &fc_core::SkillsConfig,
    target: HookTarget,
    event_kind: HookEventKind,
    raw_event_name: &str,
    session_id: &str,
    payload: &Value,
) {
    if !matches!(
        event_kind,
        HookEventKind::SessionStart
            | HookEventKind::TurnStart
            | HookEventKind::PreToolUse
            | HookEventKind::PostToolUse
    ) {
        return;
    }
    let has_session_file =
        inspect_file_exists(&SessionSkillState::path(home, session_id)).unwrap_or(true);
    let has_pending = has_pending_compaction(home, session_id);
    let is_session_start = event_kind == HookEventKind::SessionStart;
    let is_turn_event = event_kind == HookEventKind::TurnStart;
    let explicit_compaction = (is_session_start || is_turn_event)
        && is_compaction_or_resume_event(payload, raw_event_name);
    let inv_num = payload
        .get("invocationNum")
        .or_else(|| payload.get("invocation_num"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let turn_mode = if is_turn_event {
        TurnAdvanceMode::from_hook(target, false, inv_num)
    } else {
        TurnAdvanceMode::NotTurnStart
    };
    let tp_buf = (target == HookTarget::Antigravity)
        .then(|| payload_transcript_path(payload))
        .flatten();
    let tp_ref = tp_buf.as_deref();
    let evidence = if tp_ref.is_some() {
        let obligations = match collect_shared_checkpoint_obligations(home, session_id, tp_ref) {
            ObligationDiscovery::Complete(ob) => ob,
            ObligationDiscovery::Indeterminate => return,
        };
        let scan = latest_antigravity_checkpoint_scan_with_lens(payload, Some(&obligations));
        collect_antigravity_transcript_evidence(
            payload,
            scan,
            explicit_compaction,
            Some(&obligations),
        )
    } else {
        TranscriptCompactionEvidence::default()
    };
    let manual_read_skills = if event_kind == HookEventKind::PostToolUse {
        resolve_validated_manual_skill_reads(home, skills_cfg, payload)
    } else {
        BTreeSet::new()
    };
    let trigger = CompactionTrigger::from_hook(target, is_session_start, explicit_compaction);
    let has_skill_catalog = skills_cfg.auto_inject
        && (home.user_skills_db_path().is_file()
            || fc_core::expand_skill_catalog_dirs(&skills_cfg.catalog_dirs, &|k| env::var(k).ok())
                .iter()
                .any(|d| d.is_dir()));
    let should_reconcile_turn =
        turn_mode.is_turn_start() && (has_skill_catalog || has_session_file || has_pending);
    if explicit_compaction
        || evidence.has_transcript
        || should_reconcile_turn
        || !manual_read_skills.is_empty()
        || has_pending
    {
        let prompt = if is_session_start || is_turn_event {
            extract_prompt_text(payload)
        } else {
            None
        };
        let _ = reconcile_session_compaction(
            home,
            session_id,
            trigger,
            &evidence,
            prompt.as_deref(),
            turn_mode,
            &manual_read_skills,
        );
    }
}
