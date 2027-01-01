use super::*;

impl KnowledgeStore {
    pub fn active_embed_model(&self) -> CoreResult<Option<String>> {
        self.get_meta("active_embed_model")
    }

    /// Sets `active_embed_model`, returning `EmbedModelChangedWarning` if switching away from a prior model.
    pub fn set_active_embed_model(
        &self,
        model_id: &str,
    ) -> CoreResult<Option<EmbedModelChangedWarning>> {
        let trimmed = model_id.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidArgument(
                "embedding model_id cannot be empty".to_string(),
            ));
        }
        let previous = self.active_embed_model()?;
        self.set_meta("active_embed_model", trimmed)?;

        match previous {
            Some(prev) if prev != trimmed => {
                let entries_needing_reindex = self.count_entries_missing_embeddings(trimmed)?;
                Ok(Some(EmbedModelChangedWarning {
                    previous: prev,
                    current: trimmed.to_string(),
                    entries_needing_reindex,
                }))
            }
            _ => Ok(None),
        }
    }

    pub fn count_entries_missing_embeddings(&self, model_id: &str) -> CoreResult<usize> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*)
             FROM entries e
             LEFT JOIN embeddings emb
               ON emb.entry_id = e.id
              AND emb.model_id = ?1
              AND emb.content_hash = e.content_hash
             WHERE e.status = 'active' AND emb.entry_id IS NULL",
            params![model_id],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    pub fn entries_missing_embeddings(&self, model_id: &str) -> CoreResult<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT e.id, e.scope_kind, e.scope_id, e.kind, e.status, e.authority,
                    e.title, e.body, e.source_quote, e.rule_effect, e.always_include,
                    e.tags_json, e.anchors_json, e.links_json, e.supersedes_id,
                    e.open_decision, e.created_at, e.updated_at, e.freeze_paths, e.release_when
             FROM entries e
             LEFT JOIN embeddings emb
               ON emb.entry_id = e.id
              AND emb.model_id = ?1
              AND emb.content_hash = e.content_hash
             WHERE e.status = 'active' AND emb.entry_id IS NULL
             ORDER BY e.id ASC",
        )?;
        let rows = stmt.query_map(params![model_id], row_to_entry)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(CoreError::from)
    }

    pub fn upsert_embedding(
        &self,
        entry_id: &str,
        model_id: &str,
        vector: &[f32],
    ) -> CoreResult<Option<EmbedModelChangedWarning>> {
        if vector.is_empty() {
            return Err(CoreError::InvalidArgument(
                "embedding vector cannot be empty".to_string(),
            ));
        }

        let content_hash: String = self
            .conn
            .query_row(
                "SELECT content_hash FROM entries WHERE id = ?1",
                params![entry_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| CoreError::EntryNotFound(entry_id.to_string()))?;

        let blob = encode_f32_le(vector);
        let ts = next_timestamp_rfc3339();
        let dim = i64::try_from(vector.len()).unwrap_or(0);

        self.conn.execute(
            "INSERT INTO embeddings (entry_id, model_id, dim, content_hash, vec_blob, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(entry_id, model_id) DO UPDATE SET
                 dim = excluded.dim,
                 content_hash = excluded.content_hash,
                 vec_blob = excluded.vec_blob,
                 updated_at = excluded.updated_at",
            params![entry_id, model_id, dim, content_hash, blob, ts],
        )?;

        self.set_active_embed_model(model_id)
    }

    pub fn get_embedding(&self, entry_id: &str, model_id: &str) -> CoreResult<Option<Vec<f32>>> {
        let row = self
            .conn
            .query_row(
                "SELECT dim, vec_blob FROM embeddings WHERE entry_id = ?1 AND model_id = ?2",
                params![entry_id, model_id],
                |r| Ok((r.get::<usize>(0)?, r.get::<Vec<u8>>(1)?)),
            )
            .optional()?;

        Ok(row.and_then(|(dim, blob)| decode_f32_le(dim, &blob)))
    }

    pub fn query_hybrid(&self, query: &HybridQuery) -> CoreResult<Vec<ScoredEntry>> {
        let active_entries = self.list_active_entries()?;
        let effective_lenses = if query.configured_lenses.is_empty() {
            &self.configured_lenses
        } else {
            &query.configured_lenses
        };

        let (_, lens_candidates) = infer_and_apply_lens(
            &active_entries,
            effective_lenses,
            &query.query,
            &query.touched_files,
        );

        let fts_ranks = self.query_fts_ranks(&query.query)?;
        let vec_scores = match query.query_embedding.as_deref() {
            Some(q_vec) if !q_vec.is_empty() => self.compute_vector_similarities(q_vec)?,
            _ => HashMap::new(),
        };

        let mut vec_ranked_ids: Vec<(&String, f64)> = vec_scores
            .iter()
            .filter(|(_, sim)| **sim > 0.0)
            .map(|(id, sim)| (id, *sim))
            .collect();
        vec_ranked_ids.sort_by(|a, b| b.1.total_cmp(&a.1));
        let vec_ranks: HashMap<&str, usize> = vec_ranked_ids
            .iter()
            .enumerate()
            .map(|(idx, (id, _))| (id.as_str(), idx))
            .collect();

        let has_search_terms = !fts_sanitize_tokens(&query.query).is_empty()
            || query
                .query_embedding
                .as_ref()
                .is_some_and(|v| !v.is_empty());

        let mut scored = Vec::new();
        for (entry, lens_boost) in lens_candidates {
            if !query.include_drifted && entry.anchors.iter().any(|a| a.drifted) {
                continue;
            }

            let fts_rank = fts_ranks.get(entry.id.as_str()).copied();
            let vec_sim = vec_scores.get(entry.id.as_str()).copied();
            let vec_rank = vec_ranks.get(entry.id.as_str()).copied();

            if has_search_terms
                && fts_rank.is_none()
                && vec_sim.unwrap_or(0.0) < 0.15
                && lens_boost <= 0.0
                && !entry.always_include
            {
                continue;
            }

            let rrf_fts = fts_rank.map_or(0.0, |r| 1.0 / (60.0 + (r + 1) as f64));
            let rrf_vec = vec_rank.map_or(0.0, |r| 1.0 / (60.0 + (r + 1) as f64))
                + vec_sim.map_or(0.0, |s| s.max(0.0) * 0.015);
            let lens_component = lens_boost * 0.015;
            let auth_component = f64::from(entry.authority.rank_weight()) * 0.0025;
            let scope_component = f64::from(entry.scope.kind.precedence_rank()) * 0.001;
            let always_component = if entry.always_include { 0.005 } else { 0.0 };

            let total_score = rrf_fts
                + rrf_vec
                + lens_component
                + auth_component
                + scope_component
                + always_component;

            scored.push(ScoredEntry {
                entry,
                score: total_score,
                fts_rank,
                vector_similarity: vec_sim,
                lens_boost,
            });
        }

        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.entry.id.cmp(&b.entry.id))
        });

        let cap = if query.limit == 0 { 50 } else { query.limit };
        scored.truncate(cap);
        Ok(scored)
    }

    fn query_fts_ranks(&self, raw_query: &str) -> CoreResult<HashMap<String, usize>> {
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
            "SELECT f.id
             FROM entry_fts f
             JOIN entries e ON e.id = f.id
             WHERE entry_fts MATCH ?1 AND e.status = 'active'
             ORDER BY bm25(entry_fts, 3.0, 1.0, 2.0) ASC, f.id ASC
             LIMIT 200",
        )?;
        let rows = stmt.query_map(params![match_expr], |r| r.get::<String>(0))?;
        let mut ranks = HashMap::new();
        for (idx, row) in rows.enumerate() {
            ranks.insert(row?, idx);
        }
        Ok(ranks)
    }

    fn compute_vector_similarities(&self, query_vec: &[f32]) -> CoreResult<HashMap<String, f64>> {
        let model_id = if let Some(m) = self.active_embed_model()? {
            m
        } else {
            let fallback: Option<String> = self
                .conn
                .query_row("SELECT model_id FROM embeddings LIMIT 1", [], |r| r.get(0))
                .optional()?;
            let Some(m) = fallback else {
                return Ok(HashMap::new());
            };
            m
        };

        let mut stmt = self.conn.prepare(
            "SELECT emb.entry_id, emb.dim, emb.vec_blob
             FROM embeddings emb
             JOIN entries e ON e.id = emb.entry_id
             WHERE emb.model_id = ?1 AND e.status = 'active'",
        )?;
        let mut rows = stmt.query(params![model_id])?;
        let mut sims = HashMap::new();
        while let Some(row) = rows.next()? {
            let entry_id: String = row.get(0)?;
            let dim: usize = row.get(1)?;
            let blob: Vec<u8> = row.get(2)?;
            if let Some(vec) = decode_f32_le(dim, &blob)
                && let Some(sim) = cosine_similarity(query_vec, &vec)
            {
                sims.insert(entry_id, sim);
            }
        }
        Ok(sims)
    }
}

