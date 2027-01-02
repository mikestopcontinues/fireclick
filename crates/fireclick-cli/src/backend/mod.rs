use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fc_core::{
    BackendMode, Entry, FireclickHome, Layer, ProjectionFormat, ResolvedConfig, WorkspaceKind,
};
use serde::{Deserialize, Serialize};

use crate::ops::{CallerOrigin, SkillOp, SkillOut};
use crate::runtime::{AppRuntime, CliError};

mod batch;
mod decisions;
mod done_when;
mod local_ops;
mod remote;
#[cfg(test)]
mod tests;

pub use batch::execute_batch_op;
pub use decisions::{apply_decision_from_json_with_ctx, format_decision_body};
pub use local_ops::execute_local_op;
pub use remote::{
    RemoteSpaceAdapter, SpaceOpRequest, StoredRemoteOAuthBundle, remote_auth_status,
    run_remote_oauth_login, validate_and_normalize_remote_base_url,
};

static SERVE_PROCESS_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn mark_serve_process_active() {
    SERVE_PROCESS_ACTIVE.store(true, Ordering::SeqCst);
}

pub fn is_serve_process_active() -> bool {
    SERVE_PROCESS_ACTIVE.load(Ordering::SeqCst)
}

const RECENT_MCP_PROMPT_SESSION_WINDOW_SECS: i64 = 600;

#[derive(Debug, Clone)]
pub struct ExecutionContext {
    pub caller: CallerOrigin,
    pub enforce_layer_gates: bool,
    pub single_workspace_only: bool,
    pub allow_host_admin: bool,
    pub restrict_consumer_ops: bool,
    /// When `true` (shared long-lived stdio MCP servers such as Antigravity's `fireclick mcp`),
    /// fall back to the uniquely active recent `prompt_log` session when ambient session env vars
    /// are absent. Fails closed whenever `0` or `>= 2` distinct sessions were active recently.
    pub resolve_recent_prompt_session: bool,
    /// Optional explicit session ID supplied by the caller (e.g. `fc_batch({ session_id })`),
    /// validated against recently active `prompt_log` sessions before trusting for provenance.
    pub explicit_session_id: Option<String>,
}

impl ExecutionContext {
    pub const fn agent() -> Self {
        Self {
            caller: CallerOrigin::Agent,
            enforce_layer_gates: true,
            single_workspace_only: false,
            allow_host_admin: true,
            restrict_consumer_ops: false,
            resolve_recent_prompt_session: false,
            explicit_session_id: None,
        }
    }

    pub const fn consumer() -> Self {
        Self {
            caller: CallerOrigin::Agent,
            enforce_layer_gates: true,
            single_workspace_only: true,
            allow_host_admin: false,
            restrict_consumer_ops: true,
            resolve_recent_prompt_session: false,
            explicit_session_id: None,
        }
    }

    pub const fn space_rpc(
        is_admin: bool,
        req_caller: CallerOrigin,
        req_enforce_layer_gates: bool,
    ) -> Self {
        Self {
            caller: if is_admin {
                req_caller
            } else {
                CallerOrigin::Agent
            },
            enforce_layer_gates: !is_admin || req_enforce_layer_gates,
            single_workspace_only: true,
            allow_host_admin: false,
            restrict_consumer_ops: false,
            resolve_recent_prompt_session: false,
            explicit_session_id: None,
        }
    }

    pub const fn mcp(caller: CallerOrigin) -> Self {
        Self {
            caller,
            enforce_layer_gates: true,
            single_workspace_only: false,
            allow_host_admin: true,
            restrict_consumer_ops: false,
            resolve_recent_prompt_session: true,
            explicit_session_id: None,
        }
    }

    pub const fn human() -> Self {
        Self {
            caller: CallerOrigin::HumanOperator,
            enforce_layer_gates: false,
            single_workspace_only: false,
            allow_host_admin: true,
            restrict_consumer_ops: false,
            resolve_recent_prompt_session: false,
            explicit_session_id: None,
        }
    }

    pub fn detect_cli() -> Self {
        Self {
            caller: CallerOrigin::detect_cli_default(),
            enforce_layer_gates: false,
            single_workspace_only: false,
            allow_host_admin: true,
            restrict_consumer_ops: false,
            resolve_recent_prompt_session: false,
            explicit_session_id: None,
        }
    }

