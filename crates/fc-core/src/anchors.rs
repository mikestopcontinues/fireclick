use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::glob::normalize_rel_path;
use crate::redact::redact_secrets;
use crate::types::{Anchor, AnchorDriftKind, AnchorKind, ValidationTier, WorkspaceDiffFingerprint};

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

    pub fn to_drift_kind(&self) -> Option<AnchorDriftKind> {
        match self {
            Self::Valid => None,
            Self::FileMissing => Some(AnchorDriftKind::FileMissing),
            Self::SymbolMissing => Some(AnchorDriftKind::SymbolMissing),
            Self::FileModifiedSinceCommit { diff_excerpt, .. } => {
                if diff_excerpt == "<anchored commit missing>"
                    || diff_excerpt == "<unable to compute git diff from anchored commit>"
                {
                    Some(AnchorDriftKind::CommitMissing)
                } else {
                    Some(AnchorDriftKind::ModifiedSinceCommit)
                }
            }
        }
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
/// Uses a zero-subprocess pure-Rust `.git/HEAD` reader first (~0.05 ms), falling back to `git rev-parse HEAD`
/// only for packed refs or non-standard Git layouts.
pub fn current_head_sha(repo_root: &Path) -> Option<String> {
    if let Some(fast) = resolve_head_sha_from_git_dir(repo_root) {
        return Some(fast);
    }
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
    if is_full_hex_sha(&sha) || (sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit())) {
        Some(sha)
    } else {
        None
    }
}

fn is_full_hex_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn resolve_head_sha_from_git_dir(repo_root: &Path) -> Option<String> {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let raw = std::fs::read_to_string(&dot_git).ok()?;
        let rest = raw.trim().strip_prefix("gitdir:")?.trim();
        let p = Path::new(rest);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo_root.join(p)
        }
    } else {
        return None;
    };

    let head_raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head_raw.trim();
    if is_full_hex_sha(head) {
        return Some(head.to_string());
    }
    let ref_name = head.strip_prefix("ref:")?.trim();
    if ref_name.is_empty() || ref_name.contains("..") {
        return None;
    }

    // Check direct ref inside `git_dir` first, then worktree `commondir` if present.
    if let Ok(val) = std::fs::read_to_string(git_dir.join(ref_name)) {
        let sha = val.trim();
        if is_full_hex_sha(sha) {
            return Some(sha.to_string());
        }
    }
    if let Ok(common_raw) = std::fs::read_to_string(git_dir.join("commondir")) {
        let common_str = common_raw.trim();
        let common_path = Path::new(common_str);
        let common_dir = if common_path.is_absolute() {
            common_path.to_path_buf()
        } else {
            git_dir.join(common_path)
        };
        if let Ok(val) = std::fs::read_to_string(common_dir.join(ref_name)) {
            let sha = val.trim();
            if is_full_hex_sha(sha) {
                return Some(sha.to_string());
            }
        }
        if let Some(packed) = lookup_packed_ref(&common_dir.join("packed-refs"), ref_name) {
            return Some(packed);
        }
    }
    lookup_packed_ref(&git_dir.join("packed-refs"), ref_name)
}

fn lookup_packed_ref(packed_path: &Path, ref_name: &str) -> Option<String> {
    let raw = std::fs::read_to_string(packed_path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        if let Some((sha, name)) = trimmed.split_once(' ')
            && name.trim() == ref_name
            && is_full_hex_sha(sha)
        {
            return Some(sha.to_string());
        }
    }
    None
}

/// Safely checks whether a workspace-relative regular file exists without reading its contents,
/// rejecting `..` traversal, any symlink path component, or any path escaping `repo_root`.
pub fn jailed_workspace_file_exists(repo_root: &Path, raw_rel_path: &str) -> bool {
    let rel_path = normalize_rel_path(raw_rel_path);
    if rel_path.is_empty() || Path::new(&rel_path).is_absolute() {
        return false;
    }
    let mut cur = repo_root.to_path_buf();
    for seg in rel_path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
        cur.push(seg);
        let Ok(meta) = fs_err::symlink_metadata(&cur) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return false;
        }
    }
    let (Ok(canon_root), Ok(canon_file)) = (repo_root.canonicalize(), cur.canonicalize()) else {
        return false;
    };
    canon_file.starts_with(&canon_root) && canon_file.is_file()
}

