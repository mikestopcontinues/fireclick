use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::db::{DbConn as Connection, DbResult, DbRow, OptionalRowExt as _};
use crate::fc_params as params;
use crate::util::sha256_hex_bytes as sha256_hex;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{CoreError, CoreResult};
use crate::redact::redact_secrets;
use crate::store::{
    SessionArchiveSummary, enable_sql_tracing_on_conn, fts_sanitize_tokens, next_timestamp_rfc3339,
};

pub const GZIP_CAS_CHAR_THRESHOLD: usize = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessScope {
    None,
    SelfLineage,
    SameProject,
    Org,
}

impl AccessScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SelfLineage => "self_lineage",
            Self::SameProject => "same_project",
            Self::Org => "org",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "self_lineage" | "self-lineage" => Some(Self::SelfLineage),
            "same_project" | "same-project" => Some(Self::SameProject),
            "org" => Some(Self::Org),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionQueryContext {
    pub access_scope: AccessScope,
    pub caller_session_id: Option<String>,
    pub project_id: String,
    pub org_id: Option<String>,
}

impl SessionQueryContext {
    pub fn same_project(project_id: impl Into<String>) -> Self {
        Self {
            access_scope: AccessScope::SameProject,
            caller_session_id: None,
            project_id: project_id.into(),
            org_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub session_id: String,
    pub project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    pub lineage_root_id: String,
    pub signal_class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub started_at: String,
    pub updated_at: String,
    pub turn_count: usize,
}

#[derive(Debug, Clone)]
pub struct NewSession {
    pub session_id: String,
    pub project_id: String,
    pub org_id: Option<String>,
    pub harness: String,
    pub parent_session_id: Option<String>,
    pub signal_class: String,
    pub title: Option<String>,
}

impl NewSession {
    pub fn work(
        session_id: impl Into<String>,
        project_id: impl Into<String>,
        harness: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            project_id: project_id.into(),
            org_id: None,
            harness: harness.into(),
            parent_session_id: None,
            signal_class: "work".to_string(),
            title: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnInput {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub file_paths: Vec<String>,
    #[serde(default = "default_work_signal")]
    pub signal_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

fn default_work_signal() -> String {
    "work".to_string()
}

impl TurnInput {
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
            tool_name: None,
            file_paths: Vec::new(),
            signal_class: "work".to_string(),
            timestamp: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedTurn {
    pub session_id: String,
    pub turn_index: usize,
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub file_paths: Vec<String>,
    pub stored_in_cas: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob_sha256: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSearchHit {
    pub session_id: String,
    pub turn_index: usize,
    pub role: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub file_paths: Vec<String>,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEnvelope {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    pub matched_turn_index: usize,
    pub matched_score: f64,
    pub opening_scope: String,
    pub matched_evidence: String,
    pub closing_outcome: String,
}

/// Round-robin diversifies turn-level FTS hits across distinct `session_id`s so a single chatty session
/// never crowds out other relevant sessions when `limit` is small (e.g. `limit = 5`).
pub fn diversify_session_hits(hits: Vec<SessionSearchHit>, limit: usize) -> Vec<SessionSearchHit> {
    let cap = limit.max(1);
    if hits.len() <= 1 {
        return hits;
    }
    let mut buckets: Vec<(String, std::collections::VecDeque<SessionSearchHit>)> = Vec::new();
    for hit in hits {
        if let Some((_, q)) = buckets.iter_mut().find(|(sid, _)| sid == &hit.session_id) {
            q.push_back(hit);
        } else {
            let sid = hit.session_id.clone();
            let mut q = std::collections::VecDeque::new();
            q.push_back(hit);
            buckets.push((sid, q));
        }
    }
    let mut out = Vec::with_capacity(cap.min(buckets.len() * 2));
    while out.len() < cap {
        let mut progressed = false;
        for (_, q) in &mut buckets {
            if let Some(h) = q.pop_front() {
                out.push(h);
                progressed = true;
                if out.len() >= cap {
                    break;
                }
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

fn collapse_and_clip(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max_chars {
        joined
    } else {
        let clipped: String = joined.chars().take(max_chars).collect();
        format!("{clipped}...")
    }
}

fn collapse_tail_and_clip(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let total = joined.chars().count();
    if total <= max_chars {
        joined
    } else {
        let skip = total.saturating_sub(max_chars);
        let tail: String = joined.chars().skip(skip).collect();
        format!("...{tail}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEpisode {
    pub episode_id: i64,
    pub session_id: String,
    pub turn_index: usize,
    pub kind: String,
    pub summary: String,
    pub file_paths: Vec<String>,
    pub resolved: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptTailCursor {
    pub session_id: String,
    pub transcript_path: String,
    pub byte_offset: u64,
    pub inode_fingerprint: String,
    pub turn_seq: usize,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct IncrementalIngestResult {
    pub ingested_turns: Vec<TurnInput>,
    pub from_turn: usize,
    pub to_turn: usize,
    pub bytes_read: u64,
    pub consumed_bytes: u64,
    pub had_incomplete_tail: bool,
    pub cursor: TranscriptTailCursor,
    pub was_reset: bool,
    pub session: Option<SessionMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteOutboxRow {
    pub seq: i64,
    pub delivery_id: String,
    pub workspace_root: String,
    pub destination_url: String,
    pub session_id: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub from_turn: usize,
    pub to_turn: usize,
    pub turns: Vec<TurnInput>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine_reason: Option<String>,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Lossless canonical string identifier for a workspace root used to partition `remote_l2_outbox`
/// rows across linked Git worktrees sharing one `sessions.db` (R4-H6 + R5-M11).
/// - Valid UTF-8 paths (not colliding with the binary-escape prefix) are returned verbatim with
///   ALL significant leading/trailing whitespace preserved (never trimmed!).
/// - Non-UTF-8 OS paths (and paths starting with the escape prefix) are encoded injectively as
///   `fc-ospath-hex:<hex>` so distinct filesystem paths can NEVER collide!
#[must_use]
pub fn canonical_workspace_key(workspace_root: &Path) -> String {
    const HEX_PREFIX: &str = "fc-ospath-hex:";
    let resolved =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let raw = resolved.as_os_str().as_bytes();
        if let Ok(utf8) = std::str::from_utf8(raw)
            && !utf8.starts_with(HEX_PREFIX)
        {
            return utf8.to_string();
        }
        let mut out = String::with_capacity(HEX_PREFIX.len() + raw.len() * 2);
        out.push_str(HEX_PREFIX);
        for &b in raw {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        if let Some(utf8) = resolved.to_str()
            && !utf8.starts_with(HEX_PREFIX)
        {
            return utf8.to_string();
        }
        let mut out = String::from(HEX_PREFIX);
        for unit in resolved.as_os_str().encode_wide() {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{unit:04x}");
        }
        out
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        if let Some(utf8) = resolved.to_str()
            && !utf8.starts_with(HEX_PREFIX)
        {
            return utf8.to_string();
        }
        let mut out = String::from(HEX_PREFIX);
        for b in resolved.as_os_str().to_string_lossy().as_bytes() {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteOutboxClaim {
    Job(Box<RemoteOutboxRow>),
    Busy,
    Empty,
}

struct OutboxHeadRow {
    seq: i64,
    delivery_id: String,
    workspace_root: String,
    destination_url: String,
    session_id: String,
    harness: String,
    title: Option<String>,
    from_turn: i64,
    to_turn: i64,
    turns_json: String,
    status: String,
    quarantine_reason: Option<String>,
    claim_owner: Option<String>,
    claim_lease_until: i64,
    attempts: i64,
    last_error: Option<String>,
}

pub struct SessionArchive {
    conn: Connection,
    db_path: Option<PathBuf>,
}

fn sanitize_transfer_role(raw: &str) -> String {
    let norm = raw.trim().to_ascii_lowercase();
    match norm.as_str() {
        "user" | "assistant" | "system" | "tool" | "tool_result" | "developer" => norm,
        _ => "unknown".to_string(),
    }
}

fn sanitize_transfer_signal_class(raw: &str) -> String {
    let norm = raw.trim().to_ascii_lowercase();
    match norm.as_str() {
        "" => String::new(),
        "work" | "chat" | "meta" | "eval" | "ambient" | "monitor" | "system" | "noise" => norm,
        _ => "work".to_string(),
    }
}

fn sanitize_transfer_timestamp(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ts) = trimmed.parse::<jiff::Timestamp>() {
        return Some(ts.to_string());
    }
    if let Ok(dt) = trimmed.parse::<jiff::civil::DateTime>() {
        return Some(dt.to_string());
    }
    if let Ok(d) = trimmed.parse::<jiff::civil::Date>() {
        return Some(d.to_string());
    }
    None
}

/// Returns a completely redacted transfer-safe copy of a `TurnInput`, scrubbing secrets from
/// content, tool name, and file paths while constraining role, signal class, and timestamp so no
/// arbitrary metadata can smuggle unredacted text across disk or network boundaries (R3-H7).
#[must_use]
pub fn redact_turn_input(turn: &TurnInput) -> TurnInput {
    TurnInput {
        role: sanitize_transfer_role(&turn.role),
        content: redact_secrets(&turn.content),
        tool_name: turn.tool_name.as_deref().map(redact_secrets),
        file_paths: turn.file_paths.iter().map(|p| redact_secrets(p)).collect(),
        signal_class: sanitize_transfer_signal_class(&turn.signal_class),
        timestamp: sanitize_transfer_timestamp(turn.timestamp.as_deref()),
    }
}

/// Returns redacted transfer-safe copies of all `TurnInput` records.
#[must_use]
pub fn redact_turns(turns: &[TurnInput]) -> Vec<TurnInput> {
    turns.iter().map(redact_turn_input).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineStopCommitMode {
    /// Append all incoming turns after the current stored count.
    Incremental,
    /// Incoming turns represent a cumulative conversation snapshot: compute the exact suffix
    /// `&turns[live_existing..]` INSIDE `BEGIN IMMEDIATE` (R8-M2).
    Cumulative,
    /// `MessagesAuto`: inside `BEGIN IMMEDIATE`, if `live_existing > 0` and incoming turns match
    /// the stored prefix from turn 0, slice `&turns[live_existing..]` (or no-op if already covered
    /// by a concurrent/prior cumulative Stop — R8-M2).
    AutoPrefixSlice { confirmed_cumulative: bool },
}

impl SessionArchive {
    fn resolve_inline_turns_in_tx(
        &self,
        session_id: &str,
        redacted_turns: &[TurnInput],
        mode: InlineStopCommitMode,
    ) -> CoreResult<Option<(usize, usize, Vec<TurnInput>)>> {
        let live_existing = self.session_turn_count(session_id)?;
        let to_append: &[TurnInput] = match mode {
            InlineStopCommitMode::Incremental => redacted_turns,
            InlineStopCommitMode::Cumulative => {
                if redacted_turns.len() <= live_existing {
                    return Ok(None);
                }
                &redacted_turns[live_existing..]
            }
            InlineStopCommitMode::AutoPrefixSlice {
                confirmed_cumulative,
            } => {
                if live_existing == 0 {
                    redacted_turns
                } else if self
                    .turns_match_stored_prefix(session_id, redacted_turns)
                    .unwrap_or(false)
                {
                    if redacted_turns.len() > live_existing {
                        &redacted_turns[live_existing..]
                    } else if confirmed_cumulative
                        || redacted_turns.len() < live_existing
                        || redacted_turns.len() > 2
                    {
                        return Ok(None);
                    } else {
                        redacted_turns
                    }
                } else {
                    redacted_turns
                }
            }
        };
        if to_append.is_empty() {
            return Ok(None);
        }
        let from_turn = live_existing;
        let to_turn = from_turn + to_append.len().saturating_sub(1);
        Ok(Some((from_turn, to_turn, to_append.to_vec())))
    }
}

impl SessionArchive {
    pub fn open(path: &Path) -> CoreResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs_err::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let archive = Self {
            conn,
            db_path: Some(path.to_path_buf()),
        };
        archive.init_schema()?;
        Ok(archive)
    }

    pub fn open_read_only(path: &Path) -> CoreResult<Self> {
        let conn = Connection::open_read_only(path)?;
        Ok(Self {
            conn,
            db_path: Some(path.to_path_buf()),
        })
    }

    pub fn total_session_count(&self) -> CoreResult<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory()?;
        let archive = Self {
            conn,
            db_path: None,
        };
        archive.init_schema()?;
        Ok(archive)
    }

    pub fn path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    pub fn enable_sql_tracing(&self) {
        enable_sql_tracing_on_conn(&self.conn);
    }

    /// O(1) primary-key lookup of how many turns have already been ingested for `session_id`.
    pub fn session_turn_count(&self, session_id: &str) -> CoreResult<usize> {
        let count: Option<i64> = self
            .conn
            .query_row(
                "SELECT turn_count FROM sessions WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(count.and_then(|v| usize::try_from(v).ok()).unwrap_or(0))
    }

    pub fn get_tail_cursor(
        &self,
        session_id: &str,
        transcript_path: &Path,
    ) -> CoreResult<Option<TranscriptTailCursor>> {
        let key = canonical_transcript_key(transcript_path);
        self.conn
            .query_row(
                "SELECT session_id, transcript_path, byte_offset, inode_fingerprint, turn_seq, updated_at
                 FROM session_tail_cursors
                 WHERE session_id = ?1 AND transcript_path = ?2",
                params![session_id, key],
                |r| {
                    let raw_offset: i64 = r.get(2)?;
                    let raw_seq: i64 = r.get(4)?;
                    Ok(TranscriptTailCursor {
                        session_id: r.get(0)?,
                        transcript_path: r.get(1)?,
                        byte_offset: u64::try_from(raw_offset).unwrap_or(0),
                        inode_fingerprint: r.get(3)?,
                        turn_seq: usize::try_from(raw_seq).unwrap_or(0),
                        updated_at: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(CoreError::from)
    }

    /// Incrementally tails a JSONL transcript file from its persisted `(byte_offset, inode_fingerprint)`
    /// cursor in O(1) seek time, atomically committing newly parsed turns and the advanced cursor inside
    /// a single SQLite savepoint. Handles unchanged files (0 bytes read), partial trailing lines without
    /// advancing past incomplete writes, and file truncation or inode replacement without duplicating turns.
    /// Returned `ingested_turns` are always secret-redacted.
    pub fn ingest_transcript_incremental(
        &self,
        meta: NewSession,
        transcript_path: &Path,
    ) -> CoreResult<IncrementalIngestResult> {
        self.ingest_transcript_incremental_with_hook(meta, transcript_path, |_, _, _| Ok(()))
    }

    /// Same as [`Self::ingest_transcript_incremental`], except invokes `before_commit` with the
    /// secret-redacted delta `(from_turn, to_turn, redacted_turns)` inside the `BEGIN IMMEDIATE`
    /// transaction BEFORE advancing `session_tail_cursors`. Revalidates the cursor and turn count
    /// inside `BEGIN IMMEDIATE` and retries on concurrent advancement so two racing Stop hooks
    /// NEVER duplicate turns or desynchronize the outbox (R4-H5).
    pub fn ingest_transcript_incremental_with_hook<F>(
        &self,
        meta: NewSession,
        transcript_path: &Path,
        before_commit: F,
    ) -> CoreResult<IncrementalIngestResult>
    where
        F: FnMut(usize, usize, &[TurnInput]) -> CoreResult<()>,
    {
        self.ingest_transcript_incremental_with_barrier(meta, transcript_path, || {}, before_commit)
    }

    /// Barrier-instrumented incremental transcript ingest for deterministic concurrency verification.
    /// `after_snapshot` runs immediately after reading `(prev_cursor, existing_turns, delta)` and
    /// immediately before acquiring `BEGIN IMMEDIATE`.
    #[allow(clippy::needless_pass_by_value)]
    pub fn ingest_transcript_incremental_with_barrier<B, F>(
        &self,
        meta: NewSession,
        transcript_path: &Path,
        mut after_snapshot: B,
        mut before_commit: F,
    ) -> CoreResult<IncrementalIngestResult>
    where
        B: FnMut(),
        F: FnMut(usize, usize, &[TurnInput]) -> CoreResult<()>,
    {
        const MAX_CONCURRENT_RETRIES: usize = 16;
        let path_key = canonical_transcript_key(transcript_path);
        let mut barrier_fired = false;

        for _attempt in 0..MAX_CONCURRENT_RETRIES {
            let prev_cursor = self.get_tail_cursor(&meta.session_id, transcript_path)?;
            let existing_turns = self.session_turn_count(&meta.session_id)?;

            let file_meta = fs_err::metadata(transcript_path)?;
            let file_len = file_meta.len();
            let fingerprint = transcript_inode_fingerprint(&file_meta);

            // Fast-path: identical inode and byte offset -> zero file reads, zero SQL writes.
            if let Some(ref cur) = prev_cursor
                && cur.inode_fingerprint == fingerprint
                && cur.byte_offset == file_len
            {
                return Ok(IncrementalIngestResult {
                    ingested_turns: Vec::new(),
                    from_turn: existing_turns,
                    to_turn: existing_turns,
                    bytes_read: 0,
                    consumed_bytes: 0,
                    had_incomplete_tail: false,
                    cursor: cur.clone(),
                    was_reset: false,
                    session: None,
                });
            }

            let delta = read_transcript_delta(
                transcript_path,
                file_len,
                &fingerprint,
                prev_cursor.as_ref(),
            )?;

            if !barrier_fired {
                barrier_fired = true;
                after_snapshot();
            }

            let tx = self.conn.immediate_transaction()?;
            // R4-H5: Revalidate authoritative cursor & turn count INSIDE `BEGIN IMMEDIATE`.
            let live_cursor = self.get_tail_cursor(&meta.session_id, transcript_path)?;
            let live_existing = self.session_turn_count(&meta.session_id)?;
            if live_cursor != prev_cursor || live_existing != existing_turns {
                drop(tx);
                continue;
            }

            let raw_new_turns: Vec<TurnInput> =
                if delta.was_reset || (live_cursor.is_none() && live_existing > 0) {
                    if delta.parsed_turns.len() > live_existing {
                        delta.parsed_turns[live_existing..].to_vec()
                    } else {
                        Vec::new()
                    }
                } else {
                    delta.parsed_turns
                };
            let new_turns = redact_turns(&raw_new_turns);

            let from_turn = live_existing;
            let new_turn_seq = live_existing + new_turns.len();
            let to_turn = if new_turns.is_empty() {
                live_existing
            } else {
                new_turn_seq.saturating_sub(1)
            };
            let ts = next_timestamp_rfc3339();
            let updated_cursor = TranscriptTailCursor {
                session_id: meta.session_id.clone(),
                transcript_path: path_key,
                byte_offset: delta.new_byte_offset,
                inode_fingerprint: fingerprint,
                turn_seq: new_turn_seq,
                updated_at: ts,
            };

            // Enforce exact `Some(from_turn)` starting index so concurrent writers can never shift indices.
            let session_meta = if new_turns.is_empty() {
                None
            } else {
                Some(self.ingest_session_idempotent(
                    meta.clone(),
                    &new_turns,
                    None,
                    Some(from_turn),
                )?)
            };
            self.conn.execute(
                "INSERT INTO session_tail_cursors (
                    session_id, transcript_path, byte_offset, inode_fingerprint, turn_seq, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(session_id, transcript_path) DO UPDATE SET
                    byte_offset = excluded.byte_offset,
                    inode_fingerprint = excluded.inode_fingerprint,
                    turn_seq = excluded.turn_seq,
                    updated_at = excluded.updated_at",
                params![
                    updated_cursor.session_id,
                    updated_cursor.transcript_path,
                    i64::try_from(updated_cursor.byte_offset).unwrap_or(i64::MAX),
                    updated_cursor.inode_fingerprint,
                    i64::try_from(updated_cursor.turn_seq).unwrap_or(i64::MAX),
                    updated_cursor.updated_at,
                ],
            )?;
            if !new_turns.is_empty() {
                before_commit(from_turn, to_turn, &new_turns)?;
            }
            tx.commit()?;

            return Ok(IncrementalIngestResult {
                ingested_turns: new_turns,
                from_turn,
                to_turn,
                bytes_read: delta.bytes_read,
                consumed_bytes: delta.consumed_bytes,
                had_incomplete_tail: delta.consumed_bytes < delta.bytes_read,
                cursor: updated_cursor,
                was_reset: delta.was_reset,
                session: session_meta,
            });
        }

        Err(CoreError::InvalidArgument(format!(
            "exceeded concurrent retry limit while ingesting transcript for session '{}'",
            meta.session_id
        )))
    }

    /// Returns `true` when `candidate` (redacted) matches the stored archived turns starting at
    /// index `0` for `session_id` (used to distinguish cumulative transcripts from incremental
    /// turn batches in inline Stop hooks — R4-M2).
    pub fn turns_match_stored_prefix(
        &self,
        session_id: &str,
        candidate: &[TurnInput],
    ) -> CoreResult<bool> {
        let existing_count = self.session_turn_count(session_id)?;
        if existing_count == 0 || candidate.is_empty() {
            return Ok(false);
        }
        let check_len = existing_count.min(candidate.len());
        let mut stmt = self.conn.prepare(
            "SELECT turn_index, role, inline_content, blob_sha256
             FROM session_turns
             WHERE session_id = ?1 AND turn_index >= 0 AND turn_index < ?2
             ORDER BY turn_index ASC",
        )?;
        let rows = stmt.query_map(
            params![session_id, i64::try_from(check_len).unwrap_or(i64::MAX)],
            |r| {
                Ok((
                    r.get::<i64>(0)?,
                    r.get::<String>(1)?,
                    r.get::<Option<String>>(2)?,
                    r.get::<Option<String>>(3)?,
                ))
            },
        )?;
        let mut matched = 0usize;
        for row in rows {
            let (idx_i64, ex_role, ex_inline, ex_blob_sha) = row?;
            let Ok(idx) = usize::try_from(idx_i64) else {
                return Ok(false);
            };
            if idx != matched || idx >= check_len {
                return Ok(false);
            }
            let ex_content = if let Some(c) = ex_inline {
                c
            } else if let Some(sha) = ex_blob_sha {
                let gz: Vec<u8> = self.conn.query_row(
                    "SELECT gzip_bytes FROM session_blobs WHERE sha256 = ?1",
                    params![sha],
                    |r| r.get(0),
                )?;
                gzip_decompress(&gz)?
            } else {
                String::new()
            };
            let cand = redact_turn_input(&candidate[idx]);
            if ex_role != cand.role || ex_content != cand.content {
                return Ok(false);
            }
            matched += 1;
        }
        Ok(matched == check_len)
    }

    /// Atomically ingests newly appended transcript turns, advances `session_tail_cursors`,
    /// optionally registers `generation_key` in `inline_stop_events`, AND inserts a redacted,
    /// workspace+destination-bound pending row into `remote_l2_outbox` inside ONE single
    /// `BEGIN IMMEDIATE` transaction (R3-H10 + R4-H5 + R4-H6 + R7-H1a).
    pub fn ingest_transcript_incremental_with_remote_outbox(
        &self,
        meta: NewSession,
        transcript_path: &Path,
        workspace_root: &str,
        destination_url: &str,
        generation_key: Option<&str>,
    ) -> CoreResult<IncrementalIngestResult> {
        self.ingest_transcript_incremental_with_remote_outbox_barrier(
            meta,
            transcript_path,
            workspace_root,
            destination_url,
            generation_key,
            || {},
        )
    }

    /// Barrier-instrumented variant of [`Self::ingest_transcript_incremental_with_remote_outbox`].
    pub fn ingest_transcript_incremental_with_remote_outbox_barrier<B>(
        &self,
        meta: NewSession,
        transcript_path: &Path,
        workspace_root: &str,
        destination_url: &str,
        generation_key: Option<&str>,
        after_snapshot: B,
    ) -> CoreResult<IncrementalIngestResult>
    where
        B: FnMut(),
    {
        let norm_dest = crate::config::normalize_remote_base_url(destination_url);
        let ws_key = workspace_root.to_string();
        let session_id = meta.session_id.clone();
        let harness = meta.harness.clone();
        let title = meta.title.as_deref().map(redact_secrets);
        let gen_key = generation_key.map(ToString::to_string);
        self.ingest_transcript_incremental_with_barrier(
            meta,
            transcript_path,
            after_snapshot,
            |from_turn, to_turn, redacted_turns| {
                if let Some(ref gk) = gen_key {
                    let ts = next_timestamp_rfc3339();
                    self.conn.execute(
                        "INSERT OR IGNORE INTO inline_stop_events (session_id, event_key, committed_at)
                         VALUES (?1, ?2, ?3)",
                        params![session_id, gk, ts],
                    )?;
                }
                let _ = self.insert_remote_outbox_in_tx(
                    &ws_key,
                    &norm_dest,
                    &session_id,
                    &harness,
                    title.as_deref(),
                    from_turn,
                    to_turn,
                    redacted_turns,
                    None,
                )?;
                Ok(())
            },
        )
    }

    /// Atomically ingests inline turns into `sessions.db` AND inserts a redacted,
    /// workspace+destination-bound pending row into `remote_l2_outbox` inside ONE `BEGIN IMMEDIATE`
    /// transaction (R3-H8, R3-H10, R4-H6).
    #[allow(clippy::needless_pass_by_value)]
    pub fn ingest_session_with_remote_outbox(
        &self,
        meta: NewSession,
        turns: &[TurnInput],
        workspace_root: &str,
        destination_url: &str,
    ) -> CoreResult<Option<(usize, usize, String)>> {
        self.ingest_inline_stop_with_remote_outbox(
            meta,
            turns,
            workspace_root,
            destination_url,
            None,
            None,
            InlineStopCommitMode::Incremental,
        )
    }

    /// Atomically claims an optional `event_key` and registers an optional `generation_key` in
    /// `inline_stop_events`, computes any cumulative suffix against live stored turns, ingests
    /// redacted turns into `sessions.db`, and inserts a pending `remote_l2_outbox` row inside ONE
    /// `BEGIN IMMEDIATE` transaction (R7-M1 + R8-M2 + R7-H1a).
    #[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
    pub fn ingest_inline_stop_with_remote_outbox(
        &self,
        meta: NewSession,
        turns: &[TurnInput],
        workspace_root: &str,
        destination_url: &str,
        event_key: Option<&str>,
        generation_key: Option<&str>,
        mode: InlineStopCommitMode,
    ) -> CoreResult<Option<(usize, usize, String)>> {
        if turns.is_empty() {
            return Ok(None);
        }
        let redacted_turns = redact_turns(turns);
        let redacted_title = meta.title.as_deref().map(redact_secrets);
        let norm_dest = crate::config::normalize_remote_base_url(destination_url);
        let ws_key = workspace_root;
        let session_id = meta.session_id.clone();
        let harness = meta.harness.clone();

        let tx = self.conn.immediate_transaction()?;
        if let Some(ek) = event_key {
            let ts = next_timestamp_rfc3339();
            let inserted = self.conn.execute(
                "INSERT OR IGNORE INTO inline_stop_events (session_id, event_key, committed_at)
                 VALUES (?1, ?2, ?3)",
                params![session_id, ek, ts],
            )?;
            if inserted == 0 {
                tx.commit()?;
                return Ok(None);
            }
        }
        let Some((from_turn, to_turn, append_turns)) =
            self.resolve_inline_turns_in_tx(&session_id, &redacted_turns, mode)?
        else {
            tx.commit()?;
            return Ok(None);
        };
        if let Some(gk) = generation_key {
            let ts = next_timestamp_rfc3339();
            self.conn.execute(
                "INSERT OR IGNORE INTO inline_stop_events (session_id, event_key, committed_at)
                 VALUES (?1, ?2, ?3)",
                params![session_id, gk, ts],
            )?;
        }
        let _ = self.ingest_session_idempotent(meta, &append_turns, None, Some(from_turn))?;
        let delivery_id = self.insert_remote_outbox_in_tx(
            ws_key,
            &norm_dest,
            &session_id,
            &harness,
            redacted_title.as_deref(),
            from_turn,
            to_turn,
            &append_turns,
            None,
        )?;
        tx.commit()?;
        Ok(Some((from_turn, to_turn, delivery_id)))
    }

    /// Atomically claims an optional `event_key` and registers an optional `generation_key` in
    /// `inline_stop_events`, computes any cumulative suffix against live stored turns, AND
    /// ingests redacted inline turns into `sessions.db` inside ONE `BEGIN IMMEDIATE` transaction
    /// (R7-M1 + R8-M2 + R7-H1a).
    #[allow(clippy::needless_pass_by_value)]
    pub fn ingest_inline_stop_idempotent(
        &self,
        meta: NewSession,
        turns: &[TurnInput],
        event_key: Option<&str>,
        generation_key: Option<&str>,
        mode: InlineStopCommitMode,
    ) -> CoreResult<Option<(usize, usize, Vec<TurnInput>)>> {
        if turns.is_empty() {
            return Ok(None);
        }
        let redacted_turns = redact_turns(turns);
        let session_id = meta.session_id.clone();
        let tx = self.conn.immediate_transaction()?;
        if let Some(ek) = event_key {
            let ts = next_timestamp_rfc3339();
            let inserted = self.conn.execute(
                "INSERT OR IGNORE INTO inline_stop_events (session_id, event_key, committed_at)
                 VALUES (?1, ?2, ?3)",
                params![session_id, ek, ts],
            )?;
            if inserted == 0 {
                tx.commit()?;
                return Ok(None);
            }
        }
        let Some((from_turn, to_turn, append_turns)) =
            self.resolve_inline_turns_in_tx(&session_id, &redacted_turns, mode)?
        else {
            tx.commit()?;
            return Ok(None);
        };
        if let Some(gk) = generation_key {
            let ts = next_timestamp_rfc3339();
            self.conn.execute(
                "INSERT OR IGNORE INTO inline_stop_events (session_id, event_key, committed_at)
                 VALUES (?1, ?2, ?3)",
                params![session_id, gk, ts],
            )?;
        }
        let _ = self.ingest_session_idempotent(meta, &append_turns, None, Some(from_turn))?;
        tx.commit()?;
        Ok(Some((from_turn, to_turn, append_turns)))
    }

    /// Explicitly enqueues a redacted remote L2 delivery into `remote_l2_outbox` partitioned by
    /// `workspace_root` (R4-H6).
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_remote_outbox(
        &self,
        workspace_root: &str,
        destination_url: &str,
        session_id: &str,
        harness: &str,
        title: Option<&str>,
        from_turn: usize,
        to_turn: usize,
        turns: &[TurnInput],
        explicit_delivery_id: Option<&str>,
    ) -> CoreResult<String> {
        let redacted_turns = redact_turns(turns);
        let redacted_title = title.map(redact_secrets);
        let norm_dest = crate::config::normalize_remote_base_url(destination_url);
        let ws_key = workspace_root;
        let tx = self.conn.immediate_transaction()?;
        let did = self.insert_remote_outbox_in_tx(
            ws_key,
            &norm_dest,
            session_id,
            harness,
            redacted_title.as_deref(),
            from_turn,
            to_turn,
            &redacted_turns,
            explicit_delivery_id,
        )?;
        tx.commit()?;
        Ok(did)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_remote_outbox_in_tx(
        &self,
        workspace_root: &str,
        norm_dest: &str,
        session_id: &str,
        harness: &str,
        redacted_title: Option<&str>,
        from_turn: usize,
        to_turn: usize,
        redacted_turns: &[TurnInput],
        explicit_delivery_id: Option<&str>,
    ) -> CoreResult<String> {
        let turns_json = serde_json::to_string(redacted_turns)?;
        let delivery_id = if let Some(id) = explicit_delivery_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            id.to_string()
        } else {
            let canonical_id_json = serde_json::to_string(&(
                "fireclick-remote-l2-v2",
                workspace_root,
                norm_dest,
                session_id,
                harness,
                redacted_title,
                from_turn,
                to_turn,
                redacted_turns,
            ))?;
            sha256_hex(canonical_id_json.as_bytes())
        };
        let ts = next_timestamp_rfc3339();
        self.conn.execute(
            "INSERT OR IGNORE INTO remote_l2_outbox (
                delivery_id, workspace_root, destination_url, session_id, harness, title,
                from_turn, to_turn, turns_json, status, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?10)",
            params![
                delivery_id,
                workspace_root,
                norm_dest,
                session_id,
                harness,
                redacted_title,
                i64::try_from(from_turn).unwrap_or(0),
                i64::try_from(to_turn).unwrap_or(0),
                turns_json,
                ts,
            ],
        )?;
        Ok(delivery_id)
    }

    /// Claims the strictly oldest pending row for `workspace_root` in `remote_l2_outbox` using an
    /// exclusive `BEGIN IMMEDIATE` transaction. Partitioning by `workspace_root` prevents linked
    /// Git worktrees mounted to different servers from interfering with or quarantining each
    /// other's valid deliveries (R4-H6).
    pub fn claim_next_remote_outbox_job(
        &self,
        workspace_root: &str,
        owner: &str,
        lease_secs: i64,
    ) -> CoreResult<RemoteOutboxClaim> {
        let now_secs = jiff::Timestamp::now().as_second();
        let lease_until = now_secs.saturating_add(lease_secs.max(5));
        let ts = next_timestamp_rfc3339();
        let ws_key = workspace_root;
        let tx = self.conn.immediate_transaction()?;

        let head: Option<OutboxHeadRow> = self
            .conn
            .query_row(
                "SELECT seq, delivery_id, workspace_root, destination_url, session_id, harness,
                        title, from_turn, to_turn, turns_json, status, quarantine_reason,
                        claim_owner, claim_lease_until, attempts, last_error
                 FROM remote_l2_outbox
                 WHERE status = 'pending' AND workspace_root = ?1
                 ORDER BY seq ASC
                 LIMIT 1",
                params![ws_key],
                |r| {
                    Ok(OutboxHeadRow {
                        seq: r.get(0)?,
                        delivery_id: r.get(1)?,
                        workspace_root: r.get(2)?,
                        destination_url: r.get(3)?,
                        session_id: r.get(4)?,
                        harness: r.get(5)?,
                        title: r.get(6)?,
                        from_turn: r.get(7)?,
                        to_turn: r.get(8)?,
                        turns_json: r.get(9)?,
                        status: r.get(10)?,
                        quarantine_reason: r.get(11)?,
                        claim_owner: r.get(12)?,
                        claim_lease_until: r.get(13)?,
                        attempts: r.get(14)?,
                        last_error: r.get(15)?,
                    })
                },
            )
            .optional()?;

        let Some(head) = head else {
            tx.commit()?;
            return Ok(RemoteOutboxClaim::Empty);
        };

        if let Some(ref existing_owner) = head.claim_owner
            && existing_owner != owner
            && head.claim_lease_until > now_secs
        {
            tx.commit()?;
            return Ok(RemoteOutboxClaim::Busy);
        }

        let updated = self.conn.execute(
            "UPDATE remote_l2_outbox
             SET claim_owner = ?1, claim_lease_until = ?2, attempts = attempts + 1, updated_at = ?3
             WHERE seq = ?4
               AND status = 'pending'
               AND workspace_root = ?5
               AND (claim_owner IS NULL OR claim_owner = ?1 OR claim_lease_until <= ?6)",
            params![owner, lease_until, ts, head.seq, ws_key, now_secs],
        )?;
        tx.commit()?;

        if updated == 0 {
            return Ok(RemoteOutboxClaim::Busy);
        }

        let turns: Vec<TurnInput> = serde_json::from_str(&head.turns_json)?;
        Ok(RemoteOutboxClaim::Job(Box::new(RemoteOutboxRow {
            seq: head.seq,
            delivery_id: head.delivery_id,
            workspace_root: head.workspace_root,
            destination_url: head.destination_url,
            session_id: head.session_id,
            harness: head.harness,
            title: head.title,
            from_turn: usize::try_from(head.from_turn).unwrap_or(0),
            to_turn: usize::try_from(head.to_turn).unwrap_or(0),
            turns,
            status: head.status,
            quarantine_reason: head.quarantine_reason,
            attempts: u32::try_from(head.attempts.saturating_add(1)).unwrap_or(u32::MAX),
            last_error: head.last_error,
        })))
    }

    /// Removes a successfully delivered outbox row ONLY if still owned by `owner`.
    pub fn complete_remote_outbox_job(&self, seq: i64, owner: &str) -> CoreResult<bool> {
        let deleted = self.conn.execute(
            "DELETE FROM remote_l2_outbox WHERE seq = ?1 AND claim_owner = ?2",
            params![seq, owner],
        )?;
        Ok(deleted > 0)
    }

    /// Releases a claimed outbox row back to pending with an error note ONLY if still owned by `owner`.
    pub fn release_remote_outbox_job(
        &self,
        seq: i64,
        owner: &str,
        err_msg: &str,
    ) -> CoreResult<bool> {
        let ts = next_timestamp_rfc3339();
        let updated = self.conn.execute(
            "UPDATE remote_l2_outbox
             SET claim_owner = NULL, claim_lease_until = 0, last_error = ?3, updated_at = ?4
             WHERE seq = ?1 AND claim_owner = ?2",
            params![seq, owner, err_msg, ts],
        )?;
        Ok(updated > 0)
    }

    /// Marks a claimed outbox row as quarantined (e.g. destination mismatch) ONLY if still owned by `owner`.
    pub fn quarantine_remote_outbox_job(
        &self,
        seq: i64,
        owner: &str,
        reason: &str,
    ) -> CoreResult<bool> {
        let ts = next_timestamp_rfc3339();
        let updated = self.conn.execute(
            "UPDATE remote_l2_outbox
             SET status = 'quarantined', quarantine_reason = ?3,
                 claim_owner = NULL, claim_lease_until = 0, updated_at = ?4
             WHERE seq = ?1 AND claim_owner = ?2",
            params![seq, owner, reason, ts],
        )?;
        Ok(updated > 0)
    }

    /// Quarantines all eligible (unclaimed or lease-expired) pending rows belonging to
    /// `workspace_root` when that workspace is unmounted from remote mode. Never steals an active
    /// worker lease (R4-M7) and never affects other linked worktrees (R4-H6).
    pub fn quarantine_all_pending_remote_outbox(
        &self,
        workspace_root: &str,
        reason: &str,
    ) -> CoreResult<usize> {
        let now_secs = jiff::Timestamp::now().as_second();
        let ts = next_timestamp_rfc3339();
        let ws_key = workspace_root;
        let tx = self.conn.immediate_transaction()?;
        let updated = self.conn.execute(
            "UPDATE remote_l2_outbox
             SET status = 'quarantined', quarantine_reason = ?1,
                 claim_owner = NULL, claim_lease_until = 0, updated_at = ?2
             WHERE status = 'pending'
               AND workspace_root = ?3
               AND (claim_owner IS NULL OR claim_lease_until <= ?4)",
            params![reason, ts, ws_key, now_secs],
        )?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn count_remote_outbox_by_status(&self, status: &str) -> CoreResult<usize> {
        let cnt: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM remote_l2_outbox WHERE status = ?1",
            params![status],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(cnt).unwrap_or(0))
    }

    pub fn count_remote_outbox_by_status_for_workspace(
        &self,
        workspace_root: &str,
        status: &str,
    ) -> CoreResult<usize> {
        let cnt: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM remote_l2_outbox WHERE workspace_root = ?1 AND status = ?2",
            params![workspace_root, status],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(cnt).unwrap_or(0))
    }

    pub fn list_remote_outbox(&self, status: Option<&str>) -> CoreResult<Vec<RemoteOutboxRow>> {
        let sql = if status.is_some() {
            "SELECT seq, delivery_id, workspace_root, destination_url, session_id, harness, title,
                    from_turn, to_turn, turns_json, status, quarantine_reason, attempts, last_error
             FROM remote_l2_outbox WHERE status = ?1 ORDER BY seq ASC"
        } else {
            "SELECT seq, delivery_id, workspace_root, destination_url, session_id, harness, title,
                    from_turn, to_turn, turns_json, status, quarantine_reason, attempts, last_error
             FROM remote_l2_outbox ORDER BY seq ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let map_row = |r: &DbRow| -> DbResult<RemoteOutboxRow> {
            let turns_json: String = r.get(9)?;
            let turns: Vec<TurnInput> = serde_json::from_str(&turns_json).unwrap_or_default();
            Ok(RemoteOutboxRow {
                seq: r.get(0)?,
                delivery_id: r.get(1)?,
                workspace_root: r.get(2)?,
                destination_url: r.get(3)?,
                session_id: r.get(4)?,
                harness: r.get(5)?,
                title: r.get(6)?,
                from_turn: usize::try_from(r.get::<i64>(7)?).unwrap_or(0),
                to_turn: usize::try_from(r.get::<i64>(8)?).unwrap_or(0),
                turns,
                status: r.get(10)?,
                quarantine_reason: r.get(11)?,
                attempts: u32::try_from(r.get::<i64>(12)?).unwrap_or(0),
                last_error: r.get(13)?,
            })
        };
        let mut out = Vec::new();
        if let Some(st) = status {
            for row in stmt.query_map(params![st], map_row)? {
                out.push(row?);
            }
        } else {
            for row in stmt.query_map([], map_row)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn list_remote_outbox_for_workspace(
        &self,
        workspace_root: &str,
        status: Option<&str>,
    ) -> CoreResult<Vec<RemoteOutboxRow>> {
        let sql = if status.is_some() {
            "SELECT seq, delivery_id, workspace_root, destination_url, session_id, harness, title,
                    from_turn, to_turn, turns_json, status, quarantine_reason, attempts, last_error
             FROM remote_l2_outbox WHERE workspace_root = ?1 AND status = ?2 ORDER BY seq ASC"
        } else {
            "SELECT seq, delivery_id, workspace_root, destination_url, session_id, harness, title,
                    from_turn, to_turn, turns_json, status, quarantine_reason, attempts, last_error
             FROM remote_l2_outbox WHERE workspace_root = ?1 ORDER BY seq ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let map_row = |r: &DbRow| -> DbResult<RemoteOutboxRow> {
            let turns_json: String = r.get(9)?;
            let turns: Vec<TurnInput> = serde_json::from_str(&turns_json).unwrap_or_default();
            Ok(RemoteOutboxRow {
                seq: r.get(0)?,
                delivery_id: r.get(1)?,
                workspace_root: r.get(2)?,
                destination_url: r.get(3)?,
                session_id: r.get(4)?,
                harness: r.get(5)?,
                title: r.get(6)?,
                from_turn: usize::try_from(r.get::<i64>(7)?).unwrap_or(0),
                to_turn: usize::try_from(r.get::<i64>(8)?).unwrap_or(0),
                turns,
                status: r.get(10)?,
                quarantine_reason: r.get(11)?,
                attempts: u32::try_from(r.get::<i64>(12)?).unwrap_or(0),
                last_error: r.get(13)?,
            })
        };
        let mut out = Vec::new();
        if let Some(st) = status {
            for row in stmt.query_map(params![workspace_root, st], map_row)? {
                out.push(row?);
            }
        } else {
            for row in stmt.query_map(params![workspace_root], map_row)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Durable unbounded SQLite lookup for committed inline Stop event IDs (R6-M2).
    pub fn has_inline_stop_event(&self, session_id: &str, event_key: &str) -> CoreResult<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM inline_stop_events WHERE session_id = ?1 AND event_key = ?2",
                params![session_id, event_key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Atomically records a committed inline Stop event ID in `sessions.db` (R6-M2).
    /// Returns `Ok(true)` if newly recorded, `Ok(false)` if already present.
    pub fn record_inline_stop_event(&self, session_id: &str, event_key: &str) -> CoreResult<bool> {
        let ts = next_timestamp_rfc3339();
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO inline_stop_events (session_id, event_key, committed_at)
             VALUES (?1, ?2, ?3)",
            params![session_id, event_key, ts],
        )?;
        Ok(inserted > 0)
    }

    /// Atomically ensures `gen:<generation_id>` is registered in `inline_stop_events` (preserving
    /// its original arrival `rowid` when already present) and returns that strictly monotonic
    /// arrival sequence (`rowid`) so `store.db` can fence and serialize decision mutations inside
    /// its own `BEGIN IMMEDIATE` transaction (R8-H1 + R8-H2).
    pub fn ensure_inline_stop_generation_seq(
        &self,
        session_id: &str,
        generation_id: &str,
    ) -> CoreResult<i64> {
        let gen_key = format!("gen:{generation_id}");
        let ts = next_timestamp_rfc3339();
        let tx = self.conn.immediate_transaction()?;
        self.conn.execute(
            "INSERT OR IGNORE INTO inline_stop_events (session_id, event_key, committed_at)
             VALUES (?1, ?2, ?3)",
            params![session_id, gen_key, ts],
        )?;
        let seq: i64 = self.conn.query_row(
            "SELECT rowid FROM inline_stop_events WHERE session_id = ?1 AND event_key = ?2",
            params![session_id, gen_key],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(seq)
    }

    /// Permanently records disclosure taint for `(session_id, workspace_root)` in `sessions.db`
    /// for the full lifetime of the session archive, partitioned by physical workspace root so
    /// linked Git worktrees sharing one `sessions.db` never collide or self-taint (R7-H1 + R9-H1).
    ///
    /// Conflict rule: repeating the exact same reason keeps it; any distinct or direct foreign
    /// reason monotonically upgrades the stored reason to `"foreign_workspace_activity"`.
    pub fn record_disclosure_taint(
        &self,
        session_id: &str,
        workspace_root: &str,
        reason: &str,
    ) -> CoreResult<()> {
        let ts = next_timestamp_rfc3339();
        self.conn.execute(
            "INSERT INTO session_disclosure_taint (session_id, workspace_root, reason, tainted_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id, workspace_root) DO UPDATE SET
                 reason = CASE
                     WHEN session_disclosure_taint.reason = excluded.reason
                     THEN session_disclosure_taint.reason
                     ELSE 'foreign_workspace_activity'
                 END,
                 tainted_at = excluded.tainted_at",
            params![session_id, workspace_root, redact_secrets(reason), ts],
        )?;
        Ok(())
    }

    pub fn disclosure_taint_reason(
        &self,
        session_id: &str,
        workspace_root: &str,
    ) -> CoreResult<Option<String>> {
        let found: Option<String> = self
            .conn
            .query_row(
                "SELECT reason FROM session_disclosure_taint
                 WHERE session_id = ?1 AND workspace_root = ?2",
                params![session_id, workspace_root],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found)
    }

    pub fn is_disclosure_tainted(
        &self,
        session_id: &str,
        workspace_root: &str,
    ) -> CoreResult<bool> {
        Ok(self
            .disclosure_taint_reason(session_id, workspace_root)?
            .is_some())
    }

    /// Permanently records that `session_id` touched `workspace_root` (surviving compaction and
    /// 7-day ephemeral hook-state pruning, partitioned per linked worktree — R7-H1 + R9-H1).
    pub fn record_workspace_touch(&self, session_id: &str, workspace_root: &str) -> CoreResult<()> {
        let ts = next_timestamp_rfc3339();
        self.conn.execute(
            "INSERT OR IGNORE INTO session_workspace_touches (session_id, workspace_root, touched_at)
             VALUES (?1, ?2, ?3)",
            params![session_id, workspace_root, ts],
        )?;
        Ok(())
    }

    pub fn has_workspace_touch(&self, session_id: &str, workspace_root: &str) -> CoreResult<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM session_workspace_touches
                 WHERE session_id = ?1 AND workspace_root = ?2",
                params![session_id, workspace_root],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    fn init_schema(&self) -> CoreResult<()> {
        self.conn.execute_batch(
            r"
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS sessions (
                session_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                org_id TEXT,
                harness TEXT NOT NULL,
                parent_session_id TEXT,
                lineage_root_id TEXT NOT NULL,
                signal_class TEXT NOT NULL DEFAULT 'work',
                title TEXT,
                started_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                turn_count INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_sessions_project_signal
                ON sessions(project_id, signal_class);
            CREATE INDEX IF NOT EXISTS idx_sessions_lineage
                ON sessions(lineage_root_id);

            CREATE TABLE IF NOT EXISTS session_blobs (
                sha256 TEXT PRIMARY KEY,
                raw_len INTEGER NOT NULL,
                gzip_bytes BLOB NOT NULL
            );

            CREATE TABLE IF NOT EXISTS session_turns (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                turn_index INTEGER NOT NULL,
                role TEXT NOT NULL,
                inline_content TEXT,
                blob_sha256 TEXT,
                tool_name TEXT,
                file_paths_json TEXT NOT NULL DEFAULT '[]',
                signal_class TEXT NOT NULL DEFAULT 'work',
                created_at TEXT NOT NULL,
                UNIQUE (session_id, turn_index),
                FOREIGN KEY (session_id) REFERENCES sessions(session_id) ON DELETE CASCADE,
                FOREIGN KEY (blob_sha256) REFERENCES session_blobs(sha256)
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS session_turns_fts USING fts5(
                session_id UNINDEXED,
                turn_index UNINDEXED,
                role UNINDEXED,
                content,
                tool_name,
                file_paths_text,
                tokenize='porter unicode61'
            );

            CREATE TABLE IF NOT EXISTS session_episodes (
                episode_id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                turn_index INTEGER NOT NULL,
                kind TEXT NOT NULL,
                summary TEXT NOT NULL,
                file_paths_json TEXT NOT NULL DEFAULT '[]',
                resolved INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                UNIQUE (session_id, turn_index, kind),
                FOREIGN KEY (session_id) REFERENCES sessions(session_id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_session_episodes_session_kind
                ON session_episodes(session_id, kind);

            CREATE TABLE IF NOT EXISTS session_tail_cursors (
                session_id TEXT NOT NULL,
                transcript_path TEXT NOT NULL,
                byte_offset INTEGER NOT NULL,
                inode_fingerprint TEXT NOT NULL,
                turn_seq INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (session_id, transcript_path)
            );

            CREATE TABLE IF NOT EXISTS session_deliveries (
                delivery_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                payload_sha256 TEXT NOT NULL DEFAULT '',
                applied_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS inline_stop_events (
                session_id TEXT NOT NULL,
                event_key TEXT NOT NULL,
                committed_at TEXT NOT NULL,
                PRIMARY KEY (session_id, event_key)
            );

            CREATE TABLE IF NOT EXISTS session_disclosure_taint (
                session_id TEXT NOT NULL,
                workspace_root TEXT NOT NULL DEFAULT '',
                reason TEXT NOT NULL DEFAULT '',
                tainted_at TEXT NOT NULL,
                PRIMARY KEY (session_id, workspace_root)
            );

            CREATE TABLE IF NOT EXISTS session_workspace_touches (
                session_id TEXT NOT NULL,
                workspace_root TEXT NOT NULL DEFAULT '',
                touched_at TEXT NOT NULL,
                PRIMARY KEY (session_id, workspace_root)
            );

            CREATE TABLE IF NOT EXISTS remote_l2_outbox (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                delivery_id TEXT NOT NULL UNIQUE,
                workspace_root TEXT NOT NULL DEFAULT '',
                destination_url TEXT NOT NULL,
                session_id TEXT NOT NULL,
                harness TEXT NOT NULL,
                title TEXT,
                from_turn INTEGER NOT NULL,
                to_turn INTEGER NOT NULL,
                turns_json TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                quarantine_reason TEXT,
                claim_owner TEXT,
                claim_lease_until INTEGER NOT NULL DEFAULT 0,
                attempts INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_remote_l2_outbox_status_seq
                ON remote_l2_outbox(status, seq);
            ",
        )?;
        // Backfill new columns on pre-existing `sessions.db` databases safely BEFORE creating
        // indexes referencing those columns.
        for alter_sql in [
            "ALTER TABLE session_deliveries ADD COLUMN payload_sha256 TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE remote_l2_outbox ADD COLUMN workspace_root TEXT NOT NULL DEFAULT ''",
        ] {
            if let Err(err) = self.conn.execute(alter_sql, []) {
                let msg = err.to_string().to_ascii_lowercase();
                if !msg.contains("duplicate column name") {
                    return Err(err.into());
                }
            }
        }
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_remote_l2_outbox_ws_status_seq
             ON remote_l2_outbox(workspace_root, status, seq)",
            [],
        )?;
        Ok(())
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn ingest_session(
        &self,
        meta: NewSession,
        turns: &[TurnInput],
    ) -> CoreResult<SessionMetadata> {
        self.ingest_session_idempotent(meta, turns, None, None)
    }

    /// Idempotent, transactionally deduplicated session turn ingestion with conflict detection.
    /// - Replaying an identical `delivery_id` + canonical delivery representation (all persisted
    ///   session metadata + starting index + redacted turns) returns existing metadata without duplicates.
    /// - Replaying the same `delivery_id` with ANY differing persisted field (or empty stored digest)
    ///   OR writing divergent turn metadata/content at an occupied `(session_id, turn_index)` returns
    ///   an explicit error and rolls back the entire savepoint (R3-M4 + R4-M3).
    #[allow(clippy::needless_pass_by_value)]
    pub fn ingest_session_idempotent(
        &self,
        meta: NewSession,
        turns: &[TurnInput],
        delivery_id: Option<&str>,
        from_turn: Option<usize>,
    ) -> CoreResult<SessionMetadata> {
        let ts = next_timestamp_rfc3339();
        let redacted_turns = redact_turns(turns);
        let redacted_title = meta.title.as_deref().map(redact_secrets);
        let signal_class = if meta.signal_class.trim().is_empty() {
            "work".to_string()
        } else {
            meta.signal_class.trim().to_ascii_lowercase()
        };
        let payload_sha256 = sha256_hex(
            serde_json::to_string(&(
                "fc-delivery-v2",
                &meta.session_id,
                &meta.project_id,
                &meta.org_id,
                &meta.harness,
                &meta.parent_session_id,
                &signal_class,
                &redacted_title,
                from_turn,
                &redacted_turns,
            ))?
            .as_bytes(),
        );
        let sp = crate::store::StoreSavepoint::new(&self.conn)?;
        let tx = &self.conn;

        let clean_delivery_id = delivery_id.map(str::trim).filter(|s| !s.is_empty());
        if let Some(did) = clean_delivery_id {
            let already_applied: Option<(String, String)> = tx
                .query_row(
                    "SELECT session_id, payload_sha256 FROM session_deliveries WHERE delivery_id = ?1",
                    params![did],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((prev_sid, prev_sha)) = already_applied {
                if prev_sid != meta.session_id || prev_sha.is_empty() || prev_sha != payload_sha256
                {
                    return Err(CoreError::InvalidArgument(format!(
                        "conflicting replay for delivery_id '{did}': canonical delivery payload or metadata differs from previously committed delivery"
                    )));
                }
                if let Some(stored) = tx
                    .query_row(
                        "SELECT session_id, project_id, org_id, harness, parent_session_id,
                                lineage_root_id, signal_class, title, started_at, updated_at, turn_count
                         FROM sessions WHERE session_id = ?1",
                        params![meta.session_id],
                        row_to_session_meta,
                    )
                    .optional()?
                {
                    sp.commit()?;
                    return Ok(egress_redact_meta(stored));
                }
            }
        }

        let lineage_root_id = match meta.parent_session_id.as_deref() {
            Some(parent_id) if !parent_id.trim().is_empty() => {
                let parent_root: Option<String> = tx
                    .query_row(
                        "SELECT lineage_root_id FROM sessions WHERE session_id = ?1",
                        params![parent_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                parent_root.unwrap_or_else(|| parent_id.to_string())
            }
            _ => meta.session_id.clone(),
        };

        let first_hist_ts = redacted_turns
            .iter()
            .filter_map(|t| t.timestamp.as_deref())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(ToString::to_string);
        let last_hist_ts = redacted_turns
            .iter()
            .rev()
            .filter_map(|t| t.timestamp.as_deref())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(ToString::to_string);
        let initial_started = first_hist_ts.as_deref().unwrap_or(&ts);
        let initial_updated = last_hist_ts.as_deref().unwrap_or(&ts);

        tx.execute(
            "INSERT INTO sessions (
                session_id, project_id, org_id, harness, parent_session_id,
                lineage_root_id, signal_class, title, started_at, updated_at, turn_count
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)
            ON CONFLICT(session_id) DO UPDATE SET
                project_id = excluded.project_id,
                org_id = COALESCE(excluded.org_id, sessions.org_id),
                harness = excluded.harness,
                parent_session_id = COALESCE(excluded.parent_session_id, sessions.parent_session_id),
                lineage_root_id = excluded.lineage_root_id,
                signal_class = excluded.signal_class,
                title = COALESCE(excluded.title, sessions.title),
                updated_at = excluded.updated_at",
            params![
                meta.session_id,
                meta.project_id,
                meta.org_id,
                meta.harness,
                meta.parent_session_id,
                lineage_root_id,
                signal_class,
                redacted_title,
                initial_started,
                initial_updated,
            ],
        )?;

        let existing_max: Option<i64> = tx.query_row(
            "SELECT MAX(turn_index) FROM session_turns WHERE session_id = ?1",
            params![meta.session_id],
            |r| r.get(0),
        )?;
        let start_idx = from_turn.unwrap_or_else(|| {
            existing_max.map_or(0usize, |m| usize::try_from(m + 1).unwrap_or(0))
        });

        let prior_open_failures: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM session_episodes WHERE session_id = ?1 AND kind = 'failure' AND resolved = 0",
                params![meta.session_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let mut has_open_failure = prior_open_failures > 0;
        let mut recent_paths: Vec<String> = Vec::new();

        for (offset, turn) in redacted_turns.iter().enumerate() {
            let turn_idx = start_idx + offset;
            let redacted_content = turn.content.clone();
            let redacted_tool = turn.tool_name.clone();
            let redacted_paths = turn.file_paths.clone();
            let episode_paths = filter_episode_file_paths(&redacted_paths);
            if !episode_paths.is_empty() {
                recent_paths.clone_from(&episode_paths);
            }
            let paths_json = serde_json::to_string(&redacted_paths)?;
            let paths_text = redacted_paths.join(" ");
            let turn_signal = if turn.signal_class.trim().is_empty() {
                signal_class.clone()
            } else {
                turn.signal_class.trim().to_ascii_lowercase()
            };

            let (inline_content, blob_sha256) =
                if redacted_content.chars().count() > GZIP_CAS_CHAR_THRESHOLD {
                    let sha = sha256_hex(redacted_content.as_bytes());
                    let compressed = gzip_compress(redacted_content.as_bytes())?;
                    let raw_len = i64::try_from(redacted_content.len()).unwrap_or(0);
                    tx.execute(
                        "INSERT OR IGNORE INTO session_blobs (sha256, raw_len, gzip_bytes)
                         VALUES (?1, ?2, ?3)",
                        params![sha, raw_len, compressed],
                    )?;
                    (None, Some(sha))
                } else {
                    (Some(redacted_content.clone()), None)
                };

            let turn_ts = turn
                .timestamp
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(next_timestamp_rfc3339, ToString::to_string);
            let tool_for_episode = redacted_tool.clone();
            let inserted_rows = tx.execute(
                "INSERT OR IGNORE INTO session_turns (
                    session_id, turn_index, role, inline_content, blob_sha256,
                    tool_name, file_paths_json, signal_class, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    meta.session_id,
                    i64::try_from(turn_idx).unwrap_or(0),
                    turn.role,
                    inline_content,
                    blob_sha256,
                    redacted_tool,
                    paths_json,
                    turn_signal,
                    turn_ts,
                ],
            )?;

            if inserted_rows == 0 {
                // Verify EVERY semantically material persisted field matches identically (safe retry)
                // or reject with explicit error + rollback (R3-M4 + R4-M3).
                type StoredTurnRow = (
                    String,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    String,
                    String,
                    String,
                );
                let existing_row: Option<StoredTurnRow> = tx
                    .query_row(
                        "SELECT role, inline_content, blob_sha256, tool_name, file_paths_json,
                                signal_class, created_at
                         FROM session_turns
                         WHERE session_id = ?1 AND turn_index = ?2",
                        params![meta.session_id, i64::try_from(turn_idx).unwrap_or(0)],
                        |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                                r.get(6)?,
                            ))
                        },
                    )
                    .optional()?;
                if let Some((
                    ex_role,
                    ex_inline,
                    ex_blob_sha,
                    ex_tool,
                    ex_paths_json,
                    ex_signal,
                    ex_created_at,
                )) = existing_row
                {
                    let ex_content = if let Some(c) = ex_inline {
                        c
                    } else if let Some(sha) = ex_blob_sha {
                        let gz: Vec<u8> = tx.query_row(
                            "SELECT gzip_bytes FROM session_blobs WHERE sha256 = ?1",
                            params![sha],
                            |r| r.get(0),
                        )?;
                        gzip_decompress(&gz)?
                    } else {
                        String::new()
                    };
                    let ts_conflicts = turn
                        .timestamp
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|explicit_ts| ex_created_at != explicit_ts);
                    if ex_role != turn.role
                        || ex_content != redacted_content
                        || ex_tool != redacted_tool
                        || ex_paths_json != paths_json
                        || ex_signal != turn_signal
                        || ts_conflicts
                    {
                        return Err(CoreError::InvalidArgument(format!(
                            "conflicting turn content or metadata at session '{}' turn_index {turn_idx}: refusing to overwrite or ignore divergent turn history",
                            meta.session_id
                        )));
                    }
                }
                continue;
            }

            tx.execute(
                "INSERT INTO session_turns_fts (
                    session_id, turn_index, role, content, tool_name, file_paths_text
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    meta.session_id,
                    i64::try_from(turn_idx).unwrap_or(0),
                    turn.role,
                    redacted_content,
                    tool_for_episode.as_deref().unwrap_or_default(),
                    paths_text,
                ],
            )?;

            if turn_signal == "work"
                && let Some((ep_kind, ep_summary)) = classify_turn_episode(
                    &turn.role,
                    tool_for_episode.as_deref(),
                    &redacted_content,
                    has_open_failure,
                )
            {
                let ep_paths = if episode_paths.is_empty() {
                    serde_json::to_string(&recent_paths)?
                } else {
                    serde_json::to_string(&episode_paths)?
                };
                if ep_kind == "resolution" {
                    let _ = tx.execute(
                        "UPDATE session_episodes SET resolved = 1 WHERE session_id = ?1 AND kind = 'failure' AND resolved = 0",
                        params![meta.session_id],
                    );
                    has_open_failure = false;
                } else {
                    has_open_failure = true;
                }
                let is_resolved = i32::from(ep_kind == "resolution");
                let _ = tx.execute(
                    "INSERT OR IGNORE INTO session_episodes (
                        session_id, turn_index, kind, summary, file_paths_json, resolved, created_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        meta.session_id,
                        i64::try_from(turn_idx).unwrap_or(0),
                        ep_kind,
                        redact_secrets(&ep_summary),
                        ep_paths,
                        is_resolved,
                        turn_ts,
                    ],
                );
            }
        }

        let total_turns: i64 = tx.query_row(
            "SELECT COUNT(*) FROM session_turns WHERE session_id = ?1",
            params![meta.session_id],
            |r| r.get(0),
        )?;
        let updated_ts = last_hist_ts.unwrap_or_else(next_timestamp_rfc3339);
        tx.execute(
            "UPDATE sessions SET turn_count = ?1, updated_at = ?2 WHERE session_id = ?3",
            params![total_turns, updated_ts, meta.session_id],
        )?;

        if let Some(did) = clean_delivery_id {
            tx.execute(
                "INSERT INTO session_deliveries (delivery_id, session_id, payload_sha256, applied_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(delivery_id) DO NOTHING",
                params![did, meta.session_id, payload_sha256, ts],
            )?;
        }

        let stored = tx.query_row(
            "SELECT session_id, project_id, org_id, harness, parent_session_id,
                    lineage_root_id, signal_class, title, started_at, updated_at, turn_count
             FROM sessions WHERE session_id = ?1",
            params![meta.session_id],
            row_to_session_meta,
        )?;

        sp.commit()?;
        Ok(egress_redact_meta(stored))
    }

    /// Idempotently upserts an imported historical conversation (e.g. from a Claude.ai export)
    /// while preserving original session and message timestamps.
    /// Returns `(metadata, true)` when inserted or updated, or `(metadata, false)` when unchanged.
    #[allow(clippy::needless_pass_by_value)]
    pub fn upsert_historical_session(
        &self,
        meta: NewSession,
        started_at: Option<&str>,
        updated_at: Option<&str>,
        turns: &[(TurnInput, Option<String>)],
    ) -> CoreResult<(SessionMetadata, bool)> {
        let fallback_ts = next_timestamp_rfc3339();
        let start_ts = started_at
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&fallback_ts);
        let end_ts = updated_at
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(start_ts);

        let tx = self.conn.unchecked_transaction()?;
        let existing: Option<SessionMetadata> = tx
            .query_row(
                "SELECT session_id, project_id, org_id, harness, parent_session_id,
                        lineage_root_id, signal_class, title, started_at, updated_at, turn_count
                 FROM sessions WHERE session_id = ?1",
                params![meta.session_id],
                row_to_session_meta,
            )
            .optional()?;

        if let Some(prev) = existing
            && prev.turn_count >= turns.len()
        {
            return Ok((egress_redact_meta(prev), false));
        }

        tx.execute(
            "DELETE FROM session_turns_fts WHERE session_id = ?1",
            params![meta.session_id],
        )?;
        tx.execute(
            "DELETE FROM session_turns WHERE session_id = ?1",
            params![meta.session_id],
        )?;

        let redacted_title = meta.title.as_deref().map(redact_secrets);
        let signal_class = if meta.signal_class.trim().is_empty() {
            "work".to_string()
        } else {
            meta.signal_class.trim().to_ascii_lowercase()
        };

        tx.execute(
            "INSERT INTO sessions (
                session_id, project_id, org_id, harness, parent_session_id,
                lineage_root_id, signal_class, title, started_at, updated_at, turn_count
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(session_id) DO UPDATE SET
                project_id = excluded.project_id,
                org_id = COALESCE(excluded.org_id, sessions.org_id),
                harness = excluded.harness,
                title = COALESCE(excluded.title, sessions.title),
                started_at = excluded.started_at,
                updated_at = excluded.updated_at,
                turn_count = excluded.turn_count",
            params![
                meta.session_id,
                meta.project_id,
                meta.org_id,
                meta.harness,
                meta.parent_session_id,
                meta.session_id,
                signal_class,
                redacted_title,
                start_ts,
                end_ts,
                i64::try_from(turns.len()).unwrap_or(0),
            ],
        )?;

        for (turn_idx, (turn, turn_created_at)) in turns.iter().enumerate() {
            let redacted_content = redact_secrets(&turn.content);
            let redacted_tool = turn.tool_name.as_deref().map(redact_secrets);
            let redacted_paths: Vec<String> =
                turn.file_paths.iter().map(|p| redact_secrets(p)).collect();
            let paths_json = serde_json::to_string(&redacted_paths)?;
            let paths_text = redacted_paths.join(" ");

            let (inline_content, blob_sha256) =
                if redacted_content.chars().count() > GZIP_CAS_CHAR_THRESHOLD {
                    let sha = sha256_hex(redacted_content.as_bytes());
                    let compressed = gzip_compress(redacted_content.as_bytes())?;
                    let raw_len = i64::try_from(redacted_content.len()).unwrap_or(0);
                    tx.execute(
                        "INSERT OR IGNORE INTO session_blobs (sha256, raw_len, gzip_bytes)
                         VALUES (?1, ?2, ?3)",
                        params![sha, raw_len, compressed],
                    )?;
                    (None, Some(sha))
                } else {
                    (Some(redacted_content.clone()), None)
                };

            let turn_ts = turn_created_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(start_ts);
            let idx_i64 = i64::try_from(turn_idx).unwrap_or(0);

            tx.execute(
                "INSERT INTO session_turns (
                    session_id, turn_index, role, inline_content, blob_sha256,
                    tool_name, file_paths_json, signal_class, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    meta.session_id,
                    idx_i64,
                    turn.role,
                    inline_content,
                    blob_sha256,
                    redacted_tool,
                    paths_json,
                    signal_class,
                    turn_ts,
                ],
            )?;

            tx.execute(
                "INSERT INTO session_turns_fts (
                    session_id, turn_index, role, content, tool_name, file_paths_text
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    meta.session_id,
                    idx_i64,
                    turn.role,
                    redacted_content,
                    redacted_tool.as_deref().unwrap_or_default(),
                    paths_text,
                ],
            )?;
        }

        let stored = tx.query_row(
            "SELECT session_id, project_id, org_id, harness, parent_session_id,
                    lineage_root_id, signal_class, title, started_at, updated_at, turn_count
             FROM sessions WHERE session_id = ?1",
            params![meta.session_id],
            row_to_session_meta,
        )?;
        tx.commit()?;
        Ok((egress_redact_meta(stored), true))
    }

    pub fn blob_count(&self) -> CoreResult<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM session_blobs", [], |r| r.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Lists visible `signal_class = 'work'` sessions permitted by `ctx.access_scope`.
    pub fn list_sessions(&self, ctx: &SessionQueryContext) -> CoreResult<Vec<SessionMetadata>> {
        let allowed_ids = self.visible_session_ids(ctx)?;
        if allowed_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut stmt = self.conn.prepare(
            "SELECT session_id, project_id, org_id, harness, parent_session_id,
                    lineage_root_id, signal_class, title, started_at, updated_at, turn_count
             FROM sessions
             WHERE signal_class = 'work'
             ORDER BY updated_at DESC, session_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_session_meta)?;

        let mut out = Vec::new();
        for row in rows {
            let meta = row?;
            if allowed_ids.contains(&meta.session_id) {
                out.push(egress_redact_meta(meta));
            }
        }
        Ok(out)
    }

    /// Searches `session_turns_fts` across visible `signal_class = 'work'` sessions & turns, redacting on egress.
    pub fn search_sessions(
        &self,
        ctx: &SessionQueryContext,
        raw_query: &str,
        limit: usize,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        self.search_sessions_with_order(ctx, raw_query, limit, false)
    }

    pub fn search_sessions_with_order(
        &self,
        ctx: &SessionQueryContext,
        raw_query: &str,
        limit: usize,
        newest_first: bool,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        self.search_sessions_filtered(ctx, raw_query, limit, newest_first, None, false)
    }

    fn search_sessions_filtered(
        &self,
        ctx: &SessionQueryContext,
        raw_query: &str,
        limit: usize,
        newest_first: bool,
        exclude_session_id: Option<&str>,
        dedupe_by_session: bool,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        let allowed_ids = self.visible_session_ids(ctx)?;
        if allowed_ids.is_empty() {
            return Ok(Vec::new());
        }

        let tokens = fts_sanitize_tokens(raw_query);
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let match_expr = tokens
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(" OR ");

        let cap = if limit == 0 { 20 } else { limit };
        let excluded = exclude_session_id.map(str::trim).filter(|s| !s.is_empty());
        let sql = match (newest_first, excluded.is_some()) {
            (true, true) => {
                "SELECT f.session_id,
                        CAST(f.turn_index AS INTEGER),
                        f.role,
                        snippet(session_turns_fts, 3, '[', ']', ' ... ', 28),
                        t.tool_name,
                        t.file_paths_json,
                        -bm25(session_turns_fts, 0.0, 0.0, 0.0, 2.0, 1.0, 1.5),
                        COALESCE(t.created_at, s.started_at)
                 FROM session_turns_fts f
                 JOIN session_turns t
                   ON t.session_id = f.session_id
                  AND t.turn_index = CAST(f.turn_index AS INTEGER)
                 JOIN sessions s
                   ON s.session_id = t.session_id
                 WHERE session_turns_fts MATCH ?1
                   AND s.signal_class = 'work'
                   AND t.signal_class = 'work'
                   AND s.session_id != ?2
                 ORDER BY COALESCE(t.created_at, s.started_at) DESC,
                          bm25(session_turns_fts, 0.0, 0.0, 0.0, 2.0, 1.0, 1.5) ASC,
                          f.session_id ASC"
            }
            (true, false) => {
                "SELECT f.session_id,
                        CAST(f.turn_index AS INTEGER),
                        f.role,
                        snippet(session_turns_fts, 3, '[', ']', ' ... ', 28),
                        t.tool_name,
                        t.file_paths_json,
                        -bm25(session_turns_fts, 0.0, 0.0, 0.0, 2.0, 1.0, 1.5),
                        COALESCE(t.created_at, s.started_at)
                 FROM session_turns_fts f
                 JOIN session_turns t
                   ON t.session_id = f.session_id
                  AND t.turn_index = CAST(f.turn_index AS INTEGER)
                 JOIN sessions s
                   ON s.session_id = t.session_id
                 WHERE session_turns_fts MATCH ?1
                   AND s.signal_class = 'work'
                   AND t.signal_class = 'work'
                 ORDER BY COALESCE(t.created_at, s.started_at) DESC,
                          bm25(session_turns_fts, 0.0, 0.0, 0.0, 2.0, 1.0, 1.5) ASC,
                          f.session_id ASC"
            }
            (false, true) => {
                "SELECT f.session_id,
                        CAST(f.turn_index AS INTEGER),
                        f.role,
                        snippet(session_turns_fts, 3, '[', ']', ' ... ', 28),
                        t.tool_name,
                        t.file_paths_json,
                        -bm25(session_turns_fts, 0.0, 0.0, 0.0, 2.0, 1.0, 1.5),
                        COALESCE(t.created_at, s.started_at)
                 FROM session_turns_fts f
                 JOIN session_turns t
                   ON t.session_id = f.session_id
                  AND t.turn_index = CAST(f.turn_index AS INTEGER)
                 JOIN sessions s
                   ON s.session_id = t.session_id
                 WHERE session_turns_fts MATCH ?1
                   AND s.signal_class = 'work'
                   AND t.signal_class = 'work'
                   AND s.session_id != ?2
                 ORDER BY bm25(session_turns_fts, 0.0, 0.0, 0.0, 2.0, 1.0, 1.5) ASC,
                          COALESCE(t.created_at, s.started_at) DESC,
                          f.session_id ASC,
                          CAST(f.turn_index AS INTEGER) ASC"
            }
            (false, false) => {
                "SELECT f.session_id,
                        CAST(f.turn_index AS INTEGER),
                        f.role,
                        snippet(session_turns_fts, 3, '[', ']', ' ... ', 28),
                        t.tool_name,
                        t.file_paths_json,
                        -bm25(session_turns_fts, 0.0, 0.0, 0.0, 2.0, 1.0, 1.5),
                        COALESCE(t.created_at, s.started_at)
                 FROM session_turns_fts f
                 JOIN session_turns t
                   ON t.session_id = f.session_id
                  AND t.turn_index = CAST(f.turn_index AS INTEGER)
                 JOIN sessions s
                   ON s.session_id = t.session_id
                 WHERE session_turns_fts MATCH ?1
                   AND s.signal_class = 'work'
                   AND t.signal_class = 'work'
                 ORDER BY bm25(session_turns_fts, 0.0, 0.0, 0.0, 2.0, 1.0, 1.5) ASC,
                          COALESCE(t.created_at, s.started_at) DESC,
                          f.session_id ASC,
                          CAST(f.turn_index AS INTEGER) ASC"
            }
        };
        let mut stmt = self.conn.prepare(sql)?;

        let mut rows = if let Some(ex) = excluded {
            stmt.query(params![match_expr, ex])?
        } else {
            stmt.query(params![match_expr])?
        };
        let mut seen_sessions: HashSet<String> = HashSet::new();
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            let sid: String = row.get(0)?;
            if !allowed_ids.contains(&sid) {
                continue;
            }
            if dedupe_by_session && !seen_sessions.insert(sid.clone()) {
                continue;
            }
            let turn_idx_i64: i64 = row.get(1)?;
            let role: String = row.get(2)?;
            let raw_snippet: String = row.get(3)?;
            let tool_name: Option<String> = row.get(4)?;
            let paths_json: String = row.get(5)?;
            let score: f64 = row.get(6)?;
            let ts_val: Option<String> = row.get(7)?;

            let raw_paths: Vec<String> = serde_json::from_str(&paths_json).unwrap_or_default();
            hits.push(SessionSearchHit {
                session_id: sid,
                turn_index: usize::try_from(turn_idx_i64).unwrap_or(0),
                role,
                snippet: redact_secrets(&raw_snippet),
                tool_name: tool_name.map(|t| redact_secrets(&t)),
                file_paths: raw_paths.into_iter().map(|p| redact_secrets(&p)).collect(),
                score,
                timestamp: ts_val,
            });
            if hits.len() >= cap {
                break;
            }
        }
        Ok(hits)
    }

    /// Episodic Session Envelope Retrieval: locates candidate sessions via middle-turn FTS5 BM25 evidence,
    /// deduplicates by `session_id`, projects each session's opening user scope (`#t0`) and closing settled
    /// outcome (`last user confirmation` + `last non-tool assistant synthesis`), and orders newest-first.
    pub fn search_session_envelopes(
        &self,
        ctx: &SessionQueryContext,
        raw_query: &str,
        max_sessions: usize,
    ) -> CoreResult<Vec<SessionEnvelope>> {
        let cap = max_sessions.max(1);
        let excluded_sid = if ctx.access_scope == AccessScope::SelfLineage {
            None
        } else {
            ctx.caller_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let best_by_session =
            self.search_sessions_filtered(ctx, raw_query, cap, false, excluded_sid, true)?;
        if best_by_session.is_empty() {
            return Ok(Vec::new());
        }

        let mut envelopes = Vec::with_capacity(best_by_session.len());
        for hit in best_by_session {
            let turns = self.read_session_turns(ctx, &hit.session_id, 0, 400)?;
            let latest_ts = turns
                .iter()
                .rev()
                .map(|t| t.created_at.trim())
                .find(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| hit.timestamp.clone());

            let opening_scope = turns
                .iter()
                .find(|t| t.role == "user" && !t.content.trim().is_empty())
                .map_or_else(
                    || "(no user prompt turn)".to_string(),
                    |t| collapse_and_clip(&t.content, 170),
                );

            let last_user_after_open = turns
                .iter()
                .rev()
                .find(|t| t.role == "user" && t.turn_index > 0 && !t.content.trim().is_empty());

            let last_assistant_prose = turns.iter().rev().find(|t| {
                t.role == "assistant"
                    && t.tool_name.as_deref().unwrap_or("").trim().is_empty()
                    && !t.content.trim().is_empty()
            });

            let closing_outcome = match (last_user_after_open, last_assistant_prose) {
                (Some(u), Some(a)) if u.turn_index > a.turn_index => format!(
                    "[user settled @ #t{}] {} (after assistant @ #t{}: {})",
                    u.turn_index,
                    collapse_and_clip(&u.content, 420),
                    a.turn_index,
                    collapse_and_clip(&a.content, 130)
                ),
                (Some(u), Some(a)) => format!(
                    "[assistant conclusion @ #t{}] {} (after user @ #t{}: {})",
                    a.turn_index,
                    collapse_tail_and_clip(&a.content, 320),
                    u.turn_index,
                    collapse_and_clip(&u.content, 110)
                ),
                (Some(u), None) => format!(
                    "[user settled @ #t{}] {}",
                    u.turn_index,
                    collapse_and_clip(&u.content, 420)
                ),
                (None, Some(a)) => format!(
                    "[assistant conclusion @ #t{}] {}",
                    a.turn_index,
                    collapse_tail_and_clip(&a.content, 320)
                ),
                (None, None) => collapse_and_clip(&hit.snippet, 220),
            };

            envelopes.push(SessionEnvelope {
                session_id: hit.session_id,
                timestamp: latest_ts,
                matched_turn_index: hit.turn_index,
                matched_score: hit.score,
                opening_scope,
                matched_evidence: collapse_and_clip(&hit.snippet, 135),
                closing_outcome,
            });
        }

        envelopes.sort_by(|a, b| {
            let ta = a.timestamp.as_deref().unwrap_or("");
            let tb = b.timestamp.as_deref().unwrap_or("");
            tb.cmp(ta).then_with(|| {
                b.matched_score
                    .partial_cmp(&a.matched_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });

        Ok(envelopes)
    }

    /// Bulk-ingests all `.jsonl` session transcripts under `dir` inside a single outer SQLite savepoint.
    pub fn ingest_corpus_jsonl_dir(
        &self,
        dir: &Path,
        project_id: &str,
        harness: &str,
    ) -> CoreResult<usize> {
        fn collect_jsonl_files(
            root: &Path,
            cur: &Path,
            out: &mut Vec<(String, std::path::PathBuf)>,
        ) {
            let Ok(entries) = fs_err::read_dir(cur) else {
                return;
            };
            for ent in entries.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    collect_jsonl_files(root, &p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    let rel = p
                        .strip_prefix(root)
                        .unwrap_or(&p)
                        .to_string_lossy()
                        .replace('\\', "/");
                    let stem = rel.strip_suffix(".jsonl").unwrap_or(&rel);
                    let sid = stem.replace('/', "--");
                    out.push((sid, p));
                }
            }
        }

        let mut files = Vec::new();
        collect_jsonl_files(dir, dir, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));

        let sp = crate::store::StoreSavepoint::new(&self.conn)?;
        let mut count = 0usize;
        for (sid, path) in files {
            let Ok(raw) = fs_err::read_to_string(&path) else {
                continue;
            };
            let turns = parse_transcript_jsonl(&raw);
            if turns.is_empty() {
                continue;
            }
            let meta = NewSession::work(sid, project_id, harness);
            self.ingest_session(meta, &turns)?;
            count += 1;
        }
        sp.commit()?;
        Ok(count)
    }

    /// Reads turns `[from_turn, to_turn]` (inclusive) for `session_id`, decompressing gzip CAS blobs and redacting on egress.
    pub fn read_session_turns(
        &self,
        ctx: &SessionQueryContext,
        session_id: &str,
        from_turn: usize,
        to_turn: usize,
    ) -> CoreResult<Vec<ArchivedTurn>> {
        let allowed_ids = self.visible_session_ids(ctx)?;
        if !allowed_ids.contains(session_id) {
            return Ok(Vec::new());
        }

        let low = i64::try_from(from_turn).unwrap_or(0);
        let high = i64::try_from(to_turn.max(from_turn)).unwrap_or(i64::MAX);

        let mut stmt = self.conn.prepare(
            "SELECT t.session_id, t.turn_index, t.role, t.inline_content,
                    t.blob_sha256, b.gzip_bytes, t.tool_name, t.file_paths_json, t.created_at
             FROM session_turns t
             JOIN sessions s ON s.session_id = t.session_id
             LEFT JOIN session_blobs b ON b.sha256 = t.blob_sha256
             WHERE t.session_id = ?1
               AND t.turn_index >= ?2
               AND t.turn_index <= ?3
               AND s.signal_class = 'work'
               AND t.signal_class = 'work'
             ORDER BY t.turn_index ASC",
        )?;

        let mut rows = stmt.query(params![session_id, low, high])?;
        let mut turns = Vec::new();
        while let Some(row) = rows.next()? {
            let sid: String = row.get(0)?;
            let idx_i64: i64 = row.get(1)?;
            let role: String = row.get(2)?;
            let inline: Option<String> = row.get(3)?;
            let blob_sha: Option<String> = row.get(4)?;
            let gzip_bytes: Option<Vec<u8>> = row.get(5)?;
            let tool_name: Option<String> = row.get(6)?;
            let paths_json: String = row.get(7)?;
            let created_at: String = row.get(8)?;

            let raw_content = if let Some(inline_str) = inline {
                inline_str
            } else if let Some(gz) = gzip_bytes {
                gzip_decompress(&gz)?
            } else {
                String::new()
            };

            let raw_paths: Vec<String> = serde_json::from_str(&paths_json).unwrap_or_default();
            turns.push(ArchivedTurn {
                session_id: sid,
                turn_index: usize::try_from(idx_i64).unwrap_or(0),
                role,
                content: redact_secrets(&raw_content),
                tool_name: tool_name.map(|t| redact_secrets(&t)),
                file_paths: raw_paths.into_iter().map(|p| redact_secrets(&p)).collect(),
                stored_in_cas: blob_sha.is_some(),
                blob_sha256: blob_sha,
                created_at,
            });
        }

        Ok(turns)
    }

    pub fn summary(&self, ctx: &SessionQueryContext) -> CoreResult<SessionArchiveSummary> {
        let sessions = self.list_sessions(ctx)?;
        let session_count = sessions.len();
        let turn_count = sessions.iter().map(|s| s.turn_count).sum();
        Ok(SessionArchiveSummary {
            session_count,
            turn_count,
            turn_excerpts: std::collections::BTreeMap::new(),
        })
    }

    /// Lists structured failure and resolution episodes across visible `signal_class = 'work'` sessions.
    pub fn list_episodes(
        &self,
        ctx: &SessionQueryContext,
        raw_query: Option<&str>,
        kind_filter: Option<&str>,
        unresolved_only: bool,
        limit: usize,
    ) -> CoreResult<Vec<SessionEpisode>> {
        self.list_episodes_since(ctx, raw_query, kind_filter, unresolved_only, None, limit)
    }

    /// Lists structured episodes optionally filtered chronologically by `created_at >= since_utc`.
    /// When `since_utc` is set, timestamps are parsed with `jiff::Timestamp` (supporting arbitrary
    /// RFC 3339 offsets and fractional precision without lexicographic drift), malformed rows are
    /// dropped, and eligible rows are sorted descending by `(parsed_ts, episode_id)` before `limit`
    /// so imported historical records cannot starve genuinely recent failures.
    pub fn list_episodes_since(
        &self,
        ctx: &SessionQueryContext,
        raw_query: Option<&str>,
        kind_filter: Option<&str>,
        unresolved_only: bool,
        since_utc: Option<&str>,
        limit: usize,
    ) -> CoreResult<Vec<SessionEpisode>> {
        let allowed_ids = self.visible_session_ids(ctx)?;
        if allowed_ids.is_empty() {
            return Ok(Vec::new());
        }
        let cap = if limit == 0 { 20 } else { limit };
        let tokens = raw_query.map_or_else(Vec::new, fts_sanitize_tokens);
        let kind_norm = kind_filter
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty());
        let since_ts = since_utc
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<jiff::Timestamp>().ok());

        let excluded_sid = if ctx.access_scope == AccessScope::SelfLineage {
            None
        } else {
            ctx.caller_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };

        let sql = if excluded_sid.is_some() {
            "SELECT e.episode_id, e.session_id, e.turn_index, e.kind, e.summary,
                    e.file_paths_json, e.resolved, e.created_at
             FROM session_episodes e
             JOIN sessions s ON s.session_id = e.session_id
             WHERE s.signal_class = 'work'
               AND s.session_id != ?1
               AND (?2 IS NULL OR e.kind = ?2)
               AND (?3 = 0 OR e.resolved = 0)
             ORDER BY e.episode_id DESC"
        } else {
            "SELECT e.episode_id, e.session_id, e.turn_index, e.kind, e.summary,
                    e.file_paths_json, e.resolved, e.created_at
             FROM session_episodes e
             JOIN sessions s ON s.session_id = e.session_id
             WHERE s.signal_class = 'work'
               AND (?1 IS NULL OR e.kind = ?1)
               AND (?2 = 0 OR e.resolved = 0)
             ORDER BY e.episode_id DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;

        let unresolved_flag = i32::from(unresolved_only);
        let mut rows = if let Some(ex) = excluded_sid {
            stmt.query(params![ex, kind_norm.as_deref(), unresolved_flag])?
        } else {
            stmt.query(params![kind_norm.as_deref(), unresolved_flag])?
        };
        let mut out = Vec::new();
        let mut dated_out: Vec<(jiff::Timestamp, i64, SessionEpisode)> = Vec::new();
        while let Some(row) = rows.next()? {
            let sid: String = row.get(1)?;
            if !allowed_ids.contains(&sid) {
                continue;
            }
            let created_at: String = row.get(7)?;
            let parsed_ts = if let Some(cutoff) = since_ts {
                let Ok(ep_ts) = created_at.parse::<jiff::Timestamp>() else {
                    continue;
                };
                if ep_ts < cutoff {
                    continue;
                }
                Some(ep_ts)
            } else {
                None
            };
            let kind: String = row.get(3)?;
            let resolved_int: i32 = row.get(6)?;
            let resolved = resolved_int != 0;
            let summary_raw: String = row.get(4)?;
            if is_echoed_episode_summary(&summary_raw) {
                continue;
            }
            let paths_json: String = row.get(5)?;
            let raw_paths: Vec<String> = serde_json::from_str(&paths_json).unwrap_or_default();
            let clean_paths = filter_episode_file_paths(&raw_paths);

            if !tokens.is_empty() {
                let hay = format!(
                    "{} {}",
                    summary_raw.to_ascii_lowercase(),
                    clean_paths.join(" ").to_ascii_lowercase()
                );
                if !tokens.iter().any(|tok| hay.contains(tok)) {
                    continue;
                }
            }

            let episode_id: i64 = row.get(0)?;
            let turn_i64: i64 = row.get(2)?;
            let ep = SessionEpisode {
                episode_id,
                session_id: sid,
                turn_index: usize::try_from(turn_i64).unwrap_or(0),
                kind,
                summary: redact_secrets(&summary_raw),
                file_paths: clean_paths
                    .into_iter()
                    .map(|p| redact_secrets(&p))
                    .collect(),
                resolved,
                created_at,
            };
            if let Some(ep_ts) = parsed_ts {
                dated_out.push((ep_ts, episode_id, ep));
            } else {
                out.push(ep);
                if out.len() >= cap {
                    break;
                }
            }
        }

        if since_ts.is_some() {
            dated_out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            dated_out.truncate(cap);
            return Ok(dated_out.into_iter().map(|(_, _, ep)| ep).collect());
        }

        Ok(out)
    }

    /// Parses `<sid>:<from>-<to>` (or `<sid>:<turn>`) and returns a compact 2-line redacted excerpt.
    pub fn excerpt_for_turn_range(
        &self,
        ctx: &SessionQueryContext,
        target_ref: &str,
    ) -> CoreResult<Option<String>> {
        let stripped = target_ref
            .strip_prefix("evidence:session_turn:")
            .or_else(|| target_ref.strip_prefix("session_turn:"))
            .unwrap_or(target_ref);
        let Some((sid, range_str)) = stripped.rsplit_once(':') else {
            return Ok(None);
        };
        let (from_idx, to_idx) = if let Some((a, b)) = range_str.split_once('-') {
            let Ok(f) = a.trim().parse::<usize>() else {
                return Ok(None);
            };
            let Ok(t) = b.trim().parse::<usize>() else {
                return Ok(None);
            };
            (f, t)
        } else {
            let Ok(single) = range_str.trim().parse::<usize>() else {
                return Ok(None);
            };
            (single, single)
        };

        let turns = self.read_session_turns(ctx, sid.trim(), from_idx, to_idx)?;
        if turns.is_empty() {
            return Ok(None);
        }

        let mut lines = Vec::new();
        for t in turns {
            for line in t.content.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let clipped: String = trimmed.chars().take(140).collect();
                    lines.push(format!(
                        "[turn {}:{}] {}",
                        t.turn_index,
                        t.role,
                        redact_secrets(&clipped)
                    ));
                    if lines.len() >= 2 {
                        break;
                    }
                }
            }
            if lines.len() >= 2 {
                break;
            }
        }

        if lines.is_empty() {
            Ok(None)
        } else {
            Ok(Some(lines.join("\n")))
        }
    }

    fn visible_session_ids(&self, ctx: &SessionQueryContext) -> CoreResult<HashSet<String>> {
        let mut visible = HashSet::new();
        match ctx.access_scope {
            AccessScope::None => return Ok(visible),
            AccessScope::SelfLineage => {
                let Some(caller_id) = ctx
                    .caller_session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(visible);
                };

                let caller_root: Option<String> = self
                    .conn
                    .query_row(
                        "SELECT lineage_root_id
                         FROM sessions
                         WHERE session_id = ?1 AND project_id = ?2 AND signal_class = 'work'",
                        params![caller_id, ctx.project_id],
                        |r| r.get(0),
                    )
                    .optional()?;

                let root_id = caller_root.unwrap_or_else(|| caller_id.to_string());
                let mut stmt = self.conn.prepare(
                    "SELECT session_id
                     FROM sessions
                     WHERE project_id = ?1
                       AND signal_class = 'work'
                       AND (lineage_root_id = ?2 OR session_id = ?3 OR parent_session_id = ?3)",
                )?;
                let rows = stmt.query_map(params![ctx.project_id, root_id, caller_id], |r| {
                    r.get::<String>(0)
                })?;
                for r in rows {
                    visible.insert(r?);
                }
            }
            AccessScope::SameProject => {
                let mut stmt = self.conn.prepare(
                    "SELECT session_id
                     FROM sessions
                     WHERE project_id = ?1 AND signal_class = 'work'",
                )?;
                let rows = stmt.query_map(params![ctx.project_id], |r| r.get::<String>(0))?;
                for r in rows {
                    visible.insert(r?);
                }
            }
            AccessScope::Org => {
                if let Some(org_id) = ctx
                    .org_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let mut stmt = self.conn.prepare(
                        "SELECT session_id
                         FROM sessions
                         WHERE signal_class = 'work'
                           AND (project_id = ?1 OR org_id = ?2)",
                    )?;
                    let rows =
                        stmt.query_map(params![ctx.project_id, org_id], |r| r.get::<String>(0))?;
                    for r in rows {
                        visible.insert(r?);
                    }
                } else {
                    let mut stmt = self.conn.prepare(
                        "SELECT session_id
                         FROM sessions
                         WHERE project_id = ?1 AND signal_class = 'work'",
                    )?;
                    let rows = stmt.query_map(params![ctx.project_id], |r| r.get::<String>(0))?;
                    for r in rows {
                        visible.insert(r?);
                    }
                }
            }
        }
        Ok(visible)
    }
}

fn row_to_session_meta(row: &DbRow) -> DbResult<SessionMetadata> {
    let count_i64: i64 = row.get(10)?;
    Ok(SessionMetadata {
        session_id: row.get(0)?,
        project_id: row.get(1)?,
        org_id: row.get(2)?,
        harness: row.get(3)?,
        parent_session_id: row.get(4)?,
        lineage_root_id: row.get(5)?,
        signal_class: row.get(6)?,
        title: row.get(7)?,
        started_at: row.get(8)?,
        updated_at: row.get(9)?,
        turn_count: usize::try_from(count_i64).unwrap_or(0),
    })
}

fn egress_redact_meta(mut meta: SessionMetadata) -> SessionMetadata {
    meta.title = meta.title.map(|t| redact_secrets(&t));
    meta
}

fn gzip_compress(bytes: &[u8]) -> CoreResult<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes)?;
    encoder.finish().map_err(CoreError::Io)
}

fn gzip_decompress(gz: &[u8]) -> CoreResult<String> {
    let mut decoder = GzDecoder::new(gz);
    let mut out = String::new();
    decoder.read_to_string(&mut out)?;
    Ok(out)
}

struct TranscriptDelta {
    parsed_turns: Vec<TurnInput>,
    bytes_read: u64,
    consumed_bytes: u64,
    new_byte_offset: u64,
    was_reset: bool,
}

fn canonical_transcript_key(path: &Path) -> String {
    fs_err::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn transcript_inode_fingerprint(meta: &std::fs::Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!("unix:{}:{}", meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        let created_ns = meta
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        format!("nonunix:{created_ns}")
    }
}

fn read_transcript_delta(
    path: &Path,
    file_len: u64,
    fingerprint: &str,
    prev_cursor: Option<&TranscriptTailCursor>,
) -> CoreResult<TranscriptDelta> {
    let mut file = fs_err::File::open(path)?;
    let (seek_offset, was_reset) = match prev_cursor {
        Some(cur) if cur.inode_fingerprint == fingerprint && file_len > cur.byte_offset => {
            if cur.byte_offset == 0 {
                (0u64, false)
            } else {
                // Verify the byte immediately preceding `cur.byte_offset` looks like a JSONL line boundary.
                file.seek(SeekFrom::Start(cur.byte_offset - 1))?;
                let mut boundary = [0u8; 1];
                if file.read_exact(&mut boundary).is_ok()
                    && matches!(boundary[0], b'\n' | b'\r' | b'}' | b']')
                {
                    (cur.byte_offset, false)
                } else {
                    (0u64, true)
                }
            }
        }
        Some(_) => (0u64, true),
        None => (0u64, false),
    };

    file.seek(SeekFrom::Start(seek_offset))?;
    let expected_cap = usize::try_from(file_len.saturating_sub(seek_offset))
        .unwrap_or(0)
        .min(64 * 1024 * 1024);
    let mut buf = Vec::with_capacity(expected_cap);
    file.read_to_end(&mut buf)?;
    let bytes_read = u64::try_from(buf.len()).unwrap_or(0);

    let mut parsed_turns = Vec::new();
    let mut consumed_bytes: u64 = 0;

    for raw_line in buf.split_inclusive(|&b| b == b'\n') {
        let ends_with_nl = raw_line.ends_with(b"\n");
        let Ok(line_str) = std::str::from_utf8(raw_line) else {
            if !ends_with_nl {
                // Mid-UTF-8 trailing write: hold offset here until the next flush completes the line.
                break;
            }
            consumed_bytes =
                consumed_bytes.saturating_add(u64::try_from(raw_line.len()).unwrap_or(0));
            continue;
        };
        let trimmed = line_str.trim();
        if trimmed.is_empty() {
            consumed_bytes =
                consumed_bytes.saturating_add(u64::try_from(raw_line.len()).unwrap_or(0));
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            parse_single_json_event_with_ts(&val, &mut parsed_turns);
            consumed_bytes =
                consumed_bytes.saturating_add(u64::try_from(raw_line.len()).unwrap_or(0));
        } else {
            if !ends_with_nl {
                // Partial JSON line without trailing newline: do not advance cursor past it.
                break;
            }
            consumed_bytes =
                consumed_bytes.saturating_add(u64::try_from(raw_line.len()).unwrap_or(0));
        }
    }

    Ok(TranscriptDelta {
        parsed_turns,
        bytes_read,
        consumed_bytes,
        new_byte_offset: seek_offset.saturating_add(consumed_bytes),
        was_reset,
    })
}

fn parse_single_json_event_with_ts(val: &Value, turns: &mut Vec<TurnInput>) {
    let before_len = turns.len();
    parse_single_json_event(val, turns);
    if turns.len() > before_len
        && let Some(ts) = val
            .get("ts")
            .or_else(|| val.get("timestamp"))
            .or_else(|| val.get("created_at"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        for added in &mut turns[before_len..] {
            if added.timestamp.is_none() {
                added.timestamp = Some(ts.to_string());
            }
        }
    }
}

/// Parses Claude Code, Codex, Grok, Antigravity, and Pi JSONL transcripts into normalized `TurnInput` turns.
pub fn parse_transcript_jsonl(raw: &str) -> Vec<TurnInput> {
    let mut turns = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        parse_single_json_event_with_ts(&val, &mut turns);
    }
    turns
}

fn parse_single_json_event(val: &Value, out: &mut Vec<TurnInput>) {
    let Some(obj) = val.as_object() else {
        return;
    };

    // 1. Codex wrapper: `{"type": "response_item" | "event_msg", "payload": {...}}`
    if let Some(payload) = obj.get("payload").and_then(Value::as_object) {
        let p_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
        match p_type {
            "message" => {
                let role = normalize_role(
                    payload
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("assistant"),
                );
                let mut texts = Vec::new();
                let mut paths = Vec::new();
                let mut tool: Option<String> = None;
                if let Some(content) = payload.get("content") {
                    extract_content_parts(content, &mut texts, &mut tool, &mut paths);
                }
                push_turn_if_meaningful(out, role, texts, tool, paths);
                return;
            }
            "function_call" => {
                let name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let mut paths = Vec::new();
                let mut texts = Vec::new();
                if let Some(args) = payload.get("arguments") {
                    extract_paths_from_args(args, &mut paths);
                    if let Some(s) = args.as_str() {
                        texts.push(s.to_string());
                    } else {
                        texts.push(args.to_string());
                    }
                }
                push_turn_if_meaningful(out, "assistant".to_string(), texts, name, paths);
                return;
            }
            "function_call_output" => {
                let output_str = payload
                    .get("output")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                push_turn_if_meaningful(
                    out,
                    "tool".to_string(),
                    vec![output_str],
                    name,
                    Vec::new(),
                );
                return;
            }
            "user_message" | "agent_message" => {
                let role = if p_type == "user_message" {
                    "user"
                } else {
                    "assistant"
                };
                if let Some(msg) = payload.get("message").and_then(Value::as_str) {
                    push_turn_if_meaningful(
                        out,
                        role.to_string(),
                        vec![msg.to_string()],
                        None,
                        Vec::new(),
                    );
                }
                return;
            }
            _ => {}
        }
    }

    // 2. Claude Code & Pi wrapper: `{"type": "...", "message": {...}}`
    if let Some(msg_val) = obj.get("message")
        && msg_val.is_object()
    {
        parse_message_object(msg_val, out);
        return;
    }

    // 3. Antigravity `parts` format: `{"role": "user"|"model"|"tool", "parts": [...]}`
    if let Some(parts) = obj.get("parts").and_then(Value::as_array) {
        let base_role = normalize_role(
            obj.get("role")
                .and_then(Value::as_str)
                .unwrap_or("assistant"),
        );
        let mut texts = Vec::new();
        let mut tool: Option<String> = None;
        let mut paths = Vec::new();

        for part in parts {
            let Some(pobj) = part.as_object() else {
                continue;
            };
            if let Some(t) = pobj.get("text").and_then(Value::as_str)
                && !t.trim().is_empty()
            {
                texts.push(t.to_string());
            }
            if let Some(fc) = pobj
                .get("functionCall")
                .or_else(|| pobj.get("function_call"))
                && let Some(fc_obj) = fc.as_object()
            {
                if let Some(n) = fc_obj.get("name").and_then(Value::as_str) {
                    tool = Some(n.to_string());
                }
                if let Some(args) = fc_obj.get("args").or_else(|| fc_obj.get("arguments")) {
                    extract_paths_from_args(args, &mut paths);
                    if texts.is_empty() {
                        texts.push(args.to_string());
                    }
                }
            }
            if let Some(fr) = pobj
                .get("functionResponse")
                .or_else(|| pobj.get("function_response"))
                && let Some(fr_obj) = fr.as_object()
            {
                if let Some(n) = fr_obj.get("name").and_then(Value::as_str) {
                    tool = Some(n.to_string());
                }
                if let Some(resp) = fr_obj.get("response") {
                    if let Some(s) = resp
                        .get("output")
                        .or_else(|| resp.get("content"))
                        .and_then(Value::as_str)
                    {
                        texts.push(s.to_string());
                    } else {
                        texts.push(resp.to_string());
                    }
                }
            }
        }

        push_turn_if_meaningful(out, base_role, texts, tool, paths);
        return;
    }

    // 4. Direct message object (Grok / OpenAI JSONL / generic harness turn): `{"role": "...", "content": ..., "tool_calls": ...}`
    if obj.contains_key("role") || obj.contains_key("content") || obj.contains_key("tool_calls") {
        parse_message_object(val, out);
    }
}

fn parse_message_object(msg_val: &Value, out: &mut Vec<TurnInput>) {
    let Some(mobj) = msg_val.as_object() else {
        return;
    };

    let raw_role = mobj
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("assistant");
    let role = normalize_role(raw_role);

    let mut texts = Vec::new();
    let mut tool: Option<String> = mobj
        .get("toolName")
        .or_else(|| mobj.get("tool_name"))
        .or_else(|| {
            if raw_role == "tool" || raw_role == "toolResult" {
                mobj.get("name")
            } else {
                None
            }
        })
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let mut paths = Vec::new();

    if let Some(content) = mobj.get("content") {
        extract_content_parts(content, &mut texts, &mut tool, &mut paths);
    }

    if let Some(ti) = mobj.get("tool_input").or_else(|| mobj.get("toolInput")) {
        if let Some(s) = ti.as_str() {
            if let Ok(parsed_ti) = serde_json::from_str::<Value>(s) {
                extract_paths_from_args(&parsed_ti, &mut paths);
            } else {
                extract_paths_from_args(ti, &mut paths);
            }
            if !s.trim().is_empty() {
                texts.push(format!("[tool_input] {s}"));
            }
        } else {
            extract_paths_from_args(ti, &mut paths);
            texts.push(format!("[tool_input] {ti}"));
        }
    }

    if let Some(tr) = mobj.get("tool_result").or_else(|| mobj.get("toolResult")) {
        if let Some(s) = tr.as_str() {
            if !s.trim().is_empty() {
                texts.push(s.to_string());
            }
        } else if !tr.is_null() {
            texts.push(tr.to_string());
        }
    }

    if let Some(tool_calls) = mobj.get("tool_calls").and_then(Value::as_array) {
        for tc in tool_calls {
            let fn_obj = tc
                .get("function")
                .and_then(Value::as_object)
                .or_else(|| tc.as_object());
            if let Some(f) = fn_obj {
                if tool.is_none() {
                    tool = f
                        .get("name")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                }
                if let Some(args) = f.get("arguments").or_else(|| f.get("input")) {
                    extract_paths_from_args(args, &mut paths);
                    if texts.is_empty() {
                        if let Some(s) = args.as_str() {
                            texts.push(s.to_string());
                        } else {
                            texts.push(args.to_string());
                        }
                    }
                }
            }
        }
    }

    if let Some(extra_paths) = mobj.get("file_paths").and_then(Value::as_array) {
        for p in extra_paths {
            if let Some(s) = p.as_str() {
                push_unique_path(&mut paths, s);
            }
        }
    }

    push_turn_if_meaningful(out, role, texts, tool, paths);
}

fn extract_content_parts(
    content: &Value,
    texts: &mut Vec<String>,
    tool: &mut Option<String>,
    paths: &mut Vec<String>,
) {
    match content {
        Value::String(s) => {
            if !s.trim().is_empty() {
                texts.push(s.clone());
            }
        }
        Value::Array(items) => {
            for item in items {
                let Some(obj) = item.as_object() else {
                    if let Some(s) = item.as_str()
                        && !s.trim().is_empty()
                    {
                        texts.push(s.to_string());
                    }
                    continue;
                };
                let part_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
                match part_type {
                    "tool_use" | "toolCall" | "tool_call" => {
                        if tool.is_none() {
                            *tool = obj
                                .get("name")
                                .and_then(Value::as_str)
                                .map(ToString::to_string);
                        }
                        if let Some(args) = obj
                            .get("input")
                            .or_else(|| obj.get("arguments"))
                            .or_else(|| obj.get("args"))
                        {
                            extract_paths_from_args(args, paths);
                            if texts.is_empty() {
                                texts.push(args.to_string());
                            }
                        }
                    }
                    "tool_result" | "toolResult" => {
                        if let Some(inner) = obj.get("content") {
                            extract_content_parts(inner, texts, tool, paths);
                        }
                    }
                    _ => {
                        if let Some(t) = obj.get("text").and_then(Value::as_str)
                            && !t.trim().is_empty()
                        {
                            texts.push(t.to_string());
                        }
                    }
                }
            }
        }
        Value::Object(_) => {
            extract_paths_from_args(content, paths);
            texts.push(content.to_string());
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn extract_paths_from_args(args: &Value, paths: &mut Vec<String>) {
    match args {
        Value::String(s) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                extract_paths_from_args(&parsed, paths);
            }
            for line in s.lines() {
                for prefix in ["*** Update File:", "*** Add File:", "*** Delete File:"] {
                    if let Some(rest) = line.trim().strip_prefix(prefix) {
                        push_unique_path(paths, rest.trim());
                    }
                }
            }
        }
        Value::Object(map) => {
            for key in [
                "file_path",
                "path",
                "Path",
                "target_file",
                "filename",
                "filePath",
                "file",
            ] {
                if let Some(p) = map.get(key).and_then(Value::as_str) {
                    push_unique_path(paths, p);
                }
            }
            if let Some(arr) = map
                .get("paths")
                .or_else(|| map.get("files"))
                .and_then(Value::as_array)
            {
                for item in arr {
                    if let Some(p) = item.as_str() {
                        push_unique_path(paths, p);
                    }
                }
            }
            if let Some(patch) = map
                .get("patch")
                .or_else(|| map.get("cmd"))
                .and_then(Value::as_str)
            {
                extract_paths_from_args(&Value::String(patch.to_string()), paths);
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_paths_from_args(item, paths);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn is_ephemeral_spill_path(path: &str) -> bool {
    let norm = path.trim().replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    if lower.contains("/as-pi-tool-spill/")
        || lower.starts_with("as-pi-tool-spill/")
        || lower.contains("/fc-pi-tool-spill/")
        || lower.starts_with("fc-pi-tool-spill/")
    {
        return true;
    }
    let file_name = lower.rsplit('/').next().unwrap_or("");
    let in_temp_dir = lower.contains("/var/folders/")
        || lower.starts_with("/tmp/")
        || lower.starts_with("/private/tmp/");
    let is_cas_txt = file_name.starts_with("cas-")
        && Path::new(file_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"));
    in_temp_dir && (is_cas_txt || lower.contains("tool-spill"))
}

fn filter_episode_file_paths(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter(|p| !is_ephemeral_spill_path(p))
        .cloned()
        .collect()
}

fn push_unique_path(paths: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if !trimmed.is_empty() && !paths.iter().any(|p| p == trimmed) {
        paths.push(trimmed.to_string());
    }
}

fn normalize_role(raw: &str) -> String {
    match raw.trim() {
        "model" | "agent" | "assistant" => "assistant".to_string(),
        "toolResult" | "tool_result" | "function" | "tool" => "tool".to_string(),
        "human" | "user" => "user".to_string(),
        "system" | "developer" => "system".to_string(),
        other => other.to_ascii_lowercase(),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn push_turn_if_meaningful(
    out: &mut Vec<TurnInput>,
    role: String,
    texts: Vec<String>,
    tool_name: Option<String>,
    file_paths: Vec<String>,
) {
    let joined = redact_secrets(&texts.join("\n"));
    if joined.trim().is_empty() && tool_name.is_none() && file_paths.is_empty() {
        return;
    }
    out.push(TurnInput {
        role,
        content: joined,
        tool_name: tool_name.map(|t| redact_secrets(&t)),
        file_paths: file_paths.into_iter().map(|p| redact_secrets(&p)).collect(),
        signal_class: "work".to_string(),
        timestamp: None,
    });
}

fn uplevel_signal_gate_active() -> bool {
    !std::env::var("FIRECLICK_EXP_UPLEVEL_SIGNAL_GATE").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

fn line_has_nonzero_exit_code(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    for needle in ["exited with code ", "exit code "] {
        if let Some(idx) = lower.find(needle) {
            let after = lower[idx + needle.len()..].trim_start();
            let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(code) = digits.parse::<i64>()
                && code != 0
            {
                return true;
            }
        }
    }
    false
}

fn is_echoed_episode_summary(summary: &str) -> bool {
    let trimmed = summary.trim_start();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((tool, _)) = rest.split_once("] ")
        && is_readonly_inspection_tool(Some(tool))
    {
        return true;
    }
    summary.contains("[fc_l2_episode]")
        || summary.contains("[fc_guardrail]")
        || summary.contains("[fc_anchor_drift]")
        || summary.contains("# Knowledge Brief")
        || summary.contains("## Post-Compaction Hot-Resume Capsule")
        || summary.contains("<SYSTEM_MESSAGE>")
}

fn is_readonly_inspection_tool(tool_name: Option<&str>) -> bool {
    let Some(raw) = tool_name.map(str::trim).filter(|t| !t.is_empty()) else {
        return false;
    };
    let low = raw.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "read"
            | "read_file"
            | "view_file"
            | "view_file_outline"
            | "view_code_item"
            | "grep"
            | "grep_search"
            | "rg"
            | "find"
            | "find_by_name"
            | "glob"
            | "ls"
            | "list_dir"
            | "list_files"
            | "fc_search"
            | "fc_status"
    )
}

fn classify_turn_episode(
    role: &str,
    tool_name: Option<&str>,
    content: &str,
    has_open_failure: bool,
) -> Option<(&'static str, String)> {
    let norm_role = role.trim().to_ascii_lowercase();
    if !matches!(norm_role.as_str(), "tool" | "assistant") {
        return None;
    }
    if norm_role == "tool" && is_readonly_inspection_tool(tool_name) {
        return None;
    }
    let trimmed = content.trim();
    let strict_gate = uplevel_signal_gate_active();
    if trimmed.is_empty()
        || trimmed.contains("<SYSTEM_MESSAGE>")
        || trimmed.contains("[fc_l2_episode]")
        || trimmed.contains("[fc_guardrail]")
        || trimmed.contains("[fc_anchor_drift]")
        || trimmed.contains("# Knowledge Brief")
        || trimmed.contains("## Post-Compaction Hot-Resume Capsule")
        || trimmed.contains("\"isError\":false")
        || trimmed.contains("\"isError\": false")
        || (strict_gate
            && (trimmed.contains("<ADDITIONAL_METADATA>")
                || trimmed.contains("<EPHEMERAL_MESSAGE>")
                || trimmed.contains("<CONTEXT_SUMMARY>")
                || trimmed.contains("<USER_SETTINGS_CHANGE>")
                || trimmed.contains("<BROWSER_HOST_FACTS>")
                || trimmed.contains("YOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS")))
    {
        return None;
    }

    let failure_markers = [
        "AssertionError",
        "TypeError:",
        "RangeError:",
        "SyntaxError:",
        "ReferenceError:",
        "ERR_",
        "panicked at",
        "not ok ",
        "FAIL ",
        "✖ ",
        "SQLITE_BUSY",
        "ECONNREFUSED",
        "deadlock",
        "corrupt",
        "Error:",
    ];
    let legacy_exit_markers = [
        "exited with code 1",
        "exited with code 2",
        "exit code 1",
        "exit code 2",
    ];

    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let lower = l.to_ascii_lowercase();
        if l.starts_with('✔')
            || l.starts_with('✓')
            || lower.contains("pass > fail")
            || lower.contains("0 failed")
            || lower.contains("fail 0")
            || lower.contains("fail: 0")
            || lower.contains("0 errors")
            || (strict_gate
                && (lower.contains("exited with code 0")
                    || lower.contains("exit code 0")
                    || lower.starts_with("you must take one of the following two actions")))
        {
            continue;
        }
        let exit_failed = if strict_gate {
            line_has_nonzero_exit_code(l)
        } else {
            legacy_exit_markers.iter().any(|m| l.contains(m))
        };
        if exit_failed
            || failure_markers.iter().any(|m| {
                if *m == "Error:" {
                    // Match standalone `Error:` and PascalCase/camelCase `*Error:` diagnostics
                    // (`ValueError:`, `KeyError:`, `FileNotFoundError:`, `OSError:`, `SqlxError:`)
                    // while excluding Rust namespace paths (`CliError::Usage(`, `std::io::Error::`).
                    l.match_indices("Error:").any(|(idx, _)| {
                        let after = &l[idx + "Error:".len()..];
                        !after.starts_with(':')
                            && (after.is_empty() || after.starts_with(char::is_whitespace))
                    })
                } else {
                    l.contains(m)
                }
            })
        {
            let prefix = tool_name
                .filter(|t| !t.trim().is_empty())
                .map_or_else(String::new, |t| format!("[{t}] "));
            let summary: String = format!("{prefix}{l}").chars().take(200).collect();
            return Some(("failure", summary));
        }
    }

    if has_open_failure {
        let resolution_markers: &[&str] = if strict_gate {
            &[
                "all tests pass",
                "# fail 0",
                "ℹ fail 0",
                "0 failed",
                "root cause:",
                "fixed by ",
                "resolved by ",
                "PASS ",
                "test result: ok",
                "tests passed",
                "build succeeded",
                "exited with code 0",
                "exit code 0",
            ]
        } else {
            &[
                "all tests pass",
                "# fail 0",
                "ℹ fail 0",
                "0 failed",
                "root cause:",
                "fixed by ",
                "resolved by ",
                "PASS ",
            ]
        };
        for line in trimmed.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            let lower = l.to_ascii_lowercase();
            if resolution_markers
                .iter()
                .any(|m| l.contains(m) || lower.contains(&m.to_ascii_lowercase()))
            {
                let prefix = tool_name
                    .filter(|t| !t.trim().is_empty())
                    .map_or_else(String::new, |t| format!("[{t}] "));
                let summary: String = format!("{prefix}{l}").chars().take(200).collect();
                return Some(("resolution", summary));
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingest_corpus_jsonl_dir_nests_savepoints_and_preserves_timestamps() -> CoreResult<()> {
        let tmp = tempfile::TempDir::new()?;
        let db_path = tmp.path().join("sessions.db");
        let archive = SessionArchive::open(&db_path)?;

        let corpus_dir = tmp.path().join("corpus");
        let sub_dir = corpus_dir.join("sessions").join("lease");
        std::fs::create_dir_all(&sub_dir)?;
        std::fs::write(
            sub_dir.join("01-old.jsonl"),
            "{\"role\":\"user\",\"content\":\"Set lease timeout to 90s\",\"ts\":\"2026-01-10T10:00:00Z\"}\n",
        )?;
        std::fs::write(
            sub_dir.join("02-new.jsonl"),
            "{\"role\":\"assistant\",\"content\":\"\",\"tool\":\"Edit\",\"tool_input\":{\"new_string\":\"LEASE_TIMEOUT = 20\"},\"ts\":\"2026-03-04T15:30:00Z\"}\n",
        )?;

        let count = archive.ingest_corpus_jsonl_dir(&corpus_dir, "proj-test", "corpus")?;
        assert_eq!(count, 2);

        let ctx = SessionQueryContext::same_project("proj-test");
        let hits = archive.search_sessions_with_order(&ctx, "lease", 10, true)?;
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].timestamp.as_deref(), Some("2026-03-04T15:30:00Z"));
        assert_eq!(hits[1].timestamp.as_deref(), Some("2026-01-10T10:00:00Z"));

        // Verify Episodic Session Envelope Retrieval captures user override after assistant proposal.
        std::fs::write(
            sub_dir.join("03-settled.jsonl"),
            concat!(
                "{\"role\":\"user\",\"content\":\"Third stall on queue alpha, decide final lease interval.\",\"ts\":\"2026-07-21T09:00:00Z\"}\n",
                "{\"role\":\"assistant\",\"content\":\"\",\"tool_name\":\"Read\",\"tool_input\":{\"file_path\":\"worker.py\"},\"tool_result\":\"def drain(queue): pass\",\"ts\":\"2026-07-21T09:03:00Z\"}\n",
                "{\"role\":\"assistant\",\"content\":\"I recommend 30 seconds based on p99.\",\"ts\":\"2026-07-21T09:07:00Z\"}\n",
                "{\"role\":\"user\",\"content\":\"ok: settled. Renew every 20 seconds while drain runs.\",\"ts\":\"2026-07-21T09:08:40Z\"}\n"
            ),
        )?;
        let _ = archive.ingest_corpus_jsonl_dir(&corpus_dir, "proj-test", "corpus")?;
        let envs = archive.search_session_envelopes(&ctx, "worker drain lease", 5)?;
        assert!(!envs.is_empty());
        assert_eq!(envs[0].session_id, "sessions--lease--03-settled");
        assert!(envs[0].opening_scope.contains("Third stall on queue alpha"));
        assert!(envs[0].closing_outcome.contains("Renew every 20 seconds"));
        Ok(())
    }

    #[test]
    fn incremental_tail_cursor_seeks_o1_handles_partial_lines_truncation_and_inode_swap()
    -> CoreResult<()> {
        let tmp = tempfile::TempDir::new()?;
        let db_path = tmp.path().join("sessions.db");
        let archive = SessionArchive::open(&db_path)?;
        let transcript = tmp.path().join("session-o1.jsonl");

        // 1. Seed 100 initial turns (~20 KB+) and ingest once.
        let mut initial = String::new();
        for i in 0..100usize {
            let role = if i.is_multiple_of(2) {
                "user"
            } else {
                "assistant"
            };
            initial.push_str(&format!(
                "{{\"role\":\"{role}\",\"content\":\"Turn {i} payload padding to verify byte-offset seeking stays O(1) across long sessions\",\"ts\":\"2026-12-19T10:{:02}:{:02}Z\"}}\n",
                i / 60,
                i % 60
            ));
        }
        std::fs::write(&transcript, &initial)?;

        let r1 = archive.ingest_transcript_incremental(
            NewSession::work("sess-o1", "proj-o1", "claude-code"),
            &transcript,
        )?;
        assert_eq!(r1.ingested_turns.len(), 100);
        assert_eq!(r1.bytes_read, initial.len() as u64);
        assert_eq!(r1.cursor.byte_offset, initial.len() as u64);
        assert_eq!(r1.cursor.turn_seq, 100);
        assert!(!r1.was_reset);

        // 2. Unchanged file fast-path reads 0 bytes and ingests 0 turns.
        let r_noop = archive.ingest_transcript_incremental(
            NewSession::work("sess-o1", "proj-o1", "claude-code"),
            &transcript,
        )?;
        assert_eq!(r_noop.bytes_read, 0);
        assert!(r_noop.ingested_turns.is_empty());

        // 3. Append 1 new complete line -> bytes_read MUST equal only that new line (true O(1) seek).
        let line_101 = "{\"role\":\"user\",\"content\":\"Turn 100 incremental delta\",\"ts\":\"2026-12-19T10:02:00Z\"}\n";
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&transcript)?;
            f.write_all(line_101.as_bytes())?;
        }
        let r2 = archive.ingest_transcript_incremental(
            NewSession::work("sess-o1", "proj-o1", "claude-code"),
            &transcript,
        )?;
        assert_eq!(r2.ingested_turns.len(), 1);
        assert_eq!(r2.from_turn, 100);
        assert_eq!(r2.to_turn, 100);
        assert_eq!(r2.bytes_read, line_101.len() as u64);
        assert!(!r2.was_reset);
        assert_eq!(archive.session_turn_count("sess-o1")?, 101);

        // 4. Partial trailing JSON write (no newline, incomplete JSON) must NOT advance cursor or drop turn.
        let offset_before_partial = r2.cursor.byte_offset;
        let partial_head = "{\"role\":\"assistant\",\"content\":\"Turn 101 ";
        let partial_tail = "completed cleanly\"}\n";
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&transcript)?;
            f.write_all(partial_head.as_bytes())?;
        }
        let r_partial = archive.ingest_transcript_incremental(
            NewSession::work("sess-o1", "proj-o1", "claude-code"),
            &transcript,
        )?;
        assert!(r_partial.ingested_turns.is_empty());
        assert_eq!(r_partial.cursor.byte_offset, offset_before_partial);

        // Completing the line picks up Turn 101 on the next Stop without loss or duplication.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&transcript)?;
            f.write_all(partial_tail.as_bytes())?;
        }
        let r_completed = archive.ingest_transcript_incremental(
            NewSession::work("sess-o1", "proj-o1", "claude-code"),
            &transcript,
        )?;
        assert_eq!(r_completed.ingested_turns.len(), 1);
        assert_eq!(
            r_completed.ingested_turns[0].content,
            "Turn 101 completed cleanly"
        );
        assert_eq!(archive.session_turn_count("sess-o1")?, 102);

        // 5. Inode replacement (atomic write-temp + rename) resets cleanly and deduplicates prior turns.
        let replaced_tmp = tmp.path().join("session-o1.jsonl.new");
        let mut full_replaced = std::fs::read_to_string(&transcript)?;
        let line_103 = "{\"role\":\"user\",\"content\":\"Turn 102 after inode swap\"}\n";
        full_replaced.push_str(line_103);
        std::fs::write(&replaced_tmp, &full_replaced)?;
        std::fs::rename(&replaced_tmp, &transcript)?;

        let r_swap = archive.ingest_transcript_incremental(
            NewSession::work("sess-o1", "proj-o1", "claude-code"),
            &transcript,
        )?;
        assert!(r_swap.was_reset);
        assert_eq!(r_swap.ingested_turns.len(), 1);
        assert_eq!(
            r_swap.ingested_turns[0].content,
            "Turn 102 after inode swap"
        );
        assert_eq!(archive.session_turn_count("sess-o1")?, 103);

        // 6. Truncation shorter than cursor resets cleanly with zero duplicate turns.
        std::fs::write(
            &transcript,
            "{\"role\":\"user\",\"content\":\"Truncated shorter transcript\"}\n",
        )?;
        let r_trunc = archive.ingest_transcript_incremental(
            NewSession::work("sess-o1", "proj-o1", "claude-code"),
            &transcript,
        )?;
        assert!(r_trunc.was_reset);
        assert!(r_trunc.ingested_turns.is_empty());
        assert_eq!(archive.session_turn_count("sess-o1")?, 103);

        Ok(())
    }

    #[test]
    fn idempotent_delivery_and_transactional_hook_rollback_preserve_order_and_redaction()
    -> CoreResult<()> {
        let tmp = tempfile::TempDir::new()?;
        let archive = SessionArchive::open(&tmp.path().join("sessions.db"))?;
        let transcript = tmp.path().join("secret-session.jsonl");
        let secret = concat!("sk", "-proj-TestCanarySecretTokenValue1234567890ABCD");
        std::fs::write(
            &transcript,
            format!("{{\"role\":\"user\",\"content\":\"Rotate key {secret} now\"}}\n"),
        )?;

        // If `before_commit` fails (e.g. outbox disk write fails), cursor MUST roll back!
        let err = archive.ingest_transcript_incremental_with_hook(
            NewSession::work("sess-tx", "proj-tx", "claude-code"),
            &transcript,
            |_, _, _| {
                Err(CoreError::InvalidArgument(
                    "simulated outbox failure".into(),
                ))
            },
        );
        assert!(err.is_err());
        assert_eq!(archive.session_turn_count("sess-tx")?, 0);
        assert!(archive.get_tail_cursor("sess-tx", &transcript)?.is_none());

        // Succeeding retry ingests the exact same turn and returns redacted content!
        let ok = archive.ingest_transcript_incremental_with_hook(
            NewSession::work("sess-tx", "proj-tx", "claude-code"),
            &transcript,
            |_from, _to, turns| {
                assert!(
                    !turns[0].content.contains(secret),
                    "before_commit must receive redacted turns"
                );
                Ok(())
            },
        )?;
        assert_eq!(ok.ingested_turns.len(), 1);
        assert!(!ok.ingested_turns[0].content.contains(secret));
        assert_eq!(archive.session_turn_count("sess-tx")?, 1);

        // Idempotent remote receiver replay: same delivery_id or overlapping from_turn produces zero duplicates!
        let turns_0_1 = vec![
            TurnInput::new("user", "Segment 1 turn 0"),
            TurnInput::new("assistant", "Segment 1 turn 1"),
        ];
        let m1 = archive.ingest_session_idempotent(
            NewSession::work("sess-idem", "proj-idem", "claude-code"),
            &turns_0_1,
            Some("delivery-seg-1"),
            Some(0),
        )?;
        assert_eq!(m1.turn_count, 2);

        // Exact replay of delivery-seg-1
        let m1_dup = archive.ingest_session_idempotent(
            NewSession::work("sess-idem", "proj-idem", "claude-code"),
            &turns_0_1,
            Some("delivery-seg-1"),
            Some(0),
        )?;
        assert_eq!(m1_dup.turn_count, 2);

        // Different delivery_id overlapping same from_turn=0..2 + adding turn 2
        let turns_overlap = vec![
            TurnInput::new("user", "Segment 1 turn 0"),
            TurnInput::new("assistant", "Segment 1 turn 1"),
            TurnInput::new("user", "Segment 2 turn 2"),
        ];
        let m2 = archive.ingest_session_idempotent(
            NewSession::work("sess-idem", "proj-idem", "claude-code"),
            &turns_overlap,
            Some("delivery-seg-2"),
            Some(0),
        )?;
        assert_eq!(m2.turn_count, 3);
        let all = archive.read_session_turns(
            &SessionQueryContext::same_project("proj-idem"),
            "sess-idem",
            0,
            10,
        )?;
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].content, "Segment 1 turn 0");
        assert_eq!(all[1].content, "Segment 1 turn 1");
        assert_eq!(all[2].content, "Segment 2 turn 2");

        // Verify FTS has no duplicate rows for turn_index=0.
        let fts_count: i64 = archive.conn.query_row(
            "SELECT COUNT(*) FROM session_turns_fts WHERE session_id = 'sess-idem'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(fts_count, 3);

        // R3-M4: Conflicting delivery_id OR conflicting turn content at same turn_index MUST fail and roll back!
        let conflicting_same_did = archive.ingest_session_idempotent(
            NewSession::work("sess-idem", "proj-idem", "claude-code"),
            &[TurnInput::new("user", "DIVERGENT PAYLOAD")],
            Some("delivery-seg-1"),
            Some(0),
        );
        assert!(
            conflicting_same_did.is_err(),
            "R3-M4: conflicting payload for existing delivery_id must fail"
        );
        let conflicting_new_did = archive.ingest_session_idempotent(
            NewSession::work("sess-idem", "proj-idem", "claude-code"),
            &[TurnInput::new("user", "DIVERGENT TURN 0")],
            Some("delivery-conflict-range"),
            Some(0),
        );
        assert!(
            conflicting_new_did.is_err(),
            "R3-M4: conflicting turn content at existing turn_index must fail"
        );
        // Verify the rejected delivery_id was rolled back and NOT recorded in session_deliveries!
        let conflict_recorded: i64 = archive.conn.query_row(
            "SELECT COUNT(*) FROM session_deliveries WHERE delivery_id = 'delivery-conflict-range'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(conflict_recorded, 0);

        // R3-H7: Secret canary in timestamp, role, signal_class, content, tool_name, file_paths is completely scrubbed!
        let dirty_turn = TurnInput {
            role: format!("user-{secret}"),
            content: format!("token {secret}"),
            tool_name: Some(format!("bash {secret}")),
            file_paths: vec![format!("path/{secret}.txt")],
            signal_class: format!("work-{secret}"),
            timestamp: Some(format!("2026-01-01T00:00:00Z-{secret}")),
        };
        let cleaned = redact_turn_input(&dirty_turn);
        let cleaned_json = serde_json::to_string(&cleaned)?;
        assert!(
            !cleaned_json.contains(secret),
            "R3-H7: redact_turn_input must scrub secrets from all fields: {cleaned_json}"
        );
        assert_eq!(cleaned.role, "unknown");
        assert_eq!(cleaned.signal_class, "work");
        assert!(cleaned.timestamp.is_none());

        // R3-H10 + R3-M2 + R3-M3 + R4-H6: Atomic SQLite outbox commits with cursor, partitions by
        // workspace_root, enforces exclusive owner-bound claims, and drains >100 jobs in FIFO order!
        for i in 0..105usize {
            archive.enqueue_remote_outbox(
                "/tmp/ws-bulk",
                "http://127.0.0.1:8787",
                "sess-bulk",
                "claude-code",
                Some("Bulk"),
                i,
                i,
                &[TurnInput::new("user", format!("Bulk turn {i}"))],
                None,
            )?;
        }
        assert_eq!(
            archive.count_remote_outbox_by_status_for_workspace("/tmp/ws-bulk", "pending")?,
            105
        );
        let first_claim = archive.claim_next_remote_outbox_job("/tmp/ws-bulk", "worker-1", 60)?;
        let first_row = match first_claim {
            RemoteOutboxClaim::Job(r) => *r,
            other @ (RemoteOutboxClaim::Busy | RemoteOutboxClaim::Empty) => {
                panic!("expected first job claim, got {other:?}")
            }
        };
        assert_eq!(first_row.from_turn, 0);
        // Second concurrent worker sees Busy while lease is unexpired!
        assert_eq!(
            archive.claim_next_remote_outbox_job("/tmp/ws-bulk", "worker-2", 60)?,
            RemoteOutboxClaim::Busy
        );
        // Wrong owner cannot delete or release worker-1's row!
        assert!(!archive.complete_remote_outbox_job(first_row.seq, "worker-2")?);
        assert!(archive.complete_remote_outbox_job(first_row.seq, "worker-1")?);
        // Drain remaining 104 rows cleanly in strict FIFO order (no 100-job ceiling!).
        let mut drained = 1usize;
        while let RemoteOutboxClaim::Job(row) =
            archive.claim_next_remote_outbox_job("/tmp/ws-bulk", "worker-1", 60)?
        {
            assert_eq!(row.from_turn, drained);
            assert!(archive.complete_remote_outbox_job(row.seq, "worker-1")?);
            drained += 1;
        }
        assert_eq!(drained, 105);
        assert_eq!(archive.count_remote_outbox_by_status("pending")?, 0);
        Ok(())
    }

    #[test]
    fn sessions_round5_deterministic_barrier_concurrency_canonical_replay_redaction_and_lease_safe_quarantine()
    -> CoreResult<()> {
        let tmp = tempfile::TempDir::new()?;
        let db_path = tmp.path().join("sessions.db");
        let transcript_path = tmp.path().join("session.jsonl");
        let ws_key = canonical_workspace_key(tmp.path());

        // 1. Round 5 Gate #5 (High 5): Deterministic barrier concurrency test!
        //    Seed session with 10 turns (0..=9), append 2 new turns (10..=11), then run TWO
        //    concurrent OS threads synchronized with a `Barrier::new(2)` right between snapshot
        //    read and `BEGIN IMMEDIATE` acquisition!
        let mut initial_lines = String::new();
        for i in 0..10usize {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            initial_lines.push_str(&format!(
                "{{\"role\":\"{role}\",\"content\":\"Seed turn {i}\"}}\n"
            ));
        }
        fs_err::write(&transcript_path, &initial_lines)?;

        let seed_archive = SessionArchive::open(&db_path)?;
        let seed_meta = NewSession::work("sess-barrier-1", "proj-1", "claude-code");
        let seed_res =
            seed_archive.ingest_transcript_incremental(seed_meta.clone(), &transcript_path)?;
        assert_eq!(seed_res.ingested_turns.len(), 10);
        assert_eq!(seed_archive.session_turn_count("sess-barrier-1")?, 10);

        // Append turns 10 and 11.
        {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&transcript_path)?;
            writeln!(
                f,
                "{{\"role\":\"user\",\"content\":\"Turn 10 concurrent delta\"}}"
            )?;
            writeln!(
                f,
                "{{\"role\":\"assistant\",\"content\":\"Turn 11 concurrent delta\"}}"
            )?;
        }
        let expected_len = fs_err::metadata(&transcript_path)?.len();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let db_p = db_path.clone();
            let tp = transcript_path.clone();
            let ws = ws_key.clone();
            let b = std::sync::Arc::clone(&barrier);
            let m = seed_meta.clone();
            handles.push(std::thread::spawn(move || -> CoreResult<usize> {
                let arc = SessionArchive::open(&db_p)?;
                let res = arc.ingest_transcript_incremental_with_remote_outbox_barrier(
                    m,
                    &tp,
                    &ws,
                    "https://space.example.test",
                    None,
                    move || {
                        b.wait();
                    },
                )?;
                Ok(res.ingested_turns.len())
            }));
        }

        let mut counts = Vec::new();
        for h in handles {
            let n = h
                .join()
                .map_err(|_| CoreError::InvalidArgument("worker thread panicked".into()))??;
            counts.push(n);
        }
        counts.sort_unstable();
        assert_eq!(
            counts,
            vec![0, 2],
            "R4-H5: under deterministic barrier race, exactly one Stop commits the 2 new turns and the other retries to a 0-turn no-op"
        );
        assert_eq!(
            seed_archive.session_turn_count("sess-barrier-1")?,
            12,
            "R4-H5: local archive must contain exactly 12 turns with zero duplicates"
        );
        let outbox_rows =
            seed_archive.list_remote_outbox_for_workspace(&ws_key, Some("pending"))?;
        assert_eq!(
            outbox_rows.len(),
            1,
            "R4-H5: remote_l2_outbox must contain exactly 1 matching delivery row"
        );
        assert_eq!(outbox_rows[0].from_turn, 10);
        assert_eq!(outbox_rows[0].to_turn, 11);
        let cursor = seed_archive
            .get_tail_cursor("sess-barrier-1", &transcript_path)?
            .ok_or_else(|| CoreError::InvalidArgument("missing cursor".into()))?;
        assert_eq!(cursor.turn_seq, 12);
        assert_eq!(cursor.byte_offset, expected_len);

        // 2. R4-M1: Non-date numeric canary in timestamp MUST be rejected (None), while valid
        //    ISO-8601 / RFC 3339 timestamps serialize canonically.
        let mut numeric_canary_turn = TurnInput::new("user", "hi");
        numeric_canary_turn.timestamp = Some("4111-1111-1111-1111".to_string());
        assert!(
            redact_turn_input(&numeric_canary_turn).timestamp.is_none(),
            "R4-M1: non-date numeric canary must never pass timestamp sanitization"
        );
        let mut valid_ts_turn = TurnInput::new("user", "hi");
        valid_ts_turn.timestamp = Some("2026-12-28T12:00:00Z".to_string());
        assert_eq!(
            redact_turn_input(&valid_ts_turn).timestamp.as_deref(),
            Some("2026-12-28T12:00:00Z")
        );

        // 3. R4-M3: Canonical delivery replay equality rejects differing harness/title, empty stored
        //    digest, AND differing turn metadata (`tool_name`, `file_paths`, `signal_class`, `timestamp`)!
        let mut meta_a = NewSession::work("sess-replay-m3", "proj-1", "claude-code");
        meta_a.title = Some("Original Title".to_string());
        let turn_a = TurnInput {
            role: "tool".to_string(),
            content: "ran check".to_string(),
            tool_name: Some("bash".to_string()),
            file_paths: vec!["src/a.rs".to_string()],
            signal_class: "work".to_string(),
            timestamp: Some("2026-12-28T10:00:00Z".to_string()),
        };
        let _ = seed_archive.ingest_session_idempotent(
            meta_a.clone(),
            std::slice::from_ref(&turn_a),
            Some("deliv-m3-1"),
            Some(0),
        )?;
        // Identical replay succeeds cleanly.
        let _ = seed_archive.ingest_session_idempotent(
            meta_a.clone(),
            std::slice::from_ref(&turn_a),
            Some("deliv-m3-1"),
            Some(0),
        )?;
        // Same delivery_id + turns but different title -> REJECTED!
        let mut meta_diff_title = meta_a.clone();
        meta_diff_title.title = Some("Tampered Title".to_string());
        assert!(
            seed_archive
                .ingest_session_idempotent(
                    meta_diff_title,
                    std::slice::from_ref(&turn_a),
                    Some("deliv-m3-1"),
                    Some(0),
                )
                .is_err(),
            "R4-M3: replay with changed title must be rejected"
        );
        // Same delivery_id + turns but different harness -> REJECTED!
        let mut meta_diff_harness = meta_a.clone();
        meta_diff_harness.harness = "codex".to_string();
        assert!(
            seed_archive
                .ingest_session_idempotent(
                    meta_diff_harness,
                    std::slice::from_ref(&turn_a),
                    Some("deliv-m3-1"),
                    Some(0),
                )
                .is_err(),
            "R4-M3: replay with changed harness must be rejected"
        );
        // New delivery_id targeting occupied index 0 with identical text but changed tool_name -> REJECTED!
        let mut turn_diff_tool = turn_a.clone();
        turn_diff_tool.tool_name = Some("write_file".to_string());
        assert!(
            seed_archive
                .ingest_session_idempotent(
                    meta_a.clone(),
                    std::slice::from_ref(&turn_diff_tool),
                    Some("deliv-m3-2"),
                    Some(0),
                )
                .is_err(),
            "R4-M3: occupied index with divergent tool_name must be rejected"
        );
        // Legacy empty `payload_sha256` row in `session_deliveries` must NEVER bypass verification!
        seed_archive.conn.execute(
            "INSERT INTO session_deliveries (delivery_id, session_id, payload_sha256, applied_at)
             VALUES ('deliv-empty-sha', 'sess-replay-m3', '', '2026-12-28T10:00:00Z')",
            [],
        )?;
        assert!(
            seed_archive
                .ingest_session_idempotent(
                    meta_a,
                    std::slice::from_ref(&turn_a),
                    Some("deliv-empty-sha"),
                    Some(0),
                )
                .is_err(),
            "R4-M3: empty stored payload_sha256 must not bypass replay check"
        );

        // 4. R4-M7: Bulk quarantine MUST NOT steal an actively leased outbox job!
        let ws_lease = "/tmp/ws-lease-m7";
        let _ = seed_archive.enqueue_remote_outbox(
            ws_lease,
            "https://x.example.test",
            "sess-lease",
            "claude-code",
            None,
            0,
            0,
            &[TurnInput::new("user", "leased job")],
            None,
        )?;
        let _ = seed_archive.enqueue_remote_outbox(
            ws_lease,
            "https://x.example.test",
            "sess-lease",
            "claude-code",
            None,
            1,
            1,
            &[TurnInput::new("user", "unclaimed job")],
            None,
        )?;
        let claimed =
            match seed_archive.claim_next_remote_outbox_job(ws_lease, "live-worker", 60)? {
                RemoteOutboxClaim::Job(r) => *r,
                other @ (RemoteOutboxClaim::Busy | RemoteOutboxClaim::Empty) => {
                    panic!("expected Job claim, got {other:?}")
                }
            };
        let q_cnt = seed_archive.quarantine_all_pending_remote_outbox(ws_lease, "unmounted")?;
        assert_eq!(
            q_cnt, 1,
            "R4-M7: bulk quarantine must quarantine only unclaimed/expired rows, leaving active lease intact"
        );
        assert!(
            seed_archive.complete_remote_outbox_job(claimed.seq, "live-worker")?,
            "R4-M7: live worker must retain ownership and complete its leased delivery cleanly"
        );

        // 5. R5-M11 (Counterexample #11): Lossless outbox partition keys preserve significant
        //    trailing whitespace and distinguish non-UTF-8 Unix paths!
        let ws_plain = tmp.path().join("wt-space");
        let ws_trailing_space = tmp.path().join("wt-space ");
        fs_err::create_dir_all(&ws_plain)?;
        fs_err::create_dir_all(&ws_trailing_space)?;
        let key_plain = canonical_workspace_key(&ws_plain);
        let key_trailing = canonical_workspace_key(&ws_trailing_space);
        assert_ne!(
            key_plain, key_trailing,
            "R5-M11: distinct worktree directories differing only by trailing whitespace must have distinct partition keys"
        );
        let _ = seed_archive.enqueue_remote_outbox(
            &key_plain,
            "https://x.example.test",
            "sess-plain",
            "claude-code",
            None,
            0,
            0,
            &[TurnInput::new("user", "plain")],
            None,
        )?;
        let _ = seed_archive.enqueue_remote_outbox(
            &key_trailing,
            "https://y.example.test",
            "sess-trailing",
            "claude-code",
            None,
            0,
            0,
            &[TurnInput::new("user", "trailing")],
            None,
        )?;
        // Quarantining `key_plain` MUST NOT touch `key_trailing`!
        assert_eq!(
            seed_archive.quarantine_all_pending_remote_outbox(&key_plain, "unmounted plain")?,
            1
        );
        assert_eq!(
            seed_archive.count_remote_outbox_by_status_for_workspace(&key_trailing, "pending")?,
            1,
            "R5-M11: trailing-whitespace partition must stay isolated from plain partition"
        );
        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt as _;
            let p_fe = Path::new(OsStr::from_bytes(b"/tmp/fc-nonutf8-\xfe"));
            let p_ff = Path::new(OsStr::from_bytes(b"/tmp/fc-nonutf8-\xff"));
            assert_ne!(
                canonical_workspace_key(p_fe),
                canonical_workspace_key(p_ff),
                "R5-M11: distinct non-UTF-8 Unix paths must never collide"
            );
        }

        Ok(())
    }

    #[test]
    fn scout_envelopes_and_episodes_exclude_active_caller_session_and_strip_spill_paths()
    -> CoreResult<()> {
        let archive = SessionArchive::open_in_memory()?;

        // Active current session (`sess-current`) has matching terms + a failure with spill & real paths.
        let mut cur_fail = TurnInput::new(
            "tool",
            "AssertionError: retry budget exceeded in current run (exited with code 1)",
        );
        cur_fail.tool_name = Some("Bash".to_string());
        cur_fail.file_paths = vec![
            "/tmp/as-pi-tool-spill/out-99.txt".to_string(),
            "/var/folders/ab/cd1234/T/cas-deadbeef.txt".to_string(),
            "src/retry.rs".to_string(),
        ];
        archive.ingest_session(
            NewSession::work("sess-current", "proj-scout", "antigravity"),
            &[
                TurnInput::new("user", "Investigate retry budget overflow"),
                cur_fail,
            ],
        )?;

        // Older historical session (`sess-prior`) also matches terms + has a failure with spill & real paths.
        let mut prior_fail = TurnInput::new(
            "tool",
            "AssertionError: retry budget exceeded on stale lease (exited with code 1)",
        );
        prior_fail.tool_name = Some("Bash".to_string());
        prior_fail.file_paths = vec![
            "/private/var/folders/xy/zz/T/cas-123456.txt".to_string(),
            "/tmp/example/as-pi-tool-spill/chunk-1.txt".to_string(),
            "src/lease.rs".to_string(),
        ];
        archive.ingest_session(
            NewSession::work("sess-prior", "proj-scout", "antigravity"),
            &[
                TurnInput::new("user", "Debug retry budget in lease renewer"),
                prior_fail,
                TurnInput::new("assistant", "Settled: cap retry budget to 3 attempts."),
            ],
        )?;

        // SameProject with `caller_session_id = Some("sess-current")` MUST exclude self-echoes!
        let ctx_active = SessionQueryContext {
            access_scope: AccessScope::SameProject,
            caller_session_id: Some("sess-current".to_string()),
            project_id: "proj-scout".to_string(),
            org_id: None,
        };
        let envs = archive.search_session_envelopes(&ctx_active, "retry budget", 5)?;
        assert_eq!(envs.len(), 1);
        assert_eq!(envs[0].session_id, "sess-prior");

        let eps = archive.list_episodes(&ctx_active, None, Some("failure"), true, 10)?;
        assert_eq!(eps.len(), 1);
        assert_eq!(eps[0].session_id, "sess-prior");
        // Ephemeral spill paths MUST be stripped from episode `file_paths`, leaving only `src/lease.rs`!
        assert_eq!(eps[0].file_paths, vec!["src/lease.rs".to_string()]);

        // Without `caller_session_id`, both sessions appear, and both have spill paths stripped.
        let ctx_all = SessionQueryContext::same_project("proj-scout");
        let all_eps = archive.list_episodes(&ctx_all, None, Some("failure"), true, 10)?;
        assert_eq!(all_eps.len(), 2);
        for ep in &all_eps {
            assert!(
                ep.file_paths
                    .iter()
                    .all(|p| !p.contains("as-pi-tool-spill") && !p.contains("cas-")),
                "ephemeral spill path leaked into episode file_paths: {:?}",
                ep.file_paths
            );
        }

        // SelfLineage still sees its own session's episodes when explicitly requested.
        let ctx_self = SessionQueryContext {
            access_scope: AccessScope::SelfLineage,
            caller_session_id: Some("sess-current".to_string()),
            project_id: "proj-scout".to_string(),
            org_id: None,
        };
        let self_eps = archive.list_episodes(&ctx_self, None, Some("failure"), true, 10)?;
        assert_eq!(self_eps.len(), 1);
        assert_eq!(self_eps[0].session_id, "sess-current");
        assert_eq!(self_eps[0].file_paths, vec!["src/retry.rs".to_string()]);
        Ok(())
    }

    #[test]
    fn active_session_high_turn_volume_does_not_starve_historical_envelopes_or_episodes()
    -> CoreResult<()> {
        let archive = SessionArchive::open_in_memory()?;

        // Seed 1 historical session with a matching term and 1 unresolved failure episode.
        let mut hist_fail = TurnInput::new(
            "tool",
            "AssertionError: wal_checkpoint lock timeout in historical run (exited with code 1)",
        );
        hist_fail.tool_name = Some("Bash".to_string());
        hist_fail.file_paths = vec!["src/db.rs".to_string()];
        archive.ingest_session(
            NewSession::work("sess-historical", "proj-starve", "claude-code"),
            &[
                TurnInput::new("user", "Debug wal_checkpoint lock timeout"),
                hist_fail,
                TurnInput::new(
                    "assistant",
                    "Settled: busy_timeout=5000 fixes wal_checkpoint lock contention.",
                ),
            ],
        )?;

        // Flood the active session with 140 matching turns (> old 96 candidate cap!) AND 25
        // matching failure episodes so any post-LIMIT filtering would completely starve history.
        let mut active_turns = Vec::with_capacity(140);
        for i in 0..140usize {
            let mut t = TurnInput::new(
                if i < 25 { "tool" } else { "assistant" },
                format!(
                    "AssertionError: wal_checkpoint wal_checkpoint lock timeout repeat #{i} (exited with code 1)"
                ),
            );
            if i < 25 {
                t.tool_name = Some("Bash".to_string());
                t.file_paths = vec!["src/db.rs".to_string()];
            }
            active_turns.push(t);
        }
        archive.ingest_session(
            NewSession::work("sess-active", "proj-starve", "claude-code"),
            &active_turns,
        )?;

        let ctx_active = SessionQueryContext {
            access_scope: AccessScope::SameProject,
            caller_session_id: Some("sess-active".to_string()),
            project_id: "proj-starve".to_string(),
            org_id: None,
        };

        let envs = archive.search_session_envelopes(&ctx_active, "wal_checkpoint", 1)?;
        assert_eq!(
            envs.len(),
            1,
            "active session must not starve historical envelopes"
        );
        assert_eq!(envs[0].session_id, "sess-historical");

        let eps = archive.list_episodes(&ctx_active, None, Some("failure"), true, 1)?;
        assert_eq!(
            eps.len(),
            1,
            "active session must not starve historical episodes"
        );
        assert_eq!(eps[0].session_id, "sess-historical");
        Ok(())
    }

    #[test]
    fn classify_turn_episode_ignores_injected_fireclick_notices_and_readonly_tools() {
        let echo = "[fc_l2_episode] Prior unresolved failure on `main.rs` (@ s1#t3): Error: boom";
        assert!(
            classify_turn_episode("tool", Some("grep"), echo, false).is_none(),
            "injected [fc_l2_episode] reminders must never recurse into new failure episodes"
        );
        assert!(
            classify_turn_episode(
                "tool",
                Some("grep"),
                "src/foo.rs:42: Error: simulated fixture",
                false
            )
            .is_none(),
            "read-only grep output quoting error text must not create failure episodes"
        );
        assert!(
            classify_turn_episode(
                "tool",
                Some("read_file"),
                "assert!(err.contains(\"FAIL \"));",
                false
            )
            .is_none(),
            "read-only read_file output quoting FAIL text must not create failure episodes"
        );
        let guard = "[fc_guardrail] Blocked edit: Error: violation";
        assert!(classify_turn_episode("assistant", None, guard, false).is_none());
        let drift = "[fc_anchor_drift] Entry drifted: Error: mismatch";
        assert!(classify_turn_episode("assistant", None, drift, false).is_none());
        // Rust `CliError::` namespace syntax must NOT create failure episodes.
        assert!(
            classify_turn_episode(
                "tool",
                Some("bash"),
                "Err(CliError::Usage(\"bad flag\"))",
                false
            )
            .is_none(),
            "Rust CliError:: path must not create a failure episode"
        );
        // Real structured exception families (Python, JS, SQLx, OS) MUST still classify as failures!
        for real_err in [
            "Error: migration failed",
            "ValueError: could not convert string to float: 'abc'",
            "KeyError: 'session_id'",
            "FileNotFoundError: [Errno 2] migrations/0042.sql",
            "OSError: [Errno 28] No space left on device",
            "SqlxError: pool timed out",
        ] {
            let classified = classify_turn_episode("tool", Some("bash"), real_err, false);
            assert!(
                matches!(classified, Some(("failure", _))),
                "genuine exception `{real_err}` must classify as a failure episode"
            );
        }
        assert!(
            classify_turn_episode(
                "tool",
                Some("bash"),
                "return Err(CliError::Usage(\"bad\"));",
                false
            )
            .is_none(),
            "Rust path CliError:: must not false-match Error: failure marker"
        );
        assert!(
            classify_turn_episode("tool", Some("bash"), "Error: real build failure", false)
                .is_some(),
            "positive control: genuine tool failure must still classify as an episode"
        );
        assert!(is_echoed_episode_summary(
            "[grep] update.rs-229- CliError::Usage("
        ));
        assert!(is_echoed_episode_summary(
            "[read] let err = CliError::Usage("
        ));
        assert!(is_echoed_episode_summary(
            "[grep] [fc_l2_episode] Prior unresolved failure on foo.rs"
        ));
        assert!(!is_echoed_episode_summary(
            "[bash] Error: sqlx migration failed"
        ));
    }
}