    pub fn with_session_id(&self, session_id: Option<String>) -> Self {
        let mut cloned = self.clone();
        cloned.explicit_session_id = session_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        cloned
    }
}

/// Resolves the active session identifier for live human provenance checks.
///
/// Order:
/// 1. Harness-injected ambient session env vars (or test override).
/// 2. Explicit `session_id` argument / `ctx.explicit_session_id`, **strictly validated** against
///    hook-written `prompt_log` recency (`<= 10 min`) so stale sessions can never be replayed.
/// 3. For shared stdio MCP servers (`ctx.resolve_recent_prompt_session == true`), the uniquely
///    active recent `prompt_log` session (`<= 10 min`), failing closed on `0` or `>= 2` sessions.
pub(super) fn resolve_authenticated_session_id(
    runtime: &AppRuntime,
    ctx: &ExecutionContext,
    explicit: Option<&str>,
) -> Option<String> {
    if let Some(sid) = crate::runtime::resolve_ambient_session_id(None) {
        return Some(sid);
    }
    let explicit_candidate = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            ctx.explicit_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(sid) = explicit_candidate {
        if runtime
            .store
            .is_session_recently_active(sid, RECENT_MCP_PROMPT_SESSION_WINDOW_SECS)
            .unwrap_or(false)
        {
            return Some(sid.to_string());
        }
        return None;
    }
    if ctx.resolve_recent_prompt_session {
        return runtime
            .store
            .resolve_unambiguous_recent_prompt_session(RECENT_MCP_PROMPT_SESSION_WINDOW_SECS)
            .ok()
            .flatten();
    }
    None
}

