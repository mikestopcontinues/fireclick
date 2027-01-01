#[cfg(test)]
use fc_core::ResolvedConfig;
use fc_core::{FireclickHome, ModelRoutingConfig};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;
#[cfg(test)]
use std::fs;
use std::path::PathBuf;

mod catalog;
mod commands;
mod failure_detect;
mod model_key;
mod policy;
mod provider_health;
mod recommend;
#[cfg(test)]
mod tests;

pub use self::catalog::{
    aa_key_source_signature, cluster_variants_into_bands, compute_config_fingerprint,
    compute_effective_agentic_cost_per_1m, discover_local_clis, is_cache_fresh,
    load_cached_model_bands, load_cached_model_bands_with_live_clis, load_or_refresh_model_bands,
    model_bands_lock_path, parse_aa_model_key_and_effort,
};
pub use self::commands::{
    available_summary_json, format_available_human, format_bands_table, format_route_human,
};
pub use self::failure_detect::detect_provider_failure_from_output;
pub use self::model_key::{
    infer_model_family, is_excluded_openrouter_variant, normalize_model_key,
    normalize_model_key_and_effort, normalize_pre_alias_model_key,
};
pub use self::policy::{build_cli_command, normalize_pi_thinking_level};
pub use self::provider_health::{
    PROVIDER_HEALTH_SCHEMA_VERSION, ProviderCooldown, ProviderHealthState, clear_provider_failure,
    default_cooldown_ttl_secs, load_provider_health, load_provider_health_checked,
    provider_health_lock_path, provider_health_status_json, record_provider_failure,
};
pub use self::recommend::{
    build_critic_cli_command, build_critic_cli_command_for_harness, classify_prompt_for_routing,
    derive_route_from_signals, filter_banded_candidates_by_provider, harness_camp_for_active,
    recommend_route, recommend_route_with_context, recommend_route_with_health,
};

use self::catalog::candidate_within_auto_cheap_cap;
use self::model_key::{
    apply_canonical_key_aliases, canonicalize_bare_policy_pattern,
    normalize_strict_pre_alias_model_key_and_effort, strip_release_channel_suffix,
};
use self::policy::{
    cfg_allows_catalog_variant, cfg_allows_launch_access, cfg_allows_openrouter_catalog_id,
    cli_priority_for_family, provider_priority_for_launch,
};
use self::provider_health::canonicalize_cooldown_provider;
use self::recommend::cost_speed_rank;

#[cfg(test)]
use self::catalog::{
    MutableModelMerge, compute_max_dimension_cost_per_1m, materialize_variants, merge_aa_records,
    openrouter_item_precedence, parse_aa_items, preserve_prior_cli_models_on_probe_failure,
    read_validated_model_bands_cache, with_model_bands_lock,
};
#[cfg(test)]
use self::failure_detect::{extract_retry_after_secs_at, parse_absolute_reset_epoch};
#[cfg(test)]
use self::provider_health::canonicalize_cooldown_key;
#[cfg(test)]
use self::recommend::{antigravity_subagent_spec, cfg_allows_antigravity_native_model};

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
