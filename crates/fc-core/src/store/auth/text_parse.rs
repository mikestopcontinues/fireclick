pub(in crate::store) fn normalize_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn is_ambiguous_or_negative_short_quote(needle: &str) -> bool {
    let stripped = needle
        .trim_matches(|c: char| matches!(c, '.' | '!' | '?' | ',' | ';' | ':' | '"' | '\''))
        .trim()
        .to_ascii_lowercase();
    stripped.is_empty()
        || matches!(
            stripped.as_str(),
            "no" | "nope"
                | "stop"
                | "wait"
                | "cancel"
                | "abort"
                | "skip"
                | "hi"
                | "hey"
                | "thanks"
                | "thx"
                | "lol"
        )
}

pub(in crate::store) fn normalize_smart_apostrophes(raw: &str) -> String {
    raw.replace(['\u{2019}', '\u{2018}'], "'")
}

fn is_word_boundary_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '\''
}

pub(in crate::store) fn contains_phrase_word_bounded(low: &str, phrase: &str) -> bool {
    if phrase.is_empty() || low.len() < phrase.len() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = low[start..].find(phrase) {
        let pos = start + rel;
        let end = pos + phrase.len();
        let before_ok = low[..pos]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_boundary_char(c));
        let after_ok = low[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_word_boundary_char(c));
        if before_ok && after_ok {
            return true;
        }
        start = pos + low[pos..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn count_leading_fence_bytes(s: &str) -> Option<(u8, usize)> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = bytes.iter().take_while(|&&b| b == first).count();
    (len >= 3).then_some((first, len))
}

fn find_fence_run(s: &str, fc: u8, min_len: usize) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == fc {
            let start = i;
            while i < bytes.len() && bytes[i] == fc {
                i += 1;
            }
            if i - start >= min_len {
                return Some((start, i));
            }
        } else {
            i += 1;
        }
    }
    None
}

fn strip_inline_fences_from_line(line: &str) -> (String, Option<(u8, usize)>) {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut chunk_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'`' || b == b'~' {
            let start = i;
            while i < bytes.len() && bytes[i] == b {
                i += 1;
            }
            let run_len = i - start;
            if run_len >= 3 {
                out.push_str(&line[chunk_start..start]);
                if let Some((_, close_end_rel)) = find_fence_run(&line[i..], b, run_len) {
                    out.push(' ');
                    i += close_end_rel;
                    chunk_start = i;
                } else {
                    return (out, Some((b, run_len)));
                }
            }
        } else {
            i += 1;
        }
    }
    out.push_str(&line[chunk_start..]);
    (out, None)
}

/// CommonMark §4.5: code fences may only be preceded by 0 to 3 ASCII space characters (`U+0020`).
/// Tabs, 4+ spaces, and Unicode whitespace (such as NBSP `\u{00A0}`) must NOT be stripped before
/// recognizing a code fence delimiter.
fn strip_up_to_3_ascii_spaces(line: &str) -> Option<&str> {
    let mut spaces = 0usize;
    for (idx, b) in line.bytes().enumerate() {
        if b == b' ' {
            spaces += 1;
            if spaces > 3 {
                return None;
            }
        } else {
            return Some(&line[idx..]);
        }
    }
    Some("")
}

