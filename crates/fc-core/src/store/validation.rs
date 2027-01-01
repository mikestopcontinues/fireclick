use super::*;

impl KnowledgeStore {
    /// Records a structured validation run (code+data or research) bound to a `diff_sha` or scope hash.
    /// Enforces `0 Critical` and `0 High`, findings-vs-counts consistency, unambiguous finding status,
    /// and deduplicated Medium triage invariants on `Pass` verdicts.
    pub fn record_validation_run(&self, input: NewValidationRun) -> CoreResult<ValidationRun> {
        validate_validation_run_invariants(
            input.verdict,
            input.critical_count,
            input.high_count,
            input.medium_count,
            &input.findings,
            &input.triaged_medium_low,
        )
        .map_err(CoreError::InvalidArgument)?;
        let diff_sha = input.diff_sha.trim().to_string();
        if diff_sha.is_empty() {
            return Err(CoreError::InvalidArgument(
                "Validation run requires a non-empty `diff_sha` (or research scope hash)."
                    .to_string(),
            ));
        }
        let validator_model = input.validator_model.trim().to_string();
        if validator_model.is_empty() {
            return Err(CoreError::InvalidArgument(
                "Validation run requires a non-empty `validator_model` identifying the independent validator."
                    .to_string(),
            ));
        }
        let created_at = next_timestamp_rfc3339();
        let id = input
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                let mut h = Sha256::new();
                h.update(created_at.as_bytes());
                h.update(diff_sha.as_bytes());
                h.update(validator_model.as_bytes());
                let d = h.finalize();
                format!("val-{}", crate::util::encode_hex_lower(&d[..6]))
            });
        let triaged_json = serde_json::to_string(&input.triaged_medium_low)?;
        let findings_json = serde_json::to_string(&input.findings)?;
        let round = input.round.max(1);
        self.conn.execute(
            "INSERT OR REPLACE INTO validation_runs (
                id, task_id, session_id, kind, round, verdict,
                critical_count, high_count, medium_count, low_count,
                diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                triaged_medium_low_json, findings_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                id,
                input.task_id,
                input.session_id,
                input.kind.as_str(),
                i64::from(round),
                input.verdict.as_str(),
                i64::from(input.critical_count),
                i64::from(input.high_count),
                i64::from(input.medium_count),
                i64::from(input.low_count),
                diff_sha,
                validator_model,
                input.systemic_root_cause,
                input.data_check_evidence,
                triaged_json,
                findings_json,
                created_at,
            ],
        )?;
        Ok(ValidationRun {
            id,
            task_id: input.task_id,
            session_id: input.session_id,
            kind: input.kind,
            round,
            verdict: input.verdict,
            critical_count: input.critical_count,
            high_count: input.high_count,
            medium_count: input.medium_count,
            low_count: input.low_count,
            diff_sha,
            validator_model,
            systemic_root_cause: input.systemic_root_cause,
            data_check_evidence: input.data_check_evidence,
            triaged_medium_low: input.triaged_medium_low,
            findings: input.findings,
            created_at,
        })
    }

    pub fn list_validation_runs(
        &self,
        task_id: Option<&str>,
        limit: usize,
    ) -> CoreResult<Vec<ValidationRun>> {
        let lim = i64::try_from(limit.clamp(1, 100)).unwrap_or(20);
        let mut out = Vec::new();
        if let Some(tid) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = self.conn.prepare(
                "SELECT id, task_id, session_id, kind, round, verdict,
                        critical_count, high_count, medium_count, low_count,
                        diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                        triaged_medium_low_json, findings_json, created_at
                 FROM validation_runs
                 WHERE task_id = ?1
                 ORDER BY created_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![tid, lim], Self::row_to_validation_run)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, task_id, session_id, kind, round, verdict,
                        critical_count, high_count, medium_count, low_count,
                        diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                        triaged_medium_low_json, findings_json, created_at
                 FROM validation_runs
                 ORDER BY created_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![lim], Self::row_to_validation_run)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn latest_validation_for_diff(
        &self,
        diff_sha: &str,
        task_id: Option<&str>,
    ) -> CoreResult<Option<ValidationRun>> {
        self.latest_validation_for_diff_with_kind(diff_sha, None, task_id)
    }

    pub fn latest_validation_for_diff_with_kind(
        &self,
        diff_sha: &str,
        kind: Option<ValidationKind>,
        task_id: Option<&str>,
    ) -> CoreResult<Option<ValidationRun>> {
        let sha = diff_sha.trim();
        if sha.is_empty() {
            return Ok(None);
        }
        let tid = task_id.map(str::trim).filter(|s| !s.is_empty());
        let found = match (kind, tid) {
            (Some(k), Some(tid)) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, task_id, session_id, kind, round, verdict,
                            critical_count, high_count, medium_count, low_count,
                            diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                            triaged_medium_low_json, findings_json, created_at
                     FROM validation_runs
                     WHERE diff_sha = ?1 AND kind = ?2 AND (task_id = ?3 OR task_id IS NULL)
                     ORDER BY created_at DESC
                     LIMIT 1",
                )?;
                stmt.query_row(params![sha, k.as_str(), tid], Self::row_to_validation_run)
                    .optional()?
            }
            (Some(k), None) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, task_id, session_id, kind, round, verdict,
                            critical_count, high_count, medium_count, low_count,
                            diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                            triaged_medium_low_json, findings_json, created_at
                     FROM validation_runs
                     WHERE diff_sha = ?1 AND kind = ?2
                     ORDER BY created_at DESC
                     LIMIT 1",
                )?;
                stmt.query_row(params![sha, k.as_str()], Self::row_to_validation_run)
                    .optional()?
            }
            (None, Some(tid)) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, task_id, session_id, kind, round, verdict,
                            critical_count, high_count, medium_count, low_count,
                            diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                            triaged_medium_low_json, findings_json, created_at
                     FROM validation_runs
                     WHERE diff_sha = ?1 AND (task_id = ?2 OR task_id IS NULL)
                     ORDER BY created_at DESC
                     LIMIT 1",
                )?;
                stmt.query_row(params![sha, tid], Self::row_to_validation_run)
                    .optional()?
            }
            (None, None) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, task_id, session_id, kind, round, verdict,
                            critical_count, high_count, medium_count, low_count,
                            diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                            triaged_medium_low_json, findings_json, created_at
                     FROM validation_runs
                     WHERE diff_sha = ?1
                     ORDER BY created_at DESC
                     LIMIT 1",
                )?;
                stmt.query_row(params![sha], Self::row_to_validation_run)
                    .optional()?
            }
        };
        Ok(found.map(sanitize_loaded_validation_run))
    }

    pub fn latest_validation_for_task(
        &self,
        task_id: &str,
        kind: Option<ValidationKind>,
    ) -> CoreResult<Option<ValidationRun>> {
        let tid = task_id.trim();
        if tid.is_empty() {
            return Ok(None);
        }
        let found = if let Some(k) = kind {
            let mut stmt = self.conn.prepare(
                "SELECT id, task_id, session_id, kind, round, verdict,
                        critical_count, high_count, medium_count, low_count,
                        diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                        triaged_medium_low_json, findings_json, created_at
                 FROM validation_runs
                 WHERE task_id = ?1 AND kind = ?2
                 ORDER BY created_at DESC
                 LIMIT 1",
            )?;
            stmt.query_row(params![tid, k.as_str()], Self::row_to_validation_run)
                .optional()?
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, task_id, session_id, kind, round, verdict,
                        critical_count, high_count, medium_count, low_count,
                        diff_sha, validator_model, systemic_root_cause, data_check_evidence,
                        triaged_medium_low_json, findings_json, created_at
                 FROM validation_runs
                 WHERE task_id = ?1
                 ORDER BY created_at DESC
                 LIMIT 1",
            )?;
            stmt.query_row(params![tid], Self::row_to_validation_run)
                .optional()?
        };
        Ok(found.map(sanitize_loaded_validation_run))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationFindingSeverity {
    Critical,
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationFindingState {
    Open,
    Resolved,
    Conflicting,
}

fn parse_finding_severity_word(raw: &str) -> Option<ValidationFindingSeverity> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" | "crit" | "p0" | "sev0" | "sev-0" | "s0" | "blocker" => {
            Some(ValidationFindingSeverity::Critical)
        }
        "high" | "p1" | "sev1" | "sev-1" | "s1" => Some(ValidationFindingSeverity::High),
        "medium" | "med" | "moderate" | "p2" | "sev2" | "sev-2" | "s2" => {
            Some(ValidationFindingSeverity::Medium)
        }
        "low" | "minor" | "nit" | "info" | "p3" | "sev3" | "sev-3" | "s3" => {
            Some(ValidationFindingSeverity::Low)
        }
        _ => None,
    }
}

