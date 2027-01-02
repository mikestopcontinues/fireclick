use super::{
    AppRuntime, BTreeMap, HookEventKind, HookTarget, MultiRootMatch, Path, PathBuf,
    SessionHookState, Value, collapse_worktree_container_roots, collect_raw_paths, env,
    extract_cmd_string_from_args, extract_tool_workdir, fs, has_foreign_flag,
    has_non_self_sibling_foreign_taint, has_touched_flag, is_plugin_install_dir_path, json,
    mark_foreign_flag, resolve_git_repo_root_for_path, resolve_path_kernel_like, session_state_tag,
    shell_command_has_unanchored_operands,
};

pub(super) fn canonicalize_or_existing_ancestor_hook(path: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(path) {
        return c;
    }
    let mut suffix = Vec::new();
    let mut cursor = Some(path);
    while let Some(p) = cursor {
        if let Ok(c) = fs::canonicalize(p) {
            let mut out = c;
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
    path.to_path_buf()
}

pub(super) fn is_inside_git_repo(dir: &Path) -> bool {
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    canon.ancestors().any(|anc| anc.join(".git").exists())
}

#[derive(Debug, Clone, Default)]
pub(super) struct MultiWorkspaceContext {
    pub(super) roots: Vec<PathBuf>,
    pub(super) has_unresolved_roots: bool,
    /// Roots explicitly declared by the harness payload (`workspacePaths` / `cwd` / `workspaceRoot`),
    /// kept distinct from CLI `--cwd` so mismatched Stop declarations can never bypass disclosure
    /// checks even after prior remote activity (R6-C1).
    pub(super) payload_roots: Vec<PathBuf>,
    pub(super) payload_has_unresolved_roots: bool,
}

impl MultiWorkspaceContext {
    pub(super) fn is_multi(&self) -> bool {
        self.roots.len() > 1 || self.has_unresolved_roots
    }
}

/// Zero-subprocess physical workspace root resolver shared by routing, multi-workspace
/// normalization, and disclosure checks (R8-M4 + R9-C4 + R9-M2).
pub(super) fn resolve_physical_workspace_root(dir: &Path, expanded_mounts: &[PathBuf]) -> PathBuf {
    fc_core::resolve_physical_workspace_root_fast(dir, expanded_mounts)
}

/// Collects all declared workspace roots across `explicit_cwd`, `workspacePaths`, `cwd`, and
/// `workspaceRoot`. Preserves raw whitespace-padded paths, separates payload-declared roots from
/// CLI `--cwd`, tracks unresolved/unmounted roots (R6-C1), and normalizes same-worktree
/// subdirectories (e.g. `/ws/A/src` -> `/ws/A`, R8-M4) with ZERO extra Git subprocesses (R9-M2)!
pub(super) fn collect_session_workspace_roots(
    explicit_cwd: Option<&Path>,
    payload: &Value,
) -> MultiWorkspaceContext {
    let mut out = Vec::new();
    let mut payload_out = Vec::new();
    let mut has_unresolved_roots = false;
    let mut payload_has_unresolved_roots = false;

    if let Some(ec) = explicit_cwd
        && !is_plugin_install_dir_path(ec)
    {
        if ec.is_dir() {
            let canon = fs::canonicalize(ec).unwrap_or_else(|_| ec.to_path_buf());
            if !out.contains(&canon) {
                out.push(canon);
            }
        } else {
            has_unresolved_roots = true;
        }
    }

    let mut push_payload_raw = |raw: &str| {
        if raw.is_empty() || raw.chars().all(char::is_whitespace) {
            return;
        }
        let raw_pb = PathBuf::from(raw);
        let pb = if raw_pb.is_dir() {
            raw_pb
        } else {
            PathBuf::from(raw.trim())
        };
        if is_plugin_install_dir_path(&pb) {
            return;
        }
        if pb.is_dir() {
            let canon = fs::canonicalize(&pb).unwrap_or(pb);
            if !out.contains(&canon) {
                out.push(canon.clone());
            }
            if !payload_out.contains(&canon) {
                payload_out.push(canon);
            }
        } else {
            has_unresolved_roots = true;
            payload_has_unresolved_roots = true;
        }
    };

    if let Some(arr) = payload.get("workspacePaths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_payload_raw(s);
            }
        }
    }
    for key in ["cwd", "workspaceRoot"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            push_payload_raw(s);
        }
    }

    // R8-M4 + R9-M2: When >=2 distinct canonical directories appear, normalize them via the
    // zero-subprocess pure-filesystem resolver (`resolve_physical_workspace_root_fast`) reading
    // `[mounts]` at most ONCE so same-worktree subdirectories collapse with 0 extra `git` forks!
    if out.len() > 1 {
        let expanded_mounts = fc_core::FireclickHome::resolve()
            .map_or_default(|h| fc_core::load_expanded_mount_roots(&h, &|k| env::var(k).ok()));
        let mut norm_out = Vec::with_capacity(out.len());
        let mut mapped_cache: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
        for p in out {
            let phys = resolve_physical_workspace_root(&p, &expanded_mounts);
            mapped_cache.insert(p, phys.clone());
            if !norm_out.contains(&phys) {
                norm_out.push(phys);
            }
        }
        out = norm_out;
        let mut norm_payload = Vec::with_capacity(payload_out.len());
        for p in payload_out {
            let phys = mapped_cache
                .get(&p)
                .cloned()
                .unwrap_or_else(|| resolve_physical_workspace_root(&p, &expanded_mounts));
            if !norm_payload.contains(&phys) {
                norm_payload.push(phys);
            }
        }
        payload_out = norm_payload;
    }

    MultiWorkspaceContext {
        roots: collapse_worktree_container_roots(out),
        has_unresolved_roots,
        payload_roots: collapse_worktree_container_roots(payload_out),
        payload_has_unresolved_roots,
    }
}

