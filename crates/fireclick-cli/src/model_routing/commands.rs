use fc_core::{ModelRoutingConfig, short_sha256_hex};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    BandedCandidate, CliModelAccess, ModelBand, ModelBandsCache, RouteRecommendation,
    cfg_allows_launch_access, cost_speed_rank,
};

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
