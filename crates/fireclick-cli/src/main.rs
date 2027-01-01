#![cfg_attr(not(test), deny(clippy::expect_used, clippy::panic))]

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use fc_ai::{
    BGE_RERANKER_BASE_MODEL_ID, BGE_SMALL_MODEL_ID, is_bge_reranker_base_cached,
    is_bge_small_cached,
};
use fc_core::{
    BackendMode, FireclickHome, Layer, LlmMode, ProjectionFormat, ResolvedConfig, SecretSource,
    export_jsonl, parse_transcript_jsonl, store_secret_with_options,
};
use fireclick_cli::backend::{
    AnyBackend, BackendSelectionOverrides, ExecutionContext, SpaceAdapter, open_backend,
    remote_auth_status, run_remote_oauth_login, validate_and_normalize_remote_base_url,
};
use fireclick_cli::eval_replay::generate_field_replay_suite;
use fireclick_cli::hooks::{
    HookTarget, drain_remote_outbox_for_workspace, handle_hook, run_after_stop_worker_file,
};
use fireclick_cli::mcp::run_mcp_stdio_with_overrides;
use fireclick_cli::model_routing::{
    RouteContext, RouteRequest, RoutingAxis, RoutingRole, RoutingTask, available_summary_json,
    clear_provider_failure, cluster_variants_into_bands, filter_banded_candidates_by_provider,
    format_available_human, format_bands_table, format_route_human, load_cached_model_bands,
    load_or_refresh_model_bands, load_provider_health, provider_health_status_json,
    recommend_route_with_context, record_provider_failure,
};
use fireclick_cli::ops::{CallerOrigin, SkillOp, SkillOut};
use fireclick_cli::runtime::{
    AppRuntime, CliError, resolve_effective_cwd, resolve_model_cache_dir,
    resolve_reranker_cache_dir,
};
use fireclick_cli::secretary::{
    build_secretary_report, format_secretary_human, secretary_answer_decision,
};
use fireclick_cli::serve::{ServeArgs, run_serve_command};
use fireclick_cli::ui::{UiArgs, run_ui_command_with_overrides};
use fireclick_cli::update::{
    HostPaths, UpdateOptions, check_latest_release, parse_harness_list, render_update_human,
    run_update,
};
use serde_json::{Value, json};

#[derive(Debug, Parser)]
#[command(
    name = "fireclick",
    version,
    about = "Layered knowledge, task, and workflow engine for coding agents"
)]
struct Cli {
    /// Emit machine-readable version metadata and exit.
    #[arg(long)]
    version_json: bool,

    /// Override working directory used to resolve workspace and Git roots.
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,

    /// Format command output as JSON.
    #[arg(long, global = true)]
    json: bool,

    /// Execution backend adapter (`local` default or `remote` Streamable HTTP MCP).
    #[arg(long, global = true)]
    backend: Option<String>,

    /// Remote Streamable HTTP MCP endpoint URL (e.g. `https://memory.example.com/mcp`); implies `--backend remote` unless `--backend local` is passed.
    #[arg(long, global = true)]
    remote_url: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Inspect live machine capabilities, model caches, auth status, workspace paths, optional L2 field friction telemetry, and empty store pruning.
    Doctor {
        /// Mine redacted L2 `sessions.db` + `store.db` for field friction signals and candidate clean-room eval stubs.
        #[arg(long)]
        friction: bool,
        /// Maximum items per friction category when `--friction` is enabled.
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Losslessly remove 0-entry, 0-task, 0-vault, 0-session store directories and stale registry entries.
        #[arg(long)]
        prune_empty: bool,
        /// Preview empty store pruning without deleting any directories.
        #[arg(long)]
        dry_run: bool,
        /// Check GitHub Releases to verify whether the local binary is up to date (opt-in network probe).
        #[arg(long)]
        check_updates: bool,
    },

    /// Update the local fireclick binary, staged plugins, and installed coding harness plugins (defaults to all detected harnesses).
    Update(UpdateArgs),

    /// Show the constant-re-entry project frontier (Needs you, Stale, In progress, Ready, Blocked).
    Status {
        /// Optional workstream filter (`stream`) for multi-project peer isolation.
        #[arg(long)]
        stream: Option<String>,
        /// Include one-time bounded cold-start workspace orientation (`files`, `README.md`, `docs/plan.md`).
        #[arg(long)]
        orient: bool,
    },

    /// Render a compact, self-contained knowledge or role brief (`--role critic|worker|director`, `--lens code|security|skeptic|verifier|research`) ready to pipe into an external model or critic.
    Brief(KbBriefArgs),

    /// Validate relative Markdown links, fenced-code-safe GitHub `#heading-anchors` (with `-1` duplicates), symlinks, and stale prose task statuses.
    Validate,

    /// Triage multiple repositories/workstreams in <50ms (`Waiting on: you`, `Stalled >24h`, `Ready now`, `Blocked on external`).
    Portfolio {
        /// Optional parent directory to scan for Git / `.fireclick` repositories (depth <= 2).
        #[arg(long)]
        scan: Option<PathBuf>,
        /// Scan all non-isolated repositories registered in `~/.agents/fireclick/registry.json` without a filesystem walk.
        #[arg(long)]
        registry: bool,
        /// Hours since last update before an `in_progress` task is flagged as stalled.
        #[arg(long, default_value_t = 24)]
        stall_hours: u64,
        /// Probe optional `gh` issue/PR liveness for external GitHub blockers (graceful offline fallback).
        #[arg(long)]
        live: bool,
        /// Repeatable remote Streamable HTTP MCP endpoint URL(s) to sync into the multi-scope portfolio.
        #[arg(long = "remote")]
        remotes: Vec<String>,
    },

    /// Launch the interactive TUI inspector for L1 entries, task frontier DAG, and L2 sessions.
    Ui(UiArgs),

    /// Manage structured L1 knowledge entries (facts, decisions, and guardrail rules).
    #[command(subcommand)]
    Kb(KbCommand),

    /// Open, answer, reject, or list human architectural decisions.
    #[command(subcommand)]
    Decide(DecideCommand),

    /// Manage dependency-tracked project tasks and soft path claims.
    #[command(subcommand)]
    Task(TaskCommand),

    /// Search, read, list, or ingest redacted L2 archived sessions.
    #[command(subcommand)]
    Sessions(SessionsCommand),

    /// Execute the unified lifecycle hook router for a target coding harness.
    Hook {
        /// Harness target: claude-code, codex, grok, antigravity, or pi.
        target: String,
    },

    /// Start the layer-aware JSON-RPC 2.0 MCP server over stdio.
    Mcp,

    /// Start the remote Streamable HTTP (`/mcp`) and Space Adapter (`/v1/space`) OAuth 2.1 daemon.
    Serve(ServeArgs),

    /// Synchronize the workspace's configured projection (`jsonl` or `markdown`) with SQLite (bidirectional human-edit import + atomic export), or sync the global user store (`--scope user`).
    Sync {
        /// Scope to sync: `project` (default workspace projection) or `user` (`~/.agents/fireclick/stores/user` JSONL projection).
        #[arg(long, default_value = "project")]
        scope: String,
        /// Explicit JSONL file path for `--scope user` (overrides `user_projection_path` in `~/.agents/fireclick/config.toml`).
        #[arg(long)]
        file: Option<PathBuf>,
        /// Download local embedding model weights if missing while embedding newly imported entries.
        #[arg(long)]
        pull_models: bool,
    },

    /// Index, search, read, and manage workspace Markdown documents with human/agent ownership guards.
    #[command(subcommand)]
    Docs(DocsCommand),

    /// Search, index, list, and read skills from the local user/plugin/workspace skill catalog.
    Skills {
        #[command(subcommand)]
        command: SkillsCommands,
    },

    /// Import external memory exports (such as a Claude.ai account ZIP or memory prompt dump).
    #[command(subcommand)]
    Import(ImportCommand),

    /// Execute a batched L1/Tasks mutation transaction from JSON (--payload, --input-json, or stdin).
    Batch {
        /// JSON object containing entries, supersedes, decisions, tasks, and/or transitions arrays.
        #[arg(long, visible_aliases = ["input-json", "json-input"])]
        payload: Option<String>,
    },

    /// Execute TypeScript/JS against the capability-isolated in-process `fc` SDK (SQLite SAVEPOINT transactional).
    Code {
        /// Inline TypeScript/JS script (reads stdin when omitted).
        #[arg(long, short = 'e')]
        eval: Option<String>,
    },

    /// Run fast 0-output-token System-1 classification/decisions (`noul`, `choice`, `score`) over text or stdin.
    Classify(ClassifyArgs),

    /// Invoke a single MCP tool handler directly from CLI wrappers.
    #[command(hide = true)]
    McpCall {
        tool: String,
        #[arg(default_value = "{}")]
        args_json: String,
    },

    /// Execute a single sandboxed Code Mode script (internal subprocess runner for `fireclick serve`).
    #[command(hide = true, name = "internal-exec-code")]
    InternalExecCode {
        /// Caller origin (`agent` or `human_operator`).
        #[arg(long, default_value = "agent")]
        caller: String,
        /// Grant admin tier (non-remote-restricted workspace ops).
        #[arg(long)]
        admin: bool,
        /// Disable layer gating when authorized by the parent server.
        #[arg(long)]
        no_layer_gates: bool,
    },

    /// View, initialize, or update user/repository configuration.
    #[command(subcommand)]
    Config(ConfigCommand),

    /// Store, log in, or inspect provider and remote MCP credentials in OS Keychain / 0600 credentials store.
    #[command(subcommand)]
    Auth(AuthCommand),

    /// Download, inspect, or re-index local embedding models.
    #[command(subcommand)]
    Models(ModelsCommand),

    /// Always-up-to-date cross-project Secretary: view full-context `Needs you` decisions & live peers across all repos, or answer a decision directly.
    Secretary {
        /// Include quiet projects with zero open decisions, stale tasks, or live peers.
        #[arg(long)]
        all: bool,
        #[command(subcommand)]
        action: Option<SecretaryCommand>,
    },

    /// Evaluation utilities (including `fireclick eval replay` to synthesize clean-room regression items from redacted local friction telemetry).
    #[command(subcommand)]
    Eval(EvalCommand),

    /// Manage a Director and subscribed peer top-level agents across Rex tabs/panes and multi-agent harnesses.
    #[command(subcommand)]
    Fleet(FleetCommand),

