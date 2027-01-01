use regex::Regex;

/// Normalizes Windows path separators, duplicate slashes, `.` and `..` segments, and leading/trailing
/// `/` for deterministic repository-relative matching.
pub fn normalize_rel_path(path: &str) -> String {
    let unified = path.replace('\\', "/");
    let trimmed = unified.trim();
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !parts.is_empty() && parts.last() != Some(&"..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Compiles a glob pattern (`*`, `**`, `?`, `{a,b}`) into an anchored regular expression.
pub fn glob_to_regex(pattern: &str) -> Option<Regex> {
    let norm = normalize_rel_path(pattern);
    let chars: Vec<char> = norm.chars().collect();
    let mut rx = String::from("^");
    let mut i = 0;
    let mut in_alt = false;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '*' {
            if i + 1 < chars.len() && chars[i + 1] == '*' {
                if i + 2 < chars.len() && chars[i + 2] == '/' {
                    // `**/` matches zero or more directories.
                    rx.push_str("(?:.+/)?");
                    i += 3;
                } else {
                    // Trailing or standalone `**` matches anything.
                    rx.push_str(".*");
                    i += 2;
                }
            } else {
                rx.push_str("[^/]*");
                i += 1;
            }
        } else if ch == '?' {
            rx.push_str("[^/]");
            i += 1;
        } else if ch == '{' {
            in_alt = true;
            rx.push_str("(?:");
            i += 1;
        } else if ch == '}' && in_alt {
            in_alt = false;
            rx.push(')');
            i += 1;
        } else if ch == ',' && in_alt {
            rx.push('|');
            i += 1;
        } else {
            if matches!(
                ch,
                '.' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '\\'
            ) {
                rx.push('\\');
            }
            rx.push(ch);
            i += 1;
        }
    }

    rx.push('$');
    Regex::new(&rx).ok()
}

/// Checks whether `path` matches `pattern` using standard repository glob semantics.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    let norm_path = normalize_rel_path(path);
    let Some(rx) = glob_to_regex(pattern) else {
        return false;
    };
    rx.is_match(&norm_path)
}
