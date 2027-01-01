use crate::db::OptionalRowExt as _;
use super::{
    Anchor, Authority, BTreeSet, CoreResult, Entry, EntryKind, EntryStatus, GuardrailMutationOp,
    KnowledgeStore, RuleEffect, next_timestamp_rfc3339, normalized_anchor_path_set, params,
    redact_secrets, row_to_entry,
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
            let Some(after_verb) =
                strip_leading_operation_directive_starter(first_sentence, &target_id_low, op)
            else {
                return Ok(false);
            };
            if !operation_direct_object_binds_target(
                &after_verb,
                &target_id_low,
                &direct_object_tokens,
                op,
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
                    open_decision, created_at, updated_at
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

pub(super) fn normalize_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_ambiguous_or_negative_short_quote(needle: &str) -> bool {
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

pub(super) const fn rule_effect_rank(effect: RuleEffect) -> u8 {
    match effect {
        RuleEffect::Guide => 0,
        RuleEffect::Verify => 1,
        RuleEffect::Block => 2,
    }
}

pub(super) fn normalize_smart_apostrophes(raw: &str) -> String {
    raw.replace(['\u{2019}', '\u{2018}'], "'")
}

fn is_word_boundary_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '\''
}

pub(super) fn contains_phrase_word_bounded(low: &str, phrase: &str) -> bool {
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
fn strip_sentence_lead_in(sentence: &str) -> String {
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

/// Splits `text` case-insensitively at the earliest word-bounded contrastive rejection marker
/// (`instead of`, `rather than`, `over`, `as opposed to`, `, not`, `not`, `instead`, `vs`,
/// `versus`), returning `(chosen_span, Some(rejected_tail))` or `(text, None)`.
fn split_chosen_and_rejected_spans(text: &str) -> (&str, Option<&str>) {
    split_chosen_and_rejected_spans_with_options(text, None)
}

/// Option-aware contrastive splitter. `" without "` / `",without "` is treated as a contrastive
/// separator ONLY when `parsed_opts` is supplied AND the trailing text binds a parsed competing
/// option (e.g., `Pick Keep auth without Disable auth`); otherwise `"without <modifier>"` stays
/// inside the chosen span so `leading_slot_match_drops_polarity` blocks polarity-dropping bare
/// answers (e.g., `Use zstd without encryption for backups.` -> bare `zstd`).
fn split_chosen_and_rejected_spans_with_options<'a>(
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

fn strip_optional_leading_article(s: &str) -> &str {
    let s = s.trim_start_matches(['`', '"', '\'', ' ']);
    for art in ["the ", "an ", "a "] {
        if let Some(rest) = s.strip_prefix(art) {
            return rest.trim_start_matches(['`', '"', '\'', ' ']);
        }
    }
    s
}

fn normalized_starts_with_bounded(haystack: &str, prefix: &str) -> bool {
    if prefix.is_empty() || !haystack.starts_with(prefix) {
        return false;
    }
    match haystack[prefix.len()..].chars().next() {
        None => true,
        Some(c) => !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '\'',
    }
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
fn answer_occupies_leading_choice_slot(proposed: &str, enclosing_sentence: &str) -> bool {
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

const GUARDRAIL_SCOPED_NOUNS: &[&str] = &[
    "guardrail",
    "guardrails",
    "rule",
    "rules",
    "policy",
    "policies",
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

fn strip_leading_operation_directive_starter(
    enclosing_sentence: &str,
    target_id_low: &str,
    op: GuardrailMutationOp,
) -> Option<String> {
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

    let stripped = strip_sentence_lead_in(enclosing_sentence);
    match op {
        GuardrailMutationOp::Withdraw => {
            strip_leading_imperative_verb_starter(&stripped, WITHDRAW_VERBS)
        }
        GuardrailMutationOp::SupersedeOrRelax => {
            if let Some(after) =
                strip_leading_imperative_verb_starter(&stripped, SUPERSEDE_OR_RELAX_VERBS)
            {
                return Some(after);
            }
            if let Some(after) =
                strip_leading_imperative_verb_starter(&stripped, DISABLE_SCOPED_VERBS)
                && (GUARDRAIL_SCOPED_NOUNS
                    .iter()
                    .any(|noun| contains_phrase_word_bounded(&stripped, noun))
                    || (!target_id_low.is_empty() && contains_id_bounded(&stripped, target_id_low)))
            {
                return Some(after);
            }
            None
        }
        GuardrailMutationOp::Reanchor => {
            strip_leading_imperative_verb_starter(&stripped, REANCHOR_VERBS)
        }
        GuardrailMutationOp::WeakenDoneWhen => {
            strip_leading_imperative_verb_starter(&stripped, WEAKEN_DONE_WHEN_VERBS)
        }
    }
}

fn starts_with_operation_directive_starter(
    enclosing_sentence: &str,
    target_id_low: &str,
    op: GuardrailMutationOp,
) -> bool {
    strip_leading_operation_directive_starter(enclosing_sentence, target_id_low, op).is_some()
}

fn starts_with_id_bounded(haystack: &str, id_low: &str) -> bool {
    if id_low.is_empty() || !haystack.starts_with(id_low) {
        return false;
    }
    haystack[id_low.len()..]
        .chars()
        .next()
        .is_none_or(|c| !is_id_boundary_char(c))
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

fn extract_explicit_entry_ids(text: &str) -> Vec<String> {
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

fn extract_operation_direct_object_tokens(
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
fn operation_direct_object_binds_target(
    after_verb: &str,
    target_id_low: &str,
    direct_object_tokens: &BTreeSet<String>,
    op: GuardrailMutationOp,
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

    loop {
        let mut stripped_any = false;
        for prefix in OPTIONAL_DETERMINERS_AND_KIND_NOUNS {
            if let Some(rest) = obj.strip_prefix(prefix) {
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
        return direct_object_tail_is_permitted(rest, op, direct_object_tokens, true);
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
        return direct_object_tail_is_permitted(rest, op, direct_object_tokens, true);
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
            && direct_object_tail_is_permitted(&obj[id_tok_end..], op, direct_object_tokens, true);
    }

    let tok_end = obj
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(obj.len());
    let first_token = &obj[..tok_end];
    !first_token.is_empty()
        && direct_object_tokens.contains(first_token)
        && direct_object_tail_is_permitted(&obj[tok_end..], op, direct_object_tokens, true)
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
) -> bool {
    const KIND_NOUNS: &[&str] = &[
        "guardrails",
        "guardrail",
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
        "checks",
        "check",
        "verification",
        "verify",
        "blocking",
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

    if is_clause_end(rest) || starts_with_connector(rest) {
        return true;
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
                        return true;
                    }
                    continue;
                }
            }
            let tok_end = rest
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(rest.len());
            let tok = &rest[..tok_end];
            if !tok.is_empty()
                && (direct_object_tokens.contains(tok) || TITLE_JOINERS.contains(&tok))
            {
                let next = &rest[tok_end..];
                if next.starts_with("'s") {
                    return false;
                }
                rest = next
                    .trim_start_matches(['`', '"', '\'', ')', ']'])
                    .trim_start();
                if is_clause_end(rest) || starts_with_connector(rest) {
                    return true;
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

    is_clause_end(rest) || starts_with_connector(rest)
}

/// Validates that a selected decision option (`1B`, `yes` -> `(Recommended)`, etc.) authorizes
/// `op` for `target_id_low` specifically — never allowing an option naming a different target ID
/// (e.g. `B: Withdraw rule-legacy`) to authorize a mutation on `rule-hv`.
fn selected_option_authorizes_op_for_target(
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

fn decision_choice_text_authorizes_op(text: &str, op: GuardrailMutationOp) -> bool {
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

fn starts_with_decision_answer_starter(enclosing_sentence: &str, target_id_low: &str) -> bool {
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

fn starts_with_preanswer_preference_starter(enclosing_sentence: &str) -> bool {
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

fn strip_leading_rejection_directive_starter(enclosing_sentence: &str) -> Option<String> {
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
fn rejection_object_is_inverted_or_empty(after_verb: &str) -> bool {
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

fn strip_optional_leading_determiner(s: &str) -> &str {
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

fn is_short_generic_stopword(word: &str) -> bool {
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

fn extract_rejection_direct_object_tokens(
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
fn rejection_direct_object_binds_target(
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
fn contains_relaxation_scope_or_deferred_qualifier(text: &str) -> bool {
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
fn contains_relaxation_retraction_or_joking_cue(text: &str) -> bool {
    const RELAXATION_JOKING_OR_ROLLBACK_CUES: &[&str] = &[
        "nothing", "roll", "pause", "paused", "hold", "revert", "back", "beer", "kidding",
        "sarcasm", "joking", "jk",
    ];
    let low = normalize_whitespace(&normalize_smart_apostrophes(text)).to_ascii_lowercase();
    RELAXATION_JOKING_OR_ROLLBACK_CUES
        .iter()
        .any(|cue| contains_phrase_word_bounded(&low, cue))
}

/// Splits a matched enclosing span into `(first_sentence, internal_tail)` at the earliest
/// internal sentence boundary (`. `, `!`, `?`, `;`, or `\n`), skipping any leading numbered-list
/// marker (`1. `, `2) `). This ensures multi-sentence quotes (`Please relax rule-hv to guide.
/// Hold my beer.`) cannot hide a trailing retraction inside `enclosing_sentence`.
fn split_first_sentence_and_tail(text: &str) -> (&str, &str) {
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

fn contains_conditional_or_hedge_subordinator(text: &str) -> bool {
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

fn contains_explicit_retraction_cue(text: &str) -> bool {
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
fn prompt_tail_has_retraction_or_condition(tail_after: &str) -> bool {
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
fn newer_prompts_have_decision_reply(newer_prompts: &[String]) -> bool {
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

fn newer_prompts_have_retraction(newer_prompts: &[String]) -> bool {
    newer_prompts_have_retraction_with_scope(newer_prompts, false)
}

fn newer_prompts_have_retraction_with_scope(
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

fn starts_with_numbered_list_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let rest = &trimmed[digits..];
    rest.starts_with(". ") || rest.starts_with(") ")
}

fn enclosing_sentences_with_tails_for_quote(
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

fn contains_negation_marker(text: &str) -> bool {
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

fn is_single_option_label_prefix(raw: &str) -> bool {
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

fn is_reported_speech_frame(enclosing_sentence: &str, needle: &str) -> bool {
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

fn contains_past_tense_narrative_indicator(text: &str) -> bool {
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

fn contains_past_tense_narrative_indicator_strict(text: &str) -> bool {
    if contains_past_tense_narrative_indicator(text) {
        return true;
    }
    let low = normalize_smart_apostrophes(text).to_ascii_lowercase();
    contains_phrase_word_bounded(&low, "was") || contains_phrase_word_bounded(&low, "were")
}

fn contains_affirmative_operation_intent(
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
    match op {
        GuardrailMutationOp::Withdraw => WITHDRAW_CUES
            .iter()
            .any(|cue| contains_phrase_word_bounded(&low, cue)),
        GuardrailMutationOp::SupersedeOrRelax => {
            if SUPERSEDE_OR_RELAX_CUES
                .iter()
                .any(|cue| contains_phrase_word_bounded(&low, cue))
            {
                return true;
            }
            let mentions_guardrail_or_target = GUARDRAIL_SCOPED_NOUNS
                .iter()
                .any(|noun| contains_phrase_word_bounded(&low, noun))
                || (!target_id_low.is_empty() && contains_id_bounded(&low, target_id_low));
            mentions_guardrail_or_target
                && DISABLE_SCOPED_CUES
                    .iter()
                    .any(|cue| contains_phrase_word_bounded(&low, cue))
        }
        GuardrailMutationOp::Reanchor => REANCHOR_CUES
            .iter()
            .any(|cue| contains_phrase_word_bounded(&low, cue)),
        GuardrailMutationOp::WeakenDoneWhen => WEAKEN_DONE_WHEN_CUES
            .iter()
            .any(|cue| contains_phrase_word_bounded(&low, cue)),
    }
}

fn contains_rejection_directive_intent(text: &str) -> bool {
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

fn contains_negated_rejection_marker(text: &str) -> bool {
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

fn strip_rejected_title_prefix(title: &str) -> &str {
    let trimmed = title.trim();
    if let Some(rest) = trimmed.strip_prefix("Rejected (")
        && let Some((_, tail)) = rest.split_once("):")
    {
        return tail.trim();
    }
    trimmed
}

fn answer_is_structurally_bound_to_quote(proposed_answer: &str, needle: &str) -> bool {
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

fn extract_topic_binding_tokens(title: &str, anchors: &[Anchor]) -> BTreeSet<String> {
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

fn text_binds_topic_tokens(text: &str, topic_tokens: &BTreeSet<String>) -> bool {
    if topic_tokens.is_empty() {
        return false;
    }
    extract_alnum_words(text)
        .iter()
        .any(|w| w.len() >= 3 && topic_tokens.contains(singularize_topic_token(w)))
}

fn split_prompt_candidate_sentences(raw_prompt: &str) -> Vec<String> {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortDecisionReply {
    BareAffirmative,
    IndexedOption {
        item_num: Option<u32>,
        option_letter: Option<char>,
        is_affirmative: bool,
    },
    Other,
}

fn is_bare_affirmative_text(text: &str) -> bool {
    let stripped = strip_surrounding_quote_punct(text);
    matches!(
        stripped.as_str(),
        "yes" | "ok" | "okay" | "sure" | "yup" | "yep" | "go" | "do it"
    )
}

fn classify_short_decision_reply(needle: &str) -> ShortDecisionReply {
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
struct ParsedDecisionOption {
    label: char,
    normalized_text: String,
    is_recommended: bool,
}

#[derive(Debug, Clone)]
struct ParsedDecisionOptions {
    options: Vec<ParsedDecisionOption>,
    recommended_texts: Vec<String>,
    has_competing_options: bool,
}

impl ParsedDecisionOptions {
    fn has_recommendation(&self) -> bool {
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

fn parse_decision_options(title: &str, body: &str) -> ParsedDecisionOptions {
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

fn answer_is_pure_option_label(norm_answer: &str, letter: char) -> bool {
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

fn answer_matches_verbatim_option_text(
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

fn answer_matches_exact_labeled_option(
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

fn answer_matches_exact_recommended_option(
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

fn quote_binds_parsed_decision_option(needle: &str, parsed: &ParsedDecisionOptions) -> bool {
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

fn quote_binds_decision_body_token(needle: &str, dec_body: &str) -> bool {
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

fn contains_decision_answer_intent(text: &str, target_id_low: &str) -> bool {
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

fn strip_surrounding_quote_punct(text: &str) -> String {
    normalize_whitespace(text)
        .trim_matches(|c: char| matches!(c, '.' | '!' | ',' | ';' | ':' | '"' | '\''))
        .trim()
        .to_ascii_lowercase()
}

fn quotes_match_ignoring_trailing_punct(a: &str, b: &str) -> bool {
    let na = strip_surrounding_quote_punct(a);
    let nb = strip_surrounding_quote_punct(b);
    !na.is_empty() && na == nb
}

pub(super) fn extract_alnum_words(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

fn is_generic_target_stopword(word: &str) -> bool {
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

fn is_id_boundary_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '\'')
}

fn contains_id_bounded(low: &str, id_low: &str) -> bool {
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

fn extract_distinctive_target_tokens(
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

fn quote_binds_target(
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
        let matched = distinctive_tokens.intersection(&quote_words).count();
        return matched >= required;
    }
    !target_title_norm.is_empty() && contains_phrase_word_bounded(&needle_low, target_title_norm)
}
