use std::fmt::Write as _;

use sha2::{Digest, Sha256};

/// Encode raw bytes as lowercase hexadecimal.
pub fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Compute the full lowercase SHA-256 hex digest of raw bytes.
pub fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex_lower(&digest)
}

/// Compute the full lowercase SHA-256 hex digest of a UTF-8 string.
pub fn sha256_hex(input: &str) -> String {
    sha256_hex_bytes(input.as_bytes())
}

/// Compute a 12-character (6-byte) lowercase SHA-256 hex prefix of a UTF-8 string.
pub fn short_sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    encode_hex_lower(&digest[..6])
}

/// Return a prefix slice containing at most `max_chars` Unicode scalar values, with no suffix.
pub fn truncate_chars_exact(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Return an owned string containing at most `max_chars` Unicode scalar values, with no suffix.
pub fn truncate_chars_plain(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    truncate_chars_exact(s, max_chars).to_string()
}

/// Truncate to at most `max_chars` Unicode scalar values, appending `…` when truncated.
/// Returns `""` when `max_chars == 0` so output never exceeds `max_chars` characters.
pub fn truncate_chars_ellipsis(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let slice = truncate_chars_exact(s, max_chars.saturating_sub(1));
    format!("{slice}…")
}

/// Split optional leading UTF-8 BOM + YAML frontmatter (`---\n...\n---\n` or CRLF) from body.
/// Selects the earliest valid closing delimiter regardless of line-ending convention.
pub fn split_yaml_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let after_open = if let Some(rest) = stripped.strip_prefix("---\n") {
        rest
    } else if let Some(rest) = stripped.strip_prefix("---\r\n") {
        rest
    } else {
        return (None, stripped);
    };

    if let Some(body) = after_open.strip_prefix("---\n") {
        return (Some(""), body);
    }
    if let Some(body) = after_open.strip_prefix("---\r\n") {
        return (Some(""), body);
    }

    let lf = after_open.find("\n---\n").map(|idx| (idx, 5usize));
    let crlf = after_open.find("\n---\r\n").map(|idx| (idx, 6usize));
    let earliest = match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if let Some((idx, sep_len)) = earliest {
        return (Some(&after_open[..idx]), &after_open[idx + sep_len..]);
    }
    (None, stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_chars_ellipsis_respects_zero_one_exact_and_multibyte_bounds() {
        assert_eq!(truncate_chars_ellipsis("hello", 0), "");
        assert_eq!(truncate_chars_ellipsis("", 0), "");
        assert_eq!(truncate_chars_ellipsis("hello", 1), "…");
        assert_eq!(truncate_chars_ellipsis("h", 1), "h");
        assert_eq!(truncate_chars_ellipsis("héllo", 5), "héllo");
        assert_eq!(truncate_chars_ellipsis("🚀🎉🔥✨", 3), "🚀🎉…");
    }

    #[test]
    fn split_yaml_frontmatter_picks_earliest_mixed_line_ending_delimiter() {
        let mixed = "---\r\ntitle: demo\r\n---\r\nbody\n---\nafter hr\n";
        let (fm, body) = split_yaml_frontmatter(mixed);
        assert_eq!(fm, Some("title: demo\r"));
        assert_eq!(body, "body\n---\nafter hr\n");

        let lf_first = "---\ntitle: lf\n---\nbody\r\n---\r\nafter\r\n";
        let (fm2, body2) = split_yaml_frontmatter(lf_first);
        assert_eq!(fm2, Some("title: lf"));
        assert_eq!(body2, "body\r\n---\r\nafter\r\n");
    }
}
