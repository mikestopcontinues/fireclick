use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs_err as fs;

static TMP_FILE_NONCE: AtomicU64 = AtomicU64::new(0);

/// RAII temporary-file cleanup guard ensuring no partial temp file ever leaks on `?` errors.
struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or_else(|| Path::new(""))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }

    fn disarm_take(&mut self) -> PathBuf {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}
use crate::util::{
    encode_hex_lower, sha256_hex_bytes as sha256_hex, split_yaml_frontmatter,
    truncate_chars_ellipsis as truncate_chars,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{
    ProjectionConfig, ProjectionFormat, sanitize_projection_dir_prefix, sanitize_slug,
    short_sha256_hex,
};
use crate::error::{CoreError, CoreResult};
use crate::fc_params as params;
use crate::store::{BriefRequest, KnowledgeStore, compare_timestamps_rfc3339, upsert_entry_in_tx};
use crate::tasks::upsert_task_in_tx;
use crate::types::{Entry, EntryStatus, Layer, ScopeKind, TaskRecord};

pub const META_LAST_JSONL_SHA256: &str = "last_jsonl_sha256";
pub const META_JSONL_BASELINE: &str = "projection.jsonl.baseline.v1";
pub const META_LAST_MD_PROJECTION_SHA256: &str = "last_md_projection_sha256";
pub const META_MD_PROJECTION_MANIFEST: &str = "projection.markdown.manifest.v3";

fn destination_meta_key(prefix: &str, canonical_dest: &Path) -> String {
    format!(
        "{prefix}.{}",
        short_sha256_hex(&canonical_dest.to_string_lossy())
    )
}

fn md_manifest_meta_key(target_dir: &Path) -> String {
    destination_meta_key(META_MD_PROJECTION_MANIFEST, target_dir)
}

fn md_digest_meta_key(target_dir: &Path) -> String {
    destination_meta_key(META_LAST_MD_PROJECTION_SHA256, target_dir)
}

fn jsonl_digest_meta_key(path: &Path) -> String {
    let norm = canonicalize_parent_plus_name(path);
    destination_meta_key(META_LAST_JSONL_SHA256, &norm)
}

fn jsonl_baseline_meta_key(path: &Path) -> String {
    let norm = canonicalize_parent_plus_name(path);
    destination_meta_key(META_JSONL_BASELINE, &norm)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct JsonlDestinationBaseline {
    #[serde(default)]
    entries: BTreeMap<String, String>,
    #[serde(default)]
    tasks: BTreeMap<String, String>,
}

fn canonicalize_parent_plus_name(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionImportReport {
    pub format: ProjectionFormat,
    pub dir: String,
    pub changed: bool,
    pub entries_imported: usize,
    pub tasks_imported: usize,
    pub human_edits_imported: usize,
    pub human_withdrawals_imported: usize,
    pub embeddings_preserved: usize,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionExportReport {
    pub format: ProjectionFormat,
    pub dir: String,
    pub entries_written: usize,
    pub tasks_written: usize,
    pub files_pruned: usize,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionSyncReport {
    pub format: ProjectionFormat,
    pub dir: String,
    pub imported: ProjectionImportReport,
    pub exported: ProjectionExportReport,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct MarkdownManifest {
    #[serde(default = "default_manifest_version")]
    version: u32,
    #[serde(default)]
    top_level_files: BTreeMap<String, String>,
    #[serde(default)]
    files: BTreeMap<String, ManifestFileEntry>,
    /// Previously owned filenames being replaced (renamed or withdrawn) whose filesystem unlink
    /// has not yet completed. Retained in SQLite BEFORE writing replacement files and cleared
    /// ONLY AFTER verified removal (R4-M4).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    retiring_files: BTreeMap<String, ManifestFileEntry>,
    /// Write-ahead publication intent recorded in SQLite BEFORE atomic file replacement so a
    /// crash between filesystem rename and post-write manifest commit is recovered cleanly on
    /// the next sync without losing ownership (R4-M4).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_publishes: BTreeMap<String, PendingPublishEntry>,
}

const fn default_manifest_version() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PendingPublishKind {
    Entry,
    TopLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingPublishEntry {
    kind: PendingPublishKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    entry_id: Option<String>,
    expected_file_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_content_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_sqlite_state_sha256: Option<String>,
    /// Previous owned entry metadata (e.g. when reclaiming a retiring filename or updating an
    /// active file) so failure/crash recovery NEVER orphans the surviving prior bytes (R5-M9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_entry: Option<ManifestFileEntry>,
    /// Previous owned top-level hash (`brief.md`/`index.md`) for recovery if old bytes survived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_top_level_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ManifestFileEntry {
    entry_id: String,
    file_sha256: String,
    content_sha256: String,
    /// Full canonical SQLite entry state hash (covering status, authority, open_decision,
    /// source_quote, kind, tags, anchors, links, title, body, updated_at) so metadata-only
    /// SQLite mutations (such as answering a decision without changing body text) are ALWAYS
    /// caught by 3-way Markdown conflict detection (R5-H5).
    #[serde(default)]
    sqlite_state_sha256: String,
}

/// Pluggable projection seam synchronizing a `KnowledgeStore` with a workspace directory
/// using a single configured format (`none` | `jsonl` | `markdown`) and destination directory.
pub trait ProjectionAdapter {
    fn format(&self) -> ProjectionFormat;
    fn dir(&self) -> &str;

    fn import_if_changed(
        &self,
        store: &mut KnowledgeStore,
        workspace_root: &Path,
    ) -> CoreResult<ProjectionImportReport>;

    fn export(
        &self,
        store: &KnowledgeStore,
        workspace_root: &Path,
    ) -> CoreResult<ProjectionExportReport>;

    fn sync(
        &self,
        store: &mut KnowledgeStore,
        workspace_root: &Path,
    ) -> CoreResult<ProjectionSyncReport> {
        let imported = self.import_if_changed(store, workspace_root)?;
        let exported = self.export(store, workspace_root)?;
        Ok(ProjectionSyncReport {
            format: self.format(),
            dir: self.dir().to_string(),
            imported,
            exported,
        })
    }
}

pub fn projection_for_config(cfg: &ProjectionConfig) -> Box<dyn ProjectionAdapter> {
    let clean_dir =
        sanitize_projection_dir_prefix(&cfg.dir).unwrap_or_else(|| ".fireclick".to_string());
    match cfg.format {
        ProjectionFormat::None => Box::new(NoopProjection { dir: clean_dir }),
        ProjectionFormat::Jsonl => Box::new(JsonlProjection { dir: clean_dir }),
        ProjectionFormat::Markdown => Box::new(MarkdownProjection {
            dir: clean_dir,
            max_brief_tokens: 1_200,
        }),
    }
}

pub struct NoopProjection {
    pub dir: String,
}

impl ProjectionAdapter for NoopProjection {
    fn format(&self) -> ProjectionFormat {
        ProjectionFormat::None
    }

    fn dir(&self) -> &str {
        &self.dir
    }

    fn import_if_changed(
        &self,
        _store: &mut KnowledgeStore,
        _workspace_root: &Path,
    ) -> CoreResult<ProjectionImportReport> {
        Ok(ProjectionImportReport {
            format: ProjectionFormat::None,
            dir: self.dir.clone(),
            ..ProjectionImportReport::default()
        })
    }

    fn export(
        &self,
        _store: &KnowledgeStore,
        _workspace_root: &Path,
    ) -> CoreResult<ProjectionExportReport> {
        Ok(ProjectionExportReport {
            format: ProjectionFormat::None,
            dir: self.dir.clone(),
            ..ProjectionExportReport::default()
        })
    }
}

pub struct JsonlProjection {
    pub dir: String,
}

impl JsonlProjection {
    fn safe_entries_path(&self, workspace_root: &Path) -> CoreResult<PathBuf> {
        let clean_dir = sanitize_projection_dir_prefix(&self.dir).ok_or_else(|| {
            CoreError::Config(format!("invalid projection directory '{}'", self.dir))
        })?;
        let canonical_root = canonical_workspace_root(workspace_root)?;
        let rel = format!("{clean_dir}/entries.jsonl");
        ensure_no_symlinks_under_root(&canonical_root, &rel)?;
        Ok(canonical_root.join(rel))
    }
}

impl ProjectionAdapter for JsonlProjection {
    fn format(&self) -> ProjectionFormat {
        ProjectionFormat::Jsonl
    }

    fn dir(&self) -> &str {
        &self.dir
    }

    fn import_if_changed(
        &self,
        store: &mut KnowledgeStore,
        workspace_root: &Path,
    ) -> CoreResult<ProjectionImportReport> {
        let path = self.safe_entries_path(workspace_root)?;
        let rep = sync_from_jsonl_if_changed(store, &path)?;
        Ok(ProjectionImportReport {
            format: ProjectionFormat::Jsonl,
            dir: self.dir.clone(),
            changed: rep.changed,
            entries_imported: rep.entries_upserted,
            tasks_imported: rep.tasks_upserted,
            human_edits_imported: 0,
            human_withdrawals_imported: 0,
            embeddings_preserved: rep.embeddings_preserved,
            sha256: rep.sha256,
        })
    }

    fn export(
        &self,
        store: &KnowledgeStore,
        workspace_root: &Path,
    ) -> CoreResult<ProjectionExportReport> {
        let path = self.safe_entries_path(workspace_root)?;
        let canonical_root = canonical_workspace_root(workspace_root)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
            let clean_dir = sanitize_projection_dir_prefix(&self.dir).ok_or_else(|| {
                CoreError::Config(format!("invalid projection directory '{}'", self.dir))
            })?;
            ensure_no_symlinks_under_root(&canonical_root, &format!("{clean_dir}/entries.jsonl"))?;
            let canon_parent = fs::canonicalize(parent)?;
            if !canon_parent.starts_with(&canonical_root) {
                return Err(CoreError::PermissionDenied(format!(
                    "projection directory '{clean_dir}' escapes workspace root via symlink"
                )));
            }
        }
        let rep = merge_and_export_jsonl(store, &path)?;
        Ok(ProjectionExportReport {
            format: ProjectionFormat::Jsonl,
            dir: self.dir.clone(),
            entries_written: rep.entries_written,
            tasks_written: rep.tasks_written,
            files_pruned: 0,
            sha256: Some(rep.sha256),
        })
    }
}

pub struct MarkdownProjection {
    pub dir: String,
    pub max_brief_tokens: usize,
}

enum PlannedMdImport {
    Withdraw {
        file_name: String,
        entry_id: String,
        file_sha: String,
        expected_baseline_content_sha: String,
        expected_baseline_sqlite_sha: String,
        from_retiring: bool,
    },
    ReconcileFormatting {
        file_name: String,
        entry_id: String,
        file_sha: String,
        from_retiring: bool,
    },
    ReconcileConverged {
        file_name: String,
        entry_id: String,
        file_sha: String,
        content_sha: String,
        expected_baseline_content_sha: String,
        expected_baseline_sqlite_sha: String,
        from_retiring: bool,
    },
    BackfillSqliteState {
        file_name: String,
        entry_id: String,
        expected_baseline_content_sha: String,
        from_retiring: bool,
    },
    PruneMissingRetiring {
        file_name: String,
        entry_id: String,
    },
    HumanEdit {
        file_name: String,
        entry_id: String,
        title: String,
        body: String,
        quote: String,
        file_sha: String,
        content_sha: String,
        expected_baseline_content_sha: String,
        expected_baseline_sqlite_sha: String,
        from_retiring: bool,
    },
}

impl MarkdownProjection {
    fn export_with_hook<F>(
        &self,
        store: &KnowledgeStore,
        workspace_root: &Path,
        mut before_publish: F,
    ) -> CoreResult<ProjectionExportReport>
    where
        F: FnMut(&str) -> CoreResult<()>,
    {
        let clean_dir = sanitize_projection_dir_prefix(&self.dir).ok_or_else(|| {
            CoreError::Config(format!("invalid projection directory '{}'", self.dir))
        })?;
        let canonical_root = canonical_workspace_root(workspace_root)?;
        let target_dir = canonical_root.join(&clean_dir);
        let entries_dir = target_dir.join("entries");
        let manifest_key = md_manifest_meta_key(&target_dir);
        let digest_key = md_digest_meta_key(&target_dir);

        // Validate destination-scoped SQLite manifest BEFORE inspecting destination dirs/symlinks.
        let mut prev_manifest = load_and_validate_markdown_manifest(store, &manifest_key)?;

        ensure_no_symlinks_under_root(&canonical_root, &clean_dir)?;
        let entries_rel = format!("{clean_dir}/entries");
        ensure_no_symlinks_under_root(&canonical_root, &entries_rel)?;
        ensure_no_symlinks_under_root(&canonical_root, &format!("{clean_dir}/brief.md"))?;
        ensure_no_symlinks_under_root(&canonical_root, &format!("{clean_dir}/index.md"))?;

        if reconcile_pending_publishes(&mut prev_manifest, &target_dir, &entries_dir)? {
            save_markdown_manifest(store, &manifest_key, &prev_manifest)?;
        }

        // R3-H4 + R4-M5: Refuse overwriting pre-existing unowned OR human-modified top-level
        // `brief.md` / `index.md` BEFORE creating directories or publishing any file.
        for top_name in ["brief.md", "index.md"] {
            let top_path = target_dir.join(top_name);
            if top_path.exists() {
                if !top_path.is_file() {
                    return Err(CoreError::InvalidArgument(format!(
                        "projection collision: '{clean_dir}/{top_name}' exists and is not a regular file"
                    )));
                }
                if let Some(expected_sha) = prev_manifest.top_level_files.get(top_name) {
                    let disk_bytes = fs::read(&top_path)?;
                    let disk_sha = sha256_hex(&disk_bytes);
                    if &disk_sha != expected_sha {
                        return Err(CoreError::InvalidArgument(format!(
                            "projection conflict: '{clean_dir}/{top_name}' was modified on disk since last sync; move or restore it before exporting"
                        )));
                    }
                } else {
                    return Err(CoreError::InvalidArgument(format!(
                        "projection collision: refusing to overwrite pre-existing unowned '{clean_dir}/{top_name}'; move or back it up before selecting '{clean_dir}' as a Markdown projection destination"
                    )));
                }
            }
        }

        // Exclude user-scoped entries at the exporter boundary as defense-in-depth.
        let active_entries: Vec<Entry> = store
            .list_active_entries()?
            .into_iter()
            .filter(|e| e.scope.kind != ScopeKind::User)
            .collect();

        // Pre-flight conflict & rebuild safety check BEFORE mutating the filesystem!
        let mut unaccounted_files: BTreeMap<String, ManifestFileEntry> = BTreeMap::new();
        if entries_dir.is_dir() {
            let canonical_entries_pre = fs::canonicalize(&entries_dir)?;
            if !canonical_entries_pre.starts_with(&canonical_root) {
                return Err(CoreError::PermissionDenied(format!(
                    "projection directory '{clean_dir}' escapes workspace root via symlink"
                )));
            }
            for (file_name, m_entry) in prev_manifest
                .files
                .iter()
                .chain(prev_manifest.retiring_files.iter())
            {
                validate_managed_md_filename(file_name)?;
                let candidate = entries_dir.join(file_name);
                if std::fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Err(CoreError::PermissionDenied(format!(
                        "refusing symlink '{entries_rel}/{file_name}' inside projection entries"
                    )));
                }
                if candidate.exists() {
                    let canon_parent =
                        fs::canonicalize(candidate.parent().unwrap_or(&entries_dir))?;
                    if canon_parent != canonical_entries_pre {
                        return Err(CoreError::PermissionDenied(format!(
                            "managed projection file '{entries_rel}/{file_name}' escapes entries directory"
                        )));
                    }
                    if candidate.is_file() {
                        let disk_bytes = fs::read(&candidate)?;
                        let disk_sha = sha256_hex(&disk_bytes);
                        if disk_sha != m_entry.file_sha256 {
                            return Err(CoreError::InvalidArgument(format!(
                                "projection conflict: '{entries_rel}/{file_name}' was modified on disk since last sync; import changes before exporting"
                            )));
                        }
                        if prev_manifest.files.contains_key(file_name)
                            && store.get_entry(&m_entry.entry_id)?.is_none()
                        {
                            unaccounted_files.insert(file_name.clone(), m_entry.clone());
                        }
                    }
                }
            }
        }
        if active_entries.is_empty() && !unaccounted_files.is_empty() {
            return Err(CoreError::InvalidArgument(
                "refusing to prune existing Markdown projection files against an empty/rebuilt store"
                    .to_string(),
            ));
        }

        fs::create_dir_all(&entries_dir)?;
        ensure_no_symlinks_under_root(&canonical_root, &entries_rel)?;
        let canonical_target = fs::canonicalize(&target_dir)?;
        let canonical_entries = fs::canonicalize(&entries_dir)?;
        if !canonical_target.starts_with(&canonical_root)
            || !canonical_entries.starts_with(&canonical_target)
        {
            return Err(CoreError::PermissionDenied(format!(
                "projection directory '{clean_dir}' escapes workspace root via symlink"
            )));
        }

        // Map existing manifest ownership (`file_name -> entry_id`) to keep filenames stable.
        let mut prev_owner_by_file: HashMap<&str, &str> = HashMap::new();
        for (fname, m) in &prev_manifest.files {
            prev_owner_by_file.insert(fname.as_str(), m.entry_id.as_str());
        }
        for (fname, m) in &prev_manifest.retiring_files {
            prev_owner_by_file
                .entry(fname.as_str())
                .or_insert(m.entry_id.as_str());
        }

        let mut slug_counts: HashMap<String, usize> = HashMap::new();
        for entry in &active_entries {
            *slug_counts.entry(sanitize_slug(&entry.title)).or_insert(0) += 1;
        }

        // R3-M8 + R4-M4: Write-ahead publication intent + explicit `retiring_files` tracking.
        // Prior filenames for renamed entries are moved into `retiring_files` (never dropped
        // before verified `fs::remove_file`), and each target file's expected SHA-256 is recorded
        // in `pending_publishes` BEFORE calling `write_atomic_bytes`.
        let mut working_manifest = prev_manifest.clone();
        let mut next_active_files: BTreeMap<String, ManifestFileEntry> = BTreeMap::new();
        let mut claimed_files = BTreeSet::new();
        for u_file in unaccounted_files.keys() {
            claimed_files.insert(u_file.clone());
        }
        let mut rendered_links: Vec<(String, String)> = Vec::new();
        let mut entries_written = 0usize;

        for entry in &active_entries {
            let base_slug = sanitize_slug(&entry.title);
            let preferred_stem = if slug_counts.get(&base_slug).copied().unwrap_or(0) == 1
                && !matches!(
                    base_slug.as_str(),
                    "index" | "_index" | "brief" | "l0-brief"
                ) {
                base_slug.clone()
            } else {
                format!("{base_slug}-{}", &short_sha256_hex(&entry.id)[..8])
            };

            let file_name = allocate_non_colliding_entry_filename(
                &entries_dir,
                &preferred_stem,
                &entry.id,
                &prev_owner_by_file,
                &claimed_files,
            )?;
            validate_managed_md_filename(&file_name)?;
            claimed_files.insert(file_name.clone());

            let file_rel = format!("{entries_rel}/{file_name}");
            ensure_no_symlinks_under_root(&canonical_root, &file_rel)?;

            rendered_links.push((
                format!("entries/{file_name}"),
                entry.title.replace(['[', ']'], ""),
            ));

            let rendered = format_projected_entry_markdown(entry);
            let expected_bytes = normalize_text_bytes(&rendered);
            let expected_file_sha = sha256_hex(&expected_bytes);
            let expected_content_sha = projected_content_sha256(&entry.title, &entry.body);
            let expected_sqlite_sha = canonical_entry_sha256(entry)?;

            // Capture any prior manifest record at `file_name` for crash/rollback recovery, while
            // ONLY trusting a disk preimage SHA when `file_name` currently exists on disk AND is
            // already owned by THIS exact `entry.id` (R5-H7 + R5-M9 + R6-M6: never pass another
            // entry's stale retiring hash or a deleted file's hash as `Some(prev_sha)`).
            let full_path = entries_dir.join(&file_name);
            let previous_entry_at_target: Option<ManifestFileEntry> = working_manifest
                .files
                .get(&file_name)
                .cloned()
                .or_else(|| working_manifest.retiring_files.get(&file_name).cloned());
            let expected_preimage_sha = previous_entry_at_target
                .as_ref()
                .filter(|m| m.entry_id == entry.id && full_path.exists())
                .map(|m| m.file_sha256.clone());

            // Move any prior DIFFERENT filename owned by this entry into `retiring_files` instead of dropping it.
            // Keep any existing `retiring_files[file_name]` intact until AFTER publication succeeds (R5-M9),
            // and keep `old_aliases` so a failed publish cleanly restores them back into `working_manifest.files` (R6-H4)!
            let old_aliases: Vec<(String, ManifestFileEntry)> = working_manifest
                .files
                .iter()
                .filter(|(k, v)| k.as_str() != file_name.as_str() && v.entry_id == entry.id)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (old_name, old_meta) in &old_aliases {
                working_manifest.files.remove(old_name);
                working_manifest
                    .retiring_files
                    .insert(old_name.clone(), old_meta.clone());
            }

            // Persist write-ahead intent BEFORE filesystem mutation, retaining `previous_entry`
            // so failure/crash recovery can never lose ownership of surviving bytes (R4-M4 + R5-M9).
            working_manifest.pending_publishes.insert(
                file_name.clone(),
                PendingPublishEntry {
                    kind: PendingPublishKind::Entry,
                    entry_id: Some(entry.id.clone()),
                    expected_file_sha256: expected_file_sha.clone(),
                    expected_content_sha256: Some(expected_content_sha.clone()),
                    expected_sqlite_state_sha256: Some(expected_sqlite_sha.clone()),
                    previous_entry: previous_entry_at_target,
                    previous_top_level_sha256: None,
                },
            );
            save_markdown_manifest(store, &manifest_key, &working_manifest)?;

            let rollback_failed_publish = |manifest: &mut MarkdownManifest| {
                manifest.pending_publishes.remove(&file_name);
                for (old_name, old_meta) in &old_aliases {
                    manifest.retiring_files.remove(old_name);
                    manifest.files.insert(old_name.clone(), old_meta.clone());
                }
                let _ = save_markdown_manifest(store, &manifest_key, manifest);
            };

            if let Err(err) = before_publish(&file_name) {
                rollback_failed_publish(&mut working_manifest);
                return Err(err);
            }

            if let Err(err) = publish_guarded_file(
                &full_path,
                expected_preimage_sha.as_deref(),
                &expected_bytes,
                &file_rel,
            ) {
                rollback_failed_publish(&mut working_manifest);
                return Err(err);
            }

            let m_entry = ManifestFileEntry {
                entry_id: entry.id.clone(),
                file_sha256: expected_file_sha,
                content_sha256: expected_content_sha,
                sqlite_state_sha256: expected_sqlite_sha,
            };
            working_manifest.pending_publishes.remove(&file_name);
            working_manifest.retiring_files.remove(&file_name);
            working_manifest
                .files
                .insert(file_name.clone(), m_entry.clone());
            save_markdown_manifest(store, &manifest_key, &working_manifest)?;
            next_active_files.insert(file_name, m_entry);
            entries_written += 1;
        }

        // Manifest-strict, tombstone-verified pruning: ONLY remove files previously generated by
        // fireclick when SQLite explicitly confirms the entry is withdrawn, superseded, or renamed
        // to another filename — NEVER pruning files whose ID is unknown/missing from a rebuilt DB.
        let mut files_pruned = 0usize;
        let next_active_ids: BTreeSet<String> = next_active_files
            .values()
            .map(|m| m.entry_id.clone())
            .collect();
        let mut final_files = next_active_files;
        let mut prune_candidates: BTreeMap<String, ManifestFileEntry> = BTreeMap::new();
        for (old_file, old_meta) in &prev_manifest.files {
            if !final_files.contains_key(old_file) {
                prune_candidates.insert(old_file.clone(), old_meta.clone());
            }
        }
        for (ret_file, ret_meta) in &working_manifest.retiring_files {
            if !final_files.contains_key(ret_file) {
                prune_candidates
                    .entry(ret_file.clone())
                    .or_insert_with(|| ret_meta.clone());
            }
        }

        let mut remaining_retiring: BTreeMap<String, ManifestFileEntry> = BTreeMap::new();
        for (old_file, old_meta) in prune_candidates {
            if unaccounted_files.contains_key(&old_file) {
                final_files.insert(old_file, old_meta);
                continue;
            }
            validate_managed_md_filename(&old_file)?;
            let authorized_to_prune = match store.get_entry(&old_meta.entry_id)? {
                Some(existing)
                    if matches!(
                        existing.status,
                        EntryStatus::Withdrawn | EntryStatus::Superseded
                    ) =>
                {
                    true
                }
                Some(_) if next_active_ids.contains(old_meta.entry_id.as_str()) => true,
                _ => false,
            };
            if !authorized_to_prune {
                if final_files
                    .values()
                    .any(|m| m.entry_id == old_meta.entry_id)
                {
                    remaining_retiring.insert(old_file, old_meta);
                } else {
                    final_files.insert(old_file, old_meta);
                }
                continue;
            }

            let path = entries_dir.join(&old_file);
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                remaining_retiring.insert(old_file, old_meta);
                continue;
            }
            if path.is_file() {
                let canon_parent = fs::canonicalize(path.parent().unwrap_or(&entries_dir))?;
                if canon_parent != canonical_entries {
                    return Err(CoreError::PermissionDenied(format!(
                        "refusing to unlink path escaping entries directory: '{old_file}'"
                    )));
                }
                let disk_bytes = fs::read(&path)?;
                if sha256_hex(&disk_bytes) == old_meta.file_sha256 {
                    fs::remove_file(&path)?;
                    files_pruned += 1;
                } else {
                    // Preserve ownership if modified concurrently so we never silently orphan or delete.
                    remaining_retiring.insert(old_file, old_meta);
                }
            }
        }
        working_manifest.files = final_files;
        working_manifest.retiring_files = remaining_retiring;
        save_markdown_manifest(store, &manifest_key, &working_manifest)?;

        ensure_no_symlinks_under_root(&canonical_root, &format!("{clean_dir}/brief.md"))?;
        ensure_no_symlinks_under_root(&canonical_root, &format!("{clean_dir}/index.md"))?;

        let brief_md = store.render_brief(&BriefRequest {
            prompt: String::new(),
            touched_files: Vec::new(),
            enabled_layers: vec![Layer::Knowledge],
            max_tokens: self.max_brief_tokens.max(400),
            reranked_ids: None,
            session_archive_summary: None,
            include_onboarding_notice: false,
        })?;
        let demoted_brief = brief_md
            .lines()
            .map(|line| {
                if let Some(rest) = line.strip_prefix("# ") {
                    format!("## {rest}")
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let brief_doc = format!("# Core Memory Brief\n\n{demoted_brief}\n");
        let brief_bytes = normalize_text_bytes(&brief_doc);
        let brief_sha = sha256_hex(&brief_bytes);
        let prev_brief_sha = working_manifest.top_level_files.get("brief.md").cloned();
        working_manifest.pending_publishes.insert(
            "brief.md".to_string(),
            PendingPublishEntry {
                kind: PendingPublishKind::TopLevel,
                entry_id: None,
                expected_file_sha256: brief_sha.clone(),
                expected_content_sha256: None,
                expected_sqlite_state_sha256: None,
                previous_entry: None,
                previous_top_level_sha256: prev_brief_sha.clone(),
            },
        );
        save_markdown_manifest(store, &manifest_key, &working_manifest)?;
        if let Err(err) = before_publish("brief.md") {
            working_manifest.pending_publishes.remove("brief.md");
            let _ = save_markdown_manifest(store, &manifest_key, &working_manifest);
            return Err(err);
        }
        if let Err(err) = publish_guarded_file(
            &target_dir.join("brief.md"),
            prev_brief_sha.as_deref(),
            &brief_bytes,
            &format!("{clean_dir}/brief.md"),
        ) {
            working_manifest.pending_publishes.remove("brief.md");
            let _ = save_markdown_manifest(store, &manifest_key, &working_manifest);
            return Err(err);
        }
        working_manifest.pending_publishes.remove("brief.md");
        working_manifest
            .top_level_files
            .insert("brief.md".to_string(), brief_sha);
        save_markdown_manifest(store, &manifest_key, &working_manifest)?;

        rendered_links.sort_by(|a, b| a.0.cmp(&b.0));
        let mut entry_bullets = String::new();
        for (rel_link, label) in &rendered_links {
            entry_bullets.push_str(&format!("- [{label}]({rel_link})\n"));
        }
        let index_md = format!(
            "---\nstatus: active\n---\n\n# Memory Index\n\nStructured memory projected by `fireclick` (`{entries_written}` active entries).\n\nEdit any note under `entries/` to override it with human authority, or set `status: withdrawn` in its frontmatter to retire it on the next sync.\n\n- [Core Memory Brief](brief.md)\n\n## Entries\n\n{entry_bullets}"
        );
        let index_bytes = normalize_text_bytes(&index_md);
        let index_sha = sha256_hex(&index_bytes);
        let prev_index_sha = working_manifest.top_level_files.get("index.md").cloned();
        working_manifest.pending_publishes.insert(
            "index.md".to_string(),
            PendingPublishEntry {
                kind: PendingPublishKind::TopLevel,
                entry_id: None,
                expected_file_sha256: index_sha.clone(),
                expected_content_sha256: None,
                expected_sqlite_state_sha256: None,
                previous_entry: None,
                previous_top_level_sha256: prev_index_sha.clone(),
            },
        );
        save_markdown_manifest(store, &manifest_key, &working_manifest)?;
        if let Err(err) = before_publish("index.md") {
            working_manifest.pending_publishes.remove("index.md");
            let _ = save_markdown_manifest(store, &manifest_key, &working_manifest);
            return Err(err);
        }
        if let Err(err) = publish_guarded_file(
            &target_dir.join("index.md"),
            prev_index_sha.as_deref(),
            &index_bytes,
            &format!("{clean_dir}/index.md"),
        ) {
            working_manifest.pending_publishes.remove("index.md");
            let _ = save_markdown_manifest(store, &manifest_key, &working_manifest);
            return Err(err);
        }
        working_manifest.pending_publishes.remove("index.md");
        working_manifest
            .top_level_files
            .insert("index.md".to_string(), index_sha);
        save_markdown_manifest(store, &manifest_key, &working_manifest)?;

        let dir_sha = compute_markdown_entries_dir_sha256(&entries_dir)?;
        store.set_meta(&digest_key, &dir_sha)?;

        Ok(ProjectionExportReport {
            format: ProjectionFormat::Markdown,
            dir: clean_dir,
            entries_written,
            tasks_written: 0,
            files_pruned,
            sha256: Some(dir_sha),
        })
    }
}

impl ProjectionAdapter for MarkdownProjection {
    fn format(&self) -> ProjectionFormat {
        ProjectionFormat::Markdown
    }

    fn dir(&self) -> &str {
        &self.dir
    }

    fn import_if_changed(
        &self,
        store: &mut KnowledgeStore,
        workspace_root: &Path,
    ) -> CoreResult<ProjectionImportReport> {
        let clean_dir = sanitize_projection_dir_prefix(&self.dir).ok_or_else(|| {
            CoreError::Config(format!("invalid projection directory '{}'", self.dir))
        })?;
        let canonical_root = canonical_workspace_root(workspace_root)?;
        let target_dir = canonical_root.join(&clean_dir);
        let entries_dir = target_dir.join("entries");
        let manifest_key = md_manifest_meta_key(&target_dir);
        let digest_key = md_digest_meta_key(&target_dir);

        // R3-L4 + R4-L2: Load and strictly validate destination-scoped SQLite manifest BEFORE
        // inspecting destination directory or symlinks.
        let mut manifest = load_and_validate_markdown_manifest(store, &manifest_key)?;

        ensure_no_symlinks_under_root(&canonical_root, &clean_dir)?;
        let entries_rel = format!("{clean_dir}/entries");
        ensure_no_symlinks_under_root(&canonical_root, &entries_rel)?;

        if reconcile_pending_publishes(&mut manifest, &target_dir, &entries_dir)? {
            save_markdown_manifest(store, &manifest_key, &manifest)?;
        }

        if !entries_dir.is_dir() {
            return Ok(ProjectionImportReport {
                format: ProjectionFormat::Markdown,
                dir: clean_dir,
                ..ProjectionImportReport::default()
            });
        }
        let canon_entries = fs::canonicalize(&entries_dir)?;
        if !canon_entries.starts_with(&canonical_root) {
            return Err(CoreError::PermissionDenied(format!(
                "projection entries directory '{entries_rel}' escapes workspace root via symlink"
            )));
        }

        let current_sha = compute_markdown_entries_dir_sha256(&entries_dir)?;
        let needs_legacy_backfill = manifest
            .files
            .values()
            .chain(manifest.retiring_files.values())
            .any(|m| m.sqlite_state_sha256.is_empty());
        let has_modified_retiring = manifest.retiring_files.iter().any(|(fname, owned)| {
            let p = entries_dir.join(fname);
            if p.exists() {
                fs::read(&p).map_or(true, |b| sha256_hex(&b) != owned.file_sha256)
            } else {
                true
            }
        });
        if !needs_legacy_backfill
            && !has_modified_retiring
            && store.get_meta(&digest_key)?.as_deref() == Some(current_sha.as_str())
        {
            return Ok(ProjectionImportReport {
                format: ProjectionFormat::Markdown,
                dir: clean_dir,
                changed: false,
                sha256: Some(current_sha),
                ..ProjectionImportReport::default()
            });
        }

        // Phase 1 (Pure read & validation, ZERO SQLite writes): perform full 3-way conflict
        // detection (destination baseline vs current SQLite vs incoming Markdown) across EVERY
        // owned file — BOTH `manifest.files` AND `manifest.retiring_files` (R3-M7 + R4-H4 + R6-H4)
        // — before committing anything!
        let mut planned: Vec<PlannedMdImport> = Vec::new();
        let all_owned: Vec<(&String, &ManifestFileEntry, bool)> = manifest
            .files
            .iter()
            .map(|(k, v)| (k, v, false))
            .chain(manifest.retiring_files.iter().map(|(k, v)| (k, v, true)))
            .collect();
        for (file_name, owned, from_retiring) in all_owned {
            validate_managed_md_filename(file_name)?;
            let path = entries_dir.join(file_name);
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CoreError::PermissionDenied(format!(
                    "refusing symlink '{entries_rel}/{file_name}' inside projection entries"
                )));
            }
            if !path.exists() {
                if from_retiring {
                    planned.push(PlannedMdImport::PruneMissingRetiring {
                        file_name: file_name.clone(),
                        entry_id: owned.entry_id.clone(),
                    });
                }
                continue;
            }
            let canon_parent = fs::canonicalize(path.parent().unwrap_or(&entries_dir))?;
            if canon_parent != canon_entries {
                return Err(CoreError::PermissionDenied(format!(
                    "managed projection file '{entries_rel}/{file_name}' escapes entries directory"
                )));
            }
            if !path.is_file() {
                return Err(CoreError::InvalidArgument(format!(
                    "managed projection path '{entries_rel}/{file_name}' is not a regular file"
                )));
            }
            let raw_bytes = fs::read(&path)?;
            let file_sha = sha256_hex(&raw_bytes);
            if file_sha == owned.file_sha256 {
                // Backfill legacy pre-`sqlite_state_sha256` manifests seamlessly when unchanged on disk (R6-M7).
                if owned.sqlite_state_sha256.is_empty()
                    && let Some(existing) = store.get_entry(&owned.entry_id)?
                    && existing.status == EntryStatus::Active
                    && projected_content_sha256(&existing.title, &existing.body)
                        == owned.content_sha256
                {
                    planned.push(PlannedMdImport::BackfillSqliteState {
                        file_name: file_name.clone(),
                        entry_id: owned.entry_id.clone(),
                        expected_baseline_content_sha: owned.content_sha256.clone(),
                        from_retiring,
                    });
                }
                continue;
            }
            let raw = String::from_utf8(raw_bytes).map_err(|e| {
                CoreError::InvalidArgument(format!(
                    "managed projection file '{entries_rel}/{file_name}' is not valid UTF-8: {e}"
                ))
            })?;
            let fm = parse_projected_entry_frontmatter(&raw).ok_or_else(|| {
                CoreError::InvalidArgument(format!(
                    "managed projection file '{entries_rel}/{file_name}' has malformed frontmatter"
                ))
            })?;
            if fm.entry_id != owned.entry_id {
                return Err(CoreError::InvalidArgument(format!(
                    "projection ownership mismatch in '{entries_rel}/{file_name}': frontmatter entry_id '{}' does not match owned entry '{}'",
                    fm.entry_id, owned.entry_id
                )));
            }
            let existing = store.get_entry(&owned.entry_id)?;
            if existing
                .as_ref()
                .is_some_and(|e| e.scope.kind == ScopeKind::User)
            {
                continue;
            }
            if let Some(ref ex) = existing
                && let Some(field) = markdown_frontmatter_guardrail_mismatch(&fm, ex)
            {
                return Err(CoreError::InvalidArgument(format!(
                    "projection conflict on '{entries_rel}/{file_name}' for entry '{}': frontmatter guardrail field '{field}' is display-only in Markdown; update it via `fireclick kb supersede` instead of editing frontmatter",
                    owned.entry_id
                )));
            }
            let live_sqlite_state_sha =
                existing.as_ref().map(canonical_entry_sha256).transpose()?;
            // R4-H4 + R5-H5 + R6-M7: Verify BOTH projected content AND authoritative SQLite metadata
            // (when recorded on the manifest; legacy pre-`sqlite_state_sha256` empty strings fall
            // back to content verification rather than permanently locking out edits).
            let sqlite_active_and_unchanged = existing.as_ref().is_some_and(|e| {
                let content_ok = e.status == EntryStatus::Active
                    && projected_content_sha256(&e.title, &e.body) == owned.content_sha256;
                let state_ok = owned.sqlite_state_sha256.is_empty()
                    || live_sqlite_state_sha.as_deref() == Some(owned.sqlite_state_sha256.as_str());
                content_ok && state_ok
            });

            if fm.status.eq_ignore_ascii_case("withdrawn") {
                if existing
                    .as_ref()
                    .is_some_and(|e| e.status == EntryStatus::Withdrawn)
                {
                    planned.push(PlannedMdImport::ReconcileFormatting {
                        file_name: file_name.clone(),
                        entry_id: owned.entry_id.clone(),
                        file_sha,
                        from_retiring,
                    });
                } else if sqlite_active_and_unchanged {
                    planned.push(PlannedMdImport::Withdraw {
                        file_name: file_name.clone(),
                        entry_id: owned.entry_id.clone(),
                        file_sha,
                        expected_baseline_content_sha: owned.content_sha256.clone(),
                        expected_baseline_sqlite_sha: owned.sqlite_state_sha256.clone(),
                        from_retiring,
                    });
                } else {
                    return Err(CoreError::InvalidArgument(format!(
                        "projection conflict on '{entries_rel}/{file_name}' for entry '{}': Markdown marks entry withdrawn while SQLite changed independently since last sync; preserving both versions",
                        owned.entry_id
                    )));
                }
                continue;
            }

            let fallback_title = existing.as_ref().map_or_default(|e| e.title.clone());
            let new_title = fm.h1_title.unwrap_or(fallback_title);
            let new_body = fm.prose_body;
            let actual_content_sha = projected_content_sha256(&new_title, &new_body);

            if actual_content_sha == owned.content_sha256 {
                planned.push(PlannedMdImport::ReconcileFormatting {
                    file_name: file_name.clone(),
                    entry_id: owned.entry_id.clone(),
                    file_sha,
                    from_retiring,
                });
            } else if let Some(e) = &existing
                && e.status == EntryStatus::Active
                && projected_content_sha256(&e.title, &e.body) == actual_content_sha
            {
                planned.push(PlannedMdImport::ReconcileConverged {
                    file_name: file_name.clone(),
                    entry_id: owned.entry_id.clone(),
                    file_sha,
                    content_sha: actual_content_sha,
                    expected_baseline_content_sha: owned.content_sha256.clone(),
                    expected_baseline_sqlite_sha: owned.sqlite_state_sha256.clone(),
                    from_retiring,
                });
            } else if sqlite_active_and_unchanged {
                let quote_src = if new_body.trim().is_empty() {
                    new_title.as_str()
                } else {
                    new_body.as_str()
                };
                let quote = truncate_chars(quote_src.trim(), 200);
                planned.push(PlannedMdImport::HumanEdit {
                    file_name: file_name.clone(),
                    entry_id: owned.entry_id.clone(),
                    title: new_title,
                    body: new_body,
                    quote,
                    file_sha,
                    content_sha: actual_content_sha,
                    expected_baseline_content_sha: owned.content_sha256.clone(),
                    expected_baseline_sqlite_sha: owned.sqlite_state_sha256.clone(),
                    from_retiring,
                });
            } else {
                return Err(CoreError::InvalidArgument(format!(
                    "projection conflict on '{entries_rel}/{file_name}' for entry '{}': both SQLite and Markdown changed independently since last sync; preserving SQLite version and leaving '{entries_rel}/{file_name}' untouched on disk",
                    owned.entry_id
                )));
            }
        }

        // Phase 2 (Exclusive `BEGIN IMMEDIATE` transaction): re-verify BOTH manifest ownership and
        // full SQLite state baselines inside the write lock so a concurrent writer cannot
        // invalidate our 3-way conflict decision (R3-M7 + R4-H4 + R5-H5 + R6-H4 + R6-M7).
        let mut report = ProjectionImportReport {
            format: ProjectionFormat::Markdown,
            dir: clean_dir,
            changed: false,
            sha256: Some(current_sha.clone()),
            ..ProjectionImportReport::default()
        };
        let mut manifest_dirty = false;
        let tx = store.begin_immediate()?;
        let mut live_manifest = load_and_validate_markdown_manifest(store, &manifest_key)?;
        for op in planned {
            match op {
                PlannedMdImport::PruneMissingRetiring {
                    file_name,
                    entry_id,
                } => {
                    if live_manifest
                        .retiring_files
                        .get(&file_name)
                        .is_some_and(|m| m.entry_id == entry_id)
                    {
                        live_manifest.retiring_files.remove(&file_name);
                        manifest_dirty = true;
                    }
                }
                PlannedMdImport::BackfillSqliteState {
                    file_name,
                    entry_id,
                    expected_baseline_content_sha,
                    from_retiring,
                } => {
                    let target_map = if from_retiring {
                        &mut live_manifest.retiring_files
                    } else {
                        &mut live_manifest.files
                    };
                    if let Some(m) = target_map.get_mut(&file_name)
                        && m.entry_id == entry_id
                        && m.sqlite_state_sha256.is_empty()
                        && m.content_sha256 == expected_baseline_content_sha
                        && let Some(live) = store.get_entry(&entry_id)?
                        && live.status == EntryStatus::Active
                        && projected_content_sha256(&live.title, &live.body)
                            == expected_baseline_content_sha
                    {
                        m.sqlite_state_sha256 = canonical_entry_sha256(&live)?;
                        manifest_dirty = true;
                    }
                }
                PlannedMdImport::Withdraw {
                    file_name,
                    entry_id,
                    file_sha,
                    expected_baseline_content_sha,
                    expected_baseline_sqlite_sha,
                    from_retiring,
                } => {
                    let target_map = if from_retiring {
                        &mut live_manifest.retiring_files
                    } else {
                        &mut live_manifest.files
                    };
                    let owned_matches = target_map.get(&file_name).is_some_and(|m| {
                        m.entry_id == entry_id
                            && m.content_sha256 == expected_baseline_content_sha
                            && m.sqlite_state_sha256 == expected_baseline_sqlite_sha
                    });
                    if !owned_matches {
                        return Err(CoreError::InvalidArgument(format!(
                            "projection conflict on '{entries_rel}/{file_name}' for entry '{entry_id}': destination manifest changed concurrently before withdrawal commit; preserving both versions"
                        )));
                    }
                    let live = store.get_entry(&entry_id)?;
                    if live
                        .as_ref()
                        .is_some_and(|e| e.status == EntryStatus::Withdrawn)
                    {
                        if let Some(m) = target_map.get_mut(&file_name) {
                            m.file_sha256 = file_sha;
                            manifest_dirty = true;
                        }
                        continue;
                    }
                    let live_state_sha = live.as_ref().map(canonical_entry_sha256).transpose()?;
                    let still_matches_baseline = live.as_ref().is_some_and(|e| {
                        e.status == EntryStatus::Active
                            && projected_content_sha256(&e.title, &e.body)
                                == expected_baseline_content_sha
                            && (expected_baseline_sqlite_sha.is_empty()
                                || live_state_sha.as_deref()
                                    == Some(expected_baseline_sqlite_sha.as_str()))
                    });
                    if !still_matches_baseline {
                        return Err(CoreError::InvalidArgument(format!(
                            "projection conflict on '{entries_rel}/{file_name}' for entry '{entry_id}': SQLite changed concurrently before withdrawal commit; preserving both versions"
                        )));
                    }
                    let withdrawn = store.withdraw_entry(&entry_id)?;
                    if let Some(m) = target_map.get_mut(&file_name) {
                        m.file_sha256 = file_sha;
                        m.sqlite_state_sha256 = canonical_entry_sha256(&withdrawn)?;
                        manifest_dirty = true;
                    }
                    report.human_withdrawals_imported += 1;
                    report.changed = true;
                }
                PlannedMdImport::ReconcileFormatting {
                    file_name,
                    entry_id,
                    file_sha,
                    from_retiring,
                } => {
                    let target_map = if from_retiring {
                        &mut live_manifest.retiring_files
                    } else {
                        &mut live_manifest.files
                    };
                    if let Some(m) = target_map.get_mut(&file_name)
                        && m.entry_id == entry_id
                    {
                        m.file_sha256 = file_sha;
                        manifest_dirty = true;
                    }
                }
                PlannedMdImport::ReconcileConverged {
                    file_name,
                    entry_id,
                    file_sha,
                    content_sha,
                    expected_baseline_content_sha,
                    expected_baseline_sqlite_sha,
                    from_retiring,
                } => {
                    let target_map = if from_retiring {
                        &mut live_manifest.retiring_files
                    } else {
                        &mut live_manifest.files
                    };
                    let owned_matches = target_map.get(&file_name).is_some_and(|m| {
                        m.entry_id == entry_id
                            && m.content_sha256 == expected_baseline_content_sha
                            && m.sqlite_state_sha256 == expected_baseline_sqlite_sha
                    });
                    if !owned_matches {
                        return Err(CoreError::InvalidArgument(format!(
                            "projection conflict on '{entries_rel}/{file_name}' for entry '{entry_id}': destination manifest changed concurrently before convergence reconcile; preserving both versions"
                        )));
                    }
                    let live = store.get_entry(&entry_id)?;
                    let Some(live_entry) = live.filter(|e| {
                        e.status == EntryStatus::Active
                            && projected_content_sha256(&e.title, &e.body) == content_sha
                    }) else {
                        return Err(CoreError::InvalidArgument(format!(
                            "projection conflict on '{entries_rel}/{file_name}' for entry '{entry_id}': SQLite changed concurrently before convergence reconcile; preserving both versions"
                        )));
                    };
                    let fresh_sqlite_sha = canonical_entry_sha256(&live_entry)?;
                    target_map.insert(
                        file_name,
                        ManifestFileEntry {
                            entry_id,
                            file_sha256: file_sha,
                            content_sha256: content_sha,
                            sqlite_state_sha256: fresh_sqlite_sha,
                        },
                    );
                    manifest_dirty = true;
                }
                PlannedMdImport::HumanEdit {
                    file_name,
                    entry_id,
                    title,
                    body,
                    quote,
                    file_sha,
                    content_sha,
                    expected_baseline_content_sha,
                    expected_baseline_sqlite_sha,
                    from_retiring,
                } => {
                    let target_map = if from_retiring {
                        &mut live_manifest.retiring_files
                    } else {
                        &mut live_manifest.files
                    };
                    let owned_matches = target_map.get(&file_name).is_some_and(|m| {
                        m.entry_id == entry_id
                            && m.content_sha256 == expected_baseline_content_sha
                            && m.sqlite_state_sha256 == expected_baseline_sqlite_sha
                    });
                    if !owned_matches {
                        return Err(CoreError::InvalidArgument(format!(
                            "projection conflict on '{entries_rel}/{file_name}' for entry '{entry_id}': destination manifest changed concurrently before import commit; preserving both versions"
                        )));
                    }
                    let live = store.get_entry(&entry_id)?;
                    let live_state_sha = live.as_ref().map(canonical_entry_sha256).transpose()?;
                    if let (Some(e), Some(l_sha)) = (&live, &live_state_sha)
                        && e.status == EntryStatus::Active
                        && projected_content_sha256(&e.title, &e.body) == content_sha
                    {
                        target_map.insert(
                            file_name,
                            ManifestFileEntry {
                                entry_id,
                                file_sha256: file_sha,
                                content_sha256: content_sha,
                                sqlite_state_sha256: l_sha.clone(),
                            },
                        );
                        manifest_dirty = true;
                        continue;
                    }
                    let still_matches_baseline = live.as_ref().is_some_and(|e| {
                        e.status == EntryStatus::Active
                            && projected_content_sha256(&e.title, &e.body)
                                == expected_baseline_content_sha
                            && (expected_baseline_sqlite_sha.is_empty()
                                || live_state_sha.as_deref()
                                    == Some(expected_baseline_sqlite_sha.as_str()))
                    });
                    if !still_matches_baseline {
                        return Err(CoreError::InvalidArgument(format!(
                            "projection conflict on '{entries_rel}/{file_name}' for entry '{entry_id}': SQLite changed concurrently before import commit; preserving both versions"
                        )));
                    }
                    let updated =
                        store.apply_human_projection_edit(&entry_id, &title, &body, &quote)?;
                    let updated_sqlite_sha = canonical_entry_sha256(&updated)?;
                    target_map.insert(
                        file_name,
                        ManifestFileEntry {
                            entry_id,
                            file_sha256: file_sha,
                            content_sha256: content_sha,
                            sqlite_state_sha256: updated_sqlite_sha,
                        },
                    );
                    manifest_dirty = true;
                    report.human_edits_imported += 1;
                    report.entries_imported += 1;
                    report.changed = true;
                }
            }
        }
        if manifest_dirty {
            save_markdown_manifest(store, &manifest_key, &live_manifest)?;
        }
        store.set_meta(&digest_key, &current_sha)?;
        tx.commit()?;

        Ok(report)
    }

    fn export(
        &self,
        store: &KnowledgeStore,
        workspace_root: &Path,
    ) -> CoreResult<ProjectionExportReport> {
        self.export_with_hook(store, workspace_root, |_| Ok(()))
    }
}

fn validate_managed_md_filename(name: &str) -> CoreResult<&str> {
    if name.is_empty()
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || !Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return Err(CoreError::PermissionDenied(format!(
            "invalid managed projection filename '{name}': must be a single safe .md filename"
        )));
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(name),
        _ => Err(CoreError::PermissionDenied(format!(
            "invalid managed projection filename '{name}': must be a single normal path component"
        ))),
    }
}

fn validate_markdown_manifest(manifest: &MarkdownManifest) -> CoreResult<()> {
    for top_name in manifest.top_level_files.keys() {
        if !matches!(top_name.as_str(), "brief.md" | "index.md") {
            return Err(CoreError::PermissionDenied(format!(
                "invalid top-level projection manifest filename '{top_name}'"
            )));
        }
    }
    let mut seen_entry_ids: BTreeSet<&str> = BTreeSet::new();
    for (fname, rec) in &manifest.files {
        validate_managed_md_filename(fname)?;
        if rec.entry_id.trim().is_empty() {
            return Err(CoreError::InvalidArgument(format!(
                "invalid projection manifest record for '{fname}': empty entry_id"
            )));
        }
        if !seen_entry_ids.insert(rec.entry_id.as_str()) {
            return Err(CoreError::InvalidArgument(format!(
                "invalid projection manifest: duplicate ownership for entry_id '{}'",
                rec.entry_id
            )));
        }
    }
    for (fname, rec) in &manifest.retiring_files {
        validate_managed_md_filename(fname)?;
        if rec.entry_id.trim().is_empty() {
            return Err(CoreError::InvalidArgument(format!(
                "invalid retiring projection manifest record for '{fname}': empty entry_id"
            )));
        }
        if manifest.files.contains_key(fname) {
            return Err(CoreError::InvalidArgument(format!(
                "invalid projection manifest: filename '{fname}' present in both active and retiring maps"
            )));
        }
    }
    for (fname, pending) in &manifest.pending_publishes {
        match pending.kind {
            PendingPublishKind::TopLevel => {
                if !matches!(fname.as_str(), "brief.md" | "index.md") {
                    return Err(CoreError::PermissionDenied(format!(
                        "invalid pending top-level projection filename '{fname}'"
                    )));
                }
            }
            PendingPublishKind::Entry => {
                validate_managed_md_filename(fname)?;
                if pending
                    .entry_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
                {
                    return Err(CoreError::InvalidArgument(format!(
                        "invalid pending entry publish record for '{fname}': missing entry_id"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Recovers any write-ahead `pending_publishes` interrupted between filesystem rename and
/// post-write manifest update, preserving previous ownership when the pre-existing file bytes
/// survived a failed publication (R4-M4 + R5-M9). Returns `true` if `manifest` was updated.
fn reconcile_pending_publishes(
    manifest: &mut MarkdownManifest,
    target_dir: &Path,
    entries_dir: &Path,
) -> CoreResult<bool> {
    if manifest.pending_publishes.is_empty() {
        return Ok(false);
    }
    let pending = std::mem::take(&mut manifest.pending_publishes);
    for (fname, intent) in pending {
        match intent.kind {
            PendingPublishKind::TopLevel => {
                let p = target_dir.join(&fname);
                if p.is_file()
                    && !std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink())
                {
                    let bytes = fs::read(&p)?;
                    let disk_sha = sha256_hex(&bytes);
                    if disk_sha == intent.expected_file_sha256 {
                        manifest
                            .top_level_files
                            .insert(fname, intent.expected_file_sha256);
                    } else if let Some(prev_sha) = intent.previous_top_level_sha256
                        && disk_sha == prev_sha
                    {
                        manifest.top_level_files.insert(fname, prev_sha);
                    }
                }
            }
            PendingPublishKind::Entry => {
                let p = entries_dir.join(&fname);
                if p.is_file()
                    && !std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink())
                {
                    let bytes = fs::read(&p)?;
                    let disk_sha = sha256_hex(&bytes);
                    if disk_sha == intent.expected_file_sha256
                        && let Some(entry_id) = intent.entry_id
                    {
                        let old_aliases: Vec<(String, ManifestFileEntry)> = manifest
                            .files
                            .iter()
                            .filter(|(k, v)| k.as_str() != fname.as_str() && v.entry_id == entry_id)
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        for (old_k, old_v) in old_aliases {
                            manifest.files.remove(&old_k);
                            manifest.retiring_files.insert(old_k, old_v);
                        }
                        manifest.retiring_files.remove(&fname);
                        manifest.files.insert(
                            fname,
                            ManifestFileEntry {
                                entry_id,
                                file_sha256: intent.expected_file_sha256,
                                content_sha256: intent.expected_content_sha256.unwrap_or_default(),
                                sqlite_state_sha256: intent
                                    .expected_sqlite_state_sha256
                                    .unwrap_or_default(),
                            },
                        );
                    } else if let Some(prev) = intent.previous_entry
                        && disk_sha == prev.file_sha256
                    {
                        // Surviving old bytes: restore ownership without violating 1:1 active map!
                        let another_owns_id = manifest
                            .files
                            .iter()
                            .any(|(k, v)| k != &fname && v.entry_id == prev.entry_id);
                        if another_owns_id {
                            manifest.files.remove(&fname);
                            manifest.retiring_files.insert(fname, prev);
                        } else {
                            manifest.retiring_files.remove(&fname);
                            manifest.files.insert(fname, prev);
                        }
                    }
                }
            }
        }
    }
    Ok(true)
}

fn allocate_non_colliding_entry_filename(
    entries_dir: &Path,
    preferred_stem: &str,
    entry_id: &str,
    prev_owner_by_file: &HashMap<&str, &str>,
    claimed_files: &BTreeSet<String>,
) -> CoreResult<String> {
    let hash8 = &short_sha256_hex(entry_id)[..8];
    let mut candidates = vec![
        format!("{preferred_stem}.md"),
        format!("{preferred_stem}-{hash8}.md"),
    ];
    for i in 2..=64 {
        candidates.push(format!("{preferred_stem}-{hash8}-{i}.md"));
    }
    for cand in candidates {
        if claimed_files.contains(&cand) {
            continue;
        }
        let full = entries_dir.join(&cand);
        if std::fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        if !full.exists() {
            return Ok(cand);
        }
        if prev_owner_by_file.get(cand.as_str()).copied() == Some(entry_id) {
            return Ok(cand);
        }
    }
    Err(CoreError::InvalidArgument(format!(
        "unable to allocate non-colliding Markdown filename for entry '{entry_id}'"
    )))
}

fn canonical_workspace_root(workspace_root: &Path) -> CoreResult<PathBuf> {
    fs::canonicalize(workspace_root).map_err(|e| {
        CoreError::InvalidArgument(format!(
            "workspace root '{}' is not accessible: {e}",
            workspace_root.display()
        ))
    })
}

fn ensure_no_symlinks_under_root(canonical_root: &Path, rel_path: &str) -> CoreResult<()> {
    let mut cur = canonical_root.to_path_buf();
    for seg in rel_path.split('/').filter(|s| !s.is_empty() && *s != ".") {
        if seg == ".." {
            return Err(CoreError::PermissionDenied(format!(
                "path traversal '..' rejected in projection path '{rel_path}'"
            )));
        }
        cur.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
        {
            return Err(CoreError::PermissionDenied(format!(
                "refusing symlink '{}' inside projection path '{rel_path}'",
                cur.display()
            )));
        }
    }
    Ok(())
}

fn load_and_validate_markdown_manifest(
    store: &KnowledgeStore,
    manifest_key: &str,
) -> CoreResult<MarkdownManifest> {
    let Some(raw) = store.get_meta(manifest_key)? else {
        return Ok(MarkdownManifest::default());
    };
    let manifest: MarkdownManifest = serde_json::from_str(&raw).map_err(|e| {
        CoreError::InvalidArgument(format!("corrupt SQLite markdown projection manifest: {e}"))
    })?;
    validate_markdown_manifest(&manifest)?;
    Ok(manifest)
}

fn save_markdown_manifest(
    store: &KnowledgeStore,
    manifest_key: &str,
    manifest: &MarkdownManifest,
) -> CoreResult<()> {
    validate_markdown_manifest(manifest)?;
    let serialized = serde_json::to_string(manifest)?;
    store.set_meta(manifest_key, &serialized)?;
    Ok(())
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

#[derive(Clone, Copy)]
enum JsonlWriteGuard<'a> {
    Unguarded,
    Guarded(Option<&'a str>),
}

/// Clobber-proof concurrent peer export: if `path` changed on disk since this destination's last
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonlScopeMode {
    ProjectOnly,
    UserOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserJsonlSyncReport {
    pub path: String,
    pub imported: JsonlSyncReport,
    pub exported: JsonlExportReport,
    pub file_changed: bool,
}

/// Atomically reconciles a `GlobalUser` store (`stores/user/store.db`) with an explicit JSONL
/// file (`ScopeKind::User` entries only, zero tasks). Imports newer or cleanly-merged records
/// first, then atomically exports the merged sorted `ScopeKind::User` entries guarded against the
/// exact imported preimage SHA-256 (skipping disk rewrites when bytes are already identical).
pub fn merge_and_export_user_jsonl(
    store: &KnowledgeStore,
    path: &Path,
) -> CoreResult<UserJsonlSyncReport> {
    let imported = sync_from_jsonl_with_mode(store, path, JsonlScopeMode::UserOnly)?;
    let (exported, file_changed) = export_jsonl_with_preimage_and_mode(
        store,
        path,
        JsonlWriteGuard::Guarded(imported.sha256.as_deref()),
        JsonlScopeMode::UserOnly,
        true,
    )?;
    Ok(UserJsonlSyncReport {
        path: path.display().to_string(),
        imported,
        exported,
        file_changed,
    })
}

/// Exports all `ScopeKind::User` entries (active, superseded, and withdrawn) from `store` to
/// `path` atomically, sorted deterministically by `(record_kind_order, id)`.
pub fn export_user_jsonl(store: &KnowledgeStore, path: &Path) -> CoreResult<JsonlExportReport> {
    export_jsonl_with_preimage_and_mode(
        store,
        path,
        JsonlWriteGuard::Unguarded,
        JsonlScopeMode::UserOnly,
        false,
    )
    .map(|(report, _)| report)
}

/// Imports newer or cleanly-merged `ScopeKind::User` entries from `path` into `store` if `path`'s
/// SHA-256 differs from this destination's last synced digest. Rejects any non-user entry or task.
pub fn sync_user_from_jsonl_if_changed(
    store: &KnowledgeStore,
    path: &Path,
) -> CoreResult<JsonlSyncReport> {
    sync_from_jsonl_with_mode(store, path, JsonlScopeMode::UserOnly)
}

/// Atomically reconciles any unseen external changes in `path` before writing a merged snapshot.
///
/// If `path` exists and its SHA-256 differs from this destination's
/// synced digest, merges any missing or non-older (`file.updated_at >= db.updated_at`) records
/// into `store` inside one transaction before publishing the combined sorted `entries.jsonl`
/// guarded against the EXACT SHA-256 actually imported by `sync_from_jsonl_if_changed` (R6-H3).
pub fn merge_and_export_jsonl(
    store: &KnowledgeStore,
    path: &Path,
) -> CoreResult<JsonlExportReport> {
    let sync_rep = sync_from_jsonl_if_changed(store, path)?;
    export_jsonl_with_preimage(
        store,
        path,
        JsonlWriteGuard::Guarded(sync_rep.sha256.as_deref()),
    )
}

/// Writes all non-user-scoped entries and tasks sorted deterministically by `(record_kind_order, id)`,
/// one compact JSON line per record, atomically via temporary file + rename, and updates this
/// destination's synced JSONL digest & baseline metadata in one `BEGIN IMMEDIATE` transaction.
pub fn export_jsonl(store: &KnowledgeStore, path: &Path) -> CoreResult<JsonlExportReport> {
    export_jsonl_with_preimage(store, path, JsonlWriteGuard::Unguarded)
}

fn ensure_no_symlink_ancestors_or_target(path: &Path) -> CoreResult<()> {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if matches!(
            comp,
            std::path::Component::RootDir | std::path::Component::Prefix(_)
        ) {
            continue;
        }
        // Only check workspace-relative or `.fireclick`-scoped paths; system `/var` on macOS
        // is a symlink to `/private/var`. Check `path` itself plus any ancestor inside a `.fireclick`
        // or immediate parent component.
        if cur == path && std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(CoreError::PermissionDenied(format!(
                "refusing symlink at JSONL projection path '{}'",
                path.display()
            )));
        }
    }
    if let Some(parent) = path.parent() {
        let mut p = parent;
        loop {
            let is_boundary = p
                .file_name()
                .is_some_and(|n| n == ".fireclick" || n == ".git");
            if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CoreError::PermissionDenied(format!(
                    "refusing symlink ancestor '{}' for JSONL projection path '{}'",
                    p.display(),
                    path.display()
                )));
            }
            if is_boundary {
                break;
            }
            match p.parent() {
                Some(next) if next != p && p.file_name().is_some() => {
                    // Stop once we pass the first non-hidden directory immediately above parent
                    // (avoiding macOS `/var -> /private/var` false positives outside workspaces).
                    if next.file_name().is_none()
                        || matches!(
                            next.to_str(),
                            Some("/" | "/var" | "/private" | "/tmp" | "/Users" | "/home")
                        )
                    {
                        break;
                    }
                    p = next;
                }
                _ => break,
            }
        }
    }
    Ok(())
}

fn export_jsonl_with_preimage(
    store: &KnowledgeStore,
    path: &Path,
    write_guard: JsonlWriteGuard<'_>,
) -> CoreResult<JsonlExportReport> {
    export_jsonl_with_preimage_and_mode(
        store,
        path,
        write_guard,
        JsonlScopeMode::ProjectOnly,
        false,
    )
    .map(|(report, _)| report)
}

fn export_jsonl_with_preimage_and_mode(
    store: &KnowledgeStore,
    path: &Path,
    write_guard: JsonlWriteGuard<'_>,
    mode: JsonlScopeMode,
    skip_write_if_unchanged: bool,
) -> CoreResult<(JsonlExportReport, bool)> {
    ensure_no_symlink_ancestors_or_target(path)?;
    let (entries, tasks): (Vec<Entry>, Vec<TaskRecord>) = match mode {
        JsonlScopeMode::ProjectOnly => (
            store
                .list_all_entries()?
                .into_iter()
                .filter(|e| e.scope.kind != ScopeKind::User)
                .collect(),
            store
                .list_all_tasks()?
                .into_iter()
                .filter(|t| t.scope.kind != ScopeKind::User)
                .collect(),
        ),
        JsonlScopeMode::UserOnly => (
            store
                .list_all_entries()?
                .into_iter()
                .filter(|e| e.scope.kind == ScopeKind::User)
                .collect(),
            Vec::new(),
        ),
    };

    let entries_written = entries.len();
    let tasks_written = tasks.len();

    let mut records: Vec<JsonlRecord> = Vec::with_capacity(entries_written + tasks_written);
    records.extend(entries.into_iter().map(JsonlRecord::Entry));
    records.extend(tasks.into_iter().map(JsonlRecord::Task));
    records.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));

    let mut baseline = JsonlDestinationBaseline::default();
    let mut payload = Vec::new();
    for rec in &records {
        match rec {
            JsonlRecord::Entry(e) => {
                baseline
                    .entries
                    .insert(e.id.clone(), canonical_entry_sha256(e)?);
            }
            JsonlRecord::Task(t) => {
                baseline
                    .tasks
                    .insert(t.id.clone(), canonical_task_sha256(t)?);
            }
        }
        let line = serde_json::to_string(rec)?;
        payload.extend_from_slice(line.as_bytes());
        payload.push(b'\n');
    }

    let sha256 = sha256_hex(&payload);
    let already_identical = skip_write_if_unchanged
        && matches!(write_guard, JsonlWriteGuard::Guarded(Some(prev)) if prev == sha256);

    let file_changed = if already_identical {
        false
    } else {
        match write_guard {
            JsonlWriteGuard::Guarded(preimage) => {
                publish_guarded_file(path, preimage, &payload, &path.display().to_string())?;
            }
            JsonlWriteGuard::Unguarded => {
                write_atomic_bytes(path, &payload)?;
            }
        }
        true
    };

    let dest_key = jsonl_digest_meta_key(path);
    let base_key = jsonl_baseline_meta_key(path);
    let baseline_json = serde_json::to_string(&baseline)?;
    let tx = store.begin_immediate()?;
    store.set_meta(&dest_key, &sha256)?;
    store.set_meta(&base_key, &baseline_json)?;
    tx.commit()?;

    Ok((
        JsonlExportReport {
            entries_written,
            tasks_written,
            sha256,
        },
        file_changed,
    ))
}

/// If `path` exists and its SHA-256 differs from this destination's synced digest, idempotently
/// merges non-user entries & tasks whose `updated_at >= db.updated_at` (never allowing an older
/// copy in another worktree to overwrite newer committed SQLite state) while preserving existing
/// embeddings for entries whose text did not change.
pub fn sync_from_jsonl_if_changed(
    store: &KnowledgeStore,
    path: &Path,
) -> CoreResult<JsonlSyncReport> {
    sync_from_jsonl_with_mode(store, path, JsonlScopeMode::ProjectOnly)
}

fn sync_from_jsonl_with_mode(
    store: &KnowledgeStore,
    path: &Path,
    mode: JsonlScopeMode,
) -> CoreResult<JsonlSyncReport> {
    ensure_no_symlink_ancestors_or_target(path)?;
    if !path.is_file() {
        return Ok(JsonlSyncReport {
            changed: false,
            entries_upserted: 0,
            tasks_upserted: 0,
            embeddings_preserved: 0,
            sha256: None,
        });
    }

    let dest_key = jsonl_digest_meta_key(path);
    let base_key = jsonl_baseline_meta_key(path);
    let raw_bytes = fs::read(path)?;
    let current_sha = sha256_hex(&raw_bytes);
    if store.get_meta(&dest_key)?.as_deref() == Some(current_sha.as_str()) {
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
        let rec: JsonlRecord = parse_jsonl_record_line(trimmed).map_err(|e| {
            CoreError::InvalidArgument(format!("invalid JSONL record at line {}: {e}", idx + 1))
        })?;
        match (mode, rec) {
            (JsonlScopeMode::ProjectOnly, JsonlRecord::Entry(e))
                if e.scope.kind != ScopeKind::User =>
            {
                parsed_entries.push(e);
            }
            (JsonlScopeMode::ProjectOnly, JsonlRecord::Task(t))
                if t.scope.kind != ScopeKind::User =>
            {
                parsed_tasks.push(t);
            }
            (JsonlScopeMode::ProjectOnly, JsonlRecord::Entry(_) | JsonlRecord::Task(_)) => {}
            (JsonlScopeMode::UserOnly, JsonlRecord::Entry(e))
                if e.scope.kind == ScopeKind::User =>
            {
                parsed_entries.push(e);
            }
            (JsonlScopeMode::UserOnly, JsonlRecord::Entry(e)) => {
                return Err(CoreError::InvalidArgument(format!(
                    "user-store JSONL at line {} contains non-user entry '{}' (scope '{}'); refusing to import project data into GlobalUser store",
                    idx + 1,
                    e.id,
                    e.scope.kind.as_str()
                )));
            }
            (JsonlScopeMode::UserOnly, JsonlRecord::Task(t)) => {
                return Err(CoreError::InvalidArgument(format!(
                    "user-store JSONL at line {} contains task '{}'; GlobalUser store only syncs user-scoped entries",
                    idx + 1,
                    t.id
                )));
            }
        }
    }

    let tx = store.begin_immediate()?;
    let prev_baseline: JsonlDestinationBaseline = store
        .get_meta(&base_key)?
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let mut next_baseline = prev_baseline.clone();
    let mut embeddings_preserved = 0usize;
    let mut entries_upserted = 0usize;
    let mut tasks_upserted = 0usize;

    for entry in &parsed_entries {
        if entry.updated_at.trim().parse::<jiff::Timestamp>().is_err() {
            return Err(CoreError::InvalidArgument(format!(
                "invalid RFC 3339 updated_at '{}' on JSONL entry '{}'",
                entry.updated_at, entry.id
            )));
        }
        let incoming_sha = canonical_entry_sha256(entry)?;
        if let Some(db_entry) = store.get_entry(&entry.id)? {
            let db_sha = canonical_entry_sha256(&db_entry)?;
            match compare_timestamps_rfc3339(&entry.updated_at, &db_entry.updated_at) {
                Some(std::cmp::Ordering::Less) => {
                    // Never allow an older JSONL record to regress newer SQLite state (R4-H3),
                    // and NEVER fabricate `db_sha` as a common ancestor for this destination (R5-H3).
                    continue;
                }
                Some(std::cmp::Ordering::Equal) => {
                    if incoming_sha == db_sha {
                        let had_embeddings: i64 = tx.query_row(
                            "SELECT COUNT(*) FROM embeddings WHERE entry_id = ?1",
                            params![entry.id],
                            |r| r.get(0),
                        )?;
                        embeddings_preserved += usize::try_from(had_embeddings).unwrap_or(0);
                        next_baseline.entries.insert(entry.id.clone(), db_sha);
                        continue;
                    }
                    // R4-H3: Reject divergent equal-timestamp records unless this destination's
                    // recorded common ancestor proves SQLite did NOT change independently.
                    let sqlite_unchanged_from_ancestor = prev_baseline
                        .entries
                        .get(&entry.id)
                        .is_some_and(|base_sha| base_sha == &db_sha);
                    if !sqlite_unchanged_from_ancestor {
                        return Err(CoreError::InvalidArgument(format!(
                            "JSONL sync conflict for entry '{}': equal updated_at '{}' with divergent content and no matching common ancestor; refusing to overwrite authoritative SQLite state",
                            entry.id, entry.updated_at
                        )));
                    }
                }
                Some(std::cmp::Ordering::Greater) => {}
                None => {
                    return Err(CoreError::InvalidArgument(format!(
                        "cannot compare JSONL updated_at '{}' against SQLite updated_at '{}' for entry '{}'",
                        entry.updated_at, db_entry.updated_at, entry.id
                    )));
                }
            }
        }
        let had_embeddings: i64 = tx.query_row(
            "SELECT COUNT(*) FROM embeddings WHERE entry_id = ?1",
            params![entry.id],
            |r| r.get(0),
        )?;
        let content_unchanged = upsert_entry_in_tx(&tx, entry, true)?;
        entries_upserted += 1;
        if had_embeddings > 0 && content_unchanged {
            embeddings_preserved += usize::try_from(had_embeddings).unwrap_or(0);
        }
        next_baseline.entries.insert(entry.id.clone(), incoming_sha);
    }

    for task in &parsed_tasks {
        if task.updated_at.trim().parse::<jiff::Timestamp>().is_err() {
            return Err(CoreError::InvalidArgument(format!(
                "invalid RFC 3339 updated_at '{}' on JSONL task '{}'",
                task.updated_at, task.id
            )));
        }
        let incoming_sha = canonical_task_sha256(task)?;
        if let Some(db_task) = store.get_task(&task.id)? {
            let db_sha = canonical_task_sha256(&db_task)?;
            match compare_timestamps_rfc3339(&task.updated_at, &db_task.updated_at) {
                Some(std::cmp::Ordering::Less) => {
                    // Never allow an older JSONL task to regress newer SQLite state, and NEVER
                    // fabricate `db_sha` as a common ancestor for this destination (R5-H3).
                    continue;
                }
                Some(std::cmp::Ordering::Equal) => {
                    if incoming_sha == db_sha {
                        next_baseline.tasks.insert(task.id.clone(), db_sha);
                        continue;
                    }
                    let sqlite_unchanged_from_ancestor = prev_baseline
                        .tasks
                        .get(&task.id)
                        .is_some_and(|base_sha| base_sha == &db_sha);
                    if !sqlite_unchanged_from_ancestor {
                        return Err(CoreError::InvalidArgument(format!(
                            "JSONL sync conflict for task '{}': equal updated_at '{}' with divergent content and no matching common ancestor; refusing to overwrite authoritative SQLite state",
                            task.id, task.updated_at
                        )));
                    }
                }
                Some(std::cmp::Ordering::Greater) => {}
                None => {
                    return Err(CoreError::InvalidArgument(format!(
                        "cannot compare JSONL updated_at '{}' against SQLite updated_at '{}' for task '{}'",
                        task.updated_at, db_task.updated_at, task.id
                    )));
                }
            }
        }
        upsert_task_in_tx(&tx, task, None)?;
        tasks_upserted += 1;
        next_baseline.tasks.insert(task.id.clone(), incoming_sha);
    }

    let next_baseline_json = serde_json::to_string(&next_baseline)?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![dest_key, current_sha],
    )?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![base_key, next_baseline_json],
    )?;
    tx.commit()?;

    Ok(JsonlSyncReport {
        changed: true,
        entries_upserted,
        tasks_upserted,
        embeddings_preserved,
        sha256: Some(current_sha),
    })
}

fn parse_jsonl_record_line(trimmed: &str) -> Result<JsonlRecord, serde_json::Error> {
    let mut val: serde_json::Value = serde_json::from_str(trimmed)?;
    let mut legacy_block_missing_freeze = false;
    if let Some(obj) = val.as_object_mut()
        && obj.get("record").and_then(serde_json::Value::as_str) == Some("entry")
    {
        let has_freeze_key = obj.contains_key("freeze_paths");
        if let Some(eff) = obj
            .get("rule_effect")
            .and_then(serde_json::Value::as_str)
            .map(str::to_ascii_lowercase)
        {
            if eff == "verify" {
                let auth = obj
                    .get("authority")
                    .and_then(serde_json::Value::as_str)
                    .and_then(crate::types::Authority::parse)
                    .unwrap_or(crate::types::Authority::AgentObserved);
                let next_effect = if auth.requires_source_quote() {
                    "block"
                } else {
                    "gate"
                };
                obj.insert(
                    "rule_effect".to_string(),
                    serde_json::Value::String(next_effect.to_string()),
                );
            } else if eff == "block" && !has_freeze_key {
                legacy_block_missing_freeze = true;
            }
        }
    }
    let mut rec: JsonlRecord = serde_json::from_value(val)?;
    if let JsonlRecord::Entry(ref mut entry) = rec {
        if legacy_block_missing_freeze && !entry.freeze_paths && entry.legacy_block_should_freeze()
        {
            entry.freeze_paths = true;
        }
        entry.release_when = entry
            .release_when
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    Ok(rec)
}

fn canonicalize_timestamp_str(ts: &str) -> String {
    ts.trim()
        .parse::<jiff::Timestamp>()
        .map_or_else(|_| ts.trim().to_string(), |parsed| parsed.to_string())
}

pub(crate) fn canonical_entry_sha256(e: &Entry) -> CoreResult<String> {
    let mut norm = e.clone();
    norm.created_at = canonicalize_timestamp_str(&norm.created_at);
    norm.updated_at = canonicalize_timestamp_str(&norm.updated_at);
    norm.release_when = norm
        .release_when
        .take()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(sha256_hex(serde_json::to_string(&norm)?.as_bytes()))
}

/// Computes the exact pre-v0.15 `canonical_entry_sha256` (without `freeze_paths` / `release_when`
/// and with the persisted raw `rule_effect` string) so one-time SQLite migration can reconcile
/// existing JSONL baselines and Markdown manifests without triggering spurious conflicts.
pub(crate) fn legacy_v1_entry_sha256(e: &Entry, raw_rule_effect: &str) -> CoreResult<String> {
    #[derive(Serialize)]
    struct LegacyV1Entry<'a> {
        id: &'a str,
        scope: &'a crate::types::ScopeRef,
        kind: crate::types::EntryKind,
        status: EntryStatus,
        authority: crate::types::Authority,
        title: &'a str,
        body: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_quote: &'a Option<String>,
        rule_effect: &'a str,
        always_include: bool,
        tags: &'a [String],
        anchors: &'a [crate::types::Anchor],
        links: &'a [crate::types::Link],
        #[serde(skip_serializing_if = "Option::is_none")]
        supersedes_id: &'a Option<String>,
        open_decision: bool,
        created_at: String,
        updated_at: String,
    }

    let legacy = LegacyV1Entry {
        id: &e.id,
        scope: &e.scope,
        kind: e.kind,
        status: e.status,
        authority: e.authority,
        title: &e.title,
        body: &e.body,
        source_quote: &e.source_quote,
        rule_effect: raw_rule_effect,
        always_include: e.always_include,
        tags: &e.tags,
        anchors: &e.anchors,
        links: &e.links,
        supersedes_id: &e.supersedes_id,
        open_decision: e.open_decision,
        created_at: canonicalize_timestamp_str(&e.created_at),
        updated_at: canonicalize_timestamp_str(&e.updated_at),
    };
    Ok(sha256_hex(serde_json::to_string(&legacy)?.as_bytes()))
}

/// Reconciles persisted JSONL baselines and Markdown manifests inside an active SQLite write
/// transaction after the one-time Guardrails v2 migration updates canonical entry hashes.
pub(crate) fn reconcile_projection_baselines_in_tx(
    tx: &crate::db::DbConn,
    migrated_hashes: &HashMap<String, (String, String)>,
) -> CoreResult<()> {
    let jsonl_prefix = format!("{META_JSONL_BASELINE}.%");
    let mut jsonl_rows: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = tx.prepare("SELECT key, value FROM meta WHERE key LIKE ?1")?;
        let mapped = stmt.query_map(params![jsonl_prefix], |r| {
            Ok((r.get::<String>(0)?, r.get::<String>(1)?))
        })?;
        for row in mapped {
            jsonl_rows.push(row?);
        }
    }
    for (key, raw) in jsonl_rows {
        if let Ok(mut baseline) = serde_json::from_str::<JsonlDestinationBaseline>(&raw) {
            let mut changed = false;
            for (entry_id, sha) in &mut baseline.entries {
                if let Some((old_sha, new_sha)) = migrated_hashes.get(entry_id)
                    && sha == old_sha
                {
                    sha.clone_from(new_sha);
                    changed = true;
                }
            }
            if changed {
                let updated = serde_json::to_string(&baseline)?;
                tx.execute(
                    "UPDATE meta SET value = ?1 WHERE key = ?2",
                    params![updated, key],
                )?;
            }
        }
    }

    let md_prefix = format!("{META_MD_PROJECTION_MANIFEST}.%");
    let mut md_rows: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = tx.prepare("SELECT key, value FROM meta WHERE key LIKE ?1")?;
        let mapped = stmt.query_map(params![md_prefix], |r| {
            Ok((r.get::<String>(0)?, r.get::<String>(1)?))
        })?;
        for row in mapped {
            md_rows.push(row?);
        }
    }
    for (key, raw) in md_rows {
        if let Ok(mut manifest) = serde_json::from_str::<MarkdownManifest>(&raw) {
            let mut changed = false;
            for item in manifest
                .files
                .values_mut()
                .chain(manifest.retiring_files.values_mut())
            {
                if let Some((old_sha, new_sha)) = migrated_hashes.get(&item.entry_id)
                    && item.sqlite_state_sha256 == *old_sha
                {
                    item.sqlite_state_sha256.clone_from(new_sha);
                    changed = true;
                }
            }
            if changed {
                let updated = serde_json::to_string(&manifest)?;
                tx.execute(
                    "UPDATE meta SET value = ?1 WHERE key = ?2",
                    params![updated, key],
                )?;
            }
        }
    }
    Ok(())
}

fn canonical_task_sha256(t: &TaskRecord) -> CoreResult<String> {
    let mut norm = t.clone();
    norm.created_at = canonicalize_timestamp_str(&norm.created_at);
    norm.updated_at = canonicalize_timestamp_str(&norm.updated_at);
    Ok(sha256_hex(serde_json::to_string(&norm)?.as_bytes()))
}

fn normalize_text_bytes(content: &str) -> Vec<u8> {
    let mut bytes = content.as_bytes().to_vec();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes
}

/// Exclusively creates a unique temporary file (`O_CREAT | O_EXCL` via `create_new(true)`),
/// never truncating an existing file or following a pre-existing symlink, and arms RAII cleanup
/// ONLY after acquiring exclusive ownership (R6-H5).
fn create_exclusive_temp_file(
    parent: &Path,
    file_name: &str,
    tag: &str,
) -> CoreResult<(TempFileGuard, std::fs::File)> {
    let pid = std::process::id();
    for _ in 0..64 {
        let nonce = TMP_FILE_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.{tag}.{pid}.{nonce}.tmp"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((TempFileGuard::new(candidate), file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(CoreError::Io(e)),
        }
    }
    Err(CoreError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("exhausted exclusive temporary file slots for '{file_name}'"),
    )))
}

