use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::db::{DbConn as Connection, DbResult, DbRow, OptionalRowExt as _};
use crate::fc_params as params;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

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
    pub cursor: TranscriptTailCursor,
    pub was_reset: bool,
    pub session: Option<SessionMetadata>,
}

pub struct SessionArchive {
    conn: Connection,
    db_path: Option<PathBuf>,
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
    pub fn ingest_transcript_incremental(
        &self,
        meta: NewSession,
        transcript_path: &Path,
    ) -> CoreResult<IncrementalIngestResult> {
        let path_key = canonical_transcript_key(transcript_path);
        let prev_cursor = self.get_tail_cursor(&meta.session_id, transcript_path)?;
        let existing_turns = self.session_turn_count(&meta.session_id)?;

        let file_meta = fs_err::metadata(transcript_path)?;
        let file_len = file_meta.len();
        let fingerprint = transcript_inode_fingerprint(&file_meta);

        // Fast-path: identical inode and byte offset -> zero file reads, zero JSON parsing, zero SQL writes.
        if let Some(ref cur) = prev_cursor
            && cur.inode_fingerprint == fingerprint
            && cur.byte_offset == file_len
        {
            return Ok(IncrementalIngestResult {
                ingested_turns: Vec::new(),
                from_turn: existing_turns,
                to_turn: existing_turns,
                bytes_read: 0,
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

        let new_turns: Vec<TurnInput> =
            if delta.was_reset || (prev_cursor.is_none() && existing_turns > 0) {
                if delta.parsed_turns.len() > existing_turns {
                    delta.parsed_turns[existing_turns..].to_vec()
                } else {
                    Vec::new()
                }
            } else {
                delta.parsed_turns
            };

        let from_turn = existing_turns;
        let new_turn_seq = existing_turns + new_turns.len();
        let to_turn = if new_turns.is_empty() {
            existing_turns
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

        let sp = crate::store::StoreSavepoint::new(&self.conn)?;
        let session_meta = if new_turns.is_empty() {
            None
        } else {
            Some(self.ingest_session(meta, &new_turns)?)
        };
        sp.execute(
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
        sp.commit()?;

        Ok(IncrementalIngestResult {
            ingested_turns: new_turns,
            from_turn,
            to_turn,
            bytes_read: delta.bytes_read,
            cursor: updated_cursor,
            was_reset: delta.was_reset,
            session: session_meta,
        })
    }

    fn init_schema(&self) -> CoreResult<()> {
        self.conn.execute_batch(
            r"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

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
            ",
        )?;
        Ok(())
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn ingest_session(
        &self,
        meta: NewSession,
        turns: &[TurnInput],
    ) -> CoreResult<SessionMetadata> {
        let ts = next_timestamp_rfc3339();
        let sp = crate::store::StoreSavepoint::new(&self.conn)?;
        let tx = &self.conn;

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

        let redacted_title = meta.title.as_deref().map(redact_secrets);
        let signal_class = if meta.signal_class.trim().is_empty() {
            "work".to_string()
        } else {
            meta.signal_class.trim().to_ascii_lowercase()
        };

        let first_hist_ts = turns
            .iter()
            .filter_map(|t| t.timestamp.as_deref())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(ToString::to_string);
        let last_hist_ts = turns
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
        let start_idx = existing_max.map_or(0usize, |m| usize::try_from(m + 1).unwrap_or(0));

        let prior_open_failures: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM session_episodes WHERE session_id = ?1 AND kind = 'failure' AND resolved = 0",
                params![meta.session_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let mut has_open_failure = prior_open_failures > 0;
        let mut recent_paths: Vec<String> = Vec::new();

        for (offset, turn) in turns.iter().enumerate() {
            let turn_idx = start_idx + offset;
            let redacted_content = redact_secrets(&turn.content);
            let redacted_tool = turn.tool_name.as_deref().map(redact_secrets);
            let redacted_paths: Vec<String> =
                turn.file_paths.iter().map(|p| redact_secrets(p)).collect();
            if !redacted_paths.is_empty() {
                recent_paths.clone_from(&redacted_paths);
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
            tx.execute(
                "INSERT INTO session_turns (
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
                let ep_paths = if redacted_paths.is_empty() {
                    serde_json::to_string(&recent_paths)?
                } else {
                    paths_json.clone()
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
        let sql = if newest_first {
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
        } else {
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
        };
        let mut stmt = self.conn.prepare(sql)?;

        let mut rows = stmt.query(params![match_expr])?;
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            let sid: String = row.get(0)?;
            if !allowed_ids.contains(&sid) {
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
        let candidate_hits =
            self.search_sessions_with_order(ctx, raw_query, (cap * 24).max(96), false)?;
        if candidate_hits.is_empty() {
            return Ok(Vec::new());
        }

        let mut best_by_session: Vec<SessionSearchHit> = Vec::new();
        for h in candidate_hits {
            if !best_by_session
                .iter()
                .any(|existing| existing.session_id == h.session_id)
            {
                best_by_session.push(h);
                if best_by_session.len() >= cap {
                    break;
                }
            }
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
        let allowed_ids = self.visible_session_ids(ctx)?;
        if allowed_ids.is_empty() {
            return Ok(Vec::new());
        }
        let cap = if limit == 0 { 20 } else { limit };
        let tokens = raw_query.map_or_else(Vec::new, fts_sanitize_tokens);
        let kind_norm = kind_filter
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty());

        let mut stmt = self.conn.prepare(
            "SELECT e.episode_id, e.session_id, e.turn_index, e.kind, e.summary,
                    e.file_paths_json, e.resolved, e.created_at
             FROM session_episodes e
             JOIN sessions s ON s.session_id = e.session_id
             WHERE s.signal_class = 'work'
             ORDER BY e.episode_id DESC",
        )?;

        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let sid: String = row.get(1)?;
            if !allowed_ids.contains(&sid) {
                continue;
            }
            let kind: String = row.get(3)?;
            if let Some(ref kf) = kind_norm
                && &kind != kf
            {
                continue;
            }
            let resolved_int: i32 = row.get(6)?;
            let resolved = resolved_int != 0;
            if unresolved_only && resolved {
                continue;
            }
            let summary_raw: String = row.get(4)?;
            let paths_json: String = row.get(5)?;
            let raw_paths: Vec<String> = serde_json::from_str(&paths_json).unwrap_or_default();

            if !tokens.is_empty() {
                let hay = format!(
                    "{} {}",
                    summary_raw.to_ascii_lowercase(),
                    raw_paths.join(" ").to_ascii_lowercase()
                );
                if !tokens.iter().any(|tok| hay.contains(tok)) {
                    continue;
                }
            }

            let turn_i64: i64 = row.get(2)?;
            out.push(SessionEpisode {
                episode_id: row.get(0)?,
                session_id: sid,
                turn_index: usize::try_from(turn_i64).unwrap_or(0),
                kind,
                summary: redact_secrets(&summary_raw),
                file_paths: raw_paths.into_iter().map(|p| redact_secrets(&p)).collect(),
                resolved,
                created_at: row.get(7)?,
            });
            if out.len() >= cap {
                break;
            }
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

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

struct TranscriptDelta {
    parsed_turns: Vec<TurnInput>,
    bytes_read: u64,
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
    let trimmed = content.trim();
    let strict_gate = uplevel_signal_gate_active();
    if trimmed.is_empty()
        || trimmed.contains("<SYSTEM_MESSAGE>")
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
        if exit_failed || failure_markers.iter().any(|m| l.contains(m)) {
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
}