    /// Detached background maintenance worker invoked by Stop hooks.
    Worker {
        /// Path to a pending Stop extraction job JSON file.
        #[arg(long)]
        after_stop: Option<PathBuf>,
        /// Workspace root whose durable SQLite `remote_l2_outbox` should be drained.
        #[arg(long)]
        drain_remote_outbox: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
struct ClassifyArgs {
    /// Inline input text to evaluate (reads stdin when both --input and --input-file are omitted).
    #[arg(long)]
    input: Option<String>,
    /// File path whose contents will be evaluated as the shared input context.
    #[arg(long)]
    input_file: Option<PathBuf>,
    /// Repeatable yes/no (`noul`) question (optional `id::Question` prefix).
    #[arg(short = 'y', long = "yes-no")]
    yes_no: Vec<String>,
    /// Repeatable multiple-choice (`choice`) question: `Question | key1=desc1, key2=desc2` (optional `id::` prefix).
    #[arg(long = "choice")]
    choice: Vec<String>,
    /// Repeatable ordered rubric (`score`) question: `Question | Level 0 | Level 1 | Level 2` (optional `id::` prefix).
    #[arg(long = "score")]
    score: Vec<String>,
    /// Full JSON map of typed questions (`noul`, `choice`, `score`; up to 1,000 per request).
    #[arg(long)]
    questions_json: Option<String>,
    /// Path to a JSON file containing a typed questions map.
    #[arg(long)]
    questions_file: Option<PathBuf>,
    /// Optional System-1 decision provider override (`auto`, `google`, `openrouter-jev`, `macos-fm`, `deterministic`).
    #[arg(long)]
    provider: Option<String>,
    /// Optional System-1 decision model override (e.g. `gemini-decision-2`, `typesafe/jev-1.14`).
    #[arg(long)]
    model: Option<String>,
}

#[derive(Debug, Subcommand)]
enum KbCommand {
    /// Record a durable L1 fact, decision, or rule.
    Record(KbRecordArgs),
    /// Fetch one or more L1 entries by exact ID (no fuzzy/FTS search).
    Get {
        /// One or more exact entry IDs to retrieve.
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Supersede an existing L1 entry with updated text and refreshed anchors.
    Supersede(KbSupersedeArgs),
    /// Mechanically update code anchors on an existing L1 entry (allowed on `human_decided`; preserves title, body, authority, and source_quote untouched).
    Reanchor(KbReanchorArgs),
    /// Withdraw an obsolete or erroneous entry.
    Withdraw { id: String },
    /// Search L1 entries via hybrid FTS5 + embeddings + optional System-1 reranking.
    Query(KbQueryArgs),
    /// Render a token-budgeted L0/L1 knowledge brief.
    Brief(KbBriefArgs),
    /// Check all code anchors and propagate staleness to downstream tasks.
    Check {
        /// Automatically verify drifted entries with DecisionEngine and refresh valid anchors.
        #[arg(long)]
        fix: bool,
    },
    /// Consolidate near-duplicate agent entries and flag contradictions (never modifies human_decided entries).
    Consolidate,
    /// Synchronize the workspace's configured projection (`jsonl` or `markdown`) with SQLite, or sync the global user store (`--scope user`).
    Sync {
        /// Scope to sync: `project` (default) or `user` (`~/.agents/fireclick/stores/user` JSONL projection).
        #[arg(long, default_value = "project")]
        scope: String,
        /// Explicit JSONL file path for `--scope user` (overrides `user_projection_path` in `~/.agents/fireclick/config.toml`).
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Export all entries and tasks to JSONL at `.fireclick/entries.jsonl` (or an explicit path).
    Export { path: Option<PathBuf> },
    /// Slice an `#anchor` section from a clean-room reference playbook (e.g. `empirical-analysis#false-zeros`).
    Ref {
        /// Reference doc slug or `<doc>#<anchor>` spec (`index` lists all reference docs & anchors).
        #[arg(default_value = "index")]
        spec: String,
        /// Optional explicit `#anchor` slug.
        #[arg(long)]
        anchor: Option<String>,
    },
}

#[derive(Debug, Args)]
struct KbRecordArgs {
    #[arg(long)]
    id: Option<String>,
    #[arg(long, default_value = "fact")]
    kind: String,
    #[arg(long)]
    title: String,
    #[arg(long, visible_alias = "content")]
    body: String,
    #[arg(long)]
    authority: Option<String>,
    #[arg(long)]
    confidence: Option<String>,
    #[arg(long)]
    rule_effect: Option<String>,
    #[arg(long)]
    freeze_paths: bool,
    #[arg(long)]
    release_when: Option<String>,
    #[arg(long)]
    source_quote: Option<String>,
    #[arg(long)]
    applies_to: Vec<String>,
    #[arg(long)]
    always_include: bool,
    #[arg(long)]
    scope: Option<String>,
    /// Optional sibling project slug or project_id to peek read-only (e.g. `cosmo`).
    #[arg(long)]
    project: Option<String>,
    #[arg(long = "tag", visible_alias = "tags")]
    tags: Vec<String>,
    #[arg(long = "anchor", visible_alias = "anchors")]
    anchors: Vec<String>,
    #[arg(long = "link", visible_alias = "links")]
    links: Vec<String>,
}

#[derive(Debug, Args)]
struct KbSupersedeArgs {
    id: String,
    #[arg(long)]
    new_id: Option<String>,
    #[arg(long)]
    title: String,
    #[arg(long, visible_alias = "content")]
    body: String,
    #[arg(long)]
    kind: Option<String>,
    #[arg(long)]
    authority: Option<String>,
    #[arg(long)]
    rule_effect: Option<String>,
    #[arg(long)]
    freeze_paths: Option<bool>,
    #[arg(long)]
    release_when: Option<String>,
    #[arg(long)]
    source_quote: Option<String>,
    #[arg(long)]
    applies_to: Vec<String>,
    #[arg(long)]
    always_include: Option<bool>,
    #[arg(long = "tag", visible_alias = "tags")]
    tags: Vec<String>,
    #[arg(long = "anchor", visible_alias = "anchors")]
    anchors: Vec<String>,
}

#[derive(Debug, Args)]
struct KbReanchorArgs {
    /// Entry ID whose anchors should be updated mechanically.
    id: String,
    /// One or more code anchors (`file:<relpath>` or `symbol:<relpath>#<Name>`).
    #[arg(long = "anchor", visible_alias = "anchors", required = true)]
    anchors: Vec<String>,
}

#[derive(Debug, Args)]
struct KbQueryArgs {
    /// Search query terms or natural-language question.
    query_pos: Option<String>,
    #[arg(long = "query", short = 'q')]
    query_flag: Option<String>,
    #[arg(long)]
    kind: Option<String>,
    #[arg(long)]
    scope: Option<String>,
    /// Optional sibling project slug or project_id to peek read-only (e.g. `cosmo`).
    #[arg(long)]
    project: Option<String>,
    #[arg(long = "tag", visible_alias = "tags")]
    tags: Vec<String>,
    #[arg(long = "file")]
    files: Vec<String>,
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long)]
    include_drifted: bool,
    #[arg(long)]
    rerank: bool,
    #[arg(long)]
    no_rerank: bool,
}

#[derive(Debug, Args)]
struct KbBriefArgs {
    #[arg(long, visible_alias = "prompt")]
    query: Option<String>,
    #[arg(long = "file")]
    files: Vec<String>,
    #[arg(long)]
    role: Option<String>,
    #[arg(long)]
    task_id: Option<String>,
    #[arg(long)]
    lens: Option<String>,
    #[arg(long, default_value_t = 1200)]
    max_tokens: usize,
}

#[derive(Debug, Subcommand)]
enum DecideCommand {
    /// Open a structured human decision record.
    Open(DecideOpenArgs),
    /// Record a human answer resolving an open decision.
    Answer(DecideAnswerArgs),
    /// Record a 5-kind structured rejection (`permanent`, `transient`, `owner_call`, `not_ours`, `already_fixed`).
    Reject(DecideRejectArgs),
    /// List active decision records.
    List {
        #[arg(long)]
        open_only: bool,
    },
}

#[derive(Debug, Args)]
struct DecideOpenArgs {
    #[arg(long)]
    id: Option<String>,
    #[arg(long, visible_alias = "question")]
    title: String,
    #[arg(long, visible_alias = "context", default_value = "")]
    body: String,
    #[arg(long, visible_alias = "recommendation")]
    recommended: Option<String>,
    #[arg(long = "option", visible_alias = "options")]
    options: Vec<String>,
    #[arg(long, visible_alias = "blocked-by")]
    requires: Vec<String>,
    #[arg(long)]
    pre_answer: Option<String>,
    #[arg(long)]
    uses: Vec<String>,
    #[arg(long)]
    source_quote: Option<String>,
    #[arg(long = "tag", visible_alias = "tags")]
    tags: Vec<String>,
    #[arg(long = "anchor", visible_alias = "anchors")]
    anchors: Vec<String>,
}

#[derive(Debug, Args)]
struct DecideAnswerArgs {
    id: String,
    #[arg(long, visible_aliases = ["choice", "body"])]
    answer: String,
    #[arg(long)]
    source_quote: Option<String>,
    #[arg(long)]
    authority: Option<String>,
}

#[derive(Debug, Args)]
struct DecideRejectArgs {
    #[arg(long)]
    id: Option<String>,
    #[arg(long)]
    title: String,
    #[arg(long, visible_alias = "reason", default_value = "")]
    body: String,
    #[arg(long, visible_alias = "kind", default_value = "permanent")]
    rejection_kind: String,
    #[arg(long)]
    retry_after_utc: Option<String>,
    #[arg(long)]
    source_quote: Option<String>,
    #[arg(long = "tag", visible_alias = "tags")]
    tags: Vec<String>,
    #[arg(long = "anchor", visible_alias = "anchors")]
    anchors: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum TaskCommand {
    /// Create or upsert a dependency-tracked task.
    #[command(visible_alias = "upsert")]
    Add(TaskAddArgs),
    /// List tasks in the workspace.
    List {
        #[arg(long)]
        status: Option<String>,
    },
    /// Show details of a single task.
    Show { id: String },
    /// Show focused task slice (status, dependencies, linked premises, and active Git worktrees/branches).
    Context { id: String },
    /// Compile self-contained zero-ceremony subagent worker or critic brief(s) (`all_ready` or task ID).
    Brief {
        #[arg(default_value = "all_ready")]
        id: String,
        #[arg(long)]
        stream: Option<String>,
        #[arg(long, default_value = "parent")]
        holder: String,
        #[arg(long)]
        lens: Option<String>,
    },
    /// Transition a task to `in_progress` (enforcing blocker and staleness gates).
    Start(TaskStartArgs),
    /// Transition a task to `blocked` (requires `--waiting-on`).
    Block(TaskBlockArgs),
    /// Record a verification note clearing upstream staleness on a task.
    Recheck {
        id: String,
        #[arg(long, visible_alias = "note")]
        recheck_note: String,
    },
    /// Transition a task to `done` (enforcing blocker, staleness, and verification gates).
    Done(TaskDoneArgs),
    /// Cancel a task.
    Cancel {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Soft-claim workspace file globs on a task.
    Claim(TaskClaimArgs),
    /// Manage ephemeral SQLite-only subtree/workstream leases (never exported to entries.jsonl).
    #[command(subcommand)]
    Lease(TaskLeaseCommand),
}

#[derive(Debug, Subcommand)]
enum TaskLeaseCommand {
    /// Acquire or renew an ephemeral SQLite subtree lease.
    Acquire {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        task_id: Option<String>,
        #[arg(long)]
        owner: String,
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long = "path", visible_aliases = ["claim-path", "glob"])]
        paths: Vec<String>,
        #[arg(long, default_value_t = 1800)]
        ttl_secs: u64,
    },
    /// Release an active SQLite subtree lease by lease_id or task_id.
    Release { id: String },
    /// List active non-expired SQLite subtree leases.
    List,
}

#[derive(Debug, Args)]
struct TaskAddArgs {
    #[arg(long)]
    id: Option<String>,
    #[arg(long)]
    title: Option<String>,
    #[arg(long, visible_aliases = ["spec", "description"])]
    body: Option<String>,
    #[arg(long)]
    done_when: Option<String>,
    #[arg(long)]
    owner: Option<String>,
    #[arg(long)]
    kind: Option<String>,
    #[arg(long)]
    stream: Option<String>,
    #[arg(long)]
    not_before_utc: Option<String>,
    #[arg(long, visible_alias = "blocked-by")]
    requires: Vec<String>,
    #[arg(long)]
    uses: Vec<String>,
    #[arg(long = "claim-path", visible_alias = "claim-paths")]
    claim_paths: Vec<String>,
    #[arg(long)]
    replace_links: bool,
    #[arg(long)]
    source_quote: Option<String>,
}

#[derive(Debug, Args)]
struct TaskStartArgs {
    id: String,
    #[arg(long)]
    owner: Option<String>,
    #[arg(long = "claim-path", visible_alias = "claim-paths")]
    claim_paths: Vec<String>,
    #[arg(long)]
    recheck_note: Option<String>,
    #[arg(long)]
    reason: Option<String>,
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct TaskBlockArgs {
    id: String,
    #[arg(long)]
    waiting_on: Option<String>,
    #[arg(long)]
    owner: Option<String>,
    #[arg(long)]
    reason: Option<String>,
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct TaskDoneArgs {
    id: String,
    #[arg(long)]
    verified_by: Option<String>,
    #[arg(long)]
    recheck_note: Option<String>,
    #[arg(long)]
    reason: Option<String>,
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct TaskClaimArgs {
    id: String,
    #[arg(long)]
    owner: Option<String>,
    #[arg(long = "claim-path", visible_aliases = ["claim-paths", "path"])]
    claim_paths: Vec<String>,
    /// Optional positional file globs to soft-claim.
    paths: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum SessionsCommand {
    /// List archived L2 sessions visible in this project.
    List {
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
        #[arg(long, default_value_t = 25)]
        limit: usize,
        #[arg(long)]
        access_scope: Option<String>,
    },
    /// Full-text search (or structured episode query with `--episodes`) across secret-redacted L2 session turns.
    Search {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        episodes: bool,
        #[arg(long)]
        unresolved_only: bool,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        sort_by: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        access_scope: Option<String>,
    },
    /// Read verbatim redacted turns from an archived L2 session.
    Read {
        session_id: String,
        #[arg(long, visible_alias = "from-turn", default_value_t = 0)]
        from_seq: usize,
        #[arg(long, visible_alias = "to-turn")]
        to_seq: Option<usize>,
        #[arg(long)]
        access_scope: Option<String>,
    },
    /// Ingest a JSONL transcript file into the L2 session archive.
    Ingest {
        transcript_path: PathBuf,
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long, default_value = "cli")]
        harness: String,
        #[arg(long)]
        title: Option<String>,
    },
    /// Bulk-ingest all `.jsonl` session transcripts in a directory tree into the local L2 session archive.
    IngestDir {
        dir_path: PathBuf,
        #[arg(long, default_value = "corpus")]
        harness: String,
    },
    /// Chronologically scan normalized L2 sessions for durable L1 facts, preferences, and decisions.
    Distill {
        #[arg(long)]
        harness: Option<String>,
        #[arg(long, default_value = "personal")]
        mode: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = 2)]
        min_turns: usize,
        #[arg(long)]
        rescan: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print resolved effective configuration.
    Show,
    /// Set a configuration key in user, repository, or repo-local `config.toml`.
    Set {
        key: String,
        value: String,
        /// Write to `.fireclick/config.toml` in the repository.
        #[arg(long)]
        repo: bool,
        /// Write to `.fireclick/config.local.toml` in the repository.
        #[arg(long)]
        local: bool,
        /// Write to user-level `~/.agents/fireclick/config.toml`.
        #[arg(long)]
        user: bool,
    },
    /// Initialize a starter configuration file.
    Init {
        #[arg(long)]
        repo: bool,
        #[arg(long)]
        layers: Option<String>,
        /// Projection format: `none`, `jsonl`, or `markdown`.
        #[arg(long)]
        projection: Option<String>,
        /// Projection output directory relative to workspace root (default `.fireclick`).
        #[arg(long)]
        projection_dir: Option<String>,
    },
    /// Explicitly trust the current repository's `backend.url` remote MCP endpoint in out-of-tree local storage.
    TrustRemote,
}

#[derive(Debug, Args)]
struct UpdateArgs {
    /// Target harness(es) to update (comma-separated or repeated: antigravity, claude, codex, grok, pi, or all). Defaults to all detected harnesses.
    #[arg(long = "harness", value_delimiter = ',')]
    harnesses: Vec<String>,
    /// Check remote release freshness and local harness installation health without modifying anything (exits 2 if update or repair is needed).
    #[arg(long)]
    check: bool,
    /// Only update the local `fireclick` binary (skip plugin bundle and harness reconciliation).
    #[arg(long)]
    binary_only: bool,
    /// Only update staged plugins and harnesses (skip binary installation).
    #[arg(long)]
    plugins_only: bool,
    /// Stage the binary and plugin bundle into `~/.agents/fireclick/{bin,plugins}` and recycle stale MCP processes without modifying harness config files (for fleet/dotfile managers).
    #[arg(long)]
    stage_only: bool,
    /// Install a specific release version tag (e.g. `v0.6.0` or `0.6.0`) instead of the latest GitHub Release.
    #[arg(long)]
    version: Option<String>,
    /// Install binary and plugins from a local source checkout instead of downloading from GitHub Releases.
    #[arg(long)]
    from_repo: Option<PathBuf>,
    /// Force re-installing binary, plugins, and target harnesses even if versions already match.
    #[arg(long)]
    force: bool,
    /// Preview actions without modifying files or running harness installers.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Subcommand)]
enum AuthCommand {
    /// Store a provider API key in OS Keychain (falling back to 0600 credentials file).
    Set {
        provider: String,
        /// Secret value (prefer piping via stdin to keep keys out of process argv).
        #[arg(long)]
        key: Option<String>,
        /// Skip OS Keychain and write directly to 0600 credentials file.
        #[arg(long)]
        file_only: bool,
    },
    /// Authenticate against a remote `fireclick serve` endpoint via OAuth 2.1 + PKCE loopback or static bearer token.
    Login {
        /// Remote endpoint URL (e.g. `https://fireclick.example.com`).
        #[arg(long)]
        remote: String,
        /// Optional static bearer token to store for this remote origin instead of interactive OAuth 2.1 login.
        #[arg(long)]
        bearer_token: Option<String>,
        /// Optional server-issued RFC 7591 enrollment token authorizing `space` scope during dynamic registration.
        #[arg(long, env = "FIRECLICK_SPACE_ENROLLMENT_TOKEN")]
        enrollment_token: Option<String>,
        /// Optional pre-provisioned confidential Space OAuth client ID.
        #[arg(long, env = "FIRECLICK_SPACE_OAUTH_CLIENT_ID")]
        client_id: Option<String>,
        /// Optional pre-provisioned confidential Space OAuth client secret.
        #[arg(long, env = "FIRECLICK_SPACE_OAUTH_CLIENT_SECRET")]
        client_secret: Option<String>,
        /// Skip OS Keychain and write directly to 0600 credentials file.
        #[arg(long)]
        file_only: bool,
    },
    /// Show configured credential sources and optional remote OAuth token health (never prints raw secret values).
    Status {
        /// Optional remote MCP URL to check token status for (defaults to configured `backend.url` if present).
        #[arg(long)]
        remote: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ModelsCommand {
    /// Download and cache local Candle embedding (`bge-small-en-v1.5`) or cross-encoder reranker (`bge-reranker-base`) weights.
    Pull {
        #[arg(long)]
        reranker: bool,
        #[arg(long)]
        all: bool,
    },
    /// Compute embeddings for all active entries using the configured embedder.
    Reindex,
    /// Show local model cache and index status.
    Status,
    /// Recommend an available, allowed `(cli, model, reasoning_effort)` for a role/task or `--prompt` using live Pareto bands.
    Route {
        /// Agent role: director, architect, executor, scout, critic, verifier, researcher, writer, autonomous (inferred automatically when `--prompt` is set).
        #[arg(long)]
        role: Option<String>,
        /// Optional task archetype: lookup, bugfix, refactor, architecture, concurrency, security, research, writing, overnight, extraction.
        #[arg(long)]
        task: Option<String>,
        /// Optional task prompt to classify with the System-1 DecisionEngine (`gemini-decision-2`) before Pareto selection.
        #[arg(long)]
        prompt: Option<String>,
        /// Optional file path containing a task prompt to classify with the System-1 DecisionEngine.
        #[arg(long)]
        prompt_file: Option<PathBuf>,
        /// Restrict recommendations to a specific installed CLI harness (e.g. `pi`, `claude`, `codex`, `grok`, `agy`).
        #[arg(long)]
        cli: Option<String>,
        /// Restrict recommendations to a specific upstream provider (e.g. `openrouter`, `google-ai-ultra`, `openai-codex`, `xai`).
        #[arg(long)]
        provider: Option<String>,
        /// Current active model ID (used to preserve family continuity or choose a disjoint alt family).
        #[arg(long)]
        current_model: Option<String>,
        /// Number of failed fix attempts so far (>=2 auto-triggers cross-family local-optima escape).
        #[arg(long, default_value_t = 0)]
        stuck_attempts: u32,
        /// Force a cross-family ("alt") model from a different provider/creator.
        #[arg(long, conflicts_with_all = ["same_family", "any_family"])]
        need_alt: bool,
        /// Force staying within the current model's family.
        #[arg(long, conflicts_with = "any_family")]
        same_family: bool,
        /// Rank across all allowed model families instead of restricting to the current model's family.
        #[arg(long, conflicts_with_all = ["same_family", "need_alt"])]
        any_family: bool,
        /// Optional active harness override (e.g. `antigravity`, `pi`, `claude-code`, `codex`, `grok`; auto-detected when omitted).
        #[arg(long)]
        harness: Option<String>,
        /// Force refreshing the 4-hour model-bands cache from live upstream sources.
        #[arg(long)]
        refresh: bool,
        /// Read only the local `model-bands.json` cache (zero network, zero subprocess discovery).
        #[arg(long, conflicts_with_all = ["refresh", "prompt", "prompt_file"])]
        cache_only: bool,
        /// Route over all user-allowed cached catalog models without requiring a matching local CLI binary (for multi-provider harnesses like Pi Roam that intersect against their own authenticated models).
        #[arg(long)]
        catalog_pool: bool,
        /// Require tool-calling support regardless of inferred role/task (used by tool-enabled coding harnesses such as Pi `/autoroute`).
        #[arg(long)]
        require_tools: bool,
    },
    /// Show dynamically clustered Pareto model bands (`band0-apex`, `band1-workhorse`, `band2-scout`, `band3-micro`).
    Bands {
        /// Evaluation axis: coding (default), general, autonomy, writing.
        #[arg(long, default_value = "coding")]
        axis: String,
        /// Filter table to a specific upstream provider (e.g. `openrouter`, `google-ai-ultra`, `openai-codex`).
        #[arg(long)]
        provider: Option<String>,
        /// Show all catalog models instead of filtering to locally available & user-allowed CLIs/models.
        #[arg(long)]
        all: bool,
        /// Maximum number of rows to print across active bands in human-readable table mode.
        #[arg(long, default_value_t = 40)]
        limit: usize,
        /// Force refreshing the 4-hour model-bands cache from live upstream sources.
        #[arg(long)]
        refresh: bool,
    },
    /// Show installed harness CLIs, discovered models, user `[model_routing]` allowlists, and cache freshness.
    Available {
        /// Force refreshing the 4-hour cache and re-probing installed CLIs.
        #[arg(long)]
        refresh: bool,
    },
    /// Force-refresh the 4-hour live model-bands cache (OpenRouter + Epoch AI + optional Artificial Analysis).
    Sync,
    /// Show active provider cooldowns from `~/.agents/fireclick/provider-health.json`.
    Health,
    /// Record an ephemeral provider failure cooldown (billing, subscription, quota, auth, error) so `models route` skips it.
    ReportFailure {
        /// Provider CLI name (`claude`, `codex`, `grok`, `pi`, `agy`, `opencode`).
        #[arg(long)]
        provider: String,
        /// Failure category: `subscription`, `billing`, `quota`, `rate_limit`, `auth`, or `error`.
        #[arg(long, default_value = "error")]
        reason: String,
        /// Optional cooldown duration override in seconds (defaults by reason: billing/auth=6h, quota=1h, error=15m).
        #[arg(long)]
        retry_after: Option<u64>,
        /// Optional short error summary.
        #[arg(long)]
        detail: Option<String>,
    },
    /// Clear a provider failure cooldown (or `all`) from `~/.agents/fireclick/provider-health.json`.
    ClearFailure {
        /// Provider CLI name or `all`.
        provider: String,
    },
}

#[derive(Debug, Subcommand)]
enum FleetCommand {
    /// Register or heartbeat a running Director or top-level peer orchestrator in `~/.agents/fireclick/fleet.db`.
    Register {
        #[arg(long)]
        peer_id: String,
        #[arg(long, default_value = "orchestrator")]
        role: String,
        #[arg(long, default_value = "pi")]
        harness: String,
        #[arg(long, default_value = "")]
        model: String,
        #[arg(long, default_value = "")]
        effort: String,
        #[arg(long)]
        rex_block: Option<String>,
        #[arg(long)]
        rex_window: Option<String>,
        #[arg(long, default_value = "director")]
        director: String,
        #[arg(long, default_value = "idle")]
        status: String,
        #[arg(long, default_value = "")]
        summary: String,
    },
    /// Spawn a right-sized top-level orchestrator (auto-routed via `--prompt`) in a Rex tab/split or peer registry.
    Spawn {
        /// Human-friendly peer name (e.g. `auth-refactor`, `sec-audit`).
        #[arg(long)]
        name: String,
        /// Initial goal/instructions for the spawned orchestrator (used for System-1 model routing too).
        #[arg(long)]
        prompt: String,
        /// Role hint: orchestrator (default), director, executor, critic, scout, researcher, writer, autonomous.
        #[arg(long, default_value = "orchestrator")]
        role: String,
        /// Target harness CLI: auto (default -> pi if installed), pi, claude, codex, grok, opencode.
        #[arg(long, default_value = "auto")]
        harness: String,
        /// Optional explicit model override (bypasses dynamic routing when provided).
        #[arg(long)]
        model: Option<String>,
        /// Optional explicit reasoning effort / thinking level override.
        #[arg(long)]
        effort: Option<String>,
        /// Create an isolated sibling Git worktree (`fleet/<name>`) before launching.
        #[arg(long)]
        worktree: bool,
        /// Launch in a Rex split (`right`, `left`, `above`, `below`) instead of a new Rex tab.
        #[arg(long)]
        split: Option<String>,
        /// Focus the new Rex tab/pane immediately (default false to preserve Director focus).
        #[arg(long)]
        focus: bool,
        /// Director peer ID to report status back to (defaults to `FIRECLICK_PEER_ID` or `director`).
        #[arg(long)]
        director: Option<String>,
        /// Current Director model (used for family continuity or cross-family alt selection).
        #[arg(long)]
        current_model: Option<String>,
        /// Force cross-family alt model (e.g. for adversarial Critic / security audit).
        #[arg(long, conflicts_with = "same_family")]
        need_alt: bool,
        /// Force staying in the current model family.
        #[arg(long)]
        same_family: bool,
        /// Register and return launch argv without creating a worktree or Rex pane.
        #[arg(long)]
        dry_run: bool,
        /// Register only without invoking Rex (for non-Rex harnesses).
        #[arg(long)]
        no_rex: bool,
    },
    /// List active (or all) fleet peers, their models, Rex blocks, and latest summaries.
    List {
        /// Include retired/killed peers.
        #[arg(long)]
        all: bool,
    },
    /// Inspect a peer's metadata, recent messages, and optional live Rex terminal output.
    Inspect {
        /// Peer name / ID.
        peer: String,
        /// Capture the tail of the peer's live Rex pane output.
        #[arg(long)]
        capture: bool,
        /// Maximum captured terminal lines (default 60).
        #[arg(long, default_value_t = 60)]
        lines: usize,
    },
    /// Send a steer/assign/chat message to a peer (SDK steer in Pi; PTY send in non-Pi Rex panes).
    Send {
        /// Target peer name / ID (or `*` to broadcast).
        #[arg(long)]
        to: String,
        /// Sender peer ID (defaults to `FIRECLICK_PEER_ID` or `director`).
        #[arg(long)]
        from: Option<String>,
        /// Message kind: steer (default), assign, chat.
        #[arg(long, default_value = "steer")]
        kind: String,
        /// Force raw Rex PTY typing even for Pi peers.
        #[arg(long)]
        pty: bool,
        /// Message text.
        message: String,
    },
    /// Publish a turn-end status summary or `waiting_user` escalation back to the Director.
    Report {
        /// Reporting peer ID (defaults to `FIRECLICK_PEER_ID`).
        #[arg(long)]
        peer: Option<String>,
        /// Status: working, idle, waiting_user, done.
        #[arg(long, default_value = "idle")]
        status: String,
        /// Concise status summary or `Needs you` question.
        #[arg(long)]
        summary: String,
        /// Flag that this peer is blocked waiting on user/Director input.
        #[arg(long)]
        needs_user: bool,
        /// Optional updated active model ID.
        #[arg(long)]
        model: Option<String>,
        /// Optional updated thinking/effort level.
        #[arg(long)]
        effort: Option<String>,
    },
    /// Poll unseen fleet messages/events for a Director or managed peer (with persistent SQLite cursor).
    Poll {
        /// Subscriber peer ID (defaults to `FIRECLICK_PEER_ID` or `director`).
        #[arg(long, alias = "for")]
        subscriber: Option<String>,
        /// Subscribe as Director (receives all peer status/needs_user/done/spawn/killed events).
        #[arg(long)]
        director: bool,
        /// Explicit sequence cursor override.
        #[arg(long)]
        since: Option<i64>,
        /// Advance the subscriber's persistent cursor after returning events.
        #[arg(long)]
        mark_read: bool,
    },
    /// Gracefully shut down and retire a peer orchestrator (closes Rex block + optional worktree cleanup).
    Kill {
        /// Peer name / ID to terminate.
        peer: String,
        /// Closure reason recorded in fleet history.
        #[arg(long, default_value = "Retired by director")]
        reason: String,
        /// Also remove the peer's isolated Git worktree if one was created.
        #[arg(long)]
        remove_worktree: bool,
    },
}

#[derive(Debug, Subcommand)]
enum DocsCommand {
    /// Non-destructively index Markdown documents in the workspace into SQLite FTS5 + BGE embeddings.
    Index {
        #[arg(long)]
        sync_projection: bool,
        #[arg(long)]
        pull_models: bool,
    },
    /// Hybrid FTS5 + BGE semantic search across workspace Markdown documents and L1 memories.
    Search {
        query: String,
        #[arg(long)]
        folder: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        docs_only: bool,
    },
    /// Read a workspace Markdown document (or a single heading section) with resolved outgoing links and backlinks.
    Read {
        path: String,
        #[arg(long)]
        heading: Option<String>,
        #[arg(long)]
        max_chars: Option<usize>,
    },
    /// Write or append a note inside the configured inbox folder (human-owned folders and managed projection dirs are hard-blocked).
    Inbox {
        title: String,
        #[arg(long)]
        content: String,
        #[arg(long)]
        append: bool,
    },
    /// Show indexed document file, chunk, embedding, and folder counts.
    Stats,
}

#[derive(Debug, Subcommand)]
enum SkillsCommands {
    /// Hybrid FTS5 + semantic search over the local skill catalog (user catalog, plugins, and workspace skills).
    Search {
        /// Natural-language or keyword query.
        query: String,
        /// Maximum number of skill hits to return.
        #[arg(long, default_value_t = 8)]
        limit: usize,
    },
    /// Synchronize trusted skill directories and compute any missing local embeddings in `skills.db`.
    Index,
    /// List available skills across trusted catalog directories, installed plugins, and workspace `.agents/skills`.
    List,
    /// Read a skill's `SKILL.md` (or a specific `#section` heading) and list its sibling `references/` files.
    Read {
        /// Skill name (directory or frontmatter name).
        name: String,
        /// Optional Markdown `#heading-anchor` section to slice.
        #[arg(long)]
        section: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ImportCommand {
    /// Import a Claude.ai account export `.zip`, extracted directory, or verbatim memory Markdown dump.
    Claude {
        path: PathBuf,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        export_project_docs: bool,
    },
    /// Normalize and import a local directory of `.jsonl` session logs into L2 `sessions.db`.
    ClaudeLocal {
        path: PathBuf,
        #[arg(long, default_value = "claude-local")]
        harness: String,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
enum SecretaryCommand {
    /// Answer an open decision inside a registered project directly from the cross-project Secretary.
    Answer {
        /// Registered project slug or project ID.
        project: String,
        /// Open decision ID to resolve.
        decision_id: String,
        /// Verbatim human decision answer.
        #[arg(long)]
        answer: String,
    },
}

#[derive(Debug, Subcommand)]
enum EvalCommand {
    /// Generate clean-room, runnable regression eval fixtures from redacted local `doctor --friction` telemetry.
    Replay {
        /// Output directory for generated eval items (defaults to `./evals/items-field-replay`).
        #[arg(long, default_value = "evals/items-field-replay")]
        out: PathBuf,
        /// Maximum friction items to synthesize (default 5).
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },
}

fn main() -> ExitCode {
    fc_ai::ensure_rustls_pq_provider();
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let code = if e.use_stderr() { 2 } else { 0 };
            let _ = e.print();
            return ExitCode::from(code);
        }
    };

    if cli.version_json {
        println!(
            "{}",
            json!({
                "name": "fireclick",
                "version": env!("CARGO_PKG_VERSION"),
            })
        );
        return ExitCode::SUCCESS;
    }

    let Some(command) = cli.command else {
        println!(
            "fireclick {} — run `fireclick --help` or `fireclick doctor`.",
            env!("CARGO_PKG_VERSION")
        );
        return ExitCode::SUCCESS;
    };

    let parsed_mode = match cli.backend.as_deref() {
        Some(raw) => {
            if let Some(m) = BackendMode::parse(raw) {
                Some(m)
            } else {
                let err = CliError::Usage(format!(
                    "invalid `--backend` value '{raw}' (expected 'local' or 'remote')"
                ));
                if cli.json {
                    eprintln!("{}", json!({ "error": err.to_string(), "isError": true }));
                } else {
                    eprintln!("error: {err}");
                }
                return ExitCode::from(2);
            }
        }
        None => None,
    };

    let overrides = BackendSelectionOverrides {
        mode: parsed_mode,
        remote_url: cli.remote_url,
    };

    if let Commands::Update(update_args) = command {
        if let Err(err) = ensure_not_forced_remote("update", &overrides) {
            if cli.json {
                eprintln!("{}", json!({ "error": err.to_string(), "isError": true }));
            } else {
                eprintln!("error: {err}");
            }
            return ExitCode::from(u8::try_from(err.exit_code()).unwrap_or(2));
        }
        return run_update_cli(update_args, cli.json);
    }

    match run_command(command, cli.cwd.as_deref(), &overrides, cli.json) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if cli.json {
                eprintln!("{}", json!({ "error": err.to_string(), "isError": true }));
            } else {
                eprintln!("error: {err}");
            }
            ExitCode::from(u8::try_from(err.exit_code()).unwrap_or(1))
        }
    }
}

fn run_update_cli(args: UpdateArgs, as_json: bool) -> ExitCode {
    let result = (|| -> Result<ExitCode, CliError> {
        if args.stage_only && !args.harnesses.is_empty() {
            return Err(CliError::Usage(
                "cannot pass both `--stage-only` and `--harness` (`--stage-only` skips harness reconciliation)".into(),
            ));
        }
        let paths = HostPaths::resolve()?;
        let harnesses = parse_harness_list(&args.harnesses)?;
        let opts = UpdateOptions {
            harnesses,
            check_only: args.check,
            binary_only: args.binary_only,
            plugins_only: args.plugins_only,
            stage_only: args.stage_only,
            version: args.version,
            from_repo: args.from_repo,
            force: args.force,
            dry_run: args.dry_run,
            api_url: None,
            release_base_url: None,
        };
        let report = run_update(&paths, &opts)?;
        if as_json {
            print_json(&serde_json::to_value(&report)?)?;
        } else {
            print!("{}", render_update_human(&report));
        }
        if args.check && !report.health.all_ok {
            return Ok(ExitCode::from(2));
        }
        if report.actions.iter().any(|a| a.status == "failed")
            || (!args.dry_run && args.stage_only && !report.health.all_ok)
        {
            return Ok(ExitCode::from(1));
        }
        Ok(ExitCode::SUCCESS)
    })();

    match result {
        Ok(code) => code,
        Err(err) => {
            if as_json {
                eprintln!("{}", json!({ "error": err.to_string(), "isError": true }));
            } else {
                eprintln!("error: {err}");
            }
            ExitCode::from(u8::try_from(err.exit_code()).unwrap_or(1))
        }
    }
}

fn ensure_not_forced_remote(
    cmd_label: &str,
    overrides: &BackendSelectionOverrides,
) -> Result<(), CliError> {
    if overrides.mode == Some(BackendMode::Remote)
        || (overrides.mode.is_none() && overrides.remote_url.is_some())
    {
        return Err(CliError::Usage(format!(
            "`fireclick {cmd_label}` is host-bound (operates on local filesystem / Git working tree) and cannot run with `--backend remote`."
        )));
    }
    Ok(())
}

fn ensure_local_backend(
    cmd_label: &str,
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
) -> Result<(), CliError> {
    ensure_not_forced_remote(cmd_label, overrides)?;
    if overrides.mode == Some(BackendMode::Local) {
        return Ok(());
    }
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    if let Ok(home) = FireclickHome::resolve()
        && let Ok(cfg) = ResolvedConfig::load_for_home(&cwd, &home, &|k| std::env::var(k).ok())
        && cfg.backend.mode == BackendMode::Remote
    {
        return Err(CliError::Usage(format!(
            "`fireclick {cmd_label}` is local-only and cannot run against remote-mounted workspace '{}' ({}); pass `--backend local` only if you explicitly intend to inspect local files.",
            cfg.workspace.workspace_root.display(),
            cfg.backend.url.as_deref().unwrap_or("<remote>")
        )));
    }
    Ok(())
}

fn execute_and_present(
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
    as_json: bool,
    op: SkillOp,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let mut backend = open_backend(&cwd, overrides, Duration::from_secs(15))?;
    let ctx = ExecutionContext::detect_cli();
    let out = backend.execute(&ctx, op)?;
    present_skill_out(&out, as_json)
}

fn present_skill_out(out: &SkillOut, as_json: bool) -> Result<(), CliError> {
    if as_json {
        print_json(out.as_json())?;
    } else {
        print!("{}", out.render_human());
    }
    Ok(())
}

fn run_sync_command(
    raw_scope: &str,
    explicit_file: Option<&Path>,
    pull_models: bool,
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
    as_json: bool,
) -> Result<(), CliError> {
    match raw_scope.trim().to_ascii_lowercase().as_str() {
        "project" => {
            if explicit_file.is_some() {
                return Err(CliError::Usage(
                    "`--file` is only supported with `--scope user`".into(),
                ));
            }
            execute_and_present(
                explicit_cwd,
                overrides,
                as_json,
                SkillOp::Sync { pull_models },
            )
        }
        "user" | "global" => {
            ensure_local_backend("sync --scope user", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let resolved_file = match explicit_file {
                Some(p) => {
                    let s = p.to_string_lossy();
                    if s.starts_with("~/") || s.starts_with("~\\") {
                        Some(fc_core::expand_trusted_user_file_path(&s, &|k| {
                            std::env::var(k).ok()
                        })?)
                    } else if p.is_absolute() {
                        Some(p.to_path_buf())
                    } else {
                        Some(cwd.join(p))
                    }
                }
                None => None,
            };
            let mut rt = AppRuntime::open(&cwd)?;
            let val = rt.sync_user_projection_command(resolved_file.as_deref(), pull_models)?;
            if as_json {
                print_json(&val)?;
            } else {
                let path = val
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("<unknown>");
                let imported = val
                    .pointer("/imported/entries_upserted")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let exported = val
                    .pointer("/exported/entries_written")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let file_changed = val
                    .get("file_changed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                println!(
                    "Synced global user store with {path} (imported {imported}, exported {exported}, file_changed={file_changed})"
                );
            }
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "invalid --scope '{other}' (expected 'project' or 'user')"
        ))),
    }
}

fn run_command(
    cmd: Commands,
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
    as_json: bool,
) -> Result<(), CliError> {
    match cmd {
        Commands::Hook { target } => {
            let parsed = HookTarget::parse(&target).ok_or_else(|| {
                CliError::Usage(format!(
                    "unknown hook target '{target}' (expected claude-code, codex, grok, antigravity, or pi)"
                ))
            })?;
            if let Some(stdout_str) = handle_hook(parsed, explicit_cwd)?
                && !stdout_str.is_empty()
            {
                println!("{stdout_str}");
            }
            Ok(())
        }
        Commands::Mcp => run_mcp_stdio_with_overrides(explicit_cwd, overrides),
        Commands::Serve(serve_args) => run_serve_command(explicit_cwd, &serve_args),
        Commands::Sync {
            scope,
            file,
            pull_models,
        } => run_sync_command(
            &scope,
            file.as_deref(),
            pull_models,
            explicit_cwd,
            overrides,
            as_json,
        ),
        Commands::Docs(docs_cmd) => run_docs_command(docs_cmd, explicit_cwd, overrides, as_json),
        Commands::Skills { command } => {
            ensure_local_backend("skills", explicit_cwd, overrides)?;
            run_skills_command(command, explicit_cwd, as_json)
        }
        Commands::Import(import_cmd) => {
            ensure_local_backend("import", explicit_cwd, overrides)?;
            run_import_command(import_cmd, explicit_cwd, as_json)
        }
        Commands::Batch { payload } => {
            let raw = if let Some(p) = payload {
                p
            } else {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf
            };
            let parsed = parse_batch_json_payload(&raw)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let mut backend = open_backend(&cwd, overrides, Duration::from_secs(15))?;
            let out = backend.execute(
                &ExecutionContext::detect_cli(),
                SkillOp::Batch { payload: parsed },
            )?;
            print_json(out.as_json())
        }
        Commands::Code { eval } => {
            let raw = if let Some(s) = eval {
                s
            } else {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf
            };
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let mut backend = open_backend(&cwd, overrides, Duration::from_secs(15))?;
            let out = match backend {
                AnyBackend::Local(ref mut lb) => {
                    lb.execute(&ExecutionContext::detect_cli(), SkillOp::Code { code: raw })?
                }
                AnyBackend::Remote(ref mut rb) => {
                    rb.execute(&ExecutionContext::detect_cli(), SkillOp::Code { code: raw })?
                }
            };
            print_json(out.as_json())
        }
        Commands::Classify(args) => run_classify_command(args, explicit_cwd, as_json),
        Commands::McpCall { tool, args_json } => {
            let parsed = parse_mcp_call_json_args(&args_json)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let op = SkillOp::from_mcp_call(&tool, &parsed)?
                .ok_or_else(|| CliError::Usage(format!("unknown MCP tool '{tool}'")))?;
            let mut backend = open_backend(&cwd, overrides, Duration::from_secs(15))?;
            let out = backend.execute(&ExecutionContext::agent(), op)?;
            print_json(out.as_json())
        }
        Commands::InternalExecCode {
            caller,
            admin,
            no_layer_gates,
        } => {
            let max_bytes = fireclick_cli::code_mode::MAX_SCRIPT_BYTES;
            let mut buf = Vec::new();
            std::io::stdin()
                .take(max_bytes as u64 + 1)
                .read_to_end(&mut buf)?;
            if buf.len() > max_bytes {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "ok": false,
                        "error": format!("[fc_code_limit] Script size exceeds {max_bytes} byte limit")
                    }))?
                );
                return Ok(());
            }
            let code = match String::from_utf8(buf) {
                Ok(s) => s,
                Err(e) => {
                    println!(
                        "{}",
                        serde_json::to_string(&json!({
                            "ok": false,
                            "error": format!("[fc_code_limit] Script input is not valid UTF-8: {e}")
                        }))?
                    );
                    return Ok(());
                }
            };
            let timeout = fireclick_cli::code_mode::effective_exec_timeout(!admin);
            let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                if matches!(
                    done_rx.recv_timeout(timeout),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    std::process::exit(124);
                }
            });
            let in_coding_harness = [
                "CLAUDECODE",
                "CLAUDE_CODE_SESSION_ID",
                "CODEX_SANDBOX",
                "CODEX_THREAD_ID",
                "GROK_SESSION_ID",
                "ANTIGRAVITY_CONVERSATION_ID",
                "PI_SESSION_ID",
                "FIRECLICK_HARNESS",
            ]
            .iter()
            .any(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()));
            if in_coding_harness && (admin || matches!(caller.trim(), "human_operator" | "human")) {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "ok": false,
                        "error": "[fc_security] `internal-exec-code` cannot escalate to `--admin` or `--caller human` inside an agent harness."
                    }))?
                );
                return Ok(());
            }
            let parsed_caller = match caller.trim() {
                "human_operator" | "human" => CallerOrigin::HumanOperator,
                _ => CallerOrigin::Agent,
            };
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let resp = (|| -> Result<Value, CliError> {
                let mut rt = AppRuntime::open(&cwd)?;
                let exec_ctx = ExecutionContext::space_rpc(admin, parsed_caller, !no_layer_gates);
                let val = fireclick_cli::code_mode::execute_code_mode_with_ctx(
                    &mut rt, &exec_ctx, &code,
                )?;
                Ok(json!({ "ok": true, "out": SkillOut::Code(val) }))
            })();
            drop(done_tx);
            match resp {
                Ok(payload) => println!("{}", serde_json::to_string(&payload)?),
                Err(err) => println!(
                    "{}",
                    serde_json::to_string(&json!({ "ok": false, "error": err.to_string() }))?
                ),
            }
            Ok(())
        }
        Commands::Secretary { all, action } => {
            ensure_not_forced_remote("secretary", overrides)?;
            let home = FireclickHome::resolve()?;
            match action {
                None => {
                    let rep = build_secretary_report(&home, all)?;
                    if as_json {
                        print_json(&serde_json::to_value(&rep)?)
                    } else {
                        print!("{}", format_secretary_human(&rep));
                        Ok(())
                    }
                }
                Some(SecretaryCommand::Answer {
                    project,
                    decision_id,
                    answer,
                }) => {
                    let res = secretary_answer_decision(&home, &project, &decision_id, &answer)?;
                    if as_json {
                        print_json(&res)
                    } else {
                        println!(
                            "Resolved decision '{decision_id}' in project '{project}': {answer}"
                        );
                        Ok(())
                    }
                }
            }
        }
        Commands::Eval(eval_cmd) => {
            ensure_local_backend("eval", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let mut rt = AppRuntime::open(&cwd)?;
            match eval_cmd {
                EvalCommand::Replay { out, limit } => {
                    let rep = generate_field_replay_suite(&mut rt, &out, limit)?;
                    if as_json {
                        print_json(&serde_json::to_value(&rep)?)
                    } else {
                        println!(
                            "Generated {} clean-room field replay eval item(s) under {}",
                            rep.generated_count, rep.out_dir
                        );
                        for it in &rep.items {
                            println!("  - {} [{}]: {}", it.slug, it.category, it.rationale);
                        }
                        Ok(())
                    }
                }
            }
        }
        Commands::Worker {
            after_stop,
            drain_remote_outbox,
        } => {
            if let Some(ws_dir) = drain_remote_outbox {
                drain_remote_outbox_for_workspace(&ws_dir)
            } else if let Some(job_path) = after_stop {
                run_after_stop_worker_file(&job_path)
            } else {
                Err(CliError::Usage(
                    "fireclick worker requires --after-stop <path> or --drain-remote-outbox <dir>"
                        .into(),
                ))
            }
        }
        Commands::Doctor {
            friction,
            limit,
            prune_empty,
            dry_run,
            check_updates,
        } => {
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let mut backend = open_backend(&cwd, overrides, Duration::from_secs(15))?;
            let ctx = ExecutionContext::detect_cli();
            let mut out = backend.execute(
                &ctx,
                SkillOp::Doctor {
                    friction,
                    limit,
                    prune_empty,
                    dry_run,
                },
            )?;
            if check_updates && let SkillOut::Doctor(ref mut doc) = out {
                let current_ver = doc
                    .get("install_health")
                    .and_then(|ih| ih.get("installed_binary_version"))
                    .and_then(Value::as_str)
                    .or_else(|| doc.get("version").and_then(Value::as_str))
                    .unwrap_or(env!("CARGO_PKG_VERSION"))
                    .to_string();
                let rem = check_latest_release(&current_ver, None);
                if let Some(ih) = doc.get_mut("install_health").and_then(Value::as_object_mut) {
                    let remote_ok = !rem.update_available;
                    if let Ok(rem_val) = serde_json::to_value(&rem) {
                        ih.insert("remote".to_string(), rem_val);
                    }
                    if !remote_ok {
                        ih.insert("all_ok".to_string(), Value::Bool(false));
                    }
                }
            }
            present_skill_out(&out, as_json)
        }
        Commands::Update(_) => unreachable!("handled directly in main"),
        Commands::Status { stream, orient } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::Status {
                stream,
                orient,
                task_id: None,
                mode: None,
                scan_dir: None,
                stall_hours: None,
                live: false,
                all: false,
                fix: false,
                session_id: None,
                remotes: Vec::new(),
            },
        ),
        Commands::Brief(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::KbBrief {
                query: args.query.unwrap_or_default(),
                files: args.files,
                role: args.role,
                task_id: args.task_id,
                lens: args.lens,
                max_tokens: args.max_tokens,
                stream: None,
                holder: None,
                audience: None,
            },
        ),
        Commands::Validate => {
            ensure_local_backend("validate", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let rt = AppRuntime::open(&cwd)?;
            let rep = fireclick_cli::portfolio::validate_workspace_docs(&rt)?;
            if as_json {
                print_json(&fireclick_cli::portfolio::validation_report_to_json(&rep))?;
            } else {
                println!(
                    "{}",
                    fireclick_cli::portfolio::format_validation_human(&rep)
                );
            }
            if !rep.ok {
                return Err(CliError::Usage(format!(
                    "validation found {} issue(s)",
                    rep.issue_count
                )));
            }
            Ok(())
        }
        Commands::Portfolio {
            scan,
            registry,
            stall_hours,
            live,
            remotes,
        } => {
            let effective_scan = if registry && scan.is_none() {
                Some(PathBuf::from("registry"))
            } else {
                scan
            };
            if effective_scan.is_some() {
                ensure_not_forced_remote("portfolio --scan", overrides)?;
            }
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let rep = fireclick_cli::portfolio::build_portfolio_report_with_remotes(
                &cwd,
                effective_scan.as_deref(),
                stall_hours,
                live,
                &remotes,
            )?;
            if as_json {
                print_json(&fireclick_cli::portfolio::portfolio_report_to_json(&rep))?;
            } else {
                println!("{}", fireclick_cli::portfolio::format_portfolio_human(&rep));
            }
            Ok(())
        }
        Commands::Ui(ui_args) => {
            run_ui_command_with_overrides(ui_args, explicit_cwd, overrides, as_json)
        }
        Commands::Kb(kb_cmd) => run_kb_command(kb_cmd, explicit_cwd, overrides, as_json),
        Commands::Decide(dec_cmd) => run_decide_command(dec_cmd, explicit_cwd, overrides, as_json),
        Commands::Task(task_cmd) => run_task_command(task_cmd, explicit_cwd, overrides, as_json),
        Commands::Sessions(sess_cmd) => {
            run_sessions_command(sess_cmd, explicit_cwd, overrides, as_json)
        }
        Commands::Config(cfg_cmd) => run_config_command(cfg_cmd, explicit_cwd, as_json),
        Commands::Auth(auth_cmd) => run_auth_command(auth_cmd, explicit_cwd, as_json),
        Commands::Models(mod_cmd) => {
            ensure_not_forced_remote("models", overrides)?;
            run_models_command(mod_cmd, explicit_cwd, as_json)
        }
        Commands::Fleet(fleet_cmd) => {
            ensure_not_forced_remote("fleet", overrides)?;
            run_fleet_command(fleet_cmd, explicit_cwd, as_json)
        }
    }
}