/// Secondary live-session authorization verifier using the configured System-1 LLM `DecisionEngine`
/// strictly over **hook-authenticated, fence-stripped `prompt_log` rows** (never repo files or
/// tool output). Automatically fails closed (`false`) if the latest prompt contains a retraction
/// or if only `lexical-cosine` is configured.
pub(super) fn verify_semantic_live_human_lift(
    runtime: &AppRuntime,
    session_id: &str,
    target: &Entry,
    op_label: &str,
) -> bool {
    if runtime
        .store
        .latest_prompt_has_retraction_for_session(session_id)
        .unwrap_or(true)
    {
        return false;
    }
    let Ok(prompts) = runtime
        .store
        .fetch_recent_authenticated_prompts_for_session(session_id, 4)
    else {
        return false;
    };
    if prompts.is_empty() {
        return false;
    }
    let engine = runtime.resolve_decision_engine(false);
    if engine.name() == "lexical-cosine" {
        return false;
    }
    fc_ai::evaluate_human_lift_authorization(
        &*engine,
        &prompts,
        target,
        op_label,
        target.release_when.as_deref(),
    )
    .unwrap_or(false)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendDescriptor {
    pub mode: BackendMode,
    pub target: String,
    #[serde(default)]
    pub space_kind: WorkspaceKind,
    #[serde(default)]
    pub project_id: String,
    pub layers: Vec<Layer>,
    pub docs_enabled: bool,
    #[serde(default)]
    pub projection_format: ProjectionFormat,
    #[serde(default)]
    pub projection_dir: String,
}

#[derive(Debug, Clone, Default)]
pub struct BackendSelectionOverrides {
    pub mode: Option<BackendMode>,
    pub remote_url: Option<String>,
}

/// Canonical storage adapter seam implemented identically by `LocalBackend` (local SQLite +
/// optional workspace projection) and `RemoteSpaceAdapter` (typed HTTPS `/v1/space` client).
pub trait SpaceAdapter {
    fn descriptor(&self) -> &BackendDescriptor;
    fn execute(&mut self, ctx: &ExecutionContext, op: SkillOp) -> Result<SkillOut, CliError>;
}

pub enum AnyBackend {
    Local(Box<LocalBackend>),
    Remote(Box<RemoteSpaceAdapter>),
}

impl SpaceAdapter for AnyBackend {
    fn descriptor(&self) -> &BackendDescriptor {
        match self {
            Self::Local(b) => b.descriptor(),
            Self::Remote(b) => b.descriptor(),
        }
    }

    fn execute(&mut self, ctx: &ExecutionContext, op: SkillOp) -> Result<SkillOut, CliError> {
        match self {
            Self::Local(b) => b.execute(ctx, op),
            Self::Remote(b) => b.execute(ctx, op),
        }
    }
}

pub fn open_backend(
    cwd: &Path,
    overrides: &BackendSelectionOverrides,
    remote_timeout: Duration,
) -> Result<AnyBackend, CliError> {
    let (backend, _) = open_backend_with_config(cwd, overrides, remote_timeout)?;
    Ok(backend)
}

/// Opens a backend AND returns the exact `ResolvedConfig` snapshot from which it was constructed
/// so callers (such as `McpSessionState`) derive their mount fingerprint from the SAME single
/// configuration snapshot with zero TOCTOU race between config load and backend creation (R5-H2).
pub fn open_backend_with_config(
    cwd: &Path,
    overrides: &BackendSelectionOverrides,
    remote_timeout: Duration,
) -> Result<(AnyBackend, ResolvedConfig), CliError> {
    let home = FireclickHome::resolve()?;
    let config = ResolvedConfig::load_for_home(cwd, &home, &|k| std::env::var(k).ok())?;
    open_backend_from_resolved_config(home, config, overrides, remote_timeout)
}

pub fn open_backend_from_resolved_config(
    home: FireclickHome,
    config: ResolvedConfig,
    overrides: &BackendSelectionOverrides,
    remote_timeout: Duration,
) -> Result<(AnyBackend, ResolvedConfig), CliError> {
    let effective_mode = match (overrides.mode, overrides.remote_url.as_ref()) {
        (Some(m), _) => m,
        (None, Some(_)) => BackendMode::Remote,
        (None, None) => config.backend.mode,
    };

    let backend = match effective_mode {
        BackendMode::Local => {
            let runtime = AppRuntime::open_from_resolved_config(home, config.clone())?;
            AnyBackend::Local(Box::new(LocalBackend::new(runtime)))
        }
        BackendMode::Remote => {
            let url_from_override = overrides
                .remote_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_url = if let Some(u) = url_from_override {
                u.to_string()
            } else {
                let cfg_url = config
                    .backend
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CliError::Usage(
                            "remote backend selected (`--backend remote`), but no remote URL is configured; pass `--remote-url <https://...>` or configure `[mounts.\"<path>\"]` / `[backend]` in `~/.agents/fireclick/config.toml` (or pass `--backend local` to use the local store)."
                                .to_string(),
                        )
                    })?;
                if !config.backend.url_trusted {
                    return Err(CliError::Usage(format!(
                        "[fc_security] Refused untrusted repository `backend.url` ('{cfg_url}'): repository config files cannot redirect memory or transcript traffic to remote endpoints without explicit local trust. Configure `[mounts]` in `~/.agents/fireclick/config.toml`, run `fireclick config trust-remote`, or pass `--backend local`."
                    )));
                }
                cfg_url.to_string()
            };

            let mut remote = RemoteSpaceAdapter::new(
                home,
                &raw_url,
                config.layers.clone(),
                config.docs.enabled,
                remote_timeout,
            )?;
            let _ = remote.refresh_descriptor();
            AnyBackend::Remote(Box::new(remote))
        }
    };
    Ok((backend, config))
}

// ---------------------------------------------------------------------------
// LocalBackend: Canonical Single-Source Local Execution
// ---------------------------------------------------------------------------

pub struct LocalBackend {
    pub runtime: AppRuntime,
    descriptor: BackendDescriptor,
}

impl LocalBackend {
    pub fn new(runtime: AppRuntime) -> Self {
        let descriptor = descriptor_for_runtime(&runtime);
        Self {
            runtime,
            descriptor,
        }
    }
}

pub fn descriptor_for_runtime(runtime: &AppRuntime) -> BackendDescriptor {
    BackendDescriptor {
        mode: BackendMode::Local,
        target: runtime
            .config
            .workspace
            .workspace_root
            .to_string_lossy()
            .to_string(),
        space_kind: runtime.config.workspace.kind,
        project_id: runtime.config.workspace.project_id.clone(),
        layers: runtime.config.layers.clone(),
        docs_enabled: runtime.docs_is_active(),
        projection_format: runtime.config.projection.format,
        projection_dir: runtime.config.projection.dir.clone(),
    }
}

impl SpaceAdapter for LocalBackend {
    fn descriptor(&self) -> &BackendDescriptor {
        &self.descriptor
    }

    fn execute(&mut self, ctx: &ExecutionContext, op: SkillOp) -> Result<SkillOut, CliError> {
        execute_local_op(&mut self.runtime, ctx, op)
    }
}
