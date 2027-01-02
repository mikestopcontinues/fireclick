use super::super::{Anchor, BTreeSet, GuardrailMutationOp};
use super::operations::{
    contains_affirmative_operation_intent, contains_relaxation_retraction_or_joking_cue,
    contains_relaxation_scope_or_deferred_qualifier, extract_explicit_entry_ids,
    starts_with_operation_directive_starter,
};
use super::text_parse::{
    contains_id_bounded, contains_negation_marker, contains_phrase_word_bounded,
    extract_alnum_words, is_generic_target_stopword, is_single_option_label_prefix,
    normalize_smart_apostrophes, normalize_whitespace, normalized_starts_with_bounded,
    prompt_tail_has_retraction_or_condition, quotes_match_ignoring_trailing_punct,
    strip_fenced_code_blocks, strip_optional_leading_article, strip_sentence_lead_in,
    strip_surrounding_quote_punct,
};

/// Splits `text` case-insensitively at the earliest word-bounded contrastive rejection marker
/// (`instead of`, `rather than`, `over`, `as opposed to`, `, not`, `not`, `instead`, `vs`,
/// `versus`), returning `(chosen_span, Some(rejected_tail))` or `(text, None)`.
pub(super) fn split_chosen_and_rejected_spans(text: &str) -> (&str, Option<&str>) {
    split_chosen_and_rejected_spans_with_options(text, None)
}

