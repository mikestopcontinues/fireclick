use crate::runtime::CliError;
use fc_core::FireclickHome;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use super::{normalize_provider_cli, provider_health_path};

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

pub(super) fn canonicalize_cooldown_provider(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if low == "x-ai" {
        "xai".to_string()
    } else {
        low
    }
}

pub(super) fn canonicalize_cooldown_key(raw: &str) -> String {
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

pub fn default_cooldown_ttl_secs(reason: &str) -> u64 {
    match reason.trim().to_ascii_lowercase().as_str() {
        "billing" | "subscription" | "auth" | "payment" | "plan_ended" | "unauthorized" => 21_600,
        "quota" | "rate_limit" | "ratelimit" | "usage_limit" | "429" | "402" => 3_600,
        _ => 900,
    }
}

static PROVIDER_HEALTH_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    load_provider_health_file_checked(home)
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
