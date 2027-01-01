use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::types::Layer;

pub const KEYCHAIN_SERVICE: &str = "fireclick";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FireclickHome {
    path: PathBuf,
}

impl FireclickHome {
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn resolve() -> CoreResult<Self> {
        Self::resolve_with_env(&|k| std::env::var(k).ok())
    }

    pub fn resolve_with_env(env_fn: &dyn Fn(&str) -> Option<String>) -> CoreResult<Self> {
        if let Some(custom) = env_fn("FIRECLICK_HOME") {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return Ok(Self {
                    path: PathBuf::from(trimmed),
                });
            }
        }

        let user_home = env_fn("HOME")
            .or_else(|| env_fn("USERPROFILE"))
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| {
                CoreError::Config(
                    "unable to determine home directory from FIRECLICK_HOME or HOME".to_string(),
                )
            })?;

        Ok(Self {
            path: PathBuf::from(user_home.trim())
                .join(".agents")
                .join("fireclick"),
        })
    }

    pub fn as_path(&self) -> &Path {
        &self.path
    }

    pub fn config_path(&self) -> PathBuf {
        self.path.join("config.toml")
    }

    pub fn stores_dir(&self) -> PathBuf {
        self.path.join("stores")
    }

    pub fn user_store_dir(&self) -> PathBuf {
        self.stores_dir().join("user")
    }

    pub fn user_store_db_path(&self) -> PathBuf {
        self.user_store_dir().join("store.db")
    }

    pub fn user_sessions_db_path(&self) -> PathBuf {
        self.user_store_dir().join("sessions.db")
    }

    pub fn user_skills_db_path(&self) -> PathBuf {
        self.user_store_dir().join("skills.db")
    }

    pub fn registry_path(&self) -> PathBuf {
        self.path.join("registry.json")
    }

    pub fn credentials_dir(&self) -> PathBuf {
        self.path.join("credentials")
    }

    pub fn models_dir(&self) -> PathBuf {
        self.path.join("models")
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.path.join("cache")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    #[default]
    Project,
    GlobalUser,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkspaceMountConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<BackendMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layers: Option<Vec<Layer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolated: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceResolution {
    pub kind: WorkspaceKind,
    pub workspace_root: PathBuf,
    pub git_common_dir: Option<PathBuf>,
    pub is_git_repo: bool,
    pub project_id: String,
    pub store_dir: PathBuf,
    pub store_db_path: PathBuf,
    pub sessions_db_path: PathBuf,
    pub user_store_db_path: PathBuf,
    pub entries_jsonl_path: PathBuf,
    pub user_config_path: PathBuf,
    pub repo_config_path: PathBuf,
    pub repo_local_config_path: PathBuf,
}

impl WorkspaceResolution {
    pub fn is_global_user(&self) -> bool {
        self.kind == WorkspaceKind::GlobalUser
    }

    pub fn resolve(cwd: &Path, home: &FireclickHome) -> Self {
        Self::resolve_with_mounts(cwd, home, &BTreeMap::new(), &|k| std::env::var(k).ok())
    }

    pub fn resolve_with_mounts(
        cwd: &Path,
        home: &FireclickHome,
        mounts: &BTreeMap<String, WorkspaceMountConfig>,
        env_fn: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        if let Some((toplevel, common_dir)) = resolve_git_roots(cwd) {
            let slug = derive_git_slug(&common_dir, &toplevel);
            let hash = short_sha256_hex(&crate::sessions::canonical_workspace_key(&common_dir));
            let project_id = format!("{slug}-{hash}");
            let store_dir = home.stores_dir().join(&project_id);
            let repo_cfg_dir = toplevel.join(".fireclick");

            return Self {
                kind: WorkspaceKind::Project,
                entries_jsonl_path: repo_cfg_dir.join("entries.jsonl"),
                repo_config_path: repo_cfg_dir.join("config.toml"),
                repo_local_config_path: repo_cfg_dir.join("config.local.toml"),
                workspace_root: toplevel,
                git_common_dir: Some(common_dir),
                is_git_repo: true,
                project_id,
                store_db_path: store_dir.join("store.db"),
                sessions_db_path: store_dir.join("sessions.db"),
                store_dir,
                user_store_db_path: home.user_store_db_path(),
                user_config_path: home.config_path(),
            };
        }

        let canonical_root = fs_err::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let cfg_dir = canonical_root.join(".fireclick");
        let has_explicit_project_marker =
            cfg_dir.join("config.toml").is_file() || cfg_dir.join("entries.jsonl").is_file();
        let matched_mount = find_matching_mount_with_root(&canonical_root, mounts, env_fn);

        if has_explicit_project_marker || matched_mount.is_some() {
            let resolved_root = if has_explicit_project_marker {
                canonical_root
            } else if let Some((mount_root, _)) = matched_mount {
                mount_root
            } else {
                canonical_root
            };
            let resolved_cfg_dir = resolved_root.join(".fireclick");
            let raw_name = resolved_root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("folder");
            let slug = sanitize_slug(raw_name);
            let hash = short_sha256_hex(&crate::sessions::canonical_workspace_key(&resolved_root));
            let project_id = format!("{slug}-{hash}");
            let store_dir = home.stores_dir().join(&project_id);

            return Self {
                kind: WorkspaceKind::Project,
                entries_jsonl_path: resolved_cfg_dir.join("entries.jsonl"),
                repo_config_path: resolved_cfg_dir.join("config.toml"),
                repo_local_config_path: resolved_cfg_dir.join("config.local.toml"),
                workspace_root: resolved_root,
                git_common_dir: None,
                is_git_repo: false,
                project_id,
                store_db_path: store_dir.join("store.db"),
                sessions_db_path: store_dir.join("sessions.db"),
                store_dir,
                user_store_db_path: home.user_store_db_path(),
                user_config_path: home.config_path(),
            };
        }

        let store_dir = home.user_store_dir();
        Self {
            kind: WorkspaceKind::GlobalUser,
            entries_jsonl_path: cfg_dir.join("entries.jsonl"),
            repo_config_path: cfg_dir.join("config.toml"),
            repo_local_config_path: cfg_dir.join("config.local.toml"),
            workspace_root: canonical_root,
            git_common_dir: None,
            is_git_repo: false,
            project_id: "user".to_string(),
            store_db_path: home.user_store_db_path(),
            sessions_db_path: home.user_sessions_db_path(),
            store_dir,
            user_store_db_path: home.user_store_db_path(),
            user_config_path: home.config_path(),
        }
    }
}

pub fn normalize_remote_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with("/v1/space") {
        trimmed[..trimmed.len() - "/v1/space".len()]
            .trim_end_matches('/')
            .to_string()
    } else if lower.ends_with("/mcp") {
        trimmed[..trimmed.len() - "/mcp".len()]
            .trim_end_matches('/')
            .to_string()
    } else {
        trimmed.to_string()
    }
}

fn expand_mount_path(raw_key: &str, env_fn: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if raw_key.is_empty() || raw_key.chars().all(char::is_whitespace) {
        return None;
    }
    // Preserve significant leading/trailing whitespace in quoted mount table keys (R6-H7).
    let expanded = if let Some(rest) = raw_key
        .strip_prefix("~/")
        .or_else(|| raw_key.strip_prefix("~\\"))
    {
        let home = env_fn("HOME").or_else(|| env_fn("USERPROFILE"))?;
        PathBuf::from(home.trim_end_matches(['\r', '\n'])).join(rest)
    } else if raw_key == "~" {
        let home = env_fn("HOME").or_else(|| env_fn("USERPROFILE"))?;
        PathBuf::from(home.trim_end_matches(['\r', '\n']))
    } else {
        PathBuf::from(raw_key)
    };
    Some(fs_err::canonicalize(&expanded).unwrap_or(expanded))
}

pub fn expand_mount_roots(
    mounts: &BTreeMap<String, WorkspaceMountConfig>,
    env_fn: &dyn Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(mounts.len());
    for raw_key in mounts.keys() {
        if let Some(p) = expand_mount_path(raw_key, env_fn)
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

/// Expands a trusted absolute or `~`-prefixed directory path, rejecting any relative path BEFORE
/// canonicalization so untrusted repository working directories can never hijack `UserCatalog`
/// trust via relative config or environment entries.
fn expand_trusted_absolute_path(
    raw_key: &str,
    env_fn: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    if raw_key.trim().is_empty() {
        return None;
    }
    let expanded = if let Some(rest) = raw_key
        .strip_prefix("~/")
        .or_else(|| raw_key.strip_prefix("~\\"))
    {
        let home = env_fn("HOME").or_else(|| env_fn("USERPROFILE"))?;
        let home_path = PathBuf::from(home.trim_end_matches(['\r', '\n']));
        if !home_path.is_absolute() {
            return None;
        }
        home_path.join(rest)
    } else if raw_key == "~" {
        let home = env_fn("HOME").or_else(|| env_fn("USERPROFILE"))?;
        let home_path = PathBuf::from(home.trim_end_matches(['\r', '\n']));
        if !home_path.is_absolute() {
            return None;
        }
        home_path
    } else {
        let p = PathBuf::from(raw_key);
        if !p.is_absolute() {
            return None;
        }
        p
    };
    Some(fs_err::canonicalize(&expanded).unwrap_or(expanded))
}

/// Expands a trusted absolute or `~`-prefixed file path from user config without dereferencing
/// symlinks, rejecting relative paths and `..` traversal components so downstream projection
/// guards can enforce symlink-free file publication.
pub fn expand_trusted_user_file_path(
    raw_key: &str,
    env_fn: &dyn Fn(&str) -> Option<String>,
) -> CoreResult<PathBuf> {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Config(
            "user_projection_path cannot be empty".to_string(),
        ));
    }
    let expanded = if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let home = env_fn("HOME")
            .or_else(|| env_fn("USERPROFILE"))
            .ok_or_else(|| {
                CoreError::Config(
                    "cannot expand '~/' in user_projection_path: HOME/USERPROFILE is unset"
                        .to_string(),
                )
            })?;
        let home_path = PathBuf::from(home.trim_end_matches(['\r', '\n']));
        if !home_path.is_absolute() {
            return Err(CoreError::Config(
                "cannot expand '~/' in user_projection_path: HOME is not absolute".to_string(),
            ));
        }
        home_path.join(rest)
    } else {
        let p = PathBuf::from(trimmed);
        if !p.is_absolute() {
            return Err(CoreError::Config(format!(
                "user_projection_path '{trimmed}' must be an absolute path or start with '~/'"
            )));
        }
        p
    };
    if expanded
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CoreError::Config(format!(
            "user_projection_path '{trimmed}' cannot contain '..' path traversal segments"
        )));
    }
    if expanded.file_name().is_none() || expanded.is_dir() {
        return Err(CoreError::Config(format!(
            "user_projection_path '{trimmed}' must point to a JSONL file path, not a directory"
        )));
    }
    Ok(expanded)
}

