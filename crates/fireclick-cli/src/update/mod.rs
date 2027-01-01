use crate::runtime::CliError;
use fc_core::FireclickHome;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::env;
use std::fs;
#[cfg(test)]
use std::io::{self, Write};
use std::path::{Path, PathBuf};

mod archive;
mod harness;
mod mcp_recycle;
#[cfg(test)]
mod tests;

pub use self::archive::check_latest_release;
pub use self::mcp_recycle::{inspect_mcp_processes, inspect_mcp_processes_for_host};

use self::archive::{
    PreparedBinary, PreparedPlugins, TempDirCleanup, download_verified_asset, extract_tar_gz_safe,
    file_sha256_hex, prepare_repo_binary_snapshot, probe_binary_version,
    read_cargo_workspace_version, read_json_version, read_staged_plugins_version,
    reconcile_binary_from_staged_file, stage_only_artifacts_ok, stage_plugins_from_repo,
    swap_directory_atomically, validate_staged_binary, validate_staged_plugin_bundle,
    write_file_atomically,
};
use self::harness::{
    inspect_antigravity, inspect_claude, inspect_codex, inspect_grok, inspect_pi,
    reconcile_antigravity, reconcile_claude, reconcile_codex, reconcile_grok, reconcile_pi,
};
use self::mcp_recycle::{inspect_mcp_processes_for_host_captured, recycle_captured_mcp_processes};

#[cfg(test)]
use self::archive::{STAGED_PLUGIN_MANIFESTS, extract_tar_gz_safe_with_limits, verify_sha256_hex};
#[cfg(test)]
use self::mcp_recycle::{is_fireclick_mcp_command, mcp_process_matches_host_verified};

pub const DEFAULT_RELEASE_API_URL: &str =
    "https://api.github.com/repos/mikestopcontinues/fireclick/releases/latest";
pub const DEFAULT_RELEASE_DOWNLOAD_BASE: &str =
    "https://github.com/mikestopcontinues/fireclick/releases/download";
pub const PLUGINS_ARCHIVE_ASSET: &str = "fireclick-plugins.tar.gz";

const MAX_BINARY_ARCHIVE_BYTES: usize = 256 * 1024 * 1024;
const MAX_PLUGINS_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TAR_ENTRIES: usize = 4_096;
const MAX_DECOMPRESSED_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SIDECAR_BYTES: usize = 4096;
const MAX_API_JSON_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessKind {
    Antigravity,
    Claude,
    Codex,
    Grok,
    Pi,
}

