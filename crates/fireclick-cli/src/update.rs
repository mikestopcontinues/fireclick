use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use fc_ai::http::{block_on_io, build_http_client, read_response_bytes_limited};
use fc_core::FireclickHome;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::runtime::CliError;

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

fn read_json_version(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    val.get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn read_cargo_workspace_version(repo_root: &Path) -> Result<String, CliError> {
    let path = repo_root.join("Cargo.toml");
    let text = fs::read_to_string(&path).map_err(|e| {
        CliError::Usage(format!(
            "failed to read '{}' for --from-repo: {e}",
            path.display()
        ))
    })?;
    let parsed: toml::Value = toml::from_str(&text)
        .map_err(|e| CliError::Usage(format!("failed to parse '{}': {e}", path.display())))?;
    let ver = parsed
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| {
            CliError::Usage(format!(
                "missing [workspace.package] version in '{}'",
                path.display()
            ))
        })?;
    Ok(ver.to_string())
}

fn probe_binary_version(bin_path: &Path) -> Option<String> {
    if !is_executable_file(bin_path) {
        return None;
    }
    let output = Command::new(bin_path).arg("--version-json").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&output.stdout).ok()?;
    parsed
        .get("version")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

const STAGED_PLUGIN_MANIFESTS: [&str; 7] = [
    "plugins/antigravity/plugin.json",
    "plugins/claude-code/.claude-plugin/plugin.json",
    "plugins/codex/.codex-plugin/plugin.json",
    "plugins/grok/.grok-plugin/plugin.json",
    "plugins/pi/package.json",
    "plugins/pi-roam/package.json",
    "plugins/pi-roam/plugin.json",
];

fn read_staged_plugins_version(plugins_dir: &Path) -> Option<String> {
    let mut expected: Option<String> = None;
    for rel in STAGED_PLUGIN_MANIFESTS {
        let ver = read_json_version(&plugins_dir.join(rel))?;
        match &expected {
            Some(first) if first != &ver => return None,
            None => expected = Some(ver),
            Some(_) => {}
        }
    }
    expected
}

fn validate_staged_plugin_bundle(
    stage_dir: &Path,
    expected_version: &str,
    source_desc: &str,
) -> Result<(), CliError> {
    for rel in STAGED_PLUGIN_MANIFESTS {
        let manifest = stage_dir.join(rel);
        let Some(ver) = read_json_version(&manifest) else {
            return Err(CliError::Usage(format!(
                "{source_desc} missing or invalid staged plugin manifest `{rel}`"
            )));
        };
        if ver != expected_version {
            return Err(CliError::Usage(format!(
                "{source_desc} manifest `{rel}` version v{ver} does not match expected v{expected_version}"
            )));
        }
    }
    Ok(())
}

fn prepare_repo_binary_snapshot(
    paths: &HostPaths,
    repo_bin: &Path,
    expected_version: &str,
) -> Result<(PathBuf, TempDirCleanup), CliError> {
    if !is_executable_file(repo_bin) {
        return Err(CliError::Usage(format!(
            "expected built release binary at '{}' (run `cargo build --release --bin fireclick` first)",
            repo_bin.display()
        )));
    }
    let stage_dir_path = paths
        .fireclick_home
        .join(format!(".update-bin-stage.{}", std::process::id()));
    if stage_dir_path.exists() {
        let _ = fs::remove_dir_all(&stage_dir_path);
    }
    fs::create_dir_all(&stage_dir_path)?;
    let stage_cleanup = TempDirCleanup::new(stage_dir_path);
    let staged_bin = stage_cleanup.path().join("fireclick");
    fs::copy(repo_bin, &staged_bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged_bin, fs::Permissions::from_mode(0o755))?;
    }
    validate_staged_binary(
        &staged_bin,
        expected_version,
        &format!("repo binary '{}'", repo_bin.display()),
    )?;
    Ok((staged_bin, stage_cleanup))
}

fn validate_staged_binary(
    bin_path: &Path,
    expected_version: &str,
    source_desc: &str,
) -> Result<(), CliError> {
    if !is_executable_file(bin_path) {
        return Err(CliError::Usage(format!(
            "{source_desc} is not an executable file at '{}'",
            bin_path.display()
        )));
    }
    let Some(actual) = probe_binary_version(bin_path) else {
        return Err(CliError::Usage(format!(
            "{source_desc} failed `--version-json` validation at '{}'",
            bin_path.display()
        )));
    };
    if actual != expected_version {
        return Err(CliError::Usage(format!(
            "{source_desc} reports version v{actual} but expected v{expected_version}"
        )));
    }
    Ok(())
}

fn stage_only_artifacts_ok(
    health: &HostInstallHealth,
    target_version: &str,
    opts: &UpdateOptions,
) -> bool {
    let bin_ok = opts.plugins_only
        || (health.installed_binary_exists
            && health.installed_binary_version.as_deref() == Some(target_version));
    let plugins_ok =
        opts.binary_only || health.staged_plugins_version.as_deref() == Some(target_version);
    bin_ok && plugins_ok
}

fn inspect_antigravity(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let gemini_dir = paths.home_dir.join(".gemini");
    let detected = gemini_dir.is_dir() || find_executable_in_path("agy", &paths.path_env).is_some();
    let plugin_path = gemini_dir.join("config/plugins/fireclick");

    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Antigravity,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Antigravity not detected on host".to_string(),
        };
    }

    match fs::symlink_metadata(&plugin_path) {
        Err(_) => HarnessHealth {
            harness: HarnessKind::Antigravity,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::Missing,
            detail: format!("plugin not installed at {}", plugin_path.display()),
        },
        Ok(meta) => {
            let resolved_src = if meta.file_type().is_symlink() {
                fs::read_link(&plugin_path)
                    .ok()
                    .map(|p| p.display().to_string())
            } else {
                Some(plugin_path.display().to_string())
            };
            if meta.file_type().is_symlink() && !plugin_path.exists() {
                return HarnessHealth {
                    harness: HarnessKind::Antigravity,
                    detected: true,
                    installed: false,
                    installed_version: None,
                    expected_version: expected_version.to_string(),
                    source_path: resolved_src,
                    status: HarnessStatus::BrokenSymlink,
                    detail: format!("broken symlink at {}", plugin_path.display()),
                };
            }
            let manifest = plugin_path.join("plugin.json");
            let ver = read_json_version(&manifest);
            let (status, detail) = match ver.as_deref() {
                Some(v) if v == expected_version => (HarnessStatus::Ok, format!("v{v} installed")),
                Some(v) => (
                    HarnessStatus::Stale,
                    format!("v{v} installed (expected v{expected_version})"),
                ),
                None => (
                    HarnessStatus::Stale,
                    format!("missing version field in {}", manifest.display()),
                ),
            };
            HarnessHealth {
                harness: HarnessKind::Antigravity,
                detected: true,
                installed: true,
                installed_version: ver,
                expected_version: expected_version.to_string(),
                source_path: resolved_src,
                status,
                detail,
            }
        }
    }
}

fn inspect_claude(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let claude_dir = paths.home_dir.join(".claude");
    let detected =
        claude_dir.is_dir() || find_executable_in_path("claude", &paths.path_env).is_some();
    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Claude,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Claude Code not detected on host".to_string(),
        };
    }

    let installed_json = claude_dir.join("plugins/installed_plugins.json");
    let mut found_ver: Option<String> = None;
    let mut found_path: Option<String> = None;

    if let Ok(text) = fs::read_to_string(&installed_json)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
    {
        let entries = val
            .get("plugins")
            .and_then(|p| p.get("fireclick@fireclick-plugins"))
            .or_else(|| val.get("fireclick@fireclick-plugins"))
            .and_then(Value::as_array);
        if let Some(arr) = entries
            && let Some(first) = arr.first()
        {
            found_ver = first
                .get("version")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            found_path = first
                .get("installPath")
                .and_then(Value::as_str)
                .map(ToString::to_string);
        }
    }

    if let Some(ref p) = found_path {
        let p_buf = PathBuf::from(p);
        if !p_buf.exists() {
            let detail = format!("registered installPath missing: {p}");
            return HarnessHealth {
                harness: HarnessKind::Claude,
                detected: true,
                installed: false,
                installed_version: found_ver,
                expected_version: expected_version.to_string(),
                source_path: found_path,
                status: HarnessStatus::Missing,
                detail,
            };
        }
        if found_ver.is_none() {
            found_ver = read_json_version(&p_buf.join(".claude-plugin/plugin.json"));
        }
    }

    let Some(ver) = found_ver else {
        return HarnessHealth {
            harness: HarnessKind::Claude,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: found_path,
            status: HarnessStatus::Missing,
            detail: "fireclick@fireclick-plugins not installed in Claude Code".to_string(),
        };
    };

    let (status, detail) = if ver == expected_version {
        (HarnessStatus::Ok, format!("v{ver} installed"))
    } else {
        (
            HarnessStatus::Stale,
            format!("v{ver} installed (expected v{expected_version})"),
        )
    };
    HarnessHealth {
        harness: HarnessKind::Claude,
        detected: true,
        installed: true,
        installed_version: Some(ver),
        expected_version: expected_version.to_string(),
        source_path: found_path,
        status,
        detail,
    }
}

