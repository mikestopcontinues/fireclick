use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

use fc_ai::DecisionEngine;
use fc_core::{
    DecisionAnswer, DecisionQuestion, FireclickHome, ModelRoutingConfig, ResolvedConfig,
    resolve_secret, short_sha256_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::runtime::CliError;

pub const MODEL_BANDS_CACHE_SCHEMA_VERSION: u32 = 2;
const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
const EPOCH_BENCHMARKS_ZIP_URL: &str = "https://epoch.ai/data/benchmark_data.zip";
const ARTIFICIAL_ANALYSIS_FREE_URL: &str =
    "https://artificialanalysis.ai/api/v2/language/models/free";
const FETCH_TIMEOUT_SECS: u64 = 12;
const CLI_DISCOVERY_TIMEOUT_MS: u64 = 3_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingAxis {
    Coding,
    General,
    Autonomy,
    Writing,
}

impl RoutingAxis {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "coding" | "code" => Some(Self::Coding),
            "general" | "intelligence" | "reasoning" => Some(Self::General),
            "autonomy" | "agentic" | "horizon" => Some(Self::Autonomy),
            "writing" | "prose" | "editorial" => Some(Self::Writing),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coding => "coding",
            Self::General => "general",
            Self::Autonomy => "autonomy",
            Self::Writing => "writing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingRole {
    Director,
    Architect,
    Executor,
    Scout,
    Critic,
    Verifier,
    Researcher,
    Writer,
    Autonomous,
}

impl RoutingRole {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "director" | "lead" => Some(Self::Director),
            "architect" | "planner" | "plan" => Some(Self::Architect),
            "executor" | "editor" | "implementer" | "worker" => Some(Self::Executor),
            "scout" | "explorer" | "browser" => Some(Self::Scout),
            "critic" | "auditor" | "reviewer" | "review" => Some(Self::Critic),
            "verifier" | "tester" | "test" => Some(Self::Verifier),
            "researcher" | "research" => Some(Self::Researcher),
            "writer" | "author" | "editorial" => Some(Self::Writer),
            "autonomous" | "overnight" | "goal" => Some(Self::Autonomous),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Director => "director",
            Self::Architect => "architect",
            Self::Executor => "executor",
            Self::Scout => "scout",
            Self::Critic => "critic",
            Self::Verifier => "verifier",
            Self::Researcher => "researcher",
            Self::Writer => "writer",
            Self::Autonomous => "autonomous",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingTask {
    Lookup,
    Bugfix,
    Refactor,
    Architecture,
    Concurrency,
    Security,
    Research,
    Writing,
    Overnight,
    Extraction,
}

impl RoutingTask {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lookup" | "triage" | "status" => Some(Self::Lookup),
            "bugfix" | "fix" | "feature" => Some(Self::Bugfix),
            "refactor" | "migration" => Some(Self::Refactor),
            "architecture" | "design" | "rfc" => Some(Self::Architecture),
            "concurrency" | "proof" | "debugging" | "hard-bug" => Some(Self::Concurrency),
            "security" | "audit" | "auth" | "crypto" => Some(Self::Security),
            "research" | "synthesis" => Some(Self::Research),
            "writing" | "docs" | "prose" => Some(Self::Writing),
            "overnight" | "long-horizon" | "goal" => Some(Self::Overnight),
            "extraction" | "classification" | "bulk" => Some(Self::Extraction),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lookup => "lookup",
            Self::Bugfix => "bugfix",
            Self::Refactor => "refactor",
            Self::Architecture => "architecture",
            Self::Concurrency => "concurrency",
            Self::Security => "security",
            Self::Research => "research",
            Self::Writing => "writing",
            Self::Overnight => "overnight",
            Self::Extraction => "extraction",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelBand {
    Band0Apex,
    Band1Workhorse,
    Band2Scout,
    Band3Micro,
    BelowFloor,
    UnscoredNew,
}

impl ModelBand {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Band0Apex => "band0-apex",
            Self::Band1Workhorse => "band1-workhorse",
            Self::Band2Scout => "band2-scout",
            Self::Band3Micro => "band3-micro",
            Self::BelowFloor => "below-floor",
            Self::UnscoredNew => "unscored-new",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AxisScores {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coding: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub general: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writing: Option<f64>,
}

impl AxisScores {
    pub fn get(&self, axis: RoutingAxis) -> Option<f64> {
        match axis {
            RoutingAxis::Coding => self.coding.or(self.general),
            RoutingAxis::General => self.general.or(self.coding),
            RoutingAxis::Autonomy => self.autonomy.or(self.coding).or(self.general),
            RoutingAxis::Writing => self.writing.or(self.general),
        }
    }

    pub fn get_exact(&self, axis: RoutingAxis) -> Option<f64> {
        match axis {
            RoutingAxis::Coding => self.coding,
            RoutingAxis::General => self.general,
            RoutingAxis::Autonomy => self.autonomy,
            RoutingAxis::Writing => self.writing,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CliModelAccess {
    pub cli: String,
    pub cli_model_id: String,
    pub canonical_key: String,
    #[serde(default)]
    pub supported_efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DetectedCli {
    pub name: String,
    pub binary_path: String,
    pub binary_mtime_secs: u64,
    pub allowed: bool,
    pub discovery_source: String,
    #[serde(default)]
    pub models: Vec<CliModelAccess>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogModelVariant {
    pub canonical_key: String,
    pub display_name: String,
    pub family: String,
    pub effort: String,
    pub scores: AxisScores,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_tok_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_cost_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_epoch_s: Option<i64>,
    #[serde(default)]
    pub supported_efforts: Vec<String>,
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelBandsCache {
    pub schema_version: u32,
    pub fetched_at_epoch_s: i64,
    pub cache_ttl_secs: u64,
    pub config_fingerprint: String,
    #[serde(default)]
    pub sources_status: BTreeMap<String, String>,
    #[serde(default)]
    pub detected_clis: Vec<DetectedCli>,
    #[serde(default)]
    pub variants: Vec<CatalogModelVariant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliLaunchOption {
    pub cli: String,
    pub model_arg: String,
    pub effort: String,
    pub command_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandedCandidate {
    pub canonical_key: String,
    pub display_name: String,
    pub family: String,
    pub effort: String,
    pub axis: RoutingAxis,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_cost_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_tok_s: Option<f64>,
    pub band: ModelBand,
    pub pareto_optimal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dominated_by: Option<String>,
    pub allowed: bool,
    #[serde(default)]
    pub available_via: Vec<CliLaunchOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_epoch_s: Option<i64>,
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PromptRoutingSignals {
    pub axis: RoutingAxis,
    /// 0 = lookup/mechanical, 1 = localized routine edit, 2 = multi-file design/refactor, 3 = frontier concurrency/security/architecture
    pub complexity: usize,
    pub complexity_normalized: f64,
    /// "fast_deterministic" | "delayed_or_subjective"
    pub oracle_speed: String,
    /// 0 = read-only, 1 = reversible local edit, 2 = persistent state/auth/security/irreversible
    pub blast_radius: usize,
    pub needs_independence: bool,
    pub independence_prob: f64,
    pub is_pure_classification: bool,
    pub classification_prob: f64,
    pub engine_provider: String,
    pub engine_model: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RouteRequest {
    pub role: RoutingRole,
    pub explicit_role: bool,
    pub task: Option<RoutingTask>,
    pub current_model: Option<String>,
    pub stuck_attempts: u32,
    pub need_alt: bool,
    pub same_family: bool,
    pub cli_filter: Option<String>,
    pub prompt_signals: Option<PromptRoutingSignals>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteRecommendation {
    pub role: RoutingRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<RoutingTask>,
    pub axis: RoutingAxis,
    pub target_band: ModelBand,
    pub family_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<BandedCandidate>,
    #[serde(default)]
    pub alternatives: Vec<BandedCandidate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_signals: Option<PromptRoutingSignals>,
    #[serde(default)]
    pub reasons: Vec<String>,
    pub cache_advice: String,
    pub cache_hit: bool,
    pub stale_fallback: bool,
    pub cache_age_secs: i64,
    pub sources_status: BTreeMap<String, String>,
}

pub fn model_bands_cache_path(home: &FireclickHome) -> PathBuf {
    home.cache_dir().join("model-bands.json")
}

/// Canonicalizes vendor/harness/leaderboard model identifiers into `(canonical_key, extracted_effort)`.
pub fn normalize_model_key_and_effort(raw: &str) -> (String, Option<String>) {
    let mut s = raw.trim().to_ascii_lowercase();
    s = s.trim_start_matches('~').to_string();
    if let Some((_, tail)) = s.rsplit_once('/') {
        s = tail.to_string();
    }
    if let Some((head, _)) = s.split_once(':') {
        s = head.to_string();
    }

    let mut extracted_effort: Option<String> = None;
    for suffix in [
        "_xhigh",
        "_high",
        "_medium",
        "_low",
        "_minimal",
        "_max",
        "_none",
        "_unknown",
        " (xhigh)",
        " (high)",
        " (medium)",
        " (low)",
        " (minimal)",
        " (max)",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            let eff = suffix
                .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_string();
            if eff != "unknown" {
                extracted_effort = Some(eff);
            }
            s = stripped.to_string();
            break;
        }
    }

    let mut norm = String::with_capacity(s.len());
    let mut prev_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            norm.push(ch);
            prev_dash = false;
        } else if !norm.is_empty() && !prev_dash {
            norm.push('-');
            prev_dash = true;
        }
    }
    while norm.ends_with('-') {
        norm.pop();
    }
    for strip in ["-latest", "-preview"] {
        if let Some(trimmed) = norm.strip_suffix(strip) {
            norm = trimmed.to_string();
        }
    }
    (norm, extracted_effort)
}

pub fn normalize_model_key(raw: &str) -> String {
    normalize_model_key_and_effort(raw).0
}

pub fn infer_model_family(raw_or_canonical: &str) -> String {
    let lower = raw_or_canonical.trim().to_ascii_lowercase();
    if let Some((prov, _)) = lower.split_once('/') {
        let p = prov.trim_start_matches('~');
        match p {
            "anthropic" => return "anthropic".to_string(),
            "google" | "google-ai-ultra" | "google-vertex" => return "google".to_string(),
            "openai" | "openai-codex" => return "openai".to_string(),
            "x-ai" | "xai" => return "xai".to_string(),
            "deepseek" => return "deepseek".to_string(),
            "qwen" | "alibaba" => return "qwen".to_string(),
            "mistralai" | "mistral" => return "mistral".to_string(),
            "meta-llama" | "meta" => return "meta".to_string(),
            "moonshotai" | "moonshot" => return "moonshot".to_string(),
            "z-ai" | "zhipu" => return "zhipu".to_string(),
            _ => {}
        }
    }
    let key = normalize_model_key(&lower);
    if key.starts_with("claude") {
        "anthropic".to_string()
    } else if key.starts_with("gemini") {
        "google".to_string()
    } else if key.starts_with("gpt-")
        || key.starts_with("o1")
        || key.starts_with("o3")
        || key.starts_with("o4")
        || key.starts_with("codex")
    {
        "openai".to_string()
    } else if key.starts_with("grok") {
        "xai".to_string()
    } else if key.starts_with("deepseek") {
        "deepseek".to_string()
    } else if key.starts_with("qwen") {
        "qwen".to_string()
    } else if key.starts_with("kimi") {
        "moonshot".to_string()
    } else if key.starts_with("mistral") || key.starts_with("codestral") {
        "mistral".to_string()
    } else if key.starts_with("llama") || key.starts_with("muse") {
        "meta".to_string()
    } else if key.starts_with("glm") {
        "zhipu".to_string()
    } else {
        "other".to_string()
    }
}

/// Computes realistic blended agentic cost per 1M tokens (80% cached reads, 10% fresh input, 10% output),
/// scaled modestly by reasoning effort to reflect thinking-token expansion.
pub fn compute_effective_agentic_cost_per_1m(
    input_per_1m: Option<f64>,
    output_per_1m: Option<f64>,
    cache_read_per_1m: Option<f64>,
    effort: &str,
) -> Option<f64> {
    let inp = input_per_1m?;
    let out = output_per_1m.unwrap_or(inp * 4.0);
    let cache_r = cache_read_per_1m.unwrap_or(inp * 0.10);
    let effort_output_mult = match effort {
        "none" | "minimal" => 0.60,
        "low" => 0.80,
        "high" => 1.35,
        "xhigh" => 1.75,
        "max" | "ultra" => 2.20,
        _ => 1.00,
    };
    let blended = 0.80 * cache_r + 0.10 * inp + 0.10 * out * effort_output_mult;
    Some((blended * 1000.0).round() / 1000.0)
}

fn provider_secret_source_sig(
    config: &ResolvedConfig,
    home: &FireclickHome,
    provider: &str,
    env_vars: &[&str],
) -> String {
    let cmd = config.api_key_cmd_for(provider).unwrap_or("").trim();
    let env_present = env_vars
        .iter()
        .any(|k| env::var(k).is_ok_and(|s| !s.trim().is_empty()));
    let cred_file = home.credentials_dir().join(provider);
    let cred_mtime = fs::metadata(&cred_file)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    format!(
        "{provider}:cmd={cmd}|env={}|cred_mtime={cred_mtime}",
        u8::from(env_present)
    )
}

fn provider_secret_configured(
    config: &ResolvedConfig,
    home: &FireclickHome,
    provider: &str,
    env_vars: &[&str],
) -> bool {
    config
        .api_key_cmd_for(provider)
        .is_some_and(|c| !c.trim().is_empty())
        || env_vars
            .iter()
            .any(|k| env::var(k).is_ok_and(|s| !s.trim().is_empty()))
        || home.credentials_dir().join(provider).is_file()
}

pub fn aa_key_source_signature(config: &ResolvedConfig, home: &FireclickHome) -> String {
    let aa = provider_secret_source_sig(
        config,
        home,
        "artificial-analysis",
        &["ARTIFICIAL_ANALYSIS_API_KEY", "AA_API_KEY"],
    );
    let google = provider_secret_source_sig(
        config,
        home,
        "google",
        &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
    );
    let openrouter =
        provider_secret_source_sig(config, home, "openrouter", &["OPENROUTER_API_KEY"]);
    let fm = u8::from(fc_ai::macos_fm_available());
    format!("{aa};{google};{openrouter};fm={fm}")
}

pub fn compute_config_fingerprint(
    cfg: &ModelRoutingConfig,
    detected_clis: &[DetectedCli],
    aa_key_source_sig: &str,
) -> String {
    let mut hasher = Sha256::new();
    let cfg_json = serde_json::to_string(cfg).unwrap_or_default();
    hasher.update(cfg_json.as_bytes());
    hasher.update(b"|aa:");
    hasher.update(aa_key_source_sig.as_bytes());
    for cli in detected_clis {
        hasher.update(b"|");
        hasher.update(cli.name.as_bytes());
        hasher.update(b":");
        hasher.update(cli.binary_path.as_bytes());
        hasher.update(b":");
        hasher.update(cli.binary_mtime_secs.to_string().as_bytes());
        hasher.update(b":");
        hasher.update(if cli.allowed { b"1" } else { b"0" });
    }
    let hex = format!("{:x}", hasher.finalize());
    hex.chars().take(16).collect()
}

fn find_in_path(bin: &str) -> Option<(PathBuf, u64)> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            let mtime = fs::metadata(&candidate)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            return Some((candidate, mtime));
        }
    }
    None
}

fn run_bounded_stdout(bin: &Path, args: &[&str], timeout_ms: u64) -> Option<String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout_pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let mut r = stdout_pipe;
        let _ = r.read_to_string(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let buf = reader.join().ok()?;
                return status.success().then_some(buf);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

fn discover_pi_models(bin: &Path) -> Vec<CliModelAccess> {
    let Some(stdout) = run_bounded_stdout(bin, &["--list-models"], CLI_DISCOVERY_TIMEOUT_MS) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for line in stdout.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let provider = parts[0].trim();
        let model = parts[1].trim();
        if provider.is_empty() || model.is_empty() {
            continue;
        }
        let full_id = format!("{provider}/{model}");
        if !seen.insert(full_id.clone()) {
            continue;
        }
        let thinking = parts.get(4).is_some_and(|v| v.eq_ignore_ascii_case("yes"));
        let efforts = if thinking {
            vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string(),
                "xhigh".to_string(),
            ]
        } else {
            vec!["default".to_string()]
        };
        out.push(CliModelAccess {
            cli: "pi".to_string(),
            cli_model_id: full_id,
            canonical_key: normalize_model_key(model),
            supported_efforts: efforts,
            provider_prefix: Some(provider.to_string()),
        });
    }
    out
}

fn discover_codex_models() -> (String, Vec<CliModelAccess>) {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return ("codex-defaults".to_string(), Vec::new());
    };
    let cache_path = home.join(".codex").join("models_cache.json");
    let Ok(raw) = fs::read_to_string(&cache_path) else {
        return ("codex-no-cache".to_string(), Vec::new());
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return ("codex-invalid-cache".to_string(), Vec::new());
    };
    let mut out = Vec::new();
    if let Some(arr) = val.get("models").and_then(Value::as_array) {
        for m in arr {
            let Some(slug) = m.get("slug").and_then(Value::as_str) else {
                continue;
            };
            let efforts: Vec<String> = m
                .get("supported_reasoning_levels")
                .and_then(Value::as_array)
                .map_or_else(
                    || vec!["low".to_string(), "medium".to_string(), "high".to_string()],
                    |levels| {
                        levels
                            .iter()
                            .filter_map(|l| l.get("effort").and_then(Value::as_str))
                            .map(ToString::to_string)
                            .collect()
                    },
                );
            out.push(CliModelAccess {
                cli: "codex".to_string(),
                cli_model_id: slug.to_string(),
                canonical_key: normalize_model_key(slug),
                supported_efforts: efforts,
                provider_prefix: Some("openai".to_string()),
            });
        }
    }
    ("~/.codex/models_cache.json".to_string(), out)
}

fn discover_opencode_models(bin: &Path) -> Vec<CliModelAccess> {
    let Some(stdout) = run_bounded_stdout(bin, &["models"], CLI_DISCOVERY_TIMEOUT_MS) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.contains('/') || trimmed.contains(' ') {
            continue;
        }
        if !seen.insert(trimmed.to_string()) {
            continue;
        }
        let (prov, model) = trimmed.split_once('/').unwrap_or(("", trimmed));
        out.push(CliModelAccess {
            cli: "opencode".to_string(),
            cli_model_id: trimmed.to_string(),
            canonical_key: normalize_model_key(model),
            supported_efforts: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
            provider_prefix: Some(prov.to_string()),
        });
    }
    out
}

/// Discovers installed harness CLIs and any locally inspectable model catalogs.
/// Family-native CLIs without a `--list-models` flag (`claude`, `grok`, `agy`) are enriched
/// after live catalog ingestion with matching family models.
pub fn discover_local_clis(cfg: &ModelRoutingConfig, probe_subprocesses: bool) -> Vec<DetectedCli> {
    let mut clis = Vec::new();
    for name in ["claude", "codex", "grok", "pi", "agy", "opencode"] {
        let found = find_in_path(name).or_else(|| {
            if name == "agy" && env::var_os("ANTIGRAVITY_CONVERSATION_ID").is_some() {
                Some((PathBuf::from("antigravity-builtin"), 0))
            } else {
                None
            }
        });
        let Some((path, mtime)) = found else {
            continue;
        };
        let allowed = cfg.allows_cli(name);
        let (source, models) = match name {
            "pi" if probe_subprocesses => {
                ("pi --list-models".to_string(), discover_pi_models(&path))
            }
            "codex" => discover_codex_models(),
            "opencode" if probe_subprocesses => (
                "opencode models".to_string(),
                discover_opencode_models(&path),
            ),
            "claude" => ("catalog-family:anthropic".to_string(), Vec::new()),
            "grok" => ("catalog-family:xai".to_string(), Vec::new()),
            "agy" => ("catalog-family:google".to_string(), Vec::new()),
            _ => ("path-only".to_string(), Vec::new()),
        };
        clis.push(DetectedCli {
            name: name.to_string(),
            binary_path: path.display().to_string(),
            binary_mtime_secs: mtime,
            allowed,
            discovery_source: source,
            models,
        });
    }
    clis
}

fn enrich_family_native_clis(clis: &mut [DetectedCli], variants: &[CatalogModelVariant]) {
    let mut by_family: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for v in variants {
        let entry = by_family
            .entry(v.family.clone())
            .or_default()
            .entry(v.canonical_key.clone())
            .or_default();
        for eff in &v.supported_efforts {
            if !entry.contains(eff) {
                entry.push(eff.clone());
            }
        }
        if !entry.contains(&v.effort) {
            entry.push(v.effort.clone());
        }
    }

    for cli in clis.iter_mut() {
        let target_family = match cli.name.as_str() {
            "claude" => Some("anthropic"),
            "grok" => Some("xai"),
            "agy" => Some("google"),
            "codex" if cli.models.is_empty() => Some("openai"),
            _ => None,
        };
        let Some(fam) = target_family else {
            continue;
        };
        let Some(models_map) = by_family.get(fam) else {
            continue;
        };
        let mut existing: BTreeSet<String> =
            cli.models.iter().map(|m| m.canonical_key.clone()).collect();
        for (canon, efforts) in models_map {
            if !existing.insert(canon.clone()) {
                continue;
            }
            cli.models.push(CliModelAccess {
                cli: cli.name.clone(),
                cli_model_id: canon.clone(),
                canonical_key: canon.clone(),
                supported_efforts: if efforts.is_empty() {
                    vec!["low".to_string(), "medium".to_string(), "high".to_string()]
                } else {
                    efforts.clone()
                },
                provider_prefix: Some(fam.to_string()),
            });
        }
    }
}

/// Minimal RFC-4180 CSV parser handling quoted fields and embedded commas/newlines.
fn parse_csv_rows(content: &str) -> Vec<BTreeMap<String, String>> {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = content.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => in_quotes = true,
                ',' => {
                    row.push(std::mem::take(&mut field));
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    if row.iter().any(|c| !c.trim().is_empty()) {
                        records.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                '\r' => {}
                _ => field.push(ch),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        if row.iter().any(|c| !c.trim().is_empty()) {
            records.push(row);
        }
    }

    let Some(header) = records.first() else {
        return Vec::new();
    };
    let headers: Vec<String> = header
        .iter()
        .map(|h| h.trim().trim_start_matches('\u{feff}').to_string())
        .collect();
    let mut out = Vec::with_capacity(records.len().saturating_sub(1));
    for rec in records.into_iter().skip(1) {
        let mut map = BTreeMap::new();
        for (idx, key) in headers.iter().enumerate() {
            if let Some(val) = rec.get(idx) {
                map.insert(key.clone(), val.trim().to_string());
            }
        }
        out.push(map);
    }
    out
}

#[derive(Default)]
struct MutableModelMerge {
    display_name: String,
    family: String,
    input_per_1m: Option<f64>,
    output_per_1m: Option<f64>,
    cache_read_per_1m: Option<f64>,
    context_length: Option<u64>,
    created_epoch_s: Option<i64>,
    supported_efforts: Vec<String>,
    default_effort: String,
    speed_tok_s: Option<f64>,
    effort_speeds: BTreeMap<String, f64>,
    base_scores: AxisScores,
    effort_scores: BTreeMap<String, AxisScores>,
    sources: BTreeSet<String>,
}

fn update_max(slot: &mut Option<f64>, val: f64) {
    if !val.is_finite() {
        return;
    }
    match slot {
        Some(prev) if *prev >= val => {}
        _ => *slot = Some((val * 100.0).round() / 100.0),
    }
}

fn merge_blended_score(slot: &mut Option<f64>, val: f64) {
    if !val.is_finite() {
        return;
    }
    let rounded = (val * 100.0).round() / 100.0;
    match slot {
        Some(prev) => {
            *slot = Some((f64::midpoint(*prev, rounded) * 100.0).round() / 100.0);
        }
        None => *slot = Some(rounded),
    }
}

fn fetch_openrouter_models(
    client: &reqwest::Client,
    merged: &mut BTreeMap<String, MutableModelMerge>,
) -> Result<usize, String> {
    let req = client.get(OPENROUTER_MODELS_URL);
    let body: String = fc_ai::block_on_io(async move {
        let resp = req
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| e.to_string())?;
        resp.text().await.map_err(|e| e.to_string())
    })?;
    let val: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let Some(arr) = val.get("data").and_then(Value::as_array) else {
        return Err("openrouter payload missing data array".to_string());
    };
    let mut count = 0usize;
    for item in arr {
        let Some(raw_id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if raw_id.contains(":batch") || raw_id.contains(":free") || raw_id.starts_with('~') {
            continue;
        }
        // Skip non-text-output modalities (image/audio/video/embedding generators like Lyria/Imagen/Veo).
        if let Some(out_mods) = item
            .get("architecture")
            .and_then(|a| a.get("output_modalities"))
            .and_then(Value::as_array)
            && !out_mods
                .iter()
                .any(|m| m.as_str().is_some_and(|s| s.eq_ignore_ascii_case("text")))
        {
            continue;
        }
        let key = normalize_model_key(raw_id);
        if key.is_empty()
            || key.starts_with("lyria")
            || key.starts_with("imagen")
            || key.starts_with("veo")
            || key.contains("embed")
        {
            continue;
        }
        let entry = merged.entry(key.clone()).or_default();
        if entry.display_name.is_empty() {
            entry.display_name = item.get("name").and_then(Value::as_str).map_or_else(
                || key.clone(),
                |n| n.split_once(": ").map_or(n, |(_, rest)| rest).to_string(),
            );
        }
        if entry.family.is_empty() || entry.family == "other" {
            entry.family = infer_model_family(raw_id);
        }
        if let Some(p) = item.get("pricing") {
            let parse_per_m = |k: &str| -> Option<f64> {
                p.get(k)
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|v| *v >= 0.0)
                    .map(|v| (v * 1_000_000.0 * 1000.0).round() / 1000.0)
            };
            if let Some(inp) = parse_per_m("prompt") {
                entry.input_per_1m = Some(inp);
            }
            if let Some(out) = parse_per_m("completion") {
                entry.output_per_1m = Some(out);
            }
            if let Some(cr) = parse_per_m("input_cache_read") {
                entry.cache_read_per_1m = Some(cr);
            }
        }
        if let Some(ctx) = item.get("context_length").and_then(Value::as_u64) {
            entry.context_length = Some(ctx);
        }
        if let Some(created) = item.get("created").and_then(Value::as_i64) {
            entry.created_epoch_s = Some(created);
        }
        if let Some(r) = item.get("reasoning") {
            if let Some(effs) = r.get("supported_efforts").and_then(Value::as_array) {
                let parsed: Vec<String> = effs
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_ascii_lowercase)
                    .collect();
                if !parsed.is_empty() {
                    entry.supported_efforts = parsed;
                }
            }
            if let Some(def) = r.get("default_effort").and_then(Value::as_str) {
                entry.default_effort = def.to_ascii_lowercase();
            }
        }
        entry.sources.insert("openrouter".to_string());
        count += 1;
    }
    Ok(count)
}

fn fetch_epoch_benchmarks(
    client: &reqwest::Client,
    merged: &mut BTreeMap<String, MutableModelMerge>,
) -> Result<usize, String> {
    let req = client.get(EPOCH_BENCHMARKS_ZIP_URL);
    let zip_bytes: Vec<u8> = fc_ai::block_on_io(async move {
        let resp = req
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| e.to_string())?;
        resp.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| e.to_string())
    })?;
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).map_err(|e| e.to_string())?;

    let mut read_csv = |name: &str| -> Vec<BTreeMap<String, String>> {
        let Ok(mut f) = archive.by_name(name) else {
            return Vec::new();
        };
        let mut s = String::new();
        if f.read_to_string(&mut s).is_err() {
            return Vec::new();
        }
        parse_csv_rows(&s)
    };

    let mut updates = 0usize;

    // 1. ECI latent capability index (general) — frontier-normalized: 100.0 at ECI_max, -1.5 pts per ECI point below frontier.
    let eci_rows = read_csv("epoch_capabilities_index/eci_scores.csv");
    let eci_max = eci_rows
        .iter()
        .filter_map(|r| r.get("eci").and_then(|s| s.parse::<f64>().ok()))
        .fold(f64::NEG_INFINITY, f64::max);
    if eci_max.is_finite() {
        for row in eci_rows {
            let Some(raw_model) = row
                .get("Model")
                .filter(|s| !s.is_empty())
                .or_else(|| row.get("Display name"))
            else {
                continue;
            };
            let Some(eci) = row.get("eci").and_then(|s| s.parse::<f64>().ok()) else {
                continue;
            };
            let (key, eff) = normalize_model_key_and_effort(raw_model);
            if key.is_empty() {
                continue;
            }
            let norm_score = (100.0 - (eci_max - eci) * 1.5).clamp(0.0, 100.0);
            let entry = merged.entry(key.clone()).or_default();
            if entry.display_name.is_empty() {
                entry.display_name = row
                    .get("Display name")
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| key.clone());
            }
            if entry.family.is_empty() || entry.family == "other" {
                entry.family = infer_model_family(&key);
            }
            if let Some(e) = eff {
                update_max(
                    &mut entry.effort_scores.entry(e).or_default().general,
                    norm_score,
                );
            } else {
                update_max(&mut entry.base_scores.general, norm_score);
            }
            entry.sources.insert("epoch-eci".to_string());
            updates += 1;
        }
    }

    // 2. Modern repo-level coding benchmarks normalized PER-BENCHMARK to % of each benchmark's own frontier
    //    (prevents saturated legacy benchmarks from outscoring harder modern benchmarks).
    let mut coding_accum: BTreeMap<(String, Option<String>), Vec<f64>> = BTreeMap::new();
    for (file, col, tag) in [
        ("cursorbench_external.csv", "Score", "epoch-cursorbench"),
        ("frontierswe_external.csv", "Score", "epoch-frontierswe"),
        (
            "frontiercode_external.csv",
            "Main score",
            "epoch-frontiercode",
        ),
    ] {
        let rows = read_csv(file);
        let bench_max = rows
            .iter()
            .filter_map(|r| r.get(col).and_then(|s| s.parse::<f64>().ok()))
            .filter(|v| v.is_finite() && *v > 0.0)
            .fold(f64::NEG_INFINITY, f64::max);
        if !bench_max.is_finite() || bench_max <= 0.0 {
            continue;
        }
        // Take best score per `(model, effort)` inside this single benchmark first.
        let mut per_bench: BTreeMap<(String, Option<String>), f64> = BTreeMap::new();
        for row in rows {
            let Some(raw_model) = row.get("Model version").filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(raw_score) = row.get(col).and_then(|s| s.parse::<f64>().ok()) else {
                continue;
            };
            if !raw_score.is_finite() || raw_score <= 0.0 {
                continue;
            }
            let (key, eff) = normalize_model_key_and_effort(raw_model);
            if key.is_empty() {
                continue;
            }
            let norm_100 = ((raw_score / bench_max) * 100.0).clamp(0.0, 100.0);
            let slot = per_bench.entry((key.clone(), eff)).or_insert(0.0);
            if norm_100 > *slot {
                *slot = norm_100;
            }
            let entry = merged.entry(key.clone()).or_default();
            if entry.display_name.is_empty() {
                entry.display_name = key;
            }
            if entry.family.is_empty() || entry.family == "other" {
                entry.family = infer_model_family(&entry.display_name);
            }
            entry.sources.insert(tag.to_string());
            updates += 1;
        }
        for ((key, eff), score) in per_bench {
            coding_accum.entry((key, eff)).or_default().push(score);
        }
    }
    for ((key, eff), vals) in coding_accum {
        if vals.is_empty() {
            continue;
        }
        let avg = vals.iter().sum::<f64>() / (vals.len() as f64);
        let entry = merged.entry(key).or_default();
        if let Some(e) = eff {
            update_max(&mut entry.effort_scores.entry(e).or_default().coding, avg);
        } else {
            update_max(&mut entry.base_scores.coding, avg);
        }
    }

    // 3. Modern agentic/autonomy benchmarks normalized PER-BENCHMARK to % of frontier
    //    (Apex Agents, Vending-Bench 2), plus METR time horizons as fallback for older models.
    let mut autonomy_accum: BTreeMap<(String, Option<String>), Vec<f64>> = BTreeMap::new();
    for (file, col, tag) in [
        (
            "apex_agents_external.csv",
            "Pass@1 score",
            "epoch-apex-agents",
        ),
        (
            "vending_bench_2_external.csv",
            "Score",
            "epoch-vending-bench-2",
        ),
    ] {
        let rows = read_csv(file);
        let bench_max = rows
            .iter()
            .filter_map(|r| r.get(col).and_then(|s| s.parse::<f64>().ok()))
            .filter(|v| v.is_finite() && *v > 0.0)
            .fold(f64::NEG_INFINITY, f64::max);
        if !bench_max.is_finite() || bench_max <= 0.0 {
            continue;
        }
        let mut per_bench: BTreeMap<(String, Option<String>), f64> = BTreeMap::new();
        for row in rows {
            let Some(raw_model) = row.get("Model version").filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(raw_score) = row.get(col).and_then(|s| s.parse::<f64>().ok()) else {
                continue;
            };
            if !raw_score.is_finite() || raw_score <= 0.0 {
                continue;
            }
            let (key, eff) = normalize_model_key_and_effort(raw_model);
            if key.is_empty() {
                continue;
            }
            let norm_100 = ((raw_score / bench_max) * 100.0).clamp(0.0, 100.0);
            let slot = per_bench.entry((key.clone(), eff)).or_insert(0.0);
            if norm_100 > *slot {
                *slot = norm_100;
            }
            let entry = merged.entry(key.clone()).or_default();
            if entry.display_name.is_empty() {
                entry.display_name = key;
            }
            if entry.family.is_empty() || entry.family == "other" {
                entry.family = infer_model_family(&entry.display_name);
            }
            entry.sources.insert(tag.to_string());
            updates += 1;
        }
        for ((key, eff), score) in per_bench {
            autonomy_accum.entry((key, eff)).or_default().push(score);
        }
    }
    for ((key, eff), vals) in autonomy_accum {
        if vals.is_empty() {
            continue;
        }
        let avg = vals.iter().sum::<f64>() / (vals.len() as f64);
        let entry = merged.entry(key).or_default();
        if let Some(e) = eff {
            update_max(&mut entry.effort_scores.entry(e).or_default().autonomy, avg);
        } else {
            update_max(&mut entry.base_scores.autonomy, avg);
        }
    }

    // METR long-horizon autonomy (minutes -> 0..100 log scale, only fills slots not already scored by 2026 agentic suites)
    for row in read_csv("metr_time_horizons_external.csv") {
        let Some(raw_model) = row.get("Model version").filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(mins) = row
            .get("Time horizon")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|m| *m > 0.0)
        else {
            continue;
        };
        let (key, eff) = normalize_model_key_and_effort(raw_model);
        if key.is_empty() {
            continue;
        }
        // Log10(1 + mins) * 30 maps 10m->31, 60m->54, 240m->71, 1000m->90
        let score_100 = ((1.0 + mins).log10() * 30.0).clamp(0.0, 100.0);
        let entry = merged.entry(key.clone()).or_default();
        if entry.display_name.is_empty() {
            entry.display_name.clone_from(&key);
        }
        if entry.family.is_empty() || entry.family == "other" {
            entry.family = infer_model_family(&key);
        }
        let slot = match eff {
            Some(e) => &mut entry.effort_scores.entry(e).or_default().autonomy,
            None => &mut entry.base_scores.autonomy,
        };
        if slot.is_none() {
            update_max(slot, score_100);
            entry.sources.insert("epoch-metr".to_string());
            updates += 1;
        }
    }

    // 4. Writing benchmark (Lech Mazur 0..10 -> 0..100)
    for row in read_csv("lech_mazur_writing_external.csv") {
        let Some(raw_model) = row.get("Model version").filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(score_10) = row.get("Mean score").and_then(|s| s.parse::<f64>().ok()) else {
            continue;
        };
        let (key, eff) = normalize_model_key_and_effort(raw_model);
        if key.is_empty() {
            continue;
        }
        let score_100 = (score_10 * 10.0).clamp(0.0, 100.0);
        let entry = merged.entry(key.clone()).or_default();
        if entry.display_name.is_empty() {
            entry.display_name.clone_from(&key);
        }
        if entry.family.is_empty() || entry.family == "other" {
            entry.family = infer_model_family(&key);
        }
        if let Some(e) = eff {
            update_max(
                &mut entry.effort_scores.entry(e).or_default().writing,
                score_100,
            );
        } else {
            update_max(&mut entry.base_scores.writing, score_100);
        }
        entry.sources.insert("epoch-writing".to_string());
        updates += 1;
    }

    Ok(updates)
}

