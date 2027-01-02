use super::super::{
    Path, PathBuf, Value, canonicalize_or_existing_ancestor_hook, env,
    extract_effective_tool_names, fs, normalize_rel_path,
};

pub(in crate::hooks) fn is_linked_git_worktree(workspace_root: &Path) -> bool {
    workspace_root.join(".git").is_file()
}

pub(in crate::hooks) fn extract_shell_command_if_shell_tool(
    tool_name: &str,
    tool_args: &Value,
) -> Option<String> {
    let lower = tool_name.trim().to_ascii_lowercase();
    if !matches!(
        lower.as_str(),
        "bash" | "shell" | "run_command" | "exec_command" | "command" | "execute_command"
    ) {
        return None;
    }
    for key in ["command", "cmd", "CommandLine", "script"] {
        if let Some(s) = tool_args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    if let Some(arr) = tool_args.get("command").and_then(Value::as_array) {
        let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            return Some(joined.join(" "));
        }
    }
    None
}

pub(in crate::hooks) fn expand_tilde_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

/// Zero-allocation recursive path visitor matching every structured key and patch header
/// handled by `collect_raw_paths` (`file_path`, `AbsolutePath`, `Path`, `notebook_path`, `file`,
/// `filename`, `*** Update File:`, `*** Add File:`, `*** Delete File:`, etc.).
pub(in crate::hooks) fn visit_raw_tool_paths<F: FnMut(&str) -> bool>(
    val: &Value,
    f: &mut F,
) -> bool {
    match val {
        Value::String(s) => {
            if s.contains("*** ") {
                for line in s.lines() {
                    for prefix in [
                        "*** Update File:",
                        "*** Add File:",
                        "*** Delete File:",
                        "*** Move to:",
                    ] {
                        if let Some(rest) = line.trim().strip_prefix(prefix) {
                            let p = rest.trim();
                            if !p.is_empty() && f(p) {
                                return true;
                            }
                        }
                    }
                }
            }
            let trimmed = s.trim_start();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                && visit_raw_tool_paths(&parsed, f)
            {
                return true;
            }
            false
        }
        Value::Object(map) => {
            for key in [
                "file_path",
                "filePath",
                "path",
                "Path",
                "AbsolutePath",
                "TargetFile",
                "target_file",
                "target_notebook",
                "notebook_path",
                "file",
                "filename",
            ] {
                if let Some(s) = map.get(key).and_then(Value::as_str)
                    && !s.is_empty()
                    && f(s)
                {
                    return true;
                }
            }
            for nested in [
                "patch", "input", "edits", "files", "items", "changes", "cmd",
            ] {
                if let Some(v) = map.get(nested)
                    && visit_raw_tool_paths(v, f)
                {
                    return true;
                }
            }
            false
        }
        Value::Array(arr) => arr.iter().any(|item| visit_raw_tool_paths(item, f)),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

pub(in crate::hooks) fn split_shell_segments(shell_cmd: &str) -> Vec<&str> {
    let mut segs = Vec::new();
    let bytes = shell_cmd.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if b == b';' || b == b'\n' {
                segs.push(&shell_cmd[start..i]);
                start = i + 1;
            } else if (b == b'&' && bytes.get(i + 1) == Some(&b'&'))
                || (b == b'|' && bytes.get(i + 1) == Some(&b'|'))
            {
                segs.push(&shell_cmd[start..i]);
                i += 2;
                start = i;
                continue;
            } else if (b == b'|' && bytes.get(i.wrapping_sub(1)) != Some(&b'>'))
                || (b == b'&'
                    && bytes.get(i.wrapping_sub(1)) != Some(&b'>')
                    && bytes.get(i + 1) != Some(&b'>'))
            {
                segs.push(&shell_cmd[start..i]);
                start = i + 1;
            }
        }
        i += 1;
    }
    if start < shell_cmd.len() {
        segs.push(&shell_cmd[start..]);
    }
    segs
}

pub(in crate::hooks) fn tokenize_shell_segment(seg: &str) -> Vec<String> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_tok = false;
    let chars: Vec<char> = seg.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            cur.push(ch);
            escaped = false;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            if in_double
                && let Some(&next) = chars.get(i + 1)
                && !matches!(next, '"' | '\\' | '$' | '`')
            {
                cur.push(ch);
                has_tok = true;
                i += 1;
                continue;
            }
            escaped = true;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            has_tok = true;
            i += 1;
            continue;
        }
        if !in_single && !in_double && ch.is_whitespace() {
            if has_tok {
                toks.push(std::mem::take(&mut cur));
                has_tok = false;
            }
            i += 1;
            continue;
        }
        cur.push(ch);
        has_tok = true;
        i += 1;
    }
    if has_tok {
        toks.push(cur);
    }
    toks
}