fn run_kb_command(
    cmd: KbCommand,
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
    as_json: bool,
) -> Result<(), CliError> {
    match cmd {
        KbCommand::Record(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::KbRecord {
                id: args.id,
                kind: args.kind,
                title: args.title,
                body: args.body,
                authority: args.authority,
                confidence: args.confidence,
                rule_effect: args.rule_effect,
                freeze_paths: args.freeze_paths,
                release_when: args.release_when,
                source_quote: args.source_quote,
                applies_to: expand_csv_items(&args.applies_to),
                always_include: args.always_include,
                scope: args.scope,
                tags: expand_csv_items(&args.tags),
                anchors: expand_csv_items(&args.anchors),
                links: expand_csv_items(&args.links),
            },
        ),
        KbCommand::Get { ids } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::KbGet {
                ids: expand_csv_items(&ids),
            },
        ),
        KbCommand::Supersede(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::KbSupersede {
                id: args.id,
                new_id: args.new_id,
                title: args.title,
                body: args.body,
                kind: args.kind,
                authority: args.authority,
                rule_effect: args.rule_effect,
                freeze_paths: args.freeze_paths,
                release_when: args.release_when,
                source_quote: args.source_quote,
                applies_to: expand_csv_items(&args.applies_to),
                always_include: args.always_include,
                tags: expand_csv_items(&args.tags),
                anchors: expand_csv_items(&args.anchors),
            },
        ),
        KbCommand::Reanchor(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::KbReanchor {
                id: args.id,
                anchors: expand_csv_items(&args.anchors),
            },
        ),
        KbCommand::Withdraw { id } => {
            execute_and_present(explicit_cwd, overrides, as_json, SkillOp::KbWithdraw { id })
        }
        KbCommand::Query(args) => {
            let rerank = if args.rerank {
                Some(true)
            } else if args.no_rerank {
                Some(false)
            } else {
                None
            };
            execute_and_present(
                explicit_cwd,
                overrides,
                as_json,
                SkillOp::KbQuery {
                    query: args.query_pos.or(args.query_flag).unwrap_or_default(),
                    mode: None,
                    anchor: None,
                    kind: args.kind,
                    scope: args.scope,
                    project: args.project,
                    tags: expand_csv_items(&args.tags),
                    files: args.files,
                    limit: args.limit,
                    include_drifted: args.include_drifted,
                    rerank,
                },
            )
        }
        KbCommand::Brief(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::KbBrief {
                query: args.query.unwrap_or_default(),
                files: args.files,
                role: args.role,
                task_id: args.task_id,
                lens: args.lens,
                max_tokens: args.max_tokens,
                stream: None,
                holder: None,
                audience: None,
            },
        ),
        KbCommand::Ref { spec, anchor } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::KbRef { spec, anchor },
        ),
        KbCommand::Check { fix } => {
            execute_and_present(explicit_cwd, overrides, as_json, SkillOp::KbCheck { fix })
        }
        KbCommand::Consolidate => {
            ensure_local_backend("kb consolidate", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let mut rt = AppRuntime::open(&cwd)?;
            let report = rt.consolidate_agent_entries()?;
            if as_json {
                print_json(&report)?;
            } else {
                println!(
                    "Consolidation complete (merged_duplicates={}, flagged_contradictions={})",
                    report.merged_duplicates, report.flagged_contradictions
                );
            }
            Ok(())
        }
        KbCommand::Sync { scope, file } => run_sync_command(
            &scope,
            file.as_deref(),
            false,
            explicit_cwd,
            overrides,
            as_json,
        ),
        KbCommand::Export { path } => {
            ensure_local_backend("kb export", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let rt = AppRuntime::open(&cwd)?;
            let target = path.unwrap_or_else(|| rt.config.projection_jsonl_path());
            let report = export_jsonl(&rt.store, &target)?;
            if as_json {
                print_json(&report)?;
            } else {
                println!(
                    "Exported {} entries and {} tasks to {}",
                    report.entries_written,
                    report.tasks_written,
                    target.display()
                );
            }
            Ok(())
        }
    }
}

