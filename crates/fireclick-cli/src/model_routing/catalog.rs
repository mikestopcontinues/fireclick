use crate::runtime::CliError;
use fc_core::{FireclickHome, ModelRoutingConfig, ResolvedConfig, resolve_secret};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::{
    ARTIFICIAL_ANALYSIS_FREE_URL, AxisScores, BandedCandidate, CLI_DISCOVERY_TIMEOUT_MS,
    CatalogModelVariant, CliLaunchOption, CliModelAccess, DetectedCli, EPOCH_BENCHMARKS_ZIP_URL,
    FETCH_TIMEOUT_SECS, MAX_PRESERVED_CLI_CACHE_AGE_SECS, MODEL_BANDS_CACHE_SCHEMA_VERSION,
    ModelBand, ModelBandsCache, OPENROUTER_MODELS_URL, RoutingAxis, build_cli_command,
    cfg_allows_catalog_variant, cfg_allows_launch_access, cli_priority_for_family,
    infer_model_family, is_excluded_openrouter_variant, model_bands_cache_path,
    normalize_model_key, normalize_model_key_and_effort,
    normalize_strict_pre_alias_model_key_and_effort, provider_priority_for_launch,
};

static MODEL_BANDS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn model_bands_lock_path(home: &FireclickHome) -> PathBuf {
    home.cache_dir().join("model-bands.lock")
}

pub(super) fn with_model_bands_lock<T>(
    home: &FireclickHome,
    f: impl FnOnce() -> Result<T, CliError>,
) -> Result<T, CliError> {
    let lock_path = model_bands_lock_path(home);
    let lock_file = lock_path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| {
            fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
        });
    match lock_file {
        Ok(file) => {
            if file.lock().is_ok() {
                let result = f();
                let _ = file.unlock();
                result
            } else {
                // Filesystem/sandbox denied advisory locking; proceed unlocked.
                f()
            }
        }
        Err(_) => {
            // Read-only cache directory (e.g., sandboxed harness); degrade gracefully to unlocked execution.
            f()
        }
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

pub(super) fn compute_max_dimension_cost_per_1m(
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

pub(super) fn candidate_within_auto_cheap_cap(c: &BandedCandidate, cap: f64) -> bool {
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

pub(super) fn preserve_prior_cli_models_on_probe_failure(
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
pub(super) struct MutableModelMerge {
    pub(super) display_name: String,
    pub(super) family: String,
    pub(super) input_per_1m: Option<f64>,
    pub(super) output_per_1m: Option<f64>,
    pub(super) cache_read_per_1m: Option<f64>,
    pub(super) cache_write_per_1m: Option<f64>,
    pub(super) context_length: Option<u64>,
    pub(super) created_epoch_s: Option<i64>,
    pub(super) supported_efforts: Vec<String>,
    pub(super) default_effort: String,
    pub(super) speed_tok_s: Option<f64>,
    pub(super) effort_speeds: BTreeMap<String, f64>,
    pub(super) base_scores: AxisScores,
    pub(super) effort_scores: BTreeMap<String, AxisScores>,
    pub(super) sources: BTreeSet<String>,
    pub(super) openrouter_id: Option<String>,
    pub(super) supports_tools: Option<bool>,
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

pub(super) fn openrouter_item_precedence(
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

pub(super) struct ParsedAaRecord {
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

pub(super) fn parse_aa_items(items: &[Value]) -> Vec<ParsedAaRecord> {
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

pub(super) fn merge_aa_records(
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

pub(super) fn materialize_variants(
    merged: BTreeMap<String, MutableModelMerge>,
) -> Vec<CatalogModelVariant> {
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

pub(super) fn read_validated_model_bands_cache(cache_path: &Path) -> Option<ModelBandsCache> {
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