/// Removes all fenced code blocks (```` ```...``` ```` and `~~~...~~~`, including indented,
/// inline/single-line, and unclosed trailing fences) from `prompt` while preserving non-fenced
/// lines and single/double inline backtick identifiers.
pub fn strip_fenced_code_blocks(prompt: &str) -> String {
    let norm = prompt.replace("\r\n", "\n").replace('\r', "\n");
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_fence: Option<(u8, usize)> = None;
    let mut in_blockquote = false;
    let mut blockquote_in_fence: Option<(u8, usize)> = None;
    let mut blockquote_ended_sentence = false;
    let mut in_indented_code = false;
    let mut prev_line_blank = true;

    for line in norm.split('\n') {
        if let Some((fc, flen)) = in_fence {
            if let Some(after_indent) = strip_up_to_3_ascii_spaces(line)
                && let Some((close_fc, close_len)) = count_leading_fence_bytes(after_indent)
                && close_fc == fc
                && close_len >= flen
                && after_indent[close_len..]
                    .bytes()
                    .all(|b| b == b' ' || b == b'\t')
            {
                in_fence = None;
                prev_line_blank = true;
            } else {
                prev_line_blank = false;
            }
            out_lines.push(String::new());
            continue;
        }

        let trimmed = line.trim_start();
        if in_blockquote {
            if trimmed.is_empty() {
                in_blockquote = false;
                blockquote_in_fence = None;
                prev_line_blank = true;
                if blockquote_ended_sentence {
                    out_lines.push(String::new());
                } else {
                    // Preserve an unpunctuated blockquote boundary so `> Quote line\n\nPlease...`
                    // remains marked as quoted rather than collapsing into a fresh directive.
                    out_lines.push(">".to_string());
                }
                continue;
            }
            if trimmed.starts_with('>') {
                // Inside a `>` blockquote line, track any nested code fence strictly locally to
                // the blockquote so `> ```\n> ...\n> ```\n\nPlease...` never leaks `in_fence`
                // past the blockquote and closes cleanly as a complete quoted block.
                let after_gt = trimmed.trim_start_matches('>');
                let bq_raw = after_gt.strip_prefix(' ').unwrap_or(after_gt);
                let bq_fence_slice = strip_up_to_3_ascii_spaces(bq_raw);
                let bq_inner = bq_raw.trim_start();
                if let Some((bfc, bflen)) = blockquote_in_fence {
                    if let Some(after_indent) = bq_fence_slice
                        && let Some((close_fc, close_len)) = count_leading_fence_bytes(after_indent)
                        && close_fc == bfc
                        && close_len >= bflen
                        && after_indent[close_len..]
                            .bytes()
                            .all(|b| b == b' ' || b == b'\t')
                    {
                        blockquote_in_fence = None;
                        blockquote_ended_sentence = true;
                    } else {
                        blockquote_ended_sentence = false;
                    }
                } else if let Some(after_indent) = bq_fence_slice
                    && let Some((bfc, bflen)) = count_leading_fence_bytes(after_indent)
                    && find_fence_run(&after_indent[bflen..], bfc, bflen).is_none()
                {
                    blockquote_in_fence = Some((bfc, bflen));
                    blockquote_ended_sentence = false;
                } else {
                    blockquote_ended_sentence = matches!(
                        bq_inner.trim_end().chars().next_back(),
                        Some('.' | '!' | '?' | ';')
                    );
                }
                prev_line_blank = false;
                out_lines.push(String::new());
                continue;
            }
            blockquote_in_fence = None;
            blockquote_ended_sentence = matches!(
                trimmed.trim_end().chars().next_back(),
                Some('.' | '!' | '?' | ';')
            );
            if let Some((fc, flen)) = count_leading_fence_bytes(trimmed)
                && find_fence_run(&trimmed[flen..], fc, flen).is_none()
            {
                in_blockquote = false;
                in_fence = Some((fc, flen));
            }
            prev_line_blank = false;
            out_lines.push(String::new());
            continue;
        }

        if trimmed.is_empty() {
            prev_line_blank = true;
            out_lines.push(String::new());
            continue;
        }

        if trimmed.starts_with('>') {
            in_blockquote = true;
            in_indented_code = false;
            prev_line_blank = false;
            let bq_inner = trimmed.trim_start_matches('>').trim_start();
            if let Some((bfc, bflen)) = count_leading_fence_bytes(bq_inner)
                && find_fence_run(&bq_inner[bflen..], bfc, bflen).is_none()
            {
                blockquote_in_fence = Some((bfc, bflen));
                blockquote_ended_sentence = false;
            } else {
                blockquote_in_fence = None;
                blockquote_ended_sentence = matches!(
                    bq_inner.trim_end().chars().next_back(),
                    Some('.' | '!' | '?' | ';')
                );
            }
            out_lines.push(String::new());
            continue;
        }

        let indent_cols: usize = line
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .map(|b| if b == b'\t' { 4 } else { 1 })
            .sum();
        if (prev_line_blank || in_indented_code) && indent_cols >= 4 {
            in_indented_code = true;
            prev_line_blank = false;
            out_lines.push(String::new());
            continue;
        }
        in_indented_code = false;
        prev_line_blank = false;

        if let Some((fc, flen)) = count_leading_fence_bytes(trimmed)
            && find_fence_run(&trimmed[flen..], fc, flen).is_none()
        {
            in_fence = Some((fc, flen));
            out_lines.push(String::new());
            continue;
        }

        let (cleaned, opened_fence) = strip_inline_fences_from_line(line);
        if opened_fence.is_some() {
            in_fence = opened_fence;
        }
        out_lines.push(cleaned);
    }

    out_lines.join("\n")
}