/// Option-aware contrastive splitter. `" without "` / `",without "` is treated as a contrastive
/// separator ONLY when `parsed_opts` is supplied AND the trailing text binds a parsed competing
/// option (e.g., `Pick Keep auth without Disable auth`); otherwise `"without <modifier>"` stays
/// inside the chosen span so `leading_slot_match_drops_polarity` blocks polarity-dropping bare
/// answers (e.g., `Use zstd without encryption for backups.` -> bare `zstd`).
pub(super) fn split_chosen_and_rejected_spans_with_options<'a>(
    text: &'a str,
    parsed_opts: Option<&ParsedDecisionOptions>,
) -> (&'a str, Option<&'a str>) {
    const CONTRASTIVE_MARKERS: &[&str] = &[
        " instead of ",
        ",instead of ",
        " rather than ",
        ",rather than ",
        " as opposed to ",
        ",as opposed to ",
        " in place of ",
        ",in place of ",
        " better than ",
        ",better than ",
        " worse than ",
        ",worse than ",
        ", not ",
        ",not ",
        " over ",
        " not ",
        " instead ",
        " versus ",
        " vs. ",
        " vs ",
        " replacing ",
        ",replacing ",
        " skipping ",
        ",skipping ",
        " excluding ",
        ",excluding ",
        " leaving ",
        ",leaving ",
        " dropping ",
        ",dropping ",
        " avoiding ",
        ",avoiding ",
        " minus ",
        ",minus ",
        " barring ",
        ",barring ",
        " from ",
        ",from ",
        " than ",
    ];
    let low = text.to_ascii_lowercase();
    let mut earliest: Option<(usize, usize)> = None;
    for marker in CONTRASTIVE_MARKERS {
        if let Some(pos) = low.find(marker) {
            let end = pos + marker.len();
            match earliest {
                None => earliest = Some((pos, end)),
                Some((best_pos, best_end))
                    if pos < best_pos || (pos == best_pos && end > best_end) =>
                {
                    earliest = Some((pos, end));
                }
                _ => {}
            }
        }
    }
    if let Some(opts) = parsed_opts {
        for marker in [" without ", ",without "] {
            if let Some(pos) = low.find(marker) {
                let end = pos + marker.len();
                let tail = text[end..].trim();
                if !tail.is_empty() && quote_binds_parsed_decision_option(tail, opts) {
                    match earliest {
                        None => earliest = Some((pos, end)),
                        Some((best_pos, best_end))
                            if pos < best_pos || (pos == best_pos && end > best_end) =>
                        {
                            earliest = Some((pos, end));
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    // `prefer X to Y` uses ` to ` contrastively (whereas `switch to X` / `default to X` do not).
    let trimmed_low = strip_sentence_lead_in(text);
    let is_prefer_frame = [
        "prefer ",
        "please prefer ",
        "always prefer ",
        "i prefer ",
        "we prefer ",
        "let's prefer ",
    ]
    .iter()
    .any(|p| trimmed_low.starts_with(p));
    if is_prefer_frame
        && let Some(prefer_pos) = low.find("prefer ")
        && let Some(rel_to) = low[prefer_pos + "prefer ".len()..].find(" to ")
    {
        let pos = prefer_pos + "prefer ".len() + rel_to;
        let end = pos + " to ".len();
        match earliest {
            None => earliest = Some((pos, end)),
            Some((best_pos, best_end)) if pos < best_pos || (pos == best_pos && end > best_end) => {
                earliest = Some((pos, end));
            }
            _ => {}
        }
    }
    if let Some((pos, end)) = earliest {
        let chosen = text[..pos].trim_end_matches(|c: char| c.is_whitespace() || c == ',');
        let rejected = text[end..].trim();
        (chosen, (!rejected.is_empty()).then_some(rejected))
    } else {
        (text, None)
    }
}

/// Strips a position-0 polarity-neutral choice starter (e.g. `please pick `, `prefer `, `use `,
/// `switch to `, `adopt `, `go with `, `pre-answer: `) from a normalized lowercase sentence while
/// preserving polarity-carrying action verbs (`keep`, `enable`, `disable`) intact so opposing
/// action verbs can never collapse onto the same target noun.
fn strip_leading_neutral_choice_starter(sentence: &str) -> Option<String> {
    const NEUTRAL_CHOICE_STARTERS: &[&str] = &[
        "please switch to ",
        "please default to ",
        "please go with ",
        "please choose ",
        "please select ",
        "please prefer ",
        "please adopt ",
        "please pick ",
        "please use ",
        "always prefer ",
        "always use ",
        "let's switch to ",
        "let's go with ",
        "let's choose ",
        "let's select ",
        "let's prefer ",
        "let's adopt ",
        "let's pick ",
        "let's use ",
        "default to ",
        "switch to ",
        "we choose ",
        "we prefer ",
        "we select ",
        "we pick ",
        "i choose ",
        "i prefer ",
        "i select ",
        "i pick ",
        "go with ",
        "pre-answer: ",
        "preanswer: ",
        "pre-answer ",
        "preanswer ",
        "answer: ",
        "choose ",
        "select ",
        "prefer ",
        "adopt ",
        "pick ",
        "use ",
    ];
    let stripped = strip_sentence_lead_in(sentence);
    for starter in NEUTRAL_CHOICE_STARTERS {
        if let Some(rest) = stripped.strip_prefix(starter) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

const LEADING_SLOT_POLARITY_INVERTING_WORDS: &[&str] = &[
    "disabled",
    "disable",
    "off",
    "false",
    "inactive",
    "removed",
    "remove",
    "dropped",
    "drop",
    "skipped",
    "skip",
    "canceled",
    "cancelled",
    "denied",
    "deny",
    "rejected",
    "reject",
    "never",
    "without",
    "not",
    "no",
    "none",
    "zero",
    "down",
    "stop",
    "stopped",
    "broken",
    "bad",
    "avoid",
    "ban",
    "banned",
    "block",
    "blocked",
    "forbid",
    "forbidden",
    "prohibit",
    "prohibited",
    "deprecated",
    "deprecate",
    "unset",
    "unenabled",
    "non",
    "anti",
];

fn extract_leading_modifier_tokens_before_clause_boundary(text: &str) -> Vec<String> {
    const BOUNDARY_WORDS: &[&str] = &[
        "for",
        "in",
        "on",
        "to",
        "from",
        "instead",
        "rather",
        "over",
        "replacing",
        "skipping",
        "excluding",
        "while",
        "whereas",
        "although",
        "though",
        "despite",
        "because",
        "since",
        "as",
        "after",
        "before",
        "by",
        "at",
    ];
    let before_punct = text
        .find([',', ';', '.', ':', '!', '?'])
        .map_or(text, |idx| &text[..idx]);
    let mut out: Vec<String> = Vec::new();
    for word in extract_alnum_words(before_punct) {
        if word == "to"
            && out.last().is_some_and(|prev| {
                matches!(
                    prev.as_str(),
                    "set" | "switched" | "flipped" | "changed" | "turned" | "defaulted" | "equal"
                )
            })
        {
            out.push(word);
            continue;
        }
        if BOUNDARY_WORDS.contains(&word.as_str()) {
            break;
        }
        out.push(word);
    }
    out
}

/// Symmetric polarity-drop guard: when `slot` starts with `core` (word-bounded), inspects the
/// immediate trailing modifier span (`after_core`) before the next punctuation or topic/clause
/// boundary (including `with ... disabled`, `without ...`, and post-delimiter clauses like
/// `, then leave it disabled for backups.`) and rejects whenever `core` dropped a
/// polarity/state-inverting qualifier.
fn leading_slot_match_drops_polarity(
    slot: &str,
    core: &str,
    core_is_pure_option_label: bool,
) -> bool {
    let after_core = slot[core.len()..].trim_start();
    if after_core.is_empty() {
        return false;
    }
    let core_words: BTreeSet<String> = extract_alnum_words(core).into_iter().collect();

    // Check all modifier tokens before the next punctuation or topic/clause preposition.
    let modifier_tokens = extract_leading_modifier_tokens_before_clause_boundary(after_core);
    if modifier_tokens.iter().any(|w| {
        LEADING_SLOT_POLARITY_INVERTING_WORDS.contains(&w.as_str()) && !core_words.contains(w)
    }) {
        return true;
    }

    // Inspect EVERY post-delimiter clause inside `after_core` (e.g., `Use zstd, then leave it
    // disabled for backups.`, `Use zstd: off for ...`, `Use option A: Keep auth disabled`). For a
    // pure option label at delimiter index 0 (`Use option B: Disable auth`), skip only the initial
    // action verb at token index 0 while still checking trailing tokens (index >= 1) and all
    // subsequent clause delimiters.
    let bytes = after_core.as_bytes();
    for (idx, ch) in after_core.char_indices() {
        let is_clause_delim = matches!(ch, ',' | ';' | ':' | '\u{2014}' | '\u{2013}')
            || (ch == '-'
                && (idx == 0 || bytes.get(idx.saturating_sub(1)) == Some(&b' '))
                && bytes.get(idx + 1).is_some_and(u8::is_ascii_whitespace));
        if !is_clause_delim {
            continue;
        }
        let post_delim = after_core[idx + ch.len_utf8()..]
            .trim_start_matches([' ', '\t', ',', ';', ':', '-', '\u{2014}', '\u{2013}']);
        let post_tokens = extract_leading_modifier_tokens_before_clause_boundary(post_delim);
        let skip_n = usize::from(core_is_pure_option_label && idx == 0);
        if post_tokens.iter().skip(skip_n).any(|w| {
            LEADING_SLOT_POLARITY_INVERTING_WORDS.contains(&w.as_str()) && !core_words.contains(w)
        }) {
            return true;
        }
    }

    false
}

/// Closed single-slot leading-choice binding: enforces that `proposed` (after stripping any
/// optional neutral choice starter and leading article) occupies position 0 of the sentence's
/// primary choice slot (either directly after the choice verb/lead-in, or immediately after a
/// leading option label such as `option B: Disable auth`), without dropping any immediate
/// polarity/state-inverting modifier (`disabled`, `off`, `false`, `removed`, ...). This
/// structurally prevents BOTH contrastive preposition/participle tails (`prefer X to Y`, `switch
/// to X from Y`, `in place of`, `without`, `replacing`, `skipping`, `better than`, `excluding`,
/// ...) AND truncated polarity-inverted prefixes (`Use zstd disabled` -> `zstd`) from binding.
pub(super) fn answer_occupies_leading_choice_slot(
    proposed: &str,
    enclosing_sentence: &str,
) -> bool {
    let raw_slot = strip_leading_neutral_choice_starter(enclosing_sentence)
        .unwrap_or_else(|| strip_sentence_lead_in(enclosing_sentence));
    let slot = strip_optional_leading_article(&raw_slot);
    if slot.is_empty() {
        return false;
    }

    let raw_core = strip_leading_neutral_choice_starter(proposed)
        .unwrap_or_else(|| strip_sentence_lead_in(proposed));
    let core = strip_optional_leading_article(&raw_core)
        .trim_end_matches(['.', '!', ',', ';', ':', '"', '\'', '`'])
        .trim();
    if core.is_empty() {
        return false;
    }

    if normalized_starts_with_bounded(slot, core) {
        let pure_opt = is_single_option_label_prefix(core);
        return !leading_slot_match_drops_polarity(slot, core, pure_opt);
    }

    // Handle leading labeled options right after the verb (e.g., `Use option B: Disable auth`
    // answered with `Disable auth` or `B: Disable auth`, without ever matching option A/B tail
    // or dropping a trailing polarity modifier such as `Keep auth disabled`).
    let (slot_opt_label, slot_after_label_owned) = strip_leading_option_label(slot);
    if let Some(slot_letter) = slot_opt_label {
        let slot_after_label = strip_optional_leading_article(&slot_after_label_owned);
        if !slot_after_label.is_empty() {
            if normalized_starts_with_bounded(slot_after_label, core) {
                return !leading_slot_match_drops_polarity(slot_after_label, core, false);
            }
            let (core_opt_label, core_after_label_owned) = strip_leading_option_label(core);
            if core_opt_label == Some(slot_letter) {
                let core_after_label = strip_optional_leading_article(&core_after_label_owned)
                    .trim_end_matches(['.', '!', ',', ';', ':', '"', '\'', '`'])
                    .trim();
                if !core_after_label.is_empty()
                    && normalized_starts_with_bounded(slot_after_label, core_after_label)
                {
                    return !leading_slot_match_drops_polarity(
                        slot_after_label,
                        core_after_label,
                        false,
                    );
                }
            }
        }
    }

    false
}

/// Validates that a selected decision option (`1B`, `yes` -> `(Recommended)`, etc.) authorizes
/// `op` for `target_id_low` specifically — never allowing an option naming a different target ID
/// (e.g. `B: Withdraw rule-legacy`) to authorize a mutation on `rule-hv`.
pub(super) fn selected_option_authorizes_op_for_target(
    selected: &ParsedDecisionOption,
    all_options: &[ParsedDecisionOption],
    target_id_low: &str,
    distinctive_tokens: &BTreeSet<String>,
    op: GuardrailMutationOp,
) -> bool {
    if !decision_choice_text_authorizes_op(&selected.normalized_text, op) {
        return false;
    }

    // 1. If the selected option explicitly mentions ANY entry/rule/task/decision ID that is not
    //    `target_id_low`, reject immediately.
    let selected_ids = extract_explicit_entry_ids(&selected.normalized_text);
    if selected_ids
        .iter()
        .any(|id| target_id_low.is_empty() || id != target_id_low)
    {
        return false;
    }

    let selected_binds_id =
        !target_id_low.is_empty() && contains_id_bounded(&selected.normalized_text, target_id_low);

    // 2. If any OTHER option mentions an explicit entry ID or binds `target_id_low`, require the
    //    selected option itself to bind `target_id_low` (or distinctive target tokens when no
    //    option mentions `target_id_low`).
    let any_other_mentions_explicit_id = all_options.iter().any(|opt| {
        opt.label != selected.label
            && (!extract_explicit_entry_ids(&opt.normalized_text).is_empty()
                || (!target_id_low.is_empty()
                    && contains_id_bounded(&opt.normalized_text, target_id_low)))
    });
    if any_other_mentions_explicit_id {
        let any_option_binds_target_id = all_options.iter().any(|opt| {
            !target_id_low.is_empty() && contains_id_bounded(&opt.normalized_text, target_id_low)
        });
        if any_option_binds_target_id {
            return selected_binds_id;
        }
        return selected_binds_id
            || (!distinctive_tokens.is_empty()
                && extract_alnum_words(&selected.normalized_text)
                    .iter()
                    .any(|w| distinctive_tokens.contains(w)));
    }

    // 3. When no option mentions explicit IDs, if another option binds distinctive target tokens
    //    while `selected` does not, fail closed.
    if !selected_binds_id && !distinctive_tokens.is_empty() {
        let selected_has_token = extract_alnum_words(&selected.normalized_text)
            .iter()
            .any(|w| distinctive_tokens.contains(w));
        let other_has_token = all_options.iter().any(|opt| {
            opt.label != selected.label
                && extract_alnum_words(&opt.normalized_text)
                    .iter()
                    .any(|w| distinctive_tokens.contains(w))
        });
        if other_has_token && !selected_has_token {
            return false;
        }
    }

    true
}

pub(super) fn decision_choice_text_authorizes_op(text: &str, op: GuardrailMutationOp) -> bool {
    const RETENTION_WORDS: &[&str] = &[
        "keep",
        "keeping",
        "preserve",
        "preserving",
        "retain",
        "retaining",
        "enforce",
        "enforcing",
        "enforced",
        "unchanged",
        "as-is",
        "as is",
    ];
    let low = normalize_whitespace(&normalize_smart_apostrophes(text)).to_ascii_lowercase();
    if low.is_empty()
        || contains_negation_marker(&low)
        || RETENTION_WORDS
            .iter()
            .any(|word| contains_phrase_word_bounded(&low, word))
    {
        return false;
    }
    let op_verbs: &[&str] = match op {
        GuardrailMutationOp::Withdraw => &[
            "withdraw",
            "withdrawing",
            "retire",
            "retiring",
            "remove",
            "removing",
            "delete",
            "deleting",
        ],
        GuardrailMutationOp::SupersedeOrRelax => &[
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
            "disable",
            "disabling",
        ],
        GuardrailMutationOp::Reanchor => &[
            "reanchor",
            "re-anchor",
            "reanchoring",
            "re-anchoring",
            "supersede",
            "superseding",
            "override",
            "overriding",
        ],
        GuardrailMutationOp::WeakenDoneWhen => &[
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
        ],
    };
    op_verbs
        .iter()
        .any(|verb| contains_phrase_word_bounded(&low, verb))
}

pub(super) fn starts_with_decision_answer_starter(
    enclosing_sentence: &str,
    target_id_low: &str,
) -> bool {
    const DECISION_STARTERS: &[&str] = &[
        "use ",
        "please use ",
        "pick ",
        "please pick ",
        "choose ",
        "please choose ",
        "select ",
        "please select ",
        "go with ",
        "please go with ",
        "prefer ",
        "please prefer ",
        "keep ",
        "please keep ",
        "enable ",
        "please enable ",
        "disable ",
        "please disable ",
        "adopt ",
        "please adopt ",
        "switch to ",
        "please switch to ",
        "default to ",
        "please default to ",
        "i choose ",
        "we choose ",
        "i pick ",
        "we pick ",
        "i select ",
        "we select ",
        "i prefer ",
        "we prefer ",
        "let's use ",
        "let's pick ",
        "let's choose ",
        "let's select ",
        "let's go with ",
        "let's keep ",
        "let's prefer ",
        "let's adopt ",
        "let's switch to ",
        "answer: ",
        "option ",
    ];
    let stripped = strip_sentence_lead_in(enclosing_sentence);
    DECISION_STARTERS
        .iter()
        .any(|starter| stripped.starts_with(starter))
        || starts_with_operation_directive_starter(
            enclosing_sentence,
            target_id_low,
            GuardrailMutationOp::SupersedeOrRelax,
        )
        || starts_with_operation_directive_starter(
            enclosing_sentence,
            target_id_low,
            GuardrailMutationOp::Withdraw,
        )
        || starts_with_operation_directive_starter(
            enclosing_sentence,
            target_id_low,
            GuardrailMutationOp::Reanchor,
        )
}

pub(super) fn starts_with_preanswer_preference_starter(enclosing_sentence: &str) -> bool {
    const PREANSWER_STARTERS: &[&str] = &[
        "use ",
        "please use ",
        "prefer ",
        "please prefer ",
        "always use ",
        "always prefer ",
        "default to ",
        "please default to ",
        "choose ",
        "please choose ",
        "pick ",
        "please pick ",
        "select ",
        "please select ",
        "go with ",
        "please go with ",
        "keep ",
        "please keep ",
        "enable ",
        "please enable ",
        "disable ",
        "please disable ",
        "adopt ",
        "please adopt ",
        "switch to ",
        "please switch to ",
        "i prefer ",
        "we prefer ",
        "i choose ",
        "we choose ",
        "i pick ",
        "we pick ",
        "i select ",
        "we select ",
        "let's use ",
        "let's go with ",
        "let's keep ",
        "let's prefer ",
        "let's pick ",
        "let's choose ",
        "let's select ",
        "let's adopt ",
        "let's switch to ",
        "pre-answer: ",
        "preanswer: ",
        "pre-answer ",
        "preanswer ",
    ];
    let stripped = strip_sentence_lead_in(enclosing_sentence);
    PREANSWER_STARTERS
        .iter()
        .any(|starter| stripped.starts_with(starter))
}

fn prompt_contains_short_decision_reply(raw: &str) -> bool {
    let stripped = normalize_smart_apostrophes(&strip_fenced_code_blocks(raw));
    let full = normalize_whitespace(&stripped);
    if !matches!(
        classify_short_decision_reply(&full),
        ShortDecisionReply::Other
    ) {
        return true;
    }
    stripped.split('\n').any(|line| {
        let trimmed = normalize_whitespace(line);
        !trimmed.is_empty()
            && !matches!(
                classify_short_decision_reply(&trimmed),
                ShortDecisionReply::Other
            )
    })
}

fn prompt_contains_indexed_decision_reply(raw: &str) -> bool {
    let stripped = normalize_smart_apostrophes(&strip_fenced_code_blocks(raw));
    let full = normalize_whitespace(&stripped);
    if matches!(
        classify_short_decision_reply(&full),
        ShortDecisionReply::IndexedOption { .. }
    ) {
        return true;
    }
    stripped.split('\n').any(|line| {
        let trimmed = normalize_whitespace(line);
        !trimmed.is_empty()
            && matches!(
                classify_short_decision_reply(&trimmed),
                ShortDecisionReply::IndexedOption { .. }
            )
    })
}

/// Returns `true` when any prompt newer than an earlier short reply is itself a short decision
/// selection (`1A`, `1B`, `A`, `B`, `option B`, `yes`, `ok`, ...) or starts with an explicit
/// decision-answer starter (`Pick option B`, `Choose ...`), ensuring the newest applicable
/// decision response is always authoritative and older short replies can never be retried.
pub(super) fn newer_prompts_have_decision_reply(newer_prompts: &[String]) -> bool {
    newer_prompts.iter().any(|raw| {
        if prompt_contains_short_decision_reply(raw) {
            return true;
        }
        let stripped = normalize_smart_apostrophes(&strip_fenced_code_blocks(raw));
        stripped.split('\n').any(|line| {
            let trimmed = normalize_whitespace(line);
            !trimmed.is_empty() && starts_with_decision_answer_starter(&trimmed, "")
        })
    })
}

pub(super) fn newer_prompts_have_retraction(newer_prompts: &[String]) -> bool {
    newer_prompts_have_retraction_with_scope(newer_prompts, false)
}

pub(super) fn newer_prompts_have_retraction_with_scope(
    newer_prompts: &[String],
    check_relaxation_qualifiers: bool,
) -> bool {
    newer_prompts.iter().any(|raw| {
        let stripped = strip_fenced_code_blocks(raw);
        prompt_tail_has_retraction_or_condition(&stripped)
            || prompt_contains_indexed_decision_reply(raw)
            || (check_relaxation_qualifiers
                && (contains_relaxation_scope_or_deferred_qualifier(&stripped)
                    || contains_relaxation_retraction_or_joking_cue(&stripped)))
    })
}

pub(super) fn strip_rejected_title_prefix(title: &str) -> &str {
    let trimmed = title.trim();
    if let Some(rest) = trimmed.strip_prefix("Rejected (")
        && let Some((_, tail)) = rest.split_once("):")
    {
        return tail.trim();
    }
    trimmed
}

pub(super) fn answer_is_structurally_bound_to_quote(proposed_answer: &str, needle: &str) -> bool {
    const POLARITY_WORDS: &[&str] = &[
        "no",
        "not",
        "off",
        "never",
        "disable",
        "disabled",
        "disabling",
        "remove",
        "removed",
        "removing",
        "drop",
        "dropped",
        "without",
        "skip",
        "skipped",
        "down",
        "stop",
        "stopped",
        "cancel",
        "canceled",
        "cancelled",
        "none",
        "reject",
        "rejected",
        "forbid",
        "deny",
        "dont",
        "don't",
        "wont",
        "won't",
        "cant",
        "can't",
        "cannot",
        "false",
    ];
    let ans_low =
        normalize_whitespace(&normalize_smart_apostrophes(proposed_answer)).to_ascii_lowercase();
    let needle_low =
        normalize_whitespace(&normalize_smart_apostrophes(needle)).to_ascii_lowercase();
    if ans_low.is_empty() || needle_low.is_empty() {
        return false;
    }

    // Reject ANY polarity/negation/reversal word introduced by `proposed_answer` that is not
    // already present in `needle`.
    for pol in POLARITY_WORDS {
        if contains_phrase_word_bounded(&ans_low, pol)
            && !contains_phrase_word_bounded(&needle_low, pol)
        {
            return false;
        }
    }

    let ans_words = extract_alnum_words(&ans_low);
    let needle_words = extract_alnum_words(&needle_low);
    if ans_words.is_empty() || needle_words.is_empty() {
        return false;
    }

    // (a) Verbatim normalized phrase containment.
    let ans_phrase = ans_words.join(" ");
    let needle_phrase = needle_words.join(" ");
    if contains_phrase_word_bounded(&needle_phrase, &ans_phrase) {
        return true;
    }

    // (b) Every content word (including single-character option labels/digits like "a"/"b"/"2"
    //     when not used as a mid-phrase indefinite article) in `proposed_answer` appears
    //     word-bounded in `needle`.
    let needle_word_set: BTreeSet<&str> = needle_words.iter().map(String::as_str).collect();
    let ans_content_words: Vec<&str> = ans_words
        .iter()
        .enumerate()
        .filter_map(|(idx, w)| {
            let ws = w.as_str();
            if ws.len() >= 2 {
                (!matches!(ws, "an" | "the" | "to" | "of" | "for" | "in" | "on")).then_some(ws)
            } else if ws == "i" {
                None
            } else if ws != "a" {
                Some(ws)
            } else {
                let is_last = idx + 1 == ans_words.len();
                let prev_is_selector = idx > 0
                    && matches!(
                        ans_words[idx - 1].as_str(),
                        "option"
                            | "opt"
                            | "choice"
                            | "plan"
                            | "tier"
                            | "track"
                            | "path"
                            | "arm"
                            | "group"
                            | "variant"
                            | "type"
                            | "level"
                            | "class"
                            | "mode"
                            | "phase"
                            | "stage"
                            | "step"
                            | "part"
                    );
                (is_last || prev_is_selector || ans_words.len() <= 2).then_some(ws)
            }
        })
        .collect();
    !ans_content_words.is_empty()
        && ans_content_words
            .iter()
            .all(|w| needle_word_set.contains(w))
}

fn singularize_topic_token(word: &str) -> &str {
    if word.len() >= 4 && word.ends_with('s') && !word.ends_with("ss") {
        &word[..word.len() - 1]
    } else {
        word
    }
}

pub(super) fn extract_topic_binding_tokens(title: &str, anchors: &[Anchor]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut push_from = |src: &str| {
        for word in extract_alnum_words(src) {
            if word.len() >= 3 && !is_generic_target_stopword(&word) {
                out.insert(singularize_topic_token(&word).to_string());
            }
        }
    };
    push_from(title);
    for anchor in anchors {
        push_from(&anchor.path);
        if let Some(ref sym) = anchor.symbol {
            push_from(sym);
        }
    }
    out
}

pub(super) fn text_binds_topic_tokens(text: &str, topic_tokens: &BTreeSet<String>) -> bool {
    if topic_tokens.is_empty() {
        return false;
    }
    extract_alnum_words(text)
        .iter()
        .any(|w| w.len() >= 3 && topic_tokens.contains(singularize_topic_token(w)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShortDecisionReply {
    BareAffirmative,
    IndexedOption {
        item_num: Option<u32>,
        option_letter: Option<char>,
        is_affirmative: bool,
    },
    Other,
}

pub(super) fn is_bare_affirmative_text(text: &str) -> bool {
    let stripped = strip_surrounding_quote_punct(text);
    matches!(
        stripped.as_str(),
        "yes" | "ok" | "okay" | "sure" | "yup" | "yep" | "go" | "do it"
    )
}

pub(super) fn classify_short_decision_reply(needle: &str) -> ShortDecisionReply {
    let stripped = strip_surrounding_quote_punct(needle);
    if stripped.is_empty() {
        return ShortDecisionReply::Other;
    }
    if is_bare_affirmative_text(&stripped) {
        return ShortDecisionReply::BareAffirmative;
    }
    if stripped.len() == 1 {
        let b = stripped.as_bytes()[0];
        if matches!(b, b'a'..=b'f') {
            return ShortDecisionReply::IndexedOption {
                item_num: None,
                option_letter: Some(b as char),
                is_affirmative: false,
            };
        }
    }
    if let Some(rest) = stripped
        .strip_prefix("option ")
        .or_else(|| stripped.strip_prefix("opt "))
        .or_else(|| stripped.strip_prefix("choice "))
    {
        let r = rest.trim();
        if r.len() == 1 && matches!(r.as_bytes()[0], b'a'..=b'f') {
            return ShortDecisionReply::IndexedOption {
                item_num: None,
                option_letter: Some(r.as_bytes()[0] as char),
                is_affirmative: false,
            };
        }
    }
    let s = stripped.strip_prefix('#').unwrap_or(&stripped).trim();
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Ok(num) = s[..digits].parse::<u32>()
        && num >= 1
    {
        let tail = s[digits..]
            .trim_start_matches([' ', ':', '.', ')', '-', '/'])
            .trim();
        if tail.len() == 1 && matches!(tail.as_bytes()[0], b'a'..=b'f') {
            return ShortDecisionReply::IndexedOption {
                item_num: Some(num),
                option_letter: Some(tail.as_bytes()[0] as char),
                is_affirmative: false,
            };
        }
        if let Some(rest) = tail
            .strip_prefix("option ")
            .or_else(|| tail.strip_prefix("opt "))
            .or_else(|| tail.strip_prefix("choice "))
        {
            let r = rest.trim();
            if r.len() == 1 && matches!(r.as_bytes()[0], b'a'..=b'f') {
                return ShortDecisionReply::IndexedOption {
                    item_num: Some(num),
                    option_letter: Some(r.as_bytes()[0] as char),
                    is_affirmative: false,
                };
            }
        }
        if is_bare_affirmative_text(tail) {
            return ShortDecisionReply::IndexedOption {
                item_num: Some(num),
                option_letter: None,
                is_affirmative: true,
            };
        }
    }
    ShortDecisionReply::Other
}

#[derive(Debug, Clone)]
pub(super) struct ParsedDecisionOption {
    pub(super) label: char,
    pub(super) normalized_text: String,
    pub(super) is_recommended: bool,
}

#[derive(Debug, Clone)]
pub(super) struct ParsedDecisionOptions {
    pub(super) options: Vec<ParsedDecisionOption>,
    pub(super) recommended_texts: Vec<String>,
    pub(super) has_competing_options: bool,
}

impl ParsedDecisionOptions {
    pub(super) fn has_recommendation(&self) -> bool {
        !self.recommended_texts.is_empty() || self.options.iter().any(|o| o.is_recommended)
    }
}

fn normalize_option_text_exact(text: &str) -> String {
    let low = normalize_whitespace(&normalize_smart_apostrophes(text)).to_ascii_lowercase();
    let without_rec = low.replace("(recommended)", "");
    normalize_whitespace(&without_rec)
        .trim_matches(|c: char| {
            matches!(
                c,
                '.' | '!' | ',' | ';' | ':' | '"' | '\'' | '-' | '\u{2014}' | '\u{2013}'
            )
        })
        .trim()
        .to_string()
}

fn strip_leading_option_label(text: &str) -> (Option<char>, String) {
    let norm = normalize_whitespace(&normalize_smart_apostrophes(text)).to_ascii_lowercase();
    let trimmed = norm.trim();
    if let Some(rest) = trimmed
        .strip_prefix("option ")
        .or_else(|| trimmed.strip_prefix("opt "))
        .or_else(|| trimmed.strip_prefix("choice "))
    {
        let r = rest.trim_start();
        if let Some(first) = r.as_bytes().first().copied()
            && matches!(first, b'a'..=b'f')
        {
            let tail = &r[1..];
            if let Some(after) = tail
                .strip_prefix(':')
                .or_else(|| tail.strip_prefix(')'))
                .or_else(|| tail.strip_prefix(" -"))
                .or_else(|| tail.strip_prefix(" \u{2014}"))
                .or_else(|| tail.strip_prefix(" \u{2013}"))
                .or_else(|| tail.strip_prefix(' '))
            {
                return (Some(first as char), after.trim().to_string());
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix('(')
        && rest.len() >= 2
        && matches!(rest.as_bytes()[0], b'a'..=b'f')
        && rest.as_bytes()[1] == b')'
    {
        let letter = rest.as_bytes()[0] as char;
        let after = rest[2..].trim_start_matches([':', ' ', '-', '\u{2014}', '\u{2013}']);
        return (Some(letter), after.trim().to_string());
    }
    if let Some(first) = trimmed.as_bytes().first().copied()
        && matches!(first, b'a'..=b'f')
    {
        let tail = &trimmed[1..];
        if let Some(after) = tail
            .strip_prefix(':')
            .or_else(|| tail.strip_prefix(')'))
            .or_else(|| tail.strip_prefix(". "))
            .or_else(|| tail.strip_prefix(" - "))
            .or_else(|| tail.strip_prefix(" \u{2014} "))
            .or_else(|| tail.strip_prefix(" \u{2013} "))
        {
            return (Some(first as char), after.trim().to_string());
        }
    }
    (None, trimmed.to_string())
}

fn parse_labeled_options_from_text(text: &str) -> Vec<ParsedDecisionOption> {
    let norm = text.replace("\r\n", "\n").replace('\r', "\n");
    let bytes = norm.as_bytes();
    let mut markers: Vec<(usize, usize, char)> = Vec::new();

    let mut pos = 0usize;
    while pos < bytes.len() {
        let valid_boundary = if pos == 0 {
            true
        } else {
            let mut k = pos;
            while k > 0 && matches!(bytes[k - 1], b' ' | b'\t') {
                k -= 1;
            }
            if k == 0 || matches!(bytes[k - 1], b'\n' | b',' | b';' | b'|' | b'/') {
                true
            } else if matches!(bytes[k - 1], b'-' | b'*') {
                // List bullet at start of line (`- A: ...`, `* A: ...`).
                let mut m = k - 1;
                while m > 0 && matches!(bytes[m - 1], b' ' | b'\t') {
                    m -= 1;
                }
                m == 0 || bytes[m - 1] == b'\n'
            } else {
                false
            }
        };

        if valid_boundary {
            let slice = &norm[pos..];
            let slice_low = slice.to_ascii_lowercase();
            let (kw_len, had_kw) = if slice_low.starts_with("option ") {
                ("option ".len(), true)
            } else if slice_low.starts_with("opt ") {
                ("opt ".len(), true)
            } else {
                (0, false)
            };
            let mut p = pos + kw_len;
            while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
            let had_paren = !had_kw && p < bytes.len() && bytes[p] == b'(';
            if had_paren {
                p += 1;
            }
            let had_bold = norm[p..].starts_with("**");
            if had_bold {
                p += 2;
            }
            if p < bytes.len() && matches!(bytes[p], b'A'..=b'F' | b'a'..=b'f') {
                let raw_letter = bytes[p];
                let letter = (raw_letter as char).to_ascii_lowercase();
                let mut after = p + 1;
                if had_bold && norm[after..].starts_with("**") {
                    after += 2;
                }
                let matched_delim = if had_paren {
                    if after < bytes.len() && bytes[after] == b')' {
                        after += 1;
                        if after < bytes.len() && bytes[after] == b':' {
                            after += 1;
                        }
                        after == bytes.len() || matches!(bytes[after], b' ' | b'\t' | b'\n')
                    } else {
                        false
                    }
                } else if had_kw {
                    if after < bytes.len() && matches!(bytes[after], b':' | b')' | b'-') {
                        after += 1;
                        after == bytes.len() || matches!(bytes[after], b' ' | b'\t' | b'\n')
                    } else {
                        after == bytes.len() || matches!(bytes[after], b' ' | b'\t' | b'\n')
                    }
                } else if after < bytes.len() && matches!(bytes[after], b':' | b')') {
                    let delim = bytes[after];
                    after += 1;
                    // Avoid URL schemes or mid-word colons.
                    let followed_ok = after == bytes.len()
                        || (matches!(bytes[after], b' ' | b'\t' | b'\n')
                            && !(delim == b':' && bytes.get(after) == Some(&b'/')));
                    let case_ok = raw_letter.is_ascii_uppercase()
                        || pos == 0
                        || matches!(bytes.get(pos.saturating_sub(1)), Some(b'\n' | b' ' | b'\t'));
                    followed_ok && case_ok
                } else {
                    false
                };

                if matched_delim {
                    markers.push((pos, after, letter));
                    pos = after;
                    continue;
                }
            }
        }
        pos += norm[pos..].chars().next().map_or(1, char::len_utf8);
    }

    let mut out = Vec::new();
    for idx in 0..markers.len() {
        let (_, content_start, label) = markers[idx];
        let content_end = if idx + 1 < markers.len() {
            markers[idx + 1].0
        } else {
            norm.len()
        };
        let seg = norm[content_start..content_end]
            .trim()
            .trim_end_matches([',', ';', '|', '/'])
            .trim();
        let seg_low = seg.to_ascii_lowercase();
        let is_recommended = seg_low.contains("(recommended)");
        out.push(ParsedDecisionOption {
            label,
            normalized_text: normalize_option_text_exact(seg),
            is_recommended,
        });
    }
    out
}

pub(super) fn parse_decision_options(title: &str, body: &str) -> ParsedDecisionOptions {
    let mut options = parse_labeled_options_from_text(body);
    if options.is_empty() {
        options = parse_labeled_options_from_text(title);
    }
    let mut recommended_texts: Vec<String> = Vec::new();
    let norm_body = body.replace("\r\n", "\n").replace('\r', "\n");
    for line in norm_body.split('\n') {
        let trimmed = line.trim();
        let low = trimmed.to_ascii_lowercase();
        if let Some(rest) = low.strip_prefix("recommended:") {
            let clean = rest.trim();
            if !clean.is_empty() {
                recommended_texts.push(clean.to_string());
                for opt in &mut options {
                    if answer_is_pure_option_label(clean, opt.label)
                        || normalize_option_text_exact(clean) == opt.normalized_text
                    {
                        opt.is_recommended = true;
                    }
                }
            }
        } else if low.contains("(recommended)") {
            recommended_texts.push(trimmed.to_string());
        }
    }
    let body_low = normalize_whitespace(body).to_ascii_lowercase();
    let has_competing_options = options.len() >= 2 || contains_phrase_word_bounded(&body_low, "vs");
    ParsedDecisionOptions {
        options,
        recommended_texts,
        has_competing_options,
    }
}

pub(super) fn answer_is_pure_option_label(norm_answer: &str, letter: char) -> bool {
    let stripped = strip_surrounding_quote_punct(norm_answer);
    if stripped == letter.to_string()
        || stripped == format!("option {letter}")
        || stripped == format!("opt {letter}")
        || stripped == format!("choice {letter}")
    {
        return true;
    }
    let s = stripped.strip_prefix('#').unwrap_or(&stripped).trim();
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let tail = s[digits..]
            .trim_start_matches([' ', ':', '.', ')', '-', '/'])
            .trim();
        return tail == letter.to_string()
            || tail == format!("option {letter}")
            || tail == format!("opt {letter}");
    }
    false
}

pub(super) fn answer_matches_verbatim_option_text(
    norm_answer: &str,
    target_opt: &ParsedDecisionOption,
) -> bool {
    let (lead_letter, body) = strip_leading_option_label(norm_answer);
    if lead_letter.is_some_and(|l| l != target_opt.label) {
        return false;
    }
    let clean_body = normalize_option_text_exact(&body);
    !target_opt.normalized_text.is_empty() && clean_body == target_opt.normalized_text
}

pub(super) fn answer_matches_exact_labeled_option(
    norm_answer: &str,
    needle: &str,
    target_opt: &ParsedDecisionOption,
) -> bool {
    if quotes_match_ignoring_trailing_punct(needle, norm_answer)
        || answer_is_pure_option_label(norm_answer, target_opt.label)
    {
        return true;
    }
    answer_matches_verbatim_option_text(norm_answer, target_opt)
}

pub(super) fn answer_matches_exact_recommended_option(
    norm_answer: &str,
    needle: &str,
    parsed: &ParsedDecisionOptions,
) -> bool {
    if !parsed.has_recommendation() {
        return false;
    }
    let (ans_lead_letter, ans_stripped) = strip_leading_option_label(norm_answer);
    if let Some(letter) = ans_lead_letter
        && parsed
            .options
            .iter()
            .any(|o| o.label == letter && !o.is_recommended)
    {
        return false;
    }
    if parsed
        .options
        .iter()
        .filter(|o| o.is_recommended)
        .any(|o| answer_matches_exact_labeled_option(norm_answer, needle, o))
    {
        return true;
    }
    let ans_clean = normalize_option_text_exact(norm_answer);
    let ans_body = normalize_option_text_exact(&ans_stripped);
    for rec in &parsed.recommended_texts {
        let rec_clean = normalize_option_text_exact(rec);
        let (_, rec_stripped) = strip_leading_option_label(rec);
        let rec_body = normalize_option_text_exact(&rec_stripped);
        if (!rec_clean.is_empty() && ans_clean == rec_clean)
            || (!rec_body.is_empty() && ans_body == rec_body)
        {
            return true;
        }
    }
    false
}

pub(super) fn quote_binds_parsed_decision_option(
    needle: &str,
    parsed: &ParsedDecisionOptions,
) -> bool {
    let needle_phrase = extract_alnum_words(&normalize_smart_apostrophes(needle)).join(" ");
    if needle_phrase.is_empty() {
        return false;
    }
    for opt in &parsed.options {
        let opt_phrase = extract_alnum_words(&opt.normalized_text).join(" ");
        if !opt_phrase.is_empty() && contains_phrase_word_bounded(&needle_phrase, &opt_phrase) {
            return true;
        }
        if contains_phrase_word_bounded(&needle_phrase, &format!("option {}", opt.label))
            || contains_phrase_word_bounded(&needle_phrase, &format!("opt {}", opt.label))
            || contains_phrase_word_bounded(&needle_phrase, &format!("choice {}", opt.label))
        {
            return true;
        }
    }
    false
}

pub(super) fn quote_binds_decision_body_token(needle: &str, dec_body: &str) -> bool {
    let body_tokens: BTreeSet<String> = extract_alnum_words(dec_body)
        .into_iter()
        .filter(|w| w.len() >= 3 && !is_generic_target_stopword(w))
        .collect();
    if body_tokens.is_empty() {
        return false;
    }
    extract_alnum_words(needle)
        .iter()
        .any(|w| body_tokens.contains(w))
}

pub(super) fn contains_decision_answer_intent(text: &str, target_id_low: &str) -> bool {
    const DECISION_CUES: &[&str] = &[
        "go with",
        "pick",
        "choose",
        "select",
        "selected",
        "accept",
        "accepted",
        "adopt",
        "adopted",
        "answer",
        "answered",
        "option",
        "let's",
        "lets",
        "prefer",
        "default to",
        "switch to",
        "set",
        "enable",
        "enabled",
        "disable",
    ];
    if contains_affirmative_operation_intent(
        text,
        target_id_low,
        GuardrailMutationOp::SupersedeOrRelax,
    ) || contains_affirmative_operation_intent(
        text,
        target_id_low,
        GuardrailMutationOp::Withdraw,
    ) || contains_affirmative_operation_intent(
        text,
        target_id_low,
        GuardrailMutationOp::Reanchor,
    ) {
        return true;
    }
    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    if DECISION_CUES
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
    {
        return true;
    }
    (contains_phrase_word_bounded(&low, "use") || contains_phrase_word_bounded(&low, "using"))
        && !contains_phrase_word_bounded(&low, "i use")
        && !contains_phrase_word_bounded(&low, "we use")
}
