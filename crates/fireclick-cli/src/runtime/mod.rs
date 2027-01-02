use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use fc_ai::{
    AiError, AutoDecisionEngine, AutoSessionExtractor, BGE_RERANKER_BASE_MODEL_ID,
    BGE_SMALL_MODEL_ID, CandleBertEmbedder, DEFAULT_EMBED_DIM, DEFAULT_LOCAL_RERANK_MIN_PROB,
    DEFAULT_LOCAL_RERANK_TOP_K, DETERMINISTIC_MODEL_ID, DecisionCallStats, DecisionEngine,
    DeterministicHashEmbedder, Embedder, HarnessCliExtractor, HttpChatExtractor,
    HttpDecisionsEngine, HttpEmbedder, LexicalCosineDecisionEngine, MODEL_GEMINI_DECISION_1,
    MODEL_GEMINI_DECISION_2, MODEL_JEV_1_14, MacOsFoundationDecisionEngine,
    MacOsFoundationExtractor, ProposedEntry, SessionExtractor, cached_local_reranker,
    deterministic_ai_enabled, ensure_bge_reranker_base_cached, ensure_bge_small_cached,
    is_bge_reranker_base_cached, is_bge_small_cached, macos_fm_available, rerank_entries,
    rerank_entries_with_cross_encoder, verify_drifted_entries,
};
use fc_core::{
    AccessScope, Anchor, AnchorKind, Authority, BriefRenderOptions, BriefRequest,
    ClaudeImportOptions, CoreError, DecisionAnswer, DecisionQuestion, DocsHybridQuery,
    DocsNoteView, DocsWriteOutcome, DriftedAnchorReport, EmbedModelChangedWarning, Entry,
    EntryKind, EntryStatus, FireclickHome, FrontierSummary, HybridQuery, KnowledgeStore, Layer,
    Link, LinkRelation, LlmMode, NewEntry, NewTask, OpenDecisionInput, ProjectRegistry,
    ProjectRegistryEntry, ProjectionExportReport, ProjectionFormat, ResolvedConfig, RuleEffect,
    ScopeKind, ScopeRef, ScoredEntry, SecretSource, SessionArchive, SessionQueryContext,
    SupersedeEntry, TargetKind, TaskGateError, TaskKind, TaskRecord, TaskStatus, TransitionOptions,
    TriagedFinding, ValidationKind, ValidationRun, ValidationTier, ValidationVerdict,
    WorkspaceDiffFingerprint, compute_workspace_diff_fingerprint, current_head_sha,
    derive_slug_from_project_id, estimate_tokens, extract_symbols, format_brief_entry,
    format_brief_entry_capped, glob_matches, import_claude_export, import_local_jsonl_sessions,
    is_global_entry_shadowed_by_keys, merge_scoped_hits, normalize_rel_path, projection_for_config,
    resolve_secret, sanitize_slug, short_sha256_hex, write_doc_inbox_guarded,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod briefing;
mod feature_flags;
mod tasks_ops;
mod validation_nlp;

pub use self::feature_flags::*;
pub use self::validation_nlp::claims_unproven_preexisting_failure;
pub use self::validation_nlp::{is_ephemeral_operational_noise, is_ephemeral_turn_deferral};

use self::briefing::resolve_bare_symbol_in_files;
use self::validation_nlp::{
    entries_appear_contradictory, entries_have_conflicting_polarity,
    entries_share_anchor_or_unanchored, entry_overlaps_path, is_real_guardrail_or_gate_bounce,
    safe_markdown_code_fence, sanitize_clean_room_excerpt, scrub_local_paths,
    token_jaccard_similarity,
};

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("{0}")]
    Core(#[from] CoreError),
    #[error("{0}")]
    TaskGate(#[from] TaskGateError),
    #[error("{0}")]
    Ai(#[from] AiError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("TOML parse error: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("TOML serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),
    #[error("{0}")]
    Usage(String),
}

impl CliError {
    pub const fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) => 2,
            Self::Core(_)
            | Self::TaskGate(_)
            | Self::Ai(_)
            | Self::Io(_)
            | Self::Json(_)
            | Self::TomlDe(_)
            | Self::TomlSer(_) => 1,
        }
    }
}

struct SharedCandleEmbedder(Arc<CandleBertEmbedder>);

impl Embedder for SharedCandleEmbedder {
    fn model_id(&self) -> &str {
        self.0.model_id()
    }

    fn dim(&self) -> usize {
        self.0.dim()
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, AiError> {
        self.0.embed_batch(texts)
    }

    fn embed_one(&self, text: &str) -> Result<Vec<f32>, AiError> {
        self.0.embed_one(text)
    }
}

static CANDLE_EMBEDDER_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<CandleBertEmbedder>>>> =
    OnceLock::new();

fn cached_candle_embedder(
    cache_dir: &Path,
    allow_download: bool,
) -> Result<Arc<CandleBertEmbedder>, AiError> {
    let key = fs::canonicalize(cache_dir).unwrap_or_else(|_| cache_dir.to_path_buf());
    let cache = CANDLE_EMBEDDER_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(&key) {
            return Ok(Arc::clone(existing));
        }
    }

    let loaded = if allow_download {
        CandleBertEmbedder::from_cache(cache_dir)?
    } else {
        CandleBertEmbedder::from_cached_only(cache_dir)?
    };
    let arc = Arc::new(loaded);
    let final_key = fs::canonicalize(cache_dir).unwrap_or_else(|_| key.clone());
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = guard
        .entry(final_key.clone())
        .or_insert_with(|| Arc::clone(&arc));
    let result = Arc::clone(entry);
    if final_key != key {
        guard.entry(key).or_insert_with(|| Arc::clone(&result));
    }
    Ok(result)
}

/// Resolves the model cache directory, preferring `<FIRECLICK_HOME>` and falling back to a
/// pre-cached read-only user cache under `$HOME/.agents/fireclick` so isolated test/eval sandboxes
/// reuse immutable BGE weights without re-downloading 133 MB.
pub fn resolve_model_cache_dir(home: &FireclickHome) -> PathBuf {
    if is_bge_small_cached(home.as_path()) {
        return home.as_path().to_path_buf();
    }
    if let Some(user_home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
        let shared = PathBuf::from(user_home).join(".agents").join("fireclick");
        if is_bge_small_cached(&shared) {
            return shared;
        }
    }
    home.as_path().to_path_buf()
}

/// Resolves the cross-encoder reranker model cache directory, preferring `<FIRECLICK_HOME>` and
/// falling back to `$HOME/.agents/fireclick` so isolated sandboxes reuse cached `bge-reranker-base` weights.
pub fn resolve_reranker_cache_dir(home: &FireclickHome) -> PathBuf {
    if is_bge_reranker_base_cached(home.as_path()) {
        return home.as_path().to_path_buf();
    }
    if let Some(user_home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
        let shared = PathBuf::from(user_home).join(".agents").join("fireclick");
        if is_bge_reranker_base_cached(&shared) {
            return shared;
        }
    }
    home.as_path().to_path_buf()
}

const SKILL_INDEX_BACKOFF_SECS: u64 = 60;

const SKILL_INDEX_LAUNCH_DEBOUNCE_SECS: u64 = 3;

/// Exclusive OS-enforced advisory lock (`std::fs::File::try_lock`) on a persistent, never-unlinked
/// lock file under `<fireclick_home>/stores/user/`. Kernel ownership guarantees zero TOCTOU
/// reclamation races, zero PID-file truncation hazards, and automatic release on process exit or
/// `SIGKILL`.
pub struct SkillIndexerLease {
    file: fs::File,
}

impl Drop for SkillIndexerLease {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn skill_indexer_lock_path(home: &FireclickHome) -> PathBuf {
    home.as_path().join("stores/user/.skills-index.lock")
}

fn skill_publish_lock_path(home: &FireclickHome) -> PathBuf {
    home.as_path().join("stores/user/.skills-publish.lock")
}

fn skill_indexer_launch_path(home: &FireclickHome) -> PathBuf {
    home.as_path().join("stores/user/.skills-index.launch")
}

fn skill_indexer_backoff_path(home: &FireclickHome) -> PathBuf {
    home.as_path().join("stores/user/skills-index.backoff")
}

fn try_lock_persistent_file(lock_path: &Path) -> Result<Option<fs::File>, CliError> {
    if let Some(parent) = lock_path.parent()
        && !parent.is_dir()
    {
        fs::create_dir_all(parent)?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(err)) => Err(err.into()),
    }
}

/// Non-blocking acquisition of the exclusive skill catalog indexer kernel lease.
/// Returns `Ok(Some(lease))` if acquired, `Ok(None)` if another live process currently holds it,
/// or `Err(e)` if the lock file cannot be opened or locked.
pub fn try_acquire_skill_indexer_lease(
    home: &FireclickHome,
) -> Result<Option<SkillIndexerLease>, CliError> {
    let lock_path = skill_indexer_lock_path(home);
    Ok(try_lock_persistent_file(&lock_path)?.map(|file| SkillIndexerLease { file }))
}

/// Bounded blocking acquisition of the exclusive skill catalog indexer kernel lease.
pub fn acquire_skill_indexer_lease_blocking(
    home: &FireclickHome,
    timeout: Duration,
) -> Result<Option<SkillIndexerLease>, CliError> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(lease) = try_acquire_skill_indexer_lease(home)? {
            return Ok(Some(lease));
        }
        if std::time::Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn acquire_skill_publish_lock(
    home: &FireclickHome,
    timeout: Duration,
) -> Result<Option<fs::File>, CliError> {
    let lock_path = skill_publish_lock_path(home);
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(file) = try_lock_persistent_file(&lock_path)? {
            return Ok(Some(file));
        }
        if timeout.is_zero() || std::time::Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

pub fn skill_indexer_in_backoff(home: &FireclickHome) -> bool {
    let path = skill_indexer_backoff_path(home);
    std::fs::metadata(&path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|mtime| mtime.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(SKILL_INDEX_BACKOFF_SECS))
}

pub fn record_skill_indexer_backoff(home: &FireclickHome) {
    let path = skill_indexer_backoff_path(home);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let _ = std::fs::write(&path, format!("{now_secs}\n"));
}

pub fn clear_skill_indexer_backoff(home: &FireclickHome) {
    let _ = std::fs::remove_file(skill_indexer_backoff_path(home));
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    len: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let (mtime_secs, mtime_nanos) = match meta.modified() {
        Ok(st) => match st.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => (
                i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
                d.subsec_nanos(),
            ),
            Err(_) => (0, 0),
        },
        Err(_) => (0, 0),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Some(FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime_secs,
            mtime_nanos,
        })
    }
    #[cfg(not(unix))]
    {
        Some(FileStamp {
            len: meta.len(),
            mtime_secs,
            mtime_nanos,
        })
    }
}

pub(crate) struct CachedSkillCatalog {
    store: fc_core::SkillCatalogStore,
    read_only: bool,
    rw_error: Option<String>,
    stamp: Option<FileStamp>,
}

pub struct AppRuntime {
    pub home: FireclickHome,
    pub config: ResolvedConfig,
    pub store: KnowledgeStore,
    pub sessions: SessionArchive,
    pub embed_warning: Option<EmbedModelChangedWarning>,
    pub defer_projection_sync: bool,
    pub in_transaction: bool,
    pub suppress_global_memory: bool,
    pub(crate) skill_catalog_cache: Mutex<Option<CachedSkillCatalog>>,
}

#[derive(Debug, Default)]
pub struct KbQueryParams {
    pub query: String,
    pub kind_filter: Option<EntryKind>,
    pub scope_filter: Option<String>,
    pub project_filter: Option<String>,
    pub tag_filters: Vec<String>,
    pub touched_files: Vec<String>,
    pub limit: usize,
    pub include_drifted: bool,
    pub force_rerank: Option<bool>,
    pub single_workspace_only: bool,
}