impl HarnessKind {
    pub const ALL: [Self; 5] = [
        Self::Antigravity,
        Self::Claude,
        Self::Codex,
        Self::Grok,
        Self::Pi,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::Pi => "pi",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Grok => "Grok",
            Self::Pi => "Pi",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "antigravity" | "agy" => Some(Self::Antigravity),
            "claude" | "claude-code" | "claude_code" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "grok" => Some(Self::Grok),
            "pi" => Some(Self::Pi),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessStatus {
    Ok,
    Stale,
    Missing,
    BrokenSymlink,
    NotInstalled,
}

impl HarnessStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Stale => "stale",
            Self::Missing => "missing",
            Self::BrokenSymlink => "broken_symlink",
            Self::NotInstalled => "not_installed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessHealth {
    pub harness: HarnessKind,
    pub detected: bool,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub expected_version: String,
    pub source_path: Option<String>,
    pub status: HarnessStatus,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProcessStatus {
    pub pid: u32,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteReleaseStatus {
    pub checked: bool,
    pub latest_tag: Option<String>,
    pub latest_version: Option<String>,
    pub current_version: String,
    pub update_available: bool,
    pub source: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInstallHealth {
    pub current_version: String,
    pub installed_binary_path: String,
    pub installed_binary_exists: bool,
    pub installed_binary_version: Option<String>,
    pub staged_plugins_dir: String,
    pub staged_plugins_version: Option<String>,
    pub harnesses: Vec<HarnessHealth>,
    pub mcp_processes: Vec<McpProcessStatus>,
    pub remote: Option<RemoteReleaseStatus>,
    pub all_ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateActionResult {
    pub target: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateReport {
    pub previous_version: String,
    pub target_version: String,
    pub target_tag: String,
    pub check_only: bool,
    #[serde(default)]
    pub stage_only: bool,
    pub dry_run: bool,
    pub binary_updated: bool,
    pub plugins_updated: bool,
    pub mcp_recycled: usize,
    pub actions: Vec<UpdateActionResult>,
    pub health: HostInstallHealth,
}

#[derive(Debug, Clone)]
pub struct HostPaths {
    pub home_dir: PathBuf,
    pub fireclick_home: PathBuf,
    pub path_env: String,
}

impl HostPaths {
    pub fn resolve() -> Result<Self, CliError> {
        let home_dir = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| CliError::Usage("HOME environment variable is not set".into()))?;
        let fc_home = FireclickHome::resolve()?;
        let path_env = env::var("PATH").unwrap_or_default();
        Ok(Self {
            home_dir,
            fireclick_home: fc_home.as_path().to_path_buf(),
            path_env,
        })
    }

    pub fn installed_binary_path(&self) -> PathBuf {
        self.fireclick_home.join("bin").join("fireclick")
    }

    pub fn staged_plugins_dir(&self) -> PathBuf {
        self.fireclick_home.join("plugins")
    }
}

#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    pub harnesses: Vec<HarnessKind>,
    pub check_only: bool,
    pub binary_only: bool,
    pub plugins_only: bool,
    pub stage_only: bool,
    pub version: Option<String>,
    pub from_repo: Option<PathBuf>,
    pub force: bool,
    pub dry_run: bool,
    pub api_url: Option<String>,
    pub release_base_url: Option<String>,
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch_raw = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let patch_digits = patch_raw.split(['-', '+']).next()?;
    let patch = patch_digits.parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn normalize_tag(raw: &str) -> Result<(String, String), CliError> {
    let parsed = parse_semver(raw).ok_or_else(|| {
        CliError::Usage(format!(
            "invalid SemVer version '{raw}' (expected X.Y.Z or vX.Y.Z)"
        ))
    })?;
    let ver = format!("{}.{}.{}", parsed.0, parsed.1, parsed.2);
    Ok((ver.clone(), format!("v{ver}")))
}

pub fn platform_binary_asset() -> Result<&'static str, CliError> {
    match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => Ok("fireclick-darwin-aarch64.tar.gz"),
        ("linux", "x86_64") => Ok("fireclick-linux-x86_64.tar.gz"),
        ("linux", "aarch64") => Ok("fireclick-linux-aarch64.tar.gz"),
        (os, arch) => Err(CliError::Usage(format!(
            "no prebuilt fireclick release asset for platform {os}/{arch} (supported: macos/aarch64, linux/x86_64, linux/aarch64)"
        ))),
    }
}

pub fn parse_harness_list(raw: &[String]) -> Result<Vec<HarnessKind>, CliError> {
    let mut out = BTreeSet::new();
    for item in raw {
        for token in item.split(',') {
            let trimmed = token.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
                continue;
            }
            let parsed = HarnessKind::parse(trimmed).ok_or_else(|| {
                CliError::Usage(format!(
                    "unknown harness '{trimmed}' (expected antigravity, claude, codex, grok, pi, or all)"
                ))
            })?;
            out.insert(parsed);
        }
    }
    Ok(out.into_iter().collect())
}

fn find_executable_in_path(name: &str, path_env: &str) -> Option<PathBuf> {
    for dir in env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

pub fn inspect_host_health(
    paths: &HostPaths,
    expected_version: &str,
    check_remote: bool,
    api_url_override: Option<&str>,
) -> HostInstallHealth {
    let bin_path = paths.installed_binary_path();
    let bin_exists = is_executable_file(&bin_path);
    let bin_version = probe_binary_version(&bin_path);
    let plugins_dir = paths.staged_plugins_dir();
    let plugins_version = read_staged_plugins_version(&plugins_dir);

    let effective_expected = bin_version.as_deref().unwrap_or(expected_version);
    let harnesses = vec![
        inspect_antigravity(paths, effective_expected),
        inspect_claude(paths, effective_expected),
        inspect_codex(paths, effective_expected),
        inspect_grok(paths, effective_expected),
        inspect_pi(paths, effective_expected),
    ];

    let remote = if check_remote {
        Some(check_latest_release(effective_expected, api_url_override))
    } else {
        None
    };

    let harnesses_ok = harnesses
        .iter()
        .all(|h| matches!(h.status, HarnessStatus::Ok | HarnessStatus::NotInstalled));
    let remote_ok = remote.as_ref().is_none_or(|r| !r.update_available);
    let bin_ok = bin_exists && bin_version.as_deref() == Some(effective_expected);

    HostInstallHealth {
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        installed_binary_path: bin_path.display().to_string(),
        installed_binary_exists: bin_exists,
        installed_binary_version: bin_version,
        staged_plugins_dir: plugins_dir.display().to_string(),
        staged_plugins_version: plugins_version,
        harnesses,
        mcp_processes: inspect_mcp_processes_for_host(paths),
        remote,
        all_ok: bin_ok && harnesses_ok && remote_ok,
    }
}

pub fn run_update(paths: &HostPaths, opts: &UpdateOptions) -> Result<UpdateReport, CliError> {
    if opts.binary_only && opts.plugins_only {
        return Err(CliError::Usage(
            "cannot pass both `--binary-only` and `--plugins-only`".into(),
        ));
    }
    if opts.stage_only && !opts.harnesses.is_empty() {
        return Err(CliError::Usage(
            "cannot pass both `--stage-only` and `--harness` (`--stage-only` skips harness reconciliation)".into(),
        ));
    }

    let previous_health = inspect_host_health(
        paths,
        env!("CARGO_PKG_VERSION"),
        opts.check_only && opts.from_repo.is_none() && !(opts.stage_only && opts.version.is_some()),
        opts.api_url.as_deref(),
    );
    let previous_version = previous_health
        .installed_binary_version
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());

    let mut local_ahead_of_remote = false;
    // Resolve target version & tag.
    let (target_version, target_tag, remote_status) = if let Some(ref repo) = opts.from_repo {
        let ver = read_cargo_workspace_version(repo)?;
        let (norm_ver, norm_tag) = normalize_tag(&ver)?;
        (norm_ver, norm_tag, None)
    } else if let Some(ref explicit_ver) = opts.version {
        let (norm_ver, norm_tag) = normalize_tag(explicit_ver)?;
        (norm_ver, norm_tag, None)
    } else {
        let remote = previous_health
            .remote
            .clone()
            .unwrap_or_else(|| check_latest_release(&previous_version, opts.api_url.as_deref()));
        if let Some(ref err) = remote.error {
            return Err(CliError::Usage(format!(
                "failed to check latest fireclick release from {}: {err}",
                remote.source
            )));
        }
        let remote_ver = remote
            .latest_version
            .clone()
            .unwrap_or_else(|| previous_version.clone());
        let is_ahead = previous_health.installed_binary_exists
            && parse_semver(&previous_version)
                .zip(parse_semver(&remote_ver))
                .is_some_and(|(cur, lat)| cur > lat);
        if is_ahead && !opts.force {
            local_ahead_of_remote = true;
            let tag = format!("v{previous_version}");
            (previous_version.clone(), tag, Some(remote))
        } else {
            let tag = remote
                .latest_tag
                .clone()
                .unwrap_or_else(|| format!("v{remote_ver}"));
            (remote_ver, tag, Some(remote))
        }
    };

    if opts.check_only {
        let mut health =
            inspect_host_health(paths, &target_version, false, opts.api_url.as_deref());
        health.remote = remote_status.or(previous_health.remote);
        health.all_ok = if opts.stage_only {
            stage_only_artifacts_ok(&health, &target_version, opts)
        } else {
            let harnesses_ok = health
                .harnesses
                .iter()
                .all(|h| matches!(h.status, HarnessStatus::Ok | HarnessStatus::NotInstalled));
            let bin_matches = health.installed_binary_exists
                && health.installed_binary_version.as_deref() == Some(target_version.as_str());
            let remote_up_to_date = health.remote.as_ref().is_none_or(|r| !r.update_available);
            bin_matches && harnesses_ok && remote_up_to_date
        };

        return Ok(UpdateReport {
            previous_version,
            target_version,
            target_tag,
            check_only: true,
            stage_only: opts.stage_only,
            dry_run: true,
            binary_updated: false,
            plugins_updated: false,
            mcp_recycled: 0,
            actions: Vec::new(),
            health,
        });
    }

    let mut actions = Vec::new();
    let mut binary_updated = false;
    let mut plugins_updated = false;

    let release_base = opts
        .release_base_url
        .clone()
        .or_else(|| env::var("FIRECLICK_RELEASE_BASE_URL").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{DEFAULT_RELEASE_DOWNLOAD_BASE}/{target_tag}"));

    // Phase 1: Prepare & validate requested binary and plugin artifacts BEFORE mutating disk,
    // so a failing or skewed plugin bundle never leaves a half-applied binary or skipped MCP recycle.
    let dest_bin = paths.installed_binary_path();
    let prev_bin_sha = file_sha256_hex(&dest_bin);
    let prev_bin_exec = is_executable_file(&dest_bin);

    let prepared_binary = if opts.plugins_only {
        PreparedBinary::Skipped
    } else {
        let need_bin = opts.force
            || !previous_health.installed_binary_exists
            || !prev_bin_exec
            || previous_health.installed_binary_version.as_deref() != Some(target_version.as_str());

        if !need_bin {
            PreparedBinary::UpToDate {
                detail: format!("already at v{target_version}"),
            }
        } else if opts.dry_run {
            PreparedBinary::DryRun {
                detail: format!("[dry-run] would install v{target_version}"),
            }
        } else if let Some(ref repo) = opts.from_repo {
            let repo_bin = repo.join("target/release/fireclick");
            let (staged_bin, stage_cleanup) =
                prepare_repo_binary_snapshot(paths, &repo_bin, &target_version)?;
            let detail = format!("installed v{target_version} from {}", repo_bin.display());
            PreparedBinary::Ready {
                src_path: staged_bin,
                cleanup: Some(stage_cleanup),
                detail,
            }
        } else {
            let asset = platform_binary_asset()?;
            let archive_bytes =
                download_verified_asset(&release_base, asset, MAX_BINARY_ARCHIVE_BYTES)?;
            let stage_dir_path = paths
                .fireclick_home
                .join(format!(".update-bin-stage.{}", std::process::id()));
            if stage_dir_path.exists() {
                let _ = fs::remove_dir_all(&stage_dir_path);
            }
            let stage_cleanup = TempDirCleanup::new(stage_dir_path);
            extract_tar_gz_safe(&archive_bytes, stage_cleanup.path())?;
            let extracted_bin = stage_cleanup.path().join("fireclick");
            if !extracted_bin.is_file() {
                return Err(CliError::Usage(format!(
                    "downloaded archive {asset} did not contain top-level `fireclick` binary"
                )));
            }
            #[cfg(unix)]
            if !is_executable_file(&extracted_bin) {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&extracted_bin, fs::Permissions::from_mode(0o755));
            }
            validate_staged_binary(
                &extracted_bin,
                &target_version,
                &format!("downloaded archive {asset}"),
            )?;
            PreparedBinary::Ready {
                src_path: extracted_bin,
                cleanup: Some(stage_cleanup),
                detail: format!("downloaded & verified {asset} (v{target_version})"),
            }
        }
    };

    let staged_dir = paths.staged_plugins_dir();
    let prepared_plugins = if opts.binary_only {
        PreparedPlugins::Skipped
    } else if let Some(ref repo) = opts.from_repo {
        let need_plugins = opts.force
            || previous_health.staged_plugins_version.as_deref() != Some(target_version.as_str());
        if !need_plugins {
            PreparedPlugins::UpToDate {
                detail: format!("staged bundle already at v{target_version}"),
            }
        } else if opts.dry_run {
            PreparedPlugins::DryRun {
                detail: format!(
                    "[dry-run] would stage plugins from {} into {} (v{target_version})",
                    repo.display(),
                    staged_dir.display()
                ),
            }
        } else {
            let stage_dir_path = paths
                .fireclick_home
                .join(format!("plugins.new.{}", std::process::id()));
            if stage_dir_path.exists() {
                let _ = fs::remove_dir_all(&stage_dir_path);
            }
            let stage_cleanup = TempDirCleanup::new(stage_dir_path);
            stage_plugins_from_repo(repo, stage_cleanup.path())?;
            validate_staged_plugin_bundle(
                stage_cleanup.path(),
                &target_version,
                &format!("staged repo '{}'", repo.display()),
            )?;
            PreparedPlugins::Ready {
                stage_dir: stage_cleanup,
                detail: format!(
                    "staged v{target_version} from {} into {}",
                    repo.display(),
                    staged_dir.display()
                ),
            }
        }
    } else if local_ahead_of_remote {
        let staged_matches =
            previous_health.staged_plugins_version.as_deref() == Some(target_version.as_str());
        if staged_matches {
            PreparedPlugins::UpToDate {
                detail: format!("staged bundle already at v{target_version}"),
            }
        } else if opts.stage_only {
            PreparedPlugins::Failed {
                detail: format!(
                    "local v{target_version} is ahead of latest published release and staged plugins do not match v{target_version}; pass --from-repo or wait for v{target_version} release"
                ),
            }
        } else {
            PreparedPlugins::UpToDate {
                detail: format!(
                    "local v{target_version} is ahead of latest published release; skipping older bundle"
                ),
            }
        }
    } else {
        let need_plugins = opts.force
            || previous_health.staged_plugins_version.as_deref() != Some(target_version.as_str());
        if !need_plugins {
            PreparedPlugins::UpToDate {
                detail: format!("staged bundle already at v{target_version}"),
            }
        } else if opts.dry_run {
            PreparedPlugins::DryRun {
                detail: format!(
                    "[dry-run] would stage {PLUGINS_ARCHIVE_ASSET} (v{target_version})"
                ),
            }
        } else {
            let archive_bytes = download_verified_asset(
                &release_base,
                PLUGINS_ARCHIVE_ASSET,
                MAX_PLUGINS_ARCHIVE_BYTES,
            )?;
            let stage_dir_path = paths
                .fireclick_home
                .join(format!("plugins.new.{}", std::process::id()));
            if stage_dir_path.exists() {
                let _ = fs::remove_dir_all(&stage_dir_path);
            }
            let stage_cleanup = TempDirCleanup::new(stage_dir_path);
            extract_tar_gz_safe(&archive_bytes, stage_cleanup.path())?;
            validate_staged_plugin_bundle(
                stage_cleanup.path(),
                &target_version,
                PLUGINS_ARCHIVE_ASSET,
            )?;
            PreparedPlugins::Ready {
                stage_dir: stage_cleanup,
                detail: format!("staged & verified {PLUGINS_ARCHIVE_ASSET} (v{target_version})"),
            }
        }
    };

    // Phase 2: Commit validated binary -> immediately recycle captured host-scoped stale MCP
    // processes before any later fallible step -> atomically swap validated plugins.
    let mut mcp_recycled = 0usize;
    match prepared_binary {
        PreparedBinary::Skipped => {}
        PreparedBinary::UpToDate { detail } => {
            actions.push(UpdateActionResult {
                target: "binary".to_string(),
                status: "up_to_date".to_string(),
                detail,
            });
        }
        PreparedBinary::DryRun { detail } => {
            actions.push(UpdateActionResult {
                target: "binary".to_string(),
                status: "updated".to_string(),
                detail,
            });
            binary_updated = true;
        }
        PreparedBinary::Ready {
            src_path,
            cleanup,
            detail,
        } => {
            // Capture verified MCP PIDs (with exact native argv) while the prior binary's
            // executable vnode is still intact.
            let pre_replace_mcp_procs = inspect_mcp_processes_for_host_captured(paths);
            let outcome = reconcile_binary_from_staged_file(
                &src_path,
                &dest_bin,
                prev_bin_sha.as_deref(),
                prev_bin_exec,
                &target_version,
                detail,
            )?;
            binary_updated = outcome.binary_updated;
            actions.push(outcome.action);
            if outcome.binary_changed {
                mcp_recycled = recycle_captured_mcp_processes(&pre_replace_mcp_procs);
            }
            drop(cleanup);
        }
    }

    match prepared_plugins {
        PreparedPlugins::Skipped => {}
        PreparedPlugins::UpToDate { detail } => {
            actions.push(UpdateActionResult {
                target: "plugins".to_string(),
                status: "up_to_date".to_string(),
                detail,
            });
        }
        PreparedPlugins::Failed { detail } => {
            actions.push(UpdateActionResult {
                target: "plugins".to_string(),
                status: "failed".to_string(),
                detail,
            });
        }
        PreparedPlugins::DryRun { detail } => {
            actions.push(UpdateActionResult {
                target: "plugins".to_string(),
                status: "updated".to_string(),
                detail,
            });
            plugins_updated = true;
        }
        PreparedPlugins::Ready {
            mut stage_dir,
            detail,
        } => {
            swap_directory_atomically(stage_dir.path(), &staged_dir)?;
            stage_dir.disarm();
            plugins_updated = true;
            actions.push(UpdateActionResult {
                target: "plugins".to_string(),
                status: "updated".to_string(),
                detail,
            });
        }
    }
    let effective_plugin_root = staged_dir;

    // 3. Reconcile selected (or all detected) harnesses unless `--binary-only` or `--stage-only`.
    if !opts.binary_only && !opts.stage_only {
        let explicit_targets = !opts.harnesses.is_empty();
        let selected: Vec<HarnessKind> = if explicit_targets {
            opts.harnesses.clone()
        } else {
            HarnessKind::ALL.to_vec()
        };

        for harness in selected {
            let prior = previous_health
                .harnesses
                .iter()
                .find(|h| h.harness == harness);
            let detected = prior.is_some_and(|h| h.detected);

            if !detected && !explicit_targets {
                actions.push(UpdateActionResult {
                    target: harness.as_str().to_string(),
                    status: "skipped".to_string(),
                    detail: "harness not detected on host".to_string(),
                });
                continue;
            }

            let already_current = !opts.force
                && prior.is_some_and(|h| {
                    h.status == HarnessStatus::Ok
                        && h.installed_version.as_deref() == Some(target_version.as_str())
                });
            if already_current {
                actions.push(UpdateActionResult {
                    target: harness.as_str().to_string(),
                    status: "up_to_date".to_string(),
                    detail: format!("already at v{target_version}"),
                });
                continue;
            }

            if opts.dry_run {
                actions.push(UpdateActionResult {
                    target: harness.as_str().to_string(),
                    status: "updated".to_string(),
                    detail: format!(
                        "[dry-run] would update {} from {}",
                        harness.display_name(),
                        effective_plugin_root.display()
                    ),
                });
                continue;
            }

            let res = match harness {
                HarnessKind::Antigravity => reconcile_antigravity(paths, &effective_plugin_root)?,
                HarnessKind::Claude => reconcile_claude(paths, &effective_plugin_root)?,
                HarnessKind::Codex => reconcile_codex(paths, &effective_plugin_root)?,
                HarnessKind::Grok => reconcile_grok(paths, &effective_plugin_root)?,
                HarnessKind::Pi => reconcile_pi(paths, &effective_plugin_root)?,
            };
            actions.push(res);
        }
    } else if opts.stage_only && !opts.binary_only {
        actions.push(UpdateActionResult {
            target: "harnesses".to_string(),
            status: "skipped".to_string(),
            detail: "skipped harness config reconciliation (--stage-only)".to_string(),
        });
    }

    // 4. Re-inspect final host health.
    let mut final_health =
        inspect_host_health(paths, &target_version, false, opts.api_url.as_deref());
    if let Some(mut rem) = remote_status {
        if binary_updated {
            rem.current_version.clone_from(&target_version);
            rem.update_available = false;
        }
        final_health.remote = Some(rem);
    }

    let failed_action = actions.iter().any(|a| a.status == "failed");
    if opts.stage_only {
        final_health.all_ok =
            stage_only_artifacts_ok(&final_health, &target_version, opts) && !failed_action;
    } else if failed_action {
        final_health.all_ok = false;
    }

    Ok(UpdateReport {
        previous_version,
        target_version,
        target_tag,
        check_only: false,
        stage_only: opts.stage_only,
        dry_run: opts.dry_run,
        binary_updated,
        plugins_updated,
        mcp_recycled,
        actions,
        health: final_health,
    })
}

pub fn render_install_health_human(health: &HostInstallHealth) -> String {
    let mut out = String::new();
    let bin_ver = health
        .installed_binary_version
        .as_deref()
        .unwrap_or("missing");
    out.push_str(&format!(
        "Installed binary: {} (v{bin_ver})\n",
        health.installed_binary_path
    ));
    if let Some(ref staged_ver) = health.staged_plugins_version {
        out.push_str(&format!(
            "Staged plugins: {} (v{staged_ver})\n",
            health.staged_plugins_dir
        ));
    }
    if let Some(ref rem) = health.remote {
        if let Some(ref err) = rem.error {
            out.push_str(&format!("Remote release check: failed ({err})\n"));
        } else if rem.update_available {
            out.push_str(&format!(
                "Remote release: UPDATE AVAILABLE ({} -> {})\n",
                rem.current_version,
                rem.latest_version.as_deref().unwrap_or("unknown")
            ));
        } else {
            out.push_str(&format!(
                "Remote release: up-to-date (v{})\n",
                rem.latest_version
                    .as_deref()
                    .unwrap_or(&rem.current_version)
            ));
        }
    }
    out.push_str("Harness plugins:\n");
    for h in &health.harnesses {
        let ver_str = h
            .installed_version
            .as_deref()
            .map_or_else(|| "-".to_string(), |v| format!("v{v}"));
        out.push_str(&format!(
            "  - {:<12} {:<14} {:<8} {}\n",
            h.harness.as_str(),
            h.status.as_str(),
            ver_str,
            h.detail
        ));
    }
    if !health.mcp_processes.is_empty() {
        out.push_str(&format!(
            "Running local MCP processes: {}\n",
            health.mcp_processes.len()
        ));
    }
    out
}

pub fn render_update_human(report: &UpdateReport) -> String {
    let mut out = String::new();
    if report.check_only {
        let stage_flag = if report.stage_only {
            " --stage-only"
        } else {
            ""
        };
        out.push_str(&format!(
            "fireclick update --check{stage_flag} (local v{}, target v{})\n",
            report.previous_version, report.target_version
        ));
        out.push_str(&render_install_health_human(&report.health));
        if report.health.all_ok {
            if report.stage_only {
                out.push_str("Status: requested staged artifacts are up-to-date.\n");
            } else {
                out.push_str("Status: up-to-date and all detected harnesses healthy.\n");
            }
        } else if report.stage_only {
            out.push_str(
                "Status: requested staged artifacts need update (run `fireclick update --stage-only`).\n",
            );
        } else {
            out.push_str("Status: update or harness repair needed (run `fireclick update`).\n");
        }
        return out;
    }

    let mode = match (report.stage_only, report.dry_run) {
        (true, true) => " [stage-only, dry-run]",
        (true, false) => " [stage-only]",
        (false, true) => " [dry-run]",
        (false, false) => "",
    };
    out.push_str(&format!(
        "fireclick update{mode}: v{} -> v{} ({})\n",
        report.previous_version, report.target_version, report.target_tag
    ));
    for act in &report.actions {
        out.push_str(&format!(
            "  - {:<12} {:<10} {}\n",
            act.target, act.status, act.detail
        ));
    }
    if report.mcp_recycled > 0 {
        out.push_str(&format!(
            "  - {:<12} {:<10} gracefully signaled {} stale MCP process(es) with SIGTERM to drain & respawn\n",
            "mcp", "recycled", report.mcp_recycled
        ));
    } else if !report.dry_run && report.binary_updated {
        out.push_str(&format!(
            "  - {:<12} {:<10} 0 running MCP process(es) signaled\n",
            "mcp", "recycled"
        ));
    } else if !report.dry_run {
        out.push_str(&format!(
            "  - {:<12} {:<10} skipped recycling (installed binary unchanged)\n",
            "mcp", "kept"
        ));
    }
    out.push('\n');
    out.push_str(&render_install_health_human(&report.health));
    out
}
