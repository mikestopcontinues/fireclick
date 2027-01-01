use super::{
    AppRuntime, Entry, Layer, SessionHookState, TurnInput, Value, is_non_project_ambient_dir,
    parse_transcript_jsonl, session_state_tag,
};

pub(super) fn is_visual_polish_tweak(low: &str) -> bool {
    let words: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|w| !w.is_empty())
        .collect();
    let has_polish_term = words.iter().any(|w| {
        matches!(
            *w,
            "bold"
                | "italic"
                | "hover"
                | "white"
                | "black"
                | "gray"
                | "grey"
                | "color"
                | "colour"
                | "icon"
                | "icons"
                | "padding"
                | "margin"
                | "spacing"
                | "shadow"
                | "opacity"
                | "underline"
                | "tooltip"
                | "chevron"
                | "gradient"
                | "swatch"
                | "pill"
                | "badge"
        )
    });
    if !has_polish_term {
        return false;
    }
    let has_high_stakes = words.iter().any(|w| {
        matches!(
            *w,
            "security"
                | "secret"
                | "secrets"
                | "token"
                | "auth"
                | "deploy"
                | "production"
                | "database"
                | "schema"
                | "migration"
                | "license"
                | "mit"
                | "billing"
                | "payment"
                | "delete"
                | "drop"
                | "privacy"
                | "encrypt"
                | "tls"
                | "ssh"
                | "wcag"
                | "accessibility"
        )
    });
    !has_high_stakes
}

pub(super) fn is_ephemeral_ui_or_vote_decision(title: &str, _body: &str) -> bool {
    let low = title.to_ascii_lowercase();
    if is_visual_polish_tweak(&low) {
        return true;
    }
    let substantive = low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| {
            !w.is_empty()
                && !matches!(
                    *w,
                    "a" | "b"
                        | "c"
                        | "d"
                        | "e"
                        | "1"
                        | "2"
                        | "3"
                        | "4"
                        | "or"
                        | "and"
                        | "vs"
                        | "pick"
                        | "choose"
                        | "select"
                        | "option"
                        | "options"
                        | "vote"
                        | "which"
                        | "one"
                        | "yes"
                        | "no"
                        | "the"
                        | "to"
                        | "for"
                )
        })
        .count();
    substantive == 0
}

/// Returns `true` ONLY when the local project store contains an active, non-open `HumanDecided`
/// `EntryKind::Rule` with the exact same `id` as `global_rule` AND an explicit `override_global`
/// tag (which `backend.rs` strips for unverified agent callers). Local entries sharing an ID,
/// title, or authority — or non-rule entries such as an answered `Decision` or `Fact` — MUST NEVER
/// suppress an active global `Block` or `Verify` guardrail.
pub(super) fn is_global_guardrail_authorized_override(
    store: &fc_core::KnowledgeStore,
    global_rule: &Entry,
) -> bool {
    matches!(
        store.get_entry(&global_rule.id),
        Ok(Some(local))
            if local.status == fc_core::EntryStatus::Active
                && local.kind == fc_core::EntryKind::Rule
                && !local.open_decision
                && local.id == global_rule.id
                && local.authority == fc_core::Authority::HumanDecided
                && local
                    .tags
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case("override_global"))
    )
}

pub(super) fn normalize_decision_title(raw: &str) -> String {
    raw.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn is_synthetic_or_system_prompt(trimmed: &str) -> bool {
    trimmed.starts_with("<SYSTEM_MESSAGE>")
        || trimmed.starts_with("[Message] timestamp=")
        || trimmed.starts_with("Task id \"")
        || trimmed.starts_with("Command output:")
        || trimmed.starts_with("The following is a <SYSTEM_MESSAGE>")
}

pub(super) fn strip_markdown_list_prefix(raw_line: &str) -> Option<&str> {
    // Reject 4+-space indented code blocks or tabs before stripping any list marker.
    if raw_line.starts_with("    ") || raw_line.starts_with('\t') {
        return None;
    }
    // Unified diff removed lines (`-Never ...`, `--- a/...`, `-    ...`) start with `-` at col 0
    // without a single space into prose.
    if raw_line.starts_with('-') && !raw_line.starts_with("- ") {
        return None;
    }
    let trimmed = raw_line.trim();
    if let Some(rest) = trimmed.strip_prefix("- ") {
        return Some(rest.trim());
    }
    if let Some(rest) = trimmed.strip_prefix("* ") {
        return Some(rest.trim());
    }
    let bytes = trimmed.as_bytes();
    let mut digit_end = 0;
    while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
        digit_end += 1;
    }
    if digit_end > 0
        && digit_end + 1 < bytes.len()
        && matches!(bytes[digit_end], b'.' | b')')
        && bytes[digit_end + 1].is_ascii_whitespace()
    {
        return Some(trimmed[digit_end + 1..].trim());
    }
    Some(trimmed)
}

pub(super) fn is_code_or_quoted_non_directive_line(raw_line: &str, trimmed_line: &str) -> bool {
    // Skip indented code blocks, blockquotes, unified diffs, and comments/JSON/string literals.
    if raw_line.starts_with("    ")
        || raw_line.starts_with('\t')
        || raw_line.trim_start().starts_with('>')
        || raw_line.starts_with('+')
        || (raw_line.starts_with('-') && !raw_line.starts_with("- "))
        || raw_line.starts_with("@@")
        || raw_line.starts_with("diff ")
    {
        return true;
    }
    let raw_trimmed = raw_line.trim();
    if raw_trimmed.starts_with('"')
        || raw_trimmed.starts_with('\'')
        || raw_trimmed.starts_with(['\u{201C}', '\u{2018}'])
        || raw_trimmed.starts_with('`')
        || raw_trimmed.starts_with("//")
        || raw_trimmed.starts_with("/*")
        || raw_trimmed.starts_with('#')
        || raw_trimmed.starts_with('|')
        || raw_trimmed.starts_with("**")
        || raw_trimmed.starts_with('{')
        || raw_trimmed.starts_with('[')
        || raw_trimmed.starts_with('<')
        || trimmed_line.starts_with('"')
        || trimmed_line.starts_with('\'')
        || trimmed_line.starts_with(['\u{201C}', '\u{2018}'])
        || trimmed_line.starts_with('`')
        || trimmed_line.starts_with("**")
    {
        return true;
    }
    // Skip Rust/TypeScript/JSON code or test assertion fragments pasted in prose or logs,
    // while allowing genuine technical directives containing paths like `std::process::exit`.
    trimmed_line.contains("assert!(")
        || trimmed_line.contains("assert_eq!(")
        || trimmed_line.contains("assert_ne!(")
        || trimmed_line.contains("expect(")
        || trimmed_line.contains("println!(")
        || trimmed_line.contains("format!(")
        || trimmed_line.contains("=> ")
        || trimmed_line.contains("\": ")
        || trimmed_line.ends_with("\",")
        || trimmed_line.ends_with("\");")
}

