use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use fs_err as fs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{
    DocsConfig, paths_overlap_dir, sanitize_docs_dir_prefix, sanitize_docs_rel_path, sanitize_slug,
};
use crate::db::OptionalRowExt as _;
use crate::error::{CoreError, CoreResult};
use crate::fc_params as params;
use crate::redact::redact_secrets;
use crate::store::{
    KnowledgeStore, cosine_similarity, decode_f32_le, encode_f32_le, fts_sanitize_tokens,
    next_timestamp_rfc3339,
};

const MAX_CHUNK_CHARS: usize = 2_800;
const MAX_EMBED_TEXT_CHARS: usize = 1_100;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsIndexReport {
    pub total_markdown_files: usize,
    pub indexed_files: usize,
    pub unchanged_files: usize,
    pub removed_files: usize,
    pub total_chunks: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsStats {
    pub file_count: usize,
    pub chunk_count: usize,
    pub embedded_chunk_count: usize,
    pub folders: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsChunkToEmbed {
    pub chunk_id: String,
    pub rel_path: String,
    pub heading_path: String,
    pub content_hash: String,
    pub embed_text: String,
}

#[derive(Debug, Clone, Default)]
pub struct DocsHybridQuery {
    pub query: String,
    pub query_embedding: Option<Vec<f32>>,
    pub folder_prefix: Option<String>,
    pub tags: Vec<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredDocsChunk {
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
pub struct DocsNoteView {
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
pub enum DocsWriteMode {
    CreateNew,
    Append,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsWriteOutcome {
    pub rel_path: String,
    pub bytes_written: usize,
    pub mode: DocsWriteMode,
}

#[derive(Debug, Clone)]
struct ParsedMarkdownDoc {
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
    /// Non-destructively scans and indexes Markdown documents under `docs_root` into SQLite.
    /// Never modifies any file inside `docs_root`. Skips hidden dot directories, `cfg.exclude_dirs`,
    /// and any optional `extra_exclude_dir` (such as an active `[projection].dir`).
    pub fn index_docs_directory(
        &self,
        docs_root: &Path,
        cfg: &DocsConfig,
        extra_exclude_dir: Option<&str>,
    ) -> CoreResult<DocsIndexReport> {
        let canonical_root = fs::canonicalize(docs_root).map_err(|e| {
            CoreError::InvalidArgument(format!(
                "docs root '{}' is not accessible: {e}",
                docs_root.display()
            ))
        })?;
        if !canonical_root.is_dir() {
            return Err(CoreError::InvalidArgument(format!(
                "docs root '{}' is not a directory",
                docs_root.display()
            )));
        }

        let mut exclude_prefixes: Vec<String> = cfg
            .exclude_dirs
            .iter()
            .filter_map(|d| sanitize_docs_dir_prefix(d))
            .collect();
        if let Some(extra) = extra_exclude_dir.and_then(sanitize_docs_dir_prefix)
            && !exclude_prefixes.contains(&extra)
        {
            exclude_prefixes.push(extra);
        }

        let mut discovered_paths = Vec::new();
        collect_markdown_files(
            &canonical_root,
            &canonical_root,
            &exclude_prefixes,
            &mut discovered_paths,
        )?;
        discovered_paths.sort_by(|a, b| a.0.cmp(&b.0));

        let existing_hashes = self.load_existing_docs_file_hashes()?;
        let mut seen_rel_paths = BTreeSet::new();
        let mut report = DocsIndexReport {
            total_markdown_files: discovered_paths.len(),
            ..DocsIndexReport::default()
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

            let parsed = parse_markdown_doc(rel_path, &raw_text);
            let tags_json = serde_json::to_string(&parsed.tags)?;
            let links_json = serde_json::to_string(&parsed.links)?;
            let tags_text = parsed.tags.join(" ");
            let byte_len = i64::try_from(raw_text.len()).unwrap_or(0);

            tx.execute(
                "DELETE FROM docs_chunks_fts WHERE rel_path = ?1",
                params![rel_path],
            )?;
            tx.execute(
                "DELETE FROM docs_chunks WHERE rel_path = ?1",
                params![rel_path],
            )?;
            tx.execute(
                "INSERT INTO docs_files (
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
                let chunk_id = format!("doc:{rel_path}#{idx}");
                let idx_i64 = i64::try_from(idx).unwrap_or(0);
                let redacted_body = redact_secrets(&chunk.body);
                tx.execute(
                    "INSERT INTO docs_chunks (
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
                    "INSERT INTO docs_chunks_fts (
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
                    "DELETE FROM docs_chunks_fts WHERE rel_path = ?1",
                    params![old_path],
                )?;
                tx.execute(
                    "DELETE FROM docs_files WHERE rel_path = ?1",
                    params![old_path],
                )?;
                report.removed_files += 1;
            }
        }

        let total_chunks: i64 =
            tx.query_row("SELECT COUNT(*) FROM docs_chunks", [], |r| r.get(0))?;
        report.total_chunks = usize::try_from(total_chunks).unwrap_or(0);
        tx.commit()?;

        Ok(report)
    }

    fn load_existing_docs_file_hashes(&self) -> CoreResult<HashMap<String, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT rel_path, file_sha256 FROM docs_files")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<String>(0)?, r.get::<String>(1)?)))?;
        let mut out = HashMap::new();
        for row in rows {
            let (p, h) = row?;
            out.insert(p, h);
        }
        Ok(out)
    }

    pub fn list_docs_chunks_missing_embeddings(
        &self,
        model_id: &str,
    ) -> CoreResult<Vec<DocsChunkToEmbed>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.chunk_id, c.rel_path, c.heading_path, c.body, c.content_hash
             FROM docs_chunks c
             LEFT JOIN docs_embeddings de
               ON de.chunk_id = c.chunk_id AND de.model_id = ?1
             WHERE de.chunk_id IS NULL OR de.content_hash != c.content_hash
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
            Ok(DocsChunkToEmbed {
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

    pub fn upsert_docs_embeddings_batch(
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
                "INSERT INTO docs_embeddings (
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

    pub fn docs_stats(&self) -> CoreResult<DocsStats> {
        let file_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM docs_files", [], |r| r.get(0))?;
        let chunk_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM docs_chunks", [], |r| r.get(0))?;
        let embedded_chunk_count: i64 = self.conn.query_row(
            "SELECT COUNT(DISTINCT chunk_id) FROM docs_embeddings",
            [],
            |r| r.get(0),
        )?;

        let mut folders = BTreeMap::new();
        let mut stmt = self.conn.prepare("SELECT rel_path FROM docs_files")?;
        let rows = stmt.query_map([], |r| r.get::<String>(0))?;
        for row in rows {
            let rel = row?;
            let top = rel
                .split_once('/')
                .map_or_else(|| "(root)".to_string(), |(dir, _)| dir.to_string());
            *folders.entry(top).or_insert(0usize) += 1;
        }

        Ok(DocsStats {
            file_count: usize::try_from(file_count).unwrap_or(0),
            chunk_count: usize::try_from(chunk_count).unwrap_or(0),
            embedded_chunk_count: usize::try_from(embedded_chunk_count).unwrap_or(0),
            folders,
        })
    }

    pub fn query_docs_hybrid(&self, query: &DocsHybridQuery) -> CoreResult<Vec<ScoredDocsChunk>> {
        let folder_filter = query
            .folder_prefix
            .as_deref()
            .and_then(sanitize_docs_dir_prefix);
        let required_tags: Vec<String> = query
            .tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        let fts_ranks = self.query_docs_fts_ranks(&query.query)?;
        let vec_scores = match query.query_embedding.as_deref() {
            Some(q_vec) if !q_vec.is_empty() => self.compute_docs_vector_similarities(q_vec)?,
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
             FROM docs_chunks c
             JOIN docs_files f ON f.rel_path = c.rel_path",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<String>(0)?,
                r.get::<String>(1)?,
                r.get::<String>(2)?,
                r.get::<String>(3)?,
                r.get::<String>(4)?,
                r.get::<String>(5)?,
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
            let index_boost = if rel_path.ends_with("/_index.md")
                || rel_path == "_index.md"
                || rel_path.ends_with("/index.md")
                || rel_path == "index.md"
            {
                0.002
            } else {
                0.0
            };
            let score = rrf_fts + rrf_vec + index_boost;

            scored.push(ScoredDocsChunk {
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

    fn query_docs_fts_ranks(&self, raw_query: &str) -> CoreResult<HashMap<String, usize>> {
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
             FROM docs_chunks_fts
             WHERE docs_chunks_fts MATCH ?1
             ORDER BY bm25(docs_chunks_fts, 2.5, 2.5, 1.0, 2.0) ASC, chunk_id ASC
             LIMIT 250",
        )?;
        let rows = stmt.query_map(params![match_expr], |r| r.get::<String>(0))?;
        let mut ranks = HashMap::new();
        for (idx, row) in rows.enumerate() {
            ranks.insert(row?, idx);
        }
        Ok(ranks)
    }

    fn compute_docs_vector_similarities(
        &self,
        query_vec: &[f32],
    ) -> CoreResult<HashMap<String, f64>> {
        let model_id = if let Some(m) = self.active_embed_model()? {
            m
        } else {
            let fallback: Option<String> = self
                .conn
                .query_row("SELECT model_id FROM docs_embeddings LIMIT 1", [], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some(m) = fallback else {
                return Ok(HashMap::new());
            };
            m
        };

        let mut stmt = self.conn.prepare(
            "SELECT chunk_id, dim, vec_blob
             FROM docs_embeddings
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

    /// Safely reads a Markdown document (or a specific heading section) inside `docs_root`,
    /// resolving indexed tags, outgoing links, and incoming backlinks.
    pub fn read_docs_note(
        &self,
        docs_root: &Path,
        rel_path: &str,
        heading: Option<&str>,
        max_chars: Option<usize>,
    ) -> CoreResult<DocsNoteView> {
        self.read_docs_note_with_excludes(docs_root, rel_path, heading, max_chars, &[])
    }

    /// Safely reads a Markdown document while rejecting symlink components under `docs_root`
    /// and ensuring the resolved relative path does not enter any excluded directory.
    pub fn read_docs_note_with_excludes(
        &self,
        docs_root: &Path,
        rel_path: &str,
        heading: Option<&str>,
        max_chars: Option<usize>,
        exclude_dirs: &[String],
    ) -> CoreResult<DocsNoteView> {
        let clean_rel = sanitize_docs_rel_path(rel_path).ok_or_else(|| {
            CoreError::InvalidArgument(format!("invalid or forbidden document path '{rel_path}'"))
        })?;
        let canonical_root = fs::canonicalize(docs_root)?;
        let mut walk = canonical_root.clone();
        for seg in clean_rel.split('/') {
            walk.push(seg);
            if let Ok(meta) = std::fs::symlink_metadata(&walk)
                && meta.file_type().is_symlink()
            {
                return Err(CoreError::PermissionDenied(format!(
                    "document '{clean_rel}' traverses a symlink component"
                )));
            }
        }
        let target = canonical_root.join(&clean_rel);
        let canonical_target = fs::canonicalize(&target).map_err(|_| {
            CoreError::EntryNotFound(format!("document '{clean_rel}' does not exist"))
        })?;
        if !canonical_target.starts_with(&canonical_root) || !canonical_target.is_file() {
            return Err(CoreError::PermissionDenied(format!(
                "document '{clean_rel}' escapes workspace root"
            )));
        }
        let resolved_rel = canonical_target
            .strip_prefix(&canonical_root)
            .map_err(|_| {
                CoreError::PermissionDenied(format!(
                    "document '{clean_rel}' escapes workspace root"
                ))
            })?
            .to_string_lossy()
            .replace('\\', "/");
        if resolved_rel
            .split('/')
            .any(|seg| seg.starts_with('.') || seg == "..")
        {
            return Err(CoreError::PermissionDenied(format!(
                "document '{clean_rel}' resolves into a hidden or forbidden path"
            )));
        }
        for ex in exclude_dirs {
            if let Some(ex_clean) = sanitize_docs_dir_prefix(ex)
                && (resolved_rel == ex_clean || resolved_rel.starts_with(&format!("{ex_clean}/")))
            {
                return Err(CoreError::PermissionDenied(format!(
                    "document '{clean_rel}' is inside excluded directory '{ex_clean}'"
                )));
            }
        }

        let raw = fs::read_to_string(&canonical_target)?;
        let redacted = redact_secrets(&raw);
        let parsed = parse_markdown_doc(&clean_rel, &redacted);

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

        let backlinks = self.find_docs_backlinks(&clean_rel)?;

        Ok(DocsNoteView {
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

    fn find_docs_backlinks(&self, target_rel_path: &str) -> CoreResult<Vec<String>> {
        let no_ext = target_rel_path
            .strip_suffix(".md")
            .unwrap_or(target_rel_path);
        let file_stem = Path::new(no_ext)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(no_ext);

        let mut stmt = self
            .conn
            .prepare("SELECT rel_path, links_json FROM docs_files WHERE rel_path != ?1")?;
        let rows = stmt.query_map(params![target_rel_path], |r| {
            Ok((r.get::<String>(0)?, r.get::<String>(1)?))
        })?;

        let mut backlinks = Vec::new();
        for row in rows {
            let (source_path, links_json) = row?;
            let links: Vec<String> = serde_json::from_str(&links_json).unwrap_or_default();
            let matches = links.iter().any(|lnk| {
                let clean = lnk.strip_suffix(".md").unwrap_or(lnk.as_str());
                clean.eq_ignore_ascii_case(no_ext)
                    || (!matches!(file_stem, "_index" | "index")
                        && clean.eq_ignore_ascii_case(file_stem))
            });
            if matches {
                backlinks.push(source_path);
            }
        }
        backlinks.sort();
        Ok(backlinks)
    }
}

/// Strictly writes or appends an agent inbox note confined to `cfg.inbox_dir` (never outside
/// `inbox_dir`, and never overlapping `forbidden_projection_dir`).
pub fn write_doc_inbox_guarded(
    docs_root: &Path,
    cfg: &DocsConfig,
    forbidden_projection_dir: Option<&str>,
    title_or_rel: &str,
    content: &str,
    append: bool,
) -> CoreResult<DocsWriteOutcome> {
    let raw = title_or_rel.trim();
    if raw.is_empty() {
        return Err(CoreError::InvalidArgument(
            "docs inbox write requires a non-empty 'title' or 'path'".to_string(),
        ));
    }

    let inbox_prefix = sanitize_docs_dir_prefix(&cfg.inbox_dir)
        .ok_or_else(|| CoreError::Config(format!("invalid docs.inbox_dir '{}'", cfg.inbox_dir)))?;

    let target_rel = if raw.contains('/') || raw.contains('\\') {
        let Some(clean) = sanitize_docs_rel_path(raw) else {
            return Err(CoreError::PermissionDenied(format!(
                "docs inbox write rejected: invalid or hidden path '{raw}'"
            )));
        };
        let with_ext = if clean.to_ascii_lowercase().ends_with(".md") {
            clean
        } else {
            format!("{clean}.md")
        };
        if !with_ext.starts_with(&format!("{inbox_prefix}/")) {
            return Err(CoreError::PermissionDenied(format!(
                "docs inbox write rejected: '{with_ext}' must reside inside '{inbox_prefix}/'"
            )));
        }
        with_ext
    } else {
        let stem = raw
            .strip_suffix(".md")
            .or_else(|| raw.strip_suffix(".MD"))
            .unwrap_or(raw);
        let slug = sanitize_slug(stem);
        format!("{inbox_prefix}/{slug}.md")
    };

    let mode = if append {
        DocsWriteMode::Append
    } else {
        DocsWriteMode::CreateNew
    };
    write_doc_note_guarded(
        docs_root,
        cfg,
        forbidden_projection_dir,
        &target_rel,
        content,
        mode,
    )
}

/// Writes or appends a file inside `docs_root`, hard-refusing any path outside `cfg.writable_dirs`,
/// any path overlapping an active `[projection].dir`, any dot-segment/traversal, or any symlink
/// escaping `docs_root`.
pub fn write_doc_note_guarded(
    docs_root: &Path,
    cfg: &DocsConfig,
    forbidden_projection_dir: Option<&str>,
    rel_path: &str,
    content: &str,
    mode: DocsWriteMode,
) -> CoreResult<DocsWriteOutcome> {
    let clean_rel = sanitize_docs_rel_path(rel_path).ok_or_else(|| {
        CoreError::PermissionDenied(format!(
            "docs write rejected: invalid or hidden path '{rel_path}'"
        ))
    })?;

    if let Some(proj_dir) = forbidden_projection_dir
        && !proj_dir.trim().is_empty()
        && paths_overlap_dir(&clean_rel, proj_dir)
    {
        return Err(CoreError::PermissionDenied(format!(
            "docs write rejected: '{clean_rel}' targets the managed projection directory '{proj_dir}'"
        )));
    }

    if !cfg.is_writable_rel_path(&clean_rel) {
        return Err(CoreError::PermissionDenied(format!(
            "docs write rejected: '{clean_rel}' is human-owned (agent writes are restricted to {:?})",
            cfg.writable_dirs
        )));
    }

    let canonical_root = fs::canonicalize(docs_root)?;
    let canonical_proj_dir = forbidden_projection_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|d| resolve_or_normalize_under_root(&canonical_root, d));

    let validate_target_path = |candidate_rel: &str| -> CoreResult<PathBuf> {
        reject_symlinks_under_root(&canonical_root, candidate_rel)?;
        let full = canonical_root.join(candidate_rel);
        if let Some(ref proj_resolved) = canonical_proj_dir {
            let cand_resolved = resolve_or_normalize_under_root(&canonical_root, candidate_rel);
            if paths_overlap_resolved(&cand_resolved, proj_resolved) {
                return Err(CoreError::PermissionDenied(format!(
                    "docs write rejected: '{candidate_rel}' resolves inside managed projection directory"
                )));
            }
        }
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
            // Re-verify no symlink was introduced in parent hierarchy after directory creation.
            reject_symlinks_under_root(&canonical_root, candidate_rel)?;
            let canonical_parent = fs::canonicalize(parent)?;
            if !canonical_parent.starts_with(&canonical_root) {
                return Err(CoreError::PermissionDenied(format!(
                    "docs write target '{candidate_rel}' escapes workspace root via symlink"
                )));
            }
            if let Some(ref proj_resolved) = canonical_proj_dir
                && paths_overlap_resolved(&canonical_parent, proj_resolved)
            {
                return Err(CoreError::PermissionDenied(format!(
                    "docs write target '{candidate_rel}' aliases managed projection directory"
                )));
            }
        }
        Ok(full)
    };

    let redacted = redact_secrets(content);

    match mode {
        DocsWriteMode::CreateNew => {
            use std::io::Write as _;
            let mut body_out = redacted;
            if !body_out.ends_with('\n') {
                body_out.push('\n');
            }
            let stem = clean_rel
                .strip_suffix(".md")
                .unwrap_or(clean_rel.as_str())
                .to_string();
            for attempt in 1..=999usize {
                let candidate_rel = if attempt == 1 {
                    clean_rel.clone()
                } else {
                    format!("{stem}-{attempt}.md")
                };
                let full_target = validate_target_path(&candidate_rel)?;
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&full_target)
                {
                    Ok(mut file) => {
                        if let Err(io_err) = file
                            .write_all(body_out.as_bytes())
                            .and_then(|()| file.sync_all())
                        {
                            drop(file);
                            let _ = std::fs::remove_file(&full_target);
                            return Err(CoreError::Io(io_err));
                        }
                        return Ok(DocsWriteOutcome {
                            rel_path: candidate_rel,
                            bytes_written: body_out.len(),
                            mode,
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(CoreError::Io(e)),
                }
            }
            Err(CoreError::InvalidArgument(format!(
                "docs inbox filename namespace exhausted for '{clean_rel}' (attempts 1..=999 exist)"
            )))
        }
        DocsWriteMode::Append => {
            use std::io::Write as _;
            let full_target = validate_target_path(&clean_rel)?;
            // Refuse symlink at final target component before reading or appending.
            if let Ok(meta) = std::fs::symlink_metadata(&full_target)
                && meta.file_type().is_symlink()
            {
                return Err(CoreError::PermissionDenied(format!(
                    "docs append rejected: target '{clean_rel}' is a symlink"
                )));
            }
            let exists_nonempty =
                full_target.is_file() && std::fs::metadata(&full_target).is_ok_and(|m| m.len() > 0);
            let mut chunk = String::new();
            if exists_nonempty {
                chunk.push('\n');
            }
            chunk.push_str(redacted.trim_end());
            chunk.push('\n');

            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                // O_NOFOLLOW atomically refuses following a final-component symlink.
                #[cfg(any(
                    target_os = "macos",
                    all(target_os = "linux", target_arch = "x86_64"),
                    all(target_os = "linux", target_arch = "aarch64"),
                ))]
                opts.custom_flags(UNIX_O_NOFOLLOW);
            }
            let mut file = opts.open(&full_target).map_err(|e| {
                if e.raw_os_error() == Some(62) || e.raw_os_error() == Some(40) {
                    CoreError::PermissionDenied(format!(
                        "docs append rejected: target '{clean_rel}' is a symlink"
                    ))
                } else {
                    CoreError::Io(e)
                }
            })?;
            file.write_all(chunk.as_bytes())?;
            file.sync_all()?;

            Ok(DocsWriteOutcome {
                rel_path: clean_rel,
                bytes_written: chunk.len(),
                mode,
            })
        }
    }
}

// Platform UAPI fcntl.h values for O_NOFOLLOW:
// - macOS: 0x0100
// - Linux x86_64: 0x0002_0000 (0o00400000)
// - Linux aarch64: 0x0000_8000 (0o00100000; 0x0001_0000 is O_DIRECT on arm64)
#[cfg(target_os = "macos")]
const UNIX_O_NOFOLLOW: i32 = 0x0100;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const UNIX_O_NOFOLLOW: i32 = 0x0002_0000;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const UNIX_O_NOFOLLOW: i32 = 0x0000_8000;

fn reject_symlinks_under_root(canonical_root: &Path, rel_path: &str) -> CoreResult<()> {
    let mut cur = canonical_root.to_path_buf();
    for seg in rel_path.split('/').filter(|s| !s.is_empty() && *s != ".") {
        if seg == ".." {
            return Err(CoreError::PermissionDenied(format!(
                "path traversal segment '..' rejected in '{rel_path}'"
            )));
        }
        cur.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
        {
            return Err(CoreError::PermissionDenied(format!(
                "refusing symlink component '{}' inside docs write path '{rel_path}'",
                cur.display()
            )));
        }
    }
    Ok(())
}

fn resolve_or_normalize_under_root(canonical_root: &Path, rel: &str) -> PathBuf {
    let full = canonical_root.join(rel);
    if let Ok(canon) = fs::canonicalize(&full) {
        return canon;
    }
    let mut suffix = Vec::new();
    let mut cursor = Some(full.as_path());
    while let Some(p) = cursor {
        if let Ok(canon) = fs::canonicalize(p) {
            let mut out = canon;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        if let Some(name) = p.file_name() {
            suffix.push(name.to_os_string());
        }
        cursor = p.parent();
    }
    full
}

fn paths_overlap_resolved(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| -> String {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase()
    };
    let na = norm(a);
    let nb = norm(b);
    !na.is_empty()
        && !nb.is_empty()
        && (na == nb || na.starts_with(&format!("{nb}/")) || nb.starts_with(&format!("{na}/")))
}

fn collect_markdown_files(
    canonical_root: &Path,
    dir: &Path,
    exclude_prefixes: &[String],
    out: &mut Vec<(String, PathBuf)>,
) -> CoreResult<()> {
    let mut visited = std::collections::BTreeSet::new();
    visited.insert(canonical_root.to_path_buf());
    collect_markdown_files_inner(canonical_root, dir, exclude_prefixes, &mut visited, out)
}

fn collect_markdown_files_inner(
    canonical_root: &Path,
    dir: &Path,
    exclude_prefixes: &[String],
    visited_dirs: &mut std::collections::BTreeSet<PathBuf>,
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
        // Skip symlinks during indexing so directory cycles or out-of-root aliases never loop or leak.
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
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
            .any(|ex| paths_overlap_dir(&rel_str, ex))
        {
            continue;
        }

        if canonical_child.is_dir() {
            if !visited_dirs.insert(canonical_child.clone()) {
                continue;
            }
            collect_markdown_files_inner(
                canonical_root,
                &canonical_child,
                exclude_prefixes,
                visited_dirs,
                out,
            )?;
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

fn parse_markdown_doc(rel_path: &str, raw: &str) -> ParsedMarkdownDoc {
    let (frontmatter, body_after_fm) = split_yaml_frontmatter(raw);
    let tags = frontmatter.map_or_else(Vec::new, parse_frontmatter_tags);
    let links = extract_markdown_links(body_after_fm);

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

    ParsedMarkdownDoc {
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

/// Extracts both standard Markdown relative links `[label](path.md)` and bracketed wiki-style
/// cross-links `[[target|label]]` outside fenced code blocks.
fn extract_markdown_links(body: &str) -> Vec<String> {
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

        // Standard Markdown `[label](target)` links
        let mut rest = line;
        while let Some(mid) = rest.find("](") {
            let after_mid = &rest[mid + 2..];
            let Some(close) = after_mid.find(')') else {
                break;
            };
            let raw_target = after_mid[..close].trim();
            rest = &after_mid[close + 1..];
            if raw_target.is_empty()
                || raw_target.starts_with("http://")
                || raw_target.starts_with("https://")
                || raw_target.starts_with("mailto:")
                || raw_target.starts_with('#')
            {
                continue;
            }
            let target_no_anchor = raw_target
                .split_once('#')
                .map_or(raw_target, |(p, _)| p)
                .trim()
                .trim_start_matches("./");
            if !target_no_anchor.is_empty() {
                let normalized = target_no_anchor.replace('\\', "/");
                if !links.contains(&normalized) {
                    links.push(normalized);
                }
            }
        }

        // Bracketed cross-links `[[target|label]]`
        let mut w_rest = line;
        while let Some(open) = w_rest.find("[[") {
            let after_open = &w_rest[open + 2..];
            let Some(close) = after_open.find("]]") else {
                break;
            };
            let raw_inner = &after_open[..close];
            w_rest = &after_open[close + 2..];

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
            } else if text.eq_ignore_ascii_case(needle) {
                capturing_level = Some(level);
                collected.push(line);
            }
        } else if capturing_level.is_some() {
            collected.push(line);
        }
    }

    capturing_level.map(|_| collected.join("\n").trim().to_string())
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
    use tempfile::TempDir;

    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    ))]
    #[test]
    fn unix_o_nofollow_matches_platform_abi() {
        #[cfg(target_os = "macos")]
        assert_eq!(UNIX_O_NOFOLLOW, 0x0100);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        assert_eq!(UNIX_O_NOFOLLOW, 0x0002_0000);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert_eq!(UNIX_O_NOFOLLOW, 0x0000_8000);
    }

    #[test]
    fn indexes_markdown_docs_excludes_projection_dir_and_confines_inbox_writes() -> CoreResult<()> {
        let tmp = TempDir::new()?;
        let root = tmp.path();
        fs::create_dir_all(root.join("recipes"))?;
        fs::create_dir_all(root.join("health"))?;
        fs::create_dir_all(root.join("_inbox"))?;
        fs::create_dir_all(root.join("_agent/entries"))?;
        fs::create_dir_all(root.join("_templates"))?;
        fs::create_dir_all(root.join(".hidden"))?;

        fs::write(
            root.join("recipes/sweet-potato-cookies.md"),
            "---\ntags:\n  - recipe\n  - baking\n---\n\n# Sweet Potato Cookies\n\n## Ingredients\n\nRolled oats and roasted sweet potato puree.\n\n## Notes\n\nPairs well with [Nutrition Strategy](health/nutrition.md).\n",
        )?;
        fs::write(
            root.join("health/nutrition.md"),
            "---\ntags: [health]\n---\n\n# Nutrition Strategy\n\nWhole-food meals and fermented staples.\n",
        )?;
        fs::write(
            root.join("_agent/entries/projected.md"),
            "# Projected Entry\n",
        )?;
        fs::write(root.join("_templates/template.md"), "# Ignored Template\n")?;
        fs::write(root.join(".hidden/secret.md"), "# Ignored Hidden\n")?;

        let store = KnowledgeStore::open_in_memory()?;
        let cfg = DocsConfig::default();
        let report = store.index_docs_directory(root, &cfg, Some("_agent"))?;
        assert_eq!(report.total_markdown_files, 2);
        assert_eq!(report.indexed_files, 2);
        assert_eq!(report.total_chunks, 3);

        let second = store.index_docs_directory(root, &cfg, Some("_agent"))?;
        assert_eq!(second.unchanged_files, 2);
        assert_eq!(second.indexed_files, 0);

        let hits = store.query_docs_hybrid(&DocsHybridQuery {
            query: "sweet potato oats".to_string(),
            limit: 5,
            ..DocsHybridQuery::default()
        })?;
        assert!(!hits.is_empty());
        assert_eq!(hits[0].rel_path, "recipes/sweet-potato-cookies.md");

        let nutrition = store.read_docs_note(root, "health/nutrition.md", None, None)?;
        assert_eq!(
            nutrition.backlinks,
            vec!["recipes/sweet-potato-cookies.md".to_string()]
        );

        #[cfg(unix)]
        {
            let link_path = root.join("recipes/sneaky.md");
            std::os::unix::fs::symlink(root.join(".hidden/secret.md"), &link_path)?;
            let symlink_res = store.read_docs_note(root, "recipes/sneaky.md", None, None);
            assert!(
                matches!(symlink_res, Err(CoreError::PermissionDenied(_))),
                "read_docs_note must refuse symlinks pointing to hidden dirs"
            );
        }

        let ex_res = store.read_docs_note_with_excludes(
            root,
            "_templates/template.md",
            None,
            None,
            &cfg.exclude_dirs,
        );
        assert!(matches!(ex_res, Err(CoreError::PermissionDenied(_))));

        // Guarded write blocks human folders
        let blocked = write_doc_note_guarded(
            root,
            &cfg,
            Some("_agent"),
            "recipes/hacked.md",
            "# Nope",
            DocsWriteMode::CreateNew,
        );
        assert!(matches!(blocked, Err(CoreError::PermissionDenied(_))));

        // Inbox write strictly refuses writing into the projection dir (`_agent/entries/...`)
        let blocked_proj = write_doc_inbox_guarded(
            root,
            &cfg,
            Some("_agent"),
            "_agent/entries/forged.md",
            "# Forged",
            false,
        );
        assert!(matches!(blocked_proj, Err(CoreError::PermissionDenied(_))));

        // Guarded inbox write allows `_inbox/` and avoids clobbering existing files
        let first_inbox =
            write_doc_inbox_guarded(root, &cfg, Some("_agent"), "capture", "# Idea 1", false)?;
        assert_eq!(first_inbox.rel_path, "_inbox/capture.md");
        let second_inbox =
            write_doc_inbox_guarded(root, &cfg, Some("_agent"), "capture", "# Idea 2", false)?;
        assert_eq!(second_inbox.rel_path, "_inbox/capture-2.md");

        // Case-insensitive projection overlap is rejected even if configured writable.
        let mut permissive_cfg = DocsConfig::default();
        permissive_cfg.writable_dirs.push("_Agent".to_string());
        let ci_blocked = write_doc_note_guarded(
            root,
            &permissive_cfg,
            Some("_agent"),
            "_Agent/forged.md",
            "# Forged",
            DocsWriteMode::CreateNew,
        );
        assert!(matches!(ci_blocked, Err(CoreError::PermissionDenied(_))));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            // Directory symlink aliasing managed projection directory must be rejected.
            symlink(root.join("_agent"), root.join("_inbox/alias-agent"))?;
            let dir_sym_blocked = write_doc_inbox_guarded(
                root,
                &cfg,
                Some("_agent"),
                "_inbox/alias-agent/forged.md",
                "# Forged",
                false,
            );
            assert!(matches!(
                dir_sym_blocked,
                Err(CoreError::PermissionDenied(_))
            ));

            // Final-component symlink pointing outside workspace must be rejected on Append.
            let outside_dir = TempDir::new()?;
            let outside_file = outside_dir.path().join("external.md");
            fs::write(&outside_file, "initial external content\n")?;
            symlink(&outside_file, root.join("_inbox/escape-link.md"))?;
            let file_sym_blocked = write_doc_inbox_guarded(
                root,
                &cfg,
                Some("_agent"),
                "_inbox/escape-link.md",
                "appended payload",
                true,
            );
            assert!(matches!(
                file_sym_blocked,
                Err(CoreError::PermissionDenied(_))
            ));
            assert_eq!(
                fs::read_to_string(&outside_file)?,
                "initial external content\n"
            );

            // R2-M5: Directory symlink pointing to workspace ancestor must terminate cleanly without looping.
            symlink(root, root.join("recipes/loop-back"))?;
            let cycle_rep = store.index_docs_directory(root, &cfg, Some("_agent"))?;
            assert_eq!(cycle_rep.total_markdown_files, 4);
        }

        Ok(())
    }
}