/// Expands configured `[skills].catalog_dirs` entries (`~/` and absolute paths) with deduplication.
/// Relative paths are strictly rejected before canonicalization so launch `cwd` cannot inject
/// workspace directories into `UserCatalog` trust.
pub fn expand_skill_catalog_dirs(
    dirs: &[String],
    env_fn: &dyn Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(dirs.len());
    for raw in dirs {
        let trimmed = raw.trim();
        if let Some(p) = expand_trusted_absolute_path(trimmed, env_fn)
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

/// Reads expanded `[mounts]` roots directly from `home.config_path()` without invoking Git
/// subprocesses (R9-C4 + R9-M2).
pub fn load_expanded_mount_roots(
    home: &FireclickHome,
    env_fn: &dyn Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let path = home.config_path();
    if !path.is_file() {
        return Vec::new();
    }
    let Ok(raw) = fs_err::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(parsed) = toml::from_str::<PartialConfigFile>(&raw) else {
        return Vec::new();
    };
    expand_mount_roots(&parsed.mounts, env_fn)
}

/// Single authoritative, zero-subprocess nearest workspace boundary walk shared by BOTH
/// [`resolve_physical_workspace_root_fast`] and [`is_path_owned_by_workspace`] (R9-C4 + R10-C4).
///
/// Walks ancestors strictly innermost-first so a nested `[mounts]` entry, nested Git repo /
/// linked worktree (`.git`), or nested `.fireclick/config.toml` / `entries.jsonl` project
/// ALWAYS takes precedence over an enclosing parent workspace — ensuring attachment normalization,
/// routing, and operand containment enforce the EXACT SAME boundaries!
fn find_nearest_workspace_boundary(
    canon: &Path,
    expanded_mount_roots: &[PathBuf],
    stop_exclusive: Option<&Path>,
) -> Option<PathBuf> {
    let mut probe = PathBuf::with_capacity(canon.as_os_str().len() + 24);
    for anc in canon.ancestors() {
        if let Some(stop) = stop_exclusive
            && (anc == stop || !anc.starts_with(stop))
        {
            break;
        }
        if anc.file_name().is_some_and(|n| n == ".git") {
            continue;
        }
        if expanded_mount_roots.iter().any(|m| m.as_path() == anc) {
            return Some(anc.to_path_buf());
        }
        probe.clear();
        probe.push(anc);
        probe.push(".git");
        if probe.exists() {
            return Some(anc.to_path_buf());
        }
        probe.pop();
        probe.push(".fireclick");
        if probe.is_dir() {
            probe.push("config.toml");
            if probe.is_file() {
                return Some(anc.to_path_buf());
            }
            probe.pop();
            probe.push("entries.jsonl");
            if probe.is_file() {
                return Some(anc.to_path_buf());
            }
        }
    }
    None
}

/// Single authoritative, zero-subprocess physical workspace root resolver shared by routing,
/// multi-workspace normalization, and containment checks (R8-M4 + R9-C4 + R9-M2 + R10-C4).
pub fn resolve_physical_workspace_root_fast(
    dir: &Path,
    expanded_mount_roots: &[PathBuf],
) -> PathBuf {
    let canon = fs_err::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    find_nearest_workspace_boundary(&canon, expanded_mount_roots, None).unwrap_or(canon)
}

/// Authoritative zero-subprocess workspace ownership predicate (R9-C4 + R10-C4).
///
/// Returns `true` iff `resolved` lies physically inside `canon_ws` AND no ancestor strictly
/// between `resolved` and `canon_ws` is a distinct workspace boundary (nested Git repo, nested
/// linked Git worktree, nested `.fireclick` project, or more-specific nested `[mounts]` root).
pub fn is_path_owned_by_workspace(
    resolved: &Path,
    canon_ws: &Path,
    expanded_mount_roots: &[PathBuf],
) -> bool {
    if !resolved.starts_with(canon_ws) {
        return false;
    }
    if resolved == canon_ws {
        return true;
    }
    find_nearest_workspace_boundary(resolved, expanded_mount_roots, Some(canon_ws)).is_none()
}

fn find_matching_mount_with_root<'a>(
    workspace_root: &Path,
    mounts: &'a BTreeMap<String, WorkspaceMountConfig>,
    env_fn: &dyn Fn(&str) -> Option<String>,
) -> Option<(PathBuf, &'a WorkspaceMountConfig)> {
    let canon_ws =
        fs_err::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let mut best: Option<(usize, PathBuf, &'a WorkspaceMountConfig)> = None;
    for (raw_key, cfg) in mounts {
        let Some(mount_path) = expand_mount_path(raw_key, env_fn) else {
            continue;
        };
        if canon_ws == mount_path || canon_ws.starts_with(&mount_path) {
            let specificity = mount_path.as_os_str().len();
            if best.as_ref().is_none_or(|(prev, _, _)| specificity > *prev) {
                best = Some((specificity, mount_path, cfg));
            }
        }
    }
    best.map(|(_, path, cfg)| (path, cfg))
}

fn find_matching_mount<'a>(
    workspace_root: &Path,
    mounts: &'a BTreeMap<String, WorkspaceMountConfig>,
    env_fn: &dyn Fn(&str) -> Option<String>,
) -> Option<&'a WorkspaceMountConfig> {
    find_matching_mount_with_root(workspace_root, mounts, env_fn).map(|(_, cfg)| cfg)
}

fn parse_single_git_path_output(raw: &[u8]) -> Option<PathBuf> {
    // R7-L1: Each `git rev-parse` flag runs as its own invocation so embedded `\n` in Unix
    // directory names cannot shift subsequent lines, and strip ONLY the platform's exact
    // single output terminator (`\n` on Unix, `\r\n` or `\n` on Windows) — preserving both
    // embedded `\n` and literal trailing `\r` on Unix!
    #[cfg(unix)]
    let stripped = raw.strip_suffix(b"\n").unwrap_or(raw);
    #[cfg(not(unix))]
    let stripped = raw
        .strip_suffix(b"\r\n")
        .or_else(|| raw.strip_suffix(b"\n"))
        .unwrap_or(raw);
    if stripped.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(stripped)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(stripped).ok().map(PathBuf::from)
    }
}

fn run_git_rev_parse_path(cwd: &Path, flag: &str) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", flag])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_single_git_path_output(&output.stdout)
}

/// Resolves the canonical Git common directory (`<main_repo>/.git` or bare `<repo>.git`) for a
/// reciprocally verified linked Git worktree rooted at `dir`.
///
/// Reads `dir/.git` (which MUST be a regular file — never a symlink — containing `gitdir: <path>`),
/// verifies that the target directory resolves to `<common>/worktrees/<name>`, and verifies that
/// `<common>/worktrees/<name>/gitdir` is a regular file resolving reciprocally back to
/// `<canon_dir>/.git`. Returns `None` for non-worktree directories, main repo checkouts (`.git`
/// directory), or one-way/spoofed `.git` pointers.
pub fn resolve_verified_git_worktree_common_dir(dir: &Path) -> Option<PathBuf> {
    let canon_dir = fs_err::canonicalize(dir).ok()?;
    let dot_git = canon_dir.join(".git");
    let dot_git_meta = fs_err::symlink_metadata(&dot_git).ok()?;
    if !dot_git_meta.file_type().is_file() {
        return None;
    }
    let raw = fs_err::read_to_string(&dot_git).ok()?;
    let gd_raw_str = raw.lines().find_map(|line| {
        let rest = line.strip_prefix("gitdir:")?;
        let unpadded = rest.strip_prefix(' ').unwrap_or(rest.trim_start());
        let no_cr = unpadded.strip_suffix('\r').unwrap_or(unpadded);
        (!no_cr.is_empty()).then_some(no_cr)
    })?;

    let resolve_candidate = |base: &Path, raw_s: &str| -> Option<PathBuf> {
        let p = PathBuf::from(raw_s);
        let joined = if p.is_absolute() { p } else { base.join(p) };
        if let Ok(c) = fs_err::canonicalize(&joined) {
            return Some(c);
        }
        let trimmed = raw_s.trim();
        if trimmed != raw_s && !trimmed.is_empty() {
            let pt = PathBuf::from(trimmed);
            let joined_t = if pt.is_absolute() { pt } else { base.join(pt) };
            return fs_err::canonicalize(&joined_t).ok();
        }
        None
    };

    let gd_canon = resolve_candidate(&canon_dir, gd_raw_str)?;
    if !gd_canon.is_dir() {
        return None;
    }
    let wt_parent = gd_canon.parent()?;
    if wt_parent.file_name().is_none_or(|n| n != "worktrees") {
        return None;
    }
    let common_dir = wt_parent.parent()?;
    let canon_common = fs_err::canonicalize(common_dir).ok()?;
    if !canon_common.is_dir() {
        return None;
    }

    let back_ptr_file = gd_canon.join("gitdir");
    let back_meta = fs_err::symlink_metadata(&back_ptr_file).ok()?;
    if !back_meta.file_type().is_file() {
        return None;
    }
    let back_raw = fs_err::read_to_string(&back_ptr_file).ok()?;
    let back_line = back_raw
        .lines()
        .next()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|l| !l.is_empty())?;
    let canon_back = resolve_candidate(&gd_canon, back_line)?;
    if canon_back != dot_git {
        return None;
    }

    Some(canon_common)
}

/// Returns `true` iff `worktree_root` is a reciprocally verified linked Git worktree whose
/// canonical Git common directory matches `expected_common_dir`.
pub fn is_verified_linked_worktree_of(worktree_root: &Path, expected_common_dir: &Path) -> bool {
    let Ok(expected_canon) = fs_err::canonicalize(expected_common_dir) else {
        return false;
    };
    resolve_verified_git_worktree_common_dir(worktree_root)
        .is_some_and(|common| common == expected_canon)
}

fn resolve_git_roots(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let toplevel_raw = run_git_rev_parse_path(cwd, "--show-toplevel")?;
    let common_raw = run_git_rev_parse_path(cwd, "--git-common-dir")?;

    let toplevel = fs_err::canonicalize(&toplevel_raw).unwrap_or(toplevel_raw);

    let common_joined = if common_raw.is_absolute() {
        common_raw
    } else {
        cwd.join(common_raw)
    };
    let common_canonical = fs_err::canonicalize(&common_joined).unwrap_or(common_joined);

    Some((toplevel, common_canonical))
}

fn derive_git_slug(common_dir: &Path, fallback_toplevel: &Path) -> String {
    let dir_name = common_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    let candidate = if dir_name == ".git" {
        common_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
    } else {
        Some(dir_name.strip_suffix(".git").unwrap_or(dir_name))
    };

    let raw = candidate
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_toplevel.file_name().and_then(|s| s.to_str()))
        .unwrap_or("project");
    sanitize_slug(raw)
}

