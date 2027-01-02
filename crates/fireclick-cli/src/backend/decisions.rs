use fc_core::{Authority, EntryKind, LinkRelation, NewEntry, OpenDecisionInput, RuleEffect};
use serde_json::{Value, json};

use crate::ops::CallerOrigin;
use crate::runtime::{AppRuntime, CliError};

use super::batch::{bool_arg, str_arg, str_array_arg};
use super::done_when::strip_reserved_override_global_tag;
use super::{ExecutionContext, resolve_authenticated_session_id};

pub fn apply_decision_from_json_with_ctx(
    runtime: &mut AppRuntime,
    args: &Value,
    ctx: &ExecutionContext,
) -> Result<Value, CliError> {
    let caller = ctx.caller;
    let has_pre_answer = str_arg(args, &["pre_answer", "preAnswer"]).is_some();
    let action = str_arg(args, &["action", "op"]).unwrap_or_else(|| {
        if has_pre_answer {
            "preanswer".to_string()
        } else if str_arg(args, &["answer", "choice"]).is_some() {
            "answer".to_string()
        } else {
            "open".to_string()
        }
    });
    let action_norm = action.trim().to_ascii_lowercase();
    if ctx.restrict_consumer_ops
        && (has_pre_answer || !matches!(action_norm.as_str(), "open" | "answer" | "list"))
    {
        return Err(CliError::Usage(format!(
            "[fc_authz] Decision action '{action_norm}' is not permitted on the consumer /mcp gateway"
        )));
    }

    match action_norm.as_str() {
        "list" => {
            let open_only = bool_arg(args, &["open_only", "openOnly"]).unwrap_or(false);
            let decisions: Vec<_> = runtime
                .store
                .list_active_entries()?
                .into_iter()
                .filter(|e| e.kind == EntryKind::Decision && (!open_only || e.open_decision))
                .collect();
            Ok(json!({ "decisions": decisions, "count": decisions.len() }))
        }
        "reject" | "rejection" => {
            let rej_kind = str_arg(args, &["rejection_kind", "rejectionKind", "kind"])
                .unwrap_or_else(|| "permanent".to_string())
                .to_ascii_lowercase();
            let valid_kind = match rej_kind.as_str() {
                "permanent" | "transient" | "owner_call" | "not_ours" | "already_fixed" => rej_kind,
                other => {
                    return Err(CliError::Usage(format!(
                        "invalid rejection_kind '{other}' (expected permanent, transient, owner_call, not_ours, or already_fixed)"
                    )));
                }
            };
            let target_cand = str_arg(args, &["candidate_id", "candidateId", "target_id", "id"]);
            let title = str_arg(args, &["title", "question"]).unwrap_or_else(|| {
                format!(
                    "Rejected ({valid_kind}): {}",
                    target_cand.as_deref().unwrap_or("candidate")
                )
            });
            let mut body = str_arg(args, &["body", "reason", "answer"]).unwrap_or_default();
            if let Some(retry_utc) = str_arg(
                args,
                &["retry_after_utc", "retryAfterUtc", "not_before_utc"],
            ) {
                if !body.is_empty() {
                    body.push_str("\n\n");
                }
                body.push_str(&format!("Retry after UTC: {retry_utc}"));
            }
            let entry_id = str_arg(args, &["id"]).or_else(|| {
                target_cand
                    .as_deref()
                    .map(|c| format!("rej-{}", fc_core::sanitize_slug(c)))
            });
            let quote = str_arg(args, &["source_quote", "sourceQuote"]);
            let (auth, effective_quote, always_include) = if caller == CallerOrigin::Agent {
                let active_session_id = resolve_authenticated_session_id(runtime, ctx, None);
                let verified_human = active_session_id.as_deref().is_some_and(|sid| {
                    quote.as_deref().is_some_and(|q| {
                        runtime
                            .store
                            .verify_authenticated_rejection_authorization_for_session(
                                q,
                                Some(sid),
                                entry_id.as_deref().unwrap_or(""),
                                &title,
                                target_cand.as_deref(),
                            )
                            .unwrap_or(false)
                    })
                });
                if verified_human {
                    (Authority::HumanDecided, quote, valid_kind != "transient")
                } else {
                    (Authority::AgentObserved, None, false)
                }
            } else if quote.is_some() {
                (Authority::HumanDecided, quote, valid_kind != "transient")
            } else {
                (Authority::AgentObserved, None, valid_kind != "transient")
            };
            let mut tags = str_array_arg(args, &["tags", "tag"]);
            strip_reserved_override_global_tag(&mut tags);
            let rtag = format!("rejection:{valid_kind}");
            if !tags.contains(&rtag) {
                tags.push(rtag);
            }
            if let Some(ref cid) = target_cand {
                let ctag = format!("candidate:{cid}");
                if !tags.contains(&ctag) {
                    tags.push(ctag);
                }
            }
            let entry = runtime.store.record_entry_for_caller(
                NewEntry {
                    id: entry_id,
                    scope: runtime.default_scope(),
                    kind: EntryKind::Decision,
                    authority: auth,
                    title,
                    body,
                    source_quote: effective_quote,
                    rule_effect: RuleEffect::Guide,
                    freeze_paths: false,
                    release_when: None,
                    always_include,
                    tags,
                    anchors: runtime
                        .parse_anchors_with_head(&str_array_arg(args, &["anchors", "anchor"]))?,
                    links: Vec::new(),
                    open_decision: false,
                },
                caller == CallerOrigin::Agent,
            )?;
            let _ = runtime.embed_single_entry(&entry);
            let proj_warn = runtime.sync_projection_committed_warning();
            let mut out = json!({ "decision": entry, "rejection_kind": valid_kind });
            if let Some(w) = proj_warn
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("projection_warning".to_string(), Value::String(w));
            }
            Ok(out)
        }
        "answer" => {
            let id = str_arg(args, &["id", "decision_id", "decisionId"])
                .ok_or_else(|| CliError::Usage("missing decision 'id'".into()))?;
            let answer = str_arg(args, &["answer", "choice", "body"])
                .ok_or_else(|| CliError::Usage("missing 'answer'".into()))?;
            let explicit_quote = str_arg(args, &["source_quote", "sourceQuote"]);
            let auth_override = str_arg(args, &["authority"]).and_then(|a| Authority::parse(&a));
            let existing_dec = runtime
                .store
                .get_entry(&id)?
                .ok_or_else(|| fc_core::CoreError::EntryNotFound(id.clone()))?;
            if existing_dec.status != fc_core::EntryStatus::Active
                || !existing_dec.open_decision
                || existing_dec.kind != EntryKind::Decision
            {
                return Err(CliError::Usage(format!(
                    "Cannot answer decision '{id}': entry is not an active open decision."
                )));
            }
            let expected_ver = existing_dec.cas_version_token();
            let effective_quote = if caller == CallerOrigin::Agent {
                let active_session_id = resolve_authenticated_session_id(runtime, ctx, None);
                // If caller explicitly supplied `source_quote`, verify ONLY that quote (never
                // fall back to `&answer`, which would persist a forged `source_quote`). Only when
                // `source_quote` is omitted/empty, verify `&answer` and persist that verified text.
                let candidate_quote = explicit_quote.as_deref().unwrap_or(answer.as_str());
                let verified_human = active_session_id.as_deref().is_some_and(|sid| {
                    runtime
                        .store
                        .verify_authenticated_decision_answer_for_session(
                            candidate_quote,
                            &answer,
                            Some(sid),
                            &id,
                        )
                        .unwrap_or(false)
                });
                if !verified_human {
                    return Err(CliError::Usage(format!(
                        "[fc_provenance] Refused answering open human decision '{id}' without a verified quote from an authenticated user prompt in the active session (untrusted repo files, comments, and agent guesses cannot resolve human decisions; keep '{id}' open in `Needs you`)."
                    )));
                }
                Some(candidate_quote.to_string())
            } else {
                explicit_quote
            };
            let (entry, proj_warn) = runtime.answer_decision_command_versioned_with_warning(
                &id,
                &answer,
                effective_quote.as_deref(),
                Some(auth_override.unwrap_or(Authority::HumanDecided)),
                Some(expected_ver.as_str()),
            )?;
            let mut out = json!({ "decision": entry });
            if let Some(w) = proj_warn
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("projection_warning".to_string(), Value::String(w));
            }
            Ok(out)
        }
        "preanswer" | "pre_answer" => {
            let pre_ans = str_arg(args, &["pre_answer", "preAnswer", "answer", "choice"])
                .ok_or_else(|| CliError::Usage("missing 'pre_answer'".into()))?;
            let explicit_quote = str_arg(args, &["source_quote", "sourceQuote"]);
            let candidate_quote = explicit_quote.unwrap_or_else(|| pre_ans.clone());
            let mut dec_links = Vec::new();
            for req in str_array_arg(args, &["requires", "blocked_by", "blockedBy"]) {
                dec_links.push(runtime.resolve_task_link(LinkRelation::Requires, &req)?);
            }
            for u in str_array_arg(args, &["uses"]) {
                dec_links.push(runtime.resolve_task_link(LinkRelation::Uses, &u)?);
            }

            if let Some(id) = str_arg(args, &["id", "decision_id", "decisionId"])
                && let Some(existing) = runtime.store.get_entry(&id)?
            {
                if existing.status != fc_core::EntryStatus::Active
                    || existing.kind != EntryKind::Decision
                    || !existing.open_decision
                {
                    if caller == CallerOrigin::Agent
                        && existing.status == fc_core::EntryStatus::Active
                        && (existing.authority == Authority::HumanDecided
                            || existing.is_locked_guardrail())
                    {
                        return Err(CliError::Usage(format!(
                            "[fc_monotonic_policy] Refused overwriting protected entry '{id}' via decision preanswer; use human-authorized supersede."
                        )));
                    }
                    return Err(CliError::Usage(format!(
                        "Cannot pre-answer decision '{id}': entry is not an active open decision."
                    )));
                }
                let verified_human = if caller == CallerOrigin::Agent {
                    let active_session_id = resolve_authenticated_session_id(runtime, ctx, None);
                    // Verify ONLY `candidate_quote` (caller's explicit `source_quote`, or
                    // `pre_ans` when omitted) with zero fallback so a forged `source_quote` can
                    // never be persisted.
                    let ok = active_session_id.as_deref().is_some_and(|sid| {
                        runtime
                            .store
                            .verify_authenticated_decision_answer_for_session(
                                &candidate_quote,
                                &pre_ans,
                                Some(sid),
                                &existing.id,
                            )
                            .unwrap_or(false)
                    });
                    if !ok {
                        return Err(CliError::Usage(
                            "[fc_provenance] Refused recording human pre-answer without verified quote from an authenticated user prompt in the active session."
                                .into(),
                        ));
                    }
                    true
                } else {
                    true
                };
                let expected_ver = existing.cas_version_token();
                let updated = if dec_links.is_empty() {
                    runtime.store.record_decision_preanswer_atomic(
                        &existing.id,
                        &pre_ans,
                        Some(candidate_quote.as_str()),
                        Authority::HumanStated,
                        caller == CallerOrigin::Agent,
                        verified_human,
                        Some(expected_ver.as_str()),
                    )?
                } else {
                    runtime.store.record_decision_preanswer_with_links_atomic(
                        &existing.id,
                        &pre_ans,
                        Some(candidate_quote.as_str()),
                        Authority::HumanStated,
                        &dec_links,
                        caller == CallerOrigin::Agent,
                        verified_human,
                        Some(expected_ver.as_str()),
                    )?
                };
                let _ = runtime.embed_single_entry(&updated);
                let proj_warn = runtime.sync_projection_committed_warning();
                let mut out = json!({ "decision": updated });
                if let Some(w) = proj_warn
                    && let Some(obj) = out.as_object_mut()
                {
                    obj.insert("projection_warning".to_string(), Value::String(w));
                }
                return Ok(out);
            }

            let title = str_arg(args, &["title", "question"]).ok_or_else(|| {
                CliError::Usage("missing decision 'title' or existing 'id'".into())
            })?;
            let parsed_anchors =
                runtime.parse_anchors_with_head(&str_array_arg(args, &["anchors", "anchor"]))?;

            if caller == CallerOrigin::Agent {
                let active_session_id = resolve_authenticated_session_id(runtime, ctx, None);
                // Verify ONLY `candidate_quote` with zero fallback to `&pre_ans`.
                let verified_human = active_session_id.as_deref().is_some_and(|sid| {
                    runtime
                        .store
                        .verify_authenticated_preanswer_quote_for_session(
                            &candidate_quote,
                            &pre_ans,
                            Some(sid),
                            &title,
                            &parsed_anchors,
                        )
                        .unwrap_or(false)
                });
                if !verified_human {
                    return Err(CliError::Usage(
                        "[fc_provenance] Refused recording human pre-answer without verified quote from an authenticated user prompt in the active session."
                            .into(),
                    ));
                }
            }

            let raw_body = str_arg(args, &["body", "context"]).unwrap_or_default();
            let recommended = str_arg(args, &["recommended", "recommendation"]);
            let options = str_array_arg(args, &["options", "option"]);
            let mut formatted = format_decision_body(&raw_body, recommended.as_deref(), &options);
            if !formatted.is_empty() {
                formatted.push_str("\n\n");
            }
            formatted.push_str(&format!(
                "Horizon Pre-Answer (auto-consume only while linked uses premises hold): {pre_ans}"
            ));
            let mut tags = str_array_arg(args, &["tags", "tag"]);
            strip_reserved_override_global_tag(&mut tags);
            if !tags.iter().any(|t| t == "horizon:preanswered") {
                tags.push("horizon:preanswered".to_string());
            }

            let (entry, proj_warn) = runtime.open_decision_command_for_caller(
                OpenDecisionInput {
                    id: str_arg(args, &["id"]),
                    scope: runtime.default_scope(),
                    title,
                    body: formatted,
                    authority: Authority::HumanStated,
                    source_quote: Some(candidate_quote),
                    tags,
                    anchors: parsed_anchors,
                    links: dec_links,
                },
                caller == CallerOrigin::Agent,
            )?;
            let mut out = json!({ "decision": entry });
            if let Some(w) = proj_warn
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("projection_warning".to_string(), Value::String(w));
            }
            Ok(out)
        }
        _ => {
            let title = str_arg(args, &["title", "question"])
                .ok_or_else(|| CliError::Usage("missing decision 'title'".into()))?;
            let raw_body = str_arg(args, &["body", "context"]).unwrap_or_default();
            let recommended = str_arg(args, &["recommended", "recommendation"]);
            let options = str_array_arg(args, &["options", "option"]);
            let mut formatted_body =
                format_decision_body(&raw_body, recommended.as_deref(), &options);
            let mut tags = str_array_arg(args, &["tags", "tag"]);
            strip_reserved_override_global_tag(&mut tags);
            let pre_answer = str_arg(args, &["pre_answer", "preAnswer"]);
            let explicit_quote = str_arg(args, &["source_quote", "sourceQuote"]);
            let target_id = str_arg(args, &["id"]);
            let parsed_anchors =
                runtime.parse_anchors_with_head(&str_array_arg(args, &["anchors", "anchor"]))?;

            let mut verified_preanswer_quote: Option<String> = None;
            if let Some(ref pa) = pre_answer {
                if let Some(ref eid) = target_id
                    && let Some(existing) = runtime.store.get_entry(eid)?
                    && existing.status == fc_core::EntryStatus::Active
                {
                    return Err(CliError::Usage(format!(
                        "[fc_monotonic_policy] Cannot overwrite existing active entry '{eid}' via decision open(pre_answer=...); use action='preanswer' to append a verified human pre-answer."
                    )));
                }
                let candidate_quote = explicit_quote.as_deref().unwrap_or(pa.as_str());
                if caller == CallerOrigin::Agent {
                    let active_session_id = resolve_authenticated_session_id(runtime, ctx, None);
                    // Verify ONLY `candidate_quote` with zero fallback to `pa`.
                    let verified_human = active_session_id.as_deref().is_some_and(|sid| {
                        runtime
                            .store
                            .verify_authenticated_preanswer_quote_for_session(
                                candidate_quote,
                                pa,
                                Some(sid),
                                &title,
                                &parsed_anchors,
                            )
                            .unwrap_or(false)
                    });
                    if !verified_human {
                        return Err(CliError::Usage(
                            "[fc_provenance] Refused recording human pre-answer without verified quote from an authenticated user prompt in the active session."
                                .into(),
                        ));
                    }
                }
                verified_preanswer_quote = Some(candidate_quote.to_string());
                if !formatted_body.is_empty() {
                    formatted_body.push_str("\n\n");
                }
                formatted_body.push_str(&format!(
                    "Horizon Pre-Answer (auto-consume only while linked uses premises hold): {pa}"
                ));
                if !tags.iter().any(|t| t == "horizon:preanswered") {
                    tags.push("horizon:preanswered".to_string());
                }
            }
            let mut dec_links = Vec::new();
            for req in str_array_arg(args, &["requires", "blocked_by", "blockedBy"]) {
                dec_links.push(runtime.resolve_task_link(LinkRelation::Requires, &req)?);
            }
            for u in str_array_arg(args, &["uses"]) {
                dec_links.push(runtime.resolve_task_link(LinkRelation::Uses, &u)?);
            }

            let (auth, quote) = if pre_answer.is_some() {
                (Authority::HumanStated, verified_preanswer_quote)
            } else {
                (Authority::AgentObserved, explicit_quote)
            };

            let (entry, proj_warn) = runtime.open_decision_command_for_caller(
                OpenDecisionInput {
                    id: target_id,
                    scope: runtime.default_scope(),
                    title,
                    body: formatted_body,
                    authority: auth,
                    source_quote: quote,
                    tags,
                    anchors: parsed_anchors,
                    links: dec_links,
                },
                caller == CallerOrigin::Agent,
            )?;
            let mut out = json!({ "decision": entry });
            if let Some(w) = proj_warn
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("projection_warning".to_string(), Value::String(w));
            }
            Ok(out)
        }
    }
}

pub fn format_decision_body(
    raw_body: &str,
    recommended: Option<&str>,
    options: &[String],
) -> String {
    let mut parts = Vec::new();
    let trimmed = raw_body.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed.to_string());
    }
    if let Some(rec) = recommended.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("Recommended: {rec}"));
    }
    if !options.is_empty() {
        let mut opt_block = String::from("Options:\n");
        for o in options {
            opt_block.push_str(&format!("- {o}\n"));
        }
        parts.push(opt_block.trim_end().to_string());
    }
    parts.join("\n\n")
}