#[cfg(unix)]
fn path_to_cstring(path: &Path) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt as _;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))
}

/// Atomically exchanges two existing directory entries (`RENAME_SWAP` on macOS,
/// `RENAME_EXCHANGE` on Linux) so the replaced preimage remains intact at `a` for exact
/// post-exchange SHA verification and zero-data-loss rollback on concurrent edits (R6-H4).
fn atomic_exchange_paths(a: &Path, b: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{c_char, c_int, c_uint};
        const RENAME_SWAP: c_uint = 0x0000_0002;
        unsafe extern "C" {
            fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
        }
        let ca = path_to_cstring(a)?;
        let cb = path_to_cstring(b)?;
        // SAFETY: `ca` and `cb` are valid NUL-terminated C strings alive across the syscall.
        let rc = unsafe { renamex_np(ca.as_ptr(), cb.as_ptr(), RENAME_SWAP) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(45 | 78 | 22) => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                err.to_string(),
            )),
            _ => Err(err),
        }
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        use std::ffi::c_long;
        const AT_FDCWD: c_long = -100;
        const RENAME_EXCHANGE: c_long = 2;
        #[cfg(target_arch = "x86_64")]
        const SYS_RENAMEAT2: c_long = 316;
        #[cfg(target_arch = "aarch64")]
        const SYS_RENAMEAT2: c_long = 276;
        // Invoke `renameat2` via `syscall(2)` rather than a glibc-only `renameat2` wrapper symbol
        // so static `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` binaries link cleanly.
        unsafe extern "C" {
            fn syscall(num: c_long, ...) -> c_long;
        }
        let ca = path_to_cstring(a)?;
        let cb = path_to_cstring(b)?;
        // SAFETY: `ca` and `cb` are valid NUL-terminated C strings alive across the syscall;
        // all integer arguments are passed as `c_long` matching Linux's 64-bit syscall ABI.
        let rc = unsafe {
            syscall(
                SYS_RENAMEAT2,
                AT_FDCWD,
                ca.as_ptr(),
                AT_FDCWD,
                cb.as_ptr(),
                RENAME_EXCHANGE,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(38 | 95 | 22) => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                err.to_string(),
            )),
            _ => Err(err),
        }
    }
    #[cfg(not(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    )))]
    {
        let _ = (a, b);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "atomic path exchange is unsupported on this platform",
        ))
    }
}