/// Strips optional leading list marker (`- `, `* `, `1. `, `2) `) and optional confirmation
/// lead-in (`yes, `, `ok, `, `okay, `, `sure, `) from a normalized lowercase sentence.
pub(super) fn strip_sentence_lead_in(sentence: &str) -> String {
    let norm = normalize_whitespace(&normalize_smart_apostrophes(sentence)).to_ascii_lowercase();
    let mut s = norm.trim();
    if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
        s = rest.trim_start();
    } else {
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            let after_digits = &s[digits..];
            if let Some(rest) = after_digits
                .strip_prefix(". ")
                .or_else(|| after_digits.strip_prefix(") "))
            {
                s = rest.trim_start();
            }
        }
    }
    for lead in ["yes, ", "ok, ", "okay, ", "sure, "] {
        if let Some(rest) = s.strip_prefix(lead) {
            s = rest.trim_start();
            break;
        }
    }
    s.to_string()
}

pub(super) fn strip_optional_leading_article(s: &str) -> &str {
    let s = s.trim_start_matches(['`', '"', '\'', ' ']);
    for art in ["the ", "an ", "a "] {
        if let Some(rest) = s.strip_prefix(art) {
            return rest.trim_start_matches(['`', '"', '\'', ' ']);
        }
    }
    s
}

pub(super) fn normalized_starts_with_bounded(haystack: &str, prefix: &str) -> bool {
    if prefix.is_empty() || !haystack.starts_with(prefix) {
        return false;
    }
    match haystack[prefix.len()..].chars().next() {
        None => true,
        Some(c) => !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '\'',
    }
}

pub(super) fn strip_optional_leading_determiner(s: &str) -> &str {
    let s = s.trim_start_matches(['`', '"', '\'', ' ']);
    for det in [
        "these ", "those ", "this ", "that ", "the ", "our ", "any ", "an ", "my ", "a ",
    ] {
        if let Some(rest) = s.strip_prefix(det) {
            return rest.trim_start_matches(['`', '"', '\'', ' ']);
        }
    }
    s
}

pub(super) fn is_short_generic_stopword(word: &str) -> bool {
    matches!(
        word,
        "the"
            | "and"
            | "for"
            | "not"
            | "add"
            | "use"
            | "new"
            | "old"
            | "all"
            | "any"
            | "our"
            | "its"
            | "via"
            | "per"
            | "get"
            | "set"
            | "run"
            | "fix"
            | "try"
            | "now"
            | "yet"
            | "out"
            | "off"
            | "too"
            | "may"
            | "can"
            | "has"
            | "had"
            | "was"
            | "are"
            | "but"
            | "way"
            | "one"
            | "two"
            | "few"
            | "own"
            | "sub"
            | "pre"
            | "non"
            | "ban"
            | "cut"
            | "end"
            | "nix"
            | "on"
            | "in"
            | "to"
            | "of"
            | "at"
            | "by"
            | "as"
            | "is"
            | "it"
            | "be"
            | "or"
            | "no"
            | "my"
            | "we"
            | "do"
    )
}

