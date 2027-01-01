pub(super) fn collapse_mistral_zero_minor(norm: &str) -> String {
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
pub(super) fn canonicalize_bare_policy_pattern(pattern: &str) -> Option<String> {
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

pub(super) fn normalize_strict_pre_alias_model_key_and_effort(
    raw: &str,
) -> (String, Option<String>) {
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

pub(super) fn strip_release_channel_suffix(norm: &str) -> String {
    let mut out = norm.to_string();
    for strip in ["-latest", "-preview"] {
        if let Some(trimmed) = out.strip_suffix(strip) {
            out = trimmed.to_string();
        }
    }
    out
}

pub(super) fn apply_canonical_key_aliases(norm: &str) -> String {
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