/// Computes the set of normalized relative file paths modified between `old_sha` and `HEAD` in a
/// single `git diff --name-only` subprocess (`0` subprocesses when `old_sha == head_sha`).
/// Returns `None` if `old_sha` cannot be resolved/diffed against `HEAD`.
pub fn git_changed_files_since(
    repo_root: &Path,
    old_sha: &str,
    head_sha: &str,
) -> Option<BTreeSet<String>> {
    let trimmed_old = old_sha.trim();
    if trimmed_old.is_empty() || trimmed_old == head_sha {
        return Some(BTreeSet::new());
    }
    if head_sha.starts_with(trimmed_old) && trimmed_old.len() >= 7 {
        return Some(BTreeSet::new());
    }
    let range = format!("{trimmed_old}..HEAD");
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--name-only", &range])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut changed = BTreeSet::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let norm = normalize_rel_path(line.trim().trim_matches('"'));
        if !norm.is_empty() {
            changed.insert(norm);
        }
    }
    Some(changed)
}

pub fn git_commit_exists(repo_root: &Path, rev: &str) -> bool {
    commit_exists(repo_root, rev)
}

pub fn git_diff_excerpt_for_path(repo_root: &Path, old_sha: &str, rel_path: &str) -> String {
    match git_diff_between(repo_root, old_sha, "HEAD", rel_path) {
        Some(diff) if !diff.trim().is_empty() => truncate_diff_excerpt(&diff, 24, 1_200),
        Some(_) => String::new(),
        None => "<unable to compute git diff from anchored commit>".to_string(),
    }
}

pub fn anchor_symbol_matches(extracted: &[String], expected: &str) -> bool {
    symbol_matches(extracted, expected)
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
        let meta = fs_err::symlink_metadata(&cur).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    let canon_root = repo_root.canonicalize().ok()?;
    let canon_file = cur.canonicalize().ok()?;
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return None;
    }
    fs_err::read_to_string(&canon_file).ok()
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

fn is_ignored_diff_path(rel: &str) -> bool {
    let norm = normalize_rel_path(rel);
    norm.is_empty()
        || norm.starts_with(".fireclick/")
        || norm == ".fireclick"
        || norm.starts_with(".git/")
        || norm.starts_with("target/")
        || norm.starts_with("node_modules/")
        || norm.starts_with(".worktrees/")
        || norm.ends_with("Cargo.lock")
        || norm.ends_with("pnpm-lock.yaml")
        || norm.ends_with("package-lock.json")
}

fn is_non_test_source_file(rel: &str) -> bool {
    let norm = normalize_rel_path(rel).to_ascii_lowercase();
    if is_ignored_diff_path(&norm) {
        return false;
    }
    if Path::new(&norm)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "txt" | "rst" | "svg" | "png" | "jpg" | "jpeg"
            )
        })
    {
        return false;
    }
    if norm.starts_with("tests/")
        || norm.contains("/tests/")
        || norm.contains("/__tests__/")
        || norm.contains(".test.")
        || norm.contains(".spec.")
        || norm.ends_with("_test.rs")
        || norm.ends_with("_test.go")
        || norm.ends_with("_test.py")
    {
        return false;
    }
    true
}

