use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};

use crate::db::{DbConn as Connection, DbResult, DbRow, OptionalRowExt as _};
use crate::fc_params as params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::anchors::{
    DriftCheckResult, anchor_symbol_matches, check_anchor_drift, current_head_sha, extract_symbols,
    git_changed_files_since, git_commit_exists, git_diff_excerpt_for_path,
    jailed_workspace_file_exists, read_jailed_workspace_file,
};
use crate::config::LensConfig;
use crate::error::{CoreError, CoreResult};
use crate::glob::{glob_matches, normalize_rel_path};
use crate::redact::redact_secrets;
use crate::sessions::{SessionArchive, SessionQueryContext};
use crate::types::{
    Anchor, AnchorKind, Authority, Entry, EntryKind, EntryStatus, Layer, Link, LinkRelation,
    NewValidationRun, RuleEffect, ScopeKind, ScopeRef, TargetKind, TriagedFinding, ValidationKind,
    ValidationRun, ValidationVerdict,
};

mod auth;
mod brief;
mod drift;
mod entries;
mod retrieval;
mod schema;
#[cfg(test)]
mod tests;
mod validation;

pub use auth::strip_fenced_code_blocks;
pub use brief::{
    estimate_tokens, format_brief_entry, format_brief_entry_capped,
    format_brief_inline_title_for_entry, format_brief_provenance_tag, infer_and_apply_lens,
    sanitize_brief_inline_field, sanitize_untrusted_brief_field,
};
pub use entries::{StopDecisionApplyOutcome, StopDecisionCandidate};
pub use retrieval::{
    LocalShadowKey, is_global_entry_shadowed_by_keys, is_global_entry_shadowed_by_local,
    merge_scoped_hits,
};
pub use validation::{
    ValidationFindingSeverity, ValidationFindingState, classify_validation_finding_status,
    parse_json_value_rejecting_duplicate_keys, validate_validation_run_invariants,
};

pub(crate) use entries::upsert_entry_in_tx;
pub(crate) use retrieval::{cosine_similarity, decode_f32_le, encode_f32_le, fts_sanitize_tokens};
pub(crate) use schema::entry_content_hash;

use auth::{
    contains_phrase_word_bounded, extract_alnum_words, normalize_smart_apostrophes,
    normalize_whitespace, rule_effect_rank,
};
use entries::{clear_contradictions_referencing_in_tx, normalized_anchor_path_set};
use retrieval::{normalize_shadow_title, tokenize_words};
use schema::{row_to_entry, sanitize_loaded_validation_run};

static LAST_TIMESTAMP_MICROS: AtomicI64 = AtomicI64::new(0);
static NEXT_SAVEPOINT_ID: AtomicU64 = AtomicU64::new(1);

/// Deterministic SQLite statement and read/write counter recorded by `DbConn`.
/// Zero runtime overhead unless explicitly enabled via `enable_sql_tracing`.
#[derive(Debug, Default)]
pub struct SqlCounter {
    stmts: AtomicUsize,
    reads: AtomicUsize,
    writes: AtomicUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SqlSnapshot {
    pub stmts: usize,
    pub reads: usize,
    pub writes: usize,
}

static GLOBAL_SQL_COUNTER: SqlCounter = SqlCounter {
    stmts: AtomicUsize::new(0),
    reads: AtomicUsize::new(0),
    writes: AtomicUsize::new(0),
};

impl SqlCounter {
    pub fn global() -> &'static Self {
        &GLOBAL_SQL_COUNTER
    }

    pub fn snapshot(&self) -> SqlSnapshot {
        SqlSnapshot {
            stmts: self.stmts.load(Ordering::Relaxed),
            reads: self.reads.load(Ordering::Relaxed),
            writes: self.writes.load(Ordering::Relaxed),
        }
    }

    pub fn reset(&self) {
        self.stmts.store(0, Ordering::Relaxed);
        self.reads.store(0, Ordering::Relaxed);
        self.writes.store(0, Ordering::Relaxed);
    }

