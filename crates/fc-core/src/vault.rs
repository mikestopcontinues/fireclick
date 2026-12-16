use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{
    VaultConfig, sanitize_slug, sanitize_vault_dir_prefix, sanitize_vault_rel_path,
    short_sha256_hex,
};
use crate::error::{CoreError, CoreResult};
use crate::redact::redact_secrets;
use crate::store::{
    BriefRequest, KnowledgeStore, SupersedeEntry, cosine_similarity, decode_f32_le, encode_f32_le,
    fts_sanitize_tokens, next_timestamp_rfc3339,
};
use crate::types::{Authority, Entry, EntryKind, EntryStatus, Layer};

const MAX_CHUNK_CHARS: usize = 2_800;
const MAX_EMBED_TEXT_CHARS: usize = 1_100;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultIndexReport {
    pub total_markdown_files: usize,
    pub indexed_files: usize,
    pub unchanged_files: usize,
    pub removed_files: usize,
    pub total_chunks: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStats {
    pub file_count: usize,
    pub chunk_count: usize,
    pub embedded_chunk_count: usize,
    pub folders: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultChunkToEmbed {
    pub chunk_id: String,
    pub rel_path: String,
    pub heading_path: String,
    pub content_hash: String,
    pub embed_text: String,
}

#[derive(Debug, Clone, Default)]
pub struct VaultHybridQuery {
    pub query: String,
    pub query_embedding: Option<Vec<f32>>,
    pub folder_prefix: Option<String>,
    pub tags: Vec<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredVaultChunk {
    pub chunk_id: String,
    pub rel_path: String,
    pub title: String,
    pub heading_path: String,
    pub excerpt: String,
    pub tags: Vec<String>,
    pub score: f64,
    pub fts_rank: Option<usize>,
    pub vector_similarity: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultNoteView {
    pub rel_path: String,
    pub title: String,
    pub heading: Option<String>,
    pub content: String,
    pub truncated: bool,
    pub tags: Vec<String>,
    pub outgoing_links: Vec<String>,
    pub backlinks: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultWriteMode {
    CreateNew,
    Append,
    OverwriteAgent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultWriteOutcome {
    pub rel_path: String,
    pub bytes_written: usize,
    pub mode: VaultWriteMode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMemoryRenderReport {
    pub human_edits_imported: usize,
    pub human_withdrawals_imported: usize,
    pub entries_rendered: usize,
    pub agent_dir: String,
}

#[derive(Debug, Clone)]
struct ParsedMarkdownNote {
    title: String,
    tags: Vec<String>,
    links: Vec<String>,
    chunks: Vec<ParsedSectionChunk>,
}

#[derive(Debug, Clone)]
struct ParsedSectionChunk {
    heading_path: String,
    body: String,
    content_hash: String,
}

impl KnowledgeStore {
    /// Non-destructively scans and indexes Markdown notes under `vault_root` into SQLite.
    /// Never modifies any file inside `vault_root`.
    pub fn index_vault_directory(
        &self,
        vault_root: &Path,
        cfg: &VaultConfig,
    ) -> CoreResult<VaultIndexReport> {
        let canonical_root = fs::canonicalize(vault_root).map_err(|e| {
            CoreError::InvalidArgument(format!(
                "vault root '{}' is not accessible: {e}",
                vault_root.display()
            ))
        })?;
        if !canonical_root.is_dir() {
            return Err(CoreError::InvalidArgument(format!(
                "vault root '{}' is not a directory",
                canonical_root.display()
            )));
        }

        let exclude_prefixes: Vec<String> = cfg
            .exclude_dirs
            .iter()
            .filter_map(|d| sanitize_vault_dir_prefix(d))
            .collect();

        let mut discovered_paths = Vec::new();
        collect_markdown_files(
            &canonical_root,
            &canonical_root,
            &exclude_prefixes,
            &mut discovered_paths,
        )?;
        discovered_paths.sort_by(|a, b| a.0.cmp(&b.0));

        let existing_hashes = self.load_existing_vault_file_hashes()?;
        let mut seen_rel_paths = BTreeSet::new();
        let mut report = VaultIndexReport {
            total_markdown_files: discovered_paths.len(),
            ..VaultIndexReport::default()
        };

        let tx = self.conn.unchecked_transaction()?;
        let now = next_timestamp_rfc3339();

        for (rel_path, full_path) in &discovered_paths {
            seen_rel_paths.insert(rel_path.clone());
            let Ok(raw_bytes) = fs::read(full_path) else {
                continue;
            };
            let file_sha = sha256_hex_bytes(&raw_bytes);
            if existing_hashes
                .get(rel_path.as_str())
                .is_some_and(|prev| prev == &file_sha)
            {
                report.unchanged_files += 1;
                continue;
            }
            let Ok(raw_text) = String::from_utf8(raw_bytes) else {
                continue;
            };

            let parsed = parse_markdown_note(rel_path, &raw_text);
            let tags_json = serde_json::to_string(&parsed.tags)?;
            let links_json = serde_json::to_string(&parsed.links)?;
            let tags_text = parsed.tags.join(" ");
            let byte_len = i64::try_from(raw_text.len()).unwrap_or(0);

            tx.execute(
                "DELETE FROM vault_chunks_fts WHERE rel_path = ?1",
                params![rel_path],
            )?;
            tx.execute(
                "DELETE FROM vault_chunks WHERE rel_path = ?1",
                params![rel_path],
            )?;
            tx.execute(
                "INSERT INTO vault_files (
                    rel_path, file_sha256, title, tags_json, links_json, byte_len, indexed_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ON CONFLICT(rel_path) DO UPDATE SET
                    file_sha256 = excluded.file_sha256,
                    title = excluded.title,
                    tags_json = excluded.tags_json,
                    links_json = excluded.links_json,
                    byte_len = excluded.byte_len,
                    indexed_at = excluded.indexed_at",
                params![
                    rel_path,
                    file_sha,
                    parsed.title,
                    tags_json,
                    links_json,
                    byte_len,
                    now
                ],
            )?;

            for (idx, chunk) in parsed.chunks.iter().enumerate() {
                let chunk_id = format!("vault:{rel_path}#{idx}");
                let idx_i64 = i64::try_from(idx).unwrap_or(0);
                let redacted_body = redact_secrets(&chunk.body);
                tx.execute(
                    "INSERT INTO vault_chunks (
                        chunk_id, rel_path, chunk_index, heading_path, body, content_hash
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        chunk_id,
                        rel_path,
                        idx_i64,
                        chunk.heading_path,
                        redacted_body,
                        chunk.content_hash
                    ],
                )?;
                tx.execute(
                    "INSERT INTO vault_chunks_fts (
                        chunk_id, rel_path, heading_path, body, tags_text
                    ) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        chunk_id,
                        rel_path,
                        chunk.heading_path,
                        redacted_body,
                        tags_text
                    ],
                )?;
            }

            report.indexed_files += 1;
        }

        for old_path in existing_hashes.keys() {
            if !seen_rel_paths.contains(old_path) {
                tx.execute(
                    "DELETE FROM vault_chunks_fts WHERE rel_path = ?1",
                    params![old_path],
                )?;
                tx.execute(
                    "DELETE FROM vault_files WHERE rel_path = ?1",
                    params![old_path],
                )?;
                report.removed_files += 1;
            }
        }

        let total_chunks: i64 =
            tx.query_row("SELECT COUNT(*) FROM vault_chunks", [], |r| r.get(0))?;
        report.total_chunks = usize::try_from(total_chunks).unwrap_or(0);
        tx.commit()?;

        Ok(report)
    }

    fn load_existing_vault_file_hashes(&self) -> CoreResult<HashMap<String, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT rel_path, file_sha256 FROM vault_files")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = HashMap::new();
        for row in rows {
            let (p, h) = row?;
            out.insert(p, h);
        }
        Ok(out)
    }

    pub fn list_vault_chunks_missing_embeddings(
        &self,
        model_id: &str,
    ) -> CoreResult<Vec<VaultChunkToEmbed>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.chunk_id, c.rel_path, c.heading_path, c.body, c.content_hash
             FROM vault_chunks c
             LEFT JOIN vault_embeddings ve
               ON ve.chunk_id = c.chunk_id AND ve.model_id = ?1
             WHERE ve.chunk_id IS NULL OR ve.content_hash != c.content_hash
             ORDER BY c.rel_path ASC, c.chunk_index ASC",
        )?;
        let rows = stmt.query_map(params![model_id], |r| {
            let chunk_id: String = r.get(0)?;
            let rel_path: String = r.get(1)?;
            let heading_path: String = r.get(2)?;
            let body: String = r.get(3)?;
            let content_hash: String = r.get(4)?;
            let combined = format!("{rel_path} — {heading_path}\n{body}");
            let embed_text = truncate_chars(&combined, MAX_EMBED_TEXT_CHARS);
            Ok(VaultChunkToEmbed {
                chunk_id,
                rel_path,
                heading_path,
                content_hash,
                embed_text,
            })
        })?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn upsert_vault_embeddings_batch(
        &self,
        model_id: &str,
        items: &[(String, String, Vec<f32>)],
    ) -> CoreResult<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.unchecked_transaction()?;
        let now = next_timestamp_rfc3339();
        let mut written = 0usize;
        for (chunk_id, content_hash, vec) in items {
            if vec.is_empty() {
                continue;
            }
            let dim = i64::try_from(vec.len()).unwrap_or(0);
            let blob = encode_f32_le(vec);
            tx.execute(
                "INSERT INTO vault_embeddings (
                    chunk_id, model_id, dim, content_hash, vec_blob, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ON CONFLICT(chunk_id, model_id) DO UPDATE SET
                    dim = excluded.dim,
                    content_hash = excluded.content_hash,
                    vec_blob = excluded.vec_blob,
                    updated_at = excluded.updated_at",
                params![chunk_id, model_id, dim, content_hash, blob, now],
            )?;
            written += 1;
        }
        tx.commit()?;
        Ok(written)
    }

    pub fn vault_stats(&self) -> CoreResult<VaultStats> {
        let file_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM vault_files", [], |r| r.get(0))?;
        let chunk_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM vault_chunks", [], |r| r.get(0))?;
        let embedded_chunk_count: i64 = self.conn.query_row(
            "SELECT COUNT(DISTINCT chunk_id) FROM vault_embeddings",
            [],
            |r| r.get(0),
        )?;

        let mut folders = BTreeMap::new();
        let mut stmt = self.conn.prepare("SELECT rel_path FROM vault_files")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            let rel = row?;
            let top = rel
                .split_once('/')
                .map_or_else(|| "(root)".to_string(), |(dir, _)| dir.to_string());
            *folders.entry(top).or_insert(0usize) += 1;
        }

        Ok(VaultStats {
            file_count: usize::try_from(file_count).unwrap_or(0),
            chunk_count: usize::try_from(chunk_count).unwrap_or(0),
            embedded_chunk_count: usize::try_from(embedded_chunk_count).unwrap_or(0),
            folders,
        })
    }

    pub fn query_vault_hybrid(
        &self,
        query: &VaultHybridQuery,
    ) -> CoreResult<Vec<ScoredVaultChunk>> {
        let folder_filter = query
            .folder_prefix
            .as_deref()
            .and_then(sanitize_vault_dir_prefix);
        let required_tags: Vec<String> = query
            .tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        let fts_ranks = self.query_vault_fts_ranks(&query.query)?;
        let vec_scores = match query.query_embedding.as_deref() {
            Some(q_vec) if !q_vec.is_empty() => self.compute_vault_vector_similarities(q_vec)?,
            _ => HashMap::new(),
        };

        let mut vec_ranked: Vec<(&String, f64)> = vec_scores
            .iter()
            .filter(|(_, sim)| **sim > 0.0)
            .map(|(id, sim)| (id, *sim))
            .collect();
        vec_ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let vec_ranks: HashMap<&str, usize> = vec_ranked
            .iter()
            .enumerate()
            .map(|(idx, (id, _))| (id.as_str(), idx))
            .collect();

        let has_terms = !fts_sanitize_tokens(&query.query).is_empty()
            || query
                .query_embedding
                .as_ref()
                .is_some_and(|v| !v.is_empty());

        let mut stmt = self.conn.prepare(
            "SELECT c.chunk_id, c.rel_path, f.title, c.heading_path, c.body, f.tags_json
             FROM vault_chunks c
             JOIN vault_files f ON f.rel_path = c.rel_path",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;

        let mut scored = Vec::new();
        for row in rows {
            let (chunk_id, rel_path, title, heading_path, body, tags_json) = row?;
            if let Some(ref prefix) = folder_filter
                && !rel_path.starts_with(&format!("{prefix}/"))
                && &rel_path != prefix
            {
                continue;
            }
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            if !required_tags.is_empty()
                && !required_tags
                    .iter()
                    .all(|req| tags.iter().any(|t| t.eq_ignore_ascii_case(req)))
            {
                continue;
            }

            let fts_rank = fts_ranks.get(chunk_id.as_str()).copied();
            let vec_sim = vec_scores.get(chunk_id.as_str()).copied();
            let vec_rank = vec_ranks.get(chunk_id.as_str()).copied();

            if has_terms && fts_rank.is_none() && vec_sim.unwrap_or(0.0) < 0.20 {
                continue;
            }

            let rrf_fts = fts_rank.map_or(0.0, |r| 1.0 / (60.0 + (r + 1) as f64));
            let rrf_vec = vec_rank.map_or(0.0, |r| 1.0 / (60.0 + (r + 1) as f64))
                + vec_sim.map_or(0.0, |s| s.max(0.0) * 0.02);
            let index_boost = if rel_path.ends_with("/_index.md") || rel_path == "_index.md" {
                0.002
            } else {
                0.0
            };
            let score = rrf_fts + rrf_vec + index_boost;

            scored.push(ScoredVaultChunk {
                chunk_id,
                rel_path,
                title,
                heading_path,
                excerpt: truncate_chars(&body, 520),
                tags,
                score,
                fts_rank,
                vector_similarity: vec_sim,
            });
        }

        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.chunk_id.cmp(&b.chunk_id))
        });

        let cap = if query.limit == 0 { 15 } else { query.limit };
        scored.truncate(cap);
        Ok(scored)
    }

    fn query_vault_fts_ranks(&self, raw_query: &str) -> CoreResult<HashMap<String, usize>> {
        let tokens = fts_sanitize_tokens(raw_query);
        if tokens.is_empty() {
            return Ok(HashMap::new());
        }
        let match_expr = tokens
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(" OR ");

        let mut stmt = self.conn.prepare(
            "SELECT chunk_id
             FROM vault_chunks_fts
             WHERE vault_chunks_fts MATCH ?1
             ORDER BY bm25(vault_chunks_fts, 2.5, 2.5, 1.0, 2.0) ASC, chunk_id ASC
             LIMIT 250",
        )?;
        let rows = stmt.query_map(params![match_expr], |r| r.get::<_, String>(0))?;
        let mut ranks = HashMap::new();
        for (idx, row) in rows.enumerate() {
            ranks.insert(row?, idx);
        }
        Ok(ranks)
    }

    fn compute_vault_vector_similarities(
        &self,
        query_vec: &[f32],
    ) -> CoreResult<HashMap<String, f64>> {
        let model_id = match self.active_embed_model()? {
            Some(m) => m,
            None => {
                let fallback: Option<String> = self
                    .conn
                    .query_row("SELECT model_id FROM vault_embeddings LIMIT 1", [], |r| {
                        r.get(0)
                    })
                    .optional()?;
                match fallback {
                    Some(m) => m,
                    None => return Ok(HashMap::new()),
                }
            }
        };

        let mut stmt = self.conn.prepare(
            "SELECT chunk_id, dim, vec_blob
             FROM vault_embeddings
             WHERE model_id = ?1",
        )?;
        let mut rows = stmt.query(params![model_id])?;
        let mut sims = HashMap::new();
        while let Some(row) = rows.next()? {
            let chunk_id: String = row.get(0)?;
            let dim: usize = row.get(1)?;
            let blob: Vec<u8> = row.get(2)?;
            if let Some(vec) = decode_f32_le(dim, &blob)
                && let Some(sim) = cosine_similarity(query_vec, &vec)
            {
                sims.insert(chunk_id, sim);
            }
        }
        Ok(sims)
    }

    /// Safely reads a Markdown note (or a specific heading section) inside `vault_root`,
    /// resolving indexed tags, outgoing `[[wikilinks]]`, and incoming backlinks.
    pub fn read_vault_note(
        &self,
        vault_root: &Path,
        rel_path: &str,
        heading: Option<&str>,
        max_chars: Option<usize>,
    ) -> CoreResult<VaultNoteView> {
        let clean_rel = sanitize_vault_rel_path(rel_path).ok_or_else(|| {
            CoreError::InvalidArgument(format!("invalid or forbidden vault path '{rel_path}'"))
        })?;
        let canonical_root = fs::canonicalize(vault_root)?;
        let target = canonical_root.join(&clean_rel);
        let canonical_target = fs::canonicalize(&target).map_err(|_| {
            CoreError::EntryNotFound(format!("vault note '{clean_rel}' does not exist"))
        })?;
        if !canonical_target.starts_with(&canonical_root) || !canonical_target.is_file() {
            return Err(CoreError::PermissionDenied(format!(
                "vault note '{clean_rel}' escapes vault root"
            )));
        }

        let raw = fs::read_to_string(&canonical_target)?;
        let redacted = redact_secrets(&raw);
        let parsed = parse_markdown_note(&clean_rel, &redacted);

        let selected = match heading.map(str::trim).filter(|h| !h.is_empty()) {
            Some(target_heading) => {
                extract_heading_section(&redacted, target_heading).ok_or_else(|| {
                    CoreError::EntryNotFound(format!(
                        "heading '{target_heading}' not found in '{clean_rel}'"
                    ))
                })?
            }
            None => redacted,
        };

        let cap = max_chars.unwrap_or(24_000).max(200);
        let truncated = selected.chars().count() > cap;
        let content = if truncated {
            truncate_chars(&selected, cap)
        } else {
            selected
        };

        let backlinks = self.find_vault_backlinks(&clean_rel)?;

        Ok(VaultNoteView {
            rel_path: clean_rel,
            title: parsed.title,
            heading: heading
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            content,
            truncated,
            tags: parsed.tags,
            outgoing_links: parsed.links,
            backlinks,
        })
    }

    fn find_vault_backlinks(&self, target_rel_path: &str) -> CoreResult<Vec<String>> {
        let no_ext = target_rel_path
            .strip_suffix(".md")
            .unwrap_or(target_rel_path);
        let file_stem = Path::new(no_ext)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(no_ext);

        let mut stmt = self
            .conn
            .prepare("SELECT rel_path, links_json FROM vault_files WHERE rel_path != ?1")?;
        let rows = stmt.query_map(params![target_rel_path], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;

        let mut backlinks = Vec::new();
        for row in rows {
            let (source_path, links_json) = row?;
            let links: Vec<String> = serde_json::from_str(&links_json).unwrap_or_default();
            let matches = links.iter().any(|lnk| {
                let clean = lnk.strip_suffix(".md").unwrap_or(lnk.as_str());
                clean.eq_ignore_ascii_case(no_ext)
                    || (file_stem != "_index" && clean.eq_ignore_ascii_case(file_stem))
            });
            if matches {
                backlinks.push(source_path);
            }
        }
        backlinks.sort();
        Ok(backlinks)
    }

    /// Synchronizes human edits made in Obsidian under `<agent_dir>/entries/*.md` back into SQLite,
    /// promoting modified entries to `Authority::HumanStated` (or withdrawing entries marked `status: withdrawn`),
    /// and then renders `_index.md`, `l0-brief.md`, `memory.base`, and `entries/*.md` inside `<agent_dir>/`.
    pub fn render_agent_memory_dir(
        &mut self,
        vault_root: &Path,
        cfg: &VaultConfig,
        max_brief_tokens: usize,
    ) -> CoreResult<AgentMemoryRenderReport> {
        let agent_dir = sanitize_vault_dir_prefix(&cfg.agent_dir).ok_or_else(|| {
            CoreError::Config(format!("invalid vault agent_dir '{}'", cfg.agent_dir))
        })?;
        if !cfg.is_writable_rel_path(&format!("{agent_dir}/_index.md")) {
            return Err(CoreError::PermissionDenied(format!(
                "agent_dir '{agent_dir}' is not listed in vault.writable_dirs"
            )));
        }

        let mut report = self.sync_agent_memory_human_edits(vault_root, &agent_dir)?;
        report.agent_dir.clone_from(&agent_dir);

        let entries_rel_dir = format!("{agent_dir}/entries");
        let full_entries_dir = vault_root.join(&entries_rel_dir);
        fs::create_dir_all(&full_entries_dir)?;

        let active_entries = self.list_active_entries()?;
        let mut slug_counts: HashMap<String, usize> = HashMap::new();
        for entry in &active_entries {
            *slug_counts.entry(sanitize_slug(&entry.title)).or_insert(0) += 1;
        }

        let mut expected_files = BTreeSet::new();
        let mut rendered_links: Vec<(String, String)> = Vec::new();

        for entry in &active_entries {
            let base_slug = sanitize_slug(&entry.title);
            let stem = if slug_counts.get(&base_slug).copied().unwrap_or(0) == 1
                && !matches!(base_slug.as_str(), "_index" | "l0-brief" | "memory")
            {
                base_slug
            } else {
                format!("{base_slug}-{}", &short_sha256_hex(&entry.id)[..8])
            };
            let slug = format!("{stem}.md");
            let rel_file = format!("{entries_rel_dir}/{slug}");
            expected_files.insert(slug);
            rendered_links.push((
                format!("{entries_rel_dir}/{stem}"),
                entry.title.replace('|', "/"),
            ));

            let rendered = format_agent_entry_markdown(entry);
            write_vault_note_guarded(
                vault_root,
                cfg,
                &rel_file,
                &rendered,
                VaultWriteMode::OverwriteAgent,
            )?;
            report.entries_rendered += 1;
        }

        // Remove stale rendered entry files that are no longer active.
        if let Ok(read_dir) = fs::read_dir(&full_entries_dir) {
            for item in read_dir.flatten() {
                let name = item.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if Path::new(name_str)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                    && !expected_files.contains(name_str)
                {
                    let _ = fs::remove_file(item.path());
                }
            }
        }

        let brief_md = self.render_brief(&BriefRequest {
            prompt: String::new(),
            touched_files: Vec::new(),
            enabled_layers: vec![Layer::Knowledge],
            max_tokens: max_brief_tokens.max(400),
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
        write_vault_note_guarded(
            vault_root,
            cfg,
            &format!("{agent_dir}/l0-brief.md"),
            &format!(
                "# Core Memory Brief\n\nCopy or sync this L0 kernel into Gemini Saved Info alongside your Remote MCP connector.\n\n{demoted_brief}\n"
            ),
            VaultWriteMode::OverwriteAgent,
        )?;

        let base_yaml = format!(
            "filters:\n  and:\n    - file.inFolder(\"{agent_dir}/entries\")\nviews:\n  - type: table\n    name: Active Memories\n    order:\n      - file.name\n      - kind\n      - authority\n      - status\n      - tags\n      - updated\n"
        );
        write_vault_note_guarded(
            vault_root,
            cfg,
            &format!("{agent_dir}/memory.base"),
            &base_yaml,
            VaultWriteMode::OverwriteAgent,
        )?;

        rendered_links.sort_by(|a, b| a.0.cmp(&b.0));
        let mut entry_bullets = String::new();
        for (link_target, label) in &rendered_links {
            entry_bullets.push_str(&format!("- [[{link_target}|{label}]]\n"));
        }

        let index_md = format!(
            "---\ntags:\n  - project\nstatus: active\n---\n\n# Agent Memory\n\n## Overview\n\nAgent-managed structured memory synced with `fireclick`. Edit any entry in `entries/` directly in Obsidian to override it with human authority, or set `status: withdrawn` in its frontmatter to retire it.\n\n## Reading Path\n\n- [[{agent_dir}/l0-brief|Core Memory Brief]] — compact L0 profile for Gemini Saved Info\n- `{agent_dir}/memory.base` — filterable Obsidian Base of all active L1 facts, decisions, and rules (`{}` active)\n\n## Entries\n\n{entry_bullets}",
            report.entries_rendered
        );
        write_vault_note_guarded(
            vault_root,
            cfg,
            &format!("{agent_dir}/_index.md"),
            &index_md,
            VaultWriteMode::OverwriteAgent,
        )?;

        Ok(report)
    }

    fn sync_agent_memory_human_edits(
        &mut self,
        vault_root: &Path,
        agent_dir: &str,
    ) -> CoreResult<AgentMemoryRenderReport> {
        let mut report = AgentMemoryRenderReport::default();
        let entries_dir = vault_root.join(agent_dir).join("entries");
        if !entries_dir.is_dir() {
            return Ok(report);
        }

        let Ok(read_dir) = fs::read_dir(&entries_dir) else {
            return Ok(report);
        };
        for item in read_dir.flatten() {
            let path = item.path();
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(fm) = parse_agent_entry_frontmatter(&raw) else {
                continue;
            };
            let Ok(Some(existing)) = self.get_entry(&fm.entry_id) else {
                continue;
            };
            if existing.status != EntryStatus::Active {
                continue;
            }
            if fm.status.eq_ignore_ascii_case("withdrawn") {
                let _ = self.withdraw_entry(&existing.id)?;
                report.human_withdrawals_imported += 1;
                continue;
            }

            let actual_body_sha = sha256_hex_bytes(fm.prose_body.trim().as_bytes());
            if !fm.rendered_sha256.is_empty() && actual_body_sha != fm.rendered_sha256 {
                let new_title = fm.h1_title.unwrap_or_else(|| existing.title.clone());
                let new_body = fm.prose_body.trim().to_string();
                if !new_body.is_empty() {
                    let quote = truncate_chars(&new_body, 200);
                    let _ = self.supersede_entry(
                        &existing.id,
                        SupersedeEntry {
                            id: Some(existing.id.clone()),
                            title: new_title,
                            body: new_body,
                            authority: Some(Authority::HumanStated),
                            source_quote: Some(quote),
                            ..SupersedeEntry::default()
                        },
                    )?;
                    report.human_edits_imported += 1;
                }
            }
        }

        Ok(report)
    }
}

/// Writes or appends a file inside `vault_root`, hard-refusing any path outside `cfg.writable_dirs`
/// (e.g., `_agent/` and `_inbox/`).
pub fn write_vault_note_guarded(
    vault_root: &Path,
    cfg: &VaultConfig,
    rel_path: &str,
    content: &str,
    mode: VaultWriteMode,
) -> CoreResult<VaultWriteOutcome> {
    let clean_rel = sanitize_vault_rel_path(rel_path).ok_or_else(|| {
        CoreError::PermissionDenied(format!(
            "vault write rejected: invalid or hidden path '{rel_path}'"
        ))
    })?;

    if !cfg.is_writable_rel_path(&clean_rel) {
        return Err(CoreError::PermissionDenied(format!(
            "vault write rejected: '{clean_rel}' is human-owned (agent writes are restricted to {:?})",
            cfg.writable_dirs
        )));
    }

    if mode == VaultWriteMode::OverwriteAgent {
        let Some(agent_prefix) = sanitize_vault_dir_prefix(&cfg.agent_dir) else {
            return Err(CoreError::Config("invalid vault.agent_dir".to_string()));
        };
        if !clean_rel.starts_with(&format!("{agent_prefix}/")) {
            return Err(CoreError::PermissionDenied(format!(
                "vault overwrite rejected outside agent_dir '{agent_prefix}': '{clean_rel}'"
            )));
        }
    }

    let canonical_root = fs::canonicalize(vault_root)?;
    let mut final_rel = clean_rel;

    if mode == VaultWriteMode::CreateNew && canonical_root.join(&final_rel).exists() {
        let stem = final_rel
            .strip_suffix(".md")
            .unwrap_or(final_rel.as_str())
            .to_string();
        for suffix in 2..=999 {
            let candidate = format!("{stem}-{suffix}.md");
            if !canonical_root.join(&candidate).exists() {
                final_rel = candidate;
                break;
            }
        }
    }

    let full_target = canonical_root.join(&final_rel);
    if let Some(parent) = full_target.parent() {
        fs::create_dir_all(parent)?;
        let canonical_parent = fs::canonicalize(parent)?;
        if !canonical_parent.starts_with(&canonical_root) {
            return Err(CoreError::PermissionDenied(format!(
                "vault write target '{final_rel}' escapes vault root via symlink"
            )));
        }
    }

    let redacted = redact_secrets(content);
    let payload = match mode {
        VaultWriteMode::Append if full_target.is_file() => {
            let mut existing = fs::read_to_string(&full_target)?;
            if !existing.ends_with('\n') {
                existing.push('\n');
            }
            existing.push('\n');
            existing.push_str(redacted.trim_end());
            existing.push('\n');
            existing
        }
        _ => {
            let mut out = redacted;
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out
        }
    };

    fs::write(&full_target, payload.as_bytes())?;

    Ok(VaultWriteOutcome {
        rel_path: final_rel,
        bytes_written: payload.len(),
        mode,
    })
}

fn collect_markdown_files(
    canonical_root: &Path,
    dir: &Path,
    exclude_prefixes: &[String],
    out: &mut Vec<(String, PathBuf)>,
) -> CoreResult<()> {
    let entries = fs::read_dir(dir)?;
    for entry in entries {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(canonical_child) = fs::canonicalize(&path) else {
            continue;
        };
        if !canonical_child.starts_with(canonical_root) {
            continue;
        }
        let Ok(rel) = canonical_child.strip_prefix(canonical_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if exclude_prefixes
            .iter()
            .any(|ex| rel_str == *ex || rel_str.starts_with(&format!("{ex}/")))
        {
            continue;
        }

        if canonical_child.is_dir() {
            collect_markdown_files(canonical_root, &canonical_child, exclude_prefixes, out)?;
        } else if canonical_child.is_file()
            && canonical_child
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            out.push((rel_str, canonical_child));
        }
    }
    Ok(())
}

fn parse_markdown_note(rel_path: &str, raw: &str) -> ParsedMarkdownNote {
    let (frontmatter, body_after_fm) = split_yaml_frontmatter(raw);
    let tags = frontmatter.map(parse_frontmatter_tags).unwrap_or_default();
    let links = extract_wikilinks(body_after_fm);

    let fallback_title = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .replace(['-', '_'], " ");

    let mut h1_title: Option<String> = None;
    let mut h2_heading: Option<String> = None;
    let mut h3_heading: Option<String>;

    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_heading_path = String::new();
    let mut current_lines: Vec<&str> = Vec::new();
    let mut in_fence = false;

    for line in body_after_fm.lines() {
        let trimmed_start = line.trim_start();
        if trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~") {
            in_fence = !in_fence;
            current_lines.push(line);
            continue;
        }

        if !in_fence && let Some((level, heading_text)) = parse_atx_heading(trimmed_start) {
            let body_so_far = current_lines.join("\n").trim().to_string();
            if !body_so_far.is_empty() {
                let label = if current_heading_path.is_empty() {
                    h1_title.clone().unwrap_or_else(|| fallback_title.clone())
                } else {
                    current_heading_path.clone()
                };
                sections.push((label, body_so_far));
            }
            current_lines.clear();

            match level {
                1 => {
                    if h1_title.is_none() {
                        h1_title = Some(heading_text.to_string());
                    }
                    h2_heading = None;
                    h3_heading = None;
                }
                2 => {
                    h2_heading = Some(heading_text.to_string());
                    h3_heading = None;
                }
                _ => {
                    h3_heading = Some(heading_text.to_string());
                }
            }

            let root = h1_title.as_deref().unwrap_or(fallback_title.as_str());
            current_heading_path = match (&h2_heading, &h3_heading) {
                (Some(h2), Some(h3)) => format!("{root} > {h2} > {h3}"),
                (Some(h2), None) => format!("{root} > {h2}"),
                (None, Some(h3)) => format!("{root} > {h3}"),
                (None, None) => root.to_string(),
            };
            continue;
        }

        current_lines.push(line);
    }

    let trailing = current_lines.join("\n").trim().to_string();
    let title = h1_title.unwrap_or(fallback_title);
    if !trailing.is_empty() {
        let label = if current_heading_path.is_empty() {
            title.clone()
        } else {
            current_heading_path
        };
        sections.push((label, trailing));
    }

    if sections.is_empty() {
        sections.push((title.clone(), title.clone()));
    }

    let mut chunks = Vec::new();
    for (heading_path, section_body) in sections {
        for sub_body in split_section_by_paragraphs(&section_body, MAX_CHUNK_CHARS) {
            let content_hash = sha256_hex_bytes(format!("{heading_path}\n{sub_body}").as_bytes());
            chunks.push(ParsedSectionChunk {
                heading_path: heading_path.clone(),
                body: sub_body,
                content_hash,
            });
        }
    }

    ParsedMarkdownNote {
        title,
        tags,
        links,
        chunks,
    }
}

fn split_yaml_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let after_open = if let Some(rest) = stripped.strip_prefix("---\n") {
        rest
    } else if let Some(rest) = stripped.strip_prefix("---\r\n") {
        rest
    } else {
        return (None, stripped);
    };

    if let Some(idx) = after_open.find("\n---\n") {
        return (Some(&after_open[..idx]), &after_open[idx + 5..]);
    }
    if let Some(idx) = after_open.find("\n---\r\n") {
        return (Some(&after_open[..idx]), &after_open[idx + 6..]);
    }
    (None, stripped)
}