fn run_decide_command(
    cmd: DecideCommand,
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
    as_json: bool,
) -> Result<(), CliError> {
    let op = match cmd {
        DecideCommand::Open(args) => SkillOp::Decide {
            action: if args.pre_answer.is_some() {
                "preanswer".to_string()
            } else {
                "open".to_string()
            },
            id: args.id,
            title: Some(args.title),
            body: (!args.body.is_empty()).then_some(args.body),
            recommended: args.recommended,
            options: expand_csv_items(&args.options),
            requires: expand_csv_items(&args.requires),
            pre_answer: args.pre_answer,
            uses: expand_csv_items(&args.uses),
            anchors: expand_csv_items(&args.anchors),
            tags: expand_csv_items(&args.tags),
            answer: None,
            source_quote: args.source_quote,
            authority: None,
            rejection_kind: None,
            retry_after_utc: None,
            open_only: false,
        },
        DecideCommand::Answer(args) => SkillOp::Decide {
            action: "answer".to_string(),
            id: Some(args.id),
            title: None,
            body: None,
            recommended: None,
            options: Vec::new(),
            requires: Vec::new(),
            pre_answer: None,
            uses: Vec::new(),
            anchors: Vec::new(),
            tags: Vec::new(),
            answer: Some(args.answer),
            source_quote: args.source_quote,
            authority: args.authority,
            rejection_kind: None,
            retry_after_utc: None,
            open_only: false,
        },
        DecideCommand::Reject(args) => SkillOp::Decide {
            action: "reject".to_string(),
            id: args.id,
            title: Some(args.title),
            body: (!args.body.is_empty()).then_some(args.body),
            recommended: None,
            options: Vec::new(),
            requires: Vec::new(),
            pre_answer: None,
            uses: Vec::new(),
            anchors: expand_csv_items(&args.anchors),
            tags: expand_csv_items(&args.tags),
            answer: None,
            source_quote: args.source_quote,
            authority: None,
            rejection_kind: Some(args.rejection_kind),
            retry_after_utc: args.retry_after_utc,
            open_only: false,
        },
        DecideCommand::List { open_only } => SkillOp::Decide {
            action: "list".to_string(),
            id: None,
            title: None,
            body: None,
            recommended: None,
            options: Vec::new(),
            requires: Vec::new(),
            pre_answer: None,
            uses: Vec::new(),
            anchors: Vec::new(),
            tags: Vec::new(),
            answer: None,
            source_quote: None,
            authority: None,
            rejection_kind: None,
            retry_after_utc: None,
            open_only,
        },
    };
    execute_and_present(explicit_cwd, overrides, as_json, op)
}