fn is_resolved_status_word(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "fixed" | "resolved" | "remediated" | "closed"
    )
}

fn severity_rank(sev: ValidationFindingSeverity) -> u8 {
    match sev {
        ValidationFindingSeverity::Low => 0,
        ValidationFindingSeverity::Medium => 1,
        ValidationFindingSeverity::High => 2,
        ValidationFindingSeverity::Critical => 3,
    }
}

fn max_finding_severity(sevs: &[ValidationFindingSeverity]) -> Option<ValidationFindingSeverity> {
    sevs.iter().copied().max_by_key(|s| severity_rank(*s))
}

fn parse_bool_like_str(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Some(true),
        "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

fn parse_json_bool_like(val: &serde_json::Value) -> Option<bool> {
    match val {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => parse_bool_like_str(s),
        serde_json::Value::Number(n) => {
            if n.as_i64() == Some(1) || n.as_u64() == Some(1) {
                Some(true)
            } else if n.as_i64() == Some(0) || n.as_u64() == Some(0) {
                Some(false)
            } else {
                None
            }
        }
        serde_json::Value::Null | serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            None
        }
    }
}

fn parse_kv_value_token(low: &str, start: usize) -> (Option<&str>, usize) {
    let bytes = low.as_bytes();
    let mut k = start;
    while k < bytes.len() && matches!(bytes[k], b' ' | b'\t') {
        k += 1;
    }
    if k >= bytes.len() {
        return (None, k);
    }
    if matches!(bytes[k], b'"' | b'\'') {
        let quote = bytes[k];
        let val_start = k + 1;
        let mut val_end = val_start;
        while val_end < bytes.len() && bytes[val_end] != quote {
            val_end += 1;
        }
        let next_pos = if val_end < bytes.len() {
            val_end + 1
        } else {
            val_end
        };
        let val = low[val_start..val_end].trim();
        return (if val.is_empty() { None } else { Some(val) }, next_pos);
    }
    let val_start = k;
    while k < bytes.len()
        && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_' || bytes[k] == b'-')
    {
        k += 1;
    }
    if k == val_start {
        (None, k)
    } else {
        (Some(&low[val_start..k]), k)
    }
}

fn classify_unknown_status_kv(
    key: &str,
    val_opt: Option<&str>,
    bool_opt: Option<bool>,
) -> Option<bool> {
    const OPEN_KEY_STEMS: &[&str] = &[
        "open",
        "unfixed",
        "unresolved",
        "broken",
        "active",
        "pending",
        "bug",
        "bugs",
        "issue",
        "issues",
        "failing",
        "fail",
        "remaining",
        "blocked",
        "reopen",
        "reopened",
        "incomplete",
        "partial",
        "wip",
        "todo",
        "deferred",
        "unclosed",
        "unaddressed",
        "unverified",
    ];
    const RESOLVED_KEY_STEMS: &[&str] = &["fixed", "resolved", "closed", "remediated"];
    const NEUTRAL_STATUS_KEY_STEMS: &[&str] = &["status", "state", "disposition", "resolution"];

    let key_parts = extract_alnum_words(key);
    let has_open_stem = key_parts
        .iter()
        .any(|p| OPEN_KEY_STEMS.contains(&p.as_str()));
    let has_resolved_stem = key_parts
        .iter()
        .any(|p| RESOLVED_KEY_STEMS.contains(&p.as_str()));
    let has_neutral_stem = key_parts
        .iter()
        .any(|p| NEUTRAL_STATUS_KEY_STEMS.contains(&p.as_str()));
    if !has_open_stem && !has_resolved_stem && !has_neutral_stem {
        return None;
    }

    let val_low = val_opt.map(|s| s.trim().to_ascii_lowercase());
    let is_open_val = val_low.as_deref().is_some_and(|v| {
        matches!(
            v,
            "open"
                | "active"
                | "failing"
                | "failed"
                | "broken"
                | "unfixed"
                | "unresolved"
                | "pending"
                | "reopen"
                | "reopened"
                | "partial"
                | "incomplete"
                | "blocked"
                | "wip"
                | "todo"
                | "deferred"
                | "wontfix"
                | "unclosed"
                | "unaddressed"
                | "unverified"
                | "in_progress"
                | "in-progress"
        )
    });
    let is_resolved_val = val_low.as_deref().is_some_and(is_resolved_status_word);
    let as_bool = bool_opt.or_else(|| val_low.as_deref().and_then(parse_bool_like_str));

    if is_open_val {
        return Some(true);
    }
    if has_resolved_stem {
        if as_bool == Some(false) {
            return Some(true);
        }
        if as_bool == Some(true) || is_resolved_val {
            return Some(false);
        }
        return None;
    }
    if has_open_stem {
        if as_bool == Some(true) {
            return Some(true);
        }
        if as_bool == Some(false) || is_resolved_val {
            return Some(false);
        }
        return None;
    }
    if has_neutral_stem {
        if matches!(as_bool, Some(true | false)) {
            return Some(true);
        }
        if is_resolved_val {
            return Some(false);
        }
    }
    None
}