fn parse_frontmatter_tags(fm: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut in_tags_list = false;

    for line in fm.lines() {
        let trimmed = line.trim();
        if in_tags_list {
            if let Some(item) = trimmed.strip_prefix("- ") {
                let clean = item.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                if !clean.is_empty() && !tags.contains(&clean) {
                    tags.push(clean);
                }
                continue;
            } else if !trimmed.is_empty() && !line.starts_with([' ', '\t']) {
                in_tags_list = false;
            }
        }

        if let Some(rest) = trimmed.strip_prefix("tags:") {
            let val = rest.trim();
            if val.is_empty() {
                in_tags_list = true;
            } else if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                for part in inner.split(',') {
                    let clean = part.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                    if !clean.is_empty() && !tags.contains(&clean) {
                        tags.push(clean);
                    }
                }
            } else {
                let clean = val.trim_matches(['"', '\'']).to_ascii_lowercase();
                if !clean.is_empty() && !tags.contains(&clean) {
                    tags.push(clean);
                }
            }
        }
    }

    tags
}

fn extract_wikilinks(body: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut in_fence = false;

    for line in body.lines() {
        let ts = line.trim_start();
        if ts.starts_with("```") || ts.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        let mut rest = line;
        while let Some(open) = rest.find("[[") {
            let after_open = &rest[open + 2..];
            let Some(close) = after_open.find("]]") else {
                break;
            };
            let raw_inner = &after_open[..close];
            rest = &after_open[close + 2..];

            let before_alias = raw_inner.split_once("\\|").map_or(raw_inner, |(l, _)| l);
            let before_pipe = before_alias
                .split_once('|')
                .map_or(before_alias, |(l, _)| l);
            let before_heading = before_pipe
                .split_once('#')
                .map_or(before_pipe, |(l, _)| l)
                .trim();

            if !before_heading.is_empty() {
                let normalized = before_heading.replace('\\', "/");
                if !links.contains(&normalized) {
                    links.push(normalized);
                }
            }
        }
    }

    links
}