fn inspect_codex(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let codex_dir = paths.home_dir.join(".codex");
    let detected =
        codex_dir.is_dir() || find_executable_in_path("codex", &paths.path_env).is_some();
    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Codex,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Codex not detected on host".to_string(),
        };
    }

    let config_path = codex_dir.join("config.toml");
    let mut enabled_in_config = false;
    let mut marketplace_source: Option<String> = None;
    if let Ok(text) = fs::read_to_string(&config_path)
        && let Ok(parsed) = toml::from_str::<toml::Value>(&text)
    {
        enabled_in_config = parsed
            .get("plugins")
            .and_then(|p| p.get("fireclick@fireclick-plugins"))
            .and_then(|e| e.get("enabled"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        marketplace_source = parsed
            .get("marketplaces")
            .and_then(|m| m.get("fireclick-plugins"))
            .and_then(|e| e.get("source"))
            .and_then(toml::Value::as_str)
            .map(ToString::to_string);
    }

    let cache_dir = codex_dir.join("plugins/cache/fireclick-plugins/fireclick");
    let mut best_cached: Option<((u64, u64, u64), String, PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(&cache_dir) {
        for entry in entries.flatten() {
            let dir_path = entry.path();
            if !dir_path.is_dir() {
                continue;
            }
            let manifest = dir_path.join(".codex-plugin/plugin.json");
            let ver = read_json_version(&manifest).or_else(|| {
                dir_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
            });
            if let Some(v) = ver
                && let Some(sv) = parse_semver(&v)
            {
                let replace = best_cached.as_ref().is_none_or(|(cur, _, _)| sv > *cur);
                if replace {
                    best_cached = Some((sv, v, dir_path));
                }
            }
        }
    }

    let Some((_, ver, cached_path)) = best_cached else {
        let detail = if enabled_in_config {
            "enabled in ~/.codex/config.toml but plugin cache is missing".to_string()
        } else {
            "fireclick@fireclick-plugins not installed in Codex".to_string()
        };
        return HarnessHealth {
            harness: HarnessKind::Codex,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: marketplace_source,
            status: HarnessStatus::Missing,
            detail,
        };
    };

    let source_display = marketplace_source.unwrap_or_else(|| cached_path.display().to_string());
    let (status, detail) = if ver == expected_version && enabled_in_config {
        (HarnessStatus::Ok, format!("v{ver} installed"))
    } else if ver != expected_version {
        (
            HarnessStatus::Stale,
            format!("v{ver} cached (expected v{expected_version})"),
        )
    } else {
        (
            HarnessStatus::Missing,
            format!("v{ver} cached but disabled in ~/.codex/config.toml"),
        )
    };

    HarnessHealth {
        harness: HarnessKind::Codex,
        detected: true,
        installed: enabled_in_config,
        installed_version: Some(ver),
        expected_version: expected_version.to_string(),
        source_path: Some(source_display),
        status,
        detail,
    }
}

fn inspect_grok(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let grok_dir = paths.home_dir.join(".grok");
    let detected = grok_dir.is_dir() || find_executable_in_path("grok", &paths.path_env).is_some();
    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Grok,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Grok not detected on host".to_string(),
        };
    }

    let registry_path = grok_dir.join("installed-plugins/registry.json");
    let mut found_ver: Option<String> = None;
    let mut found_source: Option<String> = None;
    let mut install_dir_exists = false;

    if let Ok(text) = fs::read_to_string(&registry_path)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
        && let Some(repos) = val.get("repos").and_then(Value::as_object)
    {
        for repo in repos.values() {
            if let Some(fc) = repo.get("plugins").and_then(|p| p.get("fireclick")) {
                found_ver = fc
                    .get("version")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                found_source = repo
                    .get("kind")
                    .and_then(|k| k.get("source_path"))
                    .and_then(Value::as_str)
                    .or_else(|| repo.get("path").and_then(Value::as_str))
                    .map(ToString::to_string);
                install_dir_exists = repo
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|p| Path::new(p).exists());
                break;
            }
        }
    }

    let Some(ver) = found_ver else {
        return HarnessHealth {
            harness: HarnessKind::Grok,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: found_source,
            status: HarnessStatus::Missing,
            detail: "fireclick plugin not installed in Grok".to_string(),
        };
    };

    if !install_dir_exists {
        return HarnessHealth {
            harness: HarnessKind::Grok,
            detected: true,
            installed: false,
            installed_version: Some(ver),
            expected_version: expected_version.to_string(),
            source_path: found_source,
            status: HarnessStatus::Missing,
            detail: "Grok plugin directory listed in registry.json is missing on disk".to_string(),
        };
    }

    let (status, detail) = if ver == expected_version {
        (HarnessStatus::Ok, format!("v{ver} installed"))
    } else {
        (
            HarnessStatus::Stale,
            format!("v{ver} installed (expected v{expected_version})"),
        )
    };
    HarnessHealth {
        harness: HarnessKind::Grok,
        detected: true,
        installed: true,
        installed_version: Some(ver),
        expected_version: expected_version.to_string(),
        source_path: found_source,
        status,
        detail,
    }
}

fn is_fireclick_pi_package(entry: &str) -> bool {
    let norm = entry.replace('\\', "/");
    norm.ends_with("/plugins/pi") && norm.contains("fireclick")
}

fn inspect_pi(paths: &HostPaths, expected_version: &str) -> HarnessHealth {
    let pi_dir = paths.home_dir.join(".pi");
    let detected = pi_dir.is_dir() || find_executable_in_path("pi", &paths.path_env).is_some();
    if !detected {
        return HarnessHealth {
            harness: HarnessKind::Pi,
            detected: false,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::NotInstalled,
            detail: "Pi not detected on host".to_string(),
        };
    }

    let settings_path = pi_dir.join("agent/settings.json");
    let mut matched_pkg: Option<String> = None;
    if let Ok(text) = fs::read_to_string(&settings_path)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
        && let Some(pkgs) = val.get("packages").and_then(Value::as_array)
    {
        for p in pkgs {
            if let Some(s) = p.as_str()
                && is_fireclick_pi_package(s)
            {
                matched_pkg = Some(s.to_string());
                break;
            }
        }
    }

    let Some(pkg_path_str) = matched_pkg else {
        return HarnessHealth {
            harness: HarnessKind::Pi,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: None,
            status: HarnessStatus::Missing,
            detail: format!(
                "fireclick Pi package not listed in {}",
                settings_path.display()
            ),
        };
    };

    let pkg_dir = PathBuf::from(&pkg_path_str);
    if !pkg_dir.join("index.ts").is_file() {
        return HarnessHealth {
            harness: HarnessKind::Pi,
            detected: true,
            installed: false,
            installed_version: None,
            expected_version: expected_version.to_string(),
            source_path: Some(pkg_path_str),
            status: HarnessStatus::Missing,
            detail: format!("Pi package missing index.ts at {}", pkg_dir.display()),
        };
    }

    let ver = read_json_version(&pkg_dir.join("package.json"));
    let (status, detail) = match ver.as_deref() {
        Some(v) if v == expected_version => (HarnessStatus::Ok, format!("v{v} installed")),
        Some(v) => (
            HarnessStatus::Stale,
            format!("v{v} installed (expected v{expected_version})"),
        ),
        None => (
            HarnessStatus::Stale,
            format!("missing version in {}/package.json", pkg_dir.display()),
        ),
    };
    HarnessHealth {
        harness: HarnessKind::Pi,
        detected: true,
        installed: true,
        installed_version: ver,
        expected_version: expected_version.to_string(),
        source_path: Some(pkg_path_str),
        status,
        detail,
    }
}

pub fn inspect_mcp_processes() -> Vec<McpProcessStatus> {
    let my_pid = std::process::id();
    let Ok(output) = Command::new("ps").args(["-eo", "pid=,args="]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((pid_str, args_str)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid_str.trim().parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        let cmd = args_str.trim();
        if is_fireclick_mcp_command(cmd) {
            out.push(McpProcessStatus {
                pid,
                command: cmd.to_string(),
            });
        }
    }
    out
}

fn canonicalize_binary_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(file_name);
    }
    path.to_path_buf()
}