fn publish_new_file_no_clobber(path: &Path, new_bytes: &[u8], label: &str) -> CoreResult<()> {
    if path.exists() {
        return Err(CoreError::InvalidArgument(format!(
            "projection conflict: '{label}' appeared on disk during export; preserving competing file"
        )));
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("projection.md");
    let (tmp, mut f) = create_exclusive_temp_file(parent, file_name, "fc-new")?;
    f.write_all(new_bytes)?;
    f.sync_all()?;
    drop(f);
    // Kernel-atomic no-clobber link(2): fails with AlreadyExists if a human created `path`
    // concurrently at any nanosecond between pre-flight and publication!
    match std::fs::hard_link(tmp.path(), path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(CoreError::InvalidArgument(format!(
                "projection conflict: '{label}' appeared on disk concurrently during export; preserving competing file"
            )))
        }
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .map_err(|oe| {
                    if oe.kind() == std::io::ErrorKind::AlreadyExists {
                        CoreError::InvalidArgument(format!(
                            "projection conflict: '{label}' appeared on disk concurrently during export; preserving competing file"
                        ))
                    } else {
                        CoreError::Io(oe)
                    }
                })?;
            f.write_all(new_bytes)?;
            f.sync_all()?;
            Ok(())
        }
        Err(e) => Err(CoreError::Io(e)),
    }
}

