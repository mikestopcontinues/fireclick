use super::super::{
    BTreeMap, BTreeSet, Deserialize, PathBuf, Read, Seek, SeekFrom, Serialize, Value, fs,
};
use super::spool::{is_valid_sha256_hex, payload_transcript_path};

pub(in crate::hooks) fn file_inode_id(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        meta.ino()
    }
    #[cfg(not(unix))]
    {
        meta.created()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| {
                u64::try_from(d.as_nanos() & u128::from(u64::MAX)).unwrap_or(0)
            })
    }
}

/// Finds the byte offset immediately after the last `\n` in `[min_offset..file_len]` so cursor
/// advancement (including `SessionStart` `advance_only`) NEVER stops mid-JSONL-record.
pub(in crate::hooks) fn find_last_complete_line_offset(
    file: &mut fs::File,
    min_offset: u64,
    file_len: u64,
) -> u64 {
    if file_len <= min_offset {
        return min_offset;
    }
    let mut pos = file_len;
    let mut buf = [0u8; 4096];
    while pos > min_offset {
        let chunk_start = pos.saturating_sub(buf.len() as u64).max(min_offset);
        let to_read = usize::try_from(pos - chunk_start).unwrap_or(0);
        if to_read == 0 {
            break;
        }
        if file.seek(SeekFrom::Start(chunk_start)).is_err()
            || file.read_exact(&mut buf[..to_read]).is_err()
        {
            return min_offset;
        }
        if let Some(rel_nl) = buf[..to_read].iter().rposition(|&b| b == b'\n') {
            return chunk_start.saturating_add(u64::try_from(rel_nl + 1).unwrap_or(0));
        }
        pos = chunk_start;
    }
    min_offset
}

/// Streams full cryptographic SHA-256 over the ENTIRE consumed transcript prefix `0..offset`
/// using a stack buffer (zero extra heap allocations) and returns both the live `Sha256` state
/// (so verified pure appends extend the digest in a single pass) and its 64-char lowercase hex
/// digest. Proves bit-for-bit prefix continuity so same-inode rewrites that preserve the trailing
/// suffix can never bypass incremental checkpoint detection (R17-H1).
pub(in crate::hooks) fn compute_checkpoint_prefix_hash(
    file: &mut fs::File,
    offset: u64,
) -> Option<(sha2::Sha256, String)> {
    use sha2::Digest as _;
    if offset == 0 {
        return None;
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 8_192];
    let mut remaining = offset;
    while remaining > 0 {
        let to_read = usize::try_from(remaining.min(buf.len() as u64)).ok()?;
        file.read_exact(&mut buf[..to_read]).ok()?;
        hasher.update(&buf[..to_read]);
        remaining = remaining.saturating_sub(to_read as u64);
    }
    let digest = format!("{:x}", hasher.clone().finalize());
    Some((hasher, digest))
}

pub(in crate::hooks) const MIN_AMBIGUOUS_SPLIT_BYTES: usize = 1;

pub(in crate::hooks) const MIN_SPLIT_CHECKPOINT_BYTES: usize = 20;

pub(in crate::hooks) const MIN_COMPLETE_CHECKPOINT_BYTES: usize = 21;

pub(in crate::hooks) const MAX_CHECKPOINT_PREFIX_HASHES: usize = 144;

/// Deterministic mandatory prefix-hash offsets shared by both fingerprint producers and
/// persistence/spool validators so missing mandatory strides fail closed (R24-H6).
pub(in crate::hooks) fn mandatory_checkpoint_stride_offsets(raw_len: usize) -> Vec<usize> {
    let mut offsets: Vec<usize> = Vec::new();
    for off in [16usize, 32, 48] {
        if off < raw_len {
            offsets.push(off);
        }
    }
    let mut off = 64usize;
    while off <= 4_096 && off < raw_len {
        offsets.push(off);
        off = off.saturating_add(64);
    }
    let mut off = 4_608usize;
    while off <= 16_384 && off < raw_len {
        offsets.push(off);
        off = off.saturating_add(512);
    }
    let mut pow = 32_768usize;
    while pow < raw_len && offsets.len() < MAX_CHECKPOINT_PREFIX_HASHES {
        offsets.push(pow);
        match pow.checked_mul(2) {
            Some(next) => pow = next,
            None => break,
        }
    }
    offsets
}

/// Zero-plaintext, prefix-stable cryptographic evidence for a transcript checkpoint record
/// at `(inode, offset)` (R23-H1 + R23-H2 + R24-H3 + R24-H4 + R24-H6).
///
/// Never persists raw or redacted transcript bytes on disk:
/// - `raw_len` + `raw_sha256`: exact byte length and SHA-256 of the canonically framed raw record
///   (leading ASCII whitespace and trailing `\r`/`\n` stripped identically for partial & complete).
/// - `prefix_hashes`: bounded map of `prefix_len -> sha256(raw[..prefix_len])` containing ALL
///   mandatory deterministic stride offsets plus prioritized active pending/unresolved/spooled
///   split lengths `< raw_len` at `(inode, offset)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::hooks) struct CheckpointFingerprint {
    pub(super) inode: u64,
    pub(super) offset: u64,
    pub(super) raw_len: usize,
    pub(super) raw_sha256: String,
    pub(super) prefix_hashes: BTreeMap<usize, String>,
}

impl CheckpointFingerprint {
    pub(super) fn is_valid_with_min_len(&self, min_len: usize) -> bool {
        if self.raw_len < min_len
            || !is_valid_sha256_hex(&self.raw_sha256)
            || self.prefix_hashes.len() > MAX_CHECKPOINT_PREFIX_HASHES
        {
            return false;
        }
        let mandatory: BTreeSet<usize> = mandatory_checkpoint_stride_offsets(self.raw_len)
            .into_iter()
            .collect();
        // Enforce the exact producer-permissible offset domain (R24-H6 + R25-H3):
        // every mandatory stride MUST exist, and any additional split offset MUST be
        // >= MIN_SPLIT_CHECKPOINT_BYTES (20) and strictly < raw_len.
        mandatory.iter().all(|m| self.prefix_hashes.contains_key(m))
            && self.prefix_hashes.iter().all(|(&k, v)| {
                k < self.raw_len
                    && (mandatory.contains(&k) || k >= MIN_SPLIT_CHECKPOINT_BYTES)
                    && is_valid_sha256_hex(v)
            })
    }

    pub(super) fn is_valid_complete(&self) -> bool {
        self.is_valid_with_min_len(MIN_COMPLETE_CHECKPOINT_BYTES)
    }

    pub(super) fn is_valid_split(&self) -> bool {
        self.is_valid_with_min_len(MIN_SPLIT_CHECKPOINT_BYTES)
    }

