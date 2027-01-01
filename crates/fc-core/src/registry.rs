use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{FireclickHome, sanitize_slug};
use crate::error::CoreResult;
use crate::sessions::SessionArchive;
use crate::store::{KnowledgeStore, next_timestamp_rfc3339};

pub const PROJECT_REGISTRY_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRegistryEntry {
    pub project_id: String,
    pub slug: String,
    pub workspace_root: PathBuf,
    pub store_dir: PathBuf,
    pub is_git_repo: bool,
    pub active_entry_count: usize,
    pub open_task_count: usize,
    #[serde(default)]
    pub isolated: bool,
    pub last_active_at: String,
}

impl ProjectRegistryEntry {
    pub fn store_db_path(&self) -> PathBuf {
        self.store_dir.join("store.db")
    }

    pub fn sessions_db_path(&self) -> PathBuf {
        self.store_dir.join("sessions.db")
    }

    fn metadata_matches(&self, other: &Self) -> bool {
        self.project_id == other.project_id
            && self.slug == other.slug
            && self.workspace_root == other.workspace_root
            && self.store_dir == other.store_dir
            && self.is_git_repo == other.is_git_repo
            && self.active_entry_count == other.active_entry_count
            && self.open_task_count == other.open_task_count
            && self.isolated == other.isolated
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProjectResolveError {
    #[error(
        "project '{selector}' not found in registry (known projects: {})",
        format_known(known)
    )]
    NotFound {
        selector: String,
        known: Vec<String>,
    },
    #[error(
        "project selector '{selector}' is ambiguous; pass an exact project_id from: {}",
        candidates.join(", ")
    )]
    Ambiguous {
        selector: String,
        candidates: Vec<String>,
    },
    #[error(
        "project '{project_id}' is marked isolated and cannot be peeked from sibling workspaces"
    )]
    Isolated { project_id: String },
}