fn contains_unresolved_or_contradiction_signal(text: &str) -> bool {
    const CONTRADICTION_WORDS: &[&str] = &[
        "not",
        "never",
        "still",
        "but",
        "however",
        "yet",
        "persists",
        "persist",
        "persisting",
        "unclosed",
        "unaddressed",
        "unverified",
        "unresolved",
        "unfixed",
        "broken",
        "failing",
        "fails",
        "failed",
        "open",
        "reopen",
        "reopened",
        "partial",
        "partially",
        "partly",
        "incomplete",
        "pending",
        "todo",
        "wip",
        "deferred",
        "wontfix",
        "remaining",
        "blocked",
        "needs",
        "need",
        "ongoing",
        "unfinished",
        "outstanding",
        "unsolved",
        "unremediated",
        "reproduces",
        "reproducing",
        "reproducible",
        "reproduced",
        "active",
        "unpatched",
        "unmitigated",
        "lacks",
        "lacking",
        "postponed",
        "regressed",
        "regression",
        "exploitable",
        "vulnerable",
        "skipped",
        "skip",
        "ignored",
        "ignore",
        "remains",
        "remain",
        "unchanged",
        "noop",
        "none",
        "nothing",
        "untested",
        "unapplied",
        "untouched",
        "omitted",
        "unhandled",
        "unprotected",
        "bypassable",
        "tbd",
        "tba",
    ];
    const CONTRADICTION_PHRASES: &[&str] = &[
        "in progress",
        "won't fix",
        "wont fix",
        "not yet",
        "not addressed",
        "not fixed",
        "not resolved",
        "not closed",
        "not verified",
        "not implemented",
        "no fix",
        "no change",
        "no changes",
        "without fix",
        "no-op",
        "left as-is",
        "left as is",
        "as-is",
        "as is",
        "still broken",
        "still failing",
        "still open",
        "still in",
        "work in progress",
        "live in",
        "live in prod",
        "live in production",
        "present in",
        "present in release",
        "present in prod",
        "present in production",
        "exists in",
        "exists in prod",
        "exists in release",
        "exists in production",
        "works in",
        "works in prod",
        "works in production",
    ];

    let norm_low = normalize_whitespace(&normalize_smart_apostrophes(text)).to_ascii_lowercase();
    if CONTRADICTION_PHRASES
        .iter()
        .any(|p| contains_phrase_word_bounded(&norm_low, p))
    {
        return true;
    }
    // Split strictly on non-ASCII-alphanumeric (including `_` and `-`) so `open_issue` yields `open`.
    extract_alnum_words(&norm_low)
        .iter()
        .any(|w| CONTRADICTION_WORDS.contains(&w.as_str()))
}

fn is_non_fix_placeholder(raw: &str) -> bool {
    let norm = normalize_whitespace(&normalize_smart_apostrophes(raw)).to_ascii_lowercase();
    matches!(
        norm.trim(),
        "" | "none"
            | "n/a"
            | "na"
            | "null"
            | "nil"
            | "-"
            | "--"
            | "unchanged"
            | "nothing"
            | "noop"
            | "no-op"
            | "as-is"
            | "as is"
            | "left as-is"
            | "left as is"
            | "skipped"
            | "ignored"
            | "wontfix"
            | "won't fix"
            | "wont fix"
            | "deferred"
            | "todo"
            | "tbd"
            | "pending"
            | "tba"
            | "unknown"
            | "unimplemented"
            | "not implemented"
            | "no fix"
            | "no change"
    )
}

fn mask_literal_occurrences(buf: &mut [u8], haystack: &str, needle: &str) {
    if needle.is_empty() || haystack.len() < needle.len() {
        return;
    }
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let end = (pos + needle.len()).min(buf.len());
        for b in &mut buf[pos..end] {
            *b = b' ';
        }
        start = pos + needle.len();
    }
}

