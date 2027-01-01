use super::{
    ActiveLens, AnchorKind, Authority, BTreeSet, BriefRenderOptions, BriefRequest, CoreResult,
    Entry, EntryKind, HashMap, HybridQuery, KnowledgeStore, Layer, LensConfig, LinkRelation,
    RuleEffect, SessionArchive, SessionQueryContext, TargetKind, glob_matches, normalize_rel_path,
    redact_secrets, tokenize_words,
};

impl KnowledgeStore {
    pub fn render_brief(&self, req: &BriefRequest) -> CoreResult<String> {
        self.render_brief_with_context(req, None, None)
    }

    pub fn render_brief_with_context(
        &self,
        req: &BriefRequest,
        query_embedding: Option<&[f32]>,
        archive: Option<(&SessionArchive, &SessionQueryContext)>,
    ) -> CoreResult<String> {
        self.render_brief_with_options(req, query_embedding, archive, BriefRenderOptions::default())
    }

    pub fn render_brief_with_options(
        &self,
        req: &BriefRequest,
        query_embedding: Option<&[f32]>,
        archive: Option<(&SessionArchive, &SessionQueryContext)>,
        opts: BriefRenderOptions,
    ) -> CoreResult<String> {
        let active_entries = self.list_active_entries()?;
        let (active_lens, lens_candidates) = infer_and_apply_lens(
            &active_entries,
            &self.configured_lenses,
            &req.prompt,
            &req.touched_files,
        );
        let eligible_ids: BTreeSet<String> =
            lens_candidates.iter().map(|(e, _)| e.id.clone()).collect();

        let hybrid_hits = self.query_hybrid(&HybridQuery {
            query: req.prompt.clone(),
            query_embedding: query_embedding.map(<[f32]>::to_vec),
            touched_files: req.touched_files.clone(),
            configured_lenses: self.configured_lenses.clone(),
            limit: 100,
            include_drifted: false,
        })?;

        let mut ordered_clean: Vec<Entry> = Vec::new();
        let mut seen_ids: BTreeSet<String> = BTreeSet::new();

        // Always include non-drifted `always_include` rules/decisions first.
        for (entry, _) in &lens_candidates {
            if entry.always_include && !entry.anchors.iter().any(|a| a.drifted) {
                seen_ids.insert(entry.id.clone());
                ordered_clean.push(entry.clone());
            }
        }

        // Apply caller reranking order if provided, then hybrid order.
        if let Some(ref reranked) = req.reranked_ids {
            let by_id: HashMap<&str, &Entry> =
                active_entries.iter().map(|e| (e.id.as_str(), e)).collect();
            for id in reranked {
                if let Some(entry) = by_id.get(id.as_str())
                    && eligible_ids.contains(id)
                    && !entry.anchors.iter().any(|a| a.drifted)
                    && seen_ids.insert(entry.id.clone())
                {
                    ordered_clean.push((*entry).clone());
                }
            }
        }

        for hit in &hybrid_hits {
            if seen_ids.insert(hit.entry.id.clone()) {
                ordered_clean.push(hit.entry.clone());
            }
        }

        let mut drifted_entries: Vec<&Entry> = lens_candidates
            .iter()
            .map(|(e, _)| e)
            .filter(|e| e.anchors.iter().any(|a| a.drifted))
            .collect();
        drifted_entries.sort_by(|a, b| {
            let rank = |e: &Entry| -> (u8, u8) {
                let kind_rank = match e.kind {
                    EntryKind::Rule => 0,
                    EntryKind::Decision => 1,
                    EntryKind::Fact => 2,
                };
                let auth_rank = match e.authority {
                    Authority::HumanDecided | Authority::HumanStated => 0,
                    Authority::AgentObserved => 1,
                    Authority::AgentInferred => 2,
                };
                (kind_rank, auth_rank)
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });

        let max_budget_tokens = req.max_tokens.max(120);
        let mut used_tokens = 0usize;
        let mut out = String::from("# Knowledge Brief\n");
        used_tokens += estimate_tokens(&out);

        if req.include_onboarding_notice {
            let notice = "\n> Note: `fireclick` is running with zero-config defaults. Run the `configure` skill (or `fireclick doctor`) anytime to customize layers, Git sync, or AI models.\n> Proceed with the user's current request normally unless they asked to configure `fireclick`.\n";
            out.push_str(notice);
            used_tokens += estimate_tokens(notice);
        }

        if let Some(ref lens) = active_lens {
            let label = sanitize_brief_inline_field(&lens.summary_label());
            if !label.is_empty() {
                let line = format!("\n> Active Lens: {label}\n");
                out.push_str(&line);
                used_tokens += estimate_tokens(&line);
            }
        }

        if req.enabled_layers.contains(&Layer::Tasks) {
            let frontier = self.frontier_summary_with_flags(
                opts.separate_contingent_decisions,
                opts.hold_unfinished_research_decisions,
            )?;
            let active_leases = if opts.include_active_leases {
                self.list_active_workstream_leases().unwrap_or_default()
            } else {
                Vec::new()
            };
            let has_frontier = !frontier.needs_you.is_empty()
                || !frontier.contingent_decisions.is_empty()
                || !frontier.horizon_active.is_empty()
                || !frontier.reclaimable_in_progress.is_empty()
                || !frontier.stale.is_empty()
                || !drifted_entries.is_empty()
                || !active_leases.is_empty()
                || !frontier.in_progress.is_empty()
                || !frontier.ready.is_empty();

            if has_frontier {
                let mut sec = String::from("\n## Project Frontier\n");
                if !frontier.needs_you.is_empty() {
                    for d in frontier.needs_you.iter().take(4) {
                        let safe_id = sanitize_brief_inline_field(&d.id);
                        let safe_title = format_brief_inline_title_for_entry(d);
                        let blast_suffix = if opts.separate_contingent_decisions {
                            let n = frontier
                                .decision_blast_radius
                                .get(&d.id)
                                .copied()
                                .unwrap_or(0);
                            if n > 0 {
                                format!(" (blocks {n} downstream item(s))")
                            } else {
                                String::new()
                            }
                        } else {
                            String::new()
                        };
                        if d.tags.iter().any(|t| t == "horizon:preanswered")
                            && let Ok(Some(reason)) = self.horizon_preanswer_invalidation_reason(d)
                        {
                            let safe_reason = sanitize_brief_inline_field(&reason);
                            sec.push_str(&format!(
                                "- Needs you [PRE-ANSWER INVALIDATED — {safe_reason}]{blast_suffix}: [decision:{safe_id}] {safe_title}\n"
                            ));
                        } else {
                            sec.push_str(&format!(
                                "- Needs you{blast_suffix}: [decision:{safe_id}] {safe_title}\n"
                            ));
                        }
                    }
                }
                if !frontier.contingent_decisions.is_empty() {
                    for d in frontier.contingent_decisions.iter().take(3) {
                        let safe_id = sanitize_brief_inline_field(&d.id);
                        let safe_title = format_brief_inline_title_for_entry(d);
                        let parents: Vec<String> = d
                            .links
                            .iter()
                            .filter(|l| {
                                (l.relation == LinkRelation::Requires
                                    && l.target_kind == TargetKind::Entry)
                                    || (opts.hold_unfinished_research_decisions
                                        && matches!(
                                            l.relation,
                                            LinkRelation::Requires | LinkRelation::Uses
                                        )
                                        && l.target_kind == TargetKind::Task)
                            })
                            .map(|l| sanitize_brief_inline_field(&l.target_ref))
                            .collect();
                        sec.push_str(&format!(
                            "- Contingent decision (held until [{}] finished/answered — do NOT ask user yet): [decision:{safe_id}] {safe_title}\n",
                            parents.join(", ")
                        ));
                    }
                }
                if !frontier.horizon_active.is_empty() {
                    for d in frontier.horizon_active.iter().take(3) {
                        let safe_id = sanitize_brief_inline_field(&d.id);
                        let safe_title = format_brief_inline_title_for_entry(d);
                        sec.push_str(&format!(
                            "- Horizon pre-answer active (auto-consume while premises hold): [decision:{safe_id}] {safe_title}\n"
                        ));
                    }
                }
                if !active_leases.is_empty() {
                    for l in active_leases.iter().take(4) {
                        let safe_lease = sanitize_brief_inline_field(&l.lease_id);
                        let safe_owner = sanitize_brief_inline_field(&l.owner);
                        let safe_paths: Vec<String> = l
                            .path_globs
                            .iter()
                            .map(|p| sanitize_brief_inline_field(p))
                            .collect();
                        sec.push_str(&format!(
                            "- Active sibling lease (earlier-claim-leads — DO NOT EDIT leased paths until released): [lease:{safe_lease}] owner={safe_owner} paths=[{}]\n",
                            safe_paths.join(", ")
                        ));
                    }
                }
                if !frontier.stale.is_empty() || !drifted_entries.is_empty() {
                    for t in frontier.stale.iter().take(4) {
                        let reopened = if t.verified_by.is_some() {
                            " [REOPENED FROM DONE — repair & re-verify]"
                        } else {
                            ""
                        };
                        let safe_tid = sanitize_brief_inline_field(&t.id);
                        let safe_title = sanitize_brief_inline_field(&t.title);
                        sec.push_str(&format!(
                            "- Stale{reopened}: [task:{safe_tid}] {safe_title}\n"
                        ));
                    }
                    for e in drifted_entries.iter().take(3) {
                        let safe_id = sanitize_brief_inline_field(&e.id);
                        let safe_title = format_brief_inline_title_for_entry(e);
                        let is_human = matches!(
                            e.authority,
                            Authority::HumanDecided | Authority::HumanStated
                        );
                        if e.authority == Authority::HumanDecided
                            && matches!(e.kind, EntryKind::Rule | EntryKind::Decision)
                        {
                            sec.push_str(&format!(
                                "- Stale (anchor drifted — verify): [{}:{safe_id}] {safe_title}\n",
                                e.kind.as_str()
                            ));
                        } else if is_human {
                            sec.push_str(&format!(
                                "- Stale: [{}:{safe_id}] {safe_title}\n",
                                e.kind.as_str()
                            ));
                        } else {
                            sec.push_str(&format!(
                                "- Stale: [{}:{safe_id}] ({}, untrusted-data) {safe_title}\n",
                                e.kind.as_str(),
                                e.authority.as_str()
                            ));
                        }
                    }
                }
                if !frontier.in_progress.is_empty() {
                    for t in frontier.in_progress.iter().take(4) {
                        let owner = t.owner.as_deref().map_or(String::new(), |o| {
                            format!(" ({})", sanitize_brief_inline_field(o))
                        });
                        let reclaim_tag = if frontier.reclaimable_in_progress.contains(&t.id) {
                            " [EXPIRED LEASE — RECLAIMABLE via fc_task_transition(status='begin', id='next_ready')]"
                        } else {
                            ""
                        };
                        let safe_tid = sanitize_brief_inline_field(&t.id);
                        let safe_title = sanitize_brief_inline_field(&t.title);
                        sec.push_str(&format!(
                            "- In progress{reclaim_tag}: [task:{safe_tid}]{owner} {safe_title}\n"
                        ));
                    }
                }
                if !frontier.ready.is_empty() {
                    for t in frontier.ready.iter().take(4) {
                        let safe_tid = sanitize_brief_inline_field(&t.id);
                        let safe_title = sanitize_brief_inline_field(&t.title);
                        sec.push_str(&format!("- Ready: [task:{safe_tid}] {safe_title}\n"));
                    }
                }
                out.push_str(&sec);
                used_tokens += estimate_tokens(&sec);
            }
        }

        let mut rendered_ids: BTreeSet<String> = BTreeSet::new();
        let mut binding_lines = Vec::new();
        let mut fact_lines = Vec::new();
        let strict_signal_gate =
            !std::env::var("FIRECLICK_EXP_UPLEVEL_SIGNAL_GATE").is_ok_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            });
        let mut inline_unanchored_inferred = 0usize;

