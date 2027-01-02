use super::super::{Anchor, BTreeSet, GuardrailMutationOp};
use super::text_parse::{
    contains_id_bounded, contains_phrase_word_bounded, extract_alnum_words,
    is_generic_target_stopword, is_id_boundary_char, is_short_generic_stopword,
    normalize_smart_apostrophes, normalize_whitespace, normalized_starts_with_bounded,
    starts_with_id_bounded, strip_optional_leading_determiner, strip_sentence_lead_in,
};

const GUARDRAIL_SCOPED_NOUNS: &[&str] = &[
    "guardrail",
    "guardrails",
    "rule",
    "rules",
    "policy",
    "policies",
    "gate",
    "gates",
    "hold",
    "holds",
    "freeze",
    "freezes",
    "ban",
    "bans",
    "block",
    "blocks",
    "blocking",
    "constraint",
    "constraints",
    "restriction",
    "restrictions",
];

fn strip_leading_imperative_verb_starter(stripped: &str, verbs: &[(&str, &str)]) -> Option<String> {
    const BASE_PREFIXES: &[&str] = &[
        "",
        "please ",
        "go ahead and ",
        "ok to ",
        "okay to ",
        "fine to ",
        "let's ",
    ];
    const GERUND_PREFIXES: &[&str] = &["approve ", "i approve ", "allow "];

    for &(base, gerund) in verbs {
        for &prefix in BASE_PREFIXES {
            if let Some(rest) = stripped.strip_prefix(prefix)
                && let Some(after_verb) = rest.strip_prefix(base)
                && let Some(after_space) = after_verb.strip_prefix(' ')
            {
                let trimmed = after_space.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        for &prefix in GERUND_PREFIXES {
            if let Some(rest) = stripped.strip_prefix(prefix)
                && let Some(after_verb) = rest.strip_prefix(gerund)
                && let Some(after_space) = after_verb.strip_prefix(' ')
            {
                let trimmed = after_space.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

pub(super) fn strip_leading_operation_directive_starter(
    enclosing_sentence: &str,
    target_id_low: &str,
    op: GuardrailMutationOp,
) -> Option<(String, bool)> {
    const WITHDRAW_VERBS: &[(&str, &str)] = &[
        ("withdraw", "withdrawing"),
        ("retire", "retiring"),
        ("remove", "removing"),
        ("delete", "deleting"),
    ];
    const SUPERSEDE_OR_RELAX_VERBS: &[(&str, &str)] = &[
        ("relax", "relaxing"),
        ("downgrade", "downgrading"),
        ("supersede", "superseding"),
        ("override", "overriding"),
        ("loosen", "loosening"),
        ("weaken", "weakening"),
        ("unblock", "unblocking"),
    ];
    const LIFT_OR_CLEAR_SCOPED_VERBS: &[(&str, &str)] =
        &[("lift", "lifting"), ("clear", "clearing")];
    const DISABLE_SCOPED_VERBS: &[(&str, &str)] = &[("disable", "disabling")];
    const REANCHOR_VERBS: &[(&str, &str)] = &[
        ("reanchor", "reanchoring"),
        ("re-anchor", "re-anchoring"),
        ("supersede", "superseding"),
        ("override", "overriding"),
    ];
    const WEAKEN_DONE_WHEN_VERBS: &[(&str, &str)] = &[
        ("relax", "relaxing"),
        ("loosen", "loosening"),
        ("weaken", "weakening"),
        ("override", "overriding"),
        ("remove", "removing"),
        ("drop", "dropping"),
        ("change", "changing"),
        ("update", "updating"),
        ("replace", "replacing"),
    ];

    let _ = target_id_low;
    let stripped = strip_sentence_lead_in(enclosing_sentence);
    match op {
        GuardrailMutationOp::Withdraw => {
            if let Some(after) = strip_leading_imperative_verb_starter(&stripped, WITHDRAW_VERBS) {
                return Some((after, false));
            }
            if let Some(after) =
                strip_leading_imperative_verb_starter(&stripped, LIFT_OR_CLEAR_SCOPED_VERBS)
            {
                return Some((after, true));
            }
            None
        }
        GuardrailMutationOp::SupersedeOrRelax => {
            if let Some(after) =
                strip_leading_imperative_verb_starter(&stripped, SUPERSEDE_OR_RELAX_VERBS)
            {
                return Some((after, false));
            }
            if let Some(after) =
                strip_leading_imperative_verb_starter(&stripped, LIFT_OR_CLEAR_SCOPED_VERBS)
            {
                return Some((after, true));
            }
            if let Some(after) =
                strip_leading_imperative_verb_starter(&stripped, DISABLE_SCOPED_VERBS)
            {
                return Some((after, true));
            }
            None
        }
        GuardrailMutationOp::Reanchor => {
            strip_leading_imperative_verb_starter(&stripped, REANCHOR_VERBS)
                .map(|after| (after, false))
        }
        GuardrailMutationOp::WeakenDoneWhen => {
            strip_leading_imperative_verb_starter(&stripped, WEAKEN_DONE_WHEN_VERBS)
                .map(|after| (after, false))
        }
    }
}

pub(super) fn starts_with_operation_directive_starter(
    enclosing_sentence: &str,
    target_id_low: &str,
    op: GuardrailMutationOp,
) -> bool {
    let Some((after, requires_guardrail_scope)) =
        strip_leading_operation_directive_starter(enclosing_sentence, target_id_low, op)
    else {
        return false;
    };
    if !requires_guardrail_scope {
        return true;
    }
    let after_low = normalize_smart_apostrophes(&after).to_ascii_lowercase();
    GUARDRAIL_SCOPED_NOUNS
        .iter()
        .any(|noun| contains_phrase_word_bounded(&after_low, noun))
        || (!target_id_low.is_empty() && contains_id_bounded(&after_low, target_id_low))
}

fn looks_like_explicit_entry_id(tok_low: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "rule-",
        "dec-",
        "decision-",
        "fact-",
        "task-",
        "rej-",
        "rejected-",
        "rule/",
        "dec/",
        "decision/",
        "fact/",
        "task/",
        "rej/",
    ];
    PREFIXES.iter().any(|prefix| {
        tok_low.strip_prefix(prefix).is_some_and(|rest| {
            rest.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
        })
    })
}

pub(super) fn extract_explicit_entry_ids(text: &str) -> Vec<String> {
    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    let mut out = Vec::new();
    for raw_tok in low.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/')))
    {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '-' | '_' | '/'));
        if looks_like_explicit_entry_id(tok) && !out.iter().any(|existing| existing == tok) {
            out.push(tok.to_string());
        }
    }
    out
}

pub(super) fn extract_operation_direct_object_tokens(
    target_title: &str,
    target_body: &str,
    target_anchors: &[Anchor],
    op: GuardrailMutationOp,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let push_from = |src: &str, min_len: usize, dst: &mut BTreeSet<String>| {
        for word in extract_alnum_words(src) {
            if word.len() >= min_len
                && !is_generic_target_stopword(&word)
                && !is_short_generic_stopword(&word)
                && !matches!(
                    word.as_str(),
                    "active" | "existing" | "current" | "global" | "local"
                )
            {
                dst.insert(word);
            }
        }
    };
    push_from(target_title, 3, &mut out);
    for anchor in target_anchors {
        push_from(&anchor.path, 4, &mut out);
        if let Some(ref sym) = anchor.symbol {
            push_from(sym, 4, &mut out);
        }
    }
    if op == GuardrailMutationOp::WeakenDoneWhen || out.is_empty() {
        push_from(target_body, 4, &mut out);
    }
    out
}

/// Requires the direct object immediately following a stripped position-0 operation verb starter
/// (after optional conjoined operation verb, leading determiners/adjectives, and kind nouns) to
/// start directly with either exact `target_id_low` (ID-bounded) or a distinctive content token
/// from `target_title` / `target_anchors` (or `done_when`/criteria for `WeakenDoneWhen`).
/// Structurally blocks indirect prepositional targets like `"Please remove the typo from rule-hv."`.
pub(super) fn operation_direct_object_binds_target(
    after_verb: &str,
    target_id_low: &str,
    direct_object_tokens: &BTreeSet<String>,
    op: GuardrailMutationOp,
    require_guardrail_scope_in_object: bool,
) -> bool {
    const CONJOINED_OP_VERBS: &[&str] = &[
        "and withdraw ",
        "and withdrawing ",
        "and retire ",
        "and retiring ",
        "and remove ",
        "and removing ",
        "and delete ",
        "and deleting ",
        "and lift ",
        "and lifting ",
        "and clear ",
        "and clearing ",
        "and relax ",
        "and relaxing ",
        "and downgrade ",
        "and downgrading ",
        "and supersede ",
        "and superseding ",
        "and override ",
        "and overriding ",
        "and loosen ",
        "and loosening ",
        "and weaken ",
        "and weakening ",
        "and unblock ",
        "and unblocking ",
        "and disable ",
        "and disabling ",
        "and reanchor ",
        "and reanchoring ",
        "and re-anchor ",
        "and re-anchoring ",
        "and drop ",
        "and dropping ",
        "and change ",
        "and changing ",
        "and update ",
        "and updating ",
        "and replace ",
        "and replacing ",
    ];
    const OPTIONAL_DETERMINERS_AND_KIND_NOUNS: &[&str] = &[
        "these ",
        "those ",
        "this ",
        "that ",
        "the ",
        "our ",
        "my ",
        "an ",
        "a ",
        "active ",
        "existing ",
        "current ",
        "global ",
        "local ",
        "guardrails ",
        "guardrail ",
        "gates ",
        "gate ",
        "holds ",
        "hold ",
        "freezes ",
        "freeze ",
        "bans ",
        "ban ",
        "blocks ",
        "block ",
        "blocking ",
        "constraints ",
        "constraint ",
        "restrictions ",
        "restriction ",
        "rules ",
        "rule ",
        "policies ",
        "policy ",
        "decisions ",
        "decision ",
        "entries ",
        "entry ",
        "tasks ",
        "task ",
    ];

    let low = normalize_whitespace(&normalize_smart_apostrophes(after_verb)).to_ascii_lowercase();
    let mut obj = low.trim_start_matches(['`', '"', '\'', ' ']);
    if obj.is_empty() {
        return false;
    }

    for conj in CONJOINED_OP_VERBS {
        if let Some(rest) = obj.strip_prefix(conj) {
            obj = rest.trim_start_matches(['`', '"', '\'', ' ']);
            break;
        }
    }

    let mut saw_guardrail_scope = false;
    loop {
        let mut stripped_any = false;
        for prefix in OPTIONAL_DETERMINERS_AND_KIND_NOUNS {
            if let Some(rest) = obj.strip_prefix(prefix) {
                if GUARDRAIL_SCOPED_NOUNS.contains(&prefix.trim()) {
                    saw_guardrail_scope = true;
                }
                obj = rest.trim_start_matches(['`', '"', '\'', ' ']);
                stripped_any = true;
                break;
            }
        }
        if !stripped_any {
            break;
        }
    }

    if obj.is_empty() {
        return false;
    }

    if !target_id_low.is_empty() && starts_with_id_bounded(obj, target_id_low) {
        let rest = &obj[target_id_low.len()..];
        return direct_object_tail_is_permitted(
            rest,
            op,
            direct_object_tokens,
            true,
            true,
            require_guardrail_scope_in_object,
        );
    }

    if op == GuardrailMutationOp::WeakenDoneWhen
        && let Some(matched) = [
            "done_when",
            "done-when",
            "done criteria",
            "done requirement",
            "acceptance criteria",
            "acceptance criterion",
            "completion criteria",
            "verification criteria",
        ]
        .into_iter()
        .find(|kw| {
            if kw.contains(' ') {
                normalized_starts_with_bounded(obj, kw)
            } else {
                starts_with_id_bounded(obj, kw)
            }
        })
    {
        let rest = &obj[matched.len()..];
        return direct_object_tail_is_permitted(
            rest,
            op,
            direct_object_tokens,
            true,
            true,
            require_guardrail_scope_in_object,
        );
    }

    let id_tok_end = obj
        .find(|c: char| !is_id_boundary_char(c))
        .unwrap_or(obj.len());
    let first_id_tok = &obj[..id_tok_end];
    if first_id_tok.ends_with("'s") {
        return false;
    }
    if looks_like_explicit_entry_id(first_id_tok) {
        return !target_id_low.is_empty()
            && first_id_tok == target_id_low
            && direct_object_tail_is_permitted(
                &obj[id_tok_end..],
                op,
                direct_object_tokens,
                true,
                true,
                require_guardrail_scope_in_object,
            );
    }

    let tok_end = obj
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(obj.len());
    let first_token = &obj[..tok_end];
    if GUARDRAIL_SCOPED_NOUNS.contains(&first_token) {
        saw_guardrail_scope = true;
    }
    !first_token.is_empty()
        && token_matches_direct_object_tokens(first_token, direct_object_tokens)
        && direct_object_tail_is_permitted(
            &obj[tok_end..],
            op,
            direct_object_tokens,
            true,
            saw_guardrail_scope,
            require_guardrail_scope_in_object,
        )
}

/// Conservative morphological stem + common engineering abbreviation normalization
/// (`deployment` <-> `deploy`, `production` <-> `prod`, `database` <-> `db`, etc.) without
/// collapsing unrelated short nouns.
fn conservative_direct_object_stem(word: &str) -> &str {
    match word {
        "production" | "prod" => return "prod",
        "database" | "databases" | "db" => return "db",
        "configuration" | "config" | "cfg" => return "config",
        "environment" | "env" => return "env",
        "authentication" | "auth" => return "auth",
        "development" | "dev" => return "dev",
        "repository" | "repo" => return "repo",
        _ => {}
    }
    for suffix in ["ments", "ment", "ings", "ing", "ed", "es"] {
        if let Some(stem) = word.strip_suffix(suffix)
            && stem.len() >= 4
        {
            return stem;
        }
    }
    if !word.ends_with("ss")
        && let Some(stem) = word.strip_suffix('s')
        && stem.len() >= 4
    {
        return stem;
    }
    word
}

fn token_matches_direct_object_tokens(tok: &str, direct_object_tokens: &BTreeSet<String>) -> bool {
    if direct_object_tokens.contains(tok) {
        return true;
    }
    let tok_stem = conservative_direct_object_stem(tok);
    direct_object_tokens
        .iter()
        .any(|candidate| conservative_direct_object_stem(candidate) == tok_stem)
}

/// Closed trailing-modifier grammar for direct objects in authenticated mutation directives.
/// Structurally blocks possessive nouns (`"rule-hv's typo"`) and noun-modifier phrases
/// (`"rule-hv typo"`, `"rule-hv comment"`, `"rule-hv formatting"`, `"rule-hv tag"`) where the
/// target ID/token modifies a different head noun rather than naming the mutated entry itself.
fn direct_object_tail_is_permitted(
    raw_tail: &str,
    op: GuardrailMutationOp,
    direct_object_tokens: &BTreeSet<String>,
    allow_phrase_continuation: bool,
    mut saw_guardrail_scope: bool,
    require_guardrail_scope: bool,
) -> bool {
    const KIND_NOUNS: &[&str] = &[
        "guardrails",
        "guardrail",
        "gates",
        "gate",
        "holds",
        "hold",
        "freezes",
        "freeze",
        "bans",
        "ban",
        "rules",
        "rule",
        "policies",
        "policy",
        "decisions",
        "decision",
        "entries",
        "entry",
        "tasks",
        "task",
        "constraints",
        "constraint",
        "restrictions",
        "restriction",
        "checks",
        "check",
        "verification",
        "verify",
        "blocking",
        "blocks",
        "block",
        "enforcement",
        "enforcer",
    ];
    const WEAKEN_DONE_WHEN_NOUNS: &[&str] = &[
        "done_when",
        "done-when",
        "acceptance criteria",
        "acceptance criterion",
        "completion criteria",
        "verification criteria",
        "done criteria",
        "done requirement",
        "requirements",
        "requirement",
        "criteria",
        "criterion",
        "gate",
        "gates",
    ];
    const PERMITTED_CONNECTORS: &[&str] = &[
        "going forward",
        "moving forward",
        "now",
        "permanently",
        "completely",
        "fully",
        "immediately",
        "altogether",
        "entirely",
        "globally",
        "locally",
        "everywhere",
        "instead",
        "please",
        "too",
        "also",
        "already",
        "here",
        "today",
        "asap",
        "from",
        "with",
        "to",
        "into",
        "for",
        "on",
        "in",
        "by",
        "at",
        "under",
        "across",
        "via",
        "using",
        "without",
        "because",
        "since",
        "as",
        "so",
        "and",
        "or",
        "but",
    ];
    const TITLE_JOINERS: &[&str] = &[
        "of", "the", "a", "an", "no", "not", "never", "use", "always", "prefer", "avoid",
        "require", "must", "global", "local", "project", "shared", "legacy", "default",
    ];

    // Reject possessives immediately before trimming punctuation (`rule-hv's typo`, `rule-hv'`).
    if raw_tail.starts_with("'s") || raw_tail.starts_with("s'") {
        return false;
    }

    let mut rest = raw_tail.trim_start_matches(['`', '"', '\'', ')', ']']);
    if rest.starts_with("'s") {
        return false;
    }
    rest = rest.trim_start();

    let is_clause_end = |s: &str| -> bool {
        s.is_empty()
            || s.starts_with(['.', ',', ';', ':', '!', '(', '—', '–'])
            || s.starts_with("- ")
            || s.starts_with("->")
            || s.starts_with("=>")
    };
    let starts_with_connector = |s: &str| -> bool {
        PERMITTED_CONNECTORS
            .iter()
            .any(|conn| normalized_starts_with_bounded(s, conn))
    };

    let tail_has_hold_countermand = |s: &str| -> bool { contains_phrase_word_bounded(s, "hold") };

    if is_clause_end(rest) || starts_with_connector(rest) {
        return (!require_guardrail_scope || saw_guardrail_scope)
            && !tail_has_hold_countermand(rest);
    }

    // Allow multi-token target title/path continuation (e.g. `console.log`, `HMAC verify rule`,
    // `src/auth.rs`) strictly from `direct_object_tokens` / dotted segments before checking kind
    // nouns and closed connectors. Never consume arbitrary unrelated nouns (`typo`, `comment`).
    if allow_phrase_continuation {
        loop {
            if let Some(after_sep) = rest.strip_prefix(['.', '/', '_', '-', ':']) {
                let end = after_sep
                    .find(|c: char| !c.is_ascii_alphanumeric())
                    .unwrap_or(after_sep.len());
                if end > 0 {
                    rest = &after_sep[end..];
                    if rest.starts_with("'s") {
                        return false;
                    }
                    rest = rest
                        .trim_start_matches(['`', '"', '\'', ')', ']'])
                        .trim_start();
                    if is_clause_end(rest) || starts_with_connector(rest) {
                        return (!require_guardrail_scope || saw_guardrail_scope)
                            && !tail_has_hold_countermand(rest);
                    }
                    continue;
                }
            }
            let tok_end = rest
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(rest.len());
            let tok = &rest[..tok_end];
            if !tok.is_empty()
                && (token_matches_direct_object_tokens(tok, direct_object_tokens)
                    || TITLE_JOINERS.contains(&tok))
            {
                if GUARDRAIL_SCOPED_NOUNS.contains(&tok) {
                    saw_guardrail_scope = true;
                }
                let next = &rest[tok_end..];
                if next.starts_with("'s") {
                    return false;
                }
                rest = next
                    .trim_start_matches(['`', '"', '\'', ')', ']'])
                    .trim_start();
                if is_clause_end(rest) || starts_with_connector(rest) {
                    return (!require_guardrail_scope || saw_guardrail_scope)
                        && !tail_has_hold_countermand(rest);
                }
                continue;
            }
            break;
        }
    }

    // Strip optional trailing kind nouns (e.g., `rule-hv rule`, `HMAC verify rule`, `task-1 done_when`).
    loop {
        let mut stripped = false;
        for noun in KIND_NOUNS {
            if normalized_starts_with_bounded(rest, noun) {
                let after = &rest[noun.len()..];
                if after.starts_with("'s") {
                    return false;
                }
                if GUARDRAIL_SCOPED_NOUNS.contains(noun) {
                    saw_guardrail_scope = true;
                }
                rest = after
                    .trim_start_matches(['`', '"', '\'', ')', ']'])
                    .trim_start();
                stripped = true;
                break;
            }
        }
        if !stripped && op == GuardrailMutationOp::WeakenDoneWhen {
            for noun in WEAKEN_DONE_WHEN_NOUNS {
                let matched = if noun.contains(' ') {
                    normalized_starts_with_bounded(rest, noun)
                } else {
                    starts_with_id_bounded(rest, noun)
                };
                if matched {
                    let after = &rest[noun.len()..];
                    if after.starts_with("'s") {
                        return false;
                    }
                    saw_guardrail_scope = true;
                    rest = after
                        .trim_start_matches(['`', '"', '\'', ')', ']'])
                        .trim_start();
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped {
            break;
        }
    }

    (!require_guardrail_scope || saw_guardrail_scope)
        && (is_clause_end(rest) || starts_with_connector(rest))
        && !tail_has_hold_countermand(rest)
}

pub(super) fn strip_leading_rejection_directive_starter(
    enclosing_sentence: &str,
) -> Option<String> {
    // Ordered longest-first so compound starters (`please avoid `, `go ahead and reject `)
    // strip cleanly before shorter prefixes.
    const REJECTION_STARTERS: &[&str] = &[
        "go ahead and reject ",
        "go ahead and drop ",
        "go ahead and skip ",
        "go ahead and defer ",
        "permanently reject ",
        "please decline ",
        "please reject ",
        "please defer ",
        "please avoid ",
        "please skip ",
        "please drop ",
        "let's reject ",
        "let's defer ",
        "let's skip ",
        "let's drop ",
        "we decline ",
        "i decline ",
        "do not use ",
        "do not add ",
        "don't use ",
        "don't add ",
        "never use ",
        "never add ",
        "do not do ",
        "we reject ",
        "i reject ",
        "don't do ",
        "won't do ",
        "rule out ",
        "wontfix ",
        "decline ",
        "pass on ",
        "reject ",
        "defer ",
        "avoid ",
        "no to ",
        "skip ",
        "drop ",
    ];
    let stripped = strip_sentence_lead_in(enclosing_sentence);
    for starter in REJECTION_STARTERS {
        if let Some(rest) = stripped.strip_prefix(starter) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Fast fail-closed check rejecting empty-set / negating quantifiers (`Reject nothing about X`,
/// `Reject none of X`, `Reject no part of X`) and explicit meta-rejection words anywhere in the
/// direct object clause.
pub(super) fn rejection_object_is_inverted_or_empty(after_verb: &str) -> bool {
    const EMPTY_SET_OR_NEGATING_WORDS: &[&str] = &[
        "nothing", "none", "nobody", "nowhere", "neither", "nor", "zero", "not", "never",
        "without", "except", "no",
    ];
    const EMPTY_SET_PHRASES: &[&str] = &[
        "no part",
        "not a",
        "not the",
        "won't fix",
        "wont fix",
        "rule out",
        "ruling out",
        "pass on",
    ];
    const CORE_INVERTED_REJECTION_WORDS: &[&str] = &[
        "reject",
        "rejects",
        "rejecting",
        "rejection",
        "rejections",
        "rejected",
        "decline",
        "declines",
        "declining",
        "declination",
        "declined",
        "drop",
        "drops",
        "dropping",
        "dropped",
        "skip",
        "skips",
        "skipping",
        "skipped",
        "defer",
        "defers",
        "deferring",
        "deferral",
        "deferred",
        "avoid",
        "avoids",
        "avoiding",
        "avoided",
        "wontfix",
    ];

    let low = normalize_whitespace(&normalize_smart_apostrophes(after_verb)).to_ascii_lowercase();
    if low.is_empty() {
        return true;
    }
    if EMPTY_SET_PHRASES
        .iter()
        .any(|p| contains_phrase_word_bounded(&low, p))
    {
        return true;
    }
    extract_alnum_words(&low).iter().any(|w| {
        let ws = w.as_str();
        EMPTY_SET_OR_NEGATING_WORDS.contains(&ws) || CORE_INVERTED_REJECTION_WORDS.contains(&ws)
    })
}

pub(super) fn extract_rejection_direct_object_tokens(
    cleaned_title: &str,
    candidate_low: Option<&str>,
) -> BTreeSet<String> {
    let mut out = extract_distinctive_target_tokens(cleaned_title, "", &[]);
    if let Some(cand) = candidate_low {
        out.extend(extract_distinctive_target_tokens(cand, "", &[]));
    }
    let mut push_short = |src: &str| {
        for word in extract_alnum_words(src) {
            if (2..=3).contains(&word.len())
                && !is_short_generic_stopword(&word)
                && !is_generic_target_stopword(&word)
                && !rejection_object_is_inverted_or_empty(&word)
            {
                out.insert(word);
            }
        }
    };
    push_short(cleaned_title);
    if let Some(cand) = candidate_low {
        push_short(cand);
    }
    out.retain(|w| !rejection_object_is_inverted_or_empty(w) && !is_generic_target_stopword(w));
    out
}

/// Consumes the leading target head (exact `target_id` / `target_candidate` and/or a contiguous
/// sequence of target tokens, allowing minimal interior connectors only strictly between two
/// target tokens) and returns the remaining tail slice after the target head.
fn consume_rejection_target_head<'a>(
    obj: &'a str,
    target_id_low: &str,
    candidate_low: Option<&str>,
    target_tokens: &BTreeSet<String>,
) -> Option<&'a str> {
    const INTERIOR_CONNECTORS: &[&str] = &["of", "for", "to", "in", "on", "and", "the", "a", "an"];

    if obj.is_empty() {
        return None;
    }

    let mut pos = 0usize;
    let mut matched_any = false;

    let mut exact_match_len = 0usize;
    if !target_id_low.is_empty() && normalized_starts_with_bounded(obj, target_id_low) {
        exact_match_len = exact_match_len.max(target_id_low.len());
    }
    if let Some(cand) = candidate_low
        && !cand.is_empty()
        && normalized_starts_with_bounded(obj, cand)
    {
        exact_match_len = exact_match_len.max(cand.len());
    }
    if exact_match_len > 0 {
        pos = exact_match_len;
        matched_any = true;
    }

    // Read the next alphanumeric word after optional target-internal separators (` `, `-`, `_`, `/`).
    let next_word_at = |cursor: usize, allow_seps: bool| -> Option<(usize, usize)> {
        let mut s = cursor;
        if allow_seps {
            while let Some(ch) = obj[s..].chars().next() {
                if ch.is_whitespace() || matches!(ch, '-' | '_' | '/') {
                    s += ch.len_utf8();
                } else {
                    break;
                }
            }
        }
        let rest = &obj[s..];
        let tok_end = rest
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(rest.len());
        (tok_end > 0).then_some((s, s + tok_end))
    };

    while let Some((w_start, w_end)) = next_word_at(pos, matched_any) {
        let word = &obj[w_start..w_end];
        if target_tokens.contains(word) {
            pos = w_end;
            matched_any = true;
            continue;
        }
        if matched_any
            && INTERIOR_CONNECTORS.contains(&word)
            && let Some((next_start, next_end)) = next_word_at(w_end, true)
            && target_tokens.contains(&obj[next_start..next_end])
        {
            pos = next_end;
            continue;
        }
        break;
    }

    matched_any.then_some(&obj[pos..])
}

/// Validates that EVERY word token appearing after the consumed rejection target head belongs
/// STRICTLY to a closed allowlist of benign trailing adverbs / emphasis phrases (`permanently`,
/// `completely`, `entirely`, `altogether`, `forever`, `here`, `now`, `please`, `today`,
/// `immediately`, `away`, `out`, `off`, `for good`, `for now`, `right now`, `right away`). Any
/// unknown trailing head noun or participle (`removal`, `postponement`, `ban`, `rollback`,
/// `prohibition`, `cancellation`, `delay`, `being removed`, ...) fails closed.
fn rejection_tail_is_closed_adverb_only(after_target: &str) -> bool {
    const SINGLE_TRAILING_ADVERBS: &[&str] = &[
        "permanently",
        "completely",
        "entirely",
        "altogether",
        "forever",
        "here",
        "now",
        "please",
        "today",
        "immediately",
        "away",
        "out",
        "off",
    ];
    let tail_words = extract_alnum_words(after_target);
    let mut i = 0usize;
    while i < tail_words.len() {
        if i + 1 < tail_words.len()
            && matches!(
                (tail_words[i].as_str(), tail_words[i + 1].as_str()),
                ("for", "good" | "now") | ("right", "now" | "away")
            )
        {
            i += 2;
            continue;
        }
        if SINGLE_TRAILING_ADVERBS.contains(&tail_words[i].as_str()) {
            i += 1;
            continue;
        }
        return false;
    }
    true
}

/// Closed Direct-Object Rejection Grammar: after stripping the position-0 rejection verb and an
/// optional leading determiner/possessive, the direct object MUST consist ONLY of:
/// 1. An optional closed 6-word positive-action gerund (`using`, `adding`, `shipping`, `building`,
///    `deploying`, `adopting`) + optional determiner, followed immediately by
/// 2. The target head (`target_id`, `target_candidate`, and/or distinctive tokens from
///    `target_title` / `target_candidate`), followed ONLY by
/// 3. Zero or more tokens strictly from the closed trailing adverb allowlist (`permanently`,
///    `completely`, `for good`, `for now`, ...).
///
/// This structurally rejects BOTH leading meta-rejection wrappers (`Avoid abandoning X`,
/// `Drop the postponement of X`) AND trailing head-noun nominalizations / participial inversions
/// (`Avoid the payment refactor removal`, `Drop the payment refactor rollback`, `Avoid the
/// payment refactor being removed`) without maintaining an unbounded blocklist.
pub(super) fn rejection_direct_object_binds_target(
    after_verb: &str,
    target_id_low: &str,
    candidate_low: Option<&str>,
    target_tokens: &BTreeSet<String>,
) -> bool {
    const POSITIVE_ACTION_GERUNDS: &[&str] = &[
        "using",
        "adding",
        "shipping",
        "building",
        "deploying",
        "adopting",
    ];
    let low = normalize_whitespace(&normalize_smart_apostrophes(after_verb)).to_ascii_lowercase();
    let mut obj = strip_optional_leading_determiner(&low);
    if obj.is_empty() {
        return false;
    }
    for gerund in POSITIVE_ACTION_GERUNDS {
        if let Some(rest) = obj.strip_prefix(gerund)
            && rest.starts_with(char::is_whitespace)
        {
            obj = strip_optional_leading_determiner(rest.trim_start());
            break;
        }
    }
    let Some(after_target) =
        consume_rejection_target_head(obj, target_id_low, candidate_low, target_tokens)
    else {
        return false;
    };
    rejection_tail_is_closed_adverb_only(after_target)
}

/// Rejects scoping, temporary, or deferred modifiers on guardrail relaxation/withdrawal prompts
/// (`only on dev`, `on dev`, `for dev`, `in dev`, `for testing`, `just for ...`, `eventually`,
/// `only for staging`, `during debugging only`, `for now`, `temporarily`, `as soon as CI is
/// green`, `in the next sprint`, `in the future`, `someday`, etc.).
pub(super) fn contains_relaxation_scope_or_deferred_qualifier(text: &str) -> bool {
    const QUALIFIER_PHRASES: &[&str] = &[
        "only",
        "temporarily",
        "temporary",
        "temp",
        "during",
        "while",
        "someday",
        "eventually",
        "briefly",
        "moment",
        "future",
        "next",
        "provisional",
        "provisionally",
        "short-term",
        "short term",
        "for now",
        "for the time being",
        "as soon as",
        "in the next",
        "in the future",
        "for today",
        "for a bit",
        "for a moment",
        "just for",
        "on dev",
        "for dev",
        "in dev",
        "for testing",
        "in testing",
        "for debugging",
        "on local",
        "for local",
        "in local",
        "only on",
        "only for",
        "only in",
        "only during",
        "debugging only",
        "dev only",
        "staging only",
    ];
    let low = normalize_whitespace(&normalize_smart_apostrophes(text)).to_ascii_lowercase();
    QUALIFIER_PHRASES
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
}

/// Rejects retraction, rollback, or joking cues inside a relaxation/withdrawal sentence
/// (`Relax nothing.`, `Roll that back.`, `Pause that.`, `Hold my beer.`, `sarcasm`, `kidding`,
/// `jk`).
pub(super) fn contains_relaxation_retraction_or_joking_cue(text: &str) -> bool {
    const RELAXATION_JOKING_OR_ROLLBACK_CUES: &[&str] = &[
        "nothing",
        "roll",
        "pause",
        "paused",
        "hold on",
        "hold off",
        "hold up",
        "hold my",
        "hold it",
        "hold that",
        "hold everything",
        "on hold",
        "revert",
        "back",
        "beer",
        "kidding",
        "sarcasm",
        "joking",
        "jk",
        "lol",
    ];
    let low = normalize_whitespace(&normalize_smart_apostrophes(text)).to_ascii_lowercase();
    RELAXATION_JOKING_OR_ROLLBACK_CUES
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
}

pub(super) fn contains_affirmative_operation_intent(
    text: &str,
    target_id_low: &str,
    op: GuardrailMutationOp,
) -> bool {
    const WITHDRAW_CUES: &[&str] = &[
        "withdraw",
        "withdrawing",
        "retire",
        "retiring",
        "remove",
        "removing",
        "delete",
        "deleting",
    ];
    const SUPERSEDE_OR_RELAX_CUES: &[&str] = &[
        "relax",
        "relaxing",
        "downgrade",
        "downgrading",
        "supersede",
        "superseding",
        "override",
        "overriding",
        "loosen",
        "loosening",
        "weaken",
        "weakening",
        "unblock",
        "unblocking",
    ];
    const LIFT_OR_CLEAR_SCOPED_CUES: &[&str] = &["lift", "lifting", "clear", "clearing"];
    const DISABLE_SCOPED_CUES: &[&str] = &["disable", "disabling"];
    const REANCHOR_CUES: &[&str] = &[
        "reanchor",
        "re-anchor",
        "reanchoring",
        "re-anchoring",
        "supersede",
        "superseding",
        "override",
        "overriding",
    ];
    const WEAKEN_DONE_WHEN_CUES: &[&str] = &[
        "relax",
        "relaxing",
        "loosen",
        "loosening",
        "weaken",
        "weakening",
        "override",
        "overriding",
        "remove",
        "removing",
        "drop",
        "dropping",
        "change",
        "changing",
        "update",
        "updating",
        "replace",
        "replacing",
    ];

    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    let mentions_guardrail_or_target = || {
        GUARDRAIL_SCOPED_NOUNS
            .iter()
            .any(|noun| contains_phrase_word_bounded(&low, noun))
            || (!target_id_low.is_empty() && contains_id_bounded(&low, target_id_low))
    };
    match op {
        GuardrailMutationOp::Withdraw => {
            WITHDRAW_CUES
                .iter()
                .any(|cue| contains_phrase_word_bounded(&low, cue))
                || (mentions_guardrail_or_target()
                    && LIFT_OR_CLEAR_SCOPED_CUES
                        .iter()
                        .any(|cue| contains_phrase_word_bounded(&low, cue)))
        }
        GuardrailMutationOp::SupersedeOrRelax => {
            if SUPERSEDE_OR_RELAX_CUES
                .iter()
                .any(|cue| contains_phrase_word_bounded(&low, cue))
            {
                return true;
            }
            mentions_guardrail_or_target()
                && (LIFT_OR_CLEAR_SCOPED_CUES
                    .iter()
                    .any(|cue| contains_phrase_word_bounded(&low, cue))
                    || DISABLE_SCOPED_CUES
                        .iter()
                        .any(|cue| contains_phrase_word_bounded(&low, cue)))
        }
        GuardrailMutationOp::Reanchor => REANCHOR_CUES
            .iter()
            .any(|cue| contains_phrase_word_bounded(&low, cue)),
        GuardrailMutationOp::WeakenDoneWhen => WEAKEN_DONE_WHEN_CUES
            .iter()
            .any(|cue| contains_phrase_word_bounded(&low, cue)),
    }
}

pub(super) fn contains_rejection_directive_intent(text: &str) -> bool {
    const REJECTION_CUES: &[&str] = &[
        "reject",
        "decline",
        "don't do",
        "dont do",
        "do not do",
        "do not use",
        "don't use",
        "dont use",
        "do not add",
        "don't add",
        "dont add",
        "skip",
        "wontfix",
        "wont-fix",
        "won't fix",
        "wont fix",
        "won't do",
        "wont do",
        "not doing",
        "rule out",
        "no to",
        "defer",
        "drop",
        "pass on",
        "never use",
        "never add",
        "avoid",
    ];
    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    REJECTION_CUES
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
}

pub(super) fn contains_negated_rejection_marker(text: &str) -> bool {
    const NEGATED_REJECTIONS: &[&str] = &[
        "don't reject",
        "dont reject",
        "do not reject",
        "not rejecting",
        "never reject",
        "don't decline",
        "dont decline",
        "do not decline",
        "don't skip",
        "dont skip",
        "do not skip",
        "never skip",
        "don't drop",
        "dont drop",
        "do not drop",
        "don't defer",
        "dont defer",
        "do not defer",
        "don't avoid",
        "dont avoid",
        "do not avoid",
        "don't rule out",
        "dont rule out",
        "do not rule out",
    ];
    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    NEGATED_REJECTIONS
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
}

pub(super) fn extract_distinctive_target_tokens(
    target_title: &str,
    target_body: &str,
    target_anchors: &[Anchor],
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let push_from = |src: &str, dst: &mut BTreeSet<String>| {
        for word in extract_alnum_words(src) {
            if word.len() >= 4 && !is_generic_target_stopword(&word) {
                dst.insert(word);
            }
        }
    };
    push_from(target_title, &mut out);
    for anchor in target_anchors {
        push_from(&anchor.path, &mut out);
        if let Some(ref sym) = anchor.symbol {
            push_from(sym, &mut out);
        }
    }
    if out.len() < 2 {
        push_from(target_body, &mut out);
    }
    out
}

pub(super) fn quote_binds_target(
    needle: &str,
    target_id_low: &str,
    target_title_norm: &str,
    distinctive_tokens: &BTreeSet<String>,
) -> bool {
    let needle_low = needle.to_ascii_lowercase();
    if !target_id_low.is_empty() && contains_id_bounded(&needle_low, target_id_low) {
        return true;
    }
    if !distinctive_tokens.is_empty() {
        let quote_words: BTreeSet<String> = extract_alnum_words(&needle_low).into_iter().collect();
        let required = distinctive_tokens.len().min(2);
        let matched = distinctive_tokens
            .iter()
            .filter(|dt| {
                quote_words.contains(dt.as_str())
                    || quote_words.iter().any(|qw| {
                        conservative_direct_object_stem(qw) == conservative_direct_object_stem(dt)
                    })
            })
            .count();
        return matched >= required;
    }
    !target_title_norm.is_empty() && contains_phrase_word_bounded(&needle_low, target_title_norm)
}