fn format_known(known: &[String]) -> String {
    if known.is_empty() {
        "none".to_string()
    } else {
        known.join(", ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRegistry {
    #[serde(default = "default_registry_version")]
    pub version: u32,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectRegistryEntry>,
}

const fn default_registry_version() -> u32 {
    PROJECT_REGISTRY_VERSION
}

impl Default for ProjectRegistry {
    fn default() -> Self {
        Self {
            version: PROJECT_REGISTRY_VERSION,
            projects: BTreeMap::new(),
        }
    }
}

impl ProjectRegistry {
    pub fn load(path: &Path) -> CoreResult<Self> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs_err::read_to_string(path)?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        let mut parsed: Self = serde_json::from_str(&raw)?;
        if parsed.version == 0 {
            parsed.version = PROJECT_REGISTRY_VERSION;
        }
        Ok(parsed)
    }

    pub fn load_or_default(path: &Path) -> Self {
        Self::load(path).unwrap_or_default()
    }

    /// Atomically persists the registry via temporary file + `sync_all` + rename.
    pub fn save(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs_err::create_dir_all(parent)?;
        }
        let payload = serde_json::to_vec_pretty(self)?;
        let tmp_path = path.with_extension(format!(
            "json.tmp.{}.{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        {
            let mut f = fs_err::File::create(&tmp_path)?;
            f.write_all(&payload)?;
            f.sync_all()?;
        }
        fs_err::rename(&tmp_path, path)?;
        Ok(())
    }

    /// Acquires an exclusive advisory lock alongside `path` (`registry.lock`), loads the
    /// current registry, runs `mutate`, and persists atomically if `mutate` reports `changed`.
    pub fn update_locked<T>(
        path: &Path,
        mutate: impl FnOnce(&mut Self) -> (T, bool),
    ) -> CoreResult<T> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs_err::create_dir_all(parent)?;
        }
        let lock_path = path.with_file_name("registry.lock");
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        lock_file.lock()?;
        let mut reg = Self::load_or_default(path);
        let (out, changed) = mutate(&mut reg);
        let save_res = if changed { reg.save(path) } else { Ok(()) };
        let _ = lock_file.unlock();
        save_res?;
        Ok(out)
    }

    /// Upserts `entry` only if missing or if any structural/count field changed.
    /// Returns `true` when mutated so callers can skip disk writes on steady-state hooks.
    pub fn upsert_if_changed(&mut self, entry: ProjectRegistryEntry) -> bool {
        if let Some(existing) = self.projects.get(&entry.project_id)
            && existing.metadata_matches(&entry)
        {
            return false;
        }
        self.projects.insert(entry.project_id.clone(), entry);
        true
    }

    /// Discovers existing per-project store directories under `~/.agents/fireclick/stores/`
    /// that are not yet present in `registry.json` (skipping the dedicated `user` store).
    /// Returns the number of newly registered projects.
    pub fn backfill_from_stores_dir(&mut self, stores_dir: &Path) -> usize {
        let Ok(rd) = fs_err::read_dir(stores_dir) else {
            return 0;
        };
        let mut added = 0usize;
        for dir_entry in rd.flatten() {
            let path = dir_entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name == "user" || name.starts_with('.') {
                continue;
            }
            if self.projects.contains_key(name) {
                continue;
            }
            let store_db = path.join("store.db");
            if !store_db.is_file() {
                continue;
            }
            let (active_entry_count, open_task_count, workspace_root, is_git_repo) =
                KnowledgeStore::open_read_only(&store_db).map_or(
                    (0, 0, PathBuf::new(), false),
                    |s| {
                        let ws_root = s
                            .get_meta("workspace.root")
                            .ok()
                            .flatten()
                            .as_deref()
                            .map_or_default(str_trim_to_pathbuf);
                        let is_git = s
                            .get_meta("workspace.is_git_repo")
                            .ok()
                            .flatten()
                            .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
                        (
                            s.active_entry_count().unwrap_or(0),
                            s.open_task_count().unwrap_or(0),
                            ws_root,
                            is_git,
                        )
                    },
                );
            if !workspace_root.as_os_str().is_empty() && is_dead_temp_dir(&workspace_root) {
                continue;
            }
            let slug = derive_slug_from_project_id(name);
            self.projects.insert(
                name.to_string(),
                ProjectRegistryEntry {
                    project_id: name.to_string(),
                    slug,
                    workspace_root,
                    store_dir: path,
                    is_git_repo,
                    active_entry_count,
                    open_task_count,
                    isolated: false,
                    last_active_at: next_timestamp_rfc3339(),
                },
            );
            added += 1;
        }
        added
    }

    /// Resolves a sibling project selector by exact `project_id`, exact case-insensitive `slug`,
    /// or workspace folder basename. Refuses `isolated: true` projects cleanly.
    pub fn resolve_project(
        &self,
        selector: &str,
    ) -> Result<&ProjectRegistryEntry, ProjectResolveError> {
        let trimmed = selector.trim();
        let norm = trimmed.to_ascii_lowercase();

        // 1. Exact project_id match.
        if let Some(found) = self.projects.get(trimmed).or_else(|| {
            self.projects
                .values()
                .find(|p| p.project_id.eq_ignore_ascii_case(trimmed))
        }) {
            if found.isolated {
                return Err(ProjectResolveError::Isolated {
                    project_id: found.project_id.clone(),
                });
            }
            return Ok(found);
        }

        // 2. Exact slug or workspace folder basename match.
        let mut matches: Vec<&ProjectRegistryEntry> = self
            .projects
            .values()
            .filter(|p| {
                p.slug.eq_ignore_ascii_case(&norm)
                    || p.workspace_root
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|b| b.eq_ignore_ascii_case(&norm))
            })
            .collect();

        // Prefer stores that actually contain data or an existing workspace root when multiple
        // historical stores share a slug (e.g. a pruned/empty worktree vs the active repo).
        if matches.len() > 1 {
            let non_empty: Vec<&ProjectRegistryEntry> = matches
                .iter()
                .copied()
                .filter(|p| p.active_entry_count > 0 || p.open_task_count > 0)
                .collect();
            if non_empty.len() == 1 {
                matches = non_empty;
            }
        }

        match matches.as_slice() {
            [only] => {
                if only.isolated {
                    Err(ProjectResolveError::Isolated {
                        project_id: only.project_id.clone(),
                    })
                } else {
                    Ok(only)
                }
            }
            [] => {
                let known: Vec<String> = self
                    .projects
                    .values()
                    .filter(|p| !p.isolated && (p.active_entry_count > 0 || p.open_task_count > 0))
                    .map(|p| p.slug.clone())
                    .take(12)
                    .collect();
                Err(ProjectResolveError::NotFound {
                    selector: trimmed.to_string(),
                    known,
                })
            }
            many => {
                let mut candidates: Vec<String> =
                    many.iter().map(|p| p.project_id.clone()).collect();
                candidates.sort();
                Err(ProjectResolveError::Ambiguous {
                    selector: trimmed.to_string(),
                    candidates,
                })
            }
        }
    }

    /// Returns non-isolated sibling projects with `active_entry_count > 0` and an existing `store.db`
    /// (excluding `current_project_id`), sorted deterministically by `project_id`.
    pub fn peekable_siblings(&self, current_project_id: &str) -> Vec<&ProjectRegistryEntry> {
        self.projects
            .values()
            .filter(|p| {
                p.project_id != current_project_id
                    && !p.isolated
                    && p.active_entry_count > 0
                    && p.store_db_path().is_file()
            })
            .collect()
    }
}

