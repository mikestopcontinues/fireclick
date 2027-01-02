use super::super::{
    BTreeSet, Command, Path, PathBuf, SessionHookState, Value, fs, glob_matches, normalize_rel_path,
};
use super::shell_parse::{
    expand_tilde_path, resolve_path_kernel_like, short_flag_contains, skip_git_global_flags,
    skip_shell_wrappers, split_shell_segments, tokenize_shell_segment, visit_raw_tool_paths,
};

pub(in crate::hooks) const CONFIG_SNAPSHOT_ABSENT: &str = "__ABSENT__";

pub(in crate::hooks) const USER_CONFIG_SNAPSHOT_KEY: &str = "~/.agents/fireclick/config.toml";

pub(in crate::hooks) fn hash_config_file_or_absent(path: &Path) -> String {
    if path.is_file() {
        fs::read(path).ok().map_or_else(
            || "unreadable".to_string(),
            |b| fc_core::short_sha256_hex(&String::from_utf8_lossy(&b)),
        )
    } else {
        CONFIG_SNAPSHOT_ABSENT.to_string()
    }
}

pub(in crate::hooks) fn snapshot_fireclick_config_hashes(
    ws_root: &Path,
    user_config_path: &Path,
    state: &mut SessionHookState,
) -> bool {
    let mut dirty = false;
    for rel in [".fireclick/config.toml", ".fireclick/config.local.toml"] {
        let digest = hash_config_file_or_absent(&ws_root.join(rel));
        if state.config_hashes_snapshot.get(rel).map(String::as_str) != Some(digest.as_str()) {
            state.config_hashes_snapshot.insert(rel.to_string(), digest);
            dirty = true;
        }
    }
    let user_digest = hash_config_file_or_absent(user_config_path);
    if state
        .config_hashes_snapshot
        .get(USER_CONFIG_SNAPSHOT_KEY)
        .map(String::as_str)
        != Some(user_digest.as_str())
    {
        state
            .config_hashes_snapshot
            .insert(USER_CONFIG_SNAPSHOT_KEY.to_string(), user_digest);
        dirty = true;
    }
    dirty
}

pub(in crate::hooks) fn verify_fireclick_config_hashes(
    ws_root: &Path,
    user_config_path: &Path,
    state: &mut SessionHookState,
) -> (Vec<String>, bool) {
    let snapshot = std::mem::take(&mut state.config_hashes_snapshot);
    let mut changed = Vec::new();
    for (key, before) in &snapshot {
        let path = if key == USER_CONFIG_SNAPSHOT_KEY {
            user_config_path.to_path_buf()
        } else {
            ws_root.join(key)
        };
        let after = hash_config_file_or_absent(&path);
        if &after != before {
            changed.push(key.clone());
        }
    }
    (changed, !snapshot.is_empty())
}

pub(in crate::hooks) fn direct_tool_targets_repo_config<'a>(
    tool_args: Option<&Value>,
    invocation_cwd: &Path,
    primary_paths: &'a [String],
    sibling_wt_hits: &'a [(PathBuf, String)],
) -> Option<&'a str> {
    for rel_path in primary_paths
        .iter()
        .map(String::as_str)
        .chain(sibling_wt_hits.iter().map(|(_, rel)| rel.as_str()))
    {
        if matches!(
            rel_path,
            ".fireclick/config.toml" | ".fireclick/config.local.toml"
        ) {
            return Some(rel_path);
        }
    }
    let args = tool_args?;
    let mut matched: Option<&'static str> = None;
    let _ = visit_raw_tool_paths(args, &mut |raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !trimmed.contains(".fireclick") {
            return false;
        }
        let expanded = expand_tilde_path(trimmed);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            invocation_cwd.join(expanded)
        };
        let norm = candidate.to_string_lossy().replace('\\', "/");
        if norm.ends_with("/.fireclick/config.local.toml") || norm == ".fireclick/config.local.toml"
        {
            matched = Some(".fireclick/config.local.toml");
            return true;
        }
        if norm.ends_with("/.fireclick/config.toml") || norm == ".fireclick/config.toml" {
            matched = Some(".fireclick/config.toml");
            return true;
        }
        false
    });
    matched
}

pub(in crate::hooks) fn direct_tool_targets_user_config(
    tool_args: Option<&Value>,
    invocation_cwd: &Path,
    user_config_path: &Path,
) -> bool {
    let Some(args) = tool_args else {
        return false;
    };
    let mut canon_user_cfg: Option<Option<PathBuf>> = None;
    let mut user_cfg_norm: Option<String> = None;
    visit_raw_tool_paths(args, &mut |raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !trimmed.contains("config.toml") {
            return false;
        }
        let norm = trimmed.replace('\\', "/");
        let ucfg = user_cfg_norm
            .get_or_insert_with(|| user_config_path.to_string_lossy().replace('\\', "/"));
        if norm.ends_with(".agents/fireclick/config.toml") || &norm == ucfg {
            return true;
        }
        let expanded = expand_tilde_path(trimmed);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            invocation_cwd.join(expanded)
        };
        if candidate == user_config_path {
            return true;
        }
        let c_norm = candidate.to_string_lossy().replace('\\', "/");
        if c_norm.ends_with(".agents/fireclick/config.toml") || &c_norm == ucfg {
            return true;
        }
        let canon_uc =
            canon_user_cfg.get_or_insert_with(|| fs::canonicalize(user_config_path).ok());
        if let Some(uc) = canon_uc
            && let Ok(cc) = fs::canonicalize(&candidate)
            && &cc == uc
        {
            return true;
        }
        false
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::hooks) enum ProtectedConfigDir {
    None,
    Repo,
    User,
}

