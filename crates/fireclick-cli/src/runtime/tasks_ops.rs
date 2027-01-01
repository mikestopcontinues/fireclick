use super::{
    AppRuntime, Authority, BTreeMap, BTreeSet, CliError, CoreError, Entry, EntryKind, EntryStatus,
    FrontierSummary, Link, LinkRelation, NewEntry, NewTask, OpenDecisionInput, RuleEffect,
    SupersedeEntry, TargetKind, TaskGateError, TaskKind, TaskRecord, TaskStatus, TaskUpsertParams,
    TransitionOptions, TriagedFinding, ValidationKind, ValidationRun, ValidationTier,
    ValidationVerdict, Value, claims_unproven_preexisting_failure,
    compute_workspace_diff_fingerprint, decision_dag_and_roles_default_enabled, env,
    env_flag_truthy, exp_overlap_leases_lenses_enabled, exp_p5_epistemic_loops_enabled,
    exp_p5_parallel_briefs_enabled, exp_p5_streams_intake_enabled, exp_p15_validation_gate_enabled,
    exp_r1_consensus_enabled, exp_r2_consensus_enabled, exp_r3_consensus_enabled,
    exp_task_slices_verify_enabled, fs, glob_matches, json, lease_guard_default_enabled,
    normalize_rel_path, resolve_ambient_session_id, safety_anchor_and_upsert_enabled,
    short_sha256_hex,
};

/// Clips `s` to at most `max_bytes` UTF-8 bytes without ever splitting a multi-byte scalar.
fn clip_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &s[..end]
}