/// Advances past compound shell keywords (`if`, `then`, `else`, `elif`, `do`, `while`, `until`),
/// redirection prefixes, env assignments, and wrapper commands (`env`, `timeout`, `sudo`,
/// `command`, `nohup`, `nice`, `exec`, `time`).
pub(in crate::hooks) fn skip_shell_wrappers(toks: &[String]) -> usize {
    let mut idx = 0usize;
    while idx < toks.len() {
        let raw = toks[idx].as_str();
        let t = raw.trim_start_matches(['(', '{', '!']);
        if t.is_empty()
            || matches!(
                t,
                "if" | "then"
                    | "else"
                    | "elif"
                    | "do"
                    | "command"
                    | "exec"
                    | "time"
                    | "nohup"
                    | "builtin"
            )
            || is_shell_env_assignment(t)
        {
            idx += 1;
            continue;
        }
        if t == "env" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(a, "-u" | "-C" | "-S" | "--unset" | "--chdir") {
                    idx += 2;
                } else if a.starts_with('-') || is_shell_env_assignment(a) {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if t == "timeout" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(a, "-k" | "-s" | "--kill-after" | "--signal") {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            // Skip duration argument (e.g. `30`, `5s`).
            if idx < toks.len() {
                idx += 1;
            }
            continue;
        }
        if t == "sudo" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if matches!(
                    a,
                    "-u" | "-g" | "-C" | "-D" | "-h" | "-p" | "-r" | "-t" | "-U"
                ) {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if t == "nice" {
            idx += 1;
            while idx < toks.len() {
                let a = toks[idx].as_str();
                if a == "-n" || a == "--adjustment" {
                    idx += 2;
                } else if a.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }
    idx
}

pub(in crate::hooks) fn skip_git_global_flags(mut rest: &[String]) -> &[String] {
    while let Some(first) = rest.first() {
        let f = first.trim_end_matches([')', '}']);
        if matches!(
            f,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--exec-path"
                | "--super-prefix"
                | "--config-env"
        ) {
            rest = if rest.len() >= 2 { &rest[2..] } else { &[] };
        } else if f.starts_with("--git-dir=")
            || f.starts_with("--work-tree=")
            || f.starts_with("--namespace=")
            || f.starts_with("--exec-path=")
            || f.starts_with("--super-prefix=")
            || f.starts_with("--config-env=")
            || (f.starts_with("-c") && f.len() > 2)
            || (f.starts_with("-C") && f.len() > 2)
            || matches!(
                f,
                "--no-pager"
                    | "-p"
                    | "--paginate"
                    | "--bare"
                    | "--no-replace-objects"
                    | "--literal-pathspecs"
                    | "--glob-pathspecs"
                    | "--noglob-pathspecs"
                    | "--icase-pathspecs"
                    | "--no-optional-locks"
                    | "--no-advice"
            )
        {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    rest
}

pub(in crate::hooks) fn short_flag_contains(arg: &str, needle: char) -> bool {
    arg.starts_with('-') && !arg.starts_with("--") && arg.chars().skip(1).any(|c| c == needle)
}

pub(in crate::hooks) fn is_shell_env_assignment(tok: &str) -> bool {
    let Some((name, _val)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::hooks) enum MultiRootMatch {
    None,
    Unique(PathBuf),
    Ambiguous,
}

pub(in crate::hooks) fn is_mutating_file_tool(tool_name: &str, tool_args: &Value) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "write"
            | "edit"
            | "multiedit"
            | "multi_edit"
            | "notebookedit"
            | "editnotebook"
            | "apply_patch"
            | "search_replace"
            | "strreplace"
            | "str_replace"
            | "write_file"
            | "edit_file"
            | "create_file"
            | "update_file"
            | "delete_file"
            | "patch_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    ) {
        return true;
    }
    let mcp_write_check = |name_lower: &str| {
        (name_lower.starts_with("mcp__") || name_lower.starts_with("mcp_"))
            && (name_lower.contains("write_file")
                || name_lower.contains("edit_file")
                || name_lower.contains("create_file")
                || name_lower.contains("update_file")
                || name_lower.contains("delete_file")
                || name_lower.contains("patch_file")
                || name_lower.contains("write_to_file")
                || name_lower.contains("replace_file"))
    };
    if mcp_write_check(&lower) {
        return true;
    }
    if lower == "call_mcp_tool" {
        for cand in extract_effective_tool_names(tool_name, tool_args) {
            let cl = cand.to_ascii_lowercase();
            if cl != "call_mcp_tool"
                && (matches!(
                    cl.as_str(),
                    "write_file"
                        | "edit_file"
                        | "create_file"
                        | "update_file"
                        | "delete_file"
                        | "patch_file"
                        | "write_to_file"
                        | "replace_file_content"
                ) || mcp_write_check(&cl))
            {
                return true;
            }
        }
    }
    // Also detect raw Codex `apply_patch` payloads even if tool_name is custom.
    if let Some(s) = tool_args.as_str() {
        return s.contains("*** Update File:") || s.contains("*** Add File:");
    }
    tool_args
        .get("patch")
        .and_then(Value::as_str)
        .is_some_and(|p| p.contains("*** Update File:") || p.contains("*** Add File:"))
}

pub(in crate::hooks) struct WorkspaceToolPaths {
    pub(in crate::hooks) in_workspace: Vec<String>,
    pub(super) shell_in_workspace_files: Vec<String>,
    pub(in crate::hooks) saw_foreign_path: bool,
    pub(in crate::hooks) touched_workspace_via_cmd: bool,
}

/// Resolves `raw` relative to `base` walking components left-to-right: resolves symlinks on
/// every existing prefix AND collapses `..` components before checking containment so neither
/// `/ws/A/../B/private.txt`, `/ws/A/symlink_to_B/private.txt`, nor relative `../B/private.txt`
/// can bypass workspace containment (R6-C2).
pub(in crate::hooks) fn resolve_path_kernel_like(base: &Path, raw: &Path) -> PathBuf {
    use std::path::Component;
    let mut cur = if raw.is_absolute() {
        PathBuf::new()
    } else {
        canonicalize_or_existing_ancestor_hook(base)
    };
    for comp in raw.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::ParentDir => {
                if let Ok(c) = fs::canonicalize(&cur) {
                    cur = c;
                }
                cur.pop();
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(c) = fs::canonicalize(&cur) {
                    cur = c;
                }
            }
        }
    }
    cur
}

pub(in crate::hooks) fn is_benign_system_shell_path(resolved: &Path) -> bool {
    let benign_exact = ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr"];
    if benign_exact.iter().any(|p| resolved == Path::new(p)) {
        return true;
    }
    let benign_prefixes = [
        "/bin",
        "/sbin",
        "/usr/bin",
        "/usr/sbin",
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/System",
    ];
    benign_prefixes
        .iter()
        .any(|p| resolved.starts_with(Path::new(p)))
}

pub(in crate::hooks) fn extract_cmd_string_from_args(tool_args: &Value) -> Option<String> {
    for key in ["CommandLine", "command", "cmd", "script"] {
        if let Some(s) = tool_args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    if let Some(arr) = tool_args.get("command").and_then(Value::as_array) {
        let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            return Some(joined.join(" "));
        }
    }
    None
}

#[derive(Debug, Clone)]
pub(in crate::hooks) struct ShellToken {
    pub(in crate::hooks) text: String,
    pub(in crate::hooks) is_redir_target: bool,
    pub(super) is_heredoc_delim: bool,
    pub(super) was_quoted: bool,
    pub(super) has_non_home_dollar: bool,
    pub(super) has_ansic_quote: bool,
    pub(super) has_unquoted_glob: bool,
    pub(super) has_unquoted_brace: bool,
    pub(super) has_unquoted_tilde: bool,
}

#[derive(Debug)]
pub(in crate::hooks) struct ParsedShell {
    pub(in crate::hooks) segments: Vec<Vec<ShellToken>>,
    pub(super) has_subshell: bool,
    pub(super) has_heredoc: bool,
    pub(super) has_extglob: bool,
}

pub(in crate::hooks) fn is_literal_home_var_at_start(
    cur: &str,
    chars: &std::iter::Peekable<std::str::Chars<'_>>,
) -> bool {
    if !cur.is_empty() {
        return false;
    }
    let mut look = chars.clone();
    if look.next() != Some('H')
        || look.next() != Some('O')
        || look.next() != Some('M')
        || look.next() != Some('E')
    {
        return false;
    }
    matches!(
        look.next(),
        None | Some('/' | '"' | '\'' | ';' | '|' | '&' | '<' | '>' | '(' | ')')
    ) || chars.clone().nth(4).is_some_and(char::is_whitespace)
}

pub(in crate::hooks) fn is_bash_named_fd_token(tok: &str) -> bool {
    tok.starts_with('{')
        && tok.ends_with('}')
        && tok.len() > 2
        && is_posix_env_var_name(&tok[1..tok.len() - 1])
}

/// Complete POSIX/Bash/Zsh lexical splitter for containment and attribution (R9-C2..R14-H4):
/// - Strips POSIX `\<newline>` (and `\<CR><LF>`) continuations unquoted and inside `"..."`.
/// - Skips `<<` / `<<-` heredoc bodies so literal text inside heredocs is never parsed as syntax.
/// - Tracks per-token quote-aware metadata (`is_redir_target`, `is_heredoc_delim`,
///   `has_non_home_dollar`, `has_ansic_quote`, `has_unquoted_glob`, `has_unquoted_brace`).
/// - Classifies `IO_NUMBER` and Bash `{fd}>` prefixes strictly when unquoted, adjacent to `<`/`>`,
///   and `!next_is_redir` (preserving Zsh `< 123>/dev/null` target `123`!).
/// - Consumes all POSIX/Bash/Zsh redirection operators (`<<`, `<<-`, `<<<`, `>>`, `>>|`, `>>!`,
///   `<>`, `>|`, `>!`, `<&`, `>&`, `&>`, `&>>`, `&>|`, `&>!`, `&>>|`, `&>>!`) and `|&`.
pub(in crate::hooks) fn split_shell_items(cmd: &str) -> ParsedShell {
    let mut segments: Vec<Vec<ShellToken>> = Vec::new();
    let mut seg: Vec<ShellToken> = Vec::new();
    let mut cur = String::new();
    let mut cur_was_quoted = false;
    let mut cur_has_non_home_dollar = false;
    let mut cur_has_ansic = false;
    let mut cur_has_glob = false;
    let mut cur_has_brace = false;
    let mut cur_has_tilde = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut next_is_redir = false;
    let mut next_is_heredoc: Option<bool> = None;
    let mut pending_heredocs: std::collections::VecDeque<(String, bool)> =
        std::collections::VecDeque::new();
    let mut has_subshell = false;
    let mut has_heredoc = false;
    let mut has_extglob = false;

    #[allow(clippy::too_many_arguments)]
    let flush_tok =
        |cur: &mut String,
         cur_was_quoted: &mut bool,
         cur_has_non_home_dollar: &mut bool,
         cur_has_ansic: &mut bool,
         cur_has_glob: &mut bool,
         cur_has_brace: &mut bool,
         cur_has_tilde: &mut bool,
         seg: &mut Vec<ShellToken>,
         next_is_redir: &mut bool,
         next_is_heredoc: &mut Option<bool>,
         pending_heredocs: &mut std::collections::VecDeque<(String, bool)>| {
            if !cur.is_empty() || *cur_was_quoted {
                let text = std::mem::take(cur);
                let is_heredoc_delim = if let Some(strip_tabs) = next_is_heredoc.take() {
                    pending_heredocs.push_back((text.clone(), strip_tabs));
                    true
                } else {
                    false
                };
                seg.push(ShellToken {
                    text,
                    is_redir_target: *next_is_redir,
                    is_heredoc_delim,
                    was_quoted: *cur_was_quoted,
                    has_non_home_dollar: *cur_has_non_home_dollar,
                    has_ansic_quote: *cur_has_ansic,
                    has_unquoted_glob: *cur_has_glob,
                    has_unquoted_brace: *cur_has_brace,
                    has_unquoted_tilde: *cur_has_tilde,
                });
                *next_is_redir = false;
                *cur_was_quoted = false;
                *cur_has_non_home_dollar = false;
                *cur_has_ansic = false;
                *cur_has_glob = false;
                *cur_has_brace = false;
                *cur_has_tilde = false;
            }
        };
    let flush_seg = |seg: &mut Vec<ShellToken>,
                     segments: &mut Vec<Vec<ShellToken>>,
                     next_is_redir: &mut bool,
                     next_is_heredoc: &mut Option<bool>| {
        *next_is_redir = false;
        *next_is_heredoc = None;
        if !seg.is_empty() {
            segments.push(std::mem::take(seg));
        }
    };

    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        if escaped {
            if in_double {
                if ch == '\n' {
                    // POSIX double-quote `\<newline>` line continuation: discard both!
                } else if ch == '\r' && chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                } else if matches!(ch, '"' | '\\' | '$' | '`') {
                    cur.push(ch);
                } else {
                    cur.push('\\');
                    cur.push(ch);
                }
            } else if ch == '\n' {
                // POSIX unquoted `\<newline>` line continuation: discard both!
            } else if ch == '\r' && chars.peek() == Some(&'\n') {
                let _ = chars.next();
            } else {
                cur_was_quoted = true;
                cur.push(ch);
            }
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '$' {
                if !is_literal_home_var_at_start(&cur, &chars) {
                    cur_has_non_home_dollar = true;
                }
                cur.push('$');
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => {
                // Peek for POSIX `\<newline>` continuation before marking quoted so `123\<newline>>`
                // and `c\<newline>d` behave identically to POSIX shell tokenization!
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                } else if chars.peek() == Some(&'\r') {
                    let mut look = chars.clone();
                    let _ = look.next();
                    if look.next() == Some('\n') {
                        let _ = chars.next();
                        let _ = chars.next();
                    } else {
                        escaped = true;
                    }
                } else {
                    escaped = true;
                }
            }
            '\'' => {
                cur_was_quoted = true;
                in_single = true;
            }
            '"' => {
                cur_was_quoted = true;
                in_double = true;
            }
            '$' => {
                if let Some(&q) = chars.peek()
                    && (q == '\'' || q == '"')
                {
                    // ANSI-C `$'...'` or locale `$"..."` quoting: consume balanced string and mark
                    // `has_ansic_quote = true` so dynamic/control-escaped tokens fail closed!
                    let _ = chars.next();
                    cur_was_quoted = true;
                    cur_has_ansic = true;
                    let mut q_esc = false;
                    for qc in chars.by_ref() {
                        if q_esc {
                            cur.push(qc);
                            q_esc = false;
                            continue;
                        }
                        if qc == '\\' {
                            q_esc = true;
                            continue;
                        }
                        if qc == q {
                            break;
                        }
                        cur.push(qc);
                    }
                } else {
                    if !is_literal_home_var_at_start(&cur, &chars) {
                        cur_has_non_home_dollar = true;
                    }
                    cur.push('$');
                }
            }
            '#' if cur.is_empty() && !cur_was_quoted => {
                while let Some(&nc) = chars.peek() {
                    if nc == '\n' {
                        break;
                    }
                    let _ = chars.next();
                }
            }
            '(' => {
                if !cur_was_quoted && !cur.is_empty() && cur.ends_with(['!', '?', '+', '*', '@']) {
                    has_extglob = true;
                }
                has_subshell = true;
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
            }
            ')' => {
                has_subshell = true;
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
            }
            '&' => {
                if chars.peek() == Some(&'>') {
                    // Bash/Zsh `&>`, `&>>`, `&>|`, `&>!`, `&>>|`, `&>>!` redirect stdout+stderr
                    // within the SAME segment!
                    flush_tok(
                        &mut cur,
                        &mut cur_was_quoted,
                        &mut cur_has_non_home_dollar,
                        &mut cur_has_ansic,
                        &mut cur_has_glob,
                        &mut cur_has_brace,
                        &mut cur_has_tilde,
                        &mut seg,
                        &mut next_is_redir,
                        &mut next_is_heredoc,
                        &mut pending_heredocs,
                    );
                    let _ = chars.next(); // consume `>`
                    if chars.peek() == Some(&'>') {
                        let _ = chars.next();
                    }
                    if matches!(chars.peek(), Some('|' | '!')) {
                        let _ = chars.next();
                    }
                    next_is_redir = true;
                } else {
                    flush_tok(
                        &mut cur,
                        &mut cur_was_quoted,
                        &mut cur_has_non_home_dollar,
                        &mut cur_has_ansic,
                        &mut cur_has_glob,
                        &mut cur_has_brace,
                        &mut cur_has_tilde,
                        &mut seg,
                        &mut next_is_redir,
                        &mut next_is_heredoc,
                        &mut pending_heredocs,
                    );
                    flush_seg(
                        &mut seg,
                        &mut segments,
                        &mut next_is_redir,
                        &mut next_is_heredoc,
                    );
                    if chars.peek() == Some(&'&') {
                        let _ = chars.next();
                    }
                }
            }
            '|' => {
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
                if matches!(chars.peek(), Some('|' | '&')) {
                    let _ = chars.next();
                }
            }
            ';' => {
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
            }
            '\n' | '\r' => {
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
                flush_seg(
                    &mut seg,
                    &mut segments,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                );
                if ch == '\n' && !pending_heredocs.is_empty() {
                    while let Some((delim, strip_tabs)) = pending_heredocs.pop_front() {
                        let mut line = String::new();
                        loop {
                            line.clear();
                            let mut saw_any = false;
                            for hc in chars.by_ref() {
                                saw_any = true;
                                if hc == '\n' {
                                    break;
                                }
                                line.push(hc);
                            }
                            if !saw_any {
                                break;
                            }
                            let trimmed = line.trim_end_matches('\r');
                            let candidate = if strip_tabs {
                                trimmed.trim_start_matches('\t')
                            } else {
                                trimmed
                            };
                            if candidate == delim {
                                break;
                            }
                        }
                    }
                }
            }
            '<' | '>' => {
                // R13-H1 + R14-H2: Classify POSIX `IO_NUMBER` and Bash `{fd}>` ONLY when unquoted,
                // adjacent to `<`/`>`, AND `!next_is_redir` (so Zsh `< 123>/dev/null` preserves
                // `123` as the redirection target of `<` instead of discarding it!).
                let is_fd_prefix = !cur.is_empty()
                    && !cur_was_quoted
                    && !next_is_redir
                    && (cur.chars().all(|c| c.is_ascii_digit()) || is_bash_named_fd_token(&cur));
                if is_fd_prefix {
                    cur.clear();
                    cur_has_brace = false;
                    cur_has_glob = false;
                    cur_has_tilde = false;
                    cur_has_non_home_dollar = false;
                    cur_has_ansic = false;
                } else {
                    flush_tok(
                        &mut cur,
                        &mut cur_was_quoted,
                        &mut cur_has_non_home_dollar,
                        &mut cur_has_ansic,
                        &mut cur_has_glob,
                        &mut cur_has_brace,
                        &mut cur_has_tilde,
                        &mut seg,
                        &mut next_is_redir,
                        &mut next_is_heredoc,
                        &mut pending_heredocs,
                    );
                }
                if ch == '>' {
                    if chars.peek() == Some(&'>') {
                        let _ = chars.next();
                        if matches!(chars.peek(), Some('|' | '!')) {
                            let _ = chars.next();
                        }
                    } else if matches!(chars.peek(), Some('|' | '!' | '&')) {
                        let _ = chars.next();
                    }
                } else if chars.peek() == Some(&'<') {
                    let _ = chars.next();
                    if chars.peek() == Some(&'<') {
                        let _ = chars.next(); // `<<<` here-string
                    } else {
                        let strip_tabs = if chars.peek() == Some(&'-') {
                            let _ = chars.next();
                            true
                        } else {
                            false
                        };
                        has_heredoc = true;
                        next_is_heredoc = Some(strip_tabs);
                    }
                } else if matches!(chars.peek(), Some('>' | '&')) {
                    let _ = chars.next();
                }
                next_is_redir = true;
            }
            c if c.is_whitespace() => {
                flush_tok(
                    &mut cur,
                    &mut cur_was_quoted,
                    &mut cur_has_non_home_dollar,
                    &mut cur_has_ansic,
                    &mut cur_has_glob,
                    &mut cur_has_brace,
                    &mut cur_has_tilde,
                    &mut seg,
                    &mut next_is_redir,
                    &mut next_is_heredoc,
                    &mut pending_heredocs,
                );
            }
            '*' | '?' | '[' => {
                cur_has_glob = true;
                cur.push(ch);
            }
            '{' | '}' => {
                cur_has_brace = true;
                cur.push(ch);
            }
            '~' => {
                if cur.is_empty() || cur.ends_with(['=', ':', '{', ',']) {
                    cur_has_tilde = true;
                }
                cur.push(ch);
            }
            c => cur.push(c),
        }
    }
    flush_tok(
        &mut cur,
        &mut cur_was_quoted,
        &mut cur_has_non_home_dollar,
        &mut cur_has_ansic,
        &mut cur_has_glob,
        &mut cur_has_brace,
        &mut cur_has_tilde,
        &mut seg,
        &mut next_is_redir,
        &mut next_is_heredoc,
        &mut pending_heredocs,
    );
    flush_seg(
        &mut seg,
        &mut segments,
        &mut next_is_redir,
        &mut next_is_heredoc,
    );
    ParsedShell {
        segments,
        has_subshell,
        has_heredoc,
        has_extglob,
    }
}

/// Strictly pure path-operand read utilities permitted for unanchored multi-workspace shell
/// attribution when NO execution directory (`payload.cwd` or `tool_workdir`) is supplied (R14-H1).
/// Commands that execute scripts (`sh`, `bash`, `python`, `node`, `env`, `./run.sh`), take a
/// positional regex/program before files (`grep`, `rg`, `sed`, `awk`), or scan `$PWD` (`find`)
/// are excluded by construction.
pub(in crate::hooks) const UNANCHORED_SAFE_PATH_COMMANDS: &[&str] = &[
    "cat",
    "head",
    "tail",
    "wc",
    "nl",
    "ls",
    "stat",
    "file",
    "diff",
    "cmp",
    "readlink",
    "realpath",
    "shasum",
    "sha256sum",
    "md5",
    "md5sum",
    "bat",
];

pub(in crate::hooks) fn is_clean_absolute_unanchored_path(s: &str) -> bool {
    s.starts_with('/')
        && !s.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    ';' | '|'
                        | '&'
                        | '<'
                        | '>'
                        | '('
                        | ')'
                        | '$'
                        | '`'
                        | '*'
                        | '?'
                        | '['
                        | '{'
                        | '}'
                )
        })
}