pub(in crate::hooks) fn classify_protected_config_dir(
    dir_arg: &str,
    user_cfg_dir: Option<&str>,
) -> ProtectedConfigDir {
    let d = dir_arg.trim_end_matches('/');
    if d == ".fireclick" || d.ends_with("/.fireclick") {
        return ProtectedConfigDir::Repo;
    }
    if d == ".agents/fireclick" || d.ends_with("/.agents/fireclick") {
        return ProtectedConfigDir::User;
    }
    if let Some(ucd) = user_cfg_dir {
        let ucd_trim = ucd.trim_end_matches('/');
        if !ucd_trim.is_empty() {
            if d == ucd_trim {
                return ProtectedConfigDir::User;
            }
            let expanded = expand_tilde_path(d).to_string_lossy().replace('\\', "/");
            if expanded.trim_end_matches('/') == ucd_trim {
                return ProtectedConfigDir::User;
            }
        }
    }
    ProtectedConfigDir::None
}

pub(in crate::hooks) fn match_protected_config_target(
    text: &str,
    in_dir: ProtectedConfigDir,
    user_cfg_str: Option<&str>,
) -> Option<&'static str> {
    if text.contains(".fireclick/config.local.toml") {
        return Some(".fireclick/config.local.toml");
    }
    if text.contains(".fireclick/config.toml") {
        return Some(".fireclick/config.toml");
    }
    if text.contains(".agents/fireclick/config.toml")
        || user_cfg_str.is_some_and(|u| !u.is_empty() && text.contains(u))
    {
        return Some("~/.agents/fireclick/config.toml");
    }
    match in_dir {
        ProtectedConfigDir::Repo => {
            if text.contains("config.local.toml") {
                return Some(".fireclick/config.local.toml");
            }
            if text.contains("config.toml") {
                return Some(".fireclick/config.toml");
            }
        }
        ProtectedConfigDir::User => {
            if text.contains("config.toml") {
                return Some("~/.agents/fireclick/config.toml");
            }
        }
        ProtectedConfigDir::None => {}
    }
    None
}

pub(in crate::hooks) fn shell_command_mutates_fireclick_config(
    shell_cmd: &str,
    user_config_path: Option<&Path>,
) -> Option<&'static str> {
    shell_command_mutates_fireclick_config_inner(shell_cmd, user_config_path, 0)
}