pub(super) fn mark_foreign_workspace_touched_on_roots(roots: &[PathBuf], session_id: &str) {
    let Ok(home) = fc_core::FireclickHome::resolve() else {
        return;
    };
    for root in roots {
        let Ok(cfg) = fc_core::ResolvedConfig::load_for_home(root, &home, &|k| env::var(k).ok())
        else {
            continue;
        };
        if cfg.workspace.is_global_user() {
            continue;
        }
        mark_foreign_flag(
            &cfg.workspace.store_dir,
            &cfg.workspace.workspace_root,
            session_id,
        );
        let (mut st, _lock) = SessionHookState::load_locked(
            &cfg.workspace.store_dir,
            &cfg.workspace.workspace_root,
            session_id,
        );
        if !st.foreign_workspace_touched {
            st.foreign_workspace_touched = true;
            st.save(
                &cfg.workspace.store_dir,
                &cfg.workspace.workspace_root,
                session_id,
            );
        }
    }
}

/// Matches a resolved path to the deepest attached workspace root in `roots` that ACTUALLY owns
/// the path under [`fc_core::is_path_owned_by_workspace`] (R9-C4: a file inside an unattached
/// nested child workspace beneath a parent root will NOT falsely attribute to the parent!).
pub(super) fn match_resolved_path_to_workspace_roots(
    norm: &Path,
    roots: &[PathBuf],
    expanded_mounts: &[PathBuf],
) -> Option<PathBuf> {
    let mut best: Option<(usize, PathBuf)> = None;
    for root in roots {
        let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if (norm == canon_root || norm.starts_with(&canon_root))
            && fc_core::is_path_owned_by_workspace(norm, &canon_root, expanded_mounts)
        {
            let depth = canon_root.components().count();
            if best.as_ref().is_none_or(|(d, _)| depth > *d) {
                best = Some((depth, root.clone()));
            }
        }
    }
    best.map(|(_, r)| r)
}

pub(super) fn match_path_to_workspace_roots(
    raw: &str,
    roots: &[PathBuf],
    expanded_mounts: &[PathBuf],
) -> Option<PathBuf> {
    let pb = PathBuf::from(raw);
    if !pb.is_absolute() {
        return None;
    }
    let norm = resolve_path_kernel_like(Path::new("/"), &pb);
    match_resolved_path_to_workspace_roots(&norm, roots, expanded_mounts)
}

pub(super) fn infer_workspace_from_tool_payload(
    payload: &Value,
    roots: &[PathBuf],
) -> MultiRootMatch {
    let tool_args = extract_tool_args(payload);
    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let expanded_mounts = fc_core::FireclickHome::resolve()
        .map_or_default(|h| fc_core::load_expanded_mount_roots(&h, &|k| env::var(k).ok()));

    // R8-C1 + R8-C3 + R11-C3: Use the single explicit execution-directory extractor (`payload.cwd`,
    // never workspace attachment metadata) BEFORE multi-root routing!
    let payload_exec_cwd = extract_explicit_exec_cwd(payload);
    let tool_workdir = extract_tool_workdir(tool_args);
    let effective_exec_cwd: Option<PathBuf> =
        match (tool_workdir.as_deref(), payload_exec_cwd.as_deref()) {
            (Some(twd), Some(pcwd)) => Some(resolve_path_kernel_like(pcwd, twd)),
            (Some(twd), None) if twd.is_absolute() => {
                Some(resolve_path_kernel_like(Path::new("/"), twd))
            }
            (None, Some(pcwd)) if pcwd.is_absolute() => {
                Some(resolve_path_kernel_like(Path::new("/"), pcwd))
            }
            _ => None,
        };

    // R9-C1: Reject mixed attributable + unattributable operands! If `tool_workdir` or `payload.cwd`
    // is declared, it must resolve cleanly into an attached root; if ANY structured path operand
    // cannot be attributed (e.g. relative path without execution base, or path outside all roots /
    // inside a nested unattached workspace), IMMEDIATELY return `MultiRootMatch::Ambiguous`!
    let mut matched: Option<PathBuf> = None;
    let mut merge_match = |root: PathBuf| -> bool {
        match &matched {
            None => {
                matched = Some(root);
                true
            }
            Some(prev) if prev == &root => true,
            Some(_) => false,
        }
    };

    if tool_workdir.is_some() {
        let Some(ref base) = effective_exec_cwd else {
            return MultiRootMatch::Ambiguous;
        };
        let Some(root) = match_resolved_path_to_workspace_roots(base, roots, &expanded_mounts)
        else {
            return MultiRootMatch::Ambiguous;
        };
        if !merge_match(root) {
            return MultiRootMatch::Ambiguous;
        }
    }

    for raw in &raw_paths {
        let p = Path::new(raw);
        let root_opt = if p.is_absolute() {
            match_path_to_workspace_roots(raw, roots, &expanded_mounts)
        } else if let Some(ref base) = effective_exec_cwd {
            let resolved = resolve_path_kernel_like(base, p);
            match_resolved_path_to_workspace_roots(&resolved, roots, &expanded_mounts)
        } else {
            None
        };
        let Some(root) = root_opt else {
            // R9-C1: Never silently ignore an unattributable operand just because another operand
            // matched an attached workspace!
            return MultiRootMatch::Ambiguous;
        };
        if !merge_match(root) {
            return MultiRootMatch::Ambiguous;
        }
    }

    // Also inspect shell command strings (`CommandLine` / `command` / `cmd`).
    let cmd_opt = extract_cmd_string_from_args(tool_args);
    if let Some(ref cmd_str) = cmd_opt {
        if let Some(ref base) = effective_exec_cwd {
            let Some(base_root) =
                match_resolved_path_to_workspace_roots(base, roots, &expanded_mounts)
            else {
                return MultiRootMatch::Ambiguous;
            };
            if !merge_match(base_root) {
                return MultiRootMatch::Ambiguous;
            }
            // Check whether `cmd_str` mentions any OTHER attached root.
            for root in roots {
                if matched.as_ref() == Some(root) {
                    continue;
                }
                let root_s = root.to_string_lossy();
                if !root_s.is_empty() && cmd_str.contains(root_s.as_ref()) {
                    return MultiRootMatch::Ambiguous;
                }
            }
        } else {
            // Without a declared execution directory in a multi-workspace session, a shell command
            // is ONLY uniquely attributable if it hits exactly ONE attached root AND has zero
            // relative/dynamic/directory-changing operands that depend on an unknown cwd!
            let mut cmd_hits = Vec::new();
            for root in roots {
                let root_s = root.to_string_lossy();
                if !root_s.is_empty() && cmd_str.contains(root_s.as_ref()) {
                    cmd_hits.push(root.clone());
                }
            }
            if cmd_hits.len() != 1
                || shell_command_has_unanchored_operands(cmd_str, &cmd_hits[0], &expanded_mounts)
            {
                return MultiRootMatch::Ambiguous;
            }
            if !merge_match(cmd_hits.remove(0)) {
                return MultiRootMatch::Ambiguous;
            }
        }
    }

    if let Some(root) = matched {
        return MultiRootMatch::Unique(root);
    }

    // If an explicit execution directory (`payload.cwd`) matches a unique attached root,
    // attribute the tool event to that root instead of dropping it silently (R8-C1).
    if let Some(ref base) = effective_exec_cwd {
        return match match_resolved_path_to_workspace_roots(base, roots, &expanded_mounts) {
            Some(root) => MultiRootMatch::Unique(root),
            None => MultiRootMatch::Ambiguous,
        };
    }

    if !raw_paths.is_empty() || cmd_opt.is_some() || tool_workdir.is_some() {
        return MultiRootMatch::Ambiguous;
    }

    MultiRootMatch::None
}

