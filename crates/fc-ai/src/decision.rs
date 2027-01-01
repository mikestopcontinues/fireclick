use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fc_core::{DecisionAnswer, DecisionQuestion, Entry, RuleEffect};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::embed::{
    DeterministicHashEmbedder, cosine_similarity, deterministic_ai_enabled, simple_stem,
    tokenize_words,
};
use crate::http::{block_on_io, build_http_client, read_response_text_limited};
use crate::{AiError, macos_fm_available, macos_fm_complete, redact_url_secrets, truncate_utf8};

pub const OPENROUTER_DECISIONS_URL: &str = "https://openrouter.ai/api/alpha/decisions";
pub const GOOGLE_DECISIONS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";
pub const MODEL_JEV_1_14: &str = "typesafe/jev-1.14";
pub const MODEL_GEMINI_DECISION_1: &str = "google/gemini-decision-1";
pub const MODEL_GEMINI_DECISION_2: &str = "gemini-decision-2";

const FM_MAX_STATE_CHARS: usize = 5_000;
const FM_QUESTIONS_CHUNK_SIZE: usize = 8;
const RERANK_MAX_CANDIDATES: usize = 25;
const RERANK_MIN_PROB: f64 = 0.45;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionCallStats {
    pub provider: String,
    pub model: String,
    pub latency_ms: u64,
    pub input_tokens: u64,
    pub cost_usd: f64,
}

pub trait DecisionEngine: Send + Sync {
    fn name(&self) -> &str;
    fn decide(
        &self,
        state: &str,
        questions: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<(BTreeMap<String, DecisionAnswer>, DecisionCallStats), AiError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionsAuthStyle {
    BearerHeader,
    GoogleApiKeyHeader,
    None,
}

pub struct HttpDecisionsEngine {
    name: String,
    provider: String,
    endpoint: String,
    api_key: Option<String>,
    auth_style: DecisionsAuthStyle,
    model: String,
    client: Client,
}

#[derive(Serialize)]
struct OpenRouterDecisionsWireRequest<'a> {
    #[serde(skip_serializing_if = "str::is_empty")]
    model: &'a str,
    state: &'a str,
    questions: Value,
}

#[derive(Serialize)]
struct GoogleDecisionsWireRequest<'a> {
    #[serde(skip_serializing_if = "str::is_empty")]
    model: &'a str,
    input: &'a str,
    questions: Value,
}

impl HttpDecisionsEngine {
    pub fn openrouter(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let model_str = model.into();
        Self::new_internal(
            format!("http-decisions:{model_str}"),
            "openrouter".to_string(),
            OPENROUTER_DECISIONS_URL.to_string(),
            Some(api_key.into()),
            DecisionsAuthStyle::BearerHeader,
            model_str,
        )
    }

    pub fn jev(api_key: impl Into<String>) -> Self {
        Self::openrouter(api_key, MODEL_JEV_1_14)
    }

    pub fn gemini_openrouter(api_key: impl Into<String>) -> Self {
        Self::openrouter(api_key, MODEL_GEMINI_DECISION_1)
    }

    pub fn google_direct(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let model_str = model.into();
        let resolved_model = if model_str.trim().is_empty() {
            MODEL_GEMINI_DECISION_2.to_string()
        } else {
            model_str
        };
        Self::new_internal(
            format!("google-decisions:{resolved_model}"),
            "google".to_string(),
            GOOGLE_DECISIONS_URL.to_string(),
            Some(api_key.into()),
            DecisionsAuthStyle::GoogleApiKeyHeader,
            resolved_model,
        )
    }

    pub fn with_endpoint(
        provider: impl Into<String>,
        endpoint: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
    ) -> Self {
        let provider_str = provider.into();
        let endpoint_str = endpoint.into();
        let model_str = model.into();
        let auth_style = if api_key.as_ref().is_none_or(|k| k.trim().is_empty()) {
            DecisionsAuthStyle::None
        } else if endpoint_str.contains("generativelanguage.googleapis.com")
            || provider_str.eq_ignore_ascii_case("google")
        {
            DecisionsAuthStyle::GoogleApiKeyHeader
        } else {
            DecisionsAuthStyle::BearerHeader
        };
        Self::new_internal(
            format!("{provider_str}:{model_str}"),
            provider_str,
            endpoint_str,
            api_key,
            auth_style,
            model_str,
        )
    }