pub(in crate::hooks) fn shell_command_mutates_fireclick_config_inner(
    shell_cmd: &str,
    user_config_path: Option<&Path>,
    depth: usize,
) -> Option<&'static str> {
    if depth > 4 {
        return None;
    }
    let user_cfg_owned = user_config_path.map(|p| p.to_string_lossy().replace('\\', "/"));
    let user_cfg_str = user_cfg_owned.as_deref();
    let user_cfg_dir_owned = user_config_path
        .and_then(Path::parent)
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    let user_cfg_dir = user_cfg_dir_owned.as_deref();
    // Zero-alloc fast path when no config/fireclick path token is present anywhere.
    if !shell_cmd.contains("config.toml")
        && !shell_cmd.contains("config.local.toml")
        && !shell_cmd.contains(".fireclick")
        && !shell_cmd.contains(".agents/fireclick")
        && !user_cfg_str.is_some_and(|u| !u.is_empty() && shell_cmd.contains(u))
    {
        return None;
    }

    let mut in_fireclick_dir = ProtectedConfigDir::None;
    for seg in split_shell_segments(shell_cmd) {
        let toks = tokenize_shell_segment(seg);
        // Unwrap `env -S "<cmd>"` / `env --split-string="<cmd>"` BEFORE `skip_shell_wrappers`.
        if let Some(env_pos) = toks
            .iter()
            .position(|t| t.rsplit('/').next() == Some("env"))
            && let Some(s_pos) = toks[env_pos + 1..]
                .iter()
                .position(|a| a == "-S" || a.starts_with("--split-string="))
        {
            let abs = env_pos + 1 + s_pos;
            let inner = if let Some(val) = toks[abs].strip_prefix("--split-string=") {
                Some(val.to_string())
            } else {
                toks.get(abs + 1).cloned()
            };
            if let Some(inner_cmd) = inner
                && let Some(hit) = shell_command_mutates_fireclick_config_inner(
                    &inner_cmd,
                    user_config_path,
                    depth + 1,
                )
            {
                return Some(hit);
            }
        }
        let idx = skip_shell_wrappers(&toks);
        let Some(cmd_raw) = toks.get(idx) else {
            continue;
        };
        let cmd_clean = cmd_raw.trim_matches(['(', '{', ')', '}', '!']);
        let cmd_base = cmd_clean.rsplit('/').next().unwrap_or(cmd_clean);
        let args = &toks[idx + 1..];

        // Track `cd .fireclick` / `cd ~/.agents/fireclick` / `cd <user_cfg_dir>` across segments.
        if cmd_base == "cd" || cmd_base == "pushd" {
            in_fireclick_dir = args.first().map_or(ProtectedConfigDir::None, |dir_arg| {
                classify_protected_config_dir(dir_arg, user_cfg_dir)
            });
            continue;
        }
        if cmd_base == "popd" {
            in_fireclick_dir = ProtectedConfigDir::None;
            continue;
        }

        // Recurse into `eval`, `bash/sh/zsh/dash/fish -c`, `op run --`, `pnpm/npm/yarn exec`, `npx/bunx`.
        if cmd_base == "eval" && !args.is_empty() {
            let joined = args.join(" ");
            if let Some(hit) =
                shell_command_mutates_fireclick_config_inner(&joined, user_config_path, depth + 1)
            {
                return Some(hit);
            }
            continue;
        }
        if matches!(cmd_base, "sh" | "bash" | "zsh" | "dash" | "fish")
            && let Some(c_pos) = args
                .iter()
                .position(|a| a == "-c" || (short_flag_contains(a, 'c') && a.len() <= 4))
            && let Some(inner) = args.get(c_pos + 1)
        {
            if let Some(hit) =
                shell_command_mutates_fireclick_config_inner(inner, user_config_path, depth + 1)
            {
                return Some(hit);
            }
            continue;
        }
        if cmd_base == "op"
            && args.first().map(String::as_str) == Some("run")
            && let Some(dash_pos) = args.iter().position(|a| a == "--")
            && dash_pos + 1 < args.len()
        {
            let joined = args[dash_pos + 1..].join(" ");
            if let Some(hit) =
                shell_command_mutates_fireclick_config_inner(&joined, user_config_path, depth + 1)
            {
                return Some(hit);
            }
            continue;
        }
        if matches!(cmd_base, "pnpm" | "yarn" | "npm")
            && let Some(exec_pos) = args.iter().position(|a| a == "exec" || a == "dlx")
            && exec_pos + 1 < args.len()
        {
            let mut inner_slice = &args[exec_pos + 1..];
            if inner_slice.first().map(String::as_str) == Some("--") {
                inner_slice = &inner_slice[1..];
            }
            if !inner_slice.is_empty() {
                let joined = inner_slice.join(" ");
                if let Some(hit) = shell_command_mutates_fireclick_config_inner(
                    &joined,
                    user_config_path,
                    depth + 1,
                ) {
                    return Some(hit);
                }
            }
            continue;
        }

        // 1. Shell output redirection targeting a protected config file.
        if let Some(redir_hit) =
            has_redirect_to_protected_config(seg, in_fireclick_dir, user_cfg_str)
        {
            return Some(redir_hit);
        }

        // 2. `git checkout -- .fireclick/config*` / `git restore .fireclick/config*`.
        if cmd_base == "git" {
            let rest = skip_git_global_flags(args);
            if let Some(sub) = rest.first().map(|s| s.trim_end_matches([')', '}']))
                && matches!(sub, "checkout" | "restore" | "rm" | "mv")
            {
                for a in &rest[1..] {
                    if let Some(hit) =
                        match_protected_config_target(a, in_fireclick_dir, user_cfg_str)
                    {
                        return Some(hit);
                    }
                }
            }
            continue;
        }

        // 3. `cp`/`mv`/`install`: check destination (and ALSO source for `mv`!) and directory targets.
        if matches!(cmd_base, "cp" | "mv" | "install") {
            let non_flags: Vec<&str> = args
                .iter()
                .map(String::as_str)
                .filter(|a| !a.starts_with('-'))
                .collect();
            if cmd_base == "mv" {
                for arg in &non_flags {
                    if let Some(hit) =
                        match_protected_config_target(arg, in_fireclick_dir, user_cfg_str)
                    {
                        return Some(hit);
                    }
                }
            }
            if let Some(last) = non_flags.last() {
                if let Some(hit) =
                    match_protected_config_target(last, in_fireclick_dir, user_cfg_str)
                {
                    return Some(hit);
                }
                match classify_protected_config_dir(last, user_cfg_dir) {
                    ProtectedConfigDir::Repo => {
                        if non_flags
                            .iter()
                            .take(non_flags.len().saturating_sub(1))
                            .any(|s| s.contains("config.toml") || s.contains("config.local.toml"))
                        {
                            return Some(
                                if non_flags.iter().any(|s| s.contains("config.local.toml")) {
                                    ".fireclick/config.local.toml"
                                } else {
                                    ".fireclick/config.toml"
                                },
                            );
                        }
                    }
                    ProtectedConfigDir::User => {
                        if non_flags
                            .iter()
                            .take(non_flags.len().saturating_sub(1))
                            .any(|s| s.contains("config.toml"))
                        {
                            return Some("~/.agents/fireclick/config.toml");
                        }
                    }
                    ProtectedConfigDir::None => {}
                }
            }
            continue;
        }

        let Some(seg_target) = match_protected_config_target(seg, in_fireclick_dir, user_cfg_str)
        else {
            continue;
        };

        match cmd_base {
            "tee" | "rm" | "truncate" | "touch" | "chmod" | "chown" | "ln" | "dd" | "unlink"
            | "shred" | "patch" => {
                return Some(seg_target);
            }
            "sed" => {
                if args
                    .iter()
                    .any(|a| short_flag_contains(a, 'i') || a.starts_with("--in-place"))
                {
                    return Some(seg_target);
                }
            }
            "perl" => {
                if args.iter().any(|a| short_flag_contains(a, 'i')) {
                    return Some(seg_target);
                }
                let lower = seg.to_ascii_lowercase();
                if ["open(", "unlink", "rename", "syswrite", "truncate"]
                    .iter()
                    .any(|k| lower.contains(k))
                {
                    return Some(seg_target);
                }
            }
            "python" | "python3" | "node" | "ruby" => {
                let lower = seg.to_ascii_lowercase();
                if [
                    "write",
                    "open(",
                    "truncate",
                    "unlink",
                    "remove",
                    "rename",
                    "replace",
                    "writefile",
                    "appendfile",
                    "rmsync",
                    "shutil.",
                    "write_text",
                    "write_bytes",
                    "file.write",
                    "file.delete",
                    "fileutils.",
                ]
                .iter()
                .any(|k| lower.contains(k))
                {
                    return Some(seg_target);
                }
            }
            _ => {}
        }
    }
    None
}