/// Preimage-verified Markdown/JSONL publication protocol (R5-H7 + R6-H4 + R6-H5 + R6-M6):
/// - Exclusive temp creation (`create_new(true)`) never truncates or follows symlinks.
/// - Absent targets publish via kernel-atomic `hard_link`.
/// - Existing targets publish via atomic `RENAME_SWAP`/`RENAME_EXCHANGE` + post-exchange SHA
///   verification of the displaced inode, atomically rolling back any concurrent human edit!
fn publish_guarded_file(
    path: &Path,
    expected_prev_sha: Option<&str>,
    new_bytes: &[u8],
    label: &str,
) -> CoreResult<()> {
    publish_guarded_file_with_hook(path, expected_prev_sha, new_bytes, label, || Ok(()))
}

/// Exclusively preserves foreign/human bytes currently at `displaced_path` under a no-clobber
/// conflict copy beside `path` via `hard_link`. NEVER overwrites an existing conflict file and
/// NEVER deletes `displaced_path` if no-clobber conflict creation fails — returning the exact
/// surviving path on disk (R7-H3).
fn preserve_conflict_bytes_no_clobber(
    parent: &Path,
    file_name: &str,
    displaced_path: &Path,
) -> PathBuf {
    let pid = std::process::id();
    for _ in 0..64 {
        let nonce = TMP_FILE_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!("{file_name}.fc-conflict.{pid}.{nonce}"));
        if std::fs::hard_link(displaced_path, &candidate).is_ok() {
            let _ = fs::remove_file(displaced_path);
            return candidate;
        }
    }
    // Every exclusive conflict slot failed (e.g. pre-existing directories or unsupported hard_link):
    // leave `displaced_path` intact on disk so ZERO human bytes are ever deleted!
    displaced_path.to_path_buf()
}

