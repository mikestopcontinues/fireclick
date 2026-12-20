use regex::Regex;

/// Normalizes leading `./` and Windows path separators to `/` for deterministic matching.
pub fn normalize_rel_path(path: &str) -> String {
    let unified = path.replace('\\', "/");
    let mut cur = unified.trim();
    loop {
        let next = cur.trim_start_matches('/');
        let next = next.strip_prefix("./").unwrap_or(next);
        if next == cur {
            return cur.to_string();
        }
        cur = next;
    }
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