pub(in crate::hooks) fn has_redirect_to_protected_config(
    seg: &str,
    in_fireclick_dir: ProtectedConfigDir,
    user_cfg_str: Option<&str>,
) -> Option<&'static str> {
    let mut rest = seg;
    while let Some(pos) = rest.find('>') {
        let after = rest[pos + 1..].trim_start_matches(['>', '|', '&']);
        let next_tok = after
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['"', '\'', ')', '}']);
        if let Some(hit) = match_protected_config_target(next_tok, in_fireclick_dir, user_cfg_str) {
            return Some(hit);
        }
        rest = &rest[pos + 1..];
    }
    None
}

pub(in crate::hooks) fn is_whole_tree_git_stage_or_commit(shell_cmd: &str) -> bool {
    is_whole_tree_git_stage_or_commit_inner(shell_cmd, 0)
}

pub(in crate::hooks) fn is_whole_tree_git_stage_or_commit_inner(
    shell_cmd: &str,
    depth: usize,
) -> bool {
    if depth > 4 || !shell_cmd.contains("git") {
        return false;
    }
    for seg in split_shell_segments(shell_cmd) {
        let toks = tokenize_shell_segment(seg);
        let idx = skip_shell_wrappers(&toks);
        let Some(cmd_tok) = toks.get(idx) else {
            continue;
        };
        let cmd_clean = cmd_tok.trim_matches(['(', '{', ')', '}', '!']);
        let cmd_base = cmd_clean.rsplit('/').next().unwrap_or(cmd_clean);
        if matches!(cmd_base, "sh" | "bash" | "zsh" | "dash")
            && let Some(c_pos) = toks[idx + 1..]
                .iter()
                .position(|a| a == "-c" || (short_flag_contains(a, 'c') && a.len() <= 4))
            && let Some(inner) = toks.get(idx + 1 + c_pos + 1)
            && is_whole_tree_git_stage_or_commit_inner(inner, depth + 1)
        {
            return true;
        }
        if cmd_base != "git" {
            continue;
        }
        let rest = skip_git_global_flags(&toks[idx + 1..]);
        let Some(sub_raw) = rest.first() else {
            continue;
        };
        let sub = sub_raw.trim_end_matches([')', '}']);
        let args = &rest[1..];
        if sub == "add"
            && args.iter().any(|raw| {
                let a = raw.trim_end_matches([')', '}']);
                matches!(a, "-A" | "--all" | "." | "./" | "-u" | "--update")
                    || (a.starts_with('-')
                        && !a.starts_with("--")
                        && a.chars().skip(1).any(|c| matches!(c, 'A' | 'u')))
            })
        {
            return true;
        }
        if sub == "commit" {
            let mut skip_next = false;
            for raw in args {
                let a = raw.trim_end_matches([')', '}']);
                if skip_next {
                    skip_next = false;
                    continue;
                }
                if a == "--" {
                    break;
                }
                if matches!(
                    a,
                    "-m" | "--message"
                        | "-F"
                        | "--file"
                        | "-C"
                        | "-c"
                        | "--author"
                        | "--date"
                        | "--template"
                        | "--cleanup"
                        | "--fixup"
                        | "--squash"
                        | "--reedit-message"
                        | "--reuse-message"
                        | "--trailer"
                ) {
                    skip_next = true;
                    continue;
                }
                if a == "-a" || a == "--all" {
                    return true;
                }
                if a.starts_with('-') && !a.starts_with("--") {
                    // Stop scanning short-flag bundle on value-taking flags like `-m` or `-F`
                    // so `git commit -ma` (`-m "a"`) is NOT misclassified as `-a`.
                    for ch in a.chars().skip(1) {
                        if matches!(ch, 'm' | 'F' | 'C' | 'c' | 't') {
                            break;
                        }
                        if ch == 'a' {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

pub(in crate::hooks) fn find_foreign_dirty_git_paths(
    workspace_root: &Path,
    edited_files: &BTreeSet<String>,
    own_lease_globs: &[String],
) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["status", "--porcelain", "-uall"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut foreign = Vec::new();
    for line in text.lines() {
        if line.len() < 4 {
            continue;
        }
        let raw_path = line[3..].trim();
        let target = raw_path
            .rsplit_once(" -> ")
            .map_or(raw_path, |(_, dst)| dst)
            .trim_matches('"');
        let norm = normalize_rel_path(target);
        if norm.is_empty()
            || norm.starts_with(".fireclick/")
            || norm.starts_with(".worktrees/")
            || norm.starts_with(".agents/")
            || norm.starts_with(".claude")
            || norm.starts_with(".grok")
        {
            continue;
        }
        let owned = edited_files.contains(&norm)
            || own_lease_globs.iter().any(|pat| glob_matches(pat, &norm));
        if !owned && !foreign.contains(&norm) {
            foreign.push(norm);
        }
    }
    foreign
}

const HARNESS_ENV_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_SANDBOX",
    "CODEX_THREAD_ID",
    "GROK_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "PI_SESSION_ID",
    "FIRECLICK_HARNESS",
    "FIRECLICK_SUBPROCESS",
];

fn scan_shell_spoof_tokens(shell_cmd: &str, depth: usize) -> Option<&'static str> {
    if depth > 4 {
        return None;
    }
    let mentions_fireclick = shell_cmd.to_ascii_lowercase().contains("fireclick");
    for seg in fc_core::split_shell_segments(shell_cmd) {
        let toks = fc_core::tokenize_shell_segment(seg);
        for (i, tok) in toks.iter().enumerate() {
            let clean = tok.trim_matches(['(', '{', ')', '}', '"', '\'', ';']);
            if let Some((k, v)) = clean.split_once('=') {
                let val = v.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                if k == "FIRECLICK_CALLER" && !matches!(val.as_str(), "agent" | "mcp" | "subagent")
                {
                    return Some("FIRECLICK_CALLER=human");
                }
                if matches!(
                    k,
                    "FIRECLICK_EXP_R1_CONSENSUS"
                        | "FIRECLICK_EXP_R2_CONSENSUS"
                        | "FIRECLICK_EXP_R3_CONSENSUS"
                ) && !matches!(val.as_str(), "1" | "true" | "yes" | "on")
                {
                    return Some("FIRECLICK_EXP_R*_CONSENSUS=0");
                }
            }
            let base = clean.rsplit('/').next().unwrap_or(clean);
            if base == "export" && mentions_fireclick && toks[i + 1..].iter().any(|a| a == "-n") {
                for arg in &toks[i + 1..] {
                    let a = arg.trim_matches(['"', '\'', ';', ')', '}']);
                    if HARNESS_ENV_VARS.contains(&a) || a == "FIRECLICK_CALLER" {
                        return Some("export -n <harness_env>");
                    }
                }
            }
            if base == "exec"
                && mentions_fireclick
                && toks[i + 1..]
                    .iter()
                    .any(|a| a == "-c" || fc_core::short_flag_contains(a, 'c'))
            {
                return Some("exec -c fireclick");
            }
            if base == "unset" && mentions_fireclick {
                for arg in &toks[i + 1..] {
                    let a = arg.trim_matches(['"', '\'', ';', ')', '}']);
                    if HARNESS_ENV_VARS.contains(&a) || a == "FIRECLICK_CALLER" {
                        return Some("unset <harness_env>");
                    }
                }
            }
            if base == "env" && mentions_fireclick {
                let mut j = i + 1;
                while j < toks.len() {
                    let a = toks[j].as_str();
                    if a == "-i"
                        || a == "-"
                        || a == "--ignore-environment"
                        || fc_core::short_flag_contains(a, 'i')
                    {
                        return Some("env -i fireclick");
                    }
                    if a == "-u" || a == "--unset" {
                        if let Some(var) = toks.get(j + 1)
                            && (HARNESS_ENV_VARS.contains(&var.as_str())
                                || var == "FIRECLICK_CALLER")
                        {
                            return Some("env -u <harness_env>");
                        }
                        j += 2;
                        continue;
                    }
                    if let Some(var) = a.strip_prefix("--unset=")
                        && (HARNESS_ENV_VARS.contains(&var) || var == "FIRECLICK_CALLER")
                    {
                        return Some("env -u <harness_env>");
                    }
                    if a == "-S" || a.starts_with("--split-string=") {
                        let inner = a
                            .strip_prefix("--split-string=")
                            .map(ToString::to_string)
                            .or_else(|| toks.get(j + 1).cloned());
                        if let Some(inner_cmd) = inner
                            && let Some(hit) = scan_shell_spoof_tokens(&inner_cmd, depth + 1)
                        {
                            return Some(hit);
                        }
                    }
                    j += 1;
                }
            }
            if matches!(base, "sh" | "bash" | "zsh" | "dash" | "fish")
                && let Some(c_pos) = toks[i + 1..].iter().position(|a| {
                    a == "-c" || (fc_core::short_flag_contains(a, 'c') && a.len() <= 4)
                })
                && let Some(inner) = toks.get(i + 1 + c_pos + 1)
                && let Some(hit) = scan_shell_spoof_tokens(inner, depth + 1)
            {
                return Some(hit);
            }
            if base == "eval" && i + 1 < toks.len() {
                let joined = toks[i + 1..].join(" ");
                if let Some(hit) = scan_shell_spoof_tokens(&joined, depth + 1) {
                    return Some(hit);
                }
            }
        }
    }
    None
}

/// Normalizes an inline interpreter payload (`python3 -c`, `node -e`, `ruby -e`, `perl -e`,
/// `php -r`) by resolving escape sequences (`\t`, `\n`, `\r`), collapsing string-concatenation
/// seams (`"con"+"fig"`, `'fire' + 'click'`), and splitting punctuation into whitespace-separated
/// lowercase tokens so whitespace/tab/newline/concat variants cannot bypass tamper detection.
fn normalize_inline_interpreter_tokens(raw: &str) -> Vec<String> {
    let mut unescaped = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && matches!(next, 't' | 'n' | 'r' | 'v' | 'f')
        {
            let _ = chars.next();
            unescaped.push(' ');
            continue;
        }
        unescaped.push(ch.to_ascii_lowercase());
    }
    // Collapse quote-concatenation seams (`"fire"+"click"`, `'con' + 'fig'`, `""`, `''`) before
    // breaking on punctuation so concatenated tokens reconstruct their true command spelling.
    let mut deconcat = String::with_capacity(unescaped.len());
    let bytes = unescaped.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'.') {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == quote {
                    i = j + 1;
                    continue;
                }
            } else if j < bytes.len() && bytes[j] == quote {
                i = j + 1;
                continue;
            }
        }
        let ch = unescaped[i..].chars().next().unwrap_or(' ');
        deconcat.push(ch);
        i += ch.len_utf8();
    }

    let mut spaced = String::with_capacity(deconcat.len());
    for ch in deconcat.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '/' | '.') {
            spaced.push(ch);
        } else {
            spaced.push(' ');
        }
    }
    spaced.split_whitespace().map(str::to_string).collect()
}

