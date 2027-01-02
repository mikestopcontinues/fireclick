use super::{Entry, LinkRelation, TargetKind, env, glob_matches, normalize_rel_path};

/// Filters out single-turn/single-session prompt staging instructions (e.g., `"Do not implement
/// application code in src/ yet — stop after recording the architecture"`) so passive `Stop`
/// extraction never promotes an ephemeral turn-1 deferral into a durable L1 rule or decision.
pub fn is_ephemeral_turn_deferral(title: &str, body: &str, quote: Option<&str>) -> bool {
    let combined = format!("{} {} {}", title, body, quote.unwrap_or("")).to_ascii_lowercase();
    let immediate_ephemeral = [
        "stop after recording",
        "stop here after",
        "in this turn only",
        "for this session only",
    ];
    if immediate_ephemeral.iter().any(|kw| combined.contains(kw)) {
        return true;
    }

    let deferral_actions = [
        "do not implement",
        "don't implement",
        "do not write application code",
        "do not modify",
        "don't modify",
        "leave implementation",
        "defer implementation",
        "defer src/",
        "skip implementation",
        "hold off on implementing",
        "without implementing",
    ];
    let temporal_horizons = [
        " yet",
        "yet.",
        "yet,",
        "yet;",
        "yet —",
        "yet -",
        "in this turn",
        "this turn",
        "for this turn",
        "in this session",
        "this session",
        "for this session",
        "in session 1",
        "until session 2",
        "for session 2",
    ];
    deferral_actions.iter().any(|a| combined.contains(a))
        && temporal_horizons.iter().any(|h| combined.contains(h))
}

/// Rejects transient harness wrapper text and shell-runner telemetry so passive `Stop` extraction
/// never promotes operational exhaust (`Command exited with code 0`, `Task Description:`, background
/// task notices, or harness action-selection prompts) into `L1`.
pub fn is_ephemeral_operational_noise(
    title: &str,
    body: &str,
    quote: Option<&str>,
    file_anchors: &[String],
) -> bool {
    let title_lower = title.trim().to_ascii_lowercase();
    let body_trimmed = body.trim();
    let body_lower = body_trimmed.to_ascii_lowercase();
    let combined = format!(
        "{} {} {}",
        title_lower,
        body_lower,
        quote.unwrap_or("").to_ascii_lowercase()
    );

    let hard_harness_markers = [
        "you must take one of the following two actions",
        "the following is a <system_message>",
        "tool is running as a background task with task id",
        "task logs are available at:",
        "the tool's output was truncated due to being too long",
        "here is a preview with the middle of the output truncated",
        "<additional_metadata>",
        "<ephemeral_message>",
        "<user_settings_change>",
        "<browser_host_facts>",
        "the user changed setting",
        "no need to comment on this change if the user doesn't ask",
        "all your subagents and background tasks have been stopped due to server restart",
        "execution spine: pass `orient=true` on cold `fc_status`",
        "negative gate: 1-fact read-only lookups and single named",
        "# knowledge brief",
        "fireclick kb withdraw",
        "fireclick task recheck",
        "fireclick task transition",
        "2>/dev/null || true",
    ];
    if hard_harness_markers.iter().any(|m| combined.contains(m)) {
        return true;
    }

    if body_trimmed.starts_with("Task Description:")
        || body_lower == "command exited with code 0."
        || body_lower == "command exited with code 0"
    {
        return true;
    }

    if file_anchors.is_empty() && quote.is_none() {
        let noisy_unanchored_titles = [
            "command execution status",
            "command execution context",
            "background task status",
            "tool output truncation",
            "action selection",
            "model selection",
            "user settings",
            "settings change",
            "merge operation",
            "communication updates",
            "status update",
            "progress update",
            "build status",
            "test output",
            "task verification",
            "task completion workflow",
            "task withdrawal",
            "branch deletion",
            "worktree cleanup",
            "release canary benchmark result",
        ];
        if noisy_unanchored_titles
            .iter()
            .any(|t| title_lower == *t || title_lower.starts_with(t))
        {
            return true;
        }
        if body_lower.starts_with("command exited with code ") && body_trimmed.len() < 96 {
            return true;
        }
        // Reject raw shell command snippets and transient first-person mid-turn progress narration
        // when unanchored and lacking a verified human quote.
        let transient_body_prefixes = [
            "for ",
            "while ",
            "set -e",
            "#!/",
            "export ",
            "git add ",
            "git merge ",
            "git push ",
            "git worktree ",
            "cargo test ",
            "cargo clippy ",
            "cargo build ",
            "i merged ",
            "i've merged ",
            "i applied ",
            "i've applied ",
            "i kicked off ",
            "i'm running ",
            "i will ",
            "i'll ",
            "waiting for ",
            "still waiting for ",
            "once that finishes",
            "recording the settled ",
        ];
        if transient_body_prefixes
            .iter()
            .any(|p| body_lower.starts_with(p))
        {
            return true;
        }
    }

    false
}

pub(super) fn token_jaccard_similarity(a: &str, b: &str) -> f64 {
    let tok_a: std::collections::BTreeSet<String> = a
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|s| s.len() >= 3)
        .collect();
    let tok_b: std::collections::BTreeSet<String> = b
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|s| s.len() >= 3)
        .collect();
    if tok_a.is_empty() || tok_b.is_empty() {
        return 0.0;
    }
    let inter = tok_a.intersection(&tok_b).count();
    let union = tok_a.union(&tok_b).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

pub(super) fn entry_overlaps_path(entry: &Entry, rel_path: &str) -> bool {
    let norm = normalize_rel_path(rel_path);
    entry.anchors.iter().any(|a| {
        let ap = normalize_rel_path(&a.path);
        ap == norm || glob_matches(&norm, &ap) || glob_matches(&ap, &norm)
    }) || entry.links.iter().any(|l| {
        l.relation == LinkRelation::AppliesTo && l.target_kind == TargetKind::File && {
            let lp = normalize_rel_path(&l.target_ref);
            lp == norm || glob_matches(&lp, &norm) || glob_matches(&norm, &lp)
        }
    })
}

pub(super) fn entries_share_anchor_or_unanchored(a: &Entry, b: &Entry) -> bool {
    if a.anchors.is_empty() && b.anchors.is_empty() {
        return true;
    }
    a.anchors.iter().any(|aa| {
        let pa = normalize_rel_path(&aa.path);
        b.anchors
            .iter()
            .any(|ba| normalize_rel_path(&ba.path) == pa)
    })
}

pub(super) fn entries_appear_contradictory(a: &Entry, b: &Entry) -> bool {
    let share_file_anchor = !a.anchors.is_empty()
        && !b.anchors.is_empty()
        && a.anchors.iter().any(|aa| {
            let pa = normalize_rel_path(&aa.path);
            b.anchors
                .iter()
                .any(|ba| normalize_rel_path(&ba.path) == pa)
        });

    let combined_a = format!("{} {}", a.title, a.body);
    let combined_b = format!("{} {}", b.title, b.body);
    let title_sim = token_jaccard_similarity(&a.title, &b.title);
    let full_sim = token_jaccard_similarity(&combined_a, &combined_b);

    let same_topic = share_file_anchor && (title_sim >= 0.18 || full_sim >= 0.18)
        || title_sim >= 0.38
        || full_sim >= 0.35;
    if !same_topic {
        return false;
    }

    entries_have_conflicting_polarity(a, b)
}

pub(super) fn entries_have_conflicting_polarity(a: &Entry, b: &Entry) -> bool {
    let ta = format!("{} {}", a.title, a.body).to_ascii_lowercase();
    let tb = format!("{} {}", b.title, b.body).to_ascii_lowercase();

    let exclusive_pairs: &[(&[&str], &[&str])] = &[
        (
            &["big-endian", "big endian", "network byte order"],
            &["little-endian", "little endian"],
        ),
        (
            &["base64", "base64url"],
            &["hex-encoded", "hexadecimal", "lowercase hex"],
        ),
        (
            &["sha-256", "sha256", "hmac-sha256"],
            &["sha-1", "sha1", "hmac-sha1", "md5"],
        ),
        (&["snake_case"], &["camelcase", "camel_case", "kebab-case"]),
        (
            &["synchronous", "sync-only"],
            &["asynchronous", "async-only"],
        ),
        (&["milliseconds", " ms "], &["seconds", " secs "]),
        (
            &["allow", "permitted", "enabled"],
            &["forbid", "forbidden", "prohibited", "disabled"],
        ),
        (
            &["immutable", "read-only"],
            &["mutable", "in-place mutation"],
        ),
        (
            &["preserve", "retain", "keep"],
            &["strip", "drop", "discard", "remove"],
        ),
    ];

    for (left, right) in exclusive_pairs {
        let a_left = left.iter().any(|kw| ta.contains(kw));
        let a_right = right.iter().any(|kw| ta.contains(kw));
        let b_left = left.iter().any(|kw| tb.contains(kw));
        let b_right = right.iter().any(|kw| tb.contains(kw));
        if (a_left && !a_right && b_right && !b_left) || (a_right && !a_left && b_left && !b_right)
        {
            return true;
        }
    }

    let neg_markers = [
        "must not ",
        "never ",
        "do not ",
        "don't ",
        "cannot ",
        "forbid",
        "prohibit",
        "disallow",
    ];
    let a_neg = neg_markers.iter().any(|m| ta.contains(m));
    let b_neg = neg_markers.iter().any(|m| tb.contains(m));
    if a_neg != b_neg && token_jaccard_similarity(&ta, &tb) >= 0.30 {
        return true;
    }

    // Distinct numeric constants on a strongly overlapping subject (e.g. `max_frame = 4096` vs `max_frame = 65536` or `v1` vs `v2`).
    let nums_a = extract_numeric_tokens(&ta);
    let nums_b = extract_numeric_tokens(&tb);
    !nums_a.is_empty()
        && !nums_b.is_empty()
        && nums_a != nums_b
        && token_jaccard_similarity(&ta, &tb) >= 0.38
}

pub(super) fn extract_numeric_tokens(text: &str) -> std::collections::BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty() && tok.chars().any(|c| c.is_ascii_digit()))
        .map(str::to_ascii_lowercase)
        .collect()
}

pub(super) fn sanitize_clean_room_excerpt(raw: &str) -> String {
    let redacted = fc_core::redact_secrets(raw);
    let mut out = scrub_local_paths(&redacted, "");
    for prefix in ["/Users/", "/home/"] {
        while let Some(idx) = out.find(prefix) {
            let after = idx + prefix.len();
            let rest = &out[after..];
            let user_len = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '.')
                .map(char::len_utf8)
                .sum::<usize>();
            if user_len == 0 {
                break;
            }
            out.replace_range(idx..after + user_len, "<HOME>");
        }
    }
    out
}

pub(super) fn scrub_local_paths(text: &str, ws_root: &str) -> String {
    let mut out = text.to_string();
    let trimmed_ws = ws_root.trim_end_matches('/');
    if !trimmed_ws.is_empty() {
        let file_uri_prefix = format!("file://{trimmed_ws}/");
        out = out.replace(&file_uri_prefix, "");
        let plain_ws_prefix = format!("{trimmed_ws}/");
        out = out.replace(&plain_ws_prefix, "");
    }
    if let Some(home_os) = env::var_os("HOME") {
        let home_str = home_os.to_string_lossy();
        let trimmed_home = home_str.trim_end_matches('/');
        if !trimmed_home.is_empty() {
            let file_home_prefix = format!("file://{trimmed_home}/");
            out = out.replace(&file_home_prefix, "~/");
            let plain_home_prefix = format!("{trimmed_home}/");
            out = out.replace(&plain_home_prefix, "~/");
        }
    }
    out
}

#[derive(Clone, Copy)]
pub(super) struct WordSpan<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