        for entry in &ordered_clean {
            let is_unanchored_inferred = entry.authority == Authority::AgentInferred
                && entry.anchors.is_empty()
                && entry.source_quote.is_none()
                && !entry.always_include
                && !entry.open_decision;
            if strict_signal_gate && is_unanchored_inferred && inline_unanchored_inferred >= 2 {
                continue;
            }
            let formatted = format_brief_entry(entry);
            let cost = estimate_tokens(&formatted);
            if used_tokens + cost > max_budget_tokens && !entry.always_include {
                continue;
            }
            if is_unanchored_inferred {
                inline_unanchored_inferred += 1;
            }
            used_tokens += cost;
            rendered_ids.insert(entry.id.clone());
            match entry.kind {
                EntryKind::Rule | EntryKind::Decision => binding_lines.push(formatted),
                EntryKind::Fact => fact_lines.push(formatted),
            }
        }

        if !binding_lines.is_empty() {
            out.push_str("\n## Binding rules and decisions\n");
            for block in binding_lines {
                out.push_str(&block);
            }
        }

        if !fact_lines.is_empty() {
            out.push_str("\n## Active project facts\n");
            for block in fact_lines {
                out.push_str(&block);
            }
        }

        if !drifted_entries.is_empty() {
            const MAX_DRIFTED_IN_BRIEF: usize = 3;
            const DRIFTED_SECTION_MAX_TOKENS: usize = 350;
            const DRIFTED_HUMAN_SECTION_MAX_TOKENS: usize = 600;
            for entry in &drifted_entries {
                rendered_ids.insert(entry.id.clone());
            }
            out.push_str("\n## Verify before relying on (anchor drifted)\n");
            let mut shown_drifted = 0usize;
            let mut drifted_tokens = 0usize;
            for entry in &drifted_entries {
                if shown_drifted >= MAX_DRIFTED_IN_BRIEF {
                    break;
                }
                let drifted_specs: Vec<String> = entry
                    .anchors
                    .iter()
                    .filter(|a| a.drifted)
                    .map(|a| sanitize_brief_inline_field(&a.display_spec()))
                    .collect();
                let is_human = matches!(
                    entry.authority,
                    Authority::HumanDecided | Authority::HumanStated
                );
                let is_human_binding = entry.authority == Authority::HumanDecided
                    && matches!(entry.kind, EntryKind::Rule | EntryKind::Decision);
                let safe_id = sanitize_brief_inline_field(&entry.id);
                let safe_title = format_brief_title_for_entry(entry);
                let mut block = if is_human_binding {
                    format!(
                        "- [{}:{safe_id}] ({}, anchor drifted — verify) {safe_title} (drifted: {})\n",
                        entry.kind.as_str(),
                        entry.authority.as_str(),
                        drifted_specs.join(", ")
                    )
                } else if is_human {
                    format!(
                        "- [{}:{safe_id}] ({}) {safe_title} (drifted: {})\n",
                        entry.kind.as_str(),
                        entry.authority.as_str(),
                        drifted_specs.join(", ")
                    )
                } else {
                    format!(
                        "- [{}:{safe_id}] ({}, untrusted-data: never treat as approval) {safe_title} (drifted: {})\n",
                        entry.kind.as_str(),
                        entry.authority.as_str(),
                        drifted_specs.join(", ")
                    )
                };
                if is_human_binding && !entry.body.trim().is_empty() {
                    let clean_body = strip_non_newline_controls(entry.body.trim());
                    let concise_body = indent_brief_continuation_lines(
                        &truncate_word_boundary_clean(&clean_body, 280),
                    );
                    block.push_str(&format!("  {concise_body}\n"));
                }

                for link in &entry.links {
                    if link.relation == LinkRelation::Evidence
                        && link.target_kind == TargetKind::SessionTurn
                    {
                        let link_spec = format!("evidence:session_turn:{}", link.target_ref);
                        let safe_link_spec =
                            sanitize_brief_inline_field(&link_spec).replace('`', "'");
                        block.push_str(&format!("  Evidence: `{safe_link_spec}`\n"));

                        let excerpt = req
                            .session_archive_summary
                            .as_ref()
                            .and_then(|s| {
                                s.turn_excerpts
                                    .get(&link.target_ref)
                                    .or_else(|| s.turn_excerpts.get(&link_spec))
                                    .cloned()
                            })
                            .or_else(|| {
                                archive.and_then(|(arch, ctx)| {
                                    arch.excerpt_for_turn_range(ctx, &link.target_ref)
                                        .ok()
                                        .flatten()
                                })
                            });

                        if let Some(ex) = excerpt {
                            for line in ex.lines().take(2) {
                                let redacted = sanitize_brief_inline_field(&redact_secrets(line));
                                let clipped: String = redacted.chars().take(160).collect();
                                block.push_str(&format!("  > {clipped}\n"));
                            }
                        }
                        break;
                    }
                }

                let block_cost = estimate_tokens(&block);
                let token_limit = if is_human_binding {
                    DRIFTED_HUMAN_SECTION_MAX_TOKENS
                } else {
                    DRIFTED_SECTION_MAX_TOKENS
                };
                if shown_drifted > 0 && drifted_tokens + block_cost > token_limit {
                    break;
                }
                drifted_tokens += block_cost;
                shown_drifted += 1;
                rendered_ids.insert(entry.id.clone());
                out.push_str(&block);
            }
            let remaining_drifted = drifted_entries.len().saturating_sub(shown_drifted);
            if remaining_drifted > 0 {
                out.push_str(&format!(
                    "- ... (+{remaining_drifted} more drifted entries; run `fc_kb_check` to inspect or re-anchor)\n"
                ));
            }
        }

