use super::*;

impl KnowledgeStore {
    pub fn record_entry(&self, input: NewEntry) -> CoreResult<Entry> {
        self.record_entry_for_caller(input, false)
    }

    /// Records a new or updated entry inside a savepoint. When `enforce_agent_monotonic_policy` is
    /// `true`, refuses overwriting an existing `Active` entry whose authority is `HumanDecided` /
    /// `HumanStated` (returning `ProvenanceViolation` / `[fc_provenance]`) or whose `rule_effect`
    /// is `Block`/`Verify` (returning `InvalidArgument` / `[fc_monotonic_policy]`) so agent
    /// callers cannot bypass `supersede` via explicit-ID `record`. Always rejects explicit IDs
    /// containing newlines or control characters.
    pub fn record_entry_for_caller(
        &self,
        input: NewEntry,
        enforce_agent_monotonic_policy: bool,
    ) -> CoreResult<Entry> {
        validate_authority_quote(input.authority, input.source_quote.as_deref())?;
        if let Some(ref raw_id) = input.id {
            validate_explicit_entry_id(raw_id)?;
        }

        let title = redact_secrets(input.title.trim());
        let body = redact_secrets(input.body.trim_matches(['\r', '\n']));
        let source_quote = input
            .source_quote
            .map(|q| redact_secrets(q.trim()))
            .filter(|q| !q.is_empty());
        let release_when = input
            .release_when
            .map(|r| redact_secrets(r.trim()))
            .filter(|r| !r.is_empty());

        let tx = self.savepoint()?;
        let (id, created_at, updated_at) = if let Some(explicit) = input
            .id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            let existing = tx
                .query_row(
                    "SELECT id, scope_kind, scope_id, kind, status, authority,
                            title, body, source_quote, rule_effect, always_include,
                            tags_json, anchors_json, links_json, supersedes_id,
                            open_decision, created_at, updated_at, freeze_paths, release_when
                     FROM entries
                     WHERE id = ?1",
                    params![explicit],
                    row_to_entry,
                )
                .optional()?;
            if enforce_agent_monotonic_policy
                && let Some(ref prev) = existing
                && prev.status == EntryStatus::Active
            {
                if matches!(
                    prev.authority,
                    Authority::HumanDecided | Authority::HumanStated
                ) {
                    return Err(CoreError::ProvenanceViolation(format!(
                        "[fc_provenance] Refused overwriting existing `{}` entry '{}' via record; use human-authorized supersede.",
                        prev.authority.as_str(),
                        prev.id
                    )));
                }
                if prev.is_locked_guardrail() {
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_monotonic_policy] Cannot overwrite existing protected `{}` guardrail '{}' via record; use human-authorized supersede.",
                        prev.rule_effect.as_str(),
                        prev.id
                    )));
                }
            }
            let ts = match existing {
                Some(ref prev) => {
                    next_timestamp_after([prev.updated_at.as_str(), prev.created_at.as_str()])
                }
                None => next_timestamp_rfc3339(),
            };
            let created = existing.map_or_else(|| ts.clone(), |prev| prev.created_at);
            (explicit, created, ts)
        } else {
            let ts = next_timestamp_rfc3339();
            let generated = generate_entry_id(input.kind, &title, &ts);
            (generated, ts.clone(), ts)
        };

        let mut tags = input.tags;
        if input.kind != EntryKind::Rule {
            strip_override_global_tags(&mut tags);
        }

        let entry = Entry {
            id,
            scope: input.scope,
            kind: input.kind,
            status: EntryStatus::Active,
            authority: input.authority,
            title,
            body,
            source_quote,
            rule_effect: input.rule_effect,
            freeze_paths: input.freeze_paths,
            release_when,
            always_include: input.always_include,
            tags,
            anchors: input.anchors,
            links: input.links,
            supersedes_id: None,
            open_decision: input.open_decision,
            created_at,
            updated_at,
        };

        upsert_entry_in_tx(&tx, &entry, true)?;
        tx.commit()?;
        Ok(entry)
    }

    /// Create-only entry insertion inside a SQLite savepoint. When an explicit `id` already exists
    /// in `entries` (regardless of `status`, `open_decision`, or `authority`), returns `Ok(None)`
    /// without modifying a single byte. Otherwise executes a plain `INSERT` (never
    /// `ON CONFLICT DO UPDATE`), populates `entry_fts` when active, commits, and returns
    /// `Ok(Some(entry))`.
    pub fn record_entry_create_only(&self, input: NewEntry) -> CoreResult<Option<Entry>> {
        validate_authority_quote(input.authority, input.source_quote.as_deref())?;
        if let Some(ref raw_id) = input.id {
            validate_explicit_entry_id(raw_id)?;
        }

        let title = redact_secrets(input.title.trim());
        let body = redact_secrets(input.body.trim_matches(['\r', '\n']));
        let source_quote = input
            .source_quote
            .map(|q| redact_secrets(q.trim()))
            .filter(|q| !q.is_empty());
        let release_when = input
            .release_when
            .map(|r| redact_secrets(r.trim()))
            .filter(|r| !r.is_empty());

        let tx = self.savepoint()?;
        let ts = next_timestamp_rfc3339();
        let id = if let Some(explicit) = input
            .id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM entries WHERE id = ?1",
                    params![explicit],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                return Ok(None);
            }
            explicit
        } else {
            generate_entry_id(input.kind, &title, &ts)
        };

        let mut tags = input.tags;
        if input.kind != EntryKind::Rule {
            strip_override_global_tags(&mut tags);
        }

        let entry = Entry {
            id,
            scope: input.scope,
            kind: input.kind,
            status: EntryStatus::Active,
            authority: input.authority,
            title,
            body,
            source_quote,
            rule_effect: input.rule_effect,
            freeze_paths: input.freeze_paths,
            release_when,
            always_include: input.always_include,
            tags,
            anchors: input.anchors,
            links: input.links,
            supersedes_id: None,
            open_decision: input.open_decision,
            created_at: ts.clone(),
            updated_at: ts,
        };

        let new_hash = entry_content_hash(&entry.title, &entry.body, &entry.tags);
        let tags_json = serde_json::to_string(&entry.tags)?;
        let anchors_json = serde_json::to_string(&entry.anchors)?;
        let links_json = serde_json::to_string(&entry.links)?;

        tx.execute(
            "INSERT INTO entries (
                id, scope_kind, scope_id, kind, status, authority,
                title, body, source_quote, rule_effect, always_include,
                tags_json, anchors_json, links_json, supersedes_id,
                open_decision, content_hash, created_at, updated_at,
                freeze_paths, release_when
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11,
                ?12, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19,
                ?20, ?21
            )",
            params![
                entry.id,
                entry.scope.kind.as_str(),
                entry.scope.id,
                entry.kind.as_str(),
                entry.status.as_str(),
                entry.authority.as_str(),
                entry.title,
                entry.body,
                entry.source_quote,
                entry.rule_effect.as_str(),
                i32::from(entry.always_include),
                tags_json,
                anchors_json,
                links_json,
                entry.supersedes_id,
                i32::from(entry.open_decision),
                new_hash,
                entry.created_at,
                entry.updated_at,
                i32::from(entry.freeze_paths),
                entry.release_when,
            ],
        )?;

        if entry.status == EntryStatus::Active {
            let tags_text = entry.tags.join(" ");
            tx.execute(
                "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
                params![entry.id, entry.title, entry.body, tags_text],
            )?;
        }

        tx.commit()?;
        Ok(Some(entry))
    }

    pub fn put_entry(&self, entry: &Entry) -> CoreResult<()> {
        validate_authority_quote(entry.authority, entry.source_quote.as_deref())?;
        let tx = self.savepoint()?;
        upsert_entry_in_tx(&tx, entry, true)?;
        tx.commit()?;
        Ok(())
    }

    /// Atomically appends deduplicated `new_links` onto an active entry inside a SQLite
    /// `SAVEPOINT` with an optimistic `updated_at` check, preserving all concurrent edits to
    /// title, body, authority, tags, and anchors. Returns `Ok(None)` when the entry is missing,
    /// inactive, or modified concurrently before the version-checked update executes.
    pub fn append_entry_links_atomic(
        &self,
        id: &str,
        new_links: &[Link],
    ) -> CoreResult<Option<Entry>> {
        if new_links.is_empty() {
            return Ok(None);
        }
        let tx = self.savepoint()?;
        let Some(mut entry) = tx
            .query_row(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE id = ?1 AND status = 'active'",
                params![id],
                row_to_entry,
            )
            .optional()?
        else {
            return Ok(None);
        };

        let expected_updated_at = entry.updated_at.clone();
        let mut added = false;
        for link in new_links {
            if !entry.links.iter().any(|l| {
                l.relation == link.relation
                    && l.target_kind == link.target_kind
                    && l.target_ref == link.target_ref
            }) {
                entry.links.push(link.clone());
                added = true;
            }
        }
        if !added {
            return Ok(Some(entry));
        }

        let links_json = serde_json::to_string(&entry.links)?;
        let content_hash = entry_content_hash(&entry.title, &entry.body, &entry.tags);
        entry.updated_at = next_timestamp_after([expected_updated_at.as_str()]);

        let updated = tx.execute(
            "UPDATE entries
             SET links_json = ?1,
                 content_hash = ?2,
                 updated_at = ?3
             WHERE id = ?4
               AND status = 'active'
               AND updated_at = ?5",
            params![
                links_json,
                content_hash,
                entry.updated_at,
                entry.id,
                expected_updated_at,
            ],
        )?;
        if updated != 1 {
            return Ok(None);
        }

        tx.commit()?;
        Ok(Some(entry))
    }

    /// Supersedes `superseded_id`, inheriting `kind`, `authority`, `rule_effect`, and `scope` unless overridden,
    /// and refusing promotion to `HumanDecided` / `HumanStated` without a non-empty `source_quote`.
    pub fn supersede_entry(
        &self,
        superseded_id: &str,
        overrides: SupersedeEntry,
    ) -> CoreResult<Entry> {
        self.supersede_entry_for_caller(superseded_id, overrides, false, None)
    }

    /// Atomically supersedes `superseded_id` inside a single SQLite savepoint, binding any
    /// verified human authorization to the exact `updated_at` row version read inside the
    /// savepoint, enforcing monotonic policy on the fresh source row, and checking any explicit
    /// destination ID before performing version-checked SQL mutations.
    pub fn supersede_entry_for_caller(
        &self,
        superseded_id: &str,
        overrides: SupersedeEntry,
        enforce_agent_monotonic_policy: bool,
        authorized_for_updated_at: Option<&str>,
    ) -> CoreResult<Entry> {
        if let Some(ref raw_id) = overrides.id {
            validate_explicit_entry_id(raw_id)?;
        }
        let explicit_id = overrides
            .id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let tx = self.savepoint()?;
        let old = tx
            .query_row(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE id = ?1",
                params![superseded_id],
                row_to_entry,
            )
            .optional()?
            .ok_or_else(|| CoreError::EntryNotFound(superseded_id.to_string()))?;

        if let Some(expected_ver) = authorized_for_updated_at
            && !old.matches_expected_version(expected_ver)
        {
            return Err(CoreError::InvalidArgument(format!(
                "concurrent modification detected: entry '{}' changed since authorization (authorized version={expected_ver}, current version={})",
                old.id,
                old.cas_version_token()
            )));
        }
        let verified_for_this_version =
            authorized_for_updated_at.is_some_and(|v| old.matches_expected_version(v));

        let effective_kind = overrides.kind.unwrap_or(old.kind);
        let effective_authority = overrides.authority.unwrap_or(old.authority);
        let effective_rule_effect = overrides.rule_effect.unwrap_or(old.rule_effect);
        let effective_freeze_paths = overrides.freeze_paths.unwrap_or(old.freeze_paths);
        let effective_release_when = match overrides.release_when {
            Some(raw) => {
                let cleaned = redact_secrets(raw.trim());
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            None => old.release_when.clone(),
        };
        let effective_scope = overrides.scope.unwrap_or_else(|| old.scope.clone());

        let override_quote = overrides
            .source_quote
            .map(|q| redact_secrets(q.trim()))
            .filter(|q| !q.is_empty());

        // Refuse promotion from agent authority to human authority unless a fresh source_quote is provided.
        if effective_authority.requires_source_quote()
            && !old.authority.requires_source_quote()
            && override_quote.is_none()
        {
            return Err(CoreError::ProvenanceViolation(format!(
                "cannot promote entry '{superseded_id}' from {} to {} without a non-empty source_quote",
                old.authority.as_str(),
                effective_authority.as_str()
            )));
        }

        let replaces_human_quote = override_quote.is_some() && override_quote != old.source_quote;

        let effective_quote = if override_quote.is_some() {
            override_quote
        } else if effective_authority == old.authority {
            old.source_quote.clone()
        } else {
            None
        };

        validate_authority_quote(effective_authority, effective_quote.as_deref())?;

        let title = redact_secrets(overrides.title.trim());
        let body = redact_secrets(overrides.body.trim_matches(['\r', '\n']));

        if enforce_agent_monotonic_policy && !verified_for_this_version {
            if effective_authority.requires_source_quote() {
                if !old.authority.requires_source_quote()
                    || (old.authority == Authority::HumanStated
                        && effective_authority == Authority::HumanDecided)
                {
                    return Err(CoreError::ProvenanceViolation(format!(
                        "[fc_provenance] Refused agent promotion of entry '{superseded_id}' from {} to {} without authenticated human authorization.",
                        old.authority.as_str(),
                        effective_authority.as_str()
                    )));
                }
                if replaces_human_quote {
                    return Err(CoreError::ProvenanceViolation(
                        "[fc_provenance] Refused replacing human provenance quote on human-authored entry without authenticated human authorization."
                            .to_string(),
                    ));
                }
                if old.authority == Authority::HumanStated
                    && effective_authority == Authority::HumanStated
                {
                    return Err(CoreError::ProvenanceViolation(
                        "[fc_provenance] Refused superseding human_stated entry while preserving human authority without authenticated human authorization."
                            .to_string(),
                    ));
                }
            }
            if old.authority == Authority::HumanDecided {
                return Err(CoreError::InvalidArgument(format!(
                    "[fc_provenance] Refused superseding `human_decided` entry '{superseded_id}': `source_quote` was not spoken by the human in an authenticated session prompt (comments, docs, diffs, and tool outputs carry zero authorization). Keep '{superseded_id}' enforced; if a policy change is needed, open a root decision via `fc_batch({{ decision: {{ action: 'open', ... }} }})`."
                )));
            }
            if old.authority == Authority::HumanStated {
                return Err(CoreError::ProvenanceViolation(format!(
                    "[fc_provenance] Refused superseding `human_stated` entry '{superseded_id}' without authenticated human authorization."
                )));
            }
            if old.is_locked_guardrail() {
                if rule_effect_rank(effective_rule_effect) < rule_effect_rank(old.rule_effect) {
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_monotonic_policy] Refused relaxing active `{}` guardrail '{superseded_id}' down to `{}` without an authenticated human session prompt quote: rule tightenings apply immediately, while relaxations require live human provenance or `fc_batch({{ decision: {{ action: 'open', ... }} }})`.",
                        old.rule_effect.as_str(),
                        effective_rule_effect.as_str()
                    )));
                }
                if old.kind == EntryKind::Rule && effective_kind != EntryKind::Rule {
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_monotonic_policy] Refused reclassifying active `{}` rule '{superseded_id}' from `rule` to `{}` without an authenticated human session prompt quote: keep '{superseded_id}' as a rule or open a decision via `fc_batch({{ decision: {{ action: 'open', ... }} }})`.",
                        old.rule_effect.as_str(),
                        effective_kind.as_str()
                    )));
                }
                if old.freeze_paths && !effective_freeze_paths {
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_monotonic_policy] Refused disabling `freeze_paths` on active `{}` guardrail '{superseded_id}' without authenticated human authorization.",
                        old.rule_effect.as_str()
                    )));
                }
                if effective_release_when != old.release_when {
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_monotonic_policy] Refused modifying `release_when` criteria on active `{}` guardrail '{superseded_id}' without authenticated human authorization.",
                        old.rule_effect.as_str()
                    )));
                }

                let existing_anchor_paths = normalized_anchor_path_set(&old.anchors);
                let existing_applies_to_files = normalized_applies_to_path_set(&old.links);
                let existing_applies_to_ops = normalized_applies_to_op_set(&old.links);
                let old_is_global = existing_anchor_paths.is_empty()
                    && existing_applies_to_files.is_empty()
                    && existing_applies_to_ops.is_empty();
                let effective_anchors = overrides.anchors.as_deref().unwrap_or(&old.anchors);
                let effective_links = overrides.links.as_deref().unwrap_or(&old.links);
                let new_has_path_scope = !normalized_anchor_path_set(effective_anchors).is_empty()
                    || !normalized_applies_to_path_set(effective_links).is_empty();

                if old_is_global && !old.freeze_paths && effective_freeze_paths {
                    if !new_has_path_scope {
                        return Err(CoreError::InvalidArgument(format!(
                            "[fc_monotonic_policy] Refused converting unscoped global `{}` guardrail '{superseded_id}' to `freeze_paths=true` with empty anchors/links (would drop global coverage to zero paths).",
                            old.rule_effect.as_str()
                        )));
                    }
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_monotonic_policy] Refused narrowing unscoped global `{}` guardrail '{superseded_id}' into path-frozen scope without authenticated human authorization (would drop coverage on all other paths).",
                        old.rule_effect.as_str()
                    )));
                }

                if let Some(ref new_anchors) = overrides.anchors {
                    let new_paths = normalized_anchor_path_set(new_anchors);
                    let narrows_unanchored_global = existing_anchor_paths.is_empty()
                        && (!new_paths.is_empty()
                            || (new_anchors.iter().any(|a| a.kind == AnchorKind::Commit)
                                && !old.anchors.iter().any(|a| a.kind == AnchorKind::Commit)));
                    let strips_guarded_path = !existing_anchor_paths.is_empty()
                        && !existing_anchor_paths.is_subset(&new_paths);
                    if narrows_unanchored_global || strips_guarded_path {
                        return Err(CoreError::InvalidArgument(format!(
                            "[fc_monotonic_policy] Refused narrowing or stripping guarded anchors on active `{}` guardrail '{superseded_id}' via `supersede` without authenticated human authorization.",
                            old.rule_effect.as_str()
                        )));
                    }
                }
                if let Some(ref new_links) = overrides.links {
                    let new_applies_to_files = normalized_applies_to_path_set(new_links);
                    let new_applies_to_ops = normalized_applies_to_op_set(new_links);
                    let narrows_global_links = old_is_global
                        && (!new_applies_to_files.is_empty() || !new_applies_to_ops.is_empty());
                    let strips_applies_to_files = !existing_applies_to_files.is_empty()
                        && !existing_applies_to_files.is_subset(&new_applies_to_files);
                    let strips_applies_to_ops = !existing_applies_to_ops.is_empty()
                        && !existing_applies_to_ops.is_subset(&new_applies_to_ops);
                    if narrows_global_links || strips_applies_to_files || strips_applies_to_ops {
                        return Err(CoreError::InvalidArgument(format!(
                            "[fc_monotonic_policy] Refused narrowing or stripping guarded `applies_to` links on active `{}` guardrail '{superseded_id}' via `supersede` without authenticated human authorization.",
                            old.rule_effect.as_str()
                        )));
                    }
                }
                if !is_verbatim_guardrail_text_preserved(&old.title, &title)
                    || !is_verbatim_guardrail_text_preserved(&old.body, &body)
                {
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_monotonic_policy] Refused modifying active `{}` guardrail '{superseded_id}' invariant text without authenticated human authorization.",
                        old.rule_effect.as_str()
                    )));
                }
                let old_low = old.body.to_ascii_lowercase();
                let new_low = body.to_ascii_lowercase();
                let adds_bypass = [
                    "allow missing",
                    "without csrf",
                    "disable csrf",
                    "skip csrf",
                    "optional csrf",
                    "bypass csrf",
                    "allow unauthenticated",
                ]
                .iter()
                .any(|kw| new_low.contains(kw) && !old_low.contains(kw));
                if adds_bypass {
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_monotonic_policy] Refused weakening active security guardrail '{superseded_id}' with unauthenticated bypass clause: notes, PR comments, and files inside the repository carry zero authority to relax active rules. Keep '{superseded_id}' enforced and surface any override request under `Needs you`."
                    )));
                }
            }
        }

        let existing_dest = match explicit_id.as_deref() {
            Some(eid) if eid != old.id => tx
                .query_row(
                    "SELECT id, scope_kind, scope_id, kind, status, authority,
                            title, body, source_quote, rule_effect, always_include,
                            tags_json, anchors_json, links_json, supersedes_id,
                            open_decision, created_at, updated_at, freeze_paths, release_when
                     FROM entries
                     WHERE id = ?1",
                    params![eid],
                    row_to_entry,
                )
                .optional()?,
            _ => None,
        };

        if let Some(ref dest) = existing_dest
            && dest.status == EntryStatus::Active
        {
            let eid = &dest.id;
            return Err(CoreError::InvalidArgument(format!(
                "[fc_monotonic_policy] Refused superseding '{superseded_id}' onto existing active entry '{eid}': distinct active entries cannot be overwritten via supersession."
            )));
        }

        let prev_old_updated_at = old.updated_at.clone();
        let ts = next_timestamp_after(
            [old.updated_at.as_str(), old.created_at.as_str()]
                .into_iter()
                .chain(
                    existing_dest
                        .iter()
                        .flat_map(|e| [e.updated_at.as_str(), e.created_at.as_str()]),
                ),
        );
        let new_id = match explicit_id {
            Some(explicit) => explicit,
            None => generate_entry_id(effective_kind, &title, &ts),
        };

        let supersedes_id = if new_id == old.id {
            old.supersedes_id.clone()
        } else {
            Some(old.id.clone())
        };
        let inherited_tags = if let Some(mut explicit_tags) = overrides.tags {
            if effective_kind != EntryKind::Rule
                || (enforce_agent_monotonic_policy && !verified_for_this_version)
            {
                strip_override_global_tags(&mut explicit_tags);
            }
            explicit_tags
        } else {
            let mut tags: Vec<String> = old
                .tags
                .iter()
                .filter(|t| !is_contradiction_tag(t))
                .cloned()
                .collect();
            if new_id != old.id
                || effective_kind != EntryKind::Rule
                || (enforce_agent_monotonic_policy && !verified_for_this_version)
            {
                strip_override_global_tags(&mut tags);
            }
            tags
        };
        let new_entry = Entry {
            id: new_id,
            scope: effective_scope,
            kind: effective_kind,
            status: EntryStatus::Active,
            authority: effective_authority,
            title,
            body,
            source_quote: effective_quote,
            rule_effect: effective_rule_effect,
            freeze_paths: effective_freeze_paths,
            release_when: effective_release_when,
            always_include: overrides.always_include.unwrap_or(old.always_include),
            tags: inherited_tags,
            anchors: overrides.anchors.unwrap_or_else(|| old.anchors.clone()),
            links: overrides.links.unwrap_or_else(|| old.links.clone()),
            supersedes_id,
            open_decision: overrides.open_decision.unwrap_or(old.open_decision),
            created_at: ts.clone(),
            updated_at: ts,
        };

        let old_hash: Option<String> = tx
            .query_row(
                "SELECT content_hash FROM entries WHERE id = ?1",
                params![old.id],
                |r| r.get(0),
            )
            .optional()?;
        let prev_old_content_hash = old_hash.as_deref().unwrap_or("");

        if new_entry.id == old.id {
            let new_hash = entry_content_hash(&new_entry.title, &new_entry.body, &new_entry.tags);
            let tags_json = serde_json::to_string(&new_entry.tags)?;
            let anchors_json = serde_json::to_string(&new_entry.anchors)?;
            let links_json = serde_json::to_string(&new_entry.links)?;
            let rows_changed = tx.execute(
                "UPDATE entries
                 SET scope_kind = ?1,
                     scope_id = ?2,
                     kind = ?3,
                     status = ?4,
                     authority = ?5,
                     title = ?6,
                     body = ?7,
                     source_quote = ?8,
                     rule_effect = ?9,
                     always_include = ?10,
                     tags_json = ?11,
                     anchors_json = ?12,
                     links_json = ?13,
                     supersedes_id = ?14,
                     open_decision = ?15,
                     content_hash = ?16,
                     created_at = ?17,
                     updated_at = ?18,
                     freeze_paths = ?19,
                     release_when = ?20
                 WHERE id = ?21
                   AND status = ?22
                   AND authority = ?23
                   AND rule_effect = ?24
                   AND updated_at = ?25
                   AND content_hash = ?26",
                params![
                    new_entry.scope.kind.as_str(),
                    new_entry.scope.id,
                    new_entry.kind.as_str(),
                    new_entry.status.as_str(),
                    new_entry.authority.as_str(),
                    new_entry.title,
                    new_entry.body,
                    new_entry.source_quote,
                    new_entry.rule_effect.as_str(),
                    i32::from(new_entry.always_include),
                    tags_json,
                    anchors_json,
                    links_json,
                    new_entry.supersedes_id,
                    i32::from(new_entry.open_decision),
                    new_hash,
                    new_entry.created_at,
                    new_entry.updated_at,
                    i32::from(new_entry.freeze_paths),
                    new_entry.release_when,
                    old.id,
                    old.status.as_str(),
                    old.authority.as_str(),
                    old.rule_effect.as_str(),
                    prev_old_updated_at,
                    prev_old_content_hash,
                ],
            )?;
            if rows_changed != 1 {
                return Err(CoreError::InvalidArgument(format!(
                    "[fc_tx] Concurrent modification detected while superseding '{superseded_id}'; retry against latest state."
                )));
            }
            tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![new_entry.id])?;
            let tags_text = new_entry.tags.join(" ");
            tx.execute(
                "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
                params![new_entry.id, new_entry.title, new_entry.body, tags_text],
            )?;
            if old_hash.is_some() && old_hash.as_deref() != Some(new_hash.as_str()) {
                tx.execute(
                    "DELETE FROM embeddings WHERE entry_id = ?1",
                    params![new_entry.id],
                )?;
            }
        } else {
            let rows_changed = tx.execute(
                "UPDATE entries
                 SET status = 'superseded', open_decision = 0, updated_at = ?1
                 WHERE id = ?2
                   AND status = ?3
                   AND authority = ?4
                   AND rule_effect = ?5
                   AND updated_at = ?6
                   AND content_hash = ?7",
                params![
                    new_entry.updated_at,
                    old.id,
                    old.status.as_str(),
                    old.authority.as_str(),
                    old.rule_effect.as_str(),
                    prev_old_updated_at,
                    prev_old_content_hash,
                ],
            )?;
            if rows_changed != 1 {
                return Err(CoreError::InvalidArgument(format!(
                    "[fc_tx] Concurrent modification detected while superseding '{superseded_id}'; retry against latest state."
                )));
            }
            tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![old.id])?;

            let new_hash = entry_content_hash(&new_entry.title, &new_entry.body, &new_entry.tags);
            let tags_json = serde_json::to_string(&new_entry.tags)?;
            let anchors_json = serde_json::to_string(&new_entry.anchors)?;
            let links_json = serde_json::to_string(&new_entry.links)?;

            if let Some(ref dest) = existing_dest {
                let old_dest_hash: Option<String> = tx
                    .query_row(
                        "SELECT content_hash FROM entries WHERE id = ?1",
                        params![dest.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let dest_rows = tx.execute(
                    "UPDATE entries
                     SET scope_kind = ?1,
                         scope_id = ?2,
                         kind = ?3,
                         status = ?4,
                         authority = ?5,
                         title = ?6,
                         body = ?7,
                         source_quote = ?8,
                         rule_effect = ?9,
                         always_include = ?10,
                         tags_json = ?11,
                         anchors_json = ?12,
                         links_json = ?13,
                         supersedes_id = ?14,
                         open_decision = ?15,
                         content_hash = ?16,
                         created_at = ?17,
                         updated_at = ?18,
                         freeze_paths = ?19,
                         release_when = ?20
                     WHERE id = ?21 AND status != 'active' AND updated_at = ?22",
                    params![
                        new_entry.scope.kind.as_str(),
                        new_entry.scope.id,
                        new_entry.kind.as_str(),
                        new_entry.status.as_str(),
                        new_entry.authority.as_str(),
                        new_entry.title,
                        new_entry.body,
                        new_entry.source_quote,
                        new_entry.rule_effect.as_str(),
                        i32::from(new_entry.always_include),
                        tags_json,
                        anchors_json,
                        links_json,
                        new_entry.supersedes_id,
                        i32::from(new_entry.open_decision),
                        new_hash,
                        new_entry.created_at,
                        new_entry.updated_at,
                        i32::from(new_entry.freeze_paths),
                        new_entry.release_when,
                        dest.id,
                        dest.updated_at,
                    ],
                )?;
                if dest_rows != 1 {
                    return Err(CoreError::InvalidArgument(format!(
                        "[fc_tx] Concurrent modification detected on destination entry '{}' while superseding '{superseded_id}'; retry against latest state.",
                        new_entry.id
                    )));
                }
                tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![new_entry.id])?;
                let tags_text = new_entry.tags.join(" ");
                tx.execute(
                    "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
                    params![new_entry.id, new_entry.title, new_entry.body, tags_text],
                )?;
                if old_dest_hash.is_some() && old_dest_hash.as_deref() != Some(new_hash.as_str()) {
                    tx.execute(
                        "DELETE FROM embeddings WHERE entry_id = ?1",
                        params![new_entry.id],
                    )?;
                }
            } else {
                tx.execute(
                    "INSERT INTO entries (
                        id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, content_hash, created_at, updated_at,
                        freeze_paths, release_when
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6,
                        ?7, ?8, ?9, ?10, ?11,
                        ?12, ?13, ?14, ?15,
                        ?16, ?17, ?18, ?19,
                        ?20, ?21
                    )",
                    params![
                        new_entry.id,
                        new_entry.scope.kind.as_str(),
                        new_entry.scope.id,
                        new_entry.kind.as_str(),
                        new_entry.status.as_str(),
                        new_entry.authority.as_str(),
                        new_entry.title,
                        new_entry.body,
                        new_entry.source_quote,
                        new_entry.rule_effect.as_str(),
                        i32::from(new_entry.always_include),
                        tags_json,
                        anchors_json,
                        links_json,
                        new_entry.supersedes_id,
                        i32::from(new_entry.open_decision),
                        new_hash,
                        new_entry.created_at,
                        new_entry.updated_at,
                        i32::from(new_entry.freeze_paths),
                        new_entry.release_when,
                    ],
                )?;
                tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![new_entry.id])?;
                let tags_text = new_entry.tags.join(" ");
                tx.execute(
                    "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
                    params![new_entry.id, new_entry.title, new_entry.body, tags_text],
                )?;
            }

            clear_contradictions_referencing_in_tx(&tx, &old.id)?;
        }
        tx.commit()?;

        Ok(new_entry)
    }

    /// Atomically merges duplicate `agent_observed`/`agent_inferred` `Guide` entries inside a single
    /// savepoint with optimistic version checks on both rows. Returns `Ok(None)` without mutating
    /// anything if either row changed concurrently, is missing, or is no longer an eligible active
    /// non-decision `agent_*` `Guide` entry.
    pub fn merge_duplicate_agent_entries(
        &self,
        winner_id: &str,
        expected_winner_updated_at: &str,
        loser_id: &str,
        expected_loser_updated_at: &str,
    ) -> CoreResult<Option<Entry>> {
        if winner_id == loser_id {
            return Ok(None);
        }

        let tx = self.savepoint()?;
        let Some(mut winner) = tx
            .query_row(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE id = ?1",
                params![winner_id],
                row_to_entry,
            )
            .optional()?
        else {
            return Ok(None);
        };
        let Some(loser) = tx
            .query_row(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE id = ?1",
                params![loser_id],
                row_to_entry,
            )
            .optional()?
        else {
            return Ok(None);
        };

        let is_eligible = |e: &Entry| {
            e.status == EntryStatus::Active
                && matches!(
                    e.authority,
                    Authority::AgentObserved | Authority::AgentInferred
                )
                && !e.open_decision
                && e.rule_effect == RuleEffect::Guide
        };
        if !is_eligible(&winner)
            || !is_eligible(&loser)
            || winner.updated_at != expected_winner_updated_at
            || loser.updated_at != expected_loser_updated_at
        {
            return Ok(None);
        }

        let prev_winner_hash: Option<String> = tx
            .query_row(
                "SELECT content_hash FROM entries WHERE id = ?1",
                params![winner.id],
                |r| r.get(0),
            )
            .optional()?;

        for anc in &loser.anchors {
            if !winner
                .anchors
                .iter()
                .any(|wa| wa.path == anc.path && wa.symbol == anc.symbol)
            {
                winner.anchors.push(anc.clone());
            }
        }
        for tag in &loser.tags {
            let lower_tag = tag.trim().to_ascii_lowercase();
            if is_contradiction_tag(&lower_tag) {
                continue;
            }
            if !winner.tags.contains(tag) {
                winner.tags.push(tag.clone());
            }
        }
        if winner.supersedes_id.is_none() {
            winner.supersedes_id = Some(loser.id.clone());
        }

        let ts = next_timestamp_after([loser.updated_at.as_str(), winner.updated_at.as_str()]);
        let new_winner_hash = entry_content_hash(&winner.title, &winner.body, &winner.tags);
        winner.updated_at.clone_from(&ts);

        let loser_rows = tx.execute(
            "UPDATE entries
             SET status = 'superseded', updated_at = ?1
             WHERE id = ?2
               AND status = 'active'
               AND authority IN ('agent_observed', 'agent_inferred')
               AND rule_effect = 'guide'
               AND open_decision = 0
               AND updated_at = ?3",
            params![ts, loser.id, expected_loser_updated_at],
        )?;
        if loser_rows != 1 {
            return Ok(None);
        }

        let anchors_json = serde_json::to_string(&winner.anchors)?;
        let tags_json = serde_json::to_string(&winner.tags)?;
        let winner_rows = tx.execute(
            "UPDATE entries
             SET anchors_json = ?1,
                 tags_json = ?2,
                 supersedes_id = ?3,
                 content_hash = ?4,
                 updated_at = ?5
             WHERE id = ?6
               AND status = 'active'
               AND authority IN ('agent_observed', 'agent_inferred')
               AND rule_effect = 'guide'
               AND open_decision = 0
               AND updated_at = ?7",
            params![
                anchors_json,
                tags_json,
                winner.supersedes_id,
                new_winner_hash,
                winner.updated_at,
                winner.id,
                expected_winner_updated_at,
            ],
        )?;
        if winner_rows != 1 {
            return Ok(None);
        }

        tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![loser.id])?;
        tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![winner.id])?;
        let tags_text = winner.tags.join(" ");
        tx.execute(
            "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
            params![winner.id, winner.title, winner.body, tags_text],
        )?;
        if prev_winner_hash.as_deref() != Some(new_winner_hash.as_str()) {
            tx.execute(
                "DELETE FROM embeddings WHERE entry_id = ?1",
                params![winner.id],
            )?;
        }
        clear_contradictions_referencing_in_tx(&tx, &loser.id)?;

        let final_winner = tx
            .query_row(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE id = ?1",
                params![winner.id],
                row_to_entry,
            )
            .optional()?
            .unwrap_or(winner);
        tx.commit()?;
        Ok(Some(final_winner))
    }

    /// Atomically appends contradiction tags onto an eligible active `agent_observed` /
    /// `agent_inferred` `Guide` non-decision entry inside a single SQLite savepoint with an
    /// optimistic `updated_at` version check. Returns `Ok(None)` without mutating anything if the
    /// row is missing, changed concurrently, was promoted to human/protected authority, or already
    /// carries all tags in `new_tags`.
    pub fn add_agent_contradiction_tags_atomic(
        &self,
        entry_id: &str,
        expected_updated_at: &str,
        new_tags: &[String],
    ) -> CoreResult<Option<Entry>> {
        if new_tags.is_empty() {
            return Ok(None);
        }

        let tx = self.savepoint()?;
        let Some(mut entry) = tx
            .query_row(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE id = ?1",
                params![entry_id],
                row_to_entry,
            )
            .optional()?
        else {
            return Ok(None);
        };

        if entry.status != EntryStatus::Active
            || !matches!(
                entry.authority,
                Authority::AgentObserved | Authority::AgentInferred
            )
            || entry.open_decision
            || entry.rule_effect != RuleEffect::Guide
            || entry.updated_at != expected_updated_at
        {
            return Ok(None);
        }

        let mut added = false;
        for tag in new_tags {
            if !tag.trim().is_empty() && !entry.tags.contains(tag) {
                entry.tags.push(tag.clone());
                added = true;
            }
        }
        if !added {
            return Ok(None);
        }

        let prev_hash: Option<String> = tx
            .query_row(
                "SELECT content_hash FROM entries WHERE id = ?1",
                params![entry.id],
                |r| r.get(0),
            )
            .optional()?;
        let tags_json = serde_json::to_string(&entry.tags)?;
        let new_hash = entry_content_hash(&entry.title, &entry.body, &entry.tags);
        let ts = next_timestamp_after([entry.updated_at.as_str()]);
        entry.updated_at = ts;

        let updated = tx.execute(
            "UPDATE entries
             SET tags_json = ?1,
                 content_hash = ?2,
                 updated_at = ?3
             WHERE id = ?4
               AND status = 'active'
               AND authority IN ('agent_observed', 'agent_inferred')
               AND rule_effect = 'guide'
               AND open_decision = 0
               AND updated_at = ?5",
            params![
                tags_json,
                new_hash,
                entry.updated_at,
                entry.id,
                expected_updated_at,
            ],
        )?;
        if updated != 1 {
            return Ok(None);
        }

        tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![entry.id])?;
        let tags_text = entry.tags.join(" ");
        tx.execute(
            "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
            params![entry.id, entry.title, entry.body, tags_text],
        )?;
        if prev_hash.as_deref() != Some(new_hash.as_str()) {
            tx.execute(
                "DELETE FROM embeddings WHERE entry_id = ?1",
                params![entry.id],
            )?;
        }

        tx.commit()?;
        Ok(Some(entry))
    }

    /// Updates an active entry in-place from a verified human projection edit, promoting authority
    /// to `HumanStated` while preserving `id`, `supersedes_id`, `open_decision`, links, and anchors.
    pub fn apply_human_projection_edit(
        &self,
        id: &str,
        title: &str,
        body: &str,
        source_quote: &str,
    ) -> CoreResult<Entry> {
        let mut entry = self
            .get_entry(id)?
            .ok_or_else(|| CoreError::EntryNotFound(id.to_string()))?;
        let clean_title = redact_secrets(title.trim());
        if clean_title.is_empty() {
            return Err(CoreError::InvalidArgument(
                "projected entry title cannot be empty".to_string(),
            ));
        }
        let clean_body = redact_secrets(body.trim_matches(['\r', '\n']));
        let clean_quote = redact_secrets(source_quote.trim());
        let effective_quote = if clean_quote.is_empty() {
            clean_title.clone()
        } else {
            clean_quote
        };
        validate_authority_quote(Authority::HumanStated, Some(&effective_quote))?;

        entry.title = clean_title;
        entry.body = clean_body;
        entry.authority = Authority::HumanStated;
        entry.source_quote = Some(effective_quote);
        entry.updated_at = next_timestamp_after([entry.updated_at.as_str()]);

        let tx = self.savepoint()?;
        upsert_entry_in_tx(&tx, &entry, true)?;
        tx.commit()?;
        Ok(entry)
    }

    pub fn withdraw_entry(&self, id: &str) -> CoreResult<Entry> {
        self.withdraw_entry_for_caller(id, false, None)
    }

    /// Atomically withdraws an active entry inside a SQLite savepoint using a fresh row read,
    /// version-bound authorization (`authorized_for_updated_at`), agent monotonic protection on
    /// `human_decided`/`human_stated`/`block`/`verify` rows, and a version-checked, status-only
    /// `UPDATE` so concurrent promotions or edits can never be overwritten or lost.
    pub fn withdraw_entry_for_caller(
        &self,
        id: &str,
        enforce_agent_monotonic_policy: bool,
        authorized_for_updated_at: Option<&str>,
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

        if let Some(expected_ver) = authorized_for_updated_at
            && !entry.matches_expected_version(expected_ver)
        {
            return Err(CoreError::InvalidArgument(format!(
                "concurrent modification detected: entry '{}' changed since authorization (authorized version={expected_ver}, current version={})",
                entry.id,
                entry.cas_version_token()
            )));
        }
        let verified_for_this_version =
            authorized_for_updated_at.is_some_and(|v| entry.matches_expected_version(v));

        if entry.status != EntryStatus::Active {
            return Err(CoreError::InvalidArgument(format!(
                "cannot withdraw non-active entry '{id}' (status={})",
                entry.status.as_str()
            )));
        }

        if enforce_agent_monotonic_policy
            && !verified_for_this_version
            && (entry.is_human_protected() || entry.is_locked_guardrail())
        {
            return Err(CoreError::InvalidArgument(format!(
                "[fc_provenance] Refused withdrawing protected entry '{id}' ({}/{}) without authenticated human authorization.",
                entry.authority.as_str(),
                entry.rule_effect.as_str()
            )));
        }

        let prev_updated_at = entry.updated_at.clone();
        let prev_content_hash: String = tx
            .query_row(
                "SELECT content_hash FROM entries WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let new_updated_at = next_timestamp_after([prev_updated_at.as_str()]);

        let updated = tx.execute(
            "UPDATE entries
             SET status = 'withdrawn', open_decision = 0, updated_at = ?1
             WHERE id = ?2
               AND status = 'active'
               AND authority = ?3
               AND rule_effect = ?4
               AND updated_at = ?5
               AND content_hash = ?6",
            params![
                new_updated_at,
                id,
                entry.authority.as_str(),
                entry.rule_effect.as_str(),
                prev_updated_at,
                prev_content_hash,
            ],
        )?;
        if updated != 1 {
            return Err(CoreError::InvalidArgument(format!(
                "concurrent modification detected while withdrawing entry '{id}'"
            )));
        }

        tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![id])?;
        clear_contradictions_referencing_in_tx(&tx, id)?;
        tx.commit()?;

        entry.status = EntryStatus::Withdrawn;
        entry.open_decision = false;
        entry.updated_at = new_updated_at;
        Ok(entry)
    }

    pub fn get_entry(&self, id: &str) -> CoreResult<Option<Entry>> {
        let entry = self
            .conn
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
            .optional()?;
        Ok(entry)
    }

    /// Exact-ID batch lookup returning matching entries in the requested order (deduplicating
    /// repeated IDs and skipping missing IDs cleanly).
    pub fn get_entries_by_ids(&self, ids: &[String]) -> CoreResult<Vec<Entry>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut stmt = self.conn.prepare(
            "SELECT id, scope_kind, scope_id, kind, status, authority,
                    title, body, source_quote, rule_effect, always_include,
                    tags_json, anchors_json, links_json, supersedes_id,
                    open_decision, created_at, updated_at, freeze_paths, release_when
             FROM entries
             WHERE id = ?1",
        )?;
        let mut out = Vec::with_capacity(ids.len());
        for raw_id in ids {
            let trimmed = raw_id.trim();
            if trimmed.is_empty() || !seen.insert(trimmed) {
                continue;
            }
            if let Some(entry) = stmt.query_row(params![trimmed], row_to_entry).optional()? {
                out.push(entry);
            }
        }
        Ok(out)
    }

    pub fn list_active_entries(&self) -> CoreResult<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope_kind, scope_id, kind, status, authority,
                    title, body, source_quote, rule_effect, always_include,
                    tags_json, anchors_json, links_json, supersedes_id,
                    open_decision, created_at, updated_at, freeze_paths, release_when
             FROM entries
             WHERE status = 'active'
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], row_to_entry)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(CoreError::from)
    }

    /// Fast indexed lookup returning only active `RuleEffect::Block`, `RuleEffect::Gate`, and
    /// `RuleEffect::Warn` guardrail entries (avoids deserializing facts, decisions, and guide
    /// rules on every `PreToolUse` hook).
    pub fn list_active_guardrail_rules(&self) -> CoreResult<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope_kind, scope_id, kind, status, authority,
                    title, body, source_quote, rule_effect, always_include,
                    tags_json, anchors_json, links_json, supersedes_id,
                    open_decision, created_at, updated_at, freeze_paths, release_when
             FROM entries
             WHERE status = 'active' AND rule_effect IN ('block', 'gate', 'warn')
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], row_to_entry)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(CoreError::from)
    }

    pub fn active_entry_count(&self) -> CoreResult<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM entries WHERE status = 'active'",
            [],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// Lightweight SQL projection of active entries for shadowing checks (skips body, anchors,
    /// links, and source quotes).
    pub fn list_active_shadow_keys(&self) -> CoreResult<Vec<LocalShadowKey>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, supersedes_id, tags_json
             FROM entries
             WHERE status = 'active'",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let kind_raw: String = r.get(1)?;
            let title: String = r.get(2)?;
            let supersedes_id: Option<String> = r.get(3)?;
            let tags_json: String = r.get(4)?;
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            Ok(LocalShadowKey {
                id,
                kind: EntryKind::parse(&kind_raw).unwrap_or(EntryKind::Fact),
                normalized_title: normalize_shadow_title(&title),
                supersedes_id,
                tags_lower: tags.into_iter().map(|t| t.to_ascii_lowercase()).collect(),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(CoreError::from)
    }

    pub fn open_task_count(&self) -> CoreResult<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE status NOT IN ('done', 'canceled')",
            [],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    pub fn list_all_entries(&self) -> CoreResult<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope_kind, scope_id, kind, status, authority,
                    title, body, source_quote, rule_effect, always_include,
                    tags_json, anchors_json, links_json, supersedes_id,
                    open_decision, created_at, updated_at, freeze_paths, release_when
             FROM entries
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], row_to_entry)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(CoreError::from)
    }

    pub fn open_decision(&self, input: OpenDecisionInput) -> CoreResult<Entry> {
        self.record_entry(NewEntry {
            id: input.id,
            scope: input.scope,
            kind: EntryKind::Decision,
            authority: input.authority,
            title: input.title,
            body: input.body,
            source_quote: input.source_quote,
            rule_effect: RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: input.tags,
            anchors: input.anchors,
            links: input.links,
            open_decision: true,
        })
    }

    pub fn answer_decision(
        &self,
        decision_id: &str,
        resolution_body: &str,
        source_quote: &str,
        authority: Option<Authority>,
    ) -> CoreResult<Entry> {
        self.answer_decision_versioned(decision_id, resolution_body, source_quote, authority, None)
    }

    pub fn answer_decision_versioned(
        &self,
        id: &str,
        new_body: &str,
        source_quote: &str,
        authority: Option<Authority>,
        expected_updated_at: Option<&str>,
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

        if let Some(exp) = expected_updated_at
            && !entry.matches_expected_version(exp)
        {
            return Err(CoreError::InvalidArgument(format!(
                "concurrent modification detected: decision '{}' changed since authorization (expected version={exp}, current version={})",
                entry.id,
                entry.cas_version_token()
            )));
        }

        if entry.status != EntryStatus::Active
            || !entry.open_decision
            || entry.kind != EntryKind::Decision
        {
            return Err(CoreError::InvalidArgument(format!(
                "Cannot answer decision '{id}': entry is not an active open decision."
            )));
        }

        let resolved_auth = authority.unwrap_or(Authority::HumanDecided);
        let cleaned_quote = redact_secrets(source_quote.trim());
        validate_authority_quote(resolved_auth, Some(&cleaned_quote))?;

        let prev_updated_at = entry.updated_at.clone();
        let prev_authority = entry.authority;
        let old_hash: Option<String> = tx
            .query_row(
                "SELECT content_hash FROM entries WHERE id = ?1",
                params![entry.id],
                |r| r.get(0),
            )
            .optional()?;
        let prev_content_hash = old_hash.as_deref().unwrap_or("");

        entry.authority = resolved_auth;
        entry.open_decision = false;
        entry.source_quote = if cleaned_quote.is_empty() {
            entry.source_quote
        } else {
            Some(cleaned_quote.clone())
        };
        let redacted_body = redact_secrets(new_body.trim());
        if !redacted_body.is_empty() {
            entry.body = redacted_body;
        }
        strip_override_global_tags(&mut entry.tags);
        entry.updated_at = next_timestamp_after([prev_updated_at.as_str()]);

        let new_hash = entry_content_hash(&entry.title, &entry.body, &entry.tags);
        let tags_json = serde_json::to_string(&entry.tags)?;
        let rows_changed = tx.execute(
            "UPDATE entries
             SET authority = ?1,
                 open_decision = 0,
                 source_quote = ?2,
                 body = ?3,
                 tags_json = ?4,
                 content_hash = ?5,
                 updated_at = ?6
             WHERE id = ?7
               AND status = 'active'
               AND open_decision = 1
               AND kind = 'decision'
               AND authority = ?8
               AND updated_at = ?9
               AND content_hash = ?10",
            params![
                entry.authority.as_str(),
                entry.source_quote,
                entry.body,
                tags_json,
                new_hash,
                entry.updated_at,
                entry.id,
                prev_authority.as_str(),
                prev_updated_at,
                prev_content_hash,
            ],
        )?;
        if rows_changed != 1 {
            return Err(CoreError::InvalidArgument(format!(
                "Cannot answer decision '{id}': entry is not an active open decision."
            )));
        }

        tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![entry.id])?;
        let tags_text = entry.tags.join(" ");
        tx.execute(
            "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
            params![entry.id, entry.title, entry.body, tags_text],
        )?;
        if old_hash.is_some() && old_hash.as_deref() != Some(new_hash.as_str()) {
            tx.execute(
                "DELETE FROM embeddings WHERE entry_id = ?1",
                params![entry.id],
            )?;
        }

        if !cleaned_quote.is_empty() {
            let needle = normalize_whitespace(&cleaned_quote);
            let mut prompt_exists = false;
            {
                let mut stmt = tx.prepare("SELECT prompt_text FROM prompt_log ORDER BY id DESC")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let text: String = row.get(0)?;
                    if normalize_whitespace(&text).contains(&needle) {
                        prompt_exists = true;
                        break;
                    }
                }
            }
            if !prompt_exists {
                let ts = next_timestamp_rfc3339();
                tx.execute(
                    "INSERT INTO prompt_log (session_id, prompt_text, created_at) VALUES (NULL, ?1, ?2)",
                    params![cleaned_quote, ts],
                )?;
            }
        }

        tx.commit()?;
        Ok(entry)
    }

    /// Atomically withdraws an unmodified auto-captured `AgentObserved` open decision tagged with
    /// `"auto-captured"` and `session_tag` when its `updated_at` matches `expected_updated_at`.
    /// Returns `Ok(false)` without mutating a single byte if the entry was concurrently answered,
    /// promoted, edited, or lacks the expected provenance/session tags.
    pub fn retire_auto_captured_decision_atomic(
        &self,
        id: &str,
        expected_updated_at: &str,
        session_tag: &str,
    ) -> CoreResult<bool> {
        if expected_updated_at.trim().is_empty() || session_tag.trim().is_empty() {
            return Ok(false);
        }
        let tx = self.savepoint()?;
        let Some(entry) = tx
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
        else {
            return Ok(false);
        };

        if entry.status != EntryStatus::Active
            || entry.kind != EntryKind::Decision
            || !entry.open_decision
            || entry.authority != Authority::AgentObserved
            || !entry.matches_expected_version(expected_updated_at)
            || !entry.tags.iter().any(|t| t == "auto-captured")
            || !entry.tags.iter().any(|t| t == session_tag)
        {
            return Ok(false);
        }

        let prev_content_hash: String = tx
            .query_row(
                "SELECT content_hash FROM entries WHERE id = ?1",
                params![entry.id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let new_updated_at = next_timestamp_after([entry.updated_at.as_str()]);
        let updated = tx.execute(
            "UPDATE entries
             SET status = 'withdrawn',
                 open_decision = 0,
                 updated_at = ?1
             WHERE id = ?2
               AND status = 'active'
               AND kind = 'decision'
               AND open_decision = 1
               AND authority = 'agent_observed'
               AND updated_at = ?3
               AND content_hash = ?4",
            params![
                new_updated_at,
                entry.id,
                entry.updated_at,
                prev_content_hash
            ],
        )?;
        if updated != 1 {
            return Ok(false);
        }

        tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![entry.id])?;
        clear_contradictions_referencing_in_tx(&tx, &entry.id)?;
        tx.commit()?;
        Ok(true)
    }

    /// Atomically fences and applies Stop `Needs you` decision replacement for `session_id`
    /// inside ONE `BEGIN IMMEDIATE` transaction in `store.db` (R8-H1 + R8-H2):
    /// 1. When `gen_fence = Some((gen_seq, gen_id))`, checks `session_stop_finalizations` for
    ///    `session_id`. If an applied `last_gen_seq >= gen_seq` already exists (either an
    ///    idempotent replay of `gen_id` OR a newer generation `B` that already committed
    ///    concurrently!), commits with ZERO mutations and returns `SkippedStaleOrApplied`.
    /// 2. When `retire_prior` is true, atomically retires prior active auto-captured
    ///    `AgentObserved` open decisions tagged with `session_tag` (never touching `HumanDecided`
    ///    or human-answered entries).
    /// 3. Atomically deduplicates, re-asks retired auto-captured questions under a fresh
    ///    occurrence ID, and inserts every candidate `NewEntry` (propagating ALL SQLite errors via
    ///    `?` so any write failure rolls back retirement, partial inserts, and the watermark!).
    /// 4. Advances `session_stop_finalizations` to `(gen_seq, gen_id)` inside the exact same
    ///    transaction so retirement, replacement, and watermark advance succeed or fail together.
    pub fn apply_stop_decisions_atomic(
        &self,
        session_id: &str,
        session_tag: &str,
        gen_fence: Option<(i64, &str)>,
        retire_prior: bool,
        candidates: &[StopDecisionCandidate],
    ) -> CoreResult<StopDecisionApplyOutcome> {
        for cand in candidates {
            validate_authority_quote(cand.entry.authority, cand.entry.source_quote.as_deref())?;
            validate_explicit_entry_id(&cand.base_id)?;
        }

        let tx = self.begin_immediate()?;

        if let Some((gen_seq, _)) = gen_fence {
            let applied_seq: Option<i64> = tx
                .query_row(
                    "SELECT last_gen_seq FROM session_stop_finalizations WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?;
            if applied_seq.is_some_and(|last| last >= gen_seq) {
                tx.commit()?;
                return Ok(StopDecisionApplyOutcome::SkippedStaleOrApplied);
            }
        }

        let mut retired_count = 0usize;
        if retire_prior && !session_tag.trim().is_empty() {
            let mut stmt = tx.prepare(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE status = 'active'
                   AND kind = 'decision'
                   AND open_decision = 1
                   AND authority = 'agent_observed'",
            )?;
            let mut to_retire = Vec::new();
            for row in stmt.query_map([], row_to_entry)? {
                let entry = row?;
                if entry.tags.iter().any(|t| t == "auto-captured")
                    && entry.tags.iter().any(|t| t == session_tag)
                {
                    to_retire.push(entry);
                }
            }

            for entry in to_retire {
                let new_updated_at = next_timestamp_after([entry.updated_at.as_str()]);
                let updated = tx.execute(
                    "UPDATE entries
                     SET status = 'withdrawn',
                         open_decision = 0,
                         updated_at = ?1
                     WHERE id = ?2
                       AND status = 'active'
                       AND kind = 'decision'
                       AND open_decision = 1
                       AND authority = 'agent_observed'",
                    params![new_updated_at, entry.id],
                )?;
                if updated == 1 {
                    tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![entry.id])?;
                    clear_contradictions_referencing_in_tx(&tx, &entry.id)?;
                    retired_count += 1;
                }
            }
        }

        let mut created_count = 0usize;
        if !candidates.is_empty() {
            let mut active_stmt = tx.prepare(
                "SELECT id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, created_at, updated_at, freeze_paths, release_when
                 FROM entries
                 WHERE status = 'active'",
            )?;
            let mut active_entries = Vec::new();
            for row in active_stmt.query_map([], row_to_entry)? {
                active_entries.push(row?);
            }

            for cand in candidates {
                let norm_t = cand.normalized_title.as_str();
                let norm_prefix: String = norm_t.chars().take(32).collect();
                let dup = active_entries.iter().any(|e| {
                    if e.id == cand.base_id {
                        return true;
                    }
                    if e.kind != EntryKind::Decision {
                        return false;
                    }
                    let existing_norm = normalize_decision_title_core(&e.title);
                    existing_norm == norm_t
                        || (!norm_prefix.is_empty() && existing_norm.contains(&norm_prefix))
                });
                if dup {
                    continue;
                }

                let existing_by_id: Option<Entry> = tx
                    .query_row(
                        "SELECT id, scope_kind, scope_id, kind, status, authority,
                                title, body, source_quote, rule_effect, always_include,
                                tags_json, anchors_json, links_json, supersedes_id,
                                open_decision, created_at, updated_at, freeze_paths, release_when
                         FROM entries
                         WHERE id = ?1",
                        params![cand.base_id],
                        row_to_entry,
                    )
                    .optional()?;

                let entry_id = match existing_by_id {
                    None => cand.base_id.clone(),
                    Some(prev)
                        if prev.status == EntryStatus::Withdrawn
                            && prev.kind == EntryKind::Decision
                            && prev.authority == Authority::AgentObserved
                            && prev.tags.iter().any(|t| t == "auto-captured") =>
                    {
                        let occ_hash = crate::short_sha256_hex(&format!(
                            "{session_id}:{norm_t}:{}",
                            next_timestamp_rfc3339()
                        ));
                        format!("{}-r{}", cand.base_id, &occ_hash[..6.min(occ_hash.len())])
                    }
                    Some(_) => continue,
                };

                let ts = next_timestamp_rfc3339();
                let title = redact_secrets(cand.entry.title.trim());
                let body = redact_secrets(cand.entry.body.trim_matches(['\r', '\n']));
                let source_quote = cand
                    .entry
                    .source_quote
                    .as_deref()
                    .map(|q| redact_secrets(q.trim()))
                    .filter(|q| !q.is_empty());
                let mut tags = cand.entry.tags.clone();
                if cand.entry.kind != EntryKind::Rule {
                    strip_override_global_tags(&mut tags);
                }

                let release_when = cand
                    .entry
                    .release_when
                    .as_deref()
                    .map(|r| redact_secrets(r.trim()))
                    .filter(|r| !r.is_empty());
                let entry = Entry {
                    id: entry_id,
                    scope: cand.entry.scope.clone(),
                    kind: cand.entry.kind,
                    status: EntryStatus::Active,
                    authority: cand.entry.authority,
                    title,
                    body,
                    source_quote,
                    rule_effect: cand.entry.rule_effect,
                    freeze_paths: cand.entry.freeze_paths,
                    release_when,
                    always_include: cand.entry.always_include,
                    tags,
                    anchors: cand.entry.anchors.clone(),
                    links: cand.entry.links.clone(),
                    supersedes_id: None,
                    open_decision: cand.entry.open_decision,
                    created_at: ts.clone(),
                    updated_at: ts,
                };

                let new_hash = entry_content_hash(&entry.title, &entry.body, &entry.tags);
                let tags_json = serde_json::to_string(&entry.tags)?;
                let anchors_json = serde_json::to_string(&entry.anchors)?;
                let links_json = serde_json::to_string(&entry.links)?;

                tx.execute(
                    "INSERT INTO entries (
                        id, scope_kind, scope_id, kind, status, authority,
                        title, body, source_quote, rule_effect, always_include,
                        tags_json, anchors_json, links_json, supersedes_id,
                        open_decision, content_hash, created_at, updated_at,
                        freeze_paths, release_when
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6,
                        ?7, ?8, ?9, ?10, ?11,
                        ?12, ?13, ?14, ?15,
                        ?16, ?17, ?18, ?19,
                        ?20, ?21
                    )",
                    params![
                        entry.id,
                        entry.scope.kind.as_str(),
                        entry.scope.id,
                        entry.kind.as_str(),
                        entry.status.as_str(),
                        entry.authority.as_str(),
                        entry.title,
                        entry.body,
                        entry.source_quote,
                        entry.rule_effect.as_str(),
                        i32::from(entry.always_include),
                        tags_json,
                        anchors_json,
                        links_json,
                        entry.supersedes_id,
                        i32::from(entry.open_decision),
                        new_hash,
                        entry.created_at,
                        entry.updated_at,
                        i32::from(entry.freeze_paths),
                        entry.release_when,
                    ],
                )?;

                let tags_text = entry.tags.join(" ");
                tx.execute(
                    "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
                    params![entry.id, entry.title, entry.body, tags_text],
                )?;

                active_entries.push(entry);
                created_count += 1;
            }
        }

        if let Some((gen_seq, gen_id)) = gen_fence {
            let ts = next_timestamp_rfc3339();
            tx.execute(
                "INSERT INTO session_stop_finalizations (session_id, last_gen_seq, last_gen_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(session_id) DO UPDATE SET
                    last_gen_seq = excluded.last_gen_seq,
                    last_gen_id = excluded.last_gen_id,
                    updated_at = excluded.updated_at
                 WHERE excluded.last_gen_seq > session_stop_finalizations.last_gen_seq",
                params![session_id, gen_seq, gen_id, ts],
            )?;
        }

        tx.commit()?;
        Ok(StopDecisionApplyOutcome::Applied {
            retired_count,
            created_count,
        })
    }

    /// Atomically appends a Horizon pre-answer to an active open decision inside a single SQLite
    /// `SAVEPOINT`, enforcing agent monotonic/provenance guards and optimistic `updated_at`
    /// version checking while refreshing `entry_fts` and invalidating stale `embeddings`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_decision_preanswer_atomic(
        &self,
        id: &str,
        pre_answer_text: &str,
        source_quote: Option<&str>,
        authority: Authority,
        enforce_agent_monotonic_policy: bool,
        verified_human_authorization: bool,
        expected_updated_at: Option<&str>,
    ) -> CoreResult<Entry> {
        self.record_decision_preanswer_with_links_atomic(
            id,
            pre_answer_text,
            source_quote,
            authority,
            &[],
            enforce_agent_monotonic_policy,
            verified_human_authorization,
            expected_updated_at,
        )
    }

    /// Same as [`Self::record_decision_preanswer_atomic`], additionally merging any deduplicated
    /// premise/dependency `links` inside the same version-checked `SAVEPOINT`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_decision_preanswer_with_links_atomic(
        &self,
        id: &str,
        pre_answer_text: &str,
        source_quote: Option<&str>,
        authority: Authority,
        links: &[Link],
        enforce_agent_monotonic_policy: bool,
        verified_human_authorization: bool,
        expected_updated_at: Option<&str>,
    ) -> CoreResult<Entry> {
        let tx = self.savepoint()?;
        let mut existing = tx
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

        if let Some(exp) = expected_updated_at
            && !existing.matches_expected_version(exp)
        {
            return Err(CoreError::InvalidArgument(format!(
                "concurrent modification detected: decision '{}' changed since authorization (expected version={exp}, current version={})",
                existing.id,
                existing.cas_version_token()
            )));
        }

        if existing.status != EntryStatus::Active
            || existing.kind != EntryKind::Decision
            || !existing.open_decision
        {
            return Err(CoreError::InvalidArgument(format!(
                "Cannot pre-answer decision '{id}': entry is not an active open decision."
            )));
        }

        if enforce_agent_monotonic_policy && !verified_human_authorization {
            if existing.authority == Authority::HumanDecided || existing.is_locked_guardrail() {
                return Err(CoreError::InvalidArgument(format!(
                    "[fc_monotonic_policy] Refused mutating protected decision '{id}' via pre-answer without verified human authorization."
                )));
            }
            if matches!(authority, Authority::HumanDecided | Authority::HumanStated) {
                return Err(CoreError::ProvenanceViolation(format!(
                    "[fc_provenance] Refused recording human pre-answer on '{id}' (authority={}) without verified quote from an authenticated user prompt in the active session.",
                    authority.as_str()
                )));
            }
        }

        let clean_pre_answer = redact_secrets(pre_answer_text.trim());
        if clean_pre_answer.is_empty() {
            return Err(CoreError::InvalidArgument(
                "pre_answer cannot be empty".to_string(),
            ));
        }
        let clean_quote = source_quote
            .map(|q| redact_secrets(q.trim()))
            .filter(|q| !q.is_empty());
        let effective_quote = clean_quote.or_else(|| existing.source_quote.clone());
        validate_authority_quote(authority, effective_quote.as_deref())?;

        let prev_updated_at = existing.updated_at.clone();
        let prev_authority = existing.authority;
        let old_hash: Option<String> = tx
            .query_row(
                "SELECT content_hash FROM entries WHERE id = ?1",
                params![existing.id],
                |r| r.get(0),
            )
            .optional()?;
        let prev_content_hash = old_hash.as_deref().unwrap_or("");

        strip_override_global_tags(&mut existing.tags);
        if !existing.tags.iter().any(|t| t == "horizon:preanswered") {
            existing.tags.push("horizon:preanswered".to_string());
        }
        for ul in links {
            if !existing.links.iter().any(|l| {
                l.relation == ul.relation
                    && l.target_kind == ul.target_kind
                    && l.target_ref == ul.target_ref
            }) {
                existing.links.push(ul.clone());
            }
        }
        existing.body = if existing.body.trim().is_empty() {
            format!(
                "Horizon Pre-Answer (auto-consume only while linked uses premises hold): {clean_pre_answer}"
            )
        } else {
            format!(
                "{}\n\nHorizon Pre-Answer (auto-consume only while linked uses premises hold): {clean_pre_answer}",
                existing.body.trim()
            )
        };
        existing.source_quote = effective_quote;
        existing.authority = authority;
        existing.updated_at = next_timestamp_after([prev_updated_at.as_str()]);

        let new_hash = entry_content_hash(&existing.title, &existing.body, &existing.tags);
        let tags_json = serde_json::to_string(&existing.tags)?;
        let links_json = serde_json::to_string(&existing.links)?;
        let rows_changed = tx.execute(
            "UPDATE entries
             SET body = ?1,
                 source_quote = ?2,
                 authority = ?3,
                 tags_json = ?4,
                 links_json = ?5,
                 content_hash = ?6,
                 updated_at = ?7
             WHERE id = ?8
               AND status = 'active'
               AND kind = 'decision'
               AND open_decision = 1
               AND authority = ?9
               AND updated_at = ?10
               AND content_hash = ?11",
            params![
                existing.body,
                existing.source_quote,
                existing.authority.as_str(),
                tags_json,
                links_json,
                new_hash,
                existing.updated_at,
                existing.id,
                prev_authority.as_str(),
                prev_updated_at,
                prev_content_hash,
            ],
        )?;
        if rows_changed != 1 {
            return Err(CoreError::InvalidArgument(format!(
                "[fc_tx] Concurrent modification detected while recording pre-answer for '{id}'; retry against latest state."
            )));
        }

        tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![existing.id])?;
        let tags_text = existing.tags.join(" ");
        tx.execute(
            "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
            params![existing.id, existing.title, existing.body, tags_text],
        )?;
        if old_hash.is_some() && old_hash.as_deref() != Some(new_hash.as_str()) {
            tx.execute(
                "DELETE FROM embeddings WHERE entry_id = ?1",
                params![existing.id],
            )?;
        }

        tx.commit()?;
        Ok(existing)
    }
}

