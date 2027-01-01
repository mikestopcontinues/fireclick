use super::canonicalize_cooldown_provider;

fn is_shell_env_assignment(tok: &str) -> bool {
    let Some((lhs, _)) = tok.split_once('=') else {
        return false;
    };
    let mut chars = lhs.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_leading_shell_redirection(tok: &str) -> Option<bool> {
    // Returns Some(needs_separate_target_token) when `tok` is a leading shell redirection like
    // `<file`, `<`, `2>/dev/null`, `2>`, `&>file`, `2>&1`.
    let rest = tok.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.starts_with('&') && rest.len() >= 2 && rest.as_bytes()[1] == b'>' {
        let after = rest[2..].trim_start_matches('>');
        return Some(after.is_empty());
    }
    if rest.starts_with('<') || rest.starts_with('>') {
        let after = rest
            .trim_start_matches(['<', '>'])
            .trim_start_matches(['&', '|', '-']);
        return Some(after.is_empty());
    }
    None
}

struct ShellToken {
    text: String,
    quoted: bool,
}

fn next_char_skipping_line_continuations(chars: &[char], mut idx: usize) -> Option<char> {
    while idx + 1 < chars.len() && chars[idx] == '\\' && chars[idx + 1] == '\n' {
        idx += 2;
    }
    chars.get(idx).copied()
}

fn line_has_unescaped_command_substitution(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if matches!(next, '$' | '`' | '\\' | '\n') {
                i += 2;
                continue;
            }
        }
        if ch == '`' || (ch == '$' && chars.get(i + 1) == Some(&'(')) {
            return true;
        }
        i += 1;
    }
    false
}

fn extract_heredoc_delimiter(tokens: &[ShellToken]) -> Option<(String, bool, bool)> {
    for (idx, tok) in tokens.iter().enumerate() {
        let Some(after_ll) = tok.text.strip_prefix("<<") else {
            continue;
        };
        if after_ll.starts_with('<') {
            // Here-string `<<<`, not a multi-line heredoc.
            continue;
        }
        let (strip_tabs, rest) = match after_ll.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, after_ll),
        };
        let (raw_delim, is_quoted) = if rest.is_empty() {
            tokens
                .get(idx + 1)
                .map_or(("", false), |t| (t.text.as_str(), t.quoted))
        } else {
            (rest, tok.quoted)
        };
        let delim = raw_delim.trim_matches(['\'', '"', '\\']);
        if !delim.is_empty() {
            return Some((delim.to_string(), strip_tabs, is_quoted));
        }
    }
    None
}

