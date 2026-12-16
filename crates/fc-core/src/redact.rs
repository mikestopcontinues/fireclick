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
fn replace_slug_bounded(
    input: &str,
    re: &Regex,
    replacement: &str,
    predicate: impl Fn(&str) -> bool,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_end = 0usize;

    for mat in re.find_iter(input) {
        let prev_is_slug = input[..mat.start()]
            .chars()
            .next_back()
            .is_some_and(is_slug_neighbor_char);
        let next_is_slug = input[mat.end()..]
            .chars()
            .next()
            .is_some_and(is_slug_neighbor_char);

        if prev_is_slug || next_is_slug || !predicate(mat.as_str()) {
            continue;
        }

        out.push_str(&input[last_end..mat.start()]);
        out.push_str(replacement);
        last_end = mat.end();
    }

    if last_end == 0 {
        return input.to_string();
    }
    out.push_str(&input[last_end..]);
    out
}

/// Deterministically redacts secret tokens, private keys, and `.env`-style secret assignments.
pub fn redact_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let Some(p) = PATTERNS.as_ref() else {
        return input.to_string();
    };

    let out = p.pem_block.replace_all(input, "[REDACTED:PRIVATE_KEY]");
    let out = p.pem_unclosed.replace_all(&out, "[REDACTED:PRIVATE_KEY]");
    let out = replace_slug_bounded(&out, &p.openrouter, "[REDACTED:OPENROUTER_KEY]", |_| true);
    let out = replace_slug_bounded(&out, &p.github_classic, "[REDACTED:GITHUB_TOKEN]", |_| true);
    let out = replace_slug_bounded(&out, &p.github_pat, "[REDACTED:GITHUB_TOKEN]", |_| true);
    let out = replace_slug_bounded(&out, &p.xai, "[REDACTED:XAI_KEY]", is_plausible_xai_secret);
    let out = p.aws.replace_all(&out, "[REDACTED:AWS_KEY]");
    let out = replace_slug_bounded(
        &out,
        &p.sk_api,
        "[REDACTED:API_KEY]",
        is_plausible_sk_secret,
    );
    let out = p.bearer.replace_all(&out, "Bearer [REDACTED:BEARER_TOKEN]");

    let out = p.env_assign.replace_all(&out, |caps: &Captures<'_>| {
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
    });

    out.into_owned()
}