    pub(crate) fn record_sql(&self, sql: &str) {
        let trimmed = sql.trim_start();
        if trimmed.is_empty() {
            return;
        }
        self.stmts.fetch_add(1, Ordering::Relaxed);
        let first_word = trimmed
            .split(|c: char| c.is_ascii_whitespace() || c == '(')
            .next()
            .unwrap_or("");
        if first_word.eq_ignore_ascii_case("SELECT") || first_word.eq_ignore_ascii_case("WITH") {
            self.reads.fetch_add(1, Ordering::Relaxed);
        } else if first_word.eq_ignore_ascii_case("INSERT")
            || first_word.eq_ignore_ascii_case("UPDATE")
            || first_word.eq_ignore_ascii_case("DELETE")
            || first_word.eq_ignore_ascii_case("REPLACE")
        {
            self.writes.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(crate) fn enable_sql_tracing_on_conn(conn: &Connection) {
    conn.enable_sql_tracing();
}

/// Nestable SQLite `SAVEPOINT` guard that dereferences to `Connection` and rolls back automatically on drop
/// unless `.commit()` is called. Unlike `BEGIN DEFERRED`, `SAVEPOINT` composes cleanly inside outer
/// Code-Mode / batch savepoints without `cannot start a transaction within a transaction` errors.
pub struct StoreSavepoint<'a> {
    conn: &'a Connection,
    name: String,
    committed: bool,
}

impl<'a> StoreSavepoint<'a> {
    pub(crate) fn new(conn: &'a Connection) -> DbResult<Self> {
        let id = NEXT_SAVEPOINT_ID.fetch_add(1, Ordering::Relaxed);
        let name = format!("fc_sp_{id}");
        conn.execute_batch(&format!("SAVEPOINT {name};"))?;
        Ok(Self {
            conn,
            name,
            committed: false,
        })
    }

    pub fn commit(mut self) -> DbResult<()> {
        self.conn
            .execute_batch(&format!("RELEASE SAVEPOINT {};", self.name))?;
        self.committed = true;
        Ok(())
    }
}

impl Deref for StoreSavepoint<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.conn
    }
}

impl Drop for StoreSavepoint<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.conn.execute_batch(&format!(
                "ROLLBACK TO SAVEPOINT {0}; RELEASE SAVEPOINT {0};",
                self.name
            ));
        }
    }
}

pub fn next_timestamp_rfc3339() -> String {
    next_timestamp_after(std::iter::empty::<&str>())
}

/// Returns an RFC 3339 timestamp guaranteed to be >= current wall clock, strictly > every
/// previously emitted wall-clock timestamp in this process, AND strictly > every persisted
/// RFC 3339 timestamp passed in `min_after` (preventing version regression when mutating records
/// imported with future clock skew without letting one record's skew poison unrelated workspaces
/// or overflow `jiff::Timestamp::MAX` — R5-H4 + R6-H2).
pub fn next_timestamp_after<'a>(min_after: impl IntoIterator<Item = &'a str>) -> String {
    let max_ts_ns: i128 = jiff::Timestamp::MAX.as_nanosecond();
    let max_wall_us: i64 = (jiff::Timestamp::MAX.as_second() - 1) * 1_000_000;

    let mut floor_ns: Option<i128> = None;
    for raw in min_after {
        if let Ok(ts) = raw.trim().parse::<jiff::Timestamp>() {
            let ns = ts.as_nanosecond();
            floor_ns = Some(floor_ns.map_or(ns, |cur| cur.max(ns)));
        }
    }

    // Advance the process-global monotonic wall clock independently of per-record `min_after`
    // so a single future-skewed record (up to `jiff::Timestamp::MAX`) can never poison
    // unrelated workspaces or corrupt `LAST_TIMESTAMP_MICROS`.
    let now_us = jiff::Timestamp::now().as_microsecond().min(max_wall_us);
    let mut prev = LAST_TIMESTAMP_MICROS.load(Ordering::Relaxed);
    let wall_us = loop {
        let candidate = if now_us > prev {
            now_us
        } else {
            prev.saturating_add(1).min(max_wall_us)
        };
        match LAST_TIMESTAMP_MICROS.compare_exchange_weak(
            prev,
            candidate,
            Ordering::SeqCst,
            Ordering::Relaxed,
        ) {
            Ok(_) => break candidate,
            Err(actual) => prev = actual,
        }
    };
    let wall_ns = i128::from(wall_us) * 1_000;

    let chosen_ns = match floor_ns {
        None => wall_ns,
        Some(f_ns) => {
            // Prefer stepping to the next whole microsecond strictly greater than `f_ns` for clean
            // RFC 3339 microsecond formatting; near `jiff::Timestamp::MAX`, fall back to +1ns
            // precision, saturating at `jiff::Timestamp::MAX` (never regressing to `now()`).
            let next_us_ns = f_ns
                .div_euclid(1_000)
                .saturating_add(1)
                .saturating_mul(1_000);
            let min_ns = if next_us_ns <= max_ts_ns {
                next_us_ns
            } else {
                f_ns.saturating_add(1).min(max_ts_ns)
            };
            wall_ns.max(min_ns).min(max_ts_ns)
        }
    };

    jiff::Timestamp::from_nanosecond(chosen_ns)
        .unwrap_or(jiff::Timestamp::MAX)
        .to_string()
}

