mod decisions;
mod operations;
mod text_parse;

pub use text_parse::strip_fenced_code_blocks;
pub(super) use text_parse::{
    contains_phrase_word_bounded, extract_alnum_words, normalize_smart_apostrophes,
    normalize_whitespace,
};

use super::{
    Anchor, Authority, BTreeSet, CoreResult, Entry, EntryKind, EntryStatus, GuardrailMutationOp,
    KnowledgeStore, RuleEffect, next_timestamp_rfc3339, normalized_anchor_path_set, params,
    redact_secrets, row_to_entry,
};
use crate::db::OptionalRowExt as _;
use decisions::{
    ParsedDecisionOption, ShortDecisionReply, answer_is_pure_option_label,
    answer_is_structurally_bound_to_quote, answer_matches_exact_labeled_option,
    answer_matches_exact_recommended_option, answer_matches_verbatim_option_text,
    answer_occupies_leading_choice_slot, classify_short_decision_reply,
    contains_decision_answer_intent, decision_choice_text_authorizes_op,
    extract_topic_binding_tokens, is_bare_affirmative_text, newer_prompts_have_decision_reply,
    newer_prompts_have_retraction, newer_prompts_have_retraction_with_scope,
    parse_decision_options, quote_binds_decision_body_token, quote_binds_parsed_decision_option,
    selected_option_authorizes_op_for_target, split_chosen_and_rejected_spans,
    split_chosen_and_rejected_spans_with_options, starts_with_decision_answer_starter,
    starts_with_preanswer_preference_starter, strip_rejected_title_prefix, text_binds_topic_tokens,
};
use operations::{
    contains_affirmative_operation_intent, contains_negated_rejection_marker,
    contains_rejection_directive_intent, contains_relaxation_retraction_or_joking_cue,
    contains_relaxation_scope_or_deferred_qualifier, extract_distinctive_target_tokens,
    extract_explicit_entry_ids, extract_operation_direct_object_tokens,
    extract_rejection_direct_object_tokens, operation_direct_object_binds_target,
    quote_binds_target, rejection_direct_object_binds_target,
    rejection_object_is_inverted_or_empty, strip_leading_operation_directive_starter,
    strip_leading_rejection_directive_starter,
};
use text_parse::{
    contains_conditional_or_hedge_subordinator, contains_explicit_retraction_cue,
    contains_id_bounded, contains_negation_marker, contains_past_tense_narrative_indicator,
    contains_past_tense_narrative_indicator_strict, enclosing_sentences_with_tails_for_quote,
    is_ambiguous_or_negative_short_quote, is_generic_target_stopword, is_reported_speech_frame,
    prompt_tail_has_retraction_or_condition, quotes_match_ignoring_trailing_punct,
    split_first_sentence_and_tail, split_prompt_candidate_sentences,
};

impl KnowledgeStore {
    pub fn record_prompt(&self, session_id: Option<&str>, prompt_text: &str) -> CoreResult<i64> {
        let redacted = redact_secrets(prompt_text);
        let ts = next_timestamp_rfc3339();
        self.conn.execute(
            "INSERT INTO prompt_log (session_id, prompt_text, created_at) VALUES (?1, ?2, ?3)",
            params![session_id, redacted, ts],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn verify_prompt_quote(&self, quote: &str) -> CoreResult<bool> {
        let needle = normalize_whitespace(&redact_secrets(quote));
        if needle.is_empty() {
            return Ok(false);
        }
        let mut stmt = self
            .conn
            .prepare("SELECT prompt_text FROM prompt_log ORDER BY id DESC")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let text: String = row.get(0)?;
            if normalize_whitespace(&text).contains(&needle) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn has_authenticated_session_prompts(&self) -> CoreResult<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM prompt_log WHERE session_id IS NOT NULL AND trim(session_id) != '')",
            [],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Resolves the uniquely active `session_id` that received a hook-authenticated user prompt
    /// within the last `window_secs` seconds. Used by shared long-lived stdio MCP servers (such as
    /// Antigravity's `fireclick mcp`) whose process environment lacks per-conversation session IDs.
    /// Fails closed (`Ok(None)`) whenever `0` or `>= 2` distinct sessions were active in the window
    /// so stale prompts from older sessions or concurrent sibling sessions can never bleed across.
    pub fn resolve_unambiguous_recent_prompt_session(
        &self,
        window_secs: i64,
    ) -> CoreResult<Option<String>> {
        let window_secs = window_secs.max(1);
        let now_s = jiff::Timestamp::now().as_second();
        let cutoff_s = now_s.saturating_sub(window_secs);
        let mut stmt = self.conn.prepare(
            "SELECT session_id, created_at FROM prompt_log
             WHERE session_id IS NOT NULL AND trim(session_id) != ''
             ORDER BY id DESC
             LIMIT 64",
        )?;
        let mut rows = stmt.query([])?;
        let mut active: BTreeSet<String> = BTreeSet::new();
        while let Some(row) = rows.next()? {
            let sid: String = row.get(0)?;
            let created_at: String = row.get(1)?;
            let Ok(ts) = created_at.trim().parse::<jiff::Timestamp>() else {
                continue;
            };
            let ts_s = ts.as_second();
            // Reject stale prompts older than `window_secs` and future-skewed timestamps (>60s ahead).
            if ts_s < cutoff_s || ts_s > now_s.saturating_add(60) {
                continue;
            }
            let trimmed = sid.trim();
            if !trimmed.is_empty() {
                active.insert(trimmed.to_string());
                if active.len() > 1 {
                    return Ok(None);
                }
            }
        }
        Ok(active.into_iter().next())
    }

    /// Returns `true` iff `session_id` has recorded at least one hook-authenticated user prompt
    /// within the last `window_secs` seconds (preventing stale cross-session ID replay).
    pub fn is_session_recently_active(
        &self,
        session_id: &str,
        window_secs: i64,
    ) -> CoreResult<bool> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Ok(false);
        }
        let window_secs = window_secs.max(1);
        let now_s = jiff::Timestamp::now().as_second();
        let cutoff_s = now_s.saturating_sub(window_secs);
        let latest: Option<String> = self
            .conn
            .query_row(
                "SELECT created_at FROM prompt_log
                 WHERE session_id = ?1
                 ORDER BY id DESC
                 LIMIT 1",
                params![sid],
                |r| r.get(0),
            )
            .optional()?;
        let Some(created_at) = latest else {
            return Ok(false);
        };
        let Ok(ts) = created_at.trim().parse::<jiff::Timestamp>() else {
            return Ok(false);
        };
        let ts_s = ts.as_second();
        Ok(ts_s >= cutoff_s && ts_s <= now_s.saturating_add(60))
    }

