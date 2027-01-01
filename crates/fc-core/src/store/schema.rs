use super::*;

pub(crate) fn entry_content_hash(title: &str, body: &str, tags: &[String]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(title.as_bytes());
    hasher.update(b"\n");
    hasher.update(body.as_bytes());
    hasher.update(b"\n");
    for tag in tags {
        hasher.update(tag.as_bytes());
        hasher.update(b"\x1f");
    }
    crate::util::encode_hex_lower(&hasher.finalize())
}

impl Entry {
    /// Content-addressed optimistic concurrency token combining `updated_at` with a SHA-256
    /// digest of every entry field (`id`, `scope`, `kind`, `status`, `authority`, `title`, `body`,
    /// `source_quote`, `rule_effect`, `always_include`, `tags`, `anchors`, `links`,
    /// `supersedes_id`, `open_decision`, `created_at`, `updated_at`). Defeats equal-timestamp
    /// `put_entry` / projection-sync swaps that mutate content without advancing `updated_at`.
    pub fn cas_version_token(&self) -> String {
        let mut h = Sha256::new();
        let feed = |h: &mut Sha256, label: &[u8], val: &[u8]| {
            h.update(label);
            h.update(b":");
            h.update((val.len() as u64).to_le_bytes());
            h.update(b":");
            h.update(val);
            h.update(b"\n");
        };
        feed(&mut h, b"id", self.id.as_bytes());
        feed(&mut h, b"scope_kind", self.scope.kind.as_str().as_bytes());
        feed(&mut h, b"scope_id", self.scope.id.as_bytes());
        feed(&mut h, b"kind", self.kind.as_str().as_bytes());
        feed(&mut h, b"status", self.status.as_str().as_bytes());
        feed(&mut h, b"authority", self.authority.as_str().as_bytes());
        feed(&mut h, b"title", self.title.as_bytes());
        feed(&mut h, b"body", self.body.as_bytes());
        feed(
            &mut h,
            b"source_quote",
            self.source_quote.as_deref().unwrap_or("").as_bytes(),
        );
        feed(&mut h, b"rule_effect", self.rule_effect.as_str().as_bytes());
        feed(
            &mut h,
            b"freeze_paths",
            if self.freeze_paths { b"1" } else { b"0" },
        );
        feed(
            &mut h,
            b"release_when",
            self.release_when.as_deref().unwrap_or("").as_bytes(),
        );
        feed(
            &mut h,
            b"always_include",
            if self.always_include { b"1" } else { b"0" },
        );
        feed(
            &mut h,
            b"open_decision",
            if self.open_decision { b"1" } else { b"0" },
        );
        feed(
            &mut h,
            b"supersedes_id",
            self.supersedes_id.as_deref().unwrap_or("").as_bytes(),
        );
        if let Ok(tags_json) = serde_json::to_string(&self.tags) {
            feed(&mut h, b"tags", tags_json.as_bytes());
        }
        if let Ok(anchors_json) = serde_json::to_string(&self.anchors) {
            feed(&mut h, b"anchors", anchors_json.as_bytes());
        }
        if let Ok(links_json) = serde_json::to_string(&self.links) {
            feed(&mut h, b"links", links_json.as_bytes());
        }
        feed(&mut h, b"created_at", self.created_at.as_bytes());
        feed(&mut h, b"updated_at", self.updated_at.as_bytes());
        let digest = h.finalize();
        let mut hex_digest = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex_digest, "{b:02x}");
        }
        format!("{}@sha256:{hex_digest}", self.updated_at)
    }

    /// Returns `true` strictly when `self` matches a composite content-addressed
    /// `cas_version_token()` (`<updated_at>@sha256:<hex>`). Bare timestamps without `@sha256:`
    /// are rejected so no caller can silently lose equal-timestamp content-swap protection.
    pub fn matches_expected_version(&self, expected: &str) -> bool {
        expected.contains("@sha256:") && self.cas_version_token() == expected
    }
}