/// Returns `true` when a shell command without a declared execution directory cannot be proven
/// strictly confined to `matched_root` (R10-C1..R14-H1): requires a positive allowlist command,
/// zero dynamic/glob/brace/subshell/heredoc constructs, no relative executables, and every
/// positional operand and redirection target resolving cleanly inside `matched_root` (or benign
/// `/dev/null` for redirections).
pub(in crate::hooks) fn shell_command_has_unanchored_operands(
    cmd: &str,
    matched_root: &Path,
    expanded_mounts: &[PathBuf],
) -> bool {
    if cmd.contains("$(") || cmd.contains('`') {
        return true;
    }
    let parsed = split_shell_items(cmd);
    if parsed.has_subshell || parsed.has_heredoc || parsed.has_extglob || parsed.segments.is_empty()
    {
        return true;
    }
    let canon_matched =
        fs::canonicalize(matched_root).unwrap_or_else(|_| matched_root.to_path_buf());
    for tokens in &parsed.segments {
        if tokens.iter().any(|t| {
            t.has_non_home_dollar
                || t.has_ansic_quote
                || t.has_unquoted_glob
                || t.has_unquoted_brace
                || t.is_heredoc_delim
        }) {
            return true;
        }
        let mut idx = 0usize;
        while idx < tokens.len() {
            let tok = &tokens[idx];
            if tok.is_redir_target {
                if !is_clean_absolute_unanchored_path(&tok.text) {
                    return true;
                }
                let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(&tok.text));
                if !fc_core::is_path_owned_by_workspace(&resolved, &canon_matched, expanded_mounts)
                    && !is_benign_system_shell_path(&resolved)
                {
                    return true;
                }
                idx += 1;
                continue;
            }
            if let Some((lhs, rhs)) = tok.text.split_once('=')
                && is_posix_env_var_name(lhs)
            {
                if lhs == "CDPATH" {
                    return true;
                }
                if !rhs.is_empty() {
                    if !is_clean_absolute_unanchored_path(rhs) {
                        return true;
                    }
                    let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(rhs));
                    if !fc_core::is_path_owned_by_workspace(
                        &resolved,
                        &canon_matched,
                        expanded_mounts,
                    ) {
                        return true;
                    }
                }
                idx += 1;
                continue;
            }
            break;
        }
        let Some(cmd_tok) = tokens.get(idx) else {
            return true;
        };
        if cmd_tok.text.is_empty()
            || ((cmd_tok.text.contains('/') || cmd_tok.text.contains('\\'))
                && !cmd_tok.text.starts_with('/'))
        {
            return true;
        }
        let cmd_name = Path::new(&cmd_tok.text)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(cmd_tok.text.as_str());
        if !UNANCHORED_SAFE_PATH_COMMANDS.contains(&cmd_name) {
            return true;
        }
        let mut after_double_dash = false;
        let mut has_abs_operand = false;
        let mut flag_count = 0usize;
        for tok in &tokens[idx + 1..] {
            if tok.is_redir_target {
                if !is_clean_absolute_unanchored_path(&tok.text) {
                    return true;
                }
                let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(&tok.text));
                if !fc_core::is_path_owned_by_workspace(&resolved, &canon_matched, expanded_mounts)
                    && !is_benign_system_shell_path(&resolved)
                {
                    return true;
                }
                continue;
            }
            if tok.text.is_empty() {
                continue;
            }
            if tok.text.starts_with('/') {
                if !is_clean_absolute_unanchored_path(&tok.text) {
                    return true;
                }
                let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(&tok.text));
                if !fc_core::is_path_owned_by_workspace(&resolved, &canon_matched, expanded_mounts)
                {
                    return true;
                }
                has_abs_operand = true;
                continue;
            }
            if !after_double_dash {
                if tok.text == "--" {
                    after_double_dash = true;
                    continue;
                }
                if let Some(long_rest) = tok.text.strip_prefix("--") {
                    if let Some((_, rhs)) = long_rest.split_once('=')
                        && !rhs.is_empty()
                    {
                        if !is_clean_absolute_unanchored_path(rhs) {
                            return true;
                        }
                        let resolved = resolve_path_kernel_like(Path::new("/"), Path::new(rhs));
                        if !fc_core::is_path_owned_by_workspace(
                            &resolved,
                            &canon_matched,
                            expanded_mounts,
                        ) {
                            return true;
                        }
                    }
                    flag_count += 1;
                    if flag_count > 1 {
                        return true;
                    }
                    continue;
                }
                if let Some(short_rest) = tok.text.strip_prefix('-') {
                    let mut chs = short_rest.chars();
                    let is_single_ascii_flag =
                        chs.next().is_some_and(|c| c.is_ascii_alphanumeric())
                            && chs.next().is_none();
                    if is_single_ascii_flag && flag_count == 0 {
                        flag_count += 1;
                        continue;
                    }
                    return true;
                }
            }
            return true;
        }
        if !has_abs_operand {
            return true;
        }
    }
    false
}