pub(crate) fn fts_sanitize_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in raw.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            if cur.len() >= 2
                && !matches!(cur.as_str(), "and" | "or" | "not" | "near")
                && !tokens.contains(&cur)
            {
                tokens.push(cur.clone());
            }
            cur.clear();
        }
    }
    if cur.len() >= 2
        && !matches!(cur.as_str(), "and" | "or" | "not" | "near")
        && !tokens.contains(&cur)
    {
        tokens.push(cur);
    }
    tokens
}

pub(super) fn tokenize_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            current.push(ch);
        } else if !current.is_empty() {
            let trimmed = current.trim_matches('-').to_string();
            if !trimmed.is_empty() && !words.contains(&trimmed) {
                words.push(trimmed);
            }
            current.clear();
        }
    }
    if !current.is_empty() {
        let trimmed = current.trim_matches('-').to_string();
        if !trimmed.is_empty() && !words.contains(&trimmed) {
            words.push(trimmed);
        }
    }
    words
}

pub(crate) fn encode_f32_le(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

pub(crate) fn decode_f32_le(dim: usize, blob: &[u8]) -> Option<Vec<f32>> {
    if blob.len() != dim.checked_mul(4)? {
        return None;
    }
    let mut out = Vec::with_capacity(dim);
    let (chunks, _) = blob.as_chunks::<4>();
    for &arr in chunks {
        out.push(f32::from_le_bytes(arr));
    }
    Some(out)
}

pub(crate) fn cosine_similarity(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= 1e-12 {
        return None;
    }
    Some(dot / denom)
}

/// Lightweight projection of active local entries used to detect shadowed global entries
/// without deserializing full entry bodies, anchors, links, or source quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalShadowKey {
    pub id: String,
    pub kind: EntryKind,
    pub normalized_title: String,
    pub supersedes_id: Option<String>,
    pub tags_lower: Vec<String>,
}

