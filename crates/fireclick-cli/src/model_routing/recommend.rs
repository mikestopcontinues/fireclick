use crate::runtime::CliError;
use fc_ai::DecisionEngine;
use fc_core::{DecisionAnswer, DecisionQuestion, ModelRoutingConfig};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    BandedCandidate, CatalogModelVariant, CliLaunchOption, CliModelAccess, CriticPanelMember,
    ModelBand, ModelBandsCache, PromptRoutingSignals, ProviderCooldown, ProviderHealthState,
    RouteContext, RoutePolicy, RouteRecommendation, RouteRequest, RoutingAxis, RoutingRole,
    RoutingTask, apply_canonical_key_aliases, candidate_within_auto_cheap_cap,
    canonicalize_bare_policy_pattern, cluster_variants_into_bands, infer_model_family,
    normalize_active_harness, normalize_model_key, normalize_provider_cli,
    normalize_strict_pre_alias_model_key_and_effort, strip_release_channel_suffix,
};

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

pub(super) fn cfg_allows_antigravity_native_model(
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

pub(super) fn cli_priority_for_family(cli: &str, family: &str) -> u8 {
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

pub(super) fn provider_priority_for_launch(provider: Option<&str>, model_arg: &str) -> u8 {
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

pub(super) fn cfg_allows_openrouter_catalog_id(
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

pub(super) fn cfg_allows_launch_access(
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

pub(super) fn cfg_allows_catalog_variant(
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
pub(super) fn cost_speed_rank(cost: Option<f64>, speed: Option<f64>) -> f64 {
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

pub(super) fn antigravity_subagent_spec(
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