/// Parses a shell command line into top-level command segments while tracking unquoted control
/// operators and respecting single/double quotes, backslash escapes, `#` comments, and heredocs.
/// Returns `None` if any unquoted pipeline (`|`, `|&`), process substitution (`<(...)`, `>(...)`,
/// `=(...)`), unescaped command/arithmetic substitution (`$(...)`, `$((...))`, `` `...` `` outside
/// single quotes or inside an unquoted heredoc), compound/background operator (`;`, `&&`, `||`,
/// single `&`, `&&&`), or unclosed quote is present so pipelines, subshells, and compound shell
/// lines can never misattribute an unrelated failure to a provider CLI.
fn parse_shell_command_segments(cmd: &str) -> Option<Vec<Vec<String>>> {
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut cur_seg: Vec<ShellToken> = Vec::new();
    let mut cur_tok = String::new();
    let mut in_tok = false;
    let mut cur_tok_quoted = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut pending_heredoc: Option<(String, bool, bool)> = None;
    let mut skipping_heredoc: Option<(String, bool, bool)> = None;
    let mut heredoc_line = String::new();

    let flush_tok = |cur_seg: &mut Vec<ShellToken>,
                     cur_tok: &mut String,
                     in_tok: &mut bool,
                     cur_tok_quoted: &mut bool| {
        if *in_tok {
            cur_seg.push(ShellToken {
                text: std::mem::take(cur_tok),
                quoted: *cur_tok_quoted,
            });
            *in_tok = false;
            *cur_tok_quoted = false;
        }
    };
    let flush_seg = |segments: &mut Vec<Vec<String>>, cur_seg: &mut Vec<ShellToken>| {
        if !cur_seg.is_empty() {
            segments.push(
                std::mem::take(cur_seg)
                    .into_iter()
                    .map(|t| t.text)
                    .collect(),
            );
        }
    };

    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if let Some((ref delim, strip_tabs, is_quoted)) = skipping_heredoc {
            if ch == '\n' {
                let candidate = if strip_tabs {
                    heredoc_line.trim_start_matches('\t')
                } else {
                    heredoc_line.as_str()
                };
                if candidate.trim_end_matches('\r') == delim {
                    skipping_heredoc = None;
                } else if !is_quoted && line_has_unescaped_command_substitution(&heredoc_line) {
                    return None;
                }
                heredoc_line.clear();
            } else {
                heredoc_line.push(ch);
            }
            i += 1;
            continue;
        }

        if escaped {
            cur_tok.push(ch);
            in_tok = true;
            cur_tok_quoted = true;
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur_tok.push(ch);
            }
            i += 1;
            continue;
        }
        if in_double {
            if ch == '\\' && i + 1 < chars.len() {
                let next = chars[i + 1];
                if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                    if next != '\n' {
                        cur_tok.push(next);
                    }
                    i += 2;
                    continue;
                }
            }
            if ch == '`'
                || (ch == '$' && next_char_skipping_line_continuations(&chars, i + 1) == Some('('))
            {
                // Reject unescaped command/arithmetic substitution (`$(...)`, `$((...))`, `` `...` ``)
                // inside double quotes because bash/zsh execute the subshell before invoking the
                // outer CLI and its stderr/stdout can poison provider cooldown attribution.
                return None;
            }
            if ch == '"' {
                in_double = false;
            } else {
                cur_tok.push(ch);
            }
            i += 1;
            continue;
        }

        match ch {
            '\\' => {
                if chars.get(i + 1) == Some(&'\n') {
                    // Unquoted backslash-newline is a shell line continuation, not a separator.
                    i += 2;
                } else {
                    escaped = true;
                    i += 1;
                }
            }
            '\'' => {
                in_single = true;
                in_tok = true;
                cur_tok_quoted = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                in_tok = true;
                cur_tok_quoted = true;
                i += 1;
            }
            '`' | ';' => {
                // Reject unescaped backtick command substitution and any unquoted semicolon
                // (compound multi-command line).
                return None;
            }
            '$' if next_char_skipping_line_continuations(&chars, i + 1) == Some('(') => {
                // Reject unescaped POSIX command substitution `$(...)` and arithmetic `$((...))`.
                return None;
            }
            '#' if !in_tok => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '\n' => {
                flush_tok(&mut cur_seg, &mut cur_tok, &mut in_tok, &mut cur_tok_quoted);
                if pending_heredoc.is_none() {
                    pending_heredoc = extract_heredoc_delimiter(&cur_seg);
                }
                flush_seg(&mut segments, &mut cur_seg);
                if let Some(hd) = pending_heredoc.take() {
                    skipping_heredoc = Some(hd);
                    heredoc_line.clear();
                }
                i += 1;
            }
            '|' => {
                if cur_tok.ends_with('>') && !cur_tok.ends_with(">>") {
                    // POSIX clobber redirection (`>|`), not a pipeline.
                    cur_tok.push(ch);
                    in_tok = true;
                    i += 1;
                } else {
                    // Reject ALL pipelines (`|`, `|&`) and logical OR (`||`) chains so upstream
                    // or downstream pipeline stage failures can never poison a provider cooldown.
                    return None;
                }
            }
            '&' => {
                let is_redir_rhs = cur_tok.ends_with('>') || cur_tok.ends_with('<');
                let is_redir_lhs = !in_tok && chars.get(i + 1) == Some(&'>');
                if is_redir_rhs || is_redir_lhs {
                    cur_tok.push(ch);
                    in_tok = true;
                    i += 1;
                } else {
                    // Reject `&&` compound chains, single `&` background operators, and malformed `&&&`.
                    return None;
                }
            }
            '(' if cur_tok.ends_with('<') || cur_tok.ends_with('>') || cur_tok == "=" => {
                // Reject process substitution (`<(...)` / `>(...)` / zsh `=(...)`), which executes
                // another command concurrently like a pipeline.
                return None;
            }
            ' ' | '\t' | '\r' => {
                flush_tok(&mut cur_seg, &mut cur_tok, &mut in_tok, &mut cur_tok_quoted);
                i += 1;
            }
            '(' | '{' if !in_tok && cur_seg.is_empty() => {
                i += 1;
            }
            ')' | '}' if !in_tok => {
                flush_tok(&mut cur_seg, &mut cur_tok, &mut in_tok, &mut cur_tok_quoted);
                i += 1;
            }
            _ => {
                cur_tok.push(ch);
                in_tok = true;
                i += 1;
            }
        }
    }
    if let Some((ref delim, strip_tabs, is_quoted)) = skipping_heredoc {
        let candidate = if strip_tabs {
            heredoc_line.trim_start_matches('\t')
        } else {
            heredoc_line.as_str()
        };
        if candidate.trim_end_matches('\r') != delim
            && !is_quoted
            && line_has_unescaped_command_substitution(&heredoc_line)
        {
            return None;
        }
    }
    if in_single || in_double {
        return None;
    }
    flush_tok(&mut cur_seg, &mut cur_tok, &mut in_tok, &mut cur_tok_quoted);
    flush_seg(&mut segments, &mut cur_seg);
    Some(segments)
}