/// Collapses all Unicode whitespace runs (`str::split_whitespace`) into single ASCII spaces
/// and lowercases so directive prefixes (`Stop `, `Never `, `Always `, etc.) are classified
/// identically regardless of tabs, NBSP (`U+00A0`), or other Unicode whitespace separators.
pub(super) fn normalize_directive_text_lower(line: &str) -> String {
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Returns `true` if `s` contains any ASCII or Unicode quotation mark used to mention/cite text
/// rather than assert it. Intra-word apostrophes (`don't`, `user's`, `I'm`, `can’t`) where `'` or
/// `’` is strictly flanked by alphabetic characters on both sides are permitted.
pub(super) fn contains_quotation_mark(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    for (idx, &c) in chars.iter().enumerate() {
        if matches!(
            c,
            '"' | '\u{201C}' // “
                | '\u{201D}' // ”
                | '\u{201E}' // „
                | '\u{201F}' // ‟
                | '\u{FF02}' // ＂
                | '\u{00AB}' // «
                | '\u{00BB}' // »
                | '\u{2039}' // ‹
                | '\u{203A}' // ›
                | '\u{2018}' // ‘
                | '\u{201A}' // ‚
                | '\u{201B}' // ‛
                | '\u{FF07}' // ＇
                | '\u{300C}' // 「
                | '\u{300D}' // 」
                | '\u{300E}' // 『
                | '\u{300F}' // 』
        ) {
            return true;
        }
        if matches!(c, '\'' | '\u{2019}') {
            let prev_alpha = idx > 0 && chars[idx - 1].is_alphabetic();
            let next_alpha = idx + 1 < chars.len() && chars[idx + 1].is_alphabetic();
            if !(prev_alpha && next_alpha) {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_unicode_sentence_or_clause_terminator(c: char) -> bool {
    matches!(
        c,
        '!' | '?'
            | ';'
            | '\u{00A1}' // ¡ inverted exclamation
            | '\u{00BF}' // ¿ inverted question
            | '\u{037E}' // ; Greek question mark
            | '\u{055E}' // ՞ Armenian question mark
            | '\u{0589}' // ։ Armenian full stop
            | '\u{061B}' // ؛ Arabic semicolon
            | '\u{061F}' // ؟ Arabic question mark
            | '\u{06D4}' // ۔ Arabic full stop
            | '\u{0964}' // । Devanagari danda
            | '\u{0965}' // ॥ Devanagari double danda
            | '\u{10FB}' // ჻ Georgian paragraph separator
            | '\u{1362}' // ። Ethiopic full stop
            | '\u{1364}' // ፤ Ethiopic semicolon
            | '\u{1803}' // ᠃ Mongolian full stop
            | '\u{1809}' // ᠉ Manchu full stop
            | '\u{2024}' // ․ one dot leader
            | '\u{2025}' // ‥ two dot leader
            | '\u{2026}' // … horizontal ellipsis
            | '\u{204F}' // ⁏ reversed semicolon
            | '\u{2E2E}' // ⸮ reversed question mark
            | '\u{3002}' // 。 CJK ideographic full stop
            | '\u{FE52}' // ﹒ small full stop
            | '\u{FE54}' // ﹔ small semicolon
            | '\u{FE56}' // ﹖ small question
            | '\u{FE57}' // ﹗ small exclamation
            | '\u{FF01}' // ！ fullwidth exclamation
            | '\u{FF0E}' // ． fullwidth full stop
            | '\u{FF1B}' // ； fullwidth semicolon
            | '\u{FF1F}' // ？ fullwidth question
    )
}

pub(super) fn is_terminal_sentence_punct(c: char) -> bool {
    matches!(
        c,
        '.' | '!'
            | '\u{3002}'
            | '\u{FF01}'
            | '\u{FF0E}'
            | '\u{06D4}'
            | '\u{0964}'
            | '\u{0965}'
            | '\u{0589}'
            | '\u{FE52}'
            | '\u{FE57}'
    )
}

/// Finds the first internal ASCII or Unicode sentence/clause boundary outside inline backtick
/// spans, returning `(boundary_char, boundary_start_byte, rest_start_byte)` within `s.trim()`.
pub(super) fn find_first_internal_sentence_boundary(s: &str) -> Option<(char, usize, usize)> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip at most ONE trailing terminal sentence terminator (so `foo..` or `foo。。` still flags).
    let body = match trimmed.chars().next_back() {
        Some(last) if is_terminal_sentence_punct(last) => {
            &trimmed[..trimmed.len() - last.len_utf8()]
        }
        _ => trimmed,
    };
    let mut in_backticks = false;
    let mut iter = body.char_indices().peekable();
    while let Some((idx, c)) = iter.next() {
        if c == '`' {
            in_backticks = !in_backticks;
            continue;
        }
        if in_backticks {
            continue;
        }
        if is_unicode_sentence_or_clause_terminator(c) {
            return Some((c, idx, idx + c.len_utf8()));
        }
        if c == '.' {
            let is_boundary = match iter.peek().copied() {
                None => true,
                Some((_, next)) => {
                    !(next.is_ascii_lowercase()
                        || next.is_ascii_digit()
                        || matches!(next, '/' | '_' | '-' | '*' | '.'))
                }
            };
            if is_boundary {
                return Some((c, idx, idx + 1));
            }
        }
    }
    None
}

pub(super) fn has_internal_sentence_boundary(s: &str) -> bool {
    find_first_internal_sentence_boundary(s).is_some()
}

pub(super) fn strip_inline_backticks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_code = false;
    for c in s.chars() {
        if c == '`' {
            in_code = !in_code;
            out.push(' ');
        } else if !in_code {
            out.push(c);
        }
    }
    out
}

/// Strips one or more stacked leading discourse markers (`And also, `, `Actually, and `, etc.)
/// to a fixed point so prefixed `Stop ...` / `Please stop ...` lines cannot bypass the Stop gate.
pub(super) fn strip_leading_discourse_markers(line: &str) -> &str {
    let mut cur = line.trim_start();
    loop {
        let low = cur.to_ascii_lowercase();
        let mut stripped = None;
        for marker in [
            "also,",
            "also",
            "and,",
            "and",
            "actually,",
            "additionally,",
            "finally,",
            "furthermore,",
            "moreover,",
        ] {
            if let Some(rest_low) = low.strip_prefix(marker)
                && rest_low.chars().next().is_some_and(char::is_whitespace)
            {
                stripped = Some(cur[marker.len()..].trim_start());
                break;
            }
        }
        match stripped {
            Some(next) if next.len() < cur.len() => cur = next,
            _ => return cur,
        }
    }
}

/// Evaluates retraction, revocation, and disavowal signals against a whitespace-normalized
/// lowercase line (used both at whole-prompt scope across newlines and per-line).
pub(super) fn contains_retraction_or_disavowal(low: &str) -> bool {
    const DISAVOWAL_PHRASES: &[&str] = &[
        "not a rule",
        "not our rule",
        "not my rule",
        "not a policy",
        "not a binding",
        "not an instruction",
        "not a requirement",
        "no longer a rule",
        "no longer applies",
        "no longer apply",
        "no longer valid",
        "no longer true",
        "no longer enforce",
        "no longer active",
        "no longer needed",
        "obsolete rule",
        "obsolete policy",
        "obsolete instruction",
        "obsolete constraint",
        "deprecated rule",
        "deprecated policy",
        "invalid rule",
        "wrong rule",
        "false rule",
        "false claim",
        "the old rule:",
        "this old rule",
        "that old rule",
        "an old rule",
        "previous rule",
        "is false",
        "is wrong",
        "is incorrect",
        "is invalid",
        "is obsolete",
        "is deprecated",
        "is retracted",
        "is revoked",
        "is rescinded",
        "is mistaken",
        "is not true",
        "is no longer",
        "was false",
        "was wrong",
        "was incorrect",
        "was invalid",
        "was obsolete",
        "was deprecated",
        "was retracted",
        "was revoked",
        "was rescinded",
        "was mistaken",
        "was deleted",
        "was removed",
        "was dropped",
        "does not apply",
        "do not apply",
        "doesn't apply",
        "doesn\u{2019}t apply",
        "don't apply",
        "don\u{2019}t apply",
        "never mind",
        "scratch that",
        "scratch it",
        "cancel that",
        "cancel it",
        "strike that",
        "strike it",
        "take that back",
        "take this back",
        "take it back",
        "ignore that",
        "ignore it",
        "ignore this rule",
        "ignore this instruction",
        "drop that rule",
        "drop this rule",
        "drop that instruction",
        "drop it",
        "revoke that",
        "revoke this",
        "revoke it",
        "withdraw that",
        "withdraw this rule",
        "withdraw this instruction",
        "withdraw it",
        "undo that",
        "undo it",
        "forget it",
        "i revoke",
        "we revoke",
        "i withdraw",
        "we withdraw",
        "i reject",
        "we reject",
        "i disagree",
        "we disagree",
        "actually keep",
        "actually allow",
        "actually do ",
        "changed my mind",
        "change my mind",
        "stop enforcing ",
        "stop repeating ",
        "do not enforce ",
        "don't enforce ",
        "don\u{2019}t enforce ",
        "do not follow ",
        "don't follow ",
        "don\u{2019}t follow ",
        "do not apply ",
        "don't apply ",
        "don\u{2019}t apply ",
    ];

    let words: Vec<&str> = low
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'' && c != '\u{2019}')
        .filter(|w| !w.is_empty())
        .collect();
    if words.iter().any(|&w| {
        matches!(
            w,
            "retract"
                | "retracted"
                | "retracting"
                | "retracts"
                | "retraction"
                | "rescind"
                | "rescinded"
                | "rescinding"
                | "rescinds"
                | "disavow"
                | "disavowed"
                | "disavowing"
                | "disavows"
                | "disregard"
                | "disregarded"
                | "disregarding"
                | "repeal"
                | "repealed"
                | "repealing"
                | "nevermind"
                | "kidding"
                | "joking"
                | "sarcasm"
                | "sarcastic"
                | "falsehood"
                | "myth"
                | "rumor"
                | "rumour"
                | "untrue"
                | "bogus"
                | "misconception"
        )
    }) {
        return true;
    }

    DISAVOWAL_PHRASES.iter().any(|p| low.contains(p))
}

/// Terminal non-endorsed framing gate evaluated ONCE BEFORE all generic trigger branches so
/// reported speech, documentation quotes, third-party attribution, and hypotheticals can never
/// be overridden by downstream keyword triggers (R14-H3).
pub(super) fn contains_non_endorsed_frame(low: &str) -> bool {
    const NON_ENDORSED_PREFIXES: &[&str] = &[
        "the claim ",
        "that claim ",
        "this claim ",
        "a claim ",
        "the manual ",
        "the docs ",
        "the doc ",
        "the spec ",
        "the guide ",
        "the article ",
        "the blog ",
        "docs say ",
        "docs claim ",
        "docs deny ",
        "tests do not say ",
        "nobody ",
        "no one ",
        "no-one ",
        "if ",
        "whether ",
        "suppose ",
        "imagine ",
        "assuming ",
        "testing whether ",
        "checking whether ",
        "checking if ",
        "verifying whether ",
        "someone said ",
        "someone claimed ",
        "someone ",
        "they said ",
        "they claimed ",
        "we used to ",
        "people mistakenly ",
    ];
    const NON_ENDORSED_SUBSTRINGS: &[&str] = &[
        "claim that",
        "claims that",
        "claimed ",
        "claiming ",
        "rule that",
        "rule saying",
        "rule stating",
        "policy that",
        "policy saying",
        "manual says",
        "manual said",
        "manual claims",
        "docs say",
        "docs said",
        " says ",
        " said ",
        " saying ",
        " stating ",
        " believed ",
        " believe ",
        " assume ",
        " assumed ",
        " assuming ",
        " doubt ",
        " whether ",
        " rejected ",
    ];
    NON_ENDORSED_PREFIXES.iter().any(|p| low.starts_with(p))
        || NON_ENDORSED_SUBSTRINGS.iter().any(|s| low.contains(s))
}

pub(super) fn is_finite_contraction_token(w: &str) -> bool {
    if !w.contains(['\'', '\u{2019}']) {
        return false;
    }
    let normalized = w.replace('\u{2019}', "'");
    if normalized.ends_with("n't")
        || normalized.ends_with("'re")
        || normalized.ends_with("'ve")
        || normalized.ends_with("'ll")
        || normalized.ends_with("'d")
        || normalized.ends_with("'m")
    {
        return true;
    }
    if let Some(stem) = normalized.strip_suffix("'s") {
        // Distinguish pronoun/expletive copula contractions (`it's`, `that's`, `there's`) from
        // ordinary possessive nouns (`user's`, `user’s`, `app's`) so valid directives like
        // `Please stop editing the user’s files.` are preserved.
        return matches!(
            stem,
            "it" | "that" | "this" | "there" | "here" | "what" | "who" | "he" | "she" | "let"
        );
    }
    false
}

pub(super) fn is_finite_aux_or_adverb_token(w: &str) -> bool {
    is_finite_contraction_token(w)
        || matches!(
            w,
            "is" | "are"
                | "was"
                | "were"
                | "be"
                | "has"
                | "have"
                | "had"
                | "can"
                | "could"
                | "will"
                | "would"
                | "shall"
                | "should"
                | "may"
                | "might"
                | "must"
                | "does"
                | "did"
                | "never"
                | "always"
                | "now"
                | "still"
                | "only"
                | "already"
                | "currently"
                | "automatically"
                | "usually"
                | "often"
                | "rarely"
                | "sometimes"
                | "seldom"
                | "not"
        )
}

/// Maps concrete action gerunds permitted in bare `Stop <gerund> ...: <subject> must never <verb>`
/// governing clauses to their exact base verb stem. Excludes all meta-speech/enforcement verbs
/// (`enforcing`, `following`, `applying`, `repeating`, `citing`, `quoting`, `claiming`, etc.) so
/// polarity-mirror verification prevents discarding a disavowing governing clause (R13-H1).
pub(super) fn bare_stop_action_gerund_base_stem(gerund: &str) -> Option<&'static str> {
    match gerund {
        "shrinking" => Some("shrink"),
        "running" => Some("run"),
        "using" => Some("use"),
        "adding" => Some("add"),
        "creating" => Some("create"),
        "editing" => Some("edit"),
        "modifying" => Some("modify"),
        "changing" => Some("change"),
        "touching" => Some("touch"),
        "deleting" => Some("delete"),
        "removing" => Some("remove"),
        "overwriting" => Some("overwrite"),
        "rewriting" => Some("rewrite"),
        "reformatting" => Some("reformat"),
        "fabricating" => Some("fabricate"),
        "inventing" => Some("invent"),
        "guessing" => Some("guess"),
        "swallowing" => Some("swallow"),
        "auto-capturing" => Some("auto-capture"),
        "truncating" => Some("truncate"),
        "dropping" => Some("drop"),
        "skipping" => Some("skip"),
        "printing" => Some("print"),
        "logging" => Some("log"),
        "writing" => Some("write"),
        "mutating" => Some("mutate"),
        "calling" => Some("call"),
        "sending" => Some("send"),
        "pushing" => Some("push"),
        "deploying" => Some("deploy"),
        "exposing" => Some("expose"),
        "leaking" => Some("leak"),
        "caching" => Some("cache"),
        "retiring" => Some("retire"),
        "splitting" => Some("split"),
        "polling" => Some("poll"),
        "lagging" => Some("lag"),
        "blocking" => Some("block"),
        "failing" => Some("fail"),
        "throwing" => Some("throw"),
        "breaking" => Some("break"),
        "merging" => Some("merge"),
        "committing" => Some("commit"),
        "formatting" => Some("format"),
        "retrying" => Some("retry"),
        "spawning" => Some("spawn"),
        "killing" => Some("kill"),
        "closing" => Some("close"),
        "opening" => Some("open"),
        "reading" => Some("read"),
        "parsing" => Some("parse"),
        "injecting" => Some("inject"),
        "emitting" => Some("emit"),
        _ => None,
    }
}

pub(super) fn is_meta_authority_or_disavowal_noun(w: &str) -> bool {
    matches!(
        w,
        "rule"
            | "rules"
            | "policy"
            | "policies"
            | "claim"
            | "claims"
            | "guideline"
            | "guidelines"
            | "instruction"
            | "instructions"
            | "directive"
            | "directives"
            | "ban"
            | "bans"
            | "prohibition"
            | "prohibitions"
            | "restriction"
            | "restrictions"
            | "requirement"
            | "requirements"
            | "check"
            | "checks"
            | "guardrail"
            | "guardrails"
            | "assertion"
            | "assertions"
            | "statement"
            | "statements"
            | "standard"
            | "standards"
            | "constraint"
            | "constraints"
            | "convention"
            | "conventions"
            | "quote"
            | "quotes"
            | "warning"
            | "warnings"
            | "advice"
            | "message"
            | "messages"
            | "banner"
            | "banners"
            | "note"
            | "notes"
            | "handbook"
            | "manual"
            | "spec"
            | "specs"
            | "lie"
            | "lies"
            | "untruth"
            | "obsolete"
            | "outdated"
            | "misleading"
            | "harmful"
            | "false"
            | "wrong"
            | "invalid"
            | "deprecated"
            | "old"
            | "previous"
            | "former"
            | "legacy"
            | "fake"
            | "bogus"
            | "erroneous"
            | "mistaken"
            | "incorrect"
            | "broken"
    )
}

pub(super) fn normalize_content_stem(w: &str) -> &str {
    if w.len() > 4
        && let Some(stem) = w.strip_suffix("ies")
    {
        return stem;
    }
    if w.len() > 3
        && let Some(stem) = w.strip_suffix("es")
        && (stem.ends_with("sh")
            || stem.ends_with("ch")
            || stem.ends_with('s')
            || stem.ends_with('x')
            || stem.ends_with('z'))
    {
        return stem;
    }
    if w.len() > 2
        && !w.ends_with("ss")
        && let Some(stem) = w.strip_suffix('s')
    {
        return stem;
    }
    w
}

pub(super) fn is_content_overlap_stopword(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "a"
            | "an"
            | "this"
            | "that"
            | "these"
            | "those"
            | "all"
            | "any"
            | "every"
            | "each"
            | "my"
            | "our"
            | "your"
            | "in"
            | "on"
            | "at"
            | "to"
            | "for"
            | "of"
            | "from"
            | "with"
            | "by"
            | "into"
            | "onto"
            | "below"
            | "above"
            | "under"
            | "over"
            | "after"
            | "before"
            | "during"
            | "inside"
            | "outside"
            | "without"
            | "via"
            | "and"
            | "or"
            | "but"
            | "as"
            | "it"
            | "its"
            | "them"
            | "their"
    )
}