fn is_high_risk_path(rel: &str) -> bool {
    let lower = normalize_rel_path(rel).to_ascii_lowercase();
    [
        "auth",
        "oauth",
        "jwt",
        "token",
        "crypto",
        "hmac",
        "secret",
        "session",
        "webhook",
        "permission",
        "rbac",
        "security",
        "migration",
        "schema",
        "sql",
        "payment",
        "billing",
        "policy",
        "guard",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// Computes a deterministic workspace diff fingerprint (`diff_sha`, changed lines, non-test source
/// files, and Tier 0 vs Tier 1 risk classification) for diff-SHA-bound validation enforcement.
pub fn compute_workspace_diff_fingerprint(repo_root: &Path) -> WorkspaceDiffFingerprint {
    let status_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["status", "--porcelain", "-uall"])
        .output();
    let Ok(status_out) = status_out else {
        return WorkspaceDiffFingerprint {
            diff_sha: "non-git".to_string(),
            changed_lines: 0,
            changed_files: Vec::new(),
            changed_source_files: Vec::new(),
            touches_high_risk: false,
            tier: ValidationTier::Tier0,
        };
    };
    if !status_out.status.success() {
        return WorkspaceDiffFingerprint {
            diff_sha: "non-git".to_string(),
            changed_lines: 0,
            changed_files: Vec::new(),
            changed_source_files: Vec::new(),
            touches_high_risk: false,
            tier: ValidationTier::Tier0,
        };
    }

    let status_text = String::from_utf8_lossy(&status_out.stdout);
    let mut changed_files_set = BTreeSet::new();
    let mut untracked_files = Vec::new();
    for line in status_text.lines() {
        if line.len() < 4 {
            continue;
        }
        let code = &line[..2];
        let raw_path = line[3..].trim();
        let path_part = raw_path
            .rsplit_once(" -> ")
            .map_or(raw_path, |(_, dst)| dst)
            .trim_matches('"');
        let norm = normalize_rel_path(path_part);
        if is_ignored_diff_path(&norm) {
            continue;
        }
        changed_files_set.insert(norm.clone());
        if code == "??" {
            untracked_files.push(norm);
        }
    }

    let changed_files: Vec<String> = changed_files_set.into_iter().collect();
    if changed_files.is_empty() {
        return WorkspaceDiffFingerprint {
            diff_sha: "clean".to_string(),
            changed_lines: 0,
            changed_files,
            changed_source_files: Vec::new(),
            touches_high_risk: false,
            tier: ValidationTier::Tier0,
        };
    }

    let mut hasher = Sha256::new();
    if let Some(head) = current_head_sha(repo_root) {
        hasher.update(b"HEAD:");
        hasher.update(head.as_bytes());
        hasher.update(b"\n");
    }

    let mut changed_lines: usize = 0;

    // Hash tracked diff against HEAD (or staged/unstaged if unborn HEAD).
    let diff_args: &[&str] = if current_head_sha(repo_root).is_some() {
        &["diff", "HEAD", "--"]
    } else {
        &["diff", "--"]
    };
    let mut diff_cmd = Command::new("git");
    diff_cmd.arg("-C").arg(repo_root).args(diff_args);
    for f in &changed_files {
        diff_cmd.arg(f);
    }
    if let Ok(diff_out) = diff_cmd.output()
        && diff_out.status.success()
    {
        hasher.update(&diff_out.stdout);
        let diff_str = String::from_utf8_lossy(&diff_out.stdout);
        for line in diff_str.lines() {
            if (line.starts_with('+') && !line.starts_with("+++"))
                || (line.starts_with('-') && !line.starts_with("---"))
            {
                changed_lines = changed_lines.saturating_add(1);
            }
        }
    }

    // Include untracked files deterministically in both `diff_sha` and `changed_lines`.
    untracked_files.sort();
    for rel in &untracked_files {
        hasher.update(b"\nUNTRACKED:");
        hasher.update(rel.as_bytes());
        hasher.update(b"\n");
        let abs = repo_root.join(rel);
        if let Ok(bytes) = std::fs::read(&abs) {
            let cap = bytes.len().min(262_144);
            hasher.update(&bytes[..cap]);
            let line_count = if bytes.is_empty() {
                0
            } else {
                String::from_utf8_lossy(&bytes[..cap])
                    .lines()
                    .count()
                    .max(1)
            };
            changed_lines = changed_lines.saturating_add(line_count);
        }
    }

    let digest = hasher.finalize();
    let diff_sha = crate::util::encode_hex_lower(&digest[..8]);

    let changed_source_files: Vec<String> = changed_files
        .iter()
        .filter(|p| is_non_test_source_file(p))
        .cloned()
        .collect();
    let touches_high_risk = changed_source_files.iter().any(|p| is_high_risk_path(p));
    let tier = if changed_lines > 25 || changed_source_files.len() >= 2 || touches_high_risk {
        ValidationTier::Tier1
    } else {
        ValidationTier::Tier0
    };

    WorkspaceDiffFingerprint {
        diff_sha,
        changed_lines,
        changed_files,
        changed_source_files,
        touches_high_risk,
        tier,
    }
}
