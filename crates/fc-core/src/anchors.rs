use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::glob::normalize_rel_path;
use crate::redact::redact_secrets;
use crate::types::{Anchor, AnchorKind};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DriftCheckResult {
    Valid,
    FileMissing,
    SymbolMissing,
    FileModifiedSinceCommit {
        old_sha: String,
        current_sha: String,
        diff_excerpt: String,
    },
}

impl DriftCheckResult {
    pub const fn is_drifted(&self) -> bool {
        !matches!(self, Self::Valid)
    }
}

struct SymbolRegexes {
    rust: Vec<Regex>,
    ts_js: Vec<Regex>,
    python: Vec<Regex>,
    go: Vec<Regex>,
}

static SYMBOL_REGEXES: LazyLock<Option<SymbolRegexes>> = LazyLock::new(|| {
    Some(SymbolRegexes {
        rust: vec![
            Regex::new(
                r#"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+(?:"[^"]*"\s+)?)?fn\s+([A-Za-z_][A-Za-z0-9_]*)"#,
            )
            .ok()?,
            Regex::new(
                r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(?:struct|enum|trait|type|mod)\s+([A-Za-z_][A-Za-z0-9_]*)",
            )
            .ok()?,
            Regex::new(
                r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const|static)\s+([A-Za-z_][A-Za-z0-9_]*)\s*:",
            )
            .ok()?,
        ],
        ts_js: vec![
            Regex::new(
                r"(?m)^\s*(?:export\s+(?:default\s+)?)?(?:declare\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][A-Za-z0-9_$]*)",
            )
            .ok()?,
            Regex::new(
                r"(?m)^\s*(?:export\s+(?:default\s+)?)?(?:declare\s+)?(?:abstract\s+)?(?:const\s+)?(?:class|interface|type|enum)\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            )
            .ok()?,
            Regex::new(
                r"(?m)^\s*(?:export\s+)?(?:declare\s+)?(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::|=)",
            )
            .ok()?,
            Regex::new(
                r"(?m)^[ \t]+(?:public\s+|private\s+|protected\s+)?(?:static\s+)?(?:readonly\s+)?(?:async\s+)?([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:<[^>]*>)?\s*\([^;{}]*\)\s*(?::\s*[^{;=]+)?\s*\{",
            )
            .ok()?,
        ],
        python: vec![
            Regex::new(r"(?m)^\s*(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(").ok()?,
            Regex::new(r"(?m)^\s*class\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:\(|:)").ok()?,
        ],
        go: vec![
            Regex::new(
                r"(?m)^\s*func\s+(?:\([^)]*\)\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*(?:\[|\()",
            )
            .ok()?,
            Regex::new(r"(?m)^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\b").ok()?,
        ],
    })
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LangKind {
    Rust,
    TsJs,
    Python,
    Go,
    Unknown,
}

fn detect_lang(file_path: &str) -> LangKind {
    let lower = file_path.trim().to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "rs" => LangKind::Rust,
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => LangKind::TsJs,
        "py" | "pyi" => LangKind::Python,
        "go" => LangKind::Go,
        _ => LangKind::Unknown,
    }
}

/// Fast regex-based top-level and method symbol extractor across Rust, TypeScript/JS, Python, and Go.
pub fn extract_symbols(file_path: &str, content: &str) -> Vec<String> {
    let Some(rxs) = SYMBOL_REGEXES.as_ref() else {
        return Vec::new();
    };

    let active_sets: Vec<&[Regex]> = match detect_lang(file_path) {
        LangKind::Rust => vec![&rxs.rust],
        LangKind::TsJs => vec![&rxs.ts_js],
        LangKind::Python => vec![&rxs.python],
        LangKind::Go => vec![&rxs.go],
        LangKind::Unknown => vec![&rxs.rust, &rxs.ts_js, &rxs.python, &rxs.go],
    };

    let mut symbols = Vec::new();
    for group in active_sets {
        for rx in group {
            for caps in rx.captures_iter(content) {
                if let Some(m) = caps.get(1) {
                    let sym = m.as_str();
                    if matches!(
                        sym,
                        "if" | "for" | "while" | "switch" | "catch" | "return" | "match"
                    ) {
                        continue;
                    }
                    if !symbols.iter().any(|existing| existing == sym) {
                        symbols.push(sym.to_string());
                    }
                }
            }
        }
    }
    symbols
}

/// Resolves the current `HEAD` commit SHA in `repo_root`, returning `None` if not a Git repo or unborn HEAD.
pub fn current_head_sha(repo_root: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(sha)
    } else {
        None
    }
}

