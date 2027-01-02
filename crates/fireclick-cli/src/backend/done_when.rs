use fc_core::{AnchorKind, Link, LinkRelation, TargetKind, normalize_rel_path};

fn is_safe_done_when_clause_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            ' ' | '\t' | '-' | '_' | '.' | '/' | ':' | '=' | '@' | ',' | '+'
        )
}

fn is_banned_done_when_token(exec: &str, tok: &str) -> bool {
    const BANNED_FLAGS: &[&str] = &[
        "--no-run",
        "--dry-run",
        "-n",
        "--help",
        "-h",
        "--version",
        "-v",
        "--list",
        "--skip",
        "--no-verify",
        "--ignore",
        "--force",
        "--allow-dirty",
        "--passwithnotests",
        "--pass-with-no-tests",
        "-e",
        "--eval",
        "--print",
        "-c",
        "--check-only",
        "--no-check",
        "--nocheck",
        "--exit-zero",
        "--if-present",
        "--collect-only",
        "--co",
        "--test-name-pattern",
        "--testnamepattern",
        "--cap-lints",
        "--write",
        "--fix",
        "--fix-unsafe",
        "--unsafe-fixes",
        "--fix-only",
        "--fix-suggestions",
        "--fix-dangerously",
        "--add-noqa",
        "--keyword",
        "--manifest-path",
    ];
    const BANNED_WEAKENING_STEMS: &[&str] = &[
        "bypass",
        "skip",
        "omit",
        "disabl",
        "ignor",
        "waiv",
        "exempt",
        "never",
        "unless",
        "optional",
        "instead",
        "without",
        "disregard",
        "forget",
        "override",
        "except",
    ];

    let low = tok.to_ascii_lowercase();
    if low == "/dev" || low.starts_with("/dev/") || low.contains("=/dev/") || low.contains(":/dev/")
    {
        return true;
    }
    let flag_name = low.split_once('=').map_or(low.as_str(), |(k, _)| k);
    if BANNED_FLAGS.contains(&flag_name) {
        return true;
    }
    if flag_name == "-p" && exec != "cargo" {
        return true;
    }
    // Check non-path tokens and flags for banned weakening words/stems.
    if !tok.contains('/') {
        for part in low
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
        {
            if matches!(part, "true" | "false" | "echo" | "or")
                || BANNED_WEAKENING_STEMS
                    .iter()
                    .any(|stem| part.starts_with(stem))
            {
                return true;
            }
        }
    }
    false
}

fn has_check_flag_before_double_dash(args: &[&str]) -> bool {
    args.iter()
        .take_while(|&&tok| tok != "--")
        .any(|&tok| tok == "--check")
}

fn is_short_write_flag(tok: &str) -> bool {
    tok == "-w" || tok.starts_with("-w=")
}

fn is_lint_allow_flag(tok: &str) -> bool {
    let flag = tok.split_once('=').map_or(tok, |(k, _)| k);
    flag.eq_ignore_ascii_case("--allow") || (tok.starts_with("-A") && !tok.starts_with("--"))
}

fn is_cargo_fmt_forbidden_flag(tok: &str) -> bool {
    let flag = tok.split_once('=').map_or(tok, |(k, _)| k);
    flag.eq_ignore_ascii_case("--emit") || flag.eq_ignore_ascii_case("--print-config")
}

fn is_vitest_filter_flag(tok: &str) -> bool {
    let flag = tok.split_once('=').map_or(tok, |(k, _)| k);
    flag.eq_ignore_ascii_case("--testnamepattern")
        || flag.eq_ignore_ascii_case("--test-name-pattern")
        || (tok.starts_with("-t") && !tok.starts_with("--"))
}