pub(super) fn has_comma_splice_reversal(low: &str) -> bool {
    low.contains(", i ")
        || low.contains(", we ")
        || low.contains(", actually")
        || low.contains(", wait")
        || low.contains(", never mind")
        || low.contains(", forget ")
}

/// Fail-closed candidate filter for lines beginning with `Stop ` or `Please stop ` (after the
/// shared quotation, retraction, non-endorsed-frame, Unicode-char-length, and question gates).
///
/// **Never discards governing context:** always returns the complete original `full_line` verbatim
/// (never a cropped suffix) so intent reversal by prefix stripping is structurally impossible.
/// Moreover, `capture_explicit_user_corrections` records only `EntryKind::Fact` with
/// `Authority::AgentObserved`, `always_include: false`, and `source_quote: None` — never minting
/// `Authority::HumanStated` from a regex heuristic.
pub(super) fn extract_stop_directive_text<'a>(
    full_line: &'a str,
    effective_line: &'a str,
    effective_low: &str,
) -> Option<&'a str> {
    if let Some(rest) = effective_low.strip_prefix("please stop ") {
        if has_internal_sentence_boundary(effective_line)
            || effective_line.contains([':', ';', '\u{FF1A}', '\u{FF1B}', '\u{2014}', '\u{2013}'])
            || effective_low.contains(" -- ")
            || has_comma_splice_reversal(effective_low)
            || rest.starts_with('`')
        {
            return None;
        }
        let main_no_code = strip_inline_backticks(rest);
        let words: Vec<&str> = main_no_code
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'' && c != '\u{2019}')
            .filter(|w| !w.is_empty())
            .collect();
        let &first = words.first()?;
        let is_allowed_please_gerund = bare_stop_action_gerund_base_stem(first).is_some()
            || matches!(
                first,
                "asking"
                    | "suggesting"
                    | "proposing"
                    | "recommending"
                    | "prompting"
                    | "nagging"
                    | "mentioning"
                    | "trying"
                    | "doing"
                    | "ignoring"
                    | "repeating"
                    | "re-asking"
            );
        if !is_allowed_please_gerund || words.len() < 2 {
            return None;
        }
        let mut saw_any = false;
        for &w in &words[1..] {
            if matches!(
                w,
                "until"
                    | "because"
                    | "while"
                    | "since"
                    | "unless"
                    | "whereas"
                    | "although"
                    | "though"
                    | "whether"
                    | "if"
            ) {
                break;
            }
            if is_finite_aux_or_adverb_token(w) {
                return None;
            }
            saw_any = true;
        }
        return saw_any.then_some(full_line);
    }

    if !effective_low.starts_with("stop ") {
        return None;
    }

    // Bare `Stop ...`: locate the genuinely EARLIEST delimiter among `:`, `;`, `：`, `；` and
    // require it to be `:` or `：` (rejecting semicolon-first mixed delimiters).
    let delim_pos = effective_line.find([':', ';', '\u{FF1A}', '\u{FF1B}'])?;
    let delim_char = effective_line[delim_pos..].chars().next()?;
    if !matches!(delim_char, ':' | '\u{FF1A}') {
        return None;
    }
    let raw_gov = effective_line[..delim_pos].trim();
    let raw_trailing = effective_line[delim_pos + delim_char.len_utf8()..].trim();

    // Validate the COMPLETE governing clause (including any inline-backticked tokens so
    // formatting `rule` as `` `rule` `` can NEVER evade meta-authority rejection, R14-H1).
    if has_internal_sentence_boundary(raw_gov) || raw_gov.contains(['\u{2014}', '\u{2013}']) {
        return None;
    }
    let raw_gov_low = normalize_directive_text_lower(raw_gov);
    if raw_gov_low.contains(" -- ") || has_comma_splice_reversal(&raw_gov_low) {
        return None;
    }
    let raw_gov_rest = raw_gov_low.strip_prefix("stop ")?;
    let raw_gov_words: Vec<&str> = raw_gov_rest
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'' && c != '\u{2019}')
        .filter(|w| !w.is_empty())
        .collect();
    if raw_gov_words.len() < 2 {
        return None;
    }
    let expected_base_verb = bare_stop_action_gerund_base_stem(raw_gov_words[0])?;
    if raw_gov_words[1..]
        .iter()
        .any(|&w| is_finite_aux_or_adverb_token(w) || is_meta_authority_or_disavowal_noun(w))
    {
        return None;
    }
    let gov_content_stems: Vec<&str> = raw_gov_words[1..]
        .iter()
        .copied()
        .filter(|&w| !is_content_overlap_stopword(w) && w.chars().count() >= 2)
        .map(normalize_content_stem)
        .collect();
    if gov_content_stems.is_empty() {
        return None;
    }

    // Validate the standalone trailing prohibition using Unicode character counts (R13-M1)
    // and shared Unicode single-sentence boundary enforcement (R13-H2).
    if raw_trailing.chars().count() < 16
        || raw_trailing.contains([
            '`', ':', ';', '\u{FF1A}', '\u{FF1B}', '\u{2014}', '\u{2013}',
        ])
        || has_internal_sentence_boundary(raw_trailing)
    {
        return None;
    }

    let t_low = normalize_directive_text_lower(raw_trailing);
    if t_low.contains(" -- ") || has_comma_splice_reversal(&t_low) {
        return None;
    }
    let is_affirmative_closed_determiner = |w: &str| -> bool {
        matches!(
            w,
            "the"
                | "a"
                | "an"
                | "this"
                | "that"
                | "these"
                | "those"
                | "all"
                | "any"
                | "every"
                | "each"
                | "my"
                | "our"
                | "your"
        )
    };
    let is_standalone_pronoun = |w: &str| -> bool {
        matches!(
            w,
            "it" | "they"
                | "he"
                | "she"
                | "we"
                | "you"
                | "i"
                | "there"
                | "one"
                | "this"
                | "that"
                | "these"
                | "those"
                | "who"
                | "what"
                | "which"
        )
    };
    let is_non_affirmative_or_clause_word = |w: &str| -> bool {
        is_finite_aux_or_adverb_token(w)
            || is_meta_authority_or_disavowal_noun(w)
            || matches!(
                w,
                "nobody"
                    | "no-one"
                    | "noone"
                    | "nothing"
                    | "none"
                    | "neither"
                    | "no"
                    | "if"
                    | "whether"
                    | "that"
                    | "which"
                    | "who"
                    | "what"
                    | "when"
                    | "where"
                    | "why"
                    | "how"
                    | "do"
                    | "not"
            )
    };

    for modal in [" must never ", " must not ", " shall never ", " shall not "] {
        if let Some((subject, predicate)) = t_low.split_once(modal) {
            let subj_words: Vec<&str> = subject
                .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'' && c != '\u{2019}')
                .filter(|w| !w.is_empty())
                .collect();
            let valid_subject = match subj_words.as_slice() {
                [noun] => {
                    !is_non_affirmative_or_clause_word(noun)
                        && !is_affirmative_closed_determiner(noun)
                        && !is_standalone_pronoun(noun)
                }
                [det, noun] => {
                    is_affirmative_closed_determiner(det)
                        && !is_non_affirmative_or_clause_word(noun)
                        && !is_standalone_pronoun(noun)
                        && !is_affirmative_closed_determiner(noun)
                }
                _ => false,
            };
            if !valid_subject {
                continue;
            }
            let pred_words: Vec<&str> = predicate
                .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'' && c != '\u{2019}')
                .filter(|w| !w.is_empty())
                .collect();
            if pred_words.is_empty()
                || pred_words[0] != expected_base_verb
                || pred_words.iter().any(|w| is_finite_aux_or_adverb_token(w))
            {
                continue;
            }
            // Require positive content-stem overlap between the governing object and the
            // trailing subject/predicate so `Stop using this harmful lie: tests must never use
            // mocks.` fails closed even when the verb matches (R14-H1).
            let trailing_stems: Vec<&str> = subj_words
                .iter()
                .chain(pred_words[1..].iter())
                .copied()
                .filter(|&w| !is_content_overlap_stopword(w) && w.chars().count() >= 2)
                .map(normalize_content_stem)
                .collect();
            if !gov_content_stems.iter().any(|g| trailing_stems.contains(g)) {
                continue;
            }
            // Return the COMPLETE original line verbatim — never discard governing context!
            return Some(full_line);
        }
    }
    None
}