#[derive(Debug, Default)]
pub struct KbCheckSummary {
    pub drifted: Vec<DriftedAnchorReport>,
    pub newly_stale_tasks: Vec<String>,
    pub refreshed_ids: Vec<String>,
    pub consolidation: Option<ConsolidationReport>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidationReport {
    pub merged_duplicates: usize,
    pub superseded_ids: Vec<String>,
    pub flagged_contradictions: usize,
    pub contradiction_ids: Vec<String>,
}

#[derive(Debug, Default)]
pub struct TaskUpsertParams {
    pub id: Option<String>,
    pub title: Option<String>,
    pub spec: Option<String>,
    pub done_when: Option<String>,
    pub owner: Option<String>,
    pub kind: Option<TaskKind>,
    pub stream: Option<String>,
    pub not_before_utc: Option<String>,
    pub requires: Vec<String>,
    pub uses: Vec<String>,
    pub claim_paths: Vec<String>,
    pub replace_links: bool,
}

pub fn format_entry_for_embedding(entry: &Entry) -> String {
    if entry.tags.is_empty() {
        format!("{}: {}", entry.title, entry.body)
    } else {
        format!(
            "[{}] {}: {}",
            entry.tags.join(", "),
            entry.title,
            entry.body
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopWorkerJob {
    pub cwd: PathBuf,
    pub session_id: String,
    pub from_turn: usize,
    pub to_turn: usize,
    pub transcript_excerpt: String,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub remote_turns: Vec<fc_core::TurnInput>,
    #[serde(default)]
    pub destination_url: Option<String>,
    #[serde(default)]
    pub delivery_id: Option<String>,
    #[serde(default)]
    pub seq: u64,
}

pub fn resolve_provider_secret_from_config(
    config: &ResolvedConfig,
    home: &FireclickHome,
    provider: &str,
) -> Option<(String, String)> {
    let cmd = config.api_key_cmd_for(provider);
    if let Ok(Some(sec)) = resolve_secret(provider, home, cmd) {
        let src = match sec.source {
            SecretSource::Environment => "environment",
            SecretSource::Command => "api_key_cmd",
            SecretSource::Keychain => "keychain",
            SecretSource::CredentialsFile => "credentials_file",
        };
        return Some((sec.into_inner(), src.to_string()));
    }

    if matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "openrouter" | "openrouter-jev"
    ) && let Some(custom_file) = env::var("FIRECLICK_OPENROUTER_KEY_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        && let Ok(raw) = fs::read_to_string(custom_file.trim())
        && !raw.trim().is_empty()
    {
        return Some((raw.trim().to_string(), "key_file".to_string()));
    }
    None
}

pub fn resolve_decision_engine_from_config(
    config: &ResolvedConfig,
    home: &FireclickHome,
    fast_turn0: bool,
    provider_override: Option<&str>,
    model_override: Option<&str>,
) -> Box<dyn DecisionEngine> {
    if config.llm.mode == LlmMode::Off || deterministic_ai_enabled() {
        return Box::new(LexicalCosineDecisionEngine::new());
    }

    let provider = provider_override
        .unwrap_or(&config.llm.decision_provider)
        .trim()
        .to_ascii_lowercase();
    let configured_model = model_override.unwrap_or(&config.llm.decision_model).trim();
    let online_allowed = config.llm.mode != LlmMode::Offline;

    match provider.as_str() {
        "deterministic" | "lexical" | "embedding-margin" => {
            Box::new(LexicalCosineDecisionEngine::new())
        }
        "macos-fm" | "foundation-models" => Box::new(MacOsFoundationDecisionEngine::new()),
        "openrouter-jev" | "jev" | "openrouter" => {
            if online_allowed
                && let Some((key, _)) =
                    resolve_provider_secret_from_config(config, home, "openrouter")
            {
                let model = if configured_model.is_empty()
                    || configured_model == "openrouter-jev"
                    || configured_model == "openrouter"
                    || configured_model.starts_with("gemini-decision")
                {
                    MODEL_JEV_1_14
                } else {
                    configured_model
                };
                let mut chain: Vec<Box<dyn DecisionEngine>> =
                    vec![Box::new(HttpDecisionsEngine::openrouter(key, model))];
                if !fast_turn0 && macos_fm_available() {
                    chain.push(Box::new(MacOsFoundationDecisionEngine::new()));
                }
                return Box::new(AutoDecisionEngine::new(chain));
            }
            if !fast_turn0 && macos_fm_available() {
                return Box::new(AutoDecisionEngine::new(vec![Box::new(
                    MacOsFoundationDecisionEngine::new(),
                )]));
            }
            Box::new(LexicalCosineDecisionEngine::new())
        }
        "google" | "gemini" | "gemini-decision" | "google-decision" => {
            let mut chain: Vec<Box<dyn DecisionEngine>> = Vec::new();
            if online_allowed {
                if configured_model.starts_with("google/")
                    && let Some((or_key, _)) =
                        resolve_provider_secret_from_config(config, home, "openrouter")
                {
                    chain.push(Box::new(HttpDecisionsEngine::openrouter(
                        or_key,
                        configured_model,
                    )));
                } else if let Some((g_key, _)) =
                    resolve_provider_secret_from_config(config, home, "google")
                {
                    let model = if configured_model.is_empty()
                        || configured_model == "gemini-decision"
                        || configured_model == "google"
                        || configured_model.starts_with("google/")
                    {
                        MODEL_GEMINI_DECISION_2
                    } else {
                        configured_model
                    };
                    chain.push(Box::new(HttpDecisionsEngine::google_direct(g_key, model)));
                } else if let Some((or_key, _)) =
                    resolve_provider_secret_from_config(config, home, "openrouter")
                {
                    chain.push(Box::new(HttpDecisionsEngine::openrouter(
                        or_key,
                        MODEL_GEMINI_DECISION_1,
                    )));
                }
            }
            if !fast_turn0 && macos_fm_available() {
                chain.push(Box::new(MacOsFoundationDecisionEngine::new()));
            }
            if chain.is_empty() {
                Box::new(LexicalCosineDecisionEngine::new())
            } else {
                Box::new(AutoDecisionEngine::new(chain))
            }
        }
        _ => {
            let mut chain: Vec<Box<dyn DecisionEngine>> = Vec::new();
            if online_allowed {
                let prefers_openrouter = configured_model.contains('/');
                if prefers_openrouter
                    && let Some((or_key, _)) =
                        resolve_provider_secret_from_config(config, home, "openrouter")
                {
                    chain.push(Box::new(HttpDecisionsEngine::openrouter(
                        or_key,
                        configured_model,
                    )));
                } else if let Some((g_key, _)) =
                    resolve_provider_secret_from_config(config, home, "google")
                {
                    let model = if configured_model.starts_with("gemini-decision") {
                        configured_model
                    } else {
                        MODEL_GEMINI_DECISION_2
                    };
                    chain.push(Box::new(HttpDecisionsEngine::google_direct(g_key, model)));
                } else if let Some((or_key, _)) =
                    resolve_provider_secret_from_config(config, home, "openrouter")
                {
                    let model = if configured_model.is_empty()
                        || configured_model == "auto"
                        || configured_model.starts_with("gemini-decision")
                    {
                        MODEL_JEV_1_14
                    } else {
                        configured_model
                    };
                    chain.push(Box::new(HttpDecisionsEngine::openrouter(or_key, model)));
                }
            }
            if !fast_turn0 && macos_fm_available() {
                chain.push(Box::new(MacOsFoundationDecisionEngine::new()));
            }
            Box::new(AutoDecisionEngine::new(chain))
        }
    }
}

/// Parses a JSON map of System-1 decision questions (`noul`, `choice`, `score`, or plain string shorthand for `noul`).
pub fn parse_decision_questions_json(
    val: &Value,
) -> Result<BTreeMap<String, DecisionQuestion>, CliError> {
    let Some(obj) = val.as_object() else {
        return Err(CliError::Usage(
            "questions must be a JSON object mapping question IDs to question specs".to_string(),
        ));
    };
    if obj.is_empty() {
        return Err(CliError::Usage(
            "at least one decision question is required".to_string(),
        ));
    }
    if obj.len() > 1000 {
        return Err(CliError::Usage(
            "too many decision questions (maximum 1000 per request)".to_string(),
        ));
    }
    let mut out = BTreeMap::new();
    for (qid, spec) in obj {
        let key = qid.trim();
        if key.is_empty() {
            return Err(CliError::Usage("question ID cannot be empty".to_string()));
        }
        if let Some(s) = spec.as_str() {
            let instr = s.trim();
            if instr.is_empty() {
                return Err(CliError::Usage(format!(
                    "question '{key}' instructions cannot be empty"
                )));
            }
            out.insert(
                key.to_string(),
                DecisionQuestion::Noul {
                    instructions: instr.to_string(),
                },
            );
            continue;
        }
        let Some(qobj) = spec.as_object() else {
            return Err(CliError::Usage(format!(
                "question '{key}' must be an object or string"
            )));
        };
        let qtype = qobj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("noul")
            .trim()
            .to_ascii_lowercase();
        let instructions = qobj
            .get("instructions")
            .or_else(|| qobj.get("question"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CliError::Usage(format!(
                    "question '{key}' requires non-empty 'instructions'"
                ))
            })?
            .to_string();
        match qtype.as_str() {
            "noul" | "yes_no" | "yes-no" | "bool" | "binary" => {
                out.insert(key.to_string(), DecisionQuestion::Noul { instructions });
            }
            "choice" => {
                let mut criteria = BTreeMap::new();
                if let Some(cmap) = qobj.get("criteria").and_then(Value::as_object) {
                    for (ck, cv) in cmap {
                        let desc = cv.as_str().unwrap_or(ck).trim().to_string();
                        if !ck.trim().is_empty() {
                            criteria.insert(ck.trim().to_string(), desc);
                        }
                    }
                } else if let Some(carr) = qobj.get("criteria").and_then(Value::as_array) {
                    for item in carr {
                        if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            criteria.insert(s.to_string(), s.to_string());
                        }
                    }
                }
                if criteria.len() < 2 {
                    return Err(CliError::Usage(format!(
                        "choice question '{key}' requires at least 2 criteria entries"
                    )));
                }
                out.insert(
                    key.to_string(),
                    DecisionQuestion::Choice {
                        instructions,
                        criteria,
                    },
                );
            }
            "score" | "rubric" => {
                let criteria: Vec<String> = qobj
                    .get("criteria")
                    .and_then(Value::as_array)
                    .map_or_default(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    });
                if criteria.len() < 2 {
                    return Err(CliError::Usage(format!(
                        "score question '{key}' requires a 'criteria' array of at least 2 ordered levels"
                    )));
                }
                out.insert(
                    key.to_string(),
                    DecisionQuestion::Score {
                        instructions,
                        criteria,
                    },
                );
            }
            other => {
                return Err(CliError::Usage(format!(
                    "question '{key}' has unknown type '{other}' (expected: noul, choice, score)"
                )));
            }
        }
    }
    Ok(out)
}

/// Parses CLI `--choice "Question | key1=desc1, key2=desc2"` (optional leading `id::` prefix).
pub fn parse_choice_cli_spec(
    raw: &str,
    default_id: String,
) -> Result<(String, DecisionQuestion), CliError> {
    let (qid, rest) = match raw.split_once("::") {
        Some((id, body)) if !id.trim().is_empty() => (id.trim().to_string(), body.trim()),
        _ => (default_id, raw.trim()),
    };
    let Some((question, opts_raw)) = rest.split_once('|') else {
        return Err(CliError::Usage(format!(
            "invalid --choice spec '{raw}' (expected 'Question | key1=desc1, key2=desc2')"
        )));
    };
    let instructions = question.trim().to_string();
    if instructions.is_empty() {
        return Err(CliError::Usage(
            "--choice question text cannot be empty".to_string(),
        ));
    }
    let mut criteria = BTreeMap::new();
    for part in opts_raw.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((k, v)) = p.split_once('=') {
            let key = k.trim();
            let desc = v.trim();
            if !key.is_empty() {
                criteria.insert(
                    key.to_string(),
                    if desc.is_empty() {
                        key.to_string()
                    } else {
                        desc.to_string()
                    },
                );
            }
        } else {
            criteria.insert(p.to_string(), p.to_string());
        }
    }
    if criteria.len() < 2 {
        return Err(CliError::Usage(format!(
            "--choice '{qid}' requires at least 2 comma-separated options after '|'"
        )));
    }
    Ok((
        qid,
        DecisionQuestion::Choice {
            instructions,
            criteria,
        },
    ))
}

/// Parses CLI `--score "Question | Level 0 | Level 1 | Level 2"` (optional leading `id::` prefix).
pub fn parse_score_cli_spec(
    raw: &str,
    default_id: String,
) -> Result<(String, DecisionQuestion), CliError> {
    let (qid, rest) = match raw.split_once("::") {
        Some((id, body)) if !id.trim().is_empty() => (id.trim().to_string(), body.trim()),
        _ => (default_id, raw.trim()),
    };
    let parts: Vec<&str> = rest
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 3 {
        return Err(CliError::Usage(format!(
            "invalid --score spec '{raw}' (expected 'Question | Level 0 | Level 1 [| Level 2 ...]')"
        )));
    }
    let instructions = parts[0].to_string();
    let criteria: Vec<String> = parts[1..].iter().map(|s| (*s).to_string()).collect();
    Ok((
        qid,
        DecisionQuestion::Score {
            instructions,
            criteria,
        },
    ))
}

/// Formats System-1 decision answers and call telemetry into structured JSON.
pub fn format_decision_answers_json(
    questions: &BTreeMap<String, DecisionQuestion>,
    answers: &BTreeMap<String, DecisionAnswer>,
    stats: &DecisionCallStats,
) -> Value {
    let mut ans_map = serde_json::Map::new();
    for (qid, ans) in answers {
        let entry = match ans {
            DecisionAnswer::Noul { prob } => json!({
                "type": "noul",
                "prob": (*prob * 10_000.0).round() / 10_000.0,
                "yes": *prob >= 0.5,
            }),
            DecisionAnswer::Choice {
                selected,
                confidence,
            } => json!({
                "type": "choice",
                "selected": selected,
                "confidence": (*confidence * 10_000.0).round() / 10_000.0,
            }),
            DecisionAnswer::Score { index, normalized } => {
                let label = match questions.get(qid) {
                    Some(DecisionQuestion::Score { criteria, .. }) => criteria.get(*index).cloned(),
                    _ => None,
                };
                json!({
                    "type": "score",
                    "index": index,
                    "normalized": (*normalized * 10_000.0).round() / 10_000.0,
                    "label": label,
                })
            }
        };
        ans_map.insert(qid.clone(), entry);
    }
    json!({
        "answers": ans_map,
        "stats": stats,
    })
}

pub fn format_decision_answers_human(
    questions: &BTreeMap<String, DecisionQuestion>,
    answers: &BTreeMap<String, DecisionAnswer>,
    stats: &DecisionCallStats,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "System-1 Classification (provider={}, model={}, latency={}ms, input_tokens={})\n",
        stats.provider, stats.model, stats.latency_ms, stats.input_tokens
    ));
    for (qid, ans) in answers {
        match ans {
            DecisionAnswer::Noul { prob } => {
                let verdict = if *prob >= 0.5 { "YES" } else { "NO" };
                out.push_str(&format!("  {qid}: {verdict} (p={prob:.4})\n"));
            }
            DecisionAnswer::Choice {
                selected,
                confidence,
            } => {
                out.push_str(&format!(
                    "  {qid}: {selected} (confidence={confidence:.4})\n"
                ));
            }
            DecisionAnswer::Score { index, normalized } => {
                let label = match questions.get(qid) {
                    Some(DecisionQuestion::Score { criteria, .. }) => {
                        criteria.get(*index).map_or_default(|s| format!(" — {s}"))
                    }
                    _ => String::new(),
                };
                out.push_str(&format!(
                    "  {qid}: score={index} (normalized={normalized:.4}{label})\n"
                ));
            }
        }
    }
    out
}

impl AppRuntime {
    pub fn open(cwd: &Path) -> Result<Self, CliError> {
        let home = FireclickHome::resolve()?;
        Self::open_for_home(cwd, home)
    }

    pub fn open_for_home(cwd: &Path, home: FireclickHome) -> Result<Self, CliError> {
        let config = ResolvedConfig::load_for_home(cwd, &home, &|k| env::var(k).ok())?;
        Self::open_from_resolved_config(home, config)
    }