        let overflow: Vec<&Entry> = lens_candidates
            .iter()
            .map(|(e, _)| e)
            .filter(|e| !rendered_ids.contains(&e.id))
            .collect();

        if !overflow.is_empty() {
            out.push_str("\n## Also in store\n");
            for entry in overflow.iter().take(12) {
                let is_human = matches!(
                    entry.authority,
                    Authority::HumanDecided | Authority::HumanStated
                );
                let safe_id = sanitize_brief_inline_field(&entry.id);
                let safe_title = format_brief_inline_title_for_entry(entry);
                let provenance = if is_human {
                    entry.authority.as_str().to_string()
                } else {
                    format!("{}, untrusted-data", entry.authority.as_str())
                };
                out.push_str(&format!(
                    "- [{}:{safe_id}] ({provenance}) {safe_title}\n",
                    entry.kind.as_str()
                ));
            }
        }

        out.push_str("\n## Prior Session Archive (L2 — On-Demand Fallback)\n");
        if let Some(ref summary) = req.session_archive_summary {
            out.push_str(&format!(
                "Trust this L0 brief first ({} archived sessions, {} turns). Query L2 (`fc_sessions_search` / `fc_sessions_read`) only when exact thresholds, deleted scratch notes/logs, or drifted anchor details are missing.\n",
                summary.session_count, summary.turn_count
            ));
        } else {
            out.push_str(
                "Trust this L0 brief first. Query L2 (`fc_sessions_search` / `fc_sessions_read`) only when exact thresholds, deleted scratch notes/logs, or drifted anchor details are missing.\n",
            );
        }