fn is_pytest_forbidden_flag(tok: &str) -> bool {
    if tok.contains("::") {
        return true;
    }
    let flag = tok.split_once('=').map_or(tok, |(k, _)| k);
    if flag.eq_ignore_ascii_case("--keyword")
        || flag.eq_ignore_ascii_case("--markers")
        || flag.eq_ignore_ascii_case("--override-ini")
        || flag.eq_ignore_ascii_case("--deselect")
        || flag.eq_ignore_ascii_case("--ignore")
        || flag.eq_ignore_ascii_case("--ignore-glob")
        || flag.eq_ignore_ascii_case("--config")
        || flag.eq_ignore_ascii_case("--lf")
        || flag.eq_ignore_ascii_case("--last-failed")
        || flag.eq_ignore_ascii_case("--lfnf")
        || flag.eq_ignore_ascii_case("--last-failed-no-failures")
        || flag.eq_ignore_ascii_case("--ff")
        || flag.eq_ignore_ascii_case("--failed-first")
        || flag.eq_ignore_ascii_case("--nf")
        || flag.eq_ignore_ascii_case("--new-first")
        || flag.eq_ignore_ascii_case("--sw")
        || flag.eq_ignore_ascii_case("--stepwise")
        || flag.eq_ignore_ascii_case("--stepwise-skip")
        || flag.eq_ignore_ascii_case("--rootdir")
        || flag.eq_ignore_ascii_case("--confcutdir")
    {
        return true;
    }
    if let Some(short) = tok.strip_prefix('-')
        && !short.starts_with('-')
    {
        let short_head = short.split_once('=').map_or(short, |(k, _)| k);
        for b in short_head.bytes() {
            if matches!(b, b'k' | b'm' | b'o' | b'c') {
                return true;
            }
            if matches!(b, b'W' | b'r') {
                return false;
            }
        }
    }
    false
}

fn is_node_test_forbidden_flag(tok: &str) -> bool {
    let raw_flag = tok.split_once('=').map_or(tok, |(k, _)| k);
    let flag = raw_flag.replace('_', "-");
    flag.eq_ignore_ascii_case("--test-only")
        || flag.eq_ignore_ascii_case("--test-skip-pattern")
        || flag.eq_ignore_ascii_case("--test-name-pattern")
        || flag.eq_ignore_ascii_case("--testnamepattern")
        || flag.eq_ignore_ascii_case("--test-shard")
        || flag.eq_ignore_ascii_case("--require")
        || flag.eq_ignore_ascii_case("--import")
        || flag.eq_ignore_ascii_case("--loader")
        || flag.eq_ignore_ascii_case("--experimental-loader")
        || (tok.starts_with("-r") && !tok.starts_with("--"))
}

fn is_oxlint_forbidden_flag(tok: &str) -> bool {
    let flag = tok.split_once('=').map_or(tok, |(k, _)| k);
    flag.eq_ignore_ascii_case("--config")
        || flag.eq_ignore_ascii_case("--ignore-path")
        || flag.eq_ignore_ascii_case("--ignore-pattern")
        || (tok.starts_with("-c") && !tok.starts_with("--"))
}

fn is_ruff_forbidden_flag(tok: &str) -> bool {
    let flag = tok.split_once('=').map_or(tok, |(k, _)| k);
    flag.eq_ignore_ascii_case("--config")
        || flag.eq_ignore_ascii_case("--exclude")
        || flag.eq_ignore_ascii_case("--extend-exclude")
        || flag.eq_ignore_ascii_case("--ignore")
        || flag.eq_ignore_ascii_case("--extend-ignore")
        || (tok.starts_with("-c") && !tok.starts_with("--"))
}