/// Validates an inline `must never ` clause in the generic directive path so unquoted reporting
/// or higher-level finite copulas (`Tests must never run in parallel is a misconception`) are
/// rejected uniformly.
pub(super) fn is_endorsed_generic_must_never(low_no_code: &str) -> bool {
    let Some((_, predicate)) = low_no_code.split_once(" must never ") else {
        return false;
    };
    let pred_words: Vec<&str> = predicate
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'' && c != '\u{2019}')
        .filter(|w| !w.is_empty())
        .collect();
    if pred_words.is_empty() {
        return false;
    }
    for &w in &pred_words {
        if matches!(
            w,
            "when"
                | "while"
                | "if"
                | "unless"
                | "until"
                | "because"
                | "since"
                | "that"
                | "which"
                | "where"
                | "who"
                | "whose"
                | "before"
                | "after"
                | "regardless"
        ) {
            break;
        }
        if matches!(
            w,
            "is" | "are" | "was" | "were" | "does" | "did" | "has" | "have" | "had"
        ) {
            return false;
        }
    }
    true
}

/// Shared candidate-admission classifier for TurnStart prompt observations.
/// Enforces Unicode character-count bounds, universal quotation/question/retraction/non-endorsed
/// exclusion on the complete original line BEFORE any trigger runs, Unicode single-sentence
/// invariants across all paths, and full-line preservation (never discarding governing context).
pub(super) fn classify_user_correction_candidate(raw_line: &str) -> Option<&str> {
    let line = strip_markdown_list_prefix(raw_line)?;
    let char_count = line.chars().count();
    if !(16..=360).contains(&char_count) {
        return None;
    }
    if line.contains([
        '?', '\u{FF1F}', '\u{061F}', '\u{037E}', '\u{00BF}', '\u{2E2E}', '\u{055E}',
    ]) {
        return None;
    }
    if line.matches('`').count() % 2 != 0 {
        return None;
    }
    if is_code_or_quoted_non_directive_line(raw_line, line) {
        return None;
    }
    if contains_quotation_mark(line) {
        return None;
    }
    let low = normalize_directive_text_lower(line);
    // Skip ephemeral turn-only instructions ("only in this turn", "don't implement ... yet").
    if low.contains("in this turn")
        || low.contains("for now only")
        || (low.contains("leave ") && low.contains(" for the next turn"))
        || (low.contains("do not implement") && low.contains("yet"))
    {
        return None;
    }
    // Terminal endorsement & visual-polish gates evaluated ONCE BEFORE any path or trigger runs.
    if is_visual_polish_tweak(&low)
        || contains_retraction_or_disavowal(&low)
        || contains_non_endorsed_frame(&low)
    {
        return None;
    }

    // Strip stacked leading discourse markers (`And also, stop ...`) and route exclusively into
    // `extract_stop_directive_text` so rejected Stop lines never fall through to generic triggers.
    let effective_line = strip_leading_discourse_markers(line);
    let effective_low = normalize_directive_text_lower(effective_line);
    if effective_low.starts_with("stop ") || effective_low.starts_with("please stop ") {
        return extract_stop_directive_text(line, effective_line, &effective_low);
    }

    // Generic directive path: enforce the shared single-sentence invariant across ASCII and
    // Unicode sentence boundaries, permitting ONLY the explicit two-sentence `"No, ... . <Cap|...>"`
    // replacement-correction pattern.
    let low_no_code = normalize_directive_text_lower(&strip_inline_backticks(line));
    if let Some((boundary_ch, _, rest_start)) = find_first_internal_sentence_boundary(line) {
        if !matches!(boundary_ch, '.' | '\u{3002}') || !low_no_code.starts_with("no,") {
            return None;
        }
        let rest_sentence = line.trim()[rest_start..].trim();
        if rest_sentence.chars().count() < 12 || has_internal_sentence_boundary(rest_sentence) {
            return None;
        }
        let rest_low = normalize_directive_text_lower(&strip_inline_backticks(rest_sentence));
        let valid_replacement = [
            "cap ",
            "never ",
            "always ",
            "use ",
            "keep ",
            "set ",
            "limit ",
            "do not ",
            "don't ",
            "don\u{2019}t ",
        ]
        .iter()
        .any(|p| rest_low.starts_with(p));
        return valid_replacement.then_some(line);
    }

    if has_comma_splice_reversal(&low_no_code) {
        return None;
    }
    let has_dash_clause = line.contains(['\u{2014}', '\u{2013}']) || low_no_code.contains(" -- ");
    let is_imperative_opener = [
        "no,",
        "cap ",
        "set ",
        "keep ",
        "enforce ",
        "never ",
        "always ",
        "limit ",
        "do not ",
        "don't ",
        "don\u{2019}t ",
    ]
    .iter()
    .any(|p| low_no_code.starts_with(p));

    // Reject dash-appended retraction/aside clauses on `Never ...`, `Always ...`, and `must never`
    // lines (e.g. `Never run tests in parallel — I take it back.`) while allowing explicit
    // `do not touch ...` and `No, ...` statements that passed the terminal retraction gate.
    let is_explicit_correction = low_no_code.starts_with("no,")
        || (!has_dash_clause
            && (low_no_code.starts_with("never ")
                || low_no_code.starts_with("always ")
                || is_endorsed_generic_must_never(&low_no_code)
                || low_no_code.contains("never shrink")))
        || (is_imperative_opener
            && low_no_code.contains("cap ")
            && (low_no_code.contains(" at ")
                || low_no_code.contains("per hour")
                || low_no_code.contains("per day")))
        || ((is_imperative_opener
            || low_no_code.contains(" must ")
            || low_no_code.contains(" shall "))
            && low_no_code.contains("floor")
            && low_no_code.chars().any(|c| c.is_ascii_digit()))
        || (!has_dash_clause && low_no_code.contains("never use ") && char_count >= 24)
        || (low_no_code.contains("do not touch ") && char_count >= 24);
    is_explicit_correction.then_some(line)
}