fn run_task_command(
    cmd: TaskCommand,
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
    as_json: bool,
) -> Result<(), CliError> {
    match cmd {
        TaskCommand::Add(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskUpsert {
                id: args.id,
                title: args.title,
                body: args.body,
                done_when: args.done_when,
                owner: args.owner,
                kind: args.kind,
                stream: args.stream,
                not_before_utc: args.not_before_utc,
                requires: expand_csv_items(&args.requires),
                uses: expand_csv_items(&args.uses),
                claim_paths: expand_csv_items(&args.claim_paths),
                replace_links: args.replace_links,
                source_quote: args.source_quote,
            },
        ),
        TaskCommand::List { status } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskList { status },
        ),
        TaskCommand::Show { id } => {
            execute_and_present(explicit_cwd, overrides, as_json, SkillOp::TaskShow { id })
        }
        TaskCommand::Context { id } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskContext { id },
        ),
        TaskCommand::Brief {
            id,
            stream,
            holder,
            lens,
        } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskBrief {
                id,
                stream,
                holder: Some(holder),
                lens,
            },
        ),
        TaskCommand::Start(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskTransition {
                id: args.id,
                status: "start".to_string(),
                owner: args.owner,
                stream: None,
                orient: false,
                waiting_on: None,
                recheck_note: args.recheck_note,
                verified_by: None,
                next_id: None,
                chain_next_ready: None,
                show: Vec::new(),
                reason: args.reason,
                force: args.force,
                claim_paths: expand_csv_items(&args.claim_paths),
                session_id: None,
                lease_ttl_secs: None,
            },
        ),
        TaskCommand::Block(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskTransition {
                id: args.id,
                status: "block".to_string(),
                owner: args.owner,
                stream: None,
                orient: false,
                waiting_on: args.waiting_on,
                recheck_note: None,
                verified_by: None,
                next_id: None,
                chain_next_ready: None,
                show: Vec::new(),
                reason: args.reason,
                force: args.force,
                claim_paths: Vec::new(),
                session_id: None,
                lease_ttl_secs: None,
            },
        ),
        TaskCommand::Recheck { id, recheck_note } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskTransition {
                id,
                status: "recheck".to_string(),
                owner: None,
                stream: None,
                orient: false,
                waiting_on: None,
                recheck_note: Some(recheck_note),
                verified_by: None,
                next_id: None,
                chain_next_ready: None,
                show: Vec::new(),
                reason: None,
                force: false,
                claim_paths: Vec::new(),
                session_id: None,
                lease_ttl_secs: None,
            },
        ),
        TaskCommand::Done(args) => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskTransition {
                id: args.id,
                status: "done".to_string(),
                owner: None,
                stream: None,
                orient: false,
                waiting_on: None,
                recheck_note: args.recheck_note,
                verified_by: args.verified_by,
                next_id: None,
                chain_next_ready: None,
                show: Vec::new(),
                reason: args.reason,
                force: args.force,
                claim_paths: Vec::new(),
                session_id: None,
                lease_ttl_secs: None,
            },
        ),
        TaskCommand::Cancel { id, reason } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::TaskTransition {
                id,
                status: "cancel".to_string(),
                owner: None,
                stream: None,
                orient: false,
                waiting_on: None,
                recheck_note: None,
                verified_by: None,
                next_id: None,
                chain_next_ready: None,
                show: Vec::new(),
                reason,
                force: false,
                claim_paths: Vec::new(),
                session_id: None,
                lease_ttl_secs: None,
            },
        ),
        TaskCommand::Claim(args) => {
            let mut all_paths = expand_csv_items(&args.claim_paths);
            all_paths.extend(expand_csv_items(&args.paths));
            execute_and_present(
                explicit_cwd,
                overrides,
                as_json,
                SkillOp::TaskClaim {
                    id: args.id,
                    owner: args.owner,
                    claim_paths: all_paths,
                    session_id: None,
                    lease_ttl_secs: None,
                },
            )
        }
        TaskCommand::Lease(lease_cmd) => {
            ensure_local_backend("task lease", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let rt = AppRuntime::open(&cwd)?;
            match lease_cmd {
                TaskLeaseCommand::Acquire {
                    id,
                    task_id,
                    owner,
                    session_id,
                    paths,
                    ttl_secs,
                } => {
                    let globs = expand_csv_items(&paths);
                    if globs.is_empty() {
                        return Err(CliError::Usage(
                            "`task lease acquire` requires at least one `--path <glob>`".into(),
                        ));
                    }
                    let lease = rt.store.acquire_workstream_lease(
                        id.as_deref(),
                        task_id.as_deref(),
                        &owner,
                        session_id.as_deref(),
                        &globs,
                        ttl_secs,
                    )?;
                    if as_json {
                        print_json(&json!({ "lease": lease }))?;
                    } else {
                        println!(
                            "Acquired lease {} (owner={}, paths={:?}, expires={})",
                            lease.lease_id, lease.owner, lease.path_globs, lease.expires_at
                        );
                    }
                    Ok(())
                }
                TaskLeaseCommand::Release { id } => {
                    let released = rt.store.release_workstream_lease(&id)?;
                    if as_json {
                        print_json(&json!({ "released": released, "id": id }))?;
                    } else {
                        println!("Released {released} lease(s) matching '{id}'");
                    }
                    Ok(())
                }
                TaskLeaseCommand::List => {
                    let leases = rt.store.list_active_workstream_leases()?;
                    if as_json {
                        print_json(&json!({ "leases": leases, "count": leases.len() }))?;
                    } else if leases.is_empty() {
                        println!("No active workstream leases.");
                    } else {
                        for l in &leases {
                            println!(
                                "- {} (owner={}, paths={:?}, expires={})",
                                l.lease_id, l.owner, l.path_globs, l.expires_at
                            );
                        }
                    }
                    Ok(())
                }
            }
        }
    }
}

fn run_sessions_command(
    cmd: SessionsCommand,
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
    as_json: bool,
) -> Result<(), CliError> {
    match cmd {
        SessionsCommand::List {
            harness,
            since,
            until,
            limit,
            access_scope,
        } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::SessionsList {
                harness,
                since,
                until,
                limit,
                access_scope,
                caller_session_id: None,
            },
        ),
        SessionsCommand::Search {
            query,
            episodes,
            unresolved_only,
            harness,
            sort_by,
            limit,
            access_scope,
        } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::SessionsSearch {
                query,
                episodes_only: episodes,
                unresolved_only,
                kind: None,
                harness,
                sort_by,
                limit,
                access_scope,
                caller_session_id: None,
            },
        ),
        SessionsCommand::Read {
            session_id,
            from_seq,
            to_seq,
            access_scope,
        } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::SessionsRead {
                session_id,
                from_seq,
                to_seq,
                access_scope,
                caller_session_id: None,
            },
        ),
        SessionsCommand::Ingest {
            transcript_path,
            session_id,
            harness,
            title,
        } => {
            let raw = fs::read_to_string(&transcript_path)?;
            let turns = parse_transcript_jsonl(&raw);
            let sid = session_id.unwrap_or_else(|| {
                transcript_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("imported-session")
                    .to_string()
            });
            execute_and_present(
                explicit_cwd,
                overrides,
                as_json,
                SkillOp::SessionsIngest {
                    session_id: sid,
                    harness,
                    title: title.as_deref().map(fc_core::redact_secrets),
                    turns: fc_core::redact_turns(&turns),
                    from_turn: None,
                    delivery_id: None,
                },
            )
        }
        SessionsCommand::IngestDir { dir_path, harness } => {
            ensure_local_backend("sessions ingest-dir", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let rt = AppRuntime::open(&cwd)?;
            let count = rt.sessions.ingest_corpus_jsonl_dir(
                &dir_path,
                &rt.config.workspace.project_id,
                &harness,
            )?;
            if as_json {
                print_json(&json!({ "ingested_sessions": count }))?;
            } else {
                println!("Ingested {count} session transcript(s) into L2 archive.");
            }
            Ok(())
        }
        SessionsCommand::Distill {
            harness,
            mode,
            limit,
            min_turns,
            rescan,
        } => {
            ensure_local_backend("sessions distill", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let mut rt = AppRuntime::open(&cwd)?;
            let personal_mode = !mode.trim().eq_ignore_ascii_case("engineering");
            let out = rt.distill_sessions_command(
                harness.as_deref(),
                personal_mode,
                limit,
                min_turns,
                rescan,
            )?;
            if as_json {
                print_json(&out)?;
            } else {
                println!(
                    "Distilled {} sessions via {} (mode={}, skipped_already_distilled={}): {} L1 entries created, {} duplicates merged.",
                    out["sessions_scanned"],
                    out["extractor"].as_str().unwrap_or(""),
                    out["mode"].as_str().unwrap_or("personal"),
                    out["sessions_skipped_already_distilled"],
                    out["entries_created"],
                    out["consolidation"]["duplicates_merged"],
                );
            }
            Ok(())
        }
    }
}

