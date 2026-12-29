use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};

struct SecretPatterns {
    pem_block: Regex,
    pem_unclosed: Regex,
    openrouter: Regex,
    github_classic: Regex,
    github_pat: Regex,
    xai: Regex,
    aws: Regex,
    sk_api: Regex,
    bearer: Regex,
    env_assign: Regex,
}

static PATTERNS: LazyLock<Option<SecretPatterns>> = LazyLock::new(|| {
    Some(SecretPatterns {
        pem_block: Regex::new(
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        )
        .ok()?,
        pem_unclosed: Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*").ok()?,
        openrouter: Regex::new(r"sk-or-v1-[A-Za-z0-9]{16,}").ok()?,
        github_classic: Regex::new(r"(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}").ok()?,
        github_pat: Regex::new(r"github_pat_[A-Za-z0-9_]{20,}").ok()?,
        xai: Regex::new(r"xai-[A-Za-z0-9_\-]{16,}").ok()?,
        aws: Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").ok()?,
        sk_api: Regex::new(r"sk-(?:ant-|proj-|live-|test-)?[A-Za-z0-9_\-]{16,}").ok()?,
        bearer: Regex::new(r"Bearer\s+[A-Za-z0-9._\-]{16,}").ok()?,
        env_assign: Regex::new(
            r#"\b([A-Za-z_][A-Za-z0-9_]*(?:_API_KEY|_SECRET|_TOKEN))(\s*=\s*)(?:"([^"\r\n]*)"|'([^'\r\n]*)'|([^\s#'"\r\n]+))"#,
        )
        .ok()?,
    })
});

const fn is_slug_neighbor_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

fn has_secret_entropy_chars(token_body: &str) -> bool {
    token_body
        .bytes()
        .any(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

fn is_plausible_sk_secret(candidate: &str) -> bool {
    let body = candidate
        .strip_prefix("sk-ant-")
        .or_else(|| candidate.strip_prefix("sk-proj-"))
        .or_else(|| candidate.strip_prefix("sk-live-"))
        .or_else(|| candidate.strip_prefix("sk-test-"))
        .or_else(|| candidate.strip_prefix("sk-"))
        .unwrap_or(candidate);
    has_secret_entropy_chars(body)
}

fn is_plausible_xai_secret(candidate: &str) -> bool {
    let body = candidate.strip_prefix("xai-").unwrap_or(candidate);
    has_secret_entropy_chars(body)
}

/// Replaces regex matches only when bounded by non-slug characters (`![A-Za-z0-9_-]`) on both sides
/// (preventing mid-identifier and hyphen-slug false positives such as `task-*` or `pre-sk-*`) and passing `predicate`.
/// Performs zero heap allocations when no bounded match is replaced.
fn replace_slug_bounded<'a>(
    input: Cow<'a, str>,
    re: &Regex,
    replacement: &str,
    predicate: impl Fn(&str) -> bool,
) -> Cow<'a, str> {
    let s: &str = &input;
    let mut out: Option<String> = None;
    let mut last_end = 0usize;

    for mat in re.find_iter(s) {
        let prev_is_slug = s[..mat.start()]
            .chars()
            .next_back()
            .is_some_and(is_slug_neighbor_char);
        let next_is_slug = s[mat.end()..]
            .chars()
            .next()
            .is_some_and(is_slug_neighbor_char);

        if prev_is_slug || next_is_slug || !predicate(mat.as_str()) {
            continue;
        }

        let buf = out.get_or_insert_with(|| String::with_capacity(s.len()));
        buf.push_str(&s[last_end..mat.start()]);
        buf.push_str(replacement);
        last_end = mat.end();
    }

    match out {
        None => input,
        Some(mut buf) => {
            buf.push_str(&s[last_end..]);
            Cow::Owned(buf)
        }
    }
}

fn apply_regex_cow<'a>(input: Cow<'a, str>, re: &Regex, replacement: &str) -> Cow<'a, str> {
    match re.replace_all(&input, replacement) {
        Cow::Borrowed(_) => input,
        Cow::Owned(s) => Cow::Owned(s),
    }
}

/// Zero-allocation-when-clean variant of [`redact_secrets`].
#[must_use]
pub fn redact_secrets_cow(input: &str) -> Cow<'_, str> {
    if input.is_empty() {
        return Cow::Borrowed("");
    }
    let Some(p) = PATTERNS.as_ref() else {
        return Cow::Borrowed(input);
    };

    let out = Cow::Borrowed(input);
    let out = apply_regex_cow(out, &p.pem_block, "[REDACTED:PRIVATE_KEY]");
    let out = apply_regex_cow(out, &p.pem_unclosed, "[REDACTED:PRIVATE_KEY]");
    let out = replace_slug_bounded(out, &p.openrouter, "[REDACTED:OPENROUTER_KEY]", |_| true);
    let out = replace_slug_bounded(out, &p.github_classic, "[REDACTED:GITHUB_TOKEN]", |_| true);
    let out = replace_slug_bounded(out, &p.github_pat, "[REDACTED:GITHUB_TOKEN]", |_| true);
    let out = replace_slug_bounded(out, &p.xai, "[REDACTED:XAI_KEY]", is_plausible_xai_secret);
    let out = apply_regex_cow(out, &p.aws, "[REDACTED:AWS_KEY]");
    let out = replace_slug_bounded(out, &p.sk_api, "[REDACTED:API_KEY]", is_plausible_sk_secret);
    let out = apply_regex_cow(out, &p.bearer, "Bearer [REDACTED:BEARER_TOKEN]");

    match p.env_assign.replace_all(&out, |caps: &Captures<'_>| {
        let key = caps.get(1).map_or("", |m| m.as_str());
        let eq = caps.get(2).map_or("=", |m| m.as_str());
        let val = caps
            .get(3)
            .or_else(|| caps.get(4))
            .or_else(|| caps.get(5))
            .map_or("", |m| m.as_str());

        if val.is_empty() || val.starts_with('$') {
            caps.get(0).map_or("", |m| m.as_str()).to_string()
        } else if val.starts_with("[REDACTED:") && val.ends_with(']') {
            format!("{key}{eq}{val}")
        } else {
            format!("{key}{eq}[REDACTED:ENV_SECRET]")
        }
    }) {
        Cow::Borrowed(_) => out,
        Cow::Owned(s) => Cow::Owned(s),
    }
}

/// Deterministically redacts secret tokens, private keys, and `.env`-style secret assignments.
pub fn redact_secrets(input: &str) -> String {
    redact_secrets_cow(input).into_owned()
}