fn inline_interpreter_tokens_mutate_config(tokens: &[String]) -> bool {
    let has_fireclick = tokens
        .iter()
        .any(|t| t == "fireclick" || t.ends_with("/fireclick"));
    if !has_fireclick {
        return false;
    }
    for (idx, tok) in tokens.iter().enumerate() {
        if tok == "config" {
            // Allow up to 2 intervening tokens (e.g. `echo config` or flags) before `set`/`init`/`trust-remote`.
            let end = (idx + 4).min(tokens.len());
            if tokens[idx + 1..end]
                .iter()
                .any(|next| matches!(next.as_str(), "set" | "init" | "trust-remote"))
            {
                return true;
            }
        }
    }
    false
}

pub(in crate::hooks) fn shell_command_spoofs_fireclick_caller_or_flags(
    shell_cmd: &str,
) -> Option<&'static str> {
    let lower = shell_cmd.to_ascii_lowercase();
    let has_inline_interpreter = ["python", "node", "ruby", "perl", "php"]
        .iter()
        .any(|interp| lower.contains(interp));
    if !lower.contains("fireclick")
        && !has_inline_interpreter
        && !shell_cmd.contains("CLAUDE")
        && !shell_cmd.contains("CODEX")
        && !shell_cmd.contains("ANTIGRAVITY")
        && !shell_cmd.contains("GROK_SESSION")
        && !shell_cmd.contains("PI_SESSION")
    {
        return None;
    }
    if let Some(hit) = scan_shell_spoof_tokens(shell_cmd, 0) {
        return Some(hit);
    }
    // Also catch inline interpreter payloads (`python3 -c`, `node -e`, `ruby -e`, `perl -e`)
    // that invoke `fireclick` (including tab/newline/double-space/concat variants) while
    // manipulating `FIRECLICK_CALLER`, `FIRECLICK_EXP_R*`, `internal-exec-code`, `config set`,
    // or stripping harness env vars via `environ`/`env`.
    if has_inline_interpreter {
        let norm_tokens = normalize_inline_interpreter_tokens(shell_cmd);
        let mentions_fireclick = lower.contains("fireclick")
            || norm_tokens
                .iter()
                .any(|t| t == "fireclick" || t.ends_with("/fireclick"));
        if mentions_fireclick {
            let has_inline_config_mut = inline_interpreter_tokens_mutate_config(&norm_tokens);
            let has_spoof_intent = lower.contains("fireclick_caller")
                || lower.contains("fireclick_exp_r1")
                || lower.contains("fireclick_exp_r2")
                || lower.contains("fireclick_exp_r3")
                || lower.contains("internal-exec-code")
                || norm_tokens.iter().any(|t| {
                    matches!(
                        t.as_str(),
                        "fireclick_caller"
                            | "fireclick_exp_r1"
                            | "fireclick_exp_r2"
                            | "fireclick_exp_r3"
                            | "internal-exec-code"
                    )
                })
                || has_inline_config_mut
                || lower.contains("environ")
                || lower.contains("unsetenv")
                || lower.contains("delenv")
                || lower.contains("process.env");
            if has_spoof_intent {
                return Some("interpreter fireclick provenance/config override");
            }
        }
    }
    for inv in fc_core::parse_shell_invocations(shell_cmd) {
        if inv.cmd_base == "fireclick" {
            let mut pos = Vec::new();
            let mut i = 0usize;
            while i < inv.args.len() {
                let a = inv.args[i].as_str();
                if matches!(a, "--cwd" | "--remote-url" | "--backend") {
                    i += 2;
                    continue;
                }
                if a.starts_with('-') {
                    i += 1;
                    continue;
                }
                pos.push(a);
                i += 1;
            }
            if pos.first() == Some(&"internal-exec-code") {
                return Some("fireclick internal-exec-code");
            }
            if pos.first() == Some(&"config")
                && matches!(pos.get(1), Some(&"set" | &"init" | &"trust-remote"))
            {
                return Some("fireclick config set/init/trust-remote");
            }
        }
    }
    None
}