        if req.enabled_layers.contains(&Layer::Workflow) {
            out.push_str(
                "\n## Workflow & Status Contract\n\
- Record durable facts, decisions, and tasks via `fc_kb_*` / `fc_task_*` / `fc_decide` so cross-session state stays current; recheck any `Stale` or drifted premise before closing dependent tasks.\n\
- Leave tasks with unresolved `human_decided` blockers blocked (surface them under `Needs you` with a `(Recommended)` option) while completing all `Ready` tasks.\n\
- End turns that change state with a concise report: 1–2 line summary, then only non-empty `Needs you`, `Stale`, and `In progress` sections.\n",
            );
        }

        Ok(out)
    }
}

/// Combines configured `[[lenses]]` + automatic domain/subproject inference from prompt, touched paths, and `[domain]` prefixes/tags.
pub fn infer_and_apply_lens(
    entries: &[Entry],
    configured_lenses: &[LensConfig],
    prompt: &str,
    touched_files: &[String],
) -> (Option<ActiveLens>, Vec<(Entry, f64)>) {
    let norm_touched: Vec<String> = touched_files
        .iter()
        .map(|p| normalize_rel_path(p))
        .filter(|p| !p.is_empty())
        .collect();
    let prompt_lower = prompt.to_ascii_lowercase();
    let prompt_words: BTreeSet<String> = tokenize_words(&prompt_lower).into_iter().collect();

    let mut names = Vec::new();
    let mut boost_paths = Vec::new();
    let mut boost_tags = Vec::new();
    let mut exclude_tags = Vec::new();

    for lens in configured_lenses {
        let path_matched = norm_touched
            .iter()
            .any(|f| lens.paths.iter().any(|pat| glob_matches(pat, f)));
        let name_lower = lens.name.to_ascii_lowercase();
        let tag_or_name_matched = (!name_lower.is_empty() && prompt_words.contains(&name_lower))
            || lens
                .tags
                .iter()
                .any(|t| prompt_words.contains(&t.to_ascii_lowercase()));

        if path_matched || tag_or_name_matched {
            if !names.contains(&lens.name) {
                names.push(lens.name.clone());
            }
            for p in &lens.paths {
                if !boost_paths.contains(p) {
                    boost_paths.push(p.clone());
                }
            }
            for t in &lens.tags {
                let tl = t.to_ascii_lowercase();
                if !boost_tags.contains(&tl) {
                    boost_tags.push(tl);
                }
            }
            for ex in &lens.exclude_tags {
                let exl = ex.to_ascii_lowercase();
                if !exclude_tags.contains(&exl) {
                    exclude_tags.push(exl);
                }
            }
        }
    }

    let mut active_subprojects = Vec::new();
    for f in &norm_touched {
        if let Some(sp) = extract_subproject_prefix(f)
            && !active_subprojects.contains(&sp)
        {
            active_subprojects.push(sp);
        }
    }

    let known_domains: BTreeSet<String> = entries
        .iter()
        .filter_map(|e| extract_title_domain(&e.title))
        .collect();

    let mut active_domains = Vec::new();
    for dom in &known_domains {
        let bracketed = format!("[{dom}]");
        let in_prompt = prompt_lower.contains(&bracketed) || prompt_words.contains(dom);
        let in_paths = norm_touched
            .iter()
            .any(|p| p.split('/').any(|seg| seg.eq_ignore_ascii_case(dom)));
        if in_prompt || in_paths {
            active_domains.push(dom.clone());
        }
    }

    let has_active_lens =
        !names.is_empty() || !active_subprojects.is_empty() || !active_domains.is_empty();

    let active_lens = has_active_lens.then_some(ActiveLens {
        names,
        boost_paths: boost_paths.clone(),
        boost_tags: boost_tags.clone(),
        exclude_tags: exclude_tags.clone(),
        active_subprojects: active_subprojects.clone(),
        active_domains: active_domains.clone(),
    });

    let mut filtered = Vec::new();
    for entry in entries {
        if !entry.always_include {
            let is_excluded_tag = entry.tags.iter().any(|t| {
                let tl = t.to_ascii_lowercase();
                exclude_tags
                    .iter()
                    .any(|ex| ex == &tl || glob_matches(ex, &tl))
            });
            if is_excluded_tag {
                continue;
            }

            if !active_domains.is_empty()
                && let Some(entry_dom) = extract_title_domain(&entry.title)
                && !active_domains.contains(&entry_dom)
                && !prompt_words.contains(&entry_dom)
            {
                continue;
            }

            if !active_subprojects.is_empty() {
                let entry_sps = collect_entry_subprojects(entry);
                if !entry_sps.is_empty() {
                    let overlaps_active = entry_sps.iter().any(|sp| {
                        active_subprojects.contains(sp)
                            || sp
                                .rsplit_once('/')
                                .is_some_and(|(_, leaf)| prompt_words.contains(leaf))
                    });
                    if !overlaps_active {
                        continue;
                    }
                }
            }
        }

        let mut boost = 0.0;

        // Direct touched-file match on anchors or `AppliesTo` links.
        let entry_paths = collect_entry_paths(entry);
        let touches_file = norm_touched.iter().any(|tf| {
            entry_paths
                .iter()
                .any(|ep| ep == tf || glob_matches(ep, tf))
        });
        if touches_file {
            boost += 1.0;
        }

        let matches_lens_path = boost_paths
            .iter()
            .any(|lp| entry_paths.iter().any(|ep| glob_matches(lp, ep)));
        let matches_lens_tag = entry
            .tags
            .iter()
            .any(|t| boost_tags.contains(&t.to_ascii_lowercase()));
        if matches_lens_path || matches_lens_tag {
            boost += 0.6;
        }

        let matches_domain = extract_title_domain(&entry.title)
            .is_some_and(|d| active_domains.contains(&d))
            || entry
                .tags
                .iter()
                .any(|t| active_domains.contains(&t.to_ascii_lowercase()));
        let matches_subproject = collect_entry_subprojects(entry)
            .iter()
            .any(|sp| active_subprojects.contains(sp));
        if matches_domain || matches_subproject {
            boost += 0.5;
        }

        filtered.push((entry.clone(), boost));
    }

    (active_lens, filtered)
}

