// Workspace [workspace.lints.clippy] denies unwrap_used, dbg_macro, todo, unimplemented, and unused_must_use.
#![cfg_attr(not(test), deny(clippy::expect_used, clippy::panic))]

pub mod anchors;
pub mod config;
pub mod contracts;
pub mod db;
pub mod docs;
pub mod effects;
pub mod error;
pub mod glob;
pub mod guardrail_match;
pub mod import_claude;
pub mod projection;
pub mod redact;
pub mod registry;
pub mod sessions;
pub mod skills;
pub mod store;
pub mod tasks;
pub mod types;
pub mod util;

pub use anchors::{
    DriftCheckResult, check_anchor_drift, compute_workspace_diff_fingerprint, current_head_sha,
    extract_symbols, read_jailed_workspace_file,
};
pub use config::{
    BackendConfig, BackendMode, DocsConfig, EmbeddingsConfig, FireclickHome, GuardrailsConfig,
    KEYCHAIN_SERVICE, LensConfig, LlmConfig, LlmMode, MemoryScopeConfig, ModelRoutingConfig,
    PortfolioConfig, ProjectionConfig, ProjectionFormat, ResolvedConfig, ResolvedSecret,
    SecretSource, SkillsConfig, WorkspaceKind, WorkspaceMountConfig, WorkspaceResolution,
    expand_mount_roots, expand_skill_catalog_dirs, expand_trusted_user_file_path,
    glob_matches_case_insensitive, is_path_owned_by_workspace, is_repo_remote_url_trusted,
    is_verified_linked_worktree_of, load_expanded_mount_roots, normalize_remote_base_url,
    paths_overlap_dir, resolve_physical_workspace_root_fast, resolve_secret,
    resolve_secret_with_options, resolve_verified_git_worktree_common_dir,
    sanitize_docs_dir_prefix, sanitize_docs_rel_path, sanitize_projection_dir_prefix,
    sanitize_slug, short_sha256_hex, store_file_secret, store_keychain_secret,
    store_secret_with_options,
};
pub use contracts::{
    ContractFieldKind, ContractFieldSpec, WORKER_OUTPUT_CONTRACT_SCHEMA_VERSION,
    WorkerOutputContract, compile_worker_output_contract, validate_worker_output,
};
pub use docs::{
    DocsChunkToEmbed, DocsHybridQuery, DocsIndexReport, DocsNoteView, DocsStats, DocsWriteMode,
    DocsWriteOutcome, ScoredDocsChunk, write_doc_inbox_guarded, write_doc_note_guarded,
};
pub use effects::{
    ExternalEffectLedger, ExternalEffectOutcome, ExternalEffectRecord, NewExternalEffectIntent,
    classify_dispatch_error_outcome,
};
pub use error::{CoreError, CoreResult, LeaseFenceError, TaskGateError};
pub use glob::{glob_matches, glob_to_regex, normalize_rel_path};
pub use guardrail_match::{
    ShellInvocation, entry_file_patterns, entry_has_explicit_action_or_tool_scope,
    is_read_only_or_local_check_shell_command, is_shell_env_assignment,
    match_shell_command_against_rule, match_tool_name_against_rule, matches_action_preset,
    parse_applies_to_spec, parse_shell_invocations, rule_applies_to_file_edit,
    rule_applies_to_semantic_shell_check, shell_command_mutates_guarded_paths,
    shell_command_mutates_guarded_paths_with_resolver, short_flag_contains, skip_git_global_flags,
    skip_shell_wrappers, split_shell_segments, tokenize_shell_segment,
};
pub use import_claude::{
    ClaudeImportOptions, ClaudeImportReport, LocalSessionsImportReport, import_claude_export,
    import_local_jsonl_sessions,
};
pub use projection::{
    JsonlExportReport, JsonlProjection, JsonlRecord, JsonlSyncReport, META_LAST_JSONL_SHA256,
    META_LAST_MD_PROJECTION_SHA256, MarkdownProjection, NoopProjection, ProjectionAdapter,
    ProjectionExportReport, ProjectionImportReport, ProjectionSyncReport, UserJsonlSyncReport,
    export_jsonl, export_user_jsonl, merge_and_export_jsonl, merge_and_export_user_jsonl,
    projection_for_config, sync_from_jsonl_if_changed, sync_user_from_jsonl_if_changed,
};
pub use redact::{redact_secrets, redact_secrets_cow};
pub use registry::{
    PROJECT_REGISTRY_VERSION, ProjectRegistry, ProjectRegistryEntry, ProjectResolveError,
    PruneEmptyReport, derive_slug_from_project_id, prune_empty_stores,
};
pub use sessions::{
    AccessScope, ArchivedTurn, GZIP_CAS_CHAR_THRESHOLD, IncrementalIngestResult,
    InlineStopCommitMode, NewSession, RemoteOutboxClaim, RemoteOutboxRow, SessionArchive,
    SessionEnvelope, SessionEpisode, SessionMetadata, SessionQueryContext, SessionSearchHit,
    TranscriptTailCursor, TurnInput, canonical_workspace_key, diversify_session_hits,
    parse_transcript_jsonl, redact_turn_input, redact_turns,
};
pub use skills::{
    DeterministicSkillMatch, SkillCatalogHealth, SkillCatalogStore, SkillFrontmatter, SkillRecord,
    SkillSearchHit, SkillSourceKind, SkillStackRule, SkillSyncStats, WorkspaceStackFingerprint,
    detect_workspace_stack_fingerprint, extract_skill_name_from_read_path,
    list_skill_reference_files, match_deterministic_skills_for_files, parse_skill_markdown,
    render_tier1_skill_context, render_tier2_skill_nudge, scan_ephemeral_skills,
};
pub use store::{
    ActiveLens, ActivePeerSession, BriefRenderOptions, BriefRequest, DriftedAnchorReport,
    EmbedModelChangedWarning, GuardrailMutationOp, HybridQuery, KnowledgeStore, LocalShadowKey,
    NewEntry, OpenDecisionInput, ScoredEntry, SessionArchiveSummary, SqlCounter, SqlSnapshot,
    StoreSavepoint, SupersedeEntry, ValidationFindingSeverity, ValidationFindingState,
    classify_validation_finding_status, compare_timestamps_rfc3339, estimate_tokens,
    format_brief_entry, format_brief_entry_capped, format_brief_inline_title_for_entry,
    format_brief_provenance_tag, infer_and_apply_lens, is_global_entry_shadowed_by_keys,
    is_global_entry_shadowed_by_local, merge_scoped_hits, next_timestamp_after,
    next_timestamp_rfc3339, parse_json_value_rejecting_duplicate_keys, sanitize_brief_inline_field,
    sanitize_untrusted_brief_field, validate_validation_run_invariants,
};
pub use tasks::{
    ClaimConflict, FrontierSummary, LeaseConflict, LeaseFenceToken, NewTask, TransitionOptions,
    WorkstreamLease, same_owner_tree,
};
pub use types::*;