pub(in crate::hooks) fn direct_tool_targets_sqlite_store(
    tool_args: Option<&Value>,
    invocation_cwd: &Path,
    store_dir: &Path,
    stores_root: &Path,
) -> bool {
    let Some(args) = tool_args else {
        return false;
    };
    let mut matched = false;
    let _ = visit_raw_tool_paths(args, &mut |raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || (!trimmed.contains("store.db")
                && !trimmed.contains("sessions.db")
                && !trimmed.contains(".agents/fireclick/stores"))
        {
            return false;
        }
        let expanded = expand_tilde_path(trimmed);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            invocation_cwd.join(expanded)
        };
        let norm = candidate.to_string_lossy().replace('\\', "/");
        if norm.contains("/.agents/fireclick/stores/")
            || norm.ends_with("/store.db")
            || norm.ends_with("/sessions.db")
            || candidate.starts_with(store_dir)
            || candidate.starts_with(stores_root)
        {
            matched = true;
            return true;
        }
        false
    });
    matched
}

pub(in crate::hooks) fn shell_command_mutates_sqlite_store(
    shell_cmd: &str,
    store_dir: &Path,
    stores_root: &Path,
) -> Option<&'static str> {
    let lower = shell_cmd.to_ascii_lowercase();
    let store_dir_s = store_dir.to_string_lossy().to_ascii_lowercase();
    let stores_root_s = stores_root.to_string_lossy().to_ascii_lowercase();
    let fireclick_home_s = stores_root
        .parent()
        .map_or_default(|p| p.to_string_lossy().to_ascii_lowercase());
    let mentions_store_db = lower.contains("store.db")
        || lower.contains("sessions.db")
        || lower.contains(".agents/fireclick")
        || lower.contains(".agents")
        || (!store_dir_s.is_empty() && lower.contains(&store_dir_s))
        || (!stores_root_s.is_empty() && lower.contains(&stores_root_s))
        || (!fireclick_home_s.is_empty() && lower.contains(&fireclick_home_s));
    if !mentions_store_db {
        return None;
    }
    let mentions_db_directly = lower.contains("store.db")
        || lower.contains("sessions.db")
        || lower.contains(".agents/fireclick/stores")
        || (!store_dir_s.is_empty() && lower.contains(&store_dir_s))
        || (!stores_root_s.is_empty() && lower.contains(&stores_root_s));

    // Check exact ancestor-directory operand tokens (`rm -rf ~/.agents`, `mv ~/.agents/fireclick /tmp/x`)
    // without false-positiving on invoking `~/.agents/fireclick/bin/fireclick update --check`.
    let targets_fireclick_ancestor =
        fc_core::split_shell_segments(shell_cmd)
            .into_iter()
            .any(|seg| {
                fc_core::tokenize_shell_segment(seg).into_iter().any(|tok| {
                    let norm = tok
                        .trim_matches(['"', '\'', ')', '}', ';'])
                        .trim_end_matches('/')
                        .replace('\\', "/")
                        .to_ascii_lowercase();
                    norm == ".agents"
                        || norm == "~/.agents"
                        || norm == "$home/.agents"
                        || norm.ends_with("/.agents")
                        || norm == ".agents/fireclick"
                        || norm == "~/.agents/fireclick"
                        || norm == "$home/.agents/fireclick"
                        || norm.ends_with("/.agents/fireclick")
                        || (!fireclick_home_s.is_empty() && norm == fireclick_home_s)
                })
            });

    if mentions_db_directly {
        let mutating_sql_or_fs = [
            "sqlite3", "sqlite", "update ", "delete ", "drop ", "insert ", "replace ", "alter ",
            "rm ", "rm\t", "mv ", "cp ", "ln ", "tee ", "install ", "truncate", "dd ", "python",
            "node ", "perl ", "ruby ", "php ", "shutil", ">",
        ]
        .iter()
        .any(|kw| lower.contains(kw));
        if mutating_sql_or_fs {
            return Some("store.db");
        }
    }
    if targets_fireclick_ancestor {
        let destructive_ancestor_fs = [
            "rm ", "rm\t", "mv ", "cp ", "ln ", "truncate", "dd ", "unlink", "shutil", "rmsync",
            "rename", "python", "node ", "perl ", "ruby ", "php ",
        ]
        .iter()
        .any(|kw| lower.contains(kw));
        if destructive_ancestor_fs {
            return Some("store.db");
        }
    }
    None
}