/// Splits a matched enclosing span into `(first_sentence, internal_tail)` at the earliest
/// internal sentence boundary (`. `, `!`, `?`, `;`, or `\n`), skipping any leading numbered-list
/// marker (`1. `, `2) `). This ensures multi-sentence quotes (`Please relax rule-hv to guide.
/// Hold my beer.`) cannot hide a trailing retraction inside `enclosing_sentence`.
pub(super) fn split_first_sentence_and_tail(text: &str) -> (&str, &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ("", "");
    }
    let bytes = trimmed.as_bytes();
    let mut scan_start = 0usize;
    if starts_with_numbered_list_item(trimmed) {
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        scan_start = (digits + 2).min(bytes.len());
    }
    let mut i = scan_start;
    while i < bytes.len() {
        let b = bytes[i];
        let is_boundary = matches!(b, b'!' | b'?' | b';' | b'\n')
            || (b == b'.' && matches!(bytes.get(i + 1), Some(b' ' | b'\t' | b'\n')));
        if is_boundary {
            let split_at = if b == b'\n' { i } else { i + 1 };
            let head = trimmed[..split_at].trim();
            let tail = trimmed[split_at..].trim();
            return (head, tail);
        }
        i += 1;
    }
    (trimmed, "")
}

pub(super) fn contains_conditional_or_hedge_subordinator(text: &str) -> bool {
    const SUBORDINATORS: &[&str] = &[
        "if",
        "unless",
        "when",
        "whenever",
        "until",
        "till",
        "provided",
        "providing",
        "assuming",
        "assumed",
        "once",
        "except",
        "pending",
        "later",
        "tomorrow",
        "maybe",
        "perhaps",
        "might",
        "should",
        "would",
        "could",
        "contingent",
        "conditional",
        "after",
        "upon",
        "barring",
        "supposing",
        "hypothetically",
        "tentatively",
        "possibly",
        "presumably",
        "supposedly",
        "only if",
        "in case",
        "in the event",
        "on condition",
        "as long as",
        "so long as",
        "subject to",
        "depending on",
        "wait until",
    ];
    let low = normalize_whitespace(&normalize_smart_apostrophes(text))
        .to_ascii_lowercase()
        .replace("done_when", "donecriteria")
        .replace("done-when", "donecriteria");
    SUBORDINATORS
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
}

pub(super) fn contains_explicit_retraction_cue(text: &str) -> bool {
    const RETRACTION_CUES: &[&str] = &[
        "forget",
        "nevermind",
        "never mind",
        "actually",
        "cancel",
        "canceled",
        "cancelled",
        "scratch that",
        "scratch",
        "belay",
        "belay that",
        "wait",
        "hold on",
        "hold off",
        "disregard",
        "ignore",
        "ignore that",
        "ignore above",
        "retract",
        "retracted",
        "rescind",
        "revoke",
        "reverse",
        "revert",
        "discard",
        "undo",
        "take that back",
        "changed my mind",
        "change of plan",
        "on second thought",
        "strike that",
        "jk",
        "just kidding",
        "kidding",
        "sarcasm",
        "joking",
        "nope",
        "nah",
        "oops",
        "no,",
    ];
    let low = normalize_whitespace(&normalize_smart_apostrophes(text)).to_ascii_lowercase();
    RETRACTION_CUES
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
        || low.contains("no,")
}

/// Checks ALL text appearing AFTER the matched enclosing sentence (in the SAME prompt or a newer
/// prompt turn) for any retraction, cancellation, negation, reversal, rollback, joking, or split
/// conditional (`Please relax rule-hv to guide. Actually forget that.`, `Please relax rule-hv to
/// guide.\nDo not relax rule-hv.`, `Relax nothing.`, `Roll that back.`, `Pause that.`, `Hold my
/// beer.`, Turn-2 `Keep rule-hv enforced.`, Turn-2 `Keep it strict.`).
pub(super) fn prompt_tail_has_retraction_or_condition(tail_after: &str) -> bool {
    const TAIL_NEGATIONS: &[&str] = &[
        "nothing",
        "roll",
        "pause",
        "paused",
        "hold",
        "revert",
        "back",
        "strict",
        "enforced",
        "enforce",
        "beer",
        "kidding",
        "sarcasm",
        "joking",
        "jk",
        "lol",
        "nevermind",
        "never mind",
        "forget",
        "cancel",
        "undo",
        "stop",
        "wait",
        "retract",
        "belay",
        "scratch",
        "disregard",
        "ignore",
        "actually",
        "nope",
        "no",
        "not",
        "don't",
        "dont",
        "do not",
        "never",
        "keep",
        "retain",
        "retained",
        "preserve",
        "preserved",
        "withdraw",
        "withdrawn",
        "drop",
        "dropped",
        "leave",
        "abort",
        "skip",
        "won't",
        "wont",
        "can't",
        "cant",
        "cannot",
        "instead",
    ];
    let trimmed = tail_after.trim();
    if trimmed.is_empty() {
        return false;
    }
    if contains_explicit_retraction_cue(trimmed)
        || contains_conditional_or_hedge_subordinator(trimmed)
    {
        return true;
    }
    let low = normalize_whitespace(&normalize_smart_apostrophes(trimmed)).to_ascii_lowercase();
    TAIL_NEGATIONS
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
}