impl KnowledgeStore {
    pub(super) fn init_schema(&self) -> CoreResult<()> {
        self.conn.execute_batch(
            r"
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS entries (
                id TEXT PRIMARY KEY,
                scope_kind TEXT NOT NULL,
                scope_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                authority TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                source_quote TEXT,
                rule_effect TEXT NOT NULL,
                freeze_paths INTEGER NOT NULL DEFAULT 0,
                release_when TEXT,
                always_include INTEGER NOT NULL DEFAULT 0,
                tags_json TEXT NOT NULL DEFAULT '[]',
                anchors_json TEXT NOT NULL DEFAULT '[]',
                links_json TEXT NOT NULL DEFAULT '[]',
                supersedes_id TEXT,
                open_decision INTEGER NOT NULL DEFAULT 0,
                content_hash TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_entries_status_kind ON entries(status, kind);
            CREATE INDEX IF NOT EXISTS idx_entries_status_rule_effect ON entries(status, rule_effect);
            CREATE INDEX IF NOT EXISTS idx_entries_open_decision ON entries(open_decision);

            CREATE VIRTUAL TABLE IF NOT EXISTS entry_fts USING fts5(
                id UNINDEXED,
                title,
                body,
                tags_text,
                tokenize='porter unicode61'
            );

            CREATE TABLE IF NOT EXISTS embeddings (
                entry_id TEXT NOT NULL,
                model_id TEXT NOT NULL,
                dim INTEGER NOT NULL,
                content_hash TEXT NOT NULL DEFAULT '',
                vec_blob BLOB NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (entry_id, model_id),
                FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS prompt_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT,
                prompt_text TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                scope_kind TEXT NOT NULL,
                scope_id TEXT NOT NULL,
                title TEXT NOT NULL,
                spec TEXT NOT NULL,
                done_when TEXT NOT NULL,
                status TEXT NOT NULL,
                owner TEXT,
                waiting_on TEXT,
                recheck_note TEXT,
                rechecked_at TEXT,
                rechecked_premises_json TEXT,
                verified_by TEXT,
                soft_claim_paths_json TEXT NOT NULL DEFAULT '[]',
                links_json TEXT NOT NULL DEFAULT '[]',
                kind TEXT,
                stream TEXT,
                not_before_utc TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);

            CREATE TABLE IF NOT EXISTS workstream_leases (
                lease_id TEXT PRIMARY KEY,
                task_id TEXT,
                owner TEXT NOT NULL,
                session_id TEXT,
                path_globs_json TEXT NOT NULL DEFAULT '[]',
                acquired_at TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                generation INTEGER NOT NULL DEFAULT 1,
                last_op_seq INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_workstream_leases_expires
                ON workstream_leases(expires_at);

            CREATE TABLE IF NOT EXISTS active_sessions (
                session_id TEXT PRIMARY KEY,
                harness TEXT NOT NULL,
                worktree_path TEXT NOT NULL,
                branch TEXT NOT NULL DEFAULT '',
                active_task_id TEXT,
                recent_paths_json TEXT NOT NULL DEFAULT '[]',
                last_seen_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_active_sessions_last_seen
                ON active_sessions(last_seen_at);

            DROP TABLE IF EXISTS vault_embeddings;
            DROP TABLE IF EXISTS vault_chunks_fts;
            DROP TABLE IF EXISTS vault_chunks;
            DROP TABLE IF EXISTS vault_files;

            CREATE TABLE IF NOT EXISTS docs_files (
                rel_path TEXT PRIMARY KEY,
                file_sha256 TEXT NOT NULL,
                title TEXT NOT NULL,
                tags_json TEXT NOT NULL DEFAULT '[]',
                links_json TEXT NOT NULL DEFAULT '[]',
                byte_len INTEGER NOT NULL DEFAULT 0,
                indexed_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS docs_chunks (
                chunk_id TEXT PRIMARY KEY,
                rel_path TEXT NOT NULL REFERENCES docs_files(rel_path) ON DELETE CASCADE,
                chunk_index INTEGER NOT NULL,
                heading_path TEXT NOT NULL,
                body TEXT NOT NULL,
                content_hash TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_docs_chunks_rel_path
                ON docs_chunks(rel_path, chunk_index);

            CREATE VIRTUAL TABLE IF NOT EXISTS docs_chunks_fts USING fts5(
                chunk_id UNINDEXED,
                rel_path,
                heading_path,
                body,
                tags_text,
                tokenize='porter unicode61'
            );

            CREATE TABLE IF NOT EXISTS docs_embeddings (
                chunk_id TEXT NOT NULL REFERENCES docs_chunks(chunk_id) ON DELETE CASCADE,
                model_id TEXT NOT NULL,
                dim INTEGER NOT NULL,
                content_hash TEXT NOT NULL DEFAULT '',
                vec_blob BLOB NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (chunk_id, model_id)
            );

            CREATE TABLE IF NOT EXISTS validation_runs (
                id TEXT PRIMARY KEY,
                task_id TEXT,
                session_id TEXT,
                kind TEXT NOT NULL,
                round INTEGER NOT NULL DEFAULT 1,
                verdict TEXT NOT NULL,
                critical_count INTEGER NOT NULL DEFAULT 0,
                high_count INTEGER NOT NULL DEFAULT 0,
                medium_count INTEGER NOT NULL DEFAULT 0,
                low_count INTEGER NOT NULL DEFAULT 0,
                diff_sha TEXT NOT NULL,
                validator_model TEXT NOT NULL,
                systemic_root_cause TEXT NOT NULL DEFAULT '',
                data_check_evidence TEXT NOT NULL DEFAULT '',
                triaged_medium_low_json TEXT NOT NULL DEFAULT '[]',
                findings_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_validation_runs_diff_created
                ON validation_runs(diff_sha, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_validation_runs_task_created
                ON validation_runs(task_id, created_at DESC);

            CREATE TABLE IF NOT EXISTS session_stop_finalizations (
                session_id TEXT PRIMARY KEY,
                last_gen_seq INTEGER NOT NULL,
                last_gen_id TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            ",
        )?;
        for alter_sql in [
            "ALTER TABLE workstream_leases ADD COLUMN generation INTEGER NOT NULL DEFAULT 1",
            "ALTER TABLE workstream_leases ADD COLUMN last_op_seq INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE tasks ADD COLUMN kind TEXT",
            "ALTER TABLE tasks ADD COLUMN stream TEXT",
            "ALTER TABLE tasks ADD COLUMN not_before_utc TEXT",
            "ALTER TABLE tasks ADD COLUMN rechecked_premises_json TEXT",
            "ALTER TABLE entries ADD COLUMN freeze_paths INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE entries ADD COLUMN release_when TEXT",
        ] {
            if let Err(err) = self.conn.execute(alter_sql, []) {
                let msg = err.to_string().to_ascii_lowercase();
                if !msg.contains("duplicate column name") {
                    return Err(err.into());
                }
            }
        }
        // One-time atomic Guardrails v2 migration on pre-existing stores:
        // Acquire an exclusive `BEGIN IMMEDIATE` write transaction BEFORE checking the migration
        // marker so concurrent first opens can never run the non-idempotent `block -> freeze_paths`
        // + `verify -> block/gate` transformation twice. Also reconcile every persisted JSONL
        // baseline and Markdown manifest `sqlite_state_sha256` inside the same transaction so
        // unchanged legacy rows never trigger equal-timestamp conflicts after upgrade.
        if self.get_meta("guardrails_v2_migrated")?.as_deref() != Some("1") {
            let tx = self.begin_immediate()?;
            let already_migrated: Option<String> = tx
                .query_row(
                    "SELECT value FROM meta WHERE key = 'guardrails_v2_migrated'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            if already_migrated.as_deref() != Some("1") {
                let mut rows_to_migrate: Vec<(Entry, String)> = Vec::new();
                {
                    let mut stmt = tx.prepare(
                        "SELECT id, scope_kind, scope_id, kind, status, authority,
                                title, body, source_quote, rule_effect, always_include,
                                tags_json, anchors_json, links_json, supersedes_id,
                                open_decision, created_at, updated_at, freeze_paths, release_when
                         FROM entries",
                    )?;
                    let mapped = stmt.query_map([], |row| {
                        let raw_effect: String = row.get(9)?;
                        let entry = row_to_entry(row)?;
                        Ok((entry, raw_effect))
                    })?;
                    for item in mapped {
                        rows_to_migrate.push(item?);
                    }
                }

                let mut migrated_hashes: std::collections::HashMap<String, (String, String)> =
                    std::collections::HashMap::with_capacity(rows_to_migrate.len());
                for (mut entry, raw_effect) in rows_to_migrate {
                    let old_v1_sha =
                        crate::projection::legacy_v1_entry_sha256(&entry, &raw_effect)?;
                    let mut row_changed = false;
                    if raw_effect.eq_ignore_ascii_case("block")
                        && !entry.freeze_paths
                        && entry.legacy_block_should_freeze()
                    {
                        entry.freeze_paths = true;
                        row_changed = true;
                    } else if raw_effect.eq_ignore_ascii_case("verify") {
                        entry.rule_effect = if entry.authority.requires_source_quote() {
                            RuleEffect::Block
                        } else {
                            RuleEffect::Gate
                        };
                        row_changed = true;
                    }
                    if row_changed {
                        tx.execute(
                            "UPDATE entries SET rule_effect = ?1, freeze_paths = ?2 WHERE id = ?3",
                            params![
                                entry.rule_effect.as_str(),
                                i32::from(entry.freeze_paths),
                                entry.id
                            ],
                        )?;
                    }
                    let new_v2_sha = crate::projection::canonical_entry_sha256(&entry)?;
                    if old_v1_sha != new_v2_sha {
                        migrated_hashes.insert(entry.id.clone(), (old_v1_sha, new_v2_sha));
                    }
                }

                if !migrated_hashes.is_empty() {
                    crate::projection::reconcile_projection_baselines_in_tx(&tx, &migrated_hashes)?;
                }

                tx.execute(
                    "INSERT INTO meta (key, value) VALUES ('guardrails_v2_migrated', '1')
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    [],
                )?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> CoreResult<Option<String>> {
        let val = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get::<String>(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> CoreResult<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

pub(super) fn detect_v2_guardrail_columns(conn: &Connection) -> bool {
    let mut has_freeze = false;
    let mut has_release = false;
    if let Ok(mut stmt) = conn.prepare("PRAGMA table_info(entries)")
        && let Ok(rows) = stmt.query_map([], |r| r.get::<String>(1))
    {
        for col in rows.flatten() {
            if col == "freeze_paths" {
                has_freeze = true;
            } else if col == "release_when" {
                has_release = true;
            }
        }
    }
    has_freeze && has_release
}

pub(super) fn row_to_entry(row: &DbRow) -> DbResult<Entry> {
    let scope_kind_raw: String = row.get(1)?;
    let scope_id: String = row.get(2)?;
    let kind_raw: String = row.get(3)?;
    let status_raw: String = row.get(4)?;
    let auth_raw: String = row.get(5)?;
    let authority = Authority::parse(&auth_raw).unwrap_or(Authority::AgentObserved);
    let effect_raw: String = row.get(9)?;
    let always_inc: i32 = row.get(10)?;
    let tags_json: String = row.get(11)?;
    let anchors_json: String = row.get(12)?;
    let links_json: String = row.get(13)?;
    let open_dec: i32 = row.get(15)?;
    let freeze_paths_raw: i32 = row.get(18).unwrap_or(0);
    let release_when: Option<String> = row.get(19).unwrap_or(None);

    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let anchors: Vec<Anchor> = serde_json::from_str(&anchors_json).unwrap_or_default();
    let links: Vec<Link> = serde_json::from_str(&links_json).unwrap_or_default();

    Ok(Entry {
        id: row.get(0)?,
        scope: ScopeRef {
            kind: ScopeKind::parse(&scope_kind_raw).unwrap_or(ScopeKind::Project),
            id: scope_id,
        },
        kind: EntryKind::parse(&kind_raw).unwrap_or(EntryKind::Fact),
        status: EntryStatus::parse(&status_raw).unwrap_or(EntryStatus::Active),
        authority,
        title: row.get(6)?,
        body: row.get(7)?,
        source_quote: row.get(8)?,
        rule_effect: RuleEffect::parse_persisted(&effect_raw, authority)
            .unwrap_or(RuleEffect::Guide),
        freeze_paths: freeze_paths_raw != 0,
        release_when: release_when.filter(|s| !s.trim().is_empty()),
        always_include: always_inc != 0,
        tags,
        anchors,
        links,
        supersedes_id: row.get(14)?,
        open_decision: open_dec != 0,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
    })
}

impl KnowledgeStore {
    pub(super) fn row_to_validation_run(row: &DbRow) -> DbResult<ValidationRun> {
        let kind_raw: String = row.get(3)?;
        let verdict_raw: String = row.get(5)?;
        let triaged_raw: String = row.get(14)?;
        let findings_raw: String = row.get(15)?;
        let mut corrupt_row = false;

        let kind = if let Some(k) = ValidationKind::parse(&kind_raw) {
            k
        } else {
            corrupt_row = true;
            ValidationKind::Code
        };
        let mut verdict = if let Some(v) = ValidationVerdict::parse(&verdict_raw) {
            v
        } else {
            corrupt_row = true;
            ValidationVerdict::Fail
        };
        let triaged_medium_low: Vec<TriagedFinding> =
            if let Ok(v) = serde_json::from_str(&triaged_raw) {
                v
            } else {
                corrupt_row = true;
                Vec::new()
            };
        let findings: Vec<String> = if let Ok(v) = serde_json::from_str(&findings_raw) {
            v
        } else {
            corrupt_row = true;
            Vec::new()
        };
        let parse_non_neg = |col: usize, corrupt: &mut bool| -> DbResult<u32> {
            let v: i64 = row.get(col)?;
            if let Ok(n) = u32::try_from(v) {
                Ok(n)
            } else {
                *corrupt = true;
                Ok(0)
            }
        };
        let round = parse_non_neg(4, &mut corrupt_row)?.max(1);
        let critical_count = parse_non_neg(6, &mut corrupt_row)?;
        let high_count = parse_non_neg(7, &mut corrupt_row)?;
        let medium_count = parse_non_neg(8, &mut corrupt_row)?;
        let low_count = parse_non_neg(9, &mut corrupt_row)?;

        if corrupt_row {
            verdict = ValidationVerdict::Fail;
        }
        let run = ValidationRun {
            id: row.get(0)?,
            task_id: row.get(1)?,
            session_id: row.get(2)?,
            kind,
            round,
            verdict,
            critical_count,
            high_count,
            medium_count,
            low_count,
            diff_sha: row.get(10)?,
            validator_model: row.get(11)?,
            systemic_root_cause: row.get(12)?,
            data_check_evidence: row.get(13)?,
            triaged_medium_low,
            findings,
            created_at: row.get(16)?,
        };
        Ok(sanitize_loaded_validation_run(run))
    }
}

pub(super) fn sanitize_loaded_validation_run(mut run: ValidationRun) -> ValidationRun {
    if run.verdict == ValidationVerdict::Pass
        && validate_validation_run_invariants(
            run.verdict,
            run.critical_count,
            run.high_count,
            run.medium_count,
            &run.findings,
            &run.triaged_medium_low,
        )
        .is_err()
    {
        run.verdict = ValidationVerdict::Fail;
    }
    run
}