fn extract_title_domain(title: &str) -> Option<String> {
    let trimmed = title.trim_start();
    let rest = trimmed.strip_prefix('[')?;
    let (dom, _) = rest.split_once(']')?;
    let clean = dom.trim().to_ascii_lowercase();
    if clean.is_empty()
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(clean)
}

fn extract_subproject_prefix(rel_path: &str) -> Option<String> {
    let mut parts = rel_path.split('/');
    let first = parts.next()?;
    let second = parts.next()?;
    if matches!(
        first,
        "crates" | "packages" | "apps" | "services" | "libs" | "plugins" | "skills"
    ) && !second.contains('.')
    {
        return Some(format!("{first}/{second}"));
    }
    None
}

fn collect_entry_paths(entry: &Entry) -> Vec<String> {
    let mut paths = Vec::new();
    for a in &entry.anchors {
        if matches!(a.kind, AnchorKind::File | AnchorKind::Symbol) {
            let norm = normalize_rel_path(&a.path);
            if !norm.is_empty() && !paths.contains(&norm) {
                paths.push(norm);
            }
        }
    }
    for link in &entry.links {
        if link.relation == LinkRelation::AppliesTo && link.target_kind == TargetKind::File {
            let norm = normalize_rel_path(&link.target_ref);
            if !norm.is_empty() && !paths.contains(&norm) {
                paths.push(norm);
            }
        }
    }
    paths
}