fn run_config_command(
    cmd: ConfigCommand,
    explicit_cwd: Option<&Path>,
    as_json: bool,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let mut rt = AppRuntime::open(&cwd)?;

    match cmd {
        ConfigCommand::Show => {
            if as_json {
                print_json(&rt.config)?;
            } else {
                let toml_out = toml::to_string_pretty(&rt.config)?;
                print!("{toml_out}");
            }
            Ok(())
        }
        ConfigCommand::Set {
            key,
            value,
            repo,
            local,
            user: _,
        } => {
            if CallerOrigin::detect_cli_default() != CallerOrigin::HumanOperator {
                return Err(CliError::Usage(
                    "[fc_security] `fireclick config set` requires a direct human operator and cannot be invoked by an automated coding agent."
                        .to_string(),
                ));
            }
            let target_path = if local {
                rt.config.workspace.repo_local_config_path.clone()
            } else if repo {
                rt.config.workspace.repo_config_path.clone()
            } else {
                rt.config.workspace.user_config_path.clone()
            };

            if (local || repo) && key.trim() == "user_projection_path" {
                return Err(CliError::Usage(
                    "`user_projection_path` is a user-only setting; set it in ~/.agents/fireclick/config.toml without --repo/--local"
                        .into(),
                ));
            }

            set_config_key_in_toml(&target_path, &key, &value)?;

            // When a direct human operator configures `backend.url` in repo or repo-local config,
            // automatically record out-of-tree SHA-256 endpoint trust (`trusted-remote-url.sha256`).
            if (local || repo)
                && matches!(key.trim(), "backend.url" | "remote_url")
                && CallerOrigin::detect_cli_default() == CallerOrigin::HumanOperator
            {
                let mut reloaded = fc_core::ResolvedConfig::load(&cwd)?;
                let _ = reloaded.trust_current_remote_url();
            }

            if as_json {
                print_json(&json!({
                    "updated": true,
                    "path": target_path,
                    "key": key,
                    "value": value,
                }))?;
            } else {
                println!("Updated `{key}` in {}", target_path.display());
            }
            Ok(())
        }
        ConfigCommand::Init {
            repo,
            layers,
            projection,
            projection_dir,
        } => {
            if CallerOrigin::detect_cli_default() != CallerOrigin::HumanOperator {
                return Err(CliError::Usage(
                    "[fc_security] `fireclick config init` requires a direct human operator and cannot be invoked by an automated coding agent."
                        .to_string(),
                ));
            }
            let target_path = if repo || rt.config.workspace.is_git_repo {
                rt.config.workspace.repo_config_path.clone()
            } else {
                rt.config.workspace.user_config_path.clone()
            };

            if let Some(ref raw_layers) = layers {
                set_config_key_in_toml(&target_path, "layers", raw_layers)?;
            } else if !target_path.is_file() {
                set_config_key_in_toml(&target_path, "layers", "knowledge,tasks,workflow")?;
            }
            if let Some(ref fmt) = projection {
                set_config_key_in_toml(&target_path, "projection.format", fmt)?;
            }
            if let Some(ref dir) = projection_dir {
                set_config_key_in_toml(&target_path, "projection.dir", dir)?;
            }

            if as_json {
                print_json(&json!({ "initialized": true, "path": target_path }))?;
            } else {
                println!("Initialized configuration at {}", target_path.display());
            }
            Ok(())
        }
        ConfigCommand::TrustRemote => {
            if CallerOrigin::detect_cli_default() != CallerOrigin::HumanOperator {
                return Err(CliError::Usage(
                    "[fc_security] `fireclick config trust-remote` requires a direct human operator and cannot be invoked by an automated coding agent."
                        .to_string(),
                ));
            }
            let url = rt.config.backend.url.clone().ok_or_else(|| {
                CliError::Usage("no `backend.url` configured in this workspace".into())
            })?;
            let _ = validate_and_normalize_remote_base_url(&url)?;
            let digest = rt.config.trust_current_remote_url()?;
            if as_json {
                print_json(&json!({
                    "trusted": true,
                    "url": url,
                    "sha256": digest,
                }))?;
            } else {
                println!("Trusted remote backend endpoint {url} (sha256={digest})");
            }
            Ok(())
        }
    }
}

fn run_auth_command(
    cmd: AuthCommand,
    explicit_cwd: Option<&Path>,
    as_json: bool,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let rt = AppRuntime::open(&cwd)?;

    match cmd {
        AuthCommand::Set {
            provider,
            key,
            file_only,
        } => {
            let secret = if let Some(k) = key {
                k
            } else {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf
            };
            let source = store_secret_with_options(&rt.home, &provider, &secret, !file_only)?;
            let source_label = match source {
                SecretSource::Keychain => "keychain",
                SecretSource::CredentialsFile => "credentials_file",
                SecretSource::Environment => "environment",
                SecretSource::Command => "command",
            };
            if as_json {
                print_json(&json!({
                    "provider": provider,
                    "stored": true,
                    "source": source_label,
                }))?;
            } else {
                println!("Stored credential for '{provider}' in {source_label}.");
            }
            Ok(())
        }
        AuthCommand::Login {
            remote,
            bearer_token,
            enrollment_token,
            client_id,
            client_secret,
            file_only,
        } => {
            let res = run_remote_oauth_login(
                &rt.home,
                &remote,
                bearer_token.as_deref(),
                enrollment_token.as_deref(),
                client_id.as_deref(),
                client_secret.as_deref(),
                file_only,
            )?;
            if as_json {
                print_json(&res)?;
            } else {
                println!(
                    "Authenticated remote MCP endpoint {} ({}, stored in {}).",
                    res["url"].as_str().unwrap_or(&remote),
                    res["kind"].as_str().unwrap_or("oauth2"),
                    res["source"].as_str().unwrap_or("keychain"),
                );
            }
            Ok(())
        }
        AuthCommand::Status { remote } => {
            let providers = ["openrouter", "google", "openai", "anthropic", "xai"];
            let mut map = serde_json::Map::new();
            for p in providers {
                let resolved = rt.resolve_provider_secret(p);
                map.insert(
                    p.to_string(),
                    json!({
                        "configured": resolved.is_some(),
                        "source": resolved.map(|(_, s)| s),
                    }),
                );
            }
            let remote_target = remote.or_else(|| rt.config.backend.url.clone());
            if let Some(ref url) = remote_target
                && let Ok(rem_stat) = remote_auth_status(&rt.home, url)
            {
                map.insert("remote".to_string(), rem_stat);
            }
            let out = Value::Object(map);
            if as_json {
                print_json(&out)?;
            } else {
                for p in providers {
                    if let Some((_, src)) = rt.resolve_provider_secret(p) {
                        println!("- {p}: configured ({src})");
                    } else {
                        println!("- {p}: not set");
                    }
                }
                if let Some(rem) = out.get("remote") {
                    if rem["configured"].as_bool().unwrap_or(false) {
                        println!(
                            "- remote ({}): configured ({}, source={})",
                            rem["origin"].as_str().unwrap_or(""),
                            rem["kind"].as_str().unwrap_or(""),
                            rem["source"].as_str().unwrap_or("")
                        );
                    } else {
                        println!(
                            "- remote ({}): not authenticated",
                            rem["origin"].as_str().unwrap_or("")
                        );
                    }
                }
            }
            Ok(())
        }
    }
}

fn run_models_command(
    cmd: ModelsCommand,
    explicit_cwd: Option<&Path>,
    as_json: bool,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);

    match cmd {
        ModelsCommand::Route {
            role,
            task,
            prompt,
            prompt_file,
            cli,
            provider,
            current_model,
            stuck_attempts,
            need_alt,
            same_family,
            any_family,
            harness,
            refresh,
            cache_only,
            catalog_pool,
            require_tools,
        } => {
            if need_alt && same_family {
                return Err(CliError::Usage(
                    "`--need-alt` and `--same-family` are mutually exclusive; pass at most one."
                        .to_string(),
                ));
            }
            if any_family && same_family {
                return Err(CliError::Usage(
                    "`--any-family` and `--same-family` are mutually exclusive; pass at most one."
                        .to_string(),
                ));
            }
            if any_family && need_alt {
                return Err(CliError::Usage(
                    "`--any-family` and `--need-alt` are mutually exclusive; pass at most one."
                        .to_string(),
                ));
            }
            let explicit_role = role.is_some();
            let role_str = role.as_deref().unwrap_or("director");
            let parsed_role = RoutingRole::parse(role_str).ok_or_else(|| {
                CliError::Usage(format!(
                    "unknown --role '{role_str}' (expected: director, architect, executor, scout, critic, verifier, researcher, writer, autonomous)"
                ))
            })?;
            let mut free_text_task_prompt: Option<String> = None;
            let parsed_task = match task.as_deref() {
                Some(raw) => match RoutingTask::parse(raw) {
                    Some(t) => Some(t),
                    None if raw.contains(char::is_whitespace) => {
                        // Accept descriptive free-text `--task "..."` strings by falling back to
                        // prompt-based task classification instead of bouncing with a usage error.
                        free_text_task_prompt = Some(raw.to_string());
                        None
                    }
                    None => {
                        return Err(CliError::Usage(format!(
                            "unknown --task '{raw}' (expected: lookup, bugfix, refactor, architecture, concurrency, security, research, writing, overnight, extraction)"
                        )));
                    }
                },
                None => None,
            };
            if cache_only
                && (prompt.is_some() || prompt_file.is_some() || free_text_task_prompt.is_some())
            {
                return Err(CliError::Usage(
                    "`--cache-only` guarantees zero network/subprocess execution and cannot be combined with `--prompt`, `--prompt-file`, or free-text `--task`; pass explicit `--role` and `--task` values."
                        .to_string(),
                ));
            }
            let prompt_text = if let Some(p) = prompt {
                Some(p)
            } else if let Some(path) = prompt_file {
                Some(std::fs::read_to_string(&path).map_err(|e| {
                    CliError::Usage(format!(
                        "failed to read --prompt-file '{}': {e}",
                        path.display()
                    ))
                })?)
            } else {
                free_text_task_prompt
            };
            let home = FireclickHome::resolve()?;
            let config = ResolvedConfig::load_for_home(&cwd, &home, &|k| std::env::var(k).ok())?;
            let prompt_signals = match prompt_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(text) => {
                    let engine = fireclick_cli::runtime::resolve_decision_engine_from_config(
                        &config, &home, false, None, None,
                    );
                    fireclick_cli::model_routing::classify_prompt_for_routing(text, &*engine).ok()
                }
                None => None,
            };
            let (cache, cache_hit, stale_fallback) = if cache_only {
                load_cached_model_bands(&config, &home)
            } else {
                load_or_refresh_model_bands(&config, &home, refresh)?
            };
            let now_s = jiff::Timestamp::now().as_second();
            let provider_health = load_provider_health(&home);
            let detected_harness = fireclick_cli::runtime::detect_active_harness_id();
            let active_harness = harness
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| (!detected_harness.is_empty()).then_some(detected_harness));
            let rec = recommend_route_with_context(
                &cache,
                &config.model_routing,
                &RouteRequest {
                    role: parsed_role,
                    explicit_role,
                    task: parsed_task,
                    current_model,
                    stuck_attempts,
                    need_alt,
                    same_family,
                    any_family,
                    cli_filter: cli,
                    provider_filter: provider,
                    prompt_signals,
                },
                RouteContext {
                    health: Some(&provider_health),
                    active_harness,
                    cache_hit,
                    stale_fallback,
                    now_epoch_s: now_s,
                    catalog_pool,
                    require_tools,
                },
            );
            if as_json {
                print_json(&rec)?;
            } else {
                print!("{}", format_route_human(&rec));
            }
            Ok(())
        }
        ModelsCommand::Bands {
            axis,
            provider,
            all,
            limit,
            refresh,
        } => {
            let parsed_axis = RoutingAxis::parse(&axis).ok_or_else(|| {
                CliError::Usage(format!(
                    "unknown --axis '{axis}' (expected: coding, general, autonomy, writing)"
                ))
            })?;
            let home = FireclickHome::resolve()?;
            let config = ResolvedConfig::load_for_home(&cwd, &home, &|k| std::env::var(k).ok())?;
            let (cache, cache_hit, stale_fallback) =
                load_or_refresh_model_bands(&config, &home, refresh)?;
            let candidates = filter_banded_candidates_by_provider(
                cluster_variants_into_bands(
                    &cache.variants,
                    &cache.detected_clis,
                    &config.model_routing,
                    parsed_axis,
                    !all,
                ),
                provider.as_deref(),
                all,
                !all,
                &config.model_routing,
            );
            if as_json {
                print_json(&json!({
                    "axis": parsed_axis,
                    "provider": provider,
                    "filtered_to_available_allowed": !all,
                    "cache_hit": cache_hit,
                    "stale_fallback": stale_fallback,
                    "fetched_at_epoch_s": cache.fetched_at_epoch_s,
                    "cache_ttl_secs": cache.cache_ttl_secs,
                    "sources_status": cache.sources_status,
                    "candidates": candidates,
                }))?;
            } else {
                print!(
                    "{}",
                    format_bands_table(&candidates, &cache, cache_hit, stale_fallback, limit)
                );
            }
            Ok(())
        }
        ModelsCommand::Available { refresh } => {
            let home = FireclickHome::resolve()?;
            let config = ResolvedConfig::load_for_home(&cwd, &home, &|k| std::env::var(k).ok())?;
            let (cache, cache_hit, stale_fallback) =
                load_or_refresh_model_bands(&config, &home, refresh)?;
            let val =
                available_summary_json(&cache, &config.model_routing, cache_hit, stale_fallback);
            if as_json {
                print_json(&val)?;
            } else {
                print!("{}", format_available_human(&val));
            }
            Ok(())
        }
        ModelsCommand::Sync => {
            let home = FireclickHome::resolve()?;
            let config = ResolvedConfig::load_for_home(&cwd, &home, &|k| std::env::var(k).ok())?;
            let (cache, cache_hit, stale_fallback) =
                load_or_refresh_model_bands(&config, &home, true)?;
            let val =
                available_summary_json(&cache, &config.model_routing, cache_hit, stale_fallback);
            if as_json {
                print_json(&val)?;
            } else {
                println!(
                    "Refreshed model-bands cache ({} catalog variants, {} detected CLIs, ttl={}s).",
                    cache.variants.len(),
                    cache.detected_clis.len(),
                    cache.cache_ttl_secs
                );
                for (k, v) in &cache.sources_status {
                    println!("  source[{k}]: {v}");
                }
            }
            Ok(())
        }
        ModelsCommand::Health => {
            let home = FireclickHome::resolve()?;
            let now_unix = u64::try_from(jiff::Timestamp::now().as_second().max(0)).unwrap_or(0);
            let val = provider_health_status_json(&home, now_unix);
            if as_json {
                print_json(&val)?;
            } else {
                let active = val["active_cooldowns"]
                    .as_array()
                    .map_or(&[][..], Vec::as_slice);
                if active.is_empty() {
                    println!("Provider health: all CLIs healthy (0 active cooldowns).");
                } else {
                    println!("Provider health: {} active cooldown(s):", active.len());
                    for item in active {
                        println!(
                            "  - {} [reason={}, remaining={}s]{}",
                            item["cli"].as_str().unwrap_or("?"),
                            item["reason"].as_str().unwrap_or("error"),
                            item["remaining_secs"].as_u64().unwrap_or(0),
                            item["detail"].as_str().map_or_default(|d| format!(": {d}"))
                        );
                    }
                }
            }
            Ok(())
        }
        ModelsCommand::ReportFailure {
            provider,
            reason,
            retry_after,
            detail,
        } => {
            let home = FireclickHome::resolve()?;
            let val =
                record_provider_failure(&home, &provider, &reason, retry_after, detail.as_deref())?;
            if as_json {
                print_json(&val)?;
            } else {
                println!(
                    "Recorded provider cooldown for '{}' (reason={}, ttl={}s).",
                    val["cooldown"]["cli"].as_str().unwrap_or(&provider),
                    val["cooldown"]["reason"].as_str().unwrap_or(&reason),
                    val["ttl_secs"].as_u64().unwrap_or(0)
                );
            }
            Ok(())
        }
        ModelsCommand::ClearFailure { provider } => {
            let home = FireclickHome::resolve()?;
            let val = clear_provider_failure(&home, &provider)?;
            if as_json {
                print_json(&val)?;
            } else {
                println!(
                    "Cleared provider cooldown for '{}' (removed={}).",
                    val["cli"].as_str().unwrap_or(&provider),
                    val["removed"].as_bool().unwrap_or(false)
                );
            }
            Ok(())
        }
        other @ (ModelsCommand::Pull { .. } | ModelsCommand::Reindex | ModelsCommand::Status) => {
            let mut rt = AppRuntime::open(&cwd)?;
            match other {
                ModelsCommand::Pull { reranker, all } => {
                    if all {
                        let emb_dir = rt.pull_models()?;
                        let rerank_dir = rt.pull_reranker_model()?;
                        if as_json {
                            print_json(&json!({
                                "models": [
                                    { "model": BGE_SMALL_MODEL_ID, "cached": true, "dir": emb_dir },
                                    { "model": BGE_RERANKER_BASE_MODEL_ID, "cached": true, "dir": rerank_dir },
                                ],
                            }))?;
                        } else {
                            println!("Cached {BGE_SMALL_MODEL_ID} at {}", emb_dir.display());
                            println!(
                                "Cached {BGE_RERANKER_BASE_MODEL_ID} at {}",
                                rerank_dir.display()
                            );
                        }
                    } else if reranker {
                        let dir = rt.pull_reranker_model()?;
                        if as_json {
                            print_json(&json!({
                                "model": BGE_RERANKER_BASE_MODEL_ID,
                                "cached": true,
                                "dir": dir,
                            }))?;
                        } else {
                            println!("Cached {BGE_RERANKER_BASE_MODEL_ID} at {}", dir.display());
                        }
                    } else {
                        let dir = rt.pull_models()?;
                        if as_json {
                            print_json(&json!({
                                "model": BGE_SMALL_MODEL_ID,
                                "cached": true,
                                "dir": dir,
                            }))?;
                        } else {
                            println!("Cached {BGE_SMALL_MODEL_ID} at {}", dir.display());
                        }
                    }
                    Ok(())
                }
                ModelsCommand::Reindex => {
                    let indexed = rt.ensure_missing_embeddings(true)?;
                    let active_model = rt.store.active_embed_model()?;
                    if as_json {
                        print_json(&json!({
                            "indexed": indexed,
                            "active_model": active_model,
                        }))?;
                    } else {
                        println!(
                            "Indexed {indexed} entries (active model: {}).",
                            active_model.as_deref().unwrap_or("none")
                        );
                    }
                    Ok(())
                }
                ModelsCommand::Status => {
                    let cache_dir = resolve_model_cache_dir(&rt.home);
                    let cached = is_bge_small_cached(&cache_dir);
                    let reranker_cache_dir = resolve_reranker_cache_dir(&rt.home);
                    let reranker_cached = is_bge_reranker_base_cached(&reranker_cache_dir);
                    let active_model = rt.store.active_embed_model()?;
                    let missing = match active_model.as_deref() {
                        Some(m) => rt.store.count_entries_missing_embeddings(m)?,
                        None => 0,
                    };
                    let val = json!({
                        "bge_small_cached": cached,
                        "cache_dir": cache_dir,
                        "bge_reranker_base_cached": reranker_cached,
                        "reranker_cache_dir": reranker_cache_dir,
                        "configured_provider": rt.config.embeddings.provider,
                        "active_embed_model": active_model,
                        "entries_missing_embeddings": missing,
                    });
                    if as_json {
                        print_json(&val)?;
                    } else {
                        println!(
                            "Embedder: {} (cached={}, cache_dir={})\nReranker: {} (cached={}, cache_dir={})\nActive DB embed model: {}\nEntries missing embeddings: {}",
                            BGE_SMALL_MODEL_ID,
                            cached,
                            cache_dir.display(),
                            BGE_RERANKER_BASE_MODEL_ID,
                            reranker_cached,
                            reranker_cache_dir.display(),
                            active_model.as_deref().unwrap_or("none"),
                            missing
                        );
                    }
                    Ok(())
                }
                ModelsCommand::Route { .. }
                | ModelsCommand::Bands { .. }
                | ModelsCommand::Available { .. }
                | ModelsCommand::Sync
                | ModelsCommand::Health
                | ModelsCommand::ReportFailure { .. }
                | ModelsCommand::ClearFailure { .. } => Ok(()),
            }
        }
    }
}