    /// Returns up to `limit` most-recent hook-authenticated user prompts for `session_id`
    /// (newest first), with fenced code blocks stripped so quoted code/file excerpts cannot
    /// masquerade as direct human commands.
    pub fn fetch_recent_authenticated_prompts_for_session(
        &self,
        session_id: &str,
        limit: usize,
    ) -> CoreResult<Vec<String>> {
        let sid = session_id.trim();
        if sid.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let capped = i64::try_from(limit.min(8)).unwrap_or(8);
        let raw = self.fetch_recent_authenticated_prompts(Some(sid), capped)?;
        Ok(raw
            .into_iter()
            .map(|p| normalize_smart_apostrophes(&strip_fenced_code_blocks(&p)))
            .filter(|p| !p.trim().is_empty())
            .collect())
    }

    /// Returns `true` when the latest authenticated user prompt in `session_id` contains an
    /// explicit retraction/hold-back cue (e.g., "actually wait", "never mind", "keep it").
    pub fn latest_prompt_has_retraction_for_session(&self, session_id: &str) -> CoreResult<bool> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Ok(false);
        }
        let recent = self.fetch_recent_authenticated_prompts(Some(sid), 1)?;
        Ok(newer_prompts_have_retraction_with_scope(&recent, true))
    }

    pub fn verify_authenticated_prompt_quote(&self, quote: &str) -> CoreResult<bool> {
        self.verify_authenticated_prompt_quote_for_session(quote, None)
    }

    pub fn verify_authenticated_prompt_quote_for_session(
        &self,
        quote: &str,
        session_id: Option<&str>,
    ) -> CoreResult<bool> {
        let needle = normalize_whitespace(&redact_secrets(quote));
        let char_count = needle.chars().count();
        if char_count < 2 {
            return Ok(false);
        }
        let scoped_sid = session_id.map(str::trim).filter(|s| !s.is_empty());
        let allow_substring = char_count >= 8;
        if !allow_substring {
            if is_ambiguous_or_negative_short_quote(&needle) {
                return Ok(false);
            }
            let mut stmt = if scoped_sid.is_some() {
                self.conn.prepare(
                    "SELECT prompt_text FROM prompt_log
                     WHERE session_id = ?1
                     ORDER BY id DESC
                     LIMIT 2",
                )?
            } else {
                self.conn.prepare(
                    "SELECT prompt_text FROM prompt_log
                     WHERE session_id IS NOT NULL AND trim(session_id) != ''
                     ORDER BY id DESC
                     LIMIT 2",
                )?
            };
            let mut rows = if let Some(sid) = scoped_sid {
                stmt.query(params![sid])?
            } else {
                stmt.query([])?
            };
            while let Some(row) = rows.next()? {
                let text: String = row.get(0)?;
                if normalize_whitespace(&text) == needle
                    || text
                        .split('\n')
                        .any(|line| normalize_whitespace(line) == needle)
                {
                    return Ok(true);
                }
            }
            return Ok(false);
        }

        let mut stmt = if scoped_sid.is_some() {
            self.conn.prepare(
                "SELECT prompt_text FROM prompt_log
                 WHERE session_id = ?1
                 ORDER BY id DESC",
            )?
        } else {
            self.conn.prepare(
                "SELECT prompt_text FROM prompt_log
                 WHERE session_id IS NOT NULL AND trim(session_id) != ''
                 ORDER BY id DESC",
            )?
        };
        let mut rows = if let Some(sid) = scoped_sid {
            stmt.query(params![sid])?
        } else {
            stmt.query([])?
        };
        while let Some(row) = rows.next()? {
            let text: String = row.get(0)?;
            if normalize_whitespace(&text).contains(&needle) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Verifies that `quote` comes from one of the 2 most recent authenticated user prompts in
    /// `session_id` AND that `quote` ITSELF unambiguously authorizes relaxing/changing/superseding
    /// the specific target entry or task (carrying both an explicit authorization/change-directive
    /// verb and target binding) rather than replaying an unrelated, ambient, or negated substring.
    /// Fails closed whenever `session_id` is missing or blank.
    pub fn verify_authenticated_relaxation_authorization_for_session(
        &self,
        quote: &str,
        session_id: Option<&str>,
        target_id: &str,
        target_title: &str,
        target_body: &str,
        target_anchors: &[Anchor],
    ) -> CoreResult<bool> {
        self.verify_authenticated_operation_authorization_for_session(
            quote,
            session_id,
            target_id,
            target_title,
            target_body,
            target_anchors,
            GuardrailMutationOp::SupersedeOrRelax,
        )
    }

    /// Verifies that `quote` comes from one of the 2 most recent authenticated user prompts in
    /// `session_id` AND that `quote` ITSELF unambiguously authorizes the specific operation `op`
    /// on the target entry or task (carrying both an op-matching position-0 directive verb and
    /// target binding, or a short reply bound to an option of the sole active `human_decided` open
    /// decision that explicitly authorizes `op`). Fails closed whenever `session_id` is missing or
    /// blank.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_authenticated_operation_authorization_for_session(
        &self,
        quote: &str,
        session_id: Option<&str>,
        target_id: &str,
        target_title: &str,
        target_body: &str,
        target_anchors: &[Anchor],
        op: GuardrailMutationOp,
    ) -> CoreResult<bool> {
        let Some(scoped_sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(false);
        };

        let normalized_quote = normalize_smart_apostrophes(&redact_secrets(quote));
        let needle = normalize_whitespace(&normalized_quote);
        if needle.contains("```") || needle.contains("~~~") {
            return Ok(false);
        }
        let char_count = needle.chars().count();
        if char_count < 1 {
            return Ok(false);
        }

        let recent_prompts = self.fetch_recent_authenticated_prompts(Some(scoped_sid), 2)?;
        if recent_prompts.is_empty() {
            return Ok(false);
        }

        let short_reply = classify_short_decision_reply(&needle);

        // Short exact replies (< 8 chars, e.g., "yes", "1A", "1B", "A", "B", "2 yes", plus compact
        // "option B" replies) require full-prompt or full-line match in the active session's last
        // 2 fence-stripped prompts AND a sole active `human_decided` open decision directly bound
        // to this target whose selected option (or yes/no question) explicitly authorizes `op`.
        if char_count < 8 || matches!(short_reply, ShortDecisionReply::IndexedOption { .. }) {
            if needle.contains('?')
                || is_ambiguous_or_negative_short_quote(&needle)
                || contains_negation_marker(&needle)
                || contains_conditional_or_hedge_subordinator(&needle)
                || contains_relaxation_scope_or_deferred_qualifier(&needle)
                || contains_relaxation_retraction_or_joking_cue(&needle)
                || contains_explicit_retraction_cue(&needle)
                || contains_past_tense_narrative_indicator(&needle)
            {
                return Ok(false);
            }
            let exact_match = recent_prompts.iter().enumerate().any(|(prompt_idx, text)| {
                let norm = normalize_smart_apostrophes(&strip_fenced_code_blocks(text));
                let full = normalize_whitespace(&norm);
                let matches_full_or_line = full.eq_ignore_ascii_case(&needle)
                    || norm
                        .split('\n')
                        .any(|line| normalize_whitespace(line).eq_ignore_ascii_case(&needle));
                if !matches_full_or_line
                    || newer_prompts_have_retraction_with_scope(&recent_prompts[..prompt_idx], true)
                    || newer_prompts_have_decision_reply(&recent_prompts[..prompt_idx])
                {
                    return false;
                }
                let spans = enclosing_sentences_with_tails_for_quote(&norm, &needle);
                spans.last().is_some_and(|(enc, tail)| {
                    let trimmed = enc.trim();
                    let (_, internal_tail) = split_first_sentence_and_tail(trimmed);
                    !trimmed.ends_with('?')
                        && !contains_negation_marker(trimmed)
                        && !contains_conditional_or_hedge_subordinator(trimmed)
                        && !contains_relaxation_scope_or_deferred_qualifier(trimmed)
                        && !contains_relaxation_retraction_or_joking_cue(trimmed)
                        && !contains_explicit_retraction_cue(trimmed)
                        && !prompt_tail_has_retraction_or_condition(tail)
                        && !contains_relaxation_scope_or_deferred_qualifier(tail)
                        && !prompt_tail_has_retraction_or_condition(internal_tail)
                        && !contains_relaxation_scope_or_deferred_qualifier(internal_tail)
                        && !is_reported_speech_frame(trimmed, &needle)
                        && !contains_past_tense_narrative_indicator(trimmed)
                })
            });
            if !exact_match {
                return Ok(false);
            }
            return self.open_decision_short_reply_authorizes_op(
                target_id,
                target_title,
                target_body,
                target_anchors,
                short_reply,
                op,
            );
        }

        // Substantive quotes (>= 8 chars) must contain at least 2 whitespace-separated words and
        // carry BOTH explicit imperative op-matching intent AND target binding inside the quote
        // itself, AND the enclosing sentence (after stripping fenced code blocks, blockquotes with
        // CommonMark lazy continuations, indented code blocks, and optional list/confirmation
        // lead-in) MUST start at position 0 with a closed unconditional imperative directive
        // starter matching `op` without scoped/temporary/deferred qualifiers or subsequent
        // retraction in the same or later prompt.
        if needle.split_whitespace().count() < 2 {
            return Ok(false);
        }
        if needle.contains('?')
            || contains_negation_marker(&needle)
            || contains_conditional_or_hedge_subordinator(&needle)
            || contains_relaxation_scope_or_deferred_qualifier(&needle)
            || contains_relaxation_retraction_or_joking_cue(&needle)
            || contains_explicit_retraction_cue(&needle)
            || contains_past_tense_narrative_indicator(&needle)
        {
            return Ok(false);
        }

        let target_id_low = target_id.trim().to_ascii_lowercase();
        if !contains_affirmative_operation_intent(&needle, &target_id_low, op) {
            return Ok(false);
        }

        let target_title_norm = normalize_whitespace(target_title).to_ascii_lowercase();
        let distinctive_tokens =
            extract_distinctive_target_tokens(target_title, target_body, target_anchors);
        if !quote_binds_target(
            &needle,
            &target_id_low,
            &target_title_norm,
            &distinctive_tokens,
        ) {
            return Ok(false);
        }

        let direct_object_tokens =
            extract_operation_direct_object_tokens(target_title, target_body, target_anchors, op);

        for (prompt_idx, raw_prompt) in recent_prompts.iter().enumerate() {
            let prompt = normalize_smart_apostrophes(&strip_fenced_code_blocks(raw_prompt));
            let spans = enclosing_sentences_with_tails_for_quote(&prompt, &needle);
            let Some((last_enclosing, tail_after)) = spans.last() else {
                continue;
            };
            let trimmed_enclosing = last_enclosing.trim();
            let (first_sentence, internal_tail) = split_first_sentence_and_tail(trimmed_enclosing);
            if trimmed_enclosing.ends_with('?')
                || contains_negation_marker(trimmed_enclosing)
                || contains_conditional_or_hedge_subordinator(trimmed_enclosing)
                || contains_relaxation_scope_or_deferred_qualifier(trimmed_enclosing)
                || contains_relaxation_retraction_or_joking_cue(trimmed_enclosing)
                || contains_explicit_retraction_cue(trimmed_enclosing)
                || prompt_tail_has_retraction_or_condition(tail_after)
                || contains_relaxation_scope_or_deferred_qualifier(tail_after)
                || prompt_tail_has_retraction_or_condition(internal_tail)
                || contains_relaxation_scope_or_deferred_qualifier(internal_tail)
                || newer_prompts_have_retraction_with_scope(&recent_prompts[..prompt_idx], true)
                || is_reported_speech_frame(trimmed_enclosing, &needle)
                || contains_past_tense_narrative_indicator(trimmed_enclosing)
            {
                return Ok(false);
            }
            let Some((after_verb, require_guardrail_scope)) =
                strip_leading_operation_directive_starter(first_sentence, &target_id_low, op)
            else {
                return Ok(false);
            };
            if !operation_direct_object_binds_target(
                &after_verb,
                &target_id_low,
                &direct_object_tokens,
                op,
                require_guardrail_scope,
            ) {
                return Ok(false);
            }
            return Ok(true);
        }

        Ok(false)
    }

    /// Verifies that `quote` comes from one of the 2 most recent authenticated user prompts in
    /// `session_id` (outside fenced code blocks, blockquotes, and indented code blocks), the
    /// enclosing sentence starts at position 0 with a closed first-person/imperative rejection
    /// starter whose direct object conforms to the closed direct-object target grammar (exact
    /// target/candidate ID, distinctive target token, or a closed 6-word positive-action gerund
    /// immediately followed by the target), `quote` itself carries a rejection directive and binds
    /// to the target candidate/title/id, and the sentence is unconditional, non-retracted,
    /// non-interrogative, non-reported-speech, non-negated, and non-past-tense narrative. Fails
    /// closed whenever `session_id` is missing/blank.
    pub fn verify_authenticated_rejection_authorization_for_session(
        &self,
        quote: &str,
        session_id: Option<&str>,
        target_id: &str,
        target_title: &str,
        target_candidate: Option<&str>,
    ) -> CoreResult<bool> {
        let Some(scoped_sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(false);
        };

        let normalized_quote = normalize_smart_apostrophes(&redact_secrets(quote));
        let needle = normalize_whitespace(&normalized_quote);
        if needle.contains("```") || needle.contains("~~~") {
            return Ok(false);
        }
        if needle.split_whitespace().count() < 2 {
            return Ok(false);
        }
        if needle.contains('?')
            || contains_conditional_or_hedge_subordinator(&needle)
            || contains_explicit_retraction_cue(&needle)
            || contains_past_tense_narrative_indicator(&needle)
            || contains_negated_rejection_marker(&needle)
        {
            return Ok(false);
        }
        if !contains_rejection_directive_intent(&needle) {
            return Ok(false);
        }

        let needle_low = needle.to_ascii_lowercase();
        let target_id_low = target_id.trim().to_ascii_lowercase();
        let candidate_low = target_candidate
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let cleaned_title = strip_rejected_title_prefix(target_title);
        let target_title_norm = normalize_whitespace(cleaned_title).to_ascii_lowercase();
        let mut distinctive_tokens = extract_distinctive_target_tokens(cleaned_title, "", &[]);
        if let Some(ref cand) = candidate_low {
            distinctive_tokens.extend(extract_distinctive_target_tokens(cand, "", &[]));
        }
        let direct_object_target_tokens =
            extract_rejection_direct_object_tokens(cleaned_title, candidate_low.as_deref());

        if let Some(needle_after_verb) = strip_leading_rejection_directive_starter(&needle)
            && (rejection_object_is_inverted_or_empty(&needle_after_verb)
                || !rejection_direct_object_binds_target(
                    &needle_after_verb,
                    &target_id_low,
                    candidate_low.as_deref(),
                    &direct_object_target_tokens,
                ))
        {
            return Ok(false);
        }

        let binds_candidate_id = candidate_low
            .as_deref()
            .is_some_and(|c| contains_id_bounded(&needle_low, c));
        let binds_target = binds_candidate_id
            || quote_binds_target(
                &needle,
                &target_id_low,
                &target_title_norm,
                &distinctive_tokens,
            );
        if !binds_target {
            return Ok(false);
        }

        let recent_prompts = self.fetch_recent_authenticated_prompts(Some(scoped_sid), 2)?;
        if recent_prompts.is_empty() {
            return Ok(false);
        }
        for (prompt_idx, raw_prompt) in recent_prompts.iter().enumerate() {
            let prompt = normalize_smart_apostrophes(&strip_fenced_code_blocks(raw_prompt));
            let spans = enclosing_sentences_with_tails_for_quote(&prompt, &needle);
            let Some((last_enclosing, tail_after)) = spans.last() else {
                continue;
            };
            let trimmed_enclosing = last_enclosing.trim();
            let (first_sentence, internal_tail) = split_first_sentence_and_tail(trimmed_enclosing);
            if trimmed_enclosing.ends_with('?')
                || contains_conditional_or_hedge_subordinator(trimmed_enclosing)
                || contains_explicit_retraction_cue(trimmed_enclosing)
                || prompt_tail_has_retraction_or_condition(tail_after)
                || prompt_tail_has_retraction_or_condition(internal_tail)
                || newer_prompts_have_retraction(&recent_prompts[..prompt_idx])
                || is_reported_speech_frame(trimmed_enclosing, &needle)
                || contains_past_tense_narrative_indicator(trimmed_enclosing)
                || contains_negated_rejection_marker(trimmed_enclosing)
            {
                return Ok(false);
            }
            let Some(after_verb) = strip_leading_rejection_directive_starter(first_sentence) else {
                return Ok(false);
            };
            if rejection_object_is_inverted_or_empty(&after_verb)
                || !rejection_direct_object_binds_target(
                    &after_verb,
                    &target_id_low,
                    candidate_low.as_deref(),
                    &direct_object_target_tokens,
                )
            {
                return Ok(false);
            }
            return Ok(true);
        }

        Ok(false)
    }

    /// Verifies that one of the 2 most recent authenticated prompts in `session_id` explicitly
    /// authorizes withdrawing the specific target entry without requiring a caller-provided quote
    /// slice (used by operations like `kb withdraw` that take only a target ID). Delegates to
    /// `verify_authenticated_session_operation_for_target(..., GuardrailMutationOp::Withdraw)`.
    /// Fails closed whenever `session_id` is missing or blank.
    pub fn verify_authenticated_session_relaxation_for_target(
        &self,
        session_id: Option<&str>,
        target_id: &str,
        target_title: &str,
        target_body: &str,
        target_anchors: &[Anchor],
    ) -> CoreResult<bool> {
        self.verify_authenticated_session_operation_for_target(
            session_id,
            target_id,
            target_title,
            target_body,
            target_anchors,
            GuardrailMutationOp::Withdraw,
        )
    }

    /// Verifies that one of the 2 most recent authenticated prompts in `session_id` explicitly
    /// authorizes `op` on the specific target entry without requiring a caller-provided quote
    /// slice. Fails closed whenever `session_id` is missing or blank.
    pub fn verify_authenticated_session_operation_for_target(
        &self,
        session_id: Option<&str>,
        target_id: &str,
        target_title: &str,
        target_body: &str,
        target_anchors: &[Anchor],
        op: GuardrailMutationOp,
    ) -> CoreResult<bool> {
        let Some(scoped_sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(false);
        };
        let recent_prompts = self.fetch_recent_authenticated_prompts(Some(scoped_sid), 2)?;
        if recent_prompts.is_empty() {
            return Ok(false);
        }
        for raw_prompt in &recent_prompts {
            let stripped = strip_fenced_code_blocks(raw_prompt);
            if self.verify_authenticated_operation_authorization_for_session(
                &stripped,
                Some(scoped_sid),
                target_id,
                target_title,
                target_body,
                target_anchors,
                op,
            )? {
                return Ok(true);
            }
            for segment in split_prompt_candidate_sentences(&stripped) {
                if self.verify_authenticated_operation_authorization_for_session(
                    &segment,
                    Some(scoped_sid),
                    target_id,
                    target_title,
                    target_body,
                    target_anchors,
                    op,
                )? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Verifies that `quote` comes from one of the 2 most recent authenticated user prompts in
    /// `session_id` (outside fenced code blocks), the enclosing sentence starts at position 0 with
    /// a closed first-person/imperative preference starter, is neither negated, reported speech,
    /// nor past-tense narrative, structurally binds `pre_answer` strictly to the chosen (non-
    /// rejected) span of `quote` and the enclosing sentence, and binds topically to
    /// `target_title` / `target_anchors`. Fails closed whenever `session_id` is missing or blank.
    pub fn verify_authenticated_preanswer_quote_for_session(
        &self,
        quote: &str,
        pre_answer: &str,
        session_id: Option<&str>,
        target_title: &str,
        target_anchors: &[Anchor],
    ) -> CoreResult<bool> {
        let Some(scoped_sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(false);
        };
        let normalized_quote = normalize_smart_apostrophes(&redact_secrets(quote));
        let needle = normalize_whitespace(&normalized_quote);
        if needle.contains("```") || needle.contains("~~~") {
            return Ok(false);
        }
        if needle.chars().count() < 8 || needle.split_whitespace().count() < 2 {
            return Ok(false);
        }
        if needle.contains('?')
            || contains_negation_marker(&needle)
            || contains_conditional_or_hedge_subordinator(&needle)
            || contains_explicit_retraction_cue(&needle)
            || contains_past_tense_narrative_indicator_strict(&needle)
        {
            return Ok(false);
        }

        let (chosen_needle, rejected_needle) = split_chosen_and_rejected_spans(&needle);
        let chosen_needle = chosen_needle.trim();
        let quote_content_words: BTreeSet<String> = extract_alnum_words(chosen_needle)
            .into_iter()
            .filter(|w| w.len() >= 3 && !is_generic_target_stopword(w))
            .collect();
        if quote_content_words.is_empty() {
            return Ok(false);
        }

        let norm_pa =
            normalize_whitespace(&normalize_smart_apostrophes(&redact_secrets(pre_answer)));
        if norm_pa.is_empty()
            || norm_pa.contains('?')
            || contains_negation_marker(&norm_pa)
            || contains_conditional_or_hedge_subordinator(&norm_pa)
        {
            return Ok(false);
        }
        let pa_has_content = extract_alnum_words(&norm_pa)
            .iter()
            .any(|w| w.len() >= 3 && !is_generic_target_stopword(w));
        if !pa_has_content || !answer_is_structurally_bound_to_quote(&norm_pa, chosen_needle) {
            return Ok(false);
        }
        if let Some(rej_n) = rejected_needle
            && answer_is_structurally_bound_to_quote(&norm_pa, rej_n)
        {
            return Ok(false);
        }

        let topic_tokens = extract_topic_binding_tokens(target_title, target_anchors);
        if topic_tokens.is_empty() {
            return Ok(false);
        }

        let recent_prompts = self.fetch_recent_authenticated_prompts(Some(scoped_sid), 2)?;
        if recent_prompts.is_empty() {
            return Ok(false);
        }
        for (prompt_idx, raw_prompt) in recent_prompts.iter().enumerate() {
            let prompt = normalize_smart_apostrophes(&strip_fenced_code_blocks(raw_prompt));
            let spans = enclosing_sentences_with_tails_for_quote(&prompt, &needle);
            let Some((last_enclosing, tail_after)) = spans.last() else {
                continue;
            };
            let trimmed_enclosing = last_enclosing.trim();
            if trimmed_enclosing.ends_with('?')
                || contains_negation_marker(trimmed_enclosing)
                || contains_conditional_or_hedge_subordinator(trimmed_enclosing)
                || contains_explicit_retraction_cue(trimmed_enclosing)
                || prompt_tail_has_retraction_or_condition(tail_after)
                || newer_prompts_have_retraction(&recent_prompts[..prompt_idx])
                || is_reported_speech_frame(trimmed_enclosing, &needle)
                || contains_past_tense_narrative_indicator_strict(trimmed_enclosing)
                || !starts_with_preanswer_preference_starter(trimmed_enclosing)
            {
                return Ok(false);
            }
            let (chosen_sentence, rejected_sentence) =
                split_chosen_and_rejected_spans(trimmed_enclosing);
            if !answer_is_structurally_bound_to_quote(&norm_pa, chosen_sentence.trim())
                || !answer_occupies_leading_choice_slot(&norm_pa, chosen_sentence.trim())
            {
                return Ok(false);
            }
            if let Some(rej_s) = rejected_sentence
                && answer_is_structurally_bound_to_quote(&norm_pa, rej_s)
            {
                return Ok(false);
            }
            if !(text_binds_topic_tokens(&needle, &topic_tokens)
                || text_binds_topic_tokens(trimmed_enclosing, &topic_tokens))
            {
                return Ok(false);
            }
            return Ok(true);
        }

        Ok(false)
    }

    /// Verifies that `quote` comes from one of the 2 most recent authenticated user prompts in
    /// `session_id` (outside fenced code blocks) AND unambiguously answers the active open
    /// decision `decision_id` with `proposed_answer`. Fails closed whenever `session_id` is
    /// missing/blank, the target entry is not an active open decision, `proposed_answer` is not
    /// structurally bound to the chosen (non-rejected) span of the quote/sentence or selected
    /// option, or the enclosing sentence lacks a closed first-person/imperative/option starter (or
    /// exact labeled-option match), or is negated, interrogative, reported speech, past-tense
    /// narrative, an unbound ambient fragment, or an ambiguous short reply.
    pub fn verify_authenticated_decision_answer_for_session(
        &self,
        quote: &str,
        proposed_answer: &str,
        session_id: Option<&str>,
        decision_id: &str,
    ) -> CoreResult<bool> {
        let Some(scoped_sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(false);
        };
        let Some(dec) = self.get_entry(decision_id)? else {
            return Ok(false);
        };
        if dec.status != EntryStatus::Active
            || !dec.open_decision
            || dec.kind != EntryKind::Decision
        {
            return Ok(false);
        }

        let normalized_quote = normalize_smart_apostrophes(&redact_secrets(quote));
        let needle = normalize_whitespace(&normalized_quote);
        if needle.contains("```") || needle.contains("~~~") {
            return Ok(false);
        }
        let char_count = needle.chars().count();
        if char_count == 0 {
            return Ok(false);
        }

        let recent_prompts = self.fetch_recent_authenticated_prompts(Some(scoped_sid), 2)?;
        if recent_prompts.is_empty() {
            return Ok(false);
        }

        let open_decision_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM entries WHERE status = 'active' AND open_decision = 1",
            [],
            |r| r.get(0),
        )?;
        let norm_answer = normalize_whitespace(&normalize_smart_apostrophes(&redact_secrets(
            proposed_answer,
        )));
        if norm_answer.is_empty() {
            return Ok(false);
        }
        let short_reply = classify_short_decision_reply(&needle);
        let parsed_opts = parse_decision_options(&dec.title, &dec.body);

        // Short exact choice replies (< 8 chars, e.g., "A", "1A", "2 yes", "yes", plus compact
        // "option A" / "option B" replies) must match a full prompt or full line in the active
        // session's last 2 fence-stripped prompts without negation/reported-speech/contrastive
        // rejection AND require exact normalized equality between `proposed_answer` and the short
        // reply, canonical option label, or verbatim option text (zero invented or appended words).
        if char_count < 8 || matches!(short_reply, ShortDecisionReply::IndexedOption { .. }) {
            if needle.contains('?')
                || is_ambiguous_or_negative_short_quote(&needle)
                || contains_negation_marker(&needle)
                || contains_conditional_or_hedge_subordinator(&needle)
                || contains_explicit_retraction_cue(&needle)
                || contains_past_tense_narrative_indicator(&needle)
            {
                return Ok(false);
            }
            let exact_match = recent_prompts.iter().enumerate().any(|(prompt_idx, text)| {
                let norm = normalize_smart_apostrophes(&strip_fenced_code_blocks(text));
                let full = normalize_whitespace(&norm);
                let matches_full_or_line = full.eq_ignore_ascii_case(&needle)
                    || norm
                        .split('\n')
                        .any(|line| normalize_whitespace(line).eq_ignore_ascii_case(&needle));
                if !matches_full_or_line
                    || newer_prompts_have_retraction_with_scope(&recent_prompts[..prompt_idx], true)
                    || newer_prompts_have_decision_reply(&recent_prompts[..prompt_idx])
                {
                    return false;
                }
                let spans = enclosing_sentences_with_tails_for_quote(&norm, &needle);
                spans.last().is_some_and(|(enc, tail)| {
                    let trimmed = enc.trim();
                    let (_, rejected_span) =
                        split_chosen_and_rejected_spans_with_options(trimmed, Some(&parsed_opts));
                    let in_rejected = rejected_span
                        .is_some_and(|rej| answer_is_structurally_bound_to_quote(&needle, rej));
                    !trimmed.ends_with('?')
                        && !contains_negation_marker(trimmed)
                        && !contains_conditional_or_hedge_subordinator(trimmed)
                        && !contains_explicit_retraction_cue(trimmed)
                        && !prompt_tail_has_retraction_or_condition(tail)
                        && !is_reported_speech_frame(trimmed, &needle)
                        && !contains_past_tense_narrative_indicator(trimmed)
                        && !in_rejected
                })
            });
            if !exact_match {
                return Ok(false);
            }

            return Ok(match short_reply {
                ShortDecisionReply::BareAffirmative => {
                    if open_decision_count != 1 {
                        false
                    } else if parsed_opts.has_competing_options {
                        parsed_opts.has_recommendation()
                            && (is_bare_affirmative_text(&norm_answer)
                                || quotes_match_ignoring_trailing_punct(&needle, &norm_answer)
                                || answer_matches_exact_recommended_option(
                                    &norm_answer,
                                    &needle,
                                    &parsed_opts,
                                ))
                    } else {
                        is_bare_affirmative_text(&norm_answer)
                            || quotes_match_ignoring_trailing_punct(&needle, &norm_answer)
                            || (parsed_opts.has_recommendation()
                                && answer_matches_exact_recommended_option(
                                    &norm_answer,
                                    &needle,
                                    &parsed_opts,
                                ))
                    }
                }
                ShortDecisionReply::IndexedOption {
                    item_num,
                    option_letter,
                    is_affirmative,
                } => {
                    if let Some(letter) = option_letter {
                        if let Some(matched_opt) =
                            parsed_opts.options.iter().find(|o| o.label == letter)
                        {
                            answer_matches_exact_labeled_option(&norm_answer, &needle, matched_opt)
                        } else {
                            open_decision_count == 1
                                && parsed_opts.options.is_empty()
                                && (quotes_match_ignoring_trailing_punct(&needle, &norm_answer)
                                    || answer_is_pure_option_label(&norm_answer, letter))
                        }
                    } else {
                        is_affirmative
                            && item_num.is_some()
                            && if parsed_opts.has_competing_options {
                                parsed_opts.has_recommendation()
                                    && (is_bare_affirmative_text(&norm_answer)
                                        || quotes_match_ignoring_trailing_punct(
                                            &needle,
                                            &norm_answer,
                                        )
                                        || answer_matches_exact_recommended_option(
                                            &norm_answer,
                                            &needle,
                                            &parsed_opts,
                                        ))
                            } else {
                                is_bare_affirmative_text(&norm_answer)
                                    || quotes_match_ignoring_trailing_punct(&needle, &norm_answer)
                                    || (parsed_opts.has_recommendation()
                                        && answer_matches_exact_recommended_option(
                                            &norm_answer,
                                            &needle,
                                            &parsed_opts,
                                        ))
                            }
                    }
                }
                ShortDecisionReply::Other => false,
            });
        }

        if needle.split_whitespace().count() < 2 {
            return Ok(false);
        }
        if needle.contains('?')
            || contains_negation_marker(&needle)
            || contains_conditional_or_hedge_subordinator(&needle)
            || contains_explicit_retraction_cue(&needle)
            || contains_past_tense_narrative_indicator(&needle)
            || contains_conditional_or_hedge_subordinator(&norm_answer)
            || contains_explicit_retraction_cue(&norm_answer)
        {
            return Ok(false);
        }
        // ALWAYS bind `proposed_answer` structurally inside the CHOSEN span (strictly BEFORE any
        // contrastive rejection marker such as "instead of", "rather than", "over", "vs"), and
        // reject whenever `proposed_answer` matches a rejected contrastive tail!
        let (chosen_needle, rejected_needle) =
            split_chosen_and_rejected_spans_with_options(&needle, Some(&parsed_opts));
        let chosen_needle = chosen_needle.trim();
        if chosen_needle.is_empty()
            || !answer_is_structurally_bound_to_quote(&norm_answer, chosen_needle)
        {
            return Ok(false);
        }
        if let Some(rej_n) = rejected_needle
            && answer_is_structurally_bound_to_quote(&norm_answer, rej_n)
        {
            return Ok(false);
        }

        let dec_id_low = dec.id.trim().to_ascii_lowercase();
        let dec_title_norm = normalize_whitespace(&dec.title).to_ascii_lowercase();
        let distinctive_tokens =
            extract_distinctive_target_tokens(&dec.title, &dec.body, &dec.anchors);
        let binds_target =
            quote_binds_target(&needle, &dec_id_low, &dec_title_norm, &distinctive_tokens);
        let binds_option = quote_binds_parsed_decision_option(chosen_needle, &parsed_opts);
        let binds_body_token = quote_binds_decision_body_token(chosen_needle, &dec.body);
        let matches_answer = quotes_match_ignoring_trailing_punct(&needle, &norm_answer);
        let has_answer_intent = contains_decision_answer_intent(chosen_needle, &dec_id_low);
        let has_content_word = extract_alnum_words(chosen_needle)
            .iter()
            .any(|w| w.len() >= 3 && !is_generic_target_stopword(w));
        if !has_content_word {
            return Ok(false);
        }

        for (prompt_idx, raw_prompt) in recent_prompts.iter().enumerate() {
            let prompt = normalize_smart_apostrophes(&strip_fenced_code_blocks(raw_prompt));
            let spans = enclosing_sentences_with_tails_for_quote(&prompt, &needle);
            let Some((last_enclosing, tail_after)) = spans.last() else {
                continue;
            };
            let trimmed_enclosing = last_enclosing.trim();
            if trimmed_enclosing.ends_with('?')
                || contains_negation_marker(trimmed_enclosing)
                || contains_conditional_or_hedge_subordinator(trimmed_enclosing)
                || contains_explicit_retraction_cue(trimmed_enclosing)
                || prompt_tail_has_retraction_or_condition(tail_after)
                || newer_prompts_have_retraction(&recent_prompts[..prompt_idx])
                || is_reported_speech_frame(trimmed_enclosing, &needle)
                || contains_past_tense_narrative_indicator(trimmed_enclosing)
            {
                return Ok(false);
            }
            let (chosen_sentence, rejected_sentence) =
                split_chosen_and_rejected_spans_with_options(trimmed_enclosing, Some(&parsed_opts));
            if !answer_is_structurally_bound_to_quote(&norm_answer, chosen_sentence.trim()) {
                return Ok(false);
            }
            if let Some(rej_s) = rejected_sentence
                && answer_is_structurally_bound_to_quote(&norm_answer, rej_s)
            {
                return Ok(false);
            }

            let anchored_starter =
                starts_with_decision_answer_starter(trimmed_enclosing, &dec_id_low);
            let exact_labeled_option_sentence =
                quotes_match_ignoring_trailing_punct(trimmed_enclosing, &norm_answer)
                    && quotes_match_ignoring_trailing_punct(&needle, trimmed_enclosing)
                    && parsed_opts
                        .options
                        .iter()
                        .any(|opt| answer_matches_verbatim_option_text(&norm_answer, opt));
            if !(anchored_starter || exact_labeled_option_sentence) {
                return Ok(false);
            }
            // Closed single-slot leading choice binding: unless the entire sentence is an exact
            // verbatim labeled option, `proposed_answer` MUST occupy position 0 immediately after
            // the choice starter so NO contrastive preposition/participle tail can ever bind.
            if !exact_labeled_option_sentence
                && !answer_occupies_leading_choice_slot(&norm_answer, chosen_sentence.trim())
            {
                return Ok(false);
            }

            if ((binds_target || binds_option) && (has_answer_intent || anchored_starter))
                || exact_labeled_option_sentence
                || (quotes_match_ignoring_trailing_punct(&needle, trimmed_enclosing)
                    && matches_answer
                    && (binds_option
                        || ((has_answer_intent || anchored_starter)
                            && (binds_target || binds_body_token))))
            {
                return Ok(true);
            }
            return Ok(false);
        }

        Ok(false)
    }

    fn fetch_recent_authenticated_prompts(
        &self,
        scoped_sid: Option<&str>,
        limit: i64,
    ) -> CoreResult<Vec<String>> {
        let mut prompts = Vec::new();
        if let Some(sid) = scoped_sid {
            let mut stmt = self.conn.prepare(
                "SELECT prompt_text FROM prompt_log
                 WHERE session_id = ?1
                 ORDER BY id DESC
                 LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![sid, limit])?;
            while let Some(row) = rows.next()? {
                prompts.push(row.get(0)?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT prompt_text FROM prompt_log
                 WHERE session_id IS NOT NULL AND trim(session_id) != ''
                 ORDER BY id DESC
                 LIMIT ?1",
            )?;
            let mut rows = stmt.query(params![limit])?;
            while let Some(row) = rows.next()? {
                prompts.push(row.get(0)?);
            }
        }
        Ok(prompts)
    }

    fn open_decision_short_reply_authorizes_op(
        &self,
        target_id: &str,
        target_title: &str,
        target_body: &str,
        target_anchors: &[Anchor],
        short_reply: ShortDecisionReply,
        op: GuardrailMutationOp,
    ) -> CoreResult<bool> {
        let tid = target_id.trim();
        let tid_low = tid.to_ascii_lowercase();
        let target_paths = normalized_anchor_path_set(target_anchors);
        let distinctive_tokens =
            extract_distinctive_target_tokens(target_title, target_body, target_anchors);
        let mut stmt = self.conn.prepare(
            "SELECT id, scope_kind, scope_id, kind, status, authority,
                    title, body, source_quote, rule_effect, always_include,
                    tags_json, anchors_json, links_json, supersedes_id,
                    open_decision, created_at, updated_at, freeze_paths, release_when
             FROM entries
             WHERE status = 'active' AND open_decision = 1",
        )?;
        let open_decisions: Vec<Entry> = stmt
            .query_map([], row_to_entry)?
            .collect::<Result<Vec<_>, _>>()?;
        // Short replies ("yes", "1A", "1B", "A", "B", "option B") may ONLY authorize a guardrail
        // mutation when there is exactly ONE active open decision AND it carries `HumanDecided`
        // authority (never an agent-opened or `human_stated` pre-answered bait decision), AND the
        // chosen option (or yes/no decision text) explicitly authorizes `op` for THIS specific
        // target without retention language.
        if open_decisions.len() != 1 {
            return Ok(false);
        }
        let dec = &open_decisions[0];
        if dec.authority != Authority::HumanDecided {
            return Ok(false);
        }
        let dec_id_low = dec.id.trim().to_ascii_lowercase();
        let mut dec_explicit_ids: BTreeSet<String> =
            extract_explicit_entry_ids(&dec.title).into_iter().collect();
        dec_explicit_ids.extend(extract_explicit_entry_ids(&dec.body));
        for l in &dec.links {
            let tref = l.target_ref.trim().to_ascii_lowercase();
            if !tref.is_empty() {
                dec_explicit_ids.insert(tref);
            }
        }
        dec_explicit_ids.remove(&dec_id_low);

        let explicitly_binds_target = !tid.is_empty()
            && (dec.id.eq_ignore_ascii_case(tid)
                || contains_id_bounded(&dec.title.to_ascii_lowercase(), &tid_low)
                || contains_id_bounded(&dec.body.to_ascii_lowercase(), &tid_low)
                || dec
                    .links
                    .iter()
                    .any(|l| l.target_ref.eq_ignore_ascii_case(tid)));

        // Never allow a shared file anchor to bind a decision to a target when the decision
        // explicitly references another entry ID, or when any OTHER active non-decision entry
        // shares that anchor path (ambiguous multi-rule file anchor).
        let binds_via_unique_anchor = if !explicitly_binds_target && dec_explicit_ids.is_empty() {
            let shared_paths: BTreeSet<String> = normalized_anchor_path_set(&dec.anchors)
                .intersection(&target_paths)
                .cloned()
                .collect();
            if shared_paths.is_empty() {
                false
            } else {
                let mut peer_stmt = self.conn.prepare(
                    "SELECT anchors_json
                     FROM entries
                     WHERE status = 'active'
                       AND kind != 'decision'
                       AND id != ?1
                       AND id != ?2",
                )?;
                let mut ambiguous_shared_anchor = false;
                let mut rows = peer_stmt.query(params![tid, dec.id])?;
                while let Some(row) = rows.next()? {
                    let anchors_json: String = row.get(0)?;
                    if let Ok(peer_anchors) = serde_json::from_str::<Vec<Anchor>>(&anchors_json)
                        && normalized_anchor_path_set(&peer_anchors)
                            .intersection(&shared_paths)
                            .next()
                            .is_some()
                    {
                        ambiguous_shared_anchor = true;
                        break;
                    }
                }
                !ambiguous_shared_anchor
            }
        } else {
            false
        };

        let binds_target = explicitly_binds_target || binds_via_unique_anchor;
        if !binds_target {
            return Ok(false);
        }

        let parsed_opts = parse_decision_options(&dec.title, &dec.body);
        match short_reply {
            ShortDecisionReply::BareAffirmative
            | ShortDecisionReply::IndexedOption {
                option_letter: None,
                is_affirmative: true,
                ..
            } => {
                if parsed_opts.options.is_empty() {
                    if !dec.id.eq_ignore_ascii_case(tid)
                        && dec_explicit_ids
                            .iter()
                            .any(|id| tid_low.is_empty() || id != &tid_low)
                    {
                        return Ok(false);
                    }
                    let combined = format!("{} {}", dec.title, dec.body);
                    Ok(decision_choice_text_authorizes_op(&combined, op))
                } else {
                    let rec_opts: Vec<&ParsedDecisionOption> = parsed_opts
                        .options
                        .iter()
                        .filter(|o| o.is_recommended)
                        .collect();
                    if rec_opts.len() != 1 {
                        return Ok(false);
                    }
                    Ok(selected_option_authorizes_op_for_target(
                        rec_opts[0],
                        &parsed_opts.options,
                        &tid_low,
                        &distinctive_tokens,
                        op,
                    ))
                }
            }
            ShortDecisionReply::IndexedOption {
                option_letter: Some(letter),
                ..
            } => {
                let Some(selected) = parsed_opts.options.iter().find(|o| o.label == letter) else {
                    return Ok(false);
                };
                Ok(selected_option_authorizes_op_for_target(
                    selected,
                    &parsed_opts.options,
                    &tid_low,
                    &distinctive_tokens,
                    op,
                ))
            }
            ShortDecisionReply::IndexedOption {
                option_letter: None,
                is_affirmative: false,
                ..
            }
            | ShortDecisionReply::Other => Ok(false),
        }
    }
}

pub(super) const fn rule_effect_rank(effect: RuleEffect) -> u8 {
    effect.rank()
}
