use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceResolution {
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
    pub fn resolve(cwd: &Path, home: &FireclickHome) -> Self {
        if let Some((toplevel, common_dir)) = resolve_git_roots(cwd) {
            let slug = derive_git_slug(&common_dir, &toplevel);
            let hash = short_sha256_hex(&common_dir.to_string_lossy());
            let project_id = format!("{slug}-{hash}");
            let store_dir = home.stores_dir().join(&project_id);
            let repo_cfg_dir = toplevel.join(".fireclick");

            return Self {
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
        let raw_name = canonical_root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("folder");
        let slug = sanitize_slug(raw_name);
        let hash = short_sha256_hex(&canonical_root.to_string_lossy());
        let project_id = format!("{slug}-{hash}");
        let store_dir = home.stores_dir().join(&project_id);
        let cfg_dir = canonical_root.join(".fireclick");

        Self {
            entries_jsonl_path: cfg_dir.join("entries.jsonl"),
            repo_config_path: cfg_dir.join("config.toml"),
            repo_local_config_path: cfg_dir.join("config.local.toml"),
            workspace_root: canonical_root,
            git_common_dir: None,
            is_git_repo: false,
            project_id,
            store_db_path: store_dir.join("store.db"),
            sessions_db_path: store_dir.join("sessions.db"),
            store_dir,
            user_store_db_path: home.user_store_db_path(),
            user_config_path: home.config_path(),
        }
    }
}

fn resolve_git_roots(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel", "--git-common-dir"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8(output.stdout).ok()?;
    let mut lines = text.lines();
    let toplevel_str = lines.next()?.trim();
    let common_str = lines.next()?.trim();
    if toplevel_str.is_empty() || common_str.is_empty() {
        return None;
    }

    let toplevel_raw = PathBuf::from(toplevel_str);
    let toplevel = fs_err::canonicalize(&toplevel_raw).unwrap_or(toplevel_raw);

    let common_raw = PathBuf::from(common_str);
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

pub fn short_sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultConfig {
    pub enabled: bool,
    pub agent_dir: String,
    pub inbox_dir: String,
    pub writable_dirs: Vec<String>,
    pub exclude_dirs: Vec<String>,
}

impl Default for VaultConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            agent_dir: "_agent".to_string(),
            inbox_dir: "_inbox".to_string(),
            writable_dirs: vec!["_agent".to_string(), "_inbox".to_string()],
            exclude_dirs: vec!["_templates".to_string()],
        }
    }
}

impl VaultConfig {
    /// Checks whether `rel_path` is safely inside one of the configured `writable_dirs`
    /// without traversing upwards (`..`) or targeting hidden dot directories.
    pub fn is_writable_rel_path(&self, rel_path: &str) -> bool {
        let Some(clean) = sanitize_vault_rel_path(rel_path) else {
            return false;
        };
        // Require a nested file path inside an allowed top-level/prefix directory.
        for allowed in &self.writable_dirs {
            let Some(allowed_clean) = sanitize_vault_dir_prefix(allowed) else {
                continue;
            };
            if clean.starts_with(&format!("{allowed_clean}/")) {
                return true;
            }
        }
        false
    }
}