pub fn compare_timestamps_rfc3339(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let ta = a.trim().parse::<jiff::Timestamp>().ok()?;
    let tb = b.trim().parse::<jiff::Timestamp>().ok()?;
    Some(ta.cmp(&tb))
}

pub(crate) fn timestamp_is_after(candidate: &str, baseline: &str) -> bool {
    if let Some(ord) = compare_timestamps_rfc3339(candidate, baseline) {
        return ord == std::cmp::Ordering::Greater;
    }
    candidate > baseline
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbedModelChangedWarning {
    pub previous: String,
    pub current: String,
    pub entries_needing_reindex: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftedAnchorReport {
    pub entry_id: String,
    pub anchor: Anchor,
    pub result: DriftCheckResult,
}

/// Specific guardrail or task-gate mutation being authorized by a live human session prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardrailMutationOp {
    SupersedeOrRelax,
    Withdraw,
    Reanchor,
    WeakenDoneWhen,
}

#[derive(Debug, Clone)]
pub struct NewEntry {
    pub id: Option<String>,
    pub scope: ScopeRef,
    pub kind: EntryKind,
    pub authority: Authority,
    pub title: String,
    pub body: String,
    pub source_quote: Option<String>,
    pub rule_effect: RuleEffect,
    pub freeze_paths: bool,
    pub release_when: Option<String>,
    pub always_include: bool,
    pub tags: Vec<String>,
    pub anchors: Vec<Anchor>,
    pub links: Vec<Link>,
    pub open_decision: bool,
}

impl NewEntry {
    pub fn new(
        scope: ScopeRef,
        kind: EntryKind,
        authority: Authority,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            scope,
            kind,
            authority,
            title: title.into(),
            body: body.into(),
            source_quote: None,
            rule_effect: RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: Vec::new(),
            anchors: Vec::new(),
            links: Vec::new(),
            open_decision: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SupersedeEntry {
    pub id: Option<String>,
    pub scope: Option<ScopeRef>,
    pub kind: Option<EntryKind>,
    pub authority: Option<Authority>,
    pub title: String,
    pub body: String,
    pub source_quote: Option<String>,
    pub rule_effect: Option<RuleEffect>,
    pub freeze_paths: Option<bool>,
    pub release_when: Option<String>,
    pub always_include: Option<bool>,
    pub tags: Option<Vec<String>>,
    pub anchors: Option<Vec<Anchor>>,
    pub links: Option<Vec<Link>>,
    pub open_decision: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct OpenDecisionInput {
    pub id: Option<String>,
    pub scope: ScopeRef,
    pub title: String,
    pub body: String,
    pub authority: Authority,
    pub source_quote: Option<String>,
    pub tags: Vec<String>,
    pub anchors: Vec<Anchor>,
    pub links: Vec<Link>,
}

impl OpenDecisionInput {
    pub fn new(scope: ScopeRef, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            id: None,
            scope,
            title: title.into(),
            body: body.into(),
            authority: Authority::AgentObserved,
            source_quote: None,
            tags: Vec::new(),
            anchors: Vec::new(),
            links: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveLens {
    pub names: Vec<String>,
    pub boost_paths: Vec<String>,
    pub boost_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub active_subprojects: Vec<String>,
    pub active_domains: Vec<String>,
}

impl ActiveLens {
    pub fn summary_label(&self) -> String {
        let mut parts = Vec::new();
        for n in &self.names {
            if !parts.contains(n) {
                parts.push(n.clone());
            }
        }
        for d in &self.active_domains {
            let formatted = format!("[{d}]");
            if !parts.contains(&formatted) && !parts.contains(d) {
                parts.push(formatted);
            }
        }
        for sp in &self.active_subprojects {
            if !parts.contains(sp) {
                parts.push(sp.clone());
            }
        }
        parts.join(", ")
    }
}

#[derive(Debug, Clone, Default)]
pub struct HybridQuery {
    pub query: String,
    pub query_embedding: Option<Vec<f32>>,
    pub touched_files: Vec<String>,
    pub configured_lenses: Vec<LensConfig>,
    pub limit: usize,
    pub include_drifted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredEntry {
    pub entry: Entry,
    pub score: f64,
    pub fts_rank: Option<usize>,
    pub vector_similarity: Option<f64>,
    pub lens_boost: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchiveSummary {
    pub session_count: usize,
    pub turn_count: usize,
    #[serde(default)]
    pub turn_excerpts: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefRequest {
    pub prompt: String,
    pub touched_files: Vec<String>,
    pub enabled_layers: Vec<Layer>,
    pub max_tokens: usize,
    pub reranked_ids: Option<Vec<String>>,
    pub session_archive_summary: Option<SessionArchiveSummary>,
    pub include_onboarding_notice: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BriefRenderOptions {
    pub separate_contingent_decisions: bool,
    pub include_active_leases: bool,
    pub hold_unfinished_research_decisions: bool,
}

pub struct KnowledgeStore {
    pub(crate) conn: Connection,
    db_path: Option<PathBuf>,
    configured_lenses: Vec<LensConfig>,
    has_v2_guardrail_cols: bool,
}

impl KnowledgeStore {
    pub fn open(path: &Path) -> CoreResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs_err::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let store = Self {
            conn,
            db_path: Some(path.to_path_buf()),
            configured_lenses: Vec::new(),
            has_v2_guardrail_cols: true,
        };
        store.init_schema()?;
        Ok(store)
    }

    /// Opens an existing SQLite store strictly read-only without running schema DDL or creating
    /// WAL/file artifacts. Ideal for fast, lock-free reads of `stores/user/store.db` and sibling
    /// project stores during federated cross-project peeks, including legacy pre-v0.15 schemas.
    pub fn open_read_only(path: &Path) -> CoreResult<Self> {
        let conn = Connection::open_read_only(path)?;
        let has_v2_guardrail_cols = schema::detect_v2_guardrail_columns(&conn);
        Ok(Self {
            conn,
            db_path: Some(path.to_path_buf()),
            configured_lenses: Vec::new(),
            has_v2_guardrail_cols,
        })
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn,
            db_path: None,
            configured_lenses: Vec::new(),
            has_v2_guardrail_cols: true,
        };
        store.init_schema()?;
        Ok(store)
    }

    pub(super) const fn entries_select_cols(&self) -> &'static str {
        if self.has_v2_guardrail_cols {
            "id, scope_kind, scope_id, kind, status, authority,
             title, body, source_quote, rule_effect, always_include,
             tags_json, anchors_json, links_json, supersedes_id,
             open_decision, created_at, updated_at, freeze_paths, release_when"
        } else {
            "id, scope_kind, scope_id, kind, status, authority,
             title, body, source_quote, rule_effect, always_include,
             tags_json, anchors_json, links_json, supersedes_id,
             open_decision, created_at, updated_at, 0 AS freeze_paths, NULL AS release_when"
        }
    }

    pub(super) fn decode_entry_row(&self, row: &DbRow) -> DbResult<Entry> {
        let mut entry = row_to_entry(row)?;
        if !self.has_v2_guardrail_cols
            && entry.rule_effect == RuleEffect::Block
            && !entry.freeze_paths
            && entry.legacy_block_should_freeze()
        {
            entry.freeze_paths = true;
        }
        Ok(entry)
    }

    pub fn enable_sql_tracing(&self) {
        enable_sql_tracing_on_conn(&self.conn);
    }

    /// Cheap single-query fingerprint of active L1 entries so `Stop` consolidation skips
    /// O(N^2) pairwise checks when no active entry has changed since the last pass.
    pub fn active_entries_fingerprint(&self) -> CoreResult<String> {
        let (count, max_updated, sum_len): (i64, String, i64) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(MAX(updated_at), ''), COALESCE(SUM(length(id) + length(title) + length(body)), 0)
             FROM entries WHERE status = 'active'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        Ok(format!("{count}|{max_updated}|{sum_len}"))
    }

    pub fn path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    pub fn set_lenses(&mut self, lenses: Vec<LensConfig>) {
        self.configured_lenses = lenses;
    }

    pub fn with_lenses(mut self, lenses: Vec<LensConfig>) -> Self {
        self.configured_lenses = lenses;
        self
    }

    pub fn lenses(&self) -> &[LensConfig] {
        &self.configured_lenses
    }

    pub fn savepoint(&self) -> DbResult<StoreSavepoint<'_>> {
        StoreSavepoint::new(&self.conn)
    }

    pub fn begin_immediate(&self) -> DbResult<crate::db::ImmediateTxGuard<'_>> {
        self.conn.immediate_transaction()
    }

    pub fn begin_named_savepoint(&self) -> CoreResult<String> {
        let id = NEXT_SAVEPOINT_ID.fetch_add(1, Ordering::Relaxed);
        let name = format!("fc_outer_sp_{id}");
        self.conn.execute_batch(&format!("SAVEPOINT {name};"))?;
        Ok(name)
    }

    pub fn release_named_savepoint(&self, name: &str) -> CoreResult<()> {
        self.conn
            .execute_batch(&format!("RELEASE SAVEPOINT {name};"))?;
        Ok(())
    }

    pub fn rollback_named_savepoint(&self, name: &str) -> CoreResult<()> {
        self.conn.execute_batch(&format!(
            "ROLLBACK TO SAVEPOINT {name}; RELEASE SAVEPOINT {name};"
        ))?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivePeerSession {
    pub session_id: String,
    pub harness: String,
    pub worktree_path: String,
    pub branch: String,
    pub active_task_id: Option<String>,
    pub recent_paths: Vec<String>,
    pub last_seen_at: String,
}

impl KnowledgeStore {
    /// Records or refreshes a lightweight live-session heartbeat (`<0.5 ms`) for peer presence
    /// awareness across concurrent sessions operating on the same repository.
    pub fn upsert_active_session_heartbeat(
        &self,
        session_id: &str,
        harness: &str,
        worktree_path: &str,
        branch: &str,
        active_task_id: Option<&str>,
        touched_paths: &[String],
    ) -> CoreResult<()> {
        let trimmed_sid = session_id.trim();
        if trimmed_sid.is_empty() || trimmed_sid == "default" {
            return Ok(());
        }
        let now_ts = jiff::Timestamp::now();
        let now_str = now_ts.to_string();
        let cutoff_str = (now_ts - jiff::SignedDuration::from_secs(7_200)).to_string();

        // Merge with existing recent_paths (bounded to last 8 unique paths) so peer footprints stay crisp.
        let mut merged_paths: Vec<String> = Vec::new();
        let existing_json: Option<String> = self
            .conn
            .query_row(
                "SELECT recent_paths_json FROM active_sessions WHERE session_id = ?1",
                params![trimmed_sid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = existing_json
            && let Ok(prev) = serde_json::from_str::<Vec<String>>(&raw)
        {
            for p in prev {
                if !p.trim().is_empty() && !merged_paths.contains(&p) {
                    merged_paths.push(p);
                }
            }
        }
        for p in touched_paths {
            let clean = crate::glob::normalize_rel_path(p);
            if clean.is_empty() {
                continue;
            }
            merged_paths.retain(|x| x != &clean);
            merged_paths.insert(0, clean);
        }
        merged_paths.truncate(8);
        let paths_json = serde_json::to_string(&merged_paths)?;

        self.conn.execute(
            "DELETE FROM active_sessions WHERE last_seen_at < ?1",
            params![cutoff_str],
        )?;
        self.conn.execute(
            "INSERT INTO active_sessions (
                session_id, harness, worktree_path, branch, active_task_id, recent_paths_json, last_seen_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id) DO UPDATE SET
                harness = excluded.harness,
                worktree_path = excluded.worktree_path,
                branch = CASE WHEN excluded.branch <> '' THEN excluded.branch ELSE active_sessions.branch END,
                active_task_id = COALESCE(excluded.active_task_id, active_sessions.active_task_id),
                recent_paths_json = excluded.recent_paths_json,
                last_seen_at = excluded.last_seen_at",
            params![
                trimmed_sid,
                harness,
                worktree_path,
                branch,
                active_task_id,
                paths_json,
                now_str,
            ],
        )?;
        Ok(())
    }

    /// Lists other live sessions active in this repository within the last `ttl_secs` seconds.
    pub fn list_active_peer_sessions(
        &self,
        exclude_session_id: &str,
        ttl_secs: i64,
    ) -> CoreResult<Vec<ActivePeerSession>> {
        let cutoff = (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(ttl_secs.max(60)))
            .to_string();
        let mut stmt = self.conn.prepare(
            "SELECT session_id, harness, worktree_path, branch, active_task_id, recent_paths_json, last_seen_at
             FROM active_sessions
             WHERE last_seen_at >= ?1 AND session_id <> ?2
             ORDER BY last_seen_at DESC
             LIMIT 8",
        )?;
        let rows = stmt.query_map(params![cutoff, exclude_session_id], |row| {
            let paths_raw: String = row.get(5)?;
            let recent_paths: Vec<String> = serde_json::from_str(&paths_raw).unwrap_or_default();
            Ok(ActivePeerSession {
                session_id: row.get(0)?,
                harness: row.get(1)?,
                worktree_path: row.get(2)?,
                branch: row.get(3)?,
                active_task_id: row.get(4)?,
                recent_paths,
                last_seen_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Removes a finished session's live-peer heartbeat so completed sessions do not linger as active peers.
    pub fn remove_active_session(&self, session_id: &str) -> CoreResult<()> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Ok(());
        }
        let _ = self.conn.execute(
            "DELETE FROM active_sessions WHERE session_id = ?1",
            params![sid],
        )?;
        Ok(())
    }
}