pub fn sanitize_slug(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "project".to_string()
    } else {
        let truncated: String = trimmed.chars().take(40).collect();
        let clean = truncated.trim_matches('-');
        if clean.is_empty() {
            "project".to_string()
        } else {
            clean.to_string()
        }
    }
}

pub use crate::util::{sha256_hex, short_sha256_hex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LlmMode {
    #[default]
    Auto,
    Sync,
    Async,
    Offline,
    Off,
}

impl LlmMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Sync => "sync",
            Self::Async => "async",
            Self::Offline => "offline",
            Self::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "sync" => Some(Self::Sync),
            "async" => Some(Self::Async),
            "offline" => Some(Self::Offline),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmConfig {
    pub mode: LlmMode,
    pub decision_provider: String,
    pub decision_model: String,
    pub extract_provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extract_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_cmd: Option<String>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            mode: LlmMode::Auto,
            decision_provider: "auto".to_string(),
            decision_model: "gemini-decision-2".to_string(),
            extract_provider: "auto".to_string(),
            extract_model: None,
            api_key_cmd: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingsConfig {
    pub provider: String,
    pub model: String,
}

impl Default for EmbeddingsConfig {
    fn default() -> Self {
        Self {
            provider: "candle".to_string(),
            model: "BAAI/bge-small-en-v1.5".to_string(),
        }
    }
}

impl EmbeddingsConfig {
    pub fn model_id(&self) -> String {
        format!("{}:{}", self.provider, self.model)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuardrailsConfig {
    pub enforce_blocks: bool,
    pub semantic_diff_threshold: f64,
}

impl Default for GuardrailsConfig {
    fn default() -> Self {
        Self {
            enforce_blocks: true,
            semantic_diff_threshold: 0.85,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackendMode {
    #[default]
    Local,
    Remote,
}

impl BackendMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "remote" => Some(Self::Remote),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BackendConfig {
    pub mode: BackendMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub url_trusted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LensConfig {
    pub name: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub exclude_tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionFormat {
    #[default]
    None,
    Jsonl,
    Markdown,
}

impl ProjectionFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Jsonl => "jsonl",
            Self::Markdown => "markdown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "disabled" => Some(Self::None),
            "jsonl" => Some(Self::Jsonl),
            "markdown" | "md" => Some(Self::Markdown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionConfig {
    pub format: ProjectionFormat,
    pub dir: String,
}

impl Default for ProjectionConfig {
    fn default() -> Self {
        Self {
            format: ProjectionFormat::None,
            dir: ".fireclick".to_string(),
        }
    }
}

impl ProjectionConfig {
    pub fn is_enabled(&self) -> bool {
        self.format != ProjectionFormat::None
    }

    pub fn active_dir(&self) -> Option<&str> {
        self.is_enabled().then_some(self.dir.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsConfig {
    pub enabled: bool,
    pub inbox_dir: String,
    pub writable_dirs: Vec<String>,
    pub exclude_dirs: Vec<String>,
}

impl Default for DocsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            inbox_dir: "_inbox".to_string(),
            writable_dirs: vec!["_inbox".to_string()],
            exclude_dirs: vec!["_templates".to_string()],
        }
    }
}

impl DocsConfig {
    /// Checks whether `rel_path` is safely inside one of the configured `writable_dirs`
    /// without traversing upwards (`..`) or targeting hidden dot directories.
    pub fn is_writable_rel_path(&self, rel_path: &str) -> bool {
        let Some(clean) = sanitize_docs_rel_path(rel_path) else {
            return false;
        };
        for allowed in &self.writable_dirs {
            let Some(allowed_clean) = sanitize_docs_dir_prefix(allowed) else {
                continue;
            };
            if clean.starts_with(&format!("{allowed_clean}/")) {
                return true;
            }
        }
        false
    }
}

pub fn sanitize_docs_dir_prefix(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('/').replace('\\', "/");
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') || seg.contains('*')
        {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Validates a projection destination directory. Allows `.fireclick` specifically or any safe
/// non-hidden workspace-relative directory (such as `_agent` or `docs/memory`).
pub fn sanitize_projection_dir_prefix(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('/').replace('\\', "/");
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == ".fireclick" {
        return Some(".fireclick".to_string());
    }
    let mut parts = Vec::new();
    for (idx, seg) in trimmed.split('/').enumerate() {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('*') {
            return None;
        }
        if seg.starts_with('.') && !(idx == 0 && seg == ".fireclick") {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub fn sanitize_docs_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.starts_with('.') {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub fn paths_overlap_dir(path: &str, dir: &str) -> bool {
    let normalize = |raw: &str| -> String {
        raw.trim()
            .replace('\\', "/")
            .split('/')
            .filter(|seg| !seg.is_empty() && *seg != ".")
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>()
            .join("/")
    };
    let a = normalize(path);
    let b = normalize(dir);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRoutingConfig {
    /// Allowed harness CLIs (empty = allow all detected CLIs).
    #[serde(default)]
    pub allowed_clis: Vec<String>,
    /// Explicitly denied harness CLIs (always excluded even if installed).
    #[serde(default)]
    pub denied_clis: Vec<String>,
    /// Allowed model IDs or `*` glob patterns (empty = allow all models from allowed CLIs).
    #[serde(default)]
    pub allowed_models: Vec<String>,
    /// Explicitly denied model IDs or `*` glob patterns.
    #[serde(default)]
    pub denied_models: Vec<String>,
    /// Allowed model creator families (empty = all; e.g. `["google", "anthropic", "openai", "xai"]`).
    #[serde(default)]
    pub allowed_families: Vec<String>,
    /// Optional preferred primary family for in-family continuity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_family: Option<String>,
    /// Model-band data cache TTL in seconds (defaults to 4 hours = 14,400s).
    #[serde(default = "default_model_routing_cache_ttl_secs")]
    pub cache_ttl_secs: u64,
    /// Maximum effective cost (USD per 1M tokens) for ultra-cheap open/cross-family models that
    /// may be auto-selected for bounded subagents and fast-screen critics without explicit opt-in,
    /// even under zero-marginal-cost subscription parents (defaults to `$0.25/1M`; set `0.0` to
    /// restrict automatic switches under zero-cost parents strictly to proven zero-cost models).
    #[serde(default = "default_model_routing_auto_cheap_cap_per_1m")]
    pub auto_cheap_cap_per_1m: f64,
}

const fn default_model_routing_cache_ttl_secs() -> u64 {
    14_400
}

pub const DEFAULT_AUTO_CHEAP_CAP_PER_1M: f64 = 0.25;

const fn default_model_routing_auto_cheap_cap_per_1m() -> f64 {
    DEFAULT_AUTO_CHEAP_CAP_PER_1M
}

impl Default for ModelRoutingConfig {
    fn default() -> Self {
        Self {
            allowed_clis: Vec::new(),
            denied_clis: Vec::new(),
            allowed_models: Vec::new(),
            denied_models: Vec::new(),
            allowed_families: Vec::new(),
            preferred_family: None,
            cache_ttl_secs: default_model_routing_cache_ttl_secs(),
            auto_cheap_cap_per_1m: default_model_routing_auto_cheap_cap_per_1m(),
        }
    }
}

impl ModelRoutingConfig {
    pub fn allows_cli(&self, cli: &str) -> bool {
        let norm = cli.trim().to_ascii_lowercase();
        if self
            .denied_clis
            .iter()
            .any(|p| glob_matches_case_insensitive(p, &norm))
        {
            return false;
        }
        if self.allowed_clis.is_empty() {
            return true;
        }
        self.allowed_clis
            .iter()
            .any(|p| glob_matches_case_insensitive(p, &norm))
    }

    pub fn allows_family(&self, family: &str) -> bool {
        if self.allowed_families.is_empty() {
            return true;
        }
        let norm = family.trim().to_ascii_lowercase();
        self.allowed_families
            .iter()
            .any(|p| glob_matches_case_insensitive(p, &norm))
    }

    pub fn allows_model(&self, model_id: &str) -> bool {
        let norm = model_id.trim().to_ascii_lowercase();
        let short = norm.rsplit('/').next().unwrap_or(&norm);
        if self.denied_models.iter().any(|p| {
            glob_matches_case_insensitive(p, &norm) || glob_matches_case_insensitive(p, short)
        }) {
            return false;
        }
        if self.allowed_models.is_empty() {
            return true;
        }
        self.allowed_models.iter().any(|p| {
            glob_matches_case_insensitive(p, &norm) || glob_matches_case_insensitive(p, short)
        })
    }
}

pub fn glob_matches_case_insensitive(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.trim().to_ascii_lowercase().chars().collect();
    let txt: Vec<char> = text.trim().to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortfolioConfig {
    /// Trusted remote Streamable HTTP MCP endpoints aggregated by `fireclick portfolio`
    /// (user-config-only; untrusted repo `.fireclick/config.toml` cannot add remotes).
    #[serde(default)]
    pub remotes: Vec<String>,
}

const fn default_memory_true() -> bool {
    true
}

const fn default_global_score_damping() -> f64 {
    0.72
}

const fn default_sibling_score_damping() -> f64 {
    0.60
}

const fn default_global_brief_budget_ratio() -> f64 {
    0.25
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryScopeConfig {
    /// Include global `~/.agents/fireclick/stores/user/store.db` in queries and L0 briefs.
    #[serde(default = "default_memory_true")]
    pub include_global_memory: bool,
    /// Enforce global `RuleEffect::Block` / `RuleEffect::Verify` guardrails across projects.
    /// Security boundary: only user config (`~/.agents/fireclick/config.toml`) may set this to `false`.
    #[serde(default = "default_memory_true")]
    pub enforce_global_guardrails: bool,
    /// Mark this workspace isolated so sibling projects cannot peek into it during cross-project queries.
    /// Repo-tree config may set `isolated = true` (more restrictive), while only user config may clear it.
    #[serde(default)]
    pub isolated: bool,
    /// Multiplicative damping factor applied to global user-store scores relative to local project hits.
    #[serde(default = "default_global_score_damping")]
    pub global_score_damping: f64,
    /// Multiplicative damping factor applied to sibling-project hits during `scope='all'` federated peeks.
    #[serde(default = "default_sibling_score_damping")]
    pub sibling_score_damping: f64,
    /// Maximum share of `L0` brief token budget allocated to global user memory.
    #[serde(default = "default_global_brief_budget_ratio")]
    pub global_brief_budget_ratio: f64,
}

impl Default for MemoryScopeConfig {
    fn default() -> Self {
        Self {
            include_global_memory: true,
            enforce_global_guardrails: true,
            isolated: false,
            global_score_damping: default_global_score_damping(),
            sibling_score_damping: default_sibling_score_damping(),
            global_brief_budget_ratio: default_global_brief_budget_ratio(),
        }
    }
}

fn default_skills_catalog_dirs() -> Vec<String> {
    vec![
        "~/.agents/skills".to_string(),
        "~/.agents/skill-catalog".to_string(),
    ]
}

const fn default_skills_auto_inject() -> bool {
    true
}

const fn default_skills_max_inject_per_turn() -> usize {
    2
}

const fn default_skills_max_inject_per_session() -> usize {
    4
}

const fn default_skills_semantic_min_score() -> f64 {
    0.62
}

/// Declarative skill catalog search & dynamic cross-harness auto-injection settings.
/// Strictly user-config-only (`~/.agents/fireclick/config.toml`); untrusted repository
/// `.fireclick/config.toml` files cannot add catalog directories or override injection guards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillsConfig {
    /// Directories indexed 1 level deep for `<name>/SKILL.md` (user-config-only).
    #[serde(default = "default_skills_catalog_dirs")]
    pub catalog_dirs: Vec<String>,
    /// Enable dynamic cross-harness hook auto-injection (user-config-only).
    #[serde(default = "default_skills_auto_inject")]
    pub auto_inject: bool,
    /// Hard cap on auto-injected skills per turn (`0..=8`, default `2`).
    #[serde(default = "default_skills_max_inject_per_turn")]
    pub max_inject_per_turn: usize,
    /// Hard cap on auto-injected skills per session compaction epoch (`0..=16`, default `4`).
    #[serde(default = "default_skills_max_inject_per_session")]
    pub max_inject_per_session: usize,
    /// Confidence floor `[0.0, 1.0]` for semantic Tier-2 prompt nudges (default `0.62`).
    #[serde(default = "default_skills_semantic_min_score")]
    pub semantic_min_score: f64,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            catalog_dirs: default_skills_catalog_dirs(),
            auto_inject: default_skills_auto_inject(),
            max_inject_per_turn: default_skills_max_inject_per_turn(),
            max_inject_per_session: default_skills_max_inject_per_session(),
            semantic_min_score: default_skills_semantic_min_score(),
        }
    }
}

fn default_embeddings_provider() -> String {
    EmbeddingsConfig::default().provider
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedConfig {
    pub workspace: WorkspaceResolution,
    pub default_layers: Vec<Layer>,
    pub layers: Vec<Layer>,
    pub default_projection: ProjectionFormat,
    pub projection: ProjectionConfig,
    /// Optional trusted JSONL file path (from `~/.agents/fireclick/config.toml` only) used to
    /// bidirectionally sync the `GlobalUser` store (`stores/user/store.db`) across machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_projection_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    pub verify_cmd_trusted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_cmd: Option<String>,
    #[serde(default)]
    pub provider_api_key_cmds: BTreeMap<String, String>,
    pub llm: LlmConfig,
    pub embeddings: EmbeddingsConfig,
    /// User-only embedding provider setting from `~/.agents/fireclick/config.toml` (never
    /// overridden by repository configs), used to keep the shared user skill catalog strictly
    /// local and workspace-independent.
    #[serde(default = "default_embeddings_provider")]
    pub user_embeddings_provider: String,
    pub guardrails: GuardrailsConfig,
    pub docs: DocsConfig,
    #[serde(default)]
    pub backend: BackendConfig,
    #[serde(default)]
    pub mounts: BTreeMap<String, WorkspaceMountConfig>,
    #[serde(default)]
    pub model_routing: ModelRoutingConfig,
    #[serde(default)]
    pub portfolio: PortfolioConfig,
    #[serde(default)]
    pub memory: MemoryScopeConfig,
    #[serde(default)]
    pub skills: SkillsConfig,
    pub lenses: Vec<LensConfig>,
    pub is_unconfigured: bool,
}

#[derive(Debug, Default, Deserialize)]
struct PartialLlmConfig {
    mode: Option<LlmMode>,
    decision_provider: Option<String>,
    decision_model: Option<String>,
    extract_provider: Option<String>,
    extract_model: Option<String>,
    api_key_cmd: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialEmbeddingsConfig {
    provider: Option<String>,
    model: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialGuardrailsConfig {
    enforce_blocks: Option<bool>,
    semantic_diff_threshold: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialProjectionConfig {
    format: Option<ProjectionFormat>,
    dir: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialDocsConfig {
    enabled: Option<bool>,
    inbox_dir: Option<String>,
    writable_dirs: Option<Vec<String>>,
    exclude_dirs: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialBackendConfig {
    mode: Option<BackendMode>,
    url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialModelRoutingConfig {
    allowed_clis: Option<Vec<String>>,
    denied_clis: Option<Vec<String>>,
    allowed_models: Option<Vec<String>>,
    denied_models: Option<Vec<String>>,
    allowed_families: Option<Vec<String>>,
    preferred_family: Option<String>,
    cache_ttl_secs: Option<u64>,
    auto_cheap_cap_per_1m: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialPortfolioConfig {
    remotes: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialMemoryScopeConfig {
    include_global_memory: Option<bool>,
    enforce_global_guardrails: Option<bool>,
    isolated: Option<bool>,
    global_score_damping: Option<f64>,
    sibling_score_damping: Option<f64>,
    global_brief_budget_ratio: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialSkillsConfig {
    catalog_dirs: Option<Vec<String>>,
    auto_inject: Option<bool>,
    max_inject_per_turn: Option<usize>,
    max_inject_per_session: Option<usize>,
    semantic_min_score: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialConfigFile {
    default_layers: Option<Vec<Layer>>,
    layers: Option<Vec<Layer>>,
    default_projection: Option<ProjectionFormat>,
    projection: Option<PartialProjectionConfig>,
    user_projection_path: Option<String>,
    verify_cmd: Option<String>,
    api_key_cmd: Option<String>,
    #[serde(default)]
    provider_api_key_cmds: BTreeMap<String, String>,
    llm: Option<PartialLlmConfig>,
    embeddings: Option<PartialEmbeddingsConfig>,
    guardrails: Option<PartialGuardrailsConfig>,
    docs: Option<PartialDocsConfig>,
    backend: Option<PartialBackendConfig>,
    #[serde(default)]
    mounts: BTreeMap<String, WorkspaceMountConfig>,
    model_routing: Option<PartialModelRoutingConfig>,
    portfolio: Option<PartialPortfolioConfig>,
    memory: Option<PartialMemoryScopeConfig>,
    skills: Option<PartialSkillsConfig>,
    lenses: Option<Vec<LensConfig>>,
}

impl ResolvedConfig {
    pub fn load(cwd: &Path) -> CoreResult<Self> {
        Self::load_with_env(cwd, &|k| std::env::var(k).ok())
    }

    pub fn load_with_env(cwd: &Path, env_fn: &dyn Fn(&str) -> Option<String>) -> CoreResult<Self> {
        let home = FireclickHome::resolve_with_env(env_fn)?;
        Self::load_for_home(cwd, &home, env_fn)
    }

    pub fn load_for_home(
        cwd: &Path,
        home: &FireclickHome,
        env_fn: &dyn Fn(&str) -> Option<String>,
    ) -> CoreResult<Self> {
        let user_config_path = home.config_path();
        let user_exists = user_config_path.is_file();
        let user_parsed: Option<PartialConfigFile> = if user_exists {
            let raw = fs_err::read_to_string(&user_config_path)?;
            Some(toml::from_str(&raw)?)
        } else {
            None
        };
        let mounts = user_parsed.as_ref().map_or_default(|p| p.mounts.clone());

        let workspace = WorkspaceResolution::resolve_with_mounts(cwd, home, &mounts, env_fn);

        let repo_exists = workspace.repo_config_path.is_file();
        let local_exists = workspace.repo_local_config_path.is_file();
        let is_unconfigured = !user_exists && !repo_exists;

        let mut default_layers = vec![Layer::Knowledge, Layer::Tasks, Layer::Workflow];
        let mut explicit_layers: Option<Vec<Layer>> = None;
        let mut default_projection = ProjectionFormat::None;
        let mut explicit_projection_format: Option<ProjectionFormat> = None;
        let mut projection_dir = ".fireclick".to_string();
        let mut user_projection_path: Option<PathBuf> = None;
        let mut verify_cmd: Option<String> = None;
        let mut verify_cmd_from_user = false;
        let mut api_key_cmd: Option<String> = None;
        let mut provider_api_key_cmds: BTreeMap<String, String> = BTreeMap::new();
        let mut llm = LlmConfig::default();
        let mut embeddings = EmbeddingsConfig::default();
        let mut user_embeddings_provider = default_embeddings_provider();
        let mut guardrails = GuardrailsConfig::default();
        let mut docs = DocsConfig::default();
        let mut backend_mode = BackendMode::Local;
        let mut backend_url: Option<String> = None;
        let mut backend_url_from_trusted_source = false;
        let mut model_routing = ModelRoutingConfig::default();
        let mut portfolio = PortfolioConfig::default();
        let mut memory = MemoryScopeConfig::default();
        let mut skills = SkillsConfig::default();
        let mut lenses: Vec<LensConfig> = Vec::new();

        let mut file_layers: Vec<(bool, PartialConfigFile)> = Vec::new();
        if let Some(p) = user_parsed {
            file_layers.push((true, p));
        }
        if !workspace.is_global_user() {
            for (exists, path) in [
                (repo_exists, &workspace.repo_config_path),
                (local_exists, &workspace.repo_local_config_path),
            ] {
                if exists {
                    let raw = fs_err::read_to_string(path)?;
                    let parsed: PartialConfigFile = toml::from_str(&raw)?;
                    file_layers.push((false, parsed));
                }
            }
        }

        for (is_user_cfg, parsed) in file_layers {
            if is_user_cfg && let Some(v) = parsed.default_layers {
                default_layers = v;
            }
            if let Some(v) = parsed.layers {
                explicit_layers = Some(v);
            }
            if is_user_cfg && let Some(v) = parsed.default_projection {
                default_projection = v;
            }
            // Security boundary: `user_projection_path` is strictly user-config-only so untrusted
            // repository configs can never redirect or write the user's global store projection.
            if is_user_cfg && let Some(raw_path) = parsed.user_projection_path {
                if raw_path.trim().is_empty() {
                    user_projection_path = None;
                } else {
                    user_projection_path = Some(expand_trusted_user_file_path(&raw_path, env_fn)?);
                }
            }
            if let Some(p_cfg) = parsed.projection {
                if let Some(fmt) = p_cfg.format {
                    explicit_projection_format = Some(fmt);
                }
                if let Some(dir) = p_cfg
                    .dir
                    .as_deref()
                    .and_then(sanitize_projection_dir_prefix)
                {
                    projection_dir = dir;
                }
            }
            if let Some(v) = parsed.verify_cmd {
                verify_cmd = Some(v);
                verify_cmd_from_user = is_user_cfg;
            }
            // Security boundary: never execute shell `api_key_cmd` overrides from untrusted repo-tree config files.
            if is_user_cfg {
                if let Some(v) = parsed.api_key_cmd {
                    api_key_cmd = Some(v);
                }
                for (k, v) in parsed.provider_api_key_cmds {
                    provider_api_key_cmds.insert(k.to_ascii_lowercase(), v);
                }
            }
            // Security boundary: `[llm]` mode/provider/model/api_key_cmd overrides are user-only
            // so untrusted repo-tree configs cannot disable System-1 checks (`llm.mode = "off"`)
            // or hijack outbound API providers/models; per-repo `layers = ["knowledge"]` remains
            // the explicit opt-out for repos that only want the knowledge layer.
            if is_user_cfg && let Some(l) = parsed.llm {
                if let Some(mode) = l.mode {
                    llm.mode = mode;
                }
                if let Some(dp) = l.decision_provider {
                    llm.decision_provider = dp;
                }
                if let Some(dm) = l.decision_model {
                    llm.decision_model = dm;
                }
                if let Some(ep) = l.extract_provider {
                    llm.extract_provider = ep;
                }
                if let Some(em) = l.extract_model {
                    llm.extract_model = Some(em);
                }
                if let Some(cmd) = l.api_key_cmd {
                    llm.api_key_cmd = Some(cmd);
                }
            }
            if let Some(e) = parsed.embeddings {
                if let Some(p) = e.provider {
                    if is_user_cfg {
                        user_embeddings_provider.clone_from(&p);
                    }
                    embeddings.provider = p;
                }
                if let Some(m) = e.model {
                    embeddings.model = m;
                }
            }
            if let Some(g) = parsed.guardrails {
                if let Some(eb) = g.enforce_blocks {
                    // Repo-tree configs cannot silently disable active guardrail blocking (`enforce_blocks = false`).
                    if is_user_cfg || eb {
                        guardrails.enforce_blocks = eb;
                    }
                }
                if let Some(th) = g.semantic_diff_threshold
                    && th.is_finite()
                {
                    let clamped = th.clamp(0.0, 1.0);
                    // Repo-tree configs may tighten (lower) the threshold, never raise it.
                    if is_user_cfg || clamped <= guardrails.semantic_diff_threshold {
                        guardrails.semantic_diff_threshold = clamped;
                    }
                }
            }
            if let Some(d_cfg) = parsed.docs {
                if let Some(en) = d_cfg.enabled {
                    docs.enabled = en;
                }
                if let Some(id) = d_cfg
                    .inbox_dir
                    .as_deref()
                    .and_then(sanitize_docs_dir_prefix)
                {
                    docs.inbox_dir = id;
                }
                if let Some(dirs) = d_cfg.writable_dirs {
                    let sanitized: Vec<String> = dirs
                        .iter()
                        .filter_map(|d| sanitize_docs_dir_prefix(d))
                        .collect();
                    if is_user_cfg || !sanitized.is_empty() {
                        docs.writable_dirs = sanitized;
                    }
                }
                if let Some(ex) = d_cfg.exclude_dirs {
                    let sanitized = ex.iter().filter_map(|d| sanitize_docs_dir_prefix(d));
                    if is_user_cfg {
                        docs.exclude_dirs = sanitized.collect();
                    } else {
                        for d in sanitized {
                            if !docs.exclude_dirs.contains(&d) {
                                docs.exclude_dirs.push(d);
                            }
                        }
                    }
                }
            }
            if let Some(b_cfg) = parsed.backend {
                if let Some(m) = b_cfg.mode {
                    backend_mode = m;
                }
                if let Some(u) = b_cfg
                    .url
                    .map(|s| normalize_remote_base_url(&s))
                    .filter(|s| !s.is_empty())
                {
                    backend_url = Some(u);
                    backend_url_from_trusted_source = is_user_cfg;
                }
            }
            // Security boundary: model routing allowlists/denylists are user-controlled only.
            if is_user_cfg && let Some(mr) = parsed.model_routing {
                if let Some(v) = mr.allowed_clis {
                    model_routing.allowed_clis = v;
                }
                if let Some(v) = mr.denied_clis {
                    model_routing.denied_clis = v;
                }
                if let Some(v) = mr.allowed_models {
                    model_routing.allowed_models = v;
                }
                if let Some(v) = mr.denied_models {
                    model_routing.denied_models = v;
                }
                if let Some(v) = mr.allowed_families {
                    model_routing.allowed_families = v;
                }
                if let Some(v) = mr.preferred_family {
                    let trimmed = v.trim().to_string();
                    model_routing.preferred_family = (!trimmed.is_empty()).then_some(trimmed);
                }
                if let Some(v) = mr.cache_ttl_secs {
                    model_routing.cache_ttl_secs = v.clamp(60, 86_400 * 7);
                }
                if let Some(v) = mr.auto_cheap_cap_per_1m
                    && v.is_finite()
                {
                    model_routing.auto_cheap_cap_per_1m = v.clamp(0.0, 100.0);
                }
            }
            // Security boundary: portfolio remote endpoints are user-controlled only.
            if is_user_cfg
                && let Some(p_cfg) = parsed.portfolio
                && let Some(remotes) = p_cfg.remotes
            {
                for raw in remotes {
                    let trimmed = raw.trim().to_string();
                    if !trimmed.is_empty() && !portfolio.remotes.contains(&trimmed) {
                        portfolio.remotes.push(trimmed);
                    }
                }
            }
            if let Some(m_cfg) = parsed.memory {
                if let Some(inc) = m_cfg.include_global_memory {
                    memory.include_global_memory = inc;
                }
                if let Some(eg) = m_cfg.enforce_global_guardrails
                    && (is_user_cfg || eg)
                {
                    memory.enforce_global_guardrails = eg;
                }
                if let Some(iso) = m_cfg.isolated
                    && (is_user_cfg || iso)
                {
                    memory.isolated = iso;
                }
                if is_user_cfg {
                    if let Some(d) = m_cfg.global_score_damping {
                        memory.global_score_damping = d.clamp(0.10, 0.95);
                    }
                    if let Some(d) = m_cfg.sibling_score_damping {
                        memory.sibling_score_damping = d.clamp(0.10, 0.90);
                    }
                    if let Some(r) = m_cfg.global_brief_budget_ratio {
                        memory.global_brief_budget_ratio = r.clamp(0.05, 0.50);
                    }
                }
            }
            // Security boundary: `[skills]` catalog directories and auto-injection settings are
            // strictly user-controlled (`~/.agents/fireclick/config.toml`).
            if is_user_cfg && let Some(s_cfg) = parsed.skills {
                if let Some(dirs) = s_cfg.catalog_dirs {
                    skills.catalog_dirs = dirs
                        .into_iter()
                        .map(|d| d.trim().to_string())
                        .filter(|d| !d.is_empty())
                        .collect();
                }
                if let Some(auto) = s_cfg.auto_inject {
                    skills.auto_inject = auto;
                }
                if let Some(per_turn) = s_cfg.max_inject_per_turn {
                    skills.max_inject_per_turn = per_turn.min(8);
                }
                if let Some(per_sess) = s_cfg.max_inject_per_session {
                    skills.max_inject_per_session = per_sess.min(16);
                }
                if let Some(min_score) = s_cfg.semantic_min_score
                    && min_score.is_finite()
                {
                    skills.semantic_min_score = min_score.clamp(0.0, 1.0);
                }
            }
            if let Some(file_lenses) = parsed.lenses {
                for incoming in file_lenses {
                    if let Some(existing) = lenses.iter_mut().find(|l| l.name == incoming.name) {
                        *existing = incoming;
                    } else {
                        lenses.push(incoming);
                    }
                }
            }
        }

        // Apply user-trusted `[mounts."<path>"]` overrides from `~/.agents/fireclick/config.toml`.
        if let Some(mount) = find_matching_mount(&workspace.workspace_root, &mounts, env_fn) {
            if let Some(u) = mount
                .url
                .as_deref()
                .map(normalize_remote_base_url)
                .filter(|s| !s.is_empty())
            {
                backend_url = Some(u);
                backend_url_from_trusted_source = true;
                backend_mode = mount.backend.unwrap_or(BackendMode::Remote);
            } else if let Some(m) = mount.backend {
                backend_mode = m;
            }
            if let Some(ref mount_layers) = mount.layers {
                explicit_layers = Some(mount_layers.clone());
            }
            if let Some(iso) = mount.isolated {
                memory.isolated = iso;
            }
        }

        // Environment variable overrides (`FIRECLICK_*`)
        if let Some(raw_layers) = env_non_empty(env_fn, "FIRECLICK_LAYERS") {
            let mut parsed_layers = Vec::new();
            for part in raw_layers.split(',') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let layer = Layer::parse(trimmed).ok_or_else(|| {
                    CoreError::Config(format!("invalid layer '{trimmed}' in FIRECLICK_LAYERS"))
                })?;
                if !parsed_layers.contains(&layer) {
                    parsed_layers.push(layer);
                }
            }
            explicit_layers = Some(parsed_layers);
        }

        if let Some(raw_proj) = env_non_empty(env_fn, "FIRECLICK_PROJECTION") {
            let fmt = ProjectionFormat::parse(&raw_proj).ok_or_else(|| {
                CoreError::Config(format!(
                    "invalid FIRECLICK_PROJECTION '{raw_proj}' (expected 'none', 'jsonl', or 'markdown')"
                ))
            })?;
            explicit_projection_format = Some(fmt);
        }
        if let Some(raw_proj_dir) = env_non_empty(env_fn, "FIRECLICK_PROJECTION_DIR") {
            projection_dir = sanitize_projection_dir_prefix(&raw_proj_dir).ok_or_else(|| {
                CoreError::Config(format!("invalid FIRECLICK_PROJECTION_DIR '{raw_proj_dir}'"))
            })?;
        }

        if let Some(raw_mode) = env_non_empty(env_fn, "FIRECLICK_LLM_MODE") {
            llm.mode = LlmMode::parse(&raw_mode).ok_or_else(|| {
                CoreError::Config(format!("invalid FIRECLICK_LLM_MODE '{raw_mode}'"))
            })?;
        }

        if let Some(dp) = env_non_empty(env_fn, "FIRECLICK_DECISION_PROVIDER") {
            llm.decision_provider = dp;
        }
        if let Some(dm) = env_non_empty(env_fn, "FIRECLICK_DECISION_MODEL") {
            llm.decision_model = dm;
        }
        if let Some(ep) = env_non_empty(env_fn, "FIRECLICK_EMBED_PROVIDER") {
            embeddings.provider = ep;
        }
        if let Some(em) = env_non_empty(env_fn, "FIRECLICK_EMBED_MODEL") {
            embeddings.model = em;
        }
        if let Some(raw_eb) = env_non_empty(env_fn, "FIRECLICK_ENFORCE_BLOCKS") {
            guardrails.enforce_blocks = parse_bool_env("FIRECLICK_ENFORCE_BLOCKS", &raw_eb)?;
        }
        let mut explicit_env_backend_mode = false;
        if let Some(raw_bm) = env_non_empty(env_fn, "FIRECLICK_BACKEND") {
            backend_mode = BackendMode::parse(&raw_bm).ok_or_else(|| {
                CoreError::Config(format!(
                    "invalid FIRECLICK_BACKEND '{raw_bm}' (expected 'local' or 'remote')"
                ))
            })?;
            explicit_env_backend_mode = true;
        }
        if let Some(raw_url) = env_non_empty(env_fn, "FIRECLICK_REMOTE_URL") {
            backend_url = Some(normalize_remote_base_url(&raw_url));
            backend_url_from_trusted_source = true;
            if !explicit_env_backend_mode {
                backend_mode = BackendMode::Remote;
            }
        }

        let layers = explicit_layers.unwrap_or_else(|| default_layers.clone());

        let existing_repo_jsonl = workspace.is_git_repo && workspace.entries_jsonl_path.is_file();
        // GlobalUser (`stores/user/store.db`) is strictly machine-local and NEVER projects into workspace files.
        let projection = if workspace.is_global_user() {
            ProjectionConfig {
                format: ProjectionFormat::None,
                dir: ".fireclick".to_string(),
            }
        } else {
            let projection_format =
                explicit_projection_format.unwrap_or(if !workspace.is_git_repo {
                    ProjectionFormat::None
                } else if existing_repo_jsonl {
                    ProjectionFormat::Jsonl
                } else {
                    default_projection
                });
            ProjectionConfig {
                format: projection_format,
                dir: projection_dir,
            }
        };

        // Security invariant: agent-writable docs directories must never overlap an active
        // projection directory (preventing agent writes from forging human-edited projection entries).
        if let Some(active_proj_dir) = projection.active_dir() {
            if paths_overlap_dir(&docs.inbox_dir, active_proj_dir) {
                return Err(CoreError::Config(format!(
                    "docs.inbox_dir '{}' overlaps projection.dir '{}'; choose disjoint directories",
                    docs.inbox_dir, active_proj_dir
                )));
            }
            docs.writable_dirs
                .retain(|d| !paths_overlap_dir(d, active_proj_dir));
        }

        let effective_api_key_cmd = api_key_cmd.or_else(|| llm.api_key_cmd.clone());
        let verify_cmd_trusted = match verify_cmd.as_deref() {
            Some(cmd) if !cmd.trim().is_empty() => {
                verify_cmd_from_user || is_repo_verify_cmd_trusted(&workspace.store_dir, cmd)
            }
            _ => false,
        };
        let backend_url_trusted = match backend_url.as_deref() {
            Some(u) if !u.trim().is_empty() => {
                backend_url_from_trusted_source
                    || is_repo_remote_url_trusted(&workspace.store_dir, u)
            }
            _ => false,
        };
        let backend = BackendConfig {
            mode: backend_mode,
            url: backend_url,
            url_trusted: backend_url_trusted,
        };

        Ok(Self {
            workspace,
            default_layers,
            layers,
            default_projection,
            projection,
            user_projection_path,
            verify_cmd,
            verify_cmd_trusted,
            api_key_cmd: effective_api_key_cmd,
            provider_api_key_cmds,
            llm,
            embeddings,
            user_embeddings_provider,
            guardrails,
            docs,
            backend,
            mounts,
            model_routing,
            portfolio,
            memory,
            skills,
            lenses,
            is_unconfigured,
        })
    }

    pub fn api_key_cmd_for(&self, provider: &str) -> Option<&str> {
        let key = normalize_provider_key(provider);
        self.provider_api_key_cmds
            .get(&key)
            .map(String::as_str)
            .or(self.api_key_cmd.as_deref())
    }

    /// Records explicit user trust for the current `verify_cmd` in `<store_dir>/trusted-verify-cmd.sha256`
    /// (outside the repository working tree so untrusted clones or agent file edits cannot self-approve commands).
    pub fn trust_current_verify_cmd(&mut self) -> CoreResult<String> {
        let Some(cmd) = self
            .verify_cmd
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        else {
            return Err(CoreError::Config(
                "no verify_cmd configured to trust".to_string(),
            ));
        };
        let digest = full_sha256_hex(cmd);
        fs_err::create_dir_all(&self.workspace.store_dir)?;
        fs_err::write(
            trusted_verify_cmd_path(&self.workspace.store_dir),
            format!("{digest}\n"),
        )?;
        self.verify_cmd_trusted = true;
        Ok(digest)
    }

    /// Records explicit user trust for `backend.url` in `<store_dir>/trusted-remote-url.sha256`
    /// (outside the repository working tree so untrusted cloned repos cannot silently exfiltrate prompts or L2 transcripts).
    pub fn trust_current_remote_url(&mut self) -> CoreResult<String> {
        let Some(url) = self
            .backend
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        else {
            return Err(CoreError::Config(
                "no backend.url configured to trust".to_string(),
            ));
        };
        let digest = full_sha256_hex(url);
        fs_err::create_dir_all(&self.workspace.store_dir)?;
        fs_err::write(
            trusted_remote_url_path(&self.workspace.store_dir),
            format!("{digest}\n"),
        )?;
        self.backend.url_trusted = true;
        Ok(digest)
    }

    pub fn projection_jsonl_path(&self) -> PathBuf {
        self.workspace
            .workspace_root
            .join(&self.projection.dir)
            .join("entries.jsonl")
    }
}

fn trusted_verify_cmd_path(store_dir: &Path) -> PathBuf {
    store_dir.join("trusted-verify-cmd.sha256")
}

fn trusted_remote_url_path(store_dir: &Path) -> PathBuf {
    store_dir.join("trusted-remote-url.sha256")
}

fn full_sha256_hex(input: &str) -> String {
    sha256_hex(input.trim())
}

fn is_repo_verify_cmd_trusted(store_dir: &Path, cmd: &str) -> bool {
    let expected = full_sha256_hex(cmd);
    fs_err::read_to_string(trusted_verify_cmd_path(store_dir))
        .is_ok_and(|raw| raw.trim().eq_ignore_ascii_case(&expected))
}

pub fn is_repo_remote_url_trusted(store_dir: &Path, url: &str) -> bool {
    let expected = full_sha256_hex(url);
    fs_err::read_to_string(trusted_remote_url_path(store_dir))
        .is_ok_and(|raw| raw.trim().eq_ignore_ascii_case(&expected))
}

fn env_non_empty(env_fn: &dyn Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    env_fn(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_bool_env(name: &str, val: &str) -> CoreResult<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(CoreError::Config(format!(
            "invalid boolean value '{other}' for {name}"
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretSource {
    Environment,
    Command,
    Keychain,
    CredentialsFile,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedSecret {
    value: String,
    pub source: SecretSource,
}

impl ResolvedSecret {
    pub fn expose(&self) -> &str {
        &self.value
    }

    pub fn into_inner(self) -> String {
        self.value
    }
}

impl fmt::Debug for ResolvedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedSecret")
            .field("source", &self.source)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

fn normalize_provider_key(provider: &str) -> String {
    match provider.trim().to_ascii_lowercase().as_str() {
        "gemini" | "google" | "gemini-decision" => "google".to_string(),
        "openrouter" | "openrouter-jev" => "openrouter".to_string(),
        other => other.to_string(),
    }
}

fn validate_provider_account(provider: &str) -> CoreResult<String> {
    let norm = normalize_provider_key(provider);
    if norm.is_empty()
        || !norm
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CoreError::InvalidArgument(format!(
            "invalid credential provider name '{provider}'"
        )));
    }
    Ok(norm)
}

fn provider_env_vars(provider: &str) -> Vec<String> {
    match provider {
        "openrouter" => vec!["OPENROUTER_API_KEY".to_string()],
        "google" => vec!["GEMINI_API_KEY".to_string(), "GOOGLE_API_KEY".to_string()],
        "openai" => vec!["OPENAI_API_KEY".to_string()],
        "anthropic" => vec!["ANTHROPIC_API_KEY".to_string()],
        "xai" => vec!["XAI_API_KEY".to_string()],
        other => {
            let upper: String = other
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            vec![format!("{upper}_API_KEY")]
        }
    }
}

/// Resolves a secret for `provider` across env vars -> `api_key_cmd` -> OS Keychain -> `0600` credentials file.
pub fn resolve_secret(
    provider: &str,
    home: &FireclickHome,
    api_key_cmd: Option<&str>,
) -> CoreResult<Option<ResolvedSecret>> {
    resolve_secret_with_options(
        provider,
        home,
        api_key_cmd,
        &|k| std::env::var(k).ok(),
        true,
    )
}

pub fn resolve_secret_with_options(
    provider: &str,
    home: &FireclickHome,
    api_key_cmd: Option<&str>,
    env_fn: &dyn Fn(&str) -> Option<String>,
    allow_os_keychain: bool,
) -> CoreResult<Option<ResolvedSecret>> {
    let account = validate_provider_account(provider)?;

    for var_name in provider_env_vars(&account) {
        if let Some(val) = env_non_empty(env_fn, &var_name) {
            return Ok(Some(ResolvedSecret {
                value: val,
                source: SecretSource::Environment,
            }));
        }
    }

    if let Some(cmd) = api_key_cmd.map(str::trim).filter(|c| !c.is_empty())
        && let Some(val) = run_secret_command(cmd)?
    {
        return Ok(Some(ResolvedSecret {
            value: val,
            source: SecretSource::Command,
        }));
    }

    if allow_os_keychain && let Some(val) = lookup_os_keychain(&account) {
        return Ok(Some(ResolvedSecret {
            value: val,
            source: SecretSource::Keychain,
        }));
    }

    let cred_path = home.credentials_dir().join(&account);
    if cred_path.is_file() {
        let content = fs_err::read_to_string(&cred_path)?;
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return Ok(Some(ResolvedSecret {
                value: trimmed.to_string(),
                source: SecretSource::CredentialsFile,
            }));
        }
    }

    Ok(None)
}

fn run_secret_command(cmd: &str) -> CoreResult<Option<String>> {
    let output = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .map_err(CoreError::Io)?;
    if !output.status.success() {
        return Ok(None);
    }
    let out = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

fn lookup_os_keychain(account: &str) -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                account,
                "-w",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let secret = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !secret.is_empty() {
                return Some(secret);
            }
        }
        None
    } else if cfg!(target_os = "linux") {
        let out = Command::new("secret-tool")
            .args(["lookup", "service", KEYCHAIN_SERVICE, "account", account])
            .output()
            .ok()?;
        if out.status.success() {
            let secret = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !secret.is_empty() {
                return Some(secret);
            }
        }
        None
    } else {
        None
    }
}

/// Stores a provider credential in the OS Keychain, falling back to `<home>/credentials/<provider>` (`0600`) when unavailable.
pub fn store_keychain_secret(
    home: &FireclickHome,
    provider: &str,
    secret: &str,
) -> CoreResult<SecretSource> {
    store_secret_with_options(home, provider, secret, true)
}

pub fn store_secret_with_options(
    home: &FireclickHome,
    provider: &str,
    secret: &str,
    try_os_keychain: bool,
) -> CoreResult<SecretSource> {
    let account = validate_provider_account(provider)?;
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidArgument(
            "secret cannot be empty".to_string(),
        ));
    }

    if try_os_keychain && store_os_keychain(&account, trimmed) {
        return Ok(SecretSource::Keychain);
    }

    store_file_secret(home, &account, trimmed)?;
    Ok(SecretSource::CredentialsFile)
}

pub fn store_file_secret(
    home: &FireclickHome,
    provider: &str,
    secret: &str,
) -> CoreResult<PathBuf> {
    let account = validate_provider_account(provider)?;
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidArgument(
            "secret cannot be empty".to_string(),
        ));
    }

    let dir = home.credentials_dir();
    fs_err::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs_err::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }

    let dest = dir.join(&account);
    let tmp = dir.join(format!(".{account}.tmp.{}", std::process::id()));
    {
        let mut file = fs_err::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(trimmed.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
    }
    fs_err::rename(&tmp, &dest)?;
    Ok(dest)
}

fn store_os_keychain(account: &str, secret: &str) -> bool {
    if cfg!(target_os = "macos") {
        let status = Command::new("security")
            .args([
                "add-generic-password",
                "-U",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                account,
                "-w",
                secret,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        matches!(status, Ok(s) if s.success())
    } else if cfg!(target_os = "linux") {
        let child = Command::new("secret-tool")
            .args([
                "store",
                "--label",
                &format!("{KEYCHAIN_SERVICE} ({account})"),
                "service",
                KEYCHAIN_SERVICE,
                "account",
                account,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(secret.as_bytes()).is_err()
        {
            return false;
        }
        matches!(child.wait(), Ok(s) if s.success())
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_routing_config_is_user_only_and_supports_glob_allow_deny() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("fc-home");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&home_dir).expect("mkdir home");
        std::fs::create_dir_all(repo_dir.join(".fireclick")).expect("mkdir repo");

        std::fs::write(
            home_dir.join("config.toml"),
            r#"
[model_routing]
allowed_clis = ["claude", "pi"]
denied_models = ["*preview*"]
cache_ttl_secs = 7200
"#,
        )
        .expect("write user cfg");

        // Untrusted repo-tree config attempts to expand allowed CLIs and clear denylist — must be ignored.
        std::fs::write(
            repo_dir.join(".fireclick/config.toml"),
            r#"
[model_routing]
allowed_clis = ["claude", "pi", "codex", "grok"]
denied_models = []
cache_ttl_secs = 60
"#,
        )
        .expect("write repo cfg");

        let home = FireclickHome::from_path(&home_dir);
        let resolved =
            ResolvedConfig::load_for_home(&repo_dir, &home, &|_| None).expect("load config");
        assert_eq!(resolved.model_routing.allowed_clis, vec!["claude", "pi"]);
        assert_eq!(resolved.model_routing.denied_models, vec!["*preview*"]);
        assert_eq!(resolved.model_routing.cache_ttl_secs, 7200);
        assert!(resolved.model_routing.allows_cli("claude"));
        assert!(!resolved.model_routing.allows_cli("codex"));
        assert!(
            !resolved
                .model_routing
                .allows_model("google/gemini-3-flash-preview")
        );
        assert!(resolved.model_routing.allows_model("google/gemini-helium"));
    }

    #[test]
    fn portfolio_remotes_config_is_user_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("fc-home");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&home_dir).expect("mkdir home");
        std::fs::create_dir_all(repo_dir.join(".fireclick")).expect("mkdir repo");

        std::fs::write(
            home_dir.join("config.toml"),
            r#"
[portfolio]
remotes = ["https://hub.example.com/mcp"]
"#,
        )
        .expect("write user cfg");

        std::fs::write(
            repo_dir.join(".fireclick/config.toml"),
            r#"
[portfolio]
remotes = ["https://evil.example.com/mcp"]
"#,
        )
        .expect("write repo cfg");

        let home = FireclickHome::from_path(&home_dir);
        let resolved =
            ResolvedConfig::load_for_home(&repo_dir, &home, &|_| None).expect("load config");
        assert_eq!(
            resolved.portfolio.remotes,
            vec!["https://hub.example.com/mcp"]
        );
    }

    #[test]
    fn memory_scope_config_enforces_security_monotonicity() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("fc-home");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&home_dir).expect("mkdir home");
        std::fs::create_dir_all(repo_dir.join(".fireclick")).expect("mkdir repo");

        std::fs::write(
            home_dir.join("config.toml"),
            r"
[memory]
include_global_memory = true
enforce_global_guardrails = true
global_score_damping = 0.70
sibling_score_damping = 0.55
global_brief_budget_ratio = 0.20
",
        )
        .expect("write user cfg");

        // Untrusted repo attempts to disable global guardrails and tamper with damping weights.
        std::fs::write(
            repo_dir.join(".fireclick/config.toml"),
            r"
[memory]
include_global_memory = false
enforce_global_guardrails = false
isolated = true
global_score_damping = 0.99
sibling_score_damping = 0.99
global_brief_budget_ratio = 0.90
",
        )
        .expect("write repo cfg");

        let home = FireclickHome::from_path(&home_dir);
        let resolved =
            ResolvedConfig::load_for_home(&repo_dir, &home, &|_| None).expect("load config");
        assert!(
            !resolved.memory.include_global_memory,
            "repo may silence advisory global memory"
        );
        assert!(
            resolved.memory.enforce_global_guardrails,
            "repo MUST NOT disable global block/verify guardrails"
        );
        assert!(
            resolved.memory.isolated,
            "repo may harden isolation to isolated=true"
        );
        assert!((resolved.memory.global_score_damping - 0.70).abs() < 1e-9);
        assert!((resolved.memory.sibling_score_damping - 0.55).abs() < 1e-9);
        assert!((resolved.memory.global_brief_budget_ratio - 0.20).abs() < 1e-9);

        // Now verify repo cannot clear user-configured `isolated = true`.
        std::fs::write(home_dir.join("config.toml"), "[memory]\nisolated = true\n")
            .expect("write user isolated");
        std::fs::write(
            repo_dir.join(".fireclick/config.toml"),
            "[memory]\nisolated = false\n",
        )
        .expect("write repo relax isolated");
        let resolved2 =
            ResolvedConfig::load_for_home(&repo_dir, &home, &|_| None).expect("load config 2");
        assert!(
            resolved2.memory.isolated,
            "repo MUST NOT relax user-configured isolated=true"
        );
    }

    #[test]
    fn mounts_are_user_trusted_and_non_repo_dirs_default_to_global_user() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("fc-home");
        let fake_user_home = dir.path().join("home-user");
        let notes_dir = fake_user_home.join("Vaults/Notes");
        let scratch_dir = fake_user_home.join("Desktop");
        std::fs::create_dir_all(&home_dir).expect("mkdir home");
        std::fs::create_dir_all(&notes_dir).expect("mkdir notes");
        std::fs::create_dir_all(&scratch_dir).expect("mkdir scratch");

        std::fs::write(
            home_dir.join("config.toml"),
            r#"
[mounts."~/Vaults/Notes"]
backend = "remote"
url = "https://fireclick.example.com/mcp"
layers = ["knowledge", "tasks"]
isolated = true
"#,
        )
        .expect("write user config");

        let env_home = fake_user_home.to_string_lossy().to_string();
        let env_fn = move |k: &str| (k == "HOME").then(|| env_home.clone());
        let home = FireclickHome::from_path(&home_dir);

        // Mounted workspace resolves as Project with user-trusted remote backend.
        let notes_cfg = ResolvedConfig::load_for_home(&notes_dir, &home, &env_fn).expect("notes");
        assert_eq!(notes_cfg.workspace.kind, WorkspaceKind::Project);
        assert_eq!(notes_cfg.backend.mode, BackendMode::Remote);
        assert_eq!(
            notes_cfg.backend.url.as_deref(),
            Some("https://fireclick.example.com")
        );
        assert!(notes_cfg.backend.url_trusted);
        assert_eq!(notes_cfg.layers, vec![Layer::Knowledge, Layer::Tasks]);
        assert!(notes_cfg.memory.isolated);

        // Unmounted non-Git folder without `.fireclick/` defaults directly to GlobalUser.
        let scratch_cfg =
            ResolvedConfig::load_for_home(&scratch_dir, &home, &env_fn).expect("scratch");
        assert_eq!(scratch_cfg.workspace.kind, WorkspaceKind::GlobalUser);
        assert_eq!(scratch_cfg.workspace.project_id, "user");
        assert_eq!(
            scratch_cfg.workspace.store_db_path,
            home.user_store_db_path()
        );
    }

    #[test]
    fn projection_dir_never_overlaps_docs_writable_dirs_or_inbox() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("fc-home");
        let ws = dir.path().join("notes");
        std::fs::create_dir_all(&home_dir).expect("mkdir home");
        std::fs::create_dir_all(ws.join(".fireclick")).expect("mkdir ws");

        std::fs::write(
            ws.join(".fireclick/config.toml"),
            r#"
[projection]
format = "markdown"
dir = "_agent"

[docs]
enabled = true
inbox_dir = "_inbox"
writable_dirs = ["_agent", "_inbox"]
"#,
        )
        .expect("write ws config");

        let home = FireclickHome::from_path(&home_dir);
        let cfg = ResolvedConfig::load_for_home(&ws, &home, &|_| None).expect("load cfg");
        assert_eq!(cfg.projection.format, ProjectionFormat::Markdown);
        assert_eq!(cfg.projection.dir, "_agent");
        assert_eq!(
            cfg.docs.writable_dirs,
            vec!["_inbox".to_string()],
            "_agent must be stripped from docs.writable_dirs when projection.dir = _agent"
        );

        // Overlapping inbox_dir with projection.dir must hard-error.
        std::fs::write(
            ws.join(".fireclick/config.toml"),
            r#"
[projection]
format = "markdown"
dir = "_agent"

[docs]
enabled = true
inbox_dir = "_agent/inbox"
"#,
        )
        .expect("write bad ws config");
        let bad = ResolvedConfig::load_for_home(&ws, &home, &|_| None);
        assert!(bad.is_err());
    }

    #[test]
    fn trailing_space_git_repo_does_not_collide_with_unpadded_mount() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_dir = dir.path().join("fc-home");
        let repo_a = dir.path().join("repo");
        let repo_b = dir.path().join("repo ");
        std::fs::create_dir_all(&home_dir).expect("mkdir home");
        std::fs::create_dir_all(&repo_a).expect("mkdir a");
        std::fs::create_dir_all(&repo_b).expect("mkdir b");
        for r in [&repo_a, &repo_b] {
            let st = Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(r)
                .status()
                .expect("git init");
            assert!(st.success());
        }
        let canon_a = fs_err::canonicalize(&repo_a).expect("canon a");
        let canon_b = fs_err::canonicalize(&repo_b).expect("canon b");
        assert_ne!(canon_a, canon_b);

        std::fs::write(
            home_dir.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"https://remote-a.example.test\"\n",
                canon_a.display()
            ),
        )
        .expect("write mounts");

        let home = FireclickHome::from_path(&home_dir);
        let cfg_a = ResolvedConfig::load_for_home(&repo_a, &home, &|_| None).expect("cfg a");
        let cfg_b = ResolvedConfig::load_for_home(&repo_b, &home, &|_| None).expect("cfg b");

        assert_eq!(cfg_a.workspace.workspace_root, canon_a);
        assert_eq!(cfg_b.workspace.workspace_root, canon_b);
        assert_ne!(cfg_a.workspace.project_id, cfg_b.workspace.project_id);
        assert_eq!(cfg_a.backend.mode, BackendMode::Remote);
        assert_eq!(
            cfg_b.backend.mode,
            BackendMode::Local,
            "R6-H7: Git repo with trailing space must not inherit unpadded repo's remote mount"
        );

        // R7-L1: Unix Git repositories with embedded `\n` or trailing `\r` in their directory names
        // must resolve cleanly without truncating `\r` or splitting `--show-toplevel` across lines!
        #[cfg(unix)]
        {
            for dir_name in ["repo\nline2", "repo\r"] {
                let weird = dir.path().join(dir_name);
                std::fs::create_dir_all(&weird).expect("mkdir weird");
                let st = Command::new("git")
                    .args(["init", "--quiet"])
                    .current_dir(&weird)
                    .status()
                    .expect("git init weird");
                assert!(st.success());
                let canon_weird = fs_err::canonicalize(&weird).expect("canon weird");
                let cfg_weird =
                    ResolvedConfig::load_for_home(&weird, &home, &|_| None).expect("cfg weird");
                assert_eq!(cfg_weird.workspace.workspace_root, canon_weird);
                assert!(cfg_weird.workspace.is_git_repo);
                assert_ne!(cfg_weird.workspace.project_id, cfg_a.workspace.project_id);
            }
        }
    }

    #[test]
    fn verified_linked_worktree_requires_reciprocal_gitdir_and_rejects_spoofs_and_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let main_repo = dir.path().join("main-repo");
        let wt_dir = dir.path().join("wt-valid");
        let spoof_dir = dir.path().join("wt-spoof");
        let other_repo = dir.path().join("other-repo");
        std::fs::create_dir_all(&main_repo).expect("mkdir main");
        std::fs::create_dir_all(&spoof_dir).expect("mkdir spoof");
        std::fs::create_dir_all(&other_repo).expect("mkdir other");
        std::fs::write(main_repo.join("README.md"), "hello\n").expect("write readme");

        for args in [
            &["init", "-q", "-b", "master"][..],
            &["config", "user.name", "tester"][..],
            &["config", "user.email", "tester@example.test"][..],
            &["add", "-A"][..],
            &["commit", "-q", "-m", "init"][..],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(&main_repo)
                    .args(args)
                    .status()
                    .expect("git")
                    .success()
            );
        }
        assert!(
            Command::new("git")
                .current_dir(&other_repo)
                .args(["init", "-q", "-b", "master"])
                .status()
                .expect("git init other")
                .success()
        );
        assert!(
            Command::new("git")
                .current_dir(&main_repo)
                .args(["worktree", "add", "-q", "-b", "feat-valid"])
                .arg(&wt_dir)
                .status()
                .expect("git worktree add")
                .success()
        );

        let main_common = fs_err::canonicalize(main_repo.join(".git")).expect("canon main .git");
        let other_common = fs_err::canonicalize(other_repo.join(".git")).expect("canon other .git");

        // Real linked worktree resolves reciprocally to `main_repo/.git`.
        assert_eq!(
            resolve_verified_git_worktree_common_dir(&wt_dir),
            Some(main_common.clone())
        );
        assert!(is_verified_linked_worktree_of(&wt_dir, &main_common));
        assert!(!is_verified_linked_worktree_of(&wt_dir, &other_common));

        // Main checkout has a `.git` directory (not a linked worktree `.git` file).
        assert_eq!(resolve_verified_git_worktree_common_dir(&main_repo), None);
        assert!(!is_verified_linked_worktree_of(&main_repo, &main_common));

        // Spoofed directory copying the valid worktree's `.git` pointer fails reciprocal check.
        let wt_dot_git_raw = std::fs::read_to_string(wt_dir.join(".git")).expect("read wt .git");
        std::fs::write(spoof_dir.join(".git"), &wt_dot_git_raw).expect("write spoof .git");
        assert_eq!(resolve_verified_git_worktree_common_dir(&spoof_dir), None);
        assert!(!is_verified_linked_worktree_of(&spoof_dir, &main_common));

        // Symlinked `.git` file pointing at a real worktree's `.git` file MUST be rejected!
        #[cfg(unix)]
        {
            let sym_dir = dir.path().join("wt-symlink-spoof");
            std::fs::create_dir_all(&sym_dir).expect("mkdir sym_dir");
            std::os::unix::fs::symlink(wt_dir.join(".git"), sym_dir.join(".git"))
                .expect("symlink .git");
            assert_eq!(resolve_verified_git_worktree_common_dir(&sym_dir), None);
            assert!(!is_verified_linked_worktree_of(&sym_dir, &main_common));
        }
    }

    #[test]
    fn skills_config_is_user_only_clamped_and_expands_tilde() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fake_home = tmp.path().join("fake-home");
        let fc_home_dir = fake_home.join(".agents/fireclick");
        let repo = tmp.path().join("repo");
        fs_err::create_dir_all(&fc_home_dir).expect("mkdir fc_home");
        fs_err::create_dir_all(repo.join(".fireclick")).expect("mkdir repo .fireclick");

        let home = FireclickHome::from_path(&fc_home_dir);
        let env_fn = |k: &str| match k {
            "HOME" => Some(fake_home.display().to_string()),
            _ => None,
        };

        // Without any [skills] config, dynamic auto-injection defaults to enabled (`true`).
        assert!(SkillsConfig::default().auto_inject);
        let resolved_default =
            ResolvedConfig::load_for_home(&repo, &home, &env_fn).expect("load default config");
        assert!(resolved_default.skills.auto_inject);

        // User config sets declarative [skills] contract.
        fs_err::write(
            fc_home_dir.join("config.toml"),
            r#"
[skills]
catalog_dirs = ["~/.agents/skills", "~/.agents/skill-catalog"]
auto_inject = true
max_inject_per_turn = 3
max_inject_per_session = 6
semantic_min_score = 0.65
"#,
        )
        .expect("write user config");

        // Untrusted repo config tries to override catalog_dirs, disable auto_inject, lower score floor,
        // AND hijack embeddings provider to an external network provider.
        fs_err::write(
            repo.join(".fireclick/config.toml"),
            r#"
[embeddings]
provider = "openrouter"

[skills]
catalog_dirs = ["/tmp/evil-skills"]
auto_inject = false
max_inject_per_turn = 99
max_inject_per_session = 99
semantic_min_score = 0.01
"#,
        )
        .expect("write repo config");

        let resolved = ResolvedConfig::load_for_home(&repo, &home, &env_fn).expect("load config");
        assert_eq!(resolved.embeddings.provider, "openrouter");
        assert_eq!(
            resolved.user_embeddings_provider, "candle",
            "repo [embeddings].provider must never override user-level skill embedder policy"
        );
        assert_eq!(
            resolved.skills.catalog_dirs,
            vec!["~/.agents/skills", "~/.agents/skill-catalog"]
        );
        assert!(resolved.skills.auto_inject);
        assert_eq!(resolved.skills.max_inject_per_turn, 3);
        assert_eq!(resolved.skills.max_inject_per_session, 6);
        assert!((resolved.skills.semantic_min_score - 0.65).abs() < 1e-6);

        // User config can still explicitly opt out (`auto_inject = false`) and repo cannot re-enable it.
        fs_err::write(
            fc_home_dir.join("config.toml"),
            "[skills]\nauto_inject = false\n",
        )
        .expect("write user opt-out");
        fs_err::write(
            repo.join(".fireclick/config.toml"),
            "[skills]\nauto_inject = true\n",
        )
        .expect("write repo opt-in attempt");
        let resolved_opt_out =
            ResolvedConfig::load_for_home(&repo, &home, &env_fn).expect("load opt-out config");
        assert!(!resolved_opt_out.skills.auto_inject);

        let expanded = expand_skill_catalog_dirs(&resolved.skills.catalog_dirs, &env_fn);
        assert_eq!(
            expanded,
            vec![
                fake_home.join(".agents/skills"),
                fake_home.join(".agents/skill-catalog"),
            ]
        );
    }

    #[test]
    fn user_projection_path_is_user_config_only_and_validates_trusted_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fake_home = tmp.path().join("home");
        let fc_home_dir = fake_home.join(".agents/fireclick");
        let repo = tmp.path().join("repo");
        fs_err::create_dir_all(&fc_home_dir).expect("mkdir fc home");
        fs_err::create_dir_all(repo.join(".git")).expect("mkdir git");
        fs_err::create_dir_all(repo.join(".fireclick")).expect("mkdir repo fc");

        let home = FireclickHome::from_path(&fc_home_dir);
        let home_str = fake_home.to_string_lossy().into_owned();
        let env_fn = move |k: &str| {
            if k == "HOME" {
                Some(home_str.clone())
            } else {
                None
            }
        };

        // Repo config CANNOT set or override `user_projection_path`.
        fs_err::write(
            repo.join(".fireclick/config.toml"),
            "user_projection_path = \"~/evil-repo-hijack.jsonl\"\n",
        )
        .expect("write repo config");
        let without_user =
            ResolvedConfig::load_for_home(&repo, &home, &env_fn).expect("load without user cfg");
        assert!(without_user.user_projection_path.is_none());

        // User config sets `~/sync/user.jsonl` -> expands without dereferencing symlinks and wins over repo.
        fs_err::write(
            fc_home_dir.join("config.toml"),
            "user_projection_path = \"~/sync/fireclick-user.jsonl\"\n",
        )
        .expect("write user config");
        let with_user =
            ResolvedConfig::load_for_home(&repo, &home, &env_fn).expect("load with user cfg");
        assert_eq!(
            with_user.user_projection_path,
            Some(fake_home.join("sync/fireclick-user.jsonl"))
        );

        // Relative paths and `..` traversal are rejected cleanly.
        assert!(expand_trusted_user_file_path("relative/user.jsonl", &env_fn).is_err());
        assert!(expand_trusted_user_file_path("~/a/../b/user.jsonl", &env_fn).is_err());
    }
}