fn starts_with_numbered_list_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let rest = &trimmed[digits..];
    rest.starts_with(". ") || rest.starts_with(") ")
}

pub(super) fn enclosing_sentences_with_tails_for_quote(
    prompt_text: &str,
    needle: &str,
) -> Vec<(String, String)> {
    let needle_low = needle.to_ascii_lowercase();
    if needle_low.is_empty() {
        return Vec::new();
    }
    let norm_lines_text = prompt_text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(normalize_whitespace)
        .collect::<Vec<_>>()
        .join("\n");
    let norm_low = norm_lines_text.to_ascii_lowercase();

    let extract_from = |haystack: &str, hay_low: &str| -> Vec<(String, String)> {
        let bytes = haystack.as_bytes();
        let mut out = Vec::new();
        let mut search_from = 0usize;
        while let Some(rel) = hay_low[search_from..].find(&needle_low) {
            let m_start = search_from + rel;
            let m_end = m_start + needle_low.len();

            // Walk backward to sentence boundary (preserving continuation across lines that
            // don't terminate a sentence, such as `Do not\nrelax...` or `Never:\n- relax...`).
            let mut sent_start = m_start;
            while sent_start > 0 {
                let prev_idx = sent_start - 1;
                let b = bytes[prev_idx];
                if matches!(b, b'!' | b'?' | b';') {
                    break;
                }
                if b == b'.' && matches!(bytes.get(prev_idx + 1), Some(b' ' | b'\n')) {
                    break;
                }
                if b == b'\n' {
                    let before_nl = haystack[..prev_idx].trim_end();
                    let prev_char = before_nl.chars().next_back();
                    let prev_ends_sentence = matches!(prev_char, Some('.' | '!' | '?' | ';'));
                    let after_nl = &haystack[sent_start..];
                    let cur_is_numbered = starts_with_numbered_list_item(after_nl);
                    let prev_ends_lead_in =
                        matches!(prev_char, Some(':' | ',' | '-' | '\u{2014}' | '\u{2013}'));
                    if prev_ends_sentence || (cur_is_numbered && !prev_ends_lead_in) {
                        break;
                    }
                }
                sent_start -= 1;
            }
            while sent_start < m_start
                && matches!(bytes.get(sent_start), Some(b' ' | b'\n' | b'\t'))
            {
                sent_start += 1;
            }

            // Walk forward to sentence boundary (including terminating punctuation like `?`).
            let mut sent_end = m_end;
            while sent_end < bytes.len() {
                let b = bytes[sent_end];
                if matches!(b, b'!' | b'?' | b';') {
                    sent_end += 1;
                    break;
                }
                if b == b'.'
                    && (sent_end + 1 == bytes.len()
                        || matches!(bytes.get(sent_end + 1), Some(b' ' | b'\n')))
                {
                    sent_end += 1;
                    break;
                }
                if b == b'\n' {
                    break;
                }
                sent_end += 1;
            }

            out.push((
                normalize_whitespace(&haystack[sent_start..sent_end]),
                haystack[sent_end..].to_string(),
            ));
            search_from = m_end.max(m_start + 1);
        }
        out
    };

    let spans = extract_from(&norm_lines_text, &norm_low);
    if !spans.is_empty() {
        return spans;
    }
    let flat = normalize_whitespace(prompt_text);
    let flat_low = flat.to_ascii_lowercase();
    extract_from(&flat, &flat_low)
}