fn parse_plain_text_status_signals(raw: &str) -> (bool, bool, bool) {
    const OPEN_TAGS: &[&str] = &["[open]", "(open)"];
    const OPEN_PHRASES: &[&str] = &[
        "not fixed",
        "unfixed",
        "not resolved",
        "unresolved",
        "still open",
        "wont-fix",
        "won't fix",
        "in progress",
        "work in progress",
        "not addressed",
        "not yet",
        "not verified",
        "not closed",
        "still broken",
        "still failing",
    ];
    const UNRESOLVED_STATUS_WORDS: &[&str] = &[
        "open",
        "reopened",
        "reopen",
        "unresolved",
        "unfixed",
        "unverified",
        "unclosed",
        "unaddressed",
        "unsolved",
        "unremediated",
        "unfinished",
        "outstanding",
        "ongoing",
        "persists",
        "persist",
        "persisting",
        "broken",
        "failing",
        "partially",
        "partial",
        "partly",
        "incomplete",
        "deferred",
        "wontfix",
        "pending",
        "todo",
        "wip",
        "blocked",
        "remaining",
    ];
    const PARTIAL_RESOLUTION_PHRASES: &[&str] = &[
        "partially fixed",
        "partially resolved",
        "partly fixed",
        "partly resolved",
        "mostly fixed",
        "mostly resolved",
        "incomplete fix",
    ];
    const RESOLVED_TAGS: &[&str] = &[
        "[fixed]",
        "(fixed)",
        "[resolved]",
        "(resolved)",
        "[remediated]",
        "(remediated)",
        "[closed]",
        "(closed)",
    ];
    const RESOLVED_SUFFIXES: &[&str] = &[
        " - fixed",
        " — fixed",
        " – fixed",
        " - resolved",
        " — resolved",
        " – resolved",
        " - remediated",
        " — remediated",
        " – remediated",
    ];

    let low = raw.to_ascii_lowercase();
    let bytes = low.as_bytes();
    let mut residual = bytes.to_vec();
    let mut saw_open = false;
    let mut saw_resolved = false;
    let mut saw_conflict = false;

    let mut i = 0usize;
    while i < bytes.len() {
        let is_ident_start = bytes[i].is_ascii_alphabetic()
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'-'));
        if is_ident_start {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
            {
                j += 1;
            }
            let key = &low[i..j];
            let mut sep = j;
            if i > 0
                && sep < bytes.len()
                && matches!(bytes[sep], b'"' | b'\'')
                && bytes[i - 1] == bytes[sep]
            {
                sep += 1;
            }
            while sep < bytes.len() && matches!(bytes[sep], b' ' | b'\t') {
                sep += 1;
            }
            if sep < bytes.len() && matches!(bytes[sep], b':' | b'=') {
                if matches!(
                    key,
                    "status"
                        | "state"
                        | "disposition"
                        | "resolution"
                        | "resolved"
                        | "fixed"
                        | "closed"
                        | "open"
                ) {
                    let (val_opt, next_pos) = parse_kv_value_token(&low, sep + 1);
                    match key {
                        "status" | "state" | "disposition" | "resolution" => match val_opt {
                            Some(val) if is_resolved_status_word(val) => saw_resolved = true,
                            Some(_) => saw_open = true,
                            None => saw_conflict = true,
                        },
                        "resolved" | "fixed" | "closed" => {
                            match val_opt.and_then(parse_bool_like_str) {
                                Some(true) => saw_resolved = true,
                                Some(false) => saw_open = true,
                                None => saw_conflict = true,
                            }
                        }
                        "open" => match val_opt.and_then(parse_bool_like_str) {
                            Some(true) => saw_open = true,
                            Some(false) => saw_resolved = true,
                            None => saw_conflict = true,
                        },
                        _ => {}
                    }
                    let mask_end = next_pos.max(sep + 1).min(residual.len());
                    for b in &mut residual[i..mask_end] {
                        *b = b' ';
                    }
                    i = mask_end;
                    continue;
                }
                let (val_opt, next_pos) = parse_kv_value_token(&low, sep + 1);
                if let Some(is_open) = classify_unknown_status_kv(key, val_opt, None) {
                    if is_open {
                        saw_open = true;
                    }
                    let mask_end = next_pos.max(sep + 1).min(residual.len());
                    for b in &mut residual[i..mask_end] {
                        *b = b' ';
                    }
                    i = mask_end;
                    continue;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }

    let norm_low = normalize_whitespace(&normalize_smart_apostrophes(raw)).to_ascii_lowercase();
    if RESOLVED_TAGS.iter().any(|t| norm_low.contains(t))
        || RESOLVED_SUFFIXES
            .iter()
            .any(|suffix| norm_low.ends_with(suffix))
    {
        saw_resolved = true;
    }

    for tag in RESOLVED_TAGS {
        mask_literal_occurrences(&mut residual, &low, tag);
    }
    let low_trimmed = low.trim_end();
    for suffix in RESOLVED_SUFFIXES {
        if low_trimmed.ends_with(suffix) {
            let start = low_trimmed.len().saturating_sub(suffix.len());
            for b in &mut residual[start..low_trimmed.len()] {
                *b = b' ';
            }
        }
    }

    let residual_str = String::from_utf8_lossy(&residual);
    let residual_norm_low =
        normalize_whitespace(&normalize_smart_apostrophes(&residual_str)).to_ascii_lowercase();

    if PARTIAL_RESOLUTION_PHRASES
        .iter()
        .any(|p| contains_phrase_word_bounded(&norm_low, p))
    {
        saw_open = true;
        saw_resolved = true;
    }

    // Split words on non-ASCII-alphanumeric (including `_` and `-`) so `open_issue` yields `open`.
    let residual_words = extract_alnum_words(&residual_norm_low);
    if OPEN_TAGS.iter().any(|t| norm_low.contains(t))
        || OPEN_PHRASES
            .iter()
            .any(|p| contains_phrase_word_bounded(&norm_low, p))
        || residual_words
            .iter()
            .any(|w| UNRESOLVED_STATUS_WORDS.contains(&w.as_str()))
    {
        saw_open = true;
    }

    if saw_resolved && contains_unresolved_or_contradiction_signal(&residual_norm_low) {
        saw_open = true;
    }

    (saw_open, saw_resolved, saw_conflict)
}

fn parse_leading_severity_token(tok: &str) -> Option<ValidationFindingSeverity> {
    match tok
        .trim()
        .trim_matches(|c: char| matches!(c, '*' | '_' | '`'))
        .to_ascii_lowercase()
        .as_str()
    {
        "p0" | "sev0" | "sev-0" | "s0" | "critical" | "crit" | "blocker" => {
            Some(ValidationFindingSeverity::Critical)
        }
        "p1" | "sev1" | "sev-1" | "s1" | "high" => Some(ValidationFindingSeverity::High),
        "p2" | "sev2" | "sev-2" | "s2" | "medium" | "med" => {
            Some(ValidationFindingSeverity::Medium)
        }
        "p3" | "sev3" | "sev-3" | "s3" | "low" | "minor" => Some(ValidationFindingSeverity::Low),
        _ => None,
    }
}

/// Parses a single severity head (`High`, `P1`, `**High**`) or a slash-delimited compound
/// severity head (`HIGH/CRITICAL`, `P0/P1`, `High/Medium`). For slash-delimited heads, EVERY
/// slash-separated segment MUST be a valid severity word so file paths (`src/high/auth.rs`) never
/// false-positive.
fn parse_slash_or_single_severity_head(head: &str) -> Vec<ValidationFindingSeverity> {
    let trimmed = head
        .trim()
        .trim_matches(|c: char| matches!(c, '*' | '_' | '`'));
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains('/') {
        let parts: Vec<&str> = trimmed
            .split('/')
            .map(|p| {
                p.trim()
                    .trim_matches(|c: char| matches!(c, '*' | '_' | '`'))
            })
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() < 2 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            let Some(sev) = parse_leading_severity_token(part) else {
                return Vec::new();
            };
            out.push(sev);
        }
        return out;
    }
    parse_leading_severity_token(trimmed).into_iter().collect()
}

fn unwrap_leading_markdown_emphasis(scan: &str) -> Option<&str> {
    for delim in ["**", "__", "*", "_", "`"] {
        if let Some(after_open) = scan.strip_prefix(delim)
            && let Some(close_idx) = after_open.find(delim)
        {
            let inner = after_open[..close_idx].trim();
            let tail = &after_open[close_idx + delim.len()..];
            let tail_boundary_ok = tail.is_empty()
                || tail.starts_with(|c: char| {
                    c.is_whitespace()
                        || matches!(c, ':' | '-' | '—' | '–' | ',' | ')' | ']' | '/' | '|')
                });
            if !inner.is_empty() && tail_boundary_ok {
                return Some(inner);
            }
        }
    }
    None
}

fn collect_leading_plain_text_severities(scan: &str, sevs: &mut Vec<ValidationFindingSeverity>) {
    // 2. Leading severity prefix (`critical: ...`, `HIGH - ...`, `HIGH/CRITICAL: ...`,
    //    `**High**: ...`, `High | ...`).
    if let Some(sep_idx) = scan.find([':', '-', '—', '–', '|']) {
        let head = scan[..sep_idx].trim();
        let head_sevs = parse_slash_or_single_severity_head(head);
        if !head_sevs.is_empty() {
            sevs.extend(head_sevs);
        } else if let Some(sev) =
            parse_finding_severity_word(head.trim_matches(|c: char| matches!(c, '*' | '_' | '`')))
        {
            sevs.push(sev);
        }
    }

    // 2b. Unbracketed leading priority/severity prefix (`P1 auth bypass...`, `High severity ...`,
    //     `SEV-0 ...`, `Critical ...`, `HIGH/CRITICAL ...`, `**High** ...`, `**P1** ...`),
    //     strictly word-bounded so `highlight` / `p10` / `low-level` / `src/high/auth.rs` never
    //     false-match.
    let scan_low = scan.to_ascii_lowercase();
    let mut matched_unbracketed_phrase = false;
    for (phrase, sev) in [
        ("critical severity", ValidationFindingSeverity::Critical),
        ("high severity", ValidationFindingSeverity::High),
        ("medium severity", ValidationFindingSeverity::Medium),
        ("low severity", ValidationFindingSeverity::Low),
        ("sev 0", ValidationFindingSeverity::Critical),
        ("sev 1", ValidationFindingSeverity::High),
        ("sev 2", ValidationFindingSeverity::Medium),
        ("sev 3", ValidationFindingSeverity::Low),
    ] {
        if let Some(after) = scan_low.strip_prefix(phrase)
            && (after.is_empty()
                || after.starts_with(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            ':' | '-' | '—' | '–' | ',' | ')' | ']' | '*' | '_' | '`' | '|'
                        )
                }))
        {
            sevs.push(sev);
            matched_unbracketed_phrase = true;
            break;
        }
    }
    if !matched_unbracketed_phrase {
        let tok_end = scan_low
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/')))
            .unwrap_or(scan_low.len());
        let first_tok = &scan_low[..tok_end];
        let rest_after = &scan_low[tok_end..];
        let boundary_ok = rest_after.is_empty()
            || rest_after.starts_with(|c: char| {
                c.is_whitespace() || matches!(c, ':' | '-' | '—' | '–' | ',' | ')' | ']' | '|')
            });
        if boundary_ok && !first_tok.is_empty() {
            sevs.extend(parse_slash_or_single_severity_head(first_tok));
        }
    }
}