/// Parses an Artificial Analysis v2 `(slug, name)` pair into `(canonical_key, clean_display_name, effort)`.
///
/// AA encodes reasoning effort in `name`'s trailing parenthetical (e.g. `"Claude Opus 5.5 (Max, Default Fallback)"`,
/// `"Gemini Helium (High)"`, `"GPT-6.1 Terra (Non-reasoning)"`) and often appends a matching hyphenated suffix to `slug`
/// (`gemini-helium-high`, `gpt-6-1-terra-non-reasoning`), while keeping non-effort names like `"Qwen3 Max (Preview)"`
/// intact so `"qwen3-max"` is never misparsed as effort `"max"`.
pub fn parse_aa_model_key_and_effort(
    slug: &str,
    name: Option<&str>,
) -> (String, String, Option<String>) {
    let mut name_effort: Option<String> = None;
    let mut clean_name = name.unwrap_or("").trim().to_string();

    if let Some(open_idx) = clean_name.rfind('(')
        && clean_name.ends_with(')')
    {
        let paren = &clean_name[open_idx + 1..clean_name.len() - 1];
        let first_tok = paren
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mapped = match first_tok.as_str() {
            "max" => Some("max"),
            "xhigh" | "extra high" | "extra-high" => Some("xhigh"),
            "high" | "adaptive reasoning" | "reasoning" => Some("high"),
            "medium" => Some("medium"),
            "low" => Some("low"),
            "minimal" => Some("minimal"),
            "none" | "non-reasoning" | "no reasoning" => Some("none"),
            "persistent" => Some("persistent"),
            _ => None,
        };
        if let Some(eff) = mapped {
            name_effort = Some(eff.to_string());
            clean_name = clean_name[..open_idx].trim().to_string();
        }
    }

    let raw_slug = if slug.trim().is_empty() {
        clean_name.as_str()
    } else {
        slug.trim()
    };
    let (mut key, mut effort) = normalize_model_key_and_effort(raw_slug);
    if effort.is_none() {
        effort.clone_from(&name_effort);
    }

    // Strip hyphenated effort suffixes from AA slugs safely:
    // - Unambiguous suffixes (`-non-reasoning`, `-xhigh`, `-minimal`, `-high`, `-medium`, `-low`, `-persistent`) always strip.
    // - `-max` / `-none` strip only when `name`'s parenthetical explicitly confirmed that effort (protects `qwen3-max`).
    for (suffix, mapped_eff, requires_name_confirm) in [
        ("-non-reasoning", "none", false),
        ("-persistent", "persistent", false),
        ("-minimal", "minimal", false),
        ("-xhigh", "xhigh", false),
        ("-high", "high", false),
        ("-medium", "medium", false),
        ("-low", "low", false),
        ("-max", "max", true),
        ("-none", "none", true),
    ] {
        if let Some(stripped) = key.strip_suffix(suffix) {
            let confirmed = !requires_name_confirm || name_effort.as_deref() == Some(mapped_eff);
            if confirmed && !stripped.is_empty() {
                key = stripped.to_string();
                if effort.is_none() {
                    effort = Some(mapped_eff.to_string());
                }
                break;
            }
        }
    }

    if clean_name.is_empty() {
        clean_name.clone_from(&key);
    }
    (key, clean_name, effort)
}