fn is_provider_probe_args(args: &[String]) -> bool {
    let mut non_redir_args: Vec<&str> = Vec::new();
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            break;
        }
        if let Some(needs_target) = is_leading_shell_redirection(tok) {
            idx += if needs_target { 2 } else { 1 };
            continue;
        }
        non_redir_args.push(tok);
        idx += 1;
    }
    if non_redir_args.is_empty() {
        return false;
    }
    if non_redir_args
        .iter()
        .any(|&a| matches!(a, "--version" | "-V" | "--help" | "-h"))
    {
        return true;
    }
    if non_redir_args.len() == 1 && non_redir_args[0] == "-v" {
        return true;
    }
    matches!(non_redir_args[0], "help" | "version")
}

fn provider_cli_from_single_segment(seg: &[String]) -> Option<String> {
    let mut idx = 0usize;
    while idx < seg.len() {
        let tok = seg[idx].trim_start_matches('(').trim_end_matches(')');
        if tok.is_empty() || tok == "!" || is_shell_env_assignment(tok) {
            idx += 1;
            continue;
        }
        if let Some(needs_target) = is_leading_shell_redirection(tok) {
            idx += if needs_target { 2 } else { 1 };
            continue;
        }
        let lower_tok = tok.to_ascii_lowercase();
        let raw_base = lower_tok.rsplit('/').next().unwrap_or(&lower_tok);
        let base = raw_base.strip_suffix(".exe").unwrap_or(raw_base);

        if base == "env" {
            idx += 1;
            while idx < seg.len() {
                let arg = seg[idx].as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if matches!(arg, "-u" | "-C" | "-S" | "--unset" | "--chdir") {
                    idx += 2;
                    continue;
                }
                if arg.starts_with('-') || is_shell_env_assignment(arg) {
                    idx += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        if base == "timeout" {
            idx += 1;
            while idx < seg.len() {
                let arg = seg[idx].as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if matches!(arg, "-k" | "-s" | "--kill-after" | "--signal") {
                    idx += 2;
                    continue;
                }
                if arg.starts_with('-') {
                    idx += 1;
                    continue;
                }
                // Consume the positional duration argument (e.g., `60`, `120s`, `5m`).
                idx += 1;
                break;
            }
            continue;
        }
        if matches!(base, "nohup" | "exec" | "command" | "time") {
            idx += 1;
            if matches!(base, "command" | "time")
                && seg.get(idx).is_some_and(|a| a.starts_with('-'))
            {
                idx += 1;
            }
            continue;
        }

        let cli = match base {
            "claude" | "claude-code" => "claude",
            "codex" => "codex",
            "grok" => "grok",
            "pi" => "pi",
            "opencode" => "opencode",
            "agy" | "antigravity" => "agy",
            _ => return None,
        };
        if is_provider_probe_args(&seg[idx + 1..]) {
            return None;
        }
        return Some(cli.to_string());
    }
    None
}

fn infer_provider_cli_and_segment(cmd: &str) -> Option<(String, Vec<String>)> {
    let mut segments = parse_shell_command_segments(cmd)?;
    // Require a single direct command segment (no pipelines, no compound chains, no multi-line
    // command scripts) so exit codes and stderr/stdout are unambiguously attributable to the
    // invoked provider CLI itself.
    if segments.len() != 1 {
        return None;
    }
    let seg = segments.pop()?;
    let cli = provider_cli_from_single_segment(&seg)?;
    Some((cli, seg))
}

fn unit_word_end(s: &str, prefix_len: usize) -> bool {
    s.get(prefix_len..)
        .and_then(|rest| rest.chars().next())
        .is_none_or(|c| !c.is_ascii_alphabetic())
}

fn parse_relative_duration_multiplier(unit_rest: &str) -> Option<u64> {
    if unit_rest.starts_with("month") {
        // Months must never be confused with short `"m"` (minutes).
        return None;
    }
    if unit_rest.starts_with("day") || (unit_rest.starts_with('d') && unit_word_end(unit_rest, 1)) {
        return Some(86_400);
    }
    if unit_rest.starts_with("hour")
        || unit_rest.starts_with("hr")
        || (unit_rest.starts_with('h') && unit_word_end(unit_rest, 1))
    {
        return Some(3_600);
    }
    if unit_rest.starts_with("min") || (unit_rest.starts_with('m') && unit_word_end(unit_rest, 1)) {
        return Some(60);
    }
    if unit_rest.starts_with("sec") || (unit_rest.starts_with('s') && unit_word_end(unit_rest, 1)) {
        return Some(1);
    }
    None
}

fn parse_month_name(token: &str) -> Option<i8> {
    match token {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

pub(super) fn parse_absolute_reset_epoch(rest: &str, now_unix: u64) -> Option<u64> {
    let trimmed = rest.trim_start().trim_start_matches(['(', '[', '"', '\'']);
    let now_ts = jiff::Timestamp::from_second(i64::try_from(now_unix).ok()?).ok()?;
    let now_date = now_ts.to_zoned(jiff::tz::TimeZone::UTC).date();

    // 1. ISO-8601 / RFC-3339 timestamp or `YYYY-MM-DD` date token.
    let first_tok: String = trimmed
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, ',' | ';' | ')' | ']' | '"' | '\''))
        .collect();
    let clean_iso = first_tok.trim_end_matches('.');
    if clean_iso.len() >= 10
        && clean_iso.as_bytes().get(4) == Some(&b'-')
        && clean_iso.as_bytes().get(7) == Some(&b'-')
    {
        if let Ok(ts) = clean_iso.parse::<jiff::Timestamp>() {
            return u64::try_from(ts.as_second()).ok();
        }
        if let Some(date_prefix) = clean_iso.get(..10)
            && let Ok(date) = date_prefix.parse::<jiff::civil::Date>()
            && let Ok(ts) = date
                .at(0, 0, 0, 0)
                .to_zoned(jiff::tz::TimeZone::UTC)
                .map(|z| z.timestamp())
        {
            return u64::try_from(ts.as_second()).ok();
        }
    }

    // 2. Month-name date: `jan 5`, `january 5`, `jan 5, 2027`, `jan 5th`.
    let mut parts = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '"' | '\''))
        .filter(|s| !s.is_empty());
    let month_tok = parts.next()?.trim_end_matches('.');
    let month = parse_month_name(month_tok)?;
    let day_raw = parts
        .next()?
        .trim_end_matches('.')
        .trim_end_matches("st")
        .trim_end_matches("nd")
        .trim_end_matches("rd")
        .trim_end_matches("th");
    let day = day_raw.parse::<i8>().ok()?;
    let explicit_year = parts.next().and_then(|tok| {
        let digits = tok.trim_end_matches('.');
        (digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()))
            .then(|| digits.parse::<i16>().ok())
            .flatten()
    });
    let year = explicit_year.unwrap_or(now_date.year());
    let mut date = jiff::civil::Date::new(year, month, day).ok()?;
    if explicit_year.is_none() && date < now_date {
        date = jiff::civil::Date::new(year.saturating_add(1), month, day).ok()?;
    }
    let ts = date
        .at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .ok()?
        .timestamp();
    u64::try_from(ts.as_second()).ok()
}