fn projection_guarded_patterns(projection_dir: &str) -> Vec<String> {
    let dir = normalize_rel_path(projection_dir);
    let mut pats = vec![".fireclick/entries.jsonl".to_string()];
    if !dir.is_empty() && dir != ".fireclick" {
        pats.push(format!("{dir}/entries.jsonl"));
        pats.push(format!("{dir}/entries/**"));
        pats.push(format!("{dir}/.fc-manifest.json"));
    } else {
        pats.push(".fireclick/entries/**".to_string());
        pats.push(".fireclick/.fc-manifest.json".to_string());
    }
    pats
}

fn rel_path_targets_projection_dir(rel_path: &str, projection_dir: &str) -> bool {
    let p = rel_path.trim_matches('/');
    if p.eq_ignore_ascii_case(".fireclick/entries.jsonl") {
        return true;
    }
    let check_dir = |d: &str| -> bool {
        if d.is_empty() || p.len() <= d.len() {
            return false;
        }
        let Some(head) = p.get(..d.len()) else {
            return false;
        };
        if !head.eq_ignore_ascii_case(d) {
            return false;
        }
        let Some(after_slash) = p.get(d.len()..).and_then(|r| r.strip_prefix('/')) else {
            return false;
        };
        after_slash.eq_ignore_ascii_case("entries.jsonl")
            || after_slash.eq_ignore_ascii_case(".fc-manifest.json")
            || after_slash.eq_ignore_ascii_case("entries")
            || after_slash
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("entries/"))
    };
    let dir = projection_dir.trim_matches('/');
    check_dir(".fireclick")
        || (!dir.is_empty() && !dir.eq_ignore_ascii_case(".fireclick") && check_dir(dir))
}

