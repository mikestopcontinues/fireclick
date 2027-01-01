use super::{
    AppRuntime, BTreeSet, CliError, Command, HookEventKind, HookTarget, Layer, Link, LinkRelation,
    LlmMode, MultiWorkspaceContext, NewSession, Path, STOP_EXCERPT_MAX_CHARS, SessionHookState,
    Stdio, StopWorkerJob, TargetKind, TurnInput, Value, append_remote_sync_error_log,
    capture_needs_you_decisions_from_reply_atomic, drain_remote_outbox_for_cfg, env,
    env_flag_truthy, extract_inline_stop_generation_id, format_turns_excerpt, fs, glob_matches,
    is_antigravity_subagent_transcript, is_ephemeral_subagent_stop, is_non_project_ambient_dir,
    is_remote_stop_push_allowed, is_subprocess_guarded, json, knowledge_v2_default_enabled,
    neutral_allow_output, normalize_rel_path, prune_stale_hook_states, record_inline_stop_commit,
    resolve_inline_stop_new_turns, session_state_tag, should_extract_turn,
    spawn_detached_remote_outbox_drain, truncate_chars_safe,
};

pub(super) fn handle_stop(
    runtime: &mut AppRuntime,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    multi_workspace_ctx: Option<&MultiWorkspaceContext>,
    skip_l1_extract: bool,
) -> Option<String> {
    handle_stop_inner(
        runtime,
        state,
        target,
        session_id,
        payload,
        multi_workspace_ctx,
        skip_l1_extract,
        crate::runtime::exp_p15_validation_gate_enabled(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArchiveAckOutcome {
    Committed,
    AlreadyCommitted,
    NoopEmpty,
    Disabled,
    Failed,
}

/// Maps an incremental transcript read result to `(handled_by_transcript, archive_outcome)`
/// using durable record consumption rather than raw `bytes_read`, so an incomplete trailing UTF-8
/// or JSONL write NEVER receives a false `already_committed` acknowledgment.
pub(super) fn classify_transcript_ingest_outcome(
    res: &fc_core::IncrementalIngestResult,
) -> (bool, Option<ArchiveAckOutcome>) {
    if res.had_incomplete_tail {
        return (true, Some(ArchiveAckOutcome::Failed));
    }
    if !res.ingested_turns.is_empty() {
        return (true, Some(ArchiveAckOutcome::Committed));
    }
    if res.cursor.turn_seq > 0 || res.consumed_bytes > 0 {
        return (true, Some(ArchiveAckOutcome::AlreadyCommitted));
    }
    (false, None)
}

/// Composes durable archival status orthogonally with any computed Stop validation/drain block
/// so an archive failure NEVER discards an already-computed policy block or its nudge reason.
pub(super) fn stop_output_with_ack(
    target: HookTarget,
    require_archive_ack: bool,
    outcome: ArchiveAckOutcome,
    block_output: Option<String>,
) -> Option<String> {
    if !require_archive_ack {
        return block_output.or_else(|| neutral_allow_output(target, HookEventKind::Stop));
    }
    if let Some(block_json) = block_output {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&block_json)
            && let Some(obj) = parsed.as_object_mut()
        {
            obj.insert(
                "fireclick_archive_ack".to_string(),
                Value::String(outcome.as_str().to_string()),
            );
            return Some(parsed.to_string());
        }
        return Some(block_json);
    }
    Some(json!({ "fireclick_archive_ack": outcome.as_str() }).to_string())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_stop_inner(
    runtime: &mut AppRuntime,
    state: &mut SessionHookState,
    target: HookTarget,
    session_id: &str,
    payload: &Value,
    multi_workspace_ctx: Option<&MultiWorkspaceContext>,
    skip_l1_extract: bool,
    validation_gate_enabled: bool,
) -> Option<String> {
    let require_archive_ack = payload
        .get("require_archive_ack")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let stop_active = payload
        .get("stop_hook_active")
        .or_else(|| payload.get("stopHookActive"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if stop_active {
        return stop_output_with_ack(
            target,
            require_archive_ack,
            ArchiveAckOutcome::Disabled,
            None,
        );
    }

    // GlobalUser (`~/.agents/fireclick/stores/user/`) is strictly curated: never run passive Stop
    // extraction, `Needs you` auto-capture, or L2 archival from unconfigured `$HOME`/scratch dirs.
    if runtime.config.workspace.is_global_user() {
        return stop_output_with_ack(
            target,
            require_archive_ack,
            ArchiveAckOutcome::Disabled,
            None,
        );
    }

    let is_trusted_remote = runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && runtime.config.backend.url.is_some();

    let archive_only = payload
        .get("archive_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut stop_block_output: Option<String> = None;

    // Phase 15 bounded diff-SHA validation gate (`<= 2` nudges per session):
    // never fires on read-only turns (`edited_files.is_empty()`), Tier-0 trivial edits,
    // remote-mounted workspaces, intermediate `archive_only` batches, observe-only Stop harnesses
    // (Pi / Antigravity), or ephemeral subagent/critic stops.
    // Note: compute the block decision here without returning early so L2 session turns
    // are ALWAYS archived idempotently below even when the Stop gate nudges the agent.
    if !archive_only
        && !is_trusted_remote
        && validation_gate_enabled
        && matches!(
            target,
            HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok
        )
        && !state.edited_files.is_empty()
        && !is_ephemeral_subagent_stop(payload)
        && state.validation_gate_nudges < 2
        && runtime.config.workspace.is_git_repo
    {
        let fp = runtime.workspace_diff_fingerprint();
        if fp.tier == fc_core::ValidationTier::Tier1 {
            let passed = runtime
                .store
                .latest_validation_for_diff_with_kind(
                    &fp.diff_sha,
                    Some(fc_core::ValidationKind::Code),
                    None,
                )
                .ok()
                .flatten()
                .is_some_and(|r| {
                    r.kind == fc_core::ValidationKind::Code
                        && r.verdict == fc_core::ValidationVerdict::Pass
                        && r.critical_count == 0
                        && r.high_count == 0
                        && r.data_check_evidence.trim().len() >= 12
                        && r.systemic_root_cause.trim().len() >= 12
                });
            if !passed {
                state.validation_gate_nudges = state.validation_gate_nudges.saturating_add(1);
                state.save(
                    &runtime.config.workspace.store_dir,
                    &runtime.config.workspace.workspace_root,
                    session_id,
                );
                let reason = format!(
                    "[fc_validation_gate] Current workspace diff `{}` crosses Tier-1 threshold ({} lines, {} non-test source file(s), high_risk={}) without a matching independent Validator PASS. Dispatch a fresh-context Validator (`fc_search({{ target:'kb', mode:'brief', role:'critic', lens:'code' }})`) to verify systemic bug-class prevention + live data/system health, fix any Critical/High issues (triaging Medium/Low), and record the PASS via `fc_batch({{ validation: {{ kind:'code', diff_sha:'{}', verdict:'pass', critical:0, high:0, validator_model:'...', systemic_root_cause:'...', data_check_evidence:'...' }} }})` before finishing (nudge {}/2).",
                    fp.diff_sha,
                    fp.changed_lines,
                    fp.changed_source_files.len(),
                    fp.touches_high_risk,
                    fp.diff_sha,
                    state.validation_gate_nudges,
                );
                stop_block_output = Some(
                    json!({
                        "decision": "block",
                        "reason": reason,
                    })
                    .to_string(),
                );
            }
        }
    }

    // One-shot scope-bound ready-task drain & unclosed-task reminder (`scope-bound-ready-drain`):
    // remind AT MOST ONCE per session ONLY for tasks owned by this session, overlapping files edited
    // in this session, or when the session prompt explicitly requested draining ready/backlog work —
    // never hijacking narrow unrelated edits or another peer session's `in_progress` task.
    if !archive_only
        && stop_block_output.is_none()
        && !is_trusted_remote
        && crate::runtime::exp_r3_consensus_enabled()
        && !state.stop_drain_reminded
        && !state.edited_files.is_empty()
        && runtime.config.layers.contains(&Layer::Tasks)
        && matches!(
            target,
            HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok
        )
        && crate::runtime::exp_p5_streams_intake_enabled()
    {
        runtime.refresh_external_intake();
    }
    if !archive_only
        && stop_block_output.is_none()
        && !is_trusted_remote
        && crate::runtime::exp_r3_consensus_enabled()
        && !state.stop_drain_reminded
        && !state.edited_files.is_empty()
        && runtime.config.layers.contains(&Layer::Tasks)
        && matches!(
            target,
            HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok
        )
        && let Ok((summary, _)) = runtime.frontier_status_json()
    {
        let caller_owner = env::var("FIRECLICK_OWNER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| session_id.to_string());
        let prompt_lower = state
            .last_prompt
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let prompt_requests_drain = [
            "ready task",
            "ready work",
            "all ready",
            "remaining task",
            "remaining ready",
            "drain",
            "backlog",
            "frontier",
        ]
        .iter()
        .any(|kw| prompt_lower.contains(kw));

        let task_overlaps_edits = |t: &fc_core::TaskRecord| -> bool {
            let text_hay = format!("{} {} {}", t.title, t.spec, t.done_when).to_ascii_lowercase();
            state.edited_files.iter().any(|ef| {
                let norm_ef = normalize_rel_path(ef);
                let base = norm_ef.rsplit('/').next().unwrap_or(norm_ef.as_str());
                let claim_hit = t.soft_claim_paths.iter().any(|cp| {
                    let ncp = normalize_rel_path(cp);
                    ncp == norm_ef || glob_matches(&ncp, &norm_ef) || glob_matches(&norm_ef, &ncp)
                });
                let link_hit = t.links.iter().any(|l| {
                    l.target_kind == TargetKind::File && {
                        let nlp = normalize_rel_path(&l.target_ref);
                        nlp == norm_ef
                            || glob_matches(&nlp, &norm_ef)
                            || glob_matches(&norm_ef, &nlp)
                    }
                });
                let text_hit = !norm_ef.is_empty()
                    && (text_hay.contains(&norm_ef.to_ascii_lowercase())
                        || (base.len() >= 5 && text_hay.contains(&base.to_ascii_lowercase())));
                claim_hit || link_hit || text_hit
            })
        };

        let mut inferred_streams: BTreeSet<String> = state.active_streams.clone();
        if crate::runtime::exp_p5_streams_intake_enabled() {
            if let Ok(env_st) = env::var("FIRECLICK_STREAM")
                && !env_st.trim().is_empty()
            {
                inferred_streams.insert(env_st.trim().to_string());
            }
            if let Ok(all_tasks) = runtime.store.list_all_tasks() {
                for t in &all_tasks {
                    if let Some(ref st) = t.stream
                        && !st.trim().is_empty()
                        && (task_overlaps_edits(t)
                            || (matches!(
                                t.status,
                                fc_core::TaskStatus::InProgress | fc_core::TaskStatus::Done
                            ) && t.owner.as_deref().is_some_and(|ow| {
                                let ow_t = ow.trim();
                                ow_t == "agent"
                                    || fc_core::same_owner_tree(ow_t, &caller_owner)
                                    || fc_core::same_owner_tree(ow_t, session_id)
                            })))
                    {
                        inferred_streams.insert(st.trim().to_string());
                    }
                }
            }
        }

        let is_owned_by_distinct_peer = |t: &fc_core::TaskRecord| -> bool {
            if !crate::runtime::exp_p5_streams_intake_enabled() {
                return false;
            }
            match t.owner.as_deref().map(str::trim) {
                None | Some("" | "agent") => false,
                Some(ow) => {
                    !fc_core::same_owner_tree(ow, &caller_owner)
                        && !fc_core::same_owner_tree(ow, session_id)
                        && !task_overlaps_edits(t)
                }
            }
        };

        let is_in_active_stream = |t: &fc_core::TaskRecord| -> bool {
            if !crate::runtime::exp_p5_streams_intake_enabled() || inferred_streams.is_empty() {
                return true;
            }
            match t.stream.as_deref().map(str::trim) {
                None | Some("") => true,
                Some(st) => inferred_streams.contains(st),
            }
        };

        let scoped_ready: Vec<&str> = summary
            .ready
            .iter()
            .filter(|t| {
                !is_owned_by_distinct_peer(t)
                    && is_in_active_stream(t)
                    && (prompt_requests_drain || task_overlaps_edits(t))
            })
            .map(|t| t.id.as_str())
            .take(5)
            .collect();

        let scoped_prog: Vec<&str> = summary
            .in_progress
            .iter()
            .filter(|t| {
                let owned_by_self = match t.owner.as_deref().map(str::trim) {
                    None | Some("") => false,
                    Some("agent") => prompt_requests_drain || task_overlaps_edits(t),
                    Some(ow) => {
                        fc_core::same_owner_tree(ow, &caller_owner)
                            || fc_core::same_owner_tree(ow, session_id)
                    }
                };
                let unowned_or_generic =
                    matches!(t.owner.as_deref().map(str::trim), None | Some("" | "agent"));
                owned_by_self
                    || (unowned_or_generic && (prompt_requests_drain || task_overlaps_edits(t)))
            })
            .map(|t| t.id.as_str())
            .take(5)
            .collect();

        if !scoped_ready.is_empty() || !scoped_prog.is_empty() {
            state.stop_drain_reminded = true;
            state.save(
                &runtime.config.workspace.store_dir,
                &runtime.config.workspace.workspace_root,
                session_id,
            );
            let edited_list: Vec<&str> = state
                .edited_files
                .iter()
                .map(String::as_str)
                .take(4)
                .collect();
            let reason = format!(
                "[fc_drain_check] You modified workspace files ([{}]) while authorized/overlapping tracked task(s) remain open (ready=[{}], in_progress=[{}]). Transition completed tasks to `done` (`fc_batch({{ transition: {{ id, status: 'finish', verified_by }} }})`) or `blocked` (`waiting_on=...`) before ending the turn.",
                edited_list.join(", "),
                scoped_ready.join(", "),
                scoped_prog.join(", ")
            );
            stop_block_output = Some(
                json!({
                    "decision": "block",
                    "reason": reason,
                })
                .to_string(),
            );
        }
    }

    if !runtime.config.layers.contains(&Layer::Knowledge) {
        return stop_output_with_ack(
            target,
            require_archive_ack,
            ArchiveAckOutcome::Disabled,
            stop_block_output,
        );
    }

    let sess_title = payload
        .get("title")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| {
            state
                .last_prompt
                .as_deref()
                .map(|p| truncate_chars_safe(p, 80))
        });

    let build_meta = || {
        let mut meta = NewSession::work(
            session_id.to_string(),
            runtime.config.workspace.project_id.clone(),
            target.harness_id(),
        );
        meta.title.clone_from(&sess_title);
        meta
    };

    // O(1) incremental byte-offset tail ingestion when a transcript file path is present.
    let transcript_path = payload
        .get("transcript_path")
        .or_else(|| payload.get("transcriptPath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .filter(|p| p.is_file());

    let mut remote_enqueued_atomically = false;
    let remote_push_url: Option<String> = if runtime.config.backend.mode
        == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && let Some(ref raw_url) = runtime.config.backend.url
    {
        match is_remote_stop_push_allowed(
            &runtime.config.workspace.workspace_root,
            &runtime.config.workspace.store_dir,
            state,
            multi_workspace_ctx,
            session_id,
        ) {
            Ok(()) => Some(fc_core::normalize_remote_base_url(raw_url)),
            Err(reason) => {
                append_remote_sync_error_log(
                    &runtime.config.workspace.store_dir,
                    &format!(
                        "blocked remote L2 push in handle_stop for session={session_id}: {reason}"
                    ),
                );
                None
            }
        }
    } else {
        None
    };

    let stop_generation_id = extract_inline_stop_generation_id(payload);
    let generation_key = stop_generation_id.as_deref().map(|g| format!("gen:{g}"));
    let mut generation_committed_in_tx = false;
    let mut ingested_delta: Option<(usize, usize, Vec<TurnInput>)> = None;
    let mut handled_by_transcript = false;
    let mut archive_outcome: Option<ArchiveAckOutcome> = None;

    if let Some(tp) = transcript_path {
        if let Some(ref dest_url) = remote_push_url {
            let ws_key = fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
            match runtime
                .sessions
                .ingest_transcript_incremental_with_remote_outbox(
                    build_meta(),
                    tp,
                    &ws_key,
                    dest_url,
                    generation_key.as_deref(),
                ) {
                Ok(res) => {
                    let (handled, outcome) = classify_transcript_ingest_outcome(&res);
                    handled_by_transcript = handled;
                    archive_outcome = outcome;
                    if !res.ingested_turns.is_empty() {
                        remote_enqueued_atomically = true;
                        if generation_key.is_some() {
                            generation_committed_in_tx = true;
                        }
                        ingested_delta = Some((res.from_turn, res.to_turn, res.ingested_turns));
                    }
                }
                Err(err) => {
                    handled_by_transcript = true;
                    archive_outcome = Some(ArchiveAckOutcome::Failed);
                    append_remote_sync_error_log(
                        &runtime.config.workspace.store_dir,
                        &format!(
                            "local stop remote-outbox transcript ingest failed for session={session_id}: {err}"
                        ),
                    );
                }
            }
        } else {
            let gen_key_ref = generation_key.as_deref();
            if let Ok(res) = runtime.sessions.ingest_transcript_incremental_with_hook(
                build_meta(),
                tp,
                |_, _, _| {
                    if let Some(gk) = gen_key_ref {
                        let _ = runtime.sessions.record_inline_stop_event(session_id, gk)?;
                    }
                    Ok(())
                },
            ) {
                // Only fall back to inline payload messages if the transcript file was genuinely empty (0 turns ever).
                let (handled, outcome) = classify_transcript_ingest_outcome(&res);
                handled_by_transcript = handled;
                archive_outcome = outcome;
                if !res.ingested_turns.is_empty() {
                    if generation_key.is_some() {
                        generation_committed_in_tx = true;
                    }
                    ingested_delta = Some((res.from_turn, res.to_turn, res.ingested_turns));
                }
            } else {
                handled_by_transcript = true;
                archive_outcome = Some(ArchiveAckOutcome::Failed);
            }
        }
    }

    if !handled_by_transcript {
        let plan = resolve_inline_stop_new_turns(&runtime.sessions, session_id, payload, state);
        if plan.turns.is_empty() {
            archive_outcome = Some(if plan.already_committed {
                ArchiveAckOutcome::AlreadyCommitted
            } else {
                ArchiveAckOutcome::NoopEmpty
            });
        } else {
            let event_key_opt = plan
                .dedup_key
                .as_deref()
                .filter(|k| k.starts_with("evt:") || k.starts_with("epoch:"));
            // R7-M1 + R8-M2 + R7-H1a: Claim `event_key`, register `generation_key`, AND slice
            // cumulative suffixes inside the SAME `BEGIN IMMEDIATE` transaction as turn ingestion
            // (+ remote outbox enqueue)!
            if let Some(ref dest_url) = remote_push_url {
                let ws_key =
                    fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
                match runtime.sessions.ingest_inline_stop_with_remote_outbox(
                    build_meta(),
                    &plan.turns,
                    &ws_key,
                    dest_url,
                    event_key_opt,
                    generation_key.as_deref(),
                    plan.commit_mode,
                ) {
                    Ok(Some((from_turn, to_turn, _))) => {
                        if generation_key.is_some() {
                            generation_committed_in_tx = true;
                        }
                        record_inline_stop_commit(state, plan.dedup_key, plan.confirmed_cumulative);
                        state.save(
                            &runtime.config.workspace.store_dir,
                            &runtime.config.workspace.workspace_root,
                            session_id,
                        );
                        remote_enqueued_atomically = true;
                        ingested_delta =
                            Some((from_turn, to_turn, fc_core::redact_turns(&plan.turns)));
                        archive_outcome = Some(ArchiveAckOutcome::Committed);
                    }
                    Ok(None) => {
                        archive_outcome = Some(ArchiveAckOutcome::AlreadyCommitted);
                    }
                    Err(err) => {
                        archive_outcome = Some(ArchiveAckOutcome::Failed);
                        append_remote_sync_error_log(
                            &runtime.config.workspace.store_dir,
                            &format!(
                                "local stop remote-outbox inline ingest failed for session={session_id}: {err}"
                            ),
                        );
                    }
                }
            } else {
                match runtime.sessions.ingest_inline_stop_idempotent(
                    build_meta(),
                    &plan.turns,
                    event_key_opt,
                    generation_key.as_deref(),
                    plan.commit_mode,
                ) {
                    Ok(Some((from_turn, to_turn, redacted_turns))) => {
                        if generation_key.is_some() {
                            generation_committed_in_tx = true;
                        }
                        record_inline_stop_commit(state, plan.dedup_key, plan.confirmed_cumulative);
                        state.save(
                            &runtime.config.workspace.store_dir,
                            &runtime.config.workspace.workspace_root,
                            session_id,
                        );
                        ingested_delta = Some((from_turn, to_turn, redacted_turns));
                        archive_outcome = Some(ArchiveAckOutcome::Committed);
                    }
                    Ok(None) => {
                        archive_outcome = Some(ArchiveAckOutcome::AlreadyCommitted);
                    }
                    Err(_) => {
                        archive_outcome = Some(ArchiveAckOutcome::Failed);
                    }
                }
            }
        }
    }

    let mut archive_outcome = archive_outcome.unwrap_or(ArchiveAckOutcome::NoopEmpty);
    let is_agy_subagent = target == HookTarget::Antigravity
        && transcript_path.is_some_and(is_antigravity_subagent_transcript);

    // R7-H1a: When a non-failed Stop carries a `generation_id` whose `gen:*` row was not already
    // committed inside the ingest transaction (e.g. an AlreadyCommitted/NoopEmpty `archive_only`
    // batch or blocked Stop), register it fail-closed so a ledger write failure never yields an
    // optimistic ack without generation ordering protection.
    if archive_outcome != ArchiveAckOutcome::Failed
        && !generation_committed_in_tx
        && (archive_only || stop_block_output.is_some())
        && let Some(ref gk) = generation_key
        && runtime
            .sessions
            .record_inline_stop_event(session_id, gk)
            .is_err()
    {
        archive_outcome = ArchiveAckOutcome::Failed;
    }

    // R7-M1: Shared post-ingest dispatch (remote outbox drain + detached passive L1 extraction)
    // executes ONCE before policy-block and partial-tail failure returns so any durably committed
    // prefix turns are never lost to passive extraction.
    let mut remote_stop_drained_early = false;
    let had_ingested_delta = ingested_delta.is_some();
    if let Some((from_turn, to_turn, new_turns)) = ingested_delta {
        let should_push_remote = remote_push_url.is_some();
        if should_push_remote && remote_enqueued_atomically {
            spawn_detached_remote_outbox_drain(&runtime.config.workspace.workspace_root);
            remote_stop_drained_early = true;
        } else {
            // Never run speculative passive L1 extraction in ambient non-project dirs (`$HOME`, `/tmp`,
            // scratch dirs) or ephemeral subagent/worker stops, which otherwise accumulate noisy
            // `agent_inferred` observations. Explicit MCP/CLI `fc_kb_record` still works everywhere.
            let suppress_ambient_extract = (!runtime.config.workspace.is_git_repo
                && is_non_project_ambient_dir(&runtime.config.workspace.workspace_root))
                || is_ephemeral_subagent_stop(payload)
                || is_agy_subagent;

            if (!archive_only
                && !skip_l1_extract
                && !suppress_ambient_extract
                && runtime.config.llm.mode != LlmMode::Off)
                || should_push_remote
            {
                let redacted_turns = fc_core::redact_turns(&new_turns);
                let excerpt = fc_core::redact_secrets(&format_turns_excerpt(
                    &redacted_turns,
                    STOP_EXCERPT_MAX_CHARS,
                ));
                let redacted_title = sess_title.as_deref().map(fc_core::redact_secrets);
                if !excerpt.trim().is_empty() || should_push_remote {
                    if should_push_remote {
                        if let Some(ref raw_url) = runtime.config.backend.url {
                            let dest_url = fc_core::normalize_remote_base_url(raw_url);
                            let ws_key = fc_core::canonical_workspace_key(
                                &runtime.config.workspace.workspace_root,
                            );
                            let _ = runtime.sessions.enqueue_remote_outbox(
                                &ws_key,
                                &dest_url,
                                session_id,
                                target.harness_id(),
                                redacted_title.as_deref(),
                                from_turn,
                                to_turn,
                                &redacted_turns,
                                None,
                            );
                            spawn_detached_remote_outbox_drain(
                                &runtime.config.workspace.workspace_root,
                            );
                        }
                    } else {
                        let job = StopWorkerJob {
                            cwd: runtime.config.workspace.workspace_root.clone(),
                            session_id: session_id.to_string(),
                            from_turn,
                            to_turn,
                            transcript_excerpt: excerpt,
                            harness: Some(target.harness_id().to_string()),
                            title: redacted_title,
                            remote_turns: Vec::new(),
                            destination_url: None,
                            delivery_id: None,
                            seq: 0,
                        };
                        if runtime.config.llm.mode == LlmMode::Sync
                            || env_flag_truthy("FIRECLICK_SYNC_STOP")
                        {
                            let _ = execute_stop_job(runtime, &job);
                        } else {
                            spawn_detached_stop_worker(&runtime.config.workspace.store_dir, &job);
                        }
                    }
                }
            }
        }
    }

    // Honor any computed Stop policy block orthogonally BEFORE returning on archival failure so
    // an archive error never erases a validation or drain block whose nudge counter already fired.
    if let Some(block_json) = stop_block_output {
        return stop_output_with_ack(
            target,
            require_archive_ack,
            archive_outcome,
            Some(block_json),
        );
    }

    if archive_outcome == ArchiveAckOutcome::Failed {
        return stop_output_with_ack(target, require_archive_ack, ArchiveAckOutcome::Failed, None);
    }

    if archive_only {
        return stop_output_with_ack(target, require_archive_ack, archive_outcome, None);
    }

    let last_msg = payload
        .get("last_assistant_message")
        .or_else(|| payload.get("lastAssistantMessage"))
        .and_then(Value::as_str)
        .unwrap_or("");

    prune_stale_hook_states(
        &runtime.config.workspace.store_dir,
        &runtime.config.workspace.workspace_root,
        session_id,
    );
    // Preserve O(1) zero-write fast path on unchanged-transcript noop Stops while ensuring real
    // Stop finalizations (ingested turns, generation-fenced final pages, or reply captures) clean
    // up active_sessions reliably.
    if had_ingested_delta || stop_generation_id.is_some() || !last_msg.trim().is_empty() {
        let _ = runtime.store.remove_active_session(session_id);
    }

    if remote_stop_drained_early {
        return stop_output_with_ack(target, require_archive_ack, archive_outcome, None);
    }

    // R8-H1 + R8-H2: Generation-fenced, store.db-atomic Stop finalization:
    // 1. Obtain the monotonic arrival `rowid` (`gen_seq`) for `gen:<generation_id>` from
    //    `sessions.db` (failing closed with `Failed` if `sessions.db` cannot read/register it).
    // 2. Execute prior-decision retirement, replacement decision insertion, AND the applied
    //    `session_stop_finalizations` watermark advance inside ONE `BEGIN IMMEDIATE` transaction
    //    in `store.db` so concurrent older claimants can NEVER retire a newer generation's open
    //    decisions and any `store.db` write failure rolls back cleanly without consuming the
    //    watermark!
    if !skip_l1_extract && !is_trusted_remote {
        let gen_fence_owned: Option<(i64, String)> = match stop_generation_id.as_deref() {
            Some(gen_id) => match runtime
                .sessions
                .ensure_inline_stop_generation_seq(session_id, gen_id)
            {
                Ok(seq) => Some((seq, gen_id.to_string())),
                Err(_) => {
                    return stop_output_with_ack(
                        target,
                        require_archive_ack,
                        ArchiveAckOutcome::Failed,
                        None,
                    );
                }
            },
            None => None,
        };
        let gen_fence = gen_fence_owned
            .as_ref()
            .map(|(seq, id)| (*seq, id.as_str()));

        let capture_decisions =
            !is_agy_subagent && !is_ephemeral_subagent_stop(payload) && !last_msg.trim().is_empty();

        let apply_outcome = if capture_decisions {
            capture_needs_you_decisions_from_reply_atomic(
                runtime,
                session_id,
                last_msg,
                state.last_prompt.as_deref(),
                gen_fence,
            )
        } else if runtime.config.layers.contains(&Layer::Knowledge) && gen_fence.is_some() {
            let sid_tag = format!("session:{}", session_state_tag(session_id));
            runtime
                .store
                .apply_stop_decisions_atomic(session_id, &sid_tag, gen_fence, false, &[])
        } else {
            Ok(fc_core::store::StopDecisionApplyOutcome::Applied {
                retired_count: 0,
                created_count: 0,
            })
        };

        match apply_outcome {
            Ok(fc_core::store::StopDecisionApplyOutcome::SkippedStaleOrApplied) => {}
            Ok(fc_core::store::StopDecisionApplyOutcome::Applied { .. }) => {
                if knowledge_v2_default_enabled() {
                    let prev_defer = runtime.defer_projection_sync;
                    runtime.defer_projection_sync = true;
                    let _ = runtime.consolidate_agent_entries();
                    runtime.defer_projection_sync = prev_defer;
                }
            }
            Err(_) => {
                return stop_output_with_ack(
                    target,
                    require_archive_ack,
                    ArchiveAckOutcome::Failed,
                    None,
                );
            }
        }
    }

    stop_output_with_ack(target, require_archive_ack, archive_outcome, None)
}

pub fn run_after_stop_worker_file(job_path: &Path) -> Result<(), CliError> {
    let raw = match fs::read_to_string(job_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(e) => return Err(CliError::Io(e)),
    };
    let job: StopWorkerJob = serde_json::from_str(&raw)?;
    let is_remote_job = job.destination_url.is_some() || !job.remote_turns.is_empty();

    if let Ok(home) = fc_core::FireclickHome::resolve()
        && let Ok(cfg) =
            fc_core::ResolvedConfig::load_for_home(&job.cwd, &home, &|k| env::var(k).ok())
    {
        if cfg.backend.mode == fc_core::BackendMode::Remote
            && cfg.backend.url_trusted
            && let Some(ref raw_url) = cfg.backend.url
        {
            let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
            let ws_key = fc_core::canonical_workspace_key(&cfg.workspace.workspace_root);
            if !job.remote_turns.is_empty() {
                let job_dest = job.destination_url.as_deref().map_or_else(
                    || fc_core::normalize_remote_base_url(raw_url),
                    fc_core::normalize_remote_base_url,
                );
                let _ = sessions.enqueue_remote_outbox(
                    &ws_key,
                    &job_dest,
                    &job.session_id,
                    job.harness.as_deref().unwrap_or("cli"),
                    job.title.as_deref(),
                    job.from_turn,
                    job.to_turn,
                    &job.remote_turns,
                    job.delivery_id.as_deref(),
                )?;
            }
            let _ = fs::remove_file(job_path);
            return drain_remote_outbox_for_cfg(&home, &cfg, raw_url);
        }

        if is_remote_job {
            let sessions = fc_core::SessionArchive::open(&cfg.workspace.sessions_db_path)?;
            let ws_key = fc_core::canonical_workspace_key(&cfg.workspace.workspace_root);
            if !job.remote_turns.is_empty() {
                let job_dest = job.destination_url.as_deref().map_or_else(
                    || "unknown-remote".to_string(),
                    fc_core::normalize_remote_base_url,
                );
                let _ = sessions.enqueue_remote_outbox(
                    &ws_key,
                    &job_dest,
                    &job.session_id,
                    job.harness.as_deref().unwrap_or("cli"),
                    job.title.as_deref(),
                    job.from_turn,
                    job.to_turn,
                    &job.remote_turns,
                    job.delivery_id.as_deref(),
                );
            }
            let reason = format!(
                "workspace {} is no longer a trusted remote mount (mode={:?})",
                cfg.workspace.workspace_root.display(),
                cfg.backend.mode
            );
            let _ = sessions.quarantine_all_pending_remote_outbox(&ws_key, &reason);
            let _ = fs::remove_file(job_path);
            append_remote_sync_error_log(&cfg.workspace.store_dir, &reason);
            return Err(CliError::Usage(format!(
                "[fc_remote_outbox] Quarantined remote L2 job: {reason}"
            )));
        }
    }

    let mut runtime = AppRuntime::open(&job.cwd)?;
    runtime.defer_projection_sync = true;
    let res = execute_stop_job(&mut runtime, &job);
    if res.is_ok() {
        let _ = fs::remove_file(job_path);
    }
    res
}

pub fn execute_stop_job(runtime: &mut AppRuntime, job: &StopWorkerJob) -> Result<(), CliError> {
    let is_trusted_remote = runtime.config.backend.mode == fc_core::BackendMode::Remote
        && runtime.config.backend.url_trusted
        && runtime.config.backend.url.is_some();

    if is_trusted_remote {
        if let Some(ref raw_url) = runtime.config.backend.url {
            let ws_key = fc_core::canonical_workspace_key(&runtime.config.workspace.workspace_root);
            if !job.remote_turns.is_empty() {
                let dest = job.destination_url.as_deref().map_or_else(
                    || fc_core::normalize_remote_base_url(raw_url),
                    fc_core::normalize_remote_base_url,
                );
                let _ = runtime.sessions.enqueue_remote_outbox(
                    &ws_key,
                    &dest,
                    &job.session_id,
                    job.harness.as_deref().unwrap_or("cli"),
                    job.title.as_deref(),
                    job.from_turn,
                    job.to_turn,
                    &job.remote_turns,
                    job.delivery_id.as_deref(),
                )?;
            }
            drain_remote_outbox_for_cfg(&runtime.home, &runtime.config, raw_url)?;
        }
        return Ok(());
    }

    if runtime.config.llm.mode == LlmMode::Off {
        if knowledge_v2_default_enabled() {
            let _ = runtime.consolidate_agent_entries();
        }
        return Ok(());
    }

    // Consolidate near-duplicate agent entries without running `materialize_stale_tasks()` post-teardown
    // (which would falsely reopen `done` tasks after the session's own final `git commit`).
    if knowledge_v2_default_enabled() {
        let _ = runtime.consolidate_agent_entries();
    }

    let decision_engine = runtime.resolve_decision_engine(false);
    let (worth_extracting, _) = should_extract_turn(&*decision_engine, &job.transcript_excerpt)?;
    if !worth_extracting {
        return Ok(());
    }

    let Some(extractor) = runtime.resolve_session_extractor() else {
        return Ok(());
    };
    let proposed = extractor.extract(&job.transcript_excerpt)?;
    if proposed.is_empty() {
        return Ok(());
    }

    let evidence = Link {
        relation: LinkRelation::Evidence,
        target_kind: TargetKind::SessionTurn,
        target_ref: format!("{}:{}-{}", job.session_id, job.from_turn, job.to_turn),
    };
    let _ = runtime.record_proposed_entries(proposed, Some(&evidence))?;
    if knowledge_v2_default_enabled() {
        let _ = runtime.consolidate_agent_entries();
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn detach_background_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(unix))]
pub(super) fn detach_background_process_group(_cmd: &mut Command) {}

pub(super) fn spawn_detached_stop_worker(store_dir: &Path, job: &StopWorkerJob) {
    if is_subprocess_guarded() || env_flag_truthy("FIRECLICK_NO_BG_WORKERS") {
        return;
    }
    let _ = fs::create_dir_all(store_dir);
    let job_path = store_dir.join(format!(
        "pending-stop-{}-{}-{}.json",
        session_state_tag(&job.session_id),
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    let Ok(serialized) = serde_json::to_string(job) else {
        return;
    };
    if fs::write(&job_path, serialized).is_err() {
        return;
    }
    let Ok(exe) = env::current_exe() else {
        let _ = fs::remove_file(&job_path);
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.arg("worker")
        .arg("--after-stop")
        .arg(&job_path)
        .env("FIRECLICK_SUBPROCESS", "1")
        .env("FABRIKIT_KB_SUBPROCESS", "1")
        .env("FABRIKIT_PI_KB_SUBPROCESS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach_background_process_group(&mut cmd);
    let spawned = cmd.spawn();
    if spawned.is_err() {
        let _ = fs::remove_file(&job_path);
    }
}