/// Extracts tool-specific execution directory fields (`workdir`, `cwd`, `working_directory`, etc.)
/// so commands executed in a foreign directory (e.g. Codex `exec_command { cmd, workdir }`) cannot
/// bypass workspace containment (R8-C3).
pub(in crate::hooks) fn extract_tool_workdir(tool_args: &Value) -> Option<PathBuf> {
    for key in [
        "workdir",
        "work_dir",
        "working_directory",
        "workingDirectory",
        "cwd",
        "Cwd",
        "dir",
        "directory",
    ] {
        if let Some(s) = tool_args.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(PathBuf::from(s));
        }
    }
    None
}

pub(in crate::hooks) fn is_posix_env_var_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub(in crate::hooks) fn expand_shell_home_or_path(
    raw: &str,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    if raw == "~" {
        return home_dir.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home_dir.map(|h| h.join(rest));
    }
    if raw.starts_with('~') {
        // R15-H3: Non-default tilde expansion (`~user`, `~-`, `~+`, `~1/...`) fails closed (`None`)!
        return None;
    }
    if raw == "$HOME" {
        return home_dir.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("$HOME/") {
        return home_dir.map(|h| h.join(rest));
    }
    Some(PathBuf::from(raw))
}

/// Collects candidate path operands from a single shell token at `seg_base`:
/// 1. Always preserves the complete token (protecting `./external=archive/private.txt` — R8-C2).
/// 2. Extracts the RHS of `--flag=value` and `ENV_VAR=value` tokens.
/// 3. Walks EVERY valid UTF-8 char boundary after an arbitrary-length ASCII short-option prefix
///    (NO arbitrary 3-char limit — catches `-Finfr9_ext/private.txt`, `-fexternal/private.txt`,
///    `-Cexternal`, etc. with zero UTF-8 slicing panics — R9-C2 + R10-C2 + R10-H1!).
pub(in crate::hooks) fn push_shell_token_candidates(
    raw_tok: &str,
    seg_base: &Path,
    out: &mut Vec<String>,
) {
    if raw_tok.is_empty() {
        return;
    }
    out.push(raw_tok.to_string());
    if let Some((lhs, rhs)) = raw_tok.split_once('=')
        && !rhs.is_empty()
        && (lhs.starts_with('-') || is_posix_env_var_name(lhs))
    {
        out.push(rhs.to_string());
    }
    if let Some(after_dash) = raw_tok.strip_prefix('-')
        && !after_dash.starts_with('-')
    {
        for (char_pos, (byte_idx, _)) in after_dash.char_indices().enumerate() {
            if char_pos == 0 {
                continue;
            }
            let flag_prefix = &after_dash[..byte_idx];
            if !flag_prefix.chars().all(|c| c.is_ascii_alphanumeric()) {
                break;
            }
            let suffix = &after_dash[byte_idx..];
            if suffix.is_empty() {
                continue;
            }
            let has_path_sep = suffix.contains('/') || suffix.contains('\\');
            let looks_like_glued_path = if suffix.starts_with('/')
                || suffix.starts_with("./")
                || suffix.starts_with("../")
                || suffix == ".."
                || suffix == "~"
                || suffix.starts_with("~/")
                || suffix.starts_with("$HOME/")
                || suffix.split(['/', '\\']).any(|s| s == "..")
            {
                true
            } else if has_path_sep {
                char_pos == 1
                    || suffix
                        .split(['/', '\\'])
                        .next()
                        .filter(|first| !first.is_empty())
                        .is_some_and(|first| {
                            std::fs::symlink_metadata(seg_base.join(first)).is_ok()
                        })
            } else if char_pos == 1 {
                suffix.starts_with('~')
                    || suffix.starts_with('$')
                    || suffix.contains(['*', '?', '[', '{'])
                    || (suffix.len() > 1
                        && std::fs::symlink_metadata(seg_base.join(suffix)).is_ok())
                    || std::fs::symlink_metadata(seg_base.join(suffix))
                        .is_ok_and(|m| m.file_type().is_symlink())
            } else {
                suffix.contains(['*', '?', '[', '{'])
                    || std::fs::symlink_metadata(seg_base.join(suffix))
                        .is_ok_and(|m| m.file_type().is_symlink())
            };
            if looks_like_glued_path {
                out.push(suffix.to_string());
            }
        }
    }
}

/// Expands simple Bash/Zsh brace expressions (`{a,b}` and ASCII `{a..f}` / `{1..10}` ranges),
/// returning `None` on nested braces or cardinality overflow (> `limit`) so callers fail closed.
pub(in crate::hooks) fn expand_shell_braces(input: &str, limit: usize) -> Option<Vec<String>> {
    let Some(open) = input.find('{') else {
        return Some(vec![input.to_string()]);
    };
    let rest = &input[open + 1..];
    let Some(rel_close) = rest.find('}') else {
        return Some(vec![input.to_string()]);
    };
    let inner = &rest[..rel_close];
    if inner.contains('{') {
        return None;
    }
    let prefix = &input[..open];
    let suffix = &rest[rel_close + 1..];

    let alternatives: Vec<String> = if inner.contains(',') {
        inner.split(',').map(str::to_string).collect()
    } else if let Some((lo, hi)) = inner.split_once("..") {
        if hi.contains("..") {
            return None;
        }
        if let (Ok(a), Ok(b)) = (lo.parse::<i64>(), hi.parse::<i64>()) {
            let span = a.abs_diff(b).saturating_add(1);
            if span as usize > limit {
                return None;
            }
            // R15-H2 + R16-L1: Emit BOTH zero-padded (Bash 4+/Zsh) and unpadded (macOS `/bin/bash`
            // 3.2) forms for zero-padded integer ranges (`{01..02}` -> `01`, `1`, `02`, `2`).
            let lo_digits = lo.strip_prefix('-').unwrap_or(lo);
            let hi_digits = hi.strip_prefix('-').unwrap_or(hi);
            let zero_pad = (lo_digits.len() > 1 && lo_digits.starts_with('0'))
                || (hi_digits.len() > 1 && hi_digits.starts_with('0'));
            let width = if zero_pad { lo.len().max(hi.len()) } else { 0 };
            let push_num = |out: &mut Vec<String>, n: i64| {
                let unpadded = n.to_string();
                if width > 0 {
                    let padded = if n < 0 {
                        format!("-{:0w$}", n.unsigned_abs(), w = width.saturating_sub(1))
                    } else {
                        format!("{n:0width$}")
                    };
                    if padded != unpadded {
                        out.push(padded);
                    }
                }
                out.push(unpadded);
            };
            let mut vals = Vec::new();
            if a <= b {
                for n in a..=b {
                    push_num(&mut vals, n);
                }
            } else {
                for n in (b..=a).rev() {
                    push_num(&mut vals, n);
                }
            }
            vals
        } else {
            let mut lc = lo.chars();
            let mut hc = hi.chars();
            let (Some(a), None, Some(b), None) = (lc.next(), lc.next(), hc.next(), hc.next())
            else {
                return None;
            };
            if !a.is_ascii() || !b.is_ascii() {
                return None;
            }
            let (ab, bb) = (a as u8, b as u8);
            let span = usize::from(ab.abs_diff(bb)) + 1;
            if span > limit {
                return None;
            }
            if ab <= bb {
                (ab..=bb).map(|c| (c as char).to_string()).collect()
            } else {
                (bb..=ab).rev().map(|c| (c as char).to_string()).collect()
            }
        }
    } else {
        let suffix_expanded = expand_shell_braces(suffix, limit)?;
        let mut out = Vec::with_capacity(suffix_expanded.len());
        for tail in suffix_expanded {
            out.push(format!("{prefix}{{{inner}}}{tail}"));
        }
        return Some(out);
    };

    if alternatives.len() > limit {
        return None;
    }
    let suffix_expanded = expand_shell_braces(suffix, limit)?;
    if alternatives.len().saturating_mul(suffix_expanded.len()) > limit {
        return None;
    }
    let mut out = Vec::with_capacity(alternatives.len() * suffix_expanded.len());
    for alt in &alternatives {
        for tail in &suffix_expanded {
            out.push(format!("{prefix}{alt}{tail}"));
        }
    }
    Some(out)
}

/// POSIX single-path-component glob matcher supporting `*`, `?`, and `[...]`/`[!...]`/`[^...]`
/// character classes (over-approximating unclosed `[` conservatively as matching).
pub(in crate::hooks) fn glob_component_matches(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = name.chars().collect();
    let mut dp = vec![false; s.len() + 1];
    dp[0] = true;

    let mut pi = 0usize;
    while pi < p.len() {
        let mut next = vec![false; s.len() + 1];
        match p[pi] {
            '*' => {
                let mut seen = false;
                for si in 0..=s.len() {
                    if dp[si] {
                        seen = true;
                    }
                    next[si] = seen;
                }
                pi += 1;
            }
            '?' => {
                for si in 0..s.len() {
                    if dp[si] {
                        next[si + 1] = true;
                    }
                }
                pi += 1;
            }
            '[' => {
                let mut end = pi + 1;
                if end < p.len() && matches!(p[end], '!' | '^') {
                    end += 1;
                }
                if end < p.len() && p[end] == ']' {
                    end += 1;
                }
                // R15-H2: Properly scan past nested POSIX bracket expressions (`[:alpha:]`,
                // `[=a=]`, `[.ch.]`) so the inner `]` never truncates the outer `[...]`!
                let mut has_posix_class = false;
                while end < p.len() && p[end] != ']' {
                    if p[end] == '[' && end + 1 < p.len() && matches!(p[end + 1], ':' | '=' | '.') {
                        has_posix_class = true;
                        let tag = p[end + 1];
                        end += 2;
                        while end + 1 < p.len() && !(p[end] == tag && p[end + 1] == ']') {
                            end += 1;
                        }
                        if end + 1 < p.len() {
                            end += 2;
                        } else {
                            return true;
                        }
                    } else {
                        end += 1;
                    }
                }
                if end >= p.len() {
                    return true;
                }
                if has_posix_class {
                    // Sound over-approximation for POSIX named/collating/equivalence classes:
                    // match any single char so `[[:alpha:]]` / `[[:digit:]]` NEVER under-match!
                    for si in 0..s.len() {
                        if dp[si] {
                            next[si + 1] = true;
                        }
                    }
                    pi = end + 1;
                } else {
                    let negated = pi + 1 < end && matches!(p[pi + 1], '!' | '^');
                    let class_start = if negated { pi + 2 } else { pi + 1 };
                    for si in 0..s.len() {
                        if !dp[si] {
                            continue;
                        }
                        let ch = s[si];
                        let mut matched = false;
                        let mut ci = class_start;
                        while ci < end {
                            if ci + 2 < end && p[ci + 1] == '-' {
                                if ch >= p[ci] && ch <= p[ci + 2] {
                                    matched = true;
                                    break;
                                }
                                ci += 3;
                            } else {
                                if ch == p[ci] {
                                    matched = true;
                                    break;
                                }
                                ci += 1;
                            }
                        }
                        if matched != negated {
                            next[si + 1] = true;
                        }
                    }
                    pi = end + 1;
                }
            }
            lit => {
                for si in 0..s.len() {
                    if dp[si] && s[si] == lit {
                        next[si + 1] = true;
                    }
                }
                pi += 1;
            }
        }
        dp = next;
    }
    dp[s.len()]
}

pub(in crate::hooks) fn walk_glob_components(
    cur_dir: &Path,
    comps: &[&str],
    budget: &mut usize,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
) {
    let Some((&head, tail)) = comps.split_first() else {
        return;
    };
    if *saw_foreign {
        return;
    }
    if *budget == 0 {
        *saw_foreign = true;
        return;
    }
    if head == "**" {
        walk_glob_components(
            cur_dir,
            tail,
            budget,
            canon_ws,
            expanded_mounts,
            saw_foreign,
            touched_ws,
        );
        let Ok(rd) = std::fs::read_dir(cur_dir) else {
            return;
        };
        for entry in rd.flatten() {
            if *saw_foreign {
                return;
            }
            if *budget == 0 {
                *saw_foreign = true;
                return;
            }
            *budget -= 1;
            let resolved = resolve_path_kernel_like(cur_dir, Path::new(&entry.file_name()));
            if !fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
                *saw_foreign = true;
                return;
            }
            *touched_ws = true;
            if resolved.is_dir() {
                walk_glob_components(
                    &resolved,
                    comps,
                    budget,
                    canon_ws,
                    expanded_mounts,
                    saw_foreign,
                    touched_ws,
                );
            }
        }
        return;
    }
    if head.contains(['*', '?', '[']) {
        let Ok(rd) = std::fs::read_dir(cur_dir) else {
            return;
        };
        for entry in rd.flatten() {
            if *saw_foreign {
                return;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !glob_component_matches(head, &name) {
                continue;
            }
            if *budget == 0 {
                *saw_foreign = true;
                return;
            }
            *budget -= 1;
            let resolved = resolve_path_kernel_like(cur_dir, Path::new(&name));
            if !fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
                *saw_foreign = true;
                return;
            }
            *touched_ws = true;
            if !tail.is_empty() && resolved.is_dir() {
                walk_glob_components(
                    &resolved,
                    tail,
                    budget,
                    canon_ws,
                    expanded_mounts,
                    saw_foreign,
                    touched_ws,
                );
            }
        }
    } else {
        *budget = budget.saturating_sub(1);
        let resolved = resolve_path_kernel_like(cur_dir, Path::new(head));
        if !fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
            *saw_foreign = true;
            return;
        }
        *touched_ws = true;
        if !tail.is_empty() && resolved.is_dir() {
            walk_glob_components(
                &resolved,
                tail,
                budget,
                canon_ws,
                expanded_mounts,
                saw_foreign,
                touched_ws,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::hooks) fn inspect_glob_path_candidate(
    cand: &str,
    seg_base: &Path,
    home_dir: Option<&Path>,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
) {
    let normalized = if cand.starts_with('~') && cand != "~" && !cand.starts_with("~/") {
        *saw_foreign = true;
        return;
    } else if let Some(rest) = cand.strip_prefix("~/") {
        let Some(h) = home_dir else {
            *saw_foreign = true;
            return;
        };
        format!("{}/{rest}", h.display())
    } else if let Some(rest) = cand.strip_prefix("$HOME/") {
        let Some(h) = home_dir else {
            *saw_foreign = true;
            return;
        };
        format!("{}/{rest}", h.display())
    } else {
        cand.to_string()
    };

    let is_abs = normalized.starts_with('/');
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    let Some(first_glob_idx) = parts.iter().position(|p| p.contains(['*', '?', '['])) else {
        return;
    };
    let mut prefix = if is_abs {
        PathBuf::from("/")
    } else {
        PathBuf::new()
    };
    for part in &parts[..first_glob_idx] {
        prefix.push(part);
    }
    let resolved_prefix = resolve_path_kernel_like(seg_base, &prefix);
    // R15-H2: Never exempt globs outside `canon_ws` (e.g. `/System/Libr*/../..<ws_b>/private.txt`)!
    if !fc_core::is_path_owned_by_workspace(&resolved_prefix, canon_ws, expanded_mounts) {
        *saw_foreign = true;
        return;
    }
    let mut budget = 512usize;
    walk_glob_components(
        &resolved_prefix,
        &parts[first_glob_idx..],
        &mut budget,
        canon_ws,
        expanded_mounts,
        saw_foreign,
        touched_ws,
    );
}

#[allow(clippy::too_many_arguments)]
pub(in crate::hooks) fn inspect_single_path_candidate(
    candidate_str: &str,
    tok: &ShellToken,
    seg_base: &Path,
    home_dir: Option<&Path>,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
    shell_ws_files: &mut Vec<String>,
) {
    if candidate_str.is_empty() {
        return;
    }
    // R15-H2: Mixed unquoted `{`/`}` and quoted chars (e.g. `{sym_escape.txt,'}'}`) can alter
    // brace boundaries after quote removal — fail closed immediately!
    if tok.has_unquoted_brace && tok.was_quoted && candidate_str.contains(['{', '}']) {
        *saw_foreign = true;
        return;
    }
    let variants = if tok.has_unquoted_brace
        && candidate_str.contains('{')
        && candidate_str.contains('}')
        && (candidate_str.contains(',') || candidate_str.contains(".."))
    {
        if candidate_str.matches('{').count() != candidate_str.matches('}').count() {
            *saw_foreign = true;
            return;
        }
        if let Some(expanded) = expand_shell_braces(candidate_str, 64) {
            expanded
        } else {
            *saw_foreign = true;
            return;
        }
    } else {
        vec![candidate_str.to_string()]
    };

    for variant in variants {
        if variant.is_empty() {
            continue;
        }
        // R15-H3: Unquoted non-default tilde expansion (`~user/...`, `~-/...`, `~+/...`) fails closed!
        if tok.has_unquoted_tilde
            && variant.starts_with('~')
            && variant != "~"
            && !variant.starts_with("~/")
        {
            *saw_foreign = true;
            continue;
        }
        if tok.has_unquoted_glob && variant.contains(['*', '?', '[']) {
            inspect_glob_path_candidate(
                &variant,
                seg_base,
                home_dir,
                canon_ws,
                expanded_mounts,
                saw_foreign,
                touched_ws,
            );
            continue;
        }
        let expanded_pb: Option<PathBuf> = if let Some(rest) = variant
            .strip_prefix("~/")
            .or_else(|| variant.strip_prefix("$HOME/"))
        {
            if let Some(h) = home_dir {
                Some(h.join(rest))
            } else {
                *saw_foreign = true;
                None
            }
        } else if variant == "~" || variant == "$HOME" {
            if let Some(h) = home_dir {
                Some(h.to_path_buf())
            } else {
                *saw_foreign = true;
                None
            }
        } else if variant.starts_with('/')
            || variant.contains('/')
            || variant.contains('\\')
            || variant.split(['/', '\\']).any(|s| s == "..")
            || std::fs::symlink_metadata(seg_base.join(&variant)).is_ok()
        {
            Some(PathBuf::from(&variant))
        } else {
            None
        };
        if let Some(pb) = expanded_pb {
            let resolved = resolve_path_kernel_like(seg_base, &pb);
            if fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
                *touched_ws = true;
                if resolved.is_file()
                    && let Ok(stripped) = resolved.strip_prefix(canon_ws)
                {
                    let rel = normalize_rel_path(&stripped.to_string_lossy());
                    if !rel.is_empty() && !shell_ws_files.contains(&rel) {
                        shell_ws_files.push(rel);
                    }
                }
            } else if !is_benign_system_shell_path(&resolved) {
                *saw_foreign = true;
            }
        }
    }
}

/// Strictly monotonic two-pass fixpoint shell containment inspector (R6-C3..R15-M1):
/// - **Pass 1 (Monotone Directory Fixpoint):** Computes the least fixpoint of all reachable
///   working directories (`reachable_bases`, union-only, capped at 16 with fail-closed overflow)
///   across every `cd`/`pushd`/`popd` in the script — making BOTH forward/backward loops
///   (`for x in 1 2; do cat escape.txt; cd r10_sub; done`) AND POSIX function definitions
///   (`f() { cat escape.txt; }; cd r10_sub && f`) 100% sound (R15-H4)!
/// - **Pass 2 (Containment & Recursion):** Checks every segment's wrappers (`exec -a`,
///   `env -u`/`-P`/`-C`/`-S`, `tar`/`make`/`gmake`/`git`/`rsync` including combined short `-C`),
///   redirections, operands, braces, globs, tildes, and nested scripts (failing closed at
///   `depth >= 2` and requiring `symlink_metadata` for `is_clean_ws_path` — R15-H1..H3, M1).
#[allow(clippy::too_many_arguments)]
pub(in crate::hooks) fn inspect_shell_command_segments(
    cmd: &str,
    initial_base: &Path,
    canon_ws: &Path,
    expanded_mounts: &[PathBuf],
    depth: u8,
    saw_foreign: &mut bool,
    touched_ws: &mut bool,
    shell_ws_files: &mut Vec<String>,
) {
    const MAX_REACHABLE_BASES: usize = 16;
    if cmd.contains("$(") || cmd.contains('`') {
        *saw_foreign = true;
    }
    let home_dir = env::var_os("HOME").map(PathBuf::from);
    let mut reachable_bases: Vec<PathBuf> = vec![initial_base.to_path_buf()];

    let push_unique = |vec: &mut Vec<PathBuf>, p: PathBuf| {
        if !vec.contains(&p) {
            vec.push(p);
        }
    };

    let parsed = split_shell_items(cmd);
    if parsed.has_extglob {
        *saw_foreign = true;
    }

    let apply_dir_step = |bases: &mut Vec<PathBuf>,
                          dir_tok: &ShellToken,
                          saw_foreign: &mut bool,
                          touched_ws: &mut bool| {
        if dir_tok.has_non_home_dollar
            || dir_tok.has_ansic_quote
            || dir_tok.has_unquoted_glob
            || dir_tok.has_unquoted_brace
            || (dir_tok.has_unquoted_tilde
                && dir_tok.text.starts_with('~')
                && dir_tok.text != "~"
                && !dir_tok.text.starts_with("~/"))
        {
            *saw_foreign = true;
            return;
        }
        let Some(pb) = expand_shell_home_or_path(&dir_tok.text, home_dir.as_deref()) else {
            *saw_foreign = true;
            return;
        };
        let mut next_bases = Vec::with_capacity(bases.len());
        for b in bases.iter() {
            let next = resolve_path_kernel_like(b, &pb);
            if fc_core::is_path_owned_by_workspace(&next, canon_ws, expanded_mounts) {
                *touched_ws = true;
            } else {
                *saw_foreign = true;
            }
            push_unique(&mut next_bases, next);
        }
        for nb in next_bases {
            push_unique(bases, nb);
        }
        if bases.len() > MAX_REACHABLE_BASES {
            *saw_foreign = true;
            bases.truncate(MAX_REACHABLE_BASES);
        }
    };

    // Helper: parse leading keywords, `ENV=val`, and transparent wrappers (`exec`/`env`/etc.) for
    // a segment's non-redir tokens, returning `cmd_idx` while unioning wrapper `-C` into `seg_bases`.
    let parse_segment_command = |cmd_tokens: &[&ShellToken],
                                 seg_bases: &mut Vec<PathBuf>,
                                 saw_foreign: &mut bool,
                                 touched_ws: &mut bool|
     -> usize {
        let mut cmd_idx = 0usize;
        while cmd_idx < cmd_tokens.len() {
            if matches!(
                cmd_tokens[cmd_idx].text.as_str(),
                "if" | "elif"
                    | "while"
                    | "until"
                    | "case"
                    | "for"
                    | "then"
                    | "else"
                    | "do"
                    | "fi"
                    | "done"
                    | "esac"
                    | "!"
                    | "{"
                    | "}"
            ) {
                cmd_idx += 1;
            } else {
                break;
            }
        }
        while cmd_idx < cmd_tokens.len()
            && let Some((lhs, _)) = cmd_tokens[cmd_idx].text.split_once('=')
            && is_posix_env_var_name(lhs)
        {
            cmd_idx += 1;
        }
        while cmd_idx < cmd_tokens.len() {
            let ct = cmd_tokens[cmd_idx];
            if ct.has_unquoted_glob || ct.has_unquoted_brace {
                *saw_foreign = true;
                break;
            }
            let base_cmd = Path::new(&ct.text)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(ct.text.as_str());
            if base_cmd == "exec" {
                cmd_idx += 1;
                while cmd_idx < cmd_tokens.len() && cmd_tokens[cmd_idx].text.starts_with('-') {
                    let flag = cmd_tokens[cmd_idx].text.as_str();
                    cmd_idx += 1;
                    if flag == "--" {
                        break;
                    }
                    if let Some(short) = flag.strip_prefix('-')
                        && !short.starts_with('-')
                        && short.ends_with('a')
                    {
                        cmd_idx = (cmd_idx + 1).min(cmd_tokens.len());
                    }
                }
            } else if matches!(base_cmd, "command" | "builtin" | "nohup" | "time") {
                cmd_idx += 1;
                while cmd_idx < cmd_tokens.len() && cmd_tokens[cmd_idx].text.starts_with('-') {
                    let flag = cmd_tokens[cmd_idx].text.as_str();
                    cmd_idx += 1;
                    if flag == "--" {
                        break;
                    }
                }
            } else if base_cmd == "env" {
                cmd_idx += 1;
                while cmd_idx < cmd_tokens.len() {
                    let tok = cmd_tokens[cmd_idx];
                    let t = tok.text.as_str();
                    if t == "--" {
                        cmd_idx += 1;
                        break;
                    }
                    if t == "-C" || t == "--chdir" {
                        if let Some(&dir_tok) = cmd_tokens.get(cmd_idx + 1) {
                            apply_dir_step(seg_bases, dir_tok, saw_foreign, touched_ws);
                            cmd_idx += 2;
                            continue;
                        }
                        cmd_idx += 1;
                        continue;
                    }
                    if let Some(dir_arg) = t.strip_prefix("--chdir=").filter(|s| !s.is_empty()) {
                        let synth = ShellToken {
                            text: dir_arg.to_string(),
                            is_redir_target: false,
                            is_heredoc_delim: false,
                            was_quoted: tok.was_quoted,
                            has_non_home_dollar: tok.has_non_home_dollar,
                            has_ansic_quote: tok.has_ansic_quote,
                            has_unquoted_glob: tok.has_unquoted_glob,
                            has_unquoted_brace: tok.has_unquoted_brace,
                            has_unquoted_tilde: tok.has_unquoted_tilde,
                        };
                        apply_dir_step(seg_bases, &synth, saw_foreign, touched_ws);
                        cmd_idx += 1;
                        continue;
                    }
                    if t == "--split-string" || t.starts_with("--split-string=") {
                        *saw_foreign = true;
                        cmd_idx += 1;
                        continue;
                    }
                    if t == "--unset" {
                        cmd_idx = (cmd_idx + 2).min(cmd_tokens.len());
                        continue;
                    }
                    if t.starts_with("--") {
                        cmd_idx += 1;
                        continue;
                    }
                    if let Some(short) = t.strip_prefix('-')
                        && !short.is_empty()
                    {
                        let mut consume_next = false;
                        for (byte_idx, c) in short.char_indices() {
                            match c {
                                'S' => {
                                    *saw_foreign = true;
                                    break;
                                }
                                'C' => {
                                    let rest = &short[byte_idx + c.len_utf8()..];
                                    if !rest.is_empty() {
                                        let synth = ShellToken {
                                            text: rest.to_string(),
                                            is_redir_target: false,
                                            is_heredoc_delim: false,
                                            was_quoted: tok.was_quoted,
                                            has_non_home_dollar: tok.has_non_home_dollar,
                                            has_ansic_quote: tok.has_ansic_quote,
                                            has_unquoted_glob: tok.has_unquoted_glob,
                                            has_unquoted_brace: tok.has_unquoted_brace,
                                            has_unquoted_tilde: tok.has_unquoted_tilde,
                                        };
                                        apply_dir_step(seg_bases, &synth, saw_foreign, touched_ws);
                                    } else if let Some(&dir_tok) = cmd_tokens.get(cmd_idx + 1) {
                                        apply_dir_step(seg_bases, dir_tok, saw_foreign, touched_ws);
                                        consume_next = true;
                                    }
                                    break;
                                }
                                'u' | 'P' => {
                                    let rest = &short[byte_idx + c.len_utf8()..];
                                    if rest.is_empty() {
                                        consume_next = true;
                                    }
                                    break;
                                }
                                _ => {}
                            }
                        }
                        cmd_idx += if consume_next { 2 } else { 1 };
                        continue;
                    }
                    if t.split_once('=')
                        .is_some_and(|(l, _)| is_posix_env_var_name(l))
                    {
                        cmd_idx += 1;
                        continue;
                    }
                    break;
                }
            } else {
                break;
            }
        }
        cmd_idx
    };

    // Pass 1 (R15-H4): Compute the monotone least fixpoint of all `cd`/`pushd`/`popd` reachable
    // directories across the entire script so loops (`for ...; do cat escape.txt; cd sub; done`)
    // and POSIX functions (`f() { cat escape.txt; }; cd sub && f`) see EVERY reachable directory!
    for _ in 0..=MAX_REACHABLE_BASES {
        let prev_len = reachable_bases.len();
        let mut dir_stack: Vec<Vec<PathBuf>> = Vec::new();
        for tokens in &parsed.segments {
            if tokens.is_empty() {
                continue;
            }
            let cmd_tokens: Vec<&ShellToken> =
                tokens.iter().filter(|t| !t.is_redir_target).collect();
            let mut scratch_bases = reachable_bases.clone();
            let cmd_idx =
                parse_segment_command(&cmd_tokens, &mut scratch_bases, saw_foreign, touched_ws);
            let cmd_name = cmd_tokens.get(cmd_idx).map_or("", |t| {
                Path::new(&t.text)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(t.text.as_str())
            });
            if matches!(cmd_name, "cd" | "pushd") {
                let mut arg_idx = cmd_idx + 1;
                while arg_idx < cmd_tokens.len() {
                    let t = cmd_tokens[arg_idx].text.as_str();
                    if t == "--" {
                        arg_idx += 1;
                        break;
                    }
                    if t.starts_with('-') && t.len() > 1 {
                        arg_idx += 1;
                        continue;
                    }
                    break;
                }
                let remaining_args = cmd_tokens.len().saturating_sub(arg_idx);
                if cmd_name == "cd" && remaining_args > 1 {
                    *saw_foreign = true;
                }
                match cmd_tokens.get(arg_idx).copied() {
                    None => {
                        *saw_foreign = true;
                    }
                    Some(t) if t.text == "-" || t.text.starts_with('+') => {
                        *saw_foreign = true;
                    }
                    Some(t) => {
                        if cmd_name == "pushd" {
                            dir_stack.push(reachable_bases.clone());
                        }
                        apply_dir_step(&mut reachable_bases, t, saw_foreign, touched_ws);
                    }
                }
            } else if cmd_name == "popd" {
                if let Some(prev_bases) = dir_stack.pop() {
                    for b in prev_bases {
                        push_unique(&mut reachable_bases, b);
                    }
                    if reachable_bases.len() > MAX_REACHABLE_BASES {
                        *saw_foreign = true;
                        reachable_bases.truncate(MAX_REACHABLE_BASES);
                    }
                } else {
                    *saw_foreign = true;
                }
            }
        }
        if reachable_bases.len() == prev_len {
            break;
        }
    }

    // Pass 2: Inspect every segment's dynamic guards, wrappers, redirections, operands, and nested
    // scripts against the full fixpoint `reachable_bases`!
    for tokens in &parsed.segments {
        if tokens.is_empty() {
            continue;
        }

        for tok in tokens {
            if tok.has_ansic_quote || tok.has_non_home_dollar {
                *saw_foreign = true;
            }
            if tok
                .text
                .split_once('=')
                .is_some_and(|(lhs, _)| lhs == "CDPATH")
            {
                *saw_foreign = true;
            }
        }

        let mut cmd_tokens: Vec<&ShellToken> = Vec::with_capacity(tokens.len());
        let mut redir_tokens: Vec<&ShellToken> = Vec::new();
        for tok in tokens {
            if tok.is_redir_target {
                if !tok.is_heredoc_delim {
                    redir_tokens.push(tok);
                }
            } else {
                cmd_tokens.push(tok);
            }
        }

        let mut seg_bases = reachable_bases.clone();
        let cmd_idx = parse_segment_command(&cmd_tokens, &mut seg_bases, saw_foreign, touched_ws);

        if let Some(cmd_tok) = cmd_tokens.get(cmd_idx)
            && (cmd_tok.has_unquoted_glob || cmd_tok.has_unquoted_brace)
        {
            *saw_foreign = true;
        }
        let cmd_name = cmd_tokens.get(cmd_idx).map_or("", |t| {
            Path::new(&t.text)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(t.text.as_str())
        });

        if matches!(cmd_name, "eval" | "source" | "." | "alias" | "function") {
            *saw_foreign = true;
        } else if matches!(
            cmd_name,
            "export" | "declare" | "typeset" | "local" | "readonly"
        ) {
            if cmd_tokens[cmd_idx + 1..]
                .iter()
                .any(|t| t.text == "CDPATH" || t.text.starts_with("CDPATH="))
            {
                *saw_foreign = true;
            }
        } else if matches!(cmd_name, "git" | "make" | "gmake" | "tar" | "rsync") {
            let mut i = cmd_idx + 1;
            while i < cmd_tokens.len() {
                let tok = cmd_tokens[i];
                let t = tok.text.as_str();
                if t == "--" {
                    break;
                }
                if (t == "-C" || t == "--directory" || t == "--chdir")
                    && let Some(&next_tok) = cmd_tokens.get(i + 1)
                {
                    apply_dir_step(&mut seg_bases, next_tok, saw_foreign, touched_ws);
                    i += 2;
                    continue;
                }
                if let Some(rest) = t
                    .strip_prefix("--directory=")
                    .or_else(|| t.strip_prefix("--chdir="))
                    .filter(|s| !s.is_empty())
                {
                    let synth = ShellToken {
                        text: rest.to_string(),
                        is_redir_target: false,
                        is_heredoc_delim: false,
                        was_quoted: tok.was_quoted,
                        has_non_home_dollar: tok.has_non_home_dollar,
                        has_ansic_quote: tok.has_ansic_quote,
                        has_unquoted_glob: tok.has_unquoted_glob,
                        has_unquoted_brace: tok.has_unquoted_brace,
                        has_unquoted_tilde: tok.has_unquoted_tilde,
                    };
                    apply_dir_step(&mut seg_bases, &synth, saw_foreign, touched_ws);
                    i += 1;
                    continue;
                }
                // R15-M1: Scan combined short options (`tar -cLC r10_sub`, `make -sC r10_sub`,
                // `tar -cfC out.tar r10_sub`, or old-style bundled `tar cLC r10_sub`) for `C`!
                let short_cluster =
                    t.strip_prefix('-')
                        .filter(|s| !s.starts_with('-'))
                        .or_else(|| {
                            (cmd_name == "tar"
                                && i == cmd_idx + 1
                                && t.chars().all(|c| c.is_ascii_alphanumeric()))
                            .then_some(t)
                        });
                if let Some(short) = short_cluster
                    && let Some(c_pos) = short.find('C')
                {
                    let rest = &short[c_pos + 1..];
                    if !rest.is_empty() && cmd_name != "tar" {
                        let synth = ShellToken {
                            text: rest.to_string(),
                            is_redir_target: false,
                            is_heredoc_delim: false,
                            was_quoted: tok.was_quoted,
                            has_non_home_dollar: tok.has_non_home_dollar,
                            has_ansic_quote: tok.has_ansic_quote,
                            has_unquoted_glob: tok.has_unquoted_glob,
                            has_unquoted_brace: tok.has_unquoted_brace,
                            has_unquoted_tilde: tok.has_unquoted_tilde,
                        };
                        apply_dir_step(&mut seg_bases, &synth, saw_foreign, touched_ws);
                        i += 1;
                        continue;
                    }
                    if !rest.is_empty() {
                        let synth = ShellToken {
                            text: rest.to_string(),
                            is_redir_target: false,
                            is_heredoc_delim: false,
                            was_quoted: tok.was_quoted,
                            has_non_home_dollar: tok.has_non_home_dollar,
                            has_ansic_quote: tok.has_ansic_quote,
                            has_unquoted_glob: tok.has_unquoted_glob,
                            has_unquoted_brace: tok.has_unquoted_brace,
                            has_unquoted_tilde: tok.has_unquoted_tilde,
                        };
                        apply_dir_step(&mut seg_bases, &synth, saw_foreign, touched_ws);
                    }
                    if let Some(&arg1) = cmd_tokens.get(i + 1) {
                        apply_dir_step(&mut seg_bases, arg1, saw_foreign, touched_ws);
                    }
                    if cmd_name == "tar"
                        && short.len() > 1
                        && let Some(&arg2) = cmd_tokens.get(i + 2)
                    {
                        apply_dir_step(&mut seg_bases, arg2, saw_foreign, touched_ws);
                    }
                    i += 1;
                    continue;
                }
                i += 1;
            }
        }

        // Resolve redirection targets against the full fixpoint `seg_bases`.
        for redir_tok in &redir_tokens {
            for base in &seg_bases {
                inspect_single_path_candidate(
                    &redir_tok.text,
                    redir_tok,
                    base,
                    home_dir.as_deref(),
                    canon_ws,
                    expanded_mounts,
                    saw_foreign,
                    touched_ws,
                    shell_ws_files,
                );
            }
        }

        // Inspect EVERY command/argument token against EVERY reachable base in `seg_bases`!
        for raw_tok in &cmd_tokens {
            for seg_base in &seg_bases {
                let mut candidates = Vec::new();
                push_shell_token_candidates(&raw_tok.text, seg_base, &mut candidates);
                for candidate_str in candidates {
                    inspect_single_path_candidate(
                        &candidate_str,
                        raw_tok,
                        seg_base,
                        home_dir.as_deref(),
                        canon_ws,
                        expanded_mounts,
                        saw_foreign,
                        touched_ws,
                        shell_ws_files,
                    );
                }

                // R15-H1: Require real on-disk `symlink_metadata` for BOTH absolute and relative
                // `is_clean_ws_path` exemptions, and fail closed (`*saw_foreign = true`) when
                // nested script recursion exceeds `depth >= 2`!
                if raw_tok.text.chars().any(|c| {
                    c.is_whitespace() || matches!(c, '|' | '&' | ';' | '(' | ')' | '<' | '>' | '\n')
                }) {
                    let raw_path = Path::new(&raw_tok.text);
                    let is_clean_ws_path = (raw_path.is_absolute()
                        && std::fs::symlink_metadata(raw_path).is_ok()
                        && fc_core::is_path_owned_by_workspace(
                            &resolve_path_kernel_like(seg_base, raw_path),
                            canon_ws,
                            expanded_mounts,
                        ))
                        || (!raw_path.is_absolute()
                            && std::fs::symlink_metadata(seg_base.join(raw_path)).is_ok()
                            && fc_core::is_path_owned_by_workspace(
                                &resolve_path_kernel_like(seg_base, raw_path),
                                canon_ws,
                                expanded_mounts,
                            ));
                    if !is_clean_ws_path {
                        if depth >= 2 {
                            *saw_foreign = true;
                        } else {
                            inspect_shell_command_segments(
                                &raw_tok.text,
                                seg_base,
                                canon_ws,
                                expanded_mounts,
                                depth + 1,
                                saw_foreign,
                                touched_ws,
                                shell_ws_files,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Checks tool arguments (file paths AND shell command strings) against `workspace_root` with
/// authoritative workspace-ownership containment ([`fc_core::is_path_owned_by_workspace`]),
/// preserving explicit payload execution directories verbatim while falling back to the actual
/// CLI/hook `invocation_cwd` only when omitted (R9-C3 + R10-C3), nested workspace boundaries
/// (R9-C4 + R10-C4), sound reachable-directory shell containment & arbitrary combined short
/// options (R9-C2 + R10-C2), `=`-containing filenames (R8-C2), tool-specific `workdir` (R8-C3),
/// and whitespace-only filenames (R8-H1).
pub(in crate::hooks) fn inspect_tool_workspace_paths(
    workspace_root: &Path,
    invocation_cwd: &Path,
    raw_cwd: Option<&Path>,
    tool_args: &Value,
    multi_workspace_roots: Option<&[PathBuf]>,
    expanded_mounts: &[PathBuf],
) -> WorkspaceToolPaths {
    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let canon_ws =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    // R9-C3 + R10-C3: Preserve explicit payload execution directory verbatim (NEVER overriding
    // explicit `cwd: "/A"` with `invocation_cwd = "/A/sub"`!), falling back to `invocation_cwd`
    // only when payload omits `cwd`!
    let base_from_invocation = if invocation_cwd == workspace_root || invocation_cwd == canon_ws {
        canon_ws.clone()
    } else {
        resolve_path_kernel_like(&canon_ws, invocation_cwd)
    };
    let payload_base = match raw_cwd {
        None => base_from_invocation.clone(),
        Some(c) if c == invocation_cwd => base_from_invocation.clone(),
        Some(c) if c == workspace_root || c == canon_ws => canon_ws.clone(),
        Some(c) => resolve_path_kernel_like(&base_from_invocation, c),
    };
    let tool_wd = extract_tool_workdir(tool_args);
    let effective_base = tool_wd.as_deref().map_or_else(
        || payload_base.clone(),
        |wd| resolve_path_kernel_like(&payload_base, wd),
    );
    // R9-C4: Enforce full workspace ownership (including nested child workspace boundaries!).
    let cwd_is_foreign =
        !fc_core::is_path_owned_by_workspace(&effective_base, &canon_ws, expanded_mounts);

    let mut in_workspace = Vec::new();
    let mut shell_in_workspace_files = Vec::new();
    // R8-C3 + R9-C3 + R9-C4: Any foreign execution directory (`tool_input.workdir`, payload `cwd`,
    // or foreign `invocation_cwd`) IMMEDIATELY establishes foreign activity even for pathless tools!
    let mut saw_foreign_path = cwd_is_foreign;
    let mut touched_workspace_via_cmd = false;

    for raw in raw_paths {
        match relativize_to_workspace_checked(
            &canon_ws,
            &effective_base,
            cwd_is_foreign,
            &raw,
            expanded_mounts,
        ) {
            Some(rel) => {
                if !rel.is_empty() && !in_workspace.contains(&rel) {
                    in_workspace.push(rel);
                }
            }
            None => {
                saw_foreign_path = true;
            }
        }
    }

    if let Some(cmd_str) = extract_cmd_string_from_args(tool_args) {
        if cwd_is_foreign {
            saw_foreign_path = true;
        }
        let ws_raw_s = workspace_root.to_string_lossy();
        let ws_canon_s = canon_ws.to_string_lossy();
        if (!ws_raw_s.is_empty() && cmd_str.contains(ws_raw_s.as_ref()))
            || (!ws_canon_s.is_empty() && cmd_str.contains(ws_canon_s.as_ref()))
        {
            touched_workspace_via_cmd = true;
        }
        if let Some(roots) = multi_workspace_roots {
            for other in roots {
                let canon_other = fs::canonicalize(other).unwrap_or_else(|_| other.clone());
                if canon_other == canon_ws {
                    continue;
                }
                let other_raw_s = other.to_string_lossy();
                let other_canon_s = canon_other.to_string_lossy();
                if (!other_raw_s.is_empty() && cmd_str.contains(other_raw_s.as_ref()))
                    || (!other_canon_s.is_empty() && cmd_str.contains(other_canon_s.as_ref()))
                {
                    saw_foreign_path = true;
                }
            }
        }
        inspect_shell_command_segments(
            &cmd_str,
            &effective_base,
            &canon_ws,
            expanded_mounts,
            0,
            &mut saw_foreign_path,
            &mut touched_workspace_via_cmd,
            &mut shell_in_workspace_files,
        );
    }

    WorkspaceToolPaths {
        in_workspace,
        shell_in_workspace_files,
        saw_foreign_path,
        touched_workspace_via_cmd,
    }
}

/// Resolves the canonical Git common directory for a verified Git checkout root:
/// - Main checkout (`<root>/.git` is a directory): returns canonical `<root>/.git`.
/// - Linked worktree (`<root>/.git` is a regular file): delegates to shared reciprocal
///   [`fc_core::resolve_verified_git_worktree_common_dir`].
pub(in crate::hooks) fn resolve_verified_checkout_common_dir(
    checkout_root: &Path,
) -> Option<PathBuf> {
    let canon_root = fs::canonicalize(checkout_root).ok()?;
    let dot_git = canon_root.join(".git");
    if dot_git.is_dir() {
        return fs::canonicalize(&dot_git).ok();
    }
    fc_core::resolve_verified_git_worktree_common_dir(&canon_root)
}

/// Resolves file paths in `tool_args` that belong to a reciprocally verified sibling Git worktree
/// (or main repo checkout when running inside a linked worktree) sharing the same `git-common-dir`
/// as `workspace_root`, returning `(worktree_root, repo_relative_path)` pairs without affecting
/// `saw_foreign_path` disclosure isolation for remote mounts.
pub(in crate::hooks) fn resolve_sibling_worktree_paths(
    workspace_root: &Path,
    invocation_cwd: &Path,
    raw_cwd: Option<&Path>,
    tool_args: &Value,
    expanded_mounts: &[PathBuf],
) -> Vec<(PathBuf, String)> {
    let Some(ws_common_dir) = resolve_verified_checkout_common_dir(workspace_root) else {
        return Vec::new();
    };
    let canon_ws =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let base_from_invocation = if invocation_cwd == workspace_root || invocation_cwd == canon_ws {
        canon_ws.clone()
    } else {
        resolve_path_kernel_like(&canon_ws, invocation_cwd)
    };
    let payload_base = match raw_cwd {
        None => base_from_invocation.clone(),
        Some(c) if c == invocation_cwd => base_from_invocation.clone(),
        Some(c) if c == workspace_root || c == canon_ws => canon_ws.clone(),
        Some(c) => resolve_path_kernel_like(&base_from_invocation, c),
    };
    let tool_wd = extract_tool_workdir(tool_args);
    let effective_base = tool_wd.as_deref().map_or_else(
        || payload_base.clone(),
        |wd| resolve_path_kernel_like(&payload_base, wd),
    );

    let mut raw_paths = Vec::new();
    collect_raw_paths(tool_args, &mut raw_paths);

    let mut out = Vec::new();
    for raw in raw_paths {
        let resolved = resolve_path_kernel_like(&effective_base, Path::new(&raw));
        if fc_core::is_path_owned_by_workspace(&resolved, &canon_ws, expanded_mounts) {
            continue;
        }
        let Some(wt_root) = resolved
            .ancestors()
            .find(|anc| anc.join(".git").exists())
            .map(Path::to_path_buf)
        else {
            continue;
        };
        let canon_wt_root = fs::canonicalize(&wt_root).unwrap_or(wt_root);
        if canon_wt_root == canon_ws {
            continue;
        }
        if !fc_core::is_path_owned_by_workspace(&resolved, &canon_wt_root, expanded_mounts) {
            continue;
        }
        let is_same_repo_checkout = if canon_wt_root.join(".git").is_dir() {
            fs::canonicalize(canon_wt_root.join(".git")).ok().as_deref()
                == Some(ws_common_dir.as_path())
        } else {
            fc_core::is_verified_linked_worktree_of(&canon_wt_root, &ws_common_dir)
        };
        if !is_same_repo_checkout {
            continue;
        }
        if let Ok(stripped) = resolved.strip_prefix(&canon_wt_root) {
            let rel = normalize_rel_path(&stripped.to_string_lossy());
            if !rel.is_empty() && !out.iter().any(|(r, p)| r == &canon_wt_root && p == &rel) {
                out.push((canon_wt_root, rel));
            }
        }
    }
    out
}

/// Returns `Some(rel_path)` iff `candidate` resolves strictly inside `canon_ws` AND is owned by
/// `canon_ws` (not inside any nested child workspace) AFTER expanding all `..` segments and
/// symlinks with zero whitespace trimming on structured path arguments (R6-C2 + R7-C2 + R7-H5 +
/// R8-H1 + R9-C4).
pub(in crate::hooks) fn relativize_to_workspace_checked(
    canon_ws: &Path,
    effective_base: &Path,
    cwd_is_foreign: bool,
    candidate: &str,
    expanded_mounts: &[PathBuf],
) -> Option<String> {
    let p = Path::new(candidate);
    if !p.is_absolute() && cwd_is_foreign {
        return None;
    }

    let resolved = resolve_path_kernel_like(effective_base, p);
    if !fc_core::is_path_owned_by_workspace(&resolved, canon_ws, expanded_mounts) {
        return None;
    }
    if let Ok(stripped) = resolved.strip_prefix(canon_ws) {
        return Some(normalize_rel_path(&stripped.to_string_lossy()));
    }

    None
}

pub(in crate::hooks) fn collect_raw_paths(val: &Value, out: &mut Vec<String>) {
    let _ = visit_raw_tool_paths(val, &mut |p| {
        out.push(p.to_string());
        false
    });
}