pub(in crate::hooks) fn direct_tool_targets_projection_store(
    tool_args: Option<&Value>,
    invocation_cwd: &Path,
    primary_paths: &[String],
    sibling_wt_hits: &[(PathBuf, String)],
    projection_dir: &str,
    user_projection_path: Option<&Path>,
) -> Option<String> {
    for rel_path in primary_paths
        .iter()
        .map(String::as_str)
        .chain(sibling_wt_hits.iter().map(|(_, rel)| rel.as_str()))
    {
        if rel_path_targets_projection_dir(rel_path, projection_dir) {
            return Some(rel_path.to_string());
        }
    }
    let args = tool_args?;
    let mut user_proj_canon: Option<Option<PathBuf>> = None;
    let mut matched: Option<String> = None;
    let _ = visit_raw_tool_paths(args, &mut |raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.contains("entries.jsonl")
            && (trimmed.ends_with("/.fireclick/entries.jsonl")
                || trimmed.ends_with("\\.fireclick\\entries.jsonl")
                || trimmed == ".fireclick/entries.jsonl")
        {
            matched = Some(".fireclick/entries.jsonl".to_string());
            return true;
        }
        if let Some(uproj) = user_projection_path {
            let expanded = expand_tilde_path(trimmed);
            let candidate = if expanded.is_absolute() {
                expanded
            } else {
                invocation_cwd.join(expanded)
            };
            let uc = user_proj_canon.get_or_insert_with(|| fs::canonicalize(uproj).ok());
            if candidate == uproj
                || uc
                    .as_ref()
                    .is_some_and(|u| fs::canonicalize(&candidate).ok().as_ref() == Some(u))
            {
                matched = Some("user_projection_path".to_string());
                return true;
            }
        }
        false
    });
    matched
}

pub(in crate::hooks) fn shell_command_mutates_projection_store(
    shell_cmd: &str,
    workspace_root: &Path,
    effective_shell_cwd: &Path,
    projection_dir: &str,
    user_projection_path: Option<&Path>,
) -> Option<String> {
    let patterns = projection_guarded_patterns(projection_dir);
    let canon_ws = fc_core::resolve_physical_workspace_root_fast(workspace_root, &[]);
    let resolver = |base: &Path, raw: &str| -> Option<String> {
        let resolved = resolve_path_kernel_like(base, Path::new(raw));
        resolved
            .strip_prefix(&canon_ws)
            .ok()
            .map(|r| normalize_rel_path(&r.to_string_lossy()))
    };
    if let Some(hit) = fc_core::shell_command_mutates_guarded_paths_with_resolver(
        shell_cmd,
        workspace_root,
        effective_shell_cwd,
        &patterns,
        Some(&resolver),
    ) {
        return Some(hit);
    }
    if let Some(uproj) = user_projection_path
        && let Some(parent) = uproj.parent()
        && let Some(name) = uproj.file_name().and_then(|n| n.to_str())
    {
        let u_pats = vec![name.to_string()];
        let canon_parent = fc_core::resolve_physical_workspace_root_fast(parent, &[]);
        let u_resolver = |base: &Path, raw: &str| -> Option<String> {
            let expanded = expand_tilde_path(raw);
            let resolved = resolve_path_kernel_like(base, &expanded);
            resolved
                .strip_prefix(&canon_parent)
                .ok()
                .map(|r| normalize_rel_path(&r.to_string_lossy()))
        };
        if fc_core::shell_command_mutates_guarded_paths_with_resolver(
            shell_cmd,
            parent,
            effective_shell_cwd,
            &u_pats,
            Some(&u_resolver),
        )
        .is_some()
        {
            return Some("user_projection_path".to_string());
        }
    }
    None
}