struct ParsedAaRecord {
    canonical_key: String,
    display_name: String,
    family: String,
    effort: Option<String>,
    intel: Option<f64>,
    coding: Option<f64>,
    agentic: Option<f64>,
    speed_tok_s: Option<f64>,
    input_per_1m: Option<f64>,
    output_per_1m: Option<f64>,
}

fn parse_aa_items(items: &[Value]) -> Vec<ParsedAaRecord> {
    let mut records = Vec::with_capacity(items.len());
    for item in items {
        let raw_slug = item.get("slug").and_then(Value::as_str).unwrap_or("");
        let raw_name = item.get("name").and_then(Value::as_str);
        let (key, display_name, effort) = parse_aa_model_key_and_effort(raw_slug, raw_name);
        if key.is_empty() {
            continue;
        }
        let creator = item
            .get("model_creator")
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&key);
        let mut family = infer_model_family(creator);
        if family == "other" {
            family = infer_model_family(&key);
        }
        let evals = item.get("evaluations");
        let intel = evals
            .and_then(|e| e.get("artificial_analysis_intelligence_index"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0);
        let coding = evals
            .and_then(|e| e.get("artificial_analysis_coding_index"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0);
        let agentic = evals
            .and_then(|e| e.get("artificial_analysis_agentic_index"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0);

        let speed_tok_s = item
            .get("performance")
            .and_then(|p| p.get("median_output_tokens_per_second"))
            .and_then(Value::as_f64)
            .or_else(|| {
                item.get("performance_v3")
                    .and_then(|p| p.get("mean_output_tokens_per_second"))
                    .and_then(Value::as_f64)
            })
            .or_else(|| {
                item.get("median_output_tokens_per_second")
                    .and_then(Value::as_f64)
            })
            .filter(|tps| tps.is_finite() && *tps > 0.0)
            .map(|tps| (tps * 10.0).round() / 10.0);

        let pricing = item.get("pricing");
        let input_per_1m = pricing
            .and_then(|p| p.get("price_1m_input_tokens"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0);
        let output_per_1m = pricing
            .and_then(|p| p.get("price_1m_output_tokens"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0);

        records.push(ParsedAaRecord {
            canonical_key: key,
            display_name,
            family,
            effort,
            intel,
            coding,
            agentic,
            speed_tok_s,
            input_per_1m,
            output_per_1m,
        });
    }
    records
}

fn merge_aa_records(
    records: Vec<ParsedAaRecord>,
    merged: &mut BTreeMap<String, MutableModelMerge>,
) -> usize {
    let intel_max = records
        .iter()
        .filter_map(|r| r.intel)
        .fold(f64::NEG_INFINITY, f64::max);
    let coding_max = records
        .iter()
        .filter_map(|r| r.coding)
        .fold(f64::NEG_INFINITY, f64::max);
    let agentic_max = records
        .iter()
        .filter_map(|r| r.agentic)
        .fold(f64::NEG_INFINITY, f64::max);

    let mut count = 0usize;
    for rec in records {
        let entry = merged.entry(rec.canonical_key.clone()).or_default();
        if entry.display_name.is_empty() {
            entry.display_name = rec.display_name;
        }
        if entry.family.is_empty() || entry.family == "other" {
            entry.family = rec.family;
        }
        if let Some(tps) = rec.speed_tok_s {
            if let Some(ref eff) = rec.effort {
                entry.effort_speeds.insert(eff.clone(), tps);
            }
            if entry.speed_tok_s.is_none() {
                entry.speed_tok_s = Some(tps);
            }
        }
        if entry.input_per_1m.is_none() {
            entry.input_per_1m = rec.input_per_1m;
        }
        if entry.output_per_1m.is_none() {
            entry.output_per_1m = rec.output_per_1m;
        }

        let norm_intel = rec
            .intel
            .filter(|_| intel_max.is_finite() && intel_max > 0.0)
            .map(|v| ((v / intel_max) * 100.0).clamp(0.0, 100.0));
        let norm_coding = rec
            .coding
            .filter(|_| coding_max.is_finite() && coding_max > 0.0)
            .map(|v| ((v / coding_max) * 100.0).clamp(0.0, 100.0));
        let norm_agentic = rec
            .agentic
            .filter(|_| agentic_max.is_finite() && agentic_max > 0.0)
            .map(|v| ((v / agentic_max) * 100.0).clamp(0.0, 100.0));

        if norm_intel.is_some() || norm_coding.is_some() || norm_agentic.is_some() {
            let target = match rec.effort {
                Some(eff) => entry.effort_scores.entry(eff).or_default(),
                None => &mut entry.base_scores,
            };
            if let Some(v) = norm_intel {
                merge_blended_score(&mut target.general, v);
            }
            if let Some(v) = norm_coding {
                merge_blended_score(&mut target.coding, v);
            }
            if let Some(v) = norm_agentic {
                merge_blended_score(&mut target.autonomy, v);
            }
        }

        entry.sources.insert("artificial-analysis".to_string());
        count += 1;
    }
    count
}

fn fetch_artificial_analysis(
    client: &reqwest::Client,
    api_key: &str,
    merged: &mut BTreeMap<String, MutableModelMerge>,
) -> Result<usize, String> {
    let mut all_items: Vec<Value> = Vec::new();
    for page in 1..=10 {
        let url = format!("{ARTIFICIAL_ANALYSIS_FREE_URL}?page={page}&page_size=200");
        let req = client.get(&url).header("x-api-key", api_key);
        let body: String = fc_ai::block_on_io(async move {
            let resp = req
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| e.to_string())?;
            resp.text().await.map_err(|e| e.to_string())
        })?;
        let val: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let Some(arr) = val.get("data").and_then(Value::as_array) else {
            if page == 1 {
                return Err("artificial analysis response missing data array".to_string());
            }
            break;
        };
        all_items.extend(arr.iter().cloned());
        let has_more = val
            .get("pagination")
            .and_then(|p| p.get("has_more"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !has_more {
            break;
        }
    }
    let records = parse_aa_items(&all_items);
    Ok(merge_aa_records(records, merged))
}

fn materialize_variants(merged: BTreeMap<String, MutableModelMerge>) -> Vec<CatalogModelVariant> {
    let mut variants = Vec::new();
    for (key, m) in merged {
        let family = if m.family.is_empty() {
            infer_model_family(&key)
        } else {
            m.family
        };
        let display = if m.display_name.is_empty() {
            key.clone()
        } else {
            m.display_name
        };
        let sources: Vec<String> = m.sources.into_iter().collect();
        let default_eff = if m.default_effort.is_empty() {
            "medium".to_string()
        } else {
            m.default_effort
        };

        if m.effort_scores.is_empty() {
            let eff_cost = compute_effective_agentic_cost_per_1m(
                m.input_per_1m,
                m.output_per_1m,
                m.cache_read_per_1m,
                &default_eff,
            );
            variants.push(CatalogModelVariant {
                canonical_key: key,
                display_name: display,
                family,
                effort: default_eff,
                scores: m.base_scores,
                speed_tok_s: m.speed_tok_s,
                input_per_1m: m.input_per_1m,
                output_per_1m: m.output_per_1m,
                cache_read_per_1m: m.cache_read_per_1m,
                effective_cost_per_1m: eff_cost,
                context_length: m.context_length,
                created_epoch_s: m.created_epoch_s,
                supported_efforts: m.supported_efforts,
                sources,
            });
        } else {
            // Inherit unsuffixed `base_scores` ONLY onto a single non-low target effort (never onto
            // `low`/`minimal`/`none` so unsuffixed leaderboard rows cannot inflate cheap low-effort variants).
            let inherit_effort: Option<String> =
                if !matches!(default_eff.as_str(), "low" | "minimal" | "none")
                    && m.effort_scores.contains_key(&default_eff)
                {
                    Some(default_eff.clone())
                } else {
                    ["high", "medium", "xhigh", "max"]
                        .iter()
                        .find(|&&cand| m.effort_scores.contains_key(cand))
                        .map(|&s| s.to_string())
                };

            for (eff, mut es) in m.effort_scores {
                if inherit_effort.as_deref() == Some(eff.as_str()) {
                    if es.general.is_none() {
                        es.general = m.base_scores.general;
                    }
                    if es.coding.is_none() {
                        es.coding = m.base_scores.coding;
                    }
                    if es.autonomy.is_none() {
                        es.autonomy = m.base_scores.autonomy;
                    }
                    if es.writing.is_none() {
                        es.writing = m.base_scores.writing;
                    }
                }
                let eff_cost = compute_effective_agentic_cost_per_1m(
                    m.input_per_1m,
                    m.output_per_1m,
                    m.cache_read_per_1m,
                    &eff,
                );
                let eff_speed = m.effort_speeds.get(&eff).copied().or(m.speed_tok_s);
                variants.push(CatalogModelVariant {
                    canonical_key: key.clone(),
                    display_name: display.clone(),
                    family: family.clone(),
                    effort: eff,
                    scores: es,
                    speed_tok_s: eff_speed,
                    input_per_1m: m.input_per_1m,
                    output_per_1m: m.output_per_1m,
                    cache_read_per_1m: m.cache_read_per_1m,
                    effective_cost_per_1m: eff_cost,
                    context_length: m.context_length,
                    created_epoch_s: m.created_epoch_s,
                    supported_efforts: m.supported_efforts.clone(),
                    sources: sources.clone(),
                });
            }
        }
    }
    variants
}

pub fn build_cli_command(cli: &str, model_arg: &str, effort: &str) -> String {
    match cli {
        "claude" => format!("claude -p --model {model_arg} --effort {effort} \"<task>\""),
        "codex" => {
            format!("codex exec -m {model_arg} -c model_reasoning_effort={effort} \"<task>\"")
        }
        "grok" => format!("grok -m {model_arg} --effort {effort} \"<task>\""),
        "pi" => {
            let pi_eff = normalize_pi_thinking_level(effort);
            format!("pi -p --model {model_arg} --thinking {pi_eff} \"<task>\"")
        }
        "opencode" => format!("opencode run -m {model_arg} \"<task>\""),
        "agy" => format!("Antigravity model: {model_arg} (effort: {effort})"),
        "fireclick-decisions" => format!(
            "fireclick classify --input \"<text>\" -y \"<yes/no question>\" --json (engine: {model_arg})"
        ),
        _ => format!("{cli} --model {model_arg}"),
    }
}

fn cli_priority_for_family(cli: &str, family: &str) -> u8 {
    match (cli, family) {
        ("claude", "anthropic") | ("codex", "openai") | ("grok", "xai") | ("agy", "google") => 0,
        ("pi", _) => 1,
        ("opencode", _) => 2,
        _ => 3,
    }
}

struct ParetoSnapshot {
    family: String,
    label: String,
    score: Option<f64>,
    cost: Option<f64>,
    speed: Option<f64>,
}

/// Pure-core Pareto clustering and band assignment across `(model, effort)` variants for a given axis.
pub fn cluster_variants_into_bands(
    variants: &[CatalogModelVariant],
    detected_clis: &[DetectedCli],
    cfg: &ModelRoutingConfig,
    axis: RoutingAxis,
    only_available_and_allowed: bool,
) -> Vec<BandedCandidate> {
    // Index CLI launch options by canonical model key.
    let mut launch_map: BTreeMap<String, Vec<&CliModelAccess>> = BTreeMap::new();
    for cli in detected_clis {
        if !cli.allowed {
            continue;
        }
        for m in &cli.models {
            launch_map
                .entry(m.canonical_key.clone())
                .or_default()
                .push(m);
        }
    }

    let mut raw_candidates: Vec<BandedCandidate> = Vec::new();
    for v in variants {
        let model_allowed = cfg.allows_family(&v.family) && cfg.allows_model(&v.canonical_key);
        let mut cli_options: Vec<CliLaunchOption> =
            launch_map.get(&v.canonical_key).map_or_default(|list| {
                list.iter()
                    .filter(|m| cfg.allows_model(&m.cli_model_id))
                    .map(|m| CliLaunchOption {
                        cli: m.cli.clone(),
                        model_arg: m.cli_model_id.clone(),
                        effort: v.effort.clone(),
                        command_hint: build_cli_command(&m.cli, &m.cli_model_id, &v.effort),
                    })
                    .collect()
            });
        cli_options.sort_by(|a, b| {
            cli_priority_for_family(&a.cli, &v.family)
                .cmp(&cli_priority_for_family(&b.cli, &v.family))
                .then_with(|| a.cli.cmp(&b.cli))
                .then_with(|| a.model_arg.cmp(&b.model_arg))
        });

        let is_avail = model_allowed && !cli_options.is_empty();
        if only_available_and_allowed && !is_avail {
            continue;
        }

        let score = v.scores.get(axis);
        if score.is_none() && !is_avail {
            continue;
        }

        raw_candidates.push(BandedCandidate {
            canonical_key: v.canonical_key.clone(),
            display_name: v.display_name.clone(),
            family: v.family.clone(),
            effort: v.effort.clone(),
            axis,
            score,
            effective_cost_per_1m: v.effective_cost_per_1m,
            speed_tok_s: v.speed_tok_s,
            band: ModelBand::UnscoredNew,
            pareto_optimal: true,
            dominated_by: None,
            allowed: model_allowed,
            available_via: cli_options,
            created_epoch_s: v.created_epoch_s,
            sources: v.sources.clone(),
        });
    }

    // Frontier ceiling S_max computed over scored candidates in the active pool.
    let s_max = raw_candidates
        .iter()
        .filter_map(|c| c.score)
        .fold(f64::NEG_INFINITY, f64::max);

    if s_max.is_finite() {
        // Compute Band-0 median effective cost to identify Band-1 Workhorse cost advantage.
        let mut band0_costs: Vec<f64> = raw_candidates
            .iter()
            .filter(|c| c.score.is_some_and(|s| s >= s_max - 3.0))
            .filter_map(|c| c.effective_cost_per_1m)
            .collect();
        band0_costs.sort_by(f64::total_cmp);
        let band0_median_cost = if band0_costs.is_empty() {
            None
        } else {
            Some(band0_costs[band0_costs.len() / 2])
        };

        for c in &mut raw_candidates {
            let is_system1 = c.sources.iter().any(|s| s == "system1-decisions");
            if is_system1 {
                c.band = ModelBand::Band3Micro;
                c.pareto_optimal = true;
            } else if let Some(s) = c.score {
                let gap = s_max - s;
                let deep_cost_advantage = match (c.effective_cost_per_1m, band0_median_cost) {
                    (Some(cost), Some(b0)) if b0 > 0.0 => cost <= b0 * 0.45,
                    _ => false,
                };
                let is_micro_priced = c.effective_cost_per_1m.is_some_and(|cost| cost <= 0.35);
                if gap <= 5.0 {
                    c.band = ModelBand::Band0Apex;
                } else if gap <= 14.0 || (gap <= 18.0 && deep_cost_advantage) {
                    c.band = ModelBand::Band1Workhorse;
                } else if s >= 70.0 {
                    c.band = ModelBand::Band2Scout;
                } else if s >= 55.0 && is_micro_priced {
                    c.band = ModelBand::Band3Micro;
                } else {
                    c.band = ModelBand::BelowFloor;
                }
            } else {
                c.band = ModelBand::UnscoredNew;
            }
        }

        // Intra-family Pareto dominance check (`Score ↑`, `Effective Cost ↓`, `Speed ↑`).
        let snapshot: Vec<ParetoSnapshot> = raw_candidates
            .iter()
            .map(|c| ParetoSnapshot {
                family: c.family.clone(),
                label: format!("{} ({})", c.display_name, c.effort),
                score: c.score,
                cost: c.effective_cost_per_1m,
                speed: c.speed_tok_s,
            })
            .collect();

        for (i, c) in raw_candidates.iter_mut().enumerate() {
            let Some(sc) = c.score else {
                continue;
            };
            for (j, other) in snapshot.iter().enumerate() {
                if i == j || other.family != c.family {
                    continue;
                }
                let Some(osc) = other.score else {
                    continue;
                };
                if osc < sc {
                    continue;
                }
                let cost_no_worse = match (other.cost, c.effective_cost_per_1m) {
                    (Some(oc), Some(cc)) => oc <= cc + 1e-6,
                    _ => true,
                };
                let speed_no_worse = match (other.speed, c.speed_tok_s) {
                    (Some(os), Some(cs)) => os >= cs - 1e-6,
                    _ => true,
                };
                let strictly_better = osc > sc + 0.25
                    || match (other.cost, c.effective_cost_per_1m) {
                        (Some(oc), Some(cc)) => oc < cc * 0.90,
                        _ => false,
                    }
                    || match (other.speed, c.speed_tok_s) {
                        (Some(os), Some(cs)) => os > cs * 1.15,
                        _ => false,
                    };
                if cost_no_worse && speed_no_worse && strictly_better {
                    c.pareto_optimal = false;
                    c.dominated_by = Some(other.label.clone());
                    break;
                }
            }
        }
    }

    raw_candidates.sort_by(|a, b| {
        a.band
            .cmp(&b.band)
            .then_with(|| b.pareto_optimal.cmp(&a.pareto_optimal))
            .then_with(|| b.score.unwrap_or(-1.0).total_cmp(&a.score.unwrap_or(-1.0)))
            .then_with(|| {
                a.effective_cost_per_1m
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.effective_cost_per_1m.unwrap_or(f64::INFINITY))
            })
    });

    raw_candidates
}

fn axis_and_band_for_request(req: &RouteRequest) -> (RoutingAxis, ModelBand, &'static str) {
    let axis = match req.task {
        Some(RoutingTask::Writing) => RoutingAxis::Writing,
        Some(RoutingTask::Overnight) => RoutingAxis::Autonomy,
        Some(RoutingTask::Architecture | RoutingTask::Research) => RoutingAxis::General,
        Some(
            RoutingTask::Bugfix
            | RoutingTask::Refactor
            | RoutingTask::Concurrency
            | RoutingTask::Security
            | RoutingTask::Lookup
            | RoutingTask::Extraction,
        ) => RoutingAxis::Coding,
        None => match req.role {
            RoutingRole::Writer => RoutingAxis::Writing,
            RoutingRole::Autonomous => RoutingAxis::Autonomy,
            RoutingRole::Architect | RoutingRole::Researcher => RoutingAxis::General,
            RoutingRole::Director
            | RoutingRole::Executor
            | RoutingRole::Scout
            | RoutingRole::Critic
            | RoutingRole::Verifier => RoutingAxis::Coding,
        },
    };

    let (band, preferred_effort) = match (req.role, req.task) {
        (_, Some(RoutingTask::Extraction)) => (ModelBand::Band3Micro, "low"),
        (_, Some(RoutingTask::Lookup)) | (RoutingRole::Scout, _) => (ModelBand::Band2Scout, "low"),
        (RoutingRole::Architect | RoutingRole::Autonomous | RoutingRole::Critic, _)
        | (
            _,
            Some(
                RoutingTask::Architecture
                | RoutingTask::Concurrency
                | RoutingTask::Overnight
                | RoutingTask::Security,
            ),
        ) => (ModelBand::Band0Apex, "high"),
        (RoutingRole::Writer, _) | (_, Some(RoutingTask::Writing)) => {
            (ModelBand::Band1Workhorse, "medium")
        }
        (
            RoutingRole::Executor
            | RoutingRole::Verifier
            | RoutingRole::Director
            | RoutingRole::Researcher,
            _,
        ) => (ModelBand::Band1Workhorse, "high"),
    };

    (axis, band, preferred_effort)
}

/// Speed-adjusted cost metric for interactive roles (`Executor`, `Verifier`, `Scout`, `Micro`):
/// rewards faster output throughput (`tok/s`) without letting a wildly expensive model beat a lean one.
fn cost_speed_rank(cost: Option<f64>, speed: Option<f64>) -> f64 {
    let c = cost.unwrap_or(f64::INFINITY);
    if !c.is_finite() {
        return f64::INFINITY;
    }
    let spd_factor = speed
        .filter(|s| s.is_finite() && *s > 0.0)
        .map_or(1.0, |s| (s / 100.0).clamp(0.45, 3.5).sqrt());
    c / spd_factor
}

pub fn normalize_pi_thinking_level(effort: &str) -> &'static str {
    match effort.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => "off",
        "minimal" => "minimal",
        "low" => "low",
        "high" => "high",
        "xhigh" => "xhigh",
        "max" | "ultra" => "max",
        _ => "medium",
    }
}

/// Evaluates a task prompt with the configured System-1 `DecisionEngine` (6 batched questions in one
/// 0-output-token pass) so pure Rust Pareto selection can route by actual task difficulty, oracle speed,
/// blast radius, and epistemic independence rather than coarse manual labels.
pub fn classify_prompt_for_routing(
    prompt: &str,
    engine: &dyn DecisionEngine,
) -> Result<PromptRoutingSignals, CliError> {
    let mut questions = BTreeMap::new();
    let mut axis_criteria = BTreeMap::new();
    axis_criteria.insert(
        "coding".to_string(),
        "Writing, debugging, refactoring, testing, or auditing code and developer tooling"
            .to_string(),
    );
    axis_criteria.insert(
        "general".to_string(),
        "Architecture design, research synthesis, trade-off analysis, planning, or broad reasoning"
            .to_string(),
    );
    axis_criteria.insert(
        "autonomy".to_string(),
        "Long-horizon multi-hour autonomous goal execution, overnight runs, or multi-step agent orchestration"
            .to_string(),
    );
    axis_criteria.insert(
        "writing".to_string(),
        "Editorial prose, fiction, blog posts, documentation storytelling, or copywriting"
            .to_string(),
    );
    questions.insert(
        "axis".to_string(),
        DecisionQuestion::Choice {
            instructions: "Which primary capability axis best matches this task?".to_string(),
            criteria: axis_criteria,
        },
    );

    questions.insert(
        "complexity".to_string(),
        DecisionQuestion::Score {
            instructions: "Rate the technical/reasoning complexity required to complete this task reliably."
                .to_string(),
            criteria: vec![
                "Trivial lookup, file search, status check, typo fix, or simple mechanical formatting"
                    .to_string(),
                "Routine localized feature, single-module bugfix, or straightforward test update with clear requirements"
                    .to_string(),
                "Multi-file refactor, cross-module integration, non-trivial debugging, or substantive research/writing"
                    .to_string(),
                "Frontier difficulty: subtle concurrency/race conditions, cryptography/security audit, novel architecture RFC, formal proof, or high-stakes overnight autonomous work"
                    .to_string(),
            ],
        },
    );

    let mut oracle_criteria = BTreeMap::new();
    oracle_criteria.insert(
        "fast_deterministic".to_string(),
        "Fast (<10s) deterministic verification exists (compiler, unit tests, typecheck, grep, or exact schema check)"
            .to_string(),
    );
    oracle_criteria.insert(
        "delayed_or_subjective".to_string(),
        "Verification is slow, flaky, delayed, or subjective (architecture, security threat model, editorial writing, long-horizon autonomy, or subtle race conditions)"
            .to_string(),
    );
    questions.insert(
        "oracle_speed".to_string(),
        DecisionQuestion::Choice {
            instructions: "How fast and deterministic is verification for this task?".to_string(),
            criteria: oracle_criteria,
        },
    );

    questions.insert(
        "blast_radius".to_string(),
        DecisionQuestion::Score {
            instructions: "Rate the blast radius / stakes if the agent makes a mistake on this task."
                .to_string(),
            criteria: vec![
                "Read-only exploration, lookup, summary, or pure classification with zero mutations"
                    .to_string(),
                "Reversible local code or doc edits inside a dev branch/worktree".to_string(),
                "High stakes: authentication, cryptography, security boundaries, persistent storage migrations, billing, production infra, or irreversible external actions"
                    .to_string(),
            ],
        },
    );

    questions.insert(
        "needs_independence".to_string(),
        DecisionQuestion::Noul {
            instructions: "Is this task an adversarial code review, security audit, red-team critique, or escaping a stuck debugging loop where an independent cross-family model is specifically valuable?"
                .to_string(),
        },
    );

    questions.insert(
        "is_pure_classification".to_string(),
        DecisionQuestion::Noul {
            instructions: "Can this task be solved directly by a non-generative classification/scoring model (bulk labeling, yes/no triage, routing, sentiment/policy scoring) without generating code or prose?"
                .to_string(),
        },
    );

    let (answers, stats) = engine.decide(prompt, &questions)?;

    let axis = match answers.get("axis") {
        Some(DecisionAnswer::Choice { selected, .. }) => {
            RoutingAxis::parse(selected).unwrap_or(RoutingAxis::Coding)
        }
        _ => RoutingAxis::Coding,
    };
    let (complexity, complexity_normalized) = match answers.get("complexity") {
        Some(DecisionAnswer::Score { index, normalized }) => (*index, *normalized),
        _ => (1, 0.33),
    };
    let oracle_speed = match answers.get("oracle_speed") {
        Some(DecisionAnswer::Choice { selected, .. }) => selected.clone(),
        _ => "fast_deterministic".to_string(),
    };
    let blast_radius = match answers.get("blast_radius") {
        Some(DecisionAnswer::Score { index, .. }) => *index,
        _ => 1,
    };
    let independence_prob = match answers.get("needs_independence") {
        Some(DecisionAnswer::Noul { prob }) => *prob,
        _ => 0.0,
    };
    let classification_prob = match answers.get("is_pure_classification") {
        Some(DecisionAnswer::Noul { prob }) => *prob,
        _ => 0.0,
    };

    Ok(PromptRoutingSignals {
        axis,
        complexity,
        complexity_normalized: (complexity_normalized * 10_000.0).round() / 10_000.0,
        oracle_speed,
        blast_radius,
        needs_independence: independence_prob >= 0.72,
        independence_prob: (independence_prob * 10_000.0).round() / 10_000.0,
        is_pure_classification: classification_prob >= 0.75,
        classification_prob: (classification_prob * 10_000.0).round() / 10_000.0,
        engine_provider: stats.provider,
        engine_model: stats.model,
        latency_ms: stats.latency_ms,
    })
}

/// Pure-core deterministic mapping from System-1 prompt signals + explicit request overrides
/// onto `(axis, target_band, inferred_role, signal_trigger_alt)`.
pub fn derive_route_from_signals(
    signals: &PromptRoutingSignals,
    req: &RouteRequest,
) -> (RoutingAxis, ModelBand, RoutingRole, bool) {
    let (explicit_axis, explicit_band, _) = axis_and_band_for_request(req);
    let axis = if req.task.is_some() || req.explicit_role {
        explicit_axis
    } else {
        signals.axis
    };

    let signal_alt = signals.needs_independence;
    let inferred_band =
        if signals.is_pure_classification && signals.complexity <= 1 && signals.blast_radius == 0 {
            ModelBand::Band3Micro
        } else if signals.complexity >= 3
            || (signals.complexity >= 2 && signals.blast_radius >= 2)
            || (signals.complexity >= 2
                && signals.oracle_speed == "delayed_or_subjective"
                && axis == RoutingAxis::Autonomy)
            || signal_alt
        {
            ModelBand::Band0Apex
        } else if (signals.complexity == 0 && signals.blast_radius == 0)
            || (signals.complexity <= 1
                && signals.oracle_speed == "fast_deterministic"
                && signals.blast_radius <= 1
                && signals.complexity_normalized < 0.40)
        {
            ModelBand::Band2Scout
        } else {
            ModelBand::Band1Workhorse
        };

    // Explicit `--task` locks band; explicit `--role` still lets prompt signals upgrade to Apex or
    // downgrade trivial work to Scout/Micro unless the role is already Apex (Architect/Critic/Autonomous).
    let target_band = if req.task.is_some() {
        explicit_band
    } else if req.explicit_role
        && matches!(
            req.role,
            RoutingRole::Architect | RoutingRole::Critic | RoutingRole::Autonomous
        )
    {
        ModelBand::Band0Apex
    } else {
        inferred_band
    };

    let effective_role = if req.explicit_role {
        req.role
    } else if signal_alt {
        RoutingRole::Critic
    } else {
        match target_band {
            ModelBand::Band3Micro | ModelBand::Band2Scout => RoutingRole::Scout,
            ModelBand::Band0Apex => match axis {
                RoutingAxis::Autonomy => RoutingRole::Autonomous,
                RoutingAxis::Coding | RoutingAxis::General | RoutingAxis::Writing => {
                    RoutingRole::Architect
                }
            },
            ModelBand::Band1Workhorse | ModelBand::BelowFloor | ModelBand::UnscoredNew => {
                match axis {
                    RoutingAxis::Writing => RoutingRole::Writer,
                    RoutingAxis::Coding => RoutingRole::Executor,
                    RoutingAxis::General | RoutingAxis::Autonomy => RoutingRole::Director,
                }
            }
        }
    };

    (axis, target_band, effective_role, signal_alt)
}

/// Pure-core recommendation engine applying the 4 routing laws over live clustered candidates.
pub fn recommend_route(
    cache: &ModelBandsCache,
    cfg: &ModelRoutingConfig,
    req: &RouteRequest,
    cache_hit: bool,
    stale_fallback: bool,
    now_epoch_s: i64,
) -> RouteRecommendation {
    let (axis, target_band, effective_role, signal_alt) = if let Some(sig) = &req.prompt_signals {
        derive_route_from_signals(sig, req)
    } else {
        let (ax, band, _) = axis_and_band_for_request(req);
        (ax, band, req.role, false)
    };
    let mut candidates =
        cluster_variants_into_bands(&cache.variants, &cache.detected_clis, cfg, axis, true);
    if let Some(ref cli_name) = req.cli_filter {
        let target_cli = cli_name.trim().to_ascii_lowercase();
        if !target_cli.is_empty() {
            for c in &mut candidates {
                c.available_via.retain(|opt| {
                    opt.cli.eq_ignore_ascii_case(&target_cli) || opt.cli == "fireclick-decisions"
                });
            }
            candidates.retain(|c| {
                c.available_via
                    .iter()
                    .any(|opt| opt.cli.eq_ignore_ascii_case(&target_cli))
                    || (target_band == ModelBand::Band3Micro
                        && c.sources.iter().any(|s| s == "system1-decisions"))
            });
        }
    }

    let current_family = req
        .current_model
        .as_deref()
        .map(infer_model_family)
        .filter(|f| f != "other")
        .or_else(|| cfg.preferred_family.clone());

    let trigger_alt = if req.same_family {
        false
    } else {
        req.need_alt
            || signal_alt
            || matches!(effective_role, RoutingRole::Critic)
            || matches!(req.task, Some(RoutingTask::Security))
            || req.stuck_attempts >= 2
    };

    let mut reasons = Vec::new();
    if let Some(ref sig) = req.prompt_signals {
        reasons.push(format!(
            "Prompt classified by {} ({}ms): axis={}, complexity={}/3 ({:.2}), oracle={}, blast_radius={}/2, independence={:.2}, pure_classification={:.2}.",
            sig.engine_model,
            sig.latency_ms,
            sig.axis.as_str(),
            sig.complexity,
            sig.complexity_normalized,
            sig.oracle_speed,
            sig.blast_radius,
            sig.independence_prob,
            sig.classification_prob
        ));
    }
    let family_mode = if trigger_alt {
        if req.stuck_attempts >= 2 {
            reasons.push(format!(
                "Stuck-loop escape triggered ({} failed attempts): switching to a cross-family alt model in a fresh context breaks correlated priors.",
                req.stuck_attempts
            ));
        } else if matches!(effective_role, RoutingRole::Critic)
            || matches!(req.task, Some(RoutingTask::Security))
            || signal_alt
        {
            reasons.push(
                "Cross-family alt model selected for adversarial review/audit to eliminate self-preference bias and correlated blind spots."
                    .to_string(),
            );
        } else {
            reasons.push("Cross-family alt model explicitly requested (`--need-alt`).".to_string());
        }
        "cross-family-alt".to_string()
    } else {
        reasons.push(
            "Staying in-family (or highest Pareto workhorse) for trajectory coherence, dialect consistency, and fast plan->edit execution."
                .to_string(),
        );
        "in-family".to_string()
    };

    let matches_family = |c: &BandedCandidate| -> bool {
        match (&current_family, trigger_alt) {
            (Some(cf), true) => !c.family.eq_ignore_ascii_case(cf),
            (Some(cf), false) => c.family.eq_ignore_ascii_case(cf),
            (None, _) => true,
        }
    };

    let rank_pool = |pool: Vec<BandedCandidate>| -> Vec<BandedCandidate> {
        let mut p: Vec<BandedCandidate> = pool
            .iter()
            .filter(|c| c.band != ModelBand::BelowFloor)
            .cloned()
            .collect();
        if p.is_empty() {
            p = pool;
        }
        p.sort_by(|a, b| {
            // Prioritize exact target band, then adjacent bands, then Pareto optimality, then role-appropriate score/cost-speed.
            let band_dist = |band: ModelBand| -> i32 {
                let ord = |x: ModelBand| -> i32 {
                    match x {
                        ModelBand::Band0Apex => 0,
                        ModelBand::Band1Workhorse => 1,
                        ModelBand::Band2Scout => 2,
                        ModelBand::Band3Micro => 3,
                        ModelBand::UnscoredNew => 4,
                        ModelBand::BelowFloor => 5,
                    }
                };
                (ord(band) - ord(target_band)).abs()
            };
            let is_sys1 = |c: &BandedCandidate| c.sources.iter().any(|s| s == "system1-decisions");
            band_dist(a.band)
                .cmp(&band_dist(b.band))
                .then_with(|| b.pareto_optimal.cmp(&a.pareto_optimal))
                .then_with(|| match target_band {
                    ModelBand::Band3Micro => is_sys1(b)
                        .cmp(&is_sys1(a))
                        .then_with(|| {
                            cost_speed_rank(a.effective_cost_per_1m, a.speed_tok_s)
                                .total_cmp(&cost_speed_rank(b.effective_cost_per_1m, b.speed_tok_s))
                        })
                        .then_with(|| b.score.unwrap_or(-1.0).total_cmp(&a.score.unwrap_or(-1.0))),
                    ModelBand::Band2Scout | ModelBand::Band1Workhorse
                        if matches!(
                            effective_role,
                            RoutingRole::Executor | RoutingRole::Scout | RoutingRole::Verifier
                        ) =>
                    {
                        // For executors, verifiers, and scouts inside their competence band, optimize speed-adjusted cost first.
                        cost_speed_rank(a.effective_cost_per_1m, a.speed_tok_s)
                            .total_cmp(&cost_speed_rank(b.effective_cost_per_1m, b.speed_tok_s))
                            .then_with(|| {
                                b.score.unwrap_or(-1.0).total_cmp(&a.score.unwrap_or(-1.0))
                            })
                    }
                    ModelBand::Band0Apex
                    | ModelBand::Band1Workhorse
                    | ModelBand::Band2Scout
                    | ModelBand::BelowFloor
                    | ModelBand::UnscoredNew => b
                        .score
                        .unwrap_or(-1.0)
                        .total_cmp(&a.score.unwrap_or(-1.0))
                        .then_with(|| {
                            cost_speed_rank(a.effective_cost_per_1m, a.speed_tok_s)
                                .total_cmp(&cost_speed_rank(b.effective_cost_per_1m, b.speed_tok_s))
                        }),
                })
        });
        p
    };

    let filtered: Vec<BandedCandidate> = candidates
        .iter()
        .filter(|c| matches_family(c))
        .cloned()
        .collect();
    let ranked = if filtered.is_empty() {
        if trigger_alt {
            reasons.push(
                "No allowed cross-family model available on installed CLIs; falling back to best available allowed model."
                    .to_string(),
            );
        }
        rank_pool(candidates)
    } else {
        rank_pool(filtered)
    };

    let recommended = ranked.first().cloned();
    let alternatives: Vec<BandedCandidate> = ranked.into_iter().skip(1).take(3).collect();
    let cli_command = recommended
        .as_ref()
        .and_then(|r| r.available_via.first())
        .map(|opt| opt.command_hint.clone());

    if let Some(ref rec) = recommended {
        let score_txt = rec.score.map_or_else(
            || "unscored (new release)".to_string(),
            |s| format!("{s:.1}"),
        );
        let cost_txt = rec
            .effective_cost_per_1m
            .map_or_else(|| "n/a".to_string(), |c| format!("${c:.3}/1M eff"));
        reasons.push(format!(
            "Selected {} ({}, effort={}) in {} on {} axis: score={}, cost={}, pareto_optimal={}.",
            rec.display_name,
            rec.family,
            rec.effort,
            rec.band.as_str(),
            axis.as_str(),
            score_txt,
            cost_txt,
            rec.pareto_optimal
        ));
    } else {
        reasons.push(
            "No allowed models matched installed CLIs; inspect `fireclick models available` and `[model_routing]` in ~/.agents/fireclick/config.toml."
                .to_string(),
        );
    }

    let cache_advice = if trigger_alt
        || matches!(
            effective_role,
            RoutingRole::Scout
                | RoutingRole::Executor
                | RoutingRole::Critic
                | RoutingRole::Verifier
        ) {
        "Spawn at a fresh-context subagent or CLI boundary so the active Director's KV prefix cache remains intact."
            .to_string()
    } else {
        "Lock this (model, effort) at the start of the thread — avoid toggling model or top-level effort mid-session to prevent KV prefix cache invalidation."
            .to_string()
    };

    RouteRecommendation {
        role: effective_role,
        task: req.task,
        axis,
        target_band,
        family_mode,
        current_family,
        recommended,
        alternatives,
        cli_command,
        prompt_signals: req.prompt_signals.clone(),
        reasons,
        cache_advice,
        cache_hit,
        stale_fallback,
        cache_age_secs: (now_epoch_s - cache.fetched_at_epoch_s).max(0),
        sources_status: cache.sources_status.clone(),
    }
}

pub fn is_cache_fresh(
    cached: &ModelBandsCache,
    current_fingerprint: &str,
    cache_ttl_secs: u64,
    now_epoch_s: i64,
) -> bool {
    cached.schema_version == MODEL_BANDS_CACHE_SCHEMA_VERSION
        && cached.config_fingerprint == current_fingerprint
        && now_epoch_s >= cached.fetched_at_epoch_s
        && u64::try_from(now_epoch_s - cached.fetched_at_epoch_s).unwrap_or(u64::MAX)
            < cache_ttl_secs
}

pub fn load_or_refresh_model_bands(
    config: &ResolvedConfig,
    home: &FireclickHome,
    force_refresh: bool,
) -> Result<(ModelBandsCache, bool, bool), CliError> {
    let cfg = &config.model_routing;
    // Compute AA secret-source signature WITHOUT invoking `api_key_cmd` (e.g. `op read`) or Keychain
    // so warm 4h cache hits stay completely zero-subprocess and never trigger password-manager prompts.
    let aa_source_sig = aa_key_source_signature(config, home);

    // Cheap local binary probe first (no subprocesses yet) to compute cache fingerprint.
    let fast_clis = discover_local_clis(cfg, false);
    let fingerprint = compute_config_fingerprint(cfg, &fast_clis, &aa_source_sig);
    let cache_path = model_bands_cache_path(home);
    let now_s = jiff::Timestamp::now().as_second();

    let existing_cache: Option<ModelBandsCache> = fs::read_to_string(&cache_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());

    if !force_refresh
        && let Some(ref cached) = existing_cache
        && is_cache_fresh(cached, &fingerprint, cfg.cache_ttl_secs, now_s)
    {
        return Ok((cached.clone(), true, false));
    }

    // Cache miss or explicit `--refresh`: resolve AA key lazily now.
    let aa_cmd = config.api_key_cmd_for("artificial-analysis");
    let mut aa_resolve_err: Option<String> = None;
    let aa_key = match resolve_secret("artificial-analysis", home, aa_cmd) {
        Ok(Some(secret)) => Some(secret.into_inner()),
        Ok(None) => env::var("AA_API_KEY").ok().filter(|s| !s.trim().is_empty()),
        Err(e) => {
            aa_resolve_err = Some(e.to_string());
            env::var("AA_API_KEY").ok().filter(|s| !s.trim().is_empty())
        }
    };

    // Perform full CLI model discovery + live external data fetch.
    let mut detected_clis = discover_local_clis(cfg, true);
    let mut merged: BTreeMap<String, MutableModelMerge> = BTreeMap::new();
    let mut sources_status: BTreeMap<String, String> = BTreeMap::new();
    let mut any_network_ok = false;

    let client = fc_ai::build_http_client(
        Duration::from_secs(10),
        Duration::from_secs(FETCH_TIMEOUT_SECS),
    );

    match fetch_openrouter_models(&client, &mut merged) {
        Ok(n) => {
            sources_status.insert("openrouter".to_string(), format!("ok ({n} models)"));
            any_network_ok = true;
        }
        Err(e) => {
            sources_status.insert("openrouter".to_string(), format!("error: {e}"));
        }
    }

    match fetch_epoch_benchmarks(&client, &mut merged) {
        Ok(n) => {
            sources_status.insert("epoch_ai".to_string(), format!("ok ({n} benchmark rows)"));
            any_network_ok = true;
        }
        Err(e) => {
            sources_status.insert("epoch_ai".to_string(), format!("error: {e}"));
        }
    }

    if let Some(ref key) = aa_key {
        match fetch_artificial_analysis(&client, key, &mut merged) {
            Ok(n) => {
                sources_status.insert(
                    "artificial_analysis".to_string(),
                    format!("ok ({n} models with speed/index)"),
                );
                any_network_ok = true;
            }
            Err(e) => {
                sources_status.insert("artificial_analysis".to_string(), format!("error: {e}"));
            }
        }
    } else if let Some(err) = aa_resolve_err {
        sources_status.insert(
            "artificial_analysis".to_string(),
            format!("secret error: {err}"),
        );
    } else {
        sources_status.insert(
            "artificial_analysis".to_string(),
            "unconfigured (optional free key: fireclick auth set artificial-analysis or [provider_api_key_cmds])".to_string(),
        );
    }

    if !any_network_ok && let Some(mut stale) = existing_cache {
        // Re-apply latest CLI allowlist even on stale network fallback.
        for c in &mut stale.detected_clis {
            c.allowed = cfg.allows_cli(&c.name);
        }
        stale.sources_status = sources_status;
        return Ok((stale, false, true));
    }

    let mut variants = materialize_variants(merged);
    enrich_family_native_clis(&mut detected_clis, &variants);
    inject_system1_decision_engines(config, home, &mut detected_clis, &mut variants);

    let cache = ModelBandsCache {
        schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
        fetched_at_epoch_s: now_s,
        cache_ttl_secs: cfg.cache_ttl_secs,
        config_fingerprint: fingerprint,
        sources_status,
        detected_clis,
        variants,
    };

    if let Some(parent) = cache_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp_path = cache_path.with_extension(format!("json.tmp.{}", std::process::id()));
    if let Ok(serialized) = serde_json::to_string_pretty(&cache)
        && fs::write(&tmp_path, serialized).is_ok()
    {
        let _ = fs::rename(&tmp_path, &cache_path);
    }

    Ok((cache, false, false))
}

fn inject_system1_decision_engines(
    config: &ResolvedConfig,
    home: &FireclickHome,
    detected_clis: &mut Vec<DetectedCli>,
    variants: &mut Vec<CatalogModelVariant>,
) {
    let mut sys1_models: Vec<CliModelAccess> = Vec::new();

    if provider_secret_configured(
        config,
        home,
        "google",
        &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
    ) {
        variants.push(CatalogModelVariant {
            canonical_key: "gemini-decision-2".to_string(),
            display_name: "Gemini Decision 2 (System-1)".to_string(),
            family: "google".to_string(),
            effort: "0-tok".to_string(),
            scores: AxisScores::default(),
            speed_tok_s: None,
            input_per_1m: Some(0.05),
            output_per_1m: Some(0.0),
            cache_read_per_1m: Some(0.01),
            effective_cost_per_1m: Some(0.05),
            context_length: Some(262_144),
            created_epoch_s: None,
            supported_efforts: vec!["0-tok".to_string()],
            sources: vec!["system1-decisions".to_string()],
        });
        sys1_models.push(CliModelAccess {
            cli: "fireclick-decisions".to_string(),
            cli_model_id: "gemini-decision-2".to_string(),
            canonical_key: "gemini-decision-2".to_string(),
            supported_efforts: vec!["0-tok".to_string()],
            provider_prefix: Some("google".to_string()),
        });
    }

    if provider_secret_configured(config, home, "openrouter", &["OPENROUTER_API_KEY"]) {
        variants.push(CatalogModelVariant {
            canonical_key: "jev-1-14".to_string(),
            display_name: "Jev 1.14 (System-1)".to_string(),
            family: "other".to_string(),
            effort: "0-tok".to_string(),
            scores: AxisScores::default(),
            speed_tok_s: None,
            input_per_1m: Some(0.05),
            output_per_1m: Some(0.0),
            cache_read_per_1m: Some(0.01),
            effective_cost_per_1m: Some(0.05),
            context_length: Some(128_000),
            created_epoch_s: None,
            supported_efforts: vec!["0-tok".to_string()],
            sources: vec!["system1-decisions".to_string()],
        });
        sys1_models.push(CliModelAccess {
            cli: "fireclick-decisions".to_string(),
            cli_model_id: "typesafe/jev-1.14".to_string(),
            canonical_key: "jev-1-14".to_string(),
            supported_efforts: vec!["0-tok".to_string()],
            provider_prefix: Some("openrouter".to_string()),
        });
    }

    if fc_ai::macos_fm_available() {
        variants.push(CatalogModelVariant {
            canonical_key: "apple-foundation-models".to_string(),
            display_name: "Apple FoundationModels (Local)".to_string(),
            family: "apple".to_string(),
            effort: "local".to_string(),
            scores: AxisScores::default(),
            speed_tok_s: None,
            input_per_1m: Some(0.0),
            output_per_1m: Some(0.0),
            cache_read_per_1m: Some(0.0),
            effective_cost_per_1m: Some(0.0),
            context_length: Some(4_096),
            created_epoch_s: None,
            supported_efforts: vec!["local".to_string()],
            sources: vec!["system1-decisions".to_string()],
        });
        sys1_models.push(CliModelAccess {
            cli: "fireclick-decisions".to_string(),
            cli_model_id: "macos-fm".to_string(),
            canonical_key: "apple-foundation-models".to_string(),
            supported_efforts: vec!["local".to_string()],
            provider_prefix: Some("apple".to_string()),
        });
    }

    if !sys1_models.is_empty() {
        detected_clis.push(DetectedCli {
            name: "fireclick-decisions".to_string(),
            binary_path: "builtin".to_string(),
            binary_mtime_secs: 0,
            allowed: true,
            discovery_source: "system1-decisions".to_string(),
            models: sys1_models,
        });
    }
}

pub fn format_bands_table(
    candidates: &[BandedCandidate],
    cache: &ModelBandsCache,
    cache_hit: bool,
    stale_fallback: bool,
    limit: usize,
) -> String {
    let mut out = String::new();
    let age_mins = (jiff::Timestamp::now().as_second() - cache.fetched_at_epoch_s).max(0) / 60;
    let count_band = |b: ModelBand| candidates.iter().filter(|c| c.band == b).count();
    out.push_str(&format!(
        "Model Pareto Bands (cache: {}, age: {}m / TTL {}m{})\n",
        if cache_hit { "hit" } else { "refreshed" },
        age_mins,
        cache.cache_ttl_secs / 60,
        if stale_fallback {
            ", stale-offline-fallback"
        } else {
            ""
        }
    ));
    for (src, st) in &cache.sources_status {
        out.push_str(&format!("  source[{src}]: {st}\n"));
    }
    out.push_str(&format!(
        "  counts: apex={} workhorse={} scout={} micro={} below-floor={} unscored-new={}\n\n",
        count_band(ModelBand::Band0Apex),
        count_band(ModelBand::Band1Workhorse),
        count_band(ModelBand::Band2Scout),
        count_band(ModelBand::Band3Micro),
        count_band(ModelBand::BelowFloor),
        count_band(ModelBand::UnscoredNew),
    ));
    out.push_str(&format!(
        "{:<16} {:<26} {:<8} {:<10} {:>6} {:>10} {:>8} {:<7} {}\n",
        "BAND", "MODEL", "EFFORT", "FAMILY", "SCORE", "EFF $/1M", "TOK/S", "PARETO", "CLIS"
    ));
    out.push_str(&"-".repeat(108));
    out.push('\n');

    let per_band_cap = (limit / 4).max(5);
    let mut printed = 0usize;
    for active_band in [
        ModelBand::Band0Apex,
        ModelBand::Band1Workhorse,
        ModelBand::Band2Scout,
        ModelBand::Band3Micro,
    ] {
        let mut group: Vec<&BandedCandidate> = candidates
            .iter()
            .filter(|c| c.band == active_band)
            .collect();
        if group.is_empty() {
            continue;
        }
        // Inside Scout/Micro, show Pareto-optimal candidates sorted by score desc (with System-1 at top of Micro).
        if active_band == ModelBand::Band3Micro {
            group.sort_by(|a, b| {
                let a_sys = a.sources.iter().any(|s| s == "system1-decisions");
                let b_sys = b.sources.iter().any(|s| s == "system1-decisions");
                b_sys
                    .cmp(&a_sys)
                    .then_with(|| b.pareto_optimal.cmp(&a.pareto_optimal))
                    .then_with(|| b.score.unwrap_or(-1.0).total_cmp(&a.score.unwrap_or(-1.0)))
                    .then_with(|| {
                        cost_speed_rank(a.effective_cost_per_1m, a.speed_tok_s)
                            .total_cmp(&cost_speed_rank(b.effective_cost_per_1m, b.speed_tok_s))
                    })
            });
        }
        let take_n = per_band_cap.min(limit.saturating_sub(printed));
        if take_n == 0 {
            break;
        }
        for c in group.into_iter().take(take_n) {
            let sc = c.score.map_or_else(
                || {
                    if c.sources.iter().any(|s| s == "system1-decisions") {
                        " sys1 ".to_string()
                    } else {
                        "   -  ".to_string()
                    }
                },
                |s| format!("{s:6.1}"),
            );
            let cost = c
                .effective_cost_per_1m
                .map_or_else(|| "     -    ".to_string(), |v| format!("${v:8.3}"));
            let spd = c
                .speed_tok_s
                .map_or_else(|| "    -   ".to_string(), |v| format!("{v:7.1}"));
            let pareto = if c.pareto_optimal { "yes" } else { "dom" };
            let clis: Vec<&str> = c
                .available_via
                .iter()
                .map(|o| o.cli.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let clis_txt = if clis.is_empty() {
                "-".to_string()
            } else {
                clis.join(",")
            };
            let mut name = c.display_name.clone();
            if name.chars().count() > 25 {
                name = name.chars().take(24).collect::<String>() + "…";
            }
            out.push_str(&format!(
                "{:<16} {:<26} {:<8} {:<10} {} {} {} {:<7} {}\n",
                c.band.as_str(),
                name,
                c.effort,
                c.family,
                sc,
                cost,
                spd,
                pareto,
                clis_txt
            ));
            printed += 1;
        }
    }
    let mut unscored_new: Vec<&BandedCandidate> = candidates
        .iter()
        .filter(|c| c.band == ModelBand::UnscoredNew && !c.available_via.is_empty())
        .collect();
    unscored_new.sort_by_key(|a| std::cmp::Reverse(a.created_epoch_s.unwrap_or(0)));
    unscored_new.truncate(8);
    if !unscored_new.is_empty() {
        let aa_ok = cache
            .sources_status
            .get("artificial_analysis")
            .is_some_and(|s| s.starts_with("ok"));
        if aa_ok {
            out.push_str("\nNew/unscored models available locally:\n");
        } else {
            out.push_str("\nNew/unscored models available locally (add free Artificial Analysis key via `fireclick auth set artificial-analysis` for Day-0 scores & tok/s):\n");
        }
        for u in unscored_new {
            let cost = u
                .effective_cost_per_1m
                .map_or_else(|| "n/a".to_string(), |v| format!("${v:.3}/1M eff"));
            let clis: Vec<&str> = u
                .available_via
                .iter()
                .map(|o| o.cli.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            out.push_str(&format!(
                "  - {} ({}, effort={}, {}, clis={})\n",
                u.display_name,
                u.family,
                u.effort,
                cost,
                clis.join(",")
            ));
        }
    }
    out
}

pub fn format_route_human(rec: &RouteRecommendation) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Model Route: role={} axis={} target_band={} mode={}\n",
        rec.role.as_str(),
        rec.axis.as_str(),
        rec.target_band.as_str(),
        rec.family_mode
    ));
    if let Some(ref m) = rec.recommended {
        let sc = m
            .score
            .map_or_else(|| "unscored".to_string(), |s| format!("{s:.1}"));
        let cost = m
            .effective_cost_per_1m
            .map_or_else(|| "n/a".to_string(), |c| format!("${c:.3}/1M eff"));
        let spd = m
            .speed_tok_s
            .map_or_else(|| "n/a".to_string(), |s| format!("{s:.1} tok/s"));
        out.push_str(&format!(
            "Recommended: {} [{} | effort={} | {} | score={} | {} | speed={}]\n",
            m.display_name,
            m.family,
            m.effort,
            m.band.as_str(),
            sc,
            cost,
            spd
        ));
    } else {
        out.push_str("Recommended: none (no allowed models available)\n");
    }
    if let Some(ref cmd) = rec.cli_command {
        out.push_str(&format!("Command: {cmd}\n"));
    }
    for r in &rec.reasons {
        out.push_str(&format!("Why: {r}\n"));
    }
    out.push_str(&format!("Cache guidance: {}\n", rec.cache_advice));
    if !rec.alternatives.is_empty() {
        out.push_str("Alternatives:\n");
        for alt in &rec.alternatives {
            let sc = alt
                .score
                .map_or_else(|| "-".to_string(), |s| format!("{s:.1}"));
            let cost = alt
                .effective_cost_per_1m
                .map_or_else(|| "-".to_string(), |c| format!("${c:.3}"));
            let cmd = alt
                .available_via
                .first()
                .map_or("", |o| o.command_hint.as_str());
            out.push_str(&format!(
                "  - {} ({}, effort={}, {}, score={}, eff={}) -> {}\n",
                alt.display_name,
                alt.family,
                alt.effort,
                alt.band.as_str(),
                sc,
                cost,
                cmd
            ));
        }
    }
    out
}

pub fn available_summary_json(
    cache: &ModelBandsCache,
    cfg: &ModelRoutingConfig,
    cache_hit: bool,
    stale_fallback: bool,
) -> Value {
    let clis_json: Vec<Value> = cache
        .detected_clis
        .iter()
        .map(|cli| {
            let allowed_models: Vec<&CliModelAccess> = cli
                .models
                .iter()
                .filter(|m| {
                    cli.allowed
                        && cfg.allows_model(&m.cli_model_id)
                        && cfg.allows_model(&m.canonical_key)
                        && cfg.allows_family(&infer_model_family(&m.canonical_key))
                })
                .collect();
            json!({
                "cli": cli.name,
                "binary_path": cli.binary_path,
                "allowed": cli.allowed,
                "discovery_source": cli.discovery_source,
                "detected_model_count": cli.models.len(),
                "allowed_model_count": allowed_models.len(),
                "sample_models": allowed_models.iter().take(12).map(|m| &m.cli_model_id).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "cache_hit": cache_hit,
        "stale_fallback": stale_fallback,
        "fetched_at_epoch_s": cache.fetched_at_epoch_s,
        "cache_ttl_secs": cache.cache_ttl_secs,
        "config_fingerprint": cache.config_fingerprint,
        "sources_status": cache.sources_status,
        "config": cfg,
        "clis": clis_json,
        "total_catalog_variants": cache.variants.len(),
    })
}

pub fn format_available_human(val: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Available CLIs & Model Routing Config (cache_hit={}, ttl={}s, fingerprint={})\n",
        val["cache_hit"], val["cache_ttl_secs"], val["config_fingerprint"]
    ));
    if let Some(srcs) = val["sources_status"].as_object() {
        for (k, v) in srcs {
            out.push_str(&format!("  source[{k}]: {}\n", v.as_str().unwrap_or("")));
        }
    }
    out.push('\n');
    if let Some(clis) = val["clis"].as_array() {
        for c in clis {
            let allowed = if c["allowed"].as_bool().unwrap_or(false) {
                "allowed"
            } else {
                "blocked-by-config"
            };
            out.push_str(&format!(
                "- {} [{}] ({}) — {}/{} models allowed ({})\n",
                c["cli"].as_str().unwrap_or(""),
                allowed,
                c["binary_path"].as_str().unwrap_or(""),
                c["allowed_model_count"],
                c["detected_model_count"],
                c["discovery_source"].as_str().unwrap_or("")
            ));
        }
    }
    out.push_str(
        "\nConfigure allowlists/denylists under `[model_routing]` in ~/.agents/fireclick/config.toml (fingerprint changes invalidate cache immediately).\n",
    );
    let _ = short_sha256_hex("ok");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cache() -> ModelBandsCache {
        let variants = vec![
            CatalogModelVariant {
                canonical_key: "gpt-6-3-astra".to_string(),
                display_name: "GPT-6.3 Astra".to_string(),
                family: "openai".to_string(),
                effort: "max".to_string(),
                scores: AxisScores {
                    coding: Some(67.7),
                    general: Some(74.7),
                    autonomy: Some(80.0),
                    writing: Some(82.0),
                },
                speed_tok_s: Some(65.0),
                input_per_1m: Some(8.0),
                output_per_1m: Some(40.0),
                cache_read_per_1m: Some(0.4),
                effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                    Some(8.0),
                    Some(40.0),
                    Some(0.4),
                    "max",
                ),
                context_length: Some(1_050_000),
                created_epoch_s: None,
                supported_efforts: vec![
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                    "max".into(),
                ],
                sources: vec!["epoch-cursorbench".into(), "openrouter".into()],
            },
            CatalogModelVariant {
                canonical_key: "gemini-4-neon".to_string(),
                display_name: "Gemini 4 Neon".to_string(),
                family: "google".to_string(),
                effort: "high".to_string(),
                scores: AxisScores {
                    coding: Some(63.7),
                    general: Some(70.5),
                    autonomy: Some(72.0),
                    writing: Some(80.0),
                },
                speed_tok_s: Some(127.0),
                input_per_1m: Some(3.0),
                output_per_1m: Some(15.0),
                cache_read_per_1m: Some(0.15),
                effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                    Some(3.0),
                    Some(15.0),
                    Some(0.15),
                    "high",
                ),
                context_length: Some(1_048_576),
                created_epoch_s: None,
                supported_efforts: vec!["medium".into(), "high".into(), "xhigh".into()],
                sources: vec!["epoch-cursorbench".into(), "openrouter".into()],
            },
            CatalogModelVariant {
                canonical_key: "gemini-4-carbon".to_string(),
                display_name: "Gemini 4 Carbon".to_string(),
                family: "google".to_string(),
                effort: "high".to_string(),
                scores: AxisScores {
                    coding: Some(61.5),
                    general: Some(69.0),
                    autonomy: Some(70.0),
                    writing: Some(79.0),
                },
                speed_tok_s: Some(47.0),
                input_per_1m: Some(4.0),
                output_per_1m: Some(20.0),
                cache_read_per_1m: Some(0.20),
                effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                    Some(4.0),
                    Some(20.0),
                    Some(0.20),
                    "high",
                ),
                context_length: Some(1_048_576),
                created_epoch_s: None,
                supported_efforts: vec!["medium".into(), "high".into()],
                sources: vec!["epoch-cursorbench".into(), "openrouter".into()],
            },
            CatalogModelVariant {
                canonical_key: "gemini-helium".to_string(),
                display_name: "Gemini Helium".to_string(),
                family: "google".to_string(),
                effort: "xhigh".to_string(),
                scores: AxisScores {
                    coding: Some(62.0),
                    general: Some(68.2),
                    autonomy: Some(68.0),
                    writing: Some(78.0),
                },
                speed_tok_s: Some(190.0),
                input_per_1m: Some(1.5),
                output_per_1m: Some(7.5),
                cache_read_per_1m: Some(0.075),
                effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                    Some(1.5),
                    Some(7.5),
                    Some(0.075),
                    "xhigh",
                ),
                context_length: Some(1_048_576),
                created_epoch_s: None,
                supported_efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                ],
                sources: vec!["artificial-analysis".into(), "openrouter".into()],
            },
            CatalogModelVariant {
                canonical_key: "claude-haiku-5-5".to_string(),
                display_name: "Claude Haiku 5.5".to_string(),
                family: "anthropic".to_string(),
                effort: "low".to_string(),
                scores: AxisScores {
                    coding: Some(46.0),
                    general: Some(55.0),
                    autonomy: Some(48.0),
                    writing: Some(72.0),
                },
                speed_tok_s: Some(210.0),
                input_per_1m: Some(0.10),
                output_per_1m: Some(0.50),
                cache_read_per_1m: Some(0.01),
                effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                    Some(0.10),
                    Some(0.50),
                    Some(0.01),
                    "low",
                ),
                context_length: Some(1_000_000),
                created_epoch_s: None,
                supported_efforts: vec!["low".into(), "medium".into()],
                sources: vec!["openrouter".into()],
            },
        ];
        let detected_clis = vec![
            DetectedCli {
                name: "codex".to_string(),
                binary_path: "/usr/local/bin/codex".to_string(),
                binary_mtime_secs: 100,
                allowed: true,
                discovery_source: "test".to_string(),
                models: vec![CliModelAccess {
                    cli: "codex".to_string(),
                    cli_model_id: "gpt-6.3-astra".to_string(),
                    canonical_key: "gpt-6-3-astra".to_string(),
                    supported_efforts: vec!["high".into(), "xhigh".into(), "max".into()],
                    provider_prefix: Some("openai".into()),
                }],
            },
            DetectedCli {
                name: "pi".to_string(),
                binary_path: "/usr/local/bin/pi".to_string(),
                binary_mtime_secs: 100,
                allowed: true,
                discovery_source: "test".to_string(),
                models: vec![
                    CliModelAccess {
                        cli: "pi".to_string(),
                        cli_model_id: "google/gemini-4-neon".to_string(),
                        canonical_key: "gemini-4-neon".to_string(),
                        supported_efforts: vec!["medium".into(), "high".into(), "xhigh".into()],
                        provider_prefix: Some("google".into()),
                    },
                    CliModelAccess {
                        cli: "pi".to_string(),
                        cli_model_id: "google/gemini-4-carbon".to_string(),
                        canonical_key: "gemini-4-carbon".to_string(),
                        supported_efforts: vec!["high".into()],
                        provider_prefix: Some("google".into()),
                    },
                    CliModelAccess {
                        cli: "pi".to_string(),
                        cli_model_id: "google/gemini-helium".to_string(),
                        canonical_key: "gemini-helium".to_string(),
                        supported_efforts: vec![
                            "low".into(),
                            "medium".into(),
                            "high".into(),
                            "xhigh".into(),
                        ],
                        provider_prefix: Some("google".into()),
                    },
                    CliModelAccess {
                        cli: "pi".to_string(),
                        cli_model_id: "anthropic/claude-haiku-5-5".to_string(),
                        canonical_key: "claude-haiku-5-5".to_string(),
                        supported_efforts: vec!["low".into()],
                        provider_prefix: Some("anthropic".into()),
                    },
                ],
            },
        ];
        ModelBandsCache {
            schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
            fetched_at_epoch_s: 1_000,
            cache_ttl_secs: 14_400,
            config_fingerprint: "abc".to_string(),
            sources_status: BTreeMap::new(),
            detected_clis,
            variants,
        }
    }

    #[test]
    fn canonicalization_aligns_openrouter_epoch_and_pi_identifiers() {
        assert_eq!(normalize_model_key("google/gemini-helium"), "gemini-helium");
        assert_eq!(normalize_model_key("Gemini Helium"), "gemini-helium");
        assert_eq!(
            normalize_model_key_and_effort("gemini-4-neon_xhigh"),
            ("gemini-4-neon".to_string(), Some("xhigh".to_string()))
        );
        assert_eq!(
            normalize_model_key_and_effort("anthropic/claude-opus-5.5"),
            ("claude-opus-5-5".to_string(), None)
        );
        assert_eq!(
            normalize_model_key_and_effort("claude-opus-5-5_max"),
            ("claude-opus-5-5".to_string(), Some("max".to_string()))
        );
        assert_eq!(infer_model_family("google/gemini-helium"), "google");
        assert_eq!(infer_model_family("gpt-6.3-astra"), "openai");
    }

    #[test]
    fn pareto_clustering_marks_dominated_models_and_routes_executor_and_alt_critic() {
        let cache = sample_cache();
        let cfg = ModelRoutingConfig::default();

        // 1. Carbon (high) is strictly dominated on coding by Neon (high): lower score, higher cost, slower.
        let bands = cluster_variants_into_bands(
            &cache.variants,
            &cache.detected_clis,
            &cfg,
            RoutingAxis::Coding,
            true,
        );
        let carbon = bands.iter().find(|c| c.canonical_key == "gemini-4-carbon");
        assert!(carbon.is_some());
        if let Some(c) = carbon {
            assert!(
                !c.pareto_optimal,
                "Carbon (high) should be dominated by Neon (high)"
            );
        }

        // 2. Executor inside Google family picks cheapest Band-1 workhorse (Helium xhigh) over pricier Neon.
        let exec_rec = recommend_route(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                cli_filter: None,
                prompt_signals: None,
            },
            true,
            false,
            1_100,
        );
        assert_eq!(exec_rec.family_mode, "in-family");
        assert_eq!(
            exec_rec
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("gemini-helium")
        );

        // 3. Critic or >=2 stuck attempts forces cross-family alt (OpenAI Astra) when current is Google.
        let critic_rec = recommend_route(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                cli_filter: None,
                prompt_signals: None,
            },
            true,
            false,
            1_100,
        );
        assert_eq!(critic_rec.family_mode, "cross-family-alt");
        assert_eq!(
            critic_rec.recommended.as_ref().map(|r| r.family.as_str()),
            Some("openai")
        );
        assert!(
            critic_rec
                .cli_command
                .as_deref()
                .unwrap_or("")
                .contains("codex exec")
        );

        // 4. Config fingerprint changes whenever allowlist or AA secret source changes (guaranteeing instant cache invalidation).
        let fp1 = compute_config_fingerprint(&cfg, &cache.detected_clis, "cmd=|env=0|cred_mtime=0");
        let mut cfg2 = cfg.clone();
        cfg2.denied_clis.push("codex".to_string());
        let fp2 =
            compute_config_fingerprint(&cfg2, &cache.detected_clis, "cmd=|env=0|cred_mtime=0");
        let fp3 = compute_config_fingerprint(
            &cfg,
            &cache.detected_clis,
            "cmd=op read 'op://Vault/item/credential'|env=0|cred_mtime=0",
        );
        assert_ne!(fp1, fp2);
        assert_ne!(fp1, fp3);

        // 5. 4-hour TTL and config-fingerprint invalidation checks.
        let mut fresh_cache = cache.clone();
        fresh_cache.config_fingerprint = fp1.clone();
        fresh_cache.fetched_at_epoch_s = 10_000;
        assert!(is_cache_fresh(&fresh_cache, &fp1, 14_400, 10_000 + 3_600));
        assert!(!is_cache_fresh(&fresh_cache, &fp1, 14_400, 10_000 + 14_400));
        assert!(!is_cache_fresh(&fresh_cache, &fp2, 14_400, 10_000 + 60));

        // 6. Model allowlist / denylist filters out disallowed models and families.
        let mut restricted = ModelRoutingConfig::default();
        restricted.denied_models.push("*helium*".to_string());
        let filtered = cluster_variants_into_bands(
            &cache.variants,
            &cache.detected_clis,
            &restricted,
            RoutingAxis::Coding,
            true,
        );
        assert!(filtered.iter().all(|c| c.canonical_key != "gemini-helium"));
    }

    #[test]
    fn aa_v2_parsing_normalizes_scores_extracts_efforts_and_reads_performance_v3() {
        assert_eq!(
            parse_aa_model_key_and_effort("gemini-helium", Some("Gemini Helium (Xhigh)")),
            (
                "gemini-helium".to_string(),
                "Gemini Helium".to_string(),
                Some("xhigh".to_string())
            )
        );
        assert_eq!(
            parse_aa_model_key_and_effort("gemini-helium-high", Some("Gemini Helium (High)")),
            (
                "gemini-helium".to_string(),
                "Gemini Helium".to_string(),
                Some("high".to_string())
            )
        );
        assert_eq!(
            parse_aa_model_key_and_effort(
                "claude-opus-5-5",
                Some("Claude Opus 5.5 (Max, Default Fallback)")
            ),
            (
                "claude-opus-5-5".to_string(),
                "Claude Opus 5.5".to_string(),
                Some("max".to_string())
            )
        );
        assert_eq!(
            parse_aa_model_key_and_effort(
                "claude-fable-5-2-medium",
                Some("Claude Fable 5.2 (Medium, Default Fallback)")
            ),
            (
                "claude-fable-5-2".to_string(),
                "Claude Fable 5.2".to_string(),
                Some("medium".to_string())
            )
        );
        assert_eq!(
            parse_aa_model_key_and_effort(
                "gpt-6-1-terra-non-reasoning",
                Some("GPT-6.1 Terra (Non-reasoning)")
            ),
            (
                "gpt-6-1-terra".to_string(),
                "GPT-6.1 Terra".to_string(),
                Some("none".to_string())
            )
        );
        assert_eq!(
            parse_aa_model_key_and_effort("qwen3-max-preview", Some("Qwen3 Max (Preview)")),
            (
                "qwen3-max".to_string(),
                "Qwen3 Max (Preview)".to_string(),
                None
            )
        );

        let items = vec![
            json!({
                "slug": "claude-fable-5-2",
                "name": "Claude Fable 5.2 (Max, Default Fallback)",
                "model_creator": { "name": "Anthropic" },
                "evaluations": {
                    "artificial_analysis_intelligence_index": 62.0,
                    "artificial_analysis_coding_index": null,
                    "artificial_analysis_agentic_index": null
                },
                "performance": { "median_output_tokens_per_second": null },
                "performance_v3": { "mean_output_tokens_per_second": 108.0 },
                "pricing": { "price_1m_input_tokens": 8.0, "price_1m_output_tokens": 40.0 }
            }),
            json!({
                "slug": "gemini-helium-high",
                "name": "Gemini Helium (High)",
                "model_creator": { "name": "Google" },
                "evaluations": { "artificial_analysis_intelligence_index": 50.0 },
                "performance": { "median_output_tokens_per_second": null },
                "performance_v3": { "mean_output_tokens_per_second": 249.4 },
                "pricing": { "price_1m_input_tokens": 1.5, "price_1m_output_tokens": 7.5 }
            }),
            json!({
                "slug": "gemini-helium-low",
                "name": "Gemini Helium (Low)",
                "model_creator": { "name": "Google" },
                "evaluations": { "artificial_analysis_intelligence_index": 25.0 },
                "performance": { "median_output_tokens_per_second": null },
                "performance_v3": { "mean_output_tokens_per_second": 215.0 },
                "pricing": { "price_1m_input_tokens": 1.5, "price_1m_output_tokens": 7.5 }
            }),
            json!({
                "slug": "gpt-6-3-astra-persistent",
                "name": "GPT-6.3 Astra (Persistent)",
                "model_creator": { "name": "OpenAI" },
                "evaluations": { "artificial_analysis_intelligence_index": null },
                "performance_v3": { "mean_output_tokens_per_second": 55.0 },
                "pricing": { "price_1m_input_tokens": 8.0, "price_1m_output_tokens": 40.0 }
            }),
        ];

        let mut merged = BTreeMap::new();
        let records = parse_aa_items(&items);
        assert_eq!(merge_aa_records(records, &mut merged), 4);
        let variants = materialize_variants(merged);

        let fable = variants
            .iter()
            .find(|v| v.canonical_key == "claude-fable-5-2" && v.effort == "max");
        assert!(fable.is_some());
        if let Some(f) = fable {
            assert_eq!(f.scores.general, Some(100.0));
            assert_eq!(f.speed_tok_s, Some(108.0));
        }

        let helium_high = variants
            .iter()
            .find(|v| v.canonical_key == "gemini-helium" && v.effort == "high");
        assert!(helium_high.is_some());
        if let Some(h) = helium_high {
            assert_eq!(h.speed_tok_s, Some(249.4));
            assert!(h.scores.general.is_some_and(|s| (s - 80.65).abs() < 0.05));
        }

        let helium_low = variants
            .iter()
            .find(|v| v.canonical_key == "gemini-helium" && v.effort == "low");
        assert!(helium_low.is_some());
        if let Some(l) = helium_low {
            assert_eq!(l.speed_tok_s, Some(215.0));
        }

        assert!(
            variants.iter().all(|v| v.effort != "persistent"),
            "null-evaluation AA records must not create phantom effort variants"
        );
    }

    #[test]
    fn warm_cache_hit_does_not_execute_api_key_cmd() {
        let tmp = std::env::temp_dir().join(format!(
            "fireclick-aa-lazy-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("cache")).ok();
        let sentinel = tmp.join("cmd-was-executed");
        let cmd = format!("touch {} && echo secret", sentinel.display());
        let config_toml = format!(
            "[provider_api_key_cmds]\n\"artificial-analysis\" = \"{}\"\n",
            cmd.replace('\\', "\\\\").replace('"', "\\\"")
        );
        fs::write(tmp.join("config.toml"), config_toml).ok();

        let home = FireclickHome::from_path(&tmp);
        let resolved = ResolvedConfig::load_for_home(&tmp, &home, &|_| None);
        assert!(resolved.is_ok());
        if let Ok(cfg) = resolved {
            let fast_clis = discover_local_clis(&cfg.model_routing, false);
            let sig = aa_key_source_signature(&cfg, &home);
            let fp = compute_config_fingerprint(&cfg.model_routing, &fast_clis, &sig);
            let mut warm = sample_cache();
            warm.config_fingerprint = fp;
            warm.fetched_at_epoch_s = jiff::Timestamp::now().as_second();
            let cache_path = model_bands_cache_path(&home);
            let serialized = serde_json::to_string(&warm).unwrap_or_default();
            fs::write(&cache_path, serialized).ok();

            let loaded = load_or_refresh_model_bands(&cfg, &home, false);
            assert!(loaded.is_ok());
            if let Ok((_, hit, stale)) = loaded {
                assert!(hit, "expected warm cache hit");
                assert!(!stale);
            }
            assert!(
                !sentinel.exists(),
                "api_key_cmd must never run on a warm cache hit"
            );
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unsuffixed_base_scores_do_not_leak_onto_low_effort_variants() {
        let mut merged = BTreeMap::new();
        let mut m = MutableModelMerge {
            display_name: "Gemini 4 Argon".to_string(),
            family: "google".to_string(),
            input_per_1m: Some(4.0),
            output_per_1m: Some(20.0),
            base_scores: AxisScores {
                general: Some(87.7),
                ..AxisScores::default()
            },
            ..MutableModelMerge::default()
        };
        m.effort_scores.insert(
            "high".to_string(),
            AxisScores {
                coding: Some(81.0),
                ..AxisScores::default()
            },
        );
        m.effort_scores.insert(
            "low".to_string(),
            AxisScores {
                coding: Some(70.8),
                ..AxisScores::default()
            },
        );
        merged.insert("gemini-4-argon".to_string(), m);

        let variants = materialize_variants(merged);
        let low = variants.iter().find(|v| v.effort == "low");
        let high = variants.iter().find(|v| v.effort == "high");
        assert!(low.is_some());
        assert!(high.is_some());
        if let Some(l) = low {
            assert_eq!(
                l.scores.general, None,
                "low effort must not inherit unsuffixed base_scores.general"
            );
        }
        if let Some(h) = high {
            assert_eq!(h.scores.general, Some(87.7));
        }
    }

    #[test]
    fn band_split_speed_tiebreak_and_system1_micro_routing() {
        let mut cache = sample_cache();
        // Add a fast Band-2 scout, a cheap Band-3 micro, a weak BelowFloor model, and a System-1 engine.
        cache.variants.push(CatalogModelVariant {
            canonical_key: "gpt-6-luna".to_string(),
            display_name: "GPT-6 Luna".to_string(),
            family: "openai".to_string(),
            effort: "max".to_string(),
            scores: AxisScores {
                coding: Some(77.6),
                general: Some(77.6),
                autonomy: None,
                writing: None,
            },
            speed_tok_s: Some(140.0),
            input_per_1m: Some(0.1),
            output_per_1m: Some(0.5),
            cache_read_per_1m: Some(0.01),
            effective_cost_per_1m: Some(0.128),
            context_length: Some(128_000),
            created_epoch_s: None,
            supported_efforts: vec!["max".into()],
            sources: vec!["artificial-analysis".into()],
        });
        cache.variants.push(CatalogModelVariant {
            canonical_key: "weak-legacy".to_string(),
            display_name: "Weak Legacy".to_string(),
            family: "openai".to_string(),
            effort: "none".to_string(),
            scores: AxisScores {
                coding: Some(22.0),
                general: Some(22.0),
                autonomy: None,
                writing: None,
            },
            speed_tok_s: Some(300.0),
            input_per_1m: Some(0.05),
            output_per_1m: Some(0.1),
            cache_read_per_1m: Some(0.01),
            effective_cost_per_1m: Some(0.02),
            context_length: Some(32_000),
            created_epoch_s: None,
            supported_efforts: vec!["none".into()],
            sources: vec!["artificial-analysis".into()],
        });
        cache.variants.push(CatalogModelVariant {
            canonical_key: "gemini-decision-2".to_string(),
            display_name: "Gemini Decision 2 (System-1)".to_string(),
            family: "google".to_string(),
            effort: "0-tok".to_string(),
            scores: AxisScores::default(),
            speed_tok_s: None,
            input_per_1m: Some(0.05),
            output_per_1m: Some(0.0),
            cache_read_per_1m: Some(0.01),
            effective_cost_per_1m: Some(0.05),
            context_length: Some(262_144),
            created_epoch_s: None,
            supported_efforts: vec!["0-tok".into()],
            sources: vec!["system1-decisions".into()],
        });
        // Scale sample_cache apex score to 100 so absolute band floors (70/55) reflect live normalized scale.
        if let Some(astra) = cache
            .variants
            .iter_mut()
            .find(|v| v.canonical_key == "gpt-6-3-astra")
        {
            astra.scores.coding = Some(100.0);
        }
        cache.detected_clis[0].models.push(CliModelAccess {
            cli: "codex".to_string(),
            cli_model_id: "gpt-6-luna".to_string(),
            canonical_key: "gpt-6-luna".to_string(),
            supported_efforts: vec!["max".into()],
            provider_prefix: Some("openai".into()),
        });
        cache.detected_clis[0].models.push(CliModelAccess {
            cli: "codex".to_string(),
            cli_model_id: "weak-legacy".to_string(),
            canonical_key: "weak-legacy".to_string(),
            supported_efforts: vec!["none".into()],
            provider_prefix: Some("openai".into()),
        });
        cache.detected_clis.push(DetectedCli {
            name: "fireclick-decisions".to_string(),
            binary_path: "builtin".to_string(),
            binary_mtime_secs: 0,
            allowed: true,
            discovery_source: "system1-decisions".to_string(),
            models: vec![CliModelAccess {
                cli: "fireclick-decisions".to_string(),
                cli_model_id: "gemini-decision-2".to_string(),
                canonical_key: "gemini-decision-2".to_string(),
                supported_efforts: vec!["0-tok".into()],
                provider_prefix: Some("google".into()),
            }],
        });

        let cfg = ModelRoutingConfig::default();
        let bands = cluster_variants_into_bands(
            &cache.variants,
            &cache.detected_clis,
            &cfg,
            RoutingAxis::Coding,
            true,
        );
        assert_eq!(
            bands
                .iter()
                .find(|c| c.canonical_key == "gpt-6-luna")
                .map(|c| c.band),
            Some(ModelBand::Band2Scout)
        );
        assert_eq!(
            bands
                .iter()
                .find(|c| c.canonical_key == "weak-legacy")
                .map(|c| c.band),
            Some(ModelBand::BelowFloor)
        );
        assert_eq!(
            bands
                .iter()
                .find(|c| c.canonical_key == "gemini-decision-2")
                .map(|c| c.band),
            Some(ModelBand::Band3Micro)
        );

        // Extraction task routes to System-1 `gemini-decision-2` in Band3Micro and never picks `weak-legacy`.
        let ext_rec = recommend_route(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                task: Some(RoutingTask::Extraction),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                cli_filter: None,
                prompt_signals: None,
            },
            true,
            false,
            1_100,
        );
        assert_eq!(ext_rec.target_band, ModelBand::Band3Micro);
        assert_eq!(
            ext_rec
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("gemini-decision-2")
        );

        // Speed-adjusted cost rewards 243 tok/s over 46 tok/s at comparable dollar price.
        assert!(cost_speed_rank(Some(1.52), Some(243.0)) < cost_speed_rank(Some(1.28), Some(46.0)));
    }

    #[test]
    fn prompt_signals_route_across_all_four_bands_and_respect_explicit_overrides() {
        let base_req = |explicit_role: bool, role: RoutingRole, same_family: bool| RouteRequest {
            role,
            explicit_role,
            task: None,
            current_model: Some("google/gemini-4-neon".to_string()),
            stuck_attempts: 0,
            need_alt: false,
            same_family,
            cli_filter: None,
            prompt_signals: None,
        };
        let mk_sig = |axis: RoutingAxis,
                      complexity: usize,
                      comp_norm: f64,
                      oracle: &str,
                      blast: usize,
                      indep: bool,
                      pure_cls: bool| PromptRoutingSignals {
            axis,
            complexity,
            complexity_normalized: comp_norm,
            oracle_speed: oracle.to_string(),
            blast_radius: blast,
            needs_independence: indep,
            independence_prob: if indep { 0.92 } else { 0.05 },
            is_pure_classification: pure_cls,
            classification_prob: if pure_cls { 0.94 } else { 0.04 },
            engine_provider: "google".to_string(),
            engine_model: "gemini-decision-2".to_string(),
            latency_ms: 160,
        };

        // 1. Pure classification -> Band3Micro
        let s_micro = mk_sig(
            RoutingAxis::Coding,
            0,
            0.1,
            "fast_deterministic",
            0,
            false,
            true,
        );
        let (_, b_micro, _, alt_micro) =
            derive_route_from_signals(&s_micro, &base_req(false, RoutingRole::Director, false));
        assert_eq!(b_micro, ModelBand::Band3Micro);
        assert!(!alt_micro);

        // 2. Trivial lookup / typo -> Band2Scout
        let s_scout = mk_sig(
            RoutingAxis::Coding,
            0,
            0.12,
            "fast_deterministic",
            0,
            false,
            false,
        );
        let (_, b_scout, r_scout, _) =
            derive_route_from_signals(&s_scout, &base_req(false, RoutingRole::Director, false));
        assert_eq!(b_scout, ModelBand::Band2Scout);
        assert_eq!(r_scout, RoutingRole::Scout);

        // 3. Routine feature / multi-file refactor with fast tests -> Band1Workhorse
        let s_work = mk_sig(
            RoutingAxis::Coding,
            2,
            0.65,
            "fast_deterministic",
            1,
            false,
            false,
        );
        let (_, b_work, r_work, alt_work) =
            derive_route_from_signals(&s_work, &base_req(false, RoutingRole::Director, false));
        assert_eq!(b_work, ModelBand::Band1Workhorse);
        assert_eq!(r_work, RoutingRole::Executor);
        assert!(!alt_work);

        // 4. Frontier concurrency / security audit -> Band0Apex + cross-family alt
        let s_apex = mk_sig(
            RoutingAxis::Coding,
            3,
            0.95,
            "delayed_or_subjective",
            2,
            true,
            false,
        );
        let (_, b_apex, r_apex, alt_apex) =
            derive_route_from_signals(&s_apex, &base_req(false, RoutingRole::Director, false));
        assert_eq!(b_apex, ModelBand::Band0Apex);
        assert_eq!(r_apex, RoutingRole::Critic);
        assert!(alt_apex);

        // 5. `--cli pi` filter returns only Pi-launchable candidates
        let cache = sample_cache();
        let cfg = ModelRoutingConfig::default();
        let pi_rec = recommend_route(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                cli_filter: Some("pi".to_string()),
                prompt_signals: None,
            },
            true,
            false,
            1_100,
        );
        assert_eq!(
            pi_rec
                .recommended
                .as_ref()
                .and_then(|r| r.available_via.first())
                .map(|o| o.cli.as_str()),
            Some("pi")
        );
    }
}