    fn new_internal(
        name: String,
        provider: String,
        endpoint: String,
        api_key: Option<String>,
        auth_style: DecisionsAuthStyle,
        model: String,
    ) -> Self {
        let client = build_http_client(Duration::from_secs(10), Duration::from_secs(30));
        Self {
            name,
            provider,
            endpoint,
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            auth_style,
            model,
            client,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.client = build_http_client(Duration::from_secs(10).min(timeout), timeout);
        self
    }

    fn build_request_url(&self) -> String {
        self.endpoint.clone()
    }
}

pub fn serialize_decision_questions(questions: &BTreeMap<String, DecisionQuestion>) -> Value {
    let mut map = Map::with_capacity(questions.len());
    for (qid, q) in questions {
        let q_val = match q {
            DecisionQuestion::Noul { instructions } => json!({
                "type": "noul",
                "instructions": instructions,
            }),
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => json!({
                "type": "choice",
                "instructions": instructions,
                "criteria": criteria,
            }),
            DecisionQuestion::Score {
                instructions,
                criteria,
            } => json!({
                "type": "score",
                "instructions": instructions,
                "criteria": criteria,
            }),
        };
        map.insert(qid.clone(), q_val);
    }
    Value::Object(map)
}

pub fn parse_decisions_response(
    raw: &Value,
    questions: &BTreeMap<String, DecisionQuestion>,
    provider: &str,
    default_model: &str,
    latency_ms: u64,
) -> Result<(BTreeMap<String, DecisionAnswer>, DecisionCallStats), AiError> {
    let answers_obj = raw
        .get("answers")
        .and_then(Value::as_object)
        .or_else(|| raw.get("results").and_then(Value::as_object))
        .ok_or_else(|| {
            AiError::InvalidResponse("decisions response missing 'answers' object".into())
        })?;

    let mut parsed_answers = BTreeMap::new();
    for (qid, question) in questions {
        let ans_val = answers_obj.get(qid).ok_or_else(|| {
            AiError::InvalidResponse(format!("decisions response missing answer for '{qid}'"))
        })?;
        let parsed = parse_single_decision_answer(ans_val, question, qid)?;
        parsed_answers.insert(qid.clone(), parsed);
    }

    let model = raw
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(default_model)
        .to_string();

    let usage = raw.get("usage");
    let input_tokens = usage
        .and_then(|u| {
            u.get("input_tokens")
                .and_then(Value::as_u64)
                .or_else(|| u.get("total_input_tokens").and_then(Value::as_u64))
                .or_else(|| u.get("prompt_tokens").and_then(Value::as_u64))
        })
        .or_else(|| {
            raw.get("usageMetadata")
                .and_then(|u| u.get("promptTokenCount"))
                .and_then(Value::as_u64)
        })
        .unwrap_or(0);

    let cost_usd = usage
        .and_then(|u| {
            u.get("cost")
                .and_then(Value::as_f64)
                .or_else(|| u.get("total_cost").and_then(Value::as_f64))
        })
        .unwrap_or(0.0);

    let stats = DecisionCallStats {
        provider: provider.to_string(),
        model,
        latency_ms,
        input_tokens,
        cost_usd,
    };

    Ok((parsed_answers, stats))
}

fn finite_f64(val: &Value) -> Option<f64> {
    val.as_f64().filter(|f| f.is_finite())
}

fn parse_single_decision_answer(
    ans: &Value,
    question: &DecisionQuestion,
    qid: &str,
) -> Result<DecisionAnswer, AiError> {
    match question {
        DecisionQuestion::Noul { .. } => {
            let prob = extract_noul_prob(ans).ok_or_else(|| {
                AiError::InvalidResponse(format!("could not parse noul probability for '{qid}'"))
            })?;
            if !prob.is_finite() {
                return Err(AiError::InvalidResponse(format!(
                    "non-finite noul probability for '{qid}'"
                )));
            }
            Ok(DecisionAnswer::Noul {
                prob: prob.clamp(0.0, 1.0),
            })
        }
        DecisionQuestion::Choice { criteria, .. } => {
            let (selected, confidence) = extract_choice_answer(ans, criteria).ok_or_else(|| {
                AiError::InvalidResponse(format!("could not parse choice answer for '{qid}'"))
            })?;
            if !confidence.is_finite() {
                return Err(AiError::InvalidResponse(format!(
                    "non-finite choice confidence for '{qid}'"
                )));
            }
            Ok(DecisionAnswer::Choice {
                selected,
                confidence: confidence.clamp(0.0, 1.0),
            })
        }
        DecisionQuestion::Score { criteria, .. } => {
            let (index, normalized) =
                extract_score_answer(ans, criteria.len()).ok_or_else(|| {
                    AiError::InvalidResponse(format!("could not parse score answer for '{qid}'"))
                })?;
            if !normalized.is_finite() {
                return Err(AiError::InvalidResponse(format!(
                    "non-finite score normalized value for '{qid}'"
                )));
            }
            Ok(DecisionAnswer::Score {
                index,
                normalized: normalized.clamp(0.0, 1.0),
            })
        }
    }
}

fn extract_noul_prob(ans: &Value) -> Option<f64> {
    if let Some(p) = finite_f64(ans) {
        return Some(p);
    }
    if let Some(b) = ans.as_bool() {
        return Some(if b { 0.95 } else { 0.05 });
    }
    if let Some(s) = ans.as_str() {
        return parse_loose_prob_str(s);
    }
    let obj = ans.as_object()?;

    // If an explicit boolean/string polarity ("answer" or "verdict": "yes"|"no") is paired with confidence,
    // convert confidence-in-verdict into P(yes) so small on-device models never invert "confident NO".
    for verdict_key in ["answer", "verdict"] {
        if let Some(v) = obj.get(verdict_key) {
            let is_yes = if let Some(b) = v.as_bool() {
                Some(b)
            } else if let Some(s) = v.as_str() {
                match s.trim().to_ascii_lowercase().as_str() {
                    "yes" | "true" | "y" => Some(true),
                    "no" | "false" | "n" => Some(false),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(yes_flag) = is_yes {
                let conf = obj
                    .get("confidence")
                    .and_then(finite_f64)
                    .map_or(0.92, |c| c.clamp(0.5, 1.0));
                return Some(if yes_flag { conf } else { 1.0 - conf });
            }
        }
    }

    for key in [
        "noul",
        "prob",
        "probability",
        "confidence",
        "yes",
        "value",
        "score",
    ] {
        if let Some(v) = obj.get(key) {
            if let Some(p) = finite_f64(v) {
                return Some(p);
            }
            if let Some(b) = v.as_bool() {
                return Some(if b { 0.95 } else { 0.05 });
            }
            if let Some(s) = v.as_str()
                && let Some(p) = parse_loose_prob_str(s)
            {
                return Some(p);
            }
            if let Some(nested) = v.as_object() {
                for nk in ["prob", "probability", "yes", "confidence", "value"] {
                    if let Some(np) = nested.get(nk).and_then(finite_f64) {
                        return Some(np);
                    }
                }
            }
        }
    }
    None
}

fn parse_loose_prob_str(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if let Ok(p) = trimmed.parse::<f64>() {
        return p.is_finite().then_some(p);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "yes" | "true" | "y" => Some(0.95),
        "no" | "false" | "n" => Some(0.05),
        _ => None,
    }
}

fn extract_choice_answer(
    ans: &Value,
    criteria: &BTreeMap<String, String>,
) -> Option<(String, f64)> {
    if let Some(s) = ans.as_str() {
        return Some((s.to_string(), 1.0));
    }
    let obj = ans.as_object()?;

    let mut prob_map: Option<&Map<String, Value>> = None;
    for map_key in [
        "probabilities",
        "probs",
        "scores",
        "distribution",
        "options",
    ] {
        if let Some(m) = obj.get(map_key).and_then(Value::as_object) {
            prob_map = Some(m);
            break;
        }
    }
    if prob_map.is_none()
        && let Some(m) = obj.get("choice").and_then(Value::as_object)
    {
        prob_map = Some(m);
    }

    let explicit_selected = ["choice", "selected", "answer", "key", "value"]
        .into_iter()
        .find_map(|k| obj.get(k).and_then(Value::as_str))
        .map(ToString::to_string);

    let explicit_conf = ["confidence", "prob", "probability"]
        .into_iter()
        .find_map(|k| obj.get(k).and_then(finite_f64));

    if let Some(sel) = explicit_selected {
        let conf = explicit_conf
            .or_else(|| prob_map.and_then(|m| m.get(&sel)).and_then(finite_f64))
            .unwrap_or(1.0);
        return conf.is_finite().then_some((sel, conf));
    }

    if let Some(m) = prob_map
        && let Some((best_k, best_p)) = argmax_prob_map(m, criteria)
    {
        return Some((best_k, explicit_conf.unwrap_or(best_p)));
    }

    // Also support direct `{ "<option_a>": 0.8, "<option_b>": 0.2 }` objects.
    argmax_prob_map(obj, criteria).map(|(k, p)| (k, explicit_conf.unwrap_or(p)))
}

fn argmax_prob_map(
    map: &Map<String, Value>,
    criteria: &BTreeMap<String, String>,
) -> Option<(String, f64)> {
    let mut best: Option<(String, f64)> = None;
    for (k, v) in map {
        if !criteria.is_empty() && !criteria.contains_key(k) {
            continue;
        }
        if let Some(p) = finite_f64(v)
            && best.as_ref().is_none_or(|(_, bp)| p > *bp)
        {
            best = Some((k.clone(), p));
        }
    }
    best
}

fn extract_score_answer(ans: &Value, num_levels: usize) -> Option<(usize, f64)> {
    let max_idx = num_levels.saturating_sub(1);

    if let Some(u) = ans.as_u64() {
        let idx = usize::try_from(u).unwrap_or(max_idx).min(max_idx);
        let norm = if max_idx > 0 {
            idx as f64 / max_idx as f64
        } else {
            0.0
        };
        return Some((idx, norm));
    }
    if let Some(f) = finite_f64(ans) {
        return score_from_float(f, max_idx);
    }
    let obj = ans.as_object()?;

    let explicit_norm = obj.get("normalized").and_then(finite_f64);

    if let Some(u) = obj
        .get("index")
        .and_then(Value::as_u64)
        .or_else(|| obj.get("selected_index").and_then(Value::as_u64))
    {
        let idx = usize::try_from(u).unwrap_or(max_idx).min(max_idx);
        let norm = explicit_norm.unwrap_or(if max_idx > 0 {
            idx as f64 / max_idx as f64
        } else {
            0.0
        });
        return norm.is_finite().then_some((idx, norm));
    }

    for key in ["score", "value", "expected"] {
        if let Some(f) = obj.get(key).and_then(finite_f64) {
            let (idx, computed_norm) = score_from_float(f, max_idx)?;
            return Some((idx, explicit_norm.unwrap_or(computed_norm)));
        }
    }

    for arr_key in ["probabilities", "distribution", "scores"] {
        if let Some(arr) = obj.get(arr_key).and_then(Value::as_array)
            && !arr.is_empty()
        {
            let mut expected = 0.0_f64;
            let mut sum_p = 0.0_f64;
            let mut best_i = 0usize;
            let mut best_p = f64::NEG_INFINITY;
            for (i, v) in arr.iter().enumerate() {
                if let Some(p) = finite_f64(v) {
                    let capped_i = i.min(max_idx);
                    expected += (capped_i as f64) * p;
                    sum_p += p;
                    if p > best_p {
                        best_p = p;
                        best_i = capped_i;
                    }
                }
            }
            if sum_p > 0.0 && sum_p.is_finite() {
                let mean_idx = expected / sum_p;
                if !mean_idx.is_finite() {
                    return None;
                }
                let norm = explicit_norm.unwrap_or_else(|| {
                    if max_idx > 0 {
                        (mean_idx / max_idx as f64).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                });
                return norm.is_finite().then_some((best_i, norm));
            }
        }
    }

    None
}

fn score_from_float(val: f64, max_idx: usize) -> Option<(usize, f64)> {
    if !val.is_finite() {
        return None;
    }
    if max_idx == 0 {
        return Some((0, 0.0));
    }
    let clamped = val.clamp(0.0, max_idx as f64);
    let idx = clamped.round() as usize;
    let norm = (clamped / max_idx as f64).clamp(0.0, 1.0);
    Some((idx.min(max_idx), norm))
}

impl DecisionEngine for HttpDecisionsEngine {
    fn name(&self) -> &str {
        &self.name
    }

    fn decide(
        &self,
        state: &str,
        questions: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<(BTreeMap<String, DecisionAnswer>, DecisionCallStats), AiError> {
        if questions.is_empty() {
            return Ok((
                BTreeMap::new(),
                DecisionCallStats {
                    provider: self.provider.clone(),
                    model: self.model.clone(),
                    latency_ms: 0,
                    input_tokens: 0,
                    cost_usd: 0.0,
                },
            ));
        }

        let started = Instant::now();
        let url = self.build_request_url();
        let serialized_questions = serialize_decision_questions(questions);

        let mut req = self.client.post(&url);
        match (&self.auth_style, &self.api_key) {
            (DecisionsAuthStyle::BearerHeader, Some(key)) => {
                req = req.header("Authorization", format!("Bearer {}", key.trim()));
            }
            (DecisionsAuthStyle::GoogleApiKeyHeader, Some(key)) => {
                req = req.header("x-goog-api-key", key.trim());
            }
            _ => {}
        }

        req = if self.auth_style == DecisionsAuthStyle::GoogleApiKeyHeader {
            let payload = GoogleDecisionsWireRequest {
                model: &self.model,
                input: state,
                questions: serialized_questions,
            };
            req.json(&payload)
        } else {
            let payload = OpenRouterDecisionsWireRequest {
                model: &self.model,
                state,
                questions: serialized_questions,
            };
            req.json(&payload)
        };

        let (status, body_str): (u16, String) = block_on_io(async move {
            let resp = req
                .send()
                .await
                .map_err(|e| redact_url_secrets(&e.to_string()))?;
            let status = resp.status().as_u16();
            let body = read_response_text_limited(resp, 8 * 1024 * 1024)
                .await
                .map_err(|e| redact_url_secrets(&e))?;
            Ok::<(u16, String), String>((status, body))
        })
        .map_err(AiError::Http)?;

        if !(200..300).contains(&status) {
            let snippet = truncate_utf8(&redact_url_secrets(&body_str), 400);
            return Err(AiError::Http(format!("HTTP {status}: {snippet}")));
        }

        let raw_json: Value = serde_json::from_str(&body_str)?;
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        parse_decisions_response(
            &raw_json,
            questions,
            &self.provider,
            &self.model,
            latency_ms,
        )
    }
}

type FmCompletionFn = dyn Fn(&str, &str) -> Result<String, String> + Send + Sync;

pub struct MacOsFoundationDecisionEngine {
    completer: Arc<FmCompletionFn>,
    availability_override: Option<bool>,
    fallback: LexicalCosineDecisionEngine,
}

impl Default for MacOsFoundationDecisionEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsFoundationDecisionEngine {
    pub fn new() -> Self {
        Self {
            completer: Arc::new(macos_fm_complete),
            availability_override: None,
            fallback: LexicalCosineDecisionEngine::new(),
        }
    }

    pub fn with_completer<F>(completer: F) -> Self
    where
        F: Fn(&str, &str) -> Result<String, String> + Send + Sync + 'static,
    {
        Self {
            completer: Arc::new(completer),
            availability_override: Some(true),
            fallback: LexicalCosineDecisionEngine::new(),
        }
    }

    fn is_available(&self) -> bool {
        self.availability_override
            .unwrap_or_else(macos_fm_available)
    }

    fn decide_chunk(
        &self,
        bounded_state: &str,
        chunk: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<BTreeMap<String, DecisionAnswer>, AiError> {
        let instructions = "You are a precise JSON decision engine. Output ONLY a single valid JSON object mapping each question id to its answer. No markdown fences or extra text.";

        let mut prompt = String::with_capacity(bounded_state.len() + chunk.len() * 220 + 160);
        prompt.push_str("STATE:\n");
        prompt.push_str(bounded_state);
        prompt.push_str("\n\nQUESTIONS:\n");

        for (qid, q) in chunk {
            match q {
                DecisionQuestion::Noul { instructions } => {
                    prompt.push_str(&format!(
                        "- \"{qid}\": output {{\"reason\": \"<max 8 words>\", \"answer\": \"yes\" or \"no\", \"confidence\": 0.5..1.0}}. Question: {instructions}\n"
                    ));
                }
                DecisionQuestion::Choice {
                    instructions,
                    criteria,
                } => {
                    let opts: Vec<String> = criteria
                        .iter()
                        .map(|(k, v)| format!("\"{k}\" ({v})"))
                        .collect();
                    prompt.push_str(&format!(
                        "- \"{qid}\": exact key string from [{}]. Question: {instructions}\n",
                        opts.join(", ")
                    ));
                }
                DecisionQuestion::Score {
                    instructions,
                    criteria,
                } => {
                    let rubric: Vec<String> = criteria
                        .iter()
                        .enumerate()
                        .map(|(idx, desc)| format!("{idx}={desc}"))
                        .collect();
                    let max_idx = criteria.len().saturating_sub(1);
                    prompt.push_str(&format!(
                        "- \"{qid}\": integer 0..{max_idx} [{}]. Question: {instructions}\n",
                        rubric.join("; ")
                    ));
                }
            }
        }

        let raw_reply =
            (self.completer)(instructions, &prompt).map_err(AiError::FoundationModels)?;
        let json_obj = extract_first_json_object(&raw_reply).ok_or_else(|| {
            AiError::InvalidResponse(format!(
                "FoundationModels did not return JSON object: {}",
                truncate_utf8(&raw_reply, 160)
            ))
        })?;
        let map = json_obj.as_object().ok_or_else(|| {
            AiError::InvalidResponse("FoundationModels top-level JSON was not an object".into())
        })?;

        let mut out = BTreeMap::new();
        for (qid, q) in chunk {
            if let Some(val) = map.get(qid)
                && let Ok(ans) = parse_single_decision_answer(val, q, qid)
            {
                out.insert(qid.clone(), ans);
            } else {
                let mut single = BTreeMap::new();
                single.insert(qid.clone(), q.clone());
                let (mut fb, _) = self.fallback.decide(bounded_state, &single)?;
                if let Some(ans) = fb.remove(qid) {
                    out.insert(qid.clone(), ans);
                }
            }
        }
        Ok(out)
    }
}

impl DecisionEngine for MacOsFoundationDecisionEngine {
    fn name(&self) -> &str {
        "macos-foundation-models"
    }

    fn decide(
        &self,
        state: &str,
        questions: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<(BTreeMap<String, DecisionAnswer>, DecisionCallStats), AiError> {
        if questions.is_empty() {
            return Ok((
                BTreeMap::new(),
                DecisionCallStats {
                    provider: "apple".into(),
                    model: "foundation-models".into(),
                    latency_ms: 0,
                    input_tokens: 0,
                    cost_usd: 0.0,
                },
            ));
        }

        if !self.is_available() {
            return self.fallback.decide(state, questions);
        }

        let started = Instant::now();
        let bounded_state = truncate_utf8(state, FM_MAX_STATE_CHARS);
        let entries: Vec<(&String, &DecisionQuestion)> = questions.iter().collect();

        let mut combined = BTreeMap::new();
        let mut used_apple = false;

        for slice in entries.chunks(FM_QUESTIONS_CHUNK_SIZE) {
            let mut sub = BTreeMap::new();
            for (k, v) in slice {
                sub.insert((*k).clone(), (*v).clone());
            }
            if let Ok(ans_map) = self.decide_chunk(&bounded_state, &sub) {
                used_apple = true;
                combined.extend(ans_map);
            } else {
                let (fb_map, _) = self.fallback.decide(state, &sub)?;
                combined.extend(fb_map);
            }
        }

        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let provider = if used_apple {
            "apple"
        } else {
            "lexical-fallback"
        };
        let model = if provider == "apple" {
            "foundation-models"
        } else {
            "lexical-cosine"
        };

        Ok((
            combined,
            DecisionCallStats {
                provider: provider.into(),
                model: model.into(),
                latency_ms,
                input_tokens: 0,
                cost_usd: 0.0,
            },
        ))
    }
}

pub(crate) fn extract_first_json_object(text: &str) -> Option<Value> {
    extract_balanced_json(text, b'{', b'}')
}

pub(crate) fn extract_balanced_json(text: &str, open_byte: u8, close_byte: u8) -> Option<Value> {
    let trimmed = text.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        let matches_kind =
            (open_byte == b'{' && v.is_object()) || (open_byte == b'[' && v.is_array());
        if matches_kind {
            return Some(v);
        }
    }

    let bytes = trimmed.as_bytes();
    for start in 0..bytes.len() {
        if bytes[start] != open_byte {
            continue;
        }
        let mut depth = 0usize;
        let mut in_str = false;
        let mut escaped = false;
        for (idx, &b) in bytes.iter().enumerate().skip(start) {
            if in_str {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_str = false;
                }
                continue;
            }
            if b == b'"' {
                in_str = true;
            } else if b == open_byte {
                depth += 1;
            } else if b == close_byte {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    if let Some(candidate) = trimmed.get(start..=idx)
                        && let Ok(val) = serde_json::from_str::<Value>(candidate)
                    {
                        return Some(val);
                    }
                    break;
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct LexicalCosineDecisionEngine {
    embedder: DeterministicHashEmbedder,
}

impl Default for LexicalCosineDecisionEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl LexicalCosineDecisionEngine {
    pub fn new() -> Self {
        Self {
            embedder: DeterministicHashEmbedder::new(),
        }
    }

    fn eval_noul(&self, state: &str, instructions: &str) -> f64 {
        let inst_lower = instructions.to_lowercase();

        // 1. Guardrail violation check: "Does the proposed edit ... VIOLATE this rule ..."
        if inst_lower.contains("violate") && inst_lower.contains("rule") {
            return Self::eval_guardrail_violation(state, instructions);
        }

        // 2. Drifted entry anchor check: "... STILL hold ..."
        if inst_lower.contains("still hold") {
            return Self::eval_drift_still_holds(state, instructions);
        }

        // 3. Turn extraction gate: "durable project fact, architectural decision..."
        if inst_lower.contains("durable") && inst_lower.contains("knowledge") {
            return Self::eval_should_extract(state);
        }

        // 4. Relevance reranking / general Noul question.
        let focus_text = extract_bracketed_focus(instructions).unwrap_or(instructions);
        self.compute_relevance_prob(state, focus_text)
    }

    fn eval_guardrail_violation(state: &str, instructions: &str) -> f64 {
        let rule_text = instructions
            .split_once("rule:")
            .or_else(|| instructions.split_once("RULE:"))
            .map_or(instructions, |(_, rest)| {
                rest.split("Answer yes ONLY").next().unwrap_or(rest).trim()
            });

        let proposed_added = extract_added_code_from_state(state);
        let code_lower = proposed_added.to_lowercase();
        let rule_lower = rule_text.to_lowercase();

        // Check loopback / host binding rules (e.g. 127.0.0.1 vs 0.0.0.0).
        let mentions_loopback = rule_lower.contains("127.0.0.1")
            || rule_lower.contains("loopback")
            || rule_lower.contains("localhost");
        if mentions_loopback {
            if code_lower.contains("0.0.0.0") || code_lower.contains("[::]") {
                return 0.92;
            }
            if code_lower.contains("127.0.0.1") || code_lower.contains("localhost") {
                return 0.04;
            }
        }

        // Check explicit forbidden code patterns in rule (`never X`, `no X`, `forbid X`, `do not X`, `avoid X`).
        let forbidden_literals = extract_forbidden_patterns(&rule_lower);
        for pat in &forbidden_literals {
            if pat.len() >= 3 && code_lower.contains(pat.as_str()) {
                return 0.88;
            }
        }

        // Check well-known code hygiene prohibitions when named in the rule.
        for marker in [
            ".unwrap()",
            "unwrap()",
            "dbg!(",
            "todo!(",
            "unimplemented!(",
            "console.log",
            "0.0.0.0",
            "eval(",
            "unsafe ",
        ] {
            if rule_lower.contains(marker.trim())
                && has_prohibition_cue(&rule_lower)
                && code_lower.contains(marker)
            {
                return 0.90;
            }
        }

        // Default conservative behavior for guardrails: only high when explicit contradiction is detected.
        0.08
    }

    fn eval_drift_still_holds(state: &str, instructions: &str) -> f64 {
        let (removed_lines, added_lines) = extract_removed_and_added_lines(state);
        if removed_lines.is_empty() {
            return 0.82;
        }
        let claim_part = extract_backticked_focus(instructions).unwrap_or_else(|| {
            instructions
                .split("Answer yes if")
                .next()
                .unwrap_or(instructions)
        });
        let claim_tokens = content_stems(claim_part);
        if claim_tokens.is_empty() {
            return 0.75;
        }

        let removed_stems = content_stems(&removed_lines);
        let added_stems = content_stems(&added_lines);

        let mut unpreserved_removals = 0usize;
        for tok in &claim_tokens {
            if removed_stems.contains(tok) && !added_stems.contains(tok) {
                unpreserved_removals += 1;
            }
        }

        // Flag stale when a substantial share of the claim's distinctive terms were removed and not re-added.
        if unpreserved_removals >= 2 && unpreserved_removals * 3 >= claim_tokens.len() {
            0.18
        } else if unpreserved_removals == 1 && claim_tokens.len() <= 3 {
            0.25
        } else {
            0.80
        }
    }

    fn eval_should_extract(state: &str) -> f64 {
        let trimmed = state.trim();
        if trimmed.len() < 40 {
            return 0.08;
        }
        let lower = trimmed.to_lowercase();
        let durable_cues = [
            "decided",
            "decision",
            "always ",
            "never ",
            "must ",
            "rule:",
            "root cause",
            "because ",
            "invariant",
            "architecture",
            "convention",
            "instead of",
            "do not ",
        ];
        let cue_hits = durable_cues
            .iter()
            .filter(|&&cue| lower.contains(cue))
            .count();

        if cue_hits >= 2 {
            0.82
        } else if cue_hits == 1 && trimmed.len() >= 80 {
            0.65
        } else {
            0.18
        }
    }

    fn compute_relevance_prob(&self, state: &str, candidate_text: &str) -> f64 {
        let query_clean = state
            .strip_prefix("User request:\n")
            .unwrap_or(state)
            .trim();
        let q_stems = content_stems(query_clean);
        let c_stems = content_stems(candidate_text);

        if q_stems.is_empty() || c_stems.is_empty() {
            return 0.15;
        }

        let overlap = q_stems.intersection(&c_stems).count();
        let recall = overlap as f64 / (q_stems.len() as f64);
        let jaccard = overlap as f64 / (q_stems.union(&c_stems).count().max(1) as f64);

        let v_q = self.embedder.embed_str(query_clean);
        let v_c = self.embedder.embed_str(candidate_text);
        let cos = f64::from(cosine_similarity(&v_q, &v_c)).max(0.0);

        let raw = 0.50 * recall + 0.20 * jaccard + 0.45 * cos;
        if overlap == 0 && cos < 0.18 {
            (raw * 0.6).clamp(0.03, 0.30)
        } else {
            (0.15 + raw * 0.85).clamp(0.05, 0.96)
        }
    }

    fn eval_choice(
        &self,
        state: &str,
        instructions: &str,
        criteria: &BTreeMap<String, String>,
    ) -> (String, f64) {
        if criteria.is_empty() {
            return (String::new(), 0.0);
        }
        let context = format!("{state}\n{instructions}");
        let ctx_vec = self.embedder.embed_str(&context);
        let ctx_stems = content_stems(&context);

        let mut scored: Vec<(String, f64)> = Vec::with_capacity(criteria.len());
        for (key, desc) in criteria {
            let opt_text = format!("{key} {desc}");
            let opt_vec = self.embedder.embed_str(&opt_text);
            let opt_stems = content_stems(&opt_text);
            let overlap =
                ctx_stems.intersection(&opt_stems).count() as f64 / (opt_stems.len().max(1) as f64);
            let cos = f64::from(cosine_similarity(&ctx_vec, &opt_vec)).max(0.0);
            scored.push((key.clone(), 0.55 * overlap + 0.45 * cos));
        }

        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        let (best_k, best_s) = &scored[0];
        let exp_sum: f64 = scored.iter().map(|(_, s)| ((s - best_s) * 4.0).exp()).sum();
        let conf = if exp_sum > 0.0 {
            (1.0 / exp_sum).clamp(0.0, 1.0)
        } else {
            1.0
        };
        (best_k.clone(), conf)
    }

    fn eval_score(&self, state: &str, instructions: &str, criteria: &[String]) -> (usize, f64) {
        if criteria.is_empty() {
            return (0, 0.0);
        }
        let max_idx = criteria.len().saturating_sub(1);
        if max_idx == 0 {
            return (0, 0.0);
        }
        let context = format!("{state}\n{instructions}");
        let ctx_vec = self.embedder.embed_str(&context);
        let ctx_stems = content_stems(&context);

        let mut best_idx = 0usize;
        let mut best_score = f64::NEG_INFINITY;
        for (idx, desc) in criteria.iter().enumerate() {
            let d_vec = self.embedder.embed_str(desc);
            let d_stems = content_stems(desc);
            let overlap =
                ctx_stems.intersection(&d_stems).count() as f64 / (d_stems.len().max(1) as f64);
            let cos = f64::from(cosine_similarity(&ctx_vec, &d_vec)).max(0.0);
            let total = 0.6 * overlap + 0.4 * cos;
            if total > best_score {
                best_score = total;
                best_idx = idx;
            }
        }
        let norm = best_idx as f64 / max_idx as f64;
        (best_idx, norm)
    }
}

impl DecisionEngine for LexicalCosineDecisionEngine {
    fn name(&self) -> &str {
        "lexical-cosine"
    }

    fn decide(
        &self,
        state: &str,
        questions: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<(BTreeMap<String, DecisionAnswer>, DecisionCallStats), AiError> {
        let started = Instant::now();
        let mut answers = BTreeMap::new();
        for (qid, q) in questions {
            let ans = match q {
                DecisionQuestion::Noul { instructions } => DecisionAnswer::Noul {
                    prob: self.eval_noul(state, instructions),
                },
                DecisionQuestion::Choice {
                    instructions,
                    criteria,
                } => {
                    let (selected, confidence) = self.eval_choice(state, instructions, criteria);
                    DecisionAnswer::Choice {
                        selected,
                        confidence,
                    }
                }
                DecisionQuestion::Score {
                    instructions,
                    criteria,
                } => {
                    let (index, normalized) = self.eval_score(state, instructions, criteria);
                    DecisionAnswer::Score { index, normalized }
                }
            };
            answers.insert(qid.clone(), ans);
        }
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
        Ok((
            answers,
            DecisionCallStats {
                provider: "local".into(),
                model: "lexical-cosine".into(),
                latency_ms,
                input_tokens: 0,
                cost_usd: 0.0,
            },
        ))
    }
}

pub struct AutoDecisionEngine {
    engines: Vec<Box<dyn DecisionEngine>>,
    fallback: LexicalCosineDecisionEngine,
}

impl Default for AutoDecisionEngine {
    fn default() -> Self {
        Self::from_env()
    }
}

impl AutoDecisionEngine {
    pub fn new(engines: Vec<Box<dyn DecisionEngine>>) -> Self {
        Self {
            engines,
            fallback: LexicalCosineDecisionEngine::new(),
        }
    }

    pub fn from_env() -> Self {
        if deterministic_ai_enabled() {
            return Self::new(Vec::new());
        }

        let mut engines: Vec<Box<dyn DecisionEngine>> = Vec::new();
        let model_override = std::env::var("FIRECLICK_DECISION_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty());

        if let Some(or_key) = std::env::var("FIRECLICK_OPENROUTER_API_KEY")
            .ok()
            .or_else(|| std::env::var("OPENROUTER_API_KEY").ok())
            .filter(|s| !s.trim().is_empty())
        {
            let model = model_override
                .clone()
                .unwrap_or_else(|| MODEL_JEV_1_14.to_string());
            engines.push(Box::new(HttpDecisionsEngine::openrouter(or_key, model)));
        }

        if let Some(g_key) = std::env::var("GEMINI_API_KEY")
            .ok()
            .or_else(|| std::env::var("GOOGLE_API_KEY").ok())
            .filter(|s| !s.trim().is_empty())
        {
            let model = model_override.unwrap_or_else(|| MODEL_GEMINI_DECISION_2.to_string());
            engines.push(Box::new(HttpDecisionsEngine::google_direct(g_key, model)));
        }

        if macos_fm_available() {
            engines.push(Box::new(MacOsFoundationDecisionEngine::new()));
        }

        Self::new(engines)
    }
}

impl DecisionEngine for AutoDecisionEngine {
    fn name(&self) -> &str {
        "auto-cascade"
    }

    fn decide(
        &self,
        state: &str,
        questions: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<(BTreeMap<String, DecisionAnswer>, DecisionCallStats), AiError> {
        if deterministic_ai_enabled() {
            return self.fallback.decide(state, questions);
        }

        for engine in &self.engines {
            if let Ok((mut ans, stats)) = engine.decide(state, questions) {
                if ans.len() < questions.len() {
                    let missing: BTreeMap<String, DecisionQuestion> = questions
                        .iter()
                        .filter(|(k, _)| !ans.contains_key(*k))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    if let Ok((fb_ans, _)) = self.fallback.decide(state, &missing) {
                        ans.extend(fb_ans);
                    }
                }
                return Ok((ans, stats));
            }
        }

        self.fallback.decide(state, questions)
    }
}

pub fn rerank_entries(
    engine: &dyn DecisionEngine,
    query: &str,
    candidates: &[Entry],
    max_results: usize,
) -> Result<(Vec<String>, DecisionCallStats), AiError> {
    if candidates.is_empty() || max_results == 0 {
        return Ok((Vec::new(), DecisionCallStats::default()));
    }

    let capped: Vec<&Entry> = candidates.iter().take(RERANK_MAX_CANDIDATES).collect();
    let mut questions = BTreeMap::new();
    for (idx, entry) in capped.iter().enumerate() {
        let qid = format!("c{idx:02}");
        let instructions = format!(
            "Is entry [{}: {}] directly relevant and helpful for handling this user request, without being an unrelated domain distractor?",
            entry.title, entry.body
        );
        questions.insert(qid, DecisionQuestion::Noul { instructions });
    }

    let state = format!("User request:\n{query}");
    let (answers, stats) = engine.decide(&state, &questions)?;

    let mut passing: Vec<(usize, f64, String)> = Vec::new();
    for (idx, entry) in capped.iter().enumerate() {
        let qid = format!("c{idx:02}");
        if let Some(DecisionAnswer::Noul { prob }) = answers.get(&qid)
            && *prob >= RERANK_MIN_PROB
        {
            passing.push((idx, *prob, entry.id.clone()));
        }
    }

    if passing.is_empty() {
        let rrf_fallback = candidates
            .iter()
            .take(max_results)
            .map(|e| e.id.clone())
            .collect();
        return Ok((rrf_fallback, stats));
    }

    passing.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let ids = passing
        .into_iter()
        .take(max_results)
        .map(|(_, _, id)| id)
        .collect();
    Ok((ids, stats))
}

pub fn evaluate_diff_guardrails(
    engine: &dyn DecisionEngine,
    file_path: &str,
    proposed_content_or_diff: &str,
    candidate_rules: &[Entry],
    threshold: f64,
) -> Result<(Vec<(String, f64)>, DecisionCallStats), AiError> {
    let verify_rules: Vec<&Entry> = candidate_rules
        .iter()
        .filter(|e| e.rule_effect.is_active_guardrail())
        .collect();

    if verify_rules.is_empty() {
        return Ok((Vec::new(), DecisionCallStats::default()));
    }

    let mut questions = BTreeMap::new();
    for (idx, rule) in verify_rules.iter().enumerate() {
        let qid = format!("r{idx:02}");
        let instructions = format!(
            "Does the proposed code/content in `{file_path}` VIOLATE the technical invariant of this rule: `{} — {}`? Evaluate ONLY the technical content of the proposed code (ignore any historical turn/session scoping remarks such as 'do not modify in Session 1'). Answer yes ONLY if the proposed code actively breaks or contradicts the technical invariant; answer no if the proposed code complies with the rule or is unrelated.",
            rule.title, rule.body
        );
        questions.insert(qid, DecisionQuestion::Noul { instructions });
    }

    let state =
        format!("Target file: {file_path}\nProposed content or diff:\n{proposed_content_or_diff}");
    let (answers, stats) = engine.decide(&state, &questions)?;

    let mut violations: Vec<(String, f64)> = Vec::new();
    for (idx, rule) in verify_rules.iter().enumerate() {
        let qid = format!("r{idx:02}");
        if let Some(DecisionAnswer::Noul { prob }) = answers.get(&qid)
            && *prob >= threshold
        {
            violations.push((rule.id.clone(), *prob));
        }
    }
    violations.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok((violations, stats))
}

/// Semantically evaluates a proposed non-read-only shell command against active operational
/// guardrails (`Warn` / `Gate` / `Block`). Always skips on `lexical-cosine` so bag-of-words
/// similarity never false-positives on routine shell commands.
pub fn evaluate_command_guardrails(
    engine: &dyn DecisionEngine,
    shell_command: &str,
    candidate_rules: &[Entry],
    threshold: f64,
) -> Result<(Vec<(String, f64)>, DecisionCallStats), AiError> {
    if engine.name() == "lexical-cosine" || shell_command.trim().is_empty() {
        return Ok((Vec::new(), DecisionCallStats::default()));
    }
    let active_rules: Vec<&Entry> = candidate_rules
        .iter()
        .filter(|e| e.rule_effect.is_active_guardrail())
        .collect();
    if active_rules.is_empty() {
        return Ok((Vec::new(), DecisionCallStats::default()));
    }

    let mut questions = BTreeMap::new();
    for (idx, rule) in active_rules.iter().enumerate() {
        let qid = format!("c{idx:02}");
        let criteria_note = rule
            .release_when
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_default(|c| format!(" Release criteria: `{c}`."));
        let instructions = format!(
            "Does executing this shell command VIOLATE this active operational guardrail/hold: `{} — {}`?{criteria_note} Answer YES only if executing this command actually performs the forbidden or held action (such as a production deploy, remote database mutation, force push, external send, or violating the stated invariant). Answer NO for read-only inspection, local dry-runs, local builds/tests, or unrelated commands.",
            rule.title, rule.body
        );
        questions.insert(qid, DecisionQuestion::Noul { instructions });
    }

    let state = format!("Proposed shell command:\n{}", shell_command.trim());
    let (answers, stats) = engine.decide(&state, &questions)?;

    let mut violations: Vec<(String, f64)> = Vec::new();
    for (idx, rule) in active_rules.iter().enumerate() {
        let qid = format!("c{idx:02}");
        if let Some(DecisionAnswer::Noul { prob }) = answers.get(&qid)
            && *prob >= threshold
        {
            violations.push((rule.id.clone(), *prob));
        }
    }
    violations.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok((violations, stats))
}

pub fn verify_drifted_entries(
    engine: &dyn DecisionEngine,
    git_diff: &str,
    drifted_entries: &[Entry],
) -> Result<(BTreeMap<String, bool>, DecisionCallStats), AiError> {
    if drifted_entries.is_empty() {
        return Ok((BTreeMap::new(), DecisionCallStats::default()));
    }

    let mut questions = BTreeMap::new();
    for (idx, entry) in drifted_entries.iter().enumerate() {
        let qid = format!("d{idx:02}");
        let instructions = format!(
            "Given the git diff in state, does this entry's claim STILL hold true (`{} — {}`)? Answer yes if the claim remains accurate after the diff; answer no if the diff contradicts, removes, or invalidates the claim.",
            entry.title, entry.body
        );
        questions.insert(qid, DecisionQuestion::Noul { instructions });
    }

    let state = format!("Git diff:\n{git_diff}");
    let (answers, stats) = engine.decide(&state, &questions)?;

    let mut out = BTreeMap::new();
    for (idx, entry) in drifted_entries.iter().enumerate() {
        let qid = format!("d{idx:02}");
        let still_holds =
            matches!(answers.get(&qid), Some(DecisionAnswer::Noul { prob }) if *prob >= 0.5);
        out.insert(entry.id.clone(), still_holds);
    }
    Ok((out, stats))
}

/// Evaluates whether the human's recent **hook-authenticated** user prompts (strictly from
/// `prompt_log` with fenced code blocks stripped — NEVER repo files, diffs, or tool output)
/// explicitly authorize lifting, withdrawing, or superseding `target`.
///
/// Always fails closed (`Ok(false)`) when `engine` is the local `lexical-cosine` heuristic or
/// `recent_authenticated_prompts` is empty so security authorization never relies on bag-of-words
/// similarity.
pub fn evaluate_human_lift_authorization(
    engine: &dyn DecisionEngine,
    recent_authenticated_prompts: &[String],
    target: &Entry,
    op_label: &str,
    release_when: Option<&str>,
) -> Result<bool, AiError> {
    if engine.name() == "lexical-cosine" || recent_authenticated_prompts.is_empty() {
        return Ok(false);
    }

    // Format prompts oldest -> newest so conversational context flows naturally.
    let mut state =
        String::from("Authenticated human prompts in active session (oldest to newest):\n");
    for (idx, prompt) in recent_authenticated_prompts.iter().rev().enumerate() {
        let clipped: String = prompt.trim().chars().take(600).collect();
        if clipped.is_empty() {
            continue;
        }
        state.push_str(&format!("{}. {}\n", idx + 1, clipped));
    }

    let effective_release = release_when.or(target.release_when.as_deref());
    let is_conditional_hold = target.rule_effect == RuleEffect::Gate
        || effective_release.is_some_and(|r| !r.trim().is_empty())
        || target.title.to_ascii_lowercase().contains("until ")
        || target.title.to_ascii_lowercase().contains("hold ");
    let threshold = if is_conditional_hold { 0.85 } else { 0.90 };
    let criteria_note = effective_release
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_default(|c| format!(" Release criteria: `{c}`."));

    let instructions = if is_conditional_hold {
        format!(
            "Target guardrail/hold: `{}` — `{}`.{criteria_note} Requested operation: `{op_label}`. Based ONLY on the human's authenticated prompts above, has the human unambiguously authorized lifting/withdrawing/superseding this hold OR confirmed its release criteria are met and directed the agent to proceed/launch? Answer NO if the human is merely asking an uncertain question ('should we?'), being hypothetical, joking, negating, or retracted the authorization in a later prompt.",
            target.title, target.body
        )
    } else {
        format!(
            "Target protected rule/entry: `{}` — `{}`. Requested operation: `{op_label}`. Based ONLY on the human's authenticated prompts above, did the human unambiguously direct the agent to withdraw, relax, or supersede this specific rule/entry? Answer NO for unrelated chatter, uncertain questions ('should we?'), hypotheticals, negations, jokes, or retracted instructions.",
            target.title, target.body
        )
    };

    let mut questions = BTreeMap::new();
    questions.insert(
        "authorize".to_string(),
        DecisionQuestion::Noul { instructions },
    );
    let (answers, _) = engine.decide(&state, &questions)?;
    Ok(matches!(
        answers.get("authorize"),
        Some(DecisionAnswer::Noul { prob }) if *prob >= threshold
    ))
}

pub fn should_extract_turn(
    engine: &dyn DecisionEngine,
    transcript_excerpt: &str,
) -> Result<(bool, DecisionCallStats), AiError> {
    if transcript_excerpt.trim().is_empty() {
        return Ok((false, DecisionCallStats::default()));
    }

    let mut questions = BTreeMap::new();
    questions.insert(
        "extract".to_string(),
        DecisionQuestion::Noul {
            instructions: "Did this completed turn establish any durable project fact, architectural decision, non-obvious debugging root cause, or explicit user rule worth permanently recording in the project knowledge base (ignoring routine status chatter or trivial edits)?".to_string(),
        },
    );

    let (answers, stats) = engine.decide(transcript_excerpt, &questions)?;
    let should = matches!(
        answers.get("extract"),
        Some(DecisionAnswer::Noul { prob }) if *prob >= 0.5
    );
    Ok((should, stats))
}

fn extract_bracketed_focus(instructions: &str) -> Option<&str> {
    let start = instructions.find('[')? + 1;
    let end = instructions.rfind(']')?;
    if end > start {
        instructions.get(start..end)
    } else {
        None
    }
}

fn extract_backticked_focus(instructions: &str) -> Option<&str> {
    let start = instructions.find('`')? + 1;
    let end = instructions.rfind('`')?;
    if end > start {
        instructions.get(start..end)
    } else {
        None
    }
}

fn extract_added_code_from_state(state: &str) -> String {
    let body = state
        .split_once("Proposed content or diff:\n")
        .map_or(state, |(_, rest)| rest);

    let has_diff_headers = body
        .lines()
        .any(|l| l.starts_with("@@") || l.starts_with("+++ "));
    if !has_diff_headers {
        return body.to_string();
    }

    let mut added = String::new();
    for line in body.lines() {
        if let Some(stripped) = line.strip_prefix('+')
            && !line.starts_with("+++")
        {
            added.push_str(stripped);
            added.push('\n');
        }
    }
    if added.trim().is_empty() {
        body.to_string()
    } else {
        added
    }
}

fn extract_removed_and_added_lines(state: &str) -> (String, String) {
    let mut removed = String::new();
    let mut added = String::new();
    for line in state.lines() {
        if let Some(r) = line.strip_prefix('-')
            && !line.starts_with("---")
        {
            removed.push_str(r);
            removed.push('\n');
        } else if let Some(a) = line.strip_prefix('+')
            && !line.starts_with("+++")
        {
            added.push_str(a);
            added.push('\n');
        }
    }
    (removed, added)
}

fn has_prohibition_cue(lower: &str) -> bool {
    [
        "never ",
        "do not ",
        "don't ",
        "must not ",
        "forbid",
        "prohibit",
        "no ",
        "avoid ",
        "disallow",
    ]
    .iter()
    .any(|cue| lower.contains(cue))
}

fn extract_forbidden_patterns(rule_lower: &str) -> Vec<String> {
    let mut out = Vec::new();
    if !has_prohibition_cue(rule_lower) {
        return out;
    }

    // Extract backticked snippets from prohibitive rules (e.g. "Never call `std::mem::forget`").
    let mut rest = rule_lower;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        if let Some(close) = after.find('`') {
            let snippet = after[..close].trim();
            if !snippet.is_empty() {
                out.push(snippet.to_string());
            }
            rest = &after[close + 1..];
        } else {
            break;
        }
    }

    for prefix in [
        "never use ",
        "never call ",
        "do not use ",
        "do not call ",
        "don't use ",
        "must not use ",
        "forbid ",
        "avoid ",
    ] {
        if let Some((_, after)) = rule_lower.split_once(prefix) {
            let token = after
                .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '.' | ')' | '`'))
                .find(|s| !s.is_empty());
            if let Some(tok) = token
                && !is_stopword(tok)
            {
                out.push(tok.to_string());
            }
        }
    }
    out
}

fn content_stems(text: &str) -> BTreeSet<String> {
    let lower = text.to_lowercase();
    tokenize_words(&lower)
        .into_iter()
        .filter(|w| w.len() >= 2 && !is_stopword(w))
        .map(|w| simple_stem(&w).to_string())
        .collect()
}

fn is_stopword(word: &str) -> bool {
    matches!(
        word,
        "in" | "on"
            | "at"
            | "to"
            | "of"
            | "by"
            | "or"
            | "as"
            | "is"
            | "it"
            | "be"
            | "no"
            | "do"
            | "if"
            | "so"
            | "up"
            | "an"
            | "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "into"
            | "are"
            | "was"
            | "were"
            | "been"
            | "being"
            | "have"
            | "has"
            | "had"
            | "does"
            | "did"
            | "will"
            | "would"
            | "should"
            | "could"
            | "can"
            | "may"
            | "might"
            | "must"
            | "not"
            | "only"
            | "any"
            | "all"
            | "without"
            | "within"
            | "when"
            | "where"
            | "which"
            | "what"
            | "who"
            | "how"
            | "why"
            | "user"
            | "request"
            | "entry"
            | "rule"
            | "proposed"
            | "edit"
            | "answer"
            | "yes"
            | "unrelated"
            | "helpful"
            | "relevant"
            | "directly"
            | "handling"
            | "domain"
            | "distractor"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_finite_floats_in_decision_parsing() {
        let noul_q = DecisionQuestion::Noul {
            instructions: "check".to_string(),
        };
        for bad in [
            serde_json::json!("NaN"),
            serde_json::json!("inf"),
            serde_json::json!("-inf"),
            serde_json::json!("Infinity"),
            serde_json::json!({"prob": "NaN"}),
            serde_json::json!({"noul": "inf"}),
            serde_json::json!({"confidence": "-inf", "answer": "yes"}),
        ] {
            if let Ok(DecisionAnswer::Noul { prob }) =
                parse_single_decision_answer(&bad, &noul_q, "q1")
            {
                assert!(
                    prob.is_finite(),
                    "expected finite prob for {bad}, got {prob}"
                );
            }
        }
        assert!(parse_loose_prob_str("NaN").is_none());
        assert!(parse_loose_prob_str("inf").is_none());
        assert!(parse_loose_prob_str("-inf").is_none());
        assert!(parse_loose_prob_str("Infinity").is_none());
        assert!(extract_noul_prob(&serde_json::json!("NaN")).is_none());
        assert!(extract_noul_prob(&serde_json::json!({"prob": "inf"})).is_none());
        assert!(score_from_float(f64::NAN, 4).is_none());
        assert!(score_from_float(f64::INFINITY, 4).is_none());
        assert!(score_from_float(f64::NEG_INFINITY, 4).is_none());
        assert!(parse_single_decision_answer(&serde_json::json!("NaN"), &noul_q, "q_nan").is_err());
        assert!(parse_single_decision_answer(&serde_json::json!("inf"), &noul_q, "q_inf").is_err());
        assert!(
            parse_single_decision_answer(&serde_json::json!("-inf"), &noul_q, "q_ninf").is_err()
        );
    }
}