fn is_allowlisted_cargo_test_args(rest: &[&str]) -> bool {
    const BOOL_FLAGS: &[&str] = &[
        "--workspace",
        "--all",
        "--all-targets",
        "--lib",
        "--bins",
        "--tests",
        "--examples",
        "--doc",
        "--locked",
        "--offline",
        "--frozen",
        "--release",
        "--no-fail-fast",
        "--all-features",
        "--no-default-features",
        "--quiet",
        "-q",
        "--verbose",
        "--no-capture",
        "--nocapture",
    ];
    const VALUE_FLAGS: &[&str] = &[
        "-p",
        "--package",
        "--test",
        "--bin",
        "--example",
        "--features",
        "-F",
        "--target",
        "--profile",
        "-j",
        "--jobs",
    ];

    let mut i = 0;
    while let Some(&tok) = rest.get(i) {
        if tok == "--" {
            let mut j = i + 1;
            while let Some(&htok) = rest.get(j) {
                if matches!(
                    htok,
                    "--nocapture" | "--no-capture" | "--show-output" | "--quiet" | "-q"
                ) {
                    j += 1;
                } else if htok == "--test-threads" {
                    let Some(val) = rest.get(j + 1) else {
                        return false;
                    };
                    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                        return false;
                    }
                    j += 2;
                } else if let Some(val) = htok.strip_prefix("--test-threads=") {
                    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                        return false;
                    }
                    j += 1;
                } else {
                    return false;
                }
            }
            return true;
        }

        if BOOL_FLAGS.contains(&tok) {
            i += 1;
            continue;
        }

        if VALUE_FLAGS.contains(&tok) {
            let Some(val) = rest.get(i + 1) else {
                return false;
            };
            if val.is_empty() || val.starts_with('-') {
                return false;
            }
            i += 2;
            continue;
        }

        if let Some((flag, val)) = tok.split_once('=')
            && VALUE_FLAGS.contains(&flag)
        {
            if val.is_empty() || val.starts_with('-') {
                return false;
            }
            i += 1;
            continue;
        }

        if let Some(digits) = tok.strip_prefix("-j")
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
        {
            i += 1;
            continue;
        }

        return false;
    }

    true
}

fn is_allowlisted_js_tool(tool: &str, rest: &[&str]) -> bool {
    match tool {
        "oxfmt" => {
            has_check_flag_before_double_dash(rest) && !rest.iter().any(|t| is_short_write_flag(t))
        }
        "oxlint" => !rest.iter().any(|t| {
            is_lint_allow_flag(t) || is_short_write_flag(t) || is_oxlint_forbidden_flag(t)
        }),
        "vitest" => !rest.iter().any(|t| is_vitest_filter_flag(t)),
        "playwright" | "tsc" | "svelte-check" => true,
        _ => false,
    }
}

fn is_allowlisted_vp_subcommand(sub: &str, rest: &[&str]) -> bool {
    match sub {
        "fmt" => {
            has_check_flag_before_double_dash(rest) && !rest.iter().any(|t| is_short_write_flag(t))
        }
        "test" => !rest.iter().any(|t| is_vitest_filter_flag(t)),
        "lint" => !rest.iter().any(|t| {
            is_lint_allow_flag(t) || is_short_write_flag(t) || is_oxlint_forbidden_flag(t)
        }),
        "check" | "build" => !rest.iter().any(|t| is_short_write_flag(t)),
        _ => false,
    }
}

fn is_allowlisted_done_when_command(tokens: &[&str]) -> bool {
    match tokens {
        ["cargo", "fmt", rest @ ..] => {
            rest.contains(&"--check") && !rest.iter().any(|t| is_cargo_fmt_forbidden_flag(t))
        }
        ["cargo", "clippy", rest @ ..] => !rest.iter().any(|t| is_lint_allow_flag(t)),
        ["cargo", "test", rest @ ..] => is_allowlisted_cargo_test_args(rest),
        ["cargo", sub, ..] => matches!(*sub, "check" | "build"),
        ["pnpm", "exec", "vp", sub, rest @ ..] | ["vp", sub, rest @ ..] => {
            is_allowlisted_vp_subcommand(sub, rest)
        }
        ["pnpm", "exec", tool, rest @ ..] => is_allowlisted_js_tool(tool, rest),
        ["pnpm" | "npm", "test", rest @ ..] | ["npm", "run", "test", rest @ ..] => {
            !rest.iter().any(|t| is_vitest_filter_flag(t))
        }
        ["pnpm", sub, ..] | ["npm", "run", sub, ..] => {
            matches!(*sub, "check" | "lint" | "typecheck" | "build")
        }
        ["pytest", rest @ ..] => !rest.iter().any(|t| is_pytest_forbidden_flag(t)),
        ["node", "--test", rest @ ..] => {
            !rest.iter().any(|t| is_node_test_forbidden_flag(t))
                && rest.iter().any(|t| !t.starts_with('-') && !t.is_empty())
        }
        ["ruff", "format", rest @ ..] => {
            has_check_flag_before_double_dash(rest)
                && !rest
                    .iter()
                    .any(|t| is_short_write_flag(t) || is_ruff_forbidden_flag(t))
        }
        ["ruff", "check", rest @ ..] => !rest
            .iter()
            .any(|t| is_short_write_flag(t) || is_ruff_forbidden_flag(t)),
        ["go", "test", rest @ ..] => !rest.iter().any(|t| {
            let low = t.to_ascii_lowercase();
            let flag = low.split_once('=').map_or(low.as_str(), |(k, _)| k);
            matches!(flag, "-run" | "--run" | "-tags" | "--tags")
        }),
        ["go", sub, ..] => matches!(*sub, "vet" | "build"),
        ["fireclick", sub, ..] => matches!(*sub, "validate" | "check" | "doctor"),
        [tool, rest @ ..] => matches!(*tool, "mypy" | "ty") || is_allowlisted_js_tool(tool, rest),
        [] => false,
    }
}

