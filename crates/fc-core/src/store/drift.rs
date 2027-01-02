use super::*;

impl KnowledgeStore {
    pub fn refresh_anchors(&self, entry_id: &str, repo_root: &Path) -> CoreResult<Entry> {
        let mut entry = self
            .get_entry(entry_id)?
            .ok_or_else(|| CoreError::EntryNotFound(entry_id.to_string()))?;
        if entry.status != EntryStatus::Active {
            return Err(CoreError::InvalidArgument(format!(
                "cannot refresh anchors on non-active entry '{entry_id}' (status={})",
                entry.status.as_str()
            )));
        }

        let prev_updated_at = entry.updated_at.clone();
        let head_sha = current_head_sha(repo_root);
        for anchor in &mut entry.anchors {
            match anchor.kind {
                AnchorKind::Commit => {
                    let check = check_anchor_drift(repo_root, anchor);
                    anchor.drifted = check.is_drifted();
                    anchor.drift_kind = check.to_drift_kind();
                }
                AnchorKind::File | AnchorKind::Symbol => {
                    let rel = normalize_rel_path(&anchor.path);
                    let full = repo_root.join(&rel);
                    if !full.is_file() {
                        anchor.drifted = true;
                        anchor.drift_kind = Some(crate::types::AnchorDriftKind::FileMissing);
                        continue;
                    }
                    if anchor.kind == AnchorKind::Symbol || anchor.symbol.is_some() {
                        let Ok(content) = fs_err::read_to_string(&full) else {
                            anchor.drifted = true;
                            anchor.drift_kind = Some(crate::types::AnchorDriftKind::FileMissing);
                            continue;
                        };
                        let symbols = extract_symbols(&rel, &content);
                        let found = anchor
                            .symbol
                            .as_deref()
                            .is_some_and(|sym| symbols.iter().any(|s| s == sym));
                        if !found {
                            anchor.drifted = true;
                            anchor.drift_kind = Some(crate::types::AnchorDriftKind::SymbolMissing);
                            continue;
                        }
                    }
                    if let Some(ref sha) = head_sha {
                        anchor.commit_sha = Some(sha.clone());
                    }
                    anchor.drifted = false;
                    anchor.drift_kind = None;
                }
            }
        }
        let new_updated_at = next_timestamp_after([prev_updated_at.as_str()]);
        let anchors_json = serde_json::to_string(&entry.anchors)?;

        let tx = self.savepoint()?;
        let updated = tx.execute(
            "UPDATE entries
             SET anchors_json = ?1, updated_at = ?2
             WHERE id = ?3 AND status = 'active' AND updated_at = ?4",
            params![anchors_json, new_updated_at, entry_id, prev_updated_at],
        )?;
        if updated != 1 {
            return Err(CoreError::InvalidArgument(format!(
                "concurrent modification detected while refreshing anchors for entry '{entry_id}'"
            )));
        }
        tx.commit()?;
        entry.updated_at = new_updated_at;
        Ok(entry)
    }

    /// Mechanically updates ONLY `anchors` (and `updated_at`) on an existing active entry,
    /// preserving `title`, `body`, `authority`, `rule_effect`, `source_quote`, `always_include`,
    /// `open_decision`, `tags`, `links`, and `created_at` completely untouched — works on
    /// `human_decided` entries without mutating `source_quote`, and uses a targeted version-checked
    /// SQL update inside a savepoint so concurrent withdrawals or policy edits can never be
    /// overwritten or resurrected.
    pub fn reanchor_entry(&self, id: &str, anchors: Vec<Anchor>) -> CoreResult<Entry> {
        self.reanchor_entry_for_caller(id, anchors, false)
    }

