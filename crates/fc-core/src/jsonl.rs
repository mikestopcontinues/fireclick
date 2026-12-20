use std::io::Write;
use std::path::Path;

use crate::fc_params as params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, CoreResult};
use crate::store::{KnowledgeStore, upsert_entry_in_tx};
use crate::tasks::upsert_task_in_tx;
use crate::types::{Entry, TaskRecord};

pub const META_LAST_JSONL_SHA256: &str = "last_jsonl_sha256";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum JsonlRecord {
    Entry(Entry),
    Task(TaskRecord),
}

impl JsonlRecord {
    pub fn sort_key(&self) -> (u8, &str) {
        match self {
            Self::Entry(e) => (0, e.id.as_str()),
            Self::Task(t) => (1, t.id.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonlExportReport {
    pub entries_written: usize,
    pub tasks_written: usize,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonlSyncReport {
    pub changed: bool,
    pub entries_upserted: usize,
    pub tasks_upserted: usize,
    pub embeddings_preserved: usize,
    pub sha256: Option<String>,
}

/// Clobber-proof concurrent peer export: if `path` changed on disk since `meta.last_jsonl_sha256`
/// (e.g., an external Intake/Sourcing Peer or sibling worktree appended records), merges any
/// missing or newer (`file.updated_at > db.updated_at`) records into `store` inside a transaction
/// before writing out the combined sorted `entries.jsonl`.
pub fn merge_and_export_jsonl(
    store: &KnowledgeStore,
    path: &Path,
) -> CoreResult<JsonlExportReport> {
    if path.is_file()
        && let Ok(raw_bytes) = std::fs::read(path)
    {
        let disk_sha = sha256_hex(&raw_bytes);
        if store.get_meta(META_LAST_JSONL_SHA256)?.as_deref() != Some(disk_sha.as_str())
            && let Ok(text) = String::from_utf8(raw_bytes)
        {
            let mut file_entries = Vec::new();
            let mut file_tasks = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(rec) = serde_json::from_str::<JsonlRecord>(trimmed) {
                    match rec {
                        JsonlRecord::Entry(e) => file_entries.push(e),
                        JsonlRecord::Task(t) => file_tasks.push(t),
                    }
                }
            }
            if !file_entries.is_empty() || !file_tasks.is_empty() {
                let tx = store.savepoint()?;
                for entry in &file_entries {
                    let db_ts: Option<String> = tx
                        .query_row(
                            "SELECT updated_at FROM entries WHERE id = ?1",
                            params![entry.id],
                            |r| r.get(0),
                        )
                        .ok();
                    if db_ts
                        .as_deref()
                        .is_none_or(|ts| entry.updated_at.as_str() > ts)
                    {
                        let _ = upsert_entry_in_tx(&tx, entry, true)?;
                    }
                }
                for task in &file_tasks {
                    let db_ts: Option<String> = tx
                        .query_row(
                            "SELECT updated_at FROM tasks WHERE id = ?1",
                            params![task.id],
                            |r| r.get(0),
                        )
                        .ok();
                    if db_ts
                        .as_deref()
                        .is_none_or(|ts| task.updated_at.as_str() > ts)
                    {
                        upsert_task_in_tx(&tx, task, None)?;
                    }
                }
                tx.commit()?;
            }
        }
    }
    export_jsonl(store, path)
}

/// Writes all entries and tasks sorted deterministically by `(record_kind_order, id)`, one compact JSON line per record,
/// atomically via temporary file + rename, and updates `meta.last_jsonl_sha256`.
pub fn export_jsonl(store: &KnowledgeStore, path: &Path) -> CoreResult<JsonlExportReport> {
    let entries = store.list_all_entries()?;
    let tasks = store.list_all_tasks()?;

    let entries_written = entries.len();
    let tasks_written = tasks.len();

    let mut records: Vec<JsonlRecord> = Vec::with_capacity(entries_written + tasks_written);
    records.extend(entries.into_iter().map(JsonlRecord::Entry));
    records.extend(tasks.into_iter().map(JsonlRecord::Task));
    records.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));

    let mut payload = Vec::new();
    for rec in &records {
        let line = serde_json::to_string(rec)?;
        payload.extend_from_slice(line.as_bytes());
        payload.push(b'\n');
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("entries.jsonl");
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp.{}.{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));

    {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp_path, path)?;

    let sha256 = sha256_hex(&payload);
    store.set_meta(META_LAST_JSONL_SHA256, &sha256)?;

    Ok(JsonlExportReport {
        entries_written,
        tasks_written,
        sha256,
    })
}

/// If `path` exists and its SHA-256 differs from `meta.last_jsonl_sha256`, idempotently upserts entries & tasks
/// while preserving existing embeddings for entries whose text did not change.
pub fn sync_from_jsonl_if_changed(
    store: &KnowledgeStore,
    path: &Path,
) -> CoreResult<JsonlSyncReport> {
    if !path.is_file() {
        return Ok(JsonlSyncReport {
            changed: false,
            entries_upserted: 0,
            tasks_upserted: 0,
            embeddings_preserved: 0,
            sha256: None,
        });
    }

    let raw_bytes = std::fs::read(path)?;
    let current_sha = sha256_hex(&raw_bytes);
    if store.get_meta(META_LAST_JSONL_SHA256)?.as_deref() == Some(current_sha.as_str()) {
        return Ok(JsonlSyncReport {
            changed: false,
            entries_upserted: 0,
            tasks_upserted: 0,
            embeddings_preserved: 0,
            sha256: Some(current_sha),
        });
    }

    let text = String::from_utf8(raw_bytes).map_err(|e| {
        CoreError::InvalidArgument(format!("entries.jsonl is not valid UTF-8: {e}"))
    })?;

    let mut parsed_entries = Vec::new();
    let mut parsed_tasks = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: JsonlRecord = serde_json::from_str(trimmed).map_err(|e| {
            CoreError::InvalidArgument(format!("invalid JSONL record at line {}: {e}", idx + 1))
        })?;
        match rec {
            JsonlRecord::Entry(e) => parsed_entries.push(e),
            JsonlRecord::Task(t) => parsed_tasks.push(t),
        }
    }

    let tx = store.savepoint()?;
    let mut embeddings_preserved = 0usize;

    for entry in &parsed_entries {
        let had_embeddings: i64 = tx.query_row(
            "SELECT COUNT(*) FROM embeddings WHERE entry_id = ?1",
            params![entry.id],
            |r| r.get(0),
        )?;
        let content_unchanged = upsert_entry_in_tx(&tx, entry, true)?;
        if had_embeddings > 0 && content_unchanged {
            embeddings_preserved += usize::try_from(had_embeddings).unwrap_or(0);
        }
    }

    for task in &parsed_tasks {
        upsert_task_in_tx(&tx, task, None)?;
    }

    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![META_LAST_JSONL_SHA256, current_sha],
    )?;
    tx.commit()?;

    Ok(JsonlSyncReport {
        changed: true,
        entries_upserted: parsed_entries.len(),
        tasks_upserted: parsed_tasks.len(),
        embeddings_preserved,
        sha256: Some(current_sha),
    })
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