impl LocalShadowKey {
    pub fn from_entry(entry: &Entry) -> Self {
        Self {
            id: entry.id.clone(),
            kind: entry.kind,
            normalized_title: normalize_shadow_title(&entry.title),
            supersedes_id: entry.supersedes_id.clone(),
            tags_lower: entry.tags.iter().map(|t| t.to_ascii_lowercase()).collect(),
        }
    }
}

/// Returns `true` when `global_entry` is explicitly overridden or shadowed by any pre-projected
/// `LocalShadowKey`.
pub fn is_global_entry_shadowed_by_keys(
    global_entry: &Entry,
    local_keys: &[LocalShadowKey],
) -> bool {
    let g_title = normalize_shadow_title(&global_entry.title);
    let override_tag = format!("overrides:{}", global_entry.id.to_ascii_lowercase());
    local_keys.iter().any(|local| {
        if local.id == global_entry.id {
            return true;
        }
        if local.supersedes_id.as_deref() == Some(global_entry.id.as_str()) {
            return true;
        }
        if local.tags_lower.iter().any(|t| t == &override_tag) {
            return true;
        }
        local.kind == global_entry.kind && !g_title.is_empty() && local.normalized_title == g_title
    })
}

/// Returns `true` when `global_entry` is explicitly overridden or shadowed by an active local entry
/// (same ID, `supersedes_id` pointer, `overrides:<id>` tag, or identical normalized `(kind, title)`).
pub fn is_global_entry_shadowed_by_local(global_entry: &Entry, local_entries: &[Entry]) -> bool {
    let g_title = normalize_shadow_title(&global_entry.title);
    let override_tag = format!("overrides:{}", global_entry.id.to_ascii_lowercase());
    local_entries.iter().any(|local| {
        if local.id == global_entry.id {
            return true;
        }
        if local.supersedes_id.as_deref() == Some(global_entry.id.as_str()) {
            return true;
        }
        if local
            .tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&override_tag))
        {
            return true;
        }
        local.kind == global_entry.kind
            && !g_title.is_empty()
            && normalize_shadow_title(&local.title) == g_title
    })
}

pub(super) fn normalize_shadow_title(raw: &str) -> String {
    raw.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Merges local project hits, damped global user hits, and optional damped sibling-project hits
/// while deduplicating IDs and suppressing global entries shadowed by active local entries.
pub fn merge_scoped_hits(
    local_hits: Vec<ScoredEntry>,
    local_active_entries: &[Entry],
    global_hits: Vec<ScoredEntry>,
    global_damping: f64,
    sibling_hits: Vec<ScoredEntry>,
    sibling_damping: f64,
    limit: usize,
) -> Vec<ScoredEntry> {
    let g_mult = global_damping.clamp(0.10, 0.95);
    let s_mult = sibling_damping.clamp(0.10, 0.90);

    let mut seen_keys: BTreeSet<(String, String)> = BTreeSet::new();
    let mut merged = Vec::with_capacity(local_hits.len() + global_hits.len() + sibling_hits.len());

    for hit in local_hits {
        let key = (hit.entry.scope.id.clone(), hit.entry.id.clone());
        if seen_keys.insert(key) {
            merged.push(hit);
        }
    }

    for mut hit in global_hits {
        if is_global_entry_shadowed_by_local(&hit.entry, local_active_entries) {
            continue;
        }
        hit.score *= g_mult;
        let key = (hit.entry.scope.id.clone(), hit.entry.id.clone());
        if seen_keys.insert(key) {
            merged.push(hit);
        }
    }

    for mut hit in sibling_hits {
        hit.score *= s_mult;
        let key = (hit.entry.scope.id.clone(), hit.entry.id.clone());
        if seen_keys.insert(key) {
            merged.push(hit);
        }
    }

    merged.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| {
                b.entry
                    .scope
                    .kind
                    .precedence_rank()
                    .cmp(&a.entry.scope.kind.precedence_rank())
            })
            .then_with(|| a.entry.id.cmp(&b.entry.id))
    });

    if limit > 0 {
        merged.truncate(limit);
    }
    merged
}
