use std::collections::BTreeSet;
use std::env;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use fc_core::{Authority, EntryKind, RuleEffect};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::decision::extract_balanced_json;
use crate::http::{block_on_io, build_http_client, read_response_text_limited};
use crate::{AiError, macos_fm_available, macos_fm_complete, redact_url_secrets, truncate_utf8};

pub const DEFAULT_HARNESS_TIMEOUT_SECS: u64 = 25;
pub const DEFAULT_PI_EXTRACT_MODEL: &str = "openai-codex/gpt-6-luna";
pub const DEFAULT_CLAUDE_EXTRACT_MODEL: &str = "claude-haiku-4-5";
pub const DEFAULT_CODEX_EXTRACT_MODEL: &str = "gpt-5-codex-mini";
const FM_EXTRACTION_MAX_CHARS: usize = 7_500;

pub const EXTRACTION_SYSTEM_PROMPT: &str = "\
You are a strict, anti-noise project knowledge extractor for an engineering repository.

Extract ONLY durable, high-signal entries that a future engineer or coding agent could not cheaply rediscover by opening a single file:
1. Explicit human directives, constraints, or settled choices (`kind`: \"rule\" or \"decision\", `authority`: \"human_decided\" or \"human_stated\"). You MUST copy an exact verbatim `source_quote` from the human's words in the transcript.
2. Resolved architectural decisions and design trade-offs (`kind`: \"decision\").
3. Non-obvious debugging root causes, verified runtime invariants, or subtle external API behaviors (`kind`: \"fact\", `authority`: \"agent_observed\").

STRICT ANTI-NOISE RULES:
- Return `[]` when the transcript contains only status updates, first-person mid-turn narration (\"I merged...\", \"kicked off...\", \"waiting for...\"), test/benchmark runs, raw shell scripts or CLI loops (`for id in ...`, `git merge`, `fireclick kb/task ...`), harness UI/settings notices (`<USER_SETTINGS_CHANGE>`, model selection changes), routine code edits, greetings, or unsettled exploratory Q&A before a decision is finalized.
- Never extract temporary plans, TODOs, one-off CLI invocations, line numbers that drift rapidly, or raw credentials/secrets.
- Never invent a `source_quote`; set `source_quote` to `null` for `agent_observed` and `agent_inferred` entries.

Respond ONLY with a valid JSON array (no markdown fences, no commentary). Each element must follow:
{
  \"kind\": \"fact\" | \"decision\" | \"rule\",
  \"authority\": \"human_decided\" | \"human_stated\" | \"agent_observed\" | \"agent_inferred\",
  \"rule_effect\": \"guide\" | \"verify\" | \"block\",
  \"title\": \"concise specific summary (<90 chars)\",
  \"body\": \"clear self-contained explanation with concrete rationale\",
  \"source_quote\": \"verbatim quote from user message\" | null,
  \"tags\": [\"short-tag\"],
  \"file_anchors\": [\"repo/relative/path.rs\"]
}";

const EXTRACTION_COMPACT_SYSTEM_PROMPT: &str = "\
Extract ONLY durable engineering facts, settled architectural decisions, or explicit human rules from the transcript. Return [] for status updates, first-person progress narration (I merged/kicked off/waiting), raw shell scripts/CLI loops, fireclick task/kb bookkeeping, harness setting notices (model selection), one-off test/benchmark outputs, routine edits, or unsettled brainstorming. Preserve verbatim source_quote for human rules/decisions. Output ONLY a JSON array of objects with fields: kind (fact|decision|rule), authority (human_decided|human_stated|agent_observed|agent_inferred), rule_effect (guide|verify|block), title, body, source_quote (string|null), tags ([string]), file_anchors ([string]).";

pub const PERSONAL_MEMORY_EXTRACTION_PROMPT: &str = "\
You are a high-precision personal & domain memory distiller building a long-term second brain from past chat conversations.

Extract ONLY durable, high-value entries worth remembering months from now across conversations:
1. Standing Preferences, Communication Style & Behavioral Directives (`kind`: \"rule\", `authority`: \"human_decided\" or \"human_stated\", with an exact verbatim `source_quote` from the user's message).
2. Personal Identity, Biography, Household, Health/Medical Context, Financial Principles, Culinary/Research Findings, & Ongoing Creative/Technical Projects (`kind`: \"fact\", `authority`: \"human_stated\" when stated by the user with verbatim `source_quote`, or \"agent_observed\" for researched synthesis).
3. People, Collaborators, & Providers (`kind`: \"fact\", include `\"people\"` in `tags`).
4. Settled Life, Project, or Architectural Decisions & Their Rationale (`kind`: \"decision\").

STRICT ANTI-NOISE & PRIVACY RULES:
- Return `[]` for one-off throwaway tasks (quick translations, minor grammar tweaks, throwaway arithmetic, transient troubleshooting with no lasting lesson).
- NEVER extract passwords, API keys, SSNs, full account numbers, or raw credentials.
- Never invent a `source_quote`; set `source_quote` to `null` unless copied verbatim from the user's message.

Respond ONLY with a valid JSON array (no markdown fences, no commentary). Each element must follow:
{
  \"kind\": \"fact\" | \"decision\" | \"rule\",
  \"authority\": \"human_decided\" | \"human_stated\" | \"agent_observed\" | \"agent_inferred\",
  \"rule_effect\": \"guide\",
  \"title\": \"concise specific summary (<90 chars)\",
  \"body\": \"clear self-contained explanation preserving key specifics, names, numbers, and rationale\",
  \"source_quote\": \"verbatim quote from user message\" | null,
  \"tags\": [\"topic-tag\"],
  \"file_anchors\": []
}";

const PERSONAL_COMPACT_SYSTEM_PROMPT: &str = "\
Extract ONLY durable personal facts (biography, health, projects, people, domain findings), settled decisions, or explicit user communication/workflow preferences from the conversation. Ignore throwaway chatter and never include secrets (return [] if nothing durable). Copy verbatim source_quote for human_stated/human_decided entries. Output ONLY a JSON array of objects: kind (fact|decision|rule), authority (human_decided|human_stated|agent_observed|agent_inferred), rule_effect (guide), title, body, source_quote (string|null), tags ([string]), file_anchors ([]).";

const fn default_proposed_rule_effect() -> RuleEffect {
    RuleEffect::Guide
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedEntry {
    pub kind: EntryKind,
    pub authority: Authority,
    #[serde(default = "default_proposed_rule_effect")]
    pub rule_effect: RuleEffect,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_quote: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub file_anchors: Vec<String>,
}

pub trait SessionExtractor: Send + Sync {
    fn name(&self) -> &str;
    fn extract(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError>;
    fn extract_personal(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError> {
        self.extract(transcript)
    }
}

pub fn build_extraction_user_prompt(transcript: &str) -> String {
    format!(
        "Analyze the following session transcript and output ONLY a JSON array of durable knowledge entries (or `[]` if none):\n\n<TRANSCRIPT>\n{}\n</TRANSCRIPT>",
        transcript.trim()
    )
}

pub fn parse_proposed_entries(
    raw_output: &str,
    transcript: &str,
) -> Result<Vec<ProposedEntry>, AiError> {
    let trimmed = strip_markdown_code_fence(raw_output.trim());
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let json_val = if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        v
    } else if let Some(arr) = extract_balanced_json(trimmed, b'[', b']') {
        arr
    } else if let Some(obj) = extract_balanced_json(trimmed, b'{', b'}') {
        obj
    } else {
        return Err(AiError::InvalidResponse(format!(
            "extractor output did not contain valid JSON: {}",
            truncate_utf8(trimmed, 200)
        )));
    };

    let items: Vec<Value> = match json_val {
        Value::Array(arr) => arr,
        Value::Object(mut map) => {
            if let Some(Value::Array(arr)) = map
                .remove("entries")
                .or_else(|| map.remove("items"))
                .or_else(|| map.remove("proposed_entries"))
            {
                arr
            } else if map.contains_key("title") && map.contains_key("body") {
                vec![Value::Object(map)]
            } else {
                Vec::new()
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            return Err(AiError::InvalidResponse(
                "extractor JSON was neither array nor object".into(),
            ));
        }
    };

    let mut raw_entries = Vec::with_capacity(items.len());
    for item in items {
        if let Ok(entry) = serde_json::from_value::<ProposedEntry>(item) {
            raw_entries.push(entry);
        }
    }

    Ok(sanitize_proposed_entries(raw_entries, transcript))
}

pub fn sanitize_proposed_entries(
    entries: Vec<ProposedEntry>,
    transcript: &str,
) -> Vec<ProposedEntry> {
    let mut seen_titles = BTreeSet::new();
    let mut out = Vec::with_capacity(entries.len());

    for mut entry in entries {
        entry.title = entry.title.trim().to_string();
        entry.body = entry.body.trim().to_string();
        if entry.title.is_empty() || entry.body.is_empty() {
            continue;
        }

        let norm_title = entry.title.to_lowercase();
        if !seen_titles.insert(norm_title) {
            continue;
        }

        entry.source_quote = entry
            .source_quote
            .map(|q| q.trim().to_string())
            .filter(|q| !q.is_empty());

        // Enforce provenance integrity: human authority requires a verbatim quote present in the transcript.
        if matches!(
            entry.authority,
            Authority::HumanDecided | Authority::HumanStated
        ) {
            let quote_valid = entry
                .source_quote
                .as_deref()
                .is_some_and(|q| transcript.is_empty() || transcript.contains(q));
            if !quote_valid {
                entry.authority = Authority::AgentInferred;
                if !transcript.is_empty() {
                    entry.source_quote = None;
                }
            }
        }

        // Non-rule entries always use Guide rule_effect.
        if entry.kind != EntryKind::Rule {
            entry.rule_effect = RuleEffect::Guide;
        }

        entry.tags = entry
            .tags
            .into_iter()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        entry.file_anchors = entry
            .file_anchors
            .into_iter()
            .map(|p| {
                let s = p.trim();
                let s = s.strip_prefix("file:").unwrap_or(s);
                let s = s.strip_prefix("./").unwrap_or(s);
                s.trim().to_string()
            })
            .filter(|p| !p.is_empty() && !p.starts_with('/'))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        out.push(entry);
    }

    out
}

fn strip_markdown_code_fence(s: &str) -> &str {
    if let Some(after_open) = s.strip_prefix("```") {
        let rest = after_open
            .find('\n')
            .map_or(after_open, |nl| &after_open[nl + 1..]);
        if let Some(before_close) = rest.trim_end().strip_suffix("```") {
            return before_close.trim();
        }
    }
    s
}

pub struct HttpChatExtractor {
    name: String,
    base_url: String,
    api_key: Option<String>,
    model: String,
    client: Client,
}

impl HttpChatExtractor {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
    ) -> Self {
        let base_str = base_url.into().trim_end_matches('/').to_string();
        let model_str = model.into();
        let client = build_http_client(Duration::from_secs(10), Duration::from_secs(30));
        Self {
            name: format!("http-chat:{model_str}"),
            base_url: base_str,
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            model: model_str,
            client,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.client = build_http_client(Duration::from_secs(10).min(timeout), timeout);
        self
    }
}

impl HttpChatExtractor {
    fn extract_with_prompt(
        &self,
        system_prompt: &str,
        transcript: &str,
    ) -> Result<Vec<ProposedEntry>, AiError> {
        if transcript.trim().is_empty() {
            return Ok(Vec::new());
        }

        let url = format!("{}/chat/completions", self.base_url);
        let body = json!({
            "model": self.model,
            "temperature": 0.0,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": build_extraction_user_prompt(transcript) }
            ]
        });

        let mut req = self.client.post(&url);
        if let Some(key) = &self.api_key {
            req = req.header("Authorization", format!("Bearer {}", key.trim()));
        }
        req = req.json(&body);

        let (status, raw_body): (u16, String) = block_on_io(async move {
            let resp = req
                .send()
                .await
                .map_err(|e| redact_url_secrets(&e.to_string()))?;
            let status = resp.status().as_u16();
            let raw = read_response_text_limited(resp, 8 * 1024 * 1024)
                .await
                .map_err(|e| redact_url_secrets(&e))?;
            Ok::<(u16, String), String>((status, raw))
        })
        .map_err(AiError::Http)?;

        if !(200..300).contains(&status) {
            return Err(AiError::Http(format!(
                "HTTP {status}: {}",
                truncate_utf8(&redact_url_secrets(&raw_body), 400)
            )));
        }

        let parsed: Value = serde_json::from_str(&raw_body)?;
        let content = extract_chat_message_content(&parsed).ok_or_else(|| {
            AiError::InvalidResponse(
                "chat/completions response missing choices[0].message.content".into(),
            )
        })?;

        parse_proposed_entries(&content, transcript)
    }
}

impl SessionExtractor for HttpChatExtractor {
    fn name(&self) -> &str {
        &self.name
    }

    fn extract(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError> {
        self.extract_with_prompt(EXTRACTION_SYSTEM_PROMPT, transcript)
    }

    fn extract_personal(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError> {
        self.extract_with_prompt(PERSONAL_MEMORY_EXTRACTION_PROMPT, transcript)
    }
}

fn extract_chat_message_content(resp: &Value) -> Option<String> {
    let msg = resp.get("choices")?.as_array()?.first()?.get("message")?;
    let content = msg.get("content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    if let Some(parts) = content.as_array() {
        let mut combined = String::new();
        for p in parts {
            if let Some(t) = p.get("text").and_then(Value::as_str) {
                combined.push_str(t);
            }
        }
        if !combined.is_empty() {
            return Some(combined);
        }
    }
    None
}

type FmCompletionFn = dyn Fn(&str, &str) -> Result<String, String> + Send + Sync;

pub struct MacOsFoundationExtractor {
    completer: Arc<FmCompletionFn>,
    availability_override: Option<bool>,
}

impl Default for MacOsFoundationExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsFoundationExtractor {
    pub fn new() -> Self {
        Self {
            completer: Arc::new(macos_fm_complete),
            availability_override: None,
        }
    }

    pub fn with_completer<F>(completer: F) -> Self
    where
        F: Fn(&str, &str) -> Result<String, String> + Send + Sync + 'static,
    {
        Self {
            completer: Arc::new(completer),
            availability_override: Some(true),
        }
    }

    fn is_available(&self) -> bool {
        self.availability_override
            .unwrap_or_else(macos_fm_available)
    }
}

impl SessionExtractor for MacOsFoundationExtractor {
    fn name(&self) -> &str {
        "macos-foundation-extractor"
    }

    fn extract(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError> {
        if transcript.trim().is_empty() {
            return Ok(Vec::new());
        }
        if !self.is_available() {
            return Err(AiError::FoundationModels(
                "macOS FoundationModels is not available on this host".into(),
            ));
        }

        let bounded = truncate_head_and_tail_utf8(transcript, FM_EXTRACTION_MAX_CHARS);
        let user_prompt = build_extraction_user_prompt(&bounded);
        let reply = (self.completer)(EXTRACTION_COMPACT_SYSTEM_PROMPT, &user_prompt)
            .map_err(AiError::FoundationModels)?;

        parse_proposed_entries(&reply, transcript)
    }

    fn extract_personal(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError> {
        if transcript.trim().is_empty() {
            return Ok(Vec::new());
        }
        if !self.is_available() {
            return Err(AiError::FoundationModels(
                "macOS FoundationModels is not available on this host".into(),
            ));
        }

        let bounded = truncate_head_and_tail_utf8(transcript, FM_EXTRACTION_MAX_CHARS);
        let user_prompt = build_extraction_user_prompt(&bounded);
        let reply = (self.completer)(PERSONAL_COMPACT_SYSTEM_PROMPT, &user_prompt)
            .map_err(AiError::FoundationModels)?;

        parse_proposed_entries(&reply, transcript)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessCliKind {
    Pi,
    Claude,
    Codex,
}

impl HarnessCliKind {
    pub fn binary_name(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Pi => DEFAULT_PI_EXTRACT_MODEL,
            Self::Claude => DEFAULT_CLAUDE_EXTRACT_MODEL,
            Self::Codex => DEFAULT_CODEX_EXTRACT_MODEL,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HarnessCliExtractor {
    kind: HarnessCliKind,
    program: PathBuf,
    custom_args: Option<Vec<String>>,
    model: String,
    timeout: Duration,
}

impl HarnessCliExtractor {
    pub fn detect() -> Option<Self> {
        for kind in [
            HarnessCliKind::Pi,
            HarnessCliKind::Claude,
            HarnessCliKind::Codex,
        ] {
            if let Some(bin_path) = find_executable_on_path(kind.binary_name()) {
                return Some(Self {
                    kind,
                    program: bin_path,
                    custom_args: None,
                    model: kind.default_model().to_string(),
                    timeout: Duration::from_secs(DEFAULT_HARNESS_TIMEOUT_SECS),
                });
            }
        }
        None
    }

    pub fn new(kind: HarnessCliKind, program: impl Into<PathBuf>) -> Self {
        Self {
            kind,
            program: program.into(),
            custom_args: None,
            model: kind.default_model().to_string(),
            timeout: Duration::from_secs(DEFAULT_HARNESS_TIMEOUT_SECS),
        }
    }

    pub fn with_custom_command(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            kind: HarnessCliKind::Pi,
            program: program.into(),
            custom_args: Some(args),
            model: "custom".to_string(),
            timeout: Duration::from_secs(DEFAULT_HARNESS_TIMEOUT_SECS),
        }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn build_args(&self) -> Vec<String> {
        if let Some(custom) = &self.custom_args {
            return custom.clone();
        }
        match self.kind {
            HarnessCliKind::Pi => vec![
                "-p".into(),
                "--no-tools".into(),
                "--no-extensions".into(),
                "--no-context-files".into(),
                "--no-session".into(),
                "--model".into(),
                self.model.clone(),
            ],
            HarnessCliKind::Claude => vec![
                "-p".into(),
                "--tools".into(),
                String::new(),
                "--strict-mcp-config".into(),
                "--model".into(),
                self.model.clone(),
            ],
            HarnessCliKind::Codex => vec![
                "exec".into(),
                "--skip-git-repo-check".into(),
                "-c".into(),
                format!("model=\"{}\"", self.model),
                "-".into(),
            ],
        }
    }
}

impl SessionExtractor for HarnessCliExtractor {
    fn name(&self) -> &str {
        match self.kind {
            HarnessCliKind::Pi => "harness-cli:pi",
            HarnessCliKind::Claude => "harness-cli:claude",
            HarnessCliKind::Codex => "harness-cli:codex",
        }
    }

    fn extract(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError> {
        if transcript.trim().is_empty() {
            return Ok(Vec::new());
        }

        // Prevent recursive hook invocation if we are already inside a harness extraction subprocess.
        if is_extraction_subprocess() {
            return Ok(Vec::new());
        }

        let combined_prompt = format!(
            "{EXTRACTION_SYSTEM_PROMPT}\n\n{}",
            build_extraction_user_prompt(transcript)
        );

        let args = self.build_args();
        let stdout_text =
            run_headless_subprocess(&self.program, &args, &combined_prompt, self.timeout)?;
        parse_proposed_entries(&stdout_text, transcript)
    }
}

pub fn is_extraction_subprocess() -> bool {
    [
        "FIRECLICK_SUBPROCESS",
        "FABRIKIT_KB_SUBPROCESS",
        "FABRIKIT_PI_KB_SUBPROCESS",
    ]
    .into_iter()
    .any(|var| env::var(var).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE")))
}

fn find_executable_on_path(bin_name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(bin_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs_err::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn run_headless_subprocess(
    program: &Path,
    args: &[String],
    stdin_payload: &str,
    timeout: Duration,
) -> Result<String, AiError> {
    const MAX_SUBPROCESS_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("FIRECLICK_SUBPROCESS", "1")
        .env("FABRIKIT_KB_SUBPROCESS", "1")
        .env("FABRIKIT_PI_KB_SUBPROCESS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| AiError::Subprocess(format!("failed to spawn {}: {e}", program.display())))?;

    if let Some(mut stdin_pipe) = child.stdin.take() {
        let payload_bytes = stdin_payload.as_bytes().to_vec();
        thread::spawn(move || {
            let _ = stdin_pipe.write_all(&payload_bytes);
            let _ = stdin_pipe.flush();
        });
    }

    let stdout_handle = child.stdout.take().map(|out| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.take(MAX_SUBPROCESS_OUTPUT_BYTES).read_to_end(&mut buf);
            buf
        })
    });

    let stderr_handle = child.stderr.take().map(|err| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.take(MAX_SUBPROCESS_OUTPUT_BYTES).read_to_end(&mut buf);
            buf
        })
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(AiError::Subprocess(format!(
                        "headless extractor {} timed out after {}ms",
                        program.display(),
                        timeout.as_millis()
                    )));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(AiError::Subprocess(format!(
                    "failed polling {}: {e}",
                    program.display()
                )));
            }
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        let stderr_str = String::from_utf8_lossy(&stderr_bytes);
        return Err(AiError::Subprocess(format!(
            "extractor {} exited with {status}: {}",
            program.display(),
            truncate_utf8(&redact_url_secrets(stderr_str.trim()), 300)
        )));
    }

    String::from_utf8(stdout_bytes)
        .map_err(|e| AiError::InvalidResponse(format!("extractor stdout was not UTF-8: {e}")))
}

fn truncate_head_and_tail_utf8(text: &str, max_chars: usize) -> String {
    if text.len() <= max_chars {
        return text.to_string();
    }
    let half = max_chars / 2;
    let head = truncate_utf8(text, half);
    let tail_start = {
        let mut idx = text.len().saturating_sub(half);
        while idx < text.len() && !text.is_char_boundary(idx) {
            idx += 1;
        }
        idx
    };
    format!("{head}\n...[truncated]...\n{}", &text[tail_start..])
}

pub struct AutoSessionExtractor {
    extractors: Vec<Box<dyn SessionExtractor>>,
}

impl Default for AutoSessionExtractor {
    fn default() -> Self {
        Self::from_env()
    }
}

impl AutoSessionExtractor {
    pub fn new(extractors: Vec<Box<dyn SessionExtractor>>) -> Self {
        Self { extractors }
    }

    pub fn from_env() -> Self {
        let mut extractors: Vec<Box<dyn SessionExtractor>> = Vec::new();

        if let Some(or_key) = env::var("FIRECLICK_OPENROUTER_API_KEY")
            .ok()
            .or_else(|| env::var("OPENROUTER_API_KEY").ok())
            .filter(|s| !s.trim().is_empty())
        {
            let model = env::var("FIRECLICK_EXTRACT_MODEL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "google/gemini-3.8-flash".to_string());
            extractors.push(Box::new(HttpChatExtractor::new(
                "https://openrouter.ai/api/v1",
                Some(or_key),
                model,
            )));
        }

        if macos_fm_available() {
            extractors.push(Box::new(MacOsFoundationExtractor::new()));
        }

        if let Some(cli) = HarnessCliExtractor::detect() {
            extractors.push(Box::new(cli));
        }

        Self::new(extractors)
    }
}

impl SessionExtractor for AutoSessionExtractor {
    fn name(&self) -> &str {
        "auto-session-extractor"
    }

    fn extract(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError> {
        let mut last_err: Option<AiError> = None;
        for ext in &self.extractors {
            match ext.extract(transcript) {
                Ok(entries) => return Ok(entries),
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(err) = last_err {
            Err(err)
        } else {
            Ok(Vec::new())
        }
    }

    fn extract_personal(&self, transcript: &str) -> Result<Vec<ProposedEntry>, AiError> {
        let mut last_err: Option<AiError> = None;
        for ext in &self.extractors {
            match ext.extract_personal(transcript) {
                Ok(entries) => return Ok(entries),
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(err) = last_err {
            Err(err)
        } else {
            Ok(Vec::new())
        }
    }
}