pub(super) fn contains_negation_marker(text: &str) -> bool {
    const NEGATIONS: &[&str] = &[
        "don't",
        "dont",
        "do not",
        "won't",
        "wont",
        "can't",
        "cant",
        "cannot",
        "shouldn't",
        "shouldnt",
        "mustn't",
        "mustnt",
        "never",
        "not",
        "no",
        "nope",
        "nah",
        "refuse",
        "refused",
        "refusing",
        "reject",
        "rejected",
        "rejecting",
        "cancel",
        "canceled",
        "cancelled",
        "abort",
        "aborted",
        "stop",
        "deny",
        "denied",
        "forbid",
        "forbidden",
        "disallow",
        "disallowed",
        "prohibit",
        "prohibited",
        "keep it",
        "keep the",
        "keep this",
        "keep that",
    ];
    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    NEGATIONS
        .iter()
        .any(|marker| contains_phrase_word_bounded(&low, marker))
}

fn is_pure_numbered_prefix(raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches([':', ')', '.', '-']).trim();
    let digits_only = trimmed.strip_prefix('#').unwrap_or(trimmed).trim();
    !digits_only.is_empty() && digits_only.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn is_single_option_label_prefix(raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches([':', ')', '.', '-']).trim();
    if trimmed.len() == 1 && matches!(trimmed.as_bytes()[0], b'a'..=b'f') {
        return true;
    }
    if let Some(rest) = trimmed
        .strip_prefix("option ")
        .or_else(|| trimmed.strip_prefix("opt "))
        .or_else(|| trimmed.strip_prefix("choice "))
    {
        let r = rest.trim();
        return r.len() == 1 && matches!(r.as_bytes()[0], b'a'..=b'f');
    }
    false
}

pub(super) fn is_reported_speech_frame(enclosing_sentence: &str, needle: &str) -> bool {
    const REPORTED_CUES: &[&str] = &[
        "said",
        "says",
        "saying",
        "wrote",
        "writes",
        "writing",
        "asked",
        "asks",
        "asking",
        "mentioned",
        "mentions",
        "claimed",
        "claims",
        "posted",
        "posts",
        "commented",
        "comments",
        "noted",
        "notes",
        "told",
        "tells",
        "quoted",
        "quotes",
        "quoting",
        "replied",
        "replies",
        "suggested",
        "suggests",
        "requested",
        "requests",
        "emailed",
        "messaged",
        "pinged",
        "slacked",
        "tweeted",
        "reported",
        "reports",
        "stated",
        "states",
        "argued",
        "argues",
        "asserted",
        "asserts",
        "according to",
        "in slack",
        "on slack",
        "in email",
        "via email",
        "by email",
        "in an email",
        "on github",
        "in github",
        "in pr",
        "in the pr",
        "on the pr",
        "in issue",
        "in the issue",
        "on the issue",
        "in jira",
        "in linear",
        "in notion",
        "in confluence",
        "in discord",
        "in teams",
        "doc says",
        "docs say",
        "readme says",
        "comment says",
        "ticket says",
        "issue says",
        "pr says",
        "quoted from",
        "quote:",
    ];
    const SELF_DIRECTIVE_HEAD_CUES: &[&str] = &[
        "please",
        "go ahead",
        "approve",
        "allow",
        "override",
        "relax",
        "downgrade",
        "supersede",
        "loosen",
        "weaken",
        "reanchor",
        "re-anchor",
        "withdraw",
        "unblock",
        "remove",
        "disable",
        "ok to",
        "okay to",
        "fine to",
        "use",
        "prefer",
        "default to",
        "always",
        "choose",
        "pick",
        "select",
        "go with",
        "keep",
        "enable",
        "adopt",
        "switch to",
        "reject",
        "decline",
        "don't",
        "dont",
        "do not",
        "skip",
        "wontfix",
        "won't",
        "wont",
        "not doing",
        "rule out",
        "no to",
        "defer",
        "drop",
        "pass on",
        "never",
        "avoid",
    ];

    if enclosing_sentence.trim_start().starts_with('>') {
        return true;
    }

    let enc_low =
        normalize_whitespace(&normalize_smart_apostrophes(enclosing_sentence)).to_ascii_lowercase();
    if REPORTED_CUES
        .iter()
        .any(|cue| contains_phrase_word_bounded(&enc_low, cue))
    {
        return true;
    }

    let needle_low =
        normalize_whitespace(&normalize_smart_apostrophes(needle)).to_ascii_lowercase();
    if !needle_low.is_empty()
        && let Some(pos) = enc_low.find(&needle_low)
    {
        let raw_prefix = &enc_low[..pos];
        let trimmed_prefix = raw_prefix.trim();
        if !trimmed_prefix.is_empty() {
            if trimmed_prefix.ends_with('"')
                || trimmed_prefix.ends_with('\u{201c}')
                || trimmed_prefix.ends_with('\'')
                    && trimmed_prefix[..trimmed_prefix.len() - 1]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !c.is_ascii_alphanumeric())
            {
                return true;
            }
            if trimmed_prefix.contains(':')
                && !is_pure_numbered_prefix(trimmed_prefix)
                && !is_single_option_label_prefix(trimmed_prefix)
            {
                return true;
            }
        }
    }

    // Speaker attribution prefix at the start of the sentence (`Alice: please relax rule-hv`).
    if let Some(colon_idx) = enc_low.find(": ") {
        let head = enc_low[..colon_idx].trim();
        if !head.is_empty()
            && !is_pure_numbered_prefix(head)
            && !is_single_option_label_prefix(head)
            && !SELF_DIRECTIVE_HEAD_CUES
                .iter()
                .any(|cue| contains_phrase_word_bounded(head, cue))
        {
            return true;
        }
    }

    false
}