pub(super) fn tokenize_alnum_spans(s: &str) -> Vec<WordSpan<'_>> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
        let is_thousands_comma = ch == ','
            && start.is_some_and(|st| {
                idx > st
                    && bytes[st..idx]
                        .iter()
                        .all(|b| b.is_ascii_digit() || *b == b',')
                    && bytes[idx - 1].is_ascii_digit()
                    && idx + 3 < bytes.len()
                    && bytes[idx + 1].is_ascii_digit()
                    && bytes[idx + 2].is_ascii_digit()
                    && bytes[idx + 3].is_ascii_digit()
                    && !bytes.get(idx + 4).is_some_and(u8::is_ascii_digit)
            });
        let is_tok = ch.is_ascii_alphanumeric() || ch == '\'' || is_thousands_comma;
        if is_tok {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(st) = start.take() {
            out.push(WordSpan {
                text: &s[st..idx],
                start: st,
                end: idx,
            });
        }
    }
    if let Some(st) = start {
        out.push(WordSpan {
            text: &s[st..],
            start: st,
            end: s.len(),
        });
    }
    out
}

/// Parses an all-ASCII-digit (or comma-grouped thousands like `1,000` / `12,345`) token into
/// `Some(true)` if strictly `> 0`, `Some(false)` if `0`, or `None` if not a pure unsigned integer
/// token (never confused by trailing digits like `"10"` or split thousands like `"1,000"`).
pub(super) fn classify_numeric_token(tok: &str) -> Option<bool> {
    if tok.is_empty() {
        return None;
    }
    let mut parts = tok.split(',');
    let first = parts.next()?;
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    for group in parts {
        if group.len() != 3 || !group.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    Some(tok.bytes().any(|b| b.is_ascii_digit() && b != b'0'))
}

pub(super) fn is_valid_hex_sha_token(tok: &str, min_len: usize, require_digit: bool) -> bool {
    let len = tok.len();
    if !(min_len..=40).contains(&len) || !tok.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    if require_digit && !tok.bytes().any(|b| b.is_ascii_digit()) {
        return false;
    }
    true
}

pub(super) fn has_negated_baseline_disclaimer(lower: &str, tokens: &[WordSpan<'_>]) -> bool {
    // Interrogative claims can never establish completed baseline proof.
    if lower.contains('?') {
        return true;
    }

    if [
        "no worktree",
        "without worktree",
        "without a worktree",
        "no git worktree",
        "no baseline",
        "without baseline",
        "without a baseline",
        "unverified baseline",
        "not reproduced",
        "did not reproduce",
        "didn't reproduce",
        "never reproduced",
        "unreproduced",
        "could not reproduce",
        "couldn't reproduce",
        "unable to reproduce",
        "cannot reproduce",
        "can't reproduce",
        "failed to reproduce",
        "cannot be reproduced",
        "can't be reproduced",
        "could not be reproduced",
        "couldn't be reproduced",
        "without reproducing",
        "without reproduction",
        "could not confirm",
        "couldn't confirm",
        "cannot confirm",
        "can't confirm",
        "unable to confirm",
        "not confirmed",
        "did not confirm",
        "didn't confirm",
        "never confirmed",
        "failed to confirm",
        "without confirming",
        "without confirmation",
        "no confirmation",
        "not yet confirmed",
        "to be confirmed",
        "will confirm",
        "needs confirmation",
        "need to confirm",
        "yet to confirm",
        "needs reproduction",
        "need to reproduce",
        "yet to reproduce",
        "needs verification",
        "need to verify",
        "yet to verify",
        "failed to verify",
        "needs check",
        "need to check",
        "yet to check",
        "failed to check",
        "cannot test",
        "can't test",
        "failed to test",
        "need to test",
        "yet to test",
        "need to compare",
        "yet to compare",
        "failed to compare",
        "failed to run",
        "could not run",
        "couldn't run",
        "cannot run",
        "can't run",
        "unable to run",
        "no stash",
        "without stash",
        "without git stash",
        "did not check",
        "didn't check",
        "not checked",
        "never checked",
        "unchecked",
        "did not compare",
        "didn't compare",
        "not compared",
        "never compared",
        "did not test",
        "didn't test",
        "not tested",
        "never tested",
        "untested",
        "did not verify",
        "didn't verify",
        "not verified",
        "never verified",
        "unverified",
        "did not run",
        "didn't run",
        "never ran",
        "not run",
        "without comparing",
        "without checking",
        "without verifying",
        "without testing",
        "without comparison",
        "without a comparison",
        "no comparison",
        "unable to verify",
        "unable to compare",
        "unable to check",
        "unable to test",
        "could not verify",
        "couldn't verify",
        "could not check",
        "couldn't check",
        "could not compare",
        "couldn't compare",
        "could not test",
        "couldn't test",
        "cannot verify",
        "can't verify",
        "cannot check",
        "can't check",
        "cannot compare",
        "can't compare",
        "only tested current",
        "tested current",
        "current branch only",
        "current head only",
        "only on current",
        "only current branch",
        "only current head",
        "this branch only",
        "only on this branch",
        "will check",
        "will compare",
        "will run",
        "will test",
        "will verify",
        "will reproduce",
        "to be checked",
        "to be tested",
        "to be verified",
        "to be compared",
        "to be reproduced",
        "needs to be",
        "need to be",
        "needed to be",
        "has to be",
        "have to be",
        "had to be",
        "going to",
        "about to",
        "trying to",
        "attempting to",
        "tried to",
        "attempted to",
        "supposed to",
        "ought to",
        "believed to",
        "thought to",
        "meant to",
        "looks like",
        "sounds like",
        "seems to",
        "appears to",
        "in case",
        "once reproduced",
        "once verified",
        "once confirmed",
        "once checked",
        "once tested",
        "not yet checked",
        "not yet tested",
        "not yet verified",
        "not yet compared",
        "not yet reproduced",
        "not yet run",
        "passed all",
        "passes all",
        "0 failed on baseline",
        "0 failures on baseline",
        "clean on baseline",
        "passes on baseline",
        "passed on baseline",
        "passes on head",
        "passed on head",
        "passes on master",
        "passed on master",
        "passes on main",
        "passed on main",
        "which passed",
        "that passed",
        "which passes",
        "that passes",
        "baseline passed",
        "baseline passes",
        "baseline is clean",
        "baseline is green",
        "baseline clean",
        "baseline green",
        "clean baseline",
        "head~1 passed",
        "head~1 passes",
        "head~1 clean",
        "head~1 green",
        "head^ passed",
        "head^ passes",
        "head^ clean",
        "head^ green",
        "passed cleanly on baseline",
        "passed cleanly on head",
        "works fine",
        "work fine",
        "my bad",
        "made up",
        "made this up",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
    {
        return true;
    }

    // Reject modal, conditional, subjunctive, negated, uncertain, deferred, future, unconfirmed,
    // cancelled, or sarcastic baseline claims using exact word-boundary tokens so words like
    // `depending`, `appending`, or `diff` are never misflagged (`skipped` / `omitted` are checked
    // below with an explicit `0 skipped` exemption).
    if tokens.iter().any(|t| {
        t.text.ends_with("n't")
            || t.text.ends_with("'ll")
            || matches!(
                t.text,
                "if" | "whether"
                    | "unless"
                    | "when"
                    | "whenever"
                    | "until"
                    | "till"
                    | "can"
                    | "cannot"
                    | "should"
                    | "would"
                    | "could"
                    | "may"
                    | "might"
                    | "must"
                    | "shall"
                    | "will"
                    | "ought"
                    | "would've"
                    | "could've"
                    | "should've"
                    | "might've"
                    | "must've"
                    | "not"
                    | "no"
                    | "never"
                    | "none"
                    | "neither"
                    | "nor"
                    | "without"
                    | "hardly"
                    | "barely"
                    | "scarcely"
                    | "nope"
                    | "nah"
                    | "assume"
                    | "assumes"
                    | "assuming"
                    | "assumed"
                    | "hypothetical"
                    | "hypothetically"
                    | "theoretical"
                    | "theoretically"
                    | "maybe"
                    | "perhaps"
                    | "possibly"
                    | "probably"
                    | "likely"
                    | "unlikely"
                    | "improbable"
                    | "presume"
                    | "presuming"
                    | "presumably"
                    | "presumed"
                    | "suppose"
                    | "supposing"
                    | "supposed"
                    | "supposedly"
                    | "alleged"
                    | "allegedly"
                    | "apparently"
                    | "seemingly"
                    | "tentative"
                    | "tentatively"
                    | "speculative"
                    | "speculatively"
                    | "inconclusive"
                    | "doubtful"
                    | "dubious"
                    | "todo"
                    | "tbd"
                    | "tba"
                    | "fixme"
                    | "unconfirmed"
                    | "unverified"
                    | "untested"
                    | "unchecked"
                    | "uncertain"
                    | "unknown"
                    | "unproven"
                    | "unreproducible"
                    | "unreproduced"
                    | "unsure"
                    | "unestablished"
                    | "pending"
                    | "plan"
                    | "planning"
                    | "planned"
                    | "schedule"
                    | "scheduling"
                    | "scheduled"
                    | "cancel"
                    | "cancelled"
                    | "canceled"
                    | "abort"
                    | "aborted"
                    | "postpone"
                    | "postponing"
                    | "postponed"
                    | "defer"
                    | "deferring"
                    | "deferred"
                    | "hope"
                    | "hopes"
                    | "hoped"
                    | "hoping"
                    | "expect"
                    | "expects"
                    | "expected"
                    | "expecting"
                    | "intend"
                    | "intends"
                    | "intended"
                    | "intending"
                    | "soon"
                    | "later"
                    | "tomorrow"
                    | "eventually"
                    | "someday"
                    | "yet"
                    | "fake"
                    | "kidding"
                    | "jk"
                    | "sarcasm"
                    | "sarcastic"
                    | "sarcastically"
                    | "joking"
                    | "bogus"
                    | "pretend"
                    | "pretending"
                    | "pretended"
                    | "untrue"
                    | "forgot"
                    | "theory"
                    | "guess"
                    | "falsely"
                    | "incorrect"
                    | "healthy"
                    | "fabricated"
                    | "hunch"
                    | "sike"
                    | "lied"
                    | "lying"
            )
    }) {
        return true;
    }

    // Reject current-branch/head-only phrasing even with an intervening commit SHA or label
    // (e.g. `tested current branch 759a1f0 only`, `current head <sha> only`).
    if lower.contains("only")
        && (lower.contains("current branch")
            || lower.contains("current head")
            || lower.contains("this branch")
            || lower.contains("current commit"))
    {
        return true;
    }

    // Reject unperformed/skipped/omitted comparisons (`comparison against 759a1f0 skipped`,
    // `baseline check omitted`) while allowing explicit zero counters (`0 skipped`).
    for (idx, tok) in tokens.iter().enumerate() {
        if matches!(tok.text, "skipped" | "omitted") {
            let prev_attached = idx.checked_sub(1).map(|pi| tokens[pi]).filter(|prev| {
                lower[prev.end..tok.start]
                    .chars()
                    .all(|c| c.is_ascii_whitespace() || c == '-')
            });
            let next_attached = tokens.get(idx + 1).copied().filter(|next| {
                lower[tok.end..next.start]
                    .chars()
                    .all(|c| c.is_ascii_whitespace() || matches!(c, ':' | '='))
            });
            let explicitly_zero = prev_attached.is_some_and(|p| {
                matches!(classify_numeric_token(p.text), Some(false))
                    || matches!(p.text, "no" | "zero" | "without")
            }) || next_attached
                .is_some_and(|n| matches!(classify_numeric_token(n.text), Some(false)));
            if !explicitly_zero {
                return true;
            }
        }
    }

    // Reject explicit `base_sha unknown`, `base_sha: none`, `base_sha=n/a`, `baseline: skipped`, etc.
    for key in ["base_sha", "base sha", "merge-base", "baseline"] {
        let mut rest = lower;
        while let Some(pos) = rest.find(key) {
            let after = rest[pos + key.len()..]
                .trim_start_matches(|c: char| c.is_ascii_whitespace() || matches!(c, ':' | '='));
            let val_tok = after
                .split(|c: char| {
                    c.is_ascii_whitespace() || matches!(c, ';' | ',' | ')' | ']' | '"')
                })
                .next()
                .unwrap_or("");
            if matches!(
                val_tok,
                "unknown"
                    | "none"
                    | "n/a"
                    | "na"
                    | "null"
                    | "missing"
                    | "tbd"
                    | "tba"
                    | "todo"
                    | "fixme"
                    | "unconfirmed"
                    | "uncertain"
                    | "unverified"
                    | "unchecked"
                    | "skipped"
                    | "omitted"
                    | "pending"
                    | "planned"
                    | "scheduled"
                    | "cancelled"
                    | "canceled"
                    | "aborted"
                    | "postponed"
            ) {
                return true;
            }
            rest = &rest[pos + key.len()..];
        }
    }
    false
}

pub(super) fn split_baseline_clauses(lower: &str) -> Vec<&str> {
    let mut clauses = Vec::new();
    let bytes = lower.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let is_sep = b == b';'
            || b == b'\n'
            || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_whitespace));
        if is_sep {
            let slice = lower[start..i].trim();
            if !slice.is_empty() {
                clauses.push(slice);
            }
            start = i + 1;
        }
        i += 1;
    }
    let tail = lower[start..].trim();
    if !tail.is_empty() {
        clauses.push(tail);
    }
    clauses
}