    /// Transactional savepoint-guarded re-anchor entrypoint. Loads the active entry INSIDE the
    /// savepoint, enforces `[fc_monotonic_policy]` for agent callers on `human_decided`
    /// `Block`/`Verify` guardrails (closing any TOCTOU window between read and write), and applies
    /// a version-checked `UPDATE` inside the exact same savepoint.
    pub fn reanchor_entry_for_caller(
        &self,
        id: &str,
        anchors: Vec<Anchor>,
        enforce_agent_monotonic_policy: bool,
    ) -> CoreResult<Entry> {
        let tx = self.savepoint()?;
        let mut entry = tx
            .query_row(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE id = ?1",
                params![id],
                row_to_entry,
            )
            .optional()?
            .ok_or_else(|| CoreError::EntryNotFound(id.to_string()))?;

        if entry.status != EntryStatus::Active {
            return Err(CoreError::InvalidArgument(format!(
                "cannot reanchor non-active entry '{id}' (status={})",
                entry.status.as_str()
            )));
        }

        if enforce_agent_monotonic_policy && entry.is_locked_guardrail() {
            let existing_paths = normalized_anchor_path_set(&entry.anchors);
            let new_paths = normalized_anchor_path_set(&anchors);
            if entry.anchors.is_empty() || existing_paths.is_empty() {
                return Err(CoreError::InvalidArgument(format!(
                    "[fc_monotonic_policy] Refused narrowing unanchored global `{}` `{}` guardrail '{id}' via mechanical `reanchor`: agents cannot narrow guardrail enforcement scope without human approval. Use human-authorized `supersede` or open a decision via `fc_batch({{ decision: {{ action: 'open', ... }} }})`.",
                    entry.authority.as_str(),
                    entry.rule_effect.as_str()
                )));
            }
            let introduces_unscoped_commit = anchors.iter().any(|a| a.kind == AnchorKind::Commit)
                && !entry.anchors.iter().any(|a| a.kind == AnchorKind::Commit);
            if new_paths != existing_paths || introduces_unscoped_commit {
                let old_list = existing_paths.into_iter().collect::<Vec<_>>().join(", ");
                let new_list = new_paths.into_iter().collect::<Vec<_>>().join(", ");
                return Err(CoreError::InvalidArgument(format!(
                    "[fc_monotonic_policy] Refused changing guarded path scope on `{}` `{}` guardrail '{id}' via mechanical `reanchor` (existing paths: [{old_list}], requested paths: [{new_list}]): only same-path SHA/symbol re-pinning is permitted. Use human-authorized `supersede` or open a decision via `fc_batch({{ decision: {{ action: 'open', ... }} }})`.",
                    entry.authority.as_str(),
                    entry.rule_effect.as_str()
                )));
            }
        }

        let prev_updated_at = entry.updated_at.clone();
        let new_updated_at = next_timestamp_after([prev_updated_at.as_str()]);
        let anchors_json = serde_json::to_string(&anchors)?;

        let updated = tx.execute(
            "UPDATE entries
             SET anchors_json = ?1, updated_at = ?2
             WHERE id = ?3 AND status = 'active' AND updated_at = ?4",
            params![anchors_json, new_updated_at, id, prev_updated_at],
        )?;
        if updated != 1 {
            return Err(CoreError::InvalidArgument(format!(
                "concurrent modification detected while reanchoring entry '{id}'"
            )));
        }
        tx.commit()?;

        entry.anchors = anchors;
        entry.updated_at = new_updated_at;
        Ok(entry)
    }

    /// Clears stale `conflicts_with:<retired_id>` (and any orphaned inactive `conflicts_with:*`)
    /// tags from surviving active entries inside a savepoint so consolidation and retirement paths
    /// share identical contradiction cleanup semantics.
    pub fn clear_contradictions_for_retired_entry(&self, retired_id: &str) -> CoreResult<()> {
        let tx = self.savepoint()?;
        clear_contradictions_referencing_in_tx(&tx, retired_id)?;
        tx.commit()?;
        Ok(())
    }

    pub fn mark_drifted_anchors(&self, repo_root: &Path) -> CoreResult<Vec<DriftedAnchorReport>> {
        self.mark_drifted_anchors_impl(repo_root, None, true)
            .map(|(reports, _)| reports)
    }

    /// Fast hook/status anchor drift check: skips heavy per-file `git diff` excerpt formatting
    /// while preserving exact drift detection and `(HEAD, old_sha)` memoization.
    pub fn mark_drifted_anchors_fast(
        &self,
        repo_root: &Path,
    ) -> CoreResult<Vec<DriftedAnchorReport>> {
        self.mark_drifted_anchors_impl(repo_root, None, false)
            .map(|(reports, _)| reports)
    }

    /// Fast anchor drift check returning `(reports, any_row_changed)` so callers know whether
    /// any DB entry's `drifted` flag actually transitioned vs already being marked drifted.
    pub fn mark_drifted_anchors_fast_with_changed(
        &self,
        repo_root: &Path,
    ) -> CoreResult<(Vec<DriftedAnchorReport>, bool)> {
        self.mark_drifted_anchors_impl(repo_root, None, false)
    }

    /// File-scoped anchor drift check for `PostToolUse` file edits: inspects ONLY anchors matching
    /// `only_paths` (skipping unrelated anchors and avoiding SQLite/Git work when no entry anchors
    /// the edited file). Passing an empty slice returns `Ok(Vec::new())` rather than silently
    /// widening into a full-repo scan (call `mark_drifted_anchors_fast` for explicit full scans).
    pub fn mark_drifted_anchors_for_paths(
        &self,
        repo_root: &Path,
        only_paths: &[String],
    ) -> CoreResult<Vec<DriftedAnchorReport>> {
        if only_paths.is_empty() {
            return Ok(Vec::new());
        }
        self.mark_drifted_anchors_impl(repo_root, Some(only_paths), false)
            .map(|(reports, _)| reports)
    }