fn parse_atx_heading(trimmed_line: &str) -> Option<(usize, &str)> {
    let hashes = trimmed_line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=4).contains(&hashes) {
        return None;
    }
    let after = &trimmed_line[hashes..];
    let text = after.strip_prefix(' ')?.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        None
    } else {
        Some((hashes, text))
    }
}

fn split_section_by_paragraphs(text: &str, max_chars: usize) -> Vec<String> {
    if text.chars().count() <= max_chars {
        return vec![text.to_string()];
    }

    let mut out = Vec::new();
    let mut current = String::new();
    for para in text.split("\n\n") {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        let candidate_len = current.chars().count() + p.chars().count() + 2;
        if !current.is_empty() && candidate_len > max_chars {
            out.push(current.trim().to_string());
            current.clear();
        }
        if p.chars().count() > max_chars {
            if !current.is_empty() {
                out.push(current.trim().to_string());
                current.clear();
            }
            let mut slice = p;
            while !slice.is_empty() {
                let chunk = truncate_chars_exact(slice, max_chars);
                out.push(chunk.to_string());
                slice = &slice[chunk.len()..];
            }
        } else {
            if !current.is_empty() {
                current.push_str("\n\n");
            }
            current.push_str(p);
        }
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_string());
    }
    if out.is_empty() {
        out.push(truncate_chars(text, max_chars));
    }
    out
}