fn publish_guarded_file_with_hook<F>(
    path: &Path,
    expected_prev_sha: Option<&str>,
    new_bytes: &[u8],
    label: &str,
    before_swap: F,
) -> CoreResult<()>
where
    F: FnMut() -> CoreResult<()>,
{
    publish_guarded_file_with_hooks(
        path,
        expected_prev_sha,
        new_bytes,
        label,
        before_swap,
        atomic_exchange_paths,
    )
}

fn publish_guarded_file_with_hooks<F, E>(
    path: &Path,
    expected_prev_sha: Option<&str>,
    new_bytes: &[u8],
    label: &str,
    mut before_swap: F,
    mut exchange_fn: E,
) -> CoreResult<()>
where
    F: FnMut() -> CoreResult<()>,
    E: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(CoreError::PermissionDenied(format!(
            "refusing symlink '{label}' during guarded projection publication"
        )));
    }

    match expected_prev_sha {
        None => {
            before_swap()?;
            publish_new_file_no_clobber(path, new_bytes, label)
        }
        Some(prev_sha) => {
            // R6-M6: If the previously owned file was deleted on disk before publish, ALWAYS route
            // through kernel-atomic no-clobber `hard_link` so a concurrently created file cannot be
            // overwritten by `fs::rename`!
            if !path.exists() {
                before_swap()?;
                return publish_new_file_no_clobber(path, new_bytes, label);
            }
            if !path.is_file() {
                return Err(CoreError::InvalidArgument(format!(
                    "projection conflict: '{label}' is no longer a regular file during export"
                )));
            }
            let live_bytes = match fs::read(path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    before_swap()?;
                    return publish_new_file_no_clobber(path, new_bytes, label);
                }
                Err(e) => return Err(CoreError::Io(e)),
            };
            if sha256_hex(&live_bytes) != prev_sha {
                return Err(CoreError::InvalidArgument(format!(
                    "projection conflict: '{label}' was modified on disk during export; preserving human edit"
                )));
            }
            if live_bytes == new_bytes {
                return Ok(());
            }
            let parent = path.parent().unwrap_or_else(|| Path::new("."));
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("projection.md");
            let (mut tmp, mut f) = create_exclusive_temp_file(parent, file_name, "fc-upd")?;
            f.write_all(new_bytes)?;
            f.sync_all()?;
            drop(f);

            if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CoreError::PermissionDenied(format!(
                    "refusing symlink '{label}' during guarded projection replacement"
                )));
            }
            if !path.is_file() {
                return Err(CoreError::InvalidArgument(format!(
                    "projection conflict: '{label}' changed or vanished on disk during export; preserving competing state"
                )));
            }
            let live_bytes = match fs::read(path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(CoreError::InvalidArgument(format!(
                        "projection conflict: '{label}' vanished on disk during export; refusing unguarded overwrite"
                    )));
                }
                Err(e) => return Err(CoreError::Io(e)),
            };
            if sha256_hex(&live_bytes) != prev_sha {
                return Err(CoreError::InvalidArgument(format!(
                    "projection conflict: '{label}' was modified on disk during export; preserving human edit"
                )));
            }

            // Deterministic test hook point immediately after final pre-swap SHA check (R6-H4).
            before_swap()?;

            // R6-H4 + R7-H2 + R7-H3: Linearizable atomic exchange (`RENAME_SWAP` / `RENAME_EXCHANGE`).
            // Fails CLOSED when exchange is unsupported (never falling back to unguarded `rename`).
            // Disarms automatic temp deletion the instant foreign bytes land at `tmp`, and uses
            // exclusive no-clobber conflict preservation if a second concurrent edit lands during rollback!
            match exchange_fn(tmp.path(), path) {
                Ok(()) => {
                    let displaced_is_symlink = std::fs::symlink_metadata(tmp.path())
                        .is_ok_and(|m| m.file_type().is_symlink());
                    let displaced_matches = !displaced_is_symlink
                        && fs::read(tmp.path()).is_ok_and(|b| sha256_hex(&b) == prev_sha);
                    if displaced_matches {
                        // `tmp` holds the verified unchanged preimage; dropping `tmp` deletes it cleanly.
                        return Ok(());
                    }
                    // R7-H3: Relinquish automatic deletion IMMEDIATELY before rollback because
                    // `tmp` currently holds competing human/foreign content!
                    let displaced_path = tmp.disarm_take();
                    if exchange_fn(&displaced_path, path).is_ok() {
                        let restored_ours = fs::read(&displaced_path).is_ok_and(|b| b == new_bytes);
                        if restored_ours {
                            let _ = fs::remove_file(&displaced_path);
                        } else {
                            let preserved = preserve_conflict_bytes_no_clobber(
                                parent,
                                file_name,
                                &displaced_path,
                            );
                            return Err(CoreError::InvalidArgument(format!(
                                "projection conflict: '{label}' received multiple concurrent edits during export; restored first edit at '{label}' and preserved second edit at '{}'",
                                preserved.display()
                            )));
                        }
                    } else {
                        return Err(CoreError::InvalidArgument(format!(
                            "projection conflict: '{label}' was modified on disk during export and rollback swap could not complete; preserved competing edit intact at '{}'",
                            displaced_path.display()
                        )));
                    }
                    if displaced_is_symlink {
                        return Err(CoreError::PermissionDenied(format!(
                            "refusing symlink '{label}' during guarded projection replacement"
                        )));
                    }
                    Err(CoreError::InvalidArgument(format!(
                        "projection conflict: '{label}' was modified on disk during export; preserving human edit"
                    )))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    publish_new_file_no_clobber(path, new_bytes, label)
                }
                Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                    // R7-H2: Fail closed when guarded atomic exchange is unavailable on this
                    // filesystem rather than silently degrading to an unguarded replacing rename!
                    Err(CoreError::InvalidArgument(format!(
                        "projection conflict: guarded atomic replacement for '{label}' is unsupported on this filesystem; refusing unguarded overwrite"
                    )))
                }
                Err(e) => Err(CoreError::Io(e)),
            }
        }
    }
}

fn write_atomic_bytes(path: &Path, payload: &[u8]) -> CoreResult<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("projection");
    let (mut tmp, mut file) = create_exclusive_temp_file(parent, file_name, "tmp")?;
    file.write_all(payload)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp.path(), path)?;
    tmp.disarm();
    Ok(())
}

fn compute_markdown_entries_dir_sha256(entries_dir: &Path) -> CoreResult<String> {
    let mut md_paths: Vec<(String, PathBuf)> = Vec::new();
    for entry_res in fs::read_dir(entries_dir)? {
        let entry = entry_res?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
            continue;
        };
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file()
            && Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            md_paths.push((name, path));
        }
    }
    md_paths.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (name, path) in md_paths {
        hasher.update(name.as_bytes());
        hasher.update([0u8]);
        let bytes = fs::read(&path)?;
        hasher.update(&bytes);
        hasher.update([0xffu8]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

struct ProjectedEntryFrontmatter {
    entry_id: String,
    status: String,
    rule_effect: Option<String>,
    freeze_paths: Option<bool>,
    release_when: Option<String>,
    h1_title: Option<String>,
    prose_body: String,
}

fn markdown_frontmatter_guardrail_mismatch(
    fm: &ProjectedEntryFrontmatter,
    existing: &Entry,
) -> Option<&'static str> {
    let expected_effect = if existing.rule_effect == crate::types::RuleEffect::Guide {
        None
    } else {
        Some(existing.rule_effect.as_str())
    };
    let parsed_effect = fm
        .rule_effect
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("guide"));
    let effects_match = match (expected_effect, parsed_effect) {
        (None, None) => true,
        (Some(exp), Some(got)) => exp.eq_ignore_ascii_case(got),
        _ => false,
    };
    if !effects_match {
        return Some("rule_effect");
    }

    if let Some(parsed_freeze) = fm.freeze_paths
        && parsed_freeze != existing.freeze_paths
    {
        return Some("freeze_paths");
    }

    let expected_release = existing
        .release_when
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let parsed_release = fm
        .release_when
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if parsed_release != expected_release {
        return Some("release_when");
    }

    None
}