    pub(super) fn is_valid_provisional(&self) -> bool {
        self.is_valid_with_min_len(MIN_AMBIGUOUS_SPLIT_BYTES)
    }

    pub(super) fn expected_complete_cp_id(&self) -> String {
        format!(
            "{}:{}:{}",
            self.inode,
            self.offset,
            &self.raw_sha256[..12.min(self.raw_sha256.len())]
        )
    }

    pub(super) fn format_split_anchor(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.inode, self.offset, self.raw_len, self.raw_sha256
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::hooks) enum PrefixRelation {
    /// Cryptographically proven that the candidate is an exact byte prefix of (or equal to) target.
    ProvenPrefix,
    /// Cryptographically proven that the candidate and target diverge (or candidate is longer).
    ProvenDiverged,
    /// Candidate is strictly shorter than target, all common prefix offsets match, and target does
    /// not carry a hash at `candidate.raw_len`; identity remains unresolved until more evidence.
    Unresolved,
}

pub(in crate::hooks) fn checkpoint_prefix_target_offsets(
    raw_len: usize,
    extra_lens: Option<&[usize]>,
) -> Vec<usize> {
    let mut offsets: BTreeSet<usize> = mandatory_checkpoint_stride_offsets(raw_len)
        .into_iter()
        .collect();
    if let Some(extras) = extra_lens {
        // `extras` is pre-ordered by replay priority (active `SessionSkillState` anchors first,
        // then spooled split lengths in reverse arrival order), so the newest active split anchor
        // is guaranteed inclusion even after 33+ contended extensions (R24-H4).
        for &len in extras {
            if offsets.len() >= MAX_CHECKPOINT_PREFIX_HASHES {
                break;
            }
            if len >= MIN_SPLIT_CHECKPOINT_BYTES && len < raw_len {
                offsets.insert(len);
            }
        }
    }
    offsets.into_iter().collect()
}

/// Streams an arbitrarily long trailing incomplete checkpoint from `file[start_offset..file_len]`
/// in bounded 16 KiB chunks with canonical CRLF framing (stripping leading RFC 8259 JSON whitespace
/// and trailing `\r`/`\n` identically across complete and incomplete records), computing exact
/// `raw_len`, `raw_sha256`, and `prefix_hashes` without truncating long records or persisting
/// plaintext (R23-H1 + R24-H3).
pub(in crate::hooks) fn build_checkpoint_fingerprint_from_file_tail(
    file: &mut fs::File,
    inode: u64,
    start_offset: u64,
    file_len: u64,
    extra_lens: Option<&[usize]>,
) -> Option<CheckpointFingerprint> {
    use sha2::Digest as _;
    if start_offset >= file_len {
        return None;
    }
    file.seek(SeekFrom::Start(start_offset)).ok()?;
    let mut buf = [0u8; 16_384];
    let mut trimmed_start = start_offset;
    let mut found_non_ws = false;
    while trimmed_start < file_len {
        let to_read = usize::try_from((file_len - trimmed_start).min(buf.len() as u64)).ok()?;
        file.read_exact(&mut buf[..to_read]).ok()?;
        if let Some(pos) = buf[..to_read]
            .iter()
            .position(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            trimmed_start = trimmed_start.saturating_add(u64::try_from(pos).ok()?);
            found_non_ws = true;
            break;
        }
        trimmed_start = trimmed_start.saturating_add(u64::try_from(to_read).ok()?);
    }
    if !found_non_ws || trimmed_start >= file_len {
        return None;
    }
    // Strip trailing `\r` / `\n` bytes identically to `trim_trailing_crlf` on complete records so
    // splitting a CRLF terminator between `\r` and `\n` produces the exact same canonical bytes.
    let mut trimmed_end = file_len;
    while trimmed_end > trimmed_start {
        let chunk_len = usize::try_from((trimmed_end - trimmed_start).min(256)).ok()?;
        let chunk_start = trimmed_end - chunk_len as u64;
        file.seek(SeekFrom::Start(chunk_start)).ok()?;
        file.read_exact(&mut buf[..chunk_len]).ok()?;
        let mut cut = chunk_len;
        while cut > 0 && matches!(buf[cut - 1], b'\r' | b'\n') {
            cut -= 1;
        }
        trimmed_end = chunk_start + cut as u64;
        if cut > 0 {
            break;
        }
    }
    if trimmed_end <= trimmed_start {
        return None;
    }
    let raw_len = usize::try_from(trimmed_end - trimmed_start).ok()?;
    if raw_len == 0 {
        return None;
    }
    let targets = checkpoint_prefix_target_offsets(raw_len, extra_lens);
    file.seek(SeekFrom::Start(trimmed_start)).ok()?;
    let mut hasher = sha2::Sha256::new();
    let mut prefix_hashes: BTreeMap<usize, String> = BTreeMap::new();
    let mut target_idx = 0usize;
    let mut hashed = 0usize;
    while hashed < raw_len {
        let to_read = (raw_len - hashed).min(buf.len());
        file.read_exact(&mut buf[..to_read]).ok()?;
        let mut chunk_pos = 0usize;
        while target_idx < targets.len() {
            let next_target = targets[target_idx];
            if next_target <= hashed.saturating_add(to_read) {
                let take = next_target.saturating_sub(hashed.saturating_add(chunk_pos));
                hasher.update(&buf[chunk_pos..chunk_pos + take]);
                prefix_hashes.insert(next_target, format!("{:x}", hasher.clone().finalize()));
                chunk_pos = chunk_pos.saturating_add(take);
                target_idx += 1;
            } else {
                break;
            }
        }
        if chunk_pos < to_read {
            hasher.update(&buf[chunk_pos..to_read]);
        }
        hashed = hashed.saturating_add(to_read);
    }
    let raw_sha256 = format!("{:x}", hasher.finalize());
    Some(CheckpointFingerprint {
        inode,
        offset: start_offset,
        raw_len,
        raw_sha256,
        prefix_hashes,
    })
}

pub(in crate::hooks) fn compare_prefix(
    candidate: &CheckpointFingerprint,
    target: &CheckpointFingerprint,
) -> PrefixRelation {
    if candidate.inode != target.inode || candidate.offset != target.offset {
        return PrefixRelation::ProvenDiverged;
    }
    if candidate.raw_len > target.raw_len {
        return PrefixRelation::ProvenDiverged;
    }
    if candidate.raw_len == target.raw_len {
        return if candidate.raw_sha256 == target.raw_sha256 {
            PrefixRelation::ProvenPrefix
        } else {
            PrefixRelation::ProvenDiverged
        };
    }
    if let Some(target_hash_at_len) = target.prefix_hashes.get(&candidate.raw_len) {
        return if target_hash_at_len == &candidate.raw_sha256 {
            PrefixRelation::ProvenPrefix
        } else {
            PrefixRelation::ProvenDiverged
        };
    }
    for (k, cand_hash) in &candidate.prefix_hashes {
        if let Some(target_hash) = target.prefix_hashes.get(k)
            && cand_hash != target_hash
        {
            return PrefixRelation::ProvenDiverged;
        }
    }
    PrefixRelation::Unresolved
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::hooks) enum SplitSeenRelation {
    /// Incomplete tail already carries the EXACT complete bytes (`raw_len == seen.raw_len &&
    /// raw_sha256 == seen.raw_sha256`) of an already-seen complete JSON checkpoint (e.g., CRLF
    /// split between `\r` and `\n`).
    ExactCompleteReplay,
    /// Incomplete tail is strictly shorter than an already-seen checkpoint at `(inode, offset)`
    /// and has not diverged (including matches at stored strides such as byte 128). Must stay
    /// provisional (`unresolved_split_anchor`) until completion establishes replay or replacement
    /// (R25-H1).
    ProvisionalPrefix,
    /// Cryptographically proven to diverge from every already-seen checkpoint at `(inode, offset)`
    /// (or no seen checkpoint exists at `(inode, offset)`).
    ProvenDiverged,
}

pub(in crate::hooks) fn best_split_relation_against_seen(
    split: &CheckpointFingerprint,
    seen: &BTreeMap<String, CheckpointFingerprint>,
) -> SplitSeenRelation {
    let mut saw_compatible_shorter = false;
    for fp in seen.values() {
        if fp.inode != split.inode || fp.offset != split.offset {
            continue;
        }
        if split.raw_len == fp.raw_len && split.raw_sha256 == fp.raw_sha256 {
            return SplitSeenRelation::ExactCompleteReplay;
        }
        if split.raw_len < fp.raw_len && compare_prefix(split, fp) != PrefixRelation::ProvenDiverged
        {
            saw_compatible_shorter = true;
        }
    }
    if saw_compatible_shorter {
        SplitSeenRelation::ProvisionalPrefix
    } else {
        SplitSeenRelation::ProvenDiverged
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::hooks) enum SplitKind {
    /// Positively confirmed top-level `"type":"CHECKPOINT"` (`raw_len >= 20`).
    Confirmed,
    /// Valid unclosed JSON object prefix at a tracked seen checkpoint location whose top-level
    /// `"type"` is not currently confirmed as `"CHECKPOINT"` (`raw_len >= 1`, R26-H1).
    Ambiguous,
}

/// Authoritative live transcript file boundary observed during a single open-handle scan so
/// direct reconciliation and deferred spool replay can deterministically discharge provisional
/// checkpoint state when a tracked record terminates as a non-checkpoint, truncates, or swaps
/// inodes (R26-H2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::hooks) struct TranscriptTailBoundary {
    pub(super) inode: u64,
    pub(super) complete_end: u64,
    pub(super) scanned_from_start: bool,
}

#[derive(Debug, Clone, Default)]
pub(in crate::hooks) struct CheckpointScanResult {
    pub(in crate::hooks) observed_checkpoints: Vec<String>,
    pub(super) observed_checkpoint_fingerprints: BTreeMap<String, CheckpointFingerprint>,
    pub(in crate::hooks) tail_boundary: Option<TranscriptTailBoundary>,
    pub(super) split_checkpoint_fingerprint: Option<CheckpointFingerprint>,
    pub(super) split_kind: Option<SplitKind>,
    pub(in crate::hooks) state_changed: bool,
}

/// Scans Antigravity `transcriptPath` for newly appended `"type":"CHECKPOINT"` compaction events
/// after verifying cryptographic full-prefix continuity (`0..*last_offset` SHA-256) and file inode
/// identity. Always reports every complete `"type":"CHECKPOINT"` encountered during the scan in
/// transcript order — historical vs. newly introduced compaction classification and replay
/// suppression are enforced strictly at shared session scope (`SessionSkillState::transcript_baselined`
/// and `SessionSkillState::seen_checkpoint_identities`, R19-H1 + R20-H3 + R23-H1 + R23-H2).
#[cfg(test)]
pub(in crate::hooks) fn detect_new_antigravity_checkpoint(
    payload: &Value,
    last_offset: &mut u64,
    last_inode: &mut u64,
    last_tail_hash: &mut Option<String>,
) -> CheckpointScanResult {
    detect_new_antigravity_checkpoint_with_lens(
        payload,
        last_offset,
        last_inode,
        last_tail_hash,
        None,
    )
}

/// Shared session checkpoint reconciliation obligations discovered lock-free prior to scanning
/// a transcript (R24-H4 + R24-H5 + R26-H1 + R27-H2 + R29-H1).
#[derive(Debug, Default)]
pub(in crate::hooks) struct SharedCheckpointObligations {
    /// Active pending/unresolved/spooled split lengths per `(inode, offset)`, ordered by replay
    /// priority: effective surviving active split anchors derived via ordered replay first, then
    /// optional historical lengths from disk/spool so compatible rewinds can never evict the
    /// strongest surviving split fingerprint length.
    pub(super) split_lens: BTreeMap<(u64, u64), Vec<usize>>,
    /// Known seen complete checkpoint `(inode, offset)` locations across `SessionSkillState` and
    /// committed spool tiers so ambiguous unclosed JSON object rewrites (`raw_len >= 1`) at these
    /// exact locations enter provisional withholding without stalling ordinary appends (R26-H1).
    pub(super) seen_checkpoint_locations: BTreeSet<(u64, u64)>,
    /// Active provisional/pending split `(inode, offset)` locations across `SessionSkillState` and
    /// committed spool tiers so extendable ambiguous continuations (e.g. incomplete duplicate
    /// `"type":"CHECK` with `raw_len >= 20`) preserve provisional withholding instead of falsely
    /// discharging the active obligation (R27-H2).
    pub(super) active_split_locations: BTreeSet<(u64, u64)>,
    /// True whenever `SessionSkillState` carries an active `pending_explicit_checkpoint_anchor`
    /// or `unresolved_split_anchor`, OR any spool tier holds committed events — obligating
    /// incremental scanners to scan from byte 0 even on an exact cursor hit (R24-H5 + R26-H2).
    pub(super) has_pending_or_unresolved: bool,
}

pub(in crate::hooks) fn inspect_open_transcript_tail(
    file: &mut fs::File,
    cur_inode: u64,
    complete_end: u64,
    file_len: u64,
    obligations: Option<&SharedCheckpointObligations>,
) -> (Option<CheckpointFingerprint>, Option<SplitKind>) {
    if complete_end >= file_len {
        return (None, None);
    }
    if file.seek(SeekFrom::Start(complete_end)).is_err() {
        return (None, None);
    }
    let kind = classify_jsonl_object_reader((&mut *file).take(file_len - complete_end), false);
    let extra_lens = obligations
        .and_then(|o| o.split_lens.get(&(cur_inode, complete_end)))
        .map(Vec::as_slice);
    match kind {
        JsonlCheckpointKind::Complete | JsonlCheckpointKind::IncompleteConfirmed => {
            match build_checkpoint_fingerprint_from_file_tail(
                file,
                cur_inode,
                complete_end,
                file_len,
                extra_lens,
            )
            .filter(CheckpointFingerprint::is_valid_split)
            {
                Some(fp) => (Some(fp), Some(SplitKind::Confirmed)),
                None => (None, None),
            }
        }
        JsonlCheckpointKind::IncompleteAmbiguous => {
            let is_tracked_seen = obligations.is_some_and(|o| {
                o.seen_checkpoint_locations
                    .contains(&(cur_inode, complete_end))
            });
            let is_active_split = obligations.is_some_and(|o| {
                o.active_split_locations
                    .contains(&(cur_inode, complete_end))
            });
            if !is_tracked_seen && !is_active_split {
                return (None, None);
            }
            match build_checkpoint_fingerprint_from_file_tail(
                file,
                cur_inode,
                complete_end,
                file_len,
                extra_lens,
            )
            .filter(CheckpointFingerprint::is_valid_provisional)
            {
                Some(fp) => (Some(fp), Some(SplitKind::Ambiguous)),
                None => (None, None),
            }
        }
        JsonlCheckpointKind::RuledOut => (None, None),
    }
}

pub(in crate::hooks) fn detect_new_antigravity_checkpoint_with_lens(
    payload: &Value,
    last_offset: &mut u64,
    last_inode: &mut u64,
    last_tail_hash: &mut Option<String>,
    obligations: Option<&SharedCheckpointObligations>,
) -> CheckpointScanResult {
    use sha2::Digest as _;
    let Some(tp_str) = payload
        .get("transcript_path")
        .or_else(|| payload.get("transcriptPath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return CheckpointScanResult::default();
    };
    let Ok(mut file) = fs::File::open(tp_str) else {
        return CheckpointScanResult::default();
    };
    let Ok(meta) = file.metadata() else {
        return CheckpointScanResult::default();
    };
    let file_len = meta.len();
    let cur_inode = file_inode_id(&meta);
    let prev_offset = *last_offset;
    let prev_inode = *last_inode;
    let prev_tail_hash = last_tail_hash.clone();

    let must_rescan_for_obligations = obligations.is_some_and(|o| o.has_pending_or_unresolved);
    let mut prefix_hasher: Option<sha2::Sha256> = None;
    let inode_changed = cur_inode != 0 && prev_inode != 0 && prev_inode != cur_inode;
    if must_rescan_for_obligations || inode_changed || file_len < *last_offset {
        *last_offset = 0;
        *last_tail_hash = None;
    } else if *last_offset > 0 {
        if let Some(expected_hash) = last_tail_hash.as_deref()
            && let Some((hasher, actual_hash)) =
                compute_checkpoint_prefix_hash(&mut file, *last_offset)
            && actual_hash == expected_hash
        {
            prefix_hasher = Some(hasher);
        } else {
            // Missing hash or any byte change anywhere in `0..*last_offset`: reset and rescan from 0.
            *last_offset = 0;
            *last_tail_hash = None;
        }
    }
    if cur_inode != 0 {
        *last_inode = cur_inode;
    }

    let scan_started_at_zero = *last_offset == 0;
    let complete_end = find_last_complete_line_offset(&mut file, *last_offset, file_len);
    if complete_end <= *last_offset {
        let (split_fp, split_kind) =
            inspect_open_transcript_tail(&mut file, cur_inode, complete_end, file_len, obligations);
        return CheckpointScanResult {
            observed_checkpoints: Vec::new(),
            observed_checkpoint_fingerprints: BTreeMap::new(),
            tail_boundary: Some(TranscriptTailBoundary {
                inode: cur_inode,
                complete_end,
                scanned_from_start: scan_started_at_zero,
            }),
            split_checkpoint_fingerprint: split_fp,
            split_kind,
            state_changed: *last_offset != prev_offset
                || *last_inode != prev_inode
                || *last_tail_hash != prev_tail_hash,
        };
    }
    if file.seek(SeekFrom::Start(*last_offset)).is_err() {
        return CheckpointScanResult {
            observed_checkpoints: Vec::new(),
            observed_checkpoint_fingerprints: BTreeMap::new(),
            tail_boundary: None,
            split_checkpoint_fingerprint: None,
            split_kind: None,
            state_changed: *last_offset != prev_offset
                || *last_inode != prev_inode
                || *last_tail_hash != prev_tail_hash,
        };
    }

    // Stream `*last_offset..complete_end` in fixed 16 KiB chunks with strictly O(1) memory across
    // arbitrarily many escaped non-checkpoint lines (zero `candidate_lines` vector — R25-H2 + R26-M1).
    let mut hasher = prefix_hasher.unwrap_or_default();
    let mut buf = [0u8; 16_384];
    let mut pos = *last_offset;
    let mut cur_line_start = *last_offset;
    let mut cur_line_has_marker = false;
    let mut tail_win = [0u8; 10];
    let mut tail_len = 0usize;
    let mut observed_checkpoints: Vec<String> = Vec::new();
    let mut observed_checkpoint_fingerprints: BTreeMap<String, CheckpointFingerprint> =
        BTreeMap::new();

    let slice_has_marker = |s: &[u8]| -> bool {
        s.windows(10).any(|w| w == b"CHECKPOINT") || s.windows(2).any(|w| w == b"\\u")
    };

    while pos < complete_end {
        let to_read = usize::try_from((complete_end - pos).min(buf.len() as u64)).unwrap_or(0);
        if to_read == 0 || file.read_exact(&mut buf[..to_read]).is_err() {
            return CheckpointScanResult {
                observed_checkpoints: Vec::new(),
                observed_checkpoint_fingerprints: BTreeMap::new(),
                tail_boundary: None,
                split_checkpoint_fingerprint: None,
                split_kind: None,
                state_changed: *last_offset != prev_offset
                    || *last_inode != prev_inode
                    || *last_tail_hash != prev_tail_hash,
            };
        }
        let resume_pos = pos.saturating_add(u64::try_from(to_read).unwrap_or(0));
        hasher.update(&buf[..to_read]);
        let mut idx = 0usize;
        let mut file_cursor_moved = false;
        while idx < to_read {
            let nl_rel = buf[idx..to_read].iter().position(|&b| b == b'\n');
            let seg_end = nl_rel.map_or(to_read, |r| idx + r + 1);
            let seg = &buf[idx..seg_end];
            if !cur_line_has_marker {
                if slice_has_marker(seg) {
                    cur_line_has_marker = true;
                } else if tail_len > 0 {
                    let take = seg.len().min(9);
                    let mut bridge = [0u8; 19];
                    bridge[..tail_len].copy_from_slice(&tail_win[..tail_len]);
                    bridge[tail_len..tail_len + take].copy_from_slice(&seg[..take]);
                    if slice_has_marker(&bridge[..tail_len + take]) {
                        cur_line_has_marker = true;
                    }
                }
            }
            if nl_rel.is_some() {
                let line_end = pos.saturating_add(u64::try_from(seg_end).unwrap_or(0));
                if cur_line_has_marker {
                    // Classify inline: zero syscalls when the line sits wholly inside `buf`, and
                    // bounded streaming on the same open `file` handle for multi-chunk lines or
                    // confirmed checkpoints.
                    let is_complete_cp = if cur_line_start >= pos {
                        let in_buf_start = usize::try_from(cur_line_start - pos).unwrap_or(0);
                        classify_jsonl_object_reader(
                            std::io::Cursor::new(&buf[in_buf_start..seg_end]),
                            true,
                        ) == JsonlCheckpointKind::Complete
                    } else if file.seek(SeekFrom::Start(cur_line_start)).is_ok() {
                        file_cursor_moved = true;
                        classify_jsonl_object_reader(
                            (&mut file).take(line_end - cur_line_start),
                            true,
                        ) == JsonlCheckpointKind::Complete
                    } else {
                        false
                    };
                    if is_complete_cp {
                        file_cursor_moved = true;
                        let extra_lens = obligations
                            .and_then(|o| o.split_lens.get(&(cur_inode, cur_line_start)))
                            .map(Vec::as_slice);
                        if let Some(fp) = build_checkpoint_fingerprint_from_file_tail(
                            &mut file,
                            cur_inode,
                            cur_line_start,
                            line_end,
                            extra_lens,
                        ) && fp.is_valid_complete()
                        {
                            let cp_id = fp.expected_complete_cp_id();
                            observed_checkpoint_fingerprints.insert(cp_id.clone(), fp);
                            observed_checkpoints.push(cp_id);
                        }
                    }
                }
                cur_line_start = line_end;
                cur_line_has_marker = false;
                tail_len = 0;
            } else if !cur_line_has_marker {
                if seg.len() >= 10 {
                    tail_win.copy_from_slice(&seg[seg.len() - 10..]);
                    tail_len = 10;
                } else {
                    let keep = tail_len.min(10 - seg.len());
                    if keep > 0 && tail_len > keep {
                        tail_win.copy_within(tail_len - keep..tail_len, 0);
                    }
                    tail_win[keep..keep + seg.len()].copy_from_slice(seg);
                    tail_len = keep + seg.len();
                }
            }
            idx = seg_end;
        }
        if file_cursor_moved
            && resume_pos < complete_end
            && file.seek(SeekFrom::Start(resume_pos)).is_err()
        {
            return CheckpointScanResult {
                observed_checkpoints: Vec::new(),
                observed_checkpoint_fingerprints: BTreeMap::new(),
                tail_boundary: None,
                split_checkpoint_fingerprint: None,
                split_kind: None,
                state_changed: *last_offset != prev_offset
                    || *last_inode != prev_inode
                    || *last_tail_hash != prev_tail_hash,
            };
        }
        pos = resume_pos;
    }

    let (split_fp, split_kind) =
        inspect_open_transcript_tail(&mut file, cur_inode, complete_end, file_len, obligations);

    *last_offset = complete_end;
    *last_tail_hash = if *last_offset > 0 {
        Some(format!("{:x}", hasher.finalize()))
    } else {
        None
    };
    let state_changed = *last_offset != prev_offset
        || *last_inode != prev_inode
        || *last_tail_hash != prev_tail_hash;
    CheckpointScanResult {
        observed_checkpoints,
        observed_checkpoint_fingerprints,
        tail_boundary: Some(TranscriptTailBoundary {
            inode: cur_inode,
            complete_end,
            scanned_from_start: scan_started_at_zero,
        }),
        split_checkpoint_fingerprint: split_fp,
        split_kind,
        state_changed,
    }
}

#[derive(Debug, Clone, Default)]
pub(in crate::hooks) struct TranscriptCompactionEvidence {
    /// True when the hook payload referenced an existing readable `transcriptPath` file (distinguishing
    /// Antigravity transcript-backed events from transcript-less Grok/Claude/Codex events).
    pub(in crate::hooks) has_transcript: bool,
    /// Live transcript path used exclusively for cryptographic prefix rehydration during replay
    /// (never serialized into spool files or `SessionSkillState`).
    pub(super) transcript_path: Option<PathBuf>,
    pub(in crate::hooks) observed_complete_cps: Vec<String>,
    pub(super) observed_complete_cp_fingerprints: BTreeMap<String, CheckpointFingerprint>,
    pub(super) tail_boundary: Option<TranscriptTailBoundary>,
    pub(super) tail_anchor: Option<String>,
    pub(super) split_checkpoint_fingerprint: Option<CheckpointFingerprint>,
    pub(super) split_kind: Option<SplitKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::hooks) enum JsonlCheckpointKind {
    /// Complete closed valid RFC 8259 JSON object with final top-level `"type":"CHECKPOINT"`.
    Complete,
    /// Unclosed valid RFC 8259 JSON object prefix whose active top-level `"type"` is `"CHECKPOINT"`.
    IncompleteConfirmed,
    /// Unclosed valid RFC 8259 JSON object prefix whose top-level `"type"` is not currently
    /// confirmed as `"CHECKPOINT"` (still extendable).
    IncompleteAmbiguous,
    /// Definitely not a valid JSON checkpoint or extendable JSON object prefix.
    RuledOut,
}

/// Unified iterative streaming RFC 8259 JSON object classifier shared by BOTH complete-line
/// scanning (`require_complete = true`) and incomplete-tail scanning (`require_complete = false`),
/// with zero recursion limit, O(1) line-buffering memory, and strict RFC 8259 validation across
/// every already-written byte so deeply nested valid checkpoints (e.g. 128+ nested arrays) and
/// malformed/duplicate-`"type"` prefixes behave identically on partial and complete observations
/// (R24-H2 + R25-H2).
pub(in crate::hooks) fn classify_jsonl_object_reader<R: Read>(
    reader: R,
    require_complete: bool,
) -> JsonlCheckpointKind {
    struct ByteStream<R: Read> {
        reader: R,
        buf: [u8; 16_384],
        pos: usize,
        len: usize,
        eof: bool,
    }

    impl<R: Read> ByteStream<R> {
        fn new(reader: R) -> Self {
            Self {
                reader,
                buf: [0u8; 16_384],
                pos: 0,
                len: 0,
                eof: false,
            }
        }

        fn fill(&mut self) -> bool {
            if self.pos < self.len {
                return true;
            }
            if self.eof {
                return false;
            }
            match self.reader.read(&mut self.buf) {
                Ok(0) | Err(_) => {
                    self.eof = true;
                    false
                }
                Ok(n) => {
                    self.pos = 0;
                    self.len = n;
                    true
                }
            }
        }

        fn peek_byte(&mut self) -> Option<u8> {
            if self.fill() {
                Some(self.buf[self.pos])
            } else {
                None
            }
        }

        fn next_byte(&mut self) -> Option<u8> {
            if self.fill() {
                let b = self.buf[self.pos];
                self.pos += 1;
                Some(b)
            } else {
                None
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Container {
        Object,
        Array,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Expect {
        Value,
        ObjectKeyOrEnd,
        ObjectKey,
        ObjectColon,
        ObjectCommaOrEnd,
        ArrayValueOrEnd,
        ArrayCommaOrEnd,
        Done,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TokenError {
        Eof,
        Syntax,
    }

    fn is_json_ws(b: u8) -> bool {
        matches!(b, b' ' | b'\t' | b'\r' | b'\n')
    }

    fn skip_ws<R: Read>(s: &mut ByteStream<R>) {
        while s.peek_byte().is_some_and(is_json_ws) {
            let _ = s.next_byte();
        }
    }

    /// Reads 4 hex digits with incremental surrogate-pair feasibility checks so impossible
    /// prefixes like `\uDC`, `\uD800\u1`, or `\uD800\uDA` immediately fail with `TokenError::Syntax`
    /// rather than returning `TokenError::Eof` (R26-H3).
    fn read_hex4_checked<R: Read>(
        s: &mut ByteStream<R>,
        forbid_low_surrogate: bool,
        require_low_surrogate: bool,
    ) -> Result<u16, TokenError> {
        let mut val = 0u16;
        for idx in 0..4 {
            let Some(b) = s.next_byte() else {
                return Err(TokenError::Eof);
            };
            let Some(d) = char::from(b).to_digit(16) else {
                return Err(TokenError::Syntax);
            };
            let Ok(d16) = u16::try_from(d) else {
                return Err(TokenError::Syntax);
            };
            if require_low_surrogate {
                if (idx == 0 && d16 != 0xD) || (idx == 1 && d16 < 0xC) {
                    return Err(TokenError::Syntax);
                }
            } else if forbid_low_surrogate && idx == 1 && val == 0xD && d16 >= 0xC {
                return Err(TokenError::Syntax);
            }
            val = (val << 4) | d16;
        }
        Ok(val)
    }

    /// Consumes a valid UTF-8 sequence starting with lead byte `lead >= 0x80`, distinguishing clean
    /// truncation at EOF (`TokenError::Eof`) from invalid continuation bytes (`TokenError::Syntax`).
    fn consume_utf8_multibyte<R: Read>(s: &mut ByteStream<R>, lead: u8) -> Result<(), TokenError> {
        let expect_range = |s: &mut ByteStream<R>, lo: u8, hi: u8| -> Result<(), TokenError> {
            let Some(b) = s.next_byte() else {
                return Err(TokenError::Eof);
            };
            if (lo..=hi).contains(&b) {
                Ok(())
            } else {
                Err(TokenError::Syntax)
            }
        };
        match lead {
            0xC2..=0xDF => expect_range(s, 0x80, 0xBF),
            0xE0 => {
                expect_range(s, 0xA0, 0xBF)?;
                expect_range(s, 0x80, 0xBF)
            }
            0xE1..=0xEC | 0xEE..=0xEF => {
                expect_range(s, 0x80, 0xBF)?;
                expect_range(s, 0x80, 0xBF)
            }
            0xED => {
                expect_range(s, 0x80, 0x9F)?;
                expect_range(s, 0x80, 0xBF)
            }
            0xF0 => {
                expect_range(s, 0x90, 0xBF)?;
                expect_range(s, 0x80, 0xBF)?;
                expect_range(s, 0x80, 0xBF)
            }
            0xF1..=0xF3 => {
                expect_range(s, 0x80, 0xBF)?;
                expect_range(s, 0x80, 0xBF)?;
                expect_range(s, 0x80, 0xBF)
            }
            0xF4 => {
                expect_range(s, 0x80, 0x8F)?;
                expect_range(s, 0x80, 0xBF)?;
                expect_range(s, 0x80, 0xBF)
            }
            _ => Err(TokenError::Syntax),
        }
    }

    fn parse_json_string<R: Read>(
        s: &mut ByteStream<R>,
        max_capture: usize,
    ) -> Result<Option<String>, TokenError> {
        let mut out = String::new();
        let mut overflow = max_capture == 0;
        let push_ch = |buf: &mut String, ov: &mut bool, ch: char| {
            if !*ov {
                if buf.len().saturating_add(ch.len_utf8()) <= max_capture {
                    buf.push(ch);
                } else {
                    *ov = true;
                }
            }
        };
        while let Some(b) = s.next_byte() {
            if b == b'\\' {
                let Some(esc) = s.next_byte() else {
                    return Err(TokenError::Eof);
                };
                match esc {
                    b'"' => push_ch(&mut out, &mut overflow, '"'),
                    b'\\' => push_ch(&mut out, &mut overflow, '\\'),
                    b'/' => push_ch(&mut out, &mut overflow, '/'),
                    b'b' => push_ch(&mut out, &mut overflow, '\u{0008}'),
                    b'f' => push_ch(&mut out, &mut overflow, '\u{000C}'),
                    b'n' => push_ch(&mut out, &mut overflow, '\n'),
                    b'r' => push_ch(&mut out, &mut overflow, '\r'),
                    b't' => push_ch(&mut out, &mut overflow, '\t'),
                    b'u' => {
                        let u1 = read_hex4_checked(s, true, false)?;
                        if (0xD800..=0xDBFF).contains(&u1) {
                            match s.next_byte() {
                                None => return Err(TokenError::Eof),
                                Some(b'\\') => {}
                                Some(_) => return Err(TokenError::Syntax),
                            }
                            match s.next_byte() {
                                None => return Err(TokenError::Eof),
                                Some(b'u') => {}
                                Some(_) => return Err(TokenError::Syntax),
                            }
                            let u2 = read_hex4_checked(s, false, true)?;
                            let combined = 0x10000
                                + ((u32::from(u1) - 0xD800) << 10)
                                + (u32::from(u2) - 0xDC00);
                            if let Some(c) = char::from_u32(combined) {
                                push_ch(&mut out, &mut overflow, c);
                            }
                        } else if let Some(c) = char::from_u32(u32::from(u1)) {
                            push_ch(&mut out, &mut overflow, c);
                        }
                    }
                    _ => return Err(TokenError::Syntax),
                }
            } else if b == b'"' {
                return Ok(if overflow { None } else { Some(out) });
            } else if b < 0x20 {
                return Err(TokenError::Syntax);
            } else if b < 0x80 {
                push_ch(&mut out, &mut overflow, char::from(b));
            } else {
                consume_utf8_multibyte(s, b)?;
                overflow = true;
            }
        }
        Err(TokenError::Eof)
    }

    fn consume_literal<R: Read>(s: &mut ByteStream<R>, expected: &[u8]) -> Result<(), TokenError> {
        for &eb in expected {
            match s.next_byte() {
                None => return Err(TokenError::Eof),
                Some(b) if b == eb => {}
                Some(_) => return Err(TokenError::Syntax),
            }
        }
        Ok(())
    }

    fn consume_number<R: Read>(s: &mut ByteStream<R>, first: u8) -> Result<(), TokenError> {
        let mut b = first;
        if b == b'-' {
            let Some(next) = s.next_byte() else {
                return Err(TokenError::Eof);
            };
            b = next;
        }
        if b == b'0' {
            // Leading zero cannot be followed directly by another digit.
            if s.peek_byte().is_some_and(|d| d.is_ascii_digit()) {
                return Err(TokenError::Syntax);
            }
        } else if (b'1'..=b'9').contains(&b) {
            while s.peek_byte().is_some_and(|d| d.is_ascii_digit()) {
                let _ = s.next_byte();
            }
        } else {
            return Err(TokenError::Syntax);
        }
        if s.peek_byte() == Some(b'.') {
            let _ = s.next_byte();
            match s.next_byte() {
                None => return Err(TokenError::Eof),
                Some(d) if d.is_ascii_digit() => {}
                Some(_) => return Err(TokenError::Syntax),
            }
            while s.peek_byte().is_some_and(|d| d.is_ascii_digit()) {
                let _ = s.next_byte();
            }
        }
        if matches!(s.peek_byte(), Some(b'e' | b'E')) {
            let _ = s.next_byte();
            if matches!(s.peek_byte(), Some(b'+' | b'-')) {
                let _ = s.next_byte();
            }
            match s.next_byte() {
                None => return Err(TokenError::Eof),
                Some(d) if d.is_ascii_digit() => {}
                Some(_) => return Err(TokenError::Syntax),
            }
            while s.peek_byte().is_some_and(|d| d.is_ascii_digit()) {
                let _ = s.next_byte();
            }
        }
        Ok(())
    }

    let mut s = ByteStream::new(reader);
    skip_ws(&mut s);
    if s.next_byte() != Some(b'{') {
        return JsonlCheckpointKind::RuledOut;
    }

    let mut stack: Vec<Container> = vec![Container::Object];
    let mut expect = Expect::ObjectKeyOrEnd;
    let mut top_key_is_type = false;
    let mut saw_top_type_checkpoint = false;

    let finish_eof = |saw_cp: bool| -> JsonlCheckpointKind {
        if require_complete {
            JsonlCheckpointKind::RuledOut
        } else if saw_cp {
            JsonlCheckpointKind::IncompleteConfirmed
        } else {
            JsonlCheckpointKind::IncompleteAmbiguous
        }
    };

    loop {
        skip_ws(&mut s);
        match expect {
            Expect::ObjectKeyOrEnd => match s.peek_byte() {
                None => return finish_eof(saw_top_type_checkpoint),
                Some(b'}') => {
                    let _ = s.next_byte();
                    let _ = stack.pop();
                    expect = match stack.last() {
                        None => Expect::Done,
                        Some(Container::Object) => Expect::ObjectCommaOrEnd,
                        Some(Container::Array) => Expect::ArrayCommaOrEnd,
                    };
                }
                Some(_) => expect = Expect::ObjectKey,
            },
            Expect::ObjectKey => {
                match s.next_byte() {
                    None => return finish_eof(saw_top_type_checkpoint),
                    Some(b'"') => {}
                    Some(_) => return JsonlCheckpointKind::RuledOut,
                }
                let at_top = stack.len() == 1;
                let key_opt = match parse_json_string(&mut s, if at_top { 16 } else { 0 }) {
                    Ok(v) => v,
                    Err(TokenError::Eof) => return finish_eof(saw_top_type_checkpoint),
                    Err(TokenError::Syntax) => return JsonlCheckpointKind::RuledOut,
                };
                if at_top {
                    top_key_is_type = key_opt.as_deref() == Some("type");
                    if top_key_is_type {
                        // A duplicate top-level `"type"` key supersedes any prior `"CHECKPOINT"`
                        // value until the new value is completely parsed as `"CHECKPOINT"`.
                        saw_top_type_checkpoint = false;
                    }
                }
                expect = Expect::ObjectColon;
            }
            Expect::ObjectColon => match s.next_byte() {
                None => return finish_eof(saw_top_type_checkpoint),
                Some(b':') => expect = Expect::Value,
                Some(_) => return JsonlCheckpointKind::RuledOut,
            },
            Expect::ArrayValueOrEnd => match s.peek_byte() {
                None => return finish_eof(saw_top_type_checkpoint),
                Some(b']') => {
                    let _ = s.next_byte();
                    let _ = stack.pop();
                    expect = match stack.last() {
                        None => Expect::Done,
                        Some(Container::Object) => Expect::ObjectCommaOrEnd,
                        Some(Container::Array) => Expect::ArrayCommaOrEnd,
                    };
                }
                Some(_) => expect = Expect::Value,
            },
            Expect::Value => {
                let at_top_type = stack.len() == 1 && top_key_is_type;
                let Some(b) = s.next_byte() else {
                    return finish_eof(saw_top_type_checkpoint);
                };
                if at_top_type {
                    top_key_is_type = false;
                    saw_top_type_checkpoint = false;
                }
                match b {
                    b'"' => {
                        let val_opt =
                            match parse_json_string(&mut s, if at_top_type { 16 } else { 0 }) {
                                Ok(v) => v,
                                Err(TokenError::Eof) => {
                                    return finish_eof(saw_top_type_checkpoint);
                                }
                                Err(TokenError::Syntax) => return JsonlCheckpointKind::RuledOut,
                            };
                        if at_top_type {
                            saw_top_type_checkpoint = val_opt.as_deref() == Some("CHECKPOINT");
                        }
                        expect = match stack.last() {
                            None => Expect::Done,
                            Some(Container::Object) => Expect::ObjectCommaOrEnd,
                            Some(Container::Array) => Expect::ArrayCommaOrEnd,
                        };
                    }
                    b'{' => {
                        stack.push(Container::Object);
                        expect = Expect::ObjectKeyOrEnd;
                    }
                    b'[' => {
                        stack.push(Container::Array);
                        expect = Expect::ArrayValueOrEnd;
                    }
                    b't' => {
                        match consume_literal(&mut s, b"rue") {
                            Ok(()) => {}
                            Err(TokenError::Eof) => return finish_eof(saw_top_type_checkpoint),
                            Err(TokenError::Syntax) => return JsonlCheckpointKind::RuledOut,
                        }
                        expect = match stack.last() {
                            None => Expect::Done,
                            Some(Container::Object) => Expect::ObjectCommaOrEnd,
                            Some(Container::Array) => Expect::ArrayCommaOrEnd,
                        };
                    }
                    b'f' => {
                        match consume_literal(&mut s, b"alse") {
                            Ok(()) => {}
                            Err(TokenError::Eof) => return finish_eof(saw_top_type_checkpoint),
                            Err(TokenError::Syntax) => return JsonlCheckpointKind::RuledOut,
                        }
                        expect = match stack.last() {
                            None => Expect::Done,
                            Some(Container::Object) => Expect::ObjectCommaOrEnd,
                            Some(Container::Array) => Expect::ArrayCommaOrEnd,
                        };
                    }
                    b'n' => {
                        match consume_literal(&mut s, b"ull") {
                            Ok(()) => {}
                            Err(TokenError::Eof) => return finish_eof(saw_top_type_checkpoint),
                            Err(TokenError::Syntax) => return JsonlCheckpointKind::RuledOut,
                        }
                        expect = match stack.last() {
                            None => Expect::Done,
                            Some(Container::Object) => Expect::ObjectCommaOrEnd,
                            Some(Container::Array) => Expect::ArrayCommaOrEnd,
                        };
                    }
                    b'-' | b'0'..=b'9' => {
                        match consume_number(&mut s, b) {
                            Ok(()) => {}
                            Err(TokenError::Eof) => return finish_eof(saw_top_type_checkpoint),
                            Err(TokenError::Syntax) => return JsonlCheckpointKind::RuledOut,
                        }
                        expect = match stack.last() {
                            None => Expect::Done,
                            Some(Container::Object) => Expect::ObjectCommaOrEnd,
                            Some(Container::Array) => Expect::ArrayCommaOrEnd,
                        };
                    }
                    _ => return JsonlCheckpointKind::RuledOut,
                }
            }
            Expect::ObjectCommaOrEnd => match s.next_byte() {
                None => return finish_eof(saw_top_type_checkpoint),
                Some(b',') => expect = Expect::ObjectKey,
                Some(b'}') => {
                    let _ = stack.pop();
                    expect = match stack.last() {
                        None => Expect::Done,
                        Some(Container::Object) => Expect::ObjectCommaOrEnd,
                        Some(Container::Array) => Expect::ArrayCommaOrEnd,
                    };
                }
                Some(_) => return JsonlCheckpointKind::RuledOut,
            },
            Expect::ArrayCommaOrEnd => match s.next_byte() {
                None => return finish_eof(saw_top_type_checkpoint),
                Some(b',') => expect = Expect::Value,
                Some(b']') => {
                    let _ = stack.pop();
                    expect = match stack.last() {
                        None => Expect::Done,
                        Some(Container::Object) => Expect::ObjectCommaOrEnd,
                        Some(Container::Array) => Expect::ArrayCommaOrEnd,
                    };
                }
                Some(_) => return JsonlCheckpointKind::RuledOut,
            },
            Expect::Done => {
                if s.peek_byte().is_some() {
                    return JsonlCheckpointKind::RuledOut;
                }
                return if saw_top_type_checkpoint {
                    JsonlCheckpointKind::Complete
                } else {
                    JsonlCheckpointKind::RuledOut
                };
            }
        }
    }
}

/// Read-only helper that resolves all complete `"type":"CHECKPOINT"` record identities, tail
/// boundary, and split state in `payload["transcriptPath"]` from byte 0 without advancing any
/// workspace cursor.
pub(in crate::hooks) fn latest_antigravity_checkpoint_scan_with_lens(
    payload: &Value,
    obligations: Option<&SharedCheckpointObligations>,
) -> CheckpointScanResult {
    let mut offset = 0u64;
    let mut inode = 0u64;
    let mut tail_hash: Option<String> = None;
    detect_new_antigravity_checkpoint_with_lens(
        payload,
        &mut offset,
        &mut inode,
        &mut tail_hash,
        obligations,
    )
}

/// Builds a single-handle, workspace-cursor-independent `TranscriptCompactionEvidence` snapshot
/// for Antigravity hooks so local, configured-remote, lazy `GlobalUser`, and disabled-local
/// observers reconcile identical complete-checkpoint, split-tail, and terminal non-checkpoint
/// boundary facts against shared `SessionSkillState` (R24-H1..H3 + R26-H1 + R26-H2).
pub(in crate::hooks) fn collect_antigravity_transcript_evidence(
    payload: &Value,
    scan: CheckpointScanResult,
    explicit_compaction: bool,
    obligations: Option<&SharedCheckpointObligations>,
) -> TranscriptCompactionEvidence {
    let effective = if explicit_compaction
        && scan.observed_checkpoints.is_empty()
        && !scan.tail_boundary.is_some_and(|b| b.scanned_from_start)
    {
        latest_antigravity_checkpoint_scan_with_lens(payload, obligations)
    } else {
        scan
    };
    let Some(boundary) = effective.tail_boundary else {
        return TranscriptCompactionEvidence::default();
    };
    let tail_anchor = if explicit_compaction {
        Some(format!("{}:{}", boundary.inode, boundary.complete_end))
    } else {
        None
    };
    TranscriptCompactionEvidence {
        has_transcript: true,
        transcript_path: payload_transcript_path(payload),
        observed_complete_cps: effective.observed_checkpoints,
        observed_complete_cp_fingerprints: effective.observed_checkpoint_fingerprints,
        tail_boundary: Some(boundary),
        tail_anchor,
        split_checkpoint_fingerprint: effective.split_checkpoint_fingerprint,
        split_kind: effective.split_kind,
    }
}