fn parse_plain_text_finding_severities(raw: &str) -> Option<(ValidationFindingSeverity, bool)> {
    let mut sevs: Vec<ValidationFindingSeverity> = Vec::new();
    let mut saw_conflict = false;

    // 1. Iteratively strip leading list bullets (`- `, `* `, `+ `, Unicode `•`/`‣`/`◦`/`▪`/`–`/`—`),
    //    blockquotes (`>`), markdown table pipes (`|`), `#<digits>` issue numbers (`#1 `, `#12: `,
    //    `#3 - `), numbered lists (`1. `, `2) `), and bracketed/parenthesized tags (`[low] [high]`,
    //    `(medium)`, `[HIGH/CRITICAL]`).
    let trimmed_raw = raw.trim();
    let mut scan = trimmed_raw;
    let is_markdown_table_row = trimmed_raw.starts_with('|');
    loop {
        let before = scan;
        if let Some(after) = scan
            .strip_prefix("- ")
            .or_else(|| scan.strip_prefix("* "))
            .or_else(|| scan.strip_prefix("+ "))
            .or_else(|| scan.strip_prefix("– "))
            .or_else(|| scan.strip_prefix("— "))
            .or_else(|| scan.strip_prefix('•'))
            .or_else(|| scan.strip_prefix('‣'))
            .or_else(|| scan.strip_prefix('◦'))
            .or_else(|| scan.strip_prefix('▪'))
            .or_else(|| scan.strip_prefix('>'))
            .or_else(|| scan.strip_prefix('|'))
        {
            scan = after.trim_start();
            continue;
        }
        if let Some(after_hash) = scan.strip_prefix('#') {
            let digits = after_hash.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 {
                let after_digits = &after_hash[digits..];
                if after_digits.starts_with(|c: char| {
                    c.is_whitespace() || matches!(c, ':' | '.' | ')' | '-' | '—' | '–' | '|')
                }) {
                    scan = after_digits
                        .trim_start_matches([':', '.', ')', '-', '—', '–', '|', ' ', '\t']);
                    continue;
                }
            } else {
                let hashes = scan.bytes().take_while(|&b| b == b'#').count();
                if hashes > 0 && scan[hashes..].starts_with(char::is_whitespace) {
                    scan = scan[hashes..].trim_start();
                    continue;
                }
            }
        }
        let digits = scan.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            let after_digits = &scan[digits..];
            if let Some(after) = after_digits
                .strip_prefix(". ")
                .or_else(|| after_digits.strip_prefix(") "))
                .or_else(|| after_digits.strip_prefix(" |"))
                .or_else(|| after_digits.strip_prefix('|'))
            {
                scan = after.trim_start();
                continue;
            }
        }
        if let Some(open) = scan.chars().next().filter(|&c| c == '[' || c == '(') {
            let close = if open == '[' { ']' } else { ')' };
            if let Some(end) = scan[1..].find(close) {
                let inner = scan[1..=end].trim();
                let inner_clean = inner.trim_matches(|c: char| matches!(c, '*' | '_' | '`'));
                let slash_sevs = parse_slash_or_single_severity_head(inner_clean);
                if !slash_sevs.is_empty() {
                    sevs.extend(slash_sevs);
                } else if let Some(sev) = parse_finding_severity_word(inner_clean) {
                    sevs.push(sev);
                } else if let Some((_, rhs)) = inner_clean
                    .split_once(':')
                    .or_else(|| inner_clean.split_once('='))
                {
                    let rhs_sevs = parse_slash_or_single_severity_head(rhs);
                    if !rhs_sevs.is_empty() {
                        sevs.extend(rhs_sevs);
                    } else if let Some(sev) = parse_finding_severity_word(rhs) {
                        sevs.push(sev);
                    }
                }
                scan = scan[end + 2..].trim_start();
                continue;
            }
        }
        if scan == before {
            break;
        }
    }

    collect_leading_plain_text_severities(scan, &mut sevs);
    if let Some(unwrapped) = unwrap_leading_markdown_emphasis(scan) {
        collect_leading_plain_text_severities(unwrapped, &mut sevs);
    }

    // For markdown table rows (`| R10-3 | High | auth bypass |`), also inspect cell 2 when it is
    // an exact severity cell so ID-first table rows never bypass plain-text severity detection.
    if is_markdown_table_row {
        let mut cells = trimmed_raw
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .filter(|c| !c.is_empty());
        let _first_cell = cells.next();
        if let Some(second_cell) = cells.next() {
            let cell_clean = second_cell
                .trim_matches(|c: char| matches!(c, '*' | '_' | '`' | '[' | ']' | '(' | ')'))
                .trim();
            let cell_sevs = parse_slash_or_single_severity_head(cell_clean);
            if !cell_sevs.is_empty() {
                sevs.extend(cell_sevs);
            } else if let Some(sev) = parse_finding_severity_word(cell_clean) {
                sevs.push(sev);
            }
        }
    }

    // 3. Inline key-value severity fields (`severity=X`, `severity: X`, `"severity":"X"`,
    //    `'severity':'X'`, `level=X`, `priority=X`).
    let low = raw.to_ascii_lowercase();
    let bytes = low.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let is_ident_start = bytes[i].is_ascii_alphabetic()
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'-'));
        if is_ident_start {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let key = &low[i..j];
            if matches!(key, "severity" | "level" | "priority") {
                let mut sep = j;
                if i > 0
                    && sep < bytes.len()
                    && matches!(bytes[sep], b'"' | b'\'')
                    && bytes[i - 1] == bytes[sep]
                {
                    sep += 1;
                }
                while sep < bytes.len() && matches!(bytes[sep], b' ' | b'\t') {
                    sep += 1;
                }
                if sep < bytes.len() && matches!(bytes[sep], b':' | b'=') {
                    let (val_opt, next_pos) = parse_kv_value_token(&low, sep + 1);
                    if let Some(sev) = val_opt.and_then(parse_finding_severity_word) {
                        sevs.push(sev);
                    } else if key == "severity" {
                        saw_conflict = true;
                    }
                    i = next_pos.max(sep + 1);
                    continue;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }

    // 4. Inline bracketed/parenthesized severity tags anywhere in the text.
    for (tag, sev) in [
        ("[critical]", ValidationFindingSeverity::Critical),
        ("(critical)", ValidationFindingSeverity::Critical),
        ("[crit]", ValidationFindingSeverity::Critical),
        ("(crit)", ValidationFindingSeverity::Critical),
        ("[p0]", ValidationFindingSeverity::Critical),
        ("(p0)", ValidationFindingSeverity::Critical),
        ("[sev0]", ValidationFindingSeverity::Critical),
        ("(sev0)", ValidationFindingSeverity::Critical),
        ("[sev-0]", ValidationFindingSeverity::Critical),
        ("(sev-0)", ValidationFindingSeverity::Critical),
        ("[s0]", ValidationFindingSeverity::Critical),
        ("(s0)", ValidationFindingSeverity::Critical),
        ("[blocker]", ValidationFindingSeverity::Critical),
        ("(blocker)", ValidationFindingSeverity::Critical),
        ("[high]", ValidationFindingSeverity::High),
        ("(high)", ValidationFindingSeverity::High),
        ("[p1]", ValidationFindingSeverity::High),
        ("(p1)", ValidationFindingSeverity::High),
        ("[sev1]", ValidationFindingSeverity::High),
        ("(sev1)", ValidationFindingSeverity::High),
        ("[sev-1]", ValidationFindingSeverity::High),
        ("(sev-1)", ValidationFindingSeverity::High),
        ("[s1]", ValidationFindingSeverity::High),
        ("(s1)", ValidationFindingSeverity::High),
        ("[medium]", ValidationFindingSeverity::Medium),
        ("(medium)", ValidationFindingSeverity::Medium),
        ("[med]", ValidationFindingSeverity::Medium),
        ("(med)", ValidationFindingSeverity::Medium),
        ("[p2]", ValidationFindingSeverity::Medium),
        ("(p2)", ValidationFindingSeverity::Medium),
        ("[sev2]", ValidationFindingSeverity::Medium),
        ("(sev2)", ValidationFindingSeverity::Medium),
        ("[sev-2]", ValidationFindingSeverity::Medium),
        ("(sev-2)", ValidationFindingSeverity::Medium),
        ("[s2]", ValidationFindingSeverity::Medium),
        ("(s2)", ValidationFindingSeverity::Medium),
        ("[low]", ValidationFindingSeverity::Low),
        ("(low)", ValidationFindingSeverity::Low),
        ("[minor]", ValidationFindingSeverity::Low),
        ("(minor)", ValidationFindingSeverity::Low),
        ("[p3]", ValidationFindingSeverity::Low),
        ("(p3)", ValidationFindingSeverity::Low),
        ("[sev3]", ValidationFindingSeverity::Low),
        ("(sev3)", ValidationFindingSeverity::Low),
        ("[sev-3]", ValidationFindingSeverity::Low),
        ("(sev-3)", ValidationFindingSeverity::Low),
        ("[s3]", ValidationFindingSeverity::Low),
        ("(s3)", ValidationFindingSeverity::Low),
    ] {
        if low.contains(tag) {
            sevs.push(sev);
        }
    }

    let Some(max_sev) = max_finding_severity(&sevs) else {
        return saw_conflict.then_some((ValidationFindingSeverity::High, true));
    };
    let conflict = saw_conflict || sevs.iter().any(|s| *s != max_sev);
    Some((max_sev, conflict))
}

struct StrictJsonValue(serde_json::Value);

impl<'de> serde::Deserialize<'de> for StrictJsonValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StrictJsonValueVisitor;

        impl<'de> serde::de::Visitor<'de> for StrictJsonValueVisitor {
            type Value = StrictJsonValue;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a valid JSON value with unique object keys at every depth")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Bool(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Number(v.into())))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Number(v.into())))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                serde_json::Number::from_f64(v)
                    .map(|n| StrictJsonValue(serde_json::Value::Number(n)))
                    .ok_or_else(|| serde::de::Error::custom("non-finite JSON number"))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::String(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::String(v)))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Null))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Null))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut arr = Vec::new();
                while let Some(StrictJsonValue(elem)) = seq.next_element::<StrictJsonValue>()? {
                    arr.push(elem);
                }
                Ok(StrictJsonValue(serde_json::Value::Array(arr)))
            }

            fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut map = serde_json::Map::new();
                let mut seen_lower = BTreeSet::new();
                while let Some((key, StrictJsonValue(value))) =
                    access.next_entry::<String, StrictJsonValue>()?
                {
                    let key_low = key.to_ascii_lowercase();
                    if !seen_lower.insert(key_low) {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate JSON key '{key}'"
                        )));
                    }
                    map.insert(key, value);
                }
                Ok(StrictJsonValue(serde_json::Value::Object(map)))
            }
        }

        deserializer.deserialize_any(StrictJsonValueVisitor)
    }
}