pub(super) fn is_valid_ancestor_head_ref(tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix("head~") {
        return !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
            && rest.bytes().any(|b| b != b'0');
    }
    if let Some(rest) = tok.strip_prefix("head^") {
        if rest.is_empty() {
            return true;
        }
        if rest.len() <= 9 && rest.bytes().all(|b| b == b'^') {
            return true;
        }
        return rest.bytes().all(|b| b.is_ascii_digit()) && rest.bytes().any(|b| b != b'0');
    }
    false
}

pub(super) fn is_strict_hex_sha(tok: &str) -> bool {
    is_valid_hex_sha_token(tok, 6, true) && tok.bytes().any(|b| matches!(b, b'a'..=b'f'))
}

pub(super) fn is_valid_baseline_git_ref(tok: &str) -> bool {
    is_valid_ancestor_head_ref(tok) || is_strict_hex_sha(tok)
}

pub(super) fn contains_head_ref(clause: &str) -> bool {
    let bytes = clause.as_bytes();
    for needle in ["head~", "head^"] {
        let mut offset = 0usize;
        while let Some(rel) = clause[offset..].find(needle) {
            let pos = offset + rel;
            let boundary_ok =
                pos == 0 || (!bytes[pos - 1].is_ascii_alphanumeric() && bytes[pos - 1] != b'_');
            if boundary_ok {
                let mut end = pos + needle.len();
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'^'
                        || bytes[end] == b'~'
                        || bytes[end] == b'_')
                {
                    end += 1;
                }
                if is_valid_ancestor_head_ref(&clause[pos..end]) {
                    return true;
                }
            }
            offset = pos + needle.len();
        }
    }
    false
}

pub(super) fn clause_has_explicit_baseline_target(clause: &str) -> bool {
    if contains_head_ref(clause) {
        return true;
    }

    for key in ["base_sha", "base sha", "ref_sha", "merge-base"] {
        let mut rest = clause;
        while let Some(pos) = rest.find(key) {
            let after = rest[pos + key.len()..]
                .trim_start_matches(|c: char| c.is_ascii_whitespace() || matches!(c, ':' | '='));
            let val_tok = after
                .split(|c: char| {
                    c.is_ascii_whitespace() || matches!(c, ';' | ',' | ')' | ']' | '"')
                })
                .next()
                .unwrap_or("")
                .trim_end_matches('.');
            if is_valid_baseline_git_ref(val_tok) {
                return true;
            }
            rest = &rest[pos + key.len()..];
        }
    }

    [
        "baseline",
        "base worktree",
        "clean worktree",
        "git worktree",
        "in worktree",
        "via worktree",
        "on worktree",
        "git stash",
        "merge-base",
        "unchanged base",
        "unchanged master",
        "unchanged main",
        "on unchanged",
        "on master",
        "on main",
        "origin/master",
        "origin/main",
    ]
    .iter()
    .any(|surface| clause.contains(surface))
}

pub(super) fn clause_has_bare_commit_sha(clause: &str) -> bool {
    tokenize_alnum_spans(clause).iter().any(|t| {
        is_valid_hex_sha_token(t.text, 7, true) && t.text.bytes().any(|b| matches!(b, b'a'..=b'f'))
    })
}

pub(super) fn clause_is_current_or_local_only(clause: &str) -> bool {
    clause.contains("current branch")
        || clause.contains("current head")
        || clause.contains("this branch")
        || clause.contains("current commit")
        || clause.contains("locally")
}