impl AppRuntime {
    pub fn upsert_task_command(&self, input: TaskUpsertParams) -> Result<TaskRecord, CliError> {
        let mut req_links = Vec::new();
        for req in &input.requires {
            req_links.push(self.resolve_task_link(LinkRelation::Requires, req)?);
        }
        let mut use_links = Vec::new();
        for u in &input.uses {
            use_links.push(self.resolve_task_link(LinkRelation::Uses, u)?);
        }

        let norm_claims: Vec<String> = input
            .claim_paths
            .into_iter()
            .map(|p| normalize_rel_path(&p))
            .filter(|p| !p.is_empty())
            .collect();

        let task = if let Some(ref existing_id) = input.id
            && let Some(mut existing) = self.store.get_task(existing_id)?
        {
            if let Some(t) = input.title.filter(|s| !s.trim().is_empty()) {
                existing.title = t;
            }
            if let Some(b) = input.spec {
                existing.spec = b;
            }
            if let Some(dw) = input.done_when {
                existing.done_when = dw;
            }
            if let Some(ow) = input.owner {
                existing.owner = Some(ow);
            }
            if let Some(k) = input.kind {
                existing.kind = Some(k);
            }
            if let Some(st) = input
                .stream
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                existing.stream = Some(st);
            }
            if let Some(nbu) = input
                .not_before_utc
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                existing.not_before_utc = Some(nbu);
            }
            if !norm_claims.is_empty() {
                existing.soft_claim_paths = norm_claims;
            }
            if safety_anchor_and_upsert_enabled() && !input.replace_links {
                if !req_links.is_empty() || !use_links.is_empty() {
                    let mut merged: Vec<Link> = Vec::new();
                    // Preserve existing Requires unless caller explicitly supplied new Requires or replace_links.
                    for old in &existing.links {
                        if old.relation == LinkRelation::Requires && req_links.is_empty() {
                            merged.push(old.clone());
                        } else if old.relation == LinkRelation::Uses {
                            if use_links.is_empty() {
                                merged.push(old.clone());
                            } else if old.target_kind == TargetKind::Entry {
                                // Keep still-active Uses entries while pruning superseded/withdrawn ones on update.
                                if let Ok(Some(ent)) = self.store.get_entry(&old.target_ref)
                                    && ent.status == EntryStatus::Active
                                    && !use_links.iter().any(|nl| {
                                        nl.target_kind == old.target_kind
                                            && nl.target_ref == old.target_ref
                                    })
                                {
                                    merged.push(old.clone());
                                }
                            } else if !use_links.iter().any(|nl| {
                                nl.target_kind == old.target_kind && nl.target_ref == old.target_ref
                            }) {
                                merged.push(old.clone());
                            }
                        } else if !matches!(
                            old.relation,
                            LinkRelation::Requires | LinkRelation::Uses
                        ) {
                            merged.push(old.clone());
                        }
                    }
                    for nl in req_links.into_iter().chain(use_links) {
                        if !merged.iter().any(|m| {
                            m.relation == nl.relation
                                && m.target_kind == nl.target_kind
                                && m.target_ref == nl.target_ref
                        }) {
                            merged.push(nl);
                        }
                    }
                    existing.links = merged;
                }
            } else {
                let mut links = req_links;
                links.extend(use_links);
                if !links.is_empty() || input.replace_links {
                    existing.links = links;
                }
            }
            existing.updated_at = fc_core::next_timestamp_after([existing.updated_at.as_str()]);
            self.store.put_task(&existing)?;
            existing
        } else {
            let mut links = req_links;
            links.extend(use_links);
            let title = input
                .title
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| CliError::Usage("task title is required".to_string()))?;
            self.store.create_task_ext(
                NewTask {
                    id: input.id,
                    scope: self.default_scope(),
                    title,
                    spec: input.spec.unwrap_or_default(),
                    done_when: input.done_when.unwrap_or_default(),
                    owner: input.owner,
                    soft_claim_paths: norm_claims,
                    links,
                },
                input.kind,
                input.stream,
                input.not_before_utc,
            )?
        };

        let _ = self.sync_projection_after_write();
        Ok(task)
    }

    pub(super) fn enforce_verified_by_baseline_proof(
        id: &str,
        verified_by: Option<&str>,
    ) -> Result<(), CliError> {
        let Some(vb) = verified_by.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        if exp_r3_consensus_enabled() && claims_unproven_preexisting_failure(vb) {
            return Err(CliError::Usage(format!(
                "[fc_baseline_proof] Task '{id}' cannot dismiss failing checks as pre-existing/flaky (`{vb}`) without reproducing the exact failure on the unchanged baseline (`git worktree`/`git stash` + `base_sha`) or fixing the regression so `0 fail` passes."
            )));
        }
        Ok(())
    }

    pub(super) fn validate_verified_by_quality(id: &str, vb: &str) -> Result<(), CliError> {
        let candidate_vb = vb.trim();
        if candidate_vb.is_empty() {
            return Ok(());
        }
        let lowered = candidate_vb
            .trim_end_matches(['.', '!', '?'])
            .trim()
            .to_ascii_lowercase();
        if candidate_vb.len() < 6
            || matches!(
                lowered.as_str(),
                "done"
                    | "ok"
                    | "okay"
                    | "lgtm"
                    | "looks good"
                    | "checked"
                    | "tested"
                    | "verified"
                    | "yes"
                    | "pass"
                    | "passed"
                    | "fixed"
                    | "complete"
                    | "completed"
                    | "works"
            )
        {
            return Err(CliError::Usage(format!(
                "Task '{id}' cannot use placeholder verified_by='{candidate_vb}'. Run and cite the concrete verification command or test evidence."
            )));
        }
        if exp_r1_consensus_enabled() || exp_r2_consensus_enabled() {
            let lower = candidate_vb.to_ascii_lowercase();
            let is_bare_zero_claim = (lower.contains("0 matches")
                || lower.contains("no matches")
                || lower.contains("0 errors")
                || lower.contains("no errors")
                || lower.contains("0 orphans")
                || lower.contains("0 found")
                || lower.contains("empty output"))
                && !(lower.contains("control")
                    || lower.contains("positive")
                    || lower.contains("seeded")
                    || lower.contains("test")
                    || lower.contains("pass")
                    || lower.contains("assert")
                    || lower.contains("caller"));
            if is_bare_zero_claim {
                return Err(CliError::Usage(format!(
                    "Task '{id}' cannot use a bare zero/empty verification claim (`{candidate_vb}`) without a positive control or passing test assertion proving the check is live."
                )));
            }
        }
        Self::enforce_verified_by_baseline_proof(id, Some(candidate_vb))?;
        Ok(())
    }

    pub fn transition_task_command(
        &self,
        id: &str,
        action: &str,
        mut opts: TransitionOptions,
    ) -> Result<TaskRecord, CliError> {
        if let Some(ref mut claims) = opts.soft_claim_paths {
            *claims = claims
                .iter()
                .map(|p| normalize_rel_path(p))
                .filter(|p| !p.is_empty())
                .collect();
        }

        let action_norm = action.trim().to_ascii_lowercase();
        let is_forced = opts
            .force
            .as_deref()
            .is_some_and(|reason| !reason.trim().is_empty());
        if matches!(action_norm.as_str(), "done" | "complete") && !is_forced {
            if exp_task_slices_verify_enabled() {
                opts.require_verified_by = Some(true);
            }
            let existing_task = self.store.get_task(id)?;
            let effective_vb: Option<String> = opts
                .verified_by
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    existing_task
                        .as_ref()
                        .and_then(|t| t.verified_by.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .map(ToString::to_string);
            if let Some(ref vb) = effective_vb {
                Self::validate_verified_by_quality(id, vb)?;
            }
            // Pin the exact validated evidence string into `opts.verified_by` so SQLite commits
            // the validated evidence rather than re-reading a potentially modified stored value.
            opts.verified_by = effective_vb;

            if exp_p15_validation_gate_enabled()
                && let Some(ref existing_task) = existing_task
            {
                self.enforce_task_validation_gate(id, existing_task)?;
            }

            if let Some(ref vcmd) = self.config.verify_cmd
                && (self.config.verify_cmd_trusted
                    || env_flag_truthy("FIRECLICK_TRUST_REPO_VERIFY_CMD"))
            {
                let out = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(vcmd)
                    .current_dir(&self.config.workspace.workspace_root)
                    .output();
                if let Ok(proc_out) = out
                    && !proc_out.status.success()
                {
                    let stderr = String::from_utf8_lossy(&proc_out.stderr);
                    let stdout = String::from_utf8_lossy(&proc_out.stdout);
                    let combined = format!("{}\n{}", stderr.trim(), stdout.trim());
                    let snippet: String = combined.trim().chars().take(280).collect();
                    return Err(CliError::Usage(format!(
                        "Claim-layer verify_cmd (`{vcmd}`) failed for task '{id}' (exit {}): {snippet}",
                        proc_out.status.code().unwrap_or(1)
                    )));
                }
            }
        } else if !is_forced
            && let Some(vb) = opts
                .verified_by
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            Self::validate_verified_by_quality(id, vb)?;
        }
        let task = if action_norm == "recheck" {
            let note = opts
                .recheck_note
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    CliError::Usage("`task recheck` requires `--recheck-note <note>`".to_string())
                })?;
            self.store.record_task_recheck(id, note)?
        } else {
            let to_status = match action_norm.as_str() {
                "start" | "in_progress" | "in-progress" => TaskStatus::InProgress,
                "block" | "blocked" => TaskStatus::Blocked,
                "open" => TaskStatus::Open,
                "stale" => TaskStatus::Stale,
                "done" | "complete" => TaskStatus::Done,
                "cancel" | "canceled" | "cancelled" => TaskStatus::Canceled,
                other => {
                    return Err(CliError::Usage(format!(
                        "unknown task transition '{other}'"
                    )));
                }
            };
            self.store.transition_task(id, to_status, opts)?
        };

        let _ = self.sync_projection_after_write();
        Ok(task)
    }

    pub fn frontier_status_json(&self) -> Result<(FrontierSummary, Value), CliError> {
        let default_stream = env::var("FIRECLICK_STREAM")
            .ok()
            .filter(|s| !s.trim().is_empty());
        self.frontier_status_json_for_stream(default_stream.as_deref(), false, None)
    }

    pub fn frontier_status_json_for_stream(
        &self,
        stream: Option<&str>,
        include_orient: bool,
        session_id: Option<&str>,
    ) -> Result<(FrontierSummary, Value), CliError> {
        if exp_p5_streams_intake_enabled() {
            self.refresh_external_intake();
        }
        if self.config.workspace.is_git_repo {
            let _ = self
                .store
                .mark_drifted_anchors_fast(&self.config.workspace.workspace_root);
            let _ = self.store.materialize_stale_tasks();
        }
        let clean_stream = stream.map(str::trim).filter(|s| !s.is_empty());
        let frontier = self.store.frontier_summary_for_stream(
            decision_dag_and_roles_default_enabled(),
            exp_r1_consensus_enabled(),
            clean_stream,
        )?;
        let drifted: Vec<Entry> = self
            .store
            .list_active_entries()?
            .into_iter()
            .filter(|e| e.anchors.iter().any(|a| a.drifted))
            .collect();

        let mut val = json!({
            "project_id": self.config.workspace.project_id,
            "layers": self.config.layers,
            "needs_you": frontier.needs_you,
            "horizon_active": frontier.horizon_active,
            "stale": frontier.stale,
            "drifted_entries": drifted,
            "in_progress": frontier.in_progress,
            "ready": frontier.ready,
            "blocked": frontier.blocked,
            "done_count": frontier.done_count,
        });
        if let Some(pending_err) = self.projection_pending_error()
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert(
                "projection_pending_error".to_string(),
                Value::String(pending_err),
            );
        }
        if let Some(st) = clean_stream
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert("stream".to_string(), Value::String(st.to_string()));
        }
        if include_orient
            && let Some(orient) = self.build_cold_start_orientation(session_id, true)
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert("orientation".to_string(), orient);
        }
        if !frontier.reclaimable_in_progress.is_empty()
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert(
                "reclaimable_in_progress".to_string(),
                serde_json::to_value(&frontier.reclaimable_in_progress).unwrap_or(Value::Null),
            );
        }
        if decision_dag_and_roles_default_enabled()
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert(
                "contingent_decisions".to_string(),
                serde_json::to_value(&frontier.contingent_decisions).unwrap_or(Value::Null),
            );
            obj.insert(
                "decision_blast_radius".to_string(),
                serde_json::to_value(&frontier.decision_blast_radius).unwrap_or(Value::Null),
            );
        }
        if lease_guard_default_enabled()
            && let Ok(leases) = self.store.list_active_workstream_leases()
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert(
                "active_leases".to_string(),
                serde_json::to_value(leases).unwrap_or(Value::Null),
            );
        }
        if (exp_task_slices_verify_enabled() || exp_overlap_leases_lenses_enabled())
            && self.config.workspace.is_git_repo
            && let Some(obj) = val.as_object_mut()
        {
            let git_ctx = self.discover_git_worktrees_and_branches();
            if exp_overlap_leases_lenses_enabled()
                && let Some(lens) = self.infer_unmerged_branch_risk_lens(&git_ctx)
            {
                obj.insert(
                    "recommended_review_lens".to_string(),
                    json!({
                        "lens": lens.as_str(),
                        "guidance": lens.advisory_line(),
                    }),
                );
            }
            obj.insert("git_context".to_string(), git_ctx);
        }
        if exp_p5_epistemic_loops_enabled()
            && let Ok(active_entries) = self.store.list_active_entries()
        {
            let rejections: Vec<Value> = active_entries
                .into_iter()
                .filter(|e| e.tags.iter().any(|t| t.starts_with("rejection:")))
                .map(|e| {
                    let kind = e
                        .tags
                        .iter()
                        .find_map(|t| t.strip_prefix("rejection:"))
                        .unwrap_or("permanent")
                        .to_string();
                    json!({
                        "id": e.id,
                        "rejection_kind": kind,
                        "title": e.title,
                        "body": e.body,
                    })
                })
                .collect();
            if !rejections.is_empty()
                && let Some(obj) = val.as_object_mut()
            {
                obj.insert("rejections".to_string(), Value::Array(rejections));
            }
        }
        if (exp_p15_validation_gate_enabled()
            || !self
                .store
                .list_validation_runs(None, 1)
                .unwrap_or_default()
                .is_empty())
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert(
                "validation_status".to_string(),
                self.validation_status_json(None),
            );
        }
        Ok((frontier, val))
    }

    /// Shared task-finish validation gate enforcing kind-matched independent Validator PASS
    /// (`research` PASS for Research/Design tasks; `code` PASS on current `diff_sha` for Tier-1
    /// code tasks) — a `research` PASS can never satisfy the `code` closure gate.
    pub(super) fn enforce_task_validation_gate(
        &self,
        id: &str,
        existing_task: &TaskRecord,
    ) -> Result<(), CliError> {
        let is_research_task = matches!(
            existing_task.kind,
            Some(TaskKind::Research | TaskKind::Design)
        );
        if is_research_task {
            let latest = self
                .store
                .latest_validation_for_task(id, Some(ValidationKind::Research))?;
            let passed = latest.as_ref().is_some_and(|r| {
                r.task_id.as_deref() == Some(id)
                    && Self::is_eligible_validation_pass(r, ValidationKind::Research)
            });
            if !passed {
                return Err(CliError::Usage(format!(
                    "[fc_validation_gate] Research/Design task '{id}' cannot finish without an independent Research Validator PASS recorded via `fc_batch({{ validation: {{ task_id: '{id}', kind: 'research', verdict: 'pass', critical: 0, high: 0, validator_model: '...', systemic_root_cause: '...', data_check_evidence: '<primary-source file:line + raw data/positive control check>' }} }})`."
                )));
            }
        } else if self.config.workspace.is_git_repo {
            let fp = compute_workspace_diff_fingerprint(&self.config.workspace.workspace_root);
            let requires_code_gate = fp.tier == ValidationTier::Tier1
                || (existing_task.kind == Some(TaskKind::Build)
                    && fp.diff_sha != "clean"
                    && fp.changed_lines > 25);
            if requires_code_gate {
                let latest = self.latest_code_validation_for_diff(&fp.diff_sha, Some(id))?;
                let passed = latest
                    .as_ref()
                    .is_some_and(|r| Self::is_eligible_validation_pass(r, ValidationKind::Code));
                if !passed {
                    return Err(CliError::Usage(format!(
                        "[fc_validation_gate] Task '{id}' touches Tier-1 diff `{}` ({} lines across {} non-test source file(s)) with no matching independent Validator PASS. Run a fresh-context Validator checking systemic bug-class prevention + live data/system health, fix any Critical/High issues, and record the PASS via `fc_batch({{ validation: {{ task_id: '{id}', kind: 'code', diff_sha: '{}', verdict: 'pass', critical: 0, high: 0, validator_model: '...', systemic_root_cause: '...', data_check_evidence: '<real CLI/DB/HTTP health check output>' }} }})`.",
                        fp.diff_sha,
                        fp.changed_lines,
                        fp.changed_source_files.len(),
                        fp.diff_sha,
                    )));
                }
            }
        }
        Ok(())
    }

    /// Shared validation PASS eligibility predicate used by task-closure gates,
    /// `validation_status_json`, and `Stop` hook validation gates so `research` passes can never
    /// satisfy a `code` gate and character counts stay Unicode-scalar consistent.
    pub(crate) fn is_eligible_validation_pass(
        run: &ValidationRun,
        expected_kind: ValidationKind,
    ) -> bool {
        run.kind == expected_kind
            && run.verdict == ValidationVerdict::Pass
            && run.critical_count == 0
            && run.high_count == 0
            && run.data_check_evidence.trim().chars().count() >= 12
            && run.systemic_root_cause.trim().chars().count() >= 12
    }

    pub(super) fn latest_code_validation_for_diff(
        &self,
        diff_sha: &str,
        task_id: Option<&str>,
    ) -> Result<Option<ValidationRun>, CliError> {
        Ok(self.store.latest_validation_for_diff_with_kind(
            diff_sha,
            Some(ValidationKind::Code),
            task_id,
        )?)
    }

    pub fn validation_status_json(&self, task_id: Option<&str>) -> Value {
        let fp = self.workspace_diff_fingerprint();
        let latest_for_diff = self
            .latest_code_validation_for_diff(&fp.diff_sha, task_id)
            .ok()
            .flatten();
        let latest_any = self
            .store
            .list_validation_runs(task_id, 1)
            .ok()
            .and_then(|v| v.into_iter().next());
        let current_diff_passed = latest_for_diff
            .as_ref()
            .is_some_and(|r| Self::is_eligible_validation_pass(r, ValidationKind::Code));
        let stale_pass = !current_diff_passed
            && latest_any
                .as_ref()
                .is_some_and(|r| Self::is_eligible_validation_pass(r, ValidationKind::Code));
        let needs_validation = fp.tier == ValidationTier::Tier1 && !current_diff_passed;
        json!({
            "current_diff_sha": fp.diff_sha,
            "diff_tier": fp.tier.as_str(),
            "changed_lines": fp.changed_lines,
            "changed_source_files": fp.changed_source_files,
            "touches_high_risk": fp.touches_high_risk,
            "current_diff_passed": current_diff_passed,
            "stale_pass": stale_pass,
            "needs_validation": needs_validation,
            "latest_for_diff": latest_for_diff,
            "latest_run": latest_any,
        })
    }

    pub(super) fn parse_strict_optional_u32(
        item: &Value,
        primary: &str,
        alias: Option<&str>,
        default: u32,
    ) -> Result<u32, CliError> {
        let mut parsed: Option<u32> = None;
        for key in std::iter::once(primary).chain(alias) {
            if let Some(val) = item.get(key) {
                if val.is_null() {
                    return Err(CliError::Usage(format!(
                        "Invalid validation field `{key}`: must be a non-negative integer, not null"
                    )));
                }
                let Some(u) = val.as_u64() else {
                    return Err(CliError::Usage(format!(
                        "Invalid validation field `{key}`: expected a non-negative integer fitting in u32, got {val}"
                    )));
                };
                let num = u32::try_from(u).map_err(|_| {
                    CliError::Usage(format!(
                        "Invalid validation field `{key}`: value {u} overflows u32"
                    ))
                })?;
                if let Some(prev) = parsed
                    && prev != num
                {
                    return Err(CliError::Usage(format!(
                        "Conflicting validation fields `{primary}` ({prev}) and `{key}` ({num})"
                    )));
                }
                parsed = Some(num);
            }
        }
        Ok(parsed.unwrap_or(default))
    }

    pub fn record_validation_run_from_json(&self, item: &Value) -> Result<ValidationRun, CliError> {
        let kind_str = item.get("kind").and_then(Value::as_str).unwrap_or("code");
        let kind = ValidationKind::parse(kind_str).ok_or_else(|| {
            CliError::Usage(format!(
                "Invalid validation kind '{kind_str}' (expected 'code' or 'research')"
            ))
        })?;
        let verdict_str = item.get("verdict").and_then(Value::as_str).ok_or_else(|| {
            CliError::Usage("validation requires `verdict`: 'pass' | 'fail'".into())
        })?;
        let verdict = ValidationVerdict::parse(verdict_str).ok_or_else(|| {
            CliError::Usage(format!(
                "Invalid validation verdict '{verdict_str}' (expected 'pass' or 'fail')"
            ))
        })?;
        let round = Self::parse_strict_optional_u32(item, "round", None, 1)?.max(1);
        let critical_count =
            Self::parse_strict_optional_u32(item, "critical", Some("critical_count"), 0)?;
        let high_count = Self::parse_strict_optional_u32(item, "high", Some("high_count"), 0)?;
        let medium_count =
            Self::parse_strict_optional_u32(item, "medium", Some("medium_count"), 0)?;
        let low_count = Self::parse_strict_optional_u32(item, "low", Some("low_count"), 0)?;
        let task_id = item
            .get("task_id")
            .or_else(|| item.get("taskId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let session_id = item
            .get("session_id")
            .or_else(|| item.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| resolve_ambient_session_id(None));
        let validator_model = item
            .get("validator_model")
            .or_else(|| item.get("validatorModel"))
            .or_else(|| item.get("validator"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("fresh-context-validator")
            .to_string();
        let systemic_root_cause = item
            .get("systemic_root_cause")
            .or_else(|| item.get("systemicRootCause"))
            .and_then(Value::as_str)
            .map_or("", str::trim)
            .to_string();
        let data_check_evidence = item
            .get("data_check_evidence")
            .or_else(|| item.get("dataCheckEvidence"))
            .and_then(Value::as_str)
            .map_or("", str::trim)
            .to_string();
        let explicit_diff_sha = item
            .get("diff_sha")
            .or_else(|| item.get("diffSha"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let diff_sha = match (kind, explicit_diff_sha) {
            (ValidationKind::Code | ValidationKind::Research, Some(sha)) => sha,
            (ValidationKind::Code, None) => self.workspace_diff_fingerprint().diff_sha,
            (ValidationKind::Research, None) => {
                format!(
                    "research:{}:{}",
                    task_id.as_deref().unwrap_or("adhoc"),
                    short_sha256_hex(&data_check_evidence)
                )
            }
        };

        let is_placeholder = |s: &str| {
            let trimmed = s.trim();
            trimmed.chars().count() < 12
                || matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "ok" | "none" | "n/a" | "pass" | "passed" | "checked" | "verified" | "good"
                )
        };
        if verdict == ValidationVerdict::Pass {
            if is_placeholder(&systemic_root_cause) {
                return Err(CliError::Usage(
                    "Validation verdict='pass' requires a concrete `systemic_root_cause` (>= 12 chars) explaining how the bug class or failure mode was prevented structurally (not just a single-spot patch).".into(),
                ));
            }
            if is_placeholder(&data_check_evidence) {
                return Err(CliError::Usage(
                    "Validation verdict='pass' requires concrete `data_check_evidence` (>= 12 chars) citing live DB/CLI/HTTP/system-health output (code) or primary-source `file:line` + raw-data/positive-control verification (research).".into(),
                ));
            }
        }

        let mut triaged_medium_low = Vec::new();
        let raw_triaged = item
            .get("triaged_medium_low")
            .or_else(|| item.get("triagedMediumLow"));
        if let Some(raw_val) = raw_triaged
            && !raw_val.is_null()
        {
            let Some(arr) = raw_val.as_array() else {
                return Err(CliError::Usage(
                    "Validation field `triaged_medium_low` must be an array of per-item objects `{ severity, summary, disposition: 'fixed'|'declined', reason }` (a single string cannot cover findings).".into(),
                ));
            };
            for (idx, entry) in arr.iter().enumerate() {
                let Some(obj) = entry.as_object() else {
                    return Err(CliError::Usage(format!(
                        "Invalid `triaged_medium_low[{idx}]`: expected an object `{{ severity, summary, disposition: 'fixed'|'declined', reason }}` (bare strings are not permitted)."
                    )));
                };
                let default_sev = if medium_count > 0 { "medium" } else { "low" };
                let severity = obj
                    .get("severity")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_sev)
                    .to_ascii_lowercase();
                if !matches!(severity.as_str(), "medium" | "low") {
                    return Err(CliError::Usage(format!(
                        "Invalid `triaged_medium_low[{idx}].severity`: '{severity}' (expected 'medium' or 'low')."
                    )));
                }
                let summary = obj
                    .get("summary")
                    .and_then(Value::as_str)
                    .map_or("", str::trim)
                    .to_string();
                if summary.is_empty() {
                    return Err(CliError::Usage(format!(
                        "Invalid `triaged_medium_low[{idx}]`: requires a non-empty `summary` identifying the finding."
                    )));
                }
                let disposition = obj
                    .get("disposition")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| matches!(s.as_str(), "fixed" | "declined"))
                    .ok_or_else(|| {
                        CliError::Usage(format!(
                            "Invalid `triaged_medium_low[{idx}].disposition`: must be explicitly 'fixed' or 'declined'."
                        ))
                    })?;
                let reason = obj
                    .get("reason")
                    .and_then(Value::as_str)
                    .map_or("", str::trim)
                    .to_string();
                if reason.chars().count() < 8
                    || matches!(
                        reason.to_ascii_lowercase().as_str(),
                        "ok" | "none" | "n/a" | "fixed" | "declined" | "checked" | "verified"
                    )
                {
                    return Err(CliError::Usage(format!(
                        "Invalid `triaged_medium_low[{idx}].reason`: requires a concrete reason (>= 8 chars), got '{reason}'."
                    )));
                }
                triaged_medium_low.push(TriagedFinding {
                    severity,
                    summary,
                    disposition,
                    reason,
                });
            }
        }

        // Enforce `>= medium` distinct per-item objects whenever `medium > 0` (deduplicated
        // strictly by normalized `summary` so duplicate summaries with slightly reworded `reason`
        // cannot spoof coverage), while leaving `triaged_medium_low` untouched/empty for
        // `low`-only passes (`medium == 0 && low > 0`) without fabricating synthetic rows.
        if verdict == ValidationVerdict::Pass && medium_count > 0 {
            let mut unique_medium_summaries: BTreeSet<String> = BTreeSet::new();
            for t in triaged_medium_low
                .iter()
                .filter(|t| t.severity.eq_ignore_ascii_case("medium"))
            {
                let norm_summary = t
                    .summary
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase();
                if !unique_medium_summaries.insert(norm_summary) {
                    return Err(CliError::Usage(format!(
                        "Duplicate medium-severity summary '{}' in `triaged_medium_low`: each medium finding must have a distinct normalized `summary`.",
                        t.summary
                    )));
                }
            }
            if unique_medium_summaries.len() < medium_count as usize {
                return Err(CliError::Usage(format!(
                    "Validation verdict='pass' with medium={medium_count} requires at least {medium_count} distinct medium-severity summaries in `triaged_medium_low` (got {}), each with explicit `disposition` ('fixed'|'declined') and concrete `reason` (>= 8 chars).",
                    unique_medium_summaries.len()
                )));
            }
        }

        // Collect `findings` strictly (rejecting non-array non-null payloads) and validate all
        // pass/count/finding/triage invariants through `fc_core`'s single canonical classifier so
        // `runtime.rs` and `store.rs` enforce identical Open/Resolved/Conflicting semantics.
        let mut findings: Vec<String> = Vec::new();
        if let Some(raw_findings) = item.get("findings")
            && !raw_findings.is_null()
        {
            let Some(arr) = raw_findings.as_array() else {
                return Err(CliError::Usage(
                    "Invalid validation field `findings`: expected an array".into(),
                ));
            };
            for v in arr {
                if let Some(s) = v.as_str() {
                    findings.push(s.to_string());
                } else {
                    findings.push(serde_json::to_string(v)?);
                }
            }
        }

        fc_core::validate_validation_run_invariants(
            verdict,
            critical_count,
            high_count,
            medium_count,
            &findings,
            &triaged_medium_low,
        )
        .map_err(CliError::Usage)?;

        let run = self
            .store
            .record_validation_run(fc_core::NewValidationRun {
                id: item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                task_id,
                session_id,
                kind,
                round,
                verdict,
                critical_count,
                high_count,
                medium_count,
                low_count,
                diff_sha,
                validator_model,
                systemic_root_cause,
                data_check_evidence,
                triaged_medium_low,
                findings,
            })?;
        Ok(run)
    }

    pub fn knowledge_only_status_json(
        &self,
        include_orient: bool,
        session_id: Option<&str>,
    ) -> Result<Value, CliError> {
        if self.config.workspace.is_git_repo {
            let _ = self
                .store
                .mark_drifted_anchors_fast(&self.config.workspace.workspace_root);
        }
        let active_entries = self.store.list_active_entries()?;
        let mut facts = 0usize;
        let mut decisions = 0usize;
        let mut rules = 0usize;
        let mut needs_you = Vec::new();
        let mut drifted_entries = Vec::new();
        for entry in &active_entries {
            match entry.kind {
                EntryKind::Fact => facts += 1,
                EntryKind::Decision => decisions += 1,
                EntryKind::Rule => rules += 1,
            }
            if entry.open_decision {
                needs_you.push(entry.clone());
            }
            if entry.anchors.iter().any(|a| a.drifted) {
                drifted_entries.push(entry.clone());
            }
        }
        let sess_ctx = self.session_query_context(None, session_id.map(ToString::to_string));
        let sessions = self.sessions.list_sessions(&sess_ctx).unwrap_or_default();
        let archived_turns: usize = sessions.iter().map(|s| s.turn_count).sum();
        let mut val = json!({
            "project_id": self.config.workspace.project_id,
            "layers": self.config.layers,
            "knowledge_only": true,
            "docs_enabled": self.docs_is_active(),
            "active_entries_count": active_entries.len(),
            "entries_by_kind": {
                "fact": facts,
                "decision": decisions,
                "rule": rules,
            },
            "needs_you": needs_you,
            "drifted_entries": drifted_entries,
            "archived_sessions": sessions.len(),
            "archived_turns": archived_turns,
        });
        if include_orient
            && let Some(orient) = self.build_cold_start_orientation(session_id, true)
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert("orientation".to_string(), orient);
        }
        Ok(val)
    }

    pub(super) fn collect_anchored_hotspots(&self, limit: usize) -> Vec<Value> {
        let Ok(entries) = self.store.list_active_entries() else {
            return Vec::new();
        };
        let mut by_path: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for entry in entries {
            for anchor in &entry.anchors {
                by_path
                    .entry(anchor.path.clone())
                    .or_default()
                    .push(format!("{}: {}", entry.id, entry.title));
            }
        }
        let mut ranked: Vec<(String, Vec<String>)> = by_path.into_iter().collect();
        ranked.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        ranked
            .into_iter()
            .take(limit)
            .map(|(path, refs)| {
                json!({
                    "path": path,
                    "entry_count": refs.len(),
                    "entries": refs.into_iter().take(4).collect::<Vec<_>>(),
                })
            })
            .collect()
    }

    pub fn build_task_context_json(&self, task_id: &str) -> Result<Value, CliError> {
        if self.config.workspace.is_git_repo {
            let _ = self
                .store
                .mark_drifted_anchors(&self.config.workspace.workspace_root);
            let _ = self.store.materialize_stale_tasks();
        }
        let task = self
            .store
            .get_task(task_id)?
            .ok_or_else(|| TaskGateError::TaskNotFound(task_id.to_string()))?;
        let eff = self.store.effective_task_status(&task)?;
        let staleness_reasons = self.store.task_staleness_reasons(&task)?;
        let reopened_from_done = eff == TaskStatus::Stale && task.verified_by.is_some();

        let mut requires_tasks = Vec::new();
        let mut requires_decisions = Vec::new();
        let mut uses_premises = Vec::new();

        for link in &task.links {
            match (link.relation, link.target_kind) {
                (LinkRelation::Requires, TargetKind::Task) => {
                    if let Some(dep) = self.store.get_task(&link.target_ref)? {
                        let dep_eff = self.store.effective_task_status(&dep)?;
                        requires_tasks.push(json!({
                            "id": dep.id,
                            "title": dep.title,
                            "effective_status": dep_eff.as_str(),
                            "satisfied": dep_eff == TaskStatus::Done,
                        }));
                    }
                }
                (LinkRelation::Requires, TargetKind::Entry) => {
                    if let Some(dec) = self.store.get_entry(&link.target_ref)? {
                        let horizon_ok = self.store.is_valid_horizon_preanswer(&dec)?;
                        let horizon_invalid_reason =
                            self.store.horizon_preanswer_invalidation_reason(&dec)?;
                        requires_decisions.push(json!({
                            "id": dec.id,
                            "title": dec.title,
                            "body": dec.body,
                            "open_decision": dec.open_decision,
                            "horizon_preanswer_valid": horizon_ok,
                            "horizon_invalidation_reason": horizon_invalid_reason,
                            "satisfied": dec.status == EntryStatus::Active && (!dec.open_decision || horizon_ok),
                        }));
                    }
                }
                (LinkRelation::Uses, TargetKind::Entry) => {
                    if let Some(ent) = self.store.get_entry(&link.target_ref)? {
                        uses_premises.push(ent);
                    }
                }
                _ => {}
            }
        }

        let sibling_claims: Vec<Value> = self
            .store
            .list_all_tasks()?
            .into_iter()
            .filter(|t| {
                t.id != task.id
                    && t.status == TaskStatus::InProgress
                    && !t.soft_claim_paths.is_empty()
            })
            .map(|t| {
                json!({
                    "task_id": t.id,
                    "owner": t.owner,
                    "claimed_paths": t.soft_claim_paths,
                })
            })
            .collect();

        let git_ctx = if self.config.workspace.is_git_repo {
            self.discover_git_worktrees_and_branches()
        } else {
            Value::Null
        };

        Ok(json!({
            "task": task,
            "effective_status": eff.as_str(),
            "reopened_from_done": reopened_from_done,
            "staleness_reasons": staleness_reasons,
            "requires_tasks": requires_tasks,
            "requires_decisions": requires_decisions,
            "uses_premises": uses_premises,
            "out_of_scope_sibling_claims": sibling_claims,
            "git_context": git_ctx,
        }))
    }

    pub fn discover_git_worktrees_and_branches(&self) -> Value {
        let ws = &self.config.workspace.workspace_root;
        let wt_out = std::process::Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .current_dir(ws)
            .output();
        let mut worktrees = Vec::new();
        if let Ok(out) = wt_out
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut cur_path = String::new();
            let mut cur_head = String::new();
            let mut cur_branch = String::new();
            for line in text.lines().chain(std::iter::once("")) {
                if line.trim().is_empty() {
                    if !cur_path.is_empty() {
                        worktrees.push(json!({
                            "path": cur_path,
                            "head": cur_head,
                            "branch": cur_branch,
                        }));
                        cur_path.clear();
                        cur_head.clear();
                        cur_branch.clear();
                    }
                } else if let Some(p) = line.strip_prefix("worktree ") {
                    cur_path = p.trim().to_string();
                } else if let Some(h) = line.strip_prefix("HEAD ") {
                    cur_head = h.trim().chars().take(12).collect();
                } else if let Some(b) = line.strip_prefix("branch ") {
                    cur_branch = b
                        .trim()
                        .strip_prefix("refs/heads/")
                        .unwrap_or(b.trim())
                        .to_string();
                }
            }
        }

        let br_out = std::process::Command::new("git")
            .args([
                "for-each-ref",
                "--format=%(refname:short)\t%(objectname:short)\t%(subject)",
                "refs/heads",
            ])
            .current_dir(ws)
            .output();
        let mut branches = Vec::new();
        if let Ok(out) = br_out
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let mut parts = line.splitn(3, '\t');
                let name = parts.next().unwrap_or("").trim();
                let sha = parts.next().unwrap_or("").trim();
                let subject = parts.next().unwrap_or("").trim();
                if !name.is_empty() {
                    branches.push(json!({
                        "name": name,
                        "sha": sha,
                        "subject": subject,
                    }));
                }
            }
        }

        json!({
            "worktrees": worktrees,
            "branches": branches,
        })
    }

    pub fn supersede_command(
        &mut self,
        target_id: &str,
        overrides: SupersedeEntry,
    ) -> Result<Entry, CliError> {
        let (entry, _) = self.supersede_command_with_warning(target_id, overrides)?;
        Ok(entry)
    }

    pub fn supersede_command_with_warning(
        &mut self,
        target_id: &str,
        overrides: SupersedeEntry,
    ) -> Result<(Entry, Option<String>), CliError> {
        self.supersede_command_for_caller(target_id, overrides, false, None)
    }

    pub fn supersede_command_for_caller(
        &mut self,
        target_id: &str,
        overrides: SupersedeEntry,
        enforce_agent_monotonic_policy: bool,
        authorized_for_updated_at: Option<&str>,
    ) -> Result<(Entry, Option<String>), CliError> {
        let entry = self.store.supersede_entry_for_caller(
            target_id,
            overrides,
            enforce_agent_monotonic_policy,
            authorized_for_updated_at,
        )?;
        let _ = self.embed_single_entry(&entry);
        let _ = self.store.materialize_stale_tasks();
        let proj_warn = self.sync_projection_committed_warning();
        Ok((entry, proj_warn))
    }

    pub fn withdraw_command_with_warning(
        &mut self,
        id: &str,
    ) -> Result<(Entry, Option<String>), CliError> {
        self.withdraw_command_for_caller(id, false, None)
    }

    pub fn withdraw_command_for_caller(
        &mut self,
        id: &str,
        enforce_agent_monotonic_policy: bool,
        authorized_for_updated_at: Option<&str>,
    ) -> Result<(Entry, Option<String>), CliError> {
        let entry = self.store.withdraw_entry_for_caller(
            id,
            enforce_agent_monotonic_policy,
            authorized_for_updated_at,
        )?;
        let _ = self.store.materialize_stale_tasks();
        let proj_warn = self.sync_projection_committed_warning();
        Ok((entry, proj_warn))
    }

    pub fn open_decision_command(&mut self, input: OpenDecisionInput) -> Result<Entry, CliError> {
        let (entry, _) = self.open_decision_command_with_warning(input)?;
        Ok(entry)
    }

    pub fn open_decision_command_with_warning(
        &mut self,
        input: OpenDecisionInput,
    ) -> Result<(Entry, Option<String>), CliError> {
        self.open_decision_command_for_caller(input, false)
    }

    pub fn open_decision_command_for_caller(
        &mut self,
        input: OpenDecisionInput,
        enforce_agent_monotonic_policy: bool,
    ) -> Result<(Entry, Option<String>), CliError> {
        let mut tags = input.tags;
        tags.retain(|t| !t.trim().eq_ignore_ascii_case("override_global"));
        let entry = self.store.record_entry_for_caller(
            NewEntry {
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
                tags,
                anchors: input.anchors,
                links: input.links,
                open_decision: true,
            },
            enforce_agent_monotonic_policy,
        )?;
        let _ = self.embed_single_entry(&entry);
        let proj_warn = self.sync_projection_committed_warning();
        Ok((entry, proj_warn))
    }

    pub fn answer_decision_command(
        &mut self,
        decision_id: &str,
        answer_text: &str,
        source_quote: Option<&str>,
        authority: Option<Authority>,
    ) -> Result<Entry, CliError> {
        let (entry, _) = self.answer_decision_command_with_warning(
            decision_id,
            answer_text,
            source_quote,
            authority,
        )?;
        Ok(entry)
    }

    pub fn answer_decision_command_with_warning(
        &mut self,
        decision_id: &str,
        answer_text: &str,
        source_quote: Option<&str>,
        authority: Option<Authority>,
    ) -> Result<(Entry, Option<String>), CliError> {
        self.answer_decision_command_versioned_with_warning(
            decision_id,
            answer_text,
            source_quote,
            authority,
            None,
        )
    }

    pub fn answer_decision_command_versioned_with_warning(
        &mut self,
        decision_id: &str,
        answer_text: &str,
        source_quote: Option<&str>,
        authority: Option<Authority>,
        expected_updated_at: Option<&str>,
    ) -> Result<(Entry, Option<String>), CliError> {
        let existing = self
            .store
            .get_entry(decision_id)?
            .ok_or_else(|| CoreError::EntryNotFound(decision_id.to_string()))?;
        if let Some(exp) = expected_updated_at
            && !existing.matches_expected_version(exp)
        {
            return Err(CoreError::InvalidArgument(format!(
                "[fc_conflict] Decision '{decision_id}' changed concurrently since verification (expected version='{exp}', found '{}'); re-verify and retry.",
                existing.cas_version_token()
            ))
            .into());
        }
        let combined_body = if existing.body.trim().is_empty() {
            format!("Answer: {}", answer_text.trim())
        } else {
            format!("{}\n\nAnswer: {}", existing.body.trim(), answer_text.trim())
        };
        let quote = source_quote
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .unwrap_or_else(|| answer_text.trim());
        let entry = self.store.answer_decision_versioned(
            decision_id,
            &combined_body,
            quote,
            authority,
            expected_updated_at,
        )?;
        let _ = self.embed_single_entry(&entry);
        let proj_warn = self.sync_projection_committed_warning();
        Ok((entry, proj_warn))
    }

    pub fn begin_task_compound(
        &mut self,
        requested_id: &str,
        owner: Option<&str>,
        session_id: Option<&str>,
        claim_paths: Option<Vec<String>>,
        recheck_note: Option<String>,
        lease_ttl_secs: Option<u64>,
    ) -> Result<Value, CliError> {
        self.begin_task_compound_for_stream(
            requested_id,
            owner,
            session_id,
            claim_paths,
            recheck_note,
            lease_ttl_secs,
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn begin_task_compound_for_stream(
        &mut self,
        requested_id: &str,
        owner: Option<&str>,
        session_id: Option<&str>,
        claim_paths: Option<Vec<String>>,
        recheck_note: Option<String>,
        lease_ttl_secs: Option<u64>,
        stream: Option<&str>,
        include_orient: bool,
    ) -> Result<Value, CliError> {
        let ambient_sid = resolve_ambient_session_id(session_id);
        let session_id = ambient_sid.as_deref();
        if exp_p5_streams_intake_enabled() {
            self.refresh_external_intake();
        }
        if self.config.workspace.is_git_repo {
            let drifted = self
                .store
                .mark_drifted_anchors_fast(&self.config.workspace.workspace_root)
                .unwrap_or_default();
            let newly_stale = self.store.materialize_stale_tasks().unwrap_or_default();
            if !drifted.is_empty() || !newly_stale.is_empty() {
                let _ = self.sync_projection_after_write();
            }
        }
        let effective_stream = stream
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                env::var("FIRECLICK_STREAM")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let frontier = self.store.frontier_summary_for_stream(
            decision_dag_and_roles_default_enabled(),
            exp_r1_consensus_enabled(),
            effective_stream.as_deref(),
        )?;
        let active_leases = self
            .store
            .list_active_workstream_leases()
            .unwrap_or_default();
        let resolved_owner = owner
            .map(ToString::to_string)
            .or_else(|| env::var("FIRECLICK_OWNER").ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "agent".to_string());

        let is_eligible_for_auto_pick = |t: &TaskRecord| -> bool {
            if active_leases
                .iter()
                .any(|l| l.task_id.as_deref() == Some(t.id.as_str()))
            {
                return false;
            }
            if exp_p5_streams_intake_enabled()
                && let Some(ref ow) = t.owner
            {
                let ow_trim = ow.trim();
                if !ow_trim.is_empty()
                    && ow_trim != "agent"
                    && !fc_core::same_owner_tree(ow_trim, &resolved_owner)
                {
                    return false;
                }
            }
            true
        };

        let trimmed = requested_id.trim();
        let lower_req = trimmed.to_ascii_lowercase();
        if matches!(lower_req.as_str(), "all_ready" | "all-ready") {
            let mut claimed_slices = Vec::new();
            let mut claimed_globs: Vec<String> = Vec::new();
            for t in &frontier.ready {
                if !is_eligible_for_auto_pick(t) {
                    continue;
                }
                let overlaps_batch = !t.soft_claim_paths.is_empty()
                    && t.soft_claim_paths.iter().any(|cp| {
                        let ncp = normalize_rel_path(cp);
                        claimed_globs.iter().any(|eg| {
                            eg == &ncp || glob_matches(eg, &ncp) || glob_matches(&ncp, eg)
                        })
                    });
                if overlaps_batch {
                    continue;
                }
                if let Ok(slice) = self.begin_task_compound_for_stream(
                    &t.id,
                    Some(&resolved_owner),
                    session_id,
                    None,
                    None,
                    lease_ttl_secs,
                    effective_stream.as_deref(),
                    false,
                ) {
                    for cp in &t.soft_claim_paths {
                        let ncp = normalize_rel_path(cp);
                        if !ncp.is_empty() {
                            claimed_globs.push(ncp);
                        }
                    }
                    claimed_slices.push(slice);
                }
            }
            if exp_p5_parallel_briefs_enabled() && claimed_slices.len() >= 2 {
                for item in &mut claimed_slices {
                    if let Some(t_val) = item.get("task")
                        && let Ok(t_rec) = serde_json::from_value::<TaskRecord>(t_val.clone())
                    {
                        let contract = fc_core::compile_worker_output_contract(&t_rec);
                        let needs_brief = item.get("subagent_brief").is_none();
                        let md = if needs_brief {
                            let files = item
                                .get("context")
                                .and_then(|c| c.get("files"))
                                .and_then(Value::as_array)
                                .map_or(&[][..], Vec::as_slice);
                            Some(self.compile_worker_slice_brief_markdown(&t_rec, "parent", files))
                        } else {
                            None
                        };
                        if let Some(obj) = item.as_object_mut() {
                            if let Some(brief_md) = md {
                                obj.insert("subagent_brief".to_string(), Value::String(brief_md));
                            }
                            if let Ok(c_val) = serde_json::to_value(&contract) {
                                obj.insert("output_contract".to_string(), c_val);
                            }
                        }
                    }
                }
            }
            let mut resp = json!({
                "tasks": claimed_slices,
                "count": claimed_slices.len(),
                "parallel_fanout_recommended": exp_p5_parallel_briefs_enabled() && claimed_slices.len() >= 3,
                "needs_you_count": frontier.needs_you.len(),
                "stale_count": frontier.stale.len(),
                "blocked_count": frontier.blocked.len(),
            });
            if let Some(ref st) = effective_stream
                && let Some(obj) = resp.as_object_mut()
            {
                obj.insert("stream".to_string(), Value::String(st.clone()));
            }
            if include_orient
                && let Some(orient) = self.build_cold_start_orientation(session_id, true)
                && let Some(obj) = resp.as_object_mut()
            {
                obj.insert("orientation".to_string(), orient);
            }
            return Ok(resp);
        }

        let auto_select = matches!(
            lower_req.as_str(),
            "" | "next_ready" | "next-ready" | "auto"
        );

        let target_id = if auto_select {
            let ready_pick = frontier
                .ready
                .iter()
                .find(|t| is_eligible_for_auto_pick(t))
                .map(|t| t.id.clone());
            match ready_pick.or_else(|| frontier.reclaimable_in_progress.first().cloned()) {
                Some(id) => id,
                None => {
                    return Ok(json!({
                        "task": Value::Null,
                        "reason": "no_ready_or_reclaimable_tasks",
                        "stream": effective_stream,
                        "needs_you_count": frontier.needs_you.len(),
                        "stale_count": frontier.stale.len(),
                        "blocked_count": frontier.blocked.len(),
                    }));
                }
            }
        } else {
            trimmed.to_string()
        };

        let was_reclaimed = frontier.reclaimable_in_progress.contains(&target_id);

        let task = self.transition_task_command(
            &target_id,
            "in_progress",
            TransitionOptions {
                owner: Some(resolved_owner.clone()),
                waiting_on: None,
                recheck_note,
                verified_by: None,
                require_verified_by: None,
                soft_claim_paths: claim_paths,
                force: None,
                lease_fence: None,
            },
        )?;

        let mut lease_paths = task.soft_claim_paths.clone();
        if lease_paths.is_empty() {
            for link in &task.links {
                if link.target_kind == TargetKind::File {
                    let norm = normalize_rel_path(&link.target_ref);
                    if !norm.is_empty() && !lease_paths.contains(&norm) {
                        lease_paths.push(norm);
                    }
                }
            }
        }

        let lease_val = if lease_paths.is_empty() {
            None
        } else {
            self.store
                .acquire_workstream_lease(
                    None,
                    Some(&task.id),
                    &resolved_owner,
                    session_id,
                    &lease_paths,
                    lease_ttl_secs.unwrap_or(3_600),
                )
                .ok()
        };

        let mut premises = Vec::new();
        let mut candidate_files: Vec<String> = Vec::new();
        for p in &task.soft_claim_paths {
            if !p.contains('*') && !p.contains('?') && !candidate_files.contains(p) {
                candidate_files.push(p.clone());
            }
        }
        for link in &task.links {
            match link.target_kind {
                TargetKind::Entry => {
                    if let Ok(Some(ent)) = self.store.get_entry(&link.target_ref) {
                        for a in &ent.anchors {
                            let np = normalize_rel_path(&a.path);
                            if !np.is_empty() && !candidate_files.contains(&np) {
                                candidate_files.push(np);
                            }
                        }
                        premises.push(json!({
                            "id": ent.id,
                            "relation": link.relation.as_str(),
                            "kind": ent.kind.as_str(),
                            "authority": ent.authority.as_str(),
                            "rule_effect": ent.rule_effect.as_str(),
                            "freeze_paths": ent.freeze_paths,
                            "release_when": ent.release_when,
                            "title": ent.title,
                            "body": ent.body,
                            "drifted": ent.anchors.iter().any(|a| a.drifted),
                        }));
                    }
                }
                TargetKind::File => {
                    let np = normalize_rel_path(&link.target_ref);
                    if !np.is_empty() && !candidate_files.contains(&np) {
                        candidate_files.push(np);
                    }
                }
                TargetKind::Task
                | TargetKind::SessionTurn
                | TargetKind::Command
                | TargetKind::Action
                | TargetKind::Tool => {}
            }
        }

        if let Ok(active_entries) = self.store.list_active_entries() {
            for e in active_entries {
                if e.rule_effect.is_active_guardrail()
                    && !premises
                        .iter()
                        .any(|p| p.get("id").and_then(Value::as_str) == Some(&e.id))
                {
                    premises.push(json!({
                        "id": e.id,
                        "relation": "guardrail",
                        "kind": e.kind.as_str(),
                        "authority": e.authority.as_str(),
                        "rule_effect": e.rule_effect.as_str(),
                        "freeze_paths": e.freeze_paths,
                        "release_when": e.release_when,
                        "title": e.title,
                        "body": e.body,
                    }));
                }
            }
        }

        let shown_key = fc_core::short_sha256_hex(session_id.unwrap_or("default"));
        let shown_path = self
            .config
            .workspace
            .store_dir
            .join(format!("shown-digests-{shown_key}.json"));
        let mut shown_digests: BTreeMap<String, String> = if exp_r2_consensus_enabled() {
            fs::read_to_string(&shown_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        let mut shown_dirty = false;

        let mut file_snippets = Vec::new();
        let mut total_bytes = 0usize;
        for rel in candidate_files.into_iter().take(4) {
            let remaining_bytes = 9_216usize.saturating_sub(total_bytes);
            if remaining_bytes == 0 {
                break;
            }
            if let Some(raw) =
                fc_core::read_jailed_workspace_file(&self.config.workspace.workspace_root, &rel)
            {
                let digest = fc_core::short_sha256_hex(&raw);
                if exp_r2_consensus_enabled()
                    && shown_digests.get(&rel).is_some_and(|prev| prev == &digest)
                {
                    file_snippets.push(json!({
                        "path": rel,
                        "deduplicated": true,
                        "digest": digest,
                        "excerpt": format!("[shown earlier in session: {rel}@{digest}]"),
                    }));
                    continue;
                }
                let snippet = clip_utf8_bytes(&raw, 3_072usize.min(remaining_bytes)).to_string();
                let truncated = raw.len() > snippet.len();
                total_bytes = total_bytes.saturating_add(snippet.len());
                if exp_r2_consensus_enabled() && !truncated {
                    shown_digests.insert(rel.clone(), digest.clone());
                    shown_dirty = true;
                }
                file_snippets.push(json!({
                    "path": rel,
                    "digest": digest,
                    "truncated": truncated,
                    "excerpt": snippet,
                }));
            }
        }
        if shown_dirty && let Ok(ser) = serde_json::to_string(&shown_digests) {
            let _ = fs::create_dir_all(&self.config.workspace.store_dir);
            let _ = fs::write(&shown_path, ser);
        }

        let mut resp = json!({
            "task": task,
            "reclaimed_expired_lease": was_reclaimed,
            "lease": lease_val,
            "context": {
                "premises": premises,
                "files": file_snippets,
            }
        });
        if include_orient
            && let Some(orient) = self.build_cold_start_orientation(session_id, true)
            && let Some(obj) = resp.as_object_mut()
        {
            obj.insert("orientation".to_string(), orient);
        }
        Ok(resp)
    }

    pub fn finish_task_compound(
        &mut self,
        id: &str,
        verified_by: Option<String>,
        owner: Option<&str>,
        session_id: Option<&str>,
        next_or_chain: (Option<&str>, bool),
        show_paths: Option<&[String]>,
    ) -> Result<Value, CliError> {
        self.finish_task_compound_for_stream(
            id,
            verified_by,
            None,
            owner,
            session_id,
            next_or_chain,
            show_paths,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_task_compound_for_stream(
        &mut self,
        id: &str,
        verified_by: Option<String>,
        recheck_note: Option<String>,
        owner: Option<&str>,
        session_id: Option<&str>,
        next_or_chain: (Option<&str>, bool),
        show_paths: Option<&[String]>,
        explicit_stream: Option<&str>,
    ) -> Result<Value, CliError> {
        let pre_task_ids: std::collections::BTreeSet<String> = if exp_p5_streams_intake_enabled() {
            self.store
                .list_all_tasks()
                .unwrap_or_default()
                .into_iter()
                .map(|t| t.id)
                .collect()
        } else {
            std::collections::BTreeSet::new()
        };
        if exp_p5_streams_intake_enabled() {
            self.refresh_external_intake();
        }
        let (next_id, chain_next_ready) = next_or_chain;

        let task = self.transition_task_command(
            id,
            "done",
            TransitionOptions {
                owner: owner.map(ToString::to_string),
                waiting_on: None,
                recheck_note,
                verified_by,
                require_verified_by: None,
                soft_claim_paths: None,
                force: None,
                lease_fence: None,
            },
        )?;

        if self.config.workspace.is_git_repo
            && let Ok(active_entries) = self.store.list_active_entries()
        {
            let mut refreshed_any = false;
            for ent in active_entries {
                if ent.kind == EntryKind::Rule
                    && !ent.anchors.is_empty()
                    && self
                        .store
                        .refresh_anchors(&ent.id, &self.config.workspace.workspace_root)
                        .is_ok()
                {
                    refreshed_any = true;
                }
            }
            if refreshed_any {
                let _ = self.sync_projection_after_write();
            }
        }

        let effective_stream = explicit_stream
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                if exp_p5_streams_intake_enabled() {
                    task.stream.clone()
                } else {
                    None
                }
            })
            .or_else(|| {
                env::var("FIRECLICK_STREAM")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });

        let next_val = if let Some(nid) = next_id.filter(|s| !s.trim().is_empty()) {
            Some(self.begin_task_compound_for_stream(
                nid,
                owner,
                session_id,
                None,
                None,
                None,
                effective_stream.as_deref(),
                false,
            )?)
        } else if chain_next_ready {
            let next_attempt = self.begin_task_compound_for_stream(
                "next_ready",
                owner,
                session_id,
                None,
                None,
                None,
                effective_stream.as_deref(),
                false,
            )?;
            if next_attempt.get("task").is_some_and(|v| !v.is_null()) {
                Some(next_attempt)
            } else {
                None
            }
        } else {
            None
        };

        let mut read_back = Vec::new();
        if let Some(paths) = show_paths.filter(|p| !p.is_empty()) {
            let shown_key = fc_core::short_sha256_hex(session_id.unwrap_or("default"));
            let shown_path = self
                .config
                .workspace
                .store_dir
                .join(format!("shown-digests-{shown_key}.json"));
            let mut shown_digests: BTreeMap<String, String> = fs::read_to_string(&shown_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let mut total_rb_bytes = 0usize;
            for raw_rel in paths.iter().take(4) {
                let remaining_bytes = 9_216usize.saturating_sub(total_rb_bytes);
                if remaining_bytes == 0 {
                    break;
                }
                let rel = normalize_rel_path(raw_rel);
                if let Some(raw) =
                    fc_core::read_jailed_workspace_file(&self.config.workspace.workspace_root, &rel)
                {
                    let digest = fc_core::short_sha256_hex(&raw);
                    let total_lines = raw.lines().count();
                    let numbered = raw
                        .lines()
                        .take(180)
                        .enumerate()
                        .map(|(idx, line)| format!("{}: {line}", idx + 1))
                        .collect::<Vec<_>>()
                        .join("\n");
                    let clipped =
                        clip_utf8_bytes(&numbered, 3_072usize.min(remaining_bytes)).to_string();
                    let truncated = total_lines > 180 || numbered.len() > clipped.len();
                    total_rb_bytes = total_rb_bytes.saturating_add(clipped.len());
                    if exp_r2_consensus_enabled() && !truncated {
                        shown_digests.insert(rel.clone(), digest.clone());
                    }
                    read_back.push(json!({
                        "path": rel,
                        "digest": digest,
                        "truncated": truncated,
                        "numbered_lines": clipped,
                    }));
                }
            }
            if exp_r2_consensus_enabled()
                && !shown_digests.is_empty()
                && let Ok(ser) = serde_json::to_string(&shown_digests)
            {
                let _ = fs::create_dir_all(&self.config.workspace.store_dir);
                let _ = fs::write(&shown_path, ser);
            }
        }

        let (frontier_summary, frontier_json) =
            self.frontier_status_json_for_stream(effective_stream.as_deref(), false, session_id)?;
        let mut resp = json!({
            "task": task,
            "next": next_val,
            "frontier": frontier_json,
        });
        if exp_p5_streams_intake_enabled() {
            let newly_sourced: Vec<&TaskRecord> = frontier_summary
                .ready
                .iter()
                .filter(|t| !pre_task_ids.contains(&t.id))
                .collect();
            if !newly_sourced.is_empty()
                && let Some(obj) = resp.as_object_mut()
            {
                obj.insert(
                    "newly_sourced_ready".to_string(),
                    serde_json::to_value(&newly_sourced).unwrap_or(Value::Null),
                );
            }
        }
        if !read_back.is_empty()
            && let Some(obj) = resp.as_object_mut()
        {
            obj.insert("read_back".to_string(), Value::Array(read_back));
        }
        Ok(resp)
    }

    /// Fingerprinted idle-wake status pulse (`fc_status(mode='wake')`): detects unchanged frontier snapshots
    /// across unattended or scheduled wakes and triggers a deterministic 3-wake circuit breaker.
    pub fn wake_status_pulse(&mut self) -> Result<Value, CliError> {
        let (summary, frontier_json) = self.frontier_status_json()?;
        let all_tasks = self.store.list_all_tasks().unwrap_or_default();
        let leases = self
            .store
            .list_active_workstream_leases()
            .unwrap_or_default();
        let reclaimable = self
            .store
            .list_expired_unrenewed_lease_task_ids()
            .unwrap_or_default();

        let canonical = json!({
            "ready": summary.ready.iter().map(|t| (&t.id, &t.updated_at)).collect::<Vec<_>>(),
            "in_progress": summary.in_progress.iter().map(|t| (&t.id, &t.updated_at)).collect::<Vec<_>>(),
            "blocked": summary.blocked.iter().map(|t| (&t.id, &t.updated_at)).collect::<Vec<_>>(),
            "stale": summary.stale.iter().map(|t| (&t.id, &t.updated_at)).collect::<Vec<_>>(),
            "reclaimable": &reclaimable,
            "open_decisions": summary.needs_you.iter().map(|d| (&d.id, &d.updated_at)).collect::<Vec<_>>(),
            "leases": leases.iter().map(|l| (&l.lease_id, l.generation)).collect::<Vec<_>>(),
            "total_tasks": all_tasks.len(),
        });
        let fp = fc_core::short_sha256_hex(&serde_json::to_string(&canonical).unwrap_or_default());

        let pulse_path = self.config.workspace.store_dir.join("wake-pulse.json");
        let prev: Option<(String, u32)> = fs::read_to_string(&pulse_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
                Some((
                    v.get("fingerprint")?.as_str()?.to_string(),
                    u32::try_from(v.get("consecutive_unchanged")?.as_u64()?).unwrap_or(0),
                ))
            });

        let consecutive_unchanged = match prev {
            Some((ref prev_fp, count)) if prev_fp == &fp => count.saturating_add(1),
            _ => 0,
        };
        let _ = fs::create_dir_all(&self.config.workspace.store_dir);
        let _ = fs::write(
            &pulse_path,
            serde_json::to_string(&json!({
                "fingerprint": fp,
                "consecutive_unchanged": consecutive_unchanged,
            }))
            .unwrap_or_default(),
        );

        let has_actionable =
            !summary.ready.is_empty() || !reclaimable.is_empty() || !summary.stale.is_empty();
        let all_terminal = !all_tasks.is_empty()
            && summary.ready.is_empty()
            && summary.in_progress.is_empty()
            && summary.blocked.is_empty()
            && summary.stale.is_empty()
            && summary.needs_you.is_empty();

        let (action, silent, disarm) = if all_terminal {
            ("teardown_done", true, true)
        } else if consecutive_unchanged >= 3 {
            ("circuit_breaker", false, true)
        } else if has_actionable && consecutive_unchanged == 0 {
            ("advance", false, false)
        } else if !has_actionable
            && summary.in_progress.is_empty()
            && (!summary.blocked.is_empty() || !summary.needs_you.is_empty())
        {
            ("pause_human_blocked", consecutive_unchanged >= 1, true)
        } else if consecutive_unchanged >= 1 {
            ("wait_quiet", true, false)
        } else {
            ("advance", false, false)
        };

        Ok(json!({
            "mode": "wake",
            "action": action,
            "silent": silent,
            "disarm_schedule": disarm,
            "fingerprint": fp,
            "consecutive_unchanged": consecutive_unchanged,
            "frontier": frontier_json,
        }))
    }
}