fn run_docs_command(
    cmd: DocsCommand,
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
    as_json: bool,
) -> Result<(), CliError> {
    match cmd {
        DocsCommand::Search {
            query,
            folder,
            tags,
            limit,
            docs_only,
        } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::DocsSearch {
                query,
                folder,
                tags: expand_csv_items(&tags),
                limit,
                include_memories: !docs_only,
            },
        ),
        DocsCommand::Read {
            path,
            heading,
            max_chars,
        } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::DocsRead {
                path,
                heading,
                max_chars,
            },
        ),
        DocsCommand::Inbox {
            title,
            content,
            append,
        } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::DocsInboxWrite {
                title,
                content,
                append,
            },
        ),
        DocsCommand::Index {
            sync_projection,
            pull_models,
        } => execute_and_present(
            explicit_cwd,
            overrides,
            as_json,
            SkillOp::DocsIndex {
                pull_models,
                sync_projection,
            },
        ),
        DocsCommand::Stats => {
            ensure_local_backend("docs stats", explicit_cwd, overrides)?;
            let cwd = resolve_effective_cwd(explicit_cwd, None);
            let rt = AppRuntime::open(&cwd)?;
            let stats = rt.store.docs_stats()?;
            if as_json {
                print_json(&serde_json::to_value(&stats)?)?;
            } else {
                println!(
                    "Docs index: {} files, {} chunks ({} embedded)",
                    stats.file_count, stats.chunk_count, stats.embedded_chunk_count
                );
                for (folder, count) in &stats.folders {
                    println!("  {folder}: {count} files");
                }
            }
            Ok(())
        }
    }
}

fn run_skills_command(
    cmd: SkillsCommands,
    explicit_cwd: Option<&Path>,
    as_json: bool,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let mut rt = AppRuntime::open_catalog_only(&cwd)?;
    match cmd {
        SkillsCommands::Search { query, limit } => {
            let out = fireclick_cli::backend::execute_local_op(
                &mut rt,
                &ExecutionContext::detect_cli(),
                SkillOp::SkillsSearch { query, limit },
            )?;
            present_skill_out(&out, as_json)
        }
        SkillsCommands::Index => {
            let is_background = std::env::var("FIRECLICK_SKILL_INDEX_BACKGROUND")
                .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
            let _lease = if is_background {
                match fireclick_cli::runtime::try_acquire_skill_indexer_lease(&rt.home) {
                    Ok(Some(lease)) => lease,
                    Ok(None) => return Ok(()),
                    Err(err) => {
                        fireclick_cli::runtime::record_skill_indexer_backoff(&rt.home);
                        return Err(err);
                    }
                }
            } else {
                let Some(l) = fireclick_cli::runtime::acquire_skill_indexer_lease_blocking(
                    &rt.home,
                    std::time::Duration::from_secs(1),
                )?
                else {
                    return Err(CliError::Usage(
                        "Another skill catalog indexer holds the exclusive lease; retry shortly."
                            .to_string(),
                    ));
                };
                l
            };
            let t0 = std::time::Instant::now();
            let stats = match rt.sync_skill_catalog_explicit(usize::MAX, false) {
                Ok(s) => {
                    fireclick_cli::runtime::clear_skill_indexer_backoff(&rt.home);
                    s
                }
                Err(err) => {
                    fireclick_cli::runtime::record_skill_indexer_backoff(&rt.home);
                    return Err(err);
                }
            };
            let elapsed_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
            let health = rt.skill_catalog_health();
            let payload = json!({
                "stats": stats,
                "health": health,
                "elapsed_ms": elapsed_ms,
            });
            if as_json {
                print_json(&payload)
            } else {
                println!(
                    "Indexed {} skill(s) across {} dir(s) in {elapsed_ms}ms (upserted={}, unchanged={}, removed={}, embedded={}/{}, model={}, healthy={})",
                    stats.total_skills,
                    stats.scanned_dirs,
                    stats.upserted_skills,
                    stats.unchanged_skills,
                    stats.removed_skills,
                    health.embedded_count,
                    health.indexed_count,
                    health.embedding_model,
                    health.healthy,
                );
                Ok(())
            }
        }
        SkillsCommands::List => {
            let all_records = rt.list_all_skills_combined(true)?;
            if as_json {
                let items: Vec<Value> = all_records
                    .into_iter()
                    .map(|s| {
                        json!({
                            "name": s.name,
                            "path": s.canonical_path,
                            "description": s.description,
                            "source": s.source_kind.as_str(),
                            "globs": s.globs,
                            "tags": s.tags,
                        })
                    })
                    .collect();
                print_json(&json!({
                    "count": items.len(),
                    "skills": items,
                }))
            } else {
                if all_records.is_empty() {
                    println!("No skills found in configured catalog directories.");
                    return Ok(());
                }
                for s in &all_records {
                    println!(
                        "- [{}] {} — {}\n  {}",
                        s.source_kind.as_str(),
                        s.name,
                        s.description,
                        s.canonical_path
                    );
                }
                Ok(())
            }
        }
        SkillsCommands::Read { name, section } => {
            let doc =
                fireclick_cli::references::read_skill_document(&rt, &name, section.as_deref())?;
            if as_json {
                print_json(&doc)
            } else {
                let title = doc["name"].as_str().unwrap_or(&name);
                let path = doc["path"].as_str().unwrap_or("");
                let source = doc["source"].as_str().unwrap_or("");
                let content = doc["content"].as_str().unwrap_or("");
                println!("# {title} [{source}] ({path})");
                if let Some(sec) = doc.get("section").and_then(Value::as_str) {
                    println!("Section: {sec}");
                }
                println!("\n{content}");
                if let Some(refs) = doc.get("references").and_then(Value::as_array)
                    && !refs.is_empty()
                {
                    let list: Vec<&str> = refs.iter().filter_map(Value::as_str).collect();
                    println!("\nReferences: {}", list.join(", "));
                }
                Ok(())
            }
        }
    }
}

fn run_import_command(
    cmd: ImportCommand,
    explicit_cwd: Option<&Path>,
    as_json: bool,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let mut rt = AppRuntime::open(&cwd)?;
    match cmd {
        ImportCommand::Claude {
            path,
            dry_run,
            export_project_docs,
        } => {
            let out = rt.import_claude_command(&path, dry_run, export_project_docs)?;
            if as_json {
                print_json(&out)?;
            } else {
                let r = &out["report"];
                println!(
                    "Claude import{}: {} conversations ({} imported, {} unchanged, {} turns), {} L1 memories created ({} unchanged), {} projects ({} docs exported), {} standalone artifacts.",
                    if dry_run { " (dry-run)" } else { "" },
                    r["conversations_total"],
                    r["conversations_imported"],
                    r["conversations_unchanged"],
                    r["turns_imported"],
                    r["memory_entries_created"],
                    r["memory_entries_unchanged"],
                    r["projects_imported"],
                    r["project_docs_exported"],
                    r["artifacts_imported"],
                );
                if let Some(loaded) = r.get("manifest_zips_loaded").and_then(Value::as_array)
                    && !loaded.is_empty()
                {
                    println!("  Manifest ZIPs loaded ({}): {:?}", loaded.len(), loaded);
                }
                if let Some(missing) = r.get("manifest_zips_missing").and_then(Value::as_array)
                    && !missing.is_empty()
                {
                    println!(
                        "  Manifest ZIPs still missing in folder ({}): {:?}",
                        missing.len(),
                        missing
                    );
                }
            }
            Ok(())
        }
        ImportCommand::ClaudeLocal {
            path,
            harness,
            dry_run,
        } => {
            let out = rt.import_local_sessions_command(&path, &harness, dry_run)?;
            if as_json {
                print_json(&out)?;
            } else {
                let r = &out["report"];
                println!(
                    "Local JSONL import{} ({}): {} files scanned, {} sessions imported ({} unchanged, {} empty), {} turns archived.",
                    if dry_run { " (dry-run)" } else { "" },
                    harness,
                    r["files_scanned"],
                    r["sessions_imported"],
                    r["sessions_unchanged"],
                    r["sessions_skipped_empty"],
                    r["turns_imported"],
                );
            }
            Ok(())
        }
    }
}

fn set_config_key_in_toml(path: &Path, raw_key: &str, raw_val: &str) -> Result<(), CliError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let mut root: toml::Table = if path.is_file() {
        let existing = fs::read_to_string(path)?;
        toml::from_str(&existing)?
    } else {
        toml::Table::new()
    };

    let canonical_key = match raw_key.trim() {
        "decision.provider" => "llm.decision_provider",
        "decision.model" => "llm.decision_model",
        "extract.provider" => "llm.extract_provider",
        "extract.model" => "llm.extract_model",
        "mode" | "llm_mode" => "llm.mode",
        "embed.provider" => "embeddings.provider",
        "embed.model" => "embeddings.model",
        "enforce_blocks" => "guardrails.enforce_blocks",
        "remote_url" => "backend.url",
        other => other,
    };

    match canonical_key {
        "layers" | "default_layers" => {
            let mut arr = Vec::new();
            for item in raw_val.split(',') {
                let t = item.trim();
                if t.is_empty() {
                    continue;
                }
                let layer = Layer::parse(t)
                    .ok_or_else(|| CliError::Usage(format!("invalid layer '{t}'")))?;
                arr.push(toml::Value::String(layer.as_str().to_string()));
            }
            root.insert(canonical_key.to_string(), toml::Value::Array(arr));
        }
        "projection.format" => {
            let fmt = ProjectionFormat::parse(raw_val).ok_or_else(|| {
                CliError::Usage(format!(
                    "invalid projection.format '{raw_val}' (expected 'none', 'jsonl', or 'markdown')"
                ))
            })?;
            upsert_nested_str(&mut root, "projection", "format", fmt.as_str());
        }
        "projection.dir" => {
            let trimmed = raw_val.trim();
            if trimmed.is_empty() {
                return Err(CliError::Usage("projection.dir cannot be empty".into()));
            }
            upsert_nested_str(&mut root, "projection", "dir", trimmed);
        }
        "docs.enabled" => {
            let b = parse_cli_bool(raw_val)?;
            let sub = ensure_subtable(&mut root, "docs");
            sub.insert("enabled".to_string(), toml::Value::Boolean(b));
        }
        "docs.inbox_dir" => {
            let trimmed = raw_val.trim();
            if trimmed.is_empty() {
                return Err(CliError::Usage("docs.inbox_dir cannot be empty".into()));
            }
            upsert_nested_str(&mut root, "docs", "inbox_dir", trimmed);
        }
        "verify_cmd" | "api_key_cmd" => {
            root.insert(
                canonical_key.to_string(),
                toml::Value::String(raw_val.to_string()),
            );
        }
        "user_projection_path" => {
            let trimmed = raw_val.trim();
            if trimmed.is_empty() {
                root.remove("user_projection_path");
            } else {
                let _ =
                    fc_core::expand_trusted_user_file_path(trimmed, &|k| std::env::var(k).ok())?;
                root.insert(
                    "user_projection_path".to_string(),
                    toml::Value::String(trimmed.to_string()),
                );
            }
        }
        "backend.mode" => {
            let m = BackendMode::parse(raw_val).ok_or_else(|| {
                CliError::Usage(format!(
                    "invalid backend.mode '{raw_val}' (expected 'local' or 'remote')"
                ))
            })?;
            upsert_nested_str(&mut root, "backend", "mode", m.as_str());
        }
        "backend.url" => {
            let (norm_url, _) = validate_and_normalize_remote_base_url(raw_val)?;
            upsert_nested_str(&mut root, "backend", "url", &norm_url);
        }
        "llm.mode" => {
            let m = LlmMode::parse(raw_val)
                .ok_or_else(|| CliError::Usage(format!("invalid llm.mode '{raw_val}'")))?;
            upsert_nested_str(&mut root, "llm", "mode", m.as_str());
        }
        "llm.decision_provider" => {
            upsert_nested_str(&mut root, "llm", "decision_provider", raw_val.trim());
        }
        "llm.decision_model" => {
            upsert_nested_str(&mut root, "llm", "decision_model", raw_val.trim());
        }
        "llm.extract_provider" => {
            upsert_nested_str(&mut root, "llm", "extract_provider", raw_val.trim());
        }
        "llm.extract_model" => {
            upsert_nested_str(&mut root, "llm", "extract_model", raw_val.trim());
        }
        "embeddings.provider" => {
            upsert_nested_str(&mut root, "embeddings", "provider", raw_val.trim());
        }
        "embeddings.model" => {
            upsert_nested_str(&mut root, "embeddings", "model", raw_val.trim());
        }
        "guardrails.enforce_blocks" => {
            let b = parse_cli_bool(raw_val)?;
            let sub = ensure_subtable(&mut root, "guardrails");
            sub.insert("enforce_blocks".to_string(), toml::Value::Boolean(b));
        }
        "guardrails.semantic_diff_threshold" => {
            let f: f64 = raw_val.trim().parse().map_err(|_| {
                CliError::Usage(format!(
                    "invalid float '{raw_val}' for semantic_diff_threshold"
                ))
            })?;
            let sub = ensure_subtable(&mut root, "guardrails");
            sub.insert(
                "semantic_diff_threshold".to_string(),
                toml::Value::Float(f.clamp(0.0, 1.0)),
            );
        }
        other => {
            return Err(CliError::Usage(format!("unknown config key '{other}'")));
        }
    }

    let rendered = toml::to_string_pretty(&root)?;
    fs::write(path, rendered)?;
    Ok(())
}

