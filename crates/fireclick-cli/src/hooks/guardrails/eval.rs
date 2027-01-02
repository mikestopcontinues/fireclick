use super::super::{
    Entry, Path, RuleEffect, Value, extract_effective_tool_names, fs, glob_matches,
    normalize_rel_path,
};
use super::shell_parse::{expand_tilde_path, resolve_path_kernel_like};

pub(in crate::hooks) fn format_guardrail_deny_reason(rule: &Entry, surface_desc: &str) -> String {
    let scope_note = if rule.scope.kind == fc_core::ScopeKind::User {
        " [global user guardrail]"
    } else {
        ""
    };
    if rule.rule_effect == RuleEffect::Gate {
        let criteria = rule
            .release_when
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_default(|c| format!(" Release criteria: {c}."));
        format!(
            "[fc_guardrail] Gate `{}` ({}){scope_note} blocked {surface_desc}: {}{criteria} (Once the user confirms the release criteria in a live prompt, lift via `fc_batch({{ withdraw_id: \"{}\" }})` or open a `Needs you` decision via `fc_batch({{ decision: {{ action: \"open\", ... }} }})`.)",
            rule.id, rule.title, rule.body, rule.id
        )
    } else {
        format!(
            "[fc_guardrail] Blocked {surface_desc} by rule `{}` ({}){scope_note}: {} (To resolve: align with this invariant, or if superseded by the live user call `fc_batch({{ supersede: ... }})` / open a `Needs you` decision via `fc_batch({{ decision: {{ action: \"open\", ... }} }})`; never search outside the workspace.)",
            rule.id, rule.title, rule.body
        )
    }
}

pub(in crate::hooks) fn format_guardrail_warn_advisory(rule: &Entry, surface_desc: &str) -> String {
    let scope_note = if rule.scope.kind == fc_core::ScopeKind::User {
        " [global user guardrail]"
    } else {
        ""
    };
    format!(
        "[fc_advisory] Guardrail `{}` ({}){scope_note} warning on {surface_desc}: {}",
        rule.id, rule.title, rule.body
    )
}

pub(in crate::hooks) struct DeterministicGuardrailCtx<'a> {
    pub(in crate::hooks) tool_name: &'a str,
    pub(in crate::hooks) tool_args: &'a Value,
    pub(in crate::hooks) shell_cmd: Option<&'a str>,
    pub(in crate::hooks) workspace_root: &'a Path,
    pub(in crate::hooks) effective_shell_cwd: &'a Path,
    pub(in crate::hooks) enforce_blocks: bool,
}

pub(in crate::hooks) fn evaluate_deterministic_tool_and_shell_guardrails(
    rules: &[Entry],
    ctx: &DeterministicGuardrailCtx<'_>,
    advisories: &mut Vec<String>,
) -> Option<String> {
    // (a) `tool:<glob>` matchers (unwrapping Antigravity `call_mcp_tool` inner server/tool names
    //     without allocating on the common direct-tool path).
    let has_tool_rules = rules.iter().any(|r| {
        r.links.iter().any(|l| {
            l.relation == fc_core::LinkRelation::AppliesTo
                && l.target_kind == fc_core::TargetKind::Tool
        })
    });
    if has_tool_rules {
        let candidate_tools = extract_effective_tool_names(ctx.tool_name, ctx.tool_args);
        for rule in rules {
            for cand_tool in &candidate_tools {
                if let Some(matched) = fc_core::match_tool_name_against_rule(cand_tool, rule) {
                    if rule.rule_effect.is_enforcing() && ctx.enforce_blocks {
                        return Some(format_guardrail_deny_reason(rule, &matched));
                    }
                    if rule.rule_effect == RuleEffect::Warn {
                        advisories.push(format_guardrail_warn_advisory(rule, &matched));
                    }
                    break;
                }
            }
        }
    }

    if let Some(cmd) = ctx.shell_cmd {
        // (b) `freeze_paths` shell mutation protection (with symlink/case-aware host path resolution).
        let canon_ws = fc_core::resolve_physical_workspace_root_fast(ctx.workspace_root, &[]);
        let resolver = |base: &Path, raw: &str| -> Option<String> {
            let expanded = expand_tilde_path(raw);
            let resolved = resolve_path_kernel_like(base, &expanded);
            resolved
                .strip_prefix(&canon_ws)
                .ok()
                .map(|r| normalize_rel_path(&r.to_string_lossy()))
        };
        for rule in rules.iter().filter(|r| r.freeze_paths) {
            let patterns = fc_core::entry_file_patterns(rule);
            if !patterns.is_empty()
                && let Some(hit_path) = fc_core::shell_command_mutates_guarded_paths_with_resolver(
                    cmd,
                    ctx.workspace_root,
                    ctx.effective_shell_cwd,
                    &patterns,
                    Some(&resolver),
                )
            {
                let surface = format!("shell mutation targeting frozen path `{hit_path}`");
                if rule.rule_effect.is_enforcing() && ctx.enforce_blocks {
                    return Some(format_guardrail_deny_reason(rule, &surface));
                }
                if rule.rule_effect == RuleEffect::Warn {
                    advisories.push(format_guardrail_warn_advisory(rule, &surface));
                }
            }
        }

        // (c) Deterministic `cmd:` + `action:` matchers.
        for rule in rules {
            if let Some(matched) = fc_core::match_shell_command_against_rule(cmd, rule) {
                let surface = format!("shell command ({matched})");
                if rule.rule_effect.is_enforcing() && ctx.enforce_blocks {
                    return Some(format_guardrail_deny_reason(rule, &surface));
                }
                if rule.rule_effect == RuleEffect::Warn {
                    advisories.push(format_guardrail_warn_advisory(rule, &surface));
                }
            }
        }
    }
    None
}