pub(super) fn extract_retry_after_secs_at(lower: &str, now_unix: u64) -> Option<u64> {
    const MAX_RELATIVE_TTL_SECS: u64 = 604_800;
    const MIN_ABSOLUTE_TTL_SECS: u64 = 60;
    const MAX_ABSOLUTE_TTL_SECS: u64 = 30 * 86_400;

    // Pattern 1: `retry-after: 120` or `retry after 120s` / `retry after 120 seconds`
    for marker in ["retry-after:", "retry-after ", "retry after "] {
        if let Some(idx) = lower.find(marker) {
            let rest = lower[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(val) = digits.parse::<u64>()
                && val > 0
            {
                let unit_rest = rest[digits.len()..].trim_start();
                if unit_rest.starts_with("month") {
                    continue;
                }
                let mult = parse_relative_duration_multiplier(unit_rest).unwrap_or(1);
                return Some(val.saturating_mul(mult).min(MAX_RELATIVE_TTL_SECS));
            }
        }
    }
    // Pattern 2: `try again in 45 minutes` / `try again in 2 hours` / `resets in 30m`
    for marker in ["try again in ", "retry in ", "resets in ", "reset in "] {
        if let Some(idx) = lower.find(marker) {
            let rest = lower[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(val) = digits.parse::<u64>()
                && val > 0
            {
                let unit_rest = rest[digits.len()..].trim_start();
                let Some(mult) = parse_relative_duration_multiplier(unit_rest) else {
                    continue;
                };
                return Some(val.saturating_mul(mult).min(MAX_RELATIVE_TTL_SECS));
            }
        }
    }
    // Pattern 3: absolute reset dates/timestamps (`until Jan 5`, `until 2026-01-05`, RFC-3339).
    for marker in [
        "until ",
        "resets at ",
        "reset at ",
        "resets on ",
        "reset on ",
        "try again on ",
        "try again after ",
    ] {
        let mut search_from = 0usize;
        while let Some(rel_idx) = lower[search_from..].find(marker) {
            let abs_start = search_from + rel_idx + marker.len();
            if let Some(target_unix) = parse_absolute_reset_epoch(&lower[abs_start..], now_unix)
                && target_unix > now_unix
            {
                let delta = target_unix.saturating_sub(now_unix);
                return Some(delta.clamp(MIN_ABSOLUTE_TTL_SECS, MAX_ABSOLUTE_TTL_SECS));
            }
            search_from = abs_start;
        }
    }
    None
}

fn extract_retry_after_secs(lower: &str) -> Option<u64> {
    let now_unix = u64::try_from(jiff::Timestamp::now().as_second().max(0)).unwrap_or(0);
    extract_retry_after_secs_at(lower, now_unix)
}

fn has_shell_launcher_prefix(line_lower: &str) -> bool {
    let trimmed = line_lower.trim_start();
    let Some((prefix, _rest)) = trimmed.split_once(':') else {
        return false;
    };
    let prefix = prefix.trim();
    if prefix.is_empty() || prefix.contains(char::is_whitespace) {
        return false;
    }
    let base = prefix
        .rsplit('/')
        .next()
        .unwrap_or(prefix)
        .trim_start_matches('-');
    matches!(
        base,
        "cd" | "sh" | "zsh" | "bash" | "dash" | "fish" | "ksh" | "ash" | "env" | "timeout" | "exec"
    )
}

fn is_shell_launcher_error_line(line_lower: &str) -> bool {
    has_shell_launcher_prefix(line_lower)
        && (line_lower.contains("no such file or directory")
            || line_lower.contains("not a directory")
            || line_lower.contains("command not found")
            || line_lower.contains(": not found")
            || line_lower.contains("permission denied")
            || line_lower.contains("can't cd to")
            || line_lower.contains("cannot cd to")
            || line_lower.contains("cannot change directory")
            || line_lower.contains("is a directory")
            || line_lower.contains("exec format error"))
}

fn is_cli_usage_error_line(line_lower: &str) -> bool {
    let trimmed = line_lower.trim_start();
    if trimmed.starts_with("usage:") {
        return true;
    }
    [
        "unknown flag",
        "unknown option",
        "unknown argument",
        "unrecognized option",
        "unrecognized flag",
        "unrecognized argument",
        "unrecognized subcommand",
        "invalid option",
        "invalid flag",
        "unexpected argument",
        "unknown command",
        "unknown subcommand",
        "for more information, try '--help'",
        "for more information try --help",
        "usage: codex",
        "usage: claude",
        "usage: grok",
        "usage: pi",
        "usage: opencode",
        "usage: agy",
    ]
    .iter()
    .any(|marker| line_lower.contains(marker))
}

fn collapse_ascii_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !out.is_empty() && !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

struct CommandEchoGuard {
    cmd_lower: String,
    cmd_collapsed: String,
    parsed_cmd_lower: String,
    parsed_cmd_collapsed: String,
}

impl CommandEchoGuard {
    fn new(cmd: &str, segment: &[String]) -> Self {
        let cmd_lower = cmd.to_ascii_lowercase();
        let cmd_collapsed = collapse_ascii_whitespace(&cmd_lower);
        let parsed_cmd_lower = segment.join(" ").to_ascii_lowercase();
        let parsed_cmd_collapsed = collapse_ascii_whitespace(&parsed_cmd_lower);
        Self {
            cmd_lower,
            cmd_collapsed,
            parsed_cmd_lower,
            parsed_cmd_collapsed,
        }
    }

    fn contains_phrase(&self, phrase: &str) -> bool {
        self.cmd_lower.contains(phrase)
            || self.cmd_collapsed.contains(phrase)
            || self.parsed_cmd_lower.contains(phrase)
            || self.parsed_cmd_collapsed.contains(phrase)
    }
}

fn match_unescaped_provider_phrase(
    filtered_output: &str,
    echo_guard: &CommandEchoGuard,
    phrases: &[&str],
) -> bool {
    phrases
        .iter()
        .any(|&phrase| filtered_output.contains(phrase) && !echo_guard.contains_phrase(phrase))
}

fn extract_cli_provider_flag(segment: &[String]) -> Option<String> {
    let mut i = 1usize;
    while i < segment.len() {
        let arg = segment[i].as_str();
        if arg == "--" {
            break;
        }
        if arg == "--provider" {
            return segment.get(i + 1).cloned();
        }
        if let Some(rest) = arg.strip_prefix("--provider=")
            && !rest.is_empty()
        {
            return Some(rest.to_string());
        }
        i += 1;
    }
    None
}

fn extract_cli_model_flag(segment: &[String]) -> Option<String> {
    let mut i = 1usize;
    while i < segment.len() {
        let arg = segment[i].as_str();
        if arg == "--" {
            break;
        }
        if matches!(arg, "--model" | "-m") {
            return segment.get(i + 1).cloned();
        }
        if let Some(rest) = arg
            .strip_prefix("--model=")
            .or_else(|| arg.strip_prefix("-m="))
            && !rest.is_empty()
        {
            return Some(rest.to_string());
        }
        i += 1;
    }
    None
}

/// Detects provider subscription, billing, auth, quota, or rate-limit failures from CLI output.
/// Only triggers when `cmd` itself actually invokes a known provider CLI executable so ordinary
/// commands (`cat`, `git diff`, `rg`, `echo`) printing error text can never trip a cooldown.
/// For multi-provider CLIs (`pi`, `opencode`) invoking `--provider <p>` or `--model <provider>/<id>`,
/// scopes cooldowns to `"openrouter"` (or `"<cli>:openrouter"` for auth errors) / `"<cli>:<provider>"`
/// so a failing single provider never cools unrelated providers on the same CLI.
/// Returns `Some((cooldown_key, reason, optional_retry_after_secs))` when a cooldown should trigger.
pub fn detect_provider_failure_from_output(
    cmd: &str,
    output: &str,
) -> Option<(String, String, Option<u64>)> {
    if output.trim().is_empty() {
        return None;
    }
    let (cli, segment) = infer_provider_cli_and_segment(cmd)?;
    let explicit_multi_provider = if matches!(cli.as_str(), "pi" | "opencode") {
        extract_cli_provider_flag(&segment)
            .map(|p| canonicalize_cooldown_provider(&p))
            .filter(|p| !p.is_empty())
            .or_else(|| {
                extract_cli_model_flag(&segment).and_then(|model_arg| {
                    let trimmed = model_arg.trim().to_ascii_lowercase();
                    trimmed
                        .split_once('/')
                        .map(|(p, _)| canonicalize_cooldown_provider(p))
                        .filter(|p| !p.is_empty())
                })
            })
    } else {
        None
    };
    let cooldown_key_for_reason = |reason: &str| -> String {
        match explicit_multi_provider.as_deref() {
            Some("openrouter") => {
                // Scope auth errors to the specific CLI (`pi:openrouter` / `opencode:openrouter`)
                // so a bad key in one CLI never cools another CLI's valid key; billing/quota/429
                // apply to the shared OpenRouter account.
                if reason == "auth" {
                    format!("{cli}:openrouter")
                } else {
                    "openrouter".to_string()
                }
            }
            Some(prov) => format!("{cli}:{prov}"),
            None => cli.clone(),
        }
    };
    // Defense-in-depth: ignore pure shell launcher path/exec diagnostic lines and CLI usage/flag
    // parse errors so unrelated diagnostics or echoed CLI arguments mentioning a failure keyword
    // cannot trip a provider cooldown.
    let lower: String = output
        .lines()
        .map(str::to_ascii_lowercase)
        .filter(|line| !is_shell_launcher_error_line(line) && !is_cli_usage_error_line(line))
        .collect::<Vec<_>>()
        .join("\n");
    if lower.trim().is_empty() {
        return None;
    }
    let echo_guard = CommandEchoGuard::new(cmd, &segment);
    let retry_after = extract_retry_after_secs(&lower);

    let is_subscription =
        match_unescaped_provider_phrase(
            &lower,
            &echo_guard,
            &[
                "can't use your claude subscription",
                "cannot use your claude subscription",
                "plan has ended",
                "subscription has ended",
                "subscription expired",
            ],
        ) || (match_unescaped_provider_phrase(&lower, &echo_guard, &["claude subscription"])
            && (lower.contains("ended")
                || lower.contains("expired")
                || lower.contains("inactive")
                || lower.contains("unable")));
    if is_subscription {
        return Some((
            cooldown_key_for_reason("subscription"),
            "subscription".to_string(),
            retry_after,
        ));
    }

    let is_billing = match_unescaped_provider_phrase(
        &lower,
        &echo_guard,
        &[
            "payment is past due",
            "billing issue",
            "billing_not_configured",
            "billing_error",
            "insufficient credits",
            "credit balance is too low",
            "payment required",
            "http 402",
            "status 402",
            "status code 402",
            "error 402",
            "error (402)",
            "402 payment",
        ],
    );
    if is_billing {
        return Some((
            cooldown_key_for_reason("billing"),
            "billing".to_string(),
            retry_after,
        ));
    }

    let is_auth = match_unescaped_provider_phrase(
        &lower,
        &echo_guard,
        &[
            "invalid api key",
            "invalid_api_key",
            "authentication_error",
            "not logged in",
            "please run /login",
            "re-authenticate",
        ],
    );
    if is_auth {
        return Some((
            cooldown_key_for_reason("auth"),
            "auth".to_string(),
            retry_after,
        ));
    }

    let is_quota = match_unescaped_provider_phrase(
        &lower,
        &echo_guard,
        &[
            "hit your usage limit",
            "usage limit reached",
            "quota exceeded",
            "insufficient_quota",
            "out of extra usage",
            "you've reached your",
        ],
    ) || (match_unescaped_provider_phrase(&lower, &echo_guard, &["try again at"])
        && (cli == "codex"
            || lower.contains("limit")
            || lower.contains("usage")
            || lower.contains("quota")
            || lower.contains("reset")));
    if is_quota {
        return Some((
            cooldown_key_for_reason("quota"),
            "quota".to_string(),
            retry_after,
        ));
    }

    let is_rate_limit = match_unescaped_provider_phrase(
        &lower,
        &echo_guard,
        &[
            "rate_limit_error",
            "rate limit exceeded",
            "too many requests",
            "http 429",
            "status 429",
            "status code 429",
            "error 429",
            "429 too many",
        ],
    );
    if is_rate_limit {
        return Some((
            cooldown_key_for_reason("rate_limit"),
            "rate_limit".to_string(),
            retry_after,
        ));
    }

    None
}
