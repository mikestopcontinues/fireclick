use fc_core::ModelRoutingConfig;

use super::{
    CatalogModelVariant, CliModelAccess, apply_canonical_key_aliases,
    canonicalize_bare_policy_pattern, infer_model_family,
    normalize_strict_pre_alias_model_key_and_effort, strip_release_channel_suffix,
};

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

pub(super) fn cli_priority_for_family(cli: &str, family: &str) -> u8 {
    match (cli, family) {
        ("claude", "anthropic") | ("codex", "openai") | ("grok", "xai") | ("agy", "google") => 0,
        ("pi", _) => 1,
        ("opencode", _) => 2,
        _ => 3,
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

pub(super) fn launch_option_provider_qualified_id(
    provider_prefix: Option<&str>,
    cli_model_id: &str,
) -> String {
    let raw = cli_model_id.trim();
    if let Some(prov) = provider_prefix.map(str::trim).filter(|p| !p.is_empty()) {
        let prefix = format!("{prov}/");
        if raw
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
        {
            raw.to_string()
        } else {
            format!("{prov}/{raw}")
        }
    } else {
        raw.to_string()
    }
}

pub(super) fn matches_any_policy_glob(patterns: &[String], candidates: &[String]) -> bool {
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