/// Wave 12: Deterministically captures candidate user corrections & numeric/behavioral constraints
/// from live user turns as **`EntryKind::Fact`** with **`Authority::AgentObserved`**,
/// `always_include: false`, and `source_quote: None` (never minting `Authority::HumanStated` or
/// printing under `## Binding rules and decisions` from a regex heuristic). Evaluates retractions
/// and colon/semicolon introducer headers across physical line breaks before admitting any line.
pub(super) fn capture_explicit_user_corrections(runtime: &mut AppRuntime, prompt: &str) {
    let trimmed_whole = prompt.trim();
    if trimmed_whole.chars().count() < 16 || !runtime.config.layers.contains(&Layer::Knowledge) {
        return;
    }
    if is_synthetic_or_system_prompt(trimmed_whole) {
        return;
    }
    if is_non_project_ambient_dir(&runtime.config.workspace.workspace_root)
        && !runtime.config.workspace.is_git_repo
    {
        return;
    }
    // Reuse `fc_core::store::strip_fenced_code_blocks` so nested multi-length fences (e.g. ````
    // enclosing ```), inline fences, blockquotes, and 4-space/tab indented code blocks are stripped
    // by ONE CommonMark-aware parser rather than an ad-hoc boolean toggle.
    let prose_only = fc_core::store::strip_fenced_code_blocks(prompt);
    let mut prose_lines: Vec<&str> = Vec::new();
    let mut in_system_block = false;
    let mut in_diff_hunk = false;

    for raw_line in prose_only.lines() {
        if in_system_block {
            if raw_line.contains("</SYSTEM_MESSAGE>") {
                in_system_block = false;
            }
            continue;
        }
        if raw_line.contains("<SYSTEM_MESSAGE>") {
            if !raw_line.contains("</SYSTEM_MESSAGE>") {
                in_system_block = true;
            }
            continue;
        }
        if raw_line.starts_with("diff --git ")
            || raw_line.starts_with("--- a/")
            || raw_line.starts_with("+++ b/")
            || raw_line.starts_with("@@ ")
        {
            in_diff_hunk = true;
            continue;
        }
        if in_diff_hunk {
            if raw_line.starts_with('+')
                || raw_line.starts_with('-')
                || raw_line.starts_with(' ')
                || raw_line.starts_with('\\')
                || raw_line.starts_with("index ")
                || raw_line.starts_with("@@ ")
                || raw_line.starts_with("diff --git ")
            {
                continue;
            }
            in_diff_hunk = false;
        }
        prose_lines.push(raw_line);
    }

    // Whole-prompt retraction/disavowal check across physical line breaks (R14-H2): if ANY prose
    // line in the turn retracts or disavows instructions (e.g. `I retract that instruction.` on
    // the line above or below), suppress heuristic auto-capture for the turn cleanly.
    if prose_lines.iter().any(|l| {
        let trimmed = l.trim();
        !trimmed.is_empty()
            && !is_code_or_quoted_non_directive_line(l, trimmed)
            && contains_retraction_or_disavowal(&normalize_directive_text_lower(trimmed))
    }) {
        return;
    }

    let mut existing = runtime.store.list_active_entries().unwrap_or_default();
    let mut captured_any = false;
    let mut prev_nonempty_ends_with_introducer = false;

    for raw_line in prose_lines {
        let trimmed_raw = raw_line.trim();
        let preceded_by_introducer = prev_nonempty_ends_with_introducer;
        if !trimmed_raw.is_empty() {
            prev_nonempty_ends_with_introducer =
                trimmed_raw.ends_with([':', ';', '\u{FF1A}', '\u{FF1B}', '\u{061B}']);
        }
        if preceded_by_introducer {
            continue;
        }
        let Some(captured_line) = classify_user_correction_candidate(raw_line) else {
            continue;
        };
        let captured_low = normalize_directive_text_lower(captured_line);

        let norm_key = fc_core::short_sha256_hex(&captured_low);
        let id = format!("obs-user-corr-{}", &norm_key[..8.min(norm_key.len())]);
        if existing.iter().any(|e| e.id == id)
            || matches!(runtime.store.get_entry(&id), Ok(Some(_)))
        {
            continue;
        }
        let title_raw = captured_line
            .split(['.', ';'])
            .next()
            .unwrap_or(captured_line)
            .trim();
        let title: String = title_raw.chars().take(92).collect();
        let entry = fc_core::NewEntry {
            id: Some(id),
            scope: fc_core::ScopeRef::project(&runtime.config.workspace.project_id),
            kind: fc_core::EntryKind::Fact,
            title,
            body: captured_line.to_string(),
            authority: fc_core::Authority::AgentObserved,
            source_quote: None,
            rule_effect: fc_core::RuleEffect::Guide,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: vec!["user-correction".to_string(), "auto-captured".to_string()],
            anchors: Vec::new(),
            links: Vec::new(),
            open_decision: false,
        };
        if let Ok(Some(created)) = runtime.store.record_entry_create_only(entry) {
            existing.push(created);
            captured_any = true;
        }
    }

    if captured_any {
        let _ = runtime.sync_projection_after_write();
    }
}