pub(super) fn expand_tilde_or_home_path(raw: &str, parent_cwd: &Path) -> Option<PathBuf> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '\'' | '"' | ',' | ';' | ')' | '(' | ']'));
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = env::var_os("HOME").map_or_else(|| parent_cwd.to_path_buf(), PathBuf::from);
        return Some(home.join(rest));
    }
    if let Some(rest) = trimmed.strip_prefix("$HOME/") {
        let home = env::var_os("HOME").map_or_else(|| parent_cwd.to_path_buf(), PathBuf::from);
        return Some(home.join(rest));
    }
    let pb = PathBuf::from(trimmed);
    if pb.is_absolute() {
        Some(pb)
    } else if trimmed.contains('/') {
        Some(parent_cwd.join(pb))
    } else {
        None
    }
}

pub(super) fn infer_git_repo_from_text_tokens(parent_cwd: &Path, text: &str) -> Option<PathBuf> {
    let mut matched_repo: Option<PathBuf> = None;
    for tok in text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '"' | '\'' | '{' | '}' | '[' | ']'))
    {
        let mut cleaned = tok.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '\'' | '"' | ',' | ';' | ':' | '.' | ')' | '(' | '[' | ']'
            )
        });
        if let Some(rest) = cleaned.strip_prefix("file:") {
            cleaned = rest;
        } else if let Some(rest) = cleaned.strip_prefix("symbol:") {
            cleaned = rest;
        }
        if let Some((before_hash, _)) = cleaned.split_once('#') {
            cleaned = before_hash;
        }
        if !(cleaned.starts_with("~/")
            || cleaned.starts_with("$HOME/")
            || cleaned.starts_with('/')
            || cleaned.starts_with("Code/")
            || cleaned.starts_with("./Code/"))
        {
            continue;
        }
        let Some(pb) = expand_tilde_or_home_path(cleaned, parent_cwd) else {
            continue;
        };
        let norm = canonicalize_or_existing_ancestor_hook(&pb);
        let Some(repo) = resolve_git_repo_root_for_path(&norm) else {
            continue;
        };
        if is_plugin_install_dir_path(&repo) {
            continue;
        }
        match &matched_repo {
            None => matched_repo = Some(repo),
            Some(prev) if prev == &repo => {}
            Some(_) => return None,
        }
    }
    matched_repo
}