fn extract_heading_section(markdown: &str, target_heading: &str) -> Option<String> {
    let (_, body) = split_yaml_frontmatter(markdown);
    let needle = target_heading.trim().trim_start_matches('#').trim();
    let mut in_fence = false;
    let mut capturing_level: Option<usize> = None;
    let mut collected = Vec::new();

    for line in body.lines() {
        let ts = line.trim_start();
        if ts.starts_with("```") || ts.starts_with("~~~") {
            in_fence = !in_fence;
            if capturing_level.is_some() {
                collected.push(line);
            }
            continue;
        }

        if !in_fence && let Some((level, text)) = parse_atx_heading(ts) {
            if let Some(start_lvl) = capturing_level {
                if level <= start_lvl {
                    break;
                }
                collected.push(line);
                continue;
            } else if text.eq_ignore_ascii_case(needle) {
                capturing_level = Some(level);
                collected.push(line);
                continue;
            }
        } else if capturing_level.is_some() {
            collected.push(line);
        }
    }

    capturing_level.map(|_| collected.join("\n").trim().to_string())
}

struct AgentEntryFrontmatter {
    entry_id: String,
    status: String,
    rendered_sha256: String,
    h1_title: Option<String>,
    prose_body: String,
}

fn format_agent_entry_markdown(entry: &Entry) -> String {
    let body_trimmed = entry.body.trim();
    let body_sha = sha256_hex_bytes(body_trimmed.as_bytes());
    let mut fm = format!(
        "---\nentry_id: \"{}\"\nkind: {}\nauthority: {}\nstatus: {}\nupdated: \"{}\"\nrendered_sha256: \"{}\"\n",
        entry.id.replace('"', "\\\""),
        entry.kind.as_str(),
        entry.authority.as_str(),
        entry.status.as_str(),
        entry.updated_at,
        body_sha,
    );
    if !entry.tags.is_empty() {
        fm.push_str("tags:\n");
        for t in &entry.tags {
            fm.push_str(&format!("  - {}\n", t.to_ascii_lowercase()));
        }
    }
    fm.push_str("---\n\n");
    fm.push_str(&format!("# {}\n\n{body_trimmed}\n", entry.title.trim()));
    if let Some(ref quote) = entry.source_quote
        && entry.kind != EntryKind::Decision
    {
        fm.push_str(&format!("\n> {}\n", quote.replace('\n', "\n> ")));
    }
    fm
}

