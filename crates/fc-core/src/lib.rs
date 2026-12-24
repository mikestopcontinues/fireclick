#![cfg_attr(not(test), deny(clippy::expect_used, clippy::panic))]

pub mod anchors;
pub mod config;
pub mod contracts;
pub mod db;
pub mod effects;
pub mod error;
pub mod glob;
pub mod import_claude;
pub mod jsonl;
pub mod redact;
pub mod registry;
pub mod sessions;
pub mod store;
pub mod tasks;
pub mod types;
pub mod vault;

pub use anchors::{
    DriftCheckResult, check_anchor_drift, compute_workspace_diff_fingerprint, current_head_sha,
    extract_symbols, read_jailed_workspace_file,
};
pub use config::{
    BackendConfig, BackendMode, EmbeddingsConfig, FireclickHome, GuardrailsConfig,
    KEYCHAIN_SERVICE, LensConfig, LlmConfig, LlmMode, MemoryScopeConfig, ModelRoutingConfig,
    PortfolioConfig, ResolvedConfig, ResolvedSecret, SecretSource, VaultConfig,
    WorkspaceResolution, glob_matches_case_insensitive, is_repo_remote_url_trusted, resolve_secret,
    resolve_secret_with_options, sanitize_slug, sanitize_vault_dir_prefix, sanitize_vault_rel_path,
    short_sha256_hex, store_file_secret, store_keychain_secret, store_secret_with_options,
};
pub use contracts::{
    ContractFieldKind, ContractFieldSpec, WORKER_OUTPUT_CONTRACT_SCHEMA_VERSION,
    WorkerOutputContract, compile_worker_output_contract, validate_worker_output,
};
pub use effects::{
    ExternalEffectLedger, ExternalEffectOutcome, ExternalEffectRecord, NewExternalEffectIntent,
    classify_dispatch_error_outcome,
};
pub use error::{CoreError, CoreResult, LeaseFenceError, TaskGateError};
pub use glob::{glob_matches, glob_to_regex, normalize_rel_path};
pub use import_claude::{
    ClaudeImportOptions, ClaudeImportReport, LocalSessionsImportReport, import_claude_export,
    import_local_jsonl_sessions,
};
pub use jsonl::{
    JsonlExportReport, JsonlRecord, JsonlSyncReport, META_LAST_JSONL_SHA256, export_jsonl,
    merge_and_export_jsonl, sync_from_jsonl_if_changed,
};
pub use redact::redact_secrets;
pub use registry::{
    PROJECT_REGISTRY_VERSION, ProjectRegistry, ProjectRegistryEntry, ProjectResolveError,
    PruneEmptyReport, derive_slug_from_project_id, prune_empty_stores,
};
pub use sessions::{
    AccessScope, ArchivedTurn, GZIP_CAS_CHAR_THRESHOLD, IncrementalIngestResult, NewSession,
    SessionArchive, SessionEnvelope, SessionEpisode, SessionMetadata, SessionQueryContext,
    SessionSearchHit, TranscriptTailCursor, TurnInput, diversify_session_hits,
    parse_transcript_jsonl,
};
pub use store::{
    ActiveLens, ActivePeerSession, BriefRenderOptions, BriefRequest, DriftedAnchorReport,
    EmbedModelChangedWarning, HybridQuery, KnowledgeStore, LocalShadowKey, NewEntry,
    OpenDecisionInput, ScoredEntry, SessionArchiveSummary, SqlCounter, SqlSnapshot, StoreSavepoint,
    SupersedeEntry, estimate_tokens, format_brief_entry, infer_and_apply_lens,
    is_global_entry_shadowed_by_keys, is_global_entry_shadowed_by_local, merge_scoped_hits,
};
pub use tasks::{
    ClaimConflict, FrontierSummary, LeaseConflict, LeaseFenceToken, NewTask, TransitionOptions,
    WorkstreamLease, same_owner_tree,
};
pub use types::*;
pub use vault::{
    AgentMemoryRenderReport, ScoredVaultChunk, VaultChunkToEmbed, VaultHybridQuery,
    VaultIndexReport, VaultNoteView, VaultStats, VaultWriteMode, VaultWriteOutcome,
    write_vault_note_guarded,
};