/// Derives a clean human slug from a `project_id` of the form `<slug>-<12hex>` (or returns the
/// sanitized ID as-is when no hex suffix is present).
pub fn derive_slug_from_project_id(project_id: &str) -> String {
    if let Some((prefix, suffix)) = project_id.rsplit_once('-')
        && !prefix.is_empty()
        && suffix.len() == 12
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return sanitize_slug(prefix);
    }
    sanitize_slug(project_id)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneEmptyReport {
    pub dry_run: bool,
    pub scanned_stores: usize,
    pub pruned_stores: Vec<String>,
    pub bytes_reclaimed: u64,
    pub skipped_with_sessions: usize,
    pub registry_pruned: usize,
}

/// Losslessly scans `~/.agents/fireclick/stores/*` (never touching `stores/user`) and identifies
/// or removes completely empty store directories (`0` entries, `0` tasks, `0` indexed docs, and `0`
/// archived sessions). Also cleans up dead `registry.json` entries whose store directory no longer
/// exists on disk.
pub fn prune_empty_stores(home: &FireclickHome, dry_run: bool) -> CoreResult<PruneEmptyReport> {
    let stores_dir = home.stores_dir();
    let mut scanned_stores = 0usize;
    let mut pruned_stores = Vec::new();
    let mut bytes_reclaimed = 0u64;
    let mut skipped_with_sessions = 0usize;

    if stores_dir.is_dir() {
        let mut entries: Vec<PathBuf> = fs_err::read_dir(&stores_dir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        entries.sort();

        for dir in entries {
            let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name == "user" || name.starts_with('.') {
                continue;
            }
            scanned_stores += 1;

            let (total_entries, total_tasks, total_docs) =
                inspect_store_totals(&dir.join("store.db"));
            let total_sessions = inspect_session_total(&dir.join("sessions.db"));

            if total_entries == 0 && total_tasks == 0 && total_docs == 0 {
                if total_sessions > 0 {
                    skipped_with_sessions += 1;
                    continue;
                }
                let dir_bytes = compute_dir_size(&dir);
                if !dry_run {
                    fs_err::remove_dir_all(&dir)?;
                }
                bytes_reclaimed = bytes_reclaimed.saturating_add(dir_bytes);
                pruned_stores.push(name.to_string());
            }
        }
    }

    let reg_path = home.registry_path();
    let registry_pruned = if reg_path.is_file() {
        ProjectRegistry::update_locked(&reg_path, |reg| {
            let before = reg.projects.len();
            reg.projects.retain(|id, e| {
                if pruned_stores.contains(id) || !e.store_dir.is_dir() {
                    return false;
                }
                let is_empty = e.active_entry_count == 0 && e.open_task_count == 0;
                !(is_empty
                    && (e.workspace_root.as_os_str().is_empty()
                        || is_dead_temp_dir(&e.workspace_root)))
            });
            let removed = before.saturating_sub(reg.projects.len());
            (removed, !dry_run && removed > 0)
        })?
    } else {
        0
    };

    Ok(PruneEmptyReport {
        dry_run,
        scanned_stores,
        pruned_stores,
        bytes_reclaimed,
        skipped_with_sessions,
        registry_pruned,
    })
}

fn inspect_store_totals(store_db: &Path) -> (usize, usize, usize) {
    if !store_db.is_file() {
        return (0, 0, 0);
    }
    let Ok(store) = KnowledgeStore::open_read_only(store_db) else {
        // Conservatively treat unreadable DBs as non-empty so pruning never drops active data.
        return (1, 0, 0);
    };
    let entries = store
        .conn
        .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get::<i64>(0))
        .ok()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(1);
    let tasks = store
        .conn
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get::<i64>(0))
        .ok()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let docs = store
        .conn
        .query_row("SELECT COUNT(*) FROM docs_files", [], |r| r.get::<i64>(0))
        .ok()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    (entries, tasks, docs)
}