fn normalize_projected_body(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines
        .iter()
        .position(|l| !l.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(start, |i| i + 1);
    if start >= end {
        String::new()
    } else {
        // Preserve leading indentation on every line (critical for indented code blocks).
        lines[start..end].join("\n")
    }
}

fn projected_content_sha256(title: &str, body: &str) -> String {
    let norm_body = normalize_projected_body(body);
    let mut hasher = Sha256::new();
    hasher.update(title.trim().as_bytes());
    hasher.update([0u8]);
    hasher.update(norm_body.as_bytes());
    encode_hex_lower(&hasher.finalize())
}

fn format_projected_entry_markdown(entry: &Entry) -> String {
    let title_trimmed = entry.title.trim();
    let body_norm = normalize_projected_body(&entry.body);
    let content_sha = projected_content_sha256(title_trimmed, &body_norm);
    let mut fm = format!(
        "---\nentry_id: {}\nkind: {}\nauthority: {}\nstatus: {}\nopen_decision: {}\nupdated: {}\nrendered_sha256: {}\n",
        serde_json::to_string(&entry.id).unwrap_or_else(|_| format!("\"{}\"", entry.id)),
        entry.kind.as_str(),
        entry.authority.as_str(),
        entry.status.as_str(),
        entry.open_decision,
        serde_json::to_string(&entry.updated_at)
            .unwrap_or_else(|_| format!("\"{}\"", entry.updated_at)),
        serde_json::to_string(&content_sha).unwrap_or_else(|_| format!("\"{content_sha}\"")),
    );
    if entry.rule_effect != crate::types::RuleEffect::Guide {
        fm.push_str(&format!("rule_effect: {}\n", entry.rule_effect.as_str()));
    }
    if entry.freeze_paths {
        fm.push_str("freeze_paths: true\n");
    }
    if let Some(ref cond) = entry.release_when {
        let escaped = serde_json::to_string(cond).unwrap_or_else(|_| "\"\"".to_string());
        fm.push_str(&format!("release_when: {escaped}\n"));
    }
    if let Some(ref quote) = entry.source_quote {
        let escaped = serde_json::to_string(quote).unwrap_or_else(|_| "\"\"".to_string());
        fm.push_str(&format!("source_quote: {escaped}\n"));
    }
    if !entry.tags.is_empty() {
        fm.push_str("tags:\n");
        for t in &entry.tags {
            fm.push_str(&format!("  - {}\n", t.to_ascii_lowercase()));
        }
    }
    fm.push_str("---\n\n");
    if body_norm.is_empty() {
        fm.push_str(&format!("# {title_trimmed}\n"));
    } else {
        fm.push_str(&format!("# {title_trimmed}\n\n{body_norm}\n"));
    }
    fm
}

fn parse_projected_entry_frontmatter(raw: &str) -> Option<ProjectedEntryFrontmatter> {
    let (Some(fm), after) = split_yaml_frontmatter(raw) else {
        return None;
    };
    let mut entry_id = None;
    let mut status = "active".to_string();
    let mut rule_effect = None;
    let mut freeze_paths = None;
    let mut release_when = None;

    let parse_scalar = |raw_v: &str| -> String {
        let t = raw_v.trim();
        serde_json::from_str::<String>(t).unwrap_or_else(|_| t.trim_matches('"').to_string())
    };

    for line in fm.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("entry_id:") {
            entry_id = Some(parse_scalar(v));
        } else if let Some(v) = trimmed.strip_prefix("status:") {
            status = parse_scalar(v);
        } else if let Some(v) = trimmed.strip_prefix("rule_effect:") {
            rule_effect = Some(parse_scalar(v));
        } else if let Some(v) = trimmed.strip_prefix("freeze_paths:") {
            let parsed = parse_scalar(v);
            freeze_paths = Some(parsed.eq_ignore_ascii_case("true"));
        } else if let Some(v) = trimmed.strip_prefix("release_when:") {
            release_when = Some(parse_scalar(v));
        }
    }

    let entry_id = entry_id.filter(|s| !s.is_empty())?;
    let mut h1_title = None;
    let mut body_lines = Vec::new();
    let mut consumed_h1 = false;
    for line in after.lines() {
        if !consumed_h1 {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(heading) = line.trim_start().strip_prefix("# ") {
                // Preserve literal trailing `#` characters (e.g. `C#` or `F#`).
                let clean = heading.trim();
                if !clean.is_empty() {
                    h1_title = Some(clean.to_string());
                    consumed_h1 = true;
                    continue;
                }
            }
            consumed_h1 = true;
        }
        // Preserve ALL body lines verbatim, including blockquotes and leading indentation.
        body_lines.push(line);
    }

    Some(ProjectedEntryFrontmatter {
        entry_id,
        status,
        rule_effect,
        freeze_paths,
        release_when,
        h1_title,
        prose_body: normalize_projected_body(&body_lines.join("\n")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewEntry;
    use crate::types::{Authority, EntryKind, ScopeRef};
    use tempfile::TempDir;

    #[test]
    fn markdown_projection_renders_generic_markdown_preserves_custom_files_and_promotes_human_edits()
    -> CoreResult<()> {
        let tmp = TempDir::new()?;
        let root = tmp.path();
        fs::create_dir_all(root.join("_agent/entries"))?;
        // Unrelated user files both outside AND inside `entries/` MUST remain untouched.
        fs::write(root.join("_agent/custom.base"), "views: []\n")?;
        fs::write(
            root.join("_agent/entries/handwritten-user-note.md"),
            "# My Own Note\nNever delete this.\n",
        )?;
        fs::write(
            root.join("_agent/entries/coffee-roast-preference.md"),
            "# Colliding Handwritten Note\nMust NOT be overwritten by slug collision!\n",
        )?;

        let mut store = KnowledgeStore::open_in_memory()?;
        let mut entry = NewEntry::new(
            ScopeRef {
                kind: ScopeKind::Project,
                id: "notes".to_string(),
            },
            EntryKind::Fact,
            Authority::AgentObserved,
            "Coffee Roast Preference",
            "Prefers medium roast beans.\n\n> Barista quote: \"Light roast shines at 93C.\"",
        );
        entry.tags = vec!["preferences".to_string()];
        let created = store.record_entry(entry)?;

        // Also record a user-scoped entry to verify exporter NEVER projects ScopeKind::User.
        store.record_entry(NewEntry::new(
            ScopeRef::user(),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Secret Global User Pref",
            "Must never appear in workspace projection.",
        ))?;

        let proj = projection_for_config(&ProjectionConfig {
            format: ProjectionFormat::Markdown,
            dir: "_agent".to_string(),
        });

        let sync1 = proj.sync(&mut store, root)?;
        assert_eq!(sync1.exported.entries_written, 1);
        assert!(root.join("_agent/index.md").is_file());
        assert!(root.join("_agent/brief.md").is_file());
        assert!(!root.join("_agent/memory.base").exists());
        assert!(root.join("_agent/custom.base").is_file());
        assert!(
            root.join("_agent/entries/handwritten-user-note.md")
                .is_file()
        );
        // Colliding handwritten note must stay untouched; generated file gets hash suffix!
        assert!(
            fs::read_to_string(root.join("_agent/entries/coffee-roast-preference.md"))?
                .contains("Colliding Handwritten Note")
        );

        let index_txt = fs::read_to_string(root.join("_agent/index.md"))?;
        assert!(!index_txt.to_ascii_lowercase().contains("obsidian"));
        assert!(!index_txt.contains("[["));
        assert!(!index_txt.contains("Secret Global User Pref"));

        // Blockquotes in body MUST round-trip losslessly with ZERO false-positive human edit!
        let noop = proj.import_if_changed(&mut store, root)?;
        assert!(!noop.changed);
        let unchanged = store
            .get_entry(&created.id)?
            .ok_or_else(|| CoreError::EntryNotFound(created.id.clone()))?;
        assert_eq!(unchanged.authority, Authority::AgentObserved);
        assert!(unchanged.body.contains("> Barista quote:"));

        // Find the SQLite-manifest-tracked generated file (zero workspace manifest file).
        assert!(!root.join("_agent/.fireclick-manifest.json").exists());
        let canon_root = fs::canonicalize(root)?;
        let manifest_key = md_manifest_meta_key(&canon_root.join("_agent"));
        let manifest = load_and_validate_markdown_manifest(&store, &manifest_key)?;
        let gen_fname = manifest
            .files
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| CoreError::EntryNotFound("missing manifest entry".into()))?;
        let entry_file = root.join("_agent/entries").join(&gen_fname);

        // R2-H6: Placing an unowned copy of the projected file inside `entries/` with modified
        // prose or `status: withdrawn` MUST NOT alter or withdraw the real SQLite entry!
        let forged_copy = fs::read_to_string(&entry_file)?
            .replace("status: active", "status: withdrawn")
            .replace("medium roast", "burnt charcoal");
        fs::write(root.join("_agent/entries/unowned-copy.md"), forged_copy)?;
        let unowned_imp = proj.import_if_changed(&mut store, root)?;
        assert_eq!(unowned_imp.human_withdrawals_imported, 0);
        assert_eq!(unowned_imp.human_edits_imported, 0);
        assert_eq!(
            store
                .get_entry(&created.id)?
                .ok_or_else(|| CoreError::EntryNotFound(created.id.clone()))?
                .status,
            EntryStatus::Active
        );

        // R2-M4: Formatting-only edit (extra blank line) reconciles file digest without deadlocking export!
        let fmt_only = format!("{}\n\n", fs::read_to_string(&entry_file)?);
        fs::write(&entry_file, fmt_only)?;
        let fmt_sync = proj.sync(&mut store, root)?;
        assert_eq!(fmt_sync.imported.human_edits_imported, 0);

        // Title-only edit MUST be detected, AND direct export without prior import MUST refuse to clobber!
        let title_edited = fs::read_to_string(&entry_file)?
            .replace("# Coffee Roast Preference", "# Coffee Bean Preference");
        fs::write(&entry_file, title_edited)?;
        assert!(
            proj.export(&store, root).is_err(),
            "direct export must refuse overwriting unimported human edit"
        );

        let sync2 = proj.sync(&mut store, root)?;
        assert_eq!(sync2.imported.human_edits_imported, 1);
        let updated = store
            .get_entry(&created.id)?
            .ok_or_else(|| CoreError::EntryNotFound(created.id.clone()))?;
        assert_eq!(updated.authority, Authority::HumanStated);
        assert_eq!(updated.title, "Coffee Bean Preference");
        assert!(
            updated.supersedes_id.as_deref() != Some(created.id.as_str()),
            "human projection edit must never create self-referential supersedes_id"
        );

        // Simulate human withdrawing via frontmatter status -> prunes ONLY manifest-owned file, leaving handwritten notes intact!
        let manifest2 = load_and_validate_markdown_manifest(&store, &manifest_key)?;
        let gen_fname2 = manifest2
            .files
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| CoreError::EntryNotFound("missing manifest entry".into()))?;
        let entry_file2 = root.join("_agent/entries").join(&gen_fname2);
        let withdrawn_doc =
            fs::read_to_string(&entry_file2)?.replace("status: active", "status: withdrawn");
        fs::write(&entry_file2, withdrawn_doc)?;
        let sync3 = proj.sync(&mut store, root)?;
        assert_eq!(sync3.imported.human_withdrawals_imported, 1);
        assert_eq!(sync3.exported.entries_written, 0);
        assert_eq!(sync3.exported.files_pruned, 1);
        assert!(
            root.join("_agent/entries/handwritten-user-note.md")
                .is_file()
        );
        assert!(
            root.join("_agent/entries/coffee-roast-preference.md")
                .is_file()
        );
        assert!(root.join("_agent/entries/unowned-copy.md").is_file());

        Ok(())
    }

    #[test]
    fn markdown_projection_rejects_symlinks_and_protects_against_empty_store_rebuild()
    -> CoreResult<()> {
        let tmp = TempDir::new()?;
        let ws = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(ws.join("_agent"))?;
        fs::create_dir_all(&outside)?;
        fs::write(outside.join("precious.md"), "# Precious\nDo not delete!\n")?;

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ws.join("_agent/entries"))?;

        let store = KnowledgeStore::open_in_memory()?;
        let proj = projection_for_config(&ProjectionConfig {
            format: ProjectionFormat::Markdown,
            dir: "_agent".to_string(),
        });

        #[cfg(unix)]
        {
            assert!(
                proj.export(&store, &ws).is_err(),
                "export must reject symlinked entries/ directory"
            );
            assert!(
                outside.join("precious.md").is_file(),
                "symlink target outside workspace must never be pruned"
            );
        }

        // R2-C1: Hostile manifest key (`../../outside/precious.md`) with matching digest MUST be
        // rejected BEFORE any I/O and leave sentinel untouched!
        let ws_hostile = tmp.path().join("ws_hostile");
        fs::create_dir_all(ws_hostile.join("_agent/entries"))?;
        let sentinel_bytes = fs::read(outside.join("precious.md"))?;
        let hostile_store = KnowledgeStore::open_in_memory()?;
        hostile_store.record_entry(NewEntry::new(
            ScopeRef::project("p"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Unrelated Active",
            "Keep active_entries non-empty",
        ))?;
        let mut hostile_manifest = MarkdownManifest::default();
        hostile_manifest.files.insert(
            "../../../outside/precious.md".to_string(),
            ManifestFileEntry {
                entry_id: "missing-id".to_string(),
                file_sha256: sha256_hex(&sentinel_bytes),
                content_sha256: "abc".to_string(),
                sqlite_state_sha256: String::new(),
            },
        );
        let canon_ws_hostile = fs::canonicalize(&ws_hostile)?;
        let hostile_mkey = md_manifest_meta_key(&canon_ws_hostile.join("_agent"));
        hostile_store.set_meta(&hostile_mkey, &serde_json::to_string(&hostile_manifest)?)?;
        assert!(
            proj.export(&hostile_store, &ws_hostile).is_err(),
            "hostile traversal key in manifest must fail before any I/O"
        );
        assert!(
            outside.join("precious.md").is_file(),
            "outside sentinel file must remain completely untouched"
        );

        // Rebuild safety + lossless round-trip for `C#` title & leading-indented body (`R2-H5`, `R2-M4`)!
        let ws2 = tmp.path().join("ws2");
        fs::create_dir_all(&ws2)?;
        let mut s_full = KnowledgeStore::open_in_memory()?;
        let mut dec = NewEntry::new(
            ScopeRef::project("p"),
            EntryKind::Decision,
            Authority::AgentObserved,
            "Use C#",
            "    let indented = 1;\n\nShould we use option A or B?",
        );
        dec.open_decision = true;
        let dec_rec = s_full.record_entry(dec)?;
        let _ = proj.sync(&mut s_full, &ws2)?;

        // Editing an open decision preserves `open_decision = true`, trailing `#`, and leading indentation!
        let canon_ws2 = fs::canonicalize(&ws2)?;
        let ws2_mkey = md_manifest_meta_key(&canon_ws2.join("_agent"));
        let m = load_and_validate_markdown_manifest(&s_full, &ws2_mkey)?;
        let dec_fname = m
            .files
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| CoreError::EntryNotFound("missing decision file".into()))?;
        let dec_path = ws2.join("_agent/entries").join(&dec_fname);
        fs::write(
            &dec_path,
            fs::read_to_string(&dec_path)?.replace("option A or B?", "option A, B, or C?"),
        )?;
        let _ = proj.import_if_changed(&mut s_full, &ws2)?;
        let dec_after = s_full
            .get_entry(&dec_rec.id)?
            .ok_or_else(|| CoreError::EntryNotFound(dec_rec.id.clone()))?;
        assert!(dec_after.open_decision);
        assert_eq!(dec_after.title, "Use C#");
        assert!(dec_after.body.starts_with("    let indented = 1;"));
        // Repeated read-only import is a no-op!
        assert!(!proj.import_if_changed(&mut s_full, &ws2)?.changed);

        // R2-H5: Partially rebuilt store with 1 unrelated active record AND prior manifest MUST NOT prune `dec_path`!
        let partial_rebuilt = KnowledgeStore::open_in_memory()?;
        let m_raw = s_full.get_meta(&ws2_mkey)?.unwrap_or_default();
        partial_rebuilt.set_meta(&ws2_mkey, &m_raw)?;
        partial_rebuilt.record_entry(NewEntry::new(
            ScopeRef::project("p"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Brand New Fact",
            "Unrelated entry in partially rebuilt DB.",
        ))?;
        let exp_partial = proj.export(&partial_rebuilt, &ws2)?;
        assert_eq!(exp_partial.files_pruned, 0);
        assert!(
            dec_path.is_file(),
            "partially rebuilt store must preserve unaccounted manifest files"
        );

        // Empty rebuilt store with existing manifest refuses mass-prune!
        let empty_rebuilt = KnowledgeStore::open_in_memory()?;
        empty_rebuilt.set_meta(&ws2_mkey, &m_raw)?;
        assert!(
            proj.export(&empty_rebuilt, &ws2).is_err(),
            "empty rebuilt store must refuse pruning existing projection files"
        );
        assert!(dec_path.is_file());

        Ok(())
    }

    #[test]
    fn projection_round3_top_level_collision_cross_worktree_jsonl_monotonicity_and_atomic_import()
    -> CoreResult<()> {
        let tmp = TempDir::new()?;

        // R3-H4: First export MUST refuse overwriting handwritten top-level `index.md` or `brief.md`!
        let ws_hand = tmp.path().join("ws-handwritten");
        fs::create_dir_all(ws_hand.join("_agent"))?;
        fs::write(ws_hand.join("_agent/index.md"), "# My Handwritten Index\n")?;
        fs::write(ws_hand.join("_agent/brief.md"), "# My Handwritten Brief\n")?;
        let store_hand = KnowledgeStore::open_in_memory()?;
        store_hand.record_entry(NewEntry::new(
            ScopeRef::project("p"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Alpha",
            "Body alpha",
        ))?;
        let md_proj = projection_for_config(&ProjectionConfig {
            format: ProjectionFormat::Markdown,
            dir: "_agent".to_string(),
        });
        assert!(
            md_proj.export(&store_hand, &ws_hand).is_err(),
            "R3-H4: first export must refuse overwriting unowned top-level index.md/brief.md"
        );
        assert_eq!(
            fs::read_to_string(ws_hand.join("_agent/index.md"))?,
            "# My Handwritten Index\n"
        );
        assert_eq!(
            fs::read_to_string(ws_hand.join("_agent/brief.md"))?,
            "# My Handwritten Brief\n"
        );

        // R3-H5 + R3-M7: Two linked worktrees sharing one KnowledgeStore keep isolated destination
        // manifests, AND a malformed second file during Markdown import rolls back the first edit!
        let wt_a = tmp.path().join("wt-a");
        let wt_b = tmp.path().join("wt-b");
        fs::create_dir_all(&wt_a)?;
        fs::create_dir_all(&wt_b)?;
        let mut shared = KnowledgeStore::open_in_memory()?;
        let e1 = shared.record_entry(NewEntry::new(
            ScopeRef::project("shared"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Alpha Note",
            "Original alpha body.",
        ))?;
        let e2 = shared.record_entry(NewEntry::new(
            ScopeRef::project("shared"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Beta Note",
            "Original beta body.",
        ))?;
        let _ = md_proj.export(&shared, &wt_a)?;
        // Copy Worktree A's `_agent/entries` into Worktree B and modify Alpha inside Worktree B
        // (Worktree B has never exported, so its destination manifest is empty -> MUST NOT mutate DB!).
        fs::create_dir_all(wt_b.join("_agent/entries"))?;
        let a_alpha = wt_a.join("_agent/entries/alpha-note.md");
        fs::write(
            wt_b.join("_agent/entries/alpha-note.md"),
            fs::read_to_string(&a_alpha)?.replace("Original alpha body.", "Forged wt-b edit."),
        )?;
        let imp_b = md_proj.import_if_changed(&mut shared, &wt_b)?;
        assert_eq!(imp_b.human_edits_imported, 0);
        assert_eq!(
            shared
                .get_entry(&e1.id)?
                .ok_or_else(|| CoreError::EntryNotFound(e1.id.clone()))?
                .body,
            "Original alpha body."
        );

        // R3-M7: Edit Alpha validly + corrupt Beta's frontmatter in Worktree A -> import fails AND rolls back Alpha!
        fs::write(
            &a_alpha,
            fs::read_to_string(&a_alpha)?.replace("Original alpha body.", "Valid edit to alpha."),
        )?;
        fs::write(
            wt_a.join("_agent/entries/beta-note.md"),
            "BROKEN NO FRONTMATTER",
        )?;
        assert!(
            md_proj.import_if_changed(&mut shared, &wt_a).is_err(),
            "R3-M7: malformed second file must fail import"
        );
        assert_eq!(
            shared
                .get_entry(&e1.id)?
                .ok_or_else(|| CoreError::EntryNotFound(e1.id.clone()))?
                .body,
            "Original alpha body.",
            "R3-M7: valid edit to first file must be rolled back atomically when second file fails"
        );

        // R3-M11: Superseding preserves leading indentation on line 1!
        let sup = shared.supersede_entry(
            &e2.id,
            crate::store::SupersedeEntry {
                id: None,
                scope: None,
                kind: None,
                authority: None,
                title: "Indented Beta".to_string(),
                body: "    code_line_1();\n    code_line_2();".to_string(),
                source_quote: None,
                rule_effect: None,
                freeze_paths: None,
                release_when: None,
                always_include: None,
                tags: None,
                anchors: None,
                links: None,
                open_decision: None,
            },
        )?;
        assert!(
            sup.body.starts_with("    code_line_1();"),
            "R3-M11: supersede_entry must preserve leading indentation on line 1"
        );

        // R3-H6: Stale JSONL copy from another worktree (`updated_at < db.updated_at`) MUST NOT overwrite newer SQLite state!
        let jsonl_proj = projection_for_config(&ProjectionConfig {
            format: ProjectionFormat::Jsonl,
            dir: ".fireclick".to_string(),
        });
        let _ = jsonl_proj.export(&shared, &wt_a)?;
        // Copy older JSONL to Worktree B before mutating in Worktree A.
        fs::create_dir_all(wt_b.join(".fireclick"))?;
        fs::copy(
            wt_a.join(".fireclick/entries.jsonl"),
            wt_b.join(".fireclick/entries.jsonl"),
        )?;
        // Update `e1` in shared SQLite (advances `updated_at`).
        let _ = shared.apply_human_projection_edit(
            &e1.id,
            "Alpha Updated Newer",
            "Newer SQLite body.",
            "Newer SQLite body.",
        )?;
        let _ = jsonl_proj.import_if_changed(&mut shared, &wt_b)?;
        let e1_after = shared
            .get_entry(&e1.id)?
            .ok_or_else(|| CoreError::EntryNotFound(e1.id.clone()))?;
        assert_eq!(
            e1_after.body, "Newer SQLite body.",
            "R3-H6: older JSONL in Worktree B must never overwrite newer SQLite state"
        );

        Ok(())
    }

    #[test]
    fn jsonl_projection_uses_configurable_destination_dir() -> CoreResult<()> {
        let tmp = TempDir::new()?;
        let root = tmp.path();
        let store = KnowledgeStore::open_in_memory()?;
        let mut entry = NewEntry::new(
            ScopeRef::project("demo"),
            EntryKind::Fact,
            Authority::HumanStated,
            "Deploy Target",
            "Targets static Linux musl builds.",
        );
        entry.source_quote = Some("Target static Linux musl builds".to_string());
        store.record_entry(entry)?;
        // User-scoped entries must NEVER export to workspace JSONL!
        store.record_entry(NewEntry::new(
            ScopeRef::user(),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Global Only",
            "Must stay out of entries.jsonl.",
        ))?;

        let proj = projection_for_config(&ProjectionConfig {
            format: ProjectionFormat::Jsonl,
            dir: "memory-export".to_string(),
        });
        let exp = proj.export(&store, root)?;
        assert_eq!(exp.entries_written, 1);
        let raw_jsonl = fs::read_to_string(root.join("memory-export/entries.jsonl"))?;
        assert!(!raw_jsonl.contains("Global Only"));

        let mut fresh = KnowledgeStore::open_in_memory()?;
        let imp = proj.import_if_changed(&mut fresh, root)?;
        assert!(imp.changed);
        assert_eq!(imp.entries_imported, 1);
        Ok(())
    }

    #[test]
    fn projection_round5_variable_precision_jsonl_divergent_markdown_worktrees_fault_injection_and_top_level_protection()
    -> CoreResult<()> {
        let tmp = TempDir::new()?;
        let wt_a = tmp.path().join("wt-a");
        let wt_b = tmp.path().join("wt-b");
        fs::create_dir_all(&wt_a)?;
        fs::create_dir_all(&wt_b)?;

        let mut store = KnowledgeStore::open_in_memory()?;

        // 1. Round 5 Gate #3 (High 3): Variable-precision & timezone-offset JSONL timestamps and
        //    divergent equal-version records NEVER silently replace newer/divergent SQLite state!
        let newer_entry = Entry {
            id: "fact-ts-order".to_string(),
            scope: ScopeRef::project("p1"),
            kind: EntryKind::Fact,
            status: EntryStatus::Active,
            authority: Authority::HumanStated,
            title: "Precision Check".to_string(),
            body: "Newer authoritative SQLite body at .11Z".to_string(),
            source_quote: Some("Newer authoritative SQLite body".to_string()),
            rule_effect: crate::types::RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: Vec::new(),
            anchors: Vec::new(),
            links: Vec::new(),
            supersedes_id: None,
            open_decision: false,
            created_at: "2026-12-28T12:00:00Z".to_string(),
            updated_at: "2026-12-28T12:00:00.11Z".to_string(),
        };
        store.put_entry(&newer_entry)?;
        let newer_task = TaskRecord {
            id: "task-ts-order".to_string(),
            scope: ScopeRef::project("p1"),
            title: "Task Precision Check".to_string(),
            spec: "Newer task spec at .11Z".to_string(),
            done_when: "Done".to_string(),
            status: crate::types::TaskStatus::Open,
            kind: None,
            stream: None,
            not_before_utc: None,
            owner: None,
            waiting_on: None,
            recheck_note: None,
            rechecked_premises: BTreeMap::new(),
            verified_by: None,
            soft_claim_paths: Vec::new(),
            links: Vec::new(),
            created_at: "2026-12-28T12:00:00Z".to_string(),
            updated_at: "2026-12-28T12:00:00.11Z".to_string(),
        };
        store
            .put_task(&newer_task)
            .map_err(|e| CoreError::InvalidArgument(e.to_string()))?;

        // Variable-precision stale `.1Z` (lexicographically AFTER `.11Z` because 'Z' > '1'!)
        // plus timezone-offset stale `14:00:00.05+02:00` (= 12:00:00.05Z < 12:00:00.11Z).
        let mut stale_entry_var_prec = newer_entry.clone();
        stale_entry_var_prec.body = "STALE variable-precision .1Z body".to_string();
        stale_entry_var_prec.updated_at = "2026-12-28T12:00:00.1Z".to_string();
        let mut stale_task_tz = newer_task.clone();
        stale_task_tz.spec = "STALE timezone-offset +02:00 task spec".to_string();
        stale_task_tz.updated_at = "2026-12-28T14:00:00.05+02:00".to_string();

        let jsonl_path = wt_a.join("stale.jsonl");
        let stale_payload = format!(
            "{}\n{}\n",
            serde_json::to_string(&JsonlRecord::Entry(stale_entry_var_prec))?,
            serde_json::to_string(&JsonlRecord::Task(stale_task_tz))?,
        );
        fs::write(&jsonl_path, stale_payload)?;
        let _ = sync_from_jsonl_if_changed(&store, &jsonl_path)?;
        assert_eq!(
            store
                .get_entry("fact-ts-order")?
                .ok_or_else(|| CoreError::EntryNotFound("fact-ts-order".into()))?
                .body,
            "Newer authoritative SQLite body at .11Z",
            "R4-H3: stale .1Z record must never overwrite newer .11Z SQLite entry"
        );
        assert_eq!(
            store
                .get_task("task-ts-order")?
                .ok_or_else(|| CoreError::InvalidArgument("missing task-ts-order".into()))?
                .spec,
            "Newer task spec at .11Z",
            "R4-H3: stale +02:00 offset task must never overwrite newer .11Z SQLite task"
        );

        // Divergent equal-version JSONL record with no matching common ancestor MUST fail closed!
        let mut equal_ts_conflict = newer_entry.clone();
        equal_ts_conflict.body = "CONFLICTING equal-timestamp body".to_string();
        equal_ts_conflict.updated_at = "2026-12-28T12:00:00.110000Z".to_string(); // same instant as .11Z!
        let conflict_jsonl = wt_b.join("conflict.jsonl");
        fs::write(
            &conflict_jsonl,
            format!(
                "{}\n",
                serde_json::to_string(&JsonlRecord::Entry(equal_ts_conflict))?
            ),
        )?;
        let conflict_res = merge_and_export_jsonl(&store, &conflict_jsonl);
        assert!(
            conflict_res.is_err(),
            "R4-H3: divergent equal-timestamp JSONL record without matching common ancestor must error"
        );
        assert_eq!(
            store
                .get_entry("fact-ts-order")?
                .ok_or_else(|| CoreError::EntryNotFound("fact-ts-order".into()))?
                .body,
            "Newer authoritative SQLite body at .11Z",
            "R4-H3: SQLite must remain untouched on equal-timestamp conflict"
        );

        // 2. Round 5 Gate #4 (High 4): Divergent Markdown edits across linked worktrees preserve BOTH versions!
        let md_proj = MarkdownProjection {
            dir: "_agent".to_string(),
            max_brief_tokens: 1_200,
        };
        let e_div = store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Shared Protocol",
            "Original protocol text.",
        ))?;
        let _ = md_proj.export(&store, &wt_a)?;
        let _ = md_proj.export(&store, &wt_b)?;

        // Worktree A edits and syncs -> authoritative SQLite becomes "Version A".
        let a_file = wt_a.join("_agent/entries/shared-protocol.md");
        let b_file = wt_b.join("_agent/entries/shared-protocol.md");
        fs::write(
            &a_file,
            fs::read_to_string(&a_file)?
                .replace("Original protocol text.", "Version A authoritative."),
        )?;
        let sync_a = md_proj.sync(&mut store, &wt_a)?;
        assert_eq!(sync_a.imported.human_edits_imported, 1);
        assert_eq!(
            store
                .get_entry(&e_div.id)?
                .ok_or_else(|| CoreError::EntryNotFound(e_div.id.clone()))?
                .body,
            "Version A authoritative."
        );

        // Worktree B independently edits its older copy to "Version B" -> sync MUST conflict AND preserve BOTH!
        fs::write(
            &b_file,
            fs::read_to_string(&b_file)?
                .replace("Original protocol text.", "Version B independent edit."),
        )?;
        let div_err = md_proj.sync(&mut store, &wt_b).expect_err(
            "R4-H4: divergent worktree B edit must report conflict instead of overwriting A",
        );
        assert!(
            div_err.to_string().contains("projection conflict"),
            "expected projection conflict message, got: {div_err}"
        );
        assert_eq!(
            store
                .get_entry(&e_div.id)?
                .ok_or_else(|| CoreError::EntryNotFound(e_div.id.clone()))?
                .body,
            "Version A authoritative.",
            "R4-H4: SQLite must retain Worktree A's committed version"
        );
        assert!(
            fs::read_to_string(&b_file)?.contains("Version B independent edit."),
            "R4-H4: Worktree B's edited file must remain untouched on disk"
        );
        assert!(
            md_proj.export(&store, &wt_b).is_err(),
            "R4-H4: direct export on conflicted Worktree B must also refuse to overwrite B's file"
        );

        // Also test withdrawal conflict: B marks status: withdrawn while SQLite changed independently -> conflict!
        let b_withdrawn =
            fs::read_to_string(&b_file)?.replace("status: active", "status: withdrawn");
        fs::write(&b_file, b_withdrawn)?;
        assert!(
            md_proj.import_if_changed(&mut store, &wt_b).is_err(),
            "R4-H4: withdrawal against independently modified SQLite entry must conflict"
        );
        assert_eq!(
            store
                .get_entry(&e_div.id)?
                .ok_or_else(|| CoreError::EntryNotFound(e_div.id.clone()))?
                .status,
            EntryStatus::Active
        );

        // 3. R4-M5: Human modification of previously generated `index.md` is NEVER silently overwritten!
        let wt_top = tmp.path().join("wt-top");
        fs::create_dir_all(&wt_top)?;
        let _ = md_proj.export(&store, &wt_top)?;
        let idx_path = wt_top.join("_agent/index.md");
        fs::write(
            &idx_path,
            "# My Custom Handwritten Index\nDo not clobber.\n",
        )?;
        let top_err = md_proj.export(&store, &wt_top).expect_err(
            "R4-M5: human-modified previously generated index.md must refuse overwrite",
        );
        assert!(top_err.to_string().contains("projection conflict"));
        assert!(fs::read_to_string(&idx_path)?.contains("My Custom Handwritten Index"));

        // 4. R4-M4: Deterministic fault injection mid-rename MUST NOT orphan the old filename!
        let wt_fault = tmp.path().join("wt-fault");
        fs::create_dir_all(&wt_fault)?;
        let mut fault_store = KnowledgeStore::open_in_memory()?;
        let fa = fault_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Alpha Initial",
            "Body alpha.",
        ))?;
        let _fb = fault_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Zeta Companion",
            "Body zeta.",
        ))?;
        let _ = md_proj.export(&fault_store, &wt_fault)?;
        assert!(wt_fault.join("_agent/entries/alpha-initial.md").is_file());

        // Rename Alpha -> "Alpha Renamed" (new filename `alpha-renamed.md`), then deterministically fail on `zeta-companion.md`!
        let _ = fault_store.apply_human_projection_edit(
            &fa.id,
            "Alpha Renamed",
            "Body alpha renamed.",
            "Body alpha renamed.",
        )?;
        let injected = md_proj.export_with_hook(&fault_store, &wt_fault, |fname| {
            if fname == "zeta-companion.md" {
                return Err(CoreError::InvalidArgument(
                    "injected publication failure on second entry".into(),
                ));
            }
            Ok(())
        });
        assert!(injected.is_err());
        assert!(wt_fault.join("_agent/entries/alpha-renamed.md").is_file());
        assert!(
            wt_fault.join("_agent/entries/alpha-initial.md").is_file(),
            "old file still on disk after mid-export failure"
        );
        // Retry export cleanly -> `retiring_files` retained ownership of `alpha-initial.md` and prunes it cleanly!
        let retry_rep = md_proj.export(&fault_store, &wt_fault)?;
        assert_eq!(
            retry_rep.files_pruned, 1,
            "R4-M4: retry export must prune retiring renamed file instead of orphaning it"
        );
        assert!(!wt_fault.join("_agent/entries/alpha-initial.md").exists());
        assert!(wt_fault.join("_agent/entries/alpha-renamed.md").is_file());

        // 5. R4-L2: Corrupt manifest error MUST be reported BEFORE destination symlink rejection on import!
        #[cfg(unix)]
        {
            let wt_l2 = tmp.path().join("wt-l2");
            let outside = tmp.path().join("outside-dir");
            fs::create_dir_all(&wt_l2)?;
            fs::create_dir_all(&outside)?;
            let canon_l2 = fs::canonicalize(&wt_l2)?;
            let manifest_key = md_manifest_meta_key(&canon_l2.join("_agent"));
            fault_store.set_meta(&manifest_key, "{not valid json")?;
            std::os::unix::fs::symlink(&outside, wt_l2.join("_agent"))?;
            let l2_err = md_proj
                .import_if_changed(&mut fault_store, &wt_l2)
                .expect_err("R4-L2: corrupt manifest must fail");
            assert!(
                l2_err
                    .to_string()
                    .contains("corrupt SQLite markdown projection manifest"),
                "R4-L2: manifest validation must precede destination symlink inspection, got: {l2_err}"
            );
        }

        // 6. R5-H3 (Counterexample #3): Skipping a stale JSONL record on an unseen destination
        //    MUST NOT manufacture a common ancestor that lets a subsequent equal-version record overwrite SQLite!
        let same_dest_jsonl = tmp.path().join("same-dest-r5-h3.jsonl");
        let mut stale_v1_entry = newer_entry.clone();
        stale_v1_entry.body = "Stale v1 body B".to_string();
        stale_v1_entry.updated_at = "2026-12-28T11:00:00Z".to_string();
        let mut stale_v1_task = newer_task.clone();
        stale_v1_task.spec = "Stale v1 task B".to_string();
        stale_v1_task.updated_at = "2026-12-28T11:00:00Z".to_string();
        fs::write(
            &same_dest_jsonl,
            format!(
                "{}\n{}\n",
                serde_json::to_string(&JsonlRecord::Entry(stale_v1_entry))?,
                serde_json::to_string(&JsonlRecord::Task(stale_v1_task))?,
            ),
        )?;
        // First import skips stale v1 cleanly AND must NOT record SQLite's v2 as an ancestor!
        let _ = sync_from_jsonl_if_changed(&store, &same_dest_jsonl)?;
        let mut div_v2_entry = newer_entry.clone();
        div_v2_entry.body = "Divergent equal-v2 body C".to_string();
        fs::write(
            &same_dest_jsonl,
            format!(
                "{}\n",
                serde_json::to_string(&JsonlRecord::Entry(div_v2_entry))?
            ),
        )?;
        assert!(
            sync_from_jsonl_if_changed(&store, &same_dest_jsonl).is_err(),
            "R5-H3: skipping stale v1 must NOT manufacture a common ancestor for subsequent divergent equal-v2 entry"
        );
        assert_eq!(
            store
                .get_entry("fact-ts-order")?
                .ok_or_else(|| CoreError::EntryNotFound("fact-ts-order".into()))?
                .body,
            "Newer authoritative SQLite body at .11Z"
        );
        let mut div_v2_task = newer_task.clone();
        div_v2_task.spec = "Divergent equal-v2 task C".to_string();
        fs::write(
            &same_dest_jsonl,
            format!(
                "{}\n",
                serde_json::to_string(&JsonlRecord::Task(div_v2_task))?
            ),
        )?;
        assert!(
            sync_from_jsonl_if_changed(&store, &same_dest_jsonl).is_err(),
            "R5-H3: skipping stale v1 task must NOT manufacture a common ancestor for divergent equal-v2 task"
        );

        // 7. R5-H4 (Counterexample #4): Future-clock-skew entry/task mutations strictly advance
        //    `updated_at` past the persisted future timestamp so older peers cannot reverse them!
        let future_ts = "2099-06-15T12:00:00.999999999Z";
        let future_entry = Entry {
            id: "dec-future-skew".to_string(),
            scope: ScopeRef::project("p1"),
            kind: EntryKind::Decision,
            status: EntryStatus::Active,
            authority: Authority::AgentObserved,
            title: "Future Decision".to_string(),
            body: "Pending future decision body.".to_string(),
            source_quote: None,
            rule_effect: crate::types::RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: Vec::new(),
            anchors: Vec::new(),
            links: Vec::new(),
            supersedes_id: None,
            open_decision: true,
            created_at: future_ts.to_string(),
            updated_at: future_ts.to_string(),
        };
        store.put_entry(&future_entry)?;
        let answered_future = store.answer_decision(
            "dec-future-skew",
            "",
            "Human approved future decision",
            Some(Authority::HumanDecided),
        )?;
        assert!(
            answered_future.updated_at.parse::<jiff::Timestamp>().ok()
                > future_ts.parse::<jiff::Timestamp>().ok(),
            "R5-H4: answer_decision must advance updated_at strictly past future-skewed timestamp: {}",
            answered_future.updated_at
        );
        let withdrawn_future = store.withdraw_entry("dec-future-skew")?;
        assert!(
            withdrawn_future.updated_at.parse::<jiff::Timestamp>().ok()
                > answered_future.updated_at.parse::<jiff::Timestamp>().ok(),
            "R5-H4: withdraw_entry must strictly advance updated_at past prior future timestamp"
        );
        // Re-importing the original 2099 JSONL copy MUST NOT reverse the withdrawal!
        let future_jsonl = tmp.path().join("future-skew-old.jsonl");
        fs::write(
            &future_jsonl,
            format!(
                "{}\n",
                serde_json::to_string(&JsonlRecord::Entry(future_entry))?
            ),
        )?;
        let _ = sync_from_jsonl_if_changed(&store, &future_jsonl)?;
        assert_eq!(
            store
                .get_entry("dec-future-skew")?
                .ok_or_else(|| CoreError::EntryNotFound("dec-future-skew".into()))?
                .status,
            EntryStatus::Withdrawn,
            "R5-H4: original 2099 copy must not revert future-safe withdrawal"
        );

        let mut future_task = newer_task;
        future_task.id = "task-future-skew".to_string();
        future_task.updated_at = future_ts.to_string();
        store
            .put_task(&future_task)
            .map_err(|e| CoreError::InvalidArgument(e.to_string()))?;
        let transitioned_future = store
            .transition_task(
                "task-future-skew",
                crate::types::TaskStatus::InProgress,
                crate::tasks::TransitionOptions::default(),
            )
            .map_err(|e| CoreError::InvalidArgument(e.to_string()))?;
        assert!(
            transitioned_future
                .updated_at
                .parse::<jiff::Timestamp>()
                .ok()
                > future_ts.parse::<jiff::Timestamp>().ok(),
            "R5-H4: transition_task must strictly advance updated_at past future-skewed timestamp"
        );

        // 8. R5-H5 (Counterexample #5): Answering a decision in SQLite while preserving its body
        //    MUST trigger a 3-way conflict if an older Markdown copy tries to withdraw or edit it!
        let wt_meta = tmp.path().join("wt-meta-r5-h5");
        fs::create_dir_all(&wt_meta)?;
        let mut meta_store = KnowledgeStore::open_in_memory()?;
        let dec_meta = meta_store.open_decision(crate::store::OpenDecisionInput {
            id: Some("dec-meta-only".to_string()),
            scope: ScopeRef::project("p1"),
            title: "DB Engine Choice".to_string(),
            body: "Choose between SQLite and Postgres.".to_string(),
            authority: Authority::AgentObserved,
            source_quote: None,
            tags: Vec::new(),
            anchors: Vec::new(),
            links: Vec::new(),
        })?;
        let _ = md_proj.export(&meta_store, &wt_meta)?;
        let dec_md_path = wt_meta.join("_agent/entries/db-engine-choice.md");
        let original_md = fs::read_to_string(&dec_md_path)?;

        // Answer decision with EMPTY resolution_body -> keeps exact same title & body while
        // mutating open_decision=false, authority=HumanDecided, source_quote, updated_at!
        let answered_meta = meta_store.answer_decision(
            &dec_meta.id,
            "",
            "Mike decided SQLite",
            Some(Authority::HumanDecided),
        )?;
        assert_eq!(answered_meta.body, dec_meta.body);
        assert!(!answered_meta.open_decision);
        assert_eq!(answered_meta.authority, Authority::HumanDecided);

        // Older Markdown copy attempts withdrawal -> MUST conflict & preserve answered decision!
        fs::write(
            &dec_md_path,
            original_md.replace("status: active", "status: withdrawn"),
        )?;
        assert!(
            md_proj
                .import_if_changed(&mut meta_store, &wt_meta)
                .is_err(),
            "R5-H5: older Markdown withdrawal must conflict with metadata-only decision answer in SQLite"
        );
        let live_after_w = meta_store
            .get_entry(&dec_meta.id)?
            .ok_or_else(|| CoreError::EntryNotFound(dec_meta.id.clone()))?;
        assert_eq!(live_after_w.status, EntryStatus::Active);
        assert_eq!(live_after_w.authority, Authority::HumanDecided);

        // Older Markdown copy attempts prose edit -> MUST conflict & preserve HumanDecided authority/quote!
        fs::write(
            &dec_md_path,
            original_md.replace(
                "Choose between SQLite and Postgres.",
                "Stale Markdown edit overriding answered decision.",
            ),
        )?;
        assert!(
            md_proj
                .import_if_changed(&mut meta_store, &wt_meta)
                .is_err(),
            "R5-H5: older Markdown prose edit must conflict with metadata-only decision answer in SQLite"
        );
        let live_after_e = meta_store
            .get_entry(&dec_meta.id)?
            .ok_or_else(|| CoreError::EntryNotFound(dec_meta.id.clone()))?;
        assert_eq!(live_after_e.authority, Authority::HumanDecided);
        assert_eq!(
            live_after_e.source_quote.as_deref(),
            Some("Mike decided SQLite")
        );

        // 9. R5-H7 (Counterexample #7): Human modifies `index.md` OR managed entry DURING export
        //    (after pre-flight passed!) -> `publish_guarded_file` aborts & preserves human edit!
        let wt_race = tmp.path().join("wt-race-r5-h7");
        fs::create_dir_all(&wt_race)?;
        let _ = md_proj.export(&meta_store, &wt_race)?;
        let race_index = wt_race.join("_agent/index.md");
        let race_entry = wt_race.join("_agent/entries/db-engine-choice.md");

        // Case 7a: Human edits `index.md` right before `index.md` is published (after entries written).
        let race_idx_clone = race_index.clone();
        let idx_race_err = md_proj
            .export_with_hook(&meta_store, &wt_race, move |fname| {
                if fname == "index.md" {
                    fs::write(&race_idx_clone, "# Human Mid-Export Index Edit\n")?;
                }
                Ok(())
            })
            .expect_err("R5-H7: mid-export edit to index.md must abort with projection conflict");
        assert!(idx_race_err.to_string().contains("projection conflict"));
        assert_eq!(
            fs::read_to_string(&race_index)?,
            "# Human Mid-Export Index Edit\n",
            "R5-H7: mid-export edit to index.md must survive untouched"
        );

        // Restore index.md cleanly, then test Case 7b: Human edits managed entry file mid-export!
        let wt_race2 = tmp.path().join("wt-race2-r5-h7");
        fs::create_dir_all(&wt_race2)?;
        let _ = md_proj.export(&meta_store, &wt_race2)?;
        let race_entry2 = wt_race2.join("_agent/entries/db-engine-choice.md");
        let race_entry2_clone = race_entry2.clone();
        let _ = meta_store.apply_human_projection_edit(
            &dec_meta.id,
            "DB Engine Choice",
            "SQLite updated body.",
            "SQLite updated body.",
        )?;
        let ent_race_err = md_proj
            .export_with_hook(&meta_store, &wt_race2, move |fname| {
                if fname == "db-engine-choice.md" {
                    fs::write(&race_entry2_clone, "# Human Mid-Export Entry Edit\n")?;
                }
                Ok(())
            })
            .expect_err(
                "R5-H7: mid-export edit to managed entry must abort with projection conflict",
            );
        assert!(ent_race_err.to_string().contains("projection conflict"));
        assert_eq!(
            fs::read_to_string(&race_entry2)?,
            "# Human Mid-Export Entry Edit\n",
            "R5-H7: mid-export edit to managed entry must survive untouched"
        );
        let _ = race_entry;

        // 10. R5-M9 (Counterexample #9): Reclaiming a retiring filename that fails mid-publication
        //     MUST retain ownership of the surviving old bytes instead of orphaning it!
        let wt_reclaim = tmp.path().join("wt-reclaim-r5-m9");
        fs::create_dir_all(&wt_reclaim)?;
        let reclaim_store = KnowledgeStore::open_in_memory()?;
        let r_a = reclaim_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Alpha Reclaim",
            "Body v1.",
        ))?;
        let _r_z = reclaim_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Zeta Companion",
            "Zeta body.",
        ))?;
        let _ = md_proj.export(&reclaim_store, &wt_reclaim)?;
        // Rename Alpha Reclaim -> Beta Temp and fail on Zeta so `alpha-reclaim.md` sits in `retiring_files`!
        let _ = reclaim_store.apply_human_projection_edit(
            &r_a.id,
            "Beta Temp",
            "Body v2.",
            "Body v2.",
        )?;
        assert!(
            md_proj
                .export_with_hook(&reclaim_store, &wt_reclaim, |fname| {
                    if fname == "zeta-companion.md" {
                        return Err(CoreError::InvalidArgument("fail before prune".into()));
                    }
                    Ok(())
                })
                .is_err()
        );
        assert!(wt_reclaim.join("_agent/entries/alpha-reclaim.md").is_file());
        assert!(wt_reclaim.join("_agent/entries/beta-temp.md").is_file());

        // Now rename title BACK to `Alpha Reclaim` (reclaiming the retiring filename) and fail
        // publication on `alpha-reclaim.md`!
        let _ = reclaim_store.apply_human_projection_edit(
            &r_a.id,
            "Alpha Reclaim",
            "Body v3 reclaimed.",
            "Body v3 reclaimed.",
        )?;
        assert!(
            md_proj
                .export_with_hook(&reclaim_store, &wt_reclaim, |fname| {
                    if fname == "alpha-reclaim.md" {
                        return Err(CoreError::InvalidArgument("fail during reclaim".into()));
                    }
                    Ok(())
                })
                .is_err()
        );
        // Retry export cleanly -> MUST reuse `alpha-reclaim.md` (ZERO suffixed duplicate) AND prune `beta-temp.md`!
        let reclaim_rep = md_proj.export(&reclaim_store, &wt_reclaim)?;
        assert_eq!(reclaim_rep.files_pruned, 1);
        assert!(wt_reclaim.join("_agent/entries/alpha-reclaim.md").is_file());
        assert!(!wt_reclaim.join("_agent/entries/beta-temp.md").exists());
        let remaining_md: Vec<String> = fs::read_dir(wt_reclaim.join("_agent/entries"))?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert_eq!(
            remaining_md.len(),
            2,
            "R5-M9: no orphaned or suffixed duplicate file may remain after reclaim recovery: {remaining_md:?}"
        );

        // 11. R6-H2 + R6-H3: `next_timestamp_after` near `jiff::Timestamp::MAX` never regresses
        //     or poisons process-global clock; explicit-ID upserts & task rechecks against
        //     future-skewed upstream `Uses` entries advance monotonically!
        let near_max = "9999-12-30T22:00:00Z";
        let stepped = crate::next_timestamp_after([near_max]);
        assert_eq!(
            crate::compare_timestamps_rfc3339(&stepped, near_max),
            Some(std::cmp::Ordering::Greater),
            "R6-H2: next_timestamp_after must advance past 9999-12-30T22:00:00Z without regressing: got {stepped}"
        );
        let at_max = jiff::Timestamp::MAX.to_string();
        let sat = crate::next_timestamp_after([at_max.as_str()]);
        assert_eq!(
            sat, at_max,
            "R6-H2: Timestamp::MAX must saturate cleanly, never regressing 7,973 years"
        );
        let normal_1 = crate::next_timestamp_rfc3339();
        let normal_2 = crate::next_timestamp_rfc3339();
        assert_eq!(
            crate::compare_timestamps_rfc3339(&normal_2, &normal_1),
            Some(std::cmp::Ordering::Greater),
            "R6-H2: process-global wall clock must remain strictly monotonic and unpoisoned after Timestamp::MAX"
        );
        assert!(
            !normal_1.starts_with("9999-"),
            "R6-H2: future-skewed record must not poison unrelated wall-clock timestamps: {normal_1}"
        );

        let skew_store = KnowledgeStore::open_in_memory()?;
        let mut ne1 = NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Skewed entry",
            "Original skewed body",
        );
        ne1.id = Some("ent-skew-r6".to_string());
        let mut future_e = skew_store.record_entry(ne1)?;
        future_e.updated_at = "2099-01-01T00:00:00Z".to_string();
        skew_store.put_entry(&future_e)?;
        let mut ne2 = NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Skewed entry updated",
            "Updated body",
        );
        ne2.id = Some("ent-skew-r6".to_string());
        let upserted_e = skew_store.record_entry(ne2)?;
        assert_eq!(
            crate::compare_timestamps_rfc3339(&upserted_e.updated_at, "2099-01-01T00:00:00Z"),
            Some(std::cmp::Ordering::Greater),
            "R6-H3: explicit-ID record_entry must not regress updated_at on future-skewed row"
        );

        // Task depending on future-skewed withdrawn upstream entry MUST clear staleness on recheck!
        let _ = skew_store.withdraw_entry(&upserted_e.id)?;
        let mut nt1 = crate::NewTask::new(
            ScopeRef::project("p1"),
            "Task on skewed dep",
            "spec",
            "done_when",
        );
        nt1.id = Some("task-skew-r6".to_string());
        nt1.links = vec![crate::Link {
            relation: crate::LinkRelation::Uses,
            target_kind: crate::TargetKind::Entry,
            target_ref: upserted_e.id.clone(),
        }];
        let mut task_skew = skew_store.create_task(nt1)?;
        task_skew.updated_at = "2098-06-01T00:00:00Z".to_string();
        skew_store.put_task(&task_skew)?;
        let mut nt2 = crate::NewTask::new(
            ScopeRef::project("p1"),
            "Task on skewed dep v2",
            "spec",
            "done_when",
        );
        nt2.id = Some("task-skew-r6".to_string());
        nt2.links = vec![crate::Link {
            relation: crate::LinkRelation::Uses,
            target_kind: crate::TargetKind::Entry,
            target_ref: upserted_e.id.clone(),
        }];
        let upserted_t = skew_store.create_task(nt2)?;
        assert_eq!(
            crate::compare_timestamps_rfc3339(&upserted_t.updated_at, "2098-06-01T00:00:00Z"),
            Some(std::cmp::Ordering::Greater),
            "R6-H3: explicit-ID create_task must not regress updated_at"
        );
        let stale_ids = skew_store.materialize_stale_tasks()?;
        assert!(stale_ids.contains(&upserted_t.id));
        let rechecked =
            skew_store.record_task_recheck(&upserted_t.id, "verified against 2099 dep")?;
        assert_eq!(rechecked.status, crate::TaskStatus::Open);
        assert!(
            skew_store.materialize_stale_tasks()?.is_empty(),
            "R6-H3: record_task_recheck against future-skewed Uses entry must permanently clear staleness"
        );

        // 12. R6-H4 + R6-M6 + R6-M7:
        //     (a) Failed rename restores prior file into `files` so editing it + import + export never deadlocks;
        //     (b) Legacy manifest with empty `sqlite_state_sha256` does not lock out human edits;
        //     (c) Deleted owned file uses no-clobber `hard_link` and leaks zero `.tmp` files.
        let wt_r6_md = tmp.path().join("wt-r6-md");
        fs::create_dir_all(&wt_r6_md)?;
        let mut r6_store = KnowledgeStore::open_in_memory()?;
        let e_dl = r6_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Alpha Deadlock",
            "Original body.",
        ))?;
        let _ = md_proj.export(&r6_store, &wt_r6_md)?;
        // Rename Alpha Deadlock -> Beta Deadlock, but fail publication on beta-deadlock.md!
        let _ = r6_store.apply_human_projection_edit(
            &e_dl.id,
            "Beta Deadlock",
            "Renamed body.",
            "Renamed body.",
        )?;
        assert!(
            md_proj
                .export_with_hook(&r6_store, &wt_r6_md, |fname| {
                    if fname == "beta-deadlock.md" {
                        return Err(CoreError::InvalidArgument("fail beta publish".into()));
                    }
                    Ok(())
                })
                .is_err()
        );
        // Re-apply identical converged text onto alpha-deadlock.md -> import_if_changed MUST NOT deadlock!
        let alpha_path = wt_r6_md.join("_agent/entries/alpha-deadlock.md");
        let alpha_raw = fs::read_to_string(&alpha_path)?;
        let alpha_converged = alpha_raw
            .replace("# Alpha Deadlock", "# Beta Deadlock")
            .replace("Original body.", "Renamed body.");
        fs::write(&alpha_path, alpha_converged)?;
        let _ = md_proj.import_if_changed(&mut r6_store, &wt_r6_md)?;
        let exp_after = md_proj.export(&r6_store, &wt_r6_md)?;
        assert_eq!(exp_after.files_pruned, 1);
        assert!(wt_r6_md.join("_agent/entries/beta-deadlock.md").is_file());
        assert!(!alpha_path.exists());

        // Legacy manifest (empty `sqlite_state_sha256`) MUST allow clean human edits without lockout!
        let canon_r6_md = fs::canonicalize(&wt_r6_md)?;
        let r6_mkey = md_manifest_meta_key(&canon_r6_md.join("_agent"));
        let mut legacy_m = load_and_validate_markdown_manifest(&r6_store, &r6_mkey)?;
        for rec in legacy_m.files.values_mut() {
            rec.sqlite_state_sha256.clear();
        }
        save_markdown_manifest(&r6_store, &r6_mkey, &legacy_m)?;
        let beta_path = wt_r6_md.join("_agent/entries/beta-deadlock.md");
        let beta_raw = fs::read_to_string(&beta_path)?;
        fs::write(
            &beta_path,
            beta_raw.replace("Renamed body.", "Legacy human edit."),
        )?;
        let leg_imp = md_proj.import_if_changed(&mut r6_store, &wt_r6_md)?;
        assert_eq!(
            leg_imp.human_edits_imported, 1,
            "R6-M7: legacy empty sqlite_state_sha256 manifest must not lock out human edits"
        );
        let leg_m_after = load_and_validate_markdown_manifest(&r6_store, &r6_mkey)?;
        assert!(
            leg_m_after
                .files
                .values()
                .all(|m| !m.sqlite_state_sha256.is_empty()),
            "R6-M7: manifest must populate sqlite_state_sha256 after import"
        );

        // Deleted owned file recreated concurrently during publish MUST NOT be clobbered and must leak 0 temp files!
        let _ = md_proj.export(&r6_store, &wt_r6_md)?;
        let competing = "# Competing Human File\n";
        let _ = r6_store.apply_human_projection_edit(
            &e_dl.id,
            "Beta Deadlock",
            "SQLite update after delete.",
            "SQLite update after delete.",
        )?;
        let clobber_err = md_proj
            .export_with_hook(&r6_store, &wt_r6_md, |fname| {
                if fname == "beta-deadlock.md" {
                    // Delete previously owned file and replace with a competing file!
                    fs::remove_file(&beta_path)?;
                    fs::write(&beta_path, competing)?;
                }
                Ok(())
            })
            .expect_err("R6-M6: deleted-then-recreated file must not be clobbered");
        assert!(clobber_err.to_string().contains("projection conflict"));
        assert_eq!(fs::read_to_string(&beta_path)?, competing);
        let leftover_tmps: Vec<String> = fs::read_dir(wt_r6_md.join("_agent/entries"))?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| {
                Path::new(n)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
            })
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "R6-M6: zero .tmp files may leak after publish error: {leftover_tmps:?}"
        );

        // 13. R6-H4 + R6-H5:
        //     (a) Deterministic interleaving RIGHT after the final pre-swap SHA check (before swap):
        //         atomic RENAME_SWAP/RENAME_EXCHANGE catches the concurrent human edit and rolls it
        //         back byte-for-byte with ZERO lost update!
        //     (b) Pre-creating the exact next temp filename with sentinel bytes NEVER truncates or
        //         deletes that sentinel file (`create_new(true)` exclusive ownership).
        let swap_dir = tmp.path().join("r6-h4-h5");
        fs::create_dir_all(&swap_dir)?;
        let swap_target = swap_dir.join("doc.md");
        let orig_bytes = b"# Original v1\n";
        let orig_sha = sha256_hex(orig_bytes);
        fs::write(&swap_target, orig_bytes)?;

        // Pre-create the exact next predicted temp filename with unrelated sentinel bytes (R6-H5).
        let next_nonce = TMP_FILE_NONCE.load(Ordering::Relaxed);
        let sentinel_tmp = swap_dir.join(format!(
            ".doc.md.fc-upd.{}.{next_nonce}.tmp",
            std::process::id()
        ));
        fs::write(&sentinel_tmp, b"UNRELATED_SENTINEL_BYTES")?;

        let late_human_edit = b"# Late Human Edit Right Before Swap\n";
        let swap_err = publish_guarded_file_with_hook(
            &swap_target,
            Some(&orig_sha),
            b"# Exported v2\n",
            "doc.md",
            || {
                // Inject human replacement in the final nanosecond AFTER the pre-swap SHA check!
                let alt = swap_dir.join(".human-edit.tmp");
                fs::write(&alt, late_human_edit)?;
                fs::rename(&alt, &swap_target)?;
                Ok(())
            },
        )
        .expect_err("R6-H4: final-window human replacement must abort with projection conflict");
        assert!(swap_err.to_string().contains("projection conflict"));
        assert_eq!(
            fs::read(&swap_target)?,
            late_human_edit,
            "R6-H4: atomic exchange rollback must restore the late human edit byte-for-byte"
        );
        assert_eq!(
            fs::read(&sentinel_tmp)?,
            b"UNRELATED_SENTINEL_BYTES",
            "R6-H5: pre-existing temp-named file must never be truncated or deleted"
        );

        // 14. R6-H6 + R6-M3:
        //     (a) Two-premise future-clock test: Premise A (2099) + Premise B (2026); withdraw A,
        //         recheck task, then withdraw B -> task MUST become stale!
        //     (b) Withdrawn premise at `jiff::Timestamp::MAX`: recheck MUST clear staleness permanently!
        let prem_store = KnowledgeStore::open_in_memory()?;
        let mut prem_a = prem_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Premise A future",
            "Future premise body",
        ))?;
        prem_a.updated_at = "2099-01-01T00:00:00Z".to_string();
        prem_a.status = EntryStatus::Withdrawn;
        prem_store.put_entry(&prem_a)?;
        let prem_b = prem_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Premise B normal",
            "Normal premise body",
        ))?;
        let mut two_prem_task_in =
            crate::NewTask::new(ScopeRef::project("p1"), "Two-premise task", "spec", "done");
        two_prem_task_in.links = vec![
            crate::Link {
                relation: crate::LinkRelation::Uses,
                target_kind: crate::TargetKind::Entry,
                target_ref: prem_a.id.clone(),
            },
            crate::Link {
                relation: crate::LinkRelation::Uses,
                target_kind: crate::TargetKind::Entry,
                target_ref: prem_b.id.clone(),
            },
        ];
        let two_prem_task = prem_store.create_task(two_prem_task_in)?;
        assert!(
            prem_store
                .materialize_stale_tasks()?
                .contains(&two_prem_task.id)
        );
        let _ =
            prem_store.record_task_recheck(&two_prem_task.id, "reviewed 2099 withdrawal of A")?;
        assert!(prem_store.materialize_stale_tasks()?.is_empty());

        // Now withdraw normal-clock Premise B -> MUST invalidate task despite 2099 Premise A!
        let _ = prem_store.withdraw_entry(&prem_b.id)?;
        let stale_after_b = prem_store.materialize_stale_tasks()?;
        assert!(
            stale_after_b.contains(&two_prem_task.id),
            "R6-H6: withdrawing normal-clock Premise B after rechecking 2099 Premise A must mark task stale"
        );

        // M3: Premise at `jiff::Timestamp::MAX` clears staleness permanently upon recheck!
        let mut max_prem = prem_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Premise MAX",
            "At Timestamp::MAX",
        ))?;
        max_prem.updated_at = jiff::Timestamp::MAX.to_string();
        max_prem.status = EntryStatus::Withdrawn;
        prem_store.put_entry(&max_prem)?;
        let mut max_task_in = crate::NewTask::new(
            ScopeRef::project("p1"),
            "Task on MAX premise",
            "spec",
            "done",
        );
        max_task_in.links = vec![crate::Link {
            relation: crate::LinkRelation::Uses,
            target_kind: crate::TargetKind::Entry,
            target_ref: max_prem.id.clone(),
        }];
        let max_task = prem_store.create_task(max_task_in)?;
        assert!(prem_store.materialize_stale_tasks()?.contains(&max_task.id));
        let _ = prem_store.record_task_recheck(&max_task.id, "verified MAX premise")?;
        assert!(
            prem_store.materialize_stale_tasks()?.is_empty(),
            "R6-M3: rechecking a withdrawn premise at Timestamp::MAX must keep staleness cleared"
        );

        // 15. R7-H4: Fresh-store JSONL round-trip MUST preserve `rechecked_premises` for BOTH:
        //     - `max_task` (withdrawn premise at `Timestamp::MAX` stays Open, NOT stale!), AND
        //     - a rechecked two-premise task (2099 A + 2026 B -> withdrawing B in fresh store marks Stale!).
        let _ = prem_store.record_task_recheck(&two_prem_task.id, "re-reviewed A+B")?;
        let mut prem_b2 = prem_store.record_entry(NewEntry::new(
            ScopeRef::project("p1"),
            EntryKind::Fact,
            Authority::AgentObserved,
            "Premise B2 fresh",
            "Active normal premise for roundtrip",
        ))?;
        prem_b2.updated_at = "2026-12-28T10:00:00Z".to_string();
        prem_store.put_entry(&prem_b2)?;
        let mut rt_two_in = crate::NewTask::new(
            ScopeRef::project("p1"),
            "Roundtrip two-premise task",
            "spec",
            "done",
        );
        rt_two_in.links = vec![
            crate::Link {
                relation: crate::LinkRelation::Uses,
                target_kind: crate::TargetKind::Entry,
                target_ref: prem_a.id.clone(),
            },
            crate::Link {
                relation: crate::LinkRelation::Uses,
                target_kind: crate::TargetKind::Entry,
                target_ref: prem_b2.id.clone(),
            },
        ];
        let rt_two_task = prem_store.create_task(rt_two_in)?;
        assert!(
            prem_store
                .materialize_stale_tasks()?
                .contains(&rt_two_task.id)
        );
        let _ = prem_store.record_task_recheck(&rt_two_task.id, "reviewed A(2099) + B2(active)")?;

        let roundtrip_jsonl = tmp.path().join("r7-h4-roundtrip.jsonl");
        let _ = export_jsonl(&prem_store, &roundtrip_jsonl)?;
        let fresh_store = KnowledgeStore::open_in_memory()?;
        let _ = sync_from_jsonl_if_changed(&fresh_store, &roundtrip_jsonl)?;
        assert!(
            fresh_store.materialize_stale_tasks()?.is_empty(),
            "R7-H4: fresh store after JSONL import must keep Timestamp::MAX rechecked task clear!"
        );
        let _ = fresh_store.withdraw_entry(&prem_b2.id)?;
        let fresh_stale = fresh_store.materialize_stale_tasks()?;
        assert!(
            fresh_stale.contains(&rt_two_task.id),
            "R7-H4: fresh store after JSONL import must still detect subsequent withdrawal of normal-clock B2 despite 2099 Premise A!"
        );

        // 16. R7-H2 + R7-H3:
        //     (a) Unsupported atomic exchange fails CLOSED (never overwrites human edit via rename).
        //     (b) Second concurrent human edit H2 arriving before rollback is NEVER deleted even
        //         when the first predicted conflict filename is blocked by a pre-existing directory!
        let unsup_dir = tmp.path().join("r7-h2-h3");
        fs::create_dir_all(&unsup_dir)?;
        let unsup_target = unsup_dir.join("note.md");
        fs::write(&unsup_target, orig_bytes)?;
        let unsup_err = publish_guarded_file_with_hooks(
            &unsup_target,
            Some(&orig_sha),
            b"# Exported v2\n",
            "note.md",
            || {
                fs::write(&unsup_target, late_human_edit)?;
                Ok(())
            },
            |_a, _b| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "simulated EOPNOTSUPP",
                ))
            },
        )
        .expect_err("R7-H2: unsupported exchange must fail closed instead of unguarded rename");
        assert!(unsup_err.to_string().contains("unsupported"));
        assert_eq!(
            fs::read(&unsup_target)?,
            late_human_edit,
            "R7-H2: unsupported exchange must leave concurrent human edit untouched"
        );

        // H3: H1 lands before exchange; H2 lands before rollback; pre-create directory at first
        // conflict slot -> H1 restored at `target` AND H2 preserved intact at reported recovery path!
        let h3_target = unsup_dir.join("double-race.md");
        fs::write(&h3_target, orig_bytes)?;
        let h1_bytes = b"# Human Edit H1\n";
        let h2_bytes = b"# Human Edit H2 During Rollback\n";
        let mut exchange_call = 0usize;
        // Pre-block the first few conflict slots with directories so exclusive preservation must
        // either advance to a free slot or keep the disarmed displaced file intact.
        let pid = std::process::id();
        let base_nonce = TMP_FILE_NONCE.load(Ordering::Relaxed);
        for offset in 0..4 {
            let blocker = unsup_dir.join(format!(
                "double-race.md.fc-conflict.{pid}.{}",
                base_nonce + offset
            ));
            fs::create_dir_all(&blocker)?;
        }
        let h3_err = publish_guarded_file_with_hooks(
            &h3_target,
            Some(&orig_sha),
            b"# Exported v2\n",
            "double-race.md",
            || {
                let s1 = unsup_dir.join(".h1.tmp");
                fs::write(&s1, h1_bytes)?;
                fs::rename(&s1, &h3_target)?;
                Ok(())
            },
            |a, b| {
                exchange_call += 1;
                if exchange_call == 2 {
                    // Inject H2 onto `h3_target` right before rollback exchange!
                    let s2 = unsup_dir.join(".h2.tmp");
                    fs::write(&s2, h2_bytes)?;
                    fs::rename(&s2, b)?;
                }
                atomic_exchange_paths(a, b)
            },
        )
        .expect_err("R7-H3: double-race conflict must error and report preserved path");
        let h3_msg = h3_err.to_string();
        assert_eq!(
            fs::read(&h3_target)?,
            h1_bytes,
            "R7-H3: rollback must restore H1 at target path"
        );
        // Extract reported preserved path between last single quotes and verify H2 survived intact!
        let preserved_path_str = h3_msg
            .rsplit_once("preserved second edit at '")
            .and_then(|(_, rest)| rest.strip_suffix('\''))
            .ok_or_else(|| {
                CoreError::InvalidArgument(format!("missing recovery path in: {h3_msg}"))
            })?;
        assert_eq!(
            fs::read(preserved_path_str)?,
            h2_bytes,
            "R7-H3: second concurrent edit H2 must survive byte-for-byte at reported recovery path"
        );

        Ok(())
    }

    #[test]
    fn user_store_jsonl_bidirectional_merge_withdraw_conflict_and_scope_guards() -> CoreResult<()> {
        let tmp = tempfile::tempdir()?;
        let shared_jsonl = tmp.path().join("fireclick-user.jsonl");

        let host_a = KnowledgeStore::open(&tmp.path().join("host-a-user.db"))?;
        let host_b = KnowledgeStore::open(&tmp.path().join("host-b-user.db"))?;

        // Seed Host A with one user rule and one accidental project entry (must NOT be exported).
        let rule_a = host_a.record_entry(crate::store::NewEntry {
            id: Some("rule-user-a".into()),
            scope: crate::types::ScopeRef::user(),
            kind: crate::types::EntryKind::Rule,
            authority: crate::types::Authority::HumanStated,
            title: "Always run tests before push".into(),
            body: "Run workspace checks before pushing to remote.".into(),
            source_quote: Some("Always run tests before push".into()),
            rule_effect: crate::types::RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: true,
            tags: vec!["workflow".into()],
            anchors: vec![],
            links: vec![],
            open_decision: false,
        })?;
        let _ignored_project = host_a.record_entry(crate::store::NewEntry {
            id: Some("fact-project-leak".into()),
            scope: crate::types::ScopeRef::project("some-repo"),
            kind: crate::types::EntryKind::Fact,
            authority: crate::types::Authority::AgentObserved,
            title: "Repo-only fact".into(),
            body: "Must never export into user JSONL.".into(),
            source_quote: None,
            rule_effect: crate::types::RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: vec![],
            anchors: vec![],
            links: vec![],
            open_decision: false,
        })?;

        // 1. Host A exports -> file created with only `rule-user-a`.
        let rep_a1 = merge_and_export_user_jsonl(&host_a, &shared_jsonl)?;
        assert!(rep_a1.file_changed);
        assert_eq!(rep_a1.exported.entries_written, 1);
        assert_eq!(rep_a1.exported.tasks_written, 0);
        let raw_a1 = fs::read_to_string(&shared_jsonl)?;
        assert!(raw_a1.contains("rule-user-a"));
        assert!(!raw_a1.contains("fact-project-leak"));

        // 2. Immediate re-sync on Host A is a zero-churn no-op (`file_changed == false`).
        let rep_a2 = merge_and_export_user_jsonl(&host_a, &shared_jsonl)?;
        assert!(!rep_a2.file_changed);
        assert!(!rep_a2.imported.changed);

        // 3. Host B records a disjoint user decision, then syncs with shared JSONL -> both converge.
        let _dec_b = host_b.record_entry(crate::store::NewEntry {
            id: Some("decision-user-b".into()),
            scope: crate::types::ScopeRef::user(),
            kind: crate::types::EntryKind::Decision,
            authority: crate::types::Authority::HumanDecided,
            title: "Use metric units".into(),
            body: "Default to SI metric units in engineering contexts.".into(),
            source_quote: Some("Use metric units".into()),
            rule_effect: crate::types::RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: true,
            tags: vec!["prefs".into()],
            anchors: vec![],
            links: vec![],
            open_decision: false,
        })?;
        let rep_b1 = merge_and_export_user_jsonl(&host_b, &shared_jsonl)?;
        assert!(rep_b1.imported.changed);
        assert_eq!(rep_b1.imported.entries_upserted, 1);
        assert!(rep_b1.file_changed);
        assert_eq!(rep_b1.exported.entries_written, 2);
        assert!(host_b.get_entry(&rule_a.id)?.is_some());

        // 4. Host A pulls merged JSONL -> receives `decision-user-b` without rewriting identical bytes.
        let rep_a3 = merge_and_export_user_jsonl(&host_a, &shared_jsonl)?;
        assert!(rep_a3.imported.changed);
        assert_eq!(rep_a3.imported.entries_upserted, 1);
        assert!(!rep_a3.file_changed);
        assert!(host_a.get_entry("decision-user-b")?.is_some());

        // 5. Host A withdraws `rule-user-a` -> propagates to Host B as withdrawn (no resurrection).
        std::thread::sleep(std::time::Duration::from_millis(5));
        let _ = host_a.withdraw_entry(&rule_a.id)?;
        let rep_a4 = merge_and_export_user_jsonl(&host_a, &shared_jsonl)?;
        assert!(rep_a4.file_changed);
        let rep_b2 = merge_and_export_user_jsonl(&host_b, &shared_jsonl)?;
        assert!(rep_b2.imported.changed);
        assert_eq!(
            host_b
                .get_entry(&rule_a.id)?
                .expect("withdrawn entry remains present")
                .status,
            EntryStatus::Withdrawn
        );

        // 6. Reject project-scoped records & tasks in user-store JSONL.
        let bad_proj_jsonl = tmp.path().join("bad-project.jsonl");
        let _ = export_jsonl(&host_a, &bad_proj_jsonl)?;
        let err_proj = sync_user_from_jsonl_if_changed(&host_b, &bad_proj_jsonl)
            .expect_err("must reject project-scoped records in user JSONL");
        assert!(err_proj.to_string().contains("non-user entry"));

        // 7. Reject symlink at user JSONL destination.
        #[cfg(unix)]
        {
            let link_path = tmp.path().join("link-user.jsonl");
            std::os::unix::fs::symlink(&shared_jsonl, &link_path)?;
            let err_link = merge_and_export_user_jsonl(&host_a, &link_path)
                .expect_err("must reject symlink target");
            assert!(err_link.to_string().contains("symlink"));
        }

        Ok(())
    }
}