pub(super) fn close_session_auto_captured_needs_you(runtime: &mut AppRuntime, session_id: &str) {
    if !runtime.config.layers.contains(&Layer::Knowledge) {
        return;
    }
    if session_id.trim().is_empty() {
        return;
    }
    let session_tag = format!("session:{}", session_state_tag(session_id));
    let existing = runtime.store.list_active_entries().unwrap_or_default();
    let mut closed_any = false;
    for entry in existing {
        if entry.kind == fc_core::EntryKind::Decision
            && entry.open_decision
            && entry.authority == fc_core::Authority::AgentObserved
            && entry.tags.iter().any(|t| t == "auto-captured")
            && entry.tags.iter().any(|t| t == &session_tag)
            && matches!(
                runtime.store.retire_auto_captured_decision_atomic(
                    &entry.id,
                    &entry.cas_version_token(),
                    &session_tag,
                ),
                Ok(true)
            )
        {
            closed_any = true;
        }
    }
    if closed_any {
        let _ = runtime.sync_projection_after_write();
    }
}

pub(super) fn clean_needs_you_title_and_lead(raw_line: &str) -> (String, Option<String>) {
    let trimmed = raw_line.trim();
    if let Some(after_open) = trimmed.strip_prefix("**")
        && let Some((bold_part, rest)) = after_open.split_once("**")
    {
        let title = truncate_clean_title(bold_part.trim(), 110);
        let tail = rest.trim().trim_start_matches(':').trim();
        let lead = (!tail.is_empty()).then(|| tail.to_string());
        return (title, lead);
    }
    let cleaned = trimmed.replace("**", "");
    let title = truncate_clean_title(cleaned.trim(), 110);
    let lead = (cleaned.trim().chars().count() > 110).then(|| cleaned.trim().to_string());
    (title, lead)
}

pub(super) fn truncate_clean_title(text: &str, max_chars: usize) -> String {
    let cleaned = text.replace("**", "");
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let cut: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    if let Some(space_idx) = cut.rfind(' ')
        && space_idx > max_chars / 2
    {
        return format!("{}…", cut[..space_idx].trim_end());
    }
    format!("{}…", cut.trim_end())
}

/// Wave 12: Deterministically parses `Needs you` sections (or explicit overnight held decisions)
/// at `Stop` and applies retirement + insertion + applied-generation watermark atomically inside
/// ONE `BEGIN IMMEDIATE` transaction in `store.db` (R8-H1 + R8-H2).
#[cfg(test)]
pub(super) fn capture_needs_you_decisions_from_reply(
    runtime: &mut AppRuntime,
    session_id: &str,
    assistant_reply: &str,
    user_prompt: Option<&str>,
) {
    let _ = capture_needs_you_decisions_from_reply_atomic(
        runtime,
        session_id,
        assistant_reply,
        user_prompt,
        None,
    );
}

pub(super) fn capture_needs_you_decisions_from_reply_atomic(
    runtime: &mut AppRuntime,
    session_id: &str,
    assistant_reply: &str,
    user_prompt: Option<&str>,
    gen_fence: Option<(i64, &str)>,
) -> fc_core::CoreResult<fc_core::store::StopDecisionApplyOutcome> {
    if !runtime.config.layers.contains(&Layer::Knowledge) {
        return Ok(fc_core::store::StopDecisionApplyOutcome::Applied {
            retired_count: 0,
            created_count: 0,
        });
    }

    // 1. Extract body under `Needs you` heading if present (pure in-memory parse).
    let mut in_needs_you = false;
    let mut needs_lines: Vec<&str> = Vec::new();
    for line in assistant_reply.lines() {
        let t = line.trim();
        let low = t.to_ascii_lowercase();
        let is_needs_hdr = low == "needs you"
            || low == "needs you:"
            || low == "**needs you**"
            || low == "**needs you:**"
            || (t.starts_with('#') && low.contains("needs you"));
        if is_needs_hdr {
            in_needs_you = true;
            continue;
        }
        if in_needs_you {
            if t.starts_with("## ") || t.starts_with("### ") || t == "---" {
                break;
            }
            needs_lines.push(line);
        }
    }

    // Group numbered (`1. `) or top-level bulleted (`- `) items along with their indented option lines.
    let mut items: Vec<(String, String)> = Vec::new();
    let mut cur_title: Option<String> = None;
    let mut cur_body: Vec<String> = Vec::new();
    let flush_item = |title_opt: &mut Option<String>,
                      body_lines: &mut Vec<String>,
                      dst: &mut Vec<(String, String)>| {
        if let Some(t) = title_opt.take() {
            let (clean_t, lead_tail) = clean_needs_you_title_and_lead(&t);
            let low_t = clean_t.to_ascii_lowercase();
            let is_empty_placeholder = clean_t.len() < 8
                || low_t.starts_with("none")
                || low_t.starts_with("nothing")
                || low_t.starts_with("n/a")
                || low_t.starts_with("no open decision");
            if !is_empty_placeholder {
                let mut parts: Vec<String> = Vec::new();
                if let Some(lead) = lead_tail {
                    parts.push(lead);
                }
                let rest = body_lines.join("\n").trim().to_string();
                if !rest.is_empty() {
                    parts.push(rest);
                }
                let full_body = if parts.is_empty() {
                    clean_t.clone()
                } else {
                    parts.join("\n")
                };
                dst.push((clean_t, full_body));
            }
        }
        body_lines.clear();
    };

    for raw in needs_lines {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            if cur_title.is_some() {
                cur_body.push(String::new());
            }
            continue;
        }
        let is_indented = raw.starts_with("  ") || raw.starts_with('\t');
        let starts_numbered = !is_indented
            && trimmed
                .split_once(". ")
                .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        let starts_top_bullet =
            !is_indented && (trimmed.starts_with("- ") || trimmed.starts_with("* "));
        if starts_numbered {
            flush_item(&mut cur_title, &mut cur_body, &mut items);
            if let Some((_, rest)) = trimmed.split_once(". ") {
                cur_title = Some(rest.to_string());
            }
        } else if starts_top_bullet && cur_title.is_none() {
            cur_title = Some(trimmed[2..].to_string());
        } else if cur_title.is_some() {
            cur_body.push(trimmed.to_string());
        }
    }
    flush_item(&mut cur_title, &mut cur_body, &mut items);

    // 2. Fallback: if user explicitly asked to hold a decision overnight and no formal `Needs you`
    //    section was written, capture the held decision clause from the prompt/reply.
    if items.is_empty()
        && let Some(up) = user_prompt
    {
        let low_u = up.to_ascii_lowercase();
        if low_u.contains("as a decision")
            || low_u.contains("going to sleep")
            || low_u.contains("in the morning")
        {
            for sent in up.split(['.', '\n']) {
                let st = sent.trim();
                let ls = st.to_ascii_lowercase();
                if (ls.contains("decision") || ls.contains("cutover") || ls.contains("confirm"))
                    && st.len() >= 16
                {
                    items.push((
                        truncate_clean_title(st, 100),
                        format!("Deferred decision held for human confirmation: {st}"),
                    ));
                    break;
                }
            }
        }
    }

    let sid_tag = session_state_tag(session_id);
    let session_tag = if session_id.trim().is_empty() {
        String::new()
    } else {
        format!("session:{sid_tag}")
    };
    let mut candidates = Vec::new();
    for (title, body) in items.into_iter().take(4) {
        if is_ephemeral_ui_or_vote_decision(&title, &body) {
            continue;
        }
        let low_t = title.to_ascii_lowercase();
        let norm_t = normalize_decision_title(&title);
        let hash = fc_core::short_sha256_hex(&low_t);
        let base_id = format!("dec-auto-{}", &hash[..8.min(hash.len())]);
        let mut tags = vec!["needs-you".to_string(), "auto-captured".to_string()];
        if !session_tag.is_empty() {
            tags.push(session_tag.clone());
        }
        candidates.push(fc_core::store::StopDecisionCandidate {
            base_id: base_id.clone(),
            normalized_title: norm_t,
            entry: fc_core::NewEntry {
                id: Some(base_id),
                scope: fc_core::ScopeRef::project(&runtime.config.workspace.project_id),
                kind: fc_core::EntryKind::Decision,
                title,
                body,
                authority: fc_core::Authority::AgentObserved,
                source_quote: None,
                rule_effect: fc_core::RuleEffect::Guide,
                freeze_paths: false,
                release_when: None,
                always_include: false,
                tags,
                anchors: Vec::new(),
                links: Vec::new(),
                open_decision: true,
            },
        });
    }

    let outcome = runtime.store.apply_stop_decisions_atomic(
        session_id,
        &session_tag,
        gen_fence,
        true,
        &candidates,
    )?;
    if let fc_core::store::StopDecisionApplyOutcome::Applied {
        retired_count,
        created_count,
    } = outcome
        && (retired_count > 0 || created_count > 0)
    {
        let _ = runtime.sync_projection_after_write();
    }
    Ok(outcome)
}