    fn mark_drifted_anchors_impl(
        &self,
        repo_root: &Path,
        only_paths: Option<&[String]>,
        include_diff_excerpts: bool,
    ) -> CoreResult<(Vec<DriftedAnchorReport>, bool)> {
        const META_ANCHOR_CACHE: &str = "anchor_drift_head_cache_v1";

        #[derive(Debug, Default, Serialize, Deserialize)]
        struct AnchorDriftHeadCache {
            head_sha: String,
            changed_by_old_sha: BTreeMap<String, Option<Vec<String>>>,
            commit_exists_map: BTreeMap<String, bool>,
        }

        struct DriftAnchorUpdate {
            id: String,
            prev_updated_at: String,
            new_updated_at: String,
            anchors_json: String,
        }

        let entries = self.list_active_entries()?;
        let normalized_filter: Option<BTreeSet<String>> = only_paths.map(|paths| {
            paths
                .iter()
                .map(|p| normalize_rel_path(p))
                .filter(|p| !p.is_empty())
                .collect()
        });

        let mut relevant_indices = Vec::new();
        for (idx, entry) in entries.iter().enumerate() {
            if entry.anchors.is_empty() {
                continue;
            }
            if let Some(ref filter) = normalized_filter {
                let any_match = entry.anchors.iter().any(|a| {
                    a.kind != AnchorKind::Commit && filter.contains(&normalize_rel_path(&a.path))
                });
                if !any_match {
                    continue;
                }
            }
            relevant_indices.push(idx);
        }

        if relevant_indices.is_empty() {
            return Ok((Vec::new(), false));
        }

        let head_sha = current_head_sha(repo_root);
        let mut head_cache: AnchorDriftHeadCache = if let Some(ref cur_head) = head_sha {
            self.get_meta(META_ANCHOR_CACHE)?
                .and_then(|raw| serde_json::from_str::<AnchorDriftHeadCache>(&raw).ok())
                .filter(|c| c.head_sha == *cur_head)
                .unwrap_or_else(|| AnchorDriftHeadCache {
                    head_sha: cur_head.clone(),
                    changed_by_old_sha: BTreeMap::new(),
                    commit_exists_map: BTreeMap::new(),
                })
        } else {
            AnchorDriftHeadCache::default()
        };
        let mut cache_dirty = false;

        let mut file_exists_cache: HashMap<String, bool> = HashMap::new();
        let mut symbols_cache: HashMap<String, Option<Vec<String>>> = HashMap::new();

        let mut reports = Vec::new();
        let mut modified_entries: Vec<DriftAnchorUpdate> = Vec::new();

        for idx in relevant_indices {
            let mut entry = entries[idx].clone();
            let prev_updated_at = entry.updated_at.clone();
            let mut changed = false;
            let mut newly_drifted = false;

            for anchor in &mut entry.anchors {
                if let Some(ref filter) = normalized_filter
                    && (anchor.kind == AnchorKind::Commit
                        || !filter.contains(&normalize_rel_path(&anchor.path)))
                {
                    continue;
                }

                let res = if anchor.kind == AnchorKind::Commit {
                    let target_sha = anchor
                        .commit_sha
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(anchor.path.as_str());
                    if target_sha.is_empty() {
                        DriftCheckResult::Valid
                    } else {
                        let exists =
                            if let Some(&cached) = head_cache.commit_exists_map.get(target_sha) {
                                cached
                            } else {
                                let ok = git_commit_exists(repo_root, target_sha);
                                if head_sha.is_some() {
                                    head_cache
                                        .commit_exists_map
                                        .insert(target_sha.to_string(), ok);
                                    cache_dirty = true;
                                }
                                ok
                            };
                        if exists {
                            DriftCheckResult::Valid
                        } else {
                            DriftCheckResult::FileModifiedSinceCommit {
                                old_sha: target_sha.to_string(),
                                current_sha: head_sha.clone().unwrap_or_default(),
                                diff_excerpt: "<anchored commit missing>".to_string(),
                            }
                        }
                    }
                } else {
                    let rel_path = normalize_rel_path(&anchor.path);
                    let needs_symbols =
                        anchor.kind == AnchorKind::Symbol || anchor.symbol.is_some();

                    let mut check_res = DriftCheckResult::Valid;
                    if needs_symbols {
                        let syms_opt = symbols_cache.entry(rel_path.clone()).or_insert_with(|| {
                            read_jailed_workspace_file(repo_root, &rel_path)
                                .map(|content| extract_symbols(&rel_path, &content))
                        });
                        match syms_opt {
                            None => check_res = DriftCheckResult::FileMissing,
                            Some(extracted) => {
                                let expected = anchor
                                    .symbol
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                match expected {
                                    None => check_res = DriftCheckResult::SymbolMissing,
                                    Some(sym) if !anchor_symbol_matches(extracted, sym) => {
                                        check_res = DriftCheckResult::SymbolMissing;
                                    }
                                    Some(_) => {}
                                }
                            }
                        }
                    } else {
                        let exists = *file_exists_cache
                            .entry(rel_path.clone())
                            .or_insert_with(|| jailed_workspace_file_exists(repo_root, &rel_path));
                        if !exists {
                            check_res = DriftCheckResult::FileMissing;
                        }
                    }

                    if !check_res.is_drifted()
                        && let Some(old_sha) = anchor
                            .commit_sha
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        && let Some(ref cur_head) = head_sha
                        && old_sha != cur_head
                    {
                        let changed_list_opt = if let Some(cached) =
                            head_cache.changed_by_old_sha.get(old_sha)
                        {
                            cached.clone()
                        } else {
                            let computed = git_changed_files_since(repo_root, old_sha, cur_head)
                                .map(|set| set.into_iter().collect::<Vec<_>>());
                            head_cache
                                .changed_by_old_sha
                                .insert(old_sha.to_string(), computed.clone());
                            cache_dirty = true;
                            computed
                        };

                        match changed_list_opt {
                            None => {
                                check_res = DriftCheckResult::FileModifiedSinceCommit {
                                    old_sha: old_sha.to_string(),
                                    current_sha: cur_head.clone(),
                                    diff_excerpt:
                                        "<unable to compute git diff from anchored commit>"
                                            .to_string(),
                                };
                            }
                            Some(changed_files) => {
                                if changed_files.binary_search(&rel_path).is_ok() {
                                    let excerpt = if include_diff_excerpts {
                                        git_diff_excerpt_for_path(repo_root, old_sha, &rel_path)
                                    } else {
                                        String::new()
                                    };
                                    check_res = DriftCheckResult::FileModifiedSinceCommit {
                                        old_sha: old_sha.to_string(),
                                        current_sha: cur_head.clone(),
                                        diff_excerpt: excerpt,
                                    };
                                }
                            }
                        }
                    }
                    check_res
                };

                let is_drifted = res.is_drifted();
                let next_drift_kind = res.to_drift_kind();
                if anchor.drifted != is_drifted || anchor.drift_kind != next_drift_kind {
                    changed = true;
                    if is_drifted {
                        newly_drifted = true;
                    }
                    anchor.drifted = is_drifted;
                    anchor.drift_kind = next_drift_kind;
                }
                if is_drifted {
                    reports.push(DriftedAnchorReport {
                        entry_id: entry.id.clone(),
                        anchor: anchor.clone(),
                        result: res,
                    });
                }
            }

            if changed {
                let _ = newly_drifted;
                let new_updated_at = next_timestamp_after([prev_updated_at.as_str()]);
                let anchors_json = serde_json::to_string(&entry.anchors)?;
                modified_entries.push(DriftAnchorUpdate {
                    id: entry.id,
                    prev_updated_at,
                    new_updated_at,
                    anchors_json,
                });
            }
        }

        let mut any_row_changed = false;
        if !modified_entries.is_empty() || (cache_dirty && head_sha.is_some()) {
            let tx = self.savepoint()?;
            let mut skipped_concurrent_ids: BTreeSet<String> = BTreeSet::new();
            for upd in &modified_entries {
                let updated = tx.execute(
                    "UPDATE entries
                     SET anchors_json = ?1, updated_at = ?2
                     WHERE id = ?3 AND status = 'active' AND updated_at = ?4",
                    params![
                        upd.anchors_json,
                        upd.new_updated_at,
                        upd.id,
                        upd.prev_updated_at,
                    ],
                )?;
                if updated == 0 {
                    skipped_concurrent_ids.insert(upd.id.clone());
                } else {
                    any_row_changed = true;
                }
            }
            if cache_dirty
                && head_sha.is_some()
                && let Ok(serialized) = serde_json::to_string(&head_cache)
            {
                tx.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![META_ANCHOR_CACHE, serialized],
                )?;
            }
            tx.commit()?;
            if !skipped_concurrent_ids.is_empty() {
                reports.retain(|r| !skipped_concurrent_ids.contains(&r.entry_id));
            }
        }

        Ok((reports, any_row_changed))
    }
}