/// Parses a JSON value strictly, rejecting exact or case-insensitive duplicate keys inside EVERY
/// object at ANY nesting depth (including objects nested inside arrays) as well as trailing
/// non-whitespace bytes.
pub fn parse_json_value_rejecting_duplicate_keys(raw: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str::<StrictJsonValue>(raw)
        .map(|val| val.0)
        .map_err(|err| err.to_string())
}

fn parse_strict_json_object_no_dup_keys(
    raw: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    match parse_json_value_rejecting_duplicate_keys(raw)? {
        serde_json::Value::Object(map) => Ok(map),
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_)
        | serde_json::Value::Array(_) => Err("expected a JSON object".to_string()),
    }
}

fn is_json_like_finding(trimmed: &str) -> bool {
    if trimmed.starts_with('{') {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let next = rest.trim_start().as_bytes().first().copied();
        if matches!(next, Some(b'{' | b'[' | b'"' | b'\'' | b']')) {
            return true;
        }
        return serde_json::from_str::<serde_json::Value>(trimmed).is_ok();
    }
    false
}

fn strip_optional_line_suffix(s: &str) -> &str {
    let mut base = s;
    if let Some((head, tail)) = base.rsplit_once(':')
        && !tail.is_empty()
        && tail
            .split('-')
            .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
    {
        base = head;
        if let Some((head2, tail2)) = base.rsplit_once(':')
            && !tail2.is_empty()
            && tail2.bytes().all(|b| b.is_ascii_digit())
        {
            base = head2;
        }
    }
    base
}

