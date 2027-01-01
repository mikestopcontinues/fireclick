use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};

struct SecretPatterns {
    pem_block: Regex,
    pem_unclosed: Regex,
    openrouter: Regex,
    google_api: Regex,
    github_classic: Regex,
    github_pat: Regex,
    xai: Regex,
    aws: Regex,
    sk_api: Regex,
    auth_header: Regex,
    api_key_header: Regex,
    url_basic_auth: Regex,
    url_query_secret: Regex,
    env_assign: Regex,
    kv_secret_assign: Regex,
}

static PATTERNS: LazyLock<Option<SecretPatterns>> = LazyLock::new(|| {
    Some(SecretPatterns {
        pem_block: Regex::new(
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        )
        .ok()?,
        pem_unclosed: Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*").ok()?,
        openrouter: Regex::new(r"sk-or-v1-[A-Za-z0-9]{16,}").ok()?,
        google_api: Regex::new(r"AIza[0-9A-Za-z\-_]{35}").ok()?,
        github_classic: Regex::new(r"(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}").ok()?,
        github_pat: Regex::new(r"github_pat_[A-Za-z0-9_]{20,}").ok()?,
        xai: Regex::new(r"xai-[A-Za-z0-9_\-]{16,}").ok()?,
        aws: Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").ok()?,
        sk_api: Regex::new(r"sk-(?:ant-|proj-|live-|test-)?[A-Za-z0-9_\-]{16,}").ok()?,
        auth_header: Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._\-+/=]{16,}").ok()?,
        api_key_header: Regex::new(r#"(?i)\b(x-goog-api-key|x-api-key)(\s*:\s*)([^\s"',;\}]+)"#)
            .ok()?,
        url_basic_auth: Regex::new(r"(https?://)([^/\s:@]+):([^/\s@]+)@").ok()?,
        url_query_secret: Regex::new(
            r#"(?i)([?&](?:key|api_key|apikey|token|access_token|secret)=)([^&\s"'<>]+)"#,
        )
        .ok()?,
        env_assign: Regex::new(
            r#"\b([A-Za-z_][A-Za-z0-9_]*(?:_API_KEY|_SECRET|_TOKEN))(\s*=\s*)(?:"([^"\r\n]*)"|'([^'\r\n]*)'|([^\s#'"\r\n]+))"#,
        )
        .ok()?,
        kv_secret_assign: Regex::new(
            r#"(?i)(?:("(?:api_key|apikey|api-key|secret|access_token|client_secret|password)"|\b(?:api_key|apikey|password|client_secret))(\s*[:=]\s*)(?:(\[REDACTED:[A-Z0-9_]+\])|"([^"\r\n]*)"|'([^'\r\n]*)'|([^\s#'",\}\]\r\n]+)))"#,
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
    let out = replace_slug_bounded(out, &p.google_api, "[REDACTED:GOOGLE_API_KEY]", |_| true);
    let out = replace_slug_bounded(out, &p.github_classic, "[REDACTED:GITHUB_TOKEN]", |_| true);
    let out = replace_slug_bounded(out, &p.github_pat, "[REDACTED:GITHUB_TOKEN]", |_| true);
    let out = replace_slug_bounded(out, &p.xai, "[REDACTED:XAI_KEY]", is_plausible_xai_secret);
    let out = apply_regex_cow(out, &p.aws, "[REDACTED:AWS_KEY]");
    let out = replace_slug_bounded(out, &p.sk_api, "[REDACTED:API_KEY]", is_plausible_sk_secret);
    let out = match p.auth_header.replace_all(&out, |caps: &Captures<'_>| {
        let scheme = caps.get(1).map_or("Bearer", |m| m.as_str());
        if scheme.eq_ignore_ascii_case("basic") {
            format!("{scheme} [REDACTED:BASIC_AUTH]")
        } else {
            format!("{scheme} [REDACTED:BEARER_TOKEN]")
        }
    }) {
        Cow::Borrowed(_) => out,
        Cow::Owned(s) => Cow::Owned(s),
    };
    let out = match p.api_key_header.replace_all(&out, |caps: &Captures<'_>| {
        let hdr = caps.get(1).map_or("", |m| m.as_str());
        let sep = caps.get(2).map_or(": ", |m| m.as_str());
        let val = caps.get(3).map_or("", |m| m.as_str());
        if val.starts_with("[REDACTED:") && val.ends_with(']') {
            format!("{hdr}{sep}{val}")
        } else {
            format!("{hdr}{sep}[REDACTED:API_KEY_HEADER]")
        }
    }) {
        Cow::Borrowed(_) => out,
        Cow::Owned(s) => Cow::Owned(s),
    };
    let out = apply_regex_cow(
        out,
        &p.url_basic_auth,
        "${1}[REDACTED:URL_USER]:[REDACTED:URL_PASS]@",
    );
    let out = match p.url_query_secret.replace_all(&out, |caps: &Captures<'_>| {
        let prefix = caps.get(1).map_or("", |m| m.as_str());
        let val = caps.get(2).map_or("", |m| m.as_str());
        if val.starts_with("[REDACTED:") && val.ends_with(']') {
            format!("{prefix}{val}")
        } else {
            format!("{prefix}[REDACTED:QUERY_SECRET]")
        }
    }) {
        Cow::Borrowed(_) => out,
        Cow::Owned(s) => Cow::Owned(s),
    };

    let out = match p.env_assign.replace_all(&out, |caps: &Captures<'_>| {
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
    };

    match p.kv_secret_assign.replace_all(&out, |caps: &Captures<'_>| {
        if caps.get(3).is_some() {
            return caps.get(0).map_or("", |m| m.as_str()).to_string();
        }
        let key = caps.get(1).map_or("", |m| m.as_str());
        let sep = caps.get(2).map_or("=", |m| m.as_str());
        let val = caps
            .get(4)
            .or_else(|| caps.get(5))
            .or_else(|| caps.get(6))
            .map_or("", |m| m.as_str());

        if val.is_empty()
            || val.starts_with('$')
            || matches!(
                val,
                "true" | "false" | "null" | "None" | "none" | "env" | "keychain"
            )
            || (val.starts_with("[REDACTED:") && val.ends_with(']'))
        {
            caps.get(0).map_or("", |m| m.as_str()).to_string()
        } else if caps.get(4).is_some() {
            format!(r#"{key}{sep}"[REDACTED:SECRET]""#)
        } else if caps.get(5).is_some() {
            format!("{key}{sep}'[REDACTED:SECRET]'")
        } else {
            format!("{key}{sep}[REDACTED:SECRET]")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_google_api_key_and_headers() {
        let google_key = format!("AIzaSy{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q");
        let redacted = redact_secrets(&format!("key={google_key}"));
        assert!(!redacted.contains(&google_key));
        assert!(redacted.contains("[REDACTED:GOOGLE_API_KEY]"));

        let hdr = redact_secrets("x-goog-api-key: supersecretvalue123\nX-Api-Key: other-val");
        assert!(!hdr.contains("supersecretvalue123"));
        assert!(!hdr.contains("other-val"));
        assert!(hdr.contains("[REDACTED:API_KEY_HEADER]"));
    }

    #[test]
    fn redacts_url_credentials_and_query_secrets() {
        let url_auth = redact_secrets("https://alice:hunter2pass@example.com/repo.git");
        assert!(!url_auth.contains("hunter2pass"));
        assert!(url_auth.contains("https://[REDACTED:URL_USER]:[REDACTED:URL_PASS]@example.com"));

        let query = redact_secrets("GET https://api.example.com/v1?api_key=abc123XYZ&mode=fast");
        assert!(!query.contains("abc123XYZ"));
        assert!(query.contains("?api_key=[REDACTED:QUERY_SECRET]&mode=fast"));

        let query_token = redact_secrets("https://example.com/hook?foo=1&access_token=tok_999888");
        assert!(!query_token.contains("tok_999888"));
        assert!(query_token.contains("&access_token=[REDACTED:QUERY_SECRET]"));
    }

    #[test]
    fn redacts_case_insensitive_bearer_and_basic_auth() {
        let b1 = redact_secrets("authorization: bearer abcdefghij0123456789+/=");
        assert!(!b1.contains("abcdefghij0123456789"));
        assert!(b1.contains("bearer [REDACTED:BEARER_TOKEN]"));

        let b2 = redact_secrets("Authorization: basic dXNlcjpwYXNzMTIzNDU2Nzg=");
        assert!(!b2.contains("dXNlcjpwYXNzMTIzNDU2Nzg="));
        assert!(b2.contains("basic [REDACTED:BASIC_AUTH]"));
    }

    #[test]
    fn redacts_json_yaml_and_env_secret_assignments() {
        let json = redact_secrets(r#"{"api_key": "live_987654321", "password": "pw_value"}"#);
        assert!(!json.contains("live_987654321"));
        assert!(!json.contains("pw_value"));
        assert!(json.contains(r#""api_key": "[REDACTED:SECRET]""#));
        assert!(json.contains(r#""password": "[REDACTED:SECRET]""#));

        let kv = redact_secrets("password=my-secret-pw\napi_key: yaml_secret_val");
        assert!(!kv.contains("my-secret-pw"));
        assert!(!kv.contains("yaml_secret_val"));
    }

    #[test]
    fn preserves_non_secret_placeholders_and_normal_urls() {
        let safe = "https://example.com/search?page=2&sort=asc\n\"password\": null\nOPENAI_API_KEY=$OPENAI_API_KEY";
        assert_eq!(redact_secrets(safe), safe);
        let idempotent = redact_secrets(&redact_secrets("x-api-key: abc12345"));
        assert_eq!(idempotent, "x-api-key: [REDACTED:API_KEY_HEADER]");
    }
}