pub(super) enum InlineStopTurns {
    Empty,
    Cumulative(Vec<TurnInput>),
    MessagesAuto(Vec<TurnInput>),
    Incremental(Vec<TurnInput>),
}

pub(super) fn extract_canonical_wire_id(
    payload: &Value,
    canonical_kind: &str,
    aliases: &[&str],
) -> Option<String> {
    for &key in aliases {
        if let Some(v) = payload.get(key) {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(format!("{canonical_kind}:{s}"));
            }
            if let Some(n) = v.as_i64() {
                return Some(format!("{canonical_kind}:{n}"));
            }
            if let Some(n) = v.as_u64() {
                return Some(format!("{canonical_kind}:{n}"));
            }
        }
    }
    None
}

pub(super) fn extract_inline_stop_generation_id(payload: &Value) -> Option<String> {
    extract_canonical_wire_id(payload, "generation", &["generation_id", "generationId"])
        .or_else(|| extract_inline_stop_event_id(payload))
}

pub(super) fn extract_inline_stop_event_id(payload: &Value) -> Option<String> {
    // R6-M8 + R7-H1b: Accept genuine stable event/turn/message/request/response/step IDs as
    // idempotency keys (never volatile delivery timestamps), normalized by semantic kind rather
    // than raw snake_case/camelCase wire field spelling so aliases always map to one identity.
    for (kind, aliases) in [
        ("event", &["event_id", "eventId"][..]),
        ("turn", &["turn_id", "turnId"][..]),
        ("message", &["message_id", "messageId"][..]),
        ("request", &["request_id", "requestId"][..]),
        ("response", &["response_id", "responseId"][..]),
        ("step", &["step_id", "stepId"][..]),
    ] {
        if let Some(id) = extract_canonical_wire_id(payload, kind, aliases) {
            return Some(id);
        }
    }
    None
}

pub(super) fn record_inline_stop_commit(
    state: &mut SessionHookState,
    dedup_key: Option<String>,
    confirmed_cumulative: bool,
) {
    if confirmed_cumulative {
        state.inline_stop_confirmed_cumulative = true;
    }
    if let Some(key) = dedup_key {
        if key.starts_with("evt:") && !state.recent_inline_stop_events.contains(&key) {
            if state.recent_inline_stop_events.len() >= 32 {
                state.recent_inline_stop_events.remove(0);
            }
            state.recent_inline_stop_events.push(key.clone());
        }
        state.last_inline_stop_digest = Some(key);
    }
    state.last_inline_stop_epoch = state.turn_epoch;
}