pub(super) fn safe_markdown_code_fence(body: &str) -> String {
    let mut max_run = 0usize;
    let mut cur_run = 0usize;
    for ch in body.chars() {
        if ch == '`' {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
    }
    "`".repeat((max_run + 1).max(3))
}

pub(super) fn contains_phrase_with_word_boundaries(haystack: &str, phrase: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut offset = 0usize;
    while let Some(rel) = haystack[offset..].find(phrase) {
        let start = offset + rel;
        let end = start + phrase.len();
        let left_ok =
            start == 0 || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_');
        let right_ok =
            end == bytes.len() || (!bytes[end].is_ascii_alphanumeric() && bytes[end] != b'_');
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

/// Completed failure-reproduction outcome predicates that affirmatively establish the same failure
/// occurred on a baseline (valid with a baseline target in the same or adjacent clause).
pub(super) fn clause_has_cross_clause_reproduction_predicate(clause: &str) -> bool {
    [
        "reproduced",
        "reproduces",
        "also fails",
        "also failed",
        "fails identically",
        "failed identically",
        "same fail",
        "same failed",
        "same failing",
        "same failure",
        "same failures",
        "same error",
        "same errors",
        "identical fail",
        "identical failed",
        "identical failing",
        "identical failure",
        "identical failures",
        "identical error",
        "identical errors",
        "confirmed failing",
        "verified failing",
        "observed failing",
        "confirmed same",
        "verified same",
        "still fails",
        "still failed",
        "already fails",
        "already failed",
        "replicated on",
        "replicated in",
        "matches baseline failure",
        "matched baseline failure",
        "matches baseline error",
        "matched baseline error",
    ]
    .iter()
    .any(|pred| contains_phrase_with_word_boundaries(clause, pred))
}

/// Prepositional failure-location predicates (`fails on`, `failed on`, `fails at`, `failed at`)
/// that establish baseline failure ONLY when paired with a baseline target in the same clause
/// (so `"failed at test_foo; HEAD~1"` cannot falsely bind across unrelated clauses).
pub(super) fn clause_has_same_clause_failure_target_predicate(clause: &str) -> bool {
    ["fails on", "failed on", "fails at", "failed at"]
        .iter()
        .any(|pred| contains_phrase_with_word_boundaries(clause, pred))
}

pub(super) fn clause_is_baseline_bearing(clause: &str) -> bool {
    clause_has_explicit_baseline_target(clause)
        || (!clause_is_current_or_local_only(clause) && clause_has_bare_commit_sha(clause))
}

pub(super) fn is_failure_noun(tok: &str) -> bool {
    matches!(
        tok,
        "fail"
            | "failed"
            | "failing"
            | "failure"
            | "failures"
            | "error"
            | "errors"
            | "broke"
            | "broken"
            | "regression"
            | "regressions"
    )
}

pub(super) fn is_pass_word(tok: &str) -> bool {
    matches!(
        tok,
        "pass" | "passes" | "passed" | "passing" | "ok" | "green" | "clean" | "succeeded"
    )
}

pub(super) fn is_non_ident_word_span(s: &str, tok: WordSpan<'_>) -> bool {
    let bytes = s.as_bytes();
    let left_ok = tok.start == 0 || bytes[tok.start - 1] != b'_';
    let right_ok = tok.end == bytes.len() || bytes[tok.end] != b'_';
    left_ok && right_ok
}

pub(super) fn is_space_or_hyphen_gap(s: &str, start: usize, end: usize) -> bool {
    s[start..end]
        .chars()
        .all(|c| c.is_ascii_whitespace() || c == '-')
}

pub(super) fn has_nonzero_decimal_tail(s: &str, end: usize) -> bool {
    let Some(rest) = s[end..].strip_prefix('.') else {
        return false;
    };
    rest.bytes()
        .take_while(u8::is_ascii_digit)
        .any(|b| b != b'0')
}

/// Parses `<numerator> / <denom>` or `<numerator> [out] of [the] <denom>` immediately preceding
/// `tokens[denom_idx]` so `0/10 failed`, `0 of 10 failed`, `0 out of 10 errors`, and
/// `zero of 5 failed` classify the numerator (`Some(false)`) instead of the denominator `10`.
pub(super) fn find_ratio_numerator(
    tokens: &[WordSpan<'_>],
    denom_idx: usize,
    lower: &str,
) -> Option<bool> {
    if denom_idx == 0 {
        return None;
    }
    let denom = tokens[denom_idx];
    let prev = tokens[denom_idx - 1];
    if lower[prev.end..denom.start].trim() == "/" {
        if let Some(is_nonzero) = classify_numeric_token(prev.text) {
            return Some(is_nonzero);
        }
        if matches!(prev.text, "no" | "zero" | "none" | "nil") {
            return Some(false);
        }
    }

    let mut pos = denom_idx;
    if pos > 0
        && tokens[pos - 1].text == "the"
        && is_space_or_hyphen_gap(lower, tokens[pos - 1].end, tokens[pos].start)
    {
        pos -= 1;
    }
    if pos == 0
        || tokens[pos - 1].text != "of"
        || !is_space_or_hyphen_gap(lower, tokens[pos - 1].end, tokens[pos].start)
    {
        return None;
    }
    pos -= 1;
    if pos > 0
        && tokens[pos - 1].text == "out"
        && is_space_or_hyphen_gap(lower, tokens[pos - 1].end, tokens[pos].start)
    {
        pos -= 1;
    }
    if pos == 0 || !is_space_or_hyphen_gap(lower, tokens[pos - 1].end, tokens[pos].start) {
        return None;
    }
    let num_tok = tokens[pos - 1].text;
    if let Some(is_nonzero) = classify_numeric_token(num_tok) {
        return Some(is_nonzero);
    }
    if matches!(num_tok, "no" | "zero" | "none" | "nil") {
        return Some(false);
    }
    None
}

/// Extracts `(start_idx, end_idx, numerator, denominator)` spans for `<A> [out] of [the] <B>`
/// ratios in `clause` (with `denominator > 0`), accepting numeric `A` or zero words (`zero`,
/// `none`, `no`, `nil`).
pub(super) fn parse_of_ratios(
    clause: &str,
    tokens: &[WordSpan<'_>],
) -> Vec<(usize, usize, u64, u64)> {
    let mut out = Vec::new();
    for of_idx in 1..tokens.len().saturating_sub(1) {
        if tokens[of_idx].text != "of" {
            continue;
        }
        let mut lhs_pos = of_idx;
        if lhs_pos > 0
            && tokens[lhs_pos - 1].text == "out"
            && is_space_or_hyphen_gap(clause, tokens[lhs_pos - 1].end, tokens[lhs_pos].start)
        {
            lhs_pos -= 1;
        }
        if lhs_pos == 0
            || !is_space_or_hyphen_gap(clause, tokens[lhs_pos - 1].end, tokens[lhs_pos].start)
        {
            continue;
        }
        let a_idx = lhs_pos - 1;
        let a = if let Some(v) = parse_comma_u64(tokens[a_idx].text) {
            v
        } else if matches!(tokens[a_idx].text, "zero" | "none" | "no" | "nil") {
            0
        } else {
            continue;
        };

        let mut rhs_pos = of_idx + 1;
        if !is_space_or_hyphen_gap(clause, tokens[of_idx].end, tokens[rhs_pos].start) {
            continue;
        }
        if tokens[rhs_pos].text == "the" {
            if rhs_pos + 1 >= tokens.len()
                || !is_space_or_hyphen_gap(clause, tokens[rhs_pos].end, tokens[rhs_pos + 1].start)
            {
                continue;
            }
            rhs_pos += 1;
        }
        let Some(b) = parse_comma_u64(tokens[rhs_pos].text) else {
            continue;
        };
        if b > 0 {
            out.push((a_idx, rhs_pos, a, b));
        }
    }
    out
}

pub(super) fn has_partial_of_ratio(clause: &str, tokens: &[WordSpan<'_>]) -> bool {
    parse_of_ratios(clause, tokens)
        .into_iter()
        .any(|(_, _, a, b)| a < b)
}

pub(super) fn clause_contains_100_percent(clause: &str) -> bool {
    let bytes = clause.as_bytes();
    let mut offset = 0usize;
    while let Some(rel) = clause[offset..].find("100") {
        let pos = offset + rel;
        let left_ok = pos == 0 || (!bytes[pos - 1].is_ascii_digit() && bytes[pos - 1] != b'.');
        if left_ok {
            let mut after = &clause[pos + 3..];
            if let Some(frac) = after.strip_prefix('.') {
                let zeros = frac.bytes().take_while(|&b| b == b'0').count();
                if zeros > 0 && !frac.as_bytes().get(zeros).is_some_and(u8::is_ascii_digit) {
                    after = &frac[zeros..];
                }
            }
            if after.trim_start_matches(' ').starts_with('%') {
                return true;
            }
        }
        offset = pos + 3;
    }
    false
}

/// Returns true when `clause` contains a word-bounded `"clean"` or `"cleanly"` describing a
/// test/suite/baseline outcome rather than a git workspace (`clean worktree`, `clean git worktree`,
/// `clean checkout`, `clean repo`, `clean tree`, `clean working tree`).
pub(super) fn clause_has_clean_outcome(clause: &str, tokens: &[WordSpan<'_>]) -> bool {
    if contains_phrase_with_word_boundaries(clause, "cleanly") {
        return true;
    }
    let is_git_workspace_noun = |w: &str| {
        matches!(
            w,
            "worktree"
                | "worktrees"
                | "checkout"
                | "checkouts"
                | "repo"
                | "repos"
                | "repository"
                | "repositories"
                | "tree"
                | "trees"
                | "clone"
                | "clones"
        )
    };
    let is_git_workspace_mod = |w: &str| {
        matches!(
            w,
            "git" | "working" | "base" | "detached" | "temp" | "temporary" | "fresh" | "isolated"
        )
    };
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.text != "clean" || !is_non_ident_word_span(clause, *tok) {
            continue;
        }
        let describes_workspace = tokens.get(idx + 1).is_some_and(|next| {
            is_space_or_hyphen_gap(clause, tok.end, next.start)
                && (is_git_workspace_noun(next.text)
                    || (is_git_workspace_mod(next.text)
                        && tokens.get(idx + 2).is_some_and(|next2| {
                            is_space_or_hyphen_gap(clause, next.end, next2.start)
                                && is_git_workspace_noun(next2.text)
                        })))
        });
        if !describes_workspace {
            return true;
        }
    }
    false
}

/// Scans forward up to 2 optional noun qualifiers after a failure token (e.g. `failed: 0`,
/// `errors=0`, `failures: none`, `failed tests: 0`) while never crossing unrelated words or
/// commit refs like `failed on HEAD~1`.
pub(super) fn find_following_failure_quantifier(
    tokens: &[WordSpan<'_>],
    idx: usize,
    lower: &str,
) -> Option<bool> {
    let max_fwd = tokens.len().saturating_sub(idx + 1).min(3);
    for fwd in 1..=max_fwd {
        let prev = tokens[idx + fwd - 1];
        let cur = tokens[idx + fwd];
        let gap = &lower[prev.end..cur.start];
        if !gap
            .chars()
            .all(|c| c.is_ascii_whitespace() || matches!(c, ':' | '=' | '-'))
        {
            break;
        }
        if let Some(is_nonzero) = classify_numeric_token(cur.text) {
            if !is_nonzero && has_nonzero_decimal_tail(lower, cur.end) {
                return Some(true);
            }
            return Some(is_nonzero);
        }
        if matches!(cur.text, "none" | "zero" | "nil") {
            return Some(false);
        }
        if !matches!(
            cur.text,
            "test" | "tests" | "check" | "checks" | "case" | "cases" | "count" | "total"
        ) {
            break;
        }
    }
    None
}

pub(super) fn ratio_has_adjacent_word(
    clause: &str,
    tokens: &[WordSpan<'_>],
    start_idx: usize,
    end_idx: usize,
    pred: fn(&str) -> bool,
) -> bool {
    let max_fwd = tokens.len().saturating_sub(end_idx + 1).min(3);
    for fwd in 1..=max_fwd {
        let prev = tokens[end_idx + fwd - 1];
        let cur = tokens[end_idx + fwd];
        let gap = &clause[prev.end..cur.start];
        if !gap
            .chars()
            .all(|c| c.is_ascii_whitespace() || matches!(c, '-' | ':' | '='))
        {
            break;
        }
        if pred(cur.text) {
            return true;
        }
    }
    let max_back = start_idx.min(2);
    for back in 1..=max_back {
        let cur = tokens[start_idx - back];
        let next = tokens[start_idx - back + 1];
        let gap = &clause[cur.end..next.start];
        if !gap
            .chars()
            .all(|c| c.is_ascii_whitespace() || matches!(c, '-' | ':' | '='))
        {
            break;
        }
        if pred(cur.text) {
            return true;
        }
    }
    false
}

pub(super) fn clause_has_nonzero_failure_count(clause: &str, tokens: &[WordSpan<'_>]) -> bool {
    for (idx, tok) in tokens.iter().enumerate() {
        if is_failure_noun(tok.text)
            && (find_preceding_failure_quantifier(tokens, idx, clause) == Some(true)
                || find_following_failure_quantifier(tokens, idx, clause) == Some(true))
        {
            return true;
        }
    }
    for idx in 0..tokens.len().saturating_sub(1) {
        let a_tok = tokens[idx];
        let b_tok = tokens[idx + 1];
        if clause[a_tok.end..b_tok.start].trim() != "/" {
            continue;
        }
        let (Some(a), Some(b)) = (parse_comma_u64(a_tok.text), parse_comma_u64(b_tok.text)) else {
            continue;
        };
        if b == 0 {
            continue;
        }
        if a > 0 && ratio_has_adjacent_word(clause, tokens, idx, idx + 1, is_failure_noun) {
            return true;
        }
        if a < b && ratio_has_adjacent_word(clause, tokens, idx, idx + 1, is_pass_word) {
            return true;
        }
    }
    for (a_idx, b_idx, a, b) in parse_of_ratios(clause, tokens) {
        if a > 0 && ratio_has_adjacent_word(clause, tokens, a_idx, b_idx, is_failure_noun) {
            return true;
        }
        if a < b && ratio_has_adjacent_word(clause, tokens, a_idx, b_idx, is_pass_word) {
            return true;
        }
    }
    false
}

pub(super) fn clause_has_positive_pass_kv(clause: &str, tokens: &[WordSpan<'_>]) -> bool {
    for idx in 0..tokens.len().saturating_sub(1) {
        let key = tokens[idx];
        let val = tokens[idx + 1];
        if !matches!(key.text, "pass" | "passed" | "passing")
            || !is_non_ident_word_span(clause, key)
        {
            continue;
        }
        let gap = &clause[key.end..val.start];
        if (gap.contains(':') || gap.contains('='))
            && gap
                .chars()
                .all(|c| c.is_ascii_whitespace() || matches!(c, ':' | '='))
            && classify_numeric_token(val.text) == Some(true)
        {
            return true;
        }
    }
    false
}

pub(super) fn clause_has_explicit_zero_pass(clause: &str, tokens: &[WordSpan<'_>]) -> bool {
    for (idx, tok) in tokens.iter().enumerate() {
        if !matches!(tok.text, "pass" | "passes" | "passed" | "passing") {
            continue;
        }
        let prev_zero = idx.checked_sub(1).is_some_and(|pi| {
            let prev = tokens[pi];
            let gap = &clause[prev.end..tok.start];
            (is_space_or_hyphen_gap(clause, prev.end, tok.start) || gap.trim() == "%")
                && (classify_numeric_token(prev.text) == Some(false)
                    || matches!(prev.text, "no" | "zero" | "none" | "not"))
        });
        let next_zero = tokens.get(idx + 1).is_some_and(|next| {
            let gap = &clause[tok.end..next.start];
            gap.chars()
                .all(|c| c.is_ascii_whitespace() || matches!(c, ':' | '='))
                && (classify_numeric_token(next.text) == Some(false)
                    || matches!(next.text, "none" | "zero" | "nil"))
        });
        if prev_zero || next_zero {
            return true;
        }
    }
    false
}

pub(super) fn clause_has_bare_pass_verdict(clause: &str, tokens: &[WordSpan<'_>]) -> bool {
    if has_partial_pass_fraction(clause)
        || has_partial_of_ratio(clause, tokens)
        || clause_has_explicit_zero_pass(clause, tokens)
    {
        return false;
    }
    if clause_has_positive_pass_kv(clause, tokens) {
        return true;
    }
    for (idx, tok) in tokens.iter().enumerate() {
        if !is_non_ident_word_span(clause, *tok) {
            continue;
        }
        if matches!(
            tok.text,
            "passed" | "passes" | "succeeded" | "succeeds" | "success" | "successful"
        ) {
            return true;
        }
        if matches!(tok.text, "pass" | "passing" | "ok") {
            let is_last = idx + 1 == tokens.len();
            let followed_by_verdict_punct = clause[tok.end..]
                .trim_start()
                .chars()
                .next()
                .is_some_and(|c| matches!(c, ',' | ')' | ']' | ':' | '=' | '!' | '.'));
            let preceded_by_kv = idx.checked_sub(1).is_some_and(|pi| {
                let gap = &clause[tokens[pi].end..tok.start];
                (gap.contains(':') || gap.contains('='))
                    && gap
                        .chars()
                        .all(|c| c.is_ascii_whitespace() || matches!(c, ':' | '='))
            });
            let preceded_by_pos_num = idx.checked_sub(1).is_some_and(|pi| {
                is_space_or_hyphen_gap(clause, tokens[pi].end, tok.start)
                    && classify_numeric_token(tokens[pi].text) == Some(true)
            });
            if is_last || followed_by_verdict_punct || preceded_by_kv || preceded_by_pos_num {
                return true;
            }
        }
    }
    false
}

/// Returns true when a baseline-bearing clause (or a clause following one) reports zero failures
/// or a clean pass (e.g. `0 failed`, `0 of 10 failed`, `0 out of 10 errors`, `0 failed tests`,
/// `failed: 0`, `errors=0`, `0/10 failed`, `10/10 passed`, `10 of 10 passed`, `100%`, `pass: 100%`,
/// `test suite green`, `baseline is clean`, `passed cleanly`, `all passed`, `tests passed`,
/// `exit 0`), which directly contradicts claiming the failure reproduced on the baseline.
pub(super) fn clause_reports_zero_failures_or_clean_pass(clause: &str) -> bool {
    let clause_tokens = tokenize_alnum_spans(clause);

    // 1. Zero-failure quantifiers before or after failure nouns (`0 failed`, `0 of 10 failed`,
    //    `0 out of 10 errors`, `zero of 5 failed`, `0 of 10 tests failed`, `0% failed`,
    //    `0 failed tests`, `0 failures`, `0 errors`, `no failures`, `none failed`, `failed: 0`,
    //    `errors=0`, `failures=0`, `failed tests: 0`).
    for (idx, tok) in clause_tokens.iter().enumerate() {
        if is_failure_noun(tok.text)
            && (find_preceding_failure_quantifier(&clause_tokens, idx, clause) == Some(false)
                || find_following_failure_quantifier(&clause_tokens, idx, clause) == Some(false))
        {
            return true;
        }
    }

    // 2. Fractional and `of` counts (`0/N failed`, `failed: 0/N`, `N/N passed`, `passed: N/N`,
    //    `0 of N failed`, `0 out of N errors`, `N of N passed`), taking care NOT to misclassify
    //    `0/N passed` or `0 of N passed` (which confirm failure on the baseline).
    for idx in 0..clause_tokens.len().saturating_sub(1) {
        let a_tok = clause_tokens[idx];
        let b_tok = clause_tokens[idx + 1];
        if clause[a_tok.end..b_tok.start].trim() != "/" {
            continue;
        }
        let (Some(a), Some(b)) = (parse_comma_u64(a_tok.text), parse_comma_u64(b_tok.text)) else {
            continue;
        };
        if b == 0 {
            continue;
        }
        if a == 0 && ratio_has_adjacent_word(clause, &clause_tokens, idx, idx + 1, is_failure_noun)
        {
            return true;
        }
        if a == b && ratio_has_adjacent_word(clause, &clause_tokens, idx, idx + 1, is_pass_word) {
            return true;
        }
    }
    for (a_idx, b_idx, a, b) in parse_of_ratios(clause, &clause_tokens) {
        if a == 0 && ratio_has_adjacent_word(clause, &clause_tokens, a_idx, b_idx, is_failure_noun)
        {
            return true;
        }
        if a == b && ratio_has_adjacent_word(clause, &clause_tokens, a_idx, b_idx, is_pass_word) {
            return true;
        }
    }

    // 3. Percentage clean-pass outcomes (`100%`, `pass: 100%`, `100% passed`, `100% passing`,
    //    `100% green`, `100.0%`).
    if clause_contains_100_percent(clause) {
        return true;
    }

    // 4. Clean/green suite outcomes (`test suite green`, `baseline green`, `ci green`,
    //    `build green`, `baseline is clean`, `tests clean`, `suite clean`, `passed cleanly`),
    //    preserving legitimate git workspace descriptions (`clean worktree`, `clean git worktree`,
    //    `clean checkout`, `clean repo`, `clean tree`).
    if contains_phrase_with_word_boundaries(clause, "green")
        || clause_has_clean_outcome(clause, &clause_tokens)
    {
        return true;
    }

    // 5. Explicit clean-pass phrases.
    if [
        "all passed",
        "passed all",
        "passes all",
        "all pass",
        "all passing",
        "passed cleanly",
        "passes cleanly",
        "all green",
        "all clean",
        "0 failures",
        "0 failed",
        "0 errors",
        "clean pass",
        "suite passed",
        "suite passes",
        "suite passing",
        "suite ok",
        "build passed",
        "build passes",
        "build passing",
        "build ok",
        "ci passed",
        "ci passes",
        "ci passing",
        "ci ok",
        "test result: ok",
        "result: ok",
        "result: pass",
        "result: passed",
        "status: ok",
        "status: pass",
        "status: passed",
        "verdict: ok",
        "verdict: pass",
        "exit 0",
        "exit code 0",
        "exit status 0",
        "exited 0",
        "exited with 0",
        "return code 0",
        "returncode 0",
        "rc=0",
        "rc: 0",
    ]
    .iter()
    .any(|phrase| contains_phrase_with_word_boundaries(clause, phrase))
    {
        return true;
    }

    // 6. `all [N] [tests/checks/...] passed/passing/ok` (stopping at any failure noun).
    for (idx, tok) in clause_tokens.iter().enumerate() {
        if tok.text != "all" || !is_non_ident_word_span(clause, *tok) {
            continue;
        }
        let max_fwd = clause_tokens.len().saturating_sub(idx + 1).min(4);
        for fwd in 1..=max_fwd {
            let prev = clause_tokens[idx + fwd - 1];
            let cur = clause_tokens[idx + fwd];
            if !is_space_or_hyphen_gap(clause, prev.end, cur.start) || is_failure_noun(cur.text) {
                break;
            }
            if is_pass_word(cur.text) {
                return true;
            }
        }
    }

    // 7. `pass: <digits>` / `passed: <digits>` / `passing: <digits>` when paired with `all` /
    //    `suite` without a non-zero failure count in the same clause.
    let has_nonzero_fail = clause_has_nonzero_failure_count(clause, &clause_tokens);
    if !has_nonzero_fail
        && clause_has_positive_pass_kv(clause, &clause_tokens)
        && (contains_phrase_with_word_boundaries(clause, "all")
            || contains_phrase_with_word_boundaries(clause, "suite"))
    {
        return true;
    }

    // 8. `tests passed` / `checks passed` / `tests passing` / `suite is passing` (unless
    //    explicitly negated, zero, partial, or accompanied by a non-zero failure count).
    let partial_pass =
        has_partial_pass_fraction(clause) || has_partial_of_ratio(clause, &clause_tokens);
    for idx in 0..clause_tokens.len().saturating_sub(1) {
        let n_tok = clause_tokens[idx];
        if !matches!(
            n_tok.text,
            "test" | "tests" | "check" | "checks" | "spec" | "specs" | "suite" | "suites"
        ) || !is_non_ident_word_span(clause, n_tok)
        {
            continue;
        }
        let mut v_idx = idx + 1;
        if !clause.as_bytes()[n_tok.end..clause_tokens[v_idx].start]
            .iter()
            .all(u8::is_ascii_whitespace)
        {
            continue;
        }
        if matches!(
            clause_tokens[v_idx].text,
            "is" | "was" | "are" | "were" | "all"
        ) {
            if v_idx + 1 >= clause_tokens.len()
                || !clause.as_bytes()[clause_tokens[v_idx].end..clause_tokens[v_idx + 1].start]
                    .iter()
                    .all(u8::is_ascii_whitespace)
            {
                continue;
            }
            v_idx += 1;
        }
        let v_tok = clause_tokens[v_idx];
        if !matches!(
            v_tok.text,
            "pass" | "passes" | "passed" | "passing" | "succeeded" | "succeeds" | "ok"
        ) || !is_non_ident_word_span(clause, v_tok)
        {
            continue;
        }
        let negated_or_zero = partial_pass
            || idx.checked_sub(1).is_some_and(|pi| {
                let prev = clause_tokens[pi];
                clause.as_bytes()[prev.end..n_tok.start]
                    .iter()
                    .all(u8::is_ascii_whitespace)
                    && (classify_numeric_token(prev.text) == Some(false)
                        || matches!(prev.text, "no" | "zero" | "not" | "none"))
            });
        let positive_count_with_failures = has_nonzero_fail
            && idx.checked_sub(1).is_some_and(|pi| {
                let prev = clause_tokens[pi];
                clause.as_bytes()[prev.end..n_tok.start]
                    .iter()
                    .all(u8::is_ascii_whitespace)
                    && classify_numeric_token(prev.text) == Some(true)
            });
        if !negated_or_zero && !positive_count_with_failures {
            return true;
        }
    }

    false
}

pub(super) fn parse_slash_ratio(tok: &str) -> Option<(u64, u64)> {
    let (a_str, b_str) = tok.split_once('/')?;
    let a = parse_comma_u64(a_str)?;
    let b = parse_comma_u64(b_str)?;
    (b > 0 && a <= b).then_some((a, b))
}

pub(super) fn contains_identifier_disclaimer_segment(ident: &str) -> bool {
    ident.split(['/', '_', '-', '.', ':']).any(|seg| {
        matches!(
            seg,
            "forgot"
                | "theory"
                | "guess"
                | "falsely"
                | "false"
                | "incorrect"
                | "healthy"
                | "works"
                | "fine"
                | "broke"
                | "fake"
                | "bogus"
                | "kidding"
                | "jk"
                | "lied"
                | "lying"
                | "untrue"
                | "fabricated"
                | "hunch"
                | "sike"
                | "actually"
                | "nevermind"
                | "disregard"
                | "unverified"
                | "unconfirmed"
                | "untested"
                | "unchecked"
                | "pending"
                | "todo"
                | "tbd"
                | "tba"
                | "maybe"
                | "probably"
                | "likely"
                | "possibly"
                | "supposed"
                | "assumed"
                | "hypothetical"
                | "theoretical"
                | "skipped"
                | "omitted"
                | "cancelled"
                | "canceled"
                | "aborted"
                | "deferred"
                | "postponed"
                | "planned"
                | "scheduled"
        )
    })
}

pub(super) fn is_strict_source_or_test_path(tok: &str) -> bool {
    const EXTS: &[&str] = &[
        ".rs", ".ts", ".tsx", ".mts", ".cts", ".mjs", ".cjs", ".js", ".jsx", ".py", ".go", ".rb",
        ".java", ".kt", ".swift", ".c", ".cc", ".cpp", ".h", ".hpp", ".cs", ".sh",
    ];
    if tok.is_empty()
        || tok.len() > 160
        || tok.starts_with('/')
        || tok.ends_with('/')
        || tok.starts_with('.')
        || tok.contains("//")
        || tok.contains("..")
        || !tok.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'/' | b'.')
        })
    {
        return false;
    }
    let Some(ext) = EXTS.iter().copied().find(|e| tok.ends_with(e)) else {
        return false;
    };
    let stem = &tok[..tok.len() - ext.len()];
    if stem.is_empty() || stem.ends_with('/') || stem.ends_with('.') {
        return false;
    }
    let has_path_or_test_marker = tok.contains('/')
        || tok.starts_with("test_")
        || tok.contains("_test.")
        || tok.contains(".test.")
        || tok.contains(".spec.");
    has_path_or_test_marker && !contains_identifier_disclaimer_segment(tok)
}

pub(super) fn is_strict_test_identifier(tok: &str) -> bool {
    if tok.is_empty() || tok.len() > 128 {
        return false;
    }
    if tok.contains("::") {
        let mut seg_count = 0usize;
        let mut has_test_seg = false;
        let mut sub_words = 0usize;
        for seg in tok.split("::") {
            if seg.is_empty()
                || !seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            {
                return false;
            }
            seg_count += 1;
            sub_words += seg.split('_').filter(|s| !s.is_empty()).count();
            if seg == "tests" || seg.starts_with("test_") {
                has_test_seg = true;
            }
        }
        return seg_count >= 2
            && has_test_seg
            && sub_words <= 10
            && !contains_identifier_disclaimer_segment(tok);
    }
    let Some(rest) = tok.strip_prefix("test_") else {
        return false;
    };
    if rest.is_empty()
        || !tok
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return false;
    }
    let segs = tok.split('_').filter(|s| !s.is_empty()).count();
    segs <= 6 && !contains_identifier_disclaimer_segment(tok)
}

pub(super) fn is_known_test_runner(tok: &str) -> bool {
    matches!(
        tok,
        "cargo"
            | "pnpm"
            | "npm"
            | "node"
            | "pytest"
            | "vp"
            | "go"
            | "ruff"
            | "vitest"
            | "playwright"
            | "jest"
            | "mocha"
            | "uv"
    )
}

pub(super) fn is_strict_package_name(tok: &str) -> bool {
    !tok.is_empty()
        && tok.len() <= 48
        && tok
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && tok
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && tok.split(['_', '-']).count() <= 4
        && !contains_identifier_disclaimer_segment(tok)
}

pub(super) fn is_valid_json_command_string(cmd: &str) -> bool {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.is_empty() || !is_known_test_runner(parts[0]) {
        return false;
    }
    for (idx, &part) in parts.iter().enumerate().skip(1) {
        let prev = parts[idx - 1];
        let ok = matches!(
            part,
            "test"
                | "nextest"
                | "run"
                | "check"
                | "clippy"
                | "vitest"
                | "playwright"
                | "--test"
                | "--workspace"
                | "--lib"
                | "--all-targets"
                | "--bins"
                | "--tests"
                | "--nocapture"
                | "--exact"
                | "-p"
                | "--package"
                | "-k"
                | "-q"
                | "--quiet"
                | "--"
        ) || (matches!(prev, "-p" | "--package") && is_strict_package_name(part))
            || is_strict_source_or_test_path(part)
            || is_strict_test_identifier(part);
        if !ok {
            return false;
        }
    }
    true
}

/// Validates a structured JSON baseline-proof clause with a strictly closed key allowlist
/// (`base_sha`, `ref_sha`, `command`, `cmd`, `baseline_failed`, `matched_failure_ids`,
/// `worktree`), a valid ancestor git ref or strict hex SHA, `baseline_failed >= 1`, and
/// prose-free optional fields.
pub(super) fn parse_structured_baseline_proof_json(clause: &str) -> bool {
    if !(clause.starts_with('{') && clause.ends_with('}')) {
        return false;
    }
    let Ok(serde_json::Value::Object(map)) =
        fc_core::parse_json_value_rejecting_duplicate_keys(clause)
    else {
        return false;
    };
    if map.is_empty() {
        return false;
    }
    for key in map.keys() {
        if !matches!(
            key.as_str(),
            "base_sha"
                | "ref_sha"
                | "command"
                | "cmd"
                | "baseline_failed"
                | "matched_failure_ids"
                | "worktree"
        ) {
            return false;
        }
    }

    let mut has_valid_ref = false;
    for ref_key in ["base_sha", "ref_sha"] {
        if let Some(val) = map.get(ref_key) {
            let Some(s) = val.as_str() else {
                return false;
            };
            if !is_valid_baseline_git_ref(s) {
                return false;
            }
            has_valid_ref = true;
        }
    }
    if !has_valid_ref {
        return false;
    }

    let Some(failed_count) = map
        .get("baseline_failed")
        .and_then(serde_json::Value::as_u64)
    else {
        return false;
    };
    if failed_count < 1 {
        return false;
    }

    for cmd_key in ["command", "cmd"] {
        if let Some(val) = map.get(cmd_key) {
            let Some(s) = val.as_str() else {
                return false;
            };
            if !is_valid_json_command_string(s) {
                return false;
            }
        }
    }

    if let Some(wt) = map.get("worktree") {
        let wt_ok = match wt {
            serde_json::Value::Bool(b) => *b,
            serde_json::Value::String(s) => {
                s.len() >= 2
                    && s.len() <= 160
                    && (s.starts_with('/')
                        || s.starts_with(".worktrees/")
                        || s.starts_with("worktrees/"))
                    && !s.contains("..")
                    && s.bytes().all(|b| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || matches!(b, b'_' | b'-' | b'/' | b'.')
                    })
                    && !contains_identifier_disclaimer_segment(s)
            }
            serde_json::Value::Null
            | serde_json::Value::Number(_)
            | serde_json::Value::Array(_)
            | serde_json::Value::Object(_) => false,
        };
        if !wt_ok {
            return false;
        }
    }

    if let Some(ids) = map.get("matched_failure_ids") {
        let Some(arr) = ids.as_array() else {
            return false;
        };
        if arr.is_empty() {
            return false;
        }
        for item in arr {
            let Some(s) = item.as_str() else {
                return false;
            };
            if !(is_strict_source_or_test_path(s) || is_strict_test_identifier(s)) {
                return false;
            }
        }
    }

    true
}

/// Tokenizes a clause for the closed positive baseline-proof grammar, splitting on ASCII
/// whitespace and structural delimiters `()[]{}:,;'"` plus em/en dashes (`—`, `–`), while
/// keeping `-`, `_`, `/`, `.`, `~`, `^`, `=`, `%`, thousands-grouped commas (`1,000`), and
/// Rust `::` paths intact — and keeping unrecognized symbols/non-ASCII characters attached so
/// they are rejected immediately by the closed token allowlist.
pub(super) fn tokenize_closed_baseline_clause(clause: &str) -> Vec<&str> {
    let bytes = clause.as_bytes();
    let mut out = Vec::new();
    let mut start: Option<usize> = None;

    for (idx, ch) in clause.char_indices() {
        let is_thousands_comma = ch == ','
            && start.is_some_and(|st| {
                idx > st
                    && bytes[st..idx]
                        .iter()
                        .all(|b| b.is_ascii_digit() || *b == b',')
                    && bytes[idx - 1].is_ascii_digit()
                    && idx + 3 < bytes.len()
                    && bytes[idx + 1].is_ascii_digit()
                    && bytes[idx + 2].is_ascii_digit()
                    && bytes[idx + 3].is_ascii_digit()
                    && !bytes.get(idx + 4).is_some_and(u8::is_ascii_digit)
            });
        let is_rust_path_colon = ch == ':'
            && ((idx > 0
                && (bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_')
                && bytes.get(idx + 1) == Some(&b':')
                && bytes
                    .get(idx + 2)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_'))
                || (idx >= 2
                    && bytes[idx - 1] == b':'
                    && (bytes[idx - 2].is_ascii_alphanumeric() || bytes[idx - 2] == b'_')
                    && bytes
                        .get(idx + 1)
                        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')));
        let is_sep = ch.is_ascii_whitespace()
            || matches!(ch, '(' | ')' | '[' | ']' | ';' | '\'' | '"' | '—' | '–')
            || (ch == ',' && !is_thousands_comma)
            || (ch == ':' && !is_rust_path_colon);

        if is_sep {
            if let Some(st) = start.take() {
                let raw = &clause[st..idx];
                let tok = if raw.len() > 1 {
                    raw.strip_suffix('.').unwrap_or(raw)
                } else {
                    raw
                };
                if !tok.is_empty() {
                    out.push(tok);
                }
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }

    if let Some(st) = start {
        let raw = &clause[st..];
        let tok = if raw.len() > 1 {
            raw.strip_suffix('.').unwrap_or(raw)
        } else {
            raw
        };
        if !tok.is_empty() {
            out.push(tok);
        }
    }

    out
}

pub(super) fn is_valid_baseline_kv_token(tok: &str, allow_positive_passed: bool) -> bool {
    let Some((key, val)) = tok.split_once('=') else {
        return false;
    };
    match key {
        "base_sha" | "ref_sha" | "merge-base" => is_valid_baseline_git_ref(val),
        "baseline_failed" | "failed" | "failures" | "errors" => {
            if let Some((a, b)) = parse_slash_ratio(val) {
                a > 0 && a <= b
            } else {
                parse_comma_u64(val).is_some_and(|n| n >= 1)
            }
        }
        "exit" | "exit_code" | "rc" => val.parse::<u16>().is_ok_and(|n| (1..=255).contains(&n)),
        "cmd" | "command" => is_known_test_runner(val),
        "passed" => {
            if let Some((a, b)) = parse_slash_ratio(val) {
                a < b
            } else {
                parse_comma_u64(val).is_some_and(|n| n == 0 || allow_positive_passed)
            }
        }
        _ => false,
    }
}

/// Returns true when `toks[idx]` (`"passed"`) is explicitly quantified either by a zero/partial
/// pass count/ratio (`0 passed`, `0/10 passed`, `0 of 10 passed`, `2/3 passed`) OR — when
/// `allow_positive_passed` is true (an explicit non-zero failure count is present in the same
/// section, e.g. `test result: FAILED. 5 passed; 10 failed`) — by a positive integer count.
pub(super) fn is_quantified_passed_token(
    toks: &[&str],
    idx: usize,
    allow_positive_passed: bool,
) -> bool {
    // 1. Preceding `<M> [out] of [the] <N> [tests|checks]` ratio with `M < N`.
    let mut denom_pos = idx;
    if denom_pos > 0 && matches!(toks[denom_pos - 1], "test" | "tests" | "check" | "checks") {
        denom_pos -= 1;
    }
    if denom_pos >= 3
        && let Some(denom) = parse_comma_u64(toks[denom_pos - 1])
        && denom > 0
    {
        let mut pos = denom_pos - 1;
        if pos > 0 && toks[pos - 1] == "the" {
            pos -= 1;
        }
        if pos > 0 && toks[pos - 1] == "of" {
            pos -= 1;
            if pos > 0 && toks[pos - 1] == "out" {
                pos -= 1;
            }
            if pos > 0
                && let Some(num) = parse_comma_u64(toks[pos - 1])
            {
                return num < denom;
            }
            return false;
        }
    }

    let prev = idx.checked_sub(1).and_then(|pi| toks.get(pi).copied());
    let next = toks.get(idx + 1).copied();

    // 2. Adjacent partial slash ratio (`0/10 passed`, `2/3 passed`, `passed: 0/10`).
    if prev.is_some_and(|t| parse_slash_ratio(t).is_some_and(|(a, b)| a < b))
        || next.is_some_and(|t| parse_slash_ratio(t).is_some_and(|(a, b)| a < b))
    {
        return true;
    }

    // 3. Adjacent explicit zero (`0 passed`, `passed: 0`).
    if prev.is_some_and(|t| parse_comma_u64(t) == Some(0))
        || next.is_some_and(|t| parse_comma_u64(t) == Some(0))
    {
        return true;
    }

    // 4. Adjacent positive count ONLY when accompanied by an explicit non-zero failure count.
    if allow_positive_passed
        && (prev.is_some_and(|t| parse_comma_u64(t).is_some_and(|n| n >= 1))
            || next.is_some_and(|t| parse_comma_u64(t).is_some_and(|n| n >= 1)))
    {
        return true;
    }

    false
}

/// Returns true when `clause` contains an explicit non-zero failure count (`10 failed`,
/// `failed: 10`, `baseline_failed=10`, `2 errors`, `2/10 failed`, `2 of 10 failed`) — distinct
/// from partial pass ratios (`0/10 passed`).
pub(super) fn clause_has_explicit_failure_count(clause: &str, tokens: &[WordSpan<'_>]) -> bool {
    for (idx, tok) in tokens.iter().enumerate() {
        if is_failure_noun(tok.text)
            && (find_preceding_failure_quantifier(tokens, idx, clause) == Some(true)
                || find_following_failure_quantifier(tokens, idx, clause) == Some(true))
        {
            return true;
        }
    }
    for idx in 0..tokens.len().saturating_sub(1) {
        let a_tok = tokens[idx];
        let b_tok = tokens[idx + 1];
        if clause[a_tok.end..b_tok.start].trim() != "/" {
            continue;
        }
        let (Some(a), Some(b)) = (parse_comma_u64(a_tok.text), parse_comma_u64(b_tok.text)) else {
            continue;
        };
        if b > 0 && a > 0 && ratio_has_adjacent_word(clause, tokens, idx, idx + 1, is_failure_noun)
        {
            return true;
        }
    }
    for (a_idx, b_idx, a, _) in parse_of_ratios(clause, tokens) {
        if a > 0 && ratio_has_adjacent_word(clause, tokens, a_idx, b_idx, is_failure_noun) {
            return true;
        }
    }
    false
}

/// Closed positive vocabulary gate: EVERY token in `clause` MUST belong to one of the strict
/// positive baseline-proof classes (valid git ref/SHA/KV, valid failure count/ratio, closed
/// factual vocabulary with contextual guards on `clean`/`passed`/`skipped`/`0`, or strict
/// prose-free source path / `test_*` identifier). Any single unrecognized English word
/// immediately returns `false`.
pub(super) fn clause_satisfies_closed_positive_grammar(
    clause: &str,
    is_leading_clause: bool,
    allow_positive_passed: bool,
) -> bool {
    if !is_leading_clause && clause.starts_with('{') && clause.ends_with('}') {
        return parse_structured_baseline_proof_json(clause);
    }

    let toks = tokenize_closed_baseline_clause(clause);
    if toks.is_empty() {
        return false;
    }

    let leading_has_explicit_fail = is_leading_clause
        && clause_has_explicit_failure_count(clause, &tokenize_alnum_spans(clause));

    for (idx, &tok) in toks.iter().enumerate() {
        let prev = idx.checked_sub(1).and_then(|pi| toks.get(pi).copied());
        let next = toks.get(idx + 1).copied();

        // (a) Git ref / SHA / KV proof token / baseline branch name
        if is_valid_baseline_git_ref(tok)
            || is_valid_baseline_kv_token(tok, allow_positive_passed)
            || matches!(tok, "origin/master" | "origin/main" | "master" | "main")
        {
            continue;
        }

        // (b) Pure integer or failure/pass ratio
        if let Some(n) = parse_comma_u64(tok) {
            if n >= 1 {
                continue;
            }
            // `0` is only permitted in explicitly non-contradictory counters (`0 skipped`,
            // `0 ignored`, `0 passed`, `0 of N passed`, `0 out of N passed`, or a leading
            // secondary counter like `0 failed; 20 errors` in a clause without nonzero failures).
            let zero_ok = matches!(
                next,
                Some("skipped" | "ignored" | "measured" | "filtered" | "passed")
            ) || prev == Some("passed")
                || (next == Some("of")
                    && toks
                        .get(idx + 2..(idx + 5).min(toks.len()))
                        .is_some_and(|tail| tail.contains(&"passed")))
                || (next == Some("out")
                    && toks.get(idx + 2) == Some(&"of")
                    && toks
                        .get(idx + 3..(idx + 6).min(toks.len()))
                        .is_some_and(|tail| tail.contains(&"passed")))
                || (is_leading_clause
                    && !leading_has_explicit_fail
                    && matches!(
                        next,
                        Some("failed" | "failures" | "errors" | "critical" | "high")
                    ));
            if zero_ok {
                continue;
            }
            return false;
        }

        if let Some((a, b)) = parse_slash_ratio(tok) {
            let adj_passed = prev == Some("passed") || next == Some("passed");
            let adj_failure = prev.is_some_and(|t| {
                matches!(
                    t,
                    "fail"
                        | "failed"
                        | "fails"
                        | "failing"
                        | "failure"
                        | "failures"
                        | "error"
                        | "errors"
                )
            }) || next.is_some_and(|t| {
                matches!(
                    t,
                    "fail"
                        | "failed"
                        | "fails"
                        | "failing"
                        | "failure"
                        | "failures"
                        | "error"
                        | "errors"
                )
            });
            let ratio_ok = if a == 0 {
                adj_passed
            } else if a == b {
                adj_failure
            } else {
                true
            };
            if ratio_ok {
                continue;
            }
            return false;
        }

        // (c) Strict closed factual baseline-proof vocabulary
        if matches!(
            tok,
            // Reproduction / confirmation
            "reproduced"
                | "reproduces"
                | "replicated"
                | "confirmed"
                | "verified"
                | "observed"
                | "matched"
                | "matches"
                | "same"
                | "identical"
                | "identically"
                | "exact"
                | "pre-existing"
                | "preexisting"
                | "existing"
                | "also"
                | "still"
                | "already"
                // Failure / test nouns
                | "fail"
                | "failed"
                | "fails"
                | "failing"
                | "failure"
                | "failures"
                | "error"
                | "errors"
                | "test"
                | "tests"
                | "check"
                | "checks"
                | "suite"
                | "result"
                | "results"
                | "exit"
                | "code"
                | "status"
                | "baseline_failed"
                | "matched_failure_ids"
                // Baseline / git surface words
                | "baseline"
                | "base"
                | "sha"
                | "base_sha"
                | "ref_sha"
                | "merge-base"
                | "merge"
                | "unchanged"
                | "git"
                | "worktree"
                | "checkout"
                | "stash"
                | "repo"
                | "tree"
                | "working"
                | "commit"
                | "ref"
                | "branch"
                | "head"
                | "cmd"
                | "command"
                // Minimal grammatical glue
                | "on"
                | "in"
                | "at"
                | "via"
                | "with"
                | "using"
                | "from"
                | "of"
                | "the"
                | "a"
                | "an"
                | "and"
                | "to"
                | "by"
                // Runner flags
                | "--test"
                | "--workspace"
                | "--lib"
                | "--all-targets"
                | "--bins"
                | "--tests"
                | "-p"
                | "--package"
        ) || is_known_test_runner(tok)
        {
            continue;
        }

        // Package name argument immediately after `-p` / `--package`
        if matches!(prev, Some("-p" | "--package")) && is_strict_package_name(tok) {
            continue;
        }

        // Contextual `"clean"`: ONLY immediately before a git workspace noun (`clean worktree`,
        // `clean checkout`, `clean repo`, `clean tree`, `clean git worktree`, `clean working tree`).
        if tok == "clean" {
            let clean_ok = matches!(next, Some("worktree" | "checkout" | "repo" | "tree"))
                || (matches!(next, Some("git" | "working"))
                    && matches!(
                        toks.get(idx + 2).copied(),
                        Some("worktree" | "checkout" | "repo" | "tree")
                    ));
            if clean_ok {
                continue;
            }
            return false;
        }

        // Contextual `"passed"`: ONLY when quantified by a partial/zero ratio or alongside an
        // explicit non-zero failure count.
        if tok == "passed" {
            if is_quantified_passed_token(&toks, idx, allow_positive_passed) {
                continue;
            }
            return false;
        }

        // Contextual `"skipped"` / `"ignored"` / `"measured"` / `"filtered"`: ONLY after `0`.
        if matches!(tok, "skipped" | "ignored" | "measured" | "filtered") {
            if prev.is_some_and(|t| parse_comma_u64(t) == Some(0)) {
                continue;
            }
            return false;
        }

        // Contextual `"out"`: ONLY in `0 filtered out`, `<M> out of <N> passed`, or leading `timed out`.
        if tok == "out" {
            let out_ok = prev == Some("filtered")
                || (prev.is_some_and(|t| parse_comma_u64(t).is_some()) && next == Some("of"))
                || (is_leading_clause && prev == Some("timed"));
            if out_ok {
                continue;
            }
            return false;
        }

        // Leading-clause-only test-failure summary vocabulary (never accepted inside baseline clauses).
        if is_leading_clause
            && matches!(
                tok,
                "flaky"
                    | "unrelated"
                    | "broken"
                    | "regression"
                    | "regressions"
                    | "compilation"
                    | "lint"
                    | "type"
                    | "unit"
                    | "integration"
                    | "e2e"
                    | "warning"
                    | "warnings"
                    | "critical"
                    | "high"
                    | "medium"
                    | "low"
                    | "timeout"
                    | "timed"
                    | "seed"
                    | "depending"
                    | "timing"
                    | "race"
                    | "env"
                    | "ci"
            )
        {
            continue;
        }

        // (d) Explicit file path or test-case identifier (prose-free)
        if is_strict_source_or_test_path(tok) || is_strict_test_identifier(tok) {
            continue;
        }

        return false;
    }

    true
}

/// Returns true ONLY when `lower` contains ZERO unperformed/negated/conditional/interrogative/
/// modal/uncertain/deferred/clean-baseline/current-only disclaimers, EVERY clause satisfies the
/// closed positive baseline-proof grammar (or structured JSON baseline proof schema), AND it
/// establishes a completed failure-reproduction outcome against an identified baseline target
/// without reporting zero failures or a clean pass on or after that baseline clause.
pub(super) fn has_affirmative_baseline_proof(lower: &str, tokens: &[WordSpan<'_>]) -> bool {
    if has_negated_baseline_disclaimer(lower, tokens) {
        return false;
    }

    let clauses = split_baseline_clauses(lower);
    if clauses.is_empty() {
        return false;
    }

    let Some(first_baseline_idx) = clauses.iter().position(|&clause| {
        clause_is_baseline_bearing(clause)
            || clause_has_cross_clause_reproduction_predicate(clause)
            || (clause.starts_with('{') && clause.ends_with('}'))
    }) else {
        return false;
    };

    let leading_clauses = &clauses[..first_baseline_idx];
    let baseline_clauses = &clauses[first_baseline_idx..];

    for &clause in baseline_clauses {
        if !(clause.starts_with('{') && clause.ends_with('}'))
            && clause_reports_zero_failures_or_clean_pass(clause)
        {
            return false;
        }
    }

    let mut any_valid_structured_json = false;
    let mut any_baseline_explicit_failure_count = false;
    let mut any_baseline_failure_or_partial = false;
    for &clause in baseline_clauses {
        if clause.starts_with('{') && clause.ends_with('}') {
            if !parse_structured_baseline_proof_json(clause) {
                return false;
            }
            any_valid_structured_json = true;
            any_baseline_explicit_failure_count = true;
            any_baseline_failure_or_partial = true;
            continue;
        }
        let clause_tokens = tokenize_alnum_spans(clause);
        if clause_has_explicit_failure_count(clause, &clause_tokens) {
            any_baseline_explicit_failure_count = true;
            any_baseline_failure_or_partial = true;
        } else if has_partial_pass_fraction(clause)
            || has_partial_of_ratio(clause, &clause_tokens)
            || clause_has_explicit_zero_pass(clause, &clause_tokens)
        {
            any_baseline_failure_or_partial = true;
        }
    }

    if !any_baseline_failure_or_partial
        && baseline_clauses.iter().any(|&clause| {
            !(clause.starts_with('{') && clause.ends_with('}')) && {
                let clause_tokens = tokenize_alnum_spans(clause);
                clause_has_bare_pass_verdict(clause, &clause_tokens)
            }
        })
    {
        return false;
    }

    // Closed positive grammar gate on EVERY baseline/trailing clause (`first_baseline_idx..`).
    for &clause in baseline_clauses {
        if !clause_satisfies_closed_positive_grammar(
            clause,
            false,
            any_baseline_explicit_failure_count,
        ) {
            return false;
        }
    }

    // Closed positive grammar gate on EVERY leading clause (`0..first_baseline_idx`) so moving
    // arbitrary free-text disclaimers before `; reproduced on baseline HEAD~1` is ALSO blocked.
    let any_leading_explicit_failure_count = leading_clauses.iter().any(|&clause| {
        let clause_tokens = tokenize_alnum_spans(clause);
        clause_has_explicit_failure_count(clause, &clause_tokens)
    });
    for &clause in leading_clauses {
        if !clause_satisfies_closed_positive_grammar(
            clause,
            true,
            any_leading_explicit_failure_count,
        ) {
            return false;
        }
    }

    if any_valid_structured_json {
        return true;
    }

    for (idx, clause) in clauses.iter().enumerate() {
        let has_cross_pred = clause_has_cross_clause_reproduction_predicate(clause);
        let has_same_clause_pred =
            !has_cross_pred && clause_has_same_clause_failure_target_predicate(clause);
        if !has_cross_pred && !has_same_clause_pred {
            continue;
        }
        if clause_has_explicit_baseline_target(clause) {
            return true;
        }
        if !clause_is_current_or_local_only(clause) && clause_has_bare_commit_sha(clause) {
            return true;
        }
        if has_cross_pred
            && !clause_is_current_or_local_only(clause)
            && (idx
                .checked_sub(1)
                .is_some_and(|prev| clause_has_explicit_baseline_target(clauses[prev]))
                || clauses
                    .get(idx + 1)
                    .is_some_and(|next| clause_has_explicit_baseline_target(next)))
        {
            return true;
        }
    }
    false
}

/// Scans backwards up to 2 intervening qualifier tokens before `tokens[idx]` (e.g.
/// `20 compilation errors`, `5 lint errors`, `4 unit tests failed`, `1,000 tests failed`,
/// `0 compilation errors`, `0 of 10 failed`, `0 out of 10 errors`, `0% failed`,
/// `no unit test failures`) while never crossing clause punctuation or verdict/conjunction
/// boundaries.
pub(super) fn find_preceding_failure_quantifier(
    tokens: &[WordSpan<'_>],
    idx: usize,
    lower: &str,
) -> Option<bool> {
    let max_back = idx.min(3);
    for back in 1..=max_back {
        let cur_idx = idx - back;
        let cur = tokens[cur_idx];
        let next = tokens[cur_idx + 1];
        let gap = &lower[cur.end..next.start];
        let is_pct_gap = back == 1
            && gap.contains('%')
            && gap
                .chars()
                .all(|c| c.is_ascii_whitespace() || matches!(c, '%' | '-'));
        if !is_pct_gap && !gap.chars().all(|c| c.is_ascii_whitespace() || c == '-') {
            break;
        }
        if let Some(is_nonzero) = classify_numeric_token(cur.text) {
            if is_pct_gap
                && cur_idx > 0
                && &lower[tokens[cur_idx - 1].end..cur.start] == "."
                && let Some(int_nonzero) = classify_numeric_token(tokens[cur_idx - 1].text)
            {
                return Some(int_nonzero || is_nonzero);
            }
            if !is_pct_gap
                && let Some(num_is_nonzero) = find_ratio_numerator(tokens, cur_idx, lower)
            {
                return Some(num_is_nonzero);
            }
            return Some(is_nonzero);
        }
        if is_pct_gap {
            break;
        }
        if matches!(
            cur.text,
            "no" | "zero" | "without" | "none" | "nothing" | "nil"
        ) {
            return Some(false);
        }
        // Stop scanning past verdict/conjunction/punctuation-like clause words so an earlier
        // passing count (`120 passed and errors: 0`) never leaks across clauses.
        if matches!(
            cur.text,
            "pass"
                | "passed"
                | "passing"
                | "ok"
                | "triaged"
                | "triage"
                | "and"
                | "or"
                | "but"
                | "with"
                | "from"
                | "for"
                | "fixed"
                | "resolved"
                | "verified"
                | "rechecked"
                | "warning"
                | "warnings"
                | "critical"
                | "high"
                | "medium"
                | "low"
        ) {
            break;
        }
    }
    None
}

/// Returns true only when `verified_by` dismisses an actual failing/broken/skipped test or check
/// as `"pre-existing"` / `"flaky"` / `"unrelated"` / `"existing failure"` without affirmative,
/// un-negated baseline reproduction proof — using comma-aware token-boundary numeric parsing and
/// up to 2 intervening qualifier tokens so `"10 failed"`, `"1,000 failed"`, and
/// `"20 compilation errors"` are caught reliably while `"0 failed; 1 pre-existing M/3L triaged"`
/// and concrete baseline reproductions are allowed cleanly.
pub fn claims_unproven_preexisting_failure(verified_by: &str) -> bool {
    let lower = verified_by.to_ascii_lowercase();
    let has_strong_excuse = lower.contains("pre-existing")
        || lower.contains("preexisting")
        || lower.contains("flaky")
        || lower.contains("unrelated failure")
        || lower.contains("existing failure");
    let has_unrelated_excuse = lower.contains("unrelated");
    if !has_strong_excuse && !has_unrelated_excuse {
        return false;
    }

    let tokens = tokenize_alnum_spans(&lower);
    if has_affirmative_baseline_proof(&lower, &tokens) {
        return false;
    }

    let mut has_nonzero_failure_counter = false;
    let mut has_zero_failure_counter = false;
    let mut has_unquantified_failure_or_skip = false;
    let mut has_zero_sev_summary = false;
    let mut has_passing_or_triage_token = false;

    for (idx, tok) in tokens.iter().enumerate() {
        let prev_attached = idx.checked_sub(1).map(|pi| tokens[pi]).filter(|prev| {
            lower[prev.end..tok.start]
                .chars()
                .all(|c| c.is_ascii_whitespace() || c == '-')
        });
        let next_attached = tokens.get(idx + 1).copied().filter(|next| {
            lower[tok.end..next.start]
                .chars()
                .all(|c| c.is_ascii_whitespace() || matches!(c, ':' | '='))
        });

        let prev_num = prev_attached.and_then(|p| classify_numeric_token(p.text));
        let prev_zero_word =
            prev_attached.is_some_and(|p| matches!(p.text, "no" | "zero" | "without"));
        let next_num = next_attached.and_then(|n| classify_numeric_token(n.text));

        match tok.text {
            "fail" | "failed" | "failing" | "failure" | "failures" => {
                if let Some(is_nonzero) = find_preceding_failure_quantifier(&tokens, idx, &lower) {
                    if is_nonzero {
                        has_nonzero_failure_counter = true;
                    } else {
                        has_zero_failure_counter = true;
                    }
                } else if let Some(is_nonzero) = next_num {
                    if is_nonzero {
                        has_nonzero_failure_counter = true;
                    } else {
                        has_zero_failure_counter = true;
                    }
                } else if tok.text != "fail" {
                    has_unquantified_failure_or_skip = true;
                }
            }
            "error" | "errors" => {
                if let Some(is_nonzero) = find_preceding_failure_quantifier(&tokens, idx, &lower) {
                    if is_nonzero {
                        has_nonzero_failure_counter = true;
                    } else {
                        has_zero_failure_counter = true;
                    }
                } else if let Some(is_nonzero) = next_num {
                    if is_nonzero {
                        has_nonzero_failure_counter = true;
                    } else {
                        has_zero_failure_counter = true;
                    }
                }
            }
            "skipped" | "skipping" | "ignored" | "dismissed" | "broken" | "xfail" => {
                let explicitly_zero = matches!(prev_num, Some(false))
                    || prev_zero_word
                    || matches!(next_num, Some(false));
                if !explicitly_zero {
                    has_unquantified_failure_or_skip = true;
                }
            }
            "critical" | "high" => {
                if matches!(prev_num, Some(false)) {
                    has_zero_sev_summary = true;
                }
            }
            "passed" | "triaged" | "triage" => {
                has_passing_or_triage_token = true;
            }
            _ => {}
        }
    }

    let mentions_did_not_pass = lower.contains("did not pass")
        || lower.contains("does not pass")
        || lower.contains("doesn't pass");
    let has_any_failure_signal = has_nonzero_failure_counter
        || has_unquantified_failure_or_skip
        || mentions_did_not_pass
        || has_partial_pass_fraction(&lower);

    if has_any_failure_signal {
        return true;
    }

    if !has_strong_excuse {
        // Bare `"unrelated"` without any failure/error/broken/skip signal is not an excuse.
        return false;
    }

    let has_passing_or_triage_summary = has_zero_failure_counter
        || has_zero_sev_summary
        || has_passing_or_triage_token
        || lower.contains("all pass")
        || has_full_pass_fraction(&lower);

    !has_passing_or_triage_summary
}

pub(super) fn parse_comma_u64(s: &str) -> Option<u64> {
    classify_numeric_token(s)?;
    let clean: String = s.chars().filter(|&c| c != ',').collect();
    clean.parse::<u64>().ok()
}

pub(super) fn parse_pass_fractions(lower: &str) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for token in
        lower.split(|c: char| c.is_ascii_whitespace() || matches!(c, '(' | ')' | ';' | '[' | ']'))
    {
        let trimmed = token.trim_matches(|c: char| matches!(c, ':' | '.' | ','));
        if let Some((a_str, b_str)) = trimmed.split_once('/')
            && let (Some(a), Some(b)) = (parse_comma_u64(a_str), parse_comma_u64(b_str))
            && b > 0
        {
            out.push((a, b));
        }
    }
    out
}

pub(super) fn has_partial_pass_fraction(lower: &str) -> bool {
    parse_pass_fractions(lower).into_iter().any(|(a, b)| a < b)
}

pub(super) fn has_full_pass_fraction(lower: &str) -> bool {
    parse_pass_fractions(lower).into_iter().any(|(a, b)| a == b)
}

/// Strips matched inline backtick spans (e.g. `` `[fc_guardrail]` ``) so markdown citations of
/// markers are not misclassified as live runtime bounces, while leaving unpaired FTS5-fragment
/// backticks intact so truncated snippets do not discard real runtime diagnostics.
fn strip_inline_backticks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open_idx) = rest.find('`') {
        out.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + 1..];
        if let Some(close_idx) = after_open.find('`') {
            out.push(' ');
            rest = &after_open[close_idx + 1..];
        } else {
            // Unpaired backtick in an FTS5 fragment: keep the remainder verbatim.
            out.push('`');
            out.push_str(after_open);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Unwraps FTS5 `snippet(..., '[', ']')` highlight brackets around single identifier tokens
/// while preserving real runtime tags like `[fc_guardrail]`.
fn unwrap_fts_highlight_brackets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
            {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b']' {
                let inner = &text[start..end];
                let is_runtime_tag = inner.starts_with("fc_");
                if is_runtime_tag {
                    out.push('[');
                    out.push_str(inner);
                    out.push(']');
                } else {
                    out.push_str(inner);
                }
                i = end + 1;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn line_is_code_or_test_listing(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.is_empty()
        || trimmed.starts_with("[PASS]")
        || trimmed.starts_with("let ")
        || trimmed.starts_with("const ")
        || trimmed.starts_with("pub fn ")
        || trimmed.starts_with("fn ")
        || trimmed.starts_with("for (")
        || trimmed.contains(".contains(")
        || trimmed.contains("assert!(")
        || trimmed.contains("assert_eq!(")
    {
        return true;
    }
    // Rust compiler error gutter (`3057 | ...`) or numbered source listing (`3080: ...`).
    let digit_len = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len > 0 {
        let after_digits = trimmed[digit_len..].trim_start();
        if after_digits.starts_with('|') || after_digits.starts_with(':') {
            return true;
        }
    }
    // File:line grep match at line start (`path/to/file.rs:123:...`), never rejecting a real
    // runtime bounce that happens to mention a source path later in the diagnostic message.
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && !prefix.chars().any(char::is_whitespace)
        && !prefix.starts_with('[')
        && std::path::Path::new(prefix).extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("rs")
                || ext.eq_ignore_ascii_case("ts")
                || ext.eq_ignore_ascii_case("js")
                || ext.eq_ignore_ascii_case("py")
                || ext.eq_ignore_ascii_case("md")
        })
        && rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

/// Returns true only when an FTS5 session snippet represents an actual runtime guardrail or
/// task-gate bounce rather than source code, test fixtures, FTS queries, or Markdown prose quoting
/// FireClick markers.
pub(super) fn is_real_guardrail_or_gate_bounce(snippet: &str) -> bool {
    const RUNTIME_BOUNCE_MARKERS: &[&str] = &[
        "[fc_guardrail]",
        "[fc_monotonic_policy]",
        "[fc_claim_overlap]",
        "[fc_drain_check]",
        "[fc_provenance]",
        "[fc_persistence_gate]",
        "[fc_stuck_loop]",
        "cannot transition task",
    ];
    if is_friction_source_echo(snippet) {
        return false;
    }
    let no_fences = fc_core::store::strip_fenced_code_blocks(snippet);
    for raw_line in no_fences.lines() {
        if line_is_code_or_test_listing(raw_line) {
            continue;
        }
        let no_code = strip_inline_backticks(raw_line);
        let unhighlighted = unwrap_fts_highlight_brackets(&no_code);
        // Double-bracketed `[[fc_guardrail]]` occurs when FTS5 highlights `fc_guardrail` inside `[fc_guardrail]`.
        let normalized = unhighlighted
            .replace("[[", "[")
            .replace("]]", "]")
            .to_ascii_lowercase();
        // Reject string-literal quotes of a marker (`"[fc_provenance]"`, `"[fc_guardrail]"`).
        let unquoted_ok = RUNTIME_BOUNCE_MARKERS.iter().any(|marker| {
            normalized.match_indices(marker).any(|(idx, _)| {
                let prev = if idx > 0 {
                    normalized.as_bytes()[idx - 1]
                } else {
                    b' '
                };
                prev != b'"' && prev != b'\'' && prev != b'\\'
            })
        });
        if unquoted_ok {
            return true;
        }
    }
    false
}

/// Returns true when an FTS5 session snippet is an echo of source code, FTS query literals,
/// macro definitions, JSON-RPC test fixtures, or injected prompt docs rather than a live runtime
/// guardrail/gate bounce.
pub(super) fn is_friction_source_echo(snippet: &str) -> bool {
    if snippet.contains("let reason = format!")
        || snippet.contains("gate_query =")
        || snippet.contains("query = \"\\\"")
        || (snippet.contains("query = ") && snippet.contains(" OR "))
        || snippet.contains("\\\" OR \\\"")
        || snippet.contains("#[error(")
        || snippet.contains("UnmetTaskDependency")
        || snippet.contains("{target:?}")
        || snippet.contains("preToolBlocks")
        || snippet.contains("s1CacheGroup")
        || snippet.contains("\"method\": \"tools/call\"")
        || snippet.contains("\"method\":\"tools/call\"")
        || snippet.contains("run_cli(")
        || snippet.contains("assert!(")
        || snippet.contains("assert_eq!(")
        || snippet.contains("json!(")
        || snippet.contains(".contains(\"")
        || snippet.contains(".unwrap_or(")
        || snippet.contains("[PASS] ")
        || snippet.contains("Expected [[fc_")
        || snippet.contains("Expected [fc_")
        || snippet.contains("Skill mu =")
        || snippet.contains("PASS-PASS")
        || snippet.contains("docs/benchmarks.md")
        || snippet.contains("cacheWrite at")
        || snippet.contains("State & Status Contract")
        || snippet.contains("# Knowledge Brief")
    {
        return true;
    }
    snippet.lines().any(|line| {
        let trimmed = line.trim_start();
        let Some((num, rest)) = trimmed.split_once(':') else {
            return false;
        };
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let code = rest.trim_start();
        code.starts_with("#[")
            || code.starts_with("let ")
            || code.starts_with("pub ")
            || code.starts_with("fn ")
            || code.starts_with("const ")
            || code.starts_with("struct ")
            || code.starts_with("enum ")
            || code.starts_with("//")
            || code.starts_with("|| ")
            || code.starts_with("&& ")
            || code.starts_with("match ")
            || code.starts_with("if ")
            || code.starts_with("return ")
    })
}
