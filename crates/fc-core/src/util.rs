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
pub fn truncate_chars_ellipsis(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let slice = truncate_chars_exact(s, max_chars.saturating_sub(1));
    format!("{slice}…")
}

/// Split optional leading UTF-8 BOM + YAML frontmatter (`---\n...\n---\n` or CRLF) from body.
pub fn split_yaml_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let after_open = if let Some(rest) = stripped.strip_prefix("---\n") {
        rest
    } else if let Some(rest) = stripped.strip_prefix("---\r\n") {
        rest
    } else {
        return (None, stripped);
    };

    if let Some(idx) = after_open.find("\n---\n") {
        return (Some(&after_open[..idx]), &after_open[idx + 5..]);
    }
    if let Some(idx) = after_open.find("\n---\r\n") {
        return (Some(&after_open[..idx]), &after_open[idx + 6..]);
    }
    (None, stripped)
}