fn is_mcp_subcommand_tokens<'a>(mut tokens: impl Iterator<Item = &'a str>) -> bool {
    while let Some(tok) = tokens.next() {
        match tok {
            "--json" | "--version-json" => {}
            "--cwd" | "--backend" | "--remote-url" => {
                if tokens.next().is_none() {
                    return false;
                }
            }
            s if s.starts_with("--cwd=")
                || s.starts_with("--backend=")
                || s.starts_with("--remote-url=") => {}
            "--" => return false,
            s if s.starts_with('-') => return false,
            subcmd => return subcmd == "mcp",
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn verified_process_exe(pid: u32) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    unsafe extern "C" {
        fn proc_pidpath(pid: i32, buffer: *mut u8, buffersize: u32) -> i32;
    }

    let pid_i32 = i32::try_from(pid).ok()?;
    let mut buf = vec![0_u8; PROC_PIDPATHINFO_MAXSIZE];
    // SAFETY: `proc_pidpath` writes at most `buffersize` bytes into `buf` and returns
    // the byte length written (> 0) on success or <= 0 on failure.
    let len = unsafe { proc_pidpath(pid_i32, buf.as_mut_ptr(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    let len_usize = usize::try_from(len).ok()?;
    if len_usize > buf.len() {
        return None;
    }
    buf.truncate(len_usize);
    Some(PathBuf::from(OsString::from_vec(buf)))
}

#[cfg(target_os = "linux")]
fn verified_process_exe(pid: u32) -> Option<PathBuf> {
    let raw = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let raw_str = raw.to_string_lossy();
    if let Some(stripped) = raw_str.strip_suffix(" (deleted)") {
        Some(PathBuf::from(stripped))
    } else {
        Some(raw)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn verified_process_exe(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn verified_process_argv(pid: u32) -> Option<Vec<String>> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    const CTL_KERN: i32 = 1;
    const KERN_PROCARGS2: i32 = 49;
    unsafe extern "C" {
        fn sysctl(
            name: *const i32,
            namelen: u32,
            oldp: *mut u8,
            oldlenp: *mut usize,
            newp: *const u8,
            newlen: usize,
        ) -> i32;
    }

    let pid_i32 = i32::try_from(pid).ok()?;
    let mib = [CTL_KERN, KERN_PROCARGS2, pid_i32];
    let mut size: usize = 0;
    // SAFETY: Standard Darwin `KERN_PROCARGS2` size probe with null `oldp`.
    let rc = unsafe {
        sysctl(
            mib.as_ptr(),
            mib.len() as u32,
            std::ptr::null_mut(),
            &raw mut size,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0_u8; size];
    // SAFETY: `buf` has capacity `size` matching `&raw mut size`.
    let rc = unsafe {
        sysctl(
            mib.as_ptr(),
            mib.len() as u32,
            buf.as_mut_ptr(),
            &raw mut size,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 || size < 4 || size > buf.len() {
        return None;
    }
    buf.truncate(size);
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if argc <= 0 || argc > 10_000 {
        return None;
    }
    let argc_usize = usize::try_from(argc).ok()?;
    let mut idx = 4;
    // Skip `exec_path` and its trailing NUL alignment padding to reach `argv[0]`.
    while idx < buf.len() && buf[idx] != 0 {
        idx += 1;
    }
    while idx < buf.len() && buf[idx] == 0 {
        idx += 1;
    }
    let mut argv = Vec::with_capacity(argc_usize.min(64));
    for _ in 0..argc_usize {
        if idx >= buf.len() {
            return None;
        }
        let start = idx;
        while idx < buf.len() && buf[idx] != 0 {
            idx += 1;
        }
        if idx >= buf.len() {
            return None;
        }
        argv.push(
            OsString::from_vec(buf[start..idx].to_vec())
                .to_string_lossy()
                .into_owned(),
        );
        idx += 1;
    }
    Some(argv)
}

#[cfg(target_os = "linux")]
fn verified_process_argv(pid: u32) -> Option<Vec<String>> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let slice = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    let argv: Vec<String> = slice
        .split(|&b| b == 0)
        .map(|part| {
            OsString::from_vec(part.to_vec())
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    if argv.is_empty() { None } else { Some(argv) }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn verified_process_argv(_pid: u32) -> Option<Vec<String>> {
    None
}

fn mcp_process_matches_host_verified(
    argv: &[&str],
    verified_exe: Option<&Path>,
    paths: &HostPaths,
) -> bool {
    let Some((&argv0, rest)) = argv.split_first() else {
        return false;
    };
    let target_bin = canonicalize_binary_path(&paths.installed_binary_path());

    // 1. Verify executable identity strictly; fail closed whenever ambiguous (reject relative
    //    `argv0` unconditionally when kernel exe identity is unavailable, even if FIRECLICK_HOME is relative).
    if let Some(exe) = verified_exe {
        if !exe.is_absolute() || canonicalize_binary_path(exe) != target_bin {
            return false;
        }
    } else {
        let argv0_path = Path::new(argv0);
        if !argv0_path.is_absolute() || canonicalize_binary_path(argv0_path) != target_bin {
            return false;
        }
    }

    // 2. Verify actual `mcp` subcommand position from exact NUL-delimited argv boundaries.
    is_mcp_subcommand_tokens(rest.iter().copied())
}

#[derive(Debug, Clone)]
struct CapturedMcpProcess {
    pid: u32,
    exe: PathBuf,
    argv: Vec<String>,
}

fn inspect_mcp_processes_for_host_captured(paths: &HostPaths) -> Vec<CapturedMcpProcess> {
    let my_pid = std::process::id();
    let Ok(output) = Command::new("ps").args(["-eo", "pid="]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(pid) = line.trim().parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        // Fail closed unless both kernel executable path and exact native argv are available.
        let Some(exe) = verified_process_exe(pid) else {
            continue;
        };
        let Some(argv) = verified_process_argv(pid) else {
            continue;
        };
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        if mcp_process_matches_host_verified(&argv_refs, Some(&exe), paths) {
            out.push(CapturedMcpProcess { pid, exe, argv });
        }
    }
    out
}

pub fn inspect_mcp_processes_for_host(paths: &HostPaths) -> Vec<McpProcessStatus> {
    inspect_mcp_processes_for_host_captured(paths)
        .into_iter()
        .map(|p| McpProcessStatus {
            pid: p.pid,
            command: p.argv.join(" "),
        })
        .collect()
}

fn is_fireclick_mcp_command(cmd: &str) -> bool {
    let mut tokens = cmd.split_whitespace();
    let Some(first) = tokens.next() else {
        return false;
    };
    let bin_name = Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(first);
    if bin_name != "fireclick" {
        return false;
    }
    is_mcp_subcommand_tokens(tokens)
}

pub fn check_latest_release(
    current_version: &str,
    api_url_override: Option<&str>,
) -> RemoteReleaseStatus {
    let api_url = api_url_override
        .map(ToString::to_string)
        .or_else(|| env::var("FIRECLICK_RELEASE_API_URL").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_API_URL.to_string());

    let res: Result<(String, String), String> = (|| {
        let client = build_http_client(Duration::from_secs(10), Duration::from_secs(15));
        let url_clone = api_url.clone();
        let bytes: Vec<u8> = block_on_io(async move {
            let resp = client
                .get(&url_clone)
                .header("Accept", "application/vnd.github+json")
                .header(
                    "User-Agent",
                    format!("fireclick/{}", env!("CARGO_PKG_VERSION")),
                )
                .send()
                .await
                .map_err(|e| format!("request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {} from {}", resp.status(), url_clone));
            }
            read_response_bytes_limited(resp, MAX_API_JSON_BYTES).await
        })?;

        let val: Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("invalid release JSON: {e}"))?;
        let tag = val
            .get("tag_name")
            .and_then(Value::as_str)
            .ok_or_else(|| "release JSON missing 'tag_name'".to_string())?;
        let (ver, norm_tag) = normalize_tag(tag).map_err(|e| e.to_string())?;
        Ok((norm_tag, ver))
    })();

    match res {
        Ok((latest_tag, latest_ver)) => {
            let update_available = match (parse_semver(current_version), parse_semver(&latest_ver))
            {
                (Some(cur), Some(lat)) => lat > cur,
                _ => latest_ver != current_version,
            };
            RemoteReleaseStatus {
                checked: true,
                latest_tag: Some(latest_tag),
                latest_version: Some(latest_ver),
                current_version: current_version.to_string(),
                update_available,
                source: api_url,
                error: None,
            }
        }
        Err(err) => RemoteReleaseStatus {
            checked: false,
            latest_tag: None,
            latest_version: None,
            current_version: current_version.to_string(),
            update_available: false,
            source: api_url,
            error: Some(err),
        },
    }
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

fn file_sha256_hex(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(format!("{:x}", hasher.finalize()))
}

fn verify_sha256_hex(
    bytes: &[u8],
    sidecar_text: &str,
    asset_name: &str,
) -> Result<String, CliError> {
    let expected = sidecar_text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(CliError::Usage(format!(
            "invalid SHA-256 sidecar for {asset_name}"
        )));
    }
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual = format!("{:x}", hasher.finalize());
    if actual != expected {
        return Err(CliError::Usage(format!(
            "SHA-256 verification failed for {asset_name}: expected {expected}, got {actual}"
        )));
    }
    Ok(actual)
}

fn download_verified_asset(
    base_url: &str,
    asset_name: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, CliError> {
    let trimmed_base = base_url.trim_end_matches('/');
    let asset_url = format!("{trimmed_base}/{asset_name}");
    let sha_url = format!("{trimmed_base}/{asset_name}.sha256");

    let client = build_http_client(Duration::from_secs(10), Duration::from_secs(60));

    let (asset_bytes, sha_bytes): (Vec<u8>, Vec<u8>) = block_on_io(async move {
        let sha_resp = client
            .get(&sha_url)
            .header(
                "User-Agent",
                format!("fireclick/{}", env!("CARGO_PKG_VERSION")),
            )
            .send()
            .await
            .map_err(|e| format!("failed to fetch {sha_url}: {e}"))?;
        if !sha_resp.status().is_success() {
            return Err(format!(
                "missing or unreadable checksum sidecar at {sha_url} (HTTP {})",
                sha_resp.status()
            ));
        }
        let sha_raw = read_response_bytes_limited(sha_resp, MAX_SIDECAR_BYTES)
            .await
            .map_err(|e| format!("failed reading {sha_url}: {e}"))?;

        let asset_resp = client
            .get(&asset_url)
            .header(
                "User-Agent",
                format!("fireclick/{}", env!("CARGO_PKG_VERSION")),
            )
            .send()
            .await
            .map_err(|e| format!("failed to fetch {asset_url}: {e}"))?;
        if !asset_resp.status().is_success() {
            return Err(format!(
                "failed to download {asset_url} (HTTP {})",
                asset_resp.status()
            ));
        }
        let asset_raw = read_response_bytes_limited(asset_resp, max_bytes)
            .await
            .map_err(|e| format!("failed reading {asset_url}: {e}"))?;

        Ok::<(Vec<u8>, Vec<u8>), String>((asset_raw, sha_raw))
    })
    .map_err(CliError::Usage)?;

    let sidecar_str = String::from_utf8(sha_bytes).map_err(|e| {
        CliError::Usage(format!("non-UTF-8 checksum sidecar for {asset_name}: {e}"))
    })?;
    let _ = verify_sha256_hex(&asset_bytes, &sidecar_str, asset_name)?;
    Ok(asset_bytes)
}

fn extract_tar_gz_safe(archive_bytes: &[u8], stage_dir: &Path) -> Result<(), CliError> {
    extract_tar_gz_safe_with_limits(
        archive_bytes,
        stage_dir,
        MAX_TAR_ENTRIES,
        MAX_DECOMPRESSED_ARCHIVE_BYTES,
    )
}

fn extract_tar_gz_safe_with_limits(
    archive_bytes: &[u8],
    stage_dir: &Path,
    max_entries: usize,
    max_decompressed_bytes: u64,
) -> Result<(), CliError> {
    fs::create_dir_all(stage_dir)?;
    let canon_stage = fs::canonicalize(stage_dir)?;

    let gz = flate2::read::GzDecoder::new(io::Cursor::new(archive_bytes));
    // Hard-cap total decompressed stream bytes from gzip to defeat compression bombs before RAM/disk exhaustion.
    let limited_gz = gz.take(max_decompressed_bytes.saturating_add(1));
    let mut archive = tar::Archive::new(limited_gz);
    archive.set_preserve_permissions(false);
    archive.set_preserve_mtime(false);
    archive.set_unpack_xattrs(false);

    let entries = archive
        .entries()
        .map_err(|e| CliError::Usage(format!("corrupt tar.gz archive: {e}")))?;

    let mut entry_count = 0usize;
    let mut total_bytes = 0u64;

    for raw_entry in entries {
        let entry =
            raw_entry.map_err(|e| CliError::Usage(format!("corrupt tar.gz archive entry: {e}")))?;
        entry_count += 1;
        if entry_count > max_entries {
            return Err(CliError::Usage(format!(
                "refusing tar archive exceeding maximum entry limit ({max_entries})"
            )));
        }

        let entry_type = entry.header().entry_type();
        if !matches!(
            entry_type,
            tar::EntryType::Regular | tar::EntryType::Directory
        ) {
            return Err(CliError::Usage(format!(
                "refusing tar archive containing disallowed entry type {entry_type:?}"
            )));
        }

        let path_bytes = entry.path_bytes();
        if path_bytes.contains(&0) {
            return Err(CliError::Usage(
                "refusing tar archive containing NUL byte in path".into(),
            ));
        }

        let entry_path = entry
            .path()
            .map_err(|e| CliError::Usage(format!("invalid tar entry path: {e}")))?
            .into_owned();
        let mut clean_rel = PathBuf::new();
        for comp in entry_path.components() {
            match comp {
                Component::RootDir | Component::Prefix(_) | Component::ParentDir => {
                    return Err(CliError::Usage(format!(
                        "refusing tar archive with unsafe path entry '{}'",
                        entry_path.display()
                    )));
                }
                Component::CurDir => {}
                Component::Normal(part) => clean_rel.push(part),
            }
        }

        if clean_rel.as_os_str().is_empty() {
            continue;
        }

        let dest = stage_dir.join(&clean_rel);
        if entry_type == tar::EntryType::Directory {
            fs::create_dir_all(&dest)?;
            let canon_dest = fs::canonicalize(&dest)?;
            if !canon_dest.starts_with(&canon_stage) {
                return Err(CliError::Usage(format!(
                    "refusing tar directory escaping stage dir: '{}'",
                    clean_rel.display()
                )));
            }
            continue;
        }

        let declared_size = entry
            .header()
            .size()
            .map_err(|e| CliError::Usage(format!("invalid tar entry size: {e}")))?;
        if total_bytes
            .checked_add(declared_size)
            .is_none_or(|sum| sum > max_decompressed_bytes)
        {
            return Err(CliError::Usage(format!(
                "refusing tar archive exceeding maximum decompressed size ({max_decompressed_bytes} bytes)"
            )));
        }

        let parent = dest.parent().ok_or_else(|| {
            CliError::Usage(format!(
                "tar entry '{}' has no parent directory",
                clean_rel.display()
            ))
        })?;
        fs::create_dir_all(parent)?;
        let canon_parent = fs::canonicalize(parent)?;
        if !canon_parent.starts_with(&canon_stage) {
            return Err(CliError::Usage(format!(
                "refusing tar entry escaping stage dir: '{}'",
                clean_rel.display()
            )));
        }

        if let Ok(meta) = fs::symlink_metadata(&dest)
            && meta.file_type().is_symlink()
        {
            return Err(CliError::Usage(format!(
                "refusing to overwrite symlink in stage dir: '{}'",
                clean_rel.display()
            )));
        }

        let remaining = max_decompressed_bytes.saturating_sub(total_bytes);
        #[cfg(unix)]
        let entry_mode = entry.header().mode().ok();
        let mut out_file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&dest)?;
        let copied = io::copy(&mut entry.take(remaining.saturating_add(1)), &mut out_file)?;
        total_bytes = total_bytes.saturating_add(copied);
        if total_bytes > max_decompressed_bytes {
            drop(out_file);
            let _ = fs::remove_file(&dest);
            return Err(CliError::Usage(format!(
                "refusing tar archive exceeding maximum decompressed size ({max_decompressed_bytes} bytes)"
            )));
        }
        out_file.flush()?;
        drop(out_file);

        #[cfg(unix)]
        if let Some(mode) = entry_mode {
            use std::os::unix::fs::PermissionsExt;
            // Strip setuid/setgid/sticky bits while preserving standard rwx bits.
            let safe_mode = mode & 0o777;
            if safe_mode != 0 {
                fs::set_permissions(&dest, fs::Permissions::from_mode(safe_mode))?;
            }
        }
    }

    if entry_count == 0 {
        return Err(CliError::Usage("refusing empty tar archive".into()));
    }
    Ok(())
}

struct BinaryInstallOutcome {
    binary_updated: bool,
    binary_changed: bool,
    action: UpdateActionResult,
}

fn reconcile_binary_from_staged_file(
    src_bin: &Path,
    dest_bin: &Path,
    prev_bin_sha: Option<&str>,
    prev_bin_exec: bool,
    target_version: &str,
    updated_detail: String,
) -> Result<BinaryInstallOutcome, CliError> {
    let new_bin_sha = file_sha256_hex(src_bin);
    let sha_matches = prev_bin_sha.is_some() && prev_bin_sha == new_bin_sha.as_deref();
    if sha_matches && prev_bin_exec {
        return Ok(BinaryInstallOutcome {
            binary_updated: false,
            binary_changed: false,
            action: UpdateActionResult {
                target: "binary".to_string(),
                status: "up_to_date".to_string(),
                detail: format!(
                    "binary SHA-256 unchanged at v{target_version} (skipping reinstall & MCP recycle)"
                ),
            },
        });
    }
    install_binary_atomically(src_bin, dest_bin)?;
    if sha_matches {
        Ok(BinaryInstallOutcome {
            binary_updated: true,
            binary_changed: false,
            action: UpdateActionResult {
                target: "binary".to_string(),
                status: "updated".to_string(),
                detail: format!(
                    "repaired non-executable binary permissions at v{target_version} (SHA-256 unchanged; skipping MCP recycle)"
                ),
            },
        })
    } else {
        Ok(BinaryInstallOutcome {
            binary_updated: true,
            binary_changed: true,
            action: UpdateActionResult {
                target: "binary".to_string(),
                status: "updated".to_string(),
                detail: updated_detail,
            },
        })
    }
}

fn install_binary_atomically(src_bin: &Path, dest_bin: &Path) -> Result<(), CliError> {
    if let Some(parent) = dest_bin.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_dest = dest_bin.with_file_name(format!("fireclick.new.{}", std::process::id()));
    let copy_res = (|| -> Result<(), CliError> {
        fs::copy(src_bin, &tmp_dest)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_dest, fs::Permissions::from_mode(0o755))?;
        }
        let f = fs::File::open(&tmp_dest)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&tmp_dest);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_dest, dest_bin) {
        let _ = fs::remove_file(&tmp_dest);
        return Err(err.into());
    }
    Ok(())
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> Result<(), CliError> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".DS_Store" || name_str == "node_modules" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_filtered(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
            #[cfg(unix)]
            {
                let perms = fs::metadata(&src_path)?.permissions();
                fs::set_permissions(&dst_path, perms)?;
            }
        } else if file_type.is_symlink() {
            // Dereference symlinks inside repo plugin trees so staged bundles are self-contained.
            if src_path.is_dir() {
                copy_dir_filtered(&src_path, &dst_path)?;
            } else if src_path.is_file() {
                fs::copy(&src_path, &dst_path)?;
                #[cfg(unix)]
                {
                    let perms = fs::metadata(&src_path)?.permissions();
                    fs::set_permissions(&dst_path, perms)?;
                }
            }
        }
    }
    Ok(())
}

fn stage_plugins_from_repo(repo_root: &Path, stage_dir: &Path) -> Result<(), CliError> {
    fs::create_dir_all(stage_dir.join(".claude-plugin"))?;
    fs::create_dir_all(stage_dir.join(".agents/plugins"))?;
    fs::create_dir_all(stage_dir.join("plugins"))?;

    let claude_mkt = repo_root.join(".claude-plugin/marketplace.json");
    if claude_mkt.is_file() {
        fs::copy(
            &claude_mkt,
            stage_dir.join(".claude-plugin/marketplace.json"),
        )?;
    }
    let agents_mkt = repo_root.join(".agents/plugins/marketplace.json");
    if agents_mkt.is_file() {
        fs::copy(
            &agents_mkt,
            stage_dir.join(".agents/plugins/marketplace.json"),
        )?;
    }

    for dir in [
        "antigravity",
        "claude-code",
        "codex",
        "grok",
        "pi",
        "pi-roam",
    ] {
        let src_dir = repo_root.join("plugins").join(dir);
        if !src_dir.is_dir() {
            return Err(CliError::Usage(format!(
                "missing expected plugin directory '{}' in --from-repo '{}'",
                src_dir.display(),
                repo_root.display()
            )));
        }
        copy_dir_filtered(&src_dir, &stage_dir.join("plugins").join(dir))?;
    }
    Ok(())
}

fn swap_directory_atomically(staged_dir: &Path, target_dir: &Path) -> Result<(), CliError> {
    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    let backup_dir = target_dir.with_file_name(format!(
        "{}.prev.{}",
        target_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("plugins"),
        std::process::id()
    ));
    if backup_dir.exists() {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    let had_existing = target_dir.exists();
    if had_existing {
        fs::rename(target_dir, &backup_dir)?;
    }
    if let Err(err) = fs::rename(staged_dir, target_dir) {
        if had_existing && backup_dir.exists() {
            let _ = fs::rename(&backup_dir, target_dir);
        }
        return Err(err.into());
    }
    if backup_dir.exists() {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    Ok(())
}

fn write_file_atomically(path: &Path, content: &[u8]) -> Result<(), CliError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    let mut f = fs::File::create(&tmp)?;
    f.write_all(content)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)?;
    Ok(())
}

fn run_harness_cmd(
    bin: &Path,
    args: &[&str],
    paths: &HostPaths,
) -> Result<(bool, String), CliError> {
    let out = Command::new(bin)
        .args(args)
        .env("HOME", &paths.home_dir)
        .env("PATH", &paths.path_env)
        .env("FIRECLICK_HOME", &paths.fireclick_home)
        .output()
        .map_err(|e| CliError::Usage(format!("failed to run '{}': {e}", bin.display())))?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let combined = if stderr.is_empty() { stdout } else { stderr };
    Ok((out.status.success(), combined))
}

fn reconcile_antigravity(
    paths: &HostPaths,
    plugin_root: &Path,
) -> Result<UpdateActionResult, CliError> {
    let src = plugin_root.join("plugins/antigravity");
    if !src.is_dir() {
        return Ok(UpdateActionResult {
            target: "antigravity".to_string(),
            status: "failed".to_string(),
            detail: format!("plugin source missing at {}", src.display()),
        });
    }
    let plugins_dir = paths.home_dir.join(".gemini/config/plugins");
    fs::create_dir_all(&plugins_dir)?;
    let target = plugins_dir.join("fireclick");

    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&target);
        } else if meta.is_dir() {
            fs::remove_dir_all(&target)?;
        } else {
            fs::remove_file(&target)?;
        }
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&src, &target)?;
    }
    #[cfg(not(unix))]
    {
        return Ok(UpdateActionResult {
            target: "antigravity".to_string(),
            status: "failed".to_string(),
            detail: "symlink installation is only supported on Unix hosts".to_string(),
        });
    }

    Ok(UpdateActionResult {
        target: "antigravity".to_string(),
        status: "updated".to_string(),
        detail: format!("linked {} -> {}", target.display(), src.display()),
    })
}

fn reconcile_claude(paths: &HostPaths, plugin_root: &Path) -> Result<UpdateActionResult, CliError> {
    let Some(claude_bin) = find_executable_in_path("claude", &paths.path_env) else {
        return Ok(UpdateActionResult {
            target: "claude".to_string(),
            status: "skipped".to_string(),
            detail: "`claude` CLI not found on PATH".to_string(),
        });
    };

    let known_path = paths
        .home_dir
        .join(".claude/plugins/known_marketplaces.json");
    let root_str = plugin_root.display().to_string();
    let existing_loc = fs::read_to_string(&known_path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| {
            v.get("fireclick-plugins").and_then(|entry| {
                entry
                    .get("installLocation")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        entry
                            .get("source")
                            .and_then(|s| s.get("path"))
                            .and_then(Value::as_str)
                    })
                    .map(ToString::to_string)
            })
        });

    match existing_loc.as_deref() {
        None => {
            let _ = run_harness_cmd(
                &claude_bin,
                &["plugin", "marketplace", "add", &root_str],
                paths,
            );
        }
        Some(loc) if loc != root_str => {
            let _ = run_harness_cmd(
                &claude_bin,
                &["plugin", "marketplace", "remove", "fireclick-plugins"],
                paths,
            );
            let _ = run_harness_cmd(
                &claude_bin,
                &["plugin", "marketplace", "add", &root_str],
                paths,
            );
        }
        Some(_) => {
            let _ = run_harness_cmd(
                &claude_bin,
                &["plugin", "marketplace", "update", "fireclick-plugins"],
                paths,
            );
        }
    }

    let (ok, msg) = run_harness_cmd(
        &claude_bin,
        &["plugin", "update", "fireclick@fireclick-plugins"],
        paths,
    )?;
    if ok {
        return Ok(UpdateActionResult {
            target: "claude".to_string(),
            status: "updated".to_string(),
            detail: "updated fireclick@fireclick-plugins".to_string(),
        });
    }

    let (inst_ok, inst_msg) = run_harness_cmd(
        &claude_bin,
        &["plugin", "install", "fireclick@fireclick-plugins"],
        paths,
    )?;
    if inst_ok {
        Ok(UpdateActionResult {
            target: "claude".to_string(),
            status: "updated".to_string(),
            detail: "installed fireclick@fireclick-plugins".to_string(),
        })
    } else {
        Ok(UpdateActionResult {
            target: "claude".to_string(),
            status: "failed".to_string(),
            detail: format!("update failed ({msg}); install failed ({inst_msg})"),
        })
    }
}

fn reconcile_codex(paths: &HostPaths, plugin_root: &Path) -> Result<UpdateActionResult, CliError> {
    let Some(codex_bin) = find_executable_in_path("codex", &paths.path_env) else {
        return Ok(UpdateActionResult {
            target: "codex".to_string(),
            status: "skipped".to_string(),
            detail: "`codex` CLI not found on PATH".to_string(),
        });
    };

    let config_path = paths.home_dir.join(".codex/config.toml");
    let root_str = plugin_root.display().to_string();
    let current_source = fs::read_to_string(&config_path)
        .ok()
        .and_then(|t| toml::from_str::<toml::Value>(&t).ok())
        .and_then(|v| {
            v.get("marketplaces")
                .and_then(|m| m.get("fireclick-plugins"))
                .and_then(|e| e.get("source"))
                .and_then(toml::Value::as_str)
                .map(ToString::to_string)
        });

    match current_source.as_deref() {
        None => {
            let _ = run_harness_cmd(
                &codex_bin,
                &["plugin", "marketplace", "add", &root_str],
                paths,
            );
        }
        Some(loc) if loc != root_str => {
            let _ = run_harness_cmd(
                &codex_bin,
                &["plugin", "marketplace", "remove", "fireclick-plugins"],
                paths,
            );
            let _ = run_harness_cmd(
                &codex_bin,
                &["plugin", "marketplace", "add", &root_str],
                paths,
            );
        }
        Some(_) => {}
    }

    // Remove stale local cache entry first so `codex plugin add` copies the fresh plugin version.
    let _ = run_harness_cmd(
        &codex_bin,
        &["plugin", "remove", "fireclick@fireclick-plugins"],
        paths,
    );
    let (ok, msg) = run_harness_cmd(
        &codex_bin,
        &["plugin", "add", "fireclick@fireclick-plugins"],
        paths,
    )?;

    if ok {
        Ok(UpdateActionResult {
            target: "codex".to_string(),
            status: "updated".to_string(),
            detail: "re-installed fireclick@fireclick-plugins".to_string(),
        })
    } else {
        Ok(UpdateActionResult {
            target: "codex".to_string(),
            status: "failed".to_string(),
            detail: format!("codex plugin add failed: {msg}"),
        })
    }
}

fn reconcile_grok(paths: &HostPaths, plugin_root: &Path) -> Result<UpdateActionResult, CliError> {
    let Some(grok_bin) = find_executable_in_path("grok", &paths.path_env) else {
        return Ok(UpdateActionResult {
            target: "grok".to_string(),
            status: "skipped".to_string(),
            detail: "`grok` CLI not found on PATH".to_string(),
        });
    };

    let grok_src = plugin_root.join("plugins/grok");
    if !grok_src.is_dir() {
        return Ok(UpdateActionResult {
            target: "grok".to_string(),
            status: "failed".to_string(),
            detail: format!("plugin source missing at {}", grok_src.display()),
        });
    }
    let grok_src_str = grok_src.display().to_string();
    let _ = run_harness_cmd(&grok_bin, &["plugin", "uninstall", "fireclick"], paths);
    let (ok, msg) = run_harness_cmd(
        &grok_bin,
        &["plugin", "install", &grok_src_str, "--trust"],
        paths,
    )?;

    if ok {
        Ok(UpdateActionResult {
            target: "grok".to_string(),
            status: "updated".to_string(),
            detail: format!("installed from {grok_src_str}"),
        })
    } else {
        Ok(UpdateActionResult {
            target: "grok".to_string(),
            status: "failed".to_string(),
            detail: format!("grok plugin install failed: {msg}"),
        })
    }
}

fn reconcile_pi(paths: &HostPaths, plugin_root: &Path) -> Result<UpdateActionResult, CliError> {
    let pi_src = plugin_root.join("plugins/pi");
    if !pi_src.join("index.ts").is_file() {
        return Ok(UpdateActionResult {
            target: "pi".to_string(),
            status: "failed".to_string(),
            detail: format!("Pi plugin missing index.ts at {}", pi_src.display()),
        });
    }
    let pi_src_str = pi_src.display().to_string();
    let settings_path = paths.home_dir.join(".pi/agent/settings.json");
    let mut root: Value = if settings_path.is_file() {
        let raw = fs::read_to_string(&settings_path)?;
        serde_json::from_str(&raw).map_err(|e| {
            CliError::Usage(format!("failed to parse {}: {e}", settings_path.display()))
        })?
    } else {
        json!({})
    };

    let Some(obj) = root.as_object_mut() else {
        return Ok(UpdateActionResult {
            target: "pi".to_string(),
            status: "failed".to_string(),
            detail: format!("{} is not a JSON object", settings_path.display()),
        });
    };

    let pkgs = obj
        .entry("packages".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(arr) = pkgs.as_array_mut() else {
        return Ok(UpdateActionResult {
            target: "pi".to_string(),
            status: "failed".to_string(),
            detail: format!("'packages' in {} is not an array", settings_path.display()),
        });
    };

    let mut replaced = false;
    let mut already_exact = false;
    for entry in arr.iter_mut() {
        if let Some(s) = entry.as_str()
            && is_fireclick_pi_package(s)
        {
            if s == pi_src_str {
                already_exact = true;
            } else {
                *entry = Value::String(pi_src_str.clone());
                replaced = true;
            }
            break;
        }
    }

    if already_exact {
        return Ok(UpdateActionResult {
            target: "pi".to_string(),
            status: "up_to_date".to_string(),
            detail: format!("packages already references {pi_src_str}"),
        });
    }
    if !replaced {
        arr.push(Value::String(pi_src_str.clone()));
    }

    let serialized = serde_json::to_string_pretty(&root)? + "\n";
    write_file_atomically(&settings_path, serialized.as_bytes())?;
    Ok(UpdateActionResult {
        target: "pi".to_string(),
        status: "updated".to_string(),
        detail: format!("wired {pi_src_str} in {}", settings_path.display()),
    })
}

struct TempDirCleanup {
    path: PathBuf,
    armed: bool,
}

impl TempDirCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

enum PreparedBinary {
    Skipped,
    UpToDate {
        detail: String,
    },
    DryRun {
        detail: String,
    },
    Ready {
        src_path: PathBuf,
        cleanup: Option<TempDirCleanup>,
        detail: String,
    },
}

enum PreparedPlugins {
    Skipped,
    UpToDate {
        detail: String,
    },
    Failed {
        detail: String,
    },
    DryRun {
        detail: String,
    },
    Ready {
        stage_dir: TempDirCleanup,
        detail: String,
    },
}

fn recycle_captured_mcp_processes(procs: &[CapturedMcpProcess]) -> usize {
    let mut signaled = 0usize;
    let kill_bin = if cfg!(unix) { "/bin/kill" } else { "kill" };
    for proc_info in procs {
        // Guard against PID reuse between pre-replacement capture and SIGTERM delivery using
        // both kernel executable path and exact native NUL-delimited argv comparison.
        if verified_process_exe(proc_info.pid).as_deref() != Some(proc_info.exe.as_path()) {
            continue;
        }
        if verified_process_argv(proc_info.pid).as_deref() != Some(proc_info.argv.as_slice()) {
            continue;
        }
        let status = Command::new(kill_bin)
            .args(["-TERM", &proc_info.pid.to_string()])
            .status();
        if status.is_ok_and(|s| s.success()) {
            signaled += 1;
        }
    }
    signaled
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_semver_handles_optional_v_and_ordering() {
        assert_eq!(parse_semver("0.5.4"), Some((0, 5, 4)));
        assert_eq!(parse_semver("v0.6.0"), Some((0, 6, 0)));
        assert_eq!(parse_semver("v1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("not-a-ver"), None);
        assert!(parse_semver("0.6.0") > parse_semver("0.5.4"));
    }

    #[test]
    fn sha256_verification_accepts_valid_and_rejects_tampered() {
        let data = b"fireclick-archive-bytes";
        let mut h = Sha256::new();
        h.update(data);
        let hex = format!("{:x}", h.finalize());
        let sidecar = format!("{hex}  fireclick-plugins.tar.gz\n");
        assert!(verify_sha256_hex(data, &sidecar, "fireclick-plugins.tar.gz").is_ok());

        let bad_sidecar = format!("{}  fireclick-plugins.tar.gz\n", "0".repeat(64));
        assert!(verify_sha256_hex(data, &bad_sidecar, "fireclick-plugins.tar.gz").is_err());
    }

    #[test]
    fn is_fireclick_mcp_command_matches_only_mcp_subcommand() {
        assert!(is_fireclick_mcp_command("/opt/fireclick/bin/fireclick mcp"));
        assert!(is_fireclick_mcp_command("fireclick --cwd /tmp/repo mcp"));
        assert!(is_fireclick_mcp_command(
            "fireclick --cwd=/tmp/repo --json --backend local mcp"
        ));
        assert!(!is_fireclick_mcp_command("fireclick doctor"));
        assert!(!is_fireclick_mcp_command("fireclick ui --filter mcp"));
        assert!(!is_fireclick_mcp_command("fireclick --cwd mcp doctor"));
        assert!(!is_fireclick_mcp_command("fireclick -- mcp"));
        assert!(!is_fireclick_mcp_command("node scripts/mcp.js"));
    }

    #[test]
    fn parse_harness_list_supports_aliases_and_all() {
        let parsed = parse_harness_list(&["agy,claude-code".into(), "codex".into()]);
        assert_eq!(
            parsed.ok(),
            Some(vec![
                HarnessKind::Antigravity,
                HarnessKind::Claude,
                HarnessKind::Codex
            ])
        );
        assert_eq!(parse_harness_list(&["all".into()]).ok(), Some(Vec::new()));
        assert!(parse_harness_list(&["unknown-harness".into()]).is_err());
    }

    #[test]
    fn update_skips_binary_reinstall_and_mcp_recycle_when_sha256_identical_or_plugins_only() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        for d in [
            ".claude-plugin",
            ".agents/plugins",
            "plugins/antigravity",
            "plugins/claude-code/.claude-plugin",
            "plugins/codex/.codex-plugin",
            "plugins/grok/.grok-plugin",
            "plugins/pi",
            "plugins/pi-roam",
            "target/release",
        ] {
            fs::create_dir_all(repo.join(d)).expect("mkdir");
        }
        fs::write(
            repo.join("Cargo.toml"),
            "[workspace.package]\nversion = \"0.8.0\"\n",
        )
        .expect("write Cargo.toml");
        fs::write(
            repo.join("plugins/antigravity/plugin.json"),
            r#"{"name":"fireclick","version":"0.8.0"}"#,
        )
        .expect("write agy manifest");
        fs::write(
            repo.join("plugins/claude-code/.claude-plugin/plugin.json"),
            r#"{"name":"fireclick","version":"0.8.0"}"#,
        )
        .expect("write claude manifest");
        fs::write(
            repo.join("plugins/codex/.codex-plugin/plugin.json"),
            r#"{"name":"fireclick","version":"0.8.0"}"#,
        )
        .expect("write codex manifest");
        fs::write(
            repo.join("plugins/grok/.grok-plugin/plugin.json"),
            r#"{"name":"fireclick","version":"0.8.0"}"#,
        )
        .expect("write grok manifest");
        fs::write(
            repo.join("plugins/pi/package.json"),
            r#"{"name":"fireclick-pi","version":"0.8.0"}"#,
        )
        .expect("write pi pkg");
        fs::write(
            repo.join("plugins/pi-roam/package.json"),
            r#"{"name":"fireclick-pi-roam","version":"0.8.0"}"#,
        )
        .expect("write pi-roam pkg");
        fs::write(
            repo.join("plugins/pi-roam/plugin.json"),
            r#"{"name":"fireclick.harness","version":"0.8.0"}"#,
        )
        .expect("write pi-roam manifest");
        fs::write(
            repo.join("plugins/pi/index.ts"),
            "export default () => {};\n",
        )
        .expect("write pi index");

        let bin_body = "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.8.0\"}'\n";
        let repo_bin = repo.join("target/release/fireclick");
        fs::write(&repo_bin, bin_body).expect("write repo bin");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&repo_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
        }

        let home = tmp.path().join("home");
        let fc_home = home.join(".agents/fireclick");
        fs::create_dir_all(fc_home.join("bin")).expect("mkdir bin");
        let installed_bin = fc_home.join("bin/fireclick");
        fs::write(&installed_bin, bin_body).expect("seed identical installed bin");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&installed_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
        }

        let paths = HostPaths {
            home_dir: home,
            fireclick_home: fc_home,
            path_env: "/usr/bin:/bin".to_string(),
        };

        // 1. `--from-repo --force` with identical binary SHA-256 must NOT mark binary_updated or recycle MCP.
        let same_sha_rep = run_update(
            &paths,
            &UpdateOptions {
                from_repo: Some(repo.clone()),
                force: true,
                harnesses: vec![HarnessKind::Antigravity],
                ..UpdateOptions::default()
            },
        )
        .expect("same-sha force update");
        assert!(
            !same_sha_rep.binary_updated,
            "identical binary SHA-256 must not mark binary_updated"
        );
        assert_eq!(same_sha_rep.mcp_recycled, 0);
        assert!(render_update_human(&same_sha_rep).contains("skipped recycling"));

        // 2. `--plugins-only --force` must NOT recycle MCP processes.
        let plugins_only_rep = run_update(
            &paths,
            &UpdateOptions {
                from_repo: Some(repo.clone()),
                plugins_only: true,
                force: true,
                harnesses: vec![HarnessKind::Antigravity],
                ..UpdateOptions::default()
            },
        )
        .expect("plugins-only force update");
        assert!(!plugins_only_rep.binary_updated);
        assert_eq!(plugins_only_rep.mcp_recycled, 0);

        // 3. When the repo binary bytes actually change, `--from-repo --force` installs it and marks binary_updated=true.
        fs::write(
            &repo_bin,
            "#!/bin/sh\n# v2\necho '{\"name\":\"fireclick\",\"version\":\"0.8.0\"}'\n",
        )
        .expect("update repo bin bytes");
        let changed_rep = run_update(
            &paths,
            &UpdateOptions {
                from_repo: Some(repo.clone()),
                force: true,
                harnesses: vec![HarnessKind::Antigravity],
                ..UpdateOptions::default()
            },
        )
        .expect("changed-sha force update");
        assert!(changed_rep.binary_updated);
        assert_eq!(file_sha256_hex(&installed_bin), file_sha256_hex(&repo_bin));

        // 4. M6 regression: if installed binary has identical SHA-256 but loses executable bits
        //    (e.g., 0o644), `run_update` MUST repair executable permissions instead of skipping!
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&installed_bin, fs::Permissions::from_mode(0o644))
                .expect("strip exec bit");
            assert!(
                !is_executable_file(&installed_bin),
                "precondition: installed binary must be non-executable"
            );

            let repair_rep = run_update(
                &paths,
                &UpdateOptions {
                    from_repo: Some(repo),
                    force: true,
                    harnesses: vec![HarnessKind::Antigravity],
                    ..UpdateOptions::default()
                },
            )
            .expect("permission-repair force update");
            assert!(
                repair_rep.binary_updated,
                "repairing non-executable binary must report binary_updated=true"
            );
            assert_eq!(
                repair_rep.mcp_recycled, 0,
                "permission-only repair on identical SHA-256 must not recycle MCP processes"
            );
            assert!(
                is_executable_file(&installed_bin),
                "installed binary must be executable again after repair"
            );
            assert!(
                repair_rep.health.installed_binary_exists,
                "final host health must report installed binary healthy"
            );
            assert!(
                repair_rep
                    .actions
                    .iter()
                    .any(|a| a.target == "binary" && a.status == "updated"),
                "expected updated binary action on permission repair, got: {:?}",
                repair_rep.actions
            );
        }
    }

    #[test]
    fn read_staged_plugins_version_requires_all_five_matching_manifests() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        for rel in STAGED_PLUGIN_MANIFESTS {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(&path, r#"{"name":"fireclick","version":"0.9.2"}"#).expect("write");
        }
        assert_eq!(read_staged_plugins_version(root).as_deref(), Some("0.9.2"));

        // Version skew on a single manifest invalidates the whole staged bundle.
        let codex_manifest = root.join("plugins/codex/.codex-plugin/plugin.json");
        fs::write(&codex_manifest, r#"{"name":"fireclick","version":"0.9.1"}"#)
            .expect("write skewed manifest");
        assert_eq!(read_staged_plugins_version(root), None);

        // Missing manifest invalidates the whole staged bundle even if antigravity matches.
        fs::write(&codex_manifest, r#"{"name":"fireclick","version":"0.9.2"}"#)
            .expect("restore codex manifest");
        fs::remove_file(root.join("plugins/pi/package.json")).expect("remove pi manifest");
        assert_eq!(read_staged_plugins_version(root), None);
    }

    #[test]
    fn mcp_process_matches_host_scopes_recycling_to_installed_binary() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home_a = tmp.path().join("home a");
        let fc_a = home_a.join(".agents/fireclick");
        let bin_a = fc_a.join("bin/fireclick");
        fs::create_dir_all(bin_a.parent().expect("parent")).expect("mkdir bin_a");
        fs::write(&bin_a, "#!/bin/sh\n").expect("write bin_a");

        let home_b = tmp.path().join("home-b");
        let fc_b = home_b.join(".agents/fireclick");
        let bin_b = fc_b.join("bin/fireclick");
        fs::create_dir_all(bin_b.parent().expect("parent")).expect("mkdir bin_b");
        fs::write(&bin_b, "#!/bin/sh\n").expect("write bin_b");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin_a, fs::Permissions::from_mode(0o755)).expect("chmod a");
            fs::set_permissions(&bin_b, fs::Permissions::from_mode(0o755)).expect("chmod b");
        }

        let paths_a = HostPaths {
            home_dir: home_a,
            fireclick_home: fc_a.clone(),
            path_env: format!("{}:/usr/bin:/bin", fc_a.join("bin").display()),
        };
        let paths_b = HostPaths {
            home_dir: home_b,
            fireclick_home: fc_b,
            path_env: "/usr/bin:/bin".to_string(),
        };

        let bin_a_str = bin_a.to_string_lossy().into_owned();
        let bin_b_str = bin_b.to_string_lossy().into_owned();

        // Exact NUL-delimited argv matching handles spaces inside --cwd without false positives.
        assert!(mcp_process_matches_host_verified(
            &[&bin_a_str, "--cwd", "/tmp/project dir", "mcp"],
            None,
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &[&bin_a_str, "--cwd", "/tmp/project mcp", "ui"],
            None,
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &[&bin_b_str, "mcp"],
            None,
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &[&bin_a_str, "--cwd", "/tmp/repo", "mcp"],
            None,
            &paths_b
        ));
        assert!(!mcp_process_matches_host_verified(
            &[&bin_a_str, "ui", "--filter", "mcp"],
            None,
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &[&bin_a_str, "--cwd", "mcp", "doctor"],
            None,
            &paths_a
        ));

        // Fail closed when executable identity is relative or bare without kernel-verified exe,
        // even when FIRECLICK_HOME itself is relative.
        assert!(!mcp_process_matches_host_verified(
            &["./fireclick", "mcp"],
            None,
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &["fireclick", "mcp"],
            None,
            &paths_a
        ));
        let rel_paths = HostPaths {
            home_dir: PathBuf::from("."),
            fireclick_home: PathBuf::from(".fc"),
            path_env: "/usr/bin:/bin".to_string(),
        };
        assert!(!mcp_process_matches_host_verified(
            &[".fc/bin/fireclick", "mcp"],
            None,
            &rel_paths
        ));

        // Kernel-verified executable identity accepts bare/relative argv0 ONLY when exe matches
        // target_bin, and overrides spoofed argv0 when exe belongs to another installation.
        assert!(mcp_process_matches_host_verified(
            &["fireclick", "mcp"],
            Some(&bin_a),
            &paths_a
        ));
        assert!(mcp_process_matches_host_verified(
            &["./fireclick", "--cwd", "/tmp/project dir", "mcp"],
            Some(&bin_a),
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &["fireclick", "--cwd", "/tmp/project mcp", "ui"],
            Some(&bin_a),
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &["fireclick", "ui", "--filter", "mcp"],
            Some(&bin_a),
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &["fireclick", "mcp"],
            Some(&bin_b),
            &paths_a
        ));
        assert!(!mcp_process_matches_host_verified(
            &[&bin_a_str, "mcp"],
            Some(&bin_b),
            &paths_a
        ));
    }

    #[test]
    fn prepare_repo_binary_snapshot_isolates_validated_bytes_from_concurrent_repo_writes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let fc_home = home.join(".agents/fireclick");
        let repo_bin = tmp.path().join("repo/target/release/fireclick");
        fs::create_dir_all(repo_bin.parent().expect("parent")).expect("mkdir repo bin");
        let valid_body = "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.9.2\"}'\n";
        fs::write(&repo_bin, valid_body).expect("write valid repo bin");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&repo_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
        }

        let paths = HostPaths {
            home_dir: home,
            fireclick_home: fc_home.clone(),
            path_env: "/usr/bin:/bin".to_string(),
        };

        let (staged_bin, cleanup) =
            prepare_repo_binary_snapshot(&paths, &repo_bin, "0.9.2").expect("snapshot valid bin");
        let staged_sha = file_sha256_hex(&staged_bin).expect("hash staged snapshot");

        // Simulate a concurrent `cargo build` overwriting `target/release/fireclick` with a
        // mismatched/corrupted binary AFTER Phase-1 validation completed.
        fs::write(
            &repo_bin,
            "#!/bin/sh\necho '{\"name\":\"fireclick\",\"version\":\"0.0.0-corrupt\"}'\n",
        )
        .expect("overwrite repo bin");

        // Committing from the validated snapshot must install the original validated bytes.
        let dest_bin = paths.installed_binary_path();
        let outcome = reconcile_binary_from_staged_file(
            &staged_bin,
            &dest_bin,
            None,
            false,
            "0.9.2",
            "installed snapshot".to_string(),
        )
        .expect("commit snapshot");
        assert!(outcome.binary_updated);
        assert_eq!(
            file_sha256_hex(&dest_bin).as_deref(),
            Some(staged_sha.as_str())
        );
        assert_eq!(probe_binary_version(&dest_bin).as_deref(), Some("0.9.2"));

        let stage_dir = cleanup.path().to_path_buf();
        drop(cleanup);
        assert!(
            !stage_dir.exists(),
            "TempDirCleanup must remove binary snapshot directory on drop"
        );
    }

    fn build_gz_tar(
        build_entries: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>),
    ) -> Vec<u8> {
        let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(enc);
        build_entries(&mut builder);
        let enc = builder.into_inner().expect("finish tar");
        enc.finish().expect("finish gz")
    }

    #[test]
    fn extract_tar_gz_safe_accepts_valid_archive_and_strips_suid_bits() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let archive = build_gz_tar(|b| {
            let mut dir_hdr = tar::Header::new_gnu();
            dir_hdr.set_entry_type(tar::EntryType::Directory);
            dir_hdr.set_size(0);
            dir_hdr.set_mode(0o755);
            dir_hdr.set_cksum();
            b.append_data(&mut dir_hdr, "sub", io::empty())
                .expect("dir");

            let body = b"#!/bin/sh\necho ok\n";
            let mut file_hdr = tar::Header::new_gnu();
            file_hdr.set_entry_type(tar::EntryType::Regular);
            file_hdr.set_size(body.len() as u64);
            file_hdr.set_mode(0o4755);
            file_hdr.set_cksum();
            b.append_data(&mut file_hdr, "sub/fireclick", &body[..])
                .expect("file");
        });

        let out = tmp.path().join("stage");
        extract_tar_gz_safe(&archive, &out).expect("valid tar should extract");
        let extracted = out.join("sub/fireclick");
        assert!(extracted.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&extracted).expect("meta").permissions().mode() & 0o7777;
            assert_eq!(mode, 0o755, "setuid bit must be stripped");
        }
    }

    #[test]
    fn extract_tar_gz_safe_rejects_symlinks_traversal_empty_and_oversized() {
        let tmp = tempfile::TempDir::new().expect("tempdir");

        // 1. Symlink entry must be rejected.
        let sym_tar = build_gz_tar(|b| {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Symlink);
            hdr.set_size(0);
            hdr.set_cksum();
            b.append_link(&mut hdr, "evil-link", "/etc/passwd")
                .expect("symlink");
        });
        assert!(
            extract_tar_gz_safe(&sym_tar, &tmp.path().join("s1")).is_err(),
            "symlink tar entry must be rejected"
        );

        // 2. Hardlink entry must be rejected.
        let hard_tar = build_gz_tar(|b| {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Link);
            hdr.set_size(0);
            hdr.set_cksum();
            b.append_link(&mut hdr, "hard-link", "other")
                .expect("hardlink");
        });
        assert!(
            extract_tar_gz_safe(&hard_tar, &tmp.path().join("s2")).is_err(),
            "hardlink tar entry must be rejected"
        );

        // 3. Parent directory traversal must be rejected (build raw header bypassing Builder::append check).
        let trav_tar = build_gz_tar(|b| {
            let body = b"pwned";
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Regular);
            hdr.set_size(body.len() as u64);
            let path_bytes = b"../escape.txt";
            hdr.as_gnu_mut().expect("gnu").name[..path_bytes.len()].copy_from_slice(path_bytes);
            hdr.set_cksum();
            let raw_hdr = hdr.as_bytes().to_vec();
            let inner = b.get_mut();
            inner.write_all(&raw_hdr).expect("hdr");
            let mut padded = vec![0u8; 512];
            padded[..body.len()].copy_from_slice(body);
            inner.write_all(&padded).expect("body");
        });
        assert!(
            extract_tar_gz_safe(&trav_tar, &tmp.path().join("s3")).is_err(),
            "../ traversal entry must be rejected"
        );

        // 4. Empty archive must be rejected.
        let empty_tar = build_gz_tar(|_| {});
        assert!(
            extract_tar_gz_safe(&empty_tar, &tmp.path().join("s4")).is_err(),
            "empty tar archive must be rejected"
        );

        // 5. Decompressed byte cap must be enforced cleanly.
        let big_tar = build_gz_tar(|b| {
            let body = vec![b'A'; 2048];
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Regular);
            hdr.set_size(body.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            b.append_data(&mut hdr, "big.bin", &body[..]).expect("big");
        });
        assert!(
            extract_tar_gz_safe_with_limits(&big_tar, &tmp.path().join("s5"), 16, 1024).is_err(),
            "archive exceeding decompressed byte limit must be rejected"
        );
    }
}