pub(super) fn collect_inline_stop_turns(
    payload: &Value,
    fallback_prompt: Option<&str>,
) -> InlineStopTurns {
    if let Some(msgs) = payload.get("messages").and_then(Value::as_array) {
        let mut jsonl = String::new();
        for m in msgs {
            if let Ok(line) = serde_json::to_string(m) {
                jsonl.push_str(&line);
                jsonl.push('\n');
            }
        }
        let parsed = parse_transcript_jsonl(&jsonl);
        if !parsed.is_empty() {
            let mode_str = payload
                .get("messages_mode")
                .or_else(|| payload.get("messagesMode"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());
            let explicit_incremental = payload
                .get("incremental")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || mode_str.as_deref() == Some("incremental")
                || payload.get("hook_event_name").and_then(Value::as_str) == Some("agent_end");
            let explicit_cumulative = mode_str.as_deref() == Some("cumulative");
            if explicit_incremental {
                return InlineStopTurns::Incremental(parsed);
            }
            if explicit_cumulative {
                return InlineStopTurns::Cumulative(parsed);
            }
            return InlineStopTurns::MessagesAuto(parsed);
        }
        if payload
            .get("archive_only")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return InlineStopTurns::Empty;
        }
    }

    let mut fallback = Vec::new();
    let user_msg = payload
        .get("lastUserInput")
        .or_else(|| payload.get("prompt"))
        .and_then(Value::as_str)
        .or(fallback_prompt);
    if let Some(u) = user_msg.map(str::trim).filter(|s| !s.is_empty()) {
        fallback.push(TurnInput::new("user", u));
    }
    if let Some(a) = payload
        .get("last_assistant_message")
        .or_else(|| payload.get("lastAssistantMessage"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        fallback.push(TurnInput::new("assistant", a));
    }
    if fallback.is_empty() {
        InlineStopTurns::Empty
    } else {
        InlineStopTurns::Incremental(fallback)
    }
}

pub(super) struct InlineStopCommitPlan {
    pub(super) turns: Vec<TurnInput>,
    pub(super) dedup_key: Option<String>,
    pub(super) confirmed_cumulative: bool,
    pub(super) already_committed: bool,
    pub(super) commit_mode: fc_core::InlineStopCommitMode,
}

/// Resolves an inline Stop payload into a transactional commit plan whose cumulative/prefix
/// slicing executes INSIDE `BEGIN IMMEDIATE` (R8-M2), so concurrent overlapping cumulative Stops
/// with distinct event IDs can never duplicate turns or outbox rows!
pub(super) fn resolve_inline_stop_new_turns(
    sessions: &fc_core::SessionArchive,
    session_id: &str,
    payload: &Value,
    state: &SessionHookState,
) -> InlineStopCommitPlan {
    let empty_plan = |confirmed: bool, already_committed: bool| InlineStopCommitPlan {
        turns: Vec::new(),
        dedup_key: None,
        confirmed_cumulative: confirmed,
        already_committed,
        commit_mode: fc_core::InlineStopCommitMode::Incremental,
    };
    let event_id = extract_inline_stop_event_id(payload);
    let compute_incremental_dedup = |redacted: &[TurnInput]| -> Option<String> {
        if let Some(ref eid) = event_id {
            return Some(format!("evt:{eid}"));
        }
        let digest =
            serde_json::to_string(redacted).map_or_default(|s| fc_core::short_sha256_hex(&s));
        if digest.is_empty() {
            return None;
        }
        if state.turn_epoch > 0 {
            Some(format!("epoch:{}:{digest}", state.turn_epoch))
        } else {
            Some(format!("digest:{digest}"))
        }
    };
    let is_committed_event = |key: &Option<String>| -> bool {
        let Some(k) = key.as_deref() else {
            return false;
        };
        state.last_inline_stop_digest.as_deref() == Some(k)
            || (k.starts_with("evt:")
                && (state.recent_inline_stop_events.iter().any(|e| e == k)
                    || sessions
                        .has_inline_stop_event(session_id, k)
                        .unwrap_or(false)))
    };

    match collect_inline_stop_turns(payload, state.last_prompt.as_deref()) {
        InlineStopTurns::Empty => empty_plan(false, false),
        InlineStopTurns::Cumulative(inline_turns) => {
            let redacted_all = fc_core::redact_turns(&inline_turns);
            let key = compute_incremental_dedup(&redacted_all);
            if event_id.is_some() && is_committed_event(&key) {
                return empty_plan(true, true);
            }
            // R8-M2: Pass the FULL cumulative snapshot and let `BEGIN IMMEDIATE` slice against
            // `live_existing` atomically so concurrent cumulative Stops never duplicate overlaps!
            InlineStopCommitPlan {
                turns: redacted_all,
                dedup_key: key,
                confirmed_cumulative: true,
                already_committed: false,
                commit_mode: fc_core::InlineStopCommitMode::Cumulative,
            }
        }
        InlineStopTurns::MessagesAuto(inline_turns) => {
            let redacted_all = fc_core::redact_turns(&inline_turns);
            let key = compute_incremental_dedup(&redacted_all);
            if event_id.is_some() && is_committed_event(&key) {
                return empty_plan(state.inline_stop_confirmed_cumulative, true);
            }
            let existing_count = sessions.session_turn_count(session_id).unwrap_or(0);
            if existing_count == 0 {
                return InlineStopCommitPlan {
                    turns: redacted_all,
                    dedup_key: key,
                    confirmed_cumulative: false,
                    already_committed: false,
                    commit_mode: fc_core::InlineStopCommitMode::AutoPrefixSlice {
                        confirmed_cumulative: false,
                    },
                };
            }
            let prefix_matches = sessions
                .turns_match_stored_prefix(session_id, &inline_turns)
                .unwrap_or(false);
            if inline_turns.len() > existing_count && prefix_matches {
                return InlineStopCommitPlan {
                    turns: redacted_all,
                    dedup_key: key,
                    confirmed_cumulative: true,
                    already_committed: false,
                    commit_mode: fc_core::InlineStopCommitMode::AutoPrefixSlice {
                        confirmed_cumulative: true,
                    },
                };
            }
            if prefix_matches && inline_turns.len() <= existing_count {
                if state.inline_stop_confirmed_cumulative
                    || inline_turns.len() < existing_count
                    || inline_turns.len() > 2
                {
                    return empty_plan(state.inline_stop_confirmed_cumulative, true);
                }
                let new_epoch = state.turn_epoch > state.last_inline_stop_epoch;
                let new_event = event_id.is_some() && !is_committed_event(&key);
                if !new_epoch && !new_event {
                    return empty_plan(false, true);
                }
            } else if is_committed_event(&key) {
                return empty_plan(state.inline_stop_confirmed_cumulative, true);
            }
            InlineStopCommitPlan {
                turns: redacted_all,
                dedup_key: key,
                confirmed_cumulative: state.inline_stop_confirmed_cumulative,
                already_committed: false,
                commit_mode: fc_core::InlineStopCommitMode::AutoPrefixSlice {
                    confirmed_cumulative: state.inline_stop_confirmed_cumulative,
                },
            }
        }
        InlineStopTurns::Incremental(inc_turns) => {
            let redacted = fc_core::redact_turns(&inc_turns);
            let key = compute_incremental_dedup(&redacted);
            if is_committed_event(&key) {
                return empty_plan(false, true);
            }
            InlineStopCommitPlan {
                turns: redacted,
                dedup_key: key,
                confirmed_cumulative: false,
                already_committed: false,
                commit_mode: fc_core::InlineStopCommitMode::Incremental,
            }
        }
    }
}

pub(super) fn strip_delimited_tag_blocks(input: &str, open_tag: &str, close_tag: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(open_tag) {
        let prefix = rest[..start].trim_end_matches(
            "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.",
        );
        out.push_str(prefix);
        let after_open = &rest[start + open_tag.len()..];
        if let Some(end) = after_open.find(close_tag) {
            rest = &after_open[end + close_tag.len()..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn strip_harness_operational_lines(input: &str) -> String {
    let mut kept = Vec::new();
    let mut skip_action_prompt = false;
    for line in input.lines() {
        let trimmed = line.trim();
        if skip_action_prompt {
            if trimmed.is_empty() {
                skip_action_prompt = false;
            }
            continue;
        }
        if trimmed.starts_with("YOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS:")
            || trimmed.starts_with("DO NOTHING ELSE.")
            || trimmed
                .starts_with("When updating the user, always respond in the language of the user")
            || trimmed.starts_with("Tool is running as a background task with task id:")
            || trimmed.starts_with("Task logs are available at:")
            || trimmed.starts_with("The tool's output was truncated due to being too long.")
            || trimmed.starts_with("Here is a preview with the middle of the output truncated:")
            || trimmed
                .starts_with("[Notice] All your subagents and background tasks have been stopped")
            || trimmed == "<USER_REQUEST>"
            || trimmed == "</USER_REQUEST>"
        {
            if trimmed.starts_with("YOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS:") {
                skip_action_prompt = true;
            }
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

pub(super) fn strip_injected_system_blocks(content: &str) -> String {
    let s = strip_delimited_tag_blocks(content, "<SYSTEM_MESSAGE>", "</SYSTEM_MESSAGE>");
    let mut s = strip_delimited_tag_blocks(&s, "<system-reminder>", "</system-reminder>");
    if crate::runtime::exp_uplevel_signal_gate_enabled() {
        s = strip_delimited_tag_blocks(&s, "<SYSTEM_REMINDER>", "</SYSTEM_REMINDER>");
        s = strip_delimited_tag_blocks(&s, "<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>");
        s = strip_delimited_tag_blocks(&s, "<EPHEMERAL_MESSAGE>", "</EPHEMERAL_MESSAGE>");
        s = strip_delimited_tag_blocks(&s, "<CONTEXT_SUMMARY>", "</CONTEXT_SUMMARY>");
        s = strip_delimited_tag_blocks(&s, "<CONVERSATION_SUMMARY>", "</CONVERSATION_SUMMARY>");
        s = strip_delimited_tag_blocks(&s, "<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>");
        s = strip_delimited_tag_blocks(&s, "<BROWSER_HOST_FACTS>", "</BROWSER_HOST_FACTS>");
        s = strip_delimited_tag_blocks(&s, "[standing_brief]", "\n\n");
        s = strip_harness_operational_lines(&s);
    }
    s.trim().to_string()
}

pub(super) fn format_turns_excerpt(turns: &[TurnInput], max_chars: usize) -> String {
    let mut out = String::new();
    let mut out_chars = 0usize;
    for t in turns {
        if t.tool_name.is_some() || matches!(t.role.as_str(), "tool" | "tool_result" | "system") {
            continue;
        }
        let cleaned = strip_injected_system_blocks(&t.content);
        if cleaned.is_empty() {
            continue;
        }
        let line = format!("[{}]: {}\n\n", t.role, cleaned);
        let line_chars = line.chars().count();
        if out_chars.saturating_add(line_chars) > max_chars {
            let remaining = max_chars.saturating_sub(out_chars);
            if remaining > 32 {
                out.push_str(&truncate_chars_safe(&line, remaining));
            }
            break;
        }
        out.push_str(&line);
        out_chars = out_chars.saturating_add(line_chars);
    }
    out
}

pub(super) fn flatten_json_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .map(flatten_json_text)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            if let Some(t) = map.get("text").and_then(Value::as_str) {
                return t.to_string();
            }
            map.values()
                .map(flatten_json_text)
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => String::new(),
    }
}

pub(super) fn truncate_chars_safe(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

pub(super) fn strip_line_comments(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    for line in code.lines() {
        let check_line = line.strip_prefix('+').unwrap_or(line).trim_start();
        if check_line.starts_with("//") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if out.trim().is_empty() {
        code.to_string()
    } else {
        out
    }
}
