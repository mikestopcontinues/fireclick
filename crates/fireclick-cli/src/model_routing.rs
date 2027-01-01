use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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

pub const MODEL_BANDS_CACHE_SCHEMA_VERSION: u32 = 3;
const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
const EPOCH_BENCHMARKS_ZIP_URL: &str = "https://epoch.ai/data/benchmark_data.zip";
const ARTIFICIAL_ANALYSIS_FREE_URL: &str =
    "https://artificialanalysis.ai/api/v2/language/models/free";
const FETCH_TIMEOUT_SECS: u64 = 12;
const CLI_DISCOVERY_TIMEOUT_MS: u64 = 8_000;
const MAX_PRESERVED_CLI_CACHE_AGE_SECS: i64 = 24 * 3_600;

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
            "bugfix" | "fix" | "feature" | "code" | "coding" | "impl" | "implement" | "ui"
            | "frontend" => Some(Self::Bugfix),
            "refactor" | "migration" => Some(Self::Refactor),
            "architecture" | "design" | "rfc" => Some(Self::Architecture),
            "concurrency" | "proof" | "debugging" | "hard-bug" => Some(Self::Concurrency),
            "security" | "audit" | "auth" | "crypto" | "review" | "verify" => Some(Self::Security),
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
            // When direct coding benchmarks are not yet published for a new agentic model
            // (e.g. DeepSeek V4.1 Flash 1214), blend its published agentic autonomy score with
            // general capability (symmetric 50/50 blend so both strong and weak autonomy count).
            RoutingAxis::Coding => self.coding.or(match (self.general, self.autonomy) {
                (Some(g), Some(a)) => Some(g * 0.5 + a * 0.5),
                (Some(g), None) => Some(g),
                (None, Some(a)) => Some(a * 0.85),
                (None, None) => None,
            }),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_per_1m: Option<f64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openrouter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_dimension_cost_per_1m: Option<f64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openrouter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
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
    pub any_family: bool,
    pub cli_filter: Option<String>,
    pub provider_filter: Option<String>,
    pub prompt_signals: Option<PromptRoutingSignals>,
}

impl Default for RouteRequest {
    fn default() -> Self {
        Self {
            role: RoutingRole::Director,
            explicit_role: false,
            task: None,
            current_model: None,
            stuck_attempts: 0,
            need_alt: false,
            same_family: false,
            any_family: false,
            cli_filter: None,
            provider_filter: None,
            prompt_signals: None,
        }
    }
}

pub const PROVIDER_HEALTH_SCHEMA_VERSION: u32 = 1;

fn default_provider_health_version() -> u32 {
    PROVIDER_HEALTH_SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderCooldown {
    pub cli: String,
    pub reason: String,
    pub recorded_at_unix: u64,
    pub expires_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderHealthState {
    #[serde(default = "default_provider_health_version")]
    pub version: u32,
    #[serde(default)]
    pub cooldowns: BTreeMap<String, ProviderCooldown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_warning: Option<String>,
}

impl Default for ProviderHealthState {
    fn default() -> Self {
        Self {
            version: PROVIDER_HEALTH_SCHEMA_VERSION,
            cooldowns: BTreeMap::new(),
            health_warning: None,
        }
    }
}

fn canonicalize_cooldown_provider(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if low == "x-ai" {
        "xai".to_string()
    } else {
        low
    }
}

fn canonicalize_cooldown_key(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if let Some((cli_part, prov_part)) = low.split_once(':') {
        let cli_norm = normalize_provider_cli(cli_part);
        let prov_norm = canonicalize_cooldown_provider(prov_part);
        if cli_norm.is_empty() || prov_norm.is_empty() {
            String::new()
        } else {
            format!("{cli_norm}:{prov_norm}")
        }
    } else {
        normalize_provider_cli(&low)
    }
}

fn first_party_cli_for_provider(prov: &str) -> Option<&'static str> {
    match prov {
        "openai-codex" => Some("codex"),
        "anthropic" => Some("claude"),
        "xai" | "x-ai" => Some("grok"),
        _ => None,
    }
}

fn equivalent_provider_for_first_party_cli(cli: &str) -> Option<&'static str> {
    match cli {
        "codex" => Some("openai-codex"),
        "claude" => Some("anthropic"),
        "grok" => Some("xai"),
        _ => None,
    }
}

fn is_quota_or_billing_cooldown(cd: &ProviderCooldown) -> bool {
    matches!(
        cd.reason.trim().to_ascii_lowercase().as_str(),
        "quota"
            | "rate_limit"
            | "ratelimit"
            | "usage_limit"
            | "429"
            | "402"
            | "billing"
            | "subscription"
            | "payment"
            | "plan_ended"
    )
}

impl ProviderHealthState {
    pub fn active_cooldown(&self, cli: &str, now_unix: u64) -> Option<&ProviderCooldown> {
        let key = canonicalize_cooldown_key(cli);
        self.cooldowns
            .get(&key)
            .filter(|cd| cd.expires_at_unix > now_unix)
    }

    pub fn active_launch_cooldown(
        &self,
        cli: &str,
        provider: Option<&str>,
        now_unix: u64,
    ) -> Option<&ProviderCooldown> {
        if let Some(cd) = self.active_cooldown(cli, now_unix) {
            return Some(cd);
        }
        let prov = canonicalize_cooldown_provider(provider?);
        if prov.is_empty() {
            return None;
        }
        let cli_norm = normalize_provider_cli(cli);
        for candidate_prov in [prov.as_str(), if prov == "xai" { "x-ai" } else { "" }] {
            if candidate_prov.is_empty() {
                continue;
            }
            let scoped_key = format!("{cli_norm}:{candidate_prov}");
            if let Some(cd) = self
                .cooldowns
                .get(&scoped_key)
                .filter(|cd| cd.expires_at_unix > now_unix)
            {
                return Some(cd);
            }
        }
        // Unscoped provider cooldowns (e.g. `openrouter`, `meta`, `google`, `google-ai-ultra`,
        // `openai-codex`) apply consistently across Rust launch pruning and `cooled_providers`
        // without mapping standalone CLI keys (`claude`, `codex`, `grok`, `pi`, `opencode`, `agy`)
        // onto unrelated providers.
        if !matches!(
            prov.as_str(),
            "claude" | "codex" | "grok" | "pi" | "opencode" | "agy"
        ) {
            for candidate_prov in [prov.as_str(), if prov == "xai" { "x-ai" } else { "" }] {
                if candidate_prov.is_empty() {
                    continue;
                }
                if let Some(cd) = self
                    .cooldowns
                    .get(candidate_prov)
                    .filter(|cd| cd.expires_at_unix > now_unix)
                {
                    return Some(cd);
                }
            }
        }
        // Map first-party subscription/quota/billing cooldowns onto equivalent direct provider
        // namespaces (`codex` -> `openai-codex`, `claude` -> `anthropic`, `grok` -> `xai`),
        // never onto metered `openrouter`.
        if let Some(fp_cli) = first_party_cli_for_provider(&prov)
            && let Some(cd) = self
                .cooldowns
                .get(fp_cli)
                .filter(|cd| cd.expires_at_unix > now_unix && is_quota_or_billing_cooldown(cd))
        {
            return Some(cd);
        }
        None
    }

    /// Collects machine-readable cooled provider keys relevant to the target multi-provider
    /// harness (`pi` / `pi-roam` / `opencode`) so downstream plugins exclude cooled providers
    /// before canonical-key matching.
    pub fn collect_cooled_providers_for_harness(
        &self,
        active_harness: Option<&str>,
        cli_filter: Option<&str>,
        now_unix: u64,
    ) -> Vec<String> {
        let mut out = BTreeSet::new();
        let target_cli = cli_filter
            .map(normalize_provider_cli)
            .filter(|s| !s.is_empty())
            .or_else(|| active_harness.map(normalize_provider_cli));
        for (key, cd) in &self.cooldowns {
            if cd.expires_at_unix <= now_unix {
                continue;
            }
            let low = key.trim().to_ascii_lowercase();
            if let Some((scope_cli, scope_prov)) = low.split_once(':') {
                if target_cli
                    .as_deref()
                    .is_none_or(|t| t.eq_ignore_ascii_case(scope_cli))
                {
                    let prov = canonicalize_cooldown_provider(scope_prov);
                    if !prov.is_empty() {
                        out.insert(prov);
                    }
                }
            } else if let Some(eq_prov) = equivalent_provider_for_first_party_cli(&low) {
                if is_quota_or_billing_cooldown(cd) {
                    out.insert(eq_prov.to_string());
                }
            } else if !matches!(
                low.as_str(),
                "claude" | "codex" | "grok" | "pi" | "opencode" | "agy"
            ) {
                let prov = canonicalize_cooldown_provider(&low);
                if !prov.is_empty() {
                    out.insert(prov);
                }
            }
        }
        out.into_iter().collect()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RouteContext<'a> {
    pub health: Option<&'a ProviderHealthState>,
    pub active_harness: Option<&'a str>,
    pub cache_hit: bool,
    pub stale_fallback: bool,
    pub now_epoch_s: i64,
    pub catalog_pool: bool,
    pub require_tools: bool,
}

fn default_route_policy_auto_cheap_cap_per_1m() -> f64 {
    fc_core::config::DEFAULT_AUTO_CHEAP_CAP_PER_1M
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoutePolicy {
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub denied_models: Vec<String>,
    #[serde(default)]
    pub allowed_families: Vec<String>,
    #[serde(default)]
    pub allowed_clis: Vec<String>,
    #[serde(default)]
    pub denied_clis: Vec<String>,
    #[serde(default = "default_route_policy_auto_cheap_cap_per_1m")]
    pub auto_cheap_cap_per_1m: f64,
}

impl Default for RoutePolicy {
    fn default() -> Self {
        Self {
            allowed_models: Vec::new(),
            denied_models: Vec::new(),
            allowed_families: Vec::new(),
            allowed_clis: Vec::new(),
            denied_clis: Vec::new(),
            auto_cheap_cap_per_1m: default_route_policy_auto_cheap_cap_per_1m(),
        }
    }
}

impl RoutePolicy {
    fn from_config(cfg: &ModelRoutingConfig) -> Self {
        Self {
            allowed_models: cfg.allowed_models.clone(),
            denied_models: cfg.denied_models.clone(),
            allowed_families: cfg.allowed_families.clone(),
            allowed_clis: cfg.allowed_clis.clone(),
            denied_clis: cfg.denied_clis.clone(),
            auto_cheap_cap_per_1m: cfg.auto_cheap_cap_per_1m,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriticPanelMember {
    /// `"primary"` (Band-0/1 cross-family lead) or `"cheap-fast-screen"` (ultra-cheap cross-family companion).
    pub panel_role: String,
    pub candidate: BandedCandidate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteRecommendation {
    pub role: RoutingRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<RoutingTask>,
    pub axis: RoutingAxis,
    pub target_band: ModelBand,
    pub family_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub achieved_cross_family: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<BandedCandidate>,
    #[serde(default)]
    pub alternatives: Vec<BandedCandidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub openrouter_alternatives: Vec<BandedCandidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub critic_panel: Vec<CriticPanelMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_command: Option<String>,
    #[serde(default)]
    pub policy: RoutePolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_signals: Option<PromptRoutingSignals>,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_unhealthy: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cooled_providers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_camp: Option<String>,
    pub cache_advice: String,
    pub cache_hit: bool,
    pub stale_fallback: bool,
    pub cache_age_secs: i64,
    pub sources_status: BTreeMap<String, String>,
}

pub fn model_bands_cache_path(home: &FireclickHome) -> PathBuf {
    home.cache_dir().join("model-bands.json")
}

pub fn provider_health_path(home: &FireclickHome) -> PathBuf {
    home.as_path().join("provider-health.json")
}

pub fn quota_state_path(home: &FireclickHome) -> PathBuf {
    home.as_path().join("quota.json")
}

fn default_quota_max_window_utilization() -> f64 {
    0.8
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaSnapshotWindow {
    #[serde(default)]
    used_fraction: Option<f64>,
    #[serde(default)]
    resets_at_epoch_sec: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaSnapshot {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    subscription_id: Option<String>,
    #[serde(default)]
    five_hour: Option<QuotaSnapshotWindow>,
    #[serde(default)]
    weekly: Option<QuotaSnapshotWindow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaFile {
    #[serde(default = "default_quota_max_window_utilization")]
    default_max_window_utilization: f64,
    #[serde(default)]
    max_window_utilization_by_key: BTreeMap<String, f64>,
    #[serde(default)]
    active_subscriptions: BTreeMap<String, String>,
    #[serde(default)]
    snapshots: Vec<QuotaSnapshot>,
}

fn merge_quota_cooldowns_into_health(
    state: &mut ProviderHealthState,
    home: &FireclickHome,
    now_unix: u64,
) {
    let path = quota_state_path(home);
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(quota) = serde_json::from_str::<QuotaFile>(&raw) else {
        return;
    };

    for snap in &quota.snapshots {
        let raw_prov = snap.provider.trim().to_ascii_lowercase();
        if raw_prov.is_empty() {
            continue;
        }
        let norm_prov = normalize_provider_cli(&raw_prov);
        if norm_prov.is_empty() {
            continue;
        }
        let sub_id = snap
            .subscription_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let active_sub = quota
            .active_subscriptions
            .get(&raw_prov)
            .or_else(|| quota.active_subscriptions.get(&norm_prov))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        if let (Some(active), Some(sub)) = (active_sub, sub_id)
            && !sub.eq_ignore_ascii_case(active)
        {
            continue;
        }

        let cap = sub_id
            .and_then(|sub| {
                quota
                    .max_window_utilization_by_key
                    .get(&format!("{raw_prov}:{sub}"))
                    .or_else(|| {
                        quota
                            .max_window_utilization_by_key
                            .get(&format!("{norm_prov}:{sub}"))
                    })
            })
            .or_else(|| quota.max_window_utilization_by_key.get(&raw_prov))
            .or_else(|| quota.max_window_utilization_by_key.get(&norm_prov))
            .copied()
            .unwrap_or(quota.default_max_window_utilization);

        let mut max_reset = 0u64;
        let mut tripped = Vec::new();
        for (label, win_opt) in [("fiveHour", &snap.five_hour), ("weekly", &snap.weekly)] {
            if let Some(win) = win_opt
                && let Some(used) = win.used_fraction
                && let Some(reset_f) = win.resets_at_epoch_sec
                && used.is_finite()
                && reset_f.is_finite()
                && reset_f > 0.0
                && used >= cap
            {
                let reset_unix = reset_f.floor() as u64;
                if reset_unix > now_unix {
                    max_reset = max_reset.max(reset_unix);
                    tripped.push(format!(
                        "{label}={:.0}%>=cap({:.0}%)",
                        used * 100.0,
                        cap * 100.0
                    ));
                }
            }
        }
        if max_reset > now_unix {
            let synth = ProviderCooldown {
                cli: norm_prov.clone(),
                reason: "quota".to_string(),
                recorded_at_unix: now_unix,
                expires_at_unix: max_reset,
                detail: Some(format!("quota.json {}", tripped.join(", "))),
            };
            match state.cooldowns.get(&norm_prov) {
                Some(existing) if existing.expires_at_unix >= synth.expires_at_unix => {}
                _ => {
                    state.cooldowns.insert(norm_prov, synth);
                }
            }
        }
    }
}

pub fn normalize_provider_cli(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claudecode" | "anthropic" => "claude".to_string(),
        "codex" | "openai" => "codex".to_string(),
        "grok" | "xai" | "x-ai" => "grok".to_string(),
        "pi" | "pi-roam" | "roam" => "pi".to_string(),
        "opencode" => "opencode".to_string(),
        "agy" | "antigravity" => "agy".to_string(),
        other => other.to_string(),
    }
}

pub fn normalize_active_harness(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "antigravity" | "agy" => Some("antigravity".to_string()),
        "claude" | "claude-code" | "claudecode" => Some("claude-code".to_string()),
        "codex" => Some("codex".to_string()),
        "grok" => Some("grok".to_string()),
        "pi" | "pi-roam" | "roam" => Some("pi".to_string()),
        "generic" => None,
        other => Some(other.to_string()),
    }
}

pub fn default_cooldown_ttl_secs(reason: &str) -> u64 {
    match reason.trim().to_ascii_lowercase().as_str() {
        "billing" | "subscription" | "auth" | "payment" | "plan_ended" | "unauthorized" => 21_600,
        "quota" | "rate_limit" | "ratelimit" | "usage_limit" | "429" | "402" => 3_600,
        _ => 900,
    }
}

static PROVIDER_HEALTH_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static MODEL_BANDS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn model_bands_lock_path(home: &FireclickHome) -> PathBuf {
    home.cache_dir().join("model-bands.lock")
}

fn with_model_bands_lock<T>(
    home: &FireclickHome,
    f: impl FnOnce() -> Result<T, CliError>,
) -> Result<T, CliError> {
    let lock_path = model_bands_lock_path(home);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    lock_file.lock()?;
    let result = f();
    let _ = lock_file.unlock();
    result
}

pub fn provider_health_lock_path(home: &FireclickHome) -> PathBuf {
    home.as_path().join("provider-health.lock")
}

fn with_provider_health_lock<T>(
    home: &FireclickHome,
    f: impl FnOnce() -> Result<T, CliError>,
) -> Result<T, CliError> {
    let lock_path = provider_health_lock_path(home);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    lock_file.lock()?;
    let result = f();
    let _ = lock_file.unlock();
    result
}

fn corrupt_provider_health_warning(err: &str) -> String {
    format!(
        "provider-health.json is corrupt or unreadable ({err}); cooldown state cannot be assumed healthy until repaired or cleared."
    )
}

fn preserve_corrupt_provider_health_file(
    home: &FireclickHome,
) -> Result<Option<PathBuf>, CliError> {
    let path = provider_health_path(home);
    if !path.is_file() {
        return Ok(None);
    }
    let ts = u64::try_from(jiff::Timestamp::now().as_second().max(0)).unwrap_or(0);
    let mut backup_path = path.with_extension(format!("json.corrupt.{ts}"));
    if backup_path.exists() {
        let seq = PROVIDER_HEALTH_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        backup_path = path.with_extension(format!("json.corrupt.{ts}.{seq}"));
    }
    fs::copy(&path, &backup_path)?;
    Ok(Some(backup_path))
}

fn load_provider_health_file_checked(
    home: &FireclickHome,
) -> (ProviderHealthState, Option<String>) {
    let path = provider_health_path(home);
    let raw = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (ProviderHealthState::default(), None);
        }
        Err(err) => {
            let msg = format!("failed to read {}: {err}", path.display());
            return (
                ProviderHealthState {
                    health_warning: Some(corrupt_provider_health_warning(&msg)),
                    ..ProviderHealthState::default()
                },
                Some(msg),
            );
        }
    };
    if raw.trim().is_empty() {
        let msg = format!("{} is empty", path.display());
        return (
            ProviderHealthState {
                health_warning: Some(corrupt_provider_health_warning(&msg)),
                ..ProviderHealthState::default()
            },
            Some(msg),
        );
    }
    match serde_json::from_str::<ProviderHealthState>(&raw) {
        Ok(mut state) => {
            state.health_warning = None;
            (state, None)
        }
        Err(err) => {
            let msg = format!("failed to parse {}: {err}", path.display());
            (
                ProviderHealthState {
                    health_warning: Some(corrupt_provider_health_warning(&msg)),
                    ..ProviderHealthState::default()
                },
                Some(msg),
            )
        }
    }
}

pub fn load_provider_health_checked(home: &FireclickHome) -> (ProviderHealthState, Option<String>) {
    let (mut state, err) = load_provider_health_file_checked(home);
    let now_unix = u64::try_from(jiff::Timestamp::now().as_second().max(0)).unwrap_or(0);
    merge_quota_cooldowns_into_health(&mut state, home, now_unix);
    (state, err)
}

pub fn load_provider_health(home: &FireclickHome) -> ProviderHealthState {
    load_provider_health_checked(home).0
}

fn write_provider_health_atomic(
    home: &FireclickHome,
    state: &ProviderHealthState,
) -> Result<PathBuf, CliError> {
    let path = provider_health_path(home);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = PROVIDER_HEALTH_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_extension(format!("json.tmp.{}.{nanos}.{seq}", std::process::id()));
    let mut clean_state = state.clone();
    clean_state.health_warning = None;
    let serialized = serde_json::to_string_pretty(&clean_state)?;
    let write_res = (|| -> Result<(), CliError> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(serialized.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, &path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(path)
}

pub fn record_provider_failure(
    home: &FireclickHome,
    cli: &str,
    reason: &str,
    retry_after_secs: Option<u64>,
    detail: Option<&str>,
) -> Result<Value, CliError> {
    let norm_cli = canonicalize_cooldown_key(cli);
    if norm_cli.is_empty() {
        return Err(CliError::Usage(
            "provider CLI name must not be empty".to_string(),
        ));
    }
    let norm_reason = {
        let r = reason.trim().to_ascii_lowercase();
        if r.is_empty() { "error".to_string() } else { r }
    };
    let now_unix = u64::try_from(jiff::Timestamp::now().as_second().max(0)).unwrap_or(0);
    let ttl_secs = retry_after_secs
        .filter(|s| *s > 0)
        .unwrap_or_else(|| default_cooldown_ttl_secs(&norm_reason));
    let expires_at_unix = now_unix.saturating_add(ttl_secs);

    with_provider_health_lock(home, || {
        let (mut state, previous_parse_error) = load_provider_health_file_checked(home);
        let corrupt_backup_path = if previous_parse_error.is_some() {
            preserve_corrupt_provider_health_file(home)?
        } else {
            None
        };
        state.version = PROVIDER_HEALTH_SCHEMA_VERSION;
        state.health_warning = None;
        state
            .cooldowns
            .retain(|_, cd| cd.expires_at_unix > now_unix);
        let cooldown = ProviderCooldown {
            cli: norm_cli.clone(),
            reason: norm_reason,
            recorded_at_unix: now_unix,
            expires_at_unix,
            detail: detail
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        };
        state.cooldowns.insert(norm_cli, cooldown.clone());
        let path = write_provider_health_atomic(home, &state)?;
        Ok(json!({
            "ok": true,
            "action": "recorded",
            "path": path.display().to_string(),
            "ttl_secs": ttl_secs,
            "cooldown": cooldown,
            "previous_parse_error": previous_parse_error,
            "corrupt_backup_path": corrupt_backup_path.as_ref().map(|p| p.display().to_string()),
        }))
    })
}

pub fn clear_provider_failure(home: &FireclickHome, cli: &str) -> Result<Value, CliError> {
    let raw_trimmed = cli.trim().to_ascii_lowercase();
    if raw_trimmed.is_empty() {
        return Err(CliError::Usage(
            "provider CLI name must not be empty".to_string(),
        ));
    }
    with_provider_health_lock(home, || {
        let (mut state, previous_parse_error) = load_provider_health_file_checked(home);
        let corrupt_backup_path = if previous_parse_error.is_some() {
            preserve_corrupt_provider_health_file(home)?
        } else {
            None
        };
        state.health_warning = None;
        let removed = if raw_trimmed == "all" {
            let count = state.cooldowns.len();
            state.cooldowns.clear();
            count > 0
        } else {
            let norm_cli = canonicalize_cooldown_key(&raw_trimmed);
            let before = state.cooldowns.len();
            state
                .cooldowns
                .retain(|k, _| canonicalize_cooldown_key(k) != norm_cli && k != &raw_trimmed);
            state.cooldowns.len() < before
        };
        let path = write_provider_health_atomic(home, &state)?;
        Ok(json!({
            "ok": true,
            "action": "cleared",
            "cli": if raw_trimmed == "all" { "all".to_string() } else { canonicalize_cooldown_key(&raw_trimmed) },
            "removed": removed,
            "path": path.display().to_string(),
            "previous_parse_error": previous_parse_error,
            "corrupt_backup_path": corrupt_backup_path.as_ref().map(|p| p.display().to_string()),
        }))
    })
}

pub fn provider_health_status_json(home: &FireclickHome, now_unix: u64) -> Value {
    let (state, parse_error) = load_provider_health_checked(home);
    let mut active = Vec::new();
    let mut expired = Vec::new();
    for cd in state.cooldowns.values() {
        if cd.expires_at_unix > now_unix {
            active.push(json!({
                "cli": cd.cli,
                "reason": cd.reason,
                "recorded_at_unix": cd.recorded_at_unix,
                "expires_at_unix": cd.expires_at_unix,
                "remaining_secs": cd.expires_at_unix.saturating_sub(now_unix),
                "detail": cd.detail,
            }));
        } else {
            expired.push(json!({
                "cli": cd.cli,
                "reason": cd.reason,
                "recorded_at_unix": cd.recorded_at_unix,
                "expires_at_unix": cd.expires_at_unix,
                "detail": cd.detail,
            }));
        }
    }
    let corrupt = parse_error.is_some();
    let warning = state
        .health_warning
        .clone()
        .or_else(|| parse_error.as_deref().map(corrupt_provider_health_warning));
    json!({
        "version": state.version,
        "path": provider_health_path(home).display().to_string(),
        "now_unix": now_unix,
        "healthy": active.is_empty() && !corrupt,
        "corrupt": corrupt,
        "parse_error": parse_error,
        "warning": warning,
        "active_cooldowns": active,
        "expired_cooldowns": expired,
    })
}

fn is_shell_env_assignment(tok: &str) -> bool {
    let Some((lhs, _)) = tok.split_once('=') else {
        return false;
    };
    let mut chars = lhs.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_leading_shell_redirection(tok: &str) -> Option<bool> {
    // Returns Some(needs_separate_target_token) when `tok` is a leading shell redirection like
    // `<file`, `<`, `2>/dev/null`, `2>`, `&>file`, `2>&1`.
    let rest = tok.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.starts_with('&') && rest.len() >= 2 && rest.as_bytes()[1] == b'>' {
        let after = rest[2..].trim_start_matches('>');
        return Some(after.is_empty());
    }
    if rest.starts_with('<') || rest.starts_with('>') {
        let after = rest
            .trim_start_matches(['<', '>'])
            .trim_start_matches(['&', '|', '-']);
        return Some(after.is_empty());
    }
    None
}

struct ShellToken {
    text: String,
    quoted: bool,
}

fn next_char_skipping_line_continuations(chars: &[char], mut idx: usize) -> Option<char> {
    while idx + 1 < chars.len() && chars[idx] == '\\' && chars[idx + 1] == '\n' {
        idx += 2;
    }
    chars.get(idx).copied()
}

fn line_has_unescaped_command_substitution(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if matches!(next, '$' | '`' | '\\' | '\n') {
                i += 2;
                continue;
            }
        }
        if ch == '`' || (ch == '$' && chars.get(i + 1) == Some(&'(')) {
            return true;
        }
        i += 1;
    }
    false
}

fn extract_heredoc_delimiter(tokens: &[ShellToken]) -> Option<(String, bool, bool)> {
    for (idx, tok) in tokens.iter().enumerate() {
        let Some(after_ll) = tok.text.strip_prefix("<<") else {
            continue;
        };
        if after_ll.starts_with('<') {
            // Here-string `<<<`, not a multi-line heredoc.
            continue;
        }
        let (strip_tabs, rest) = match after_ll.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, after_ll),
        };
        let (raw_delim, is_quoted) = if rest.is_empty() {
            tokens
                .get(idx + 1)
                .map_or(("", false), |t| (t.text.as_str(), t.quoted))
        } else {
            (rest, tok.quoted)
        };
        let delim = raw_delim.trim_matches(['\'', '"', '\\']);
        if !delim.is_empty() {
            return Some((delim.to_string(), strip_tabs, is_quoted));
        }
    }
    None
}

/// Parses a shell command line into top-level command segments while tracking unquoted control
/// operators and respecting single/double quotes, backslash escapes, `#` comments, and heredocs.
/// Returns `None` if any unquoted pipeline (`|`, `|&`), process substitution (`<(...)`, `>(...)`,
/// `=(...)`), unescaped command/arithmetic substitution (`$(...)`, `$((...))`, `` `...` `` outside
/// single quotes or inside an unquoted heredoc), compound/background operator (`;`, `&&`, `||`,
/// single `&`, `&&&`), or unclosed quote is present so pipelines, subshells, and compound shell
/// lines can never misattribute an unrelated failure to a provider CLI.
fn parse_shell_command_segments(cmd: &str) -> Option<Vec<Vec<String>>> {
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut cur_seg: Vec<ShellToken> = Vec::new();
    let mut cur_tok = String::new();
    let mut in_tok = false;
    let mut cur_tok_quoted = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut pending_heredoc: Option<(String, bool, bool)> = None;
    let mut skipping_heredoc: Option<(String, bool, bool)> = None;
    let mut heredoc_line = String::new();

    let flush_tok = |cur_seg: &mut Vec<ShellToken>,
                     cur_tok: &mut String,
                     in_tok: &mut bool,
                     cur_tok_quoted: &mut bool| {
        if *in_tok {
            cur_seg.push(ShellToken {
                text: std::mem::take(cur_tok),
                quoted: *cur_tok_quoted,
            });
            *in_tok = false;
            *cur_tok_quoted = false;
        }
    };
    let flush_seg = |segments: &mut Vec<Vec<String>>, cur_seg: &mut Vec<ShellToken>| {
        if !cur_seg.is_empty() {
            segments.push(
                std::mem::take(cur_seg)
                    .into_iter()
                    .map(|t| t.text)
                    .collect(),
            );
        }
    };

    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if let Some((ref delim, strip_tabs, is_quoted)) = skipping_heredoc {
            if ch == '\n' {
                let candidate = if strip_tabs {
                    heredoc_line.trim_start_matches('\t')
                } else {
                    heredoc_line.as_str()
                };
                if candidate.trim_end_matches('\r') == delim {
                    skipping_heredoc = None;
                } else if !is_quoted && line_has_unescaped_command_substitution(&heredoc_line) {
                    return None;
                }
                heredoc_line.clear();
            } else {
                heredoc_line.push(ch);
            }
            i += 1;
            continue;
        }

        if escaped {
            cur_tok.push(ch);
            in_tok = true;
            cur_tok_quoted = true;
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur_tok.push(ch);
            }
            i += 1;
            continue;
        }
        if in_double {
            if ch == '\\' && i + 1 < chars.len() {
                let next = chars[i + 1];
                if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                    if next != '\n' {
                        cur_tok.push(next);
                    }
                    i += 2;
                    continue;
                }
            }
            if ch == '`'
                || (ch == '$' && next_char_skipping_line_continuations(&chars, i + 1) == Some('('))
            {
                // Reject unescaped command/arithmetic substitution (`$(...)`, `$((...))`, `` `...` ``)
                // inside double quotes because bash/zsh execute the subshell before invoking the
                // outer CLI and its stderr/stdout can poison provider cooldown attribution.
                return None;
            }
            if ch == '"' {
                in_double = false;
            } else {
                cur_tok.push(ch);
            }
            i += 1;
            continue;
        }

        match ch {
            '\\' => {
                if chars.get(i + 1) == Some(&'\n') {
                    // Unquoted backslash-newline is a shell line continuation, not a separator.
                    i += 2;
                } else {
                    escaped = true;
                    i += 1;
                }
            }
            '\'' => {
                in_single = true;
                in_tok = true;
                cur_tok_quoted = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                in_tok = true;
                cur_tok_quoted = true;
                i += 1;
            }
            '`' | ';' => {
                // Reject unescaped backtick command substitution and any unquoted semicolon
                // (compound multi-command line).
                return None;
            }
            '$' if next_char_skipping_line_continuations(&chars, i + 1) == Some('(') => {
                // Reject unescaped POSIX command substitution `$(...)` and arithmetic `$((...))`.
                return None;
            }
            '#' if !in_tok => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '\n' => {
                flush_tok(&mut cur_seg, &mut cur_tok, &mut in_tok, &mut cur_tok_quoted);
                if pending_heredoc.is_none() {
                    pending_heredoc = extract_heredoc_delimiter(&cur_seg);
                }
                flush_seg(&mut segments, &mut cur_seg);
                if let Some(hd) = pending_heredoc.take() {
                    skipping_heredoc = Some(hd);
                    heredoc_line.clear();
                }
                i += 1;
            }
            '|' => {
                if cur_tok.ends_with('>') && !cur_tok.ends_with(">>") {
                    // POSIX clobber redirection (`>|`), not a pipeline.
                    cur_tok.push(ch);
                    in_tok = true;
                    i += 1;
                } else {
                    // Reject ALL pipelines (`|`, `|&`) and logical OR (`||`) chains so upstream
                    // or downstream pipeline stage failures can never poison a provider cooldown.
                    return None;
                }
            }
            '&' => {
                let is_redir_rhs = cur_tok.ends_with('>') || cur_tok.ends_with('<');
                let is_redir_lhs = !in_tok && chars.get(i + 1) == Some(&'>');
                if is_redir_rhs || is_redir_lhs {
                    cur_tok.push(ch);
                    in_tok = true;
                    i += 1;
                } else {
                    // Reject `&&` compound chains, single `&` background operators, and malformed `&&&`.
                    return None;
                }
            }
            '(' if cur_tok.ends_with('<') || cur_tok.ends_with('>') || cur_tok == "=" => {
                // Reject process substitution (`<(...)` / `>(...)` / zsh `=(...)`), which executes
                // another command concurrently like a pipeline.
                return None;
            }
            ' ' | '\t' | '\r' => {
                flush_tok(&mut cur_seg, &mut cur_tok, &mut in_tok, &mut cur_tok_quoted);
                i += 1;
            }
            '(' | '{' if !in_tok && cur_seg.is_empty() => {
                i += 1;
            }
            ')' | '}' if !in_tok => {
                flush_tok(&mut cur_seg, &mut cur_tok, &mut in_tok, &mut cur_tok_quoted);
                i += 1;
            }
            _ => {
                cur_tok.push(ch);
                in_tok = true;
                i += 1;
            }
        }
    }
    if let Some((ref delim, strip_tabs, is_quoted)) = skipping_heredoc {
        let candidate = if strip_tabs {
            heredoc_line.trim_start_matches('\t')
        } else {
            heredoc_line.as_str()
        };
        if candidate.trim_end_matches('\r') != delim
            && !is_quoted
            && line_has_unescaped_command_substitution(&heredoc_line)
        {
            return None;
        }
    }
    if in_single || in_double {
        return None;
    }
    flush_tok(&mut cur_seg, &mut cur_tok, &mut in_tok, &mut cur_tok_quoted);
    flush_seg(&mut segments, &mut cur_seg);
    Some(segments)
}

fn is_provider_probe_args(args: &[String]) -> bool {
    let mut non_redir_args: Vec<&str> = Vec::new();
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            break;
        }
        if let Some(needs_target) = is_leading_shell_redirection(tok) {
            idx += if needs_target { 2 } else { 1 };
            continue;
        }
        non_redir_args.push(tok);
        idx += 1;
    }
    if non_redir_args.is_empty() {
        return false;
    }
    if non_redir_args
        .iter()
        .any(|&a| matches!(a, "--version" | "-V" | "--help" | "-h"))
    {
        return true;
    }
    if non_redir_args.len() == 1 && non_redir_args[0] == "-v" {
        return true;
    }
    matches!(non_redir_args[0], "help" | "version")
}

fn provider_cli_from_single_segment(seg: &[String]) -> Option<String> {
    let mut idx = 0usize;
    while idx < seg.len() {
        let tok = seg[idx].trim_start_matches('(').trim_end_matches(')');
        if tok.is_empty() || tok == "!" || is_shell_env_assignment(tok) {
            idx += 1;
            continue;
        }
        if let Some(needs_target) = is_leading_shell_redirection(tok) {
            idx += if needs_target { 2 } else { 1 };
            continue;
        }
        let lower_tok = tok.to_ascii_lowercase();
        let raw_base = lower_tok.rsplit('/').next().unwrap_or(&lower_tok);
        let base = raw_base.strip_suffix(".exe").unwrap_or(raw_base);

        if base == "env" {
            idx += 1;
            while idx < seg.len() {
                let arg = seg[idx].as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if matches!(arg, "-u" | "-C" | "-S" | "--unset" | "--chdir") {
                    idx += 2;
                    continue;
                }
                if arg.starts_with('-') || is_shell_env_assignment(arg) {
                    idx += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        if base == "timeout" {
            idx += 1;
            while idx < seg.len() {
                let arg = seg[idx].as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if matches!(arg, "-k" | "-s" | "--kill-after" | "--signal") {
                    idx += 2;
                    continue;
                }
                if arg.starts_with('-') {
                    idx += 1;
                    continue;
                }
                // Consume the positional duration argument (e.g., `60`, `120s`, `5m`).
                idx += 1;
                break;
            }
            continue;
        }
        if matches!(base, "nohup" | "exec" | "command" | "time") {
            idx += 1;
            if matches!(base, "command" | "time")
                && seg.get(idx).is_some_and(|a| a.starts_with('-'))
            {
                idx += 1;
            }
            continue;
        }

        let cli = match base {
            "claude" | "claude-code" => "claude",
            "codex" => "codex",
            "grok" => "grok",
            "pi" => "pi",
            "opencode" => "opencode",
            "agy" | "antigravity" => "agy",
            _ => return None,
        };
        if is_provider_probe_args(&seg[idx + 1..]) {
            return None;
        }
        return Some(cli.to_string());
    }
    None
}

fn infer_provider_cli_and_segment(cmd: &str) -> Option<(String, Vec<String>)> {
    let mut segments = parse_shell_command_segments(cmd)?;
    // Require a single direct command segment (no pipelines, no compound chains, no multi-line
    // command scripts) so exit codes and stderr/stdout are unambiguously attributable to the
    // invoked provider CLI itself.
    if segments.len() != 1 {
        return None;
    }
    let seg = segments.pop()?;
    let cli = provider_cli_from_single_segment(&seg)?;
    Some((cli, seg))
}

fn unit_word_end(s: &str, prefix_len: usize) -> bool {
    s.get(prefix_len..)
        .and_then(|rest| rest.chars().next())
        .is_none_or(|c| !c.is_ascii_alphabetic())
}

fn parse_relative_duration_multiplier(unit_rest: &str) -> Option<u64> {
    if unit_rest.starts_with("month") {
        // Months must never be confused with short `"m"` (minutes).
        return None;
    }
    if unit_rest.starts_with("day") || (unit_rest.starts_with('d') && unit_word_end(unit_rest, 1)) {
        return Some(86_400);
    }
    if unit_rest.starts_with("hour")
        || unit_rest.starts_with("hr")
        || (unit_rest.starts_with('h') && unit_word_end(unit_rest, 1))
    {
        return Some(3_600);
    }
    if unit_rest.starts_with("min") || (unit_rest.starts_with('m') && unit_word_end(unit_rest, 1)) {
        return Some(60);
    }
    if unit_rest.starts_with("sec") || (unit_rest.starts_with('s') && unit_word_end(unit_rest, 1)) {
        return Some(1);
    }
    None
}

fn parse_month_name(token: &str) -> Option<i8> {
    match token {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_absolute_reset_epoch(rest: &str, now_unix: u64) -> Option<u64> {
    let trimmed = rest.trim_start().trim_start_matches(['(', '[', '"', '\'']);
    let now_ts = jiff::Timestamp::from_second(i64::try_from(now_unix).ok()?).ok()?;
    let now_date = now_ts.to_zoned(jiff::tz::TimeZone::UTC).date();

    // 1. ISO-8601 / RFC-3339 timestamp or `YYYY-MM-DD` date token.
    let first_tok: String = trimmed
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, ',' | ';' | ')' | ']' | '"' | '\''))
        .collect();
    let clean_iso = first_tok.trim_end_matches('.');
    if clean_iso.len() >= 10
        && clean_iso.as_bytes().get(4) == Some(&b'-')
        && clean_iso.as_bytes().get(7) == Some(&b'-')
    {
        if let Ok(ts) = clean_iso.parse::<jiff::Timestamp>() {
            return u64::try_from(ts.as_second()).ok();
        }
        if let Ok(date) = clean_iso[..10].parse::<jiff::civil::Date>()
            && let Ok(ts) = date
                .at(0, 0, 0, 0)
                .to_zoned(jiff::tz::TimeZone::UTC)
                .map(|z| z.timestamp())
        {
            return u64::try_from(ts.as_second()).ok();
        }
    }

    // 2. Month-name date: `jan 5`, `january 5`, `jan 5, 2027`, `jan 5th`.
    let mut parts = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '"' | '\''))
        .filter(|s| !s.is_empty());
    let month_tok = parts.next()?.trim_end_matches('.');
    let month = parse_month_name(month_tok)?;
    let day_raw = parts
        .next()?
        .trim_end_matches('.')
        .trim_end_matches("st")
        .trim_end_matches("nd")
        .trim_end_matches("rd")
        .trim_end_matches("th");
    let day = day_raw.parse::<i8>().ok()?;
    let explicit_year = parts.next().and_then(|tok| {
        let digits = tok.trim_end_matches('.');
        (digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()))
            .then(|| digits.parse::<i16>().ok())
            .flatten()
    });
    let year = explicit_year.unwrap_or(now_date.year());
    let mut date = jiff::civil::date(year, month, day);
    if explicit_year.is_none() && date < now_date {
        date = jiff::civil::date(year.saturating_add(1), month, day);
    }
    let ts = date
        .at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .ok()?
        .timestamp();
    u64::try_from(ts.as_second()).ok()
}

fn extract_retry_after_secs_at(lower: &str, now_unix: u64) -> Option<u64> {
    const MAX_RELATIVE_TTL_SECS: u64 = 604_800;
    const MIN_ABSOLUTE_TTL_SECS: u64 = 60;
    const MAX_ABSOLUTE_TTL_SECS: u64 = 30 * 86_400;

    // Pattern 1: `retry-after: 120` or `retry after 120s` / `retry after 120 seconds`
    for marker in ["retry-after:", "retry-after ", "retry after "] {
        if let Some(idx) = lower.find(marker) {
            let rest = lower[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(val) = digits.parse::<u64>()
                && val > 0
            {
                let unit_rest = rest[digits.len()..].trim_start();
                if unit_rest.starts_with("month") {
                    continue;
                }
                let mult = parse_relative_duration_multiplier(unit_rest).unwrap_or(1);
                return Some(val.saturating_mul(mult).min(MAX_RELATIVE_TTL_SECS));
            }
        }
    }
    // Pattern 2: `try again in 45 minutes` / `try again in 2 hours` / `resets in 30m`
    for marker in ["try again in ", "retry in ", "resets in ", "reset in "] {
        if let Some(idx) = lower.find(marker) {
            let rest = lower[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(val) = digits.parse::<u64>()
                && val > 0
            {
                let unit_rest = rest[digits.len()..].trim_start();
                let Some(mult) = parse_relative_duration_multiplier(unit_rest) else {
                    continue;
                };
                return Some(val.saturating_mul(mult).min(MAX_RELATIVE_TTL_SECS));
            }
        }
    }
    // Pattern 3: absolute reset dates/timestamps (`until Jan 5`, `until 2026-01-05`, RFC-3339).
    for marker in [
        "until ",
        "resets at ",
        "reset at ",
        "resets on ",
        "reset on ",
        "try again on ",
        "try again after ",
    ] {
        let mut search_from = 0usize;
        while let Some(rel_idx) = lower[search_from..].find(marker) {
            let abs_start = search_from + rel_idx + marker.len();
            if let Some(target_unix) = parse_absolute_reset_epoch(&lower[abs_start..], now_unix)
                && target_unix > now_unix
            {
                let delta = target_unix.saturating_sub(now_unix);
                return Some(delta.clamp(MIN_ABSOLUTE_TTL_SECS, MAX_ABSOLUTE_TTL_SECS));
            }
            search_from = abs_start;
        }
    }
    None
}

fn extract_retry_after_secs(lower: &str) -> Option<u64> {
    let now_unix = u64::try_from(jiff::Timestamp::now().as_second().max(0)).unwrap_or(0);
    extract_retry_after_secs_at(lower, now_unix)
}

fn has_shell_launcher_prefix(line_lower: &str) -> bool {
    let trimmed = line_lower.trim_start();
    let Some((prefix, _rest)) = trimmed.split_once(':') else {
        return false;
    };
    let prefix = prefix.trim();
    if prefix.is_empty() || prefix.contains(char::is_whitespace) {
        return false;
    }
    let base = prefix
        .rsplit('/')
        .next()
        .unwrap_or(prefix)
        .trim_start_matches('-');
    matches!(
        base,
        "cd" | "sh" | "zsh" | "bash" | "dash" | "fish" | "ksh" | "ash" | "env" | "timeout" | "exec"
    )
}

fn is_shell_launcher_error_line(line_lower: &str) -> bool {
    has_shell_launcher_prefix(line_lower)
        && (line_lower.contains("no such file or directory")
            || line_lower.contains("not a directory")
            || line_lower.contains("command not found")
            || line_lower.contains(": not found")
            || line_lower.contains("permission denied")
            || line_lower.contains("can't cd to")
            || line_lower.contains("cannot cd to")
            || line_lower.contains("cannot change directory")
            || line_lower.contains("is a directory")
            || line_lower.contains("exec format error"))
}

fn is_cli_usage_error_line(line_lower: &str) -> bool {
    let trimmed = line_lower.trim_start();
    if trimmed.starts_with("usage:") {
        return true;
    }
    [
        "unknown flag",
        "unknown option",
        "unknown argument",
        "unrecognized option",
        "unrecognized flag",
        "unrecognized argument",
        "unrecognized subcommand",
        "invalid option",
        "invalid flag",
        "unexpected argument",
        "unknown command",
        "unknown subcommand",
        "for more information, try '--help'",
        "for more information try --help",
        "usage: codex",
        "usage: claude",
        "usage: grok",
        "usage: pi",
        "usage: opencode",
        "usage: agy",
    ]
    .iter()
    .any(|marker| line_lower.contains(marker))
}

fn collapse_ascii_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !out.is_empty() && !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

struct CommandEchoGuard {
    cmd_lower: String,
    cmd_collapsed: String,
    parsed_cmd_lower: String,
    parsed_cmd_collapsed: String,
}

impl CommandEchoGuard {
    fn new(cmd: &str, segment: &[String]) -> Self {
        let cmd_lower = cmd.to_ascii_lowercase();
        let cmd_collapsed = collapse_ascii_whitespace(&cmd_lower);
        let parsed_cmd_lower = segment.join(" ").to_ascii_lowercase();
        let parsed_cmd_collapsed = collapse_ascii_whitespace(&parsed_cmd_lower);
        Self {
            cmd_lower,
            cmd_collapsed,
            parsed_cmd_lower,
            parsed_cmd_collapsed,
        }
    }

    fn contains_phrase(&self, phrase: &str) -> bool {
        self.cmd_lower.contains(phrase)
            || self.cmd_collapsed.contains(phrase)
            || self.parsed_cmd_lower.contains(phrase)
            || self.parsed_cmd_collapsed.contains(phrase)
    }
}

fn match_unescaped_provider_phrase(
    filtered_output: &str,
    echo_guard: &CommandEchoGuard,
    phrases: &[&str],
) -> bool {
    phrases
        .iter()
        .any(|&phrase| filtered_output.contains(phrase) && !echo_guard.contains_phrase(phrase))
}

fn extract_cli_provider_flag(segment: &[String]) -> Option<String> {
    let mut i = 1usize;
    while i < segment.len() {
        let arg = segment[i].as_str();
        if arg == "--" {
            break;
        }
        if arg == "--provider" {
            return segment.get(i + 1).cloned();
        }
        if let Some(rest) = arg.strip_prefix("--provider=")
            && !rest.is_empty()
        {
            return Some(rest.to_string());
        }
        i += 1;
    }
    None
}

fn extract_cli_model_flag(segment: &[String]) -> Option<String> {
    let mut i = 1usize;
    while i < segment.len() {
        let arg = segment[i].as_str();
        if arg == "--" {
            break;
        }
        if matches!(arg, "--model" | "-m") {
            return segment.get(i + 1).cloned();
        }
        if let Some(rest) = arg
            .strip_prefix("--model=")
            .or_else(|| arg.strip_prefix("-m="))
            && !rest.is_empty()
        {
            return Some(rest.to_string());
        }
        i += 1;
    }
    None
}

/// Detects provider subscription, billing, auth, quota, or rate-limit failures from CLI output.
/// Only triggers when `cmd` itself actually invokes a known provider CLI executable so ordinary
/// commands (`cat`, `git diff`, `rg`, `echo`) printing error text can never trip a cooldown.
/// For multi-provider CLIs (`pi`, `opencode`) invoking `--provider <p>` or `--model <provider>/<id>`,
/// scopes cooldowns to `"openrouter"` (or `"<cli>:openrouter"` for auth errors) / `"<cli>:<provider>"`
/// so a failing single provider never cools unrelated providers on the same CLI.
/// Returns `Some((cooldown_key, reason, optional_retry_after_secs))` when a cooldown should trigger.
pub fn detect_provider_failure_from_output(
    cmd: &str,
    output: &str,
) -> Option<(String, String, Option<u64>)> {
    if output.trim().is_empty() {
        return None;
    }
    let (cli, segment) = infer_provider_cli_and_segment(cmd)?;
    let explicit_multi_provider = if matches!(cli.as_str(), "pi" | "opencode") {
        extract_cli_provider_flag(&segment)
            .map(|p| canonicalize_cooldown_provider(&p))
            .filter(|p| !p.is_empty())
            .or_else(|| {
                extract_cli_model_flag(&segment).and_then(|model_arg| {
                    let trimmed = model_arg.trim().to_ascii_lowercase();
                    trimmed
                        .split_once('/')
                        .map(|(p, _)| canonicalize_cooldown_provider(p))
                        .filter(|p| !p.is_empty())
                })
            })
    } else {
        None
    };
    let cooldown_key_for_reason = |reason: &str| -> String {
        match explicit_multi_provider.as_deref() {
            Some("openrouter") => {
                // Scope auth errors to the specific CLI (`pi:openrouter` / `opencode:openrouter`)
                // so a bad key in one CLI never cools another CLI's valid key; billing/quota/429
                // apply to the shared OpenRouter account.
                if reason == "auth" {
                    format!("{cli}:openrouter")
                } else {
                    "openrouter".to_string()
                }
            }
            Some(prov) => format!("{cli}:{prov}"),
            None => cli.clone(),
        }
    };
    // Defense-in-depth: ignore pure shell launcher path/exec diagnostic lines and CLI usage/flag
    // parse errors so unrelated diagnostics or echoed CLI arguments mentioning a failure keyword
    // cannot trip a provider cooldown.
    let lower: String = output
        .lines()
        .map(str::to_ascii_lowercase)
        .filter(|line| !is_shell_launcher_error_line(line) && !is_cli_usage_error_line(line))
        .collect::<Vec<_>>()
        .join("\n");
    if lower.trim().is_empty() {
        return None;
    }
    let echo_guard = CommandEchoGuard::new(cmd, &segment);
    let retry_after = extract_retry_after_secs(&lower);

    let is_subscription =
        match_unescaped_provider_phrase(
            &lower,
            &echo_guard,
            &[
                "can't use your claude subscription",
                "cannot use your claude subscription",
                "plan has ended",
                "subscription has ended",
                "subscription expired",
            ],
        ) || (match_unescaped_provider_phrase(&lower, &echo_guard, &["claude subscription"])
            && (lower.contains("ended")
                || lower.contains("expired")
                || lower.contains("inactive")
                || lower.contains("unable")));
    if is_subscription {
        return Some((
            cooldown_key_for_reason("subscription"),
            "subscription".to_string(),
            retry_after,
        ));
    }

    let is_billing = match_unescaped_provider_phrase(
        &lower,
        &echo_guard,
        &[
            "payment is past due",
            "billing issue",
            "billing_not_configured",
            "billing_error",
            "insufficient credits",
            "credit balance is too low",
            "payment required",
            "http 402",
            "status 402",
            "status code 402",
            "error 402",
            "error (402)",
            "402 payment",
        ],
    );
    if is_billing {
        return Some((
            cooldown_key_for_reason("billing"),
            "billing".to_string(),
            retry_after,
        ));
    }

    let is_auth = match_unescaped_provider_phrase(
        &lower,
        &echo_guard,
        &[
            "invalid api key",
            "invalid_api_key",
            "authentication_error",
            "not logged in",
            "please run /login",
            "re-authenticate",
        ],
    );
    if is_auth {
        return Some((
            cooldown_key_for_reason("auth"),
            "auth".to_string(),
            retry_after,
        ));
    }

    let is_quota = match_unescaped_provider_phrase(
        &lower,
        &echo_guard,
        &[
            "hit your usage limit",
            "usage limit reached",
            "quota exceeded",
            "insufficient_quota",
            "out of extra usage",
            "you've reached your",
        ],
    ) || (match_unescaped_provider_phrase(&lower, &echo_guard, &["try again at"])
        && (cli == "codex"
            || lower.contains("limit")
            || lower.contains("usage")
            || lower.contains("quota")
            || lower.contains("reset")));
    if is_quota {
        return Some((
            cooldown_key_for_reason("quota"),
            "quota".to_string(),
            retry_after,
        ));
    }

    let is_rate_limit = match_unescaped_provider_phrase(
        &lower,
        &echo_guard,
        &[
            "rate_limit_error",
            "rate limit exceeded",
            "too many requests",
            "http 429",
            "status 429",
            "status code 429",
            "error 429",
            "429 too many",
        ],
    );
    if is_rate_limit {
        return Some((
            cooldown_key_for_reason("rate_limit"),
            "rate_limit".to_string(),
            retry_after,
        ));
    }

    None
}

fn collapse_mistral_zero_minor(norm: &str) -> String {
    if !norm.starts_with("mistral-") {
        return norm.to_string();
    }
    let segs: Vec<&str> = norm.split('-').collect();
    let mut out: Vec<&str> = Vec::with_capacity(segs.len());
    let mut i = 0;
    while i < segs.len() {
        out.push(segs[i]);
        let cur_is_single_digit = segs[i].len() == 1 && segs[i].as_bytes()[0].is_ascii_digit();
        // Only strip `.0` when zero is the final numeric version component (e.g. `5-0-flash` or
        // `large-4-0`), never when another numeric patch segment follows (`5-0-1` != `5-1`).
        let followed_by_numeric_patch = segs
            .get(i + 2)
            .is_some_and(|next| !next.is_empty() && next.bytes().all(|b| b.is_ascii_digit()));
        if cur_is_single_digit
            && i + 1 < segs.len()
            && segs[i + 1] == "0"
            && !followed_by_numeric_patch
        {
            i += 2;
        } else {
            i += 1;
        }
    }
    out.join("-")
}

/// Returns `true` for OpenRouter meta-routers, rolling `~` aliases, or special routing-suffix
/// variants (`:batch`, `:free`, `:tee`, `:nitro`, `:floor`, `:exacto`, `:extended`, `:online`, `:beta`)
/// that should be excluded from interactive agent model discovery and catalog suggestions.
pub fn is_excluded_openrouter_variant(raw_id: &str) -> bool {
    const EXCLUDED_SUFFIXES: &[&str] = &[
        ":batch",
        ":free",
        ":tee",
        ":nitro",
        ":floor",
        ":exacto",
        ":extended",
        ":online",
        ":beta",
    ];
    let lower = raw_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    // Distinguish a Pi/OpenCode provider-prefixed OpenRouter slug (`openrouter/<vendor>/<model>`,
    // which has >= 2 slashes) from an OpenRouter-owned meta-router ID (`openrouter/<router>`,
    // which has exactly 1 slash such as `openrouter/auto`, `openrouter/auto-beta`,
    // `openrouter/fusion`, `openrouter/pareto-code`).
    let inner = if let Some(rest) = lower.strip_prefix("openrouter/") {
        if rest.contains('/') {
            rest
        } else {
            return true;
        }
    } else {
        lower.as_str()
    };
    if inner.is_empty() || inner.starts_with('~') || inner.starts_with("openrouter/") {
        return true;
    }
    if matches!(
        inner,
        "auto" | "auto-code" | "auto-beta" | "fusion" | "pareto-code" | "bodybuilder" | "free"
    ) {
        return true;
    }
    EXCLUDED_SUFFIXES.iter().any(|s| inner.ends_with(s))
}

const BEDROCK_REGIONS: &[&str] = &[
    "us.", "us-gov.", "eu.", "ap.", "apac.", "jp.", "global.", "ca.", "sa.", "me.", "af.",
];
const BEDROCK_VENDORS: &[&str] = &[
    "anthropic.",
    "amazon.",
    "meta.",
    "mistral.",
    "deepseek.",
    "cohere.",
    "qwen.",
    "openai.",
    "google.",
    "moonshot.",
    "moonshotai.",
    "z-ai.",
    "minimax.",
    "ai21.",
    "writer.",
    "nvidia.",
];

fn extract_bedrock_vendor_prefix(raw_tail: &str) -> Option<&'static str> {
    let mut after_region = raw_tail;
    for reg in BEDROCK_REGIONS {
        if let Some(rest) = after_region.strip_prefix(reg) {
            after_region = rest;
            break;
        }
    }
    for &vendor in BEDROCK_VENDORS {
        if let Some(rest) = after_region.strip_prefix(vendor)
            && !rest.is_empty()
        {
            return Some(vendor.trim_end_matches('.'));
        }
    }
    None
}

fn bedrock_vendor_family(vendor: &str) -> Option<&'static str> {
    match vendor {
        "anthropic" => Some("anthropic"),
        "google" => Some("google"),
        "openai" => Some("openai"),
        "deepseek" => Some("deepseek"),
        "qwen" => Some("qwen"),
        "mistral" => Some("mistral"),
        "meta" => Some("meta"),
        "moonshot" | "moonshotai" => Some("moonshot"),
        "z-ai" => Some("zhipu"),
        _ => None,
    }
}

fn strip_bedrock_and_vertex_decorations(raw_tail: &str, has_bedrock_colon_ver: bool) -> String {
    let mut s = raw_tail.to_string();
    // Strip Vertex `@YYYYMMDD` (6-8 digit date revision) suffix, e.g. `claude-sonnet-5-5@20260115`.
    if let Some((head, tail)) = s.rsplit_once('@')
        && !head.is_empty()
        && (6..=8).contains(&tail.len())
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        s = head.to_string();
    }
    // Strip Bedrock `<region>.<vendor>.` or `<vendor>.` prefix (e.g. `global.anthropic.`, `us.anthropic.`, `amazon.`).
    let mut is_bedrock = has_bedrock_colon_ver;
    let mut after_region = s.as_str();
    for reg in BEDROCK_REGIONS {
        if let Some(rest) = after_region.strip_prefix(reg) {
            after_region = rest;
            break;
        }
    }
    for vendor in BEDROCK_VENDORS {
        if let Some(rest) = after_region.strip_prefix(vendor)
            && !rest.is_empty()
        {
            s = rest.to_string();
            is_bedrock = true;
            break;
        }
    }
    if is_bedrock {
        // Strip trailing Bedrock `-v<digits>` version tag (e.g. `-v1`, `-v2`) and any
        // trailing `-YYYYMMDD` Bedrock release stamp (e.g. `-20250929-v1` or `-20250929`).
        if let Some((head, tail)) = s.rsplit_once("-v")
            && !head.is_empty()
            && !tail.is_empty()
            && tail.len() <= 3
            && tail.bytes().all(|b| b.is_ascii_digit())
        {
            s = head.to_string();
        }
        if let Some((head2, date_tail)) = s.rsplit_once('-')
            && !head2.is_empty()
            && date_tail.len() == 8
            && date_tail.bytes().all(|b| b.is_ascii_digit())
        {
            s = head2.to_string();
        }
    }
    s
}

/// Canonicalizes a plain bare model-name policy pattern (e.g. `mistral-5-0-flash` -> `mistral-5-flash`,
/// `amazon-ergo-1-0` -> `ergo`) WITHOUT stripping region/vendor prefixes, `@date` revisions,
/// `:tags`, or `_effort` suffixes so qualified allow/deny rules never widen onto base models.
fn canonicalize_bare_policy_pattern(pattern: &str) -> Option<String> {
    let lower = pattern.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower.contains('*')
        || lower.contains('?')
        || lower.contains('/')
        || lower.contains(':')
        || lower.contains('@')
        || lower.contains('_')
        || lower.contains('(')
        || extract_bedrock_vendor_prefix(&lower).is_some()
    {
        return None;
    }
    let mut norm = String::with_capacity(lower.len());
    let mut prev_dash = false;
    for ch in lower.chars() {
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
    if norm.is_empty() {
        None
    } else {
        Some(apply_canonical_key_aliases(&norm))
    }
}

fn normalize_strict_pre_alias_model_key_and_effort(raw: &str) -> (String, Option<String>) {
    let mut s = raw.trim().to_ascii_lowercase();
    s = s.trim_start_matches('~').to_string();
    if let Some((_, tail)) = s.rsplit_once('/') {
        s = tail.to_string();
    }
    let mut has_bedrock_colon_ver = false;
    if let Some((head, colon_tail)) = s.split_once(':') {
        if !colon_tail.is_empty()
            && colon_tail.len() <= 3
            && colon_tail.bytes().all(|b| b.is_ascii_digit())
        {
            has_bedrock_colon_ver = true;
        }
        s = head.to_string();
    }
    s = strip_bedrock_and_vertex_decorations(&s, has_bedrock_colon_ver);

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
    (norm, extracted_effort)
}

fn strip_release_channel_suffix(norm: &str) -> String {
    let mut out = norm.to_string();
    for strip in ["-latest", "-preview"] {
        if let Some(trimmed) = out.strip_suffix(strip) {
            out = trimmed.to_string();
        }
    }
    out
}

fn apply_canonical_key_aliases(norm: &str) -> String {
    let mut out = norm.to_string();
    // Unify OpenRouter / Epoch AI / Artificial Analysis naming conventions:
    // - `qwen-3-8-max` / `qwen-4-max` -> `qwen3-8-max` / `qwen4-max`
    if let Some(rest) = out.strip_prefix("qwen-") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_digit() && bytes[1] == b'-' {
            out = format!("qwen{rest}");
        }
    }
    // - `mistral-5-0-flash` / `mistral-5-0-nano` / `mistral-large-4-0` -> drop redundant `.0`
    out = collapse_mistral_zero_minor(&out);
    // - `tencent-hy4*` -> `hy4*` (matches OpenRouter `tencent/hy4*`)
    if let Some(rest) = out.strip_prefix("tencent-")
        && rest.starts_with("hy")
    {
        out = rest.to_string();
    }
    // - `amazon-ergo` / `amazon-ergo-1-0` / `ergo-1-0` -> `ergo` (matches OpenRouter `amazon/ergo-1.0`)
    if matches!(out.as_str(), "amazon-ergo" | "amazon-ergo-1-0" | "ergo-1-0") {
        out = "ergo".to_string();
    }
    out
}

pub fn normalize_pre_alias_model_key(raw: &str) -> String {
    let (strict, _) = normalize_strict_pre_alias_model_key_and_effort(raw);
    strip_release_channel_suffix(&strict)
}

/// Canonicalizes vendor/harness/leaderboard model identifiers into `(canonical_key, extracted_effort)`.
pub fn normalize_model_key_and_effort(raw: &str) -> (String, Option<String>) {
    let (strict, extracted_effort) = normalize_strict_pre_alias_model_key_and_effort(raw);
    let pre_alias = strip_release_channel_suffix(&strict);
    (apply_canonical_key_aliases(&pre_alias), extracted_effort)
}

pub fn normalize_model_key(raw: &str) -> String {
    normalize_model_key_and_effort(raw).0
}

fn infer_non_google_vendor_from_key(key: &str) -> Option<&'static str> {
    if key.starts_with("claude") {
        Some("anthropic")
    } else if key.starts_with("gpt-")
        || key.starts_with("o1")
        || key.starts_with("o3")
        || key.starts_with("o4")
        || key.starts_with("codex")
    {
        Some("openai")
    } else if key.starts_with("grok") {
        Some("xai")
    } else if key.starts_with("deepseek") {
        Some("deepseek")
    } else if key.starts_with("qwen") {
        Some("qwen")
    } else if key.starts_with("kimi") {
        Some("moonshot")
    } else if key.starts_with("mistral")
        || key.starts_with("ministral")
        || key.starts_with("mixtral")
        || key.starts_with("codestral")
    {
        Some("mistral")
    } else if key.starts_with("llama") || key.starts_with("muse") {
        Some("meta")
    } else if key.starts_with("glm") {
        Some("zhipu")
    } else {
        None
    }
}

fn infer_non_google_vendor_in_key(key: &str) -> Option<&'static str> {
    if let Some(vendor) = infer_non_google_vendor_from_key(key) {
        return Some(vendor);
    }
    for seg in key.split('-') {
        match seg {
            "claude" | "anthropic" => return Some("anthropic"),
            "gpt" | "codex" | "openai" | "o1" | "o3" | "o4" => return Some("openai"),
            "grok" | "xai" => return Some("xai"),
            "deepseek" => return Some("deepseek"),
            "qwen" => return Some("qwen"),
            "kimi" | "moonshot" => return Some("moonshot"),
            "mistral" | "ministral" | "mixtral" | "codestral" => return Some("mistral"),
            "meta" | "llama" | "muse" => return Some("meta"),
            "glm" | "zhipu" => return Some("zhipu"),
            _ if starts_with_alias_token(seg, "llama") => return Some("meta"),
            _ if starts_with_alias_token(seg, "qwen") => return Some("qwen"),
            _ if starts_with_alias_token(seg, "grok") => return Some("xai"),
            _ if starts_with_alias_token(seg, "glm") => return Some("zhipu"),
            _ => {}
        }
    }
    None
}

fn starts_with_alias_token(key: &str, prefix: &str) -> bool {
    match key.strip_prefix(prefix) {
        Some("") => true,
        Some(rest) => {
            rest.starts_with('-') || rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
        }
        None => false,
    }
}

fn is_established_antigravity_google_alias(key: &str) -> bool {
    matches!(key, "pro" | "flash" | "flash-lite" | "flashlite")
        || starts_with_alias_token(key, "gemini")
        || starts_with_alias_token(key, "neon")
        || starts_with_alias_token(key, "carbon")
        || starts_with_alias_token(key, "helium")
        || starts_with_alias_token(key, "hydrogen")
        || starts_with_alias_token(key, "orchestrator")
}

fn infer_model_lineage_from_key(key: &str) -> Option<&'static str> {
    if let Some(vendor) = infer_non_google_vendor_from_key(key) {
        return Some(vendor);
    }
    if let Some(rest) = key
        .strip_prefix("antigravity-")
        .or_else(|| key.strip_prefix("agy-"))
    {
        if let Some(vendor) = infer_non_google_vendor_in_key(rest) {
            return Some(vendor);
        }
        if is_established_antigravity_google_alias(rest) {
            return Some("google");
        }
        return None;
    }
    if is_established_antigravity_google_alias(key) {
        return Some("google");
    }
    infer_non_google_vendor_in_key(key)
}

fn infer_model_lineage_from_raw(raw_tail: &str) -> Option<&'static str> {
    let key = normalize_model_key(raw_tail);
    let key_lineage = infer_model_lineage_from_key(&key);
    let clean_tail = raw_tail
        .trim()
        .to_ascii_lowercase()
        .trim_start_matches('~')
        .to_string();
    let tail_after_slash = clean_tail
        .rsplit_once('/')
        .map_or(clean_tail.as_str(), |(_, t)| t);
    let vendor_fam =
        extract_bedrock_vendor_prefix(tail_after_slash).and_then(bedrock_vendor_family);
    match (vendor_fam, key_lineage) {
        (Some(vf), Some(kf)) => (vf == kf).then_some(vf),
        (Some(vf), None) => Some(vf),
        (None, kl) => kl,
    }
}

pub fn infer_model_family(raw_or_canonical: &str) -> String {
    let lower = raw_or_canonical.trim().to_ascii_lowercase();
    if let Some((prov, tail)) = lower.split_once('/') {
        let p = prov.trim_start_matches('~');
        let direct_provider_family: Option<&'static str> = match p {
            "anthropic" => Some("anthropic"),
            "google" | "google-ai-ultra" | "google-gemini-cli" => Some("google"),
            "openai" | "openai-codex" => Some("openai"),
            "x-ai" | "xai" => Some("xai"),
            "deepseek" => Some("deepseek"),
            "qwen" | "alibaba" => Some("qwen"),
            "mistralai" | "mistral" => Some("mistral"),
            "meta-llama" | "meta" => Some("meta"),
            "moonshotai" | "moonshot" => Some("moonshot"),
            "z-ai" | "zhipu" => Some("zhipu"),
            // Multi-vendor hosting clouds (`google-vertex`, `amazon-bedrock`, `azure*`,
            // `openrouter`, `agy`/`antigravity`, etc.) can serve models from multiple model
            // families, so resolve strictly from model lineage (recursing into nested
            // `<vendor>/<model>` paths and failing closed to `"other"` when unknown or
            // contradictory).
            "google-vertex"
            | "vertex"
            | "agy"
            | "antigravity"
            | "openrouter"
            | "amazon-bedrock"
            | "bedrock"
            | "azure"
            | "azure-openai-responses"
            | "vercel-ai-gateway"
            | "litellm"
            | "together"
            | "fireworks"
            | "github-copilot" => {
                if tail.contains('/') {
                    return infer_model_family(tail);
                }
                return infer_model_lineage_from_raw(tail)
                    .unwrap_or("other")
                    .to_string();
            }
            _ => None,
        };
        if let Some(prov_fam) = direct_provider_family {
            if tail.contains('/') {
                let nested = infer_model_family(tail);
                return if nested == prov_fam {
                    prov_fam.to_string()
                } else {
                    "other".to_string()
                };
            }
            let tail_lineage = infer_model_lineage_from_raw(tail);
            return match tail_lineage {
                Some(model_fam) if model_fam == prov_fam => prov_fam.to_string(),
                // Conflicting direct provider vs recognizable model lineage (e.g.
                // `google/claude-opus-5-6` or `deepseek/claude-opus-5-6`) is ambiguous —
                // fail closed to `"other"`.
                Some(_) => "other".to_string(),
                None => prov_fam.to_string(),
            };
        }
        if tail.contains('/') {
            return infer_model_family(tail);
        }
        if let Some(model_fam) = infer_model_lineage_from_raw(tail) {
            return model_fam.to_string();
        }
        return "other".to_string();
    }
    infer_model_lineage_from_raw(&lower)
        .unwrap_or("other")
        .to_string()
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

fn compute_effective_agentic_cost_per_1m_with_cache_write(
    input_per_1m: Option<f64>,
    output_per_1m: Option<f64>,
    cache_read_per_1m: Option<f64>,
    cache_write_per_1m: Option<f64>,
    effort: &str,
) -> Option<f64> {
    let base = compute_effective_agentic_cost_per_1m(
        input_per_1m,
        output_per_1m,
        cache_read_per_1m,
        effort,
    )?;
    let cw = cache_write_per_1m
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    Some(((base + 0.05 * cw) * 1000.0).round() / 1000.0)
}

fn compute_max_dimension_cost_per_1m(
    input_per_1m: Option<f64>,
    output_per_1m: Option<f64>,
    cache_read_per_1m: Option<f64>,
    cache_write_per_1m: Option<f64>,
) -> Option<f64> {
    // Require explicit finite non-negative input AND output pricing (matching Pi & Pi Roam's
    // fail-closed cost classifiers) so unknown output pricing never passes `auto_cheap_cap_per_1m`.
    let inp = input_per_1m.filter(|v| v.is_finite() && *v >= 0.0)?;
    let out = output_per_1m.filter(|v| v.is_finite() && *v >= 0.0)?;
    let mut max_dim = inp.max(out);
    for v in [cache_read_per_1m, cache_write_per_1m]
        .into_iter()
        .flatten()
    {
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        max_dim = max_dim.max(v);
    }
    Some(max_dim)
}

fn candidate_within_auto_cheap_cap(c: &BandedCandidate, cap: f64) -> bool {
    let (Some(eff), Some(max_dim)) = (c.effective_cost_per_1m, c.max_dimension_cost_per_1m) else {
        return false;
    };
    if !eff.is_finite() || eff < 0.0 || !max_dim.is_finite() || max_dim < 0.0 {
        return false;
    }
    if eff == 0.0 {
        return max_dim == 0.0;
    }
    if cap <= 0.0 || !cap.is_finite() || eff > cap {
        return false;
    }
    max_dim <= cap * 8.0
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

struct CliProbeOutcome {
    models: Vec<CliModelAccess>,
    succeeded: bool,
}

fn discover_pi_models(bin: &Path) -> CliProbeOutcome {
    // Probe with `--no-extensions` so discovered models match the exact provider registry
    // available to lean `pi -p --no-extensions` external subagent commands.
    let Some(stdout) = run_bounded_stdout(
        bin,
        &["--no-extensions", "--list-models"],
        CLI_DISCOVERY_TIMEOUT_MS,
    ) else {
        return CliProbeOutcome {
            models: Vec::new(),
            succeeded: false,
        };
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
        if provider.eq_ignore_ascii_case("openrouter") && is_excluded_openrouter_variant(model) {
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
    CliProbeOutcome {
        models: out,
        succeeded: true,
    }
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

fn discover_opencode_models(bin: &Path) -> CliProbeOutcome {
    let Some(stdout) = run_bounded_stdout(bin, &["models"], CLI_DISCOVERY_TIMEOUT_MS) else {
        return CliProbeOutcome {
            models: Vec::new(),
            succeeded: false,
        };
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
        if prov.eq_ignore_ascii_case("openrouter") && is_excluded_openrouter_variant(model) {
            continue;
        }
        out.push(CliModelAccess {
            cli: "opencode".to_string(),
            cli_model_id: trimmed.to_string(),
            canonical_key: normalize_model_key(model),
            supported_efforts: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
            provider_prefix: Some(prov.to_string()),
        });
    }
    CliProbeOutcome {
        models: out,
        succeeded: true,
    }
}

fn discover_local_clis_with_failures(
    cfg: &ModelRoutingConfig,
    probe_subprocesses: bool,
) -> (Vec<DetectedCli>, BTreeSet<String>) {
    let mut clis = Vec::new();
    let mut failed_probes = BTreeSet::new();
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
                let outcome = discover_pi_models(&path);
                if !outcome.succeeded {
                    failed_probes.insert(name.to_string());
                }
                ("pi --list-models".to_string(), outcome.models)
            }
            "codex" => discover_codex_models(),
            "opencode" if probe_subprocesses => {
                let outcome = discover_opencode_models(&path);
                if !outcome.succeeded {
                    failed_probes.insert(name.to_string());
                }
                ("opencode models".to_string(), outcome.models)
            }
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
    (clis, failed_probes)
}

/// Discovers installed harness CLIs and any locally inspectable model catalogs.
/// Family-native CLIs without a `--list-models` flag (`claude`, `grok`, `agy`) are enriched
/// after live catalog ingestion with matching family models.
pub fn discover_local_clis(cfg: &ModelRoutingConfig, probe_subprocesses: bool) -> Vec<DetectedCli> {
    discover_local_clis_with_failures(cfg, probe_subprocesses).0
}

fn parse_preserved_origin_epoch(discovery_source: &str) -> Option<i64> {
    let marker = "(preserved since ";
    let start = discovery_source.find(marker)? + marker.len();
    let rest = &discovery_source[start..];
    let end = rest.find(')')?;
    rest[..end].trim().parse::<i64>().ok()
}

fn preserve_prior_cli_models_on_probe_failure(
    detected_clis: &mut [DetectedCli],
    failed_probes: &BTreeSet<String>,
    existing_cache: Option<&ModelBandsCache>,
    now_epoch_s: i64,
) {
    let Some(prior_cache) = existing_cache else {
        return;
    };
    for cli in detected_clis.iter_mut() {
        if !cli.models.is_empty() || !failed_probes.contains(&cli.name) {
            continue;
        }
        if let Some(prior) = prior_cache.detected_clis.iter().find(|p| {
            p.name == cli.name
                && p.binary_path == cli.binary_path
                && p.binary_mtime_secs == cli.binary_mtime_secs
                && !p.models.is_empty()
        }) {
            let origin_epoch = parse_preserved_origin_epoch(&prior.discovery_source)
                .unwrap_or(prior_cache.fetched_at_epoch_s);
            if now_epoch_s < origin_epoch
                || now_epoch_s - origin_epoch > MAX_PRESERVED_CLI_CACHE_AGE_SECS
            {
                continue;
            }
            cli.models = prior.models.clone();
            let base_source = cli
                .discovery_source
                .split(" (preserved")
                .next()
                .unwrap_or(&cli.discovery_source);
            cli.discovery_source = format!("{base_source} (preserved since {origin_epoch})");
        }
    }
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
    cache_write_per_1m: Option<f64>,
    context_length: Option<u64>,
    created_epoch_s: Option<i64>,
    supported_efforts: Vec<String>,
    default_effort: String,
    speed_tok_s: Option<f64>,
    effort_speeds: BTreeMap<String, f64>,
    base_scores: AxisScores,
    effort_scores: BTreeMap<String, AxisScores>,
    sources: BTreeSet<String>,
    openrouter_id: Option<String>,
    supports_tools: Option<bool>,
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

fn openrouter_item_precedence(
    raw_id: &str,
    has_tools: Option<bool>,
    has_pricing: bool,
) -> (
    u8,
    u8,
    u8,
    std::cmp::Reverse<usize>,
    std::cmp::Reverse<String>,
) {
    let lower = raw_id.trim().to_ascii_lowercase();
    let (strict_pre, _) = normalize_strict_pre_alias_model_key_and_effort(&lower);
    let is_stable_ga =
        u8::from(!strict_pre.ends_with("-preview") && !strict_pre.ends_with("-latest"));
    // Rank explicit `Some(true)` highest, then explicit `Some(false)`, and `None` lowest so an
    // unannotated duplicate never overrides an explicit `Some(false)` to evade tool gating.
    let tools_rank = match has_tools {
        Some(true) => 2,
        Some(false) => 1,
        None => 0,
    };
    (
        tools_rank,
        is_stable_ga,
        u8::from(has_pricing),
        std::cmp::Reverse(lower.len()),
        std::cmp::Reverse(lower),
    )
}

fn fetch_openrouter_models(
    client: &reqwest::Client,
    merged: &mut BTreeMap<String, MutableModelMerge>,
) -> Result<usize, String> {
    type OpenRouterItemRank = (
        u8,
        u8,
        u8,
        std::cmp::Reverse<usize>,
        std::cmp::Reverse<String>,
    );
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
    let mut best_rank_by_key: BTreeMap<String, OpenRouterItemRank> = BTreeMap::new();
    let mut count = 0usize;
    for item in arr {
        let Some(raw_id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if is_excluded_openrouter_variant(raw_id) {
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
        let item_has_tools = item
            .get("supported_parameters")
            .and_then(Value::as_array)
            .map(|params| {
                params
                    .iter()
                    .any(|p| p.as_str().is_some_and(|s| s.eq_ignore_ascii_case("tools")))
            });
        let parse_pricing = |pricing_val: &Value, k: &str| -> Option<f64> {
            pricing_val
                .get(k)
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| (v * 1_000_000.0 * 1000.0).round() / 1000.0)
        };
        let (inp_p, out_p, cr_p, cw_p) =
            item.get("pricing").map_or((None, None, None, None), |p| {
                (
                    parse_pricing(p, "prompt"),
                    parse_pricing(p, "completion"),
                    parse_pricing(p, "input_cache_read"),
                    parse_pricing(p, "input_cache_write"),
                )
            });
        let has_pricing = inp_p.is_some() && out_p.is_some();
        let rank = openrouter_item_precedence(raw_id, item_has_tools, has_pricing);
        let entry = merged.entry(key.clone()).or_default();
        entry.sources.insert("openrouter".to_string());
        if entry.display_name.is_empty() {
            entry.display_name = item.get("name").and_then(Value::as_str).map_or_else(
                || key.clone(),
                |n| n.split_once(": ").map_or(n, |(_, rest)| rest).to_string(),
            );
        }
        if entry.family.is_empty() || entry.family == "other" {
            entry.family = infer_model_family(raw_id);
        }

        // Bind `openrouter_id`, `supports_tools`, pricing (all 4 dimensions), context length,
        // created timestamp, and reasoning metadata atomically to one representative OpenRouter
        // record per canonical key so tool support and pricing always describe the launched ID.
        let is_winner = best_rank_by_key.get(&key).is_none_or(|prev| rank > *prev);
        if is_winner {
            best_rank_by_key.insert(key.clone(), rank);
            entry.openrouter_id = Some(raw_id.to_string());
            entry.supports_tools = item_has_tools;
            entry.input_per_1m = inp_p;
            entry.output_per_1m = out_p;
            entry.cache_read_per_1m = cr_p;
            entry.cache_write_per_1m = cw_p;
            entry.context_length = item.get("context_length").and_then(Value::as_u64);
            entry.created_epoch_s = item.get("created").and_then(Value::as_i64);
            entry.supported_efforts.clear();
            entry.default_effort.clear();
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
        }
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
            let eff_cost = compute_effective_agentic_cost_per_1m_with_cache_write(
                m.input_per_1m,
                m.output_per_1m,
                m.cache_read_per_1m,
                m.cache_write_per_1m,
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
                cache_write_per_1m: m.cache_write_per_1m,
                effective_cost_per_1m: eff_cost,
                context_length: m.context_length,
                created_epoch_s: m.created_epoch_s,
                supported_efforts: m.supported_efforts,
                sources,
                openrouter_id: m.openrouter_id,
                supports_tools: m.supports_tools,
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
                    if let Some(v) = m.base_scores.general {
                        merge_blended_score(&mut es.general, v);
                    }
                    if let Some(v) = m.base_scores.coding {
                        merge_blended_score(&mut es.coding, v);
                    }
                    if let Some(v) = m.base_scores.autonomy {
                        merge_blended_score(&mut es.autonomy, v);
                    }
                    if let Some(v) = m.base_scores.writing {
                        merge_blended_score(&mut es.writing, v);
                    }
                }
                let eff_cost = compute_effective_agentic_cost_per_1m_with_cache_write(
                    m.input_per_1m,
                    m.output_per_1m,
                    m.cache_read_per_1m,
                    m.cache_write_per_1m,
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
                    cache_write_per_1m: m.cache_write_per_1m,
                    effective_cost_per_1m: eff_cost,
                    context_length: m.context_length,
                    created_epoch_s: m.created_epoch_s,
                    supported_efforts: m.supported_efforts.clone(),
                    sources: sources.clone(),
                    openrouter_id: m.openrouter_id.clone(),
                    supports_tools: m.supports_tools,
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
            format!("codex exec -m {model_arg} --effort {effort} \"<task>\"")
        }
        "grok" => format!("grok -m {model_arg} --effort {effort} \"<task>\""),
        "pi" => {
            let pi_eff = normalize_pi_thinking_level(effort);
            format!(
                "pi -p --no-session --no-extensions --no-mcp --no-skills --no-context-files --model {model_arg} --thinking {pi_eff} \"<task>\""
            )
        }
        "opencode" => format!("opencode run -m {model_arg} \"<task>\""),
        "agy" => format!("Antigravity model: {model_arg} (effort: {effort})"),
        "fireclick-decisions" => format!(
            "fireclick classify --input \"<text>\" -y \"<yes/no question>\" --json (engine: {model_arg})"
        ),
        _ => format!("{cli} --model {model_arg}"),
    }
}

pub fn build_critic_cli_command_for_harness(
    cli: &str,
    model_arg: &str,
    effort: &str,
    active_harness: Option<&str>,
) -> String {
    match cli {
        "codex" => format!(
            "codex exec -m {model_arg} --effort {effort} -s read-only --no-read-memories -o <out.md> -"
        ),
        "claude" => format!(
            "claude -p --model {model_arg} --effort {effort} --tools Read,Glob,Grep --allowedTools Read,Glob,Grep -- \"<task>\""
        ),
        "grok" => format!("grok -m {model_arg} --effort {effort} \"<task>\""),
        "pi" => {
            let pi_eff = normalize_pi_thinking_level(effort);
            format!(
                "pi -p --no-session --no-extensions --no-mcp --no-skills --no-context-files --tools read,grep,find,ls --model {model_arg} --thinking {pi_eff} \"<task>\""
            )
        }
        "agy" => {
            if active_harness == Some("antigravity") {
                let agy_model = if matches!(effort, "low" | "minimal" | "none") {
                    "flash"
                } else {
                    "pro"
                };
                format!(
                    "invoke_subagent(TypeName=\"research\", Role=\"Fresh-Context Validator\", Model=\"{agy_model}\", Prompt=\"<critic brief>\")"
                )
            } else {
                format!(
                    "Antigravity (`agy`) has no headless non-interactive CLI exec outside the Antigravity harness (model: {model_arg}, effort: {effort}; omit --cli agy or use codex/claude/pi/grok)."
                )
            }
        }
        _ => build_cli_command(cli, model_arg, effort),
    }
}

pub fn build_critic_cli_command(cli: &str, model_arg: &str, effort: &str) -> String {
    build_critic_cli_command_for_harness(cli, model_arg, effort, None)
}

fn antigravity_exact_named_tier(canon: &str, effort: Option<&str>) -> Option<&'static str> {
    match canon {
        "gemini-helium" | "helium" => Some(antigravity_helium_tier(effort)),
        "gemini-4-hydrogen" | "gemini-hydrogen" | "hydrogen" => {
            Some(antigravity_hydrogen_tier(effort))
        }
        _ => None,
    }
}

fn antigravity_is_exact_flash_lite(canon: &str) -> bool {
    matches!(
        canon,
        "gemini-3-8-flash-lite"
            | "gemini-3-flash-lite"
            | "gemini-2-5-flash-lite"
            | "flash-lite"
            | "flashlite"
    )
}

fn antigravity_is_exact_flash(canon: &str) -> bool {
    matches!(
        canon,
        "gemini-3-8-flash" | "gemini-3-flash" | "gemini-2-5-flash" | "flash"
    )
}

fn antigravity_tier_matches_exact_canonical(agy_model: &str, canonical_key: &str) -> bool {
    let norm_key = normalize_model_key(canonical_key);
    let Some(expected_tier) = antigravity_exact_named_tier(&norm_key, Some("high")) else {
        return false;
    };
    let expected_prefix = expected_tier.split('(').next().unwrap_or("");
    !expected_prefix.is_empty() && agy_model.starts_with(expected_prefix)
}

fn cfg_allows_antigravity_native_model(
    cfg: &ModelRoutingConfig,
    agy_model: &str,
    canonical_key: Option<&str>,
) -> bool {
    if !cfg.allows_cli("agy") || !cfg.allows_family("google") {
        return false;
    }
    if let Some(key) = canonical_key
        && !cfg.allows_model(key)
    {
        return false;
    }
    let raw_native_key = format!("antigravity-{agy_model}");
    let raw_agy_prefixed = format!("agy/{agy_model}");
    let norm_agy = normalize_model_key(agy_model);
    let norm_native_key = format!("antigravity-{norm_agy}");
    let norm_agy_prefixed = format!("agy/{norm_agy}");
    let native_candidates = [
        raw_native_key.as_str(),
        raw_agy_prefixed.as_str(),
        agy_model,
        norm_native_key.as_str(),
        norm_agy_prefixed.as_str(),
        norm_agy.as_str(),
    ];
    if native_candidates.iter().any(|cand| {
        let norm = cand.trim().to_ascii_lowercase();
        let short = norm.rsplit('/').next().unwrap_or(&norm);
        cfg.denied_models.iter().any(|p| {
            fc_core::config::glob_matches_case_insensitive(p, &norm)
                || fc_core::config::glob_matches_case_insensitive(p, short)
        })
    }) {
        return false;
    }
    let exact_canonical_authorized = canonical_key.is_some_and(|key| {
        antigravity_tier_matches_exact_canonical(agy_model, key) && cfg.allows_model(key)
    });
    cfg.allowed_models.is_empty()
        || native_candidates.iter().any(|cand| cfg.allows_model(cand))
        || exact_canonical_authorized
}

pub fn harness_camp_for_active(active_harness: Option<&str>) -> Option<&'static str> {
    match active_harness {
        Some("pi" | "opencode") => Some("third-party"),
        Some("antigravity" | "claude-code" | "codex" | "grok") => Some("first-party"),
        _ => None,
    }
}

fn active_harness_native_cli(active_harness: Option<&str>) -> Option<&'static str> {
    match active_harness {
        Some("antigravity") => Some("agy"),
        Some("claude-code") => Some("claude"),
        Some("codex") => Some("codex"),
        Some("grok") => Some("grok"),
        Some("pi") => Some("pi"),
        Some("opencode") => Some("opencode"),
        _ => None,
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

fn cli_priority_for_harness(
    cli: &str,
    family: &str,
    provider_prio: u8,
    active_harness: Option<&str>,
) -> u8 {
    match active_harness {
        Some("antigravity" | "claude-code" | "codex" | "grok") => {
            if active_harness_native_cli(active_harness) == Some(cli) {
                return 0;
            }
            // Camp-2 first-party harnesses prefer direct-provider lean `pi-cli` (~430 ms overhead)
            // first, then direct standalone vendor CLIs (`codex`/`claude`/`grok` subscriptions)
            // BEFORE metered enterprise-cloud or OpenRouter `pi` launches so we never prefer
            // metered OpenRouter over an installed vendor subscription CLI. OpenRouter-only cheap
            // open models have no standalone vendor CLI, so they naturally resolve to lean `pi`.
            match cli {
                "pi" if provider_prio == 0 => 1,
                "claude" | "codex" | "grok" | "agy" => 2,
                "pi" if provider_prio == 1 => 3,
                "pi" => 4,
                "opencode" if provider_prio == 0 => 5,
                "opencode" => 6,
                _ => 7,
            }
        }
        Some("pi") => match cli {
            "pi" if provider_prio == 0 => 0,
            "claude" | "codex" | "grok" => 1,
            "pi" => 2,
            "opencode" => 3,
            _ => 4,
        },
        Some("opencode") => match cli {
            "opencode" if provider_prio == 0 => 0,
            "pi" if provider_prio == 0 => 1,
            "claude" | "codex" | "grok" => 2,
            "opencode" => 3,
            "pi" => 4,
            _ => 5,
        },
        _ => cli_priority_for_family(cli, family),
    }
}

fn reprioritize_launch_options_for_harness(
    candidates: &mut [BandedCandidate],
    active_harness: Option<&str>,
) {
    if active_harness.is_none() {
        return;
    }
    for c in candidates {
        c.available_via.sort_by(|a, b| {
            let pa = provider_priority_for_launch(a.provider.as_deref(), &a.model_arg);
            let pb = provider_priority_for_launch(b.provider.as_deref(), &b.model_arg);
            cli_priority_for_harness(&a.cli, &c.family, pa, active_harness)
                .cmp(&cli_priority_for_harness(
                    &b.cli,
                    &c.family,
                    pb,
                    active_harness,
                ))
                .then_with(|| pa.cmp(&pb))
                .then_with(|| a.cli.cmp(&b.cli))
                .then_with(|| a.model_arg.cmp(&b.model_arg))
        });
    }
}

fn provider_priority_for_launch(provider: Option<&str>, model_arg: &str) -> u8 {
    let prov = provider
        .map(|p| p.trim().to_ascii_lowercase())
        .or_else(|| {
            model_arg
                .split_once('/')
                .map(|(p, _)| p.trim().to_ascii_lowercase())
        })
        .unwrap_or_default();
    match prov.as_str() {
        "github-copilot"
        | "google-vertex"
        | "vertex"
        | "amazon-bedrock"
        | "bedrock"
        | "azure"
        | "azure-openai-responses" => 1,
        "openrouter" => 2,
        "vercel-ai-gateway" | "litellm" | "together" | "fireworks" => 3,
        _ => 0,
    }
}

fn role_requires_tools(
    role: RoutingRole,
    task: Option<RoutingTask>,
    prompt_signals: Option<&PromptRoutingSignals>,
    force_require_tools: bool,
) -> bool {
    if force_require_tools {
        return true;
    }
    // Never exempt non-Writer agentic roles (Director, Executor, Verifier, Critic, Architect,
    // Autonomous) merely because a task label is Writing/Extraction, and never exempt Writer when
    // paired with a Security/Bugfix/Refactor/Concurrency task. Allow pure Band-3 Extraction on
    // Scout/Writer so 0-token System-1 classifiers (`gemini-decision-2`) remain eligible.
    if matches!(role, RoutingRole::Writer)
        && !matches!(
            task,
            Some(
                RoutingTask::Security
                    | RoutingTask::Bugfix
                    | RoutingTask::Refactor
                    | RoutingTask::Concurrency
            )
        )
    {
        return false;
    }
    if matches!(task, Some(RoutingTask::Extraction))
        && matches!(role, RoutingRole::Scout | RoutingRole::Writer)
    {
        return false;
    }
    if prompt_signals
        .is_some_and(|s| s.is_pure_classification && s.complexity <= 1 && s.blast_radius == 0)
        && !matches!(role, RoutingRole::Critic)
    {
        return false;
    }
    true
}

fn role_defaults_to_open_frontier(role: RoutingRole, target_band: ModelBand) -> bool {
    matches!(
        role,
        RoutingRole::Scout | RoutingRole::Verifier | RoutingRole::Executor
    ) || target_band == ModelBand::Band3Micro
}

fn launch_option_provider_qualified_id(
    provider_prefix: Option<&str>,
    cli_model_id: &str,
) -> String {
    let raw = cli_model_id.trim();
    if let Some(prov) = provider_prefix.map(str::trim).filter(|p| !p.is_empty()) {
        let prefix = format!("{prov}/");
        if raw.len() >= prefix.len() && raw[..prefix.len()].eq_ignore_ascii_case(&prefix) {
            raw.to_string()
        } else {
            format!("{prov}/{raw}")
        }
    } else {
        raw.to_string()
    }
}

fn matches_any_policy_glob(patterns: &[String], candidates: &[String]) -> bool {
    patterns.iter().any(|p| {
        let canonical_pat = canonicalize_bare_policy_pattern(p);
        candidates.iter().filter(|c| !c.is_empty()).any(|c| {
            fc_core::config::glob_matches_case_insensitive(p, c)
                || canonical_pat
                    .as_deref()
                    .is_some_and(|cp| fc_core::config::glob_matches_case_insensitive(cp, c))
        })
    })
}

fn cfg_allows_openrouter_catalog_id(
    cfg: &ModelRoutingConfig,
    canonical_key: &str,
    family: &str,
    openrouter_id: &str,
) -> bool {
    if !cfg.allows_family(family) {
        return false;
    }
    let oid = openrouter_id.trim().to_ascii_lowercase();
    if oid.is_empty() {
        return false;
    }
    let full_id = format!("openrouter/{oid}");
    let short_id = oid.rsplit('/').next().unwrap_or(&oid).to_string();
    let (strict_pre_alias, _) = normalize_strict_pre_alias_model_key_and_effort(&oid);
    let pre_alias = strip_release_channel_suffix(&strict_pre_alias);
    let strict_canon = apply_canonical_key_aliases(&strict_pre_alias);
    let canon = canonical_key.trim().to_ascii_lowercase();

    // Deny candidates are always a strict superset of allow candidates so any allowlisted
    // spelling (including dashed `-preview` IDs and alias spellings) can always be denied.
    let deny_cands = vec![
        full_id.clone(),
        oid,
        short_id.clone(),
        strict_pre_alias.clone(),
        strict_canon.clone(),
        pre_alias,
        canon,
    ];
    if matches_any_policy_glob(&cfg.denied_models, &deny_cands) {
        return false;
    }
    if cfg.allowed_models.is_empty() {
        return true;
    }
    // Omit preview-stripped `canon` from allow candidates so `allowed_models = ["gemini-3-1-pro"]`
    // never admits `google/gemini-3.1-pro-preview` (GA models still match via `strict_canon`).
    let allow_cands = vec![full_id, short_id, strict_pre_alias, strict_canon];
    matches_any_policy_glob(&cfg.allowed_models, &allow_cands)
}

fn cfg_allows_launch_access(
    cfg: &ModelRoutingConfig,
    m: &CliModelAccess,
    variant_openrouter_id: Option<&str>,
    variant_family: Option<&str>,
) -> bool {
    let qualified =
        launch_option_provider_qualified_id(m.provider_prefix.as_deref(), &m.cli_model_id)
            .to_ascii_lowercase();
    let fam = variant_family
        .filter(|f| !f.is_empty())
        .map_or_else(|| infer_model_family(&qualified), str::to_string);
    if !cfg.allows_family(&fam) {
        return false;
    }
    let raw = m.cli_model_id.trim().to_ascii_lowercase();
    let short = raw.rsplit('/').next().unwrap_or(&raw).to_string();
    let (strict_pre_alias, _) = normalize_strict_pre_alias_model_key_and_effort(&raw);
    let pre_alias = strip_release_channel_suffix(&strict_pre_alias);
    let strict_canon = apply_canonical_key_aliases(&strict_pre_alias);
    let canon = m.canonical_key.trim().to_ascii_lowercase();

    let mut deny_cands = vec![
        qualified.clone(),
        raw.clone(),
        short.clone(),
        strict_pre_alias.clone(),
        strict_canon.clone(),
        pre_alias,
        canon,
    ];
    if let Some(inner_or) = qualified.strip_prefix("openrouter/") {
        deny_cands.push(inner_or.to_string());
    }
    if let Some(oid) = variant_openrouter_id {
        let (oid_strict_pre, _) = normalize_strict_pre_alias_model_key_and_effort(oid);
        let oid_pre = strip_release_channel_suffix(&oid_strict_pre);
        if !oid_strict_pre.is_empty() {
            deny_cands.push(oid_strict_pre);
        }
        if !oid_pre.is_empty() {
            deny_cands.push(oid_pre);
        }
    }
    if matches_any_policy_glob(&cfg.denied_models, &deny_cands) {
        return false;
    }

    if cfg.allowed_models.is_empty() {
        return true;
    }
    let mut allow_cands = vec![qualified, short, strict_pre_alias.clone(), strict_canon];
    if m.provider_prefix.is_none() || !raw.contains('/') {
        allow_cands.push(raw);
    }
    if let Some(oid) = variant_openrouter_id
        && !strict_pre_alias.ends_with("-preview")
        && !strict_pre_alias.ends_with("-latest")
    {
        let (oid_strict_pre, _) = normalize_strict_pre_alias_model_key_and_effort(oid);
        if !oid_strict_pre.is_empty()
            && !oid_strict_pre.ends_with("-preview")
            && !oid_strict_pre.ends_with("-latest")
        {
            allow_cands.push(oid_strict_pre);
        }
    }
    matches_any_policy_glob(&cfg.allowed_models, &allow_cands)
}

fn cfg_allows_catalog_variant(
    cfg: &ModelRoutingConfig,
    v: &CatalogModelVariant,
    has_allowed_cli_options: bool,
) -> bool {
    if !cfg.allows_family(&v.family) {
        return false;
    }
    let canon = v.canonical_key.trim().to_ascii_lowercase();
    let mut bare_deny_cands = vec![canon.clone()];
    let mut oid_is_prerelease = false;
    let mut oid_strict_pre_opt = None;
    if let Some(ref oid) = v.openrouter_id {
        let (oid_strict_pre, _) = normalize_strict_pre_alias_model_key_and_effort(oid);
        oid_is_prerelease =
            oid_strict_pre.ends_with("-preview") || oid_strict_pre.ends_with("-latest");
        let oid_pre = strip_release_channel_suffix(&oid_strict_pre);
        if !oid_strict_pre.is_empty() {
            bare_deny_cands.push(oid_strict_pre.clone());
            oid_strict_pre_opt = Some(oid_strict_pre);
        }
        if !oid_pre.is_empty() {
            bare_deny_cands.push(oid_pre);
        }
    }
    if matches_any_policy_glob(&cfg.denied_models, &bare_deny_cands) {
        return false;
    }
    if cfg.allowed_models.is_empty() || has_allowed_cli_options {
        return true;
    }
    let mut bare_allow_cands = Vec::new();
    if !oid_is_prerelease {
        bare_allow_cands.push(canon);
    }
    if let Some(oid_strict_pre) = oid_strict_pre_opt {
        bare_allow_cands.push(oid_strict_pre);
    }
    if matches_any_policy_glob(&cfg.allowed_models, &bare_allow_cands) {
        return true;
    }
    v.openrouter_id
        .as_deref()
        .is_some_and(|oid| cfg_allows_openrouter_catalog_id(cfg, &v.canonical_key, &v.family, oid))
}

fn provider_filter_matches_launch(target_prov: &str, opt: &CliLaunchOption) -> bool {
    let Some(opt_prov) = opt.provider.as_deref() else {
        return false;
    };
    if opt_prov.eq_ignore_ascii_case(target_prov) {
        return true;
    }
    // Documented provider aliases across first-party CLIs and multi-provider harnesses:
    match target_prov {
        "agy" | "antigravity" | "google-ai-ultra" => {
            opt.cli.eq_ignore_ascii_case("agy") && opt_prov.eq_ignore_ascii_case("google")
        }
        "openai-codex" => {
            opt.cli.eq_ignore_ascii_case("codex") && opt_prov.eq_ignore_ascii_case("openai")
        }
        "xai" => opt_prov.eq_ignore_ascii_case("x-ai"),
        "x-ai" => opt_prov.eq_ignore_ascii_case("xai"),
        _ => false,
    }
}

pub fn filter_banded_candidates_by_provider(
    mut candidates: Vec<BandedCandidate>,
    provider_filter: Option<&str>,
    allow_catalog_openrouter: bool,
    enforce_policy: bool,
    cfg: &ModelRoutingConfig,
) -> Vec<BandedCandidate> {
    let Some(raw_prov) = provider_filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return candidates;
    };
    let target_prov = raw_prov.to_ascii_lowercase();
    let is_openrouter = target_prov == "openrouter";
    for c in &mut candidates {
        c.available_via
            .retain(|opt| provider_filter_matches_launch(&target_prov, opt));
        if is_openrouter
            && let Some(ref oid) = c.openrouter_id
            && !cfg_allows_openrouter_catalog_id(cfg, &c.canonical_key, &c.family, oid)
        {
            c.allowed = false;
        }
    }
    candidates.retain(|c| {
        if !c.available_via.is_empty() {
            return !enforce_policy || c.allowed;
        }
        if allow_catalog_openrouter && is_openrouter && c.openrouter_id.is_some() {
            return !enforce_policy || c.allowed;
        }
        false
    });
    candidates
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
        if !cli.allowed || !cfg.allows_cli(&cli.name) {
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
        let mut cli_options: Vec<CliLaunchOption> =
            launch_map.get(&v.canonical_key).map_or_default(|list| {
                list.iter()
                    .filter(|m| {
                        cfg_allows_launch_access(
                            cfg,
                            m,
                            v.openrouter_id.as_deref(),
                            Some(v.family.as_str()),
                        )
                    })
                    .map(|m| CliLaunchOption {
                        cli: m.cli.clone(),
                        model_arg: m.cli_model_id.clone(),
                        effort: v.effort.clone(),
                        command_hint: build_cli_command(&m.cli, &m.cli_model_id, &v.effort),
                        provider: m.provider_prefix.clone().or_else(|| {
                            m.cli_model_id
                                .split_once('/')
                                .map(|(p, _)| p.to_ascii_lowercase())
                        }),
                    })
                    .collect()
            });
        let model_allowed = cfg_allows_catalog_variant(cfg, v, !cli_options.is_empty());
        cli_options.sort_by(|a, b| {
            cli_priority_for_family(&a.cli, &v.family)
                .cmp(&cli_priority_for_family(&b.cli, &v.family))
                .then_with(|| a.cli.cmp(&b.cli))
                .then_with(|| {
                    provider_priority_for_launch(a.provider.as_deref(), &a.model_arg).cmp(
                        &provider_priority_for_launch(b.provider.as_deref(), &b.model_arg),
                    )
                })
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

        let max_dim_cost = compute_max_dimension_cost_per_1m(
            v.input_per_1m,
            v.output_per_1m,
            v.cache_read_per_1m,
            v.cache_write_per_1m,
        );
        raw_candidates.push(BandedCandidate {
            canonical_key: v.canonical_key.clone(),
            display_name: v.display_name.clone(),
            family: v.family.clone(),
            effort: v.effort.clone(),
            axis,
            score,
            effective_cost_per_1m: v.effective_cost_per_1m,
            max_dimension_cost_per_1m: max_dim_cost,
            speed_tok_s: v.speed_tok_s,
            band: ModelBand::UnscoredNew,
            pareto_optimal: true,
            dominated_by: None,
            allowed: model_allowed,
            available_via: cli_options,
            created_epoch_s: v.created_epoch_s,
            sources: v.sources.clone(),
            openrouter_id: v.openrouter_id.clone(),
            supports_tools: v.supports_tools,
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
                let ultra_cheap_advantage = match (c.effective_cost_per_1m, band0_median_cost) {
                    (Some(cost), Some(b0)) if b0 > 0.0 => cost <= b0 * 0.10,
                    _ => false,
                };
                let is_micro_priced = c.effective_cost_per_1m.is_some_and(|cost| cost <= 0.35);
                if gap <= 5.0 {
                    c.band = ModelBand::Band0Apex;
                } else if gap <= 14.0
                    || (gap <= 18.0 && deep_cost_advantage)
                    || (gap <= 20.0 && ultra_cheap_advantage)
                {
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

fn antigravity_helium_tier(effort: Option<&str>) -> &'static str {
    match effort
        .unwrap_or("high")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "xhigh" | "max" | "ultra" => "Gemini Helium (XHigh)",
        "medium" => "Gemini Helium (Medium)",
        "low" | "minimal" | "off" | "none" => "Gemini Helium (Low)",
        _ => "Gemini Helium (High)",
    }
}

fn antigravity_hydrogen_tier(effort: Option<&str>) -> &'static str {
    match effort
        .unwrap_or("high")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "xhigh" | "max" | "ultra" => "Gemini Hydrogen (XHigh)",
        "medium" => "Gemini Hydrogen (Medium)",
        "low" | "minimal" | "off" | "none" => "Gemini Hydrogen (Low)",
        _ => "Gemini Hydrogen (High)",
    }
}

fn antigravity_native_model_band(agy_model: &str, target_band: ModelBand) -> ModelBand {
    match agy_model {
        "pro" => ModelBand::Band0Apex,
        "flash_lite" => ModelBand::Band3Micro,
        "flash" => match target_band {
            ModelBand::Band3Micro => ModelBand::Band3Micro,
            ModelBand::Band0Apex
            | ModelBand::Band1Workhorse
            | ModelBand::Band2Scout
            | ModelBand::BelowFloor
            | ModelBand::UnscoredNew => ModelBand::Band2Scout,
        },
        _ => target_band,
    }
}

fn antigravity_subagent_spec(
    role: RoutingRole,
    band: ModelBand,
    require_explicit_google_model: bool,
    rec_canonical: Option<&str>,
    rec_effort: Option<&str>,
) -> Option<(&'static str, &'static str, &'static str)> {
    let canon = rec_canonical.map_or_default(normalize_model_key);
    let is_flash_lite = antigravity_is_exact_flash_lite(&canon);
    let agy_model = match band {
        ModelBand::Band2Scout | ModelBand::Band3Micro => {
            if is_flash_lite {
                "flash_lite"
            } else {
                "flash"
            }
        }
        ModelBand::Band0Apex => "pro",
        ModelBand::Band1Workhorse | ModelBand::BelowFloor | ModelBand::UnscoredNew => {
            if matches!(role, RoutingRole::Scout) {
                if is_flash_lite { "flash_lite" } else { "flash" }
            } else if let Some(named_tier) = antigravity_exact_named_tier(&canon, rec_effort) {
                named_tier
            } else if is_flash_lite {
                "flash_lite"
            } else if antigravity_is_exact_flash(&canon) {
                "flash"
            } else if require_explicit_google_model {
                // Never emit `"inherit"` when cross-family independence was requested (e.g.
                // running Claude inside Antigravity and routing to Google as a cross-family alt).
                "pro"
            } else {
                // Never rewrite an unmapped Band-1 Google workhorse onto Band-0 `"inherit"`;
                // retain the explicit eligible non-native route instead.
                return None;
            }
        }
    };
    let (type_name, role_label) = match role {
        RoutingRole::Scout => ("research", "Codebase Scout"),
        RoutingRole::Researcher => ("research", "Primary-Source Researcher"),
        RoutingRole::Critic => ("research", "Fresh-Context Validator"),
        RoutingRole::Executor => ("self", "Implementation Worker"),
        RoutingRole::Verifier => ("self", "Live Surface Verifier"),
        RoutingRole::Architect => ("self", "Architecture Designer"),
        RoutingRole::Writer => ("self", "Technical Writer"),
        RoutingRole::Director => ("self", "Task Coordinator"),
        RoutingRole::Autonomous => ("self", "Autonomous Worker"),
    };
    Some((type_name, role_label, agy_model))
}

/// Pure-core recommendation engine applying the 4 routing laws over live clustered candidates,
/// filtering out unhealthy providers in active cooldown and adapting commands to the active harness.
pub fn recommend_route_with_context(
    cache: &ModelBandsCache,
    cfg: &ModelRoutingConfig,
    req: &RouteRequest,
    ctx: RouteContext<'_>,
) -> RouteRecommendation {
    let (axis, target_band, effective_role, signal_alt) = if let Some(sig) = &req.prompt_signals {
        derive_route_from_signals(sig, req)
    } else {
        let (ax, band, _) = axis_and_band_for_request(req);
        (ax, band, req.role, false)
    };
    let active_harness = ctx.active_harness.and_then(normalize_active_harness);
    let harness_camp = harness_camp_for_active(active_harness.as_deref()).map(str::to_string);
    let constraint_conflict = if req.need_alt && req.same_family {
        Some(
            "Conflicting routing constraints: --need-alt and --same-family are mutually exclusive.",
        )
    } else if req.any_family && req.same_family {
        Some(
            "Conflicting routing constraints: --any-family and --same-family are mutually exclusive.",
        )
    } else if req.any_family && req.need_alt {
        Some("Conflicting routing constraints: --any-family and --need-alt are mutually exclusive.")
    } else {
        None
    };
    if let Some(conflict_msg) = constraint_conflict {
        let current_family = req
            .current_model
            .as_deref()
            .map(infer_model_family)
            .filter(|f| f != "other")
            .or_else(|| {
                cfg.preferred_family
                    .as_deref()
                    .map(str::trim)
                    .filter(|f| !f.is_empty() && !f.eq_ignore_ascii_case("other"))
                    .map(str::to_string)
            });
        let health_warning = ctx.health.and_then(|h| h.health_warning.clone());
        let mut reasons = Vec::new();
        if let Some(ref warn) = health_warning {
            reasons.push(format!("WARNING: {warn}"));
        }
        reasons.push(conflict_msg.to_string());
        return RouteRecommendation {
            role: effective_role,
            task: req.task,
            axis,
            target_band,
            family_mode: "invalid-constraints".to_string(),
            achieved_cross_family: Some(false),
            current_family,
            recommended: None,
            alternatives: Vec::new(),
            openrouter_alternatives: Vec::new(),
            critic_panel: Vec::new(),
            cli: Some("unavailable".to_string()),
            cli_command: None,
            policy: RoutePolicy::from_config(cfg),
            prompt_signals: req.prompt_signals.clone(),
            reasons,
            skipped_unhealthy: Vec::new(),
            cooled_providers: Vec::new(),
            health_warning,
            active_harness,
            harness_camp,
            cache_advice: "Pass at most one of `--need-alt`, `--same-family`, or `--any-family`."
                .to_string(),
            cache_hit: ctx.cache_hit,
            stale_fallback: ctx.stale_fallback,
            cache_age_secs: (ctx.now_epoch_s - cache.fetched_at_epoch_s).max(0),
            sources_status: cache.sources_status.clone(),
        };
    }
    let normalized_cli_filter = req
        .cli_filter
        .as_deref()
        .map(normalize_provider_cli)
        .filter(|s| !s.is_empty());
    let is_antigravity = active_harness.as_deref() == Some("antigravity");
    let use_catalog_pool = ctx.catalog_pool && normalized_cli_filter.is_none();
    let now_unix = u64::try_from(ctx.now_epoch_s.max(0)).unwrap_or(0);
    let normalized_provider_filter = req
        .provider_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let provider_allows_agy = normalized_provider_filter
        .as_deref()
        .is_none_or(|p| matches!(p, "google" | "agy" | "antigravity" | "google-ai-ultra"));

    let agy_allowed = cfg.allows_cli("agy") && cfg.allows_family("google");
    let agy_cooldown = ctx.health.and_then(|h| h.active_cooldown("agy", now_unix));
    let agy_filter_matches = provider_allows_agy
        && (normalized_cli_filter.is_none() || normalized_cli_filter.as_deref() == Some("agy"));
    let agy_can_run = is_antigravity
        && !use_catalog_pool
        && agy_filter_matches
        && agy_allowed
        && agy_cooldown.is_none();

    let mut denied_clis: BTreeSet<String> = cache
        .detected_clis
        .iter()
        .filter(|cli| !cli.allowed || !cfg.allows_cli(&cli.name))
        .map(|cli| cli.name.clone())
        .collect();
    if is_antigravity && agy_filter_matches && !agy_allowed {
        denied_clis.insert("agy".to_string());
    }
    if use_catalog_pool && active_harness.as_deref() == Some("pi") && !cfg.allows_cli("pi") {
        denied_clis.insert("pi".to_string());
    }

    let pi_catalog_cooldown = if use_catalog_pool && active_harness.as_deref() == Some("pi") {
        ctx.health.and_then(|h| h.active_cooldown("pi", now_unix))
    } else {
        None
    };

    let mut candidates = if use_catalog_pool
        && active_harness.as_deref() == Some("pi")
        && (!cfg.allows_cli("pi") || pi_catalog_cooldown.is_some())
    {
        Vec::new()
    } else if use_catalog_pool {
        let mut pool =
            cluster_variants_into_bands(&cache.variants, &cache.detected_clis, cfg, axis, false);
        // Strictly enforce user `[model_routing]` family and model allowlists/denylists even in
        // catalog-pool mode (used by multi-provider harnesses like Pi Roam that intersect against
        // their own authenticated provider registry).
        pool.retain(|c| c.allowed);
        pool
    } else {
        cluster_variants_into_bands(&cache.variants, &cache.detected_clis, cfg, axis, true)
    };
    reprioritize_launch_options_for_harness(&mut candidates, active_harness.as_deref());
    // Mandatory cross-family independence (Critic, Security, stuck-loop escape, explicit
    // --need-alt, or System-1 independence signal) is NEVER silently disabled by --any-family.
    let trigger_alt = !req.same_family
        && (req.need_alt
            || signal_alt
            || matches!(effective_role, RoutingRole::Critic)
            || matches!(req.task, Some(RoutingTask::Security))
            || req.stuck_attempts >= 2);
    let requires_tools = role_requires_tools(
        effective_role,
        req.task,
        req.prompt_signals.as_ref(),
        ctx.require_tools,
    );
    let allow_system1_classifiers = target_band == ModelBand::Band3Micro
        && !requires_tools
        && !matches!(effective_role, RoutingRole::Critic)
        && !trigger_alt;

    if !allow_system1_classifiers {
        candidates.retain(|c| !c.sources.iter().any(|s| s == "system1-decisions"));
    }
    if let Some(ref target_cli) = normalized_cli_filter {
        for c in &mut candidates {
            c.available_via.retain(|opt| {
                opt.cli.eq_ignore_ascii_case(target_cli)
                    || (allow_system1_classifiers && opt.cli == "fireclick-decisions")
            });
        }
        candidates.retain(|c| {
            c.available_via
                .iter()
                .any(|opt| opt.cli.eq_ignore_ascii_case(target_cli))
                || (allow_system1_classifiers && c.sources.iter().any(|s| s == "system1-decisions"))
        });
    }
    if let Some(ref target_prov) = normalized_provider_filter {
        candidates = filter_banded_candidates_by_provider(
            candidates,
            Some(target_prov),
            use_catalog_pool,
            true,
            cfg,
        );
    }
    if requires_tools {
        for c in &mut candidates {
            if c.supports_tools == Some(false) {
                c.available_via.retain(|opt| {
                    !opt.provider
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case("openrouter"))
                });
                // Clear openrouter_id so downstream multi-provider plugins cannot reconstruct an
                // openrouter/<id> launch for an endpoint that lacks tool-calling support.
                c.openrouter_id = None;
            }
        }
        candidates.retain(|c| {
            if c.supports_tools != Some(false) {
                return true;
            }
            // `supports_tools == Some(false)` comes from OpenRouter metadata: strip OpenRouter
            // options and OpenRouter-only catalog entries while keeping direct non-OpenRouter
            // CLIs (such as native `grok` CLI for `grok-4-20-multi-agent`).
            if normalized_provider_filter.as_deref() == Some("openrouter") {
                return false;
            }
            if !c.available_via.is_empty() {
                return true;
            }
            use_catalog_pool && !c.sources.iter().all(|s| s == "openrouter")
        });
    }

    let mut reasons = Vec::new();
    let health_warning = ctx.health.and_then(|h| h.health_warning.clone());
    if let Some(ref warn) = health_warning {
        reasons.push(format!("WARNING: {warn}"));
    }
    let mut skipped_unhealthy: Vec<String> = Vec::new();
    let cooled_providers: Vec<String> = ctx.health.map_or_default(|h| {
        h.collect_cooled_providers_for_harness(
            active_harness.as_deref(),
            normalized_cli_filter.as_deref(),
            now_unix,
        )
    });
    if let Some(health) = ctx.health {
        let mut pruned_clis: BTreeMap<String, &ProviderCooldown> = BTreeMap::new();
        let active_cli_for_or = normalized_cli_filter
            .clone()
            .or_else(|| active_harness.as_deref().map(normalize_provider_cli));
        let global_openrouter_cd = health.active_cooldown("openrouter", now_unix);
        let scoped_openrouter_cd = active_cli_for_or
            .as_deref()
            .and_then(|c| health.active_launch_cooldown(c, Some("openrouter"), now_unix));
        // Clear catalog `openrouter_id` when OpenRouter is globally cooled OR when scoped to the
        // explicitly filtered CLI / catalog-pool harness (`pi-roam`), without dropping healthy
        // sibling CLIs (e.g. `opencode`) that still have working OpenRouter credentials.
        let clear_catalog_openrouter_id = global_openrouter_cd.is_some()
            || (scoped_openrouter_cd.is_some()
                && (normalized_cli_filter.is_some() || use_catalog_pool));
        for c in &mut candidates {
            c.available_via.retain(|opt| {
                if let Some(cd) =
                    health.active_launch_cooldown(&opt.cli, opt.provider.as_deref(), now_unix)
                {
                    pruned_clis.insert(cd.cli.clone(), cd);
                    false
                } else {
                    true
                }
            });
            if clear_catalog_openrouter_id && c.openrouter_id.is_some() {
                c.openrouter_id = None;
                if let Some(cd) = global_openrouter_cd.or(scoped_openrouter_cd) {
                    pruned_clis.entry(cd.cli.clone()).or_insert(cd);
                }
            }
        }
        if clear_catalog_openrouter_id {
            candidates.retain(|c| {
                if !c.available_via.is_empty() {
                    return true;
                }
                if normalized_provider_filter.as_deref() == Some("openrouter") {
                    return false;
                }
                use_catalog_pool && !c.sources.iter().all(|s| s == "openrouter")
            });
        } else if !use_catalog_pool {
            candidates.retain(|c| !c.available_via.is_empty());
        }
        if is_antigravity
            && agy_filter_matches
            && agy_allowed
            && let Some(cd) = agy_cooldown
        {
            pruned_clis.entry(cd.cli.clone()).or_insert(cd);
        }
        if let Some(cd) = pi_catalog_cooldown {
            pruned_clis.entry(cd.cli.clone()).or_insert(cd);
        }
        for (cli, cd) in pruned_clis {
            let rem = cd.expires_at_unix.saturating_sub(now_unix);
            let note = format!("{cli} ({}, {rem}s remaining)", cd.reason);
            skipped_unhealthy.push(note);
        }
        if !skipped_unhealthy.is_empty() {
            reasons.push(format!(
                "Skipped unhealthy providers in cooldown: {}.",
                skipped_unhealthy.join(", ")
            ));
        }
    }

    let current_model_trimmed = req
        .current_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let current_model_supplied = current_model_trimmed.is_some();
    let current_family = current_model_trimmed
        .map(infer_model_family)
        .filter(|f| f != "other")
        .or_else(|| {
            if (trigger_alt || req.same_family) && current_model_supplied {
                // Suppress `preferred_family` fallback whenever an explicit `--current-model`
                // failed to resolve under cross-family alt or strict `--same-family`, so neither
                // constraint can silently route against an unrelated preferred family.
                None
            } else {
                cfg.preferred_family
                    .as_deref()
                    .map(str::trim)
                    .filter(|f| !f.is_empty() && !f.eq_ignore_ascii_case("other"))
                    .map(str::to_string)
            }
        });
    let current_is_google = current_family
        .as_deref()
        .is_some_and(|f| f.eq_ignore_ascii_case("google"));

    // Non-Antigravity harnesses (`codex`, `claude-code`, `pi`, `grok`) cannot launch `agy`
    // headlessly; unless `--cli agy` was explicitly requested, exclude `agy` so real headless CLIs
    // win instead of emitting a non-executable hint.
    if !is_antigravity && active_harness.is_some() && normalized_cli_filter.is_none() {
        for c in &mut candidates {
            c.available_via
                .retain(|opt| !opt.cli.eq_ignore_ascii_case("agy"));
        }
        if !use_catalog_pool {
            candidates.retain(|c| !c.available_via.is_empty());
        }
    }

    // For external cross-family Critic routing inside Antigravity when current model is Google
    // (or unknown), exclude `agy` during primary external CLI selection so true cross-family CLIs
    // (`codex`, `claude`, `grok`, `pi`) win first.
    if is_antigravity
        && matches!(effective_role, RoutingRole::Critic)
        && normalized_cli_filter.is_none()
        && (current_is_google || current_family.is_none())
    {
        for c in &mut candidates {
            c.available_via
                .retain(|opt| !opt.cli.eq_ignore_ascii_case("agy"));
        }
        if !use_catalog_pool {
            candidates.retain(|c| !c.available_via.is_empty());
        }
    }

    // Inside Antigravity, any remaining `agy` critic launch option (e.g. via `--cli agy`) will
    // map onto a native `pro`/`flash` subagent; validate that native tier against `cfg` now so
    // native rewrites can never bypass `[model_routing]` model allow/deny rules.
    if is_antigravity && matches!(effective_role, RoutingRole::Critic) {
        for c in &mut candidates {
            let key = c.canonical_key.clone();
            c.available_via.retain(|opt| {
                if !opt.cli.eq_ignore_ascii_case("agy") {
                    return true;
                }
                let agy_model = if matches!(opt.effort.as_str(), "low" | "minimal" | "none") {
                    "flash"
                } else {
                    "pro"
                };
                cfg_allows_antigravity_native_model(cfg, agy_model, Some(&key))
            });
        }
        if !use_catalog_pool {
            candidates.retain(|c| !c.available_via.is_empty());
        }
    }

    let role_open_frontier = role_defaults_to_open_frontier(effective_role, target_band);
    let open_family_frontier = !req.same_family
        && !trigger_alt
        && (req.any_family
            || role_open_frontier
            || normalized_provider_filter
                .as_deref()
                .is_some_and(|p| p == "openrouter"));

    if matches!(effective_role, RoutingRole::Verifier) && target_band == ModelBand::Band1Workhorse {
        reasons.push(
            "Verifier role targets Band-1 Workhorse across the open Pareto frontier for fast deterministic test/surface checks (pass --same-family to pin to the parent family; use --role critic for Band-0 Apex cross-family review)."
                .to_string(),
        );
    }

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
    if trigger_alt {
        if req.any_family {
            reasons.push(
                "Note: enforcing mandatory cross-family independence despite --any-family (critic, security, and stuck-loop escapes require an independent family; pass --same-family only if you intentionally want same-family fallback)."
                    .to_string(),
            );
        }
        if req.stuck_attempts >= 2 {
            reasons.push(format!(
                "Stuck-loop escape triggered ({} failed attempts): requesting a cross-family alt model in a fresh context to break correlated priors.",
                req.stuck_attempts
            ));
        } else if matches!(effective_role, RoutingRole::Critic)
            || matches!(req.task, Some(RoutingTask::Security))
            || signal_alt
        {
            reasons.push(
                "Cross-family alt model requested for adversarial review/audit to eliminate self-preference bias and correlated blind spots."
                    .to_string(),
            );
        } else {
            reasons.push("Cross-family alt model explicitly requested (`--need-alt`).".to_string());
        }
    } else if open_family_frontier {
        if let Some(ref prov) = normalized_provider_filter {
            reasons.push(format!(
                "Ranking the full cross-family Pareto frontier on provider `{prov}` (pass `--same-family` to stay within the current family)."
            ));
        } else if req.any_family {
            reasons.push(
                "Ranking the full cross-family Pareto frontier (`--any-family`) across all allowed providers and families."
                    .to_string(),
            );
        } else {
            reasons.push(format!(
                "Ranking the open Pareto frontier across all available allowed models (including fast/cheap open models) for bounded role `{}` — no opt-in required (pass `--same-family` to restrict to the parent family).",
                effective_role.as_str()
            ));
        }
    } else {
        reasons.push(
            "Staying in-family (or highest Pareto workhorse) for warm top-level trajectory coherence and KV-cache locality."
                .to_string(),
        );
    }

    let hard_need_alt = req.need_alt && !req.same_family;
    let unresolvable_alt_parent = trigger_alt && current_model_supplied && current_family.is_none();
    let unresolvable_same_family = req.same_family && current_family.is_none();
    // Implicit `role_open_frontier` (without explicit `--any-family`, explicit `--provider <p>`,
    // or an explicit single-vendor `--cli` like `claude`/`codex`/`grok`/`agy`) enforces
    // `auto_cheap_cap_per_1m` (plus its 8x per-dimension ceiling) on all cross-family candidates
    // and when the parent family is unknown, failing closed if nothing qualifies so
    // `auto_cheap_cap_per_1m = 0.0` never silently leaks into expensive cross-family models.
    // (In Pi / Pi Roam plugins, already-paid parents may still fall back to models <= 1.05x
    // parent cost, whereas $0-marginal subscription and unknown parents strictly obey the cap.)
    let explicit_single_vendor_cli = normalized_cli_filter
        .as_deref()
        .is_some_and(|c| matches!(c, "claude" | "codex" | "grok" | "agy"));
    let cap_gated_role_open_frontier = open_family_frontier
        && !req.any_family
        && normalized_provider_filter.is_none()
        && !explicit_single_vendor_cli;
    let matches_family = |c: &BandedCandidate| -> bool {
        if unresolvable_alt_parent || unresolvable_same_family {
            return false;
        }
        if hard_need_alt {
            match current_family.as_deref() {
                Some(cf) => {
                    !c.family.eq_ignore_ascii_case("other") && !c.family.eq_ignore_ascii_case(cf)
                }
                None => false, // Fail CLOSED: cannot prove cross-family without a known current family!
            }
        } else if open_family_frontier {
            if cap_gated_role_open_frontier {
                match current_family.as_deref() {
                    Some(cf) => {
                        c.family.eq_ignore_ascii_case(cf)
                            || candidate_within_auto_cheap_cap(c, cfg.auto_cheap_cap_per_1m)
                    }
                    None => candidate_within_auto_cheap_cap(c, cfg.auto_cheap_cap_per_1m),
                }
            } else {
                true
            }
        } else {
            match (&current_family, trigger_alt) {
                (Some(cf), true) => {
                    !c.family.eq_ignore_ascii_case("other") && !c.family.eq_ignore_ascii_case(cf)
                }
                (Some(cf), false) => c.family.eq_ignore_ascii_case(cf),
                (None, _) => true,
            }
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
            let band_dist = |band: ModelBand| -> i32 { (ord(band) - ord(target_band)).abs() };
            let is_sys1 = |c: &BandedCandidate| c.sources.iter().any(|s| s == "system1-decisions");
            let cost_first_role = matches!(
                target_band,
                ModelBand::Band2Scout | ModelBand::Band1Workhorse
            ) && matches!(
                effective_role,
                RoutingRole::Executor | RoutingRole::Scout | RoutingRole::Verifier
            );
            // For cost-minimizing bounded roles (`Scout`, `Verifier`, `Executor`), any model AT OR
            // ABOVE the target competence band satisfies the quality floor (distance 0), so a
            // higher-scoring model that is ALSO cheaper & faster (e.g. a Band-1 ultra-cheap open
            // model on a Band-2 Scout route) is never penalized for exceeding the band floor.
            let rank_band_dist = |band: ModelBand| -> i32 {
                if cost_first_role {
                    (ord(band) - ord(target_band)).max(0)
                } else {
                    band_dist(band)
                }
            };
            rank_band_dist(a.band)
                .cmp(&rank_band_dist(b.band))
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
                        // For executors, verifiers, and scouts meeting the competence floor,
                        // optimize speed-adjusted cost first.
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
        if unresolvable_alt_parent {
            reasons.push(format!(
                "Refusing fail-open cross-family selection: supplied --current-model '{}' could not be positively resolved (unknown or contradictory model family), so cross-family independence cannot be verified. Pass a canonical --current-model (e.g. anthropic/claude-opus-5-6 or google/gemini-4-neon).",
                current_model_trimmed.unwrap_or("")
            ));
            Vec::new()
        } else if req.same_family {
            if let Some(cf) = current_family.as_deref() {
                reasons.push(format!(
                    "Hard --same-family constraint: refusing cross-family fallback because no eligible model in family `{cf}` is available under current --cli/--provider/allowlist/health constraints."
                ));
            } else {
                reasons.push(
                    "Hard --same-family constraint: current model family could not be positively resolved; refusing fail-open cross-family selection. Pass a canonical --current-model or configure preferred_family."
                        .to_string(),
                );
            }
            Vec::new()
        } else if hard_need_alt {
            if let Some(cf) = current_family.as_deref() {
                if candidates.is_empty() {
                    reasons.push(format!(
                        "Hard --need-alt constraint: no eligible cross-family model outside `{cf}` is available on healthy installed CLIs."
                    ));
                } else {
                    reasons.push(format!(
                        "Hard --need-alt constraint: refusing same-family `{cf}` fallback because no cross-family model outside `{cf}` is eligible under current --cli/allowlist/health constraints."
                    ));
                }
            } else {
                reasons.push(
                    "Hard --need-alt constraint: current model family could not be positively resolved; refusing fail-open selection. Pass a canonical --current-model or configure preferred_family."
                        .to_string(),
                );
            }
            Vec::new()
        } else if cap_gated_role_open_frontier {
            if let Some(cf) = current_family.as_deref() {
                reasons.push(format!(
                    "Cap-gated open-frontier routing: no in-family `{cf}` model or cross-family model within `auto_cheap_cap_per_1m` (${:.3}/1M) is available under current constraints; pass `--any-family` or raise `[model_routing].auto_cheap_cap_per_1m` to allow costlier cross-family models.",
                    cfg.auto_cheap_cap_per_1m
                ));
            } else {
                reasons.push(format!(
                    "Cap-gated open-frontier routing: no model within `auto_cheap_cap_per_1m` (${:.3}/1M) is available and current family is unknown; pass `--current-model`, `--any-family`, or raise `[model_routing].auto_cheap_cap_per_1m`.",
                    cfg.auto_cheap_cap_per_1m
                ));
            }
            Vec::new()
        } else {
            if trigger_alt && !candidates.is_empty() {
                reasons.push(
                    "No allowed cross-family model available on healthy installed CLIs; falling back to best available allowed model."
                        .to_string(),
                );
            }
            rank_pool(candidates.clone())
        }
    } else {
        rank_pool(filtered)
    };

    let mut recommended = ranked.first().cloned();
    let mut alternatives: Vec<BandedCandidate> = ranked.into_iter().skip(1).take(12).collect();

    // Compute up to 3 distinct top OpenRouter Pareto alternatives in the target band (when not
    // already filtered to `--provider openrouter` or `--same-family`, and when OpenRouter models
    // are not already surfaced in `recommended` or top displayed `alternatives` under open-frontier
    // routing), respecting tool capability, `[model_routing]` policies, cooldowns, and cross-family
    // independence when `trigger_alt` holds.
    let primary_already_has_openrouter = open_family_frontier
        && recommended
            .iter()
            .chain(alternatives.iter().take(3))
            .any(|c| {
                c.available_via.iter().any(|o| {
                    o.provider
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case("openrouter"))
                })
            });
    let mut openrouter_alternatives: Vec<BandedCandidate> = if !req.same_family
        && normalized_provider_filter.is_none()
        && !primary_already_has_openrouter
        && (!trigger_alt || current_family.is_some())
    {
        let mut excluded_keys: BTreeSet<String> = BTreeSet::new();
        if let Some(ref rec) = recommended {
            excluded_keys.insert(rec.canonical_key.clone());
        }
        for alt in &alternatives {
            excluded_keys.insert(alt.canonical_key.clone());
        }
        let band_ord = |x: ModelBand| -> i32 {
            match x {
                ModelBand::Band0Apex => 0,
                ModelBand::Band1Workhorse => 1,
                ModelBand::Band2Scout => 2,
                ModelBand::Band3Micro => 3,
                ModelBand::UnscoredNew => 4,
                ModelBand::BelowFloor => 5,
            }
        };
        let or_pool: Vec<BandedCandidate> = filter_banded_candidates_by_provider(
            candidates.clone(),
            Some("openrouter"),
            use_catalog_pool,
            true,
            cfg,
        )
        .into_iter()
        .filter(|c| {
            let band_ok = if matches!(
                effective_role,
                RoutingRole::Scout | RoutingRole::Verifier | RoutingRole::Executor
            ) && matches!(
                target_band,
                ModelBand::Band1Workhorse | ModelBand::Band2Scout
            ) {
                band_ord(c.band) <= band_ord(target_band)
            } else {
                c.band == target_band
            };
            band_ok
                && c.pareto_optimal
                && (!requires_tools || c.supports_tools != Some(false))
                && !c.sources.iter().any(|s| s == "system1-decisions")
                && !excluded_keys.contains(&c.canonical_key)
                && (!cap_gated_role_open_frontier || matches_family(c))
                && (!trigger_alt
                    || current_family.as_deref().is_some_and(|cf| {
                        !c.family.eq_ignore_ascii_case("other")
                            && !c.family.eq_ignore_ascii_case(cf)
                    }))
        })
        .collect();
        let mut seen_canon = BTreeSet::new();
        rank_pool(or_pool)
            .into_iter()
            .filter(|c| seen_canon.insert(c.canonical_key.clone()))
            .take(3)
            .collect()
    } else {
        Vec::new()
    };

    if matches!(effective_role, RoutingRole::Critic) {
        if let Some(ref mut rec) = recommended {
            for opt in &mut rec.available_via {
                opt.command_hint = build_critic_cli_command_for_harness(
                    &opt.cli,
                    &opt.model_arg,
                    &opt.effort,
                    active_harness.as_deref(),
                );
            }
        }
        for alt in &mut alternatives {
            for opt in &mut alt.available_via {
                opt.command_hint = build_critic_cli_command_for_harness(
                    &opt.cli,
                    &opt.model_arg,
                    &opt.effort,
                    active_harness.as_deref(),
                );
            }
        }
        for alt in &mut openrouter_alternatives {
            for opt in &mut alt.available_via {
                opt.command_hint = build_critic_cli_command_for_harness(
                    &opt.cli,
                    &opt.model_arg,
                    &opt.effort,
                    active_harness.as_deref(),
                );
            }
        }
    }

    let is_sys1_rec = recommended
        .as_ref()
        .is_some_and(|r| r.sources.iter().any(|s| s == "system1-decisions"));

    let mut cli_command = recommended
        .as_ref()
        .and_then(|r| r.available_via.first())
        .map(|opt| opt.command_hint.clone());

    if !is_antigravity
        && recommended
            .as_ref()
            .and_then(|r| r.available_via.first())
            .is_some_and(|opt| opt.cli.eq_ignore_ascii_case("agy"))
    {
        reasons.push(
            "Active harness is not Antigravity: `agy` has no headless non-interactive CLI exec and cannot launch `invoke_subagent`; omit `--cli agy` or select a headless CLI (`codex`, `claude`, `pi`, `grok`)."
                .to_string(),
        );
    }

    let native_google_satisfies_alt =
        (!trigger_alt || !current_is_google) && (!req.same_family || current_is_google);
    if agy_can_run && !is_sys1_rec {
        if let Some(ref mut rec) = recommended {
            // Only rewrite to native Antigravity `invoke_subagent` when the winning candidate is
            // actually Google/Antigravity family, satisfies cross-family independence if requested,
            // AND passes `cfg` allow/deny validation for both canonical model and substituted tier.
            if rec.family.eq_ignore_ascii_case("google")
                && native_google_satisfies_alt
                && let Some((type_name, role_label, agy_model)) = antigravity_subagent_spec(
                    effective_role,
                    target_band,
                    trigger_alt,
                    Some(rec.canonical_key.as_str()),
                    Some(rec.effort.as_str()),
                )
            {
                if cfg_allows_antigravity_native_model(cfg, agy_model, Some(&rec.canonical_key)) {
                    let agy_effort = if matches!(agy_model, "flash" | "flash_lite") {
                        "low".to_string()
                    } else if !rec.effort.is_empty() && rec.effort != "default" {
                        rec.effort.clone()
                    } else {
                        "high".to_string()
                    };
                    let agy_cmd = if matches!(effective_role, RoutingRole::Critic) {
                        build_critic_cli_command_for_harness(
                            "agy",
                            agy_model,
                            &agy_effort,
                            active_harness.as_deref(),
                        )
                    } else {
                        format!(
                            "invoke_subagent(TypeName=\"{type_name}\", Role=\"{role_label}\", Model=\"{agy_model}\", Prompt=\"<task>\")"
                        )
                    };
                    let agy_opt = CliLaunchOption {
                        cli: "agy".to_string(),
                        model_arg: agy_model.to_string(),
                        effort: agy_effort,
                        command_hint: agy_cmd.clone(),
                        provider: Some("google".to_string()),
                    };
                    rec.available_via
                        .retain(|opt| !opt.cli.eq_ignore_ascii_case("agy"));
                    rec.available_via.insert(0, agy_opt);
                    cli_command = Some(agy_cmd);
                    reasons.push(format!(
                        "Active harness is Antigravity: preferring native invoke_subagent (TypeName=\"{type_name}\", Model=\"{agy_model}\") over external CLI subprocesses for Google-family delegation."
                    ));
                } else {
                    reasons.push(format!(
                        "Skipped native Antigravity invoke_subagent (Model=\"{agy_model}\") for {}: disallowed by `[model_routing]` model allow/deny rules.",
                        rec.canonical_key
                    ));
                }
            }
        } else if matches!(effective_role, RoutingRole::Critic)
            && !req.same_family
            && !unresolvable_alt_parent
            && (!hard_need_alt || (current_family.is_some() && !current_is_google))
            && cfg_allows_antigravity_native_model(cfg, "pro", None)
        {
            // All external cross-family CLIs are unavailable/cooling while native `agy` IS
            // allowed and healthy and either `--need-alt` was not strictly demanded or Google
            // itself is cross-family relative to `current_model`.
            let agy_critic_cmd = build_critic_cli_command_for_harness(
                "agy",
                "pro",
                "high",
                active_harness.as_deref(),
            );
            let agy_opt = CliLaunchOption {
                cli: "agy".to_string(),
                model_arg: "pro".to_string(),
                effort: "high".to_string(),
                command_hint: agy_critic_cmd.clone(),
                provider: Some("google".to_string()),
            };
            recommended = Some(BandedCandidate {
                canonical_key: "antigravity-pro".to_string(),
                display_name: "Antigravity Fresh-Context Validator (pro)".to_string(),
                family: "google".to_string(),
                effort: "high".to_string(),
                axis,
                score: None,
                effective_cost_per_1m: None,
                max_dimension_cost_per_1m: None,
                speed_tok_s: None,
                band: antigravity_native_model_band("pro", target_band),
                pareto_optimal: true,
                dominated_by: None,
                allowed: true,
                available_via: vec![agy_opt],
                created_epoch_s: None,
                sources: vec!["antigravity-native".to_string()],
                openrouter_id: None,
                supports_tools: Some(true),
            });
            cli_command = Some(agy_critic_cmd);
            reasons.push(
                "All external cross-family CLIs are unavailable or in cooldown; falling back to a fresh-context Antigravity subagent (invoke_subagent Model=\"pro\")."
                    .to_string(),
            );
        } else if !matches!(effective_role, RoutingRole::Critic)
            && !unresolvable_alt_parent
            && native_google_satisfies_alt
            && (!hard_need_alt || current_family.is_some())
            && let Some((type_name, role_label, agy_model)) =
                antigravity_subagent_spec(effective_role, target_band, trigger_alt, None, None)
            && cfg_allows_antigravity_native_model(cfg, agy_model, None)
        {
            let agy_cmd = format!(
                "invoke_subagent(TypeName=\"{type_name}\", Role=\"{role_label}\", Model=\"{agy_model}\", Prompt=\"<task>\")"
            );
            let agy_opt = CliLaunchOption {
                cli: "agy".to_string(),
                model_arg: agy_model.to_string(),
                effort: if matches!(agy_model, "flash" | "flash_lite") {
                    "low".to_string()
                } else {
                    "high".to_string()
                },
                command_hint: agy_cmd.clone(),
                provider: Some("google".to_string()),
            };
            let effective_band = antigravity_native_model_band(agy_model, target_band);
            recommended = Some(BandedCandidate {
                canonical_key: format!("antigravity-{}", normalize_model_key(agy_model)),
                display_name: format!("Antigravity Native Subagent ({agy_model})"),
                family: "google".to_string(),
                effort: agy_opt.effort.clone(),
                axis,
                score: None,
                effective_cost_per_1m: None,
                max_dimension_cost_per_1m: None,
                speed_tok_s: None,
                band: effective_band,
                pareto_optimal: true,
                dominated_by: None,
                allowed: true,
                available_via: vec![agy_opt],
                created_epoch_s: None,
                sources: vec!["antigravity-native".to_string()],
                openrouter_id: None,
                supports_tools: Some(true),
            });
            cli_command = Some(agy_cmd);
            reasons.push(format!(
                "Active harness is Antigravity and `agy` is allowed and healthy: using native invoke_subagent (TypeName=\"{type_name}\", Model=\"{agy_model}\")."
            ));
        }
    } else if is_antigravity && agy_filter_matches && !is_sys1_rec {
        if !agy_allowed {
            reasons.push(
                "Native Antigravity (`agy` / Google family) subagent is disallowed by `[model_routing]` config; keeping eligible external CLI or returning unavailable."
                    .to_string(),
            );
        } else if agy_cooldown.is_some() {
            reasons.push(
                "Native Antigravity (`agy`) is in active provider cooldown; skipping native invoke_subagent."
                    .to_string(),
            );
        }
    }

    let (family_mode, achieved_cross_family) = if trigger_alt {
        match (&current_family, &recommended) {
            (Some(cf), Some(rec)) => {
                if rec.family.eq_ignore_ascii_case(cf) || rec.family.eq_ignore_ascii_case("other") {
                    reasons.push(format!(
                        "WARNING: cross-family independence was NOT achieved — selected {} ({}) cannot be proven cross-family relative to current_model ({}); remove restrictive --cli/allowlist filters or wait for unhealthy cross-family providers to recover.",
                        rec.display_name, rec.family, cf
                    ));
                    ("same-family-fallback".to_string(), Some(false))
                } else {
                    ("cross-family-alt".to_string(), Some(true))
                }
            }
            (_, None) => ("cross-family-unavailable".to_string(), Some(false)),
            (None, Some(_)) => {
                reasons.push(
                    "WARNING: No --current-model was supplied (and no preferred_family is configured); cross-family independence is UNVERIFIED. Pass --current-model <model> to enforce strict cross-family selection."
                        .to_string(),
                );
                ("unverified-parent-family".to_string(), Some(false))
            }
        }
    } else if open_family_frontier {
        let mode = if normalized_provider_filter.is_some() {
            "provider-frontier".to_string()
        } else if req.any_family {
            "any-family".to_string()
        } else if cap_gated_role_open_frontier && recommended.is_none() {
            "open-frontier-unavailable".to_string()
        } else {
            "open-frontier".to_string()
        };
        (mode, None)
    } else if req.same_family && recommended.is_none() {
        ("same-family-unavailable".to_string(), None)
    } else {
        ("in-family".to_string(), None)
    };

    // Build a ready-to-run multi-family critic ensemble panel (Band-0/1 cross-family primary lead
    // + up to 2 distinct-family ultra-cheap open fast-screen critics within `auto_cheap_cap_per_1m`
    // and its 8x per-dimension ceiling) ONLY when a verified cross-family primary exists and the
    // parent family is known. Always format primary panel commands as read-only critic commands
    // (including when invoked via `--task security`).
    let mut critic_panel: Vec<CriticPanelMember> = Vec::new();
    if (matches!(effective_role, RoutingRole::Critic)
        || matches!(req.task, Some(RoutingTask::Security)))
        && !req.same_family
        && !unresolvable_alt_parent
        && current_family.is_some()
        && achieved_cross_family == Some(true)
        && let Some(ref rec) = recommended
        && (!rec.available_via.is_empty() || use_catalog_pool)
    {
        let mut used_families: BTreeSet<String> = BTreeSet::new();
        if let Some(ref cf) = current_family {
            used_families.insert(cf.to_ascii_lowercase());
        }
        let mut used_keys: BTreeSet<String> = BTreeSet::new();
        used_families.insert(rec.family.to_ascii_lowercase());
        used_keys.insert(rec.canonical_key.clone());
        let mut primary_cand = rec.clone();
        primary_cand.available_via.retain(|opt| {
            if opt.cli.eq_ignore_ascii_case("agy")
                && active_harness.as_deref() == Some("antigravity")
            {
                let agy_tier = if matches!(opt.effort.as_str(), "low" | "minimal" | "none") {
                    "flash"
                } else {
                    "pro"
                };
                cfg_allows_antigravity_native_model(
                    cfg,
                    agy_tier,
                    Some(&primary_cand.canonical_key),
                )
            } else {
                true
            }
        });
        if !primary_cand.available_via.is_empty() || use_catalog_pool {
            for opt in &mut primary_cand.available_via {
                opt.command_hint = build_critic_cli_command_for_harness(
                    &opt.cli,
                    &opt.model_arg,
                    &opt.effort,
                    active_harness.as_deref(),
                );
            }
            let primary_cli = primary_cand.available_via.first().map(|o| o.cli.clone());
            let primary_cmd = primary_cand
                .available_via
                .first()
                .map(|o| o.command_hint.clone());
            critic_panel.push(CriticPanelMember {
                panel_role: "primary".to_string(),
                candidate: primary_cand,
                cli: primary_cli,
                cli_command: primary_cmd,
            });

            let cheap_cap = cfg.auto_cheap_cap_per_1m.max(0.0);
            let mut cheap_pool: Vec<BandedCandidate> = candidates
                .iter()
                .filter_map(|c| {
                    if !(matches!(
                        c.band,
                        ModelBand::Band0Apex | ModelBand::Band1Workhorse | ModelBand::Band2Scout
                    ) && c.pareto_optimal
                        && !c.sources.iter().any(|s| s == "system1-decisions")
                        && (!requires_tools || c.supports_tools != Some(false))
                        && !c.family.eq_ignore_ascii_case("other")
                        && !used_families.contains(&c.family.to_ascii_lowercase())
                        && !used_keys.contains(&c.canonical_key)
                        && candidate_within_auto_cheap_cap(c, cheap_cap))
                    {
                        return None;
                    }
                    // Exclude `agy` launches from cheap fast-screen panel members so high-effort
                    // cheap models can never silently escalate to Band-0 Antigravity `Model="pro"`
                    // or bypass `denied_models` for `agy/pro`.
                    let mut cloned = c.clone();
                    cloned
                        .available_via
                        .retain(|opt| !opt.cli.eq_ignore_ascii_case("agy"));
                    if cloned.available_via.is_empty() {
                        return None;
                    }
                    Some(cloned)
                })
                .collect();
            // Within the already-enforced `auto_cheap_cap_per_1m` ceiling, rank cheap-fast-screen
            // critics by quality score descending first (tie-breaking on cost/speed) so adversarial
            // review picks the highest-capability ultra-cheap companion per family (e.g. Band-1
            // DeepSeek V4.1 Flash at 80.3 / $0.094 ahead of a weaker 71.3 / $0.079 variant).
            cheap_pool.sort_by(|a, b| {
                b.score
                    .unwrap_or(-1.0)
                    .total_cmp(&a.score.unwrap_or(-1.0))
                    .then_with(|| {
                        cost_speed_rank(a.effective_cost_per_1m, a.speed_tok_s)
                            .total_cmp(&cost_speed_rank(b.effective_cost_per_1m, b.speed_tok_s))
                    })
            });
            let mut cheap_added = 0usize;
            for mut c in cheap_pool {
                if cheap_added >= 2 {
                    break;
                }
                let fam_low = c.family.to_ascii_lowercase();
                if !used_families.insert(fam_low) || !used_keys.insert(c.canonical_key.clone()) {
                    continue;
                }
                for opt in &mut c.available_via {
                    opt.command_hint = build_critic_cli_command_for_harness(
                        &opt.cli,
                        &opt.model_arg,
                        &opt.effort,
                        active_harness.as_deref(),
                    );
                }
                let member_cli = c.available_via.first().map(|o| o.cli.clone());
                let member_cmd = c.available_via.first().map(|o| o.command_hint.clone());
                critic_panel.push(CriticPanelMember {
                    panel_role: "cheap-fast-screen".to_string(),
                    candidate: c,
                    cli: member_cli,
                    cli_command: member_cmd,
                });
                cheap_added += 1;
            }
        }
    }

    let cli = if let Some(ref rec) = recommended {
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
        rec.available_via.first().map(|opt| opt.cli.clone())
    } else {
        cli_command = None;
        let mut details = Vec::new();
        if !skipped_unhealthy.is_empty() {
            details.push(format!("cooling: {}", skipped_unhealthy.join(", ")));
        }
        if !denied_clis.is_empty() {
            let denied_list: Vec<&str> = denied_clis.iter().map(String::as_str).collect();
            details.push(format!("denied by config: {}", denied_list.join(", ")));
        }
        if let Some(ref cli_name) = req.cli_filter {
            details.push(format!("--cli filter: {cli_name}"));
        }
        if let Some(ref prov_name) = normalized_provider_filter {
            details.push(format!("--provider filter: {prov_name}"));
        }
        if req.need_alt && current_is_google && is_antigravity {
            details.push(
                "native Antigravity (`google`) cannot satisfy --need-alt while current_model is Google"
                    .to_string(),
            );
        }
        let detail_suffix = if details.is_empty() {
            String::new()
        } else {
            format!(" ({})", details.join("; "))
        };
        reasons.push(format!(
            "Unavailable: no eligible allowed models on healthy installed CLIs{detail_suffix}; inspect `fireclick models health`, `fireclick models available`, and `[model_routing]` in ~/.agents/fireclick/config.toml."
        ));
        Some("unavailable".to_string())
    };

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
        achieved_cross_family,
        current_family,
        recommended,
        alternatives,
        openrouter_alternatives,
        critic_panel,
        cli,
        cli_command,
        policy: RoutePolicy::from_config(cfg),
        prompt_signals: req.prompt_signals.clone(),
        reasons,
        skipped_unhealthy,
        cooled_providers,
        health_warning,
        active_harness,
        harness_camp,
        cache_advice,
        cache_hit: ctx.cache_hit,
        stale_fallback: ctx.stale_fallback,
        cache_age_secs: (ctx.now_epoch_s - cache.fetched_at_epoch_s).max(0),
        sources_status: cache.sources_status.clone(),
    }
}

/// Convenience wrapper applying provider-health cooldowns and active-harness awareness.
pub fn recommend_route_with_health(
    cache: &ModelBandsCache,
    cfg: &ModelRoutingConfig,
    req: &RouteRequest,
    health: Option<&ProviderHealthState>,
    active_harness: Option<&str>,
    now_unix: u64,
) -> RouteRecommendation {
    recommend_route_with_context(
        cache,
        cfg,
        req,
        RouteContext {
            health,
            active_harness,
            cache_hit: true,
            stale_fallback: false,
            now_epoch_s: i64::try_from(now_unix).unwrap_or(i64::MAX),
            catalog_pool: false,
            require_tools: false,
        },
    )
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
    recommend_route_with_context(
        cache,
        cfg,
        req,
        RouteContext {
            health: None,
            active_harness: None,
            cache_hit,
            stale_fallback,
            now_epoch_s,
            catalog_pool: false,
            require_tools: false,
        },
    )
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

fn sanitize_cached_clis_for_live_env(
    cached: &mut ModelBandsCache,
    cfg: &ModelRoutingConfig,
    fast_clis: &[DetectedCli],
    now_epoch_s: i64,
) {
    // Drop local CLIs no longer installed at the cached binary path/mtime on live PATH.
    cached.detected_clis.retain(|c| {
        c.name == "fireclick-decisions"
            || fast_clis.iter().any(|live| {
                live.name == c.name
                    && live.binary_path == c.binary_path
                    && live.binary_mtime_secs == c.binary_mtime_secs
            })
    });
    for c in &mut cached.detected_clis {
        c.allowed = cfg.allows_cli(&c.name);
        // Expire stale preserved subprocess inventory once its recorded origin exceeds 24h.
        if let Some(origin_epoch) = parse_preserved_origin_epoch(&c.discovery_source)
            && (now_epoch_s < origin_epoch
                || now_epoch_s - origin_epoch > MAX_PRESERVED_CLI_CACHE_AGE_SECS)
        {
            c.models.clear();
        }
    }
}

fn read_validated_model_bands_cache(cache_path: &Path) -> Option<ModelBandsCache> {
    let raw = fs::read_to_string(cache_path).ok()?;
    let cached = serde_json::from_str::<ModelBandsCache>(&raw).ok()?;
    (cached.schema_version == MODEL_BANDS_CACHE_SCHEMA_VERSION).then_some(cached)
}

/// Pure-core cache-only reader using caller-supplied `fast_clis` (used directly by
/// `load_cached_model_bands` with live PATH probes and by hermetic unit tests).
pub fn load_cached_model_bands_with_live_clis(
    config: &ResolvedConfig,
    home: &FireclickHome,
    fast_clis: &[DetectedCli],
    now_s: i64,
) -> (ModelBandsCache, bool, bool) {
    let cfg = &config.model_routing;
    let aa_source_sig = aa_key_source_signature(config, home);
    let fingerprint = compute_config_fingerprint(cfg, fast_clis, &aa_source_sig);
    let cache_path = model_bands_cache_path(home);
    if let Some(mut cached) = read_validated_model_bands_cache(&cache_path) {
        let fresh = is_cache_fresh(&cached, &fingerprint, cfg.cache_ttl_secs, now_s);
        sanitize_cached_clis_for_live_env(&mut cached, cfg, fast_clis, now_s);
        return (cached, fresh, !fresh);
    }

    let mut sources_status = BTreeMap::new();
    sources_status.insert(
        "cache".to_string(),
        "missing (run `fireclick models sync`)".to_string(),
    );
    (
        ModelBandsCache {
            schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
            fetched_at_epoch_s: 0,
            cache_ttl_secs: cfg.cache_ttl_secs,
            config_fingerprint: String::new(),
            sources_status,
            detected_clis: Vec::new(),
            variants: Vec::new(),
        },
        false,
        true,
    )
}

/// Zero-network, zero-subprocess loader reading only the local `model-bands.json` cache.
/// Validates provenance against the live config/PATH fingerprint via shared `is_cache_fresh`,
/// drops CLIs no longer present on `PATH`, expires stale preserved CLI inventory, and re-applies
/// current CLI allowlists.
pub fn load_cached_model_bands(
    config: &ResolvedConfig,
    home: &FireclickHome,
) -> (ModelBandsCache, bool, bool) {
    let fast_clis = discover_local_clis(&config.model_routing, false);
    let now_s = jiff::Timestamp::now().as_second();
    load_cached_model_bands_with_live_clis(config, home, &fast_clis, now_s)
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

    let existing_cache = read_validated_model_bands_cache(&cache_path);

    if !force_refresh
        && let Some(ref cached) = existing_cache
        && is_cache_fresh(cached, &fingerprint, cfg.cache_ttl_secs, now_s)
    {
        let mut warm = cached.clone();
        sanitize_cached_clis_for_live_env(&mut warm, cfg, &fast_clis, now_s);
        return Ok((warm, true, false));
    }

    // Acquire cross-process advisory lock before refreshing the cache to avoid thundering-herd
    // network/CLI refreshes and torn cache writes. Double-check freshness after acquiring the lock.
    with_model_bands_lock(home, || {
        let now_s = jiff::Timestamp::now().as_second();
        let existing_cache = read_validated_model_bands_cache(&cache_path);
        if !force_refresh
            && let Some(ref cached) = existing_cache
            && is_cache_fresh(cached, &fingerprint, cfg.cache_ttl_secs, now_s)
        {
            let mut warm = cached.clone();
            sanitize_cached_clis_for_live_env(&mut warm, cfg, &fast_clis, now_s);
            return Ok((warm, true, false));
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
        let (mut detected_clis, failed_probes) = discover_local_clis_with_failures(cfg, true);
        preserve_prior_cli_models_on_probe_failure(
            &mut detected_clis,
            &failed_probes,
            existing_cache.as_ref(),
            now_s,
        );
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
            // Apply the same live PATH intersection, preserved-origin expiry, and CLI allowlist
            // sanitization as `load_cached_model_bands` on stale network fallback.
            sanitize_cached_clis_for_live_env(&mut stale, cfg, &fast_clis, now_s);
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
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = MODEL_BANDS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path =
            cache_path.with_extension(format!("json.tmp.{}.{nanos}.{seq}", std::process::id()));
        if let Ok(serialized) = serde_json::to_string_pretty(&cache) {
            let write_ok = fs::File::create(&tmp_path)
                .and_then(|mut f| {
                    f.write_all(serialized.as_bytes())?;
                    f.sync_all()
                })
                .is_ok();
            if write_ok {
                if fs::rename(&tmp_path, &cache_path).is_err() {
                    let _ = fs::remove_file(&tmp_path);
                }
            } else {
                let _ = fs::remove_file(&tmp_path);
            }
        }

        Ok((cache, false, false))
    })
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
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.05),
            context_length: Some(262_144),
            created_epoch_s: None,
            supported_efforts: vec!["0-tok".to_string()],
            sources: vec!["system1-decisions".to_string()],
            openrouter_id: None,
            supports_tools: Some(false),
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
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.05),
            context_length: Some(128_000),
            created_epoch_s: None,
            supported_efforts: vec!["0-tok".to_string()],
            sources: vec!["system1-decisions".to_string()],
            openrouter_id: Some("typesafe/jev-1.14".to_string()),
            supports_tools: Some(false),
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
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.0),
            context_length: Some(4_096),
            created_epoch_s: None,
            supported_efforts: vec!["local".to_string()],
            sources: vec!["system1-decisions".to_string()],
            openrouter_id: None,
            supports_tools: Some(false),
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
            let mut cli_labels: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
            for o in &c.available_via {
                let entry = cli_labels.entry(o.cli.as_str()).or_insert((false, false));
                if o.provider
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case("openrouter"))
                {
                    entry.1 = true;
                } else {
                    entry.0 = true;
                }
            }
            let clis: Vec<String> = cli_labels
                .into_iter()
                .map(
                    |(cli_name, (has_direct, has_or))| match (has_direct, has_or) {
                        (false, true) => format!("{cli_name}(or)"),
                        (true, true) => format!("{cli_name}+or"),
                        _ => cli_name.to_string(),
                    },
                )
                .collect();
            let clis_txt = if clis.is_empty() {
                c.openrouter_id
                    .as_deref()
                    .map_or_else(|| "-".to_string(), |oid| format!("openrouter:{oid}"))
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
    let harness_suffix = rec.active_harness.as_deref().map_or_else(String::new, |h| {
        match rec.harness_camp.as_deref() {
            Some(camp) => format!(" harness={h} ({camp})"),
            None => format!(" harness={h}"),
        }
    });
    let cross_family_suffix = match rec.achieved_cross_family {
        Some(true) => " cross_family=true",
        Some(false) => " cross_family=false",
        None => "",
    };
    out.push_str(&format!(
        "Model Route: role={} axis={} target_band={} mode={}{cross_family_suffix}{harness_suffix}\n",
        rec.role.as_str(),
        rec.axis.as_str(),
        rec.target_band.as_str(),
        rec.family_mode
    ));
    if let Some(ref warn) = rec.health_warning {
        out.push_str(&format!("WARNING (provider health): {warn}\n"));
    }
    if !rec.skipped_unhealthy.is_empty() {
        out.push_str(&format!(
            "Skipped unhealthy providers: {}\n",
            rec.skipped_unhealthy.join(", ")
        ));
    }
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
        out.push_str(&format!(
            "Recommended: unavailable (cli={}, no eligible healthy allowed models)\n",
            rec.cli.as_deref().unwrap_or("unavailable")
        ));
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
        for alt in rec.alternatives.iter().take(3) {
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
    if !rec.critic_panel.is_empty() {
        out.push_str("Critic Ensemble Panel (run in parallel; verify findings against code):\n");
        for member in &rec.critic_panel {
            let m = &member.candidate;
            let cost = m
                .effective_cost_per_1m
                .map_or_else(|| "-".to_string(), |c| format!("${c:.3}"));
            let spd = m
                .speed_tok_s
                .map_or_else(String::new, |s| format!(", {s:.0} tok/s"));
            let cmd = member.cli_command.as_deref().unwrap_or("");
            let cmd_suffix = if cmd.is_empty() {
                String::new()
            } else {
                format!(" -> {cmd}")
            };
            out.push_str(&format!(
                "  - [{}] {} ({}, effort={}, {}, eff={}{spd}){cmd_suffix}\n",
                member.panel_role,
                m.display_name,
                m.family,
                m.effort,
                m.band.as_str(),
                cost,
            ));
        }
    }
    if !rec.openrouter_alternatives.is_empty() {
        out.push_str("Top OpenRouter suggestions:\n");
        for alt in &rec.openrouter_alternatives {
            let sc = alt
                .score
                .map_or_else(|| "-".to_string(), |s| format!("{s:.1}"));
            let cost = alt
                .effective_cost_per_1m
                .map_or_else(|| "-".to_string(), |c| format!("${c:.3}"));
            let spd = alt
                .speed_tok_s
                .map_or_else(String::new, |s| format!(", {s:.0} tok/s"));
            let cmd = alt
                .available_via
                .first()
                .map(|o| o.command_hint.as_str())
                .or(alt.openrouter_id.as_deref())
                .unwrap_or("");
            out.push_str(&format!(
                "  - {} ({}, effort={}, {}, score={}, eff={}{spd}) -> {}\n",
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
    let mut openrouter_id_by_canon: BTreeMap<&str, &str> = BTreeMap::new();
    for v in &cache.variants {
        if let Some(ref oid) = v.openrouter_id {
            openrouter_id_by_canon
                .entry(v.canonical_key.as_str())
                .or_insert(oid.as_str());
        }
    }
    let clis_json: Vec<Value> = cache
        .detected_clis
        .iter()
        .map(|cli| {
            let allowed_models: Vec<&CliModelAccess> = cli
                .models
                .iter()
                .filter(|m| {
                    cli.allowed
                        && cfg.allows_cli(&cli.name)
                        && cfg_allows_launch_access(
                            cfg,
                            m,
                            openrouter_id_by_canon.get(m.canonical_key.as_str()).copied(),
                            None,
                        )
                })
                .collect();
            let openrouter_model_count = allowed_models
                .iter()
                .filter(|m| {
                    m.provider_prefix
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case("openrouter"))
                })
                .count();
            json!({
                "cli": cli.name,
                "binary_path": cli.binary_path,
                "allowed": cli.allowed,
                "discovery_source": cli.discovery_source,
                "detected_model_count": cli.models.len(),
                "allowed_model_count": allowed_models.len(),
                "openrouter_model_count": openrouter_model_count,
                "sample_models": allowed_models.iter().take(12).map(|m| &m.cli_model_id).collect::<Vec<_>>(),
            })
        })
        .collect();
    let openrouter_catalog_variants = cache
        .variants
        .iter()
        .filter(|v| v.openrouter_id.is_some())
        .count();
    let openrouter_api_configured = cache.detected_clis.iter().any(|cli| {
        cli.name == "fireclick-decisions"
            && cli.models.iter().any(|m| {
                m.provider_prefix
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case("openrouter"))
            })
    });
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
        "openrouter_catalog_variants": openrouter_catalog_variants,
        "openrouter_api_configured": openrouter_api_configured,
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
    if val["openrouter_api_configured"].as_bool().unwrap_or(false) {
        out.push_str(&format!(
            "  openrouter: API key configured ({} OpenRouter-backed catalog variants)\n",
            val["openrouter_catalog_variants"].as_u64().unwrap_or(0)
        ));
    }
    out.push('\n');
    if let Some(clis) = val["clis"].as_array() {
        for c in clis {
            let allowed = if c["allowed"].as_bool().unwrap_or(false) {
                "allowed"
            } else {
                "blocked-by-config"
            };
            let allowed_cnt = c["allowed_model_count"].as_u64().unwrap_or(0);
            let or_cnt = c["openrouter_model_count"].as_u64().unwrap_or(0);
            let or_suffix = if or_cnt > 0 && c["cli"].as_str() != Some("fireclick-decisions") {
                format!(
                    " — {or_cnt} via openrouter, {} direct",
                    allowed_cnt.saturating_sub(or_cnt)
                )
            } else {
                String::new()
            };
            out.push_str(&format!(
                "- {} [{}] ({}) — {}/{} models allowed ({}{or_suffix})\n",
                c["cli"].as_str().unwrap_or(""),
                allowed,
                c["binary_path"].as_str().unwrap_or(""),
                allowed_cnt,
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
                cache_write_per_1m: None,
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
                openrouter_id: None,
                supports_tools: None,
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
                cache_write_per_1m: None,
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
                openrouter_id: None,
                supports_tools: None,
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
                cache_write_per_1m: None,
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
                openrouter_id: None,
                supports_tools: None,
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
                cache_write_per_1m: None,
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
                openrouter_id: None,
                supports_tools: None,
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
                cache_write_per_1m: None,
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
                openrouter_id: None,
                supports_tools: None,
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            true,
            false,
            1_100,
        );
        assert_eq!(exec_rec.family_mode, "open-frontier");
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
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
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.128),
            context_length: Some(128_000),
            created_epoch_s: None,
            supported_efforts: vec!["max".into()],
            sources: vec!["artificial-analysis".into()],
            openrouter_id: None,
            supports_tools: None,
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
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.02),
            context_length: Some(32_000),
            created_epoch_s: None,
            supported_efforts: vec!["none".into()],
            sources: vec!["artificial-analysis".into()],
            openrouter_id: None,
            supports_tools: None,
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
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.05),
            context_length: Some(262_144),
            created_epoch_s: None,
            supported_efforts: vec!["0-tok".into()],
            sources: vec!["system1-decisions".into()],
            openrouter_id: None,
            supports_tools: None,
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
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
            any_family: false,
            cli_filter: None,
            provider_filter: None,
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
                any_family: false,
                cli_filter: Some("pi".to_string()),
                provider_filter: None,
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

    #[test]
    fn routing_task_aliases_and_verified_cli_flags() {
        for raw in [
            "code",
            "coding",
            "impl",
            "implement",
            "ui",
            "frontend",
            "bugfix",
            "fix",
            "feature",
        ] {
            assert_eq!(
                RoutingTask::parse(raw),
                Some(RoutingTask::Bugfix),
                "expected {raw} to parse as RoutingTask::Bugfix"
            );
        }
        for raw in ["security", "audit", "auth", "crypto", "review", "verify"] {
            assert_eq!(
                RoutingTask::parse(raw),
                Some(RoutingTask::Security),
                "expected {raw} to parse as RoutingTask::Security"
            );
        }

        let codex_cmd = build_cli_command("codex", "gpt-6.3-astra", "high");
        assert!(codex_cmd.contains("--effort high"));
        assert!(!codex_cmd.contains("model_reasoning_effort"));

        let codex_critic = build_critic_cli_command("codex", "gpt-6.3-astra", "high");
        assert_eq!(
            codex_critic,
            "codex exec -m gpt-6.3-astra --effort high -s read-only --no-read-memories -o <out.md> -"
        );

        let claude_critic = build_critic_cli_command("claude", "claude-opus-5-5", "high");
        assert_eq!(
            claude_critic,
            "claude -p --model claude-opus-5-5 --effort high --tools Read,Glob,Grep --allowedTools Read,Glob,Grep -- \"<task>\""
        );

        let grok_critic = build_critic_cli_command("grok", "grok-4", "high");
        assert_eq!(grok_critic, "grok -m grok-4 --effort high \"<task>\"");

        let pi_critic = build_critic_cli_command("pi", "google/gemini-helium", "xhigh");
        assert_eq!(
            pi_critic,
            "pi -p --no-session --no-extensions --no-mcp --no-skills --no-context-files --tools read,grep,find,ls --model google/gemini-helium --thinking xhigh \"<task>\""
        );
    }

    #[test]
    fn detect_provider_failure_from_output_identifies_subscription_quota_billing_and_retry() {
        assert_eq!(
            detect_provider_failure_from_output(
                "claude -p --model claude-opus-5-5 \"audit\"",
                "Error: You can't use your Claude subscription on this endpoint."
            ),
            Some(("claude".to_string(), "subscription".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "claude -p \"review\"",
                "Your plan has ended. Please renew."
            ),
            Some(("claude".to_string(), "subscription".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "claude -p \"review\"",
                "Payment is past due (HTTP 402 Payment Required)."
            ),
            Some(("claude".to_string(), "billing".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra -C /repo -",
                "You've hit your usage limit. Try again in 45 minutes."
            ),
            Some(("codex".to_string(), "quota".to_string(), Some(2_700)))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra -",
                "Limit reached. Please try again at 4:00 PM."
            ),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "grok -m grok-4 \"check\"",
                "HTTP 429 Too Many Requests. Retry-After: 120"
            ),
            Some(("grok".to_string(), "rate_limit".to_string(), Some(120)))
        );
        // Normal non-provider commands or clean output must not trip circuit breaker.
        assert_eq!(
            detect_provider_failure_from_output("cargo test", "test status_402 ... ok"),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra -",
                "All checks passed."
            ),
            None
        );
    }

    #[test]
    fn provider_health_record_status_clear_and_cooldown_skip_expiry() {
        let tmp = std::env::temp_dir().join(format!(
            "fireclick-provider-health-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).ok();
        let home = FireclickHome::from_path(&tmp);

        let rec_sub = record_provider_failure(
            &home,
            "claude",
            "subscription",
            None,
            Some("plan has ended"),
        );
        assert!(rec_sub.is_ok());
        if let Ok(v) = rec_sub {
            assert_eq!(v["ttl_secs"], 21_600);
        }

        let rec_quota = record_provider_failure(&home, "codex", "quota", Some(120), None);
        assert!(rec_quota.is_ok());
        if let Ok(v) = rec_quota {
            assert_eq!(v["ttl_secs"], 120);
        }

        let loaded = load_provider_health(&home);
        assert!(loaded.cooldowns.contains_key("claude"));
        assert!(loaded.cooldowns.contains_key("codex"));

        let now_unix = u64::try_from(jiff::Timestamp::now().as_second().max(0)).unwrap_or(0);
        let status = provider_health_status_json(&home, now_unix);
        assert_eq!(status["healthy"], false);
        assert_eq!(status["active_cooldowns"].as_array().map(Vec::len), Some(2));

        // After 121s, codex cooldown expires while claude (6h) remains active.
        let status_later = provider_health_status_json(&home, now_unix.saturating_add(121));
        assert_eq!(
            status_later["active_cooldowns"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(
            status_later["expired_cooldowns"].as_array().map(Vec::len),
            Some(1)
        );

        let cleared = clear_provider_failure(&home, "claude");
        assert!(cleared.is_ok());
        if let Ok(v) = cleared {
            assert_eq!(v["removed"], true);
        }
        let reloaded = load_provider_health(&home);
        assert!(!reloaded.cooldowns.contains_key("claude"));
        assert!(reloaded.cooldowns.contains_key("codex"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn provider_health_cooldown_skips_unhealthy_critic_and_recovers_after_expiry() {
        let mut cache = sample_cache();
        // Add healthy Claude Band-0 model alongside Codex so critic fails over cleanly.
        cache.variants.push(CatalogModelVariant {
            canonical_key: "claude-opus-5-5".to_string(),
            display_name: "Claude Opus 5.5".to_string(),
            family: "anthropic".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(66.5),
                general: Some(74.0),
                autonomy: Some(79.0),
                writing: Some(85.0),
            },
            speed_tok_s: Some(80.0),
            input_per_1m: Some(5.0),
            output_per_1m: Some(25.0),
            cache_read_per_1m: Some(0.5),
            cache_write_per_1m: None,
            effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                Some(5.0),
                Some(25.0),
                Some(0.5),
                "high",
            ),
            context_length: Some(200_000),
            created_epoch_s: None,
            supported_efforts: vec!["medium".into(), "high".into()],
            sources: vec!["epoch-cursorbench".into(), "openrouter".into()],
            openrouter_id: None,
            supports_tools: None,
        });
        cache.detected_clis.push(DetectedCli {
            name: "claude".to_string(),
            binary_path: "/usr/local/bin/claude".to_string(),
            binary_mtime_secs: 100,
            allowed: true,
            discovery_source: "test".to_string(),
            models: vec![CliModelAccess {
                cli: "claude".to_string(),
                cli_model_id: "claude-opus-5-5".to_string(),
                canonical_key: "claude-opus-5-5".to_string(),
                supported_efforts: vec!["medium".into(), "high".into()],
                provider_prefix: Some("anthropic".into()),
            }],
        });

        let cfg = ModelRoutingConfig::default();
        let req = RouteRequest {
            role: RoutingRole::Critic,
            explicit_role: true,
            task: Some(RoutingTask::Security),
            current_model: Some("google/gemini-4-neon".to_string()),
            stuck_attempts: 0,
            need_alt: false,
            same_family: false,
            any_family: false,
            cli_filter: None,
            provider_filter: None,
            prompt_signals: None,
        };

        // Put codex in active cooldown until t=2000; route at t=1500 should skip codex and pick claude.
        let mut health = ProviderHealthState::default();
        health.cooldowns.insert(
            "codex".to_string(),
            ProviderCooldown {
                cli: "codex".to_string(),
                reason: "quota".to_string(),
                recorded_at_unix: 1_000,
                expires_at_unix: 2_000,
                detail: Some("hit usage limit".to_string()),
            },
        );

        let rec_during = recommend_route_with_health(
            &cache,
            &cfg,
            &req,
            Some(&health),
            Some("antigravity"),
            1_500,
        );
        assert_eq!(
            rec_during.recommended.as_ref().map(|r| r.family.as_str()),
            Some("anthropic")
        );
        assert!(
            rec_during
                .cli_command
                .as_deref()
                .unwrap_or("")
                .contains("--tools Read,Glob,Grep --allowedTools Read,Glob,Grep --")
        );
        assert_eq!(rec_during.achieved_cross_family, Some(true));
        assert!(
            rec_during
                .skipped_unhealthy
                .iter()
                .any(|s| s.contains("codex"))
        );
        let human = format_route_human(&rec_during);
        assert!(human.contains("Skipped unhealthy providers:"));
        assert!(human.contains("harness=antigravity"));

        // After expiry at t=2500, codex recovers and is selected with verified read-only flags.
        let rec_after = recommend_route_with_health(
            &cache,
            &cfg,
            &req,
            Some(&health),
            Some("antigravity"),
            2_500,
        );
        assert_eq!(
            rec_after.recommended.as_ref().map(|r| r.family.as_str()),
            Some("openai")
        );
        assert!(rec_after.skipped_unhealthy.is_empty());
        assert_eq!(
            rec_after.cli_command.as_deref(),
            Some(
                "codex exec -m gpt-6.3-astra --effort max -s read-only --no-read-memories -o <out.md> -"
            )
        );
    }

    #[test]
    fn antigravity_harness_uses_native_subagents_for_workers_and_external_clis_for_critics() {
        let cache = sample_cache();
        let cfg = ModelRoutingConfig::default();

        // 1. Scout on Antigravity -> native invoke_subagent Model="flash" (NOT pi -p).
        let scout = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                task: Some(RoutingTask::Lookup),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_100,
        );
        assert_eq!(scout.active_harness.as_deref(), Some("antigravity"));
        let scout_cmd = scout.cli_command.as_deref().unwrap_or("");
        assert!(scout_cmd.contains("invoke_subagent"), "got: {scout_cmd}");
        assert!(scout_cmd.contains("Model=\"flash\""), "got: {scout_cmd}");
        assert!(
            !scout_cmd.contains("pi -p"),
            "must not emit pi -p: {scout_cmd}"
        );

        // 2. Executor on Antigravity -> native invoke_subagent Model="Gemini Helium (XHigh)" (Band-1, never inherit).
        let exec = recommend_route_with_health(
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_100,
        );
        let exec_cmd = exec.cli_command.as_deref().unwrap_or("");
        assert!(exec_cmd.contains("invoke_subagent"), "got: {exec_cmd}");
        assert!(
            exec_cmd.contains("Model=\"Gemini Helium (XHigh)\""),
            "expected explicit Band-1 Helium tier instead of inherit: {exec_cmd}"
        );
        assert!(
            !exec_cmd.contains("Model=\"inherit\""),
            "Band-1 worker must never silently inherit Band-0: {exec_cmd}"
        );
        assert!(
            !exec_cmd.contains("pi -p"),
            "must not emit pi -p: {exec_cmd}"
        );

        // 3. Critic on Antigravity -> prefers healthy external cross-family CLI (`codex exec`).
        let critic = recommend_route_with_health(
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_100,
        );
        assert_eq!(
            critic.cli_command.as_deref(),
            Some(
                "codex exec -m gpt-6.3-astra --effort max -s read-only --no-read-memories -o <out.md> -"
            )
        );

        // 4. Critic on Antigravity when ALL external CLIs are in cooldown -> fresh-context AGY subagent fallback.
        let mut all_down = ProviderHealthState::default();
        for cli in ["codex", "pi", "claude", "grok"] {
            all_down.cooldowns.insert(
                cli.to_string(),
                ProviderCooldown {
                    cli: cli.to_string(),
                    reason: "quota".to_string(),
                    recorded_at_unix: 1_000,
                    expires_at_unix: 5_000,
                    detail: None,
                },
            );
        }
        let fallback_critic = recommend_route_with_health(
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            Some(&all_down),
            Some("antigravity"),
            1_500,
        );
        let fb_cmd = fallback_critic.cli_command.as_deref().unwrap_or("");
        assert!(fb_cmd.contains("invoke_subagent"), "got: {fb_cmd}");
        assert!(fb_cmd.contains("Model=\"pro\""), "got: {fb_cmd}");
        assert_eq!(fallback_critic.achieved_cross_family, Some(false));
        assert_eq!(fallback_critic.family_mode, "same-family-fallback");
        assert!(
            fallback_critic
                .skipped_unhealthy
                .iter()
                .any(|s| s.contains("codex"))
        );
    }

    #[test]
    fn h5_provider_failure_detection_requires_attributable_provider_executable() {
        // Non-provider commands printing provider quota/billing/subscription text MUST return None!
        assert_eq!(
            detect_provider_failure_from_output(
                "cat error.log",
                "OpenAI quota exceeded. You've hit your usage limit."
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "git diff",
                "+Error: You can't use your Claude subscription on this endpoint."
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "rg \"claude -p\" src/",
                "HTTP 429 Too Many Requests from Anthropic API"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "echo \"OpenAI quota exceeded\"",
                "OpenAI quota exceeded"
            ),
            None
        );
        // Quoted strings containing shell separators + provider CLI names MUST NOT trigger!
        assert_eq!(
            detect_provider_failure_from_output(
                "echo \"foo; codex exec\"",
                "You've hit your usage limit."
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "rg \"a|claude -p\" src/",
                "Payment is past due (HTTP 402)."
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "echo 'x && grok -m grok-4'",
                "HTTP 429 Too Many Requests"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "cat <<'EOF'\nclaude -p \"audit\"\nEOF",
                "Your plan has ended."
            ),
            None
        );
        // Actual provider invocations (including via env/timeout wrappers and agy) DO trigger.
        assert_eq!(
            detect_provider_failure_from_output(
                "FOO=\"a;b\" env -u BAR timeout -k 5s 60s /usr/local/bin/codex exec -m gpt-6.3-astra -",
                "You've hit your usage limit. Try again in 30m."
            ),
            Some(("codex".to_string(), "quota".to_string(), Some(1_800)))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "agy run \"audit\"",
                "HTTP 429 Too Many Requests. Retry-After: 90"
            ),
            Some(("agy".to_string(), "rate_limit".to_string(), Some(90)))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "opencode run -m foo \"check\"",
                "invalid_api_key: authentication_error"
            ),
            Some(("opencode".to_string(), "auth".to_string(), None))
        );
    }

    #[test]
    fn h6_antigravity_native_routing_obeys_allowlist_cooldown_need_alt_and_unavailable_fallback() {
        let mut cache = sample_cache();
        cache.variants.push(CatalogModelVariant {
            canonical_key: "claude-opus-5-5".to_string(),
            display_name: "Claude Opus 5.5".to_string(),
            family: "anthropic".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(66.5),
                general: Some(74.0),
                autonomy: Some(79.0),
                writing: Some(85.0),
            },
            speed_tok_s: Some(80.0),
            input_per_1m: Some(5.0),
            output_per_1m: Some(25.0),
            cache_read_per_1m: Some(0.5),
            cache_write_per_1m: None,
            effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                Some(5.0),
                Some(25.0),
                Some(0.5),
                "high",
            ),
            context_length: Some(200_000),
            created_epoch_s: None,
            supported_efforts: vec!["medium".into(), "high".into()],
            sources: vec!["epoch-cursorbench".into(), "openrouter".into()],
            openrouter_id: None,
            supports_tools: None,
        });
        cache.detected_clis.push(DetectedCli {
            name: "claude".to_string(),
            binary_path: "/usr/local/bin/claude".to_string(),
            binary_mtime_secs: 100,
            allowed: true,
            discovery_source: "test".to_string(),
            models: vec![CliModelAccess {
                cli: "claude".to_string(),
                cli_model_id: "claude-opus-5-5".to_string(),
                canonical_key: "claude-opus-5-5".to_string(),
                supported_efforts: vec!["medium".into(), "high".into()],
                provider_prefix: Some("anthropic".into()),
            }],
        });

        let cfg = ModelRoutingConfig::default();

        // 1. Antigravity running Gemini with `--role executor --current-model gemini-4-neon --need-alt`
        // MUST keep the cross-family CLI command (NEVER rewrite to `invoke_subagent(Model="inherit")`).
        let alt_exec = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_100,
        );
        assert_eq!(alt_exec.achieved_cross_family, Some(true));
        assert_eq!(alt_exec.family_mode, "cross-family-alt");
        let alt_cmd = alt_exec.cli_command.as_deref().unwrap_or("");
        assert!(
            !alt_cmd.contains("invoke_subagent"),
            "cross-family --need-alt on Gemini must NOT rewrite to invoke_subagent: {alt_cmd}"
        );
        assert_ne!(
            alt_exec.recommended.as_ref().map(|r| r.family.as_str()),
            Some("google")
        );

        // 2. Antigravity running Claude with `--need-alt` CAN use native Google invoke_subagent
        // when Google wins, and MUST use Model="pro"/"flash" (NEVER Model="inherit"!).
        let mut only_google_for_alt = ProviderHealthState::default();
        only_google_for_alt.cooldowns.insert(
            "codex".to_string(),
            ProviderCooldown {
                cli: "codex".to_string(),
                reason: "quota".to_string(),
                recorded_at_unix: 1_000,
                expires_at_unix: 5_000,
                detail: None,
            },
        );
        let alt_from_claude = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("anthropic/claude-opus-5-5".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            Some(&only_google_for_alt),
            Some("antigravity"),
            1_500,
        );
        assert_eq!(alt_from_claude.achieved_cross_family, Some(true));
        assert_eq!(
            alt_from_claude
                .recommended
                .as_ref()
                .map(|r| r.family.as_str()),
            Some("google")
        );
        let alt_claude_cmd = alt_from_claude.cli_command.as_deref().unwrap_or("");
        assert!(
            alt_claude_cmd.contains("invoke_subagent"),
            "expected native Google cross-family invoke_subagent: {alt_claude_cmd}"
        );
        assert!(
            alt_claude_cmd.contains("Model=\"Gemini Helium (XHigh)\""),
            "cross-family Google Band-1 subagent must use explicit Gemini Helium tier, never inherit: {alt_claude_cmd}"
        );
        assert!(
            !alt_claude_cmd.contains("Model=\"inherit\""),
            "cross-family Google subagent must never emit inherit: {alt_claude_cmd}"
        );

        // 3. Denied `agy` CLI MUST NOT emit invoke_subagent (and if all CLIs denied -> unavailable).
        let mut deny_agy = ModelRoutingConfig::default();
        deny_agy.denied_clis.push("agy".to_string());
        let exec_no_agy = recommend_route_with_health(
            &cache,
            &deny_agy,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_100,
        );
        assert!(
            !exec_no_agy
                .cli_command
                .as_deref()
                .unwrap_or("")
                .contains("invoke_subagent"),
            "denied agy must not emit invoke_subagent"
        );
        assert_eq!(exec_no_agy.cli.as_deref(), Some("pi"));

        // 4. Cooling `agy` + all external CLIs cooling -> MUST return explicit `cli: "unavailable"`!
        let mut all_including_agy_down = ProviderHealthState::default();
        for cli in ["codex", "pi", "claude", "grok", "agy"] {
            all_including_agy_down.cooldowns.insert(
                cli.to_string(),
                ProviderCooldown {
                    cli: cli.to_string(),
                    reason: "quota".to_string(),
                    recorded_at_unix: 1_000,
                    expires_at_unix: 5_000,
                    detail: None,
                },
            );
        }
        let unavail_critic = recommend_route_with_health(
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            Some(&all_including_agy_down),
            Some("antigravity"),
            1_500,
        );
        assert!(unavail_critic.recommended.is_none());
        assert_eq!(unavail_critic.cli.as_deref(), Some("unavailable"));
        assert!(unavail_critic.cli_command.is_none());
        assert_eq!(unavail_critic.achieved_cross_family, Some(false));
        assert!(
            unavail_critic
                .skipped_unhealthy
                .iter()
                .any(|s| s.contains("agy"))
        );
        assert!(
            unavail_critic
                .reasons
                .iter()
                .any(|r| r.contains("Unavailable") && r.contains("codex"))
        );

        // 5. Denied `agy` + all external CLIs cooling -> MUST NOT reconstruct denied `agy`!
        let mut ext_down = ProviderHealthState::default();
        for cli in ["codex", "pi", "claude", "grok"] {
            ext_down.cooldowns.insert(
                cli.to_string(),
                ProviderCooldown {
                    cli: cli.to_string(),
                    reason: "billing".to_string(),
                    recorded_at_unix: 1_000,
                    expires_at_unix: 5_000,
                    detail: None,
                },
            );
        }
        let unavail_denied_agy = recommend_route_with_health(
            &cache,
            &deny_agy,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            Some(&ext_down),
            Some("antigravity"),
            1_500,
        );
        assert!(unavail_denied_agy.recommended.is_none());
        assert_eq!(unavail_denied_agy.cli.as_deref(), Some("unavailable"));
        assert!(unavail_denied_agy.cli_command.is_none());
        assert!(
            unavail_denied_agy
                .reasons
                .iter()
                .any(|r| r.contains("denied by config") && r.contains("agy"))
        );

        // 6. `--need-alt` on Google when all external CLIs are down MUST NOT substitute native Google!
        let unavail_need_alt = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            Some(&ext_down),
            Some("antigravity"),
            1_500,
        );
        assert!(unavail_need_alt.recommended.is_none());
        assert_eq!(unavail_need_alt.cli.as_deref(), Some("unavailable"));
        assert!(unavail_need_alt.cli_command.is_none());
        assert_eq!(unavail_need_alt.achieved_cross_family, Some(false));
    }

    #[test]
    fn m4_provider_health_lock_preserves_concurrent_writes_and_surfaces_corrupt_json() {
        let tmp = std::env::temp_dir().join(format!(
            "fireclick-provider-health-m4-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).ok();
        let home = FireclickHome::from_path(&tmp);

        // 1. Corrupt provider-health.json must be surfaced (never silently reported healthy).
        let health_path = provider_health_path(&home);
        fs::write(&health_path, "{ this is malformed json").ok();
        let now_unix = u64::try_from(jiff::Timestamp::now().as_second().max(0)).unwrap_or(0);
        let corrupt_status = provider_health_status_json(&home, now_unix);
        assert_eq!(corrupt_status["healthy"], false);
        assert_eq!(corrupt_status["corrupt"], true);
        assert!(corrupt_status["parse_error"].is_string());
        assert!(corrupt_status["warning"].is_string());

        // Clearing recovers cleanly back to valid JSON.
        let cleared = clear_provider_failure(&home, "all");
        assert!(cleared.is_ok());
        let ok_status = provider_health_status_json(&home, now_unix);
        assert_eq!(ok_status["healthy"], true);
        assert_eq!(ok_status["corrupt"], false);
        assert!(ok_status["parse_error"].is_null());

        // 2. Concurrent record_provider_failure calls across 12 threads lose zero updates.
        let mut handles = Vec::new();
        for idx in 0..12usize {
            let tmp_clone = tmp.clone();
            handles.push(std::thread::spawn(move || {
                let h = FireclickHome::from_path(&tmp_clone);
                let provider = format!("provider-{idx}");
                record_provider_failure(&h, &provider, "quota", Some(600), Some("concurrent"))
            }));
        }
        for handle in handles {
            let joined = handle.join();
            assert!(joined.is_ok());
            if let Ok(res) = joined {
                assert!(res.is_ok(), "concurrent write failed: {res:?}");
            }
        }
        let loaded = load_provider_health(&home);
        assert_eq!(
            loaded.cooldowns.len(),
            12,
            "expected all 12 concurrent cooldowns to survive without lost updates, got: {:?}",
            loaded.cooldowns.keys().collect::<Vec<_>>()
        );
        for idx in 0..12usize {
            assert!(loaded.cooldowns.contains_key(&format!("provider-{idx}")));
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn m10_honest_achieved_cross_family_and_band1_verifier_clarity() {
        let cache = sample_cache();
        let cfg = ModelRoutingConfig::default();

        // 1. Constraining Critic to `--cli codex` when current_model is OpenAI forces same-family
        // fallback: must report `achieved_cross_family = Some(false)` and NOT `"cross-family-alt"`.
        let forced_same = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("gpt-6.3-astra".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: Some("codex".to_string()),
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            None,
            1_100,
        );
        assert_eq!(forced_same.achieved_cross_family, Some(false));
        assert_eq!(forced_same.family_mode, "same-family-fallback");
        assert!(
            forced_same
                .reasons
                .iter()
                .any(|r| r.contains("WARNING: cross-family independence was NOT achieved"))
        );
        assert!(format_route_human(&forced_same).contains("cross_family=false"));

        // 2. Unconstrained Critic on Google selects OpenAI -> `achieved_cross_family = Some(true)`.
        let true_cross = recommend_route_with_health(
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            None,
            1_100,
        );
        assert_eq!(true_cross.achieved_cross_family, Some(true));
        assert_eq!(true_cross.family_mode, "cross-family-alt");

        // 3. Verifier role clearly targets Band-1 Workhorse in-family.
        let verifier = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Verifier,
                explicit_role: true,
                task: None,
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            None,
            1_100,
        );
        assert_eq!(verifier.target_band, ModelBand::Band1Workhorse);
        assert_eq!(verifier.family_mode, "open-frontier");
        assert_eq!(verifier.achieved_cross_family, None);
        assert!(
            verifier
                .reasons
                .iter()
                .any(|r| r.contains("Verifier role targets Band-1 Workhorse"))
        );
    }

    #[test]
    fn r2_h6_compound_shell_commands_and_version_probes_do_not_misattribute_provider_failure() {
        let quota_err = "OpenAI quota exceeded. You've hit your usage limit.";
        let sub_err = "Error: You can't use your Claude subscription on this endpoint.";

        // Exact Round 2 repros MUST return None.
        assert_eq!(
            detect_provider_failure_from_output(
                "printf \"OpenAI quota exceeded\"; false && codex --version",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("false && claude -p \"hi\"", sub_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("codex --version", quota_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("claude --help", sub_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("codex exec --help", quota_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("codex -V", quota_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("claude -v", sub_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "printf \"OpenAI quota exceeded\"\ncodex exec -m gpt-6.3-astra -",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra - || echo fallback",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("codex exec -m gpt-6.3-astra - &", quota_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "cd /repo && false && codex exec -m gpt-6.3-astra -",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra - && echo done",
                quota_err
            ),
            None
        );

        // Round 3 Finding 3 repros: leading `cd &&` and upstream-command pipelines MUST return None
        // because the provider CLI is not guaranteed to have executed or caused the error.
        assert_eq!(
            detect_provider_failure_from_output(
                "cd /nonexistent/\"OpenAI quota exceeded\" && codex exec -m gpt-6.3-astra -",
                "cd: no such file or directory: /nonexistent/OpenAI quota exceeded"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "cd /nonexistent/\"OpenAI quota exceeded\" && codex exec -m gpt-6.3-astra -",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "cd /repo && codex exec -m gpt-6.3-astra -",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "printf \"OpenAI quota exceeded\" | codex exec -m gpt-6.3-astra -",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "cat badfile | codex exec -m gpt-6.3-astra -",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "fireclick brief --role critic | codex exec -m gpt-6.3-astra -s read-only -",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "cd /repo && fireclick brief --role critic | codex exec -m gpt-6.3-astra -s read-only -",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra - | claude -p \"review\"",
                quota_err
            ),
            None
        );

        // Round 4 R4-H5 repros: ALL pipelines (including provider-first pipelines and process
        // substitution) MUST return None so downstream stage failures (e.g. `cat` exiting 1 while
        // `codex` exited 0) can never poison provider cooldown state.
        assert_eq!(
            detect_provider_failure_from_output(
                "codex features list | cat - \"/nonexistent/OpenAI quota exceeded\" >/dev/null",
                "cat: /nonexistent/OpenAI quota exceeded: No such file or directory"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex features list | cat - \"/nonexistent/OpenAI quota exceeded\" >/dev/null",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra - | tee out.log",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra - |& tee out.log",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra - > >(tee out.log)",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra -s read-only - | tee critic.log",
                "You've hit your usage limit. Try again in 45 minutes."
            ),
            None
        );

        // Defense-in-depth: pure shell launcher path/exec errors MUST return None even if the
        // command line itself begins with a provider CLI or wrapper.
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra -",
                "zsh:1: no such file or directory: /nonexistent/OpenAI quota exceeded"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "env -C /nonexistent/\"OpenAI quota exceeded\" codex exec -m gpt-6.3-astra -",
                "env: cannot change directory to '/nonexistent/OpenAI quota exceeded': No such file or directory"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "claude -p \"audit\"",
                "/bin/sh: 1: claude: command not found (subscription expired)"
            ),
            None
        );

        // Positive controls: direct invocations, env/timeout wrappers, redirections, and heredocs
        // MUST continue to match cleanly.
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra -C /repo -",
                quota_err
            ),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "env FOO=1 claude -p --model claude-opus-5-6 \"audit\"",
                sub_err
            ),
            Some(("claude".to_string(), "subscription".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra - >| out.log",
                quota_err
            ),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec - <<'EOF'\nreview this diff\nEOF\n",
                quota_err
            ),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output("codex exec \\\n  -m gpt-6.3-astra -", quota_err),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec -m gpt-6.3-astra -",
                "/bin/zsh: warning: profile missing: no such file or directory\nError: OpenAI quota exceeded."
            ),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
    }

    #[test]
    fn r5_6_command_substitutions_cli_usage_errors_and_echoed_args_do_not_poison_cooldown() {
        let quota_err = "OpenAI quota exceeded. You've hit your usage limit.";

        // Round 5 exact repros MUST ALL return None.
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "$(cat /nonexistent/quota exceeded)""#,
                "cat: /nonexistent/quota exceeded: No such file or directory"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "$(cat /nonexistent/quota exceeded)""#,
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "$(echo quota exceeded)""#,
                "quota exceeded"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "$(echo quota exceeded)""#,
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "`cat /nonexistent/x`" >/dev/null"#,
                "cat: /nonexistent/x: No such file or directory"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "`cat /nonexistent/x`" >/dev/null"#,
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix OpenAI quota exceeded bug""#,
                "error: unknown flag or prompt: fix OpenAI quota exceeded bug"
            ),
            None
        );

        // Additional Layer 1 command/arithmetic substitution & unquoted heredoc variants.
        assert_eq!(
            detect_provider_failure_from_output("codex exec $(cat /nonexistent/x)", quota_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("codex exec `cat /nonexistent/x`", quota_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(r#"codex exec "$((1 + 1))""#, quota_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("codex exec $((1 + 1))", quota_err),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix \\$(echo quota exceeded)""#,
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix \\`cat /nonexistent/x`""#,
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec - <<EOF\n$(cat /nonexistent/quota exceeded)\nEOF\n",
                quota_err
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output("codex exec =(cat /nonexistent/x)", quota_err),
            None
        );

        // Additional Layer 2 echoed-argument (even WITHOUT CLI usage-error wording) & CLI usage
        // error filters across categories.
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix OpenAI quota exceeded bug""#,
                "fatal: fix OpenAI quota exceeded bug"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix quota exceeded bug""#,
                "error: unknown argument: fix quota exceeded bug"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r"codex exec fix\ quota\ exceeded\ bug",
                "fatal: fix quota exceeded bug"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix quota"" exceeded bug""#,
                "fatal: fix quota exceeded bug"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix   quota   exceeded bug""#,
                "fatal: fix quota exceeded bug"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"claude -p "fix claude subscription bug""#,
                "fatal: unable to handle prompt: fix claude subscription bug"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"claude -p "fix subscription expired handling""#,
                "fatal: fix subscription expired handling"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"grok -m grok-4 "test HTTP 429 Too Many Requests""#,
                "fatal: test HTTP 429 Too Many Requests"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"opencode run "handle invalid_api_key""#,
                "fatal: handle invalid_api_key"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"claude -p "fix HTTP 402 Payment Required""#,
                "fatal: fix HTTP 402 Payment Required"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "try again at 5pm""#,
                "fatal: try again at 5pm"
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec --bogus",
                "error: unexpected argument '--bogus' found\nUsage: codex exec [OPTIONS] (quota exceeded exits 1)\nFor more information, try '--help'."
            ),
            None
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "claude -p --bad-opt",
                "error: unknown option '--bad-opt' (HTTP 429 Too Many Requests)"
            ),
            None
        );

        // Positive controls:
        // 1. Prompt mentions "quota exceeded", but Codex fails with a DIFFERENT genuine quota phrase.
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix OpenAI quota exceeded bug""#,
                "ERROR: You've hit your usage limit. Try again at 4:40 PM"
            ),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
        // 2. Prompt mentions "quota exceeded", output echoes it on line 1 AND hits a genuine
        //    provider usage limit with retry-after on line 2.
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix OpenAI quota exceeded bug""#,
                "fatal: fix OpenAI quota exceeded bug\nERROR: You've hit your usage limit. Try again in 30 minutes."
            ),
            Some(("codex".to_string(), "quota".to_string(), Some(1_800)))
        );
        // 3. Literal `$(...)` and backticks inside single quotes do NOT execute a subshell.
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec 'fix $(foo) and `bar` bug'",
                "You've hit your usage limit. Try again in 45 minutes."
            ),
            Some(("codex".to_string(), "quota".to_string(), Some(2_700)))
        );
        // 4. Escaped `\$` and `` \` `` inside double quotes do NOT execute a subshell.
        assert_eq!(
            detect_provider_failure_from_output(
                r#"codex exec "fix \$(foo) and \`bar\` bug""#,
                "You've hit your usage limit. Try again in 15 minutes."
            ),
            Some(("codex".to_string(), "quota".to_string(), Some(900)))
        );
        // 5. Escaped `\$` and `` \` `` unquoted do NOT execute a subshell.
        assert_eq!(
            detect_provider_failure_from_output(
                r"codex exec \$(foo) \`bar\`",
                "You've hit your usage limit."
            ),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
        // 6. Single-quoted heredoc `<<'EOF'` does NOT execute `$(...)` or backticks in its body.
        assert_eq!(
            detect_provider_failure_from_output(
                "codex exec - <<'EOF'\nreview `foo` and $(bar)\nEOF\n",
                quota_err
            ),
            Some(("codex".to_string(), "quota".to_string(), None))
        );
    }

    #[test]
    fn r3_f4_hard_need_alt_fails_closed_and_normalizes_antigravity_aliases() {
        for google_alias in [
            "pro",
            "flash",
            "flash_lite",
            "flashlite",
            "agy/pro",
            "agy/flash",
            "agy/flash_lite",
            "antigravity/pro",
            "antigravity-pro",
            "agy-pro",
            "Gemini Neon (High)",
            "Orchestrator (Neon)",
            "Neon (High)",
            "Carbon (Medium)",
            "Helium (XHigh)",
            "Hydrogen (Low)",
        ] {
            assert_eq!(
                infer_model_family(google_alias),
                "google",
                "expected `{google_alias}` to normalize to google family"
            );
        }
        assert_eq!(infer_model_family("agy/claude-opus-4-6"), "anthropic");
        assert_eq!(infer_model_family("antigravity/gpt-5"), "openai");
        assert_eq!(infer_model_family("antigravity-grok-4"), "xai");
        assert_eq!(infer_model_family("neon-high"), "google");
        assert_eq!(infer_model_family("neon1"), "google");
        assert_eq!(infer_model_family("gemini-neon-high"), "google");
        assert_eq!(infer_model_family("orchestrator-neon"), "google");
        for non_google_or_unknown in [
            "inherit",
            "unknown",
            "mystery-model-x",
            "agy",
            "antigravity",
            "agy/inherit",
            "agy/unknown",
            "agy/foo",
            "antigravity/unknown",
            "antigravity/inherit",
            "antigravity-unknown",
            "antigravity-inherit",
            "agy-unknown",
            "agy-inherit",
            "neonatal",
        ] {
            assert_eq!(
                infer_model_family(non_google_or_unknown),
                "other",
                "expected `{non_google_or_unknown}` to normalize to other family"
            );
        }

        let mut cache = sample_cache();
        cache.variants.push(CatalogModelVariant {
            canonical_key: "gemini-3-pro".to_string(),
            display_name: "Gemini 3 Pro".to_string(),
            family: "google".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(64.5),
                general: Some(71.0),
                autonomy: Some(73.0),
                writing: Some(80.0),
            },
            speed_tok_s: Some(110.0),
            input_per_1m: Some(2.5),
            output_per_1m: Some(12.0),
            cache_read_per_1m: Some(0.15),
            cache_write_per_1m: None,
            effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                Some(2.5),
                Some(12.0),
                Some(0.15),
                "high",
            ),
            context_length: Some(1_048_576),
            created_epoch_s: None,
            supported_efforts: vec!["medium".into(), "high".into()],
            sources: vec!["epoch-cursorbench".into(), "openrouter".into()],
            openrouter_id: None,
            supports_tools: None,
        });
        cache.detected_clis.push(DetectedCli {
            name: "agy".to_string(),
            binary_path: "antigravity-builtin".to_string(),
            binary_mtime_secs: 0,
            allowed: true,
            discovery_source: "catalog-family:google".to_string(),
            models: vec![CliModelAccess {
                cli: "agy".to_string(),
                cli_model_id: "google/gemini-3-pro".to_string(),
                canonical_key: "gemini-3-pro".to_string(),
                supported_efforts: vec!["medium".into(), "high".into()],
                provider_prefix: Some("google".into()),
            }],
        });

        let cfg = ModelRoutingConfig::default();

        // Every Google alias AND every unknown/absent current_model MUST fail closed (`unavailable`)
        // under `--role critic --harness antigravity --need-alt --cli agy`, NEVER emitting `invoke_subagent`.
        for current_model in [
            Some("pro"),
            Some("flash"),
            Some("agy/pro"),
            Some("antigravity-pro"),
            Some("inherit"),
            Some("mystery-model-x"),
            None,
        ] {
            let rec = recommend_route_with_health(
                &cache,
                &cfg,
                &RouteRequest {
                    role: RoutingRole::Critic,
                    explicit_role: true,
                    task: Some(RoutingTask::Security),
                    current_model: current_model.map(str::to_string),
                    stuck_attempts: 0,
                    need_alt: true,
                    same_family: false,
                    any_family: false,
                    cli_filter: Some("agy".to_string()),
                    provider_filter: None,
                    prompt_signals: None,
                },
                None,
                Some("antigravity"),
                1_500,
            );
            assert!(
                rec.recommended.is_none(),
                "expected unavailable for current_model={current_model:?}, got {:?}",
                rec.recommended
            );
            assert_eq!(rec.cli.as_deref(), Some("unavailable"));
            assert!(rec.cli_command.is_none());
            assert_eq!(rec.achieved_cross_family, Some(false));
            assert_eq!(rec.family_mode, "cross-family-unavailable");
        }

        // Unknown/absent current_model MUST ALSO fail closed under `--need-alt` even without `--cli agy`.
        for unknown_current in [Some("inherit"), Some("mystery-model-x"), None] {
            let rec = recommend_route_with_health(
                &cache,
                &cfg,
                &RouteRequest {
                    role: RoutingRole::Critic,
                    explicit_role: true,
                    task: Some(RoutingTask::Security),
                    current_model: unknown_current.map(str::to_string),
                    stuck_attempts: 0,
                    need_alt: true,
                    same_family: false,
                    any_family: false,
                    cli_filter: None,
                    provider_filter: None,
                    prompt_signals: None,
                },
                None,
                Some("antigravity"),
                1_500,
            );
            assert!(
                rec.recommended.is_none(),
                "expected fail-closed unavailable for unknown current_model={unknown_current:?}"
            );
            assert_eq!(rec.cli.as_deref(), Some("unavailable"));
            assert!(
                rec.reasons
                    .iter()
                    .any(|r| r.contains("could not be positively resolved"))
            );
        }

        // Positive control: Anthropic current_model + `--harness antigravity --need-alt --cli agy`
        // succeeds because Google != Anthropic.
        let control = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("claude-opus-4-6".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: Some("agy".to_string()),
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_500,
        );
        assert!(control.recommended.is_some());
        assert_eq!(control.cli.as_deref(), Some("agy"));
        assert_eq!(control.achieved_cross_family, Some(true));
        assert_eq!(control.family_mode, "cross-family-alt");
        assert!(
            control
                .cli_command
                .as_deref()
                .is_some_and(|c| c.contains("invoke_subagent")),
            "expected invoke_subagent for cross-family Google critic from Claude: {:?}",
            control.cli_command
        );

        // Round 4 R4-H6 repro 1: unknown/inherit `agy/*` and `antigravity-*` aliases MUST fail
        // closed under `--need-alt --cli codex` instead of being misclassified as Google and
        // reporting `achieved_cross_family=Some(true)`.
        for unknown_agy_current in [
            "agy/inherit",
            "agy/unknown",
            "antigravity-unknown",
            "antigravity-inherit",
            "agy-unknown",
            "agy",
            "antigravity",
        ] {
            let rec = recommend_route_with_health(
                &cache,
                &cfg,
                &RouteRequest {
                    role: RoutingRole::Critic,
                    explicit_role: true,
                    task: Some(RoutingTask::Security),
                    current_model: Some(unknown_agy_current.to_string()),
                    stuck_attempts: 0,
                    need_alt: true,
                    same_family: false,
                    any_family: false,
                    cli_filter: Some("codex".to_string()),
                    provider_filter: None,
                    prompt_signals: None,
                },
                None,
                Some("antigravity"),
                1_500,
            );
            assert!(
                rec.recommended.is_none(),
                "expected fail-closed unavailable for --need-alt --cli codex with current_model={unknown_agy_current}, got {:?}",
                rec.recommended
            );
            assert!(rec.alternatives.is_empty());
            assert_eq!(rec.cli.as_deref(), Some("unavailable"));
            assert!(rec.cli_command.is_none());
            assert_eq!(rec.achieved_cross_family, Some(false));
            assert_eq!(rec.family_mode, "cross-family-unavailable");
        }

        // Round 4 R4-H6 repro 2: combining `need_alt: true` and `same_family: true` MUST fail
        // closed with an explicit conflict reason instead of letting `same_family` win and
        // selecting native Google `pro`.
        for harness in [Some("antigravity"), None] {
            let conflict = recommend_route_with_health(
                &cache,
                &cfg,
                &RouteRequest {
                    role: RoutingRole::Critic,
                    explicit_role: true,
                    task: Some(RoutingTask::Security),
                    current_model: Some("pro".to_string()),
                    stuck_attempts: 0,
                    need_alt: true,
                    same_family: true,
                    any_family: false,
                    cli_filter: None,
                    provider_filter: None,
                    prompt_signals: None,
                },
                None,
                harness,
                1_500,
            );
            assert!(
                conflict.recommended.is_none(),
                "conflicting need_alt + same_family must never return a recommendation (harness={harness:?})"
            );
            assert!(conflict.alternatives.is_empty());
            assert_eq!(conflict.cli.as_deref(), Some("unavailable"));
            assert!(conflict.cli_command.is_none());
            assert_eq!(conflict.achieved_cross_family, Some(false));
            assert_eq!(conflict.family_mode, "invalid-constraints");
            assert!(conflict.reasons.iter().any(|r| r.contains(
                "Conflicting routing constraints: --need-alt and --same-family are mutually exclusive."
            )));
        }
    }

    #[test]
    fn r2_h7_hard_need_alt_fails_to_unavailable_and_native_agy_obeys_cfg_allows_model() {
        let mut cache = sample_cache();
        cache.variants.push(CatalogModelVariant {
            canonical_key: "gemini-3-pro".to_string(),
            display_name: "Gemini 3 Pro".to_string(),
            family: "google".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(64.5),
                general: Some(71.0),
                autonomy: Some(73.0),
                writing: Some(80.0),
            },
            speed_tok_s: Some(110.0),
            input_per_1m: Some(2.5),
            output_per_1m: Some(12.0),
            cache_read_per_1m: Some(0.15),
            cache_write_per_1m: None,
            effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                Some(2.5),
                Some(12.0),
                Some(0.15),
                "high",
            ),
            context_length: Some(1_048_576),
            created_epoch_s: None,
            supported_efforts: vec!["medium".into(), "high".into()],
            sources: vec!["epoch-cursorbench".into(), "openrouter".into()],
            openrouter_id: None,
            supports_tools: None,
        });
        cache.detected_clis.push(DetectedCli {
            name: "agy".to_string(),
            binary_path: "antigravity-builtin".to_string(),
            binary_mtime_secs: 0,
            allowed: true,
            discovery_source: "catalog-family:google".to_string(),
            models: vec![
                CliModelAccess {
                    cli: "agy".to_string(),
                    cli_model_id: "google/gemini-3-pro".to_string(),
                    canonical_key: "gemini-3-pro".to_string(),
                    supported_efforts: vec!["medium".into(), "high".into()],
                    provider_prefix: Some("google".into()),
                },
                CliModelAccess {
                    cli: "agy".to_string(),
                    cli_model_id: "google/gemini-4-neon".to_string(),
                    canonical_key: "gemini-4-neon".to_string(),
                    supported_efforts: vec!["medium".into(), "high".into()],
                    provider_prefix: Some("google".into()),
                },
            ],
        });

        let cfg = ModelRoutingConfig::default();

        // 1. `--role critic --harness antigravity --current-model gemini-3-pro --need-alt --cli agy`
        // MUST hard-fail to unavailable (never same-family Google invoke_subagent).
        let critic_need_alt_agy = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("gemini-3-pro".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: Some("agy".to_string()),
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_500,
        );
        assert!(critic_need_alt_agy.recommended.is_none());
        assert_eq!(critic_need_alt_agy.cli.as_deref(), Some("unavailable"));
        assert!(critic_need_alt_agy.cli_command.is_none());
        assert_eq!(critic_need_alt_agy.achieved_cross_family, Some(false));
        assert_eq!(critic_need_alt_agy.family_mode, "cross-family-unavailable");
        assert!(
            critic_need_alt_agy
                .reasons
                .iter()
                .any(|r| r.contains("--need-alt"))
        );

        // 2. `--role executor --harness antigravity --current-model gemini-3-pro --need-alt --cli agy`
        // MUST ALSO hard-fail to unavailable (never same-family Google invoke_subagent).
        let exec_need_alt_agy = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("gemini-3-pro".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: Some("agy".to_string()),
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_500,
        );
        assert!(exec_need_alt_agy.recommended.is_none());
        assert_eq!(exec_need_alt_agy.cli.as_deref(), Some("unavailable"));
        assert!(exec_need_alt_agy.cli_command.is_none());
        assert_eq!(exec_need_alt_agy.achieved_cross_family, Some(false));
        assert_eq!(exec_need_alt_agy.family_mode, "cross-family-unavailable");

        // 3. `--role executor --harness antigravity --current-model gemini-3-pro --need-alt` with
        // all non-Google external CLIs cooling while `pi` still serves Google models MUST still
        // hard-fail to unavailable (never fall back to same-family Google via pi or agy).
        let mut non_google_down = ProviderHealthState::default();
        non_google_down.cooldowns.insert(
            "codex".to_string(),
            ProviderCooldown {
                cli: "codex".to_string(),
                reason: "quota".to_string(),
                recorded_at_unix: 1_000,
                expires_at_unix: 5_000,
                detail: None,
            },
        );
        // Restrict `pi` to Google-only by denying anthropic/openai models on pi via family/cli or
        // cooling codex while denying haiku.
        let mut deny_haiku = ModelRoutingConfig::default();
        deny_haiku.denied_models.push("*haiku*".to_string());
        let exec_need_alt_no_cross = recommend_route_with_health(
            &cache,
            &deny_haiku,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("gemini-3-pro".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            Some(&non_google_down),
            Some("antigravity"),
            1_500,
        );
        assert!(exec_need_alt_no_cross.recommended.is_none());
        assert_eq!(exec_need_alt_no_cross.cli.as_deref(), Some("unavailable"));
        assert!(exec_need_alt_no_cross.cli_command.is_none());
        assert_eq!(exec_need_alt_no_cross.achieved_cross_family, Some(false));
        assert_eq!(
            exec_need_alt_no_cross.family_mode,
            "cross-family-unavailable"
        );

        // 4. Denying `*flash*` (or `antigravity-flash`) MUST prevent native Antigravity Scout
        // rewrite to `invoke_subagent(..., Model="flash")`!
        let mut deny_flash = ModelRoutingConfig::default();
        deny_flash.denied_models.push("*flash*".to_string());
        let scout_no_flash = recommend_route_with_health(
            &cache,
            &deny_flash,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                task: Some(RoutingTask::Lookup),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_500,
        );
        let scout_cmd = scout_no_flash.cli_command.as_deref().unwrap_or("");
        assert!(
            !scout_cmd.contains("invoke_subagent"),
            "denied *flash* must prevent native invoke_subagent(Model=\"flash\") substitution: {scout_cmd}"
        );
        assert!(
            scout_no_flash
                .reasons
                .iter()
                .any(|r| r.contains("Skipped native Antigravity invoke_subagent"))
        );

        // 5. Denying `antigravity-pro` MUST prevent `--cli agy` critic on Antigravity from
        // emitting `invoke_subagent(..., Model="pro")`.
        let mut deny_agy_pro = ModelRoutingConfig::default();
        deny_agy_pro
            .denied_models
            .push("antigravity-pro".to_string());
        let critic_deny_pro = recommend_route_with_health(
            &cache,
            &deny_agy_pro,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("claude-opus-5-5".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: Some("agy".to_string()),
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_500,
        );
        assert!(critic_deny_pro.recommended.is_none());
        assert_eq!(critic_deny_pro.cli.as_deref(), Some("unavailable"));
        assert!(critic_deny_pro.cli_command.is_none());

        // 6. Explicit `allowed_models = ["gemini-4-neon"]` (without `antigravity-*` / `inherit`)
        // MUST NOT silently rewrite to generic `invoke_subagent(Model="inherit")`.
        let mut allow_only_neon = ModelRoutingConfig::default();
        allow_only_neon
            .allowed_models
            .push("gemini-4-neon".to_string());
        let exec_allow_neon = recommend_route_with_health(
            &cache,
            &allow_only_neon,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_500,
        );
        let neon_cmd = exec_allow_neon.cli_command.as_deref().unwrap_or("");
        assert!(
            !neon_cmd.contains("invoke_subagent"),
            "explicit allowed_models=[\"gemini-4-neon\"] must not rewrite to unallowlisted native alias: {neon_cmd}"
        );
    }

    #[test]
    fn r2_m3_corrupt_provider_health_preserves_backup_and_warns_in_routing() {
        let tmp = std::env::temp_dir().join(format!(
            "fireclick-provider-health-r2-m3-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).ok();
        let home = FireclickHome::from_path(&tmp);
        let health_path = provider_health_path(&home);

        // 1. Corrupt file propagates `health_warning` through `load_provider_health` ->
        // `recommend_route_with_health` -> `format_route_human`.
        let corrupt_payload_1 = "{ truncated corrupt provider-health json";
        assert!(fs::write(&health_path, corrupt_payload_1).is_ok());

        let loaded = load_provider_health(&home);
        assert!(
            loaded
                .health_warning
                .as_deref()
                .is_some_and(|w| w.contains("corrupt or unreadable"))
        );

        let cache = sample_cache();
        let cfg = ModelRoutingConfig::default();
        let rec = recommend_route_with_health(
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            Some(&loaded),
            Some("antigravity"),
            1_500,
        );
        assert!(rec.health_warning.is_some());
        assert!(
            rec.reasons
                .iter()
                .any(|r| r.contains("WARNING:") && r.contains("provider-health.json"))
        );
        let human = format_route_human(&rec);
        assert!(
            human.contains("WARNING (provider health):"),
            "human route output must surface corrupt health warning: {human}"
        );

        // 2. `record_provider_failure` preserves damaged file as `provider-health.json.corrupt.<ts>`
        // before writing repaired JSON.
        let recorded = record_provider_failure(&home, "codex", "quota", Some(600), Some("limit"));
        assert!(recorded.is_ok());
        if let Ok(val) = recorded {
            let backup_str = val["corrupt_backup_path"].as_str().unwrap_or("");
            assert!(
                backup_str.contains("provider-health.json.corrupt."),
                "expected corrupt backup path, got: {backup_str}"
            );
            let backup_contents = fs::read_to_string(backup_str).unwrap_or_default();
            assert_eq!(backup_contents, corrupt_payload_1);
        }
        let repaired = load_provider_health(&home);
        assert!(repaired.health_warning.is_none());
        assert!(repaired.cooldowns.contains_key("codex"));

        // 3. `clear_provider_failure` also preserves damaged file before overwriting.
        let corrupt_payload_2 = "not valid json for clear";
        assert!(fs::write(&health_path, corrupt_payload_2).is_ok());
        let cleared = clear_provider_failure(&home, "all");
        assert!(cleared.is_ok());
        if let Ok(val) = cleared {
            let backup_str = val["corrupt_backup_path"].as_str().unwrap_or("");
            assert!(
                backup_str.contains("provider-health.json.corrupt."),
                "expected corrupt backup path on clear, got: {backup_str}"
            );
            let backup_contents = fs::read_to_string(backup_str).unwrap_or_default();
            assert_eq!(backup_contents, corrupt_payload_2);
        }
        let clean_after_clear = load_provider_health(&home);
        assert!(clean_after_clear.health_warning.is_none());
        assert!(clean_after_clear.cooldowns.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn r2_m6_claude_critic_uses_strict_tools_and_non_antigravity_never_emits_invoke_subagent() {
        // 1. Claude critic command uses `--tools Read,Glob,Grep` alongside `--allowedTools`.
        let claude_cmd = build_critic_cli_command("claude", "claude-opus-5-6", "high");
        assert_eq!(
            claude_cmd,
            "claude -p --model claude-opus-5-6 --effort high --tools Read,Glob,Grep --allowedTools Read,Glob,Grep -- \"<task>\""
        );
        assert!(!claude_cmd.contains("--disallowedTools"));

        // 2. `build_critic_cli_command_for_harness("agy", ...)` only emits `invoke_subagent` for
        // `Some("antigravity")`, NEVER for `None`, `Some("codex")`, `Some("claude-code")`, etc.
        let agy_native =
            build_critic_cli_command_for_harness("agy", "pro", "high", Some("antigravity"));
        assert!(agy_native.contains("invoke_subagent"));
        for non_agy in [
            None,
            Some("codex"),
            Some("claude-code"),
            Some("pi"),
            Some("grok"),
        ] {
            let cmd = build_critic_cli_command_for_harness("agy", "gemini-4-neon", "high", non_agy);
            assert!(
                !cmd.contains("invoke_subagent"),
                "non-antigravity harness {non_agy:?} must never emit invoke_subagent: {cmd}"
            );
            assert!(cmd.contains("no headless non-interactive CLI exec"));
        }

        // 3. Codex harness passing `--cli agy` with `agy` in detected_clis MUST NOT emit
        // `invoke_subagent(...)`.
        let mut cache = sample_cache();
        cache.detected_clis.push(DetectedCli {
            name: "agy".to_string(),
            binary_path: "antigravity-builtin".to_string(),
            binary_mtime_secs: 0,
            allowed: true,
            discovery_source: "catalog-family:google".to_string(),
            models: vec![CliModelAccess {
                cli: "agy".to_string(),
                cli_model_id: "google/gemini-4-neon".to_string(),
                canonical_key: "gemini-4-neon".to_string(),
                supported_efforts: vec!["medium".into(), "high".into()],
                provider_prefix: Some("google".into()),
            }],
        });
        let cfg = ModelRoutingConfig::default();

        let codex_with_cli_agy = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("gpt-6.3-astra".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: Some("agy".to_string()),
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("codex"),
            1_500,
        );
        let cmd_str = codex_with_cli_agy.cli_command.as_deref().unwrap_or("");
        assert!(
            !cmd_str.contains("invoke_subagent"),
            "codex harness + --cli agy must NOT emit invoke_subagent: {cmd_str}"
        );
        assert!(cmd_str.contains("no headless non-interactive CLI exec"));
        assert!(
            codex_with_cli_agy
                .reasons
                .iter()
                .any(|r| r.contains("Active harness is not Antigravity"))
        );

        // 4. Codex harness WITHOUT `--cli agy` excludes non-headless `agy` and picks real headless
        // `pi` for a Google cross-family critic instead of non-executable `agy`.
        let codex_unfiltered = recommend_route_with_health(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("gpt-6.3-astra".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("codex"),
            1_500,
        );
        assert_eq!(codex_unfiltered.cli.as_deref(), Some("pi"));
        let unfiltered_cmd = codex_unfiltered.cli_command.as_deref().unwrap_or("");
        assert!(unfiltered_cmd.starts_with("pi -p "));
        assert!(!unfiltered_cmd.contains("invoke_subagent"));
    }

    #[test]
    fn preserve_prior_cli_models_on_probe_failure_distinguishes_errors_and_bounds_age() {
        let prior_models = vec![CliModelAccess {
            cli: "pi".to_string(),
            cli_model_id: "google/gemini-helium".to_string(),
            canonical_key: "gemini-helium".to_string(),
            supported_efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
            provider_prefix: Some("google".into()),
        }];
        let prior_cache = ModelBandsCache {
            schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
            fetched_at_epoch_s: 1_000,
            cache_ttl_secs: 14_400,
            config_fingerprint: "fp".to_string(),
            sources_status: BTreeMap::new(),
            detected_clis: vec![DetectedCli {
                name: "pi".to_string(),
                binary_path: "/opt/bin/pi".to_string(),
                binary_mtime_secs: 42,
                allowed: true,
                discovery_source: "pi --list-models".to_string(),
                models: prior_models.clone(),
            }],
            variants: Vec::new(),
        };
        let mut failed_pi = BTreeSet::new();
        failed_pi.insert("pi".to_string());

        // 1. Same binary path + mtime with transient probe failure -> preserve prior models and stamp origin.
        let mut fresh_failed = vec![DetectedCli {
            name: "pi".to_string(),
            binary_path: "/opt/bin/pi".to_string(),
            binary_mtime_secs: 42,
            allowed: true,
            discovery_source: "pi --list-models".to_string(),
            models: Vec::new(),
        }];
        preserve_prior_cli_models_on_probe_failure(
            &mut fresh_failed,
            &failed_pi,
            Some(&prior_cache),
            5_000,
        );
        assert_eq!(fresh_failed[0].models.len(), 1);
        assert_eq!(
            fresh_failed[0].discovery_source,
            "pi --list-models (preserved since 1000)"
        );

        // 2. Successful exit-0 empty probe (`failed_probes` empty) -> MUST NOT override with stale cache.
        let mut fresh_succeeded_empty = vec![DetectedCli {
            name: "pi".to_string(),
            binary_path: "/opt/bin/pi".to_string(),
            binary_mtime_secs: 42,
            allowed: true,
            discovery_source: "pi --list-models".to_string(),
            models: Vec::new(),
        }];
        preserve_prior_cli_models_on_probe_failure(
            &mut fresh_succeeded_empty,
            &BTreeSet::new(),
            Some(&prior_cache),
            5_000,
        );
        assert!(fresh_succeeded_empty[0].models.is_empty());

        // 3. Repeated preservation past 24h origin ceiling MUST expire instead of renewing indefinitely.
        let mut prior_already_preserved = prior_cache.clone();
        prior_already_preserved.fetched_at_epoch_s = 80_000;
        prior_already_preserved.detected_clis[0].discovery_source =
            "pi --list-models (preserved since 1000)".to_string();
        let mut fresh_expired = vec![DetectedCli {
            name: "pi".to_string(),
            binary_path: "/opt/bin/pi".to_string(),
            binary_mtime_secs: 42,
            allowed: true,
            discovery_source: "pi --list-models".to_string(),
            models: Vec::new(),
        }];
        preserve_prior_cli_models_on_probe_failure(
            &mut fresh_expired,
            &failed_pi,
            Some(&prior_already_preserved),
            1_000 + MAX_PRESERVED_CLI_CACHE_AGE_SECS + 1,
        );
        assert!(fresh_expired[0].models.is_empty());

        // 4. Changed binary mtime -> do NOT preserve stale model list across binary upgrade.
        let mut fresh_new_bin = vec![DetectedCli {
            name: "pi".to_string(),
            binary_path: "/opt/bin/pi".to_string(),
            binary_mtime_secs: 99,
            allowed: true,
            discovery_source: "pi --list-models".to_string(),
            models: Vec::new(),
        }];
        preserve_prior_cli_models_on_probe_failure(
            &mut fresh_new_bin,
            &failed_pi,
            Some(&prior_cache),
            5_000,
        );
        assert!(fresh_new_bin[0].models.is_empty());
    }

    #[test]
    fn antigravity_band1_hydrogen_and_flash_lite_tiers_and_allowlists() {
        let mut cache = sample_cache();
        cache.variants.push(CatalogModelVariant {
            canonical_key: "gemini-4-hydrogen".to_string(),
            display_name: "Gemini 4 Hydrogen".to_string(),
            family: "google".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(62.5),
                general: Some(68.5),
                autonomy: Some(68.0),
                writing: Some(78.0),
            },
            speed_tok_s: Some(210.0),
            input_per_1m: Some(1.2),
            output_per_1m: Some(6.0),
            cache_read_per_1m: Some(0.06),
            cache_write_per_1m: None,
            effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                Some(1.2),
                Some(6.0),
                Some(0.06),
                "high",
            ),
            context_length: Some(1_048_576),
            created_epoch_s: None,
            supported_efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
            sources: vec!["artificial-analysis".into(), "openrouter".into()],
            openrouter_id: None,
            supports_tools: None,
        });
        cache.detected_clis.push(DetectedCli {
            name: "agy".to_string(),
            binary_path: "antigravity-builtin".to_string(),
            binary_mtime_secs: 0,
            allowed: true,
            discovery_source: "catalog-family:google".to_string(),
            models: vec![
                CliModelAccess {
                    cli: "agy".to_string(),
                    cli_model_id: "gemini-helium".to_string(),
                    canonical_key: "gemini-helium".to_string(),
                    supported_efforts: vec!["high".into(), "xhigh".into()],
                    provider_prefix: Some("google".into()),
                },
                CliModelAccess {
                    cli: "agy".to_string(),
                    cli_model_id: "gemini-4-hydrogen".to_string(),
                    canonical_key: "gemini-4-hydrogen".to_string(),
                    supported_efforts: vec!["high".into(), "xhigh".into()],
                    provider_prefix: Some("google".into()),
                },
            ],
        });

        // Explicit `allowed_models = ["gemini-4-hydrogen"]` + `--cli agy` emits exact Hydrogen tier.
        let mut allow_hydrogen = ModelRoutingConfig::default();
        allow_hydrogen
            .allowed_models
            .push("gemini-4-hydrogen".to_string());
        let rec = recommend_route_with_health(
            &cache,
            &allow_hydrogen,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: Some("agy".to_string()),
                provider_filter: None,
                prompt_signals: None,
            },
            None,
            Some("antigravity"),
            1_500,
        );
        let cmd = rec.cli_command.as_deref().unwrap_or("");
        assert!(
            cmd.contains("Model=\"Gemini Hydrogen (High)\""),
            "expected explicit Hydrogen tier under --cli agy: {cmd}"
        );
        assert_eq!(
            rec.recommended
                .as_ref()
                .and_then(|r| r.available_via.first())
                .map(|o| o.model_arg.as_str()),
            Some("Gemini Hydrogen (High)")
        );

        // Denying `*helium*` blocks `Gemini Helium (XHigh)` native substitution.
        let mut deny_helium = ModelRoutingConfig::default();
        deny_helium.denied_models.push("*helium*".to_string());
        assert!(!cfg_allows_antigravity_native_model(
            &deny_helium,
            "Gemini Helium (XHigh)",
            Some("gemini-helium")
        ));

        // Raw qualified denial `agy/flash_lite` MUST deny `flash_lite` (never lost to normalization).
        let mut deny_raw_flash_lite = ModelRoutingConfig::default();
        deny_raw_flash_lite
            .denied_models
            .push("agy/flash_lite".to_string());
        assert!(!cfg_allows_antigravity_native_model(
            &deny_raw_flash_lite,
            "flash_lite",
            Some("gemini-3-8-flash-lite")
        ));

        // Non-equivalent canonical variant `gemini-helium-lite` MUST NOT map to or authorize
        // `Gemini Helium (XHigh)`!
        let mut allow_only_helium_lite = ModelRoutingConfig::default();
        allow_only_helium_lite
            .allowed_models
            .push("gemini-helium-lite".to_string());
        assert!(!cfg_allows_antigravity_native_model(
            &allow_only_helium_lite,
            "Gemini Helium (XHigh)",
            Some("gemini-helium-lite")
        ));
        assert!(
            antigravity_subagent_spec(
                RoutingRole::Executor,
                ModelBand::Band1Workhorse,
                false,
                Some("gemini-helium-lite"),
                Some("high"),
            )
            .is_none(),
            "unmapped Band-1 workhorse must return None rather than ambiguous alias or inherit"
        );

        // Flash-lite spec emits `flash_lite`.
        let (_, _, flash_lite) = antigravity_subagent_spec(
            RoutingRole::Scout,
            ModelBand::Band2Scout,
            false,
            Some("gemini-3-8-flash-lite"),
            Some("low"),
        )
        .expect("flash_lite spec");
        assert_eq!(flash_lite, "flash_lite");
    }

    #[test]
    fn alternatives_pool_exposes_up_to_twelve_and_pi_roam_normalizes_to_pi() {
        assert_eq!(normalize_provider_cli("pi-roam"), "pi");
        assert_eq!(normalize_provider_cli("roam"), "pi");
        assert_eq!(normalize_active_harness("pi-roam").as_deref(), Some("pi"));
        assert_eq!(normalize_active_harness("roam").as_deref(), Some("pi"));

        let mut cache = sample_cache();
        for i in 0..10 {
            let key = format!("gemini-worker-{i}");
            cache.variants.push(CatalogModelVariant {
                canonical_key: key.clone(),
                display_name: format!("Gemini Worker {i}"),
                family: "google".to_string(),
                effort: "high".to_string(),
                scores: AxisScores {
                    coding: Some(61.0 + f64::from(i) * 0.1),
                    general: Some(65.0),
                    autonomy: Some(65.0),
                    writing: Some(70.0),
                },
                speed_tok_s: Some(150.0 + f64::from(i) * 5.0),
                input_per_1m: Some(1.0 + f64::from(i) * 0.05),
                output_per_1m: Some(5.0 + f64::from(i) * 0.2),
                cache_read_per_1m: Some(0.1),
                cache_write_per_1m: None,
                effective_cost_per_1m: compute_effective_agentic_cost_per_1m(
                    Some(1.0 + f64::from(i) * 0.05),
                    Some(5.0 + f64::from(i) * 0.2),
                    Some(0.1),
                    "high",
                ),
                context_length: Some(200_000),
                created_epoch_s: None,
                supported_efforts: vec!["high".into()],
                sources: vec!["openrouter".into()],
                openrouter_id: None,
                supports_tools: None,
            });
            if let Some(pi_cli) = cache.detected_clis.iter_mut().find(|c| c.name == "pi") {
                pi_cli.models.push(CliModelAccess {
                    cli: "pi".to_string(),
                    cli_model_id: format!("google/{key}"),
                    canonical_key: key,
                    supported_efforts: vec!["high".into()],
                    provider_prefix: Some("google".into()),
                });
            }
        }
        let cfg = ModelRoutingConfig::default();
        let rec = recommend_route(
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
                any_family: false,
                cli_filter: Some("pi".to_string()),
                provider_filter: None,
                prompt_signals: None,
            },
            true,
            false,
            1_500,
        );
        assert!(
            rec.alternatives.len() > 3 && rec.alternatives.len() <= 12,
            "expected 4..=12 alternatives for Pi Roam intersection, got {}",
            rec.alternatives.len()
        );
        let human = format_route_human(&rec);
        let alt_bullet_count = human
            .lines()
            .filter(|line| line.starts_with("  - "))
            .count();
        assert_eq!(
            alt_bullet_count, 3,
            "human output should remain concise at 3 alternatives"
        );
    }

    #[test]
    fn catalog_pool_routes_without_local_clis_while_enforcing_allowlists() {
        let mut cache = sample_cache();
        cache.detected_clis.clear();
        let mut cfg = ModelRoutingConfig::default();

        // 1. Even with zero detected local CLIs, catalog_pool routes allowed Band-1 Google workhorse.
        let rec = recommend_route_with_context(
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            RouteContext {
                health: None,
                active_harness: Some("pi-roam"),
                cache_hit: true,
                stale_fallback: false,
                now_epoch_s: 1_500,
                catalog_pool: true,
                require_tools: false,
            },
        );
        assert_eq!(
            rec.recommended.as_ref().map(|r| r.canonical_key.as_str()),
            Some("gemini-helium")
        );

        // 2. Denied model in `[model_routing]` is strictly excluded in catalog_pool mode.
        cfg.denied_models.push("*helium*".to_string());
        let after_deny = recommend_route_with_context(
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
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            RouteContext {
                health: None,
                active_harness: Some("pi-roam"),
                cache_hit: true,
                stale_fallback: false,
                now_epoch_s: 1_500,
                catalog_pool: true,
                require_tools: false,
            },
        );
        assert_ne!(
            after_deny
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("gemini-helium")
        );

        // 3. Denied `pi` CLI blocks `pi-roam` catalog_pool routing cleanly.
        let mut deny_pi = ModelRoutingConfig::default();
        deny_pi.denied_clis.push("pi".to_string());
        let denied = recommend_route_with_context(
            &cache,
            &deny_pi,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            RouteContext {
                health: None,
                active_harness: Some("pi-roam"),
                cache_hit: true,
                stale_fallback: false,
                now_epoch_s: 1_500,
                catalog_pool: true,
                require_tools: false,
            },
        );
        assert!(denied.recommended.is_none());
        assert_eq!(denied.cli.as_deref(), Some("unavailable"));
        assert_eq!(denied.policy.denied_clis, vec!["pi".to_string()]);

        // 4. Active `pi` provider-health cooldown ALSO blocks `pi-roam` catalog_pool routing!
        let mut pi_cooling = ProviderHealthState::default();
        pi_cooling.cooldowns.insert(
            "pi".to_string(),
            ProviderCooldown {
                cli: "pi".to_string(),
                reason: "quota".to_string(),
                recorded_at_unix: 1_000,
                expires_at_unix: 5_000,
                detail: None,
            },
        );
        let cooling_rec = recommend_route_with_context(
            &cache,
            &ModelRoutingConfig::default(),
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                task: Some(RoutingTask::Bugfix),
                current_model: Some("google/gemini-4-neon".to_string()),
                stuck_attempts: 0,
                need_alt: false,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            RouteContext {
                health: Some(&pi_cooling),
                active_harness: Some("pi-roam"),
                cache_hit: true,
                stale_fallback: false,
                now_epoch_s: 1_500,
                catalog_pool: true,
                require_tools: false,
            },
        );
        assert!(cooling_rec.recommended.is_none());
        assert_eq!(cooling_rec.cli.as_deref(), Some("unavailable"));
        assert!(
            cooling_rec
                .skipped_unhealthy
                .iter()
                .any(|s| s.contains("pi"))
        );
    }

    #[test]
    fn vertex_hosted_and_contradictory_provider_model_lineage_preserves_critic_independence() {
        // Vertex-hosted Claude resolves to `anthropic` (NOT `google`)!
        assert_eq!(
            infer_model_family("google-vertex/claude-opus-5-6"),
            "anthropic"
        );
        assert_eq!(infer_model_family("google-vertex/gemini-4-neon"), "google");
        assert_eq!(
            infer_model_family("google-vertex/unknown-custom-v1"),
            "other"
        );
        // Contradictory direct provider vs model lineage fails closed to `other`.
        assert_eq!(infer_model_family("google/claude-opus-5-6"), "other");
        assert_eq!(infer_model_family("openai/gemini-4-neon"), "other");
        assert_eq!(infer_model_family("anthropic/claude-fable-5"), "anthropic");

        // End-to-end check: Vertex-hosted Claude parent + `--need-alt` MUST NOT select Anthropic
        // Claude Fable as a cross-family critic!
        let mut cache = sample_cache();
        cache.variants.push(CatalogModelVariant {
            canonical_key: "claude-fable-5".to_string(),
            display_name: "Claude Fable 5".to_string(),
            family: "anthropic".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(98.0),
                general: Some(98.0),
                autonomy: Some(98.0),
                writing: Some(98.0),
            },
            speed_tok_s: Some(80.0),
            input_per_1m: Some(5.0),
            output_per_1m: Some(25.0),
            cache_read_per_1m: Some(0.5),
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(8.5),
            context_length: Some(200_000),
            created_epoch_s: None,
            supported_efforts: vec!["high".into()],
            sources: vec!["openrouter".into()],
            openrouter_id: None,
            supports_tools: None,
        });
        let rec = recommend_route_with_context(
            &cache,
            &ModelRoutingConfig::default(),
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("google-vertex/claude-opus-5-6".to_string()),
                stuck_attempts: 0,
                need_alt: true,
                same_family: false,
                any_family: false,
                cli_filter: None,
                provider_filter: None,
                prompt_signals: None,
            },
            RouteContext {
                health: None,
                active_harness: Some("pi-roam"),
                cache_hit: true,
                stale_fallback: false,
                now_epoch_s: 1_500,
                catalog_pool: true,
                require_tools: false,
            },
        );
        assert_eq!(rec.current_family.as_deref(), Some("anthropic"));
        assert_eq!(rec.achieved_cross_family, Some(true));
        assert_ne!(
            rec.recommended.as_ref().map(|r| r.family.as_str()),
            Some("anthropic"),
            "Vertex-hosted Claude parent must never receive an Anthropic critic"
        );
    }

    #[test]
    fn shared_family_inference_conformance_corpus_matches_ts_selectors() {
        let cases: &[(&str, &str)] = &[
            ("anthropic/claude-opus-5-6", "anthropic"),
            ("google-vertex/claude-opus-5-6", "anthropic"),
            ("google-vertex/gemini-4-neon", "google"),
            (
                "google-vertex/publishers/anthropic/models/claude-opus-5-6",
                "anthropic",
            ),
            (
                "amazon-bedrock/us.anthropic.claude-sonnet-4-5-v1:0",
                "anthropic",
            ),
            ("amazon-bedrock/eu.meta.llama3-3-70b-instruct-v1:0", "meta"),
            ("amazon-bedrock/us.amazon.nova-pro-v1:0", "other"),
            ("google/claude-opus-5-6", "other"),
            ("deepseek/claude-opus-5-6", "other"),
            ("anthropic/gpt-6.3-astra", "other"),
            ("openai/gemini-4-neon", "other"),
            ("openrouter/deepseek/claude-opus-5-6", "other"),
            ("openrouter/anthropic/claude-opus-5-6", "anthropic"),
            ("openrouter/openai/gpt-6.3-astra", "openai"),
            ("openrouter/google/gemini-helium", "google"),
            ("google-ai-ultra/gemini-4-neon", "google"),
            ("google-ai-ultra/custom-google-model", "google"),
            ("deepseek/deepseek-r1", "deepseek"),
            ("x-ai/grok-4", "xai"),
            ("agy/Gemini Helium (XHigh)", "google"),
            ("agy/Orchestrator (Neon)", "google"),
            ("agy/pro (high)", "google"),
            ("google-vertex/pro (xhigh)", "google"),
            ("deepseek/flash_low", "other"),
            ("deepseek/flash-lite_medium", "other"),
            ("anthropic/flash (low)", "other"),
            ("agy/claude-opus-5-6", "anthropic"),
            ("agy/antigravity-claude-opus-5-6", "anthropic"),
            ("custom/mystery-model", "other"),
            ("google-vertex/mystery-model", "other"),
            ("qwen/qwen3-coder", "qwen"),
            ("mistral/codestral-latest", "mistral"),
            ("zhipu/glm-5", "zhipu"),
            ("moonshot/kimi-k2", "moonshot"),
            ("openai-codex/gpt-6.3-astra", "openai"),
            ("google/gemini-3-8-flash", "google"),
        ];
        for &(input, expected) in cases {
            assert_eq!(
                infer_model_family(input),
                expected,
                "family mismatch for {input}"
            );
        }
    }

    #[test]
    fn antigravity_critic_fallback_labels_pro_as_band0_apex_across_lookup_and_extraction() {
        let empty_cache = ModelBandsCache {
            schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
            fetched_at_epoch_s: 1_000,
            cache_ttl_secs: 14_400,
            config_fingerprint: "empty".to_string(),
            sources_status: BTreeMap::new(),
            detected_clis: Vec::new(),
            variants: Vec::new(),
        };
        for task in [
            RoutingTask::Lookup,
            RoutingTask::Extraction,
            RoutingTask::Security,
        ] {
            let rec = recommend_route_with_context(
                &empty_cache,
                &ModelRoutingConfig::default(),
                &RouteRequest {
                    role: RoutingRole::Critic,
                    explicit_role: true,
                    task: Some(task),
                    current_model: Some("anthropic/claude-opus-5-6".to_string()),
                    stuck_attempts: 0,
                    need_alt: true,
                    same_family: false,
                    any_family: false,
                    cli_filter: None,
                    provider_filter: None,
                    prompt_signals: None,
                },
                RouteContext {
                    health: None,
                    active_harness: Some("antigravity"),
                    cache_hit: true,
                    stale_fallback: false,
                    now_epoch_s: 1_500,
                    catalog_pool: false,
                    require_tools: false,
                },
            );
            let chosen = rec
                .recommended
                .as_ref()
                .expect("expected native pro fallback");
            assert_eq!(chosen.canonical_key, "antigravity-pro");
            assert_eq!(
                chosen.band,
                ModelBand::Band0Apex,
                "Antigravity `pro` critic fallback for {task:?} must be labeled band0-apex"
            );
        }
    }

    #[test]
    fn validated_cache_reader_rejects_wrong_schema_and_warm_cache_expires_preserved_inventory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = FireclickHome::from_path(dir.path().to_path_buf());
        let cache_path = model_bands_cache_path(&home);
        fs::create_dir_all(cache_path.parent().expect("parent")).expect("mkdir");

        // Wrong schema version is rejected by shared `read_validated_model_bands_cache`.
        let wrong_schema = ModelBandsCache {
            schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION + 99,
            fetched_at_epoch_s: 1_000,
            cache_ttl_secs: 14_400,
            config_fingerprint: "wrong".to_string(),
            sources_status: BTreeMap::new(),
            detected_clis: Vec::new(),
            variants: Vec::new(),
        };
        fs::write(
            &cache_path,
            serde_json::to_string(&wrong_schema).expect("json"),
        )
        .expect("write");
        assert!(read_validated_model_bands_cache(&cache_path).is_none());

        // Valid schema with warm cache (<4h old) carrying >24h expired preserved subprocess
        // inventory MUST clear those expired models during warm-cache sanitization!
        let mut config =
            ResolvedConfig::load_for_home(dir.path(), &home, &|_| None).expect("config");
        config.model_routing.cache_ttl_secs = 14_400;
        let now_s = jiff::Timestamp::now().as_second();
        let fast_clis = discover_local_clis(&config.model_routing, false);
        let aa_sig = aa_key_source_signature(&config, &home);
        let fp = compute_config_fingerprint(&config.model_routing, &fast_clis, &aa_sig);
        let mut detected = fast_clis.clone();
        if let Some(first_cli) = detected
            .iter_mut()
            .find(|c| c.name != "fireclick-decisions")
        {
            first_cli.models = vec![CliModelAccess {
                cli: first_cli.name.clone(),
                cli_model_id: "stale/preserved-model".to_string(),
                canonical_key: "preserved-model".to_string(),
                supported_efforts: vec!["high".into()],
                provider_prefix: None,
            }];
            first_cli.discovery_source = format!(
                "cli-probe (preserved since {})",
                now_s - MAX_PRESERVED_CLI_CACHE_AGE_SECS - 120
            );
            let target_name = first_cli.name.clone();
            let warm_cache = ModelBandsCache {
                schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
                fetched_at_epoch_s: now_s - 60,
                cache_ttl_secs: 14_400,
                config_fingerprint: fp,
                sources_status: BTreeMap::new(),
                detected_clis: detected,
                variants: Vec::new(),
            };
            fs::write(
                &cache_path,
                serde_json::to_string(&warm_cache).expect("json"),
            )
            .expect("write");
            let (loaded, hit, stale) =
                load_or_refresh_model_bands(&config, &home, false).expect("warm cache hit");
            assert!(hit);
            assert!(!stale);
            let cli_after = loaded
                .detected_clis
                .iter()
                .find(|c| c.name == target_name)
                .expect("cli retained");
            assert!(
                cli_after.models.is_empty(),
                "warm-cache return must expire >24h preserved subprocess inventory"
            );
        }
    }

    #[test]
    fn openrouter_exclusions_canonicalization_provider_priority_and_tool_gating() {
        // 1. OpenRouter alias, suffix, and meta-router exclusions.
        for excluded in [
            "~anthropic/claude-opus-latest",
            "openrouter/~google/gemini-helium-latest",
            "anthropic/claude-opus-5.6:batch",
            "z-ai/glm-5.3:free",
            "deepseek/deepseek-v4.1-flash:tee",
            "google/gemini-3-flash:nitro",
            "openai/gpt-6:floor",
            "anthropic/claude-opus-5.6:exacto",
            "openai/gpt-6:extended",
            "openrouter/auto",
            "openrouter/auto-code",
            "auto",
            "auto-code",
            "bodybuilder",
            "free",
        ] {
            assert!(
                is_excluded_openrouter_variant(excluded),
                "expected OpenRouter exclusion for {excluded}"
            );
        }
        for kept in [
            "anthropic/claude-opus-5.6",
            "deepseek/deepseek-v4.1-flash",
            "mistralai/mistral-5-flash",
            "qwen/qwen4-max",
            "moonshotai/kimi-k3.2-flash",
            "z-ai/glm-5.3",
            "amazon/ergo-1.0",
            "tencent/hy4",
        ] {
            assert!(
                !is_excluded_openrouter_variant(kept),
                "canonical OpenRouter slug must not be excluded: {kept}"
            );
        }

        // 2. Canonicalization unifies OpenRouter, Epoch AI, and Artificial Analysis naming splits.
        assert_eq!(normalize_model_key("Qwen 3.8 Max"), "qwen3-8-max");
        assert_eq!(normalize_model_key("qwen/qwen3-8-27b"), "qwen3-8-27b");
        assert_eq!(normalize_model_key("Qwen 3.8 27B"), "qwen3-8-27b");
        assert_eq!(normalize_model_key("Qwen 3.6 Plus"), "qwen3-6-plus");
        assert_eq!(normalize_model_key("Qwen 4 Max"), "qwen4-max");
        assert_eq!(normalize_model_key("Mistral 5.0 Flash"), "mistral-5-flash");
        assert_eq!(
            normalize_model_key("mistralai/mistral-5-flash"),
            "mistral-5-flash"
        );
        assert_eq!(normalize_model_key("Mistral 5.0 Nano"), "mistral-5-nano");
        assert_eq!(
            normalize_model_key("mistralai/mistral-large-4.0"),
            "mistral-large-4"
        );
        assert_eq!(
            normalize_model_key("Mistral Small 3.1"),
            "mistral-small-3-1"
        );
        assert_eq!(normalize_model_key("Tencent Hy4"), "hy4");
        assert_eq!(normalize_model_key("tencent/hy4-flash"), "hy4-flash");
        assert_eq!(normalize_model_key("Tencent Hy4 Flash"), "hy4-flash");
        assert_eq!(normalize_model_key("Amazon Ergo"), "ergo");
        assert_eq!(normalize_model_key("amazon/ergo-1.0"), "ergo");

        // 3. Direct first-party providers inside `pi` (`xai/grok-4.7`) sort ahead of
        //    `openrouter/x-ai/grok-4.7` instead of losing alphabetically ('o' < 'x').
        let cache = ModelBandsCache {
            schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
            fetched_at_epoch_s: 1_000,
            cache_ttl_secs: 14_400,
            config_fingerprint: "or-test".to_string(),
            sources_status: BTreeMap::new(),
            detected_clis: vec![
                DetectedCli {
                    name: "agy".to_string(),
                    binary_path: "antigravity-builtin".to_string(),
                    binary_mtime_secs: 0,
                    allowed: true,
                    discovery_source: "catalog-family:google".to_string(),
                    models: vec![
                        CliModelAccess {
                            cli: "agy".to_string(),
                            cli_model_id: "gemini-4-neon".to_string(),
                            canonical_key: "gemini-4-neon".to_string(),
                            supported_efforts: vec!["xhigh".into()],
                            provider_prefix: Some("google".into()),
                        },
                        CliModelAccess {
                            cli: "agy".to_string(),
                            cli_model_id: "gemini-3-8-flash".to_string(),
                            canonical_key: "gemini-3-8-flash".to_string(),
                            supported_efforts: vec!["low".into()],
                            provider_prefix: Some("google".into()),
                        },
                    ],
                },
                DetectedCli {
                    name: "pi".to_string(),
                    binary_path: "/opt/bin/pi".to_string(),
                    binary_mtime_secs: 1,
                    allowed: true,
                    discovery_source: "pi --list-models".to_string(),
                    models: vec![
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "openrouter/x-ai/grok-4.7".to_string(),
                            canonical_key: "grok-4-7".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("openrouter".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "xai/grok-4.7".to_string(),
                            canonical_key: "grok-4-7".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("xai".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "openrouter/deepseek/deepseek-v4.1-flash".to_string(),
                            canonical_key: "deepseek-v4-1-flash".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("openrouter".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "openrouter/mistralai/mistral-5-flash".to_string(),
                            canonical_key: "mistral-5-flash".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("openrouter".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "openrouter/custom/no-tools-scout".to_string(),
                            canonical_key: "no-tools-scout".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("openrouter".into()),
                        },
                    ],
                },
            ],
            variants: vec![
                CatalogModelVariant {
                    canonical_key: "gemini-4-neon".to_string(),
                    display_name: "Gemini 4 Neon".to_string(),
                    family: "google".to_string(),
                    effort: "xhigh".to_string(),
                    scores: AxisScores {
                        coding: Some(100.0),
                        general: Some(95.0),
                        autonomy: Some(94.0),
                        writing: Some(96.0),
                    },
                    speed_tok_s: Some(110.0),
                    input_per_1m: Some(3.0),
                    output_per_1m: Some(15.0),
                    cache_read_per_1m: Some(0.15),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(3.0),
                    context_length: Some(1_000_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["xhigh".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("google/gemini-4-neon".into()),
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "grok-4-7".to_string(),
                    display_name: "Grok 4.7".to_string(),
                    family: "xai".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(92.0),
                        general: Some(92.0),
                        autonomy: Some(91.0),
                        writing: Some(89.0),
                    },
                    speed_tok_s: Some(95.0),
                    input_per_1m: Some(2.0),
                    output_per_1m: Some(10.0),
                    cache_read_per_1m: Some(0.2),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(2.0),
                    context_length: Some(500_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("x-ai/grok-4.7".into()),
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "gemini-3-8-flash".to_string(),
                    display_name: "Gemini 3.8 Flash".to_string(),
                    family: "google".to_string(),
                    effort: "low".to_string(),
                    scores: AxisScores {
                        coding: Some(75.0),
                        general: Some(75.0),
                        autonomy: Some(74.0),
                        writing: Some(74.0),
                    },
                    speed_tok_s: Some(115.0),
                    input_per_1m: Some(0.25),
                    output_per_1m: Some(1.5),
                    cache_read_per_1m: Some(0.025),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(0.56),
                    context_length: Some(1_000_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["low".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("google/gemini-3.8-flash".into()),
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "deepseek-v4-1-flash".to_string(),
                    display_name: "DeepSeek V4.1 Flash".to_string(),
                    family: "deepseek".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(80.3),
                        general: Some(78.0),
                        autonomy: Some(78.0),
                        writing: Some(76.0),
                    },
                    speed_tok_s: Some(218.0),
                    input_per_1m: Some(0.1),
                    output_per_1m: Some(0.4),
                    cache_read_per_1m: Some(0.01),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(0.057),
                    context_length: Some(1_000_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("deepseek/deepseek-v4.1-flash".into()),
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "mistral-5-flash".to_string(),
                    display_name: "Mistral 5 Flash".to_string(),
                    family: "mistral".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(74.0),
                        general: Some(74.0),
                        autonomy: Some(72.0),
                        writing: Some(73.0),
                    },
                    speed_tok_s: Some(180.0),
                    input_per_1m: Some(0.08),
                    output_per_1m: Some(0.24),
                    cache_read_per_1m: Some(0.01),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(0.049),
                    context_length: Some(1_000_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("mistralai/mistral-5-flash".into()),
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "no-tools-scout".to_string(),
                    display_name: "Chat-Only Ultra Cheap".to_string(),
                    family: "other".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(81.0),
                        general: Some(81.0),
                        autonomy: Some(81.0),
                        writing: Some(89.5),
                    },
                    speed_tok_s: Some(400.0),
                    input_per_1m: Some(0.01),
                    output_per_1m: Some(0.02),
                    cache_read_per_1m: Some(0.001),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(0.005),
                    context_length: Some(128_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("custom/no-tools-scout".into()),
                    supports_tools: Some(false),
                },
            ],
        };

        let cfg = ModelRoutingConfig::default();
        let bands = cluster_variants_into_bands(
            &cache.variants,
            &cache.detected_clis,
            &cfg,
            RoutingAxis::Coding,
            true,
        );
        let grok = bands
            .iter()
            .find(|c| c.canonical_key == "grok-4-7")
            .expect("grok present");
        assert_eq!(
            grok.available_via.first().map(|o| o.model_arg.as_str()),
            Some("xai/grok-4.7"),
            "direct xai/grok-4.7 must sort ahead of openrouter/x-ai/grok-4.7"
        );

        // 4. Default open-frontier scout route requires NO opt-in for available cheap open
        //    models (picks fastest/cheapest Pareto leader `mistral-5-flash` or `deepseek-v4-1-flash`
        //    via lean `pi -p`), while explicit `--same-family` pins to Google native `gemini-3-8-flash`
        //    and agentic scouts always exclude `no-tools-scout` (`supports_tools: Some(false)`).
        let scout_rec = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                current_model: Some("google-ai-ultra/gemini-4-neon".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(scout_rec.family_mode, "open-frontier");
        assert_eq!(scout_rec.harness_camp.as_deref(), Some("first-party"));
        assert!(
            matches!(
                scout_rec
                    .recommended
                    .as_ref()
                    .map(|r| r.canonical_key.as_str()),
                Some("mistral-5-flash" | "deepseek-v4-1-flash")
            ),
            "default scout must select cheap open Pareto winner without opt-in: {:?}",
            scout_rec.recommended
        );
        assert!(
            scout_rec
                .cli_command
                .as_deref()
                .is_some_and(|c| c.starts_with("pi -p --no-session --no-extensions")),
            "Camp-2 external shell-out must emit lean pi-cli command: {:?}",
            scout_rec.cli_command
        );
        assert!(
            !scout_rec
                .openrouter_alternatives
                .iter()
                .any(|a| a.canonical_key == "no-tools-scout"),
            "agentic scout must exclude supports_tools=false OpenRouter models"
        );

        let same_fam_scout = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                current_model: Some("google-ai-ultra/gemini-4-neon".into()),
                same_family: true,
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(same_fam_scout.family_mode, "in-family");
        assert_eq!(
            same_fam_scout
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("gemini-3-8-flash")
        );

        // 5. `--provider openrouter` routes directly over OpenRouter models (NOT hijacked by
        //    Antigravity native `invoke_subagent`) and respects `supports_tools=false` gating.
        let or_scout = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                current_model: Some("google-ai-ultra/gemini-4-neon".into()),
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(or_scout.family_mode, "provider-frontier");
        assert_eq!(or_scout.cli.as_deref(), Some("pi"));
        assert!(
            or_scout
                .cli_command
                .as_deref()
                .is_some_and(|c| c.contains("openrouter/")),
            "expected runnable openrouter command, got {:?}",
            or_scout.cli_command
        );
        assert_ne!(
            or_scout
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("no-tools-scout")
        );
        assert!(
            or_scout.openrouter_alternatives.is_empty(),
            "already filtered to --provider openrouter; avoid duplicate openrouter_alternatives"
        );

        // 6. Pure Writer role DOES permit `supports_tools=false` OpenRouter models.
        let or_writer = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Writer,
                explicit_role: true,
                task: Some(RoutingTask::Writing),
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(
            or_writer
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("no-tools-scout")
        );

        // 7. `--any-family` ranks cross-family Pareto leaders directly, while conflicting flags
        //    (`--any-family` + `--same-family` or `--need-alt`) fail closed cleanly.
        let any_fam = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                current_model: Some("google-ai-ultra/gemini-4-neon".into()),
                any_family: true,
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(any_fam.family_mode, "any-family");
        assert!(matches!(
            any_fam
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("deepseek-v4-1-flash" | "mistral-5-flash")
        ));

        let conflict = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                any_family: true,
                need_alt: true,
                ..RouteRequest::default()
            },
            RouteContext::default(),
        );
        assert_eq!(conflict.family_mode, "invalid-constraints");
        assert!(conflict.recommended.is_none());

        // 8. `denied_models = ["openrouter/*"]` blocks `--provider openrouter` even in
        //    `--catalog-pool` mode AND clears `openrouter_alternatives`.
        let deny_or_cfg = ModelRoutingConfig {
            denied_models: vec!["openrouter/*".into()],
            ..ModelRoutingConfig::default()
        };
        let denied_or = recommend_route_with_context(
            &cache,
            &deny_or_cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("pi-roam"),
                cache_hit: true,
                now_epoch_s: 1_500,
                catalog_pool: true,
                ..RouteContext::default()
            },
        );
        assert!(denied_or.recommended.is_none());
        assert!(denied_or.openrouter_alternatives.is_empty());

        // 9. `filter_banded_candidates_by_provider` preserves global bands while filtering to OpenRouter.
        let or_bands =
            filter_banded_candidates_by_provider(bands, Some("openrouter"), false, true, &cfg);
        assert!(or_bands.iter().all(|c| {
            !c.available_via.is_empty()
                && c.available_via
                    .iter()
                    .all(|o| o.provider.as_deref() == Some("openrouter"))
        }));
        assert!(
            or_bands
                .iter()
                .any(|c| c.canonical_key == "deepseek-v4-1-flash")
        );
        assert!(or_bands.iter().any(|c| c.canonical_key == "grok-4-7"));
    }

    #[test]
    fn openrouter_round1_validator_regression_suite() {
        // M2: ALL `openrouter/<router>` meta-routers (including auto-beta, fusion, pareto-code,
        // and double-prefixed Pi IDs) are excluded while real `<vendor>/<model>` slugs survive.
        for excluded in [
            "openrouter/auto",
            "openrouter/auto-beta",
            "openrouter/fusion",
            "openrouter/pareto-code",
            "openrouter/any-future-router",
            "openrouter/openrouter/auto-beta",
            "openrouter/openrouter/fusion",
            "openrouter/~google/gemini-helium-latest",
            "openrouter/anthropic/claude-opus-5.6:free",
            "auto-beta",
            "fusion",
            "pareto-code",
        ] {
            assert!(
                is_excluded_openrouter_variant(excluded),
                "M2: expected meta-router/variant exclusion for {excluded}"
            );
        }
        for kept in [
            "openrouter/anthropic/claude-opus-5.6",
            "openrouter/amazon/ergo-1.0",
            "anthropic/claude-opus-5.6",
            "amazon/ergo-1.0",
        ] {
            assert!(
                !is_excluded_openrouter_variant(kept),
                "M2: expected real OpenRouter model to survive: {kept}"
            );
        }

        // Build rich fixture containing:
        // - System-1 `fireclick-decisions` with OpenRouter-backed `typesafe/jev-1.14` (H2)
        // - Renamed canonical keys (`amazon/ergo-1.0` -> `ergo`, `mistral-5.0-flash` -> `mistral-5-flash`) (M1)
        // - Enterprise multi-vendor host (`github-copilot`) vs metered `openrouter` (H1)
        // - Direct `grok` CLI + OpenRouter launch option for `grok-4-20-multi-agent` with `supports_tools: Some(false)` (L3)
        // - Catalog-only OpenRouter model with no local CLI option (L1)
        let cache = ModelBandsCache {
            schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
            fetched_at_epoch_s: 1_000,
            cache_ttl_secs: 14_400,
            config_fingerprint: "r1-reg".to_string(),
            sources_status: BTreeMap::new(),
            detected_clis: vec![
                DetectedCli {
                    name: "fireclick-decisions".to_string(),
                    binary_path: "builtin".to_string(),
                    binary_mtime_secs: 0,
                    allowed: true,
                    discovery_source: "system1-decisions".to_string(),
                    models: vec![CliModelAccess {
                        cli: "fireclick-decisions".to_string(),
                        cli_model_id: "typesafe/jev-1.14".to_string(),
                        canonical_key: "jev-1-14".to_string(),
                        supported_efforts: vec!["0-tok".into()],
                        provider_prefix: Some("openrouter".into()),
                    }],
                },
                DetectedCli {
                    name: "grok".to_string(),
                    binary_path: "/opt/bin/grok".to_string(),
                    binary_mtime_secs: 1,
                    allowed: true,
                    discovery_source: "catalog-family:xai".to_string(),
                    models: vec![CliModelAccess {
                        cli: "grok".to_string(),
                        cli_model_id: "grok-4-20-multi-agent".to_string(),
                        canonical_key: "grok-4-20-multi-agent".to_string(),
                        supported_efforts: vec!["high".into()],
                        provider_prefix: Some("xai".into()),
                    }],
                },
                DetectedCli {
                    name: "pi".to_string(),
                    binary_path: "/opt/bin/pi".to_string(),
                    binary_mtime_secs: 1,
                    allowed: true,
                    discovery_source: "pi --list-models".to_string(),
                    models: vec![
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "openrouter/anthropic/claude-opus-5.6".to_string(),
                            canonical_key: "claude-opus-5-6".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("openrouter".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "github-copilot/claude-opus-5.6".to_string(),
                            canonical_key: "claude-opus-5-6".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("github-copilot".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "openrouter/amazon/ergo-1.0".to_string(),
                            canonical_key: "ergo".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("openrouter".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "openrouter/google/gemini-4-neon".to_string(),
                            canonical_key: "gemini-4-neon".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("openrouter".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "google-ai-ultra/gemini-4-neon".to_string(),
                            canonical_key: "gemini-4-neon".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("google-ai-ultra".into()),
                        },
                        CliModelAccess {
                            cli: "pi".to_string(),
                            cli_model_id: "openrouter/x-ai/grok-4.20-multi-agent".to_string(),
                            canonical_key: "grok-4-20-multi-agent".to_string(),
                            supported_efforts: vec!["high".into()],
                            provider_prefix: Some("openrouter".into()),
                        },
                    ],
                },
            ],
            variants: vec![
                CatalogModelVariant {
                    canonical_key: "jev-1-14".to_string(),
                    display_name: "Jev 1.14 (System-1)".to_string(),
                    family: "other".to_string(),
                    effort: "0-tok".to_string(),
                    scores: AxisScores::default(),
                    speed_tok_s: None,
                    input_per_1m: Some(0.05),
                    output_per_1m: Some(0.0),
                    cache_read_per_1m: Some(0.01),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(0.05),
                    context_length: Some(128_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["0-tok".into()],
                    sources: vec!["system1-decisions".into()],
                    openrouter_id: Some("typesafe/jev-1.14".into()),
                    supports_tools: Some(false),
                },
                CatalogModelVariant {
                    canonical_key: "claude-opus-5-6".to_string(),
                    display_name: "Claude Opus 5.6".to_string(),
                    family: "anthropic".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(98.0),
                        general: Some(98.0),
                        autonomy: Some(97.0),
                        writing: Some(98.0),
                    },
                    speed_tok_s: Some(85.0),
                    input_per_1m: Some(5.0),
                    output_per_1m: Some(25.0),
                    cache_read_per_1m: Some(0.5),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(3.5),
                    context_length: Some(1_000_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("anthropic/claude-opus-5.6".into()),
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "gemini-4-neon".to_string(),
                    display_name: "Gemini 4 Neon".to_string(),
                    family: "google".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(99.0),
                        general: Some(98.0),
                        autonomy: Some(96.0),
                        writing: Some(95.0),
                    },
                    speed_tok_s: Some(115.0),
                    input_per_1m: Some(3.0),
                    output_per_1m: Some(15.0),
                    cache_read_per_1m: Some(0.15),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(2.0),
                    context_length: Some(1_000_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("google/gemini-4-neon".into()),
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "ergo".to_string(),
                    display_name: "Amazon Ergo".to_string(),
                    family: "other".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(74.0),
                        general: Some(74.0),
                        autonomy: Some(72.0),
                        writing: Some(73.0),
                    },
                    speed_tok_s: Some(327.0),
                    input_per_1m: Some(0.1),
                    output_per_1m: Some(0.4),
                    cache_read_per_1m: Some(0.01),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(0.06),
                    context_length: Some(500_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("amazon/ergo-1.0".into()),
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "grok-4-20-multi-agent".to_string(),
                    display_name: "Grok 4.20 Multi-Agent".to_string(),
                    family: "xai".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(96.0),
                        general: Some(95.0),
                        autonomy: Some(95.0),
                        writing: Some(90.0),
                    },
                    speed_tok_s: Some(90.0),
                    input_per_1m: Some(2.0),
                    output_per_1m: Some(10.0),
                    cache_read_per_1m: Some(0.2),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(1.8),
                    context_length: Some(500_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into(), "epoch-cursorbench".into()],
                    openrouter_id: Some("x-ai/grok-4.20-multi-agent".into()),
                    supports_tools: Some(false),
                },
                CatalogModelVariant {
                    canonical_key: "catalog-only-deepseek".to_string(),
                    display_name: "Catalog Only DeepSeek".to_string(),
                    family: "deepseek".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(82.0),
                        general: Some(80.0),
                        autonomy: Some(78.0),
                        writing: Some(77.0),
                    },
                    speed_tok_s: Some(200.0),
                    input_per_1m: Some(0.1),
                    output_per_1m: Some(0.4),
                    cache_read_per_1m: Some(0.01),
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(0.06),
                    context_length: Some(500_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".into()],
                    sources: vec!["openrouter".into()],
                    openrouter_id: Some("deepseek/catalog-only-deepseek".into()),
                    supports_tools: Some(true),
                },
            ],
        };

        let open_cfg = ModelRoutingConfig::default();

        // H1 (Rust provider ranking): enterprise `github-copilot` sorts ahead of metered `openrouter`.
        let bands = cluster_variants_into_bands(
            &cache.variants,
            &cache.detected_clis,
            &open_cfg,
            RoutingAxis::Coding,
            true,
        );
        let opus = bands
            .iter()
            .find(|c| c.canonical_key == "claude-opus-5-6")
            .expect("opus present");
        assert_eq!(
            opus.available_via.first().map(|o| o.model_arg.as_str()),
            Some("github-copilot/claude-opus-5.6"),
            "H1: enterprise github-copilot must sort ahead of metered openrouter"
        );

        // H2: `denied_models = ["openrouter/*"]` (and `denied_clis = ["pi"]`) NEVER returns
        // System-1 `typesafe/jev-1.14` for director/executor/critic/scout (nor under extraction
        // when `openrouter/*` is denied!).
        let deny_or_cfg = ModelRoutingConfig {
            denied_models: vec!["openrouter/*".into()],
            ..ModelRoutingConfig::default()
        };
        for role in [
            RoutingRole::Director,
            RoutingRole::Executor,
            RoutingRole::Scout,
            RoutingRole::Critic,
        ] {
            let rec = recommend_route_with_context(
                &cache,
                &deny_or_cfg,
                &RouteRequest {
                    role,
                    explicit_role: true,
                    current_model: Some("anthropic/claude-opus-5-6".into()),
                    provider_filter: Some("openrouter".into()),
                    ..RouteRequest::default()
                },
                RouteContext {
                    cache_hit: true,
                    now_epoch_s: 1_500,
                    ..RouteContext::default()
                },
            );
            assert!(
                rec.recommended.is_none(),
                "H2: denied_models=[openrouter/*] must never return System-1 for {role:?}, got {:?}",
                rec.recommended
            );
            assert_ne!(rec.achieved_cross_family, Some(true));
        }
        let deny_or_extraction = recommend_route_with_context(
            &cache,
            &deny_or_cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                task: Some(RoutingTask::Extraction),
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext::default(),
        );
        assert!(
            deny_or_extraction.recommended.is_none(),
            "H2: denied_models=[openrouter/*] must also deny OpenRouter-backed jev-1.14 on extraction"
        );
        let deny_pi_cfg = ModelRoutingConfig {
            denied_clis: vec!["pi".into()],
            ..ModelRoutingConfig::default()
        };
        let deny_pi_scout = recommend_route_with_context(
            &cache,
            &deny_pi_cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext::default(),
        );
        assert!(
            deny_pi_scout.recommended.is_none(),
            "H2: denied_clis=[pi] must never return System-1 jev-1.14 for agent scout"
        );

        // M1: Pre-alias deny rule `denied_models = ["ergo-1-0"]` blocks `openrouter/amazon/ergo-1.0`.
        let deny_ergo_cfg = ModelRoutingConfig {
            denied_models: vec!["ergo-1-0".into()],
            ..ModelRoutingConfig::default()
        };
        let ergo_bands = cluster_variants_into_bands(
            &cache.variants,
            &cache.detected_clis,
            &deny_ergo_cfg,
            RoutingAxis::Coding,
            true,
        );
        assert!(
            !ergo_bands.iter().any(|c| c.canonical_key == "ergo"),
            "M1: denied_models=[ergo-1-0] must block canonicalized ergo"
        );

        // M3: Contradictory/unknown `--current-model` on `--role critic` (even without `--need-alt`)
        // FAILS CLOSED with accurate reason instead of failing open labelled `cross-family-alt`.
        let bad_parent_critic = recommend_route_with_context(
            &cache,
            &open_cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                current_model: Some("google/claude-opus-5-6".into()),
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert!(
            bad_parent_critic.recommended.is_none(),
            "M3: contradictory parent must fail closed"
        );
        assert!(bad_parent_critic.alternatives.is_empty());
        assert!(bad_parent_critic.openrouter_alternatives.is_empty());
        assert_eq!(bad_parent_critic.family_mode, "cross-family-unavailable");
        assert_eq!(bad_parent_critic.achieved_cross_family, Some(false));
        assert!(
            bad_parent_critic
                .reasons
                .iter()
                .any(|r| r.contains("google/claude-opus-5-6")),
            "M3: reason must accurately cite contradictory --current-model: {:?}",
            bad_parent_critic.reasons
        );

        // M3b: `--role critic` with NO `--current-model` must NOT be falsely labelled `cross-family-alt`.
        let no_parent_critic = recommend_route_with_context(
            &cache,
            &open_cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(no_parent_critic.family_mode, "unverified-parent-family");
        assert_eq!(no_parent_critic.achieved_cross_family, Some(false));

        // L1: `bands --all --provider openrouter` with `allowed_families = ["google"]` treats
        // disallowed rows consistently (both with and without local launch options) and marks
        // `allowed` truthfully.
        let google_only_cfg = ModelRoutingConfig {
            allowed_families: vec!["google".into()],
            ..ModelRoutingConfig::default()
        };
        let all_bands = cluster_variants_into_bands(
            &cache.variants,
            &cache.detected_clis,
            &google_only_cfg,
            RoutingAxis::Coding,
            false,
        );
        let all_or = filter_banded_candidates_by_provider(
            all_bands,
            Some("openrouter"),
            true,
            false,
            &google_only_cfg,
        );
        assert!(
            all_or
                .iter()
                .any(|c| c.canonical_key == "catalog-only-deepseek" && !c.allowed),
            "L1: bands --all --provider openrouter must include disallowed catalog-only rows consistently"
        );
        assert!(
            all_or
                .iter()
                .any(|c| c.canonical_key == "gemini-4-neon" && c.allowed),
            "L1: allowed Google row must remain allowed=true"
        );

        // L2: `--any-family --role critic` MUST NEVER disable mandatory cross-family independence!
        let any_fam_critic = recommend_route_with_context(
            &cache,
            &open_cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                current_model: Some("google/gemini-4-neon".into()),
                any_family: true,
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(any_fam_critic.family_mode, "cross-family-alt");
        assert_eq!(any_fam_critic.achieved_cross_family, Some(true));
        assert_ne!(
            any_fam_critic
                .recommended
                .as_ref()
                .map(|r| r.family.as_str()),
            Some("google")
        );
        assert!(
            any_fam_critic
                .reasons
                .iter()
                .any(|r| r.contains("mandatory cross-family independence despite --any-family")),
            "L2: --any-family --role critic must note mandatory independence precedence: {:?}",
            any_fam_critic.reasons
        );

        // L3: `supports_tools == Some(false)` prunes OpenRouter launch options for tool-requiring
        // roles while preserving direct `grok` CLI access for `grok-4-20-multi-agent`!
        let direct_grok_rec = recommend_route_with_context(
            &cache,
            &open_cfg,
            &RouteRequest {
                role: RoutingRole::Architect,
                explicit_role: true,
                current_model: Some("xai/grok-4-20-multi-agent".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(
            direct_grok_rec
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("grok-4-20-multi-agent"),
            "L3: direct grok CLI must survive OpenRouter supports_tools=false"
        );
        assert_eq!(direct_grok_rec.cli.as_deref(), Some("grok"));
        assert!(
            direct_grok_rec.recommended.as_ref().is_some_and(|r| r
                .available_via
                .iter()
                .all(|o| o.provider.as_deref() != Some("openrouter"))),
            "L3: OpenRouter launch option must be pruned when supports_tools=false"
        );

        // L4: `allowed_models = ["openrouter/*"]` routes cleanly over OpenRouter models instead of
        // returning unavailable!
        let allow_or_cfg = ModelRoutingConfig {
            allowed_models: vec!["openrouter/*".into()],
            ..ModelRoutingConfig::default()
        };
        let allow_or_rec = recommend_route_with_context(
            &cache,
            &allow_or_cfg,
            &RouteRequest {
                role: RoutingRole::Architect,
                explicit_role: true,
                current_model: Some("google/gemini-4-neon".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(
            allow_or_rec
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("gemini-4-neon"),
            "L4: allowed_models=[openrouter/*] must route over OpenRouter launch options"
        );
        assert!(
            allow_or_rec
                .cli_command
                .as_deref()
                .is_some_and(|c| c.contains("openrouter/google/gemini-4-neon")),
            "L4: command must use openrouter/ launch option, got {:?}",
            allow_or_rec.cli_command
        );
        let avail_json = available_summary_json(&cache, &allow_or_cfg, true, false);
        let pi_row = avail_json["clis"]
            .as_array()
            .and_then(|arr| arr.iter().find(|c| c["cli"] == "pi"))
            .expect("pi row present");
        assert!(
            pi_row["allowed_model_count"].as_u64().unwrap_or(0) >= 3,
            "L4: available_summary_json must count openrouter/* models as allowed: {pi_row}"
        );

        // N1: Non-alt in-family route (`Director`) with unknown current model still honors
        // `preferred_family`, while cross-family `--role critic` with contradictory parent still fails closed!
        let pref_anthro_cfg = ModelRoutingConfig {
            preferred_family: Some("anthropic".into()),
            ..ModelRoutingConfig::default()
        };
        let non_alt_pref = recommend_route_with_context(
            &cache,
            &pref_anthro_cfg,
            &RouteRequest {
                role: RoutingRole::Director,
                explicit_role: true,
                current_model: Some("openrouter/amazon/ergo-1.0".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(
            non_alt_pref.recommended.as_ref().map(|r| r.family.as_str()),
            Some("anthropic"),
            "N1: non-alt route must still honor preferred_family when current-model family is unknown"
        );
        let alt_bad_parent_with_pref = recommend_route_with_context(
            &cache,
            &pref_anthro_cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                current_model: Some("google/claude-opus-5-6".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert!(
            alt_bad_parent_with_pref.recommended.is_none(),
            "N1/M3: critic with contradictory parent must STILL fail closed even with preferred_family set"
        );

        // N2: Bedrock & Vertex IDs normalize cleanly to canonical keys.
        assert_eq!(
            normalize_model_key("global.anthropic.claude-opus-5-6"),
            "claude-opus-5-6"
        );
        assert_eq!(
            normalize_model_key("us.anthropic.claude-sonnet-4-5-20250929-v1:0"),
            "claude-sonnet-4-5"
        );
        assert_eq!(normalize_model_key("amazon.nova-pro-v1:0"), "nova-pro");
        assert_eq!(
            normalize_model_key("publishers/anthropic/models/claude-sonnet-5-5@20260115"),
            "claude-sonnet-5-5"
        );
        // Positive control: non-Bedrock `-v1` is preserved.
        assert_eq!(normalize_model_key("deepseek-v1"), "deepseek-v1");

        // N3: Symmetric alias deny spellings (`mistral-5-0-flash`, `amazon-ergo-1-0`, `tencent-hy4`,
        // `qwen-3-8-max`) AND dashed `-preview` deny rules block their targets.
        let alias_deny_cfg = ModelRoutingConfig {
            denied_models: vec![
                "amazon-ergo-1-0".into(),
                "mistral-5-0-flash".into(),
                "tencent-hy4".into(),
                "qwen-3-8-max".into(),
                "gemini-3-1-pro-preview".into(),
            ],
            ..ModelRoutingConfig::default()
        };
        assert!(!cfg_allows_openrouter_catalog_id(
            &alias_deny_cfg,
            "ergo",
            "other",
            "amazon/ergo-1.0"
        ));
        assert!(!cfg_allows_openrouter_catalog_id(
            &alias_deny_cfg,
            "mistral-5-flash",
            "mistral",
            "mistralai/mistral-5-flash"
        ));
        assert!(!cfg_allows_openrouter_catalog_id(
            &alias_deny_cfg,
            "hy4",
            "other",
            "tencent/hy4"
        ));
        assert!(!cfg_allows_openrouter_catalog_id(
            &alias_deny_cfg,
            "qwen3-8-max",
            "qwen",
            "qwen/qwen3.8-max"
        ));
        assert!(!cfg_allows_openrouter_catalog_id(
            &alias_deny_cfg,
            "gemini-3-1-pro",
            "google",
            "google/gemini-3.1-pro-preview"
        ));
        // Positive control: denying `gemini-3-1-pro-preview` must NOT deny GA `gemini-3.1-pro`.
        assert!(cfg_allows_openrouter_catalog_id(
            &alias_deny_cfg,
            "gemini-3-1-pro",
            "google",
            "google/gemini-3.1-pro"
        ));

        // N5: `allowed_models = ["gemini-3-1-pro"]` must NOT admit `google/gemini-3.1-pro-preview`
        // in catalog-only `--catalog-pool` output.
        let ga_only_allow = ModelRoutingConfig {
            allowed_models: vec!["gemini-3-1-pro".into()],
            ..ModelRoutingConfig::default()
        };
        assert!(!cfg_allows_openrouter_catalog_id(
            &ga_only_allow,
            "gemini-3-1-pro",
            "google",
            "google/gemini-3.1-pro-preview"
        ));
        assert!(cfg_allows_openrouter_catalog_id(
            &ga_only_allow,
            "gemini-3-1-pro",
            "google",
            "google/gemini-3.1-pro"
        ));
        let preview_variant = CatalogModelVariant {
            canonical_key: "gemini-3-1-pro".to_string(),
            display_name: "Gemini 3.1 Pro Preview".to_string(),
            family: "google".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(95.0),
                ..AxisScores::default()
            },
            speed_tok_s: Some(90.0),
            input_per_1m: Some(2.0),
            output_per_1m: Some(10.0),
            cache_read_per_1m: Some(0.2),
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(1.5),
            context_length: Some(1_000_000),
            created_epoch_s: None,
            supported_efforts: vec!["high".into()],
            sources: vec!["openrouter".into()],
            openrouter_id: Some("google/gemini-3.1-pro-preview".into()),
            supports_tools: Some(true),
        };
        assert!(
            !cfg_allows_catalog_variant(&ga_only_allow, &preview_variant, false),
            "N5: catalog variant backed by -preview OpenRouter ID must not match GA-only allowlist"
        );

        // R3-1..R3-4: Qualified allow/deny patterns must NOT widen onto base models; Bedrock
        // vendor prefixes preserve family (`us.deepseek.r1-v1:0`, `mistral.ministral-*`,
        // `mistral.mixtral-*`) and cover `jp.`, `us-gov.`, `moonshotai.`.
        let bedrock_only_allow = ModelRoutingConfig {
            allowed_models: vec![
                "us.anthropic.claude-sonnet-5-5-20260115-v1:0".into(),
                "claude-sonnet-5-5@20260115".into(),
            ],
            ..ModelRoutingConfig::default()
        };
        assert!(
            !cfg_allows_openrouter_catalog_id(
                &bedrock_only_allow,
                "claude-sonnet-5-5",
                "anthropic",
                "anthropic/claude-sonnet-5.5"
            ),
            "R3-1: bare Bedrock/Vertex allowlist entries must NOT admit OpenRouter"
        );
        let qualified_deny = ModelRoutingConfig {
            denied_models: vec![
                "claude-sonnet-5.5:free".into(),
                "claude-sonnet-5-5_low".into(),
            ],
            ..ModelRoutingConfig::default()
        };
        assert!(
            cfg_allows_openrouter_catalog_id(
                &qualified_deny,
                "claude-sonnet-5-5",
                "anthropic",
                "anthropic/claude-sonnet-5.5"
            ),
            "R3-2: :free / _low qualified deny entries must NOT block paid base model"
        );
        assert_eq!(
            infer_model_family("amazon-bedrock/us.deepseek.r1-v1:0"),
            "deepseek"
        );
        assert_eq!(
            infer_model_family("amazon-bedrock/mistral.ministral-3-8b-instruct"),
            "mistral"
        );
        assert_eq!(
            infer_model_family("amazon-bedrock/mistral.mixtral-8x7b-instruct-v0:1"),
            "mistral"
        );
        assert_eq!(
            normalize_model_key("jp.anthropic.claude-sonnet-5-5-20260115-v1:0"),
            "claude-sonnet-5-5"
        );
        assert_eq!(
            normalize_model_key("us-gov.anthropic.claude-sonnet-5-5-20260115-v1:0"),
            "claude-sonnet-5-5"
        );
        assert_eq!(
            normalize_model_key("moonshotai.kimi-k3-2-flash-v1:0"),
            "kimi-k3-2-flash"
        );
    }

    #[test]
    fn v013_open_frontier_two_camp_critic_panel_and_bugfixes() {
        // 1. `collapse_mistral_zero_minor` preserves patch versions (`5.0.1` != `5.1`) while
        //    collapsing trailing `.0` (`5.0-flash` -> `5-flash`, `large-4.0` -> `large-4`).
        assert_eq!(
            normalize_model_key("mistralai/mistral-5.0.1"),
            "mistral-5-0-1"
        );
        assert_eq!(normalize_model_key("mistralai/mistral-5.1"), "mistral-5-1");
        assert_eq!(
            normalize_model_key("mistralai/mistral-5.0-flash"),
            "mistral-5-flash"
        );
        assert_eq!(
            normalize_model_key("mistralai/mistral-large-4.0"),
            "mistral-large-4"
        );

        // 2. `AxisScores::get(Coding)` blends `autonomy` + `general` when `coding` is absent so
        //    agentic open models (like DeepSeek V4.1 Flash 1214) are not trapped in Band 3.
        let ds_1214_scores = AxisScores {
            coding: None,
            general: Some(65.46),
            autonomy: Some(87.9),
            writing: None,
        };
        let blended = ds_1214_scores
            .get(RoutingAxis::Coding)
            .expect("blended coding");
        assert!(
            (blended - 76.68).abs() < 0.05,
            "expected ~76.68 blended coding score, got {blended}"
        );
        // Existing published coding scores remain untouched.
        let published = AxisScores {
            coding: Some(80.29),
            general: Some(70.0),
            autonomy: Some(95.0),
            writing: None,
        };
        assert_eq!(published.get(RoutingAxis::Coding), Some(80.29));

        // 3. `openrouter_item_precedence` ranks tool-capable GA priced IDs ahead of explicit no-tool,
        //    and ranks explicit `Some(false)` ahead of unknown `None` so unannotated duplicates never
        //    evade tool gating.
        assert!(
            openrouter_item_precedence("vendor/model-long", Some(true), true)
                > openrouter_item_precedence("vendor/m", Some(false), true)
        );
        assert!(
            openrouter_item_precedence("vendor/m", Some(false), true)
                > openrouter_item_precedence("vendor/m-unannotated", None, true)
        );
        assert!(
            openrouter_item_precedence("vendor/model", Some(true), true)
                > openrouter_item_precedence("vendor/model-preview", Some(true), true)
        );
        assert!(
            openrouter_item_precedence("vendor/model-priced", Some(true), true)
                > openrouter_item_precedence("vendor/m", Some(true), false)
        );
        // Symmetric 50/50 coding fallback reflects low autonomy too (no `.max(g)` inflation).
        let low_auto = AxisScores {
            coding: None,
            general: Some(90.0),
            autonomy: Some(10.0),
            writing: None,
        };
        assert_eq!(low_auto.get(RoutingAxis::Coding), Some(50.0));

        // 4. Provider-scoped failure detection & cooldowns:
        //    - `pi -p --model openrouter/...` 402 cools `openrouter` (not all of `pi`).
        //    - `pi -p --provider openrouter --model deepseek/...` 402 cools `openrouter` (not `pi:deepseek`).
        //    - `pi -p --model openrouter/...` auth error cools `pi:openrouter` (isolated per CLI).
        //    - `pi -p --model meta/muse-ember-1.1` 402 cools `pi:meta` (keeping `openrouter/meta/...` healthy!).
        //    - `pi -p --model x-ai/grok-4` 429 canonicalizes to `pi:xai`.
        assert_eq!(
            detect_provider_failure_from_output(
                "pi -p --no-session --model openrouter/deepseek/deepseek-v4.1-flash \"audit\"",
                "HTTP 402 Payment Required: insufficient credits"
            ),
            Some(("openrouter".to_string(), "billing".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "pi -p --provider openrouter --model deepseek/deepseek-v4.1-flash \"audit\"",
                "HTTP 402 Payment Required"
            ),
            Some(("openrouter".to_string(), "billing".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "pi -p --model openrouter/deepseek/deepseek-v4.1-flash \"audit\"",
                "invalid_api_key: check OPENROUTER_API_KEY"
            ),
            Some(("pi:openrouter".to_string(), "auth".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "pi -p --no-session --model meta/muse-ember-1.1 \"audit\"",
                "meta API error (402): billing_not_configured"
            ),
            Some(("pi:meta".to_string(), "billing".to_string(), None))
        );
        assert_eq!(
            detect_provider_failure_from_output(
                "pi -p --model x-ai/grok-4 \"audit\"",
                "HTTP 429 Too Many Requests"
            ),
            Some(("pi:xai".to_string(), "rate_limit".to_string(), None))
        );

        // Build rich multi-family cache with Band-0 enterprise (score ~96) + ultra-cheap open champions + `pi` & `codex`.
        let mut cache = sample_cache();
        for v in &mut cache.variants {
            if v.canonical_key == "gpt-6-3-astra" {
                v.scores.coding = Some(96.0);
                v.scores.general = Some(96.0);
                v.scores.autonomy = Some(96.0);
            } else if v.canonical_key == "gemini-4-neon" {
                v.scores.coding = Some(95.0);
                v.scores.general = Some(95.0);
                v.scores.autonomy = Some(95.0);
            }
        }
        cache.variants.push(CatalogModelVariant {
            canonical_key: "muse-ember".to_string(),
            display_name: "Muse Ember".to_string(),
            family: "meta".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: None,
                general: Some(72.0),
                autonomy: Some(80.0),
                writing: Some(72.0),
            },
            speed_tok_s: Some(477.0),
            input_per_1m: Some(0.20),
            output_per_1m: Some(0.50),
            cache_read_per_1m: Some(0.02),
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.123),
            context_length: Some(1_000_000),
            created_epoch_s: None,
            supported_efforts: vec!["high".into()],
            sources: vec!["openrouter".into()],
            openrouter_id: Some("meta/muse-ember".into()),
            supports_tools: Some(true),
        });
        cache.variants.push(CatalogModelVariant {
            canonical_key: "deepseek-v4-1-flash-1214".to_string(),
            display_name: "DeepSeek V4.1 Flash 1214".to_string(),
            family: "deepseek".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: None,
                general: Some(65.46),
                autonomy: Some(87.9),
                writing: None,
            },
            speed_tok_s: Some(221.0),
            input_per_1m: Some(0.15),
            output_per_1m: Some(0.40),
            cache_read_per_1m: Some(0.015),
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.098),
            context_length: Some(1_000_000),
            created_epoch_s: None,
            supported_efforts: vec!["high".into()],
            sources: vec!["openrouter".into()],
            openrouter_id: Some("deepseek/deepseek-v4.1-flash-1214".into()),
            supports_tools: Some(true),
        });
        if let Some(pi_cli) = cache.detected_clis.iter_mut().find(|c| c.name == "pi") {
            pi_cli.models.push(CliModelAccess {
                cli: "pi".to_string(),
                cli_model_id: "openai-codex/gpt-6.3-astra".to_string(),
                canonical_key: "gpt-6-3-astra".to_string(),
                supported_efforts: vec!["high".into(), "max".into()],
                provider_prefix: Some("openai-codex".into()),
            });
            pi_cli.models.push(CliModelAccess {
                cli: "pi".to_string(),
                cli_model_id: "meta/muse-ember".to_string(),
                canonical_key: "muse-ember".to_string(),
                supported_efforts: vec!["high".into()],
                provider_prefix: Some("meta".into()),
            });
            pi_cli.models.push(CliModelAccess {
                cli: "pi".to_string(),
                cli_model_id: "openrouter/meta/muse-ember".to_string(),
                canonical_key: "muse-ember".to_string(),
                supported_efforts: vec!["high".into()],
                provider_prefix: Some("openrouter".into()),
            });
            pi_cli.models.push(CliModelAccess {
                cli: "pi".to_string(),
                cli_model_id: "openrouter/deepseek/deepseek-v4.1-flash-1214".to_string(),
                canonical_key: "deepseek-v4-1-flash-1214".to_string(),
                supported_efforts: vec!["high".into()],
                provider_prefix: Some("openrouter".into()),
            });
        }

        let cfg = ModelRoutingConfig::default();

        // 5. Camp-2 (`antigravity`) external Critic shell-out defaults to lean `pi-cli` over `codex`,
        //    AND populates `critic_panel` with primary Band-0 lead + 2 distinct-family ultra-cheap
        //    open critics (`meta/muse-ember` + `deepseek/deepseek-v4.1-flash-1214`).
        let agy_critic = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                task: Some(RoutingTask::Security),
                current_model: Some("google/gemini-4-neon".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(agy_critic.harness_camp.as_deref(), Some("first-party"));
        assert_eq!(agy_critic.cli.as_deref(), Some("pi"));
        assert!(
            agy_critic.cli_command.as_deref().is_some_and(
                |c| c.contains("--no-session") && c.contains("--tools read,grep,find,ls")
            ),
            "Camp-2 critic must emit lean read-only pi-cli command: {:?}",
            agy_critic.cli_command
        );
        assert_eq!(
            agy_critic.critic_panel.len(),
            3,
            "expected primary + 2 distinct-family cheap fast-screen critics: {:?}",
            agy_critic
                .critic_panel
                .iter()
                .map(|m| (
                    &m.panel_role,
                    &m.candidate.canonical_key,
                    &m.candidate.family
                ))
                .collect::<Vec<_>>()
        );
        assert_eq!(agy_critic.critic_panel[0].panel_role, "primary");
        assert_eq!(agy_critic.critic_panel[1].panel_role, "cheap-fast-screen");
        assert_eq!(agy_critic.critic_panel[2].panel_role, "cheap-fast-screen");
        let panel_families: BTreeSet<&str> = agy_critic
            .critic_panel
            .iter()
            .map(|m| m.candidate.family.as_str())
            .collect();
        assert_eq!(
            panel_families.len(),
            3,
            "critic panel must span 3 distinct families"
        );
        assert!(!panel_families.contains("google"));
        assert!(format_route_human(&agy_critic).contains("Critic Ensemble Panel"));

        // 6. `pi:meta` cooldown skips direct `meta/muse-ember` and cleanly falls back to `openrouter/meta/muse-ember`!
        let mut meta_cooling = ProviderHealthState::default();
        meta_cooling.cooldowns.insert(
            "pi:meta".to_string(),
            ProviderCooldown {
                cli: "pi:meta".to_string(),
                reason: "billing".to_string(),
                recorded_at_unix: 1_000,
                expires_at_unix: 5_000,
                detail: None,
            },
        );
        let meta_only_cfg = ModelRoutingConfig {
            allowed_families: vec!["meta".into()],
            ..ModelRoutingConfig::default()
        };
        let muse_fallback = recommend_route_with_context(
            &cache,
            &meta_only_cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                ..RouteRequest::default()
            },
            RouteContext {
                health: Some(&meta_cooling),
                active_harness: Some("pi"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(muse_fallback.harness_camp.as_deref(), Some("third-party"));
        assert!(
            muse_fallback.cooled_providers.contains(&"meta".to_string()),
            "pi:meta cooldown must surface structured cooled_providers=[\"meta\"] for plugins: {:?}",
            muse_fallback.cooled_providers
        );
        assert!(
            muse_fallback
                .cli_command
                .as_deref()
                .is_some_and(|c| c.contains("openrouter/meta/muse-ember")),
            "pi:meta cooldown must fall back to openrouter/meta/muse-ember: {:?}",
            muse_fallback.cli_command
        );

        // 6b. Round-1 H1: `auto_cheap_cap_per_1m = 0.0` blocks paid cross-family auto-switching
        //     on bounded `Scout` (stays in-family Google), and over-cap `$0.90/1M` cross-family
        //     models are rejected under default `$0.25/1M` cap.
        let zero_cap_cfg = ModelRoutingConfig {
            auto_cheap_cap_per_1m: 0.0,
            ..ModelRoutingConfig::default()
        };
        let zero_cap_scout = recommend_route_with_context(
            &cache,
            &zero_cap_cfg,
            &RouteRequest {
                role: RoutingRole::Scout,
                explicit_role: true,
                current_model: Some("google/gemini-4-neon".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(
            zero_cap_scout
                .recommended
                .as_ref()
                .map(|r| r.family.as_str()),
            Some("google"),
            "auto_cheap_cap_per_1m=0.0 must keep bounded scout in-family instead of picking paid cross-family models"
        );

        // 6c. Round-1 H4: Camp-2 first-party harnesses prefer a direct vendor subscription CLI
        //     (`codex`) ahead of a metered OpenRouter `pi` launch for the same canonical model.
        let mut or_only_pi_cache = sample_cache();
        for v in &mut or_only_pi_cache.variants {
            if v.canonical_key == "gpt-6-3-astra" {
                v.scores.coding = Some(96.0);
                v.scores.general = Some(96.0);
                v.scores.autonomy = Some(96.0);
            }
        }
        if let Some(pi_cli) = or_only_pi_cache
            .detected_clis
            .iter_mut()
            .find(|c| c.name == "pi")
        {
            pi_cli.models.push(CliModelAccess {
                cli: "pi".to_string(),
                cli_model_id: "openrouter/openai/gpt-6.3-astra".to_string(),
                canonical_key: "gpt-6-3-astra".to_string(),
                supported_efforts: vec!["max".into()],
                provider_prefix: Some("openrouter".into()),
            });
        }
        let agy_critic_sub_vs_or = recommend_route_with_context(
            &or_only_pi_cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                current_model: Some("google/gemini-4-neon".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(
            agy_critic_sub_vs_or.cli.as_deref(),
            Some("codex"),
            "Camp-2 must prefer direct codex subscription CLI over metered pi/openrouter launch: {:?}",
            agy_critic_sub_vs_or.cli_command
        );

        // 6d. Round-1 M2, M5, L1, DS-M3:
        //     - `--same-family` with unresolvable `--current-model` + `preferred_family` fails closed.
        //     - `--task security` (default director role) emits read-only critic command on primary panel member.
        //     - Omitted `--current-model` critic produces empty `critic_panel` (never unverified panel).
        //     - `$5/1M` cache_write trap model is excluded from `critic_panel` via 8x max-dim guard.
        let pref_cfg = ModelRoutingConfig {
            preferred_family: Some("anthropic".into()),
            ..ModelRoutingConfig::default()
        };
        let same_fam_unknown_parent = recommend_route_with_context(
            &cache,
            &pref_cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                current_model: Some("openrouter/amazon/ergo-1.0".into()),
                same_family: true,
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert!(
            same_fam_unknown_parent.recommended.is_none(),
            "M2: --same-family with unresolvable --current-model must NOT fall back to preferred_family"
        );

        let sec_task_rec = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Director,
                explicit_role: false,
                task: Some(RoutingTask::Security),
                current_model: Some("google/gemini-4-neon".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert!(
            sec_task_rec
                .critic_panel
                .first()
                .and_then(|m| m.cli_command.as_deref())
                .is_some_and(|c| c.contains("--tools read,grep,find,ls")),
            "M5: --task security panel primary must use read-only critic command: {:?}",
            sec_task_rec.critic_panel.first().map(|m| &m.cli_command)
        );

        let unverified_critic = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert!(
            unverified_critic.critic_panel.is_empty(),
            "L1: critic panel must stay empty when parent family is unknown"
        );

        let cw_trap_candidate = BandedCandidate {
            canonical_key: "cw-trap".to_string(),
            display_name: "CacheWrite Trap".to_string(),
            family: "mistral".to_string(),
            effort: "high".to_string(),
            axis: RoutingAxis::Coding,
            score: Some(80.0),
            effective_cost_per_1m: Some(0.24),
            max_dimension_cost_per_1m: Some(5.0),
            speed_tok_s: Some(300.0),
            band: ModelBand::Band2Scout,
            pareto_optimal: true,
            dominated_by: None,
            allowed: true,
            available_via: Vec::new(),
            created_epoch_s: None,
            sources: vec!["openrouter".to_string()],
            openrouter_id: Some("mistralai/cw-trap".to_string()),
            supports_tools: Some(true),
        };
        assert!(
            !candidate_within_auto_cheap_cap(&cw_trap_candidate, 0.25),
            "DS-M3: $5/1M cache_write trap must fail 8x max-dimension guard"
        );

        // 7. Strict `--same-family` fails closed instead of silently crossing families!
        let strict_same = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                current_model: Some("google/gemini-4-neon".into()),
                same_family: true,
                provider_filter: Some("openai-codex".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert!(
            strict_same.recommended.is_none(),
            "strict --same-family must fail closed when filtered pool has no matching family: {:?}",
            strict_same.recommended
        );
        assert_eq!(strict_same.family_mode, "same-family-unavailable");

        // 8. Antigravity `--catalog-pool` Critic preserves catalog-only OpenRouter candidates.
        let mut catalog_only = sample_cache();
        catalog_only.detected_clis.clear();
        catalog_only.variants.push(CatalogModelVariant {
            canonical_key: "deepseek-v4-1-flash".to_string(),
            display_name: "DeepSeek V4.1 Flash".to_string(),
            family: "deepseek".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(82.0),
                general: Some(82.0),
                autonomy: Some(82.0),
                writing: Some(80.0),
            },
            speed_tok_s: Some(213.0),
            input_per_1m: Some(0.15),
            output_per_1m: Some(0.40),
            cache_read_per_1m: Some(0.015),
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.094),
            context_length: Some(1_000_000),
            created_epoch_s: None,
            supported_efforts: vec!["high".into()],
            sources: vec!["openrouter".into()],
            openrouter_id: Some("deepseek/deepseek-v4.1-flash".into()),
            supports_tools: Some(true),
        });
        let agy_cat_critic = recommend_route_with_context(
            &catalog_only,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                current_model: Some("google/gemini-4-neon".into()),
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                catalog_pool: true,
                require_tools: true,
                ..RouteContext::default()
            },
        );
        assert_eq!(
            agy_cat_critic
                .recommended
                .as_ref()
                .map(|r| r.canonical_key.as_str()),
            Some("deepseek-v4-1-flash"),
            "Antigravity --catalog-pool critic must not wipe catalog-only OpenRouter candidates"
        );

        // 9. Round-2 regression guards (H1, M1, M2, M3, L1, L2, L3, L4):
        //    - R2-H1: When in-family CLI is in cooldown and all cross-family candidates exceed
        //      `auto_cheap_cap_per_1m` (both 0.0 and 0.25), fail closed instead of falling back
        //      to unfiltered expensive cross-family models!
        let mut r2_cooldown_health = ProviderHealthState::default();
        r2_cooldown_health.cooldowns.insert(
            "claude".to_string(),
            ProviderCooldown {
                cli: "claude".to_string(),
                reason: "quota".to_string(),
                recorded_at_unix: 1_000,
                expires_at_unix: 5_000,
                detail: None,
            },
        );
        let mut expensive_only_cache = sample_cache();
        expensive_only_cache
            .variants
            .retain(|v| v.effective_cost_per_1m.unwrap_or(99.0) > 1.0);
        expensive_only_cache
            .detected_clis
            .retain(|c| c.name == "claude" || c.name == "codex");
        for cap_val in [0.0, 0.25] {
            let cap_cfg = ModelRoutingConfig {
                auto_cheap_cap_per_1m: cap_val,
                ..ModelRoutingConfig::default()
            };
            let fail_closed_rec = recommend_route_with_context(
                &expensive_only_cache,
                &cap_cfg,
                &RouteRequest {
                    role: RoutingRole::Executor,
                    explicit_role: true,
                    current_model: Some("anthropic/claude-opus-5-6".into()),
                    ..RouteRequest::default()
                },
                RouteContext {
                    health: Some(&r2_cooldown_health),
                    active_harness: Some("claude-code"),
                    cache_hit: true,
                    now_epoch_s: 1_500,
                    ..RouteContext::default()
                },
            );
            assert!(
                fail_closed_rec.recommended.is_none(),
                "R2-H1: cap={cap_val} must fail closed when in-family CLI is cooled and only over-cap cross-family models remain: {:?}",
                fail_closed_rec.recommended
            );
            assert_eq!(fail_closed_rec.family_mode, "open-frontier-unavailable");
            assert!(
                fail_closed_rec.openrouter_alternatives.is_empty(),
                "R2-M2: cap-gated open-frontier must not leak over-cap openrouter_alternatives"
            );
        }

        //    - R2-M1: Unknown/omitted parent in default cap-gated bounded role enforces cap (0.0
        //      never admits paid models).
        let unknown_parent_zero_cap = recommend_route_with_context(
            &expensive_only_cache,
            &zero_cap_cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                explicit_role: true,
                ..RouteRequest::default()
            },
            RouteContext {
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert!(
            unknown_parent_zero_cap.recommended.is_none(),
            "R2-M1: cap=0.0 with unknown parent must fail closed instead of admitting paid models: {:?}",
            unknown_parent_zero_cap.recommended
        );

        //    - R2-M2: `openrouter_alternatives` respects `auto_cheap_cap_per_1m` on cap-gated routes.
        assert!(
            zero_cap_scout.openrouter_alternatives.is_empty(),
            "R2-M2: cap=0.0 scout must not emit paid cross-family openrouter_alternatives: {:?}",
            zero_cap_scout.openrouter_alternatives
        );

        //    - R2-M3: Cheap `critic_panel` member strips `agy` launches so it can never emit
        //      Antigravity `Model="pro"`.
        let mut agy_cheap_cache = sample_cache();
        agy_cheap_cache.variants.push(CatalogModelVariant {
            canonical_key: "gemini-flash-lite".to_string(),
            display_name: "Gemini Flash Lite".to_string(),
            family: "google".to_string(),
            effort: "high".to_string(),
            scores: AxisScores {
                coding: Some(74.0),
                general: Some(74.0),
                autonomy: Some(74.0),
                writing: Some(72.0),
            },
            speed_tok_s: Some(350.0),
            input_per_1m: Some(0.05),
            output_per_1m: Some(0.20),
            cache_read_per_1m: Some(0.005),
            cache_write_per_1m: None,
            effective_cost_per_1m: Some(0.04),
            context_length: Some(1_000_000),
            created_epoch_s: None,
            supported_efforts: vec!["high".into()],
            sources: vec!["openrouter".into()],
            openrouter_id: None,
            supports_tools: Some(true),
        });
        agy_cheap_cache.detected_clis.push(DetectedCli {
            name: "agy".to_string(),
            binary_path: "/usr/local/bin/agy".to_string(),
            binary_mtime_secs: 1_000,
            allowed: true,
            discovery_source: "test".to_string(),
            models: vec![CliModelAccess {
                cli: "agy".to_string(),
                cli_model_id: "gemini-flash-lite".to_string(),
                canonical_key: "gemini-flash-lite".to_string(),
                supported_efforts: vec!["high".into()],
                provider_prefix: Some("google".into()),
            }],
        });
        let r2_m3_panel = recommend_route_with_context(
            &agy_cheap_cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                current_model: Some("anthropic/claude-opus-5-6".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert!(
            r2_m3_panel
                .critic_panel
                .iter()
                .filter(|m| m.panel_role == "cheap-fast-screen")
                .all(|m| m.cli.as_deref() != Some("agy")
                    && !m
                        .cli_command
                        .as_deref()
                        .unwrap_or("")
                        .contains("Model=\"pro\"")),
            "R2-M3: cheap critic_panel members must never launch Antigravity Model=\"pro\": {:?}",
            r2_m3_panel.critic_panel
        );

        //    - R2-L1 & R2-L3: Unscoped `google` cooldown applies in `active_launch_cooldown` AND
        //      scoped `pi:x-ai` canonicalizes to `pi:xai` on both record and clear.
        let mut r2_prov_health = ProviderHealthState::default();
        r2_prov_health.cooldowns.insert(
            "google".to_string(),
            ProviderCooldown {
                cli: "google".to_string(),
                reason: "quota".to_string(),
                recorded_at_unix: 1_000,
                expires_at_unix: 5_000,
                detail: None,
            },
        );
        assert!(
            r2_prov_health
                .active_launch_cooldown("pi", Some("google"), 1_500)
                .is_some(),
            "R2-L1: unscoped google cooldown must block pi google launches just like cooled_providers"
        );
        assert_eq!(canonicalize_cooldown_key("pi:x-ai"), "pi:xai");
        assert_eq!(
            canonicalize_cooldown_key("claude-code:openrouter"),
            "claude:openrouter"
        );

        //    - R2-L2: Scoped `pi:openrouter` auth cooldown must NOT wipe healthy `opencode`
        //      OpenRouter launches under `--provider openrouter`.
        let mut r2_or_iso_cache = sample_cache();
        r2_or_iso_cache.detected_clis.push(DetectedCli {
            name: "opencode".to_string(),
            binary_path: "/usr/local/bin/opencode".to_string(),
            binary_mtime_secs: 1_000,
            allowed: true,
            discovery_source: "test".to_string(),
            models: vec![CliModelAccess {
                cli: "opencode".to_string(),
                cli_model_id: "openrouter/openai/gpt-6.3-astra".to_string(),
                canonical_key: "gpt-6-3-astra".to_string(),
                supported_efforts: vec!["max".into()],
                provider_prefix: Some("openrouter".into()),
            }],
        });
        let mut pi_or_only_cd = ProviderHealthState::default();
        pi_or_only_cd.cooldowns.insert(
            "pi:openrouter".to_string(),
            ProviderCooldown {
                cli: "pi:openrouter".to_string(),
                reason: "auth".to_string(),
                recorded_at_unix: 1_000,
                expires_at_unix: 5_000,
                detail: None,
            },
        );
        let r2_l2_rec = recommend_route_with_context(
            &r2_or_iso_cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Critic,
                explicit_role: true,
                current_model: Some("google/gemini-4-neon".into()),
                provider_filter: Some("openrouter".into()),
                ..RouteRequest::default()
            },
            RouteContext {
                health: Some(&pi_or_only_cd),
                active_harness: Some("pi"),
                cache_hit: true,
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(
            r2_l2_rec.cli.as_deref(),
            Some("opencode"),
            "R2-L2: scoped pi:openrouter cooldown must preserve healthy opencode OpenRouter launch: {:?}",
            r2_l2_rec.cli_command
        );

        //    - R2-L4: Missing `output_per_1m` fails closed (`None`) in `compute_max_dimension_cost_per_1m`
        //      and `candidate_within_auto_cheap_cap`.
        assert_eq!(
            compute_max_dimension_cost_per_1m(Some(0.10), None, Some(0.01), None),
            None,
            "R2-L4: missing output pricing must return None (fail-closed)"
        );
        let missing_max_dim = BandedCandidate {
            max_dimension_cost_per_1m: None,
            ..cw_trap_candidate
        };
        assert!(
            !candidate_within_auto_cheap_cap(&missing_max_dim, 0.25),
            "R2-L4: missing max_dimension_cost_per_1m must fail closed"
        );
    }

    #[test]
    fn cli_filter_aliases_normalize_antigravity_and_claude_code() {
        let cfg = ModelRoutingConfig::default();
        let cache = ModelBandsCache {
            schema_version: MODEL_BANDS_CACHE_SCHEMA_VERSION,
            fetched_at_epoch_s: 1_000,
            cache_ttl_secs: 14_400,
            config_fingerprint: "fp".to_string(),
            sources_status: BTreeMap::new(),
            detected_clis: vec![
                DetectedCli {
                    name: "claude".to_string(),
                    binary_path: "/usr/local/bin/claude".to_string(),
                    binary_mtime_secs: 1_000,
                    allowed: true,
                    discovery_source: "test".to_string(),
                    models: vec![CliModelAccess {
                        cli: "claude".to_string(),
                        cli_model_id: "claude-opus-5-5".to_string(),
                        canonical_key: "claude-opus-5-5".to_string(),
                        supported_efforts: vec!["high".to_string()],
                        provider_prefix: Some("anthropic".to_string()),
                    }],
                },
                DetectedCli {
                    name: "agy".to_string(),
                    binary_path: "/usr/local/bin/agy".to_string(),
                    binary_mtime_secs: 1_000,
                    allowed: true,
                    discovery_source: "test".to_string(),
                    models: vec![CliModelAccess {
                        cli: "agy".to_string(),
                        cli_model_id: "gemini-4-neon".to_string(),
                        canonical_key: "gemini-4-neon".to_string(),
                        supported_efforts: vec!["high".to_string()],
                        provider_prefix: Some("google".to_string()),
                    }],
                },
            ],
            variants: vec![
                CatalogModelVariant {
                    canonical_key: "claude-opus-5-5".to_string(),
                    display_name: "Claude Opus 5.5".to_string(),
                    family: "anthropic".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(80.0),
                        general: Some(80.0),
                        autonomy: Some(80.0),
                        writing: Some(80.0),
                    },
                    speed_tok_s: Some(50.0),
                    input_per_1m: Some(5.0),
                    output_per_1m: Some(15.0),
                    cache_read_per_1m: None,
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(5.0),
                    context_length: Some(200_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".to_string()],
                    sources: vec!["test".to_string()],
                    openrouter_id: None,
                    supports_tools: Some(true),
                },
                CatalogModelVariant {
                    canonical_key: "gemini-4-neon".to_string(),
                    display_name: "Gemini 4 Neon".to_string(),
                    family: "google".to_string(),
                    effort: "high".to_string(),
                    scores: AxisScores {
                        coding: Some(82.0),
                        general: Some(82.0),
                        autonomy: Some(82.0),
                        writing: Some(82.0),
                    },
                    speed_tok_s: Some(60.0),
                    input_per_1m: Some(3.0),
                    output_per_1m: Some(12.0),
                    cache_read_per_1m: None,
                    cache_write_per_1m: None,
                    effective_cost_per_1m: Some(3.0),
                    context_length: Some(1_000_000),
                    created_epoch_s: None,
                    supported_efforts: vec!["high".to_string()],
                    sources: vec!["test".to_string()],
                    openrouter_id: None,
                    supports_tools: Some(true),
                },
            ],
        };

        let via_agy = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                cli_filter: Some("agy".to_string()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        let via_antigravity = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                cli_filter: Some("antigravity".to_string()),
                ..RouteRequest::default()
            },
            RouteContext {
                active_harness: Some("antigravity"),
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(via_agy.cli, Some("agy".to_string()));
        assert_eq!(via_antigravity.cli, via_agy.cli);
        assert_eq!(
            via_antigravity
                .recommended
                .as_ref()
                .map(|r| (&r.canonical_key, &r.effort)),
            via_agy
                .recommended
                .as_ref()
                .map(|r| (&r.canonical_key, &r.effort))
        );

        let via_claude = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                cli_filter: Some("claude".to_string()),
                ..RouteRequest::default()
            },
            RouteContext {
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        let via_claude_code = recommend_route_with_context(
            &cache,
            &cfg,
            &RouteRequest {
                role: RoutingRole::Executor,
                cli_filter: Some("claude-code".to_string()),
                ..RouteRequest::default()
            },
            RouteContext {
                now_epoch_s: 1_500,
                ..RouteContext::default()
            },
        );
        assert_eq!(via_claude.cli, Some("claude".to_string()));
        assert_eq!(via_claude_code.cli, via_claude.cli);
        assert_eq!(
            via_claude_code
                .recommended
                .as_ref()
                .map(|r| (&r.canonical_key, &r.effort)),
            via_claude
                .recommended
                .as_ref()
                .map(|r| (&r.canonical_key, &r.effort))
        );
    }

    #[test]
    fn quota_json_exhausted_snapshot_cools_until_reset_and_clears_after_expiry() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let home = FireclickHome::from_path(tmp.path());
        fs::write(
            quota_state_path(&home),
            serde_json::to_string_pretty(&json!({
                "defaultMaxWindowUtilization": 0.8,
                "maxWindowUtilizationByKey": { "claude:primary": 0.8, "codex": 0.8, "grok": 0.01 },
                "activeSubscriptions": { "claude": "primary" },
                "snapshots": [
                    {
                        "provider": "codex",
                        "subscriptionId": "sub-codex",
                        "fiveHour": { "usedFraction": 1.0, "resetsAtEpochSec": 2_000 },
                        "weekly": { "usedFraction": 0.83, "resetsAtEpochSec": 5_000 }
                    },
                    {
                        "provider": "claude",
                        "subscriptionId": "secondary",
                        "fiveHour": { "usedFraction": 1.0, "resetsAtEpochSec": 9_000 }
                    },
                    {
                        "provider": "grok",
                        "fiveHour": { "usedFraction": 0.05, "resetsAtEpochSec": 3_000 }
                    }
                ]
            }))
            .expect("serialize"),
        )
        .expect("write quota.json");

        let mut active_state = ProviderHealthState::default();
        merge_quota_cooldowns_into_health(&mut active_state, &home, 1_500);
        let codex_cd = active_state
            .active_cooldown("codex", 1_500)
            .expect("codex cooled");
        assert_eq!(codex_cd.expires_at_unix, 5_000);
        assert_eq!(codex_cd.reason, "quota");
        assert!(
            active_state.active_cooldown("claude", 1_500).is_none(),
            "inactive claude subscription must be ignored"
        );
        assert!(
            active_state.active_cooldown("grok", 1_500).is_some(),
            "grok per-key cap 0.01 must cool at 0.05"
        );

        // After reset timestamp expires, cooldowns disappear cleanly.
        assert!(active_state.active_cooldown("codex", 5_001).is_none());
        let mut expired_state = ProviderHealthState::default();
        merge_quota_cooldowns_into_health(&mut expired_state, &home, 5_001);
        assert!(expired_state.active_cooldown("codex", 5_001).is_none());
    }

    #[test]
    fn first_party_quota_cooldown_maps_to_direct_provider_but_not_openrouter() {
        let mut state = ProviderHealthState::default();
        for (cli, reason) in [
            ("codex", "quota"),
            ("claude", "billing"),
            ("grok", "subscription"),
        ] {
            state.cooldowns.insert(
                cli.to_string(),
                ProviderCooldown {
                    cli: cli.to_string(),
                    reason: reason.to_string(),
                    recorded_at_unix: 1_000,
                    expires_at_unix: 5_000,
                    detail: None,
                },
            );
        }

        assert!(
            state
                .active_launch_cooldown("pi", Some("openai-codex"), 1_500)
                .is_some(),
            "cooled codex must block pi openai-codex/* launches"
        );
        assert!(
            state
                .active_launch_cooldown("pi", Some("anthropic"), 1_500)
                .is_some(),
            "billing-cooled claude must block pi anthropic/* launches"
        );
        assert!(
            state
                .active_launch_cooldown("pi", Some("xai"), 1_500)
                .is_some(),
            "subscription-cooled grok must block pi xai/* launches"
        );
        assert!(
            state
                .active_launch_cooldown("pi", Some("openrouter"), 1_500)
                .is_none(),
            "first-party subscription cooldowns must NEVER block openrouter/*"
        );

        let cooled = state.collect_cooled_providers_for_harness(Some("pi"), None, 1_500);
        assert!(cooled.contains(&"openai-codex".to_string()));
        assert!(cooled.contains(&"anthropic".to_string()));
        assert!(cooled.contains(&"xai".to_string()));
        assert!(!cooled.contains(&"openrouter".to_string()));
    }

    #[test]
    fn extract_retry_after_secs_fixes_months_and_parses_absolute_dates() {
        let now_unix = jiff::civil::date(2026, 12, 20)
            .at(0, 0, 0, 0)
            .to_zoned(jiff::tz::TimeZone::UTC)
            .expect("utc")
            .timestamp()
            .as_second() as u64;

        // "months" must never be misparsed as minutes!
        assert_eq!(
            extract_retry_after_secs_at("quota resets in 2 months", now_unix),
            None
        );
        // Short "m" still works as minutes.
        assert_eq!(
            extract_retry_after_secs_at("resets in 30m.", now_unix),
            Some(1_800)
        );
        // Bare time-of-day without date remains None.
        assert_eq!(
            extract_retry_after_secs_at("limit reached. please try again at 4:00 pm.", now_unix),
            None
        );
        // "until jan 5" from Dec 20 rolls to Jan 5 of next year (16 days).
        assert_eq!(
            extract_retry_after_secs_at("usage limit hit until jan 5.", now_unix),
            Some(16 * 86_400)
        );
        // Full month name with explicit ISO date.
        assert_eq!(
            extract_retry_after_secs_at("quota paused until 2026-12-25.", now_unix),
            Some(5 * 86_400)
        );
        // Full RFC-3339 timestamp.
        assert_eq!(
            extract_retry_after_secs_at("resets at 2026-12-20t02:00:00z", now_unix),
            Some(7_200)
        );
        // Far-future date clamps to 30 days.
        assert_eq!(
            extract_retry_after_secs_at("until 2028-01-01", now_unix),
            Some(30 * 86_400)
        );
    }
}