fn inspect_session_total(sessions_db: &Path) -> usize {
    if !sessions_db.is_file() {
        return 0;
    }
    let Ok(archive) = SessionArchive::open_read_only(sessions_db) else {
        return 1;
    };
    archive.total_session_count().unwrap_or(1)
}

fn str_trim_to_pathbuf(s: &str) -> PathBuf {
    let t = s.trim();
    if t.is_empty() {
        PathBuf::new()
    } else {
        PathBuf::from(t)
    }
}

fn is_dead_temp_dir(path: &Path) -> bool {
    if path.exists() {
        return false;
    }
    let tmp = std::env::temp_dir();
    if path.starts_with(&tmp) {
        return true;
    }
    let s = path.to_string_lossy();
    s.starts_with("/tmp/") || s.starts_with("/var/folders/")
}

fn compute_dir_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = fs_err::read_dir(dir) else {
        return 0;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            total = total.saturating_add(compute_dir_size(&p));
        } else if let Ok(meta) = fs_err::metadata(&p) {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{NewSession, TurnInput};
    use crate::store::NewEntry;
    use crate::types::{Authority, EntryKind, ScopeRef};

    #[test]
    fn registry_save_load_resolve_isolation_backfill_and_prune_empty() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = FireclickHome::from_path(tmp.path().join("fc-home"));

        // 1. Seed user store (must NEVER be backfilled as sibling or pruned).
        let user_store = KnowledgeStore::open(&home.user_store_db_path()).expect("user store");
        let mut u_entry = NewEntry::new(
            ScopeRef::user(),
            EntryKind::Rule,
            Authority::HumanDecided,
            "Global rule",
            "Always use strict typing.",
        );
        u_entry.source_quote = Some("Always use strict typing.".to_string());
        user_store.record_entry(u_entry).expect("record user");
        drop(user_store);

        // 2. Seed active sibling store, isolated sibling store, empty scratch store, and session-only store.
        let alpha_dir = home.stores_dir().join("alpha-111111111111");
        let alpha_store = KnowledgeStore::open(&alpha_dir.join("store.db")).expect("alpha");
        alpha_store
            .record_entry(NewEntry::new(
                ScopeRef::project("alpha-111111111111"),
                EntryKind::Fact,
                Authority::AgentObserved,
                "Alpha API contract",
                "Uses v2 HMAC headers.",
            ))
            .expect("alpha entry");
        drop(alpha_store);

        let secret_dir = home.stores_dir().join("hr-secret-222222222222");
        let secret_store = KnowledgeStore::open(&secret_dir.join("store.db")).expect("secret");
        secret_store
            .record_entry(NewEntry::new(
                ScopeRef::project("hr-secret-222222222222"),
                EntryKind::Fact,
                Authority::AgentObserved,
                "Confidential HR note",
                "Payroll formula.",
            ))
            .expect("secret entry");
        drop(secret_store);

        let empty_dir = home.stores_dir().join("scratch-333333333333");
        let empty_store = KnowledgeStore::open(&empty_dir.join("store.db")).expect("empty");
        drop(empty_store);

        let sess_only_dir = home.stores_dir().join("scratch-444444444444");
        let sess_store = KnowledgeStore::open(&sess_only_dir.join("store.db")).expect("sess s");
        drop(sess_store);
        let sess_arch = SessionArchive::open(&sess_only_dir.join("sessions.db")).expect("sess a");
        sess_arch
            .ingest_session(
                NewSession::work("s1", "scratch-444444444444", "claude"),
                &[TurnInput::new("user", "keep my transcript")],
            )
            .expect("ingest");
        drop(sess_arch);

        // 3. Backfill + mark hr-secret isolated + test upsert_if_changed no-op.
        let mut reg = ProjectRegistry::default();
        let added = reg.backfill_from_stores_dir(&home.stores_dir());
        assert_eq!(added, 4, "must discover 4 project stores and skip user");
        assert!(!reg.projects.contains_key("user"));

        let mut sec_entry = reg
            .projects
            .get("hr-secret-222222222222")
            .expect("hr entry")
            .clone();
        sec_entry.isolated = true;
        assert!(reg.upsert_if_changed(sec_entry.clone()));
        assert!(!reg.upsert_if_changed(sec_entry));

        reg.save(&home.registry_path()).expect("save registry");
        let loaded = ProjectRegistry::load(&home.registry_path()).expect("load registry");

        assert_eq!(
            loaded
                .resolve_project("alpha")
                .expect("resolve alpha")
                .project_id,
            "alpha-111111111111"
        );
        assert!(matches!(
            loaded.resolve_project("hr-secret"),
            Err(ProjectResolveError::Isolated { .. })
        ));
        let sibs = loaded.peekable_siblings("current-000000000000");
        assert_eq!(sibs.len(), 1);
        assert_eq!(sibs[0].project_id, "alpha-111111111111");

        // 4. Dry-run prune_empty_stores leaves disk intact; apply removes ONLY empty scratch dir.
        let dry = prune_empty_stores(&home, true).expect("dry prune");
        assert_eq!(dry.pruned_stores, vec!["scratch-333333333333"]);
        assert_eq!(dry.skipped_with_sessions, 1);
        assert!(empty_dir.is_dir());

        let applied = prune_empty_stores(&home, false).expect("apply prune");
        assert_eq!(applied.pruned_stores, vec!["scratch-333333333333"]);
        assert_eq!(applied.skipped_with_sessions, 1);
        assert!(!empty_dir.exists());
        assert!(
            sess_only_dir.is_dir(),
            "session-bearing store must be preserved"
        );
        assert!(
            home.user_store_db_path().is_file(),
            "user store must never be pruned"
        );
    }

    #[test]
    fn backfill_recovers_workspace_meta_and_skips_dead_temp_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = FireclickHome::from_path(tmp.path().join("fc-home"));
        let live_ws = tmp.path().join("live-repo");
        std::fs::create_dir_all(&live_ws).expect("mkdir live ws");
        let dead_tmp_ws = std::env::temp_dir().join(format!(
            "fc-nonexistent-backfill-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dead_tmp_ws);

        let live_dir = home.stores_dir().join("live-aaaa11112222");
        let live_store = KnowledgeStore::open(&live_dir.join("store.db")).expect("open live");
        live_store
            .set_meta("workspace.root", &live_ws.to_string_lossy())
            .expect("set ws root");
        live_store
            .set_meta("workspace.is_git_repo", "true")
            .expect("set git");
        drop(live_store);

        let dead_dir = home.stores_dir().join("dead-bbbb33334444");
        let dead_store = KnowledgeStore::open(&dead_dir.join("store.db")).expect("open dead");
        dead_store
            .set_meta("workspace.root", &dead_tmp_ws.to_string_lossy())
            .expect("set dead root");
        drop(dead_store);

        let mut reg = ProjectRegistry::default();
        let added = reg.backfill_from_stores_dir(&home.stores_dir());
        assert_eq!(
            added, 1,
            "should backfill live store and skip dead temp store"
        );
        let live_entry = reg.projects.get("live-aaaa11112222").expect("live entry");
        assert_eq!(live_entry.workspace_root, live_ws);
        assert!(live_entry.is_git_repo);
        assert!(!reg.projects.contains_key("dead-bbbb33334444"));
    }

    #[test]
    fn update_locked_serializes_concurrent_updates() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let reg_path = tmp.path().join("registry.json");
        std::thread::scope(|scope| {
            for i in 0..8usize {
                let p = &reg_path;
                scope.spawn(move || {
                    let id = format!("proj-{i}-00000000000{i}");
                    ProjectRegistry::update_locked(p, |reg| {
                        let entry = ProjectRegistryEntry {
                            project_id: id.clone(),
                            slug: format!("proj-{i}"),
                            workspace_root: PathBuf::from(format!("/work/proj-{i}")),
                            store_dir: PathBuf::from(format!("/stores/{id}")),
                            is_git_repo: true,
                            active_entry_count: i,
                            open_task_count: 0,
                            isolated: false,
                            last_active_at: next_timestamp_rfc3339(),
                        };
                        let changed = reg.upsert_if_changed(entry);
                        ((), changed)
                    })
                    .expect("update_locked");
                });
            }
        });
        let loaded = ProjectRegistry::load(&reg_path).expect("load");
        assert_eq!(loaded.projects.len(), 8);
    }
}