pub(super) fn normalized_guardrail_anchor_paths(
    anchors: &[fc_core::Anchor],
) -> std::collections::BTreeSet<String> {
    anchors
        .iter()
        .filter(|a| matches!(a.kind, AnchorKind::File | AnchorKind::Symbol))
        .map(|a| normalize_rel_path(&a.path))
        .filter(|p| !p.is_empty())
        .collect()
}

pub(super) fn normalized_guardrail_applies_to_paths(
    links: &[Link],
) -> std::collections::BTreeSet<String> {
    links
        .iter()
        .filter(|l| l.relation == LinkRelation::AppliesTo && l.target_kind == TargetKind::File)
        .map(|l| normalize_rel_path(&l.target_ref))
        .filter(|p| !p.is_empty())
        .collect()
}

pub(super) fn normalized_guardrail_applies_to_ops(
    links: &[Link],
) -> std::collections::BTreeSet<(TargetKind, String)> {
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

pub(super) fn strip_reserved_override_global_tag(tags: &mut Vec<String>) -> bool {
    let before = tags.len();
    tags.retain(|t| !t.trim().eq_ignore_ascii_case("override_global"));
    tags.len() < before
}

/// Checks that `new_text` preserves `old_text` verbatim after whitespace normalization
/// (matching `fc_core::store::supersede_entry_for_caller` so agents cannot append or alter
/// active guardrail text without authenticated human authorization).
pub(super) fn is_strict_guardrail_text_match(old_text: &str, new_text: &str) -> bool {
    let normalize = |raw: &str| raw.split_whitespace().collect::<Vec<_>>().join(" ");
    normalize(old_text) == normalize(new_text)
}

/// Returns `true` iff `new_trimmed` either preserves `old_trimmed` verbatim or extends it strictly
/// via `" && "`-separated clauses where EVERY clause contains zero shell control/redirection/
/// substitution/quote/glob metacharacters, zero no-op/info/dry-run/skip/eval/weakening flags or
/// words, and matches the strict positive `(executable, subcommand)` verification allowlist.
pub(super) fn is_strictly_conjunctive_done_when_extension(
    old_trimmed: &str,
    new_trimmed: &str,
) -> bool {
    if new_trimmed == old_trimmed {
        return true;
    }
    let Some(rest) = new_trimmed.strip_prefix(old_trimmed) else {
        return false;
    };
    let Some(suffix) = rest.strip_prefix(" && ") else {
        return false;
    };
    if suffix.trim().is_empty() {
        return false;
    }

    let clauses: Vec<&str> = suffix.split(" && ").collect();
    if clauses.is_empty() {
        return false;
    }

    for raw_clause in clauses {
        let clause = raw_clause.trim();
        if clause.is_empty() || !clause.chars().all(is_safe_done_when_clause_char) {
            return false;
        }
        let tokens: Vec<&str> = clause.split_ascii_whitespace().collect();
        let Some(&exec) = tokens.first() else {
            return false;
        };
        if !is_allowlisted_done_when_command(&tokens) {
            return false;
        }
        if tokens
            .iter()
            .skip(1)
            .any(|tok| is_banned_done_when_token(exec, tok))
        {
            return false;
        }
    }

    true
}