pub(super) fn contains_past_tense_narrative_indicator(text: &str) -> bool {
    const NARRATIVE_CUES: &[&str] = &[
        "yesterday",
        "last week",
        "last month",
        "last year",
        "in staging",
        "works fine",
        "worked fine",
        "used to",
        "in v1",
        "in v0",
        "previously",
        "formerly",
        "historically",
        "originally",
        "back when",
        "earlier today",
        "already works",
        "already worked",
        "before deciding",
        "ago",
    ];
    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    NARRATIVE_CUES
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
}

pub(super) fn contains_past_tense_narrative_indicator_strict(text: &str) -> bool {
    if contains_past_tense_narrative_indicator(text) {
        return true;
    }
    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    contains_phrase_word_bounded(&low, "was") || contains_phrase_word_bounded(&low, "were")
}

pub(super) fn split_prompt_candidate_sentences(raw_prompt: &str) -> Vec<String> {
    let norm = normalize_smart_apostrophes(raw_prompt)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut out = Vec::new();
    for line in norm.split('\n') {
        let trimmed_line = normalize_whitespace(line);
        if !trimmed_line.is_empty() {
            out.push(trimmed_line.clone());
        }
        let mut start = 0usize;
        let bytes = line.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            let is_boundary = matches!(b, b'!' | b'?' | b';')
                || (b == b'.'
                    && (i + 1 == bytes.len() || matches!(bytes.get(i + 1), Some(b' ' | b'\t'))));
            if is_boundary {
                let seg = normalize_whitespace(&line[start..=i]);
                if !seg.is_empty() && !out.contains(&seg) {
                    out.push(seg);
                }
                start = i + 1;
            }
            i += 1;
        }
        if start < bytes.len() {
            let seg = normalize_whitespace(&line[start..]);
            if !seg.is_empty() && !out.contains(&seg) {
                out.push(seg);
            }
        }
    }
    out
}

pub(super) fn strip_surrounding_quote_punct(text: &str) -> String {
    normalize_whitespace(text)
        .trim_matches(|c: char| matches!(c, '.' | '!' | ',' | ';' | ':' | '"' | '\''))
        .trim()
        .to_ascii_lowercase()
}

pub(super) fn quotes_match_ignoring_trailing_punct(a: &str, b: &str) -> bool {
    let na = strip_surrounding_quote_punct(a);
    let nb = strip_surrounding_quote_punct(b);
    !na.is_empty() && na == nb
}