pub fn sanitize_vault_dir_prefix(raw: &str) -> Option<String> {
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

pub fn sanitize_vault_rel_path(raw: &str) -> Option<String> {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

const fn default_model_routing_cache_ttl_secs() -> u64 {
    14_400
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedConfig {
    pub workspace: WorkspaceResolution,
    pub default_layers: Vec<Layer>,
    pub layers: Vec<Layer>,
    pub git_entries_default: bool,
    pub git_entries: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    pub verify_cmd_trusted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_cmd: Option<String>,
    #[serde(default)]
    pub provider_api_key_cmds: BTreeMap<String, String>,
    pub llm: LlmConfig,
    pub embeddings: EmbeddingsConfig,
    pub guardrails: GuardrailsConfig,
    pub vault: VaultConfig,
    #[serde(default)]
    pub backend: BackendConfig,
    #[serde(default)]
    pub model_routing: ModelRoutingConfig,
    #[serde(default)]
    pub portfolio: PortfolioConfig,
    #[serde(default)]
    pub memory: MemoryScopeConfig,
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
struct PartialVaultConfig {
    enabled: Option<bool>,
    agent_dir: Option<String>,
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
struct PartialConfigFile {
    default_layers: Option<Vec<Layer>>,
    layers: Option<Vec<Layer>>,
    git_entries_default: Option<bool>,
    git_entries: Option<bool>,
    verify_cmd: Option<String>,
    api_key_cmd: Option<String>,
    #[serde(default)]
    provider_api_key_cmds: BTreeMap<String, String>,
    llm: Option<PartialLlmConfig>,
    embeddings: Option<PartialEmbeddingsConfig>,
    guardrails: Option<PartialGuardrailsConfig>,
    vault: Option<PartialVaultConfig>,
    backend: Option<PartialBackendConfig>,
    model_routing: Option<PartialModelRoutingConfig>,
    portfolio: Option<PartialPortfolioConfig>,
    memory: Option<PartialMemoryScopeConfig>,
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
        let workspace = WorkspaceResolution::resolve(cwd, home);

        let user_exists = workspace.user_config_path.is_file();
        let repo_exists = workspace.repo_config_path.is_file();
        let local_exists = workspace.repo_local_config_path.is_file();
        let is_unconfigured = !user_exists && !repo_exists;

        let mut default_layers = vec![Layer::Knowledge, Layer::Tasks, Layer::Workflow];
        let mut explicit_layers: Option<Vec<Layer>> = None;
        let mut git_entries_default = false;
        let mut explicit_git_entries: Option<bool> = None;
        let mut verify_cmd: Option<String> = None;
        let mut verify_cmd_from_user = false;
        let mut api_key_cmd: Option<String> = None;
        let mut provider_api_key_cmds: BTreeMap<String, String> = BTreeMap::new();
        let mut llm = LlmConfig::default();
        let mut embeddings = EmbeddingsConfig::default();
        let mut guardrails = GuardrailsConfig::default();
        let mut vault = VaultConfig::default();
        let mut backend_mode = BackendMode::Local;
        let mut backend_url: Option<String> = None;
        let mut backend_url_from_trusted_source = false;
        let mut model_routing = ModelRoutingConfig::default();
        let mut portfolio = PortfolioConfig::default();
        let mut memory = MemoryScopeConfig::default();
        let mut lenses: Vec<LensConfig> = Vec::new();

        for (is_user_cfg, exists, path) in [
            (true, user_exists, &workspace.user_config_path),
            (false, repo_exists, &workspace.repo_config_path),
            (false, local_exists, &workspace.repo_local_config_path),
        ] {
            if !exists {
                continue;
            }
            let raw = fs_err::read_to_string(path)?;
            let parsed: PartialConfigFile = toml::from_str(&raw)?;
            if let Some(v) = parsed.default_layers {
                default_layers = v;
            }
            if let Some(v) = parsed.layers {
                explicit_layers = Some(v);
            }
            if let Some(v) = parsed.git_entries_default {
                git_entries_default = v;
            }
            if let Some(v) = parsed.git_entries {
                explicit_git_entries = Some(v);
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
            if let Some(l) = parsed.llm {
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
                if is_user_cfg && let Some(cmd) = l.api_key_cmd {
                    llm.api_key_cmd = Some(cmd);
                }
            }
            if let Some(e) = parsed.embeddings {
                if let Some(p) = e.provider {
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
                if let Some(th) = g.semantic_diff_threshold {
                    guardrails.semantic_diff_threshold = th;
                }
            }
            if let Some(v_cfg) = parsed.vault {
                if let Some(en) = v_cfg.enabled {
                    vault.enabled = en;
                }
                if let Some(ad) = v_cfg
                    .agent_dir
                    .as_deref()
                    .and_then(sanitize_vault_dir_prefix)
                {
                    vault.agent_dir = ad;
                }
                if let Some(id) = v_cfg
                    .inbox_dir
                    .as_deref()
                    .and_then(sanitize_vault_dir_prefix)
                {
                    vault.inbox_dir = id;
                }
                if let Some(dirs) = v_cfg.writable_dirs {
                    let sanitized: Vec<String> = dirs
                        .iter()
                        .filter_map(|d| sanitize_vault_dir_prefix(d))
                        .collect();
                    // Security boundary: repo-tree configs may restrict writable_dirs or configure explicit safe prefixes,
                    // while hidden dot-folders, wildcards, and parent traversals are always rejected by `sanitize_vault_dir_prefix`.
                    if is_user_cfg || !sanitized.is_empty() {
                        vault.writable_dirs = sanitized;
                    }
                }
                if let Some(ex) = v_cfg.exclude_dirs {
                    vault.exclude_dirs = ex
                        .iter()
                        .filter_map(|d| sanitize_vault_dir_prefix(d))
                        .collect();
                }
            }
            if let Some(b_cfg) = parsed.backend {
                if let Some(m) = b_cfg.mode {
                    backend_mode = m;
                }
                if let Some(u) = b_cfg
                    .url
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    backend_url = Some(u);
                    backend_url_from_trusted_source = is_user_cfg;
                }
            }
            // Security boundary: model routing allowlists/denylists are user-controlled only
            // (untrusted repo-tree `.fireclick/config.toml` cannot expand allowed CLIs or models).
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
            }
            // Security boundary: portfolio remote endpoints are user-controlled only
            // (untrusted repo-tree `.fireclick/config.toml` cannot point portfolio sync at arbitrary URLs).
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
                if let Some(eg) = m_cfg.enforce_global_guardrails {
                    // Security boundary: repo-tree configs cannot silently disable global block/verify guardrails.
                    if is_user_cfg || eg {
                        memory.enforce_global_guardrails = eg;
                    }
                }
                if let Some(iso) = m_cfg.isolated {
                    // Security boundary: repo-tree configs may harden (`isolated = true`) but cannot relax user isolation.
                    if is_user_cfg || iso {
                        memory.isolated = iso;
                    }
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

        if let Some(raw_git_entries) = env_non_empty(env_fn, "FIRECLICK_GIT_ENTRIES") {
            explicit_git_entries = Some(parse_bool_env("FIRECLICK_GIT_ENTRIES", &raw_git_entries)?);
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
            backend_url = Some(raw_url);
            backend_url_from_trusted_source = true;
            if !explicit_env_backend_mode {
                backend_mode = BackendMode::Remote;
            }
        }

        let layers = explicit_layers.unwrap_or_else(|| default_layers.clone());

        let existing_repo_jsonl = workspace.is_git_repo && workspace.entries_jsonl_path.is_file();
        let git_entries = explicit_git_entries
            .unwrap_or(workspace.is_git_repo && (git_entries_default || existing_repo_jsonl));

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
            git_entries_default,
            git_entries,
            verify_cmd,
            verify_cmd_trusted,
            api_key_cmd: effective_api_key_cmd,
            provider_api_key_cmds,
            llm,
            embeddings,
            guardrails,
            vault,
            backend,
            model_routing,
            portfolio,
            memory,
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
}

fn trusted_verify_cmd_path(store_dir: &Path) -> PathBuf {
    store_dir.join("trusted-verify-cmd.sha256")
}

fn trusted_remote_url_path(store_dir: &Path) -> PathBuf {
    store_dir.join("trusted-remote-url.sha256")
}

fn full_sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.trim().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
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
}