/// Infers a unique canonical Git repository root from MCP tool arguments (such as `anchors`,
/// `entries[].anchors`, `path`, `claim_paths`, or relative `Code/<repo>/...` references) when
/// `fireclick mcp` was launched in an ambient non-Git directory like `$HOME`.
pub(crate) fn infer_git_repo_from_mcp_args(ambient_cwd: &Path, args: &Value) -> Option<PathBuf> {
    fn collect_strings(val: &Value, out: &mut Vec<String>) {
        match val {
            Value::String(s) => {
                if s.contains('/') || s.starts_with("file:") || s.starts_with("symbol:") {
                    out.push(s.clone());
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    collect_strings(item, out);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    if matches!(
                        k.to_ascii_lowercase().as_str(),
                        "path"
                            | "file"
                            | "file_path"
                            | "anchors"
                            | "anchor"
                            | "claim_paths"
                            | "entries"
                            | "supersedes"
                            | "tasks"
                            | "decisions"
                    ) {
                        collect_strings(v, out);
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    let mut raw_strings = Vec::new();
    collect_strings(args, &mut raw_strings);
    let mut matched: Option<PathBuf> = None;
    for raw in raw_strings {
        let mut cleaned = raw.trim();
        if let Some(rest) = cleaned.strip_prefix("file:") {
            cleaned = rest;
        } else if let Some(rest) = cleaned.strip_prefix("symbol:") {
            cleaned = rest;
        }
        if let Some((before_hash, _)) = cleaned.split_once('#') {
            cleaned = before_hash;
        }
        let Some(pb) = expand_tilde_or_home_path(cleaned, ambient_cwd) else {
            continue;
        };
        let norm = canonicalize_or_existing_ancestor_hook(&pb);
        let Some(repo) = resolve_git_repo_root_for_path(&norm) else {
            continue;
        };
        if is_plugin_install_dir_path(&repo) {
            continue;
        }
        match &matched {
            None => matched = Some(repo),
            Some(prev) if prev == &repo => {}
            Some(_) => return None,
        }
    }
    matched
}

/// Resolves an active ambient-`$HOME` session redirect for `fireclick mcp` when no explicit `cwd`
/// or path argument identifies the target repository.
pub(crate) fn lookup_ambient_session_repo_redirect_for_mcp() -> Option<PathBuf> {
    if let Some(sid) = crate::runtime::resolve_ambient_session_id(None)
        && let Some(repo) = lookup_ambient_session_repo_redirect(Path::new("."), &sid)
    {
        return Some(repo);
    }
    let home = fc_core::FireclickHome::resolve().ok()?;
    let dir = home.as_path().join("session-redirects");
    let entries = fs::read_dir(dir).ok()?;
    let now = std::time::SystemTime::now();
    let mut matched: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now
            .duration_since(modified)
            .is_ok_and(|age| age.as_secs() > 900)
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "AMBIGUOUS" {
            continue;
        }
        let pb = PathBuf::from(trimmed);
        if !(pb.is_dir() && is_inside_git_repo(&pb) && !is_plugin_install_dir_path(&pb)) {
            continue;
        }
        let canon = fs::canonicalize(&pb).unwrap_or(pb);
        match &matched {
            None => matched = Some(canon),
            Some(prev) if prev == &canon => {}
            Some(_) => return None,
        }
    }
    matched
}

pub(super) fn infer_git_repo_from_prompt_text(
    parent_cwd: &Path,
    payload: &Value,
) -> Option<PathBuf> {
    let prompt = payload
        .get("prompt")
        .or_else(|| payload.get("user_prompt"))
        .and_then(Value::as_str)?;
    infer_git_repo_from_text_tokens(parent_cwd, prompt)
}

pub(super) fn record_session_peer_heartbeat(
    runtime: &AppRuntime,
    target: HookTarget,
    session_id: &str,
    touched_paths: &[String],
) {
    let branch = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&runtime.config.workspace.workspace_root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_default(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let active_task_id = runtime.store.list_all_tasks().ok().and_then(|tasks| {
        tasks
            .into_iter()
            .find(|t| t.status == fc_core::TaskStatus::InProgress)
            .map(|t| t.id)
    });
    let harness = match target {
        HookTarget::ClaudeCode => "claude",
        HookTarget::Codex => "codex",
        HookTarget::Grok => "grok",
        HookTarget::Antigravity => "antigravity",
        HookTarget::Pi => "pi",
    };
    let wt = runtime
        .config
        .workspace
        .workspace_root
        .display()
        .to_string();
    let _ = runtime.store.upsert_active_session_heartbeat(
        session_id,
        harness,
        &wt,
        &branch,
        active_task_id.as_deref(),
        touched_paths,
    );
}

pub(super) fn is_read_only_tools_allowlist(tool_args: &Value) -> bool {
    let Some(arr) = tool_args.get("tools").and_then(Value::as_array) else {
        return false;
    };
    let names: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        return false;
    }
    !names.iter().any(|name| {
        matches!(
            name.as_str(),
            "bash"
                | "shell"
                | "run_command"
                | "edit"
                | "write"
                | "write_file"
                | "edit_file"
                | "apply_patch"
                | "notebook_edit"
                | "codemode"
        ) || name.ends_with("__write")
            || name.ends_with("__edit")
            || name.ends_with("__bash")
            || name.ends_with("__exec")
    })
}

pub(super) fn split_alnum_tokens(raw: &str) -> Vec<&str> {
    raw.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .collect()
}

pub(super) fn has_any_token(tokens: &[&str], targets: &[&str]) -> bool {
    tokens.iter().any(|tok| targets.contains(tok))
}

pub(super) fn has_adjacent_tokens(tokens: &[&str], first: &str, second: &str) -> bool {
    tokens.windows(2).any(|w| w[0] == first && w[1] == second)
}

pub(super) fn classify_subagent_routing_role(
    tool_args: &Value,
) -> Option<crate::model_routing::RoutingRole> {
    const CRITIC_TOKENS: &[&str] = &[
        "critic",
        "critics",
        "validator",
        "validators",
        "auditor",
        "auditors",
        "reviewer",
        "reviewers",
        "review",
        "reviews",
        "audit",
        "audits",
        "security",
        "skeptic",
        "skeptics",
    ];
    const APEX_ROLE_TOKENS: &[&str] = &[
        "architect",
        "architects",
        "architecture",
        "planner",
        "planners",
        "director",
        "directors",
        "lead",
        "leads",
    ];
    const VERIFIER_TOKENS: &[&str] = &[
        "verifier",
        "verifiers",
        "verify",
        "verification",
        "tester",
        "testers",
        "test",
        "tests",
        "testing",
        "qa",
        "probe",
        "probes",
    ];
    const SCOUT_TOKENS: &[&str] = &[
        "research",
        "researcher",
        "researchers",
        "scout",
        "scouts",
        "explore",
        "explorer",
        "explorers",
        "search",
        "survey",
        "readonly",
    ];
    const EXECUTOR_TOKENS: &[&str] = &[
        "worker",
        "workers",
        "executor",
        "executors",
        "implement",
        "implementer",
        "implementers",
        "editor",
        "editors",
        "builder",
        "builders",
        "fixer",
        "fixers",
        "engineer",
        "engineers",
    ];

    let type_name_raw = tool_args
        .get("TypeName")
        .or_else(|| tool_args.get("subagent_type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(type_name_raw.as_str(), "browser" | "image-generator") {
        return None;
    }

    let role_raw = tool_args
        .get("Role")
        .or_else(|| tool_args.get("role"))
        .or_else(|| tool_args.get("name"))
        .or_else(|| tool_args.get("TypeName"))
        .or_else(|| tool_args.get("subagent_type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let prompt_raw = tool_args
        .get("Prompt")
        .or_else(|| tool_args.get("prompt"))
        .or_else(|| tool_args.get("description"))
        .or_else(|| tool_args.get("task"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();

    let role_tokens = split_alnum_tokens(&role_raw);
    let prompt_tokens = split_alnum_tokens(&prompt_raw);

    // Strong token-boundary role matches take precedence so incidental prompt words (e.g.
    // "preview-worker", "implement-critical-fix", "leaderboard") never misclassify the role.
    if has_any_token(&role_tokens, CRITIC_TOKENS) {
        return Some(crate::model_routing::RoutingRole::Critic);
    }
    if has_any_token(&role_tokens, APEX_ROLE_TOKENS) {
        return None;
    }
    if has_any_token(&role_tokens, VERIFIER_TOKENS) {
        return Some(crate::model_routing::RoutingRole::Verifier);
    }
    if has_any_token(&role_tokens, SCOUT_TOKENS)
        || has_adjacent_tokens(&role_tokens, "read", "only")
    {
        return Some(crate::model_routing::RoutingRole::Scout);
    }
    if has_any_token(&role_tokens, EXECUTOR_TOKENS) {
        return Some(crate::model_routing::RoutingRole::Executor);
    }

    // Fall back to prompt classification for generic roles (e.g. TypeName="self" or generic Task).
    if has_any_token(&prompt_tokens, CRITIC_TOKENS) {
        Some(crate::model_routing::RoutingRole::Critic)
    } else if is_read_only_tools_allowlist(tool_args) {
        Some(crate::model_routing::RoutingRole::Scout)
    } else if has_any_token(&prompt_tokens, VERIFIER_TOKENS) {
        Some(crate::model_routing::RoutingRole::Verifier)
    } else if has_any_token(&prompt_tokens, SCOUT_TOKENS)
        || has_adjacent_tokens(&prompt_tokens, "read", "only")
    {
        Some(crate::model_routing::RoutingRole::Scout)
    } else {
        Some(crate::model_routing::RoutingRole::Executor)
    }
}

pub(super) fn active_cli_for_hook_target(target: HookTarget) -> &'static str {
    match target {
        HookTarget::Antigravity => "agy",
        HookTarget::ClaudeCode => "claude",
        HookTarget::Codex => "codex",
        HookTarget::Grok => "grok",
        HookTarget::Pi => "pi",
    }
}

/// Wave 13: `<2 ms` deterministic `PreToolUse` subagent cost-routing advisory reading only the
/// cached 4-hour Pareto `model-bands.json` via the shared provenance-validated cache loader
/// (zero network, zero subprocess).
pub(super) fn advise_subagent_model_route(
    runtime: &AppRuntime,
    target: HookTarget,
    tool_name: &str,
    tool_args: &Value,
    payload: &Value,
) -> Option<String> {
    advise_subagent_model_route_with_live_clis(runtime, target, tool_name, tool_args, payload, None)
}

pub(super) fn advise_subagent_model_route_with_live_clis(
    runtime: &AppRuntime,
    target: HookTarget,
    tool_name: &str,
    tool_args: &Value,
    payload: &Value,
    live_clis_override: Option<&[crate::model_routing::DetectedCli]>,
) -> Option<String> {
    let low_tool = tool_name.to_ascii_lowercase();
    if !matches!(
        low_tool.as_str(),
        "invoke_subagent" | "subagent" | "agent" | "task" | "pi__subagents__tools__spawn"
    ) {
        return None;
    }

    let routing_role = classify_subagent_routing_role(tool_args)?;

    let requested_model_raw = tool_args.get("Model").or_else(|| tool_args.get("model"));
    let requested_model = match requested_model_raw {
        Some(Value::String(s)) => s.trim().to_ascii_lowercase(),
        Some(Value::Object(obj)) => obj
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase(),
        Some(Value::Null) | None => "inherit".to_string(),
        Some(_) => String::new(),
    };

    // Use token boundaries so e.g. `mini` never matches inside `gemini` and `sol` never matches
    // inside unrelated model names.
    let req_tokens = split_alnum_tokens(&requested_model);
    let is_already_affordable = has_any_token(
        &req_tokens,
        &[
            "flash",
            "flashlite",
            "haiku",
            "luna",
            "helium",
            "hydrogen",
            "sonnet",
            "sol",
            "mini",
        ],
    );
    if is_already_affordable {
        return None;
    }

    let is_heavy_or_inherit = req_tokens.is_empty()
        || req_tokens == ["inherit"]
        || has_any_token(
            &req_tokens,
            &["neon", "opus", "fable", "carbon", "astra", "mythos", "pro"],
        );
    if !is_heavy_or_inherit {
        return None;
    }

    let current_model = payload
        .get("model")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    // An explicit cross-family Band-0 critic (e.g. GPT-6.3 Astra from a Gemini parent) is already
    // well-routed; only advise when inheriting or staying in the same family.
    if matches!(routing_role, crate::model_routing::RoutingRole::Critic)
        && !requested_model.is_empty()
        && requested_model != "inherit"
        && let Some(ref cur) = current_model
    {
        let req_fam = crate::model_routing::infer_model_family(&requested_model);
        let cur_fam = crate::model_routing::infer_model_family(cur);
        if req_fam != "other" && cur_fam != "other" && !req_fam.eq_ignore_ascii_case(&cur_fam) {
            return None;
        }
    }

    // Zero-network, zero-subprocess lookup using the shared provenance-validated cache loader.
    // Lazily probe PATH only AFTER confirming this is an eligible subagent spawn inheriting Band-0.
    let owned_live_clis;
    let live_clis = if let Some(clis) = live_clis_override {
        clis
    } else {
        owned_live_clis =
            crate::model_routing::discover_local_clis(&runtime.config.model_routing, false);
        &owned_live_clis
    };
    let now_s = jiff::Timestamp::now().as_second();
    let (cached, cache_hit, stale_fallback) =
        crate::model_routing::load_cached_model_bands_with_live_clis(
            &runtime.config,
            &runtime.home,
            live_clis,
            now_s,
        );
    if !cached.variants.is_empty() {
        let provider_health = crate::model_routing::load_provider_health(&runtime.home);
        let active_cli = active_cli_for_hook_target(target);
        let initial_cli_filter =
            if matches!(routing_role, crate::model_routing::RoutingRole::Critic) {
                // Critics need cross-family models; only multi-family `pi` stays scoped to itself.
                if matches!(target, HookTarget::Pi) {
                    Some("pi".to_string())
                } else {
                    None
                }
            } else {
                Some(active_cli.to_string())
            };
        let build_req =
            |cli_filter: Option<String>, any_family: bool| crate::model_routing::RouteRequest {
                role: routing_role,
                explicit_role: true,
                task: None,
                current_model: current_model.clone(),
                cli_filter,
                provider_filter: None,
                need_alt: matches!(routing_role, crate::model_routing::RoutingRole::Critic),
                same_family: false,
                any_family,
                stuck_attempts: 0,
                prompt_signals: None,
            };
        let route_ctx = crate::model_routing::RouteContext {
            health: Some(&provider_health),
            active_harness: Some(target.harness_id()),
            cache_hit,
            stale_fallback,
            now_epoch_s: now_s,
            catalog_pool: false,
            require_tools: true,
        };
        let mut rec = crate::model_routing::recommend_route_with_context(
            &cached,
            &runtime.config.model_routing,
            &build_req(initial_cli_filter.clone(), false),
            route_ctx,
        );
        if rec.recommended.is_none() && initial_cli_filter.is_some() {
            // First try cap-gated cross-CLI open-frontier routing (respects `auto_cheap_cap_per_1m`).
            rec = crate::model_routing::recommend_route_with_context(
                &cached,
                &runtime.config.model_routing,
                &build_req(None, false),
                route_ctx,
            );
            // If the active harness CLI itself is in active cooldown AND paid failover is not
            // disabled (`auto_cheap_cap_per_1m > 0.0`), allow an advisory cross-CLI failover hint
            // to a healthy installed CLI (e.g. `claude` in cooldown -> healthy `codex`).
            let now_u64 = u64::try_from(now_s.max(0)).unwrap_or(0);
            if rec.recommended.is_none()
                && runtime.config.model_routing.auto_cheap_cap_per_1m > 0.0
                && provider_health
                    .active_cooldown(active_cli, now_u64)
                    .is_some()
            {
                rec = crate::model_routing::recommend_route_with_context(
                    &cached,
                    &runtime.config.model_routing,
                    &build_req(None, true),
                    route_ctx,
                );
            }
        }
        if let Some(best) = rec.recommended {
            let launch_detail = best.available_via.first().map_or_else(
                || format!("`{}`", best.canonical_key),
                |opt| {
                    if opt.model_arg.eq_ignore_ascii_case(&best.canonical_key) {
                        format!("`{}` (via `{}`)", best.canonical_key, opt.cli)
                    } else {
                        format!(
                            "`{}` (via `{}`: `{}`)",
                            best.canonical_key, opt.cli, opt.model_arg
                        )
                    }
                },
            );
            return Some(format!(
                "[fc_model_route] Subagent role `{}` is inheriting a Band-0 model (`{}`); Pareto cache recommends {launch_detail} (band: {}, effort: {}) to cut subagent token cost ~60% without losing quality.",
                routing_role.as_str(),
                requested_model,
                best.band.as_str(),
                best.effort
            ));
        }
    }

    let fallback_hint = match routing_role {
        crate::model_routing::RoutingRole::Critic => {
            "cross-family Band-0/1 critic via `fireclick models route --role critic` instead of same-family `inherit`"
        }
        crate::model_routing::RoutingRole::Scout => {
            "Band-2 scout (`flash`/`haiku`/`gpt-6-luna`) instead of Band-0 `inherit`"
        }
        crate::model_routing::RoutingRole::Verifier
        | crate::model_routing::RoutingRole::Executor => {
            "Band-1 workhorse (`Gemini Helium (High)`/`sonnet`/`gpt-6.1-sol`) instead of Band-0 `inherit`"
        }
        crate::model_routing::RoutingRole::Director
        | crate::model_routing::RoutingRole::Architect
        | crate::model_routing::RoutingRole::Researcher
        | crate::model_routing::RoutingRole::Writer
        | crate::model_routing::RoutingRole::Autonomous => {
            "Band-1 workhorse instead of Band-0 `inherit`"
        }
    };
    Some(format!(
        "[fc_model_route] Subagent role `{}` is inheriting `{}`; route bounded subagents to a {fallback_hint} (run `fireclick models route --role {}` to inspect live Pareto bands).",
        routing_role.as_str(),
        requested_model,
        routing_role.as_str()
    ))
}

pub(super) fn infer_git_repo_from_payload(
    parent_cwd: &Path,
    payload: &Value,
    allow_external_repo: bool,
    w11_ambient_enabled: bool,
) -> Option<PathBuf> {
    let parent_canon = fs::canonicalize(parent_cwd).unwrap_or_else(|_| parent_cwd.to_path_buf());
    let tool_args = extract_tool_args(payload);
    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let mut matched_repo: Option<PathBuf> = None;
    for raw in raw_paths {
        let pb = if w11_ambient_enabled {
            let Some(expanded) = expand_tilde_or_home_path(&raw, parent_cwd) else {
                continue;
            };
            expanded
        } else {
            let p = PathBuf::from(raw.trim());
            if !p.is_absolute() {
                continue;
            }
            p
        };
        let norm = canonicalize_or_existing_ancestor_hook(&pb);
        if !allow_external_repo && (!norm.starts_with(&parent_canon) || norm == parent_canon) {
            continue;
        }
        let Some(repo) = resolve_git_repo_root_for_path(&norm) else {
            continue;
        };
        if !allow_external_repo && (repo == parent_canon || !repo.starts_with(&parent_canon)) {
            continue;
        }
        if is_plugin_install_dir_path(&repo) {
            continue;
        }
        match &matched_repo {
            None => matched_repo = Some(repo),
            Some(prev) if prev == &repo => {}
            Some(_) => return None,
        }
    }
    if matched_repo.is_none()
        && w11_ambient_enabled
        && let Some(cmd_str) = tool_args
            .get("CommandLine")
            .or_else(|| tool_args.get("command"))
            .or_else(|| tool_args.get("cmd"))
            .and_then(Value::as_str)
    {
        return infer_git_repo_from_text_tokens(parent_cwd, cmd_str);
    }
    matched_repo
}

pub(super) fn ambient_redirect_file(session_id: &str) -> Option<PathBuf> {
    if session_id.trim().is_empty() {
        return None;
    }
    let home = fc_core::FireclickHome::resolve().ok()?;
    let tag = session_state_tag(session_id);
    Some(
        home.as_path()
            .join("session-redirects")
            .join(format!("{tag}.txt")),
    )
}

pub(super) fn record_ambient_session_repo_redirect(
    _ambient_cwd: &Path,
    session_id: &str,
    repo: &Path,
) {
    let Some(path) = ambient_redirect_file(session_id) else {
        return;
    };
    let repo_str = repo.to_string_lossy().to_string();
    let existing = fs::read_to_string(&path).ok();
    let existing_trim = existing.as_deref().map(str::trim);
    match existing_trim {
        None | Some("") => {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&path, repo_str);
        }
        Some(prev) if prev == repo_str || prev == "AMBIGUOUS" => {}
        Some(_) => {
            let _ = fs::write(&path, "AMBIGUOUS");
        }
    }
}

pub(super) fn lookup_ambient_session_repo_redirect(
    _ambient_cwd: &Path,
    session_id: &str,
) -> Option<PathBuf> {
    let path = ambient_redirect_file(session_id)?;
    let raw = fs::read_to_string(&path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "AMBIGUOUS" {
        return None;
    }
    let pb = PathBuf::from(trimmed);
    (pb.is_dir() && is_inside_git_repo(&pb) && !is_plugin_install_dir_path(&pb)).then_some(pb)
}

pub(super) fn inspect_multi_workspace_session_activity(
    roots: &[PathBuf],
    session_id: &str,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (edited, touched, _) =
        inspect_multi_workspace_session_activity_ext(roots, session_id, None);
    (edited, touched)
}

pub(super) fn inspect_multi_workspace_session_activity_ext(
    roots: &[PathBuf],
    session_id: &str,
    target_self: Option<&Path>,
) -> (Vec<PathBuf>, Vec<PathBuf>, bool) {
    let Ok(home) = fc_core::FireclickHome::resolve() else {
        return (Vec::new(), Vec::new(), false);
    };
    let canon_target = target_self.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let mut edited = Vec::new();
    let mut touched = Vec::new();
    let mut any_foreign = false;
    for root in roots {
        let (store_dir, ws_root) =
            fc_core::ResolvedConfig::load_for_home(root, &home, &|k| env::var(k).ok()).map_or_else(
                |_| {
                    let res = fc_core::WorkspaceResolution::resolve(root, &home);
                    (res.store_dir, res.workspace_root)
                },
                |cfg| (cfg.workspace.store_dir, cfg.workspace.workspace_root),
            );
        let canon_ws = fs::canonicalize(&ws_root).unwrap_or(ws_root);
        let Ok(state) = SessionHookState::try_load(&store_dir, &canon_ws, session_id) else {
            // Fail closed on unreadable/corrupt sibling hook-state snapshots for disclosure safety.
            any_foreign = true;
            continue;
        };
        let root_has_foreign = match canon_target.as_deref() {
            Some(self_ws) if canon_ws != self_ws => {
                state.foreign_workspace_touched
                    || has_non_self_sibling_foreign_taint(
                        &store_dir, &canon_ws, self_ws, session_id,
                    )
            }
            _ => {
                state.foreign_workspace_touched
                    || has_foreign_flag(&store_dir, &canon_ws, session_id)
            }
        };
        if root_has_foreign {
            any_foreign = true;
        }
        if !state.edited_files.is_empty() {
            edited.push(root.clone());
            touched.push(root.clone());
        } else if !state.surfaced_files.is_empty()
            || state.ever_touched_workspace
            || has_touched_flag(&store_dir, &canon_ws, session_id)
        {
            touched.push(root.clone());
        }
    }
    (edited, touched, any_foreign)
}

pub(super) fn pick_turn_workspace_root(
    payload: &Value,
    roots: &[PathBuf],
    session_id: &str,
) -> PathBuf {
    if let Some(prompt) = extract_prompt_text(payload) {
        let lower = prompt.to_ascii_lowercase();
        let mut prompt_hits = Vec::new();
        for root in roots {
            let full = root.to_string_lossy().to_ascii_lowercase();
            let base = root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let full_hit = !full.is_empty() && lower.contains(&full);
            let base_hit = base.len() >= 3 && contains_ascii_word(&lower, &base);
            if full_hit || base_hit {
                prompt_hits.push(root.clone());
            }
        }
        if prompt_hits.len() == 1 {
            return prompt_hits.remove(0);
        }
    }

    let (edited, touched) = inspect_multi_workspace_session_activity(roots, session_id);
    if edited.len() == 1 {
        return edited[0].clone();
    }
    if edited.is_empty() && touched.len() == 1 {
        return touched[0].clone();
    }
    roots[0].clone()
}

pub(super) fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let after_idx = abs + nlen;
        let after_ok = after_idx >= bytes.len() || !bytes[after_idx].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Extracts ONLY an explicitly declared execution directory (`payload.cwd`), keeping workspace
/// attachment metadata (`workspacePaths`, `workspaceRoot`) strictly separate so a singleton
/// `workspacePaths: ["/A"]` can NEVER override an explicit `--cwd /A/sub` invocation directory
/// (R11-C3).
pub(super) fn extract_explicit_exec_cwd(payload: &Value) -> Option<PathBuf> {
    let s = payload.get("cwd").and_then(Value::as_str)?;
    if s.is_empty() || s.chars().all(char::is_whitespace) {
        return None;
    }
    let raw_pb = PathBuf::from(s);
    if raw_pb.is_dir() {
        Some(raw_pb)
    } else {
        Some(PathBuf::from(s.trim()))
    }
}

pub(super) fn extract_hook_cwd(payload: &Value) -> Option<PathBuf> {
    let to_path = |s: &str| -> Option<PathBuf> {
        if s.is_empty() || s.chars().all(char::is_whitespace) {
            return None;
        }
        let raw_pb = PathBuf::from(s);
        if raw_pb.is_dir() {
            Some(raw_pb)
        } else {
            Some(PathBuf::from(s.trim()))
        }
    };
    for key in ["cwd", "workspaceRoot"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str)
            && let Some(pb) = to_path(s)
        {
            return Some(pb);
        }
    }
    if let Some(first) = payload
        .get("workspacePaths")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        && let Some(pb) = to_path(first)
    {
        return Some(pb);
    }
    None
}

pub(super) fn extract_session_id(payload: &Value) -> String {
    for key in ["session_id", "sessionId", "conversationId"] {
        if let Some(s) = payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return s.to_string();
        }
    }
    if let Some(ambient) = crate::runtime::resolve_ambient_session_id(None) {
        return ambient;
    }
    "default-session".to_string()
}

pub(super) fn extract_raw_prompt_text(payload: &Value) -> Option<&str> {
    for key in ["prompt", "lastUserInput", "user_prompt"] {
        if let Some(s) = payload
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(s);
        }
    }
    None
}

pub(super) fn extract_prompt_text(payload: &Value) -> Option<String> {
    extract_raw_prompt_text(payload).map(|s| s.trim().to_string())
}

pub(super) fn extract_tool_name(payload: &Value) -> String {
    for key in ["tool_name", "toolName"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            return s.trim().to_string();
        }
    }
    if let Some(s) = payload
        .get("toolCall")
        .and_then(|tc| tc.get("name"))
        .and_then(Value::as_str)
    {
        return s.trim().to_string();
    }
    String::new()
}

pub(super) fn extract_tool_args(payload: &Value) -> &Value {
    payload
        .get("tool_input")
        .or_else(|| payload.get("toolInput"))
        .or_else(|| payload.get("input"))
        .or_else(|| payload.get("toolCall").and_then(|tc| tc.get("args")))
        .unwrap_or(&Value::Null)
}

/// Extracts candidate effective tool identifiers for `tool:<glob>` matching.
/// For direct tools, yields `[tool_name]`. For wrapper tools like Antigravity's `call_mcp_tool`,
/// also unwraps nested `ServerName`/`ToolName` (or `server_name`/`tool_name`/`name`) so rules
/// written as `tool:mcp__cloudflare__*`, `tool:mcp_cloudflare_*`, or `tool:deploy_worker` match
/// identically across Claude Code, Codex, Grok, Pi, and Antigravity.
pub(super) fn extract_effective_tool_names(tool_name: &str, tool_args: &Value) -> Vec<String> {
    let trimmed = tool_name.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.eq_ignore_ascii_case("call_mcp_tool") {
        return vec![trimmed.to_string()];
    }
    let mut out = vec![trimmed.to_string()];
    let inner_tool = ["ToolName", "toolName", "tool_name", "tool", "name"]
        .iter()
        .find_map(|k| tool_args.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let inner_server = ["ServerName", "serverName", "server_name", "server"]
        .iter()
        .find_map(|k| tool_args.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(t) = inner_tool {
        out.push(t.to_string());
        if let Some(s) = inner_server {
            out.push(format!("mcp__{s}__{t}"));
            out.push(format!("mcp_{s}_{t}"));
        }
    }
    out
}

pub(super) fn format_antigravity_inject(content: &str) -> String {
    json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": content,
                }
            }
        ]
    })
    .to_string()
}

pub(super) fn format_context_output(
    target: HookTarget,
    event_name: &str,
    content: &str,
) -> Option<String> {
    if content.trim().is_empty() {
        return neutral_allow_output(target, HookEventKind::TurnStart);
    }
    match target {
        HookTarget::ClaudeCode | HookTarget::Grok => Some(
            json!({
                "hookSpecificOutput": {
                    "hookEventName": event_name,
                    "additionalContext": content,
                }
            })
            .to_string(),
        ),
        HookTarget::Codex => {
            let norm_event = match event_name {
                "SessionStart" | "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => event_name,
                _ => "UserPromptSubmit",
            };
            Some(
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": norm_event,
                        "additionalContext": content,
                    }
                })
                .to_string(),
            )
        }
        HookTarget::Antigravity => Some(format_antigravity_inject(content)),
        HookTarget::Pi => {
            if event_name == "PostToolUse" || event_name == "tool_result" {
                Some(json!({ "additionalContext": content }).to_string())
            } else {
                Some(
                    json!({
                        "message": {
                            "customType": "fireclick-brief",
                            "content": content,
                            "display": false,
                        },
                        "additionalContext": content,
                    })
                    .to_string(),
                )
            }
        }
    }
}