pub(in crate::hooks) fn evaluate_frozen_file_edit_guardrails(
    rules: &[Entry],
    rel_path: &str,
    enforce_blocks: bool,
    advisories: &mut Vec<String>,
) -> Option<String> {
    for rule in rules
        .iter()
        .filter(|e| e.freeze_paths && rule_matches_path(e, rel_path))
    {
        let surface = format!("edit to `{rel_path}`");
        if rule.rule_effect.is_enforcing() && enforce_blocks {
            return Some(format_guardrail_deny_reason(rule, &surface));
        }
        if rule.rule_effect == RuleEffect::Warn {
            advisories.push(format_guardrail_warn_advisory(rule, &surface));
        }
    }
    None
}

pub(in crate::hooks) fn rule_matches_path(entry: &Entry, rel_path: &str) -> bool {
    let patterns = entry_path_patterns(entry);
    patterns
        .iter()
        .any(|pat| pat == rel_path || glob_matches(pat, rel_path))
}

pub(in crate::hooks) fn entry_path_patterns(entry: &Entry) -> Vec<String> {
    fc_core::entry_file_patterns(entry)
}

pub(in crate::hooks) fn extract_proposed_edit_content(
    workspace_root: &Path,
    rel_path: &str,
    tool_args: &Value,
) -> String {
    if let Some(s) = tool_args.as_str() {
        return s.to_string();
    }
    let Some(map) = tool_args.as_object() else {
        return String::new();
    };

    for full_key in ["content", "Content", "CodeContent", "file_text"] {
        if let Some(c) = map.get(full_key).and_then(Value::as_str) {
            return c.to_string();
        }
    }
    for patch_key in ["patch", "diff", "cmd"] {
        if let Some(p) = map.get(patch_key).and_then(Value::as_str)
            && !p.trim().is_empty()
        {
            return p.to_string();
        }
    }

    let old_str = ["old_string", "old_str", "Target", "oldText"]
        .into_iter()
        .find_map(|k| map.get(k).and_then(Value::as_str));
    let new_str = ["new_string", "new_str", "Replacement", "newText"]
        .into_iter()
        .find_map(|k| map.get(k).and_then(Value::as_str));

    if let Some(new_s) = new_str {
        if let Some(old_s) = old_str {
            let disk_path = workspace_root.join(rel_path);
            if let Ok(existing) = fs::read_to_string(disk_path)
                && !old_s.is_empty()
                && existing.contains(old_s)
                && existing.len() <= 8_000
            {
                return existing.replacen(old_s, new_s, 1);
            }
            let mut hunk = String::from("@@ -1 +1 @@\n");
            for l in old_s.lines() {
                hunk.push('-');
                hunk.push_str(l);
                hunk.push('\n');
            }
            for l in new_s.lines() {
                hunk.push('+');
                hunk.push_str(l);
                hunk.push('\n');
            }
            return hunk;
        }
        return new_s.to_string();
    }

    for arr_key in ["edits", "Edits", "ReplacementChunks"] {
        if let Some(arr) = map.get(arr_key).and_then(Value::as_array) {
            let mut hunk = String::from("@@ -1 +1 @@\n");
            for item in arr {
                if let Some(obj) = item.as_object() {
                    if let Some(o) = obj
                        .get("old_string")
                        .or_else(|| obj.get("Target"))
                        .or_else(|| obj.get("TargetContent"))
                        .and_then(Value::as_str)
                    {
                        for l in o.lines() {
                            hunk.push('-');
                            hunk.push_str(l);
                            hunk.push('\n');
                        }
                    }
                    if let Some(n) = obj
                        .get("new_string")
                        .or_else(|| obj.get("Replacement"))
                        .or_else(|| obj.get("ReplacementContent"))
                        .and_then(Value::as_str)
                    {
                        for l in n.lines() {
                            hunk.push('+');
                            hunk.push_str(l);
                            hunk.push('\n');
                        }
                    }
                }
            }
            return hunk;
        }
    }

    tool_args.to_string()
}