fn parse_agent_entry_frontmatter(raw: &str) -> Option<AgentEntryFrontmatter> {
    let (Some(fm), after) = split_yaml_frontmatter(raw) else {
        return None;
    };
    let mut entry_id = None;
    let mut status = "active".to_string();
    let mut rendered_sha256 = String::new();

    for line in fm.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("entry_id:") {
            entry_id = Some(v.trim().trim_matches('"').to_string());
        } else if let Some(v) = trimmed.strip_prefix("status:") {
            status = v.trim().trim_matches('"').to_string();
        } else if let Some(v) = trimmed.strip_prefix("rendered_sha256:") {
            rendered_sha256 = v.trim().trim_matches('"').to_string();
        }
    }

    let entry_id = entry_id.filter(|s| !s.is_empty())?;
    let mut h1_title = None;
    let mut body_lines = Vec::new();
    for line in after.lines() {
        if h1_title.is_none()
            && let Some((1, heading)) = parse_atx_heading(line.trim_start())
        {
            h1_title = Some(heading.to_string());
            continue;
        }
        if line.trim_start().starts_with("> ") {
            continue;
        }
        body_lines.push(line);
    }

    Some(AgentEntryFrontmatter {
        entry_id,
        status,
        rendered_sha256,
        h1_title,
        prose_body: body_lines.join("\n").trim().to_string(),
    })
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn truncate_chars_exact(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let slice = truncate_chars_exact(s, max_chars.saturating_sub(1));
    format!("{slice}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewEntry;
    use crate::types::{ScopeKind, ScopeRef};
    use tempfile::TempDir;

    #[test]
    fn indexes_vault_markdown_resolves_backlinks_and_enforces_write_boundaries() -> CoreResult<()> {
        let tmp = TempDir::new()?;
        let root = tmp.path();
        fs::create_dir_all(root.join("recipes"))?;
        fs::create_dir_all(root.join("health"))?;
        fs::create_dir_all(root.join("_inbox"))?;
        fs::create_dir_all(root.join("_templates"))?;
        fs::create_dir_all(root.join(".obsidian"))?;

        fs::write(
            root.join("recipes/sweet-potato-cookies.md"),
            "---\ntags:\n  - recipe\n  - baking\n---\n\n# Sweet Potato Cookies\n\n## Ingredients\n\nRolled oats and roasted sweet potato puree.\n\n## Notes\n\nPairs well with [[health/nutrition\\|Nutrition Strategy]].\n",
        )?;
        fs::write(
            root.join("health/nutrition.md"),
            "---\ntags: [health]\n---\n\n# Nutrition Strategy\n\nWhole-food meals and fermented staples.\n",
        )?;
        fs::write(root.join("_templates/$project.md"), "# Ignored Template\n")?;
        fs::write(root.join(".obsidian/secret.md"), "# Ignored Hidden\n")?;

        let store = KnowledgeStore::open_in_memory()?;
        let cfg = VaultConfig::default();
        let report = store.index_vault_directory(root, &cfg)?;
        assert_eq!(report.total_markdown_files, 2);
        assert_eq!(report.indexed_files, 2);
        assert_eq!(report.total_chunks, 3);

        // Re-index unchanged vault in O(1)
        let second = store.index_vault_directory(root, &cfg)?;
        assert_eq!(second.unchanged_files, 2);
        assert_eq!(second.indexed_files, 0);

        // Hybrid FTS search
        let hits = store.query_vault_hybrid(&VaultHybridQuery {
            query: "sweet potato oats".to_string(),
            limit: 5,
            ..VaultHybridQuery::default()
        })?;
        assert!(!hits.is_empty());
        assert_eq!(hits[0].rel_path, "recipes/sweet-potato-cookies.md");

        // Backlinks resolved across table-escaped wikilinks
        let nutrition = store.read_vault_note(root, "health/nutrition.md", None, None)?;
        assert_eq!(
            nutrition.backlinks,
            vec!["recipes/sweet-potato-cookies.md".to_string()]
        );

        // Guarded write blocks human folders (`recipes/`, `health/`, `_notes/`)
        let blocked = write_vault_note_guarded(
            root,
            &cfg,
            "recipes/hacked.md",
            "# Nope",
            VaultWriteMode::CreateNew,
        );
        assert!(matches!(blocked, Err(CoreError::PermissionDenied(_))));

        // Guarded write allows `_inbox/` and avoids clobbering existing files
        let first_inbox = write_vault_note_guarded(
            root,
            &cfg,
            "_inbox/capture.md",
            "# Idea 1",
            VaultWriteMode::CreateNew,
        )?;
        assert_eq!(first_inbox.rel_path, "_inbox/capture.md");
        let second_inbox = write_vault_note_guarded(
            root,
            &cfg,
            "_inbox/capture.md",
            "# Idea 2",
            VaultWriteMode::CreateNew,
        )?;
        assert_eq!(second_inbox.rel_path, "_inbox/capture-2.md");

        Ok(())
    }

    #[test]
    fn renders_agent_dir_and_promotes_human_obsidian_edits() -> CoreResult<()> {
        let tmp = TempDir::new()?;
        let root = tmp.path();
        let mut store = KnowledgeStore::open_in_memory()?;
        let cfg = VaultConfig::default();

        let mut entry = NewEntry::new(
            ScopeRef {
                kind: ScopeKind::User,
                id: "personal".to_string(),
            },
            EntryKind::Fact,
            Authority::AgentObserved,
            "Coffee Roast Preference",
            "Prefers medium roast beans.",
        );
        entry.tags = vec!["preferences".to_string()];
        let created = store.record_entry(entry)?;

        let render1 = store.render_agent_memory_dir(root, &cfg, 800)?;
        assert_eq!(render1.entries_rendered, 1);
        assert!(root.join("_agent/_index.md").is_file());
        assert!(root.join("_agent/memory.base").is_file());
        assert!(root.join("_agent/l0-brief.md").is_file());

        // Simulate human editing the rendered note in Obsidian
        let entries_dir = root.join("_agent/entries");
        let entry_file = fs::read_dir(&entries_dir)?
            .flatten()
            .next()
            .map(|e| e.path())
            .ok_or_else(|| CoreError::EntryNotFound("missing rendered file".to_string()))?;
        let edited = fs::read_to_string(&entry_file)?.replace(
            "Prefers medium roast beans.",
            "Prefers washed Ethiopian light roast.",
        );
        fs::write(&entry_file, edited)?;

        let render2 = store.render_agent_memory_dir(root, &cfg, 800)?;
        assert_eq!(render2.human_edits_imported, 1);

        let updated = store
            .get_entry(&created.id)?
            .ok_or_else(|| CoreError::EntryNotFound(created.id.clone()))?;
        assert_eq!(updated.authority, Authority::HumanStated);
        assert_eq!(updated.body, "Prefers washed Ethiopian light roast.");
        Ok(())
    }
}