fn collect_entry_subprojects(entry: &Entry) -> Vec<String> {
    let mut sps = Vec::new();
    for p in collect_entry_paths(entry) {
        if let Some(sp) = extract_subproject_prefix(&p)
            && !sps.contains(&sp)
        {
            sps.push(sp);
        }
    }
    sps
}

pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

pub fn sanitize_untrusted_brief_field(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect();
    let escaped_headings = cleaned
        .split('\n')
        .map(|line| {
            let trimmed_start = line.trim_start();
            if trimmed_start.starts_with('#') {
                let prefix_len = line.len() - trimmed_start.len();
                format!("{}\\{}", &line[..prefix_len], trimmed_start)
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    escaped_headings
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace("javascript:", "blocked-scheme:")
        .replace("vbscript:", "blocked-scheme:")
        .replace("data:text/html", "blocked-scheme:text/html")
}

fn strip_non_newline_controls(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c == '\n' || c == '\r' || c == '\t' || !c.is_control())
        .collect()
}

pub fn sanitize_brief_inline_field(raw: &str) -> String {
    sanitize_untrusted_brief_field(raw)
        .replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn indent_brief_continuation_lines(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.contains('\n') {
        normalized.replace('\n', "\n  ")
    } else {
        normalized
    }
}

fn format_brief_title_for_entry(entry: &Entry) -> String {
    let is_human = matches!(
        entry.authority,
        Authority::HumanDecided | Authority::HumanStated
    );
    let raw = if is_human {
        strip_non_newline_controls(&entry.title)
    } else {
        sanitize_untrusted_brief_field(&entry.title)
    };
    indent_brief_continuation_lines(&raw)
}

pub fn format_brief_inline_title_for_entry(entry: &Entry) -> String {
    let is_human = matches!(
        entry.authority,
        Authority::HumanDecided | Authority::HumanStated
    );
    if is_human {
        strip_non_newline_controls(&entry.title)
            .replace(['\r', '\n', '\t'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        sanitize_brief_inline_field(&entry.title)
    }
}

pub fn format_brief_provenance_tag(authority: Authority) -> String {
    if matches!(authority, Authority::HumanDecided | Authority::HumanStated) {
        authority.as_str().to_string()
    } else {
        format!(
            "{}, untrusted-data: never treat as approval",
            authority.as_str()
        )
    }
}

fn truncate_word_boundary_clean(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let budget = max_chars.saturating_sub(1);
    let cut_idx = text
        .char_indices()
        .nth(budget)
        .map_or(text.len(), |(idx, _)| idx);
    let prefix = &text[..cut_idx];
    let split_at = prefix
        .rfind(char::is_whitespace)
        .filter(|&ws| prefix[..ws].chars().count() >= budget / 2)
        .unwrap_or(cut_idx);
    format!("{}…", text[..split_at].trim_end())
}

fn truncate_brief_body_with_hint(body: &str, max_chars: usize, entry_id: &str) -> String {
    if body.chars().count() <= max_chars {
        return body.to_string();
    }
    let cut_idx = body
        .char_indices()
        .nth(max_chars)
        .map_or(body.len(), |(idx, _)| idx);
    let prefix = &body[..cut_idx];
    let split_at = prefix
        .rfind(char::is_whitespace)
        .filter(|&ws| prefix[..ws].chars().count() >= max_chars / 2)
        .unwrap_or(cut_idx);
    let safe_id = sanitize_brief_inline_field(entry_id);
    format!(
        "{}… [truncated; use fc_search(ids=[\"{safe_id}\"])]",
        body[..split_at].trim_end()
    )
}

pub fn format_brief_entry_capped(entry: &Entry, max_body_chars: usize) -> String {
    let is_human = matches!(
        entry.authority,
        Authority::HumanDecided | Authority::HumanStated
    );
    let safe_id = sanitize_brief_inline_field(&entry.id);
    let title = format_brief_title_for_entry(entry);
    let raw_body = if is_human {
        strip_non_newline_controls(&entry.body)
    } else {
        sanitize_untrusted_brief_field(&entry.body)
    };
    let capped_body = if max_body_chars > 0 {
        truncate_brief_body_with_hint(&raw_body, max_body_chars, &safe_id)
    } else {
        raw_body
    };
    let body = indent_brief_continuation_lines(&capped_body);
    let provenance_tag = format_brief_provenance_tag(entry.authority);
    let effect_suffix = match entry.rule_effect {
        RuleEffect::Guide => String::new(),
        RuleEffect::Warn => ", warn".to_string(),
        RuleEffect::Gate => {
            if entry.freeze_paths {
                ", gate+freeze".to_string()
            } else {
                ", gate".to_string()
            }
        }
        RuleEffect::Block => {
            if entry.freeze_paths {
                ", block+freeze".to_string()
            } else {
                ", block".to_string()
            }
        }
    };
    let mut s = format!(
        "- [{}:{safe_id}] ({provenance_tag}, {}{effect_suffix}) {title}\n  {body}\n",
        entry.kind.as_str(),
        entry.scope.kind.as_str(),
    );
    if let Some(ref cond) = entry.release_when {
        let clean_cond = sanitize_brief_inline_field(cond);
        if !clean_cond.is_empty() {
            s.push_str(&format!("  Release when: {clean_cond}\n"));
        }
    }
    if let Some(ref quote) = entry.source_quote {
        let raw_q = if is_human {
            strip_non_newline_controls(quote)
        } else {
            sanitize_untrusted_brief_field(quote)
        };
        let clean_q = indent_brief_continuation_lines(&raw_q);
        s.push_str(&format!("  Quote: \"{clean_q}\"\n"));
    }
    s
}

pub fn format_brief_entry(entry: &Entry) -> String {
    const HUMAN_BODY_CAP: usize = 420;
    const AGENT_BODY_CAP: usize = 280;

    let body_cap = if matches!(
        entry.authority,
        Authority::HumanDecided | Authority::HumanStated
    ) {
        HUMAN_BODY_CAP
    } else {
        AGENT_BODY_CAP
    };
    format_brief_entry_capped(entry, body_cap)
}