pub(super) fn format_pre_tool_advisory_output(target: HookTarget, content: &str) -> String {
    match target {
        HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok => json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": content,
            }
        })
        .to_string(),
        HookTarget::Antigravity => "{\"decision\":\"allow\"}".to_string(),
        HookTarget::Pi => json!({ "additionalContext": content }).to_string(),
    }
}

pub(super) fn format_deny_output(target: HookTarget, reason: &str) -> String {
    let non_empty_reason = if reason.trim().is_empty() {
        "[fc_guardrail] Blocked by workspace guardrail."
    } else {
        reason.trim()
    };
    match target {
        HookTarget::ClaudeCode | HookTarget::Codex | HookTarget::Grok => json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": non_empty_reason,
            }
        })
        .to_string(),
        HookTarget::Antigravity => json!({
            "decision": "deny",
            "reason": non_empty_reason,
        })
        .to_string(),
        HookTarget::Pi => json!({
            "block": true,
            "reason": non_empty_reason,
        })
        .to_string(),
    }
}

pub(super) fn neutral_allow_output(target: HookTarget, event: HookEventKind) -> Option<String> {
    match target {
        HookTarget::ClaudeCode | HookTarget::Grok => None,
        HookTarget::Codex | HookTarget::Pi => Some("{}".to_string()),
        HookTarget::Antigravity => match event {
            HookEventKind::PreToolUse | HookEventKind::Stop => {
                Some("{\"decision\":\"allow\"}".to_string())
            }
            HookEventKind::SessionStart
            | HookEventKind::TurnStart
            | HookEventKind::PostToolUse
            | HookEventKind::Unknown => Some("{}".to_string()),
        },
    }
}