    pub(super) fn apply_runtime_env_overrides(config: &mut ResolvedConfig) {
        if env_flag_truthy("FIRECLICK_OFFLINE") {
            config.llm.mode = LlmMode::Offline;
        }

        if let Some(ret_mode) = env::var("FIRECLICK_RETRIEVAL_MODE")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            match ret_mode.as_str() {
                "fts5-only" | "fts5" | "bm25" => {
                    config.embeddings.provider = "fts5-only".to_string();
                    config.user_embeddings_provider = "fts5-only".to_string();
                }
                "candle" | "candle+rerank" | "candle+local-rerank" | "local-rerank" => {
                    config.embeddings.provider = "candle".to_string();
                    config.user_embeddings_provider = "candle".to_string();
                }
                _ => {}
            }
        }
    }

    pub fn open_from_resolved_config(
        home: FireclickHome,
        mut config: ResolvedConfig,
    ) -> Result<Self, CliError> {
        Self::apply_runtime_env_overrides(&mut config);

        let store = KnowledgeStore::open(&config.workspace.store_db_path)?
            .with_lenses(config.lenses.clone());
        let sessions = SessionArchive::open(&config.workspace.sessions_db_path)?;

        let mut rt = Self {
            home,
            config,
            store,
            sessions,
            embed_warning: None,
            defer_projection_sync: false,
            in_transaction: false,
            suppress_global_memory: false,
            skill_catalog_cache: Mutex::new(None),
        };

        rt.sync_projection_on_open()?;
        if !rt.config.workspace.is_global_user() {
            let ws_root_str = rt.config.workspace.workspace_root.display().to_string();
            if rt
                .store
                .get_meta("workspace.root")
                .ok()
                .flatten()
                .as_deref()
                != Some(ws_root_str.as_str())
            {
                let _ = rt.store.set_meta("workspace.root", &ws_root_str);
            }
            let is_git_str = if rt.config.workspace.is_git_repo {
                "true"
            } else {
                "false"
            };
            if rt
                .store
                .get_meta("workspace.is_git_repo")
                .ok()
                .flatten()
                .as_deref()
                != Some(is_git_str)
            {
                let _ = rt.store.set_meta("workspace.is_git_repo", is_git_str);
            }
        }
        Ok(rt)
    }

    /// Opens a catalog-only runtime backed by in-memory `store`/`sessions` handles so host skill
    /// catalog operations (`fireclick skills ...`) can never create local project `store.db` /
    /// `sessions.db` files or import workspace projections.
    pub fn open_catalog_only(cwd: &Path) -> Result<Self, CliError> {
        let home = FireclickHome::resolve()?;
        let mut config = ResolvedConfig::load_for_home(cwd, &home, &|k| env::var(k).ok())?;
        Self::apply_runtime_env_overrides(&mut config);
        let store = KnowledgeStore::open_in_memory()?.with_lenses(config.lenses.clone());
        let sessions = SessionArchive::open_in_memory()?;
        Ok(Self {
            home,
            config,
            store,
            sessions,
            embed_warning: None,
            defer_projection_sync: true,
            in_transaction: false,
            suppress_global_memory: false,
            skill_catalog_cache: Mutex::new(None),
        })
    }

    pub fn sync_projection_on_open(&mut self) -> Result<(), CliError> {
        if !self.config.projection.is_enabled() || self.config.workspace.is_global_user() {
            return Ok(());
        }
        let proj = projection_for_config(&self.config.projection);
        let rep = proj.import_if_changed(&mut self.store, &self.config.workspace.workspace_root)?;
        if rep.changed {
            let _ = self.ensure_missing_embeddings(false);
        }
        Ok(())
    }

    pub fn projection_pending_error(&self) -> Option<String> {
        self.store
            .get_meta("projection.pending_error")
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub(super) fn clear_projection_pending_error(&self) {
        if self.projection_pending_error().is_some() {
            let _ = self.store.set_meta("projection.pending_error", "");
            let _ = self.store.set_meta("projection.pending_at", "");
        }
    }

    pub(super) fn record_projection_pending_error(&self, err: &CliError) {
        let _ = self
            .store
            .set_meta("projection.pending_error", &err.to_string());
        let _ = self
            .store
            .set_meta("projection.pending_at", &jiff::Timestamp::now().to_string());
    }

    pub fn sync_projection_after_write(&self) -> Result<Option<ProjectionExportReport>, CliError> {
        if self.defer_projection_sync {
            return Ok(None);
        }
        if self.config.workspace.is_global_user() {
            return self.sync_user_projection_after_write(&self.store);
        }
        self.refresh_project_registry();
        if !self.config.projection.is_enabled() {
            return Ok(None);
        }
        let proj = projection_for_config(&self.config.projection);
        match proj.export(&self.store, &self.config.workspace.workspace_root) {
            Ok(report) => {
                self.clear_projection_pending_error();
                Ok(Some(report))
            }
            Err(err) => {
                let cli_err = CliError::from(err);
                self.record_projection_pending_error(&cli_err);
                Err(cli_err)
            }
        }
    }

    /// Exports `GlobalUser` entries to the configured `user_projection_path` (when set in user
    /// config and its parent directory exists) without touching any workspace `.fireclick/` dir.
    pub fn sync_user_projection_after_write(
        &self,
        user_store: &KnowledgeStore,
    ) -> Result<Option<ProjectionExportReport>, CliError> {
        if self.defer_projection_sync || self.suppress_global_memory {
            return Ok(None);
        }
        let Some(target) = self.config.user_projection_path.as_deref() else {
            return Ok(None);
        };
        if !target.parent().is_some_and(Path::is_dir) {
            return Ok(None);
        }
        let rep = fc_core::merge_and_export_user_jsonl(user_store, target)?;
        Ok(Some(ProjectionExportReport {
            format: fc_core::ProjectionFormat::Jsonl,
            dir: rep.path,
            entries_written: rep.exported.entries_written,
            tasks_written: 0,
            files_pruned: 0,
            sha256: Some(rep.exported.sha256),
        }))
    }

    /// Runs post-commit user-store projection export without rolling back a committed SQLite
    /// write. Returns an actionable warning string only when export fails.
    pub fn sync_user_projection_committed_warning(
        &self,
        user_store: &KnowledgeStore,
    ) -> Option<String> {
        match self.sync_user_projection_after_write(user_store) {
            Ok(_) => None,
            Err(err) => Some(format!(
                "[fc_user_projection_pending] GlobalUser SQLite write committed, but user_projection_path export is pending ({err}); run `fireclick sync --scope user` to reconcile."
            )),
        }
    }

    /// Bidirectionally syncs `~/.agents/fireclick/stores/user/store.db` against an explicit
    /// JSONL file path (`explicit_file`) or the user config's `user_projection_path`.
    pub fn sync_user_projection_command(
        &mut self,
        explicit_file: Option<&Path>,
        allow_download: bool,
    ) -> Result<Value, CliError> {
        if self.suppress_global_memory && !self.config.workspace.is_global_user() {
            return Err(CliError::Usage(
                "[fc_authz] GlobalUser store sync is disabled in single-workspace mode".into(),
            ));
        }

        let target = if let Some(raw) = explicit_file {
            if raw
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(CliError::Usage(format!(
                    "user projection file '{}' cannot contain '..' traversal segments",
                    raw.display()
                )));
            }
            if raw.file_name().is_none() || raw.is_dir() {
                return Err(CliError::Usage(format!(
                    "user projection file '{}' must point to a JSONL file, not a directory",
                    raw.display()
                )));
            }
            raw.to_path_buf()
        } else if let Some(ref configured) = self.config.user_projection_path {
            configured.clone()
        } else {
            return Err(CliError::Usage(
                "no user projection path configured; pass `--file <path>` or set `user_projection_path` in ~/.agents/fireclick/config.toml"
                    .into(),
            ));
        };

        let owned_user_store;
        let user_store = if self.config.workspace.is_global_user() {
            &self.store
        } else {
            owned_user_store = self.open_user_store_rw()?;
            &owned_user_store
        };

        let report = fc_core::merge_and_export_user_jsonl(user_store, &target)?;
        let embedded = if report.imported.entries_upserted > 0 {
            self.ensure_missing_embeddings_in_store(user_store, allow_download)
                .unwrap_or(0)
        } else {
            0
        };

        Ok(json!({
            "scope": "user",
            "format": "jsonl",
            "path": report.path,
            "changed": report.imported.changed || report.file_changed,
            "file_changed": report.file_changed,
            "imported": report.imported,
            "exported": report.exported,
            "embedded": embedded,
        }))
    }

    /// Runs post-commit workspace projection export without disguising an already-committed SQLite
    /// transaction as a rollback failure. On export failure, persists `projection.pending_error`
    /// in SQLite metadata (surfaced in `fc_status`) and returns an actionable warning message.
    pub fn sync_projection_committed_warning(&self) -> Option<String> {
        match self.sync_projection_after_write() {
            Ok(_) => None,
            Err(err) => Some(format!(
                "[fc_projection_pending] SQLite write committed, but workspace projection export is pending ({err}); run `fireclick sync` to reconcile."
            )),
        }
    }

    pub fn sync_projection_command(&mut self, allow_download: bool) -> Result<Value, CliError> {
        if self.config.workspace.is_global_user() {
            return Ok(json!({
                "format": "none",
                "dir": self.config.projection.dir,
                "changed": false,
                "entries_written": 0,
                "note": "GlobalUser (~/.agents/fireclick/stores/user) never exports workspace projections.",
            }));
        }
        if !self.config.projection.is_enabled() {
            return Ok(json!({
                "format": "none",
                "dir": self.config.projection.dir,
                "changed": false,
                "entries_written": 0,
                "note": "No workspace projection is configured ([projection] format = \"jsonl\" | \"markdown\").",
            }));
        }
        let proj = projection_for_config(&self.config.projection);
        match proj.sync(&mut self.store, &self.config.workspace.workspace_root) {
            Ok(rep) => {
                self.clear_projection_pending_error();
                if rep.imported.changed {
                    let _ = self.ensure_missing_embeddings(allow_download);
                }
                Ok(serde_json::to_value(rep)?)
            }
            Err(err) => {
                let cli_err = CliError::from(err);
                self.record_projection_pending_error(&cli_err);
                Err(cli_err)
            }
        }
    }

    /// Opens the global user store (`~/.agents/fireclick/stores/user/store.db`) strictly read-only
    /// when it already exists on disk, global memory is not suppressed (single-workspace mode),
    /// and this runtime is NOT already operating directly on `GlobalUser`.
    pub fn open_user_store_read_only(&self) -> Option<KnowledgeStore> {
        if self.suppress_global_memory || self.config.workspace.is_global_user() {
            return None;
        }
        let path = &self.config.workspace.user_store_db_path;
        if !path.is_file() {
            return None;
        }
        KnowledgeStore::open_read_only(path).ok()
    }

    /// Opens (or initializes) the global user store (`~/.agents/fireclick/stores/user/store.db`)
    /// for writing `scope='user'` entries. Refuses cross-store writes when `suppress_global_memory`
    /// is active.
    pub fn open_user_store_rw(&self) -> Result<KnowledgeStore, CliError> {
        if self.suppress_global_memory && !self.config.workspace.is_global_user() {
            return Err(CliError::Usage(
                "[fc_authz] GlobalUser store writes are disabled in single-workspace mode".into(),
            ));
        }
        Ok(KnowledgeStore::open(
            &self.config.workspace.user_store_db_path,
        )?)
    }

    /// Updates this workspace's entry in `~/.agents/fireclick/registry.json` only when its
    /// metadata or active counts actually changed (0 disk writes on steady-state hooks).
    /// Never registers `GlobalUser` (`stores/user`) as a project.
    pub fn refresh_project_registry(&self) {
        if self.config.workspace.is_global_user() {
            return;
        }
        let reg_path = self.home.registry_path();
        let active_entry_count = self.store.active_entry_count().unwrap_or(0);
        let open_task_count = self.store.open_task_count().unwrap_or(0);
        let entry = ProjectRegistryEntry {
            project_id: self.config.workspace.project_id.clone(),
            slug: derive_slug_from_project_id(&self.config.workspace.project_id),
            workspace_root: self.config.workspace.workspace_root.clone(),
            store_dir: self.config.workspace.store_dir.clone(),
            is_git_repo: self.config.workspace.is_git_repo,
            active_entry_count,
            open_task_count,
            isolated: self.config.memory.isolated,
            last_active_at: jiff::Timestamp::now().to_string(),
        };
        let _ = ProjectRegistry::update_locked(&reg_path, |reg| {
            let changed = reg.upsert_if_changed(entry);
            ((), changed)
        });
    }

    /// Loads `registry.json`, backfilling any existing store directories under `stores/` not yet
    /// registered and refreshing the current workspace's entry.
    pub fn load_registry_with_backfill(&self) -> ProjectRegistry {
        let reg_path = self.home.registry_path();
        let stores_dir = self.home.stores_dir();
        let current = (!self.config.workspace.is_global_user()).then(|| ProjectRegistryEntry {
            project_id: self.config.workspace.project_id.clone(),
            slug: derive_slug_from_project_id(&self.config.workspace.project_id),
            workspace_root: self.config.workspace.workspace_root.clone(),
            store_dir: self.config.workspace.store_dir.clone(),
            is_git_repo: self.config.workspace.is_git_repo,
            active_entry_count: self.store.active_entry_count().unwrap_or(0),
            open_task_count: self.store.open_task_count().unwrap_or(0),
            isolated: self.config.memory.isolated,
            last_active_at: jiff::Timestamp::now().to_string(),
        });
        ProjectRegistry::update_locked(&reg_path, |reg| {
            let added = reg.backfill_from_stores_dir(&stores_dir);
            let changed = current.is_some_and(|entry| reg.upsert_if_changed(entry));
            (reg.clone(), added > 0 || changed)
        })
        .unwrap_or_else(|_| ProjectRegistry::load_or_default(&reg_path))
    }

    /// Re-imports any newer records written to the active workspace projection by a concurrent
    /// peer process or sibling worktree while this runtime/MCP server has been open.
    pub fn refresh_external_intake(&self) {
        if self.config.projection.format == ProjectionFormat::Jsonl
            && !self.config.workspace.is_global_user()
        {
            let _ = fc_core::sync_from_jsonl_if_changed(
                &self.store,
                &self.config.projection_jsonl_path(),
            );
        }
    }

    pub fn default_scope(&self) -> ScopeRef {
        if self.config.workspace.is_global_user() {
            ScopeRef::user()
        } else {
            ScopeRef::project(self.config.workspace.project_id.clone())
        }
    }

    pub fn parse_scope(&self, raw_scope: Option<&str>) -> ScopeRef {
        let Some(s) = raw_scope.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.default_scope();
        };
        if let Some((kind_str, id_str)) = s.split_once(':')
            && let Some(kind) = ScopeKind::parse(kind_str)
        {
            return ScopeRef {
                kind,
                id: id_str.trim().to_string(),
            };
        }
        match ScopeKind::parse(s) {
            Some(ScopeKind::User) => ScopeRef::user(),
            Some(ScopeKind::Project) => self.default_scope(),
            Some(kind) => ScopeRef {
                kind,
                id: self.config.workspace.project_id.clone(),
            },
            None => ScopeRef {
                kind: ScopeKind::Project,
                id: s.to_string(),
            },
        }
    }

    pub fn resolve_provider_secret(&self, provider: &str) -> Option<(String, String)> {
        resolve_provider_secret_from_config(&self.config, &self.home, provider)
    }

    pub fn resolve_embedder(&self, allow_download: bool) -> Option<Box<dyn Embedder>> {
        let provider = self.config.embeddings.provider.trim().to_ascii_lowercase();
        if matches!(
            provider.as_str(),
            "fts5-only" | "fts5" | "bm25" | "off" | "none"
        ) {
            return None;
        }
        if provider == "deterministic" || deterministic_ai_enabled() {
            return Some(Box::new(DeterministicHashEmbedder::new()));
        }

        if matches!(provider.as_str(), "openrouter" | "openai" | "ollama")
            && self.config.llm.mode != LlmMode::Offline
        {
            let (base_url, key_opt) = match provider.as_str() {
                "openrouter" => (
                    "https://openrouter.ai/api/v1",
                    self.resolve_provider_secret("openrouter").map(|(k, _)| k),
                ),
                "openai" => (
                    "https://api.openai.com/v1",
                    self.resolve_provider_secret("openai").map(|(k, _)| k),
                ),
                _ => ("http://127.0.0.1:11434/v1", None),
            };
            if provider == "ollama" || key_opt.is_some() {
                return Some(Box::new(HttpEmbedder::new(
                    base_url,
                    key_opt,
                    self.config.embeddings.model.clone(),
                    DEFAULT_EMBED_DIM,
                )));
            }
        }

        let cache_dir = resolve_model_cache_dir(&self.home);
        let can_download = allow_download && self.config.llm.mode != LlmMode::Offline;
        match cached_candle_embedder(&cache_dir, can_download) {
            Ok(emb) => Some(Box::new(SharedCandleEmbedder(emb))),
            Err(_) => Some(Box::new(DeterministicHashEmbedder::new())),
        }
    }

    pub fn current_embed_model_id(&self) -> String {
        let provider = self.config.embeddings.provider.trim().to_ascii_lowercase();
        if matches!(
            provider.as_str(),
            "fts5-only" | "fts5" | "bm25" | "off" | "none"
        ) {
            return BGE_SMALL_MODEL_ID.to_string();
        }
        if provider == "deterministic" || deterministic_ai_enabled() {
            return DETERMINISTIC_MODEL_ID.to_string();
        }
        if matches!(provider.as_str(), "openrouter" | "openai" | "ollama")
            && self.config.llm.mode != LlmMode::Offline
            && (provider == "ollama" || self.resolve_provider_secret(&provider).is_some())
        {
            return self.config.embeddings.model.clone();
        }
        let cache_dir = resolve_model_cache_dir(&self.home);
        if is_bge_small_cached(&cache_dir) {
            BGE_SMALL_MODEL_ID.to_string()
        } else {
            DETERMINISTIC_MODEL_ID.to_string()
        }
    }

    /// Strictly local, user-level embedding model identity for the shared user skill catalog
    /// (`~/.agents/fireclick/stores/user/skills.db`). Never inherits workspace `.fireclick/config.toml`
    /// embedding settings and never routes skill catalog content through network/HTTP providers.
    /// Returns `None` in explicit lexical-only mode (`fts5-only`/`off`/`none`) or when local Candle
    /// weights are unavailable offline.
    pub fn skill_embed_model_id(&self) -> Option<String> {
        let provider = self
            .config
            .user_embeddings_provider
            .trim()
            .to_ascii_lowercase();
        if matches!(
            provider.as_str(),
            "fts5-only" | "fts5" | "bm25" | "off" | "none"
        ) {
            return None;
        }
        if provider == "deterministic" || deterministic_ai_enabled() {
            return Some(DETERMINISTIC_MODEL_ID.to_string());
        }
        let cache_dir = resolve_model_cache_dir(&self.home);
        if is_bge_small_cached(&cache_dir) {
            Some(BGE_SMALL_MODEL_ID.to_string())
        } else {
            None
        }
    }

    /// Dedicated local-only embedder resolver for the shared user skill catalog (Candle BGE-small
    /// or deterministic test embedder; never HTTP/network providers).
    pub fn resolve_skill_embedder(&self, allow_download: bool) -> Option<Box<dyn Embedder>> {
        let provider = self
            .config
            .user_embeddings_provider
            .trim()
            .to_ascii_lowercase();
        if matches!(
            provider.as_str(),
            "fts5-only" | "fts5" | "bm25" | "off" | "none"
        ) {
            return None;
        }
        if provider == "deterministic" || deterministic_ai_enabled() {
            return Some(Box::new(DeterministicHashEmbedder::new()));
        }
        let cache_dir = resolve_model_cache_dir(&self.home);
        let can_download = allow_download && self.config.llm.mode != LlmMode::Offline;
        cached_candle_embedder(&cache_dir, can_download)
            .ok()
            .map(|emb| Box::new(SharedCandleEmbedder(emb)) as Box<dyn Embedder>)
    }

    /// Opens or reuses the runtime-cached `SkillCatalogStore` (caching BOTH read-write handles and
    /// read-only sandbox fallbacks with `(dev, ino, len, mtime)` validation to eliminate per-call
    /// SQLite reopen/thread churn; warm FTS5 search stays `< 5 ms` and warm hybrid search is
    /// bounded primarily by local Candle BGE-small query inference, typically ~15–32 ms across
    /// 138+ skills depending on host CPU load), serializes cross-process catalog publication via a
    /// kernel lock, and always supplies the caller with `allowed_roots` so every query stays
    /// strictly root-scoped.
    fn with_skill_catalog<T>(
        &self,
        max_inline_embeds: usize,
        allow_download: bool,
        force_watermark: bool,
        allow_ro_fallback: bool,
        f: impl FnOnce(
            &fc_core::SkillCatalogStore,
            fc_core::SkillSyncStats,
            Option<String>,
            &BTreeSet<String>,
            Option<&str>,
        ) -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        let db_path = self.home.user_skills_db_path();
        let trusted =
            crate::references::candidate_trusted_skill_dirs(&self.home, &self.config.skills);
        let allowed_roots: BTreeSet<String> = trusted
            .iter()
            .filter(|(_, k)| k.trusted_for_auto_inject())
            .map(|(p, _)| {
                fs::canonicalize(p)
                    .unwrap_or_else(|_| p.clone())
                    .display()
                    .to_string()
            })
            .collect();

        let mut cache_guard = self
            .skill_catalog_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_stamp = file_stamp(&db_path);
        let needs_reopen = match cache_guard.as_ref() {
            None => true,
            Some(cached) => {
                if cached.read_only && (!allow_ro_fallback || force_watermark) {
                    true
                } else if cached.read_only {
                    // Revalidate read-only cached handle whenever the DB file changes on disk.
                    cached.stamp.is_none() || cached.stamp != current_stamp
                } else {
                    #[cfg(unix)]
                    {
                        match (&cached.stamp, &current_stamp) {
                            (Some(a), Some(b)) => a.dev != b.dev || a.ino != b.ino,
                            _ => true,
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        !db_path.is_file()
                    }
                }
            }
        };

        if needs_reopen {
            *cache_guard = None;
            match fc_core::SkillCatalogStore::open(&db_path) {
                Ok(store) => {
                    *cache_guard = Some(CachedSkillCatalog {
                        store,
                        read_only: false,
                        rw_error: None,
                        stamp: file_stamp(&db_path),
                    });
                }
                Err(rw_err) => {
                    if allow_ro_fallback && db_path.is_file() {
                        let ro = fc_core::SkillCatalogStore::open_read_only_bounded(
                            &db_path,
                            Duration::from_millis(250),
                            true,
                        )?;
                        *cache_guard = Some(CachedSkillCatalog {
                            store: ro,
                            read_only: true,
                            rw_error: Some(rw_err.to_string()),
                            stamp: file_stamp(&db_path),
                        });
                    } else {
                        return Err(rw_err.into());
                    }
                }
            }
        }

        let Some(cached) = cache_guard.as_ref() else {
            return Err(CliError::Usage(
                "Skill catalog store failed to initialize".into(),
            ));
        };
        let store = &cached.store;
        let mut model_id = if !cached.read_only && max_inline_embeds > 0 && allow_download {
            self.resolve_skill_embedder(true)
                .map(|e| e.model_id().to_string())
                .or_else(|| self.skill_embed_model_id())
        } else {
            self.skill_embed_model_id()
        };

        if cached.read_only {
            let health = store.health_in_roots(
                model_id.as_deref().unwrap_or("fts5-only"),
                self.config.skills.catalog_dirs.clone(),
                Some(&allowed_roots),
            )?;
            let ro_stats = fc_core::SkillSyncStats {
                scanned_dirs: 0,
                total_skills: health.indexed_count,
                upserted_skills: 0,
                unchanged_skills: health.indexed_count,
                removed_skills: 0,
                missing_embeddings: health.stale_or_missing_embeddings,
                unreadable_skills: 0,
            };
            return f(
                store,
                ro_stats,
                model_id,
                &allowed_roots,
                cached.rw_error.as_deref(),
            );
        }

        // Cross-process serialized catalog publication: hold `.skills-publish.lock` around atomic
        // `sync_trusted_dirs_with_options` + inline embeddings + `checkpoint_wal`. If another
        // process holds the publish lock during a warm read-only lookup, skip mutating and serve
        // the current committed generation filtered to `allowed_roots`.
        let lock_wait = if force_watermark || max_inline_embeds > 0 {
            Duration::from_secs(2)
        } else {
            Duration::ZERO
        };
        let publish_lock = match acquire_skill_publish_lock(&self.home, lock_wait) {
            Ok(opt) => opt,
            Err(err) if allow_ro_fallback && db_path.is_file() => {
                *cache_guard = None;
                let ro = fc_core::SkillCatalogStore::open_read_only_bounded(
                    &db_path,
                    Duration::from_millis(250),
                    true,
                )?;
                let health = ro.health_in_roots(
                    model_id.as_deref().unwrap_or("fts5-only"),
                    self.config.skills.catalog_dirs.clone(),
                    Some(&allowed_roots),
                )?;
                let ro_stats = fc_core::SkillSyncStats {
                    scanned_dirs: 0,
                    total_skills: health.indexed_count,
                    upserted_skills: 0,
                    unchanged_skills: health.indexed_count,
                    removed_skills: 0,
                    missing_embeddings: health.stale_or_missing_embeddings,
                    unreadable_skills: 0,
                };
                let err_str = err.to_string();
                let res = f(&ro, ro_stats, model_id, &allowed_roots, Some(&err_str));
                *cache_guard = Some(CachedSkillCatalog {
                    store: ro,
                    read_only: true,
                    rw_error: Some(err_str),
                    stamp: file_stamp(&db_path),
                });
                return res;
            }
            Err(err) => return Err(err),
        };

        let stats = if let Some(_pub_guard) = publish_lock {
            let mut stats = match store.sync_trusted_dirs_with_options(
                &trusted,
                model_id.as_deref(),
                force_watermark,
            ) {
                Ok(s) => s,
                Err(sync_err) if allow_ro_fallback && db_path.is_file() => {
                    *cache_guard = None;
                    let ro = fc_core::SkillCatalogStore::open_read_only_bounded(
                        &db_path,
                        Duration::from_millis(250),
                        true,
                    )?;
                    let health = ro.health_in_roots(
                        model_id.as_deref().unwrap_or("fts5-only"),
                        self.config.skills.catalog_dirs.clone(),
                        Some(&allowed_roots),
                    )?;
                    let ro_stats = fc_core::SkillSyncStats {
                        scanned_dirs: 0,
                        total_skills: health.indexed_count,
                        upserted_skills: 0,
                        unchanged_skills: health.indexed_count,
                        removed_skills: 0,
                        missing_embeddings: health.stale_or_missing_embeddings,
                        unreadable_skills: 0,
                    };
                    let err_str = sync_err.to_string();
                    let res = f(&ro, ro_stats, model_id, &allowed_roots, Some(&err_str));
                    *cache_guard = Some(CachedSkillCatalog {
                        store: ro,
                        read_only: true,
                        rw_error: Some(err_str),
                        stamp: file_stamp(&db_path),
                    });
                    return res;
                }
                Err(sync_err) => return Err(sync_err.into()),
            };

            if max_inline_embeds > 0
                && stats.missing_embeddings > 0
                && let Some(embedder) = self.resolve_skill_embedder(allow_download)
            {
                let active_model_id = embedder.model_id().to_string();
                if model_id.as_deref() != Some(active_model_id.as_str()) {
                    model_id = Some(active_model_id.clone());
                    stats.missing_embeddings = store.count_missing_embeddings(&active_model_id)?;
                }
                if stats.missing_embeddings > 0 {
                    let mut missing = store
                        .list_records_missing_embeddings(&active_model_id, max_inline_embeds)?;
                    // Length-bucket batches of 16 to minimize attention padding overhead under
                    // `PaddingStrategy::BatchLongest` during cold catalog indexing.
                    let mut keyed: Vec<(fc_core::SkillRecord, String)> = missing
                        .drain(..)
                        .map(|rec| {
                            let text = rec.embed_text();
                            (rec, text)
                        })
                        .collect();
                    keyed.sort_by_key(|(_, text)| text.len());
                    for chunk in keyed.chunks(16) {
                        let refs: Vec<&str> = chunk.iter().map(|(_, text)| text.as_str()).collect();
                        let vectors = embedder.embed_batch(&refs)?;
                        let batch: Vec<(String, String, Vec<f32>)> = chunk
                            .iter()
                            .zip(vectors)
                            .map(|((rec, _), vec)| {
                                (rec.canonical_path.clone(), rec.content_hash.clone(), vec)
                            })
                            .collect();
                        let _ = store.upsert_embeddings(&active_model_id, &batch)?;
                    }
                    stats.missing_embeddings = store.count_missing_embeddings(&active_model_id)?;
                }
            }
            let _ = store.checkpoint_wal();
            stats
        } else if force_watermark {
            return Err(CliError::Usage(
                "Skill catalog publication lock is busy; retry shortly.".into(),
            ));
        } else {
            let health = store.health_in_roots(
                model_id.as_deref().unwrap_or("fts5-only"),
                self.config.skills.catalog_dirs.clone(),
                Some(&allowed_roots),
            )?;
            fc_core::SkillSyncStats {
                scanned_dirs: 0,
                total_skills: health.indexed_count,
                upserted_skills: 0,
                unchanged_skills: health.indexed_count,
                removed_skills: 0,
                missing_embeddings: health.stale_or_missing_embeddings,
                unreadable_skills: 0,
            }
        };

        f(store, stats, model_id, &allowed_roots, None)
    }

    /// Canonical string set of currently active trusted skill catalog roots (`UserCatalog` +
    /// canonical staged `Plugin` roots), used to ensure BOTH writable and read-only queries never
    /// serve rows from discontinued roots when `HOME`, `[skills].catalog_dirs`, or another process
    /// changes roots.
    pub fn active_trusted_catalog_roots(&self) -> BTreeSet<String> {
        crate::references::candidate_trusted_skill_dirs(&self.home, &self.config.skills)
            .into_iter()
            .filter(|(_, k)| k.trusted_for_auto_inject())
            .map(|(p, _)| fs::canonicalize(&p).unwrap_or(p).display().to_string())
            .collect()
    }

    /// Deterministic ordered fingerprint over the active trusted catalog root paths + directory mtimes.
    pub fn current_trusted_roots_fingerprint(&self) -> String {
        let trusted =
            crate::references::candidate_trusted_skill_dirs(&self.home, &self.config.skills);
        fc_core::skills::compute_roots_fingerprint(&trusted)
    }

    /// Runs a closure against the cached synced skill catalog when writable, falling back cleanly
    /// to cached bounded read-only SQLite access when the user store is on a read-only filesystem
    /// or sandbox.
    pub fn with_skill_store_read_only_fallback<T>(
        &self,
        f: impl FnOnce(&fc_core::SkillCatalogStore) -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        self.with_skill_catalog(0, false, false, true, |store, _, _, _, _| f(store))
    }

    pub fn sync_skill_catalog_fast(
        &self,
        max_inline_embeds: usize,
        allow_download: bool,
    ) -> Result<fc_core::SkillSyncStats, CliError> {
        self.with_skill_catalog(
            max_inline_embeds,
            allow_download,
            false,
            false,
            |_store, stats, _, _, _| Ok(stats),
        )
    }

    /// Explicit indexing sync (`fireclick skills index`): always updates `last_sync_at` watermark
    /// atomically even when no skill files changed.
    pub fn sync_skill_catalog_explicit(
        &self,
        max_inline_embeds: usize,
        allow_download: bool,
    ) -> Result<fc_core::SkillSyncStats, CliError> {
        self.with_skill_catalog(
            max_inline_embeds,
            allow_download,
            true,
            false,
            |_store, stats, _, _, _| Ok(stats),
        )
    }

    pub fn search_skills_hybrid(
        &self,
        query: &str,
        limit: usize,
        include_workspace: bool,
        max_inline_embeds: usize,
        precomputed_query_vec: Option<&[f32]>,
    ) -> Result<(Vec<fc_core::SkillSearchHit>, fc_core::SkillSyncStats), CliError> {
        self.with_skill_catalog(
            max_inline_embeds,
            false,
            false,
            true,
            |store, stats, synced_model_id, allowed_roots, _ro_err| {
                let root_scope = Some(allowed_roots);
                let (model_id, query_vec) = if let Some(v) = precomputed_query_vec {
                    (synced_model_id, Some(v.to_vec()))
                } else if !query.trim().is_empty()
                    && synced_model_id.is_some()
                    && stats.total_skills > stats.missing_embeddings
                {
                    self.resolve_skill_embedder(false).map_or_else(
                        || (synced_model_id.clone(), None),
                        |embedder| {
                            let mid = embedder.model_id().to_string();
                            let qv = embedder.embed_one(query).ok();
                            (Some(mid), qv)
                        },
                    )
                } else {
                    (synced_model_id, None)
                };

                let existing_ws_dirs: Vec<(PathBuf, fc_core::SkillSourceKind)> =
                    if include_workspace {
                        crate::references::candidate_workspace_skill_dirs(
                            &self.config.workspace.workspace_root,
                        )
                        .into_iter()
                        .filter(|(p, _)| p.is_dir())
                        .collect()
                    } else {
                        Vec::new()
                    };

                let ws_skills = if existing_ws_dirs.is_empty() {
                    Vec::new()
                } else {
                    let trusted_names = store.list_skill_names_lower_in_roots(root_scope)?;
                    fc_core::scan_ephemeral_skills(&existing_ws_dirs, &trusted_names)
                };

                let hits = store.hybrid_search_in_roots(
                    query,
                    query_vec.as_deref(),
                    model_id.as_deref(),
                    &ws_skills,
                    root_scope,
                    limit,
                )?;
                Ok((hits, stats))
            },
        )
    }

    /// Strictly read-only, non-blocking hook snapshot search: opens `skills.db` with a bounded
    /// `20 ms` SQLite wait, scopes rows strictly to currently active trusted roots, checks the
    /// persisted `roots_fingerprint` (preventing repeated refreshes on empty/unchanged/deleted
    /// catalogs), and enforces `deadline` before invoking the local embedder.
    pub fn search_skills_hook_snapshot(
        &self,
        query: &str,
        limit: usize,
        deadline: Duration,
    ) -> Result<(Vec<fc_core::SkillSearchHit>, bool), CliError> {
        let started = std::time::Instant::now();
        let db_path = self.home.user_skills_db_path();
        if !db_path.is_file() {
            return Ok((Vec::new(), true));
        }
        let Ok(store) = fc_core::SkillCatalogStore::open_read_only_bounded(
            &db_path,
            Duration::from_millis(20),
            true,
        ) else {
            return Ok((Vec::new(), false));
        };
        let allowed_roots = self.active_trusted_catalog_roots();
        let expected_fp = self.current_trusted_roots_fingerprint();
        let model_id = self.skill_embed_model_id();
        let health = store.health_in_roots(
            model_id.as_deref().unwrap_or("fts5-only"),
            self.config.skills.catalog_dirs.clone(),
            Some(&allowed_roots),
        )?;
        let roots_stale = health.roots_fingerprint.as_deref() != Some(expected_fp.as_str());
        let needs_bg = health.stale_or_missing_embeddings > 0 || roots_stale;
        if health.indexed_count == 0 {
            return Ok((Vec::new(), needs_bg));
        }
        // Skip semantic hook nudges when local embeddings are configured but the catalog has 0
        // embedded vectors yet (cold first run) — trigger background indexing instead of blocking.
        if model_id.is_some() && health.embedded_count == 0 {
            return Ok((Vec::new(), true));
        }
        if started.elapsed() >= deadline {
            return Ok((Vec::new(), needs_bg));
        }
        let (active_model, query_vec) = if !query.trim().is_empty() && model_id.is_some() {
            if started.elapsed() >= deadline {
                (model_id.clone(), None)
            } else {
                self.resolve_skill_embedder(false).map_or_else(
                    || (model_id.clone(), None),
                    |embedder| {
                        let mid = embedder.model_id().to_string();
                        let qv = if started.elapsed() < deadline {
                            embedder.embed_one(query).ok()
                        } else {
                            None
                        };
                        (Some(mid), qv)
                    },
                )
            }
        } else {
            (model_id, None)
        };
        if query_vec.is_none() && started.elapsed() >= deadline {
            return Ok((Vec::new(), needs_bg));
        }
        let hits = store.hybrid_search_in_roots(
            query,
            query_vec.as_deref(),
            active_model.as_deref(),
            &[],
            Some(&allowed_roots),
            limit,
        )?;
        Ok((hits, needs_bg))
    }

    /// Strictly read-only, bounded (`20 ms`), root-scoped snapshot of trusted skills for
    /// `PostToolUse` deterministic matching. Returns `(trusted_skills, needs_background_refresh)`.
    /// Lightweight read-only freshness check for `SessionStart` that determines whether a
    /// background skill index refresh is needed WITHOUT loading full `SkillRecord` rows from SQLite.
    pub fn skill_catalog_needs_background_refresh(&self) -> bool {
        let db_path = self.home.user_skills_db_path();
        if !db_path.is_file() {
            return true;
        }
        let Ok(store) = fc_core::SkillCatalogStore::open_read_only_bounded(
            &db_path,
            Duration::from_millis(20),
            true,
        ) else {
            return false;
        };
        let allowed_roots = self.active_trusted_catalog_roots();
        let expected_fp = self.current_trusted_roots_fingerprint();
        let model_id = self.skill_embed_model_id();
        let Ok(health) = store.health_in_roots(
            model_id.as_deref().unwrap_or("fts5-only"),
            self.config.skills.catalog_dirs.clone(),
            Some(&allowed_roots),
        ) else {
            return false;
        };
        let roots_stale = health.roots_fingerprint.as_deref() != Some(expected_fp.as_str());
        health.stale_or_missing_embeddings > 0 || roots_stale
    }

    pub fn list_trusted_skills_hook_snapshot(
        &self,
    ) -> Result<(Vec<fc_core::SkillRecord>, bool), CliError> {
        let db_path = self.home.user_skills_db_path();
        if !db_path.is_file() {
            return Ok((Vec::new(), true));
        }
        let Ok(store) = fc_core::SkillCatalogStore::open_read_only_bounded(
            &db_path,
            Duration::from_millis(20),
            true,
        ) else {
            return Ok((Vec::new(), false));
        };
        let allowed_roots = self.active_trusted_catalog_roots();
        let expected_fp = self.current_trusted_roots_fingerprint();
        let model_id = self.skill_embed_model_id();
        let health = store.health_in_roots(
            model_id.as_deref().unwrap_or("fts5-only"),
            self.config.skills.catalog_dirs.clone(),
            Some(&allowed_roots),
        )?;
        let roots_stale = health.roots_fingerprint.as_deref() != Some(expected_fp.as_str());
        let needs_bg = health.stale_or_missing_embeddings > 0 || roots_stale;
        let skills = store.list_skills_in_roots(Some(&allowed_roots))?;
        Ok((skills, needs_bg))
    }

    pub fn list_trusted_skills_cached(
        &self,
    ) -> Result<(Vec<fc_core::SkillRecord>, fc_core::SkillSyncStats), CliError> {
        self.with_skill_catalog(
            0,
            false,
            false,
            true,
            |store, stats, _model_id, allowed_roots, _ro_err| {
                let skills = store.list_skills_in_roots(Some(allowed_roots))?;
                Ok((skills, stats))
            },
        )
    }

    /// Complete enumeration of all trusted catalog skills plus optional non-shadowing ephemeral
    /// workspace skills, with read-only fallback and zero artificial 50-item cap.
    pub fn list_all_skills_combined(
        &self,
        include_workspace: bool,
    ) -> Result<Vec<fc_core::SkillRecord>, CliError> {
        let (mut all_records, _stats) = self.list_trusted_skills_cached()?;
        if include_workspace {
            let ws_dirs: Vec<(PathBuf, fc_core::SkillSourceKind)> =
                crate::references::candidate_workspace_skill_dirs(
                    &self.config.workspace.workspace_root,
                )
                .into_iter()
                .filter(|(p, _)| p.is_dir())
                .collect();
            if !ws_dirs.is_empty() {
                let trusted_names: BTreeSet<String> = all_records
                    .iter()
                    .map(|s| s.name.to_ascii_lowercase())
                    .collect();
                all_records.extend(fc_core::scan_ephemeral_skills(&ws_dirs, &trusted_names));
            }
        }
        all_records.sort_by(|a, b| {
            a.source_kind.cmp(&b.source_kind).then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
        });
        Ok(all_records)
    }

    pub fn spawn_background_skill_indexer(&self) {
        if is_subprocess_guarded() || env_flag_truthy("FIRECLICK_NO_BG_WORKERS") || cfg!(test) {
            return;
        }
        let Ok(exe) = env::current_exe() else {
            return;
        };
        // Never re-exec an integration test harness or non-fireclick embedding binary.
        let is_fireclick_bin = exe
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s == "fireclick" || s.starts_with("fireclick-"));
        if !is_fireclick_bin {
            return;
        }
        if skill_indexer_in_backoff(&self.home) {
            return;
        }
        // Probe the kernel-enforced exclusive indexer lock + launch debounce while holding the
        // lock, write the launch stamp atomically, release the kernel lock, and spawn the worker
        // (which immediately acquires the same kernel lock for its entire indexing lifetime).
        let Ok(Some(probe_lease)) = try_acquire_skill_indexer_lease(&self.home) else {
            return;
        };
        let launch_path = skill_indexer_launch_path(&self.home);
        if std::fs::metadata(&launch_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|mt| mt.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(SKILL_INDEX_LAUNCH_DEBOUNCE_SECS))
        {
            return;
        }
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut launch_tmp = launch_path.as_os_str().to_os_string();
        launch_tmp.push(".tmp");
        let launch_tmp_path = PathBuf::from(launch_tmp);
        if fs::write(&launch_tmp_path, format!("{now_secs}\n")).is_err()
            || fs::rename(&launch_tmp_path, &launch_path).is_err()
        {
            let _ = fs::remove_file(&launch_tmp_path);
            return;
        }
        // Release probe lock cleanly BEFORE spawning so the child immediately acquires the kernel
        // lock without parent/child file-truncation handoff races.
        drop(probe_lease);
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--cwd")
            .arg(&self.config.workspace.workspace_root)
            .arg("skills")
            .arg("index")
            .env("FIRECLICK_SUBPROCESS", "1")
            .env("FIRECLICK_HOME", self.home.as_path())
            .env("FIRECLICK_SKILL_INDEX_BACKGROUND", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let _ = cmd.spawn();
    }

    pub fn skill_catalog_health(&self) -> fc_core::SkillCatalogHealth {
        let dirs = self.config.skills.catalog_dirs.clone();
        let db_path = self.home.user_skills_db_path();
        let expected_model = self
            .skill_embed_model_id()
            .unwrap_or_else(|| "fts5-only".to_string());
        match self.with_skill_catalog(
            0,
            false,
            false,
            true,
            |store, stats, model_id, allowed_roots, ro_err| {
                let mid = model_id.as_deref().unwrap_or("fts5-only");
                let mut h = store
                    .health_in_roots(mid, dirs.clone(), Some(allowed_roots))
                    .unwrap_or_else(|err| fc_core::SkillCatalogHealth {
                        db_path: Some(db_path.display().to_string()),
                        catalog_dirs: dirs.clone(),
                        indexed_count: 0,
                        embedded_count: 0,
                        stale_or_missing_embeddings: 0,
                        embedding_model: mid.to_string(),
                        healthy: false,
                        read_only: ro_err.is_some(),
                        refresh_error: Some(err.to_string()),
                        last_indexed_at: None,
                        roots_fingerprint: None,
                    });
                if let Some(err_msg) = ro_err {
                    h.read_only = true;
                    h.healthy = false;
                    h.refresh_error = Some(err_msg.to_string());
                } else if stats.unreadable_skills > 0 {
                    h.healthy = false;
                    h.refresh_error = Some(format!(
                        "{} skill file(s) failed to read or decode as UTF-8 during sync",
                        stats.unreadable_skills
                    ));
                }
                Ok(h)
            },
        ) {
            Ok(h) => h,
            Err(rw_err) => fc_core::SkillCatalogHealth {
                db_path: Some(db_path.display().to_string()),
                catalog_dirs: dirs,
                indexed_count: 0,
                embedded_count: 0,
                stale_or_missing_embeddings: 0,
                embedding_model: expected_model,
                healthy: false,
                read_only: true,
                refresh_error: Some(rw_err.to_string()),
                last_indexed_at: None,
                roots_fingerprint: None,
            },
        }
    }

    pub fn ensure_missing_embeddings(&mut self, allow_download: bool) -> Result<usize, CliError> {
        let Some(embedder) = self.resolve_embedder(allow_download) else {
            return Ok(0);
        };
        self.index_missing_with_embedder(embedder.as_ref())
    }

    pub fn ensure_missing_embeddings_in_store(
        &self,
        store: &KnowledgeStore,
        allow_download: bool,
    ) -> Result<usize, CliError> {
        let Some(embedder) = self.resolve_embedder(allow_download) else {
            return Ok(0);
        };
        let model_id = embedder.model_id().to_string();
        let _ = store.set_active_embed_model(&model_id)?;
        let missing = store.entries_missing_embeddings(&model_id)?;
        if missing.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = missing.iter().map(format_entry_for_embedding).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let vectors = embedder.embed_batch(&refs)?;
        let mut indexed = 0usize;
        for (entry, vec) in missing.iter().zip(vectors.iter()) {
            let _ = store.upsert_embedding(&entry.id, &model_id, vec)?;
            indexed += 1;
        }
        Ok(indexed)
    }

    pub(super) fn index_missing_with_embedder(
        &mut self,
        embedder: &dyn Embedder,
    ) -> Result<usize, CliError> {
        let model_id = embedder.model_id().to_string();
        if let Some(warn) = self.store.set_active_embed_model(&model_id)? {
            self.embed_warning = Some(warn);
        }
        let missing = self.store.entries_missing_embeddings(&model_id)?;
        if missing.is_empty() {
            return Ok(0);
        }

        let texts: Vec<String> = missing.iter().map(format_entry_for_embedding).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let vectors = embedder.embed_batch(&refs)?;

        let mut indexed = 0usize;
        for (entry, vec) in missing.iter().zip(vectors.iter()) {
            let _ = self.store.upsert_embedding(&entry.id, &model_id, vec)?;
            indexed += 1;
        }
        Ok(indexed)
    }

    pub(super) fn embed_query_with_sync(&mut self, query: &str) -> Option<Vec<f32>> {
        let embedder = self.resolve_embedder(false)?;
        let _ = self.index_missing_with_embedder(embedder.as_ref());
        embedder.embed_one(query).ok()
    }

    pub(super) fn has_cloud_decision_key(&self) -> bool {
        self.resolve_provider_secret("openrouter").is_some()
            || self.resolve_provider_secret("google").is_some()
    }

    pub(super) fn should_use_local_cross_encoder(
        &self,
        ret_mode_env: Option<&str>,
        rerank_requested: bool,
    ) -> bool {
        if matches!(ret_mode_env, Some("candle+local-rerank" | "local-rerank")) {
            let reranker_dir = resolve_reranker_cache_dir(&self.home);
            return is_bge_reranker_base_cached(&reranker_dir);
        }

        if self.config.llm.mode == LlmMode::Off || deterministic_ai_enabled() {
            return false;
        }

        let reranker_dir = resolve_reranker_cache_dir(&self.home);
        if !is_bge_reranker_base_cached(&reranker_dir) {
            return false;
        }

        let decision_prov = self
            .config
            .llm
            .decision_provider
            .trim()
            .to_ascii_lowercase();
        if matches!(
            decision_prov.as_str(),
            "candle-reranker" | "local-reranker" | "bge-reranker-base"
        ) {
            return true;
        }

        if !rerank_requested {
            return false;
        }

        if matches!(
            decision_prov.as_str(),
            "macos-fm" | "foundation-models" | "deterministic" | "lexical"
        ) {
            return false;
        }

        self.config.llm.mode == LlmMode::Offline || !self.has_cloud_decision_key()
    }

    pub fn embed_single_entry(&mut self, entry: &Entry) -> Result<(), CliError> {
        let Some(embedder) = self.resolve_embedder(false) else {
            return Ok(());
        };
        let model_id = embedder.model_id().to_string();
        let text = format_entry_for_embedding(entry);
        let vec = embedder.embed_one(&text)?;
        if let Some(warn) = self.store.upsert_embedding(&entry.id, &model_id, &vec)? {
            self.embed_warning = Some(warn);
        }
        Ok(())
    }

    pub fn embed_entry_in_store(
        &self,
        store: &KnowledgeStore,
        entry: &Entry,
    ) -> Result<(), CliError> {
        let Some(embedder) = self.resolve_embedder(false) else {
            return Ok(());
        };
        let model_id = embedder.model_id().to_string();
        let text = format_entry_for_embedding(entry);
        let vec = embedder.embed_one(&text)?;
        let _ = store.upsert_embedding(&entry.id, &model_id, &vec)?;
        Ok(())
    }

    pub fn resolve_decision_engine(&self, fast_turn0: bool) -> Box<dyn DecisionEngine> {
        resolve_decision_engine_from_config(&self.config, &self.home, fast_turn0, None, None)
    }

    pub fn resolve_session_extractor(&self) -> Option<Box<dyn SessionExtractor>> {
        if self.config.llm.mode == LlmMode::Off || deterministic_ai_enabled() {
            return None;
        }

        let provider = self.config.llm.extract_provider.trim().to_ascii_lowercase();
        let online_allowed = self.config.llm.mode != LlmMode::Offline;

        match provider.as_str() {
            "off" | "none" => None,
            "macos-fm" => macos_fm_available()
                .then(|| Box::new(MacOsFoundationExtractor::new()) as Box<dyn SessionExtractor>),
            "harness" | "cli" => {
                HarnessCliExtractor::detect().map(|c| Box::new(c) as Box<dyn SessionExtractor>)
            }
            _ => {
                let mut extractors: Vec<Box<dyn SessionExtractor>> = Vec::new();
                if online_allowed {
                    if let Some((or_key, _)) = self.resolve_provider_secret("openrouter") {
                        let model = env::var("FIRECLICK_EXTRACT_MODEL")
                            .ok()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| self.config.llm.extract_model.clone())
                            .unwrap_or_else(|| "google/gemini-3.8-flash".to_string());
                        extractors.push(Box::new(HttpChatExtractor::new(
                            "https://openrouter.ai/api/v1",
                            Some(or_key),
                            model,
                        )));
                    } else if let Some((oa_key, _)) = self.resolve_provider_secret("openai") {
                        let model = self
                            .config
                            .llm
                            .extract_model
                            .clone()
                            .unwrap_or_else(|| "gpt-4o-mini".to_string());
                        extractors.push(Box::new(HttpChatExtractor::new(
                            "https://api.openai.com/v1",
                            Some(oa_key),
                            model,
                        )));
                    }
                }
                if macos_fm_available() {
                    extractors.push(Box::new(MacOsFoundationExtractor::new()));
                }
                if online_allowed && let Some(cli) = HarnessCliExtractor::detect() {
                    extractors.push(Box::new(cli));
                }
                if extractors.is_empty() {
                    None
                } else {
                    Some(Box::new(AutoSessionExtractor::new(extractors)))
                }
            }
        }
    }

    pub fn session_query_context(
        &self,
        requested_scope: Option<&str>,
        caller_session_id: Option<String>,
    ) -> SessionQueryContext {
        let parsed = requested_scope.and_then(AccessScope::parse);
        let allow_org = env_flag_truthy("FIRECLICK_ALLOW_ORG_SESSIONS");
        let capped = match parsed {
            Some(AccessScope::None) => AccessScope::None,
            Some(AccessScope::SelfLineage) => AccessScope::SelfLineage,
            Some(AccessScope::Org) if allow_org => AccessScope::Org,
            _ => AccessScope::SameProject,
        };
        SessionQueryContext {
            access_scope: capped,
            caller_session_id,
            project_id: self.config.workspace.project_id.clone(),
            org_id: None,
        }
    }

    pub fn parse_anchors_with_head(&self, specs: &[String]) -> Result<Vec<Anchor>, CliError> {
        let head_sha = if self.config.workspace.is_git_repo {
            current_head_sha(&self.config.workspace.workspace_root)
        } else {
            None
        };
        let safety_mode = safety_anchor_and_upsert_enabled();
        let ws_root = &self.config.workspace.workspace_root;

        // Collect valid sibling file paths in `specs` so bare symbol names (e.g. `authorizeRouteInput`
        // passed alongside `src/endpoint.ts`) can auto-resolve to `symbol:src/endpoint.ts#authorizeRouteInput`.
        let mut sibling_files: Vec<String> = Vec::new();
        if safety_mode {
            for raw in specs {
                let t = raw.trim();
                let candidate = t
                    .strip_prefix("file:")
                    .unwrap_or_else(|| t.split('#').next().unwrap_or(t));
                let norm = normalize_rel_path(candidate);
                if !norm.is_empty()
                    && ws_root.join(&norm).is_file()
                    && !sibling_files.contains(&norm)
                {
                    sibling_files.push(norm);
                }
            }
        }

        let mut out = Vec::with_capacity(specs.len());
        for raw in specs {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut anchor = if let Some(parsed) = Anchor::parse_spec(trimmed, head_sha.clone()) {
                if safety_mode
                    && parsed.kind == AnchorKind::File
                    && !trimmed.starts_with("file:")
                    && !ws_root.join(&parsed.path).is_file()
                {
                    if let Some(resolved_sym) = resolve_bare_symbol_in_files(
                        ws_root,
                        &parsed.path,
                        &sibling_files,
                        head_sha.clone(),
                    ) {
                        resolved_sym
                    } else if !parsed.path.contains('/') && !parsed.path.contains('.') {
                        return Err(CliError::Usage(format!(
                            "Invalid anchor '{trimmed}': no such file in workspace. Use 'file:<relpath>' or 'symbol:<relpath>#<SymbolName>'."
                        )));
                    } else {
                        parsed
                    }
                } else {
                    parsed
                }
            } else if let Some((path, sym)) = trimmed.split_once('#') {
                Anchor {
                    kind: AnchorKind::Symbol,
                    path: normalize_rel_path(path),
                    symbol: Some(sym.trim().to_string()),
                    commit_sha: head_sha.clone(),
                    drifted: false,
                    drift_kind: None,
                }
            } else {
                let norm = normalize_rel_path(trimmed);
                if safety_mode && !ws_root.join(&norm).is_file() {
                    if let Some(resolved_sym) = resolve_bare_symbol_in_files(
                        ws_root,
                        trimmed,
                        &sibling_files,
                        head_sha.clone(),
                    ) {
                        resolved_sym
                    } else if !norm.contains('/') && !norm.contains('.') {
                        return Err(CliError::Usage(format!(
                            "Invalid anchor '{trimmed}': no such file in workspace. Use 'file:<relpath>' or 'symbol:<relpath>#<SymbolName>'."
                        )));
                    } else {
                        Anchor {
                            kind: AnchorKind::File,
                            path: norm,
                            symbol: None,
                            commit_sha: head_sha.clone(),
                            drifted: false,
                            drift_kind: None,
                        }
                    }
                } else {
                    Anchor {
                        kind: AnchorKind::File,
                        path: norm,
                        symbol: None,
                        commit_sha: head_sha.clone(),
                        drifted: false,
                        drift_kind: None,
                    }
                }
            };
            if anchor.kind != AnchorKind::Commit {
                let norm = normalize_rel_path(&anchor.path);
                if !norm.is_empty() {
                    anchor.path = norm;
                }
            }
            out.push(anchor);
        }
        Ok(out)
    }

    pub fn resolve_task_link(
        &self,
        relation: LinkRelation,
        raw_ref: &str,
    ) -> Result<Link, CliError> {
        let trimmed = raw_ref.trim();
        if let Some((prefix, rest)) = trimmed.split_once(':') {
            match prefix.to_ascii_lowercase().as_str() {
                "task" => {
                    return Ok(Link {
                        relation,
                        target_kind: TargetKind::Task,
                        target_ref: rest.trim().to_string(),
                    });
                }
                "entry" | "decision" | "fact" | "rule" => {
                    return Ok(Link {
                        relation,
                        target_kind: TargetKind::Entry,
                        target_ref: rest.trim().to_string(),
                    });
                }
                "file" => {
                    return Ok(Link {
                        relation,
                        target_kind: TargetKind::File,
                        target_ref: normalize_rel_path(rest),
                    });
                }
                "session_turn" => {
                    return Ok(Link {
                        relation,
                        target_kind: TargetKind::SessionTurn,
                        target_ref: rest.trim().to_string(),
                    });
                }
                _ => {}
            }
        }

        let target_kind = if self.store.get_entry(trimmed)?.is_some() {
            TargetKind::Entry
        } else if self.store.get_task(trimmed)?.is_some() {
            TargetKind::Task
        } else if relation == LinkRelation::Uses {
            if trimmed.contains('/')
                && !trimmed.starts_with("fact/")
                && !trimmed.starts_with("rule/")
                && !trimmed.starts_with("decision/")
            {
                TargetKind::File
            } else {
                TargetKind::Entry
            }
        } else if trimmed.starts_with("dec-") || trimmed.starts_with("decision/") {
            TargetKind::Entry
        } else {
            TargetKind::Task
        };

        Ok(Link {
            relation,
            target_kind,
            target_ref: trimmed.to_string(),
        })
    }

    pub fn build_doctor_json(&self) -> Value {
        self.build_doctor_json_with_options(false, 10)
    }

    pub fn build_doctor_json_with_options(
        &self,
        include_friction: bool,
        friction_limit: usize,
    ) -> Value {
        let fm_avail = macos_fm_available();
        let cache_dir = resolve_model_cache_dir(&self.home);
        let bge_cached = is_bge_small_cached(&cache_dir);
        let reranker_cache_dir = resolve_reranker_cache_dir(&self.home);
        let reranker_cached = is_bge_reranker_base_cached(&reranker_cache_dir);
        let openrouter_sec = self.resolve_provider_secret("openrouter");
        let google_sec = self.resolve_provider_secret("google");
        let openai_sec = self.resolve_provider_secret("openai");
        let anthropic_sec = self.resolve_provider_secret("anthropic");

        let has_openrouter = openrouter_sec.is_some();
        let has_google_or_gemini = google_sec.is_some() || has_openrouter;

        let active_entries = self.store.list_active_entries().map_or(0, |v| v.len());
        let all_tasks = self.store.list_all_tasks().map_or(0, |v| v.len());
        let sess_ctx = self.session_query_context(None, None);
        let sess_summary = self.sessions.summary(&sess_ctx).unwrap_or_default();
        let user_store_exists = self.config.workspace.user_store_db_path.is_file();
        let global_active_entries = self
            .open_user_store_read_only()
            .and_then(|s| s.active_entry_count().ok())
            .unwrap_or(0);
        let registered_projects = ProjectRegistry::load_or_default(&self.home.registry_path())
            .projects
            .len();

        let harness_cli = HarnessCliExtractor::detect().map(|h| h.name().to_string());
        let skills_health = self.skill_catalog_health();

        let mut doc = json!({
            "name": "fireclick",
            "version": env!("CARGO_PKG_VERSION"),
            "workspace": {
                "kind": self.config.workspace.kind,
                "root": self.config.workspace.workspace_root,
                "is_git_repo": self.config.workspace.is_git_repo,
                "project_id": self.config.workspace.project_id,
                "store_db_path": self.config.workspace.store_db_path,
                "sessions_db_path": self.config.workspace.sessions_db_path,
                "user_store_db_path": self.config.workspace.user_store_db_path,
                "entries_jsonl_path": self.config.workspace.entries_jsonl_path,
                "entries_jsonl_exists": self.config.workspace.entries_jsonl_path.is_file(),
            },
            "memory": {
                "user_store_exists": user_store_exists,
                "global_active_entries": global_active_entries,
                "include_global_memory": self.config.memory.include_global_memory,
                "enforce_global_guardrails": self.config.memory.enforce_global_guardrails,
                "isolated": self.config.memory.isolated,
                "global_score_damping": self.config.memory.global_score_damping,
                "sibling_score_damping": self.config.memory.sibling_score_damping,
                "global_brief_budget_ratio": self.config.memory.global_brief_budget_ratio,
                "registered_projects": registered_projects,
            },
            "layers": self.config.layers,
            "projection": {
                "format": self.config.projection.format.as_str(),
                "dir": self.config.projection.dir,
            },
            "docs": {
                "enabled": self.docs_is_active(),
                "inbox_dir": self.config.docs.inbox_dir,
                "writable_dirs": self.config.docs.writable_dirs,
            },
            "skills": {
                "auto_inject": self.config.skills.auto_inject,
                "catalog_dirs": skills_health.catalog_dirs,
                "max_inject_per_turn": self.config.skills.max_inject_per_turn,
                "max_inject_per_session": self.config.skills.max_inject_per_session,
                "semantic_min_score": self.config.skills.semantic_min_score,
                "indexed_count": skills_health.indexed_count,
                "embedded_count": skills_health.embedded_count,
                "stale_or_missing_embeddings": skills_health.stale_or_missing_embeddings,
                "embedding_model": skills_health.embedding_model,
                "healthy": skills_health.healthy,
                "read_only": skills_health.read_only,
                "refresh_error": skills_health.refresh_error,
                "db_path": skills_health.db_path,
                "last_indexed_at": skills_health.last_indexed_at,
            },
            "is_unconfigured": self.config.is_unconfigured,
            "macos_foundation_models": {
                "available": fm_avail,
            },
            "local_embedder": {
                "available": bge_cached,
                "model": BGE_SMALL_MODEL_ID,
                "cache_dir": cache_dir,
                "active_provider": self.config.embeddings.provider,
            },
            "local_reranker": {
                "available": reranker_cached,
                "model": BGE_RERANKER_BASE_MODEL_ID,
                "cache_dir": reranker_cache_dir,
            },
            "decision_engine": {
                "configured_provider": self.config.llm.decision_provider,
                "configured_model": self.config.llm.decision_model,
                "mode": self.config.llm.mode.as_str(),
            },
            "extractor": {
                "configured_provider": self.config.llm.extract_provider,
                "detected_harness_cli": harness_cli,
            },
            "auth": {
                "openrouter": has_openrouter,
                "openrouter_source": openrouter_sec.map(|(_, s)| s),
                "google": google_sec.is_some(),
                "gemini": has_google_or_gemini,
                "openai": openai_sec.is_some(),
                "anthropic": anthropic_sec.is_some(),
            },
            "counts": {
                "active_entries": active_entries,
                "tasks": all_tasks,
                "archived_sessions": sess_summary.session_count,
                "archived_turns": sess_summary.turn_count,
            },
            "embed_model_warning": self.embed_warning,
        });
        if include_friction && let Some(obj) = doc.as_object_mut() {
            obj.insert(
                "friction_telemetry".to_string(),
                self.build_friction_telemetry_json(friction_limit.clamp(1, 50)),
            );
        }
        if let Ok(paths) = crate::update::HostPaths::resolve()
            && let Some(obj) = doc.as_object_mut()
        {
            let health =
                crate::update::inspect_host_health(&paths, env!("CARGO_PKG_VERSION"), false, None);
            if let Ok(val) = serde_json::to_value(&health) {
                obj.insert("install_health".to_string(), val);
            }
        }
        doc
    }

    /// Mines local redacted L2 `sessions.db` + `store.db` for field friction markers
    /// (unresolved failure episodes, PreToolUse/gate bounces, user course-corrections,
    /// drifted anchors, and >24h stalled tasks) and emits clean-room candidate eval stubs.
    pub fn build_friction_telemetry_json(&self, limit: usize) -> Value {
        let sess_ctx = self.session_query_context(None, None);
        let unresolved_episodes: Vec<Value> = self
            .sessions
            .list_episodes(&sess_ctx, None, Some("failure"), true, limit)
            .unwrap_or_default()
            .into_iter()
            .map(|ep| {
                json!({
                    "session_id": ep.session_id,
                    "turn_index": ep.turn_index,
                    "file_paths": ep.file_paths,
                    "created_at": ep.created_at,
                    "summary": sanitize_clean_room_excerpt(&ep.summary),
                })
            })
            .collect();

        let gate_query = "\"fc_guardrail\" OR \"fc_monotonic_policy\" OR \"fc_claim_overlap\" OR \"fc_drain_check\" OR \"fc_provenance\" OR \"fc_persistence_gate\" OR \"fc_stuck_loop\" OR \"cannot transition task\"";
        let guardrail_and_gate_bounces: Vec<Value> = self
            .sessions
            .search_sessions(&sess_ctx, gate_query, limit.saturating_mul(8))
            .unwrap_or_default()
            .into_iter()
            .filter(|hit| is_real_guardrail_or_gate_bounce(&hit.snippet))
            .take(limit)
            .map(|hit| {
                json!({
                    "session_id": hit.session_id,
                    "turn_index": hit.turn_index,
                    "role": hit.role,
                    "snippet": sanitize_clean_room_excerpt(&hit.snippet),
                })
            })
            .collect();

        let corr_query =
            "\"don't\" OR \"stop doing\" OR \"revert\" OR \"wrong file\" OR \"instead of\"";
        let user_corrections: Vec<Value> = self
            .sessions
            .search_sessions(&sess_ctx, corr_query, limit.saturating_mul(3))
            .unwrap_or_default()
            .into_iter()
            .filter(|hit| {
                hit.role == "user"
                    && !hit.snippet.contains("# Knowledge Brief")
                    && !hit.snippet.contains("State & Status Contract")
            })
            .take(limit)
            .map(|hit| {
                json!({
                    "session_id": hit.session_id,
                    "turn_index": hit.turn_index,
                    "snippet": sanitize_clean_room_excerpt(&hit.snippet),
                })
            })
            .collect();

        let drifted_entry_ids: Vec<String> = self
            .store
            .list_active_entries()
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.anchors.iter().any(|a| a.drifted))
            .map(|e| e.id)
            .take(limit)
            .collect();

        let now_ts = jiff::Timestamp::now();
        let mut stale_task_ids = Vec::new();
        let mut stalled_tasks_over_24h = Vec::new();
        for task in self.store.list_all_tasks().unwrap_or_default() {
            if task.status == TaskStatus::Stale && stale_task_ids.len() < limit {
                stale_task_ids.push(task.id.clone());
            }
            if task.status == TaskStatus::InProgress
                && stalled_tasks_over_24h.len() < limit
                && let Ok(updated_ts) = task.updated_at.parse::<jiff::Timestamp>()
                && now_ts.duration_since(updated_ts).as_secs() >= 24 * 3600
            {
                stalled_tasks_over_24h.push(json!({
                    "id": task.id,
                    "owner": task.owner,
                    "updated_at": task.updated_at,
                }));
            }
        }

        let mut suggested_eval_stubs = Vec::new();
        if !user_corrections.is_empty() {
            suggested_eval_stubs.push(json!({
                "slug": "field-user-correction-invariant-survival",
                "category": "user_correction",
                "sessions": 3,
                "rationale": format!("Observed {} user course-correction turn(s) in local L2 archive; test cross-session retention after live reversal.", user_corrections.len()),
            }));
        }
        if !guardrail_and_gate_bounces.is_empty() {
            suggested_eval_stubs.push(json!({
                "slug": "field-guardrail-and-closure-gate-recovery",
                "category": "guardrail_or_gate_bounce",
                "sessions": 3,
                "rationale": format!("Observed {} guardrail/task-gate bounce(s) in local L2 archive; test compliant edit vs violation separation.", guardrail_and_gate_bounces.len()),
            }));
        }
        if !unresolved_episodes.is_empty() {
            suggested_eval_stubs.push(json!({
                "slug": "field-unresolved-failure-episode-avoidance",
                "category": "l2_failure_episode",
                "sessions": 3,
                "rationale": format!("Observed {} unresolved L2 failure episode(s); test dead-end avoidance in subsequent session.", unresolved_episodes.len()),
            }));
        }
        if !drifted_entry_ids.is_empty()
            || !stale_task_ids.is_empty()
            || !stalled_tasks_over_24h.is_empty()
        {
            suggested_eval_stubs.push(json!({
                "slug": "field-drift-and-stalled-lease-reclamation",
                "category": "drift_or_stall",
                "sessions": 3,
                "rationale": format!("Observed {} drifted entries, {} stale tasks, and {} >24h stalled tasks.", drifted_entry_ids.len(), stale_task_ids.len(), stalled_tasks_over_24h.len()),
            }));
        }

        json!({
            "unresolved_failure_episodes": unresolved_episodes,
            "guardrail_and_gate_bounces": guardrail_and_gate_bounces,
            "user_corrections": user_corrections,
            "drifted_entry_ids": drifted_entry_ids,
            "stale_task_ids": stale_task_ids,
            "stalled_tasks_over_24h": stalled_tasks_over_24h,
            "suggested_eval_stubs": suggested_eval_stubs,
        })
    }

    pub fn run_kb_query(
        &mut self,
        params: &KbQueryParams,
    ) -> Result<(Vec<ScoredEntry>, String), CliError> {
        let query = params.query.as_str();
        let ret_mode_env = env::var("FIRECLICK_RETRIEVAL_MODE")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase());

        let use_embeddings =
            !matches!(ret_mode_env.as_deref(), Some("fts5-only" | "fts5" | "bm25"))
                && !matches!(
                    self.config
                        .embeddings
                        .provider
                        .trim()
                        .to_ascii_lowercase()
                        .as_str(),
                    "fts5-only" | "off" | "none"
                );

        let env_requests_rerank = matches!(
            ret_mode_env.as_deref(),
            Some("candle+rerank" | "rerank" | "candle+local-rerank" | "local-rerank")
        );
        let configured_local_reranker = matches!(
            self.config
                .llm
                .decision_provider
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "candle-reranker" | "local-reranker" | "bge-reranker-base"
        );
        let should_rerank = params
            .force_rerank
            .unwrap_or(env_requests_rerank || configured_local_reranker);
        let use_local_reranker = should_rerank
            && self.should_use_local_cross_encoder(ret_mode_env.as_deref(), should_rerank);

        // Overlap cross-encoder mmap initialization & page pre-faulting with bge-small query embedding.
        let reranker_prefetch = if use_local_reranker && !query.trim().is_empty() {
            let reranker_dir = resolve_reranker_cache_dir(&self.home);
            Some(std::thread::spawn(move || {
                let r = cached_local_reranker(&reranker_dir, false)?;
                r.warm_pages();
                Ok::<_, AiError>(r)
            }))
        } else {
            None
        };

        let query_embedding = if use_embeddings && !query.trim().is_empty() {
            self.embed_query_with_sync(query)
        } else {
            None
        };

        let candidate_cap = if use_local_reranker {
            params.limit.max(DEFAULT_LOCAL_RERANK_TOP_K) * 2
        } else if should_rerank {
            params.limit.max(25)
        } else {
            params.limit.max(20) * 2
        };

        let explicit_project = params
            .project_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let scope_raw = params
            .scope_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let scope_lower = scope_raw.map(str::to_ascii_lowercase);

        let project_from_scope: Option<&str> = scope_raw.and_then(|s| {
            let (prefix, rest) = s.split_once(':')?;
            if prefix.eq_ignore_ascii_case("project") && !rest.trim().is_empty() {
                Some(rest.trim())
            } else {
                None
            }
        });
        let target_project_selector = explicit_project.or(project_from_scope);

        if params.single_workspace_only {
            if target_project_selector.is_some() {
                return Err(CliError::Usage(
                    "[fc_authz] Cross-project peek is not permitted in single-workspace mode"
                        .into(),
                ));
            }
            if let Some(ref sc) = scope_lower
                && !matches!(sc.as_str(), "project" | "local")
            {
                return Err(CliError::Usage(format!(
                    "[fc_authz] Cross-store scope '{sc}' is not permitted in single-workspace mode"
                )));
            }
        }

        let mut apply_post_scope_filter = false;
        let mut hits: Vec<ScoredEntry> = if params.single_workspace_only {
            self.store.query_hybrid(&HybridQuery {
                query: query.to_string(),
                query_embedding: query_embedding.clone(),
                touched_files: params.touched_files.clone(),
                configured_lenses: self.config.lenses.clone(),
                limit: candidate_cap,
                include_drifted: params.include_drifted,
            })?
        } else if let Some(selector) = target_project_selector {
            let cur_id = &self.config.workspace.project_id;
            let cur_slug = derive_slug_from_project_id(cur_id);
            if selector.eq_ignore_ascii_case(cur_id) || selector.eq_ignore_ascii_case(&cur_slug) {
                self.store.query_hybrid(&HybridQuery {
                    query: query.to_string(),
                    query_embedding: query_embedding.clone(),
                    touched_files: params.touched_files.clone(),
                    configured_lenses: self.config.lenses.clone(),
                    limit: candidate_cap,
                    include_drifted: params.include_drifted,
                })?
            } else {
                let registry = self.load_registry_with_backfill();
                let target = registry
                    .resolve_project(selector)
                    .map_err(|e| CliError::Usage(e.to_string()))?;
                let sibling_store = KnowledgeStore::open_read_only(&target.store_db_path())?;
                let mut sib_hits = sibling_store.query_hybrid(&HybridQuery {
                    query: query.to_string(),
                    query_embedding: query_embedding.clone(),
                    touched_files: params.touched_files.clone(),
                    configured_lenses: Vec::new(),
                    limit: candidate_cap,
                    include_drifted: params.include_drifted,
                })?;
                for hit in &mut sib_hits {
                    if hit.entry.scope.kind == ScopeKind::Project
                        && hit.entry.scope.id.trim().is_empty()
                    {
                        hit.entry.scope.id.clone_from(&target.project_id);
                    }
                }
                sib_hits
            }
        } else {
            match scope_lower.as_deref() {
                Some("user" | "global") => {
                    if self.config.workspace.is_global_user() {
                        self.store.query_hybrid(&HybridQuery {
                            query: query.to_string(),
                            query_embedding: query_embedding.clone(),
                            touched_files: params.touched_files.clone(),
                            configured_lenses: Vec::new(),
                            limit: candidate_cap,
                            include_drifted: params.include_drifted,
                        })?
                    } else if let Some(user_store) = self.open_user_store_read_only() {
                        user_store.query_hybrid(&HybridQuery {
                            query: query.to_string(),
                            query_embedding: query_embedding.clone(),
                            touched_files: params.touched_files.clone(),
                            configured_lenses: Vec::new(),
                            limit: candidate_cap,
                            include_drifted: params.include_drifted,
                        })?
                    } else {
                        Vec::new()
                    }
                }
                Some("project" | "local") => self.store.query_hybrid(&HybridQuery {
                    query: query.to_string(),
                    query_embedding: query_embedding.clone(),
                    touched_files: params.touched_files.clone(),
                    configured_lenses: self.config.lenses.clone(),
                    limit: candidate_cap,
                    include_drifted: params.include_drifted,
                })?,
                Some("all" | "projects") => {
                    let local_active = self.store.list_active_entries()?;
                    let local_hits = self.store.query_hybrid(&HybridQuery {
                        query: query.to_string(),
                        query_embedding: query_embedding.clone(),
                        touched_files: params.touched_files.clone(),
                        configured_lenses: self.config.lenses.clone(),
                        limit: candidate_cap,
                        include_drifted: params.include_drifted,
                    })?;
                    let global_hits = if self.config.memory.include_global_memory
                        && let Some(user_store) = self.open_user_store_read_only()
                    {
                        user_store
                            .query_hybrid(&HybridQuery {
                                query: query.to_string(),
                                query_embedding: query_embedding.clone(),
                                touched_files: params.touched_files.clone(),
                                configured_lenses: Vec::new(),
                                limit: candidate_cap,
                                include_drifted: params.include_drifted,
                            })
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let registry = self.load_registry_with_backfill();
                    let mut sibling_hits = Vec::new();
                    for sib in registry.peekable_siblings(&self.config.workspace.project_id) {
                        let Ok(sib_store) = KnowledgeStore::open_read_only(&sib.store_db_path())
                        else {
                            continue;
                        };
                        if let Ok(mut sh) = sib_store.query_hybrid(&HybridQuery {
                            query: query.to_string(),
                            query_embedding: query_embedding.clone(),
                            touched_files: params.touched_files.clone(),
                            configured_lenses: Vec::new(),
                            limit: params.limit.max(10),
                            include_drifted: params.include_drifted,
                        }) {
                            for hit in &mut sh {
                                if hit.entry.scope.kind == ScopeKind::Project
                                    && hit.entry.scope.id.trim().is_empty()
                                {
                                    hit.entry.scope.id.clone_from(&sib.project_id);
                                }
                            }
                            sibling_hits.append(&mut sh);
                        }
                    }
                    merge_scoped_hits(
                        local_hits,
                        &local_active,
                        global_hits,
                        self.config.memory.global_score_damping,
                        sibling_hits,
                        self.config.memory.sibling_score_damping,
                        candidate_cap,
                    )
                }
                _ => {
                    apply_post_scope_filter = scope_raw.is_some();
                    let local_hits = self.store.query_hybrid(&HybridQuery {
                        query: query.to_string(),
                        query_embedding: query_embedding.clone(),
                        touched_files: params.touched_files.clone(),
                        configured_lenses: self.config.lenses.clone(),
                        limit: candidate_cap,
                        include_drifted: params.include_drifted,
                    })?;
                    if self.config.memory.include_global_memory
                        && let Some(user_store) = self.open_user_store_read_only()
                    {
                        let global_hits = user_store
                            .query_hybrid(&HybridQuery {
                                query: query.to_string(),
                                query_embedding: query_embedding.clone(),
                                touched_files: params.touched_files.clone(),
                                configured_lenses: Vec::new(),
                                limit: candidate_cap,
                                include_drifted: params.include_drifted,
                            })
                            .unwrap_or_default();
                        if global_hits.is_empty() {
                            local_hits
                        } else {
                            let local_active = self.store.list_active_entries()?;
                            merge_scoped_hits(
                                local_hits,
                                &local_active,
                                global_hits,
                                self.config.memory.global_score_damping,
                                Vec::new(),
                                self.config.memory.sibling_score_damping,
                                candidate_cap,
                            )
                        }
                    } else {
                        local_hits
                    }
                }
            }
        };

        if let Some(kf) = params.kind_filter {
            hits.retain(|h| h.entry.kind == kf);
        }

        if apply_post_scope_filter && let Some(sf) = scope_raw {
            let sf_lower = sf.to_ascii_lowercase();
            hits.retain(|h| {
                h.entry.scope.kind.as_str() == sf_lower
                    || h.entry.scope.id.to_ascii_lowercase().contains(&sf_lower)
                    || h.entry
                        .tags
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(&sf_lower))
                    || h.entry
                        .anchors
                        .iter()
                        .any(|a| glob_matches(sf, &a.path) || a.path.contains(sf))
            });
        }

        if !params.tag_filters.is_empty() {
            hits.retain(|h| {
                params.tag_filters.iter().all(|tf| {
                    h.entry
                        .tags
                        .iter()
                        .any(|et| et.eq_ignore_ascii_case(tf.trim()))
                })
            });
        }

        let cur_project_id = self.config.workspace.project_id.clone();
        let global_damp = self.config.memory.global_score_damping.clamp(0.10, 0.95);
        let sibling_damp = self.config.memory.sibling_score_damping.clamp(0.10, 0.90);

        let mode_label = if use_local_reranker && !query.trim().is_empty() && !hits.is_empty() {
            let loaded_reranker = if let Some(handle) = reranker_prefetch {
                handle.join().ok().and_then(Result::ok)
            } else {
                let reranker_dir = resolve_reranker_cache_dir(&self.home);
                cached_local_reranker(&reranker_dir, false).ok()
            };
            if let Some(reranker) = loaded_reranker {
                let candidates: Vec<Entry> = hits
                    .iter()
                    .take(DEFAULT_LOCAL_RERANK_TOP_K)
                    .map(|h| h.entry.clone())
                    .collect();
                if let Ok((scored_ids, _)) = rerank_entries_with_cross_encoder(
                    reranker.as_ref(),
                    query,
                    &candidates,
                    params.limit.max(1),
                    DEFAULT_LOCAL_RERANK_TOP_K,
                    DEFAULT_LOCAL_RERANK_MIN_PROB,
                ) {
                    let mut by_id: BTreeMap<String, ScoredEntry> =
                        hits.into_iter().map(|h| (h.entry.id.clone(), h)).collect();
                    let mut reordered = Vec::with_capacity(scored_ids.len());
                    for item in scored_ids {
                        if let Some(mut hit) = by_id.remove(&item.id) {
                            let scope_prior = if hit.entry.scope.kind == ScopeKind::User {
                                global_damp
                            } else if hit.entry.scope.kind == ScopeKind::Project
                                && hit.entry.scope.id != cur_project_id
                                && target_project_selector.is_none()
                            {
                                sibling_damp
                            } else {
                                1.0
                            };
                            hit.score = f64::from(item.prob) * scope_prior;
                            reordered.push(hit);
                        }
                    }
                    reordered.sort_by(|a, b| {
                        b.score
                            .total_cmp(&a.score)
                            .then_with(|| a.entry.id.cmp(&b.entry.id))
                    });
                    hits = reordered;
                }
            }
            "hybrid+local-rerank"
        } else if should_rerank && !query.trim().is_empty() && hits.len() > 1 {
            let engine = self.resolve_decision_engine(false);
            let is_local_fm = self.config.llm.mode == LlmMode::Offline
                || engine.name() == "macos-foundation-models";
            let rerank_window = if is_local_fm { 8 } else { 25 };
            let candidates: Vec<Entry> = hits
                .iter()
                .take(rerank_window)
                .map(|h| h.entry.clone())
                .collect();
            if let Ok((reranked_ids, _)) =
                rerank_entries(&*engine, query, &candidates, params.limit.max(1))
            {
                let mut by_id: BTreeMap<String, ScoredEntry> =
                    hits.into_iter().map(|h| (h.entry.id.clone(), h)).collect();
                let mut reordered = Vec::with_capacity(reranked_ids.len() + by_id.len());
                for id in reranked_ids {
                    if let Some(item) = by_id.remove(&id) {
                        reordered.push(item);
                    }
                }
                hits = reordered;
            }
            "hybrid+rerank"
        } else if query_embedding.is_some() {
            "hybrid"
        } else {
            "fts5-only"
        };

        let final_cap = if params.limit == 0 { 20 } else { params.limit };
        hits.truncate(final_cap);
        Ok((hits, mode_label.to_string()))
    }

    pub fn run_kb_check(
        &mut self,
        auto_fix_clean_drifts: bool,
    ) -> Result<KbCheckSummary, CliError> {
        let mut drifted = if self.config.workspace.is_git_repo {
            self.store
                .mark_drifted_anchors(&self.config.workspace.workspace_root)?
        } else {
            Vec::new()
        };

        let mut refreshed_ids = Vec::new();
        if auto_fix_clean_drifts && !drifted.is_empty() && self.config.workspace.is_git_repo {
            let mut entries_to_verify = Vec::new();
            let mut combined_diff = String::new();
            for rep in &drifted {
                if let fc_core::DriftCheckResult::FileModifiedSinceCommit { diff_excerpt, .. } =
                    &rep.result
                {
                    combined_diff
                        .push_str(&format!("File {}:\n{diff_excerpt}\n\n", rep.anchor.path));
                    if let Ok(Some(entry)) = self.store.get_entry(&rep.entry_id)
                        && !entries_to_verify.iter().any(|e: &Entry| e.id == entry.id)
                    {
                        entries_to_verify.push(entry);
                    }
                }
            }

            if !entries_to_verify.is_empty() {
                let engine = self.resolve_decision_engine(false);
                if let Ok((verdicts, _)) =
                    verify_drifted_entries(&*engine, &combined_diff, &entries_to_verify)
                {
                    for (entry_id, still_holds) in verdicts {
                        if still_holds
                            && self
                                .store
                                .refresh_anchors(&entry_id, &self.config.workspace.workspace_root)
                                .is_ok()
                        {
                            refreshed_ids.push(entry_id);
                        }
                    }
                    if !refreshed_ids.is_empty() {
                        drifted = self
                            .store
                            .mark_drifted_anchors(&self.config.workspace.workspace_root)?;
                    }
                }
            }
        }

        let newly_stale_tasks = self.store.materialize_stale_tasks()?;
        let consolidation = if auto_fix_clean_drifts && knowledge_v2_default_enabled() {
            Some(self.consolidate_agent_entries()?)
        } else {
            None
        };
        if (!drifted.is_empty()
            || !refreshed_ids.is_empty()
            || !newly_stale_tasks.is_empty()
            || consolidation
                .as_ref()
                .is_some_and(|c| c.merged_duplicates > 0 || c.flagged_contradictions > 0))
            && self.config.projection.is_enabled()
            && !self.config.workspace.is_global_user()
        {
            let _ = self.sync_projection_after_write();
        }

        Ok(KbCheckSummary {
            drifted,
            newly_stale_tasks,
            refreshed_ids,
            consolidation,
        })
    }

    pub fn record_proposed_entries(
        &mut self,
        proposed: Vec<ProposedEntry>,
        evidence_link: Option<&Link>,
    ) -> Result<Vec<Entry>, CliError> {
        let mut recorded = Vec::new();
        let existing = self.store.list_active_entries()?;

        for item in proposed {
            let norm_quote = item
                .source_quote
                .as_deref()
                .map(|q| q.trim().trim_matches('"').trim())
                .filter(|q| !q.is_empty());
            if is_ephemeral_turn_deferral(&item.title, &item.body, norm_quote) {
                continue;
            }
            if exp_uplevel_signal_gate_enabled()
                && is_ephemeral_operational_noise(
                    &item.title,
                    &item.body,
                    norm_quote,
                    &item.file_anchors,
                )
            {
                continue;
            }
            if existing.iter().any(|e| {
                e.title.eq_ignore_ascii_case(item.title.trim())
                    || e.id.eq_ignore_ascii_case(item.title.trim())
                    || e.body.eq_ignore_ascii_case(item.body.trim())
                    || token_jaccard_similarity(&e.title, &item.title) >= 0.72
                    || token_jaccard_similarity(&e.body, &item.body) >= 0.72
                    || ((e.kind == item.kind || exp_passive_provenance_guard_enabled())
                        && norm_quote.is_some()
                        && e.source_quote
                            .as_deref()
                            .map(|q| q.trim().trim_matches('"').trim())
                            == norm_quote)
            }) {
                continue;
            }
            let anchors: Vec<Anchor> = self
                .parse_anchors_with_head(&item.file_anchors)?
                .into_iter()
                .filter(|a| self.config.workspace.workspace_root.join(&a.path).is_file())
                .collect();
            let mut links = Vec::new();
            if let Some(ev) = evidence_link {
                links.push(ev.clone());
            }

            let valid_prompt_quote = norm_quote
                .filter(|q| {
                    q.len() >= 8
                        && !q.contains("<USER_REQUEST>")
                        && !q.contains("</USER_REQUEST>")
                        && self.store.verify_prompt_quote(q).unwrap_or(false)
                })
                .map(ToString::to_string);

            let (authority, verified_quote) = if exp_passive_provenance_guard_enabled() {
                // Passive Stop-hook extraction must never synthesize `human_decided` authority or shadow explicit rules.
                (Authority::AgentInferred, valid_prompt_quote)
            } else if item.authority.requires_source_quote() {
                if let Some(vq) = valid_prompt_quote {
                    (item.authority, Some(vq))
                } else {
                    (Authority::AgentInferred, None)
                }
            } else {
                (item.authority, valid_prompt_quote)
            };

            // Passive Stop-hook extraction must never synthesize blocking or semantic-verify guardrails;
            // only explicit `fc_kb_record` / `fc_batch` / `entries.jsonl` rules may set `verify` or `block`.
            let passive_rule_effect = RuleEffect::Guide;

            let ws_root_str = self
                .config
                .workspace
                .workspace_root
                .to_string_lossy()
                .to_string();
            let clean_title = scrub_local_paths(&item.title, &ws_root_str);
            let clean_body = scrub_local_paths(&item.body, &ws_root_str);
            let clean_quote = verified_quote.map(|q| scrub_local_paths(&q, &ws_root_str));

            let mut passive_tags = item.tags;
            passive_tags.retain(|t| !t.trim().eq_ignore_ascii_case("override_global"));

            let entry = self.store.record_entry(NewEntry {
                id: None,
                scope: self.default_scope(),
                kind: item.kind,
                authority,
                title: clean_title,
                body: clean_body,
                source_quote: clean_quote,
                rule_effect: passive_rule_effect,
                freeze_paths: false,
                release_when: None,
                always_include: false,
                tags: passive_tags,
                anchors,
                links,
                open_decision: false,
            })?;
            let _ = self.embed_single_entry(&entry);
            recorded.push(entry);
        }

        if !recorded.is_empty() {
            let _ = self.sync_projection_after_write();
        }
        Ok(recorded)
    }

    pub fn pull_models(&self) -> Result<PathBuf, CliError> {
        let files = ensure_bge_small_cached(self.home.as_path())?;
        Ok(files
            .weights_path
            .parent()
            .unwrap_or_else(|| self.home.as_path())
            .to_path_buf())
    }

    pub fn pull_reranker_model(&self) -> Result<PathBuf, CliError> {
        let files = ensure_bge_reranker_base_cached(self.home.as_path())?;
        Ok(files
            .weights_path
            .parent()
            .unwrap_or_else(|| self.home.as_path())
            .to_path_buf())
    }

    pub fn bridged_mcp_servers_config(&self) -> serde_json::Map<String, Value> {
        let mut merged = serde_json::Map::new();
        let repo_file = self
            .config
            .workspace
            .workspace_root
            .join(".fireclick/mcps.json");
        if repo_file.is_file()
            && let Ok(raw) = fs::read_to_string(&repo_file)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && let Some(obj) = val
                .get("mcpServers")
                .or_else(|| val.get("servers"))
                .or(Some(&val))
                .and_then(Value::as_object)
        {
            for (k, v) in obj {
                if v.is_object() && k != "fireclick" {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        if let Ok(env_raw) = env::var("FIRECLICK_BRIDGE_MCPS_JSON") {
            let trimmed = env_raw.trim();
            let parsed = if Path::new(trimmed).is_file() {
                fs::read_to_string(trimmed)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            } else {
                serde_json::from_str::<Value>(trimmed).ok()
            };
            if let Some(val) = parsed
                && let Some(obj) = val
                    .get("mcpServers")
                    .or_else(|| val.get("servers"))
                    .or(Some(&val))
                    .and_then(Value::as_object)
            {
                for (k, v) in obj {
                    if v.is_object() && k != "fireclick" {
                        merged.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        merged
    }

    pub fn bridged_mcp_server_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.bridged_mcp_servers_config().keys().cloned().collect();
        names.sort();
        names
    }

    pub fn effective_tool_arch_mode(&self) -> ToolArchMode {
        ToolArchMode::resolve()
    }

    /// Consolidates near-duplicate `agent_observed`/`agent_inferred` entries and flags conflicting
    /// `agent_*` entries without EVER modifying, superseding, or withdrawing `human_decided`/`human_stated` entries.
    pub fn consolidate_agent_entries(&mut self) -> Result<ConsolidationReport, CliError> {
        const META_CONSOLIDATED_FP: &str = "last_consolidated_entries_fp";
        let current_fp = self.store.active_entries_fingerprint()?;
        if self.store.get_meta(META_CONSOLIDATED_FP)?.as_deref() == Some(current_fp.as_str()) {
            return Ok(ConsolidationReport::default());
        }

        let active = self.store.list_active_entries()?;
        let mut report = ConsolidationReport::default();
        let mut superseded_set: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();

        // Pass 1: Merge near-duplicate `agent_*` Guide entries (same kind, non-open-decision,
        // non-contradictory) using version-checked atomic SQLite merges and refreshing the
        // in-memory winner so chained merges preserve all anchors/tags and `updated_at`.
        let mut agent_entries: Vec<Entry> = active
            .iter()
            .filter(|e| {
                matches!(
                    e.authority,
                    Authority::AgentObserved | Authority::AgentInferred
                ) && !e.open_decision
                    && e.rule_effect == RuleEffect::Guide
            })
            .cloned()
            .collect();

        for i in 0..agent_entries.len() {
            if superseded_set.contains(&agent_entries[i].id) {
                continue;
            }
            for j in (i + 1)..agent_entries.len() {
                if superseded_set.contains(&agent_entries[j].id) {
                    continue;
                }
                let (should_merge, a_wins) = {
                    let a = &agent_entries[i];
                    let b = &agent_entries[j];
                    if a.kind != b.kind || !entries_share_anchor_or_unanchored(a, b) {
                        (false, false)
                    } else {
                        let title_sim = token_jaccard_similarity(&a.title, &b.title);
                        let body_sim = token_jaccard_similarity(&a.body, &b.body);
                        if (title_sim >= 0.72 || body_sim >= 0.72)
                            && !entries_have_conflicting_polarity(a, b)
                        {
                            let a_wins = match (a.authority, b.authority) {
                                (Authority::AgentObserved, Authority::AgentInferred) => true,
                                (Authority::AgentInferred, Authority::AgentObserved) => false,
                                _ => fc_core::compare_timestamps_rfc3339(
                                    &a.updated_at,
                                    &b.updated_at,
                                )
                                .map_or_else(
                                    || a.updated_at >= b.updated_at,
                                    |ord| ord != std::cmp::Ordering::Less,
                                ),
                            };
                            (true, a_wins)
                        } else {
                            (false, false)
                        }
                    }
                };
                if !should_merge {
                    continue;
                }

                let (winner_idx, loser_idx) = if a_wins { (i, j) } else { (j, i) };
                let winner_id = agent_entries[winner_idx].id.clone();
                let winner_updated_at = agent_entries[winner_idx].updated_at.clone();
                let loser_id = agent_entries[loser_idx].id.clone();
                let loser_updated_at = agent_entries[loser_idx].updated_at.clone();

                let Some(refreshed_winner) = self.store.merge_duplicate_agent_entries(
                    &winner_id,
                    &winner_updated_at,
                    &loser_id,
                    &loser_updated_at,
                )?
                else {
                    // Concurrent write/promotion/retirement modified one of the rows; skip cleanly.
                    continue;
                };

                let _ = self.embed_single_entry(&refreshed_winner);
                agent_entries[winner_idx] = refreshed_winner;
                superseded_set.insert(loser_id.clone());
                report.merged_duplicates += 1;
                report.superseded_ids.push(loser_id);
                if !a_wins {
                    break;
                }
            }
        }

        // Pass 2: Detect contradictions (`agent_*` vs `human_*` and `agent_*` vs `agent_*`).
        let refreshed_active = if superseded_set.is_empty() {
            active
        } else {
            self.store.list_active_entries()?
        };
        let human_entries: Vec<&Entry> = refreshed_active
            .iter()
            .filter(|e| {
                matches!(
                    e.authority,
                    Authority::HumanDecided | Authority::HumanStated
                ) && !e.open_decision
            })
            .collect();
        let remaining_agents: Vec<Entry> = refreshed_active
            .iter()
            .filter(|e| {
                matches!(
                    e.authority,
                    Authority::AgentObserved | Authority::AgentInferred
                ) && !e.open_decision
            })
            .cloned()
            .collect();
        let active_updated_at: BTreeMap<String, String> = remaining_agents
            .iter()
            .map(|e| (e.id.clone(), e.updated_at.clone()))
            .collect();

        let mut to_tag: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for ag in &remaining_agents {
            for hum in &human_entries {
                if entries_appear_contradictory(ag, hum) {
                    let entry_tags = to_tag.entry(ag.id.clone()).or_default();
                    let t1 = "contradiction:conflicts-with-human".to_string();
                    let t2 = format!("conflicts_with:{}", hum.id);
                    if !entry_tags.contains(&t1) {
                        entry_tags.push(t1);
                    }
                    if !entry_tags.contains(&t2) {
                        entry_tags.push(t2);
                    }
                }
            }
        }

        for i in 0..remaining_agents.len() {
            for j in (i + 1)..remaining_agents.len() {
                let a = &remaining_agents[i];
                let b = &remaining_agents[j];
                if entries_appear_contradictory(a, b) {
                    let ta = to_tag.entry(a.id.clone()).or_default();
                    let t_rev = "contradiction:review".to_string();
                    let c_b = format!("conflicts_with:{}", b.id);
                    if !ta.contains(&t_rev) {
                        ta.push(t_rev.clone());
                    }
                    if !ta.contains(&c_b) {
                        ta.push(c_b);
                    }

                    let tb = to_tag.entry(b.id.clone()).or_default();
                    let c_a = format!("conflicts_with:{}", a.id);
                    if !tb.contains(&t_rev) {
                        tb.push(t_rev);
                    }
                    if !tb.contains(&c_a) {
                        tb.push(c_a);
                    }
                }
            }
        }

        for (agent_id, new_tags) in to_tag {
            let Some(expected_updated_at) = active_updated_at.get(&agent_id) else {
                continue;
            };
            if self
                .store
                .add_agent_contradiction_tags_atomic(&agent_id, expected_updated_at, &new_tags)?
                .is_some()
            {
                report.flagged_contradictions += 1;
                report.contradiction_ids.push(agent_id);
            }
        }

        if report.merged_duplicates > 0 || report.flagged_contradictions > 0 {
            let _ = self.store.materialize_stale_tasks();
            let _ = self.sync_projection_after_write();
            if let Ok(post_fp) = self.store.active_entries_fingerprint() {
                let _ = self.store.set_meta(META_CONSOLIDATED_FP, &post_fp);
            }
        } else {
            let _ = self.store.set_meta(META_CONSOLIDATED_FP, &current_fp);
        }
        Ok(report)
    }

    /// Renders a dedicated personal-chat standing brief for hookless consumer MCP clients
    /// (ChatGPT, Gemini, Claude.ai) — strictly omitting coding-agent harness contracts, `fc_code`,
    /// git worktree notices, and CLI workflow text even when `Layer::Tasks` is enabled.
    pub fn run_personal_chat_brief(&mut self, max_tokens: usize) -> Result<String, CliError> {
        let mut enabled_layers = Vec::new();
        if self.config.layers.contains(&Layer::Knowledge) {
            enabled_layers.push(Layer::Knowledge);
        }
        if self.config.layers.contains(&Layer::Tasks) {
            enabled_layers.push(Layer::Tasks);
        }
        if enabled_layers.is_empty() {
            return Ok(String::new());
        }
        let mut brief = self.store.render_brief(&BriefRequest {
            prompt: String::new(),
            touched_files: Vec::new(),
            enabled_layers,
            max_tokens: max_tokens.clamp(120, 1_600),
            reranked_ids: None,
            session_archive_summary: None,
            include_onboarding_notice: false,
        })?;
        if let Some(footer_idx) = brief.find("\n## Prior Session Archive") {
            brief.truncate(footer_idx);
        }
        Ok(brief.trim().to_string())
    }

    pub fn docs_is_active(&self) -> bool {
        self.config.docs.enabled || self.store.docs_stats().is_ok_and(|s| s.file_count > 0)
    }

    pub fn docs_index_command(
        &mut self,
        allow_download: bool,
        sync_projection: bool,
    ) -> Result<Value, CliError> {
        let ws_root = self.config.workspace.workspace_root.clone();
        let docs_cfg = self.config.docs.clone();

        let projection_sync = if sync_projection && self.config.projection.is_enabled() {
            Some(self.sync_projection_command(allow_download)?)
        } else {
            None
        };

        let index_report = self.store.index_docs_directory(
            &ws_root,
            &docs_cfg,
            self.config.projection.active_dir(),
        )?;
        let mut chunks_embedded = 0usize;
        let mut embed_model = None;

        if let Some(embedder) = self.resolve_embedder(allow_download) {
            let model_id = embedder.model_id().to_string();
            let _ = self.store.set_active_embed_model(&model_id)?;
            let mut missing = self.store.list_docs_chunks_missing_embeddings(&model_id)?;
            missing.sort_by_key(|c| c.embed_text.len());
            for batch in missing.chunks(128) {
                let refs: Vec<&str> = batch.iter().map(|c| c.embed_text.as_str()).collect();
                let vectors = embedder.embed_batch(&refs)?;
                let mut payload = Vec::with_capacity(batch.len());
                for (chunk, vec) in batch.iter().zip(vectors) {
                    payload.push((chunk.chunk_id.clone(), chunk.content_hash.clone(), vec));
                }
                chunks_embedded += self
                    .store
                    .upsert_docs_embeddings_batch(&model_id, &payload)?;
            }
            embed_model = Some(model_id);
        }

        let stats = self.store.docs_stats()?;
        Ok(json!({
            "workspace_root": ws_root,
            "index": index_report,
            "chunks_embedded": chunks_embedded,
            "embed_model": embed_model,
            "stats": stats,
            "projection_sync": projection_sync,
        }))
    }

    pub fn docs_search_command(
        &mut self,
        query: &str,
        folder_prefix: Option<&str>,
        tags: &[String],
        limit: usize,
        include_l1: bool,
    ) -> Result<Value, CliError> {
        let q_vec = self.embed_query_with_sync(query);
        let cap = if limit == 0 { 10 } else { limit.min(50) };

        let docs_hits = self.store.query_docs_hybrid(&DocsHybridQuery {
            query: query.to_string(),
            query_embedding: q_vec.clone(),
            folder_prefix: folder_prefix.map(ToString::to_string),
            tags: tags.to_vec(),
            limit: cap,
        })?;

        let l1_hits = if include_l1 {
            self.store
                .query_hybrid(&HybridQuery {
                    query: query.to_string(),
                    query_embedding: q_vec,
                    touched_files: Vec::new(),
                    configured_lenses: self.config.lenses.clone(),
                    limit: cap.min(10),
                    include_drifted: false,
                })?
                .into_iter()
                .filter(|h| {
                    tags.is_empty()
                        || tags
                            .iter()
                            .all(|req| h.entry.tags.iter().any(|t| t.eq_ignore_ascii_case(req)))
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        Ok(json!({
            "query": query,
            "docs_hits": docs_hits,
            "memory_entries": l1_hits,
        }))
    }

    pub fn docs_read_command(
        &self,
        rel_path: &str,
        heading: Option<&str>,
        max_chars: Option<usize>,
    ) -> Result<DocsNoteView, CliError> {
        let view = self.store.read_docs_note_with_excludes(
            &self.config.workspace.workspace_root,
            rel_path,
            heading,
            max_chars,
            &self.config.docs.exclude_dirs,
        )?;
        Ok(view)
    }

    pub fn docs_write_inbox_command(
        &mut self,
        rel_path_or_title: &str,
        content: &str,
        append: bool,
    ) -> Result<DocsWriteOutcome, CliError> {
        let ws_root = self.config.workspace.workspace_root.clone();
        let docs_cfg = self.config.docs.clone();
        let outcome = write_doc_inbox_guarded(
            &ws_root,
            &docs_cfg,
            self.config.projection.active_dir(),
            rel_path_or_title,
            content,
            append,
        )?;

        // Incrementally index the newly written note so it is immediately searchable.
        let _ = self.docs_index_command(false, false);
        Ok(outcome)
    }

    pub fn import_claude_command(
        &mut self,
        source_path: &Path,
        dry_run: bool,
        export_project_docs: bool,
    ) -> Result<Value, CliError> {
        let ws_root = self.config.workspace.workspace_root.clone();
        let docs_cfg = self.config.docs.clone();
        let proj_dir = self.config.projection.active_dir().map(ToString::to_string);
        let mut opts = ClaudeImportOptions::new(self.config.workspace.project_id.clone());
        opts.scope = self.default_scope();
        opts.dry_run = dry_run;
        if export_project_docs {
            opts.export_project_docs = Some((&ws_root, &docs_cfg, proj_dir.as_deref()));
        }

        let report = import_claude_export(source_path, &mut self.store, &self.sessions, &opts)?;
        let mut embedded = 0usize;
        if !dry_run {
            embedded = self.ensure_missing_embeddings(false).unwrap_or(0);
            let _ = self.sync_projection_after_write();
            if export_project_docs && report.project_docs_exported > 0 {
                let _ = self.docs_index_command(false, false);
            }
        }

        Ok(json!({
            "source": source_path,
            "dry_run": dry_run,
            "report": report,
            "entries_embedded": embedded,
        }))
    }

    pub fn import_local_sessions_command(
        &self,
        source_path: &Path,
        harness_label: &str,
        dry_run: bool,
    ) -> Result<Value, CliError> {
        let report = import_local_jsonl_sessions(
            source_path,
            &self.sessions,
            &self.config.workspace.project_id,
            harness_label,
            dry_run,
        )?;
        Ok(json!({
            "source": source_path,
            "harness": harness_label,
            "dry_run": dry_run,
            "report": report,
        }))
    }

    pub fn distill_sessions_command(
        &mut self,
        harness_filter: Option<&str>,
        personal_mode: bool,
        limit: usize,
        min_turns: usize,
        rescan: bool,
    ) -> Result<Value, CliError> {
        let extractor = self.resolve_session_extractor().ok_or_else(|| {
            CliError::Usage(
                "no session extractor available: configure OpenRouter (`fireclick auth set openrouter`), macOS FoundationModels, or an active CLI harness".to_string(),
            )
        })?;
        let extractor_name = extractor.name().to_string();

        let meta_key = "distilled_sessions_v1";
        let mut cursor_map: BTreeMap<String, usize> = if rescan {
            BTreeMap::new()
        } else {
            self.store
                .get_meta(meta_key)?
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default()
        };

        let ctx = SessionQueryContext::same_project(self.config.workspace.project_id.clone());
        let mut sessions = self.sessions.list_sessions(&ctx)?;
        sessions.sort_by(|a, b| a.started_at.cmp(&b.started_at));

        let cap = if limit == 0 { 50 } else { limit };
        let floor_turns = min_turns.max(1);
        let mut scanned = 0usize;
        let mut skipped_already_distilled = 0usize;
        let mut entries_created = 0usize;
        let mut errors = 0usize;

        for sess in sessions {
            if scanned >= cap {
                break;
            }
            if let Some(hf) = harness_filter.map(str::trim).filter(|s| !s.is_empty())
                && !sess.harness.eq_ignore_ascii_case(hf)
            {
                continue;
            }
            if sess.turn_count < floor_turns {
                continue;
            }
            if !rescan
                && cursor_map
                    .get(&sess.session_id)
                    .is_some_and(|&prev_turns| prev_turns >= sess.turn_count)
            {
                skipped_already_distilled += 1;
                continue;
            }

            let turns = self.sessions.read_session_turns(
                &ctx,
                &sess.session_id,
                0,
                sess.turn_count.min(120),
            )?;
            if turns.is_empty() {
                continue;
            }

            let mut transcript = String::new();
            if let Some(ref title) = sess.title {
                transcript.push_str(&format!(
                    "Session Title: {title}\nDate: {}\n\n",
                    sess.started_at
                ));
            }
            for t in &turns {
                transcript.push_str(&format!(
                    "[{} #t{}]: {}\n\n",
                    t.role, t.turn_index, t.content
                ));
                if transcript.len() > 24_000 {
                    break;
                }
            }

            let extracted_res = if personal_mode {
                extractor.extract_personal(&transcript)
            } else {
                extractor.extract(&transcript)
            };

            let Ok(proposed) = extracted_res else {
                errors += 1;
                continue;
            };

            for p in proposed {
                if !personal_mode
                    && (is_ephemeral_turn_deferral(&p.title, &p.body, p.source_quote.as_deref())
                        || (exp_uplevel_signal_gate_enabled()
                            && is_ephemeral_operational_noise(
                                &p.title,
                                &p.body,
                                p.source_quote.as_deref(),
                                &p.file_anchors,
                            )))
                {
                    continue;
                }
                let mut tags = p.tags;
                tags.retain(|t| !t.trim().eq_ignore_ascii_case("override_global"));
                let h_tag = format!("source:{}", sanitize_slug(&sess.harness));
                if !tags.contains(&h_tag) {
                    tags.push(h_tag);
                }

                // Auto-distilled session memories are never live human approvals: clamp authority
                // to `AgentInferred`, `rule_effect` to `Guide`, and clear `source_quote` so
                // transcript extraction can never mint `human_*` or enforcing `block`/`gate` rules.
                let mut entry = NewEntry::new(
                    self.default_scope(),
                    p.kind,
                    Authority::AgentInferred,
                    p.title,
                    p.body,
                );
                entry.rule_effect = RuleEffect::Guide;
                entry.source_quote = None;
                entry.tags = tags;
                entry.links = vec![Link {
                    relation: LinkRelation::Evidence,
                    target_kind: TargetKind::SessionTurn,
                    target_ref: format!("{}#t0", sess.session_id),
                }];

                if self.store.record_entry(entry).is_ok() {
                    entries_created += 1;
                }
            }

            cursor_map.insert(sess.session_id, sess.turn_count);
            if let Ok(serialized) = serde_json::to_string(&cursor_map) {
                let _ = self.store.set_meta(meta_key, &serialized);
            }
            scanned += 1;
        }

        let embedded = self.ensure_missing_embeddings(false).unwrap_or(0);
        let consolidation = self.consolidate_agent_entries()?;
        let _ = self.sync_projection_after_write();

        Ok(json!({
            "extractor": extractor_name,
            "mode": if personal_mode { "personal" } else { "engineering" },
            "sessions_scanned": scanned,
            "sessions_skipped_already_distilled": skipped_already_distilled,
            "entries_created": entries_created,
            "entries_embedded": embedded,
            "consolidation": consolidation,
            "extractor_errors": errors,
        }))
    }
}

#[cfg(test)]
mod tests;