/// Safely reads a workspace-relative text file, rejecting `..` traversal, any symlink path component,
/// or any canonical path escaping `repo_root`.
pub fn read_jailed_workspace_file(repo_root: &Path, raw_rel_path: &str) -> Option<String> {
    let rel_path = normalize_rel_path(raw_rel_path);
    if rel_path.is_empty() || Path::new(&rel_path).is_absolute() {
        return None;
    }
    let mut cur = repo_root.to_path_buf();
    for seg in rel_path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        cur.push(seg);
        let meta = std::fs::symlink_metadata(&cur).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    let canon_root = repo_root.canonicalize().ok()?;
    let canon_file = cur.canonicalize().ok()?;
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return None;
    }
    std::fs::read_to_string(&canon_file).ok()
}

/// Inspects `anchor` against the file on disk and `git diff <old_sha>..HEAD -- <path>`.
pub fn check_anchor_drift(repo_root: &Path, anchor: &Anchor) -> DriftCheckResult {
    if anchor.kind == AnchorKind::Commit {
        let target_sha = anchor
            .commit_sha
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(anchor.path.as_str());
        if target_sha.is_empty() {
            return DriftCheckResult::Valid;
        }
        if commit_exists(repo_root, target_sha) {
            return DriftCheckResult::Valid;
        }
        let current_sha = current_head_sha(repo_root).unwrap_or_default();
        return DriftCheckResult::FileModifiedSinceCommit {
            old_sha: target_sha.to_string(),
            current_sha,
            diff_excerpt: "<anchored commit missing>".to_string(),
        };
    }

    let rel_path = normalize_rel_path(&anchor.path);
    let Some(content) = read_jailed_workspace_file(repo_root, &rel_path) else {
        return DriftCheckResult::FileMissing;
    };

    if anchor.kind == AnchorKind::Symbol || anchor.symbol.is_some() {
        let Some(expected_sym) = anchor
            .symbol
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return DriftCheckResult::SymbolMissing;
        };

        let extracted = extract_symbols(&rel_path, &content);
        if !symbol_matches(&extracted, expected_sym) {
            return DriftCheckResult::SymbolMissing;
        }
    }

    if let Some(old_sha) = anchor
        .commit_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(current_sha) = current_head_sha(repo_root)
        && !commits_equal(repo_root, old_sha, &current_sha)
    {
        match git_diff_between(repo_root, old_sha, "HEAD", &rel_path) {
            Some(diff) if !diff.trim().is_empty() => {
                return DriftCheckResult::FileModifiedSinceCommit {
                    old_sha: old_sha.to_string(),
                    current_sha,
                    diff_excerpt: truncate_diff_excerpt(&diff, 24, 1_200),
                };
            }
            Some(_) => {}
            None => {
                return DriftCheckResult::FileModifiedSinceCommit {
                    old_sha: old_sha.to_string(),
                    current_sha,
                    diff_excerpt: "<unable to compute git diff from anchored commit>".to_string(),
                };
            }
        }
    }

    DriftCheckResult::Valid
}

fn symbol_matches(extracted: &[String], expected: &str) -> bool {
    if extracted.iter().any(|s| s == expected) {
        return true;
    }
    if let Some((container, member)) = expected
        .rsplit_once("::")
        .or_else(|| expected.rsplit_once('.'))
    {
        let base_container = container.rsplit([':', '.']).next().unwrap_or(container);
        return extracted.iter().any(|s| s == base_container)
            && extracted.iter().any(|s| s == member);
    }
    false
}

fn commit_exists(repo_root: &Path, rev: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "-e", &format!("{rev}^{{commit}}")])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn commits_equal(repo_root: &Path, a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let resolved_a = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", &format!("{a}^{{commit}}")])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    resolved_a.as_deref() == Some(b)
}

fn git_diff_between(
    repo_root: &Path,
    old_sha: &str,
    new_rev: &str,
    rel_path: &str,
) -> Option<String> {
    let range = format!("{old_sha}..{new_rev}");
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--unified=2", &range, "--", rel_path])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn truncate_diff_excerpt(raw_diff: &str, max_lines: usize, max_chars: usize) -> String {
    let redacted = redact_secrets(raw_diff);
    let mut lines_out = Vec::new();
    let mut chars_used = 0usize;
    let mut truncated = false;

    for line in redacted.lines() {
        if lines_out.len() >= max_lines || chars_used + line.len() > max_chars {
            truncated = true;
            break;
        }
        chars_used += line.len() + 1;
        lines_out.push(line);
    }

    let mut joined = lines_out.join("\n");
    if truncated {
        joined.push_str("\n... [diff truncated]");
    }
    joined
}
