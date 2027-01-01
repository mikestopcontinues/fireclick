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
            supported_efforts: vec!["medium".into(), "high".into(), "xhigh".into(), "max".into()],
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
            supported_efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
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
    let fp2 = compute_config_fingerprint(&cfg2, &cache.detected_clis, "cmd=|env=0|cred_mtime=0");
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
        detect_provider_failure_from_output("codex exec -m gpt-6.3-astra -", "All checks passed."),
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
        detect_provider_failure_from_output("cd /repo && codex exec -m gpt-6.3-astra -", quota_err),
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
        detect_provider_failure_from_output("codex exec -m gpt-6.3-astra -C /repo -", quota_err),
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
        detect_provider_failure_from_output("codex exec -m gpt-6.3-astra - >| out.log", quota_err),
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
        detect_provider_failure_from_output(r#"codex exec "$(echo quota exceeded)""#, quota_err),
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
    let mut config = ResolvedConfig::load_for_home(dir.path(), &home, &|_| None).expect("config");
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
        agy_critic
            .cli_command
            .as_deref()
            .is_some_and(|c| c.contains("--no-session") && c.contains("--tools read,grep,find,ls")),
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

#[test]
fn parse_absolute_reset_epoch_rejects_invalid_dates_and_multibyte_utf8_without_panicking() {
    let now_2026 = jiff::civil::date(2026, 1, 10)
        .at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .expect("utc")
        .timestamp()
        .as_second() as u64;
    assert_eq!(parse_absolute_reset_epoch("feb 29", now_2026), None);
    assert_eq!(parse_absolute_reset_epoch("feb 30", now_2026), None);
    assert_eq!(parse_absolute_reset_epoch("jan 0", now_2026), None);
    assert_eq!(parse_absolute_reset_epoch("dec 99", now_2026), None);
    assert_eq!(parse_absolute_reset_epoch("2026-12-€", now_2026), None);
    assert_eq!(
        extract_retry_after_secs_at("resets at 2026-12-€", now_2026),
        None
    );

    // Leap-year rollover from 2024-03-01 to 2025-02-29 must return None instead of panicking.
    let now_2024_mar = jiff::civil::date(2024, 3, 1)
        .at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .expect("utc")
        .timestamp()
        .as_second() as u64;
    assert_eq!(parse_absolute_reset_epoch("feb 29", now_2024_mar), None);
}

#[test]
fn with_model_bands_lock_degrades_gracefully_when_cache_dir_is_unwritable() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    // Put a regular file at `cache_dir` so `create_dir_all` / lock file open fails cleanly.
    let home_dir = tmp.path().join("fc-home");
    fs::create_dir_all(&home_dir).expect("mkdir home");
    let home = FireclickHome::from_path(&home_dir);
    fs::write(home.cache_dir(), "not-a-directory").expect("block cache dir");

    let out = with_model_bands_lock(&home, || Ok(42_u32))
        .expect("must degrade gracefully instead of failing");
    assert_eq!(out, 42);
}

#[cfg(unix)]
#[test]
fn with_model_bands_lock_degrades_gracefully_on_readonly_cache_dir() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let home_dir = tmp.path().join("fc-home");
    let home = FireclickHome::from_path(&home_dir);
    fs::create_dir_all(home.cache_dir()).expect("mkdir cache");
    fs::set_permissions(home.cache_dir(), fs::Permissions::from_mode(0o555)).expect("chmod 555");

    let res = with_model_bands_lock(&home, || Ok("unlocked-ok"));
    let _ = fs::set_permissions(home.cache_dir(), fs::Permissions::from_mode(0o755));
    assert_eq!(
        res.expect("read-only cache dir must fall back cleanly"),
        "unlocked-ok"
    );
}