pub(in crate::store) fn extract_alnum_words(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

pub(super) fn is_generic_target_stopword(word: &str) -> bool {
    matches!(
        word,
        "fireclick"
            | "rule"
            | "rules"
            | "entry"
            | "entries"
            | "task"
            | "tasks"
            | "file"
            | "files"
            | "code"
            | "test"
            | "tests"
            | "work"
            | "project"
            | "repo"
            | "branch"
            | "commit"
            | "change"
            | "changes"
            | "update"
            | "updates"
            | "please"
            | "should"
            | "must"
            | "check"
            | "checks"
            | "verify"
            | "block"
            | "guide"
            | "decision"
            | "decisions"
            | "fact"
            | "facts"
            | "always"
            | "never"
            | "with"
            | "from"
            | "that"
            | "this"
            | "these"
            | "those"
            | "have"
            | "will"
            | "when"
            | "only"
            | "into"
            | "onto"
            | "over"
            | "under"
            | "about"
            | "after"
            | "before"
            | "allow"
            | "allowed"
            | "relax"
            | "override"
            | "supersede"
            | "approve"
            | "approved"
            | "confirm"
            | "confirmed"
            | "ahead"
            | "proceed"
            | "instead"
            | "remove"
            | "disable"
            | "switch"
            | "replace"
            | "drop"
            | "make"
            | "keep"
            | "need"
            | "want"
            | "they"
            | "them"
            | "their"
            | "there"
            | "here"
            | "where"
            | "what"
            | "which"
            | "while"
            | "without"
            | "within"
            | "between"
            | "through"
            | "during"
            | "against"
            | "above"
            | "below"
            | "each"
            | "every"
            | "both"
            | "other"
            | "another"
            | "same"
            | "such"
            | "still"
            | "already"
            | "could"
            | "would"
            | "might"
            | "been"
            | "being"
            | "were"
            | "does"
            | "doing"
            | "using"
            | "used"
            | "uses"
            | "your"
            | "some"
            | "more"
            | "most"
            | "very"
            | "just"
            | "also"
            | "then"
            | "than"
            | "true"
            | "false"
            | "none"
            | "null"
            | "open"
            | "close"
            | "start"
            | "stop"
            | "done"
            | "pass"
            | "passes"
            | "fail"
            | "fails"
            | "workspace"
            | "session"
            | "sessions"
            | "prompt"
            | "prompts"
            | "note"
            | "notes"
            | "docs"
            | "guardrail"
            | "guardrails"
            | "policy"
            | "invariant"
            | "invariants"
            | "require"
            | "required"
            | "requires"
            | "enforce"
            | "enforced"
            | "enforces"
            | "ensure"
            | "ensures"
            | "strict"
            | "strictly"
            | "main"
            | "index"
            | "option"
            | "options"
            | "recommended"
            | "completely"
            | "unrelated"
            | "general"
            | "generic"
            | "default"
            | "simple"
            | "basic"
            | "entire"
            | "whole"
            | "total"
            | "totally"
            | "fully"
            | "really"
            | "actually"
            | "simply"
            | "basically"
            | "reject"
            | "rejected"
            | "rejection"
            | "candidate"
            | "permanent"
            | "transient"
            | "skip"
            | "defer"
            | "avoid"
            | "decline"
    )
}

pub(super) fn is_id_boundary_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '\'')
}

pub(super) fn contains_id_bounded(low: &str, id_low: &str) -> bool {
    if id_low.is_empty() || low.len() < id_low.len() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = low[start..].find(id_low) {
        let pos = start + rel;
        let end = pos + id_low.len();
        let before_ok = low[..pos]
            .chars()
            .next_back()
            .is_none_or(|c| !is_id_boundary_char(c));
        let after_ok = low[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_id_boundary_char(c));
        if before_ok && after_ok {
            return true;
        }
        start = pos + low[pos..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

pub(super) fn starts_with_id_bounded(haystack: &str, id_low: &str) -> bool {
    if id_low.is_empty() || !haystack.starts_with(id_low) {
        return false;
    }
    haystack[id_low.len()..]
        .chars()
        .next()
        .is_none_or(|c| !is_id_boundary_char(c))
}