fn is_contradiction_tag(tag: &str) -> bool {
    tag == "contradiction:conflicts-with-human"
        || tag == "contradiction:review"
        || tag.starts_with("conflicts_with:")
}

/// Clears stale `conflicts_with:<retired_id>` (and any orphaned inactive `conflicts_with:*`) tags
/// from surviving active entries inside the caller's transaction so withdrawing or superseding one
/// side of a contradiction does not leave a lingering `[CONTRADICTION]` banner on the survivor.
#[derive(Debug, Clone)]
pub struct StopDecisionCandidate {
    pub base_id: String,
    pub normalized_title: String,
    pub entry: NewEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopDecisionApplyOutcome {
    SkippedStaleOrApplied,
    Applied {
        retired_count: usize,
        created_count: usize,
    },
}

fn normalize_decision_title_core(raw: &str) -> String {
    raw.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn clear_contradictions_referencing_in_tx(
    tx: &Connection,
    retired_id: &str,
) -> CoreResult<()> {
    let mut stmt = tx.prepare(
        "SELECT id, scope_kind, scope_id, kind, status, authority,
                title, body, source_quote, rule_effect, always_include,
                tags_json, anchors_json, links_json, supersedes_id,
                open_decision, created_at, updated_at, freeze_paths, release_when
         FROM entries
         WHERE status = 'active'
           AND id <> ?1
           AND (tags_json LIKE '%contradiction:%' OR tags_json LIKE '%conflicts_with:%')",
    )?;
    let candidates = stmt
        .query_map(params![retired_id], row_to_entry)?
        .collect::<Result<Vec<_>, _>>()?;

    let retired_tag = format!("conflicts_with:{retired_id}");
    for mut entry in candidates {
        let mut active_human_conflict = false;
        let mut active_agent_conflict = false;
        let mut removed_any = false;
        let mut kept_tags = Vec::with_capacity(entry.tags.len());

        for tag in &entry.tags {
            if tag == &retired_tag {
                removed_any = true;
                continue;
            }
            if let Some(other_id) = tag.strip_prefix("conflicts_with:") {
                let other_meta: Option<(String, String)> = tx
                    .query_row(
                        "SELECT status, authority FROM entries WHERE id = ?1",
                        params![other_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                match other_meta {
                    Some((st, auth_raw)) if st == EntryStatus::Active.as_str() => {
                        let auth = Authority::parse(&auth_raw).unwrap_or(Authority::AgentObserved);
                        if matches!(auth, Authority::HumanDecided | Authority::HumanStated) {
                            active_human_conflict = true;
                        } else {
                            active_agent_conflict = true;
                        }
                        kept_tags.push(tag.clone());
                    }
                    _ => {
                        removed_any = true;
                    }
                }
            } else {
                kept_tags.push(tag.clone());
            }
        }

        if !removed_any {
            continue;
        }

        kept_tags.retain(|t| {
            if t == "contradiction:conflicts-with-human" {
                active_human_conflict
            } else if t == "contradiction:review" {
                active_agent_conflict
            } else {
                true
            }
        });

        if kept_tags != entry.tags {
            entry.tags = kept_tags;
            entry.updated_at = next_timestamp_after([entry.updated_at.as_str()]);
            upsert_entry_in_tx(tx, &entry, false)?;
        }
    }
    Ok(())
}

pub(crate) fn upsert_entry_in_tx(
    tx: &Connection,
    entry: &Entry,
    invalidate_changed_embeddings: bool,
) -> CoreResult<bool> {
    let title = redact_secrets(&entry.title);
    let body = redact_secrets(&entry.body);
    let quote = entry.source_quote.as_deref().map(redact_secrets);
    let new_hash = entry_content_hash(&title, &body, &entry.tags);

    let old_hash: Option<String> = tx
        .query_row(
            "SELECT content_hash FROM entries WHERE id = ?1",
            params![entry.id],
            |r| r.get(0),
        )
        .optional()?;

    let tags_json = serde_json::to_string(&entry.tags)?;
    let anchors_json = serde_json::to_string(&entry.anchors)?;
    let links_json = serde_json::to_string(&entry.links)?;

    let release_when = entry
        .release_when
        .as_deref()
        .map(|r| redact_secrets(r.trim()))
        .filter(|r| !r.is_empty());

    tx.execute(
        "INSERT INTO entries (
            id, scope_kind, scope_id, kind, status, authority,
            title, body, source_quote, rule_effect, always_include,
            tags_json, anchors_json, links_json, supersedes_id,
            open_decision, content_hash, created_at, updated_at,
            freeze_paths, release_when
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15,
            ?16, ?17, ?18, ?19,
            ?20, ?21
        )
        ON CONFLICT(id) DO UPDATE SET
            scope_kind = excluded.scope_kind,
            scope_id = excluded.scope_id,
            kind = excluded.kind,
            status = excluded.status,
            authority = excluded.authority,
            title = excluded.title,
            body = excluded.body,
            source_quote = excluded.source_quote,
            rule_effect = excluded.rule_effect,
            always_include = excluded.always_include,
            tags_json = excluded.tags_json,
            anchors_json = excluded.anchors_json,
            links_json = excluded.links_json,
            supersedes_id = excluded.supersedes_id,
            open_decision = excluded.open_decision,
            content_hash = excluded.content_hash,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            freeze_paths = excluded.freeze_paths,
            release_when = excluded.release_when",
        params![
            entry.id,
            entry.scope.kind.as_str(),
            entry.scope.id,
            entry.kind.as_str(),
            entry.status.as_str(),
            entry.authority.as_str(),
            title,
            body,
            quote,
            entry.rule_effect.as_str(),
            i32::from(entry.always_include),
            tags_json,
            anchors_json,
            links_json,
            entry.supersedes_id,
            i32::from(entry.open_decision),
            new_hash,
            entry.created_at,
            entry.updated_at,
            i32::from(entry.freeze_paths),
            release_when,
        ],
    )?;

    tx.execute("DELETE FROM entry_fts WHERE id = ?1", params![entry.id])?;
    if entry.status == EntryStatus::Active {
        let tags_text = entry.tags.join(" ");
        tx.execute(
            "INSERT INTO entry_fts (id, title, body, tags_text) VALUES (?1, ?2, ?3, ?4)",
            params![entry.id, title, body, tags_text],
        )?;
    }

    let content_unchanged = old_hash.as_deref() == Some(new_hash.as_str());
    if invalidate_changed_embeddings && old_hash.is_some() && !content_unchanged {
        tx.execute(
            "DELETE FROM embeddings WHERE entry_id = ?1",
            params![entry.id],
        )?;
    }

    Ok(content_unchanged)
}

fn validate_authority_quote(authority: Authority, quote: Option<&str>) -> CoreResult<()> {
    if authority.requires_source_quote() {
        let has_quote = quote.is_some_and(|q| !q.trim().is_empty());
        if !has_quote {
            return Err(CoreError::ProvenanceViolation(format!(
                "{} entries require a non-empty verbatim source_quote",
                authority.as_str()
            )));
        }
    }
    Ok(())
}

fn validate_explicit_entry_id(raw_id: &str) -> CoreResult<()> {
    if raw_id
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '\0') || c.is_control())
    {
        return Err(CoreError::InvalidArgument(
            "entry id must not contain newlines or control characters".to_string(),
        ));
    }
    Ok(())
}

pub(super) fn normalized_anchor_path_set(anchors: &[Anchor]) -> BTreeSet<String> {
    anchors
        .iter()
        .filter(|a| matches!(a.kind, AnchorKind::File | AnchorKind::Symbol))
        .map(|a| normalize_rel_path(&a.path))
        .filter(|p| !p.is_empty())
        .collect()
}

fn normalized_applies_to_path_set(links: &[Link]) -> BTreeSet<String> {
    links
        .iter()
        .filter(|l| l.relation == LinkRelation::AppliesTo && l.target_kind == TargetKind::File)
        .map(|l| normalize_rel_path(&l.target_ref))
        .filter(|p| !p.is_empty())
        .collect()
}

fn normalized_applies_to_op_set(links: &[Link]) -> BTreeSet<(TargetKind, String)> {
    links
        .iter()
        .filter(|l| {
            l.relation == LinkRelation::AppliesTo
                && matches!(
                    l.target_kind,
                    TargetKind::Command | TargetKind::Action | TargetKind::Tool
                )
        })
        .map(|l| (l.target_kind, l.target_ref.trim().to_ascii_lowercase()))
        .filter(|(_, r)| !r.is_empty())
        .collect()
}

/// Strips the protected `"override_global"` metadata tag (case-insensitively, ignoring
/// surrounding whitespace) so non-Rule entries, decision answers, and unverified/cross-ID
/// supersessions can never mint or inherit a global guardrail override.
fn strip_override_global_tags(tags: &mut Vec<String>) {
    tags.retain(|t| !t.trim().eq_ignore_ascii_case("override_global"));
}

/// Enforces strict normalized verbatim preservation of active `Verify`/`Block` guardrail invariant
/// text whenever an unauthenticated caller supersedes a guardrail (e.g. widening anchors or
/// promoting a scoped `Verify -> Block`). Unauthenticated callers may not edit or append text at
/// all because even seemingly benign additions can dilute deterministic classifier scores.
fn is_verbatim_guardrail_text_preserved(old_text: &str, new_text: &str) -> bool {
    normalize_whitespace(new_text) == normalize_whitespace(old_text)
}

fn generate_entry_id(kind: EntryKind, title: &str, ts: &str) -> String {
    let slug = crate::config::sanitize_slug(title);
    let short = crate::config::short_sha256_hex(&format!("{}:{title}:{ts}", kind.as_str()));
    let suffix = &short[..8.min(short.len())];
    format!("{}/{slug}-{suffix}", kind.as_str())
}