fn looks_like_clean_file_path(s: &str) -> bool {
    const KNOWN_FILE_EXTENSIONS: &[&str] = &[
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "md", "toml", "json", "yaml",
        "yml", "sql", "sh", "css", "html", "svelte", "c", "h", "cpp", "java", "rb", "txt", "lock",
    ];
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let path_part = strip_optional_line_suffix(trimmed);
    let file_name = path_part.rsplit(['/', '\\']).next().unwrap_or(path_part);
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && KNOWN_FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

fn id_contains_contradiction_token(s: &str) -> bool {
    const ID_CONTRADICTION_TOKENS: &[&str] = &[
        "unfixed",
        "unresolved",
        "broken",
        "failing",
        "unpatched",
        "unmitigated",
        "unverified",
        "unclosed",
        "unaddressed",
        "wontfix",
        "exploitable",
        "vulnerable",
        "regression",
        "todo",
    ];
    const OPEN_PAIRED_TOKENS: &[&str] =
        &["issue", "bug", "finding", "todo", "unfixed", "unresolved"];
    let trimmed = s.trim();
    if trimmed.chars().any(char::is_whitespace) {
        return contains_unresolved_or_contradiction_signal(trimmed);
    }
    let low = trimmed.to_ascii_lowercase();
    if low == "open" || low.starts_with("open-") || low.starts_with("open_") {
        return true;
    }
    let words = extract_alnum_words(&low);
    if words
        .iter()
        .any(|w| ID_CONTRADICTION_TOKENS.contains(&w.as_str()))
    {
        return true;
    }
    words.iter().any(|w| w == "open")
        && words
            .iter()
            .any(|w| OPEN_PAIRED_TOKENS.contains(&w.as_str()))
}

pub fn classify_validation_finding_status(
    raw: &str,
) -> Option<(ValidationFindingSeverity, ValidationFindingState)> {
    classify_validation_finding_status_inner(raw, 0)
}

fn classify_validation_finding_status_inner(
    raw: &str,
    depth: u8,
) -> Option<(ValidationFindingSeverity, ValidationFindingState)> {
    const MAX_JSON_STRING_UNWRAP_DEPTH: u8 = 4;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() >= 2
        && trimmed.starts_with('"')
        && trimmed.ends_with('"')
        && let Ok(inner) = serde_json::from_str::<String>(trimmed)
    {
        let inner_trimmed = inner.trim();
        if !inner_trimmed.is_empty() && inner_trimmed != trimmed {
            if depth >= MAX_JSON_STRING_UNWRAP_DEPTH {
                return Some((
                    ValidationFindingSeverity::High,
                    ValidationFindingState::Conflicting,
                ));
            }
            if is_json_like_finding(inner_trimmed) {
                return classify_validation_finding_status_inner(inner_trimmed, depth + 1);
            }
            if let Some(classified) =
                classify_validation_finding_status_inner(inner_trimmed, depth + 1)
            {
                return Some(classified);
            }
        }
    }
    if is_json_like_finding(trimmed) {
        // Enforce a STRICT CLOSED KEY ALLOWLIST for structured JSON finding objects. Any key
        // outside this allowlist (such as `mitigated`, `verified`, `patched`, `regression`,
        // `open_issue`, `needs_fix`, `still_open`, or uppercase duplicate keys) immediately marks
        // the finding Conflicting.
        const ALLOWED_FINDING_JSON_KEYS: &[&str] = &[
            "id",
            "issue_id",
            "severity",
            "level",
            "priority",
            "status",
            "disposition",
            "state",
            "resolution",
            "resolved",
            "fixed",
            "closed",
            "open",
            "summary",
            "title",
            "message",
            "description",
            "location",
            "file",
            "line",
            "lines",
            "fix",
            "repro",
            "evidence",
            "round",
            "verified_by",
            "category",
            "lens",
        ];
        const STRING_METADATA_KEYS: &[&str] = &[
            "id",
            "issue_id",
            "summary",
            "title",
            "message",
            "description",
            "location",
            "file",
            "fix",
            "repro",
            "evidence",
            "verified_by",
            "category",
            "lens",
        ];
        const NUMERIC_OR_STRING_KEYS: &[&str] = &["line", "lines", "round"];
        const PROSE_STATUS_SCAN_KEYS: &[&str] = &[
            "summary",
            "title",
            "message",
            "description",
            "fix",
            "repro",
            "evidence",
            "verified_by",
        ];
        const CONTRADICTION_SCAN_KEYS: &[&str] = &[
            "summary",
            "title",
            "message",
            "description",
            "fix",
            "repro",
            "evidence",
            "verified_by",
            "category",
            "lens",
        ];

        // Fail CLOSED on any JSON-like string (`{...}`, `[{...}]`, duplicate keys, trailing
        // non-whitespace tokens, single-quoted dicts, or malformed JSON): NEVER fall through to
        // `None` or plain-text heuristics.
        let Ok(map) = parse_strict_json_object_no_dup_keys(trimmed) else {
            return Some((
                ValidationFindingSeverity::High,
                ValidationFindingState::Conflicting,
            ));
        };

        let mut found_sevs: Vec<ValidationFindingSeverity> = Vec::new();
        let mut saw_open = false;
        let mut saw_resolved = false;
        let mut saw_conflict = map
            .keys()
            .any(|raw_key| !ALLOWED_FINDING_JSON_KEYS.contains(&raw_key.as_str()));

        // Strict typed metadata validation: ZERO nested objects, arrays, booleans, or numbers
        // inside string metadata fields (e.g. `evidence: {"open":true}`), and ZERO objects/arrays/
        // booleans/negative/float values inside numeric-or-string keys (`line`, `lines`, `round`).
        for k in STRING_METADATA_KEYS {
            if let Some(val) = map.get(*k)
                && !val.is_null()
                && !val.is_string()
            {
                saw_conflict = true;
            }
        }
        for k in NUMERIC_OR_STRING_KEYS {
            if let Some(val) = map.get(*k)
                && !val.is_null()
                && !(val.as_u64().is_some() || val.is_string())
            {
                saw_conflict = true;
            }
        }

        for k in ["severity", "level", "priority"] {
            if let Some(val) = map.get(k)
                && !val.is_null()
            {
                match val.as_str().and_then(parse_finding_severity_word) {
                    Some(sev) => found_sevs.push(sev),
                    None => saw_conflict = true,
                }
            }
        }
        for k in PROSE_STATUS_SCAN_KEYS {
            if let Some(s) = map.get(*k).and_then(serde_json::Value::as_str) {
                if matches!(
                    *k,
                    "summary" | "title" | "message" | "description" | "fix" | "repro" | "evidence"
                ) && let Some((text_sev, text_sev_conflict)) =
                    parse_plain_text_finding_severities(s)
                {
                    found_sevs.push(text_sev);
                    saw_conflict |= text_sev_conflict;
                }
                let (text_open, text_resolved, text_status_conflict) =
                    parse_plain_text_status_signals(s);
                saw_open |= text_open;
                saw_resolved |= text_resolved;
                saw_conflict |= text_status_conflict;
            }
        }

        let sev = if let Some(max_sev) = max_finding_severity(&found_sevs) {
            if found_sevs.iter().any(|s| *s != max_sev) {
                saw_conflict = true;
            }
            max_sev
        } else if saw_conflict {
            ValidationFindingSeverity::High
        } else {
            return None;
        };

        for k in ["resolved", "fixed", "closed"] {
            if let Some(val) = map.get(k)
                && !val.is_null()
            {
                match parse_json_bool_like(val) {
                    Some(true) => saw_resolved = true,
                    Some(false) => saw_open = true,
                    None => saw_conflict = true,
                }
            }
        }
        if let Some(val) = map.get("open")
            && !val.is_null()
        {
            match parse_json_bool_like(val) {
                Some(true) => saw_open = true,
                Some(false) => saw_resolved = true,
                None => saw_conflict = true,
            }
        }
        for k in ["status", "state", "disposition", "resolution"] {
            if let Some(val) = map.get(k)
                && !val.is_null()
            {
                if let Some(s) = val.as_str() {
                    let ts = s.trim();
                    if ts.is_empty() {
                        saw_conflict = true;
                    } else if is_resolved_status_word(ts) {
                        saw_resolved = true;
                    } else {
                        saw_open = true;
                    }
                } else {
                    saw_conflict = true;
                }
            }
        }

        // When any field asserts Resolved, verify that ALL prose metadata fields contain zero
        // negative, ongoing, or contrast contradiction markers, that `location`/`file` are either
        // clean file paths (e.g. `crates/open/auth.rs`) or free of contradictions, that `id`/
        // `issue_id` carry no contradiction tokens (`open-unfixed`, prose contradictions), and
        // that any present `fix` field is non-trivial (not `"none"`, `"n/a"`, `"todo"`, `"as-is"`).
        if saw_resolved {
            for k in CONTRADICTION_SCAN_KEYS {
                if let Some(s) = map.get(*k).and_then(serde_json::Value::as_str)
                    && contains_unresolved_or_contradiction_signal(s)
                {
                    saw_open = true;
                }
            }
            for k in ["location", "file"] {
                if let Some(s) = map.get(k).and_then(serde_json::Value::as_str)
                    && !looks_like_clean_file_path(s)
                    && contains_unresolved_or_contradiction_signal(s)
                {
                    saw_open = true;
                }
            }
            for k in ["id", "issue_id"] {
                if let Some(s) = map.get(k).and_then(serde_json::Value::as_str)
                    && id_contains_contradiction_token(s)
                {
                    saw_open = true;
                }
            }
            if let Some(fix_str) = map.get("fix").and_then(serde_json::Value::as_str)
                && is_non_fix_placeholder(fix_str)
            {
                saw_open = true;
            }
        }

        let state = if saw_conflict || (saw_open && saw_resolved) {
            ValidationFindingState::Conflicting
        } else if saw_resolved {
            ValidationFindingState::Resolved
        } else {
            ValidationFindingState::Open
        };
        return Some((sev, state));
    }

    let (sev, sev_conflict) = parse_plain_text_finding_severities(trimmed)?;
    let (saw_open, saw_resolved, status_conflict) = parse_plain_text_status_signals(trimmed);
    let state = if sev_conflict || status_conflict || (saw_open && saw_resolved) {
        ValidationFindingState::Conflicting
    } else if matches!(
        sev,
        ValidationFindingSeverity::Critical | ValidationFindingSeverity::High
    ) {
        // Plain-text Critical/High findings are NEVER classified as Resolved; callers must record
        // resolved Critical/High blockers as a canonical structured JSON object.
        ValidationFindingState::Open
    } else if saw_resolved {
        ValidationFindingState::Resolved
    } else {
        ValidationFindingState::Open
    };
    Some((sev, state))
}

pub fn validate_validation_run_invariants(
    verdict: ValidationVerdict,
    critical_count: u32,
    high_count: u32,
    medium_count: u32,
    findings: &[String],
    triaged_medium_low: &[TriagedFinding],
) -> Result<(), String> {
    let mut open_critical_findings = 0u32;
    let mut open_high_findings = 0u32;
    let mut open_medium_findings = 0u32;
    let mut has_plain_text_blocker = false;
    for raw_finding in findings {
        if let Some((sev, state)) = classify_validation_finding_status(raw_finding) {
            match state {
                ValidationFindingState::Conflicting => {
                    return Err(
                        "Validation finding has conflicting open/resolved status fields, disallowed JSON keys, or contradictory markers — use a canonical structured JSON object such as {\"severity\":\"high\",\"status\":\"fixed\",\"summary\":\"...\"}."
                            .to_string(),
                    );
                }
                ValidationFindingState::Open => {
                    if !is_json_like_finding(raw_finding.trim())
                        && matches!(
                            sev,
                            ValidationFindingSeverity::Critical | ValidationFindingSeverity::High
                        )
                    {
                        has_plain_text_blocker = true;
                    }
                    match sev {
                        ValidationFindingSeverity::Critical => {
                            open_critical_findings = open_critical_findings.saturating_add(1);
                        }
                        ValidationFindingSeverity::High => {
                            open_high_findings = open_high_findings.saturating_add(1);
                        }
                        ValidationFindingSeverity::Medium => {
                            open_medium_findings = open_medium_findings.saturating_add(1);
                        }
                        ValidationFindingSeverity::Low => {}
                    }
                }
                ValidationFindingState::Resolved => {}
            }
        }
    }

    let plain_text_hint = if has_plain_text_blocker {
        " Plain-text Critical/High findings cannot be treated as resolved; record resolved blockers as a canonical structured JSON object like {\"severity\":\"high\",\"status\":\"fixed\",\"summary\":\"...\"}."
    } else {
        ""
    };

    if critical_count < open_critical_findings
        || high_count < open_high_findings
        || medium_count < open_medium_findings
    {
        return Err(format!(
            "Validation counts (critical={critical_count}, high={high_count}, medium={medium_count}) under-report unresolved findings in `findings` (open critical={open_critical_findings}, high={open_high_findings}, medium={open_medium_findings}). Update counts to match or resolve findings before recording.{plain_text_hint}",
        ));
    }

    if verdict == ValidationVerdict::Pass {
        if critical_count > 0
            || high_count > 0
            || open_critical_findings > 0
            || open_high_findings > 0
        {
            return Err(format!(
                "Cannot record validation verdict='pass' with open blockers (critical={critical_count}, high={high_count}, open_critical_findings={open_critical_findings}, open_high_findings={open_high_findings}). Fix all Critical and High issues first and re-validate.{plain_text_hint}",
            ));
        }
        if medium_count > 0 {
            let needed = usize::try_from(medium_count).unwrap_or(usize::MAX);
            let has_empty_reason = triaged_medium_low
                .iter()
                .any(|t| t.reason.trim().is_empty());
            let distinct_medium_summaries: BTreeSet<String> = triaged_medium_low
                .iter()
                .filter(|t| t.severity.trim().eq_ignore_ascii_case("medium"))
                .map(|t| normalize_whitespace(&t.summary).to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            if distinct_medium_summaries.len() < needed || has_empty_reason {
                return Err(format!(
                    "Validation verdict='pass' with medium={medium_count} requires at least {medium_count} distinct medium-severity `triaged_medium_low` entries (deduplicated by normalized summary, got {}), each with a non-empty concrete `reason` recording whether the item was 'fixed' or 'declined'.",
                    distinct_medium_summaries.len(),
                ));
            }
        }
    }

    Ok(())
}