fn ensure_subtable<'a>(root: &'a mut toml::Table, section: &str) -> &'a mut toml::Table {
    if !matches!(root.get(section), Some(toml::Value::Table(_))) {
        root.insert(section.to_string(), toml::Value::Table(toml::Table::new()));
    }
    match root.get_mut(section) {
        Some(toml::Value::Table(t)) => t,
        _ => unreachable!(),
    }
}

fn upsert_nested_str(root: &mut toml::Table, section: &str, key: &str, val: &str) {
    let sub = ensure_subtable(root, section);
    sub.insert(key.to_string(), toml::Value::String(val.to_string()));
}

fn parse_cli_bool(raw: &str) -> Result<bool, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(CliError::Usage(format!("invalid boolean '{other}'"))),
    }
}

fn expand_csv_items(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in items {
        for part in raw.split(',') {
            let t = part.trim();
            if !t.is_empty() && !out.iter().any(|existing| existing == t) {
                out.push(t.to_string());
            }
        }
    }
    out
}

fn run_classify_command(
    args: ClassifyArgs,
    explicit_cwd: Option<&Path>,
    as_json: bool,
) -> Result<(), CliError> {
    let input_text = if let Some(inline) = args.input {
        inline
    } else if let Some(path) = args.input_file {
        std::fs::read_to_string(&path).map_err(|e| {
            CliError::Usage(format!(
                "failed to read --input-file '{}': {e}",
                path.display()
            ))
        })?
    } else {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        buf
    };

    if input_text.trim().is_empty() {
        return Err(CliError::Usage(
            "input text is empty (provide --input, --input-file, or pipe via stdin)".to_string(),
        ));
    }

    let mut questions = std::collections::BTreeMap::new();
    if let Some(raw_json) = args.questions_json {
        let val: Value = fc_core::parse_json_value_rejecting_duplicate_keys(&raw_json)
            .map_err(|e| CliError::Usage(format!("invalid --questions-json: {e}")))?;
        questions.extend(fireclick_cli::runtime::parse_decision_questions_json(&val)?);
    }
    if let Some(path) = args.questions_file {
        let raw_json = std::fs::read_to_string(&path).map_err(|e| {
            CliError::Usage(format!(
                "failed to read --questions-file '{}': {e}",
                path.display()
            ))
        })?;
        let val: Value = fc_core::parse_json_value_rejecting_duplicate_keys(&raw_json)
            .map_err(|e| CliError::Usage(format!("invalid JSON in '{}': {e}", path.display())))?;
        questions.extend(fireclick_cli::runtime::parse_decision_questions_json(&val)?);
    }

    let mut next_idx = questions.len() + 1;
    for raw in &args.yes_no {
        let (qid, instr) = match raw.split_once("::") {
            Some((id, body)) if !id.trim().is_empty() => (id.trim().to_string(), body.trim()),
            _ => {
                let id = format!("q{next_idx:02}");
                next_idx += 1;
                (id, raw.trim())
            }
        };
        if instr.is_empty() {
            return Err(CliError::Usage(
                "--yes-no question cannot be empty".to_string(),
            ));
        }
        questions.insert(
            qid,
            fc_core::DecisionQuestion::Noul {
                instructions: instr.to_string(),
            },
        );
    }
    for raw in &args.choice {
        let default_id = format!("q{next_idx:02}");
        next_idx += 1;
        let (qid, q) = fireclick_cli::runtime::parse_choice_cli_spec(raw, default_id)?;
        questions.insert(qid, q);
    }
    for raw in &args.score {
        let default_id = format!("q{next_idx:02}");
        next_idx += 1;
        let (qid, q) = fireclick_cli::runtime::parse_score_cli_spec(raw, default_id)?;
        questions.insert(qid, q);
    }

    if questions.is_empty() {
        return Err(CliError::Usage(
            "at least one question is required (-y/--yes-no, --choice, --score, --questions-json, or --questions-file)"
                .to_string(),
        ));
    }

    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let home = FireclickHome::resolve()?;
    let config = ResolvedConfig::load_for_home(&cwd, &home, &|k| std::env::var(k).ok())?;
    let engine = fireclick_cli::runtime::resolve_decision_engine_from_config(
        &config,
        &home,
        false,
        args.provider.as_deref(),
        args.model.as_deref(),
    );
    let (answers, stats) = engine.decide(&input_text, &questions)?;

    if as_json {
        let payload =
            fireclick_cli::runtime::format_decision_answers_json(&questions, &answers, &stats);
        print_json(&payload)?;
    } else {
        print!(
            "{}",
            fireclick_cli::runtime::format_decision_answers_human(&questions, &answers, &stats)
        );
    }
    Ok(())
}

fn run_fleet_command(
    cmd: FleetCommand,
    explicit_cwd: Option<&Path>,
    as_json: bool,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let home = FireclickHome::resolve()?;

    match cmd {
        FleetCommand::Register {
            peer_id,
            role,
            harness,
            model,
            effort,
            rex_block,
            rex_window,
            director,
            status,
            summary,
        } => {
            let store = fireclick_cli::fleet::FleetStore::open(&home)?;
            let peer = store.register_peer(&fireclick_cli::fleet::RegisterPeerInput {
                peer_id,
                role,
                harness,
                model,
                effort,
                cwd: cwd.display().to_string(),
                worktree: String::new(),
                rex_session_id: String::new(),
                rex_window_id: rex_window.unwrap_or_default(),
                rex_block_id: rex_block
                    .or_else(|| std::env::var("REX_BLOCK").ok())
                    .unwrap_or_default(),
                director_id: director,
                status,
                last_summary: summary,
            })?;
            if as_json {
                print_json(&peer)?;
            } else {
                println!(
                    "Registered peer '{}' (role={}, harness={}, status={}, rex_block={})",
                    peer.peer_id, peer.role, peer.harness, peer.status, peer.rex_block_id
                );
            }
            Ok(())
        }
        FleetCommand::Spawn {
            name,
            prompt,
            role,
            harness,
            model,
            effort,
            worktree,
            split,
            focus,
            director,
            current_model,
            need_alt,
            same_family,
            dry_run,
            no_rex,
        } => {
            if need_alt && same_family {
                return Err(CliError::Usage(
                    "`--need-alt` and `--same-family` are mutually exclusive; pass at most one."
                        .to_string(),
                ));
            }
            let config = ResolvedConfig::load_for_home(&cwd, &home, &|k| std::env::var(k).ok())?;
            let director_id = director
                .or_else(|| std::env::var("FIRECLICK_PEER_ID").ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "director".to_string());
            let outcome = fireclick_cli::fleet::spawn_peer(
                &home,
                &config,
                &fireclick_cli::fleet::SpawnPeerInput {
                    name,
                    prompt,
                    role,
                    harness,
                    model,
                    effort,
                    cwd,
                    worktree,
                    split,
                    focus,
                    director_id,
                    current_model,
                    need_alt,
                    same_family,
                    dry_run,
                    no_rex,
                },
            )?;
            if as_json {
                print_json(&outcome)?;
            } else {
                println!(
                    "Spawned '{}' via {} [harness={}, model={}, effort={}, band={}, rex_block={}]",
                    outcome.peer.peer_id,
                    outcome.launched_via,
                    outcome.peer.harness,
                    outcome.peer.model,
                    outcome.peer.effort,
                    outcome.routed_band.as_deref().unwrap_or("explicit"),
                    if outcome.peer.rex_block_id.is_empty() {
                        "-"
                    } else {
                        &outcome.peer.rex_block_id
                    }
                );
                if let Some(ref warn) = outcome.rex_warning {
                    println!("Note: {warn}");
                }
            }
            Ok(())
        }
        FleetCommand::List { all } => {
            let store = fireclick_cli::fleet::FleetStore::open(&home)?;
            let peers = store.list_peers(all)?;
            if as_json {
                print_json(&json!({ "peers": peers }))?;
            } else {
                print!("{}", fireclick_cli::fleet::format_fleet_list_human(&peers));
            }
            Ok(())
        }
        FleetCommand::Inspect {
            peer,
            capture,
            lines,
        } => {
            let store = fireclick_cli::fleet::FleetStore::open(&home)?;
            let Some(rec) = store.get_peer(&peer)? else {
                return Err(CliError::Usage(format!("fleet peer '{peer}' not found")));
            };
            let messages = store.recent_messages_for_peer(&rec.peer_id, 15)?;
            let terminal_capture = if capture {
                fireclick_cli::fleet::capture_rex_block(&rec.rex_block_id, lines)
            } else {
                None
            };
            if as_json {
                print_json(&json!({
                    "peer": rec,
                    "messages": messages,
                    "terminal_capture": terminal_capture,
                }))?;
            } else {
                println!(
                    "Peer: {} [status={}, role={}, harness={}, model={}, effort={}]",
                    rec.peer_id, rec.status, rec.role, rec.harness, rec.model, rec.effort
                );
                println!("  cwd: {}", rec.cwd);
                if !rec.worktree.is_empty() {
                    println!("  worktree: {}", rec.worktree);
                }
                if !rec.rex_block_id.is_empty() {
                    println!(
                        "  rex_block: {} (window: {})",
                        rec.rex_block_id, rec.rex_window_id
                    );
                }
                if !rec.last_summary.is_empty() {
                    println!("  last_summary: {}", rec.last_summary);
                }
                if !messages.is_empty() {
                    println!("Recent messages:");
                    for m in &messages {
                        println!(
                            "  #{} [{}] {} -> {}: {}",
                            m.seq, m.kind, m.from_peer, m.to_peer, m.body
                        );
                    }
                }
                if let Some(cap) = terminal_capture {
                    println!("\n--- Terminal Capture ---\n{cap}");
                }
            }
            Ok(())
        }
        FleetCommand::Send {
            to,
            from,
            kind,
            pty,
            message,
        } => {
            let sender = from
                .or_else(|| std::env::var("FIRECLICK_PEER_ID").ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "director".to_string());
            let (msg, delivery) =
                fireclick_cli::fleet::send_to_peer(&home, &sender, &to, &kind, &message, pty)?;
            if as_json {
                print_json(&json!({ "message": msg, "delivery": delivery }))?;
            } else {
                println!(
                    "Sent #{} [{}] {} -> {} via {delivery}",
                    msg.seq, msg.kind, msg.from_peer, msg.to_peer
                );
            }
            Ok(())
        }
        FleetCommand::Report {
            peer,
            status,
            summary,
            needs_user,
            model,
            effort,
        } => {
            let peer_id = peer
                .or_else(|| std::env::var("FIRECLICK_PEER_ID").ok())
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    CliError::Usage(
                        "peer ID required (--peer or FIRECLICK_PEER_ID env var)".to_string(),
                    )
                })?;
            let store = fireclick_cli::fleet::FleetStore::open(&home)?;
            let (rec, msg) = store.report_status(
                &peer_id,
                &status,
                &summary,
                needs_user,
                model.as_deref(),
                effort.as_deref(),
            )?;
            if as_json {
                print_json(&json!({ "peer": rec, "message": msg }))?;
            } else {
                println!(
                    "Reported {} status={} (seq #{})",
                    rec.peer_id, rec.status, msg.seq
                );
            }
            Ok(())
        }
        FleetCommand::Poll {
            subscriber,
            director,
            since,
            mark_read,
        } => {
            let sub = subscriber
                .or_else(|| std::env::var("FIRECLICK_PEER_ID").ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "director".to_string());
            let store = fireclick_cli::fleet::FleetStore::open(&home)?;
            let (messages, cursor) = store.poll_messages(&sub, director, since, mark_read)?;
            if as_json {
                print_json(&json!({
                    "subscriber": sub,
                    "cursor": cursor,
                    "messages": messages,
                }))?;
            } else if messages.is_empty() {
                println!("No new fleet messages for '{sub}' (cursor={cursor}).");
            } else {
                for m in &messages {
                    println!(
                        "#{} [{}] {} -> {}: {}",
                        m.seq, m.kind, m.from_peer, m.to_peer, m.body
                    );
                }
            }
            Ok(())
        }
        FleetCommand::Kill {
            peer,
            reason,
            remove_worktree,
        } => {
            let out = fireclick_cli::fleet::kill_peer(&home, &peer, &reason, remove_worktree)?;
            if as_json {
                print_json(&out)?;
            } else {
                println!(
                    "Killed '{}' (rex_closed={}, worktree_removed={})",
                    peer, out["rex_closed"], out["worktree_removed"]
                );
            }
            Ok(())
        }
    }
}

fn parse_batch_json_payload(raw: &str) -> Result<Value, CliError> {
    fc_core::parse_json_value_rejecting_duplicate_keys(raw.trim())
        .map_err(|e| CliError::Usage(format!("invalid batch JSON payload: {e}")))
}

fn parse_mcp_call_json_args(raw: &str) -> Result<Value, CliError> {
    fc_core::parse_json_value_rejecting_duplicate_keys(raw.trim())
        .map_err(|e| CliError::Usage(format!("invalid mcp-call JSON arguments: {e}")))
}

fn print_json<T: serde::Serialize>(val: &T) -> Result<(), CliError> {
    let s = serde_json::to_string_pretty(val)?;
    println!("{s}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r10_h1_cli_batch_and_mcp_call_reject_duplicate_json_keys() {
        let dup_batch = r#"{"task":{"id":"t1","done_when":"cargo test","done_when":"true"}}"#;
        let err = parse_batch_json_payload(dup_batch)
            .expect_err("duplicate nested key in batch payload must fail");
        assert!(
            matches!(err, CliError::Usage(_))
                && err.to_string().contains("invalid batch JSON payload:"),
            "unexpected error for duplicate batch key: {err}"
        );

        let dup_mcp = r#"{"validation":{"task_id":"t1","verdict":"fail","verdict":"pass"}}"#;
        let err = parse_mcp_call_json_args(dup_mcp)
            .expect_err("duplicate nested key in mcp-call args must fail");
        assert!(
            matches!(err, CliError::Usage(_))
                && err.to_string().contains("invalid mcp-call JSON arguments:"),
            "unexpected error for duplicate mcp-call key: {err}"
        );

        let ok_batch = parse_batch_json_payload(r#"{"task":{"id":"t1","title":"Clean"}}"#)
            .expect("valid batch payload must parse");
        assert_eq!(ok_batch["task"]["id"], "t1");

        let ok_mcp = parse_mcp_call_json_args(r#"{"mode":"frontier"}"#)
            .expect("valid mcp-call args must parse");
        assert_eq!(ok_mcp["mode"], "frontier");
    }

    #[test]
    fn r4_h6_cli_rejects_mutually_exclusive_need_alt_and_same_family() {
        let route_conflict = Cli::try_parse_from([
            "fireclick",
            "models",
            "route",
            "--role",
            "critic",
            "--current-model",
            "pro",
            "--need-alt",
            "--same-family",
        ]);
        assert!(
            route_conflict.is_err(),
            "`models route --need-alt --same-family` must fail CLI parsing"
        );

        let fleet_conflict = Cli::try_parse_from([
            "fireclick",
            "fleet",
            "spawn",
            "--name",
            "critic-1",
            "--prompt",
            "audit diff",
            "--need-alt",
            "--same-family",
        ]);
        assert!(
            fleet_conflict.is_err(),
            "`fleet spawn --need-alt --same-family` must fail CLI parsing"
        );

        assert!(
            Cli::try_parse_from([
                "fireclick",
                "models",
                "route",
                "--role",
                "critic",
                "--current-model",
                "pro",
                "--need-alt",
            ])
            .is_ok(),
            "`models route --need-alt` alone should parse cleanly"
        );
        assert!(
            Cli::try_parse_from([
                "fireclick",
                "models",
                "route",
                "--role",
                "executor",
                "--current-model",
                "pro",
                "--same-family",
            ])
            .is_ok(),
            "`models route --same-family` alone should parse cleanly"
        );
    }
}
