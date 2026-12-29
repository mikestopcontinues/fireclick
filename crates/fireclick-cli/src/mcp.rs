use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use fc_core::{BackendMode, Layer};
use serde_json::{Value, json};

use crate::backend::{
    AnyBackend, BackendDescriptor, BackendSelectionOverrides, ExecutionContext, SpaceAdapter,
    descriptor_for_runtime, execute_local_op, open_backend_with_config,
};
use crate::code_mode::{
    build_code_mode_hot3_tool_schemas, build_code_mode_tool_schemas_for_runtime,
};
use crate::ops::{CallerOrigin, SkillOp};
use crate::registry::{AccessProfile, authorize_op, build_core4_tool_schemas};
use crate::runtime::{
    AppRuntime, CliError, ToolArchMode, canonical_git_repo_root_if_worktree_container,
    collapse_worktree_container_roots, detect_active_harness_id, exp_output_compress_enabled,
    exp_subtractive_diet_enabled, is_plugin_install_dir, is_plugin_install_dir_path,
    resolve_effective_cwd, resolve_git_repo_root_for_path,
};

pub use crate::registry::{
    attach_mcp_tool_annotations, build_docs_tool_schemas, build_remote_tool_schemas,
    remote_server_instructions,
};

const MAX_CACHED_WORKSPACE_BACKENDS: usize = 16;
const MCP_BACKEND_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RpcFraming {
    Newline,
    ContentLength,
}

pub fn run_mcp_stdio(explicit_cwd: Option<&Path>) -> Result<(), CliError> {
    run_mcp_stdio_with_overrides(explicit_cwd, &BackendSelectionOverrides::default())
}

pub fn run_mcp_stdio_with_overrides(
    explicit_cwd: Option<&Path>,
    overrides: &BackendSelectionOverrides,
) -> Result<(), CliError> {
    let cwd = resolve_effective_cwd(explicit_cwd, None);

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    // Never open or create a SQLite store inside a global plugin install directory
    // (such as `~/.gemini/config/plugins/fireclick`) before a real project root arrives via
    // `roots/list` or an explicit tool `cwd`.
    if explicit_cwd.is_none()
        && overrides.mode.is_none()
        && overrides.remote_url.is_none()
        && is_plugin_install_dir_path(&cwd)
    {
        return serve_mcp_stream_unbound_plugin(&cwd, overrides, &mut reader, &mut writer);
    }

    let (backend, resolved_cfg) = open_backend_with_config(&cwd, overrides, MCP_BACKEND_TIMEOUT)?;
    let canon_dir = std::fs::canonicalize(&cwd).unwrap_or(cwd);
    let mut state =
        McpSessionState::new_backend(backend, canon_dir, &resolved_cfg, overrides.clone());
    serve_mcp_stream_with_state(&mut state, &mut reader, &mut writer)
}

pub fn serve_mcp_stream<R: BufRead, W: Write>(
    runtime: &mut AppRuntime,
    reader: &mut R,
    writer: &mut W,
) -> Result<(), CliError> {
    let mut state = McpSessionState::new_borrowed(runtime);
    serve_mcp_stream_with_state(&mut state, reader, writer)
}

fn serve_mcp_stream_unbound_plugin<R: BufRead, W: Write>(
    plugin_dir: &Path,
    overrides: &BackendSelectionOverrides,
    reader: &mut R,
    writer: &mut W,
) -> Result<(), CliError> {
    let mut state =
        McpSessionState::new_unbound_plugin(plugin_dir.to_path_buf(), overrides.clone());
    serve_mcp_stream_with_state(&mut state, reader, writer)
}

enum DefaultBackendSlot<'a> {
    BorrowedLocal(&'a mut AppRuntime),
    Owned(Box<AnyBackend>),
    UnboundPluginDir(PathBuf),
    BindError { root: PathBuf, error: String },
}

impl DefaultBackendSlot<'_> {
    fn descriptor(&self) -> Option<BackendDescriptor> {
        match self {
            Self::BorrowedLocal(rt) => Some(descriptor_for_runtime(rt)),
            Self::Owned(b) => Some(b.descriptor().clone()),
            Self::UnboundPluginDir(_) | Self::BindError { .. } => None,
        }
    }

    fn as_local_ref(&self) -> Option<&AppRuntime> {
        match self {
            Self::BorrowedLocal(rt) => Some(rt),
            Self::Owned(b) => match b.as_ref() {
                AnyBackend::Local(lb) => Some(&lb.runtime),
                AnyBackend::Remote(_) => None,
            },
            Self::UnboundPluginDir(_) | Self::BindError { .. } => None,
        }
    }

    fn display_root(&self) -> PathBuf {
        match self {
            Self::BorrowedLocal(rt) => rt.config.workspace.workspace_root.clone(),
            Self::Owned(b) => match b.as_ref() {
                AnyBackend::Local(lb) => lb.runtime.config.workspace.workspace_root.clone(),
                AnyBackend::Remote(rb) => PathBuf::from(&rb.descriptor().target),
            },
            Self::UnboundPluginDir(p) => p.clone(),
            Self::BindError { root, .. } => root.clone(),
        }
    }

    fn bind_error(&self) -> Option<(&Path, &str)> {
        match self {
            Self::BindError { root, error } => Some((root.as_path(), error.as_str())),
            Self::BorrowedLocal(_) | Self::Owned(_) | Self::UnboundPluginDir(_) => None,
        }
    }

    fn local_store_dir(&self) -> Option<PathBuf> {
        self.as_local_ref()
            .map(|rt| rt.config.workspace.store_dir.clone())
    }

    fn execute(&mut self, ctx: ExecutionContext, op: SkillOp) -> Result<Value, CliError> {
        match self {
            Self::BorrowedLocal(rt) => {
                rt.sync_projection_on_open()?;
                Ok(execute_local_op(rt, &ctx, op)?.into_json())
            }
            Self::Owned(b) => {
                if let AnyBackend::Local(lb) = b.as_mut() {
                    lb.runtime.sync_projection_on_open()?;
                }
                Ok(b.execute(&ctx, op)?.into_json())
            }
            Self::UnboundPluginDir(_) => Err(CliError::Usage(
                "workspace is not bound to a project directory".into(),
            )),
            Self::BindError { root, error } => Err(CliError::Usage(format!(
                "workspace root '{}' failed to bind: {error}",
                root.display()
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BackendMountFingerprint {
    mode: fc_core::BackendMode,
    url: Option<String>,
    url_trusted: bool,
    layers: Vec<fc_core::Layer>,
    docs_enabled: bool,
    projection_format: fc_core::ProjectionFormat,
    projection_dir: String,
    workspace_kind: fc_core::WorkspaceKind,
}

fn fingerprint_from_resolved_config(
    cfg: &fc_core::ResolvedConfig,
    overrides: &BackendSelectionOverrides,
) -> BackendMountFingerprint {
    let override_url = overrides
        .remote_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mode = match (overrides.mode, override_url) {
        (Some(m), _) => m,
        (None, Some(_)) => fc_core::BackendMode::Remote,
        (None, None) => cfg.backend.mode,
    };
    let (url, url_trusted) = if let Some(u) = override_url {
        (Some(fc_core::normalize_remote_base_url(u)), true)
    } else {
        (
            cfg.backend
                .url
                .as_deref()
                .map(fc_core::normalize_remote_base_url),
            cfg.backend.url_trusted,
        )
    };
    BackendMountFingerprint {
        mode,
        url,
        url_trusted,
        layers: cfg.layers.clone(),
        docs_enabled: cfg.docs.enabled,
        projection_format: cfg.projection.format,
        projection_dir: cfg.projection.dir.clone(),
        workspace_kind: cfg.workspace.kind,
    }
}

fn resolve_backend_mount_fingerprint(
    ws_root: &Path,
    overrides: &BackendSelectionOverrides,
) -> Result<BackendMountFingerprint, String> {
    let home = fc_core::FireclickHome::resolve().map_err(|e| e.to_string())?;
    let cfg = fc_core::ResolvedConfig::load_for_home(ws_root, &home, &|k| std::env::var(k).ok())
        .map_err(|e| e.to_string())?;
    Ok(fingerprint_from_resolved_config(&cfg, overrides))
}

struct McpSessionState<'a> {
    default_slot: DefaultBackendSlot<'a>,
    default_workspace_dir: Option<PathBuf>,
    default_backend_fp: Option<BackendMountFingerprint>,
    default_is_plugin_dir: bool,
    initial_plugin_dir: Option<PathBuf>,
    bound_from_roots: bool,
    overrides: BackendSelectionOverrides,
    workspace_roots: Vec<PathBuf>,
    cached_backends: BTreeMap<PathBuf, (Option<BackendMountFingerprint>, AnyBackend)>,
    cache_order: VecDeque<PathBuf>,
    client_supports_roots: bool,
    pending_roots_req_id: Option<String>,
    next_server_req_id: u64,
}

impl<'a> McpSessionState<'a> {
    fn new_borrowed(default_runtime: &'a mut AppRuntime) -> Self {
        let default_is_plugin_dir = is_plugin_install_dir(&default_runtime.config.workspace);
        let initial_plugin_dir =
            default_is_plugin_dir.then(|| default_runtime.config.workspace.workspace_root.clone());
        let default_workspace_dir = (!default_is_plugin_dir).then(|| {
            std::fs::canonicalize(&default_runtime.config.workspace.workspace_root)
                .unwrap_or_else(|_| default_runtime.config.workspace.workspace_root.clone())
        });
        let default_backend_fp = Some(BackendMountFingerprint {
            mode: default_runtime.config.backend.mode,
            url: default_runtime
                .config
                .backend
                .url
                .as_deref()
                .map(fc_core::normalize_remote_base_url),
            url_trusted: default_runtime.config.backend.url_trusted,
            layers: default_runtime.config.layers.clone(),
            docs_enabled: default_runtime.config.docs.enabled,
            projection_format: default_runtime.config.projection.format,
            projection_dir: default_runtime.config.projection.dir.clone(),
            workspace_kind: default_runtime.config.workspace.kind,
        });
        Self {
            default_slot: DefaultBackendSlot::BorrowedLocal(default_runtime),
            default_workspace_dir,
            default_backend_fp,
            default_is_plugin_dir,
            initial_plugin_dir,
            bound_from_roots: false,
            overrides: BackendSelectionOverrides::default(),
            workspace_roots: Vec::new(),
            cached_backends: BTreeMap::new(),
            cache_order: VecDeque::new(),
            client_supports_roots: false,
            pending_roots_req_id: None,
            next_server_req_id: 1,
        }
    }

    fn new_backend(
        backend: AnyBackend,
        bound_dir: PathBuf,
        resolved_cfg: &fc_core::ResolvedConfig,
        overrides: BackendSelectionOverrides,
    ) -> Self {
        let default_is_plugin_dir = match &backend {
            AnyBackend::Local(lb) => is_plugin_install_dir(&lb.runtime.config.workspace),
            AnyBackend::Remote(_) => false,
        };
        let initial_plugin_dir = default_is_plugin_dir.then(|| bound_dir.clone());
        let default_workspace_dir = (!default_is_plugin_dir).then(|| {
            let dir = match &backend {
                AnyBackend::Local(lb) => lb.runtime.config.workspace.workspace_root.clone(),
                AnyBackend::Remote(_) => bound_dir,
            };
            std::fs::canonicalize(&dir).unwrap_or(dir)
        });
        // R5-H2: Derive fingerprint from the EXACT same `ResolvedConfig` snapshot that constructed
        // `backend` so a config change mid-binding can NEVER pair an obsolete backend with a fresh
        // fingerprint!
        let default_backend_fp = (!default_is_plugin_dir)
            .then(|| fingerprint_from_resolved_config(resolved_cfg, &overrides));
        Self {
            default_slot: DefaultBackendSlot::Owned(Box::new(backend)),
            default_workspace_dir,
            default_backend_fp,
            default_is_plugin_dir,
            initial_plugin_dir,
            bound_from_roots: false,
            overrides,
            workspace_roots: Vec::new(),
            cached_backends: BTreeMap::new(),
            cache_order: VecDeque::new(),
            client_supports_roots: false,
            pending_roots_req_id: None,
            next_server_req_id: 1,
        }
    }

    fn new_unbound_plugin(plugin_dir: PathBuf, overrides: BackendSelectionOverrides) -> Self {
        Self {
            default_slot: DefaultBackendSlot::UnboundPluginDir(plugin_dir.clone()),
            default_workspace_dir: None,
            default_backend_fp: None,
            default_is_plugin_dir: true,
            initial_plugin_dir: Some(plugin_dir),
            bound_from_roots: false,
            overrides,
            workspace_roots: Vec::new(),
            cached_backends: BTreeMap::new(),
            cache_order: VecDeque::new(),
            client_supports_roots: false,
            pending_roots_req_id: None,
            next_server_req_id: 1,
        }
    }

    fn is_ambiguous_multi_root(&self) -> bool {
        self.workspace_roots.len() > 1
    }

    fn set_workspace_roots(&mut self, dirs: Vec<PathBuf>) {
        let mut unique = Vec::new();
        for dir in dirs {
            if is_plugin_install_dir_path(&dir) {
                continue;
            }
            let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
            if !unique.contains(&canon) {
                unique.push(canon);
            }
        }
        self.workspace_roots = collapse_worktree_container_roots(unique);
        if self.workspace_roots.is_empty() {
            if self.bound_from_roots || self.initial_plugin_dir.is_some() {
                let fallback_dir = self
                    .initial_plugin_dir
                    .clone()
                    .unwrap_or_else(|| self.default_slot.display_root());
                self.default_slot = DefaultBackendSlot::UnboundPluginDir(fallback_dir);
                self.default_workspace_dir = None;
                self.default_backend_fp = None;
                self.default_is_plugin_dir = true;
                self.bound_from_roots = false;
            }
        } else if self.workspace_roots.len() == 1 {
            let only = self.workspace_roots[0].clone();
            self.try_rebind_default(&only);
        } else {
            // R3-M5: On transition to multi-root, clear any single-root default binding so
            // subsequent calls cannot fall back to an obsolete single-workspace default.
            if self.bound_from_roots || self.initial_plugin_dir.is_some() {
                let fallback_dir = self
                    .initial_plugin_dir
                    .clone()
                    .unwrap_or_else(|| self.default_slot.display_root());
                self.default_slot = DefaultBackendSlot::UnboundPluginDir(fallback_dir);
                self.default_is_plugin_dir = true;
            }
            self.default_workspace_dir = None;
            self.default_backend_fp = None;
        }
    }

    /// When multiple workspaces are attached to one MCP session and the caller omitted `cwd`,
    /// inspect absolute file paths in tool arguments (such as `anchors`, `path`, `file_path`,
    /// `paths`, or `soft_claim_paths`). Returns `Some(root)` only when every matched absolute
    /// path unambiguously belongs to the same single workspace root.
    fn infer_root_from_tool_args(&self, args: &Value) -> Option<PathBuf> {
        if self.workspace_roots.len() <= 1 {
            return None;
        }
        let mut raw_paths = Vec::new();
        collect_abs_paths_from_mcp_args(args, &mut raw_paths);
        if raw_paths.is_empty() {
            return None;
        }
        let mut matched_root: Option<PathBuf> = None;
        for raw in raw_paths {
            let Some(root) = match_path_to_workspace_root(&raw, &self.workspace_roots) else {
                continue;
            };
            match &matched_root {
                None => matched_root = Some(root),
                Some(prev) if prev == &root => {}
                Some(_) => return None,
            }
        }
        matched_root
    }

    fn evict_cached_backend(&mut self, canon: &Path) {
        self.cached_backends.remove(canon);
        self.cache_order.retain(|p| p != canon);
    }

    fn try_rebind_default(&mut self, ws_root: &Path) {
        let canon = std::fs::canonicalize(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
        let current_fp = match resolve_backend_mount_fingerprint(&canon, &self.overrides) {
            Ok(fp) => fp,
            Err(err) => {
                self.evict_cached_backend(&canon);
                self.default_slot = DefaultBackendSlot::BindError {
                    root: canon,
                    error: err,
                };
                self.default_workspace_dir = None;
                self.default_backend_fp = None;
                self.default_is_plugin_dir = false;
                self.bound_from_roots = true;
                return;
            }
        };
        if !self.default_is_plugin_dir
            && self.default_workspace_dir.as_deref() == Some(&canon)
            && self.default_backend_fp.as_ref() == Some(&current_fp)
        {
            return;
        }
        // Invalidate any cached entry for this path when re-opening after a mount/config change.
        self.evict_cached_backend(&canon);
        match open_backend_with_config(&canon, &self.overrides, MCP_BACKEND_TIMEOUT) {
            Ok((rebound, opened_cfg)) => {
                let opened_fp = fingerprint_from_resolved_config(&opened_cfg, &self.overrides);
                let is_plugin = match &rebound {
                    AnyBackend::Local(lb) => is_plugin_install_dir(&lb.runtime.config.workspace),
                    AnyBackend::Remote(_) => false,
                };
                if !is_plugin {
                    let bound_dir = match &rebound {
                        AnyBackend::Local(lb) => {
                            std::fs::canonicalize(&lb.runtime.config.workspace.workspace_root)
                                .unwrap_or_else(|_| {
                                    lb.runtime.config.workspace.workspace_root.clone()
                                })
                        }
                        AnyBackend::Remote(_) => canon,
                    };
                    match (&mut self.default_slot, rebound) {
                        (DefaultBackendSlot::BorrowedLocal(rt), AnyBackend::Local(lb)) => {
                            **rt = lb.runtime;
                        }
                        (_, other) => {
                            self.default_slot = DefaultBackendSlot::Owned(Box::new(other));
                        }
                    }
                    self.default_workspace_dir = Some(bound_dir);
                    self.default_backend_fp = Some(opened_fp);
                    self.default_is_plugin_dir = false;
                    self.bound_from_roots = true;
                }
            }
            Err(err) => {
                // Transactional rebinding: never silently keep the previous repository bound
                // when switching to a new root fails (e.g. untrusted remote config or bad path).
                self.default_slot = DefaultBackendSlot::BindError {
                    root: canon,
                    error: err.to_string(),
                };
                self.default_workspace_dir = None;
                self.default_backend_fp = None;
                self.default_is_plugin_dir = false;
                self.bound_from_roots = true;
            }
        }
    }

    /// Revalidates `default_slot`'s effective mount & authorization configuration before EVERY
    /// default-slot execution so a persistent stdio MCP process NEVER sends requests to a removed
    /// or replaced remote mount even without a `roots/list` refresh (R4-H2 + R5-H2).
    fn ensure_default_fresh(&mut self) -> Result<(), CliError> {
        if self.default_is_plugin_dir {
            return Ok(());
        }
        let Some(canon) = self.default_workspace_dir.clone() else {
            return Ok(());
        };
        let current_fp = match resolve_backend_mount_fingerprint(&canon, &self.overrides) {
            Ok(fp) => fp,
            Err(err) => {
                self.evict_cached_backend(&canon);
                self.default_slot = DefaultBackendSlot::BindError {
                    root: canon,
                    error: err.clone(),
                };
                self.default_workspace_dir = None;
                self.default_backend_fp = None;
                return Err(CliError::Usage(err));
            }
        };
        if self.default_backend_fp.as_ref() == Some(&current_fp) {
            return Ok(());
        }
        self.evict_cached_backend(&canon);
        match open_backend_with_config(&canon, &self.overrides, MCP_BACKEND_TIMEOUT) {
            Ok((rebound, opened_cfg)) => {
                let opened_fp = fingerprint_from_resolved_config(&opened_cfg, &self.overrides);
                let bound_dir = match &rebound {
                    AnyBackend::Local(lb) => {
                        std::fs::canonicalize(&lb.runtime.config.workspace.workspace_root)
                            .unwrap_or_else(|_| lb.runtime.config.workspace.workspace_root.clone())
                    }
                    AnyBackend::Remote(_) => canon,
                };
                match (&mut self.default_slot, rebound) {
                    (DefaultBackendSlot::BorrowedLocal(rt), AnyBackend::Local(lb)) => {
                        **rt = lb.runtime;
                    }
                    (_, other) => {
                        self.default_slot = DefaultBackendSlot::Owned(Box::new(other));
                    }
                }
                self.default_workspace_dir = Some(bound_dir);
                self.default_backend_fp = Some(opened_fp);
                Ok(())
            }
            Err(err) => {
                self.default_slot = DefaultBackendSlot::BindError {
                    root: canon,
                    error: err.to_string(),
                };
                self.default_workspace_dir = None;
                self.default_backend_fp = None;
                Err(err)
            }
        }
    }

    fn execute_default(
        &mut self,
        ctx: ExecutionContext,
        op: SkillOp,
    ) -> Result<(Value, Option<PathBuf>), CliError> {
        self.ensure_default_fresh()?;
        let store_dir = self.default_slot.local_store_dir();
        self.default_slot
            .execute(ctx, op)
            .map(|val| (val, store_dir))
    }

    fn build_roots_list_request(&mut self) -> Value {
        let req_id = format!("fc-roots-{}", self.next_server_req_id);
        self.next_server_req_id = self.next_server_req_id.saturating_add(1);
        self.pending_roots_req_id = Some(req_id.clone());
        json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "roots/list",
        })
    }

    fn handle_client_response(&mut self, parsed: &Value) {
        let Some(expected_id) = self.pending_roots_req_id.as_deref() else {
            return;
        };
        if parsed.get("id").and_then(Value::as_str) != Some(expected_id) {
            return;
        }
        self.pending_roots_req_id = None;
        // R2-M6 + R3-M5: On RPC error or malformed roots response, never retain a stale
        // roots-derived binding OR stale inference candidates (`workspace_roots`).
        if parsed.get("error").is_some() {
            self.workspace_roots.clear();
            if self.bound_from_roots || self.initial_plugin_dir.is_some() {
                self.default_slot = DefaultBackendSlot::BindError {
                    root: self.default_slot.display_root(),
                    error: "client `roots/list` refresh returned an RPC error".to_string(),
                };
                self.default_workspace_dir = None;
                self.default_backend_fp = None;
                self.default_is_plugin_dir = false;
            }
            return;
        }
        let Some(roots) = parsed
            .get("result")
            .and_then(|r| r.get("roots"))
            .and_then(Value::as_array)
        else {
            self.workspace_roots.clear();
            if self.bound_from_roots || self.initial_plugin_dir.is_some() {
                self.default_slot = DefaultBackendSlot::BindError {
                    root: self.default_slot.display_root(),
                    error: "client `roots/list` refresh returned malformed response".to_string(),
                };
                self.default_workspace_dir = None;
                self.default_backend_fp = None;
                self.default_is_plugin_dir = false;
            }
            return;
        };
        // R4-M6: Validate EVERY root entry in `roots/list` instead of silently discarding
        // malformed or nonexistent entries via `filter_map` (which could collapse a 2-root session
        // into an unsafe single-root default binding).
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut invalid_roots: Vec<String> = Vec::new();
        for item in roots {
            let Some(raw_uri) = item.get("uri").and_then(Value::as_str) else {
                invalid_roots.push("<missing uri>".to_string());
                continue;
            };
            if let Some(dir) = parse_file_uri_dir(raw_uri) {
                dirs.push(dir);
            } else {
                invalid_roots.push(raw_uri.to_string());
            }
        }
        if !invalid_roots.is_empty() {
            let mut valid_unique = Vec::new();
            for d in dirs {
                if is_plugin_install_dir_path(&d) {
                    continue;
                }
                let canon = std::fs::canonicalize(&d).unwrap_or(d);
                if !valid_unique.contains(&canon) {
                    valid_unique.push(canon);
                }
            }
            self.workspace_roots = collapse_worktree_container_roots(valid_unique);
            self.default_slot = DefaultBackendSlot::BindError {
                root: self.default_slot.display_root(),
                error: format!(
                    "client `roots/list` contained {} unresolved or malformed root(s) ([{}]); pass explicit `cwd` until workspace roots are repaired",
                    invalid_roots.len(),
                    invalid_roots.join(", ")
                ),
            };
            self.default_workspace_dir = None;
            self.default_backend_fp = None;
            self.default_is_plugin_dir = false;
            return;
        }
        // When `fireclick mcp` was already launched inside a real project workspace (not a global
        // plugin install dir) and the client's `roots/list` places that exact project root first
        // followed ONLY by ambient `additionalDirectories` (e.g. `/private/tmp`), keep the project
        // root cleanly bound. If a second genuine project workspace is listed, enforce multi-root!
        if !self.default_is_plugin_dir
            && dirs.len() > 1
            && let Some(ref default_canon) = self.default_workspace_dir
        {
            let first_canon = std::fs::canonicalize(&dirs[0]).unwrap_or_else(|_| dirs[0].clone());
            // R6-H8: Only treat a secondary root as ambient if it is BOTH in an ambient location
            // AND genuinely unconfigured (`WorkspaceKind::GlobalUser` — no `.fireclick/config.toml`,
            // no `.fireclick/entries.jsonl`, no `[mounts]` entry, not a Git repo). A configured
            // project under `/tmp` is a real second workspace and MUST enforce multi-root!
            let home_opt = fc_core::FireclickHome::resolve().ok();
            let rest_are_ambient = dirs[1..].iter().all(|d| {
                if is_plugin_install_dir_path(d) {
                    return true;
                }
                if !crate::runtime::is_non_project_ambient_dir(d) {
                    return false;
                }
                home_opt.as_ref().is_some_and(|home| {
                    fc_core::ResolvedConfig::load_for_home(d, home, &|k| std::env::var(k).ok())
                        .is_ok_and(|cfg| cfg.workspace.is_global_user())
                })
            });
            if &first_canon == default_canon && rest_are_ambient {
                self.workspace_roots = vec![default_canon.clone()];
                return;
            }
        }
        self.set_workspace_roots(dirs);
    }

    fn execute_for_cwd(
        &mut self,
        raw_cwd: &str,
        ctx: ExecutionContext,
        op: SkillOp,
    ) -> Result<(Value, Option<PathBuf>), CliError> {
        if raw_cwd.is_empty() || raw_cwd.chars().all(char::is_whitespace) {
            return Err(CliError::Usage(
                "`cwd` must be a non-empty directory path.".to_string(),
            ));
        }
        // Preserve significant leading/trailing whitespace when the raw path itself exists;
        // only fall back to `.trim()` when the untrimmed path is absent (R6-L11).
        let raw_pb = PathBuf::from(raw_cwd);
        let pb = if raw_pb.is_dir() {
            raw_pb
        } else {
            PathBuf::from(raw_cwd.trim())
        };
        if !pb.is_dir() {
            return Err(CliError::Usage(format!(
                "`cwd` directory does not exist: {}",
                pb.display()
            )));
        }
        let canon_raw = std::fs::canonicalize(&pb).unwrap_or(pb);
        let canon = canonical_git_repo_root_if_worktree_container(&canon_raw).unwrap_or(canon_raw);
        if !self.default_is_plugin_dir && self.default_workspace_dir.as_deref() == Some(&canon) {
            return self.execute_default(ctx, op);
        }
        let current_fp = match resolve_backend_mount_fingerprint(&canon, &self.overrides) {
            Ok(fp) => Some(fp),
            Err(err) => {
                self.evict_cached_backend(&canon);
                return Err(CliError::Usage(err));
            }
        };
        let cache_stale = self
            .cached_backends
            .get(&canon)
            .is_none_or(|(fp, _)| fp != &current_fp);
        if cache_stale {
            self.evict_cached_backend(&canon);
            let (opened, opened_cfg) =
                open_backend_with_config(&canon, &self.overrides, MCP_BACKEND_TIMEOUT)?;
            let opened_fp = Some(fingerprint_from_resolved_config(
                &opened_cfg,
                &self.overrides,
            ));
            while self.cached_backends.len() >= MAX_CACHED_WORKSPACE_BACKENDS {
                if let Some(evict) = self.cache_order.pop_front() {
                    self.cached_backends.remove(&evict);
                } else {
                    break;
                }
            }
            self.cached_backends
                .insert(canon.clone(), (opened_fp, opened));
            self.cache_order.push_back(canon.clone());
        }
        let (_, backend) = self.cached_backends.get_mut(&canon).ok_or_else(|| {
            CliError::Usage(format!(
                "failed to open workspace backend for {}",
                canon.display()
            ))
        })?;
        let store_dir = match backend {
            AnyBackend::Local(lb) => {
                lb.runtime.sync_projection_on_open()?;
                Some(lb.runtime.config.workspace.store_dir.clone())
            }
            AnyBackend::Remote(_) => None,
        };
        let val = backend.execute(&ctx, op)?.into_json();
        Ok((val, store_dir))
    }
}

fn tool_allowed_without_cwd_in_global_plugin_mode(tool_name: &str, args: &Value) -> bool {
    if tool_name == "fc_doctor" {
        return true;
    }
    tool_name == "fc_status"
        && matches!(
            args.get("mode").and_then(Value::as_str),
            Some("portfolio" | "secretary" | "doctor" | "projects")
        )
}

fn attach_local_cwd_property(tools: &mut [Value]) {
    let cwd_prop = json!({
        "type": "string",
        "description": "Optional absolute path to the target workspace/repository directory (required when fireclick mcp is running globally from a plugin install directory)."
    });
    for tool in tools.iter_mut() {
        let Some(schema) = tool
            .as_object_mut()
            .and_then(|obj| obj.get_mut("inputSchema"))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        let props = schema
            .entry("properties".to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(map) = props.as_object_mut()
            && !map.contains_key("cwd")
        {
            map.insert("cwd".to_string(), cwd_prop.clone());
        }
    }
}

fn serve_mcp_stream_with_state<R: BufRead, W: Write>(
    state: &mut McpSessionState<'_>,
    reader: &mut R,
    writer: &mut W,
) -> Result<(), CliError> {
    while let Some((msg_str, framing)) = read_rpc_message(reader)? {
        let parsed: Value = match serde_json::from_str(&msg_str) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {e}"),
                    }
                });
                write_rpc_message(writer, &err_resp, framing)?;
                continue;
            }
        };

        // Handle JSON-RPC responses from the client to server-initiated requests (e.g. `roots/list`).
        if !parsed.is_array()
            && parsed.get("method").is_none()
            && parsed.get("id").is_some()
            && (parsed.get("result").is_some() || parsed.get("error").is_some())
        {
            state.handle_client_response(&parsed);
            continue;
        }

        // Request workspace roots when the client advertises `capabilities.roots`.
        if !parsed.is_array()
            && parsed.get("id").is_none()
            && matches!(
                parsed.get("method").and_then(Value::as_str),
                Some("notifications/initialized" | "notifications/roots/list_changed")
            )
            && state.client_supports_roots
        {
            let req = state.build_roots_list_request();
            write_rpc_message(writer, &req, framing)?;
            continue;
        }

        if let Some(resp) = dispatch_mcp_payload_with_session(state, &parsed, true) {
            write_rpc_message(writer, &resp, framing)?;
        }
    }

    Ok(())
}

/// Dispatches a local coding-harness MCP JSON-RPC payload against an open `AppRuntime`.
pub fn dispatch_mcp_payload(
    runtime: &mut AppRuntime,
    parsed: &Value,
    allow_workspace_rebind: bool,
) -> Option<Value> {
    let mut state = McpSessionState::new_borrowed(runtime);
    dispatch_mcp_payload_with_session(&mut state, parsed, allow_workspace_rebind)
}

/// Dispatches a strict `ConsumerPersonal` MCP JSON-RPC payload for `fireclick serve`'s `POST /mcp`.
/// Workspace-locked (ignores `rootUri`/`workspaceFolders`/`cwd`), serves the curated 4-tool surface,
/// enforces post-normalization `authorize_op(AccessProfile::ConsumerPersonal, ...)` on every tool call,
/// forces `audience = "personal"` on brief requests, and never emits local `fc_code` CAS compression.
pub fn dispatch_consumer_mcp_payload(runtime: &mut AppRuntime, parsed: &Value) -> Option<Value> {
    if let Some(batch) = parsed.as_array() {
        let mut responses = Vec::new();
        for item in batch {
            if let Some(resp) = dispatch_consumer_rpc_request(runtime, item) {
                responses.push(resp);
            }
        }
        if responses.is_empty() {
            None
        } else {
            Some(Value::Array(responses))
        }
    } else {
        dispatch_consumer_rpc_request(runtime, parsed)
    }
}

fn dispatch_consumer_rpc_request(runtime: &mut AppRuntime, req: &Value) -> Option<Value> {
    let req_id = req.get("id").cloned()?;
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").unwrap_or(&Value::Null);

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            let negotiated = match client_ver {
                "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
                _ => "2025-03-26",
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "fireclick",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": remote_server_instructions(
                        &runtime.config.layers,
                        runtime.docs_is_active(),
                    ),
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        })),
        "tools/list" => {
            let tools = build_remote_tool_schemas(&runtime.config.layers, runtime.docs_is_active());
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "tools": tools }
            }))
        }
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);

            let exec_res = (|| -> Result<Value, CliError> {
                if runtime.config.workspace.is_global_user() {
                    return Err(CliError::Usage(
                        "[fc_authz] Consumer /mcp gateway cannot operate on GlobalUser; configure a dedicated workspace first"
                            .into(),
                    ));
                }
                runtime.sync_projection_on_open()?;
                let mut op = SkillOp::from_mcp_call(tool_name, args)?
                    .ok_or_else(|| CliError::Usage(format!("unknown MCP tool '{tool_name}'")))?;
                authorize_op(
                    AccessProfile::ConsumerPersonal,
                    &op,
                    &runtime.config.layers,
                    runtime.docs_is_active(),
                )?;
                if let SkillOp::Search { ref mut payload } = op
                    && let Some(obj) = payload.as_object_mut()
                {
                    obj.insert(
                        "audience".to_string(),
                        Value::String("personal".to_string()),
                    );
                }
                let out = execute_local_op(runtime, &ExecutionContext::consumer(), op)?;
                Ok(out.into_json())
            })();

            match exec_res {
                Ok(val) => {
                    let pretty =
                        serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                    let mut call_result = json!({
                        "content": [{ "type": "text", "text": pretty }],
                        "isError": false,
                    });
                    if val.is_object()
                        && let Some(obj) = call_result.as_object_mut()
                    {
                        obj.insert("structuredContent".to_string(), val);
                    }
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": call_result,
                    }))
                }
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{ "type": "text", "text": err.to_string() }],
                        "isError": true,
                    }
                })),
            }
        }
        "resources/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "resources": [] }
        })),
        "prompts/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "prompts": [] }
        })),
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}"),
            }
        })),
    }
}

fn dispatch_mcp_payload_with_session(
    state: &mut McpSessionState<'_>,
    parsed: &Value,
    allow_workspace_rebind: bool,
) -> Option<Value> {
    if let Some(batch) = parsed.as_array() {
        let mut responses = Vec::new();
        for item in batch {
            if let Some(resp) = dispatch_rpc_request_session(state, item, allow_workspace_rebind) {
                responses.push(resp);
            }
        }
        if responses.is_empty() {
            None
        } else {
            Some(Value::Array(responses))
        }
    } else {
        dispatch_rpc_request_session(state, parsed, allow_workspace_rebind)
    }
}

fn dispatch_rpc_request_session(
    state: &mut McpSessionState<'_>,
    req: &Value,
    allow_workspace_rebind: bool,
) -> Option<Value> {
    let req_id = req.get("id").cloned()?;
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").unwrap_or(&Value::Null);

    match method {
        "initialize" => {
            if allow_workspace_rebind {
                if params
                    .pointer("/capabilities/roots")
                    .is_some_and(Value::is_object)
                {
                    state.client_supports_roots = true;
                }
                let init_roots = extract_init_workspace_roots(params);
                if !init_roots.invalid_roots.is_empty() {
                    // R6-H5: Fail closed on partially invalid `workspaceFolders` just like
                    // `roots/list`, preventing silent collapse of a 2-root session into 1 root.
                    let mut valid_unique = Vec::new();
                    for d in init_roots.valid_roots {
                        if is_plugin_install_dir_path(&d) {
                            continue;
                        }
                        let canon = std::fs::canonicalize(&d).unwrap_or(d);
                        if !valid_unique.contains(&canon) {
                            valid_unique.push(canon);
                        }
                    }
                    state.workspace_roots = collapse_worktree_container_roots(valid_unique);
                    state.default_slot = DefaultBackendSlot::BindError {
                        root: state.default_slot.display_root(),
                        error: format!(
                            "client `initialize` contained {} unresolved or malformed workspace root(s) ([{}]); pass explicit `cwd` until workspace roots are repaired",
                            init_roots.invalid_roots.len(),
                            init_roots.invalid_roots.join(", ")
                        ),
                    };
                    state.default_workspace_dir = None;
                    state.default_backend_fp = None;
                    state.default_is_plugin_dir = false;
                } else if !init_roots.valid_roots.is_empty() {
                    state.set_workspace_roots(init_roots.valid_roots);
                }
            }
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            let negotiated = match client_ver {
                "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
                _ => "2025-03-26",
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "fireclick",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        })),
        "tools/list" => {
            // R6-L9: Revalidate default backend mount/config fingerprint before advertising tools
            // so mount/layer/docs changes reflect immediately without waiting for `tools/call`.
            if !state.default_is_plugin_dir && !state.is_ambiguous_multi_root() {
                let _ = state.ensure_default_fresh();
            }
            let mut tools = if state.default_is_plugin_dir || state.is_ambiguous_multi_root() {
                let all_layers = [Layer::Knowledge, Layer::Tasks, Layer::Workflow];
                let mut base = build_enabled_tool_schemas(&all_layers);
                attach_local_cwd_property(&mut base);
                base
            } else if let Some(rt) = state.default_slot.as_local_ref() {
                let mut base = build_enabled_tool_schemas_for_runtime(rt);
                if rt.docs_is_active()
                    && rt.config.layers.contains(&Layer::Knowledge)
                    && rt.effective_tool_arch_mode() != ToolArchMode::Core4
                {
                    base.extend(build_docs_tool_schemas());
                }
                if allow_workspace_rebind {
                    attach_local_cwd_property(&mut base);
                }
                base
            } else if let Some(desc) = state.default_slot.descriptor() {
                let mut base = build_core4_tool_schemas(&desc.layers, desc.docs_enabled);
                if desc.docs_enabled && desc.layers.contains(&Layer::Knowledge) {
                    // `fc_search` + `fc_batch` already expose docs; include `fc_docs_read` for ergonomic note reading.
                    if let Some(read_schema) = build_docs_tool_schemas()
                        .into_iter()
                        .find(|t| t["name"] == "fc_docs_read")
                    {
                        base.push(read_schema);
                    }
                }
                if allow_workspace_rebind {
                    attach_local_cwd_property(&mut base);
                }
                base
            } else {
                let all_layers = [Layer::Knowledge, Layer::Tasks, Layer::Workflow];
                let mut base = build_enabled_tool_schemas(&all_layers);
                attach_local_cwd_property(&mut base);
                base
            };
            attach_mcp_tool_annotations(&mut tools);
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "tools": tools }
            }))
        }
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            let explicit_cwd = if allow_workspace_rebind {
                args.get("cwd").and_then(Value::as_str)
            } else {
                None
            };

            let decoded_op = match SkillOp::from_mcp_call(tool_name, args) {
                Ok(Some(op)) => Ok(op),
                Ok(None) => Err(CliError::Usage(format!("unknown MCP tool '{tool_name}'"))),
                Err(e) => Err(e),
            };

            let ctx = ExecutionContext::agent();

            let call_res: Result<(Value, Option<PathBuf>), CliError> = match decoded_op {
                Err(e) => Err(e),
                Ok(op) => {
                    if let Some(raw_cwd) = explicit_cwd {
                        state.execute_for_cwd(raw_cwd, ctx, op)
                    } else if let Some((failed_root, bind_err)) = state.default_slot.bind_error() {
                        Err(CliError::Usage(format!(
                            "Active workspace root '{}' failed to bind ({bind_err}); fix its configuration or pass explicit `cwd` for a valid workspace.",
                            failed_root.display()
                        )))
                    } else if state.is_ambiguous_multi_root()
                        && !tool_allowed_without_cwd_in_global_plugin_mode(tool_name, args)
                    {
                        if let Some(inferred) = state.infer_root_from_tool_args(args) {
                            state.execute_for_cwd(&inferred.to_string_lossy(), ctx, op)
                        } else {
                            let roots_list = state
                                .workspace_roots
                                .iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>()
                                .join(", ");
                            let example_root = state.workspace_roots.first().map_or_else(
                                || "/path/to/repo".to_string(),
                                |p| p.display().to_string(),
                            );
                            Err(CliError::Usage(format!(
                                "Multiple workspaces are active ([{roots_list}]); pass `cwd` set to the target workspace path (e.g. {{\"cwd\": \"{example_root}\", ...}}) so knowledge, tasks, and sessions never cross-contaminate across repositories."
                            )))
                        }
                    } else if state.default_is_plugin_dir
                        && !tool_allowed_without_cwd_in_global_plugin_mode(tool_name, args)
                    {
                        Err(CliError::Usage(format!(
                            "fireclick mcp is running globally from its plugin directory ({}); pass `cwd` set to the active workspace path (e.g. {{\"cwd\": \"/path/to/repo\", ...}}) so knowledge, tasks, and sessions target the right project.",
                            state.default_slot.display_root().display()
                        )))
                    } else if allow_workspace_rebind
                        && crate::runtime::exp_w11_ambient_route_enabled()
                        && let Some(ambient_root) = state
                            .default_slot
                            .as_local_ref()
                            .filter(|rt| {
                                !rt.config.workspace.is_git_repo
                                    && crate::runtime::is_non_project_ambient_dir(
                                        &rt.config.workspace.workspace_root,
                                    )
                            })
                            .map(|rt| rt.config.workspace.workspace_root.clone())
                        && let Some(redirected) =
                            crate::hooks::infer_git_repo_from_mcp_args(&ambient_root, args)
                                .or_else(crate::hooks::lookup_ambient_session_repo_redirect_for_mcp)
                    {
                        state.execute_for_cwd(&redirected.to_string_lossy(), ctx, op)
                    } else if state.default_slot.descriptor().is_some() {
                        state.execute_default(ctx, op)
                    } else {
                        // Global unbound plugin-dir mode calling `fc_doctor` or `fc_status(mode='portfolio')`
                        // without `cwd`: answer read-only diagnostics directly without opening/creating a
                        // store for the plugin install directory.
                        let plugin_dir = state.default_slot.display_root();
                        let global_val = if tool_name == "fc_doctor" {
                            let home = fc_core::FireclickHome::resolve()
                                .map_or_default(|h| h.as_path().display().to_string());
                            json!({
                                "ok": true,
                                "mode": "global_plugin_unbound",
                                "version": env!("CARGO_PKG_VERSION"),
                                "harness": detect_active_harness_id(),
                                "plugin_dir": plugin_dir.display().to_string(),
                                "fireclick_home": home,
                                "hint": "Pass `cwd` set to an active repository path for workspace-scoped checks, entries, and tasks.",
                            })
                        } else {
                            json!({
                                "ok": true,
                                "mode": "global_plugin_unbound",
                                "hint": "Pass `cwd` (or `scan_dir`) to inspect a project or portfolio.",
                            })
                        };
                        let compact = serde_json::to_string(&global_val)
                            .unwrap_or_else(|_| global_val.to_string());
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "content": [{ "type": "text", "text": compact }],
                                "structuredContent": global_val,
                                "isError": false,
                            }
                        }));
                    }
                }
            };

            let is_remote_target = state
                .default_slot
                .descriptor()
                .is_some_and(|d| d.mode == BackendMode::Remote);

            match call_res {
                Ok((raw_val, store_dir_opt)) => {
                    let val = if !is_remote_target
                        && exp_output_compress_enabled()
                        && tool_name != "fc_code"
                        && !bool_arg(args, &["raw"]).unwrap_or(false)
                        && let Some(ref store_dir) = store_dir_opt
                    {
                        maybe_compress_mcp_output(store_dir, tool_name, &raw_val)
                    } else {
                        raw_val
                    };
                    if exp_subtractive_diet_enabled() {
                        let slim = compact_mcp_value(&val);
                        let compact =
                            serde_json::to_string(&slim).unwrap_or_else(|_| slim.to_string());
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "content": [{ "type": "text", "text": compact }],
                                "isError": false,
                            }
                        }))
                    } else {
                        let pretty =
                            serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                        let mut call_result = json!({
                            "content": [{ "type": "text", "text": pretty }],
                            "isError": false,
                        });
                        if val.is_object()
                            && let Some(obj) = call_result.as_object_mut()
                        {
                            obj.insert("structuredContent".to_string(), val);
                        }
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": call_result,
                        }))
                    }
                }
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{ "type": "text", "text": err.to_string() }],
                        "isError": true,
                    }
                })),
            }
        }
        "resources/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "resources": [] }
        })),
        "prompts/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "prompts": [] }
        })),
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}"),
            }
        })),
    }
}

pub fn build_enabled_tool_schemas_for_runtime(runtime: &AppRuntime) -> Vec<Value> {
    match runtime.effective_tool_arch_mode() {
        ToolArchMode::Core4 => {
            build_core4_tool_schemas(&runtime.config.layers, runtime.docs_is_active())
        }
        ToolArchMode::CodeModeHot3 => build_code_mode_tool_schemas_for_runtime(runtime, true, true),
    }
}

pub fn build_enabled_tool_schemas(layers: &[Layer]) -> Vec<Value> {
    let mut tools = match ToolArchMode::resolve() {
        ToolArchMode::Core4 => build_core4_tool_schemas(layers, false),
        ToolArchMode::CodeModeHot3 => build_code_mode_hot3_tool_schemas(layers),
    };
    attach_mcp_tool_annotations(&mut tools);
    tools
}

pub fn invoke_mcp_tool(
    runtime: &mut AppRuntime,
    tool_name: &str,
    args: &Value,
) -> Result<Value, CliError> {
    invoke_mcp_tool_with_caller(runtime, tool_name, args, CallerOrigin::Agent)
}

pub fn invoke_mcp_tool_with_caller(
    runtime: &mut AppRuntime,
    tool_name: &str,
    args: &Value,
    caller: CallerOrigin,
) -> Result<Value, CliError> {
    let ctx = ExecutionContext::mcp(caller);
    invoke_mcp_tool_with_ctx(runtime, &ctx, tool_name, args)
}

pub fn invoke_mcp_tool_with_ctx(
    runtime: &mut AppRuntime,
    ctx: &ExecutionContext,
    tool_name: &str,
    args: &Value,
) -> Result<Value, CliError> {
    if let Some(op) = SkillOp::from_mcp_call(tool_name, args)? {
        let out = execute_local_op(runtime, ctx, op)?;
        return Ok(out.into_json());
    }
    Err(CliError::Usage(format!("unknown MCP tool '{tool_name}'")))
}

fn read_rpc_message<R: BufRead>(reader: &mut R) -> Result<Option<(String, RpcFraming)>, CliError> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            let content_len = rest
                .trim()
                .parse::<usize>()
                .map_err(|e| CliError::Usage(format!("invalid MCP Content-Length header: {e}")))?;

            loop {
                let mut hdr = String::new();
                let hn = reader.read_line(&mut hdr)?;
                if hn == 0 || hdr.trim().is_empty() {
                    break;
                }
            }

            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body)?;
            let text = String::from_utf8(body)
                .map_err(|e| CliError::Usage(format!("MCP payload was not valid UTF-8: {e}")))?;
            return Ok(Some((text, RpcFraming::ContentLength)));
        }

        return Ok(Some((trimmed.to_string(), RpcFraming::Newline)));
    }
}

fn write_rpc_message<W: Write>(
    writer: &mut W,
    payload: &Value,
    framing: RpcFraming,
) -> Result<(), CliError> {
    let serialized = serde_json::to_string(payload)?;
    match framing {
        RpcFraming::Newline => {
            writer.write_all(serialized.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        RpcFraming::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", serialized.len());
            writer.write_all(header.as_bytes())?;
            writer.write_all(serialized.as_bytes())?;
        }
    }
    writer.flush()?;
    Ok(())
}

fn strict_percent_decode_bytes(raw: &str) -> Option<Vec<u8>> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return None;
            }
            out.push(decoded);
            i += 3;
            continue;
        }
        if bytes[i] == 0 {
            return None;
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Converts RFC 8089 `file://` URI into a validated absolute `PathBuf` (without touching disk),
/// supporting case-insensitive `file://`, empty/`localhost` authority, Windows drive paths
/// (`file:///C:/...` and `file:///c%3A/...`), and raw non-UTF-8 Unix byte paths (R5-M10 + R6-H5).
fn parse_file_uri_path(raw_uri: &str, windows_mode: bool) -> Option<PathBuf> {
    if raw_uri.is_empty()
        || raw_uri != raw_uri.trim()
        || raw_uri.contains('\0')
        || raw_uri.contains('?')
        || raw_uri.contains('#')
    {
        return None;
    }
    let scheme = raw_uri.get(..7)?;
    if !scheme.eq_ignore_ascii_case("file://") {
        return None;
    }
    let after_scheme = &raw_uri[7..];
    let slash_idx = after_scheme.find('/')?;
    let authority = &after_scheme[..slash_idx];
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let raw_path = &after_scheme[slash_idx..];
    let decoded = strict_percent_decode_bytes(raw_path)?;

    if windows_mode {
        let s = String::from_utf8(decoded).ok()?;
        let bytes = s.as_bytes();
        // Standard RFC 8089 Windows drive URI: `/C:/...` or `/C:` -> `C:/...` (or `C:\`).
        let is_drive_prefixed = bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
            && (bytes.len() == 3 || bytes[3] == b'/' || bytes[3] == b'\\');
        if !is_drive_prefixed {
            return None;
        }
        let normalized = if bytes.len() == 3 {
            format!("{}/", &s[1..])
        } else {
            s[1..].to_string()
        };
        if normalized.split(['/', '\\']).any(|seg| seg == "..") {
            return None;
        }
        return Some(PathBuf::from(normalized));
    }

    #[cfg(unix)]
    let pb = {
        use std::os::unix::ffi::OsStringExt as _;
        PathBuf::from(std::ffi::OsString::from_vec(decoded))
    };
    #[cfg(not(unix))]
    let pb = PathBuf::from(String::from_utf8(decoded).ok()?);

    if !pb.is_absolute()
        || pb
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(pb)
}

/// Strictly validates RFC 8089 `file://` directory URIs (R5-M10 + R6-H5):
/// - Requires `file://` scheme (case-insensitive) with empty or `localhost` authority followed
///   by an absolute path (including RFC 8089 Windows `/C:/...` drive URIs on Windows).
/// - Rejects query/fragment delimiters (`?`, `#`), invalid percent-escapes, NUL bytes,
///   relative paths (such as `file://.`), `..` segments, and non-directory targets.
fn parse_file_uri_dir(raw_uri: &str) -> Option<PathBuf> {
    let pb = parse_file_uri_path(raw_uri, cfg!(windows))?;
    pb.is_dir().then_some(pb)
}

fn collect_abs_paths_from_mcp_args(val: &Value, out: &mut Vec<PathBuf>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let key_l = k.to_ascii_lowercase();
                if matches!(
                    key_l.as_str(),
                    "path"
                        | "file_path"
                        | "filepath"
                        | "paths"
                        | "anchors"
                        | "anchor"
                        | "files"
                        | "touched_files"
                        | "soft_claim_paths"
                        | "claim_paths"
                ) {
                    collect_abs_path_values(v, out);
                } else if matches!(
                    key_l.as_str(),
                    "entries" | "tasks" | "decisions" | "items" | "rules" | "facts"
                ) {
                    collect_abs_paths_from_mcp_args(v, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_abs_paths_from_mcp_args(item, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn collect_abs_path_values(val: &Value, out: &mut Vec<PathBuf>) {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            let stripped = trimmed
                .strip_prefix("file:")
                .or_else(|| trimmed.strip_prefix("symbol:"))
                .unwrap_or(trimmed);
            let path_part = stripped.split('#').next().unwrap_or(stripped).trim();
            let pb = PathBuf::from(path_part);
            if pb.is_absolute() {
                out.push(pb);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_abs_path_values(item, out);
            }
        }
        Value::Object(map) => {
            for key in ["path", "file", "target_ref", "ref"] {
                if let Some(v) = map.get(key) {
                    collect_abs_path_values(v, out);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn canonicalize_or_existing_ancestor(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let mut suffix = Vec::new();
    let mut cursor = Some(path);
    while let Some(p) = cursor {
        if let Ok(c) = std::fs::canonicalize(p) {
            let mut out = c;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        if let Some(name) = p.file_name() {
            suffix.push(name.to_os_string());
        }
        cursor = p.parent();
    }
    path.to_path_buf()
}

fn match_path_to_workspace_root(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let norm = canonicalize_or_existing_ancestor(path);
    let mut best: Option<(usize, PathBuf)> = None;
    for root in roots {
        if norm == *root || norm.starts_with(root) {
            let depth = root.components().count();
            if best.as_ref().is_none_or(|(d, _)| depth > *d) {
                best = Some((depth, root.clone()));
            }
        }
    }
    if best.is_some() {
        return best.map(|(_, r)| r);
    }
    if let Some(canon_repo) = resolve_git_repo_root_for_path(&norm)
        && roots.contains(&canon_repo)
    {
        return Some(canon_repo);
    }
    None
}

struct InitWorkspaceRootsResult {
    valid_roots: Vec<PathBuf>,
    invalid_roots: Vec<String>,
}

fn extract_init_workspace_roots(params: &Value) -> InitWorkspaceRootsResult {
    let mut valid_roots = Vec::new();
    let mut invalid_roots = Vec::new();
    // R6-M1: If `workspaceFolders` is present and non-null, NEVER silently fall back to `rootUri`
    // when its container type is malformed (e.g. an object instead of an array).
    if let Some(wf) = params.get("workspaceFolders")
        && !wf.is_null()
    {
        let Some(arr) = wf.as_array() else {
            invalid_roots.push("<malformed workspaceFolders>".to_string());
            return InitWorkspaceRootsResult {
                valid_roots,
                invalid_roots,
            };
        };
        for folder in arr {
            let Some(uri) = folder.get("uri").and_then(Value::as_str) else {
                invalid_roots.push("<missing uri>".to_string());
                continue;
            };
            if let Some(dir) = parse_file_uri_dir(uri) {
                if !valid_roots.contains(&dir) {
                    valid_roots.push(dir);
                }
            } else {
                invalid_roots.push(uri.to_string());
            }
        }
        return InitWorkspaceRootsResult {
            valid_roots,
            invalid_roots,
        };
    }
    if let Some(raw_uri) = params.get("rootUri").and_then(Value::as_str) {
        if let Some(dir) = parse_file_uri_dir(raw_uri) {
            valid_roots.push(dir);
        } else {
            invalid_roots.push(raw_uri.to_string());
        }
    } else if let Some(raw_path) = params.get("rootPath").and_then(Value::as_str) {
        let pb = PathBuf::from(raw_path);
        if pb.is_absolute() && pb.is_dir() {
            valid_roots.push(pb);
        } else {
            invalid_roots.push(raw_path.to_string());
        }
    }
    InitWorkspaceRootsResult {
        valid_roots,
        invalid_roots,
    }
}

fn bool_arg(args: &Value, keys: &[&str]) -> Option<bool> {
    let obj = args.as_object()?;
    for k in keys {
        if let Some(b) = obj.get(*k).and_then(Value::as_bool) {
            return Some(b);
        }
    }
    None
}

fn compact_mcp_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let has_results = map.contains_key("results");
            let has_brief = map.contains_key("brief");
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if (k == "briefMarkdown" && has_brief) || (k == "entries" && has_results) {
                    continue;
                }
                let cleaned = compact_mcp_value(v);
                match &cleaned {
                    Value::Null => continue,
                    Value::Array(arr)
                        if arr.is_empty() && !matches!(k.as_str(), "ready" | "needs_you") =>
                    {
                        continue;
                    }
                    Value::Object(obj) if obj.is_empty() => continue,
                    Value::Bool(_)
                    | Value::Number(_)
                    | Value::String(_)
                    | Value::Array(_)
                    | Value::Object(_) => {}
                }
                out.insert(k.clone(), cleaned);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(compact_mcp_value).collect()),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => val.clone(),
    }
}

fn maybe_compress_mcp_output(store_dir: &Path, tool_name: &str, val: &Value) -> Value {
    let Ok(serialized) = serde_json::to_string(val) else {
        return val.clone();
    };
    if serialized.len() <= 4_096 {
        return val.clone();
    }
    let cas_id = fc_core::short_sha256_hex(&serialized)[..12].to_string();
    let cas_dir = store_dir.join("cas");
    let _ = std::fs::create_dir_all(&cas_dir);
    let _ = std::fs::write(cas_dir.join(format!("{cas_id}.json")), &serialized);

    let keys_or_len = match val {
        Value::Object(m) => {
            let mut summary_map = serde_json::Map::new();
            for (k, v) in m {
                let preview = match v {
                    Value::Array(arr) => json!({
                        "_array_len": arr.len(),
                        "head": arr.iter().take(2).cloned().collect::<Vec<_>>(),
                        "tail": arr.iter().rev().take(1).cloned().collect::<Vec<_>>(),
                    }),
                    Value::String(s) if s.len() > 400 => Value::String(format!(
                        "{}...[{} chars]",
                        s.chars().take(360).collect::<String>(),
                        s.len()
                    )),
                    Value::Null
                    | Value::Bool(_)
                    | Value::Number(_)
                    | Value::String(_)
                    | Value::Object(_) => v.clone(),
                };
                summary_map.insert(k.clone(), preview);
            }
            Value::Object(summary_map)
        }
        Value::Array(arr) => json!({
            "_array_len": arr.len(),
            "head": arr.iter().take(3).cloned().collect::<Vec<_>>(),
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => val.clone(),
    };

    json!({
        "_compressed": true,
        "tool": tool_name,
        "cas_id": cas_id,
        "raw_bytes": serialized.len(),
        "preview": keys_or_len,
        "retrieve": format!("fc.cas.read('{cas_id}') inside fc_code"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::open_backend_from_resolved_config;

    #[test]
    fn mcp_round6_strict_file_uri_validation_and_single_snapshot_binding_consistency()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let valid_dir = tmp.path().join("valid-ws");
        std::fs::create_dir_all(&valid_dir)?;
        let canon_valid = std::fs::canonicalize(&valid_dir)?;

        // R5-M10 (Counterexample #10): Reject malformed `file://` URIs (`file://.`, relative paths,
        // non-localhost authorities, invalid percent-escapes, query/fragment, `..` traversal).
        assert_eq!(
            parse_file_uri_dir(&format!("file://{}", canon_valid.display())),
            Some(canon_valid.clone())
        );
        assert_eq!(
            parse_file_uri_dir(&format!("file://localhost{}", canon_valid.display())),
            Some(canon_valid.clone())
        );
        for bad in [
            "file://.",
            "file://./valid-ws",
            "file://example.com/tmp",
            &format!("file://{}?foo=bar", canon_valid.display()),
            &format!("file://{}#frag", canon_valid.display()),
            &format!("file://{}/../valid-ws", canon_valid.display()),
            &format!("file://{}/%ZZ", canon_valid.display()),
            &format!("file://{}/%00", canon_valid.display()),
            ".",
            &canon_valid.display().to_string(),
        ] {
            assert!(
                parse_file_uri_dir(bad).is_none(),
                "R5-M10: malformed file URI '{bad}' must be rejected"
            );
        }

        // R5-H2 (Counterexample #2): Deterministic mid-binding config mutation between snapshot
        // load and `McpSessionState::new_backend` NEVER pairs Backend X with Fingerprint Y!
        let fc_home_dir = tmp.path().join("fc-home");
        std::fs::create_dir_all(&fc_home_dir)?;
        let fc_home = fc_core::FireclickHome::from_path(&fc_home_dir);

        // Snapshot 1: workspace configured as local (layers = ["knowledge"]).
        std::fs::create_dir_all(canon_valid.join(".fireclick"))?;
        std::fs::write(
            canon_valid.join(".fireclick/config.toml"),
            "layers = [\"knowledge\"]\n[projection]\nformat = \"none\"\n",
        )?;
        let snap_x = fc_core::ResolvedConfig::load_for_home(&canon_valid, &fc_home, &|_| None)?;
        let overrides = BackendSelectionOverrides::default();
        let (backend_x, cfg_x) = open_backend_from_resolved_config(
            fc_home.clone(),
            snap_x,
            &overrides,
            MCP_BACKEND_TIMEOUT,
        )?;

        // Deterministically mutate live config on disk to Y BEFORE constructing `McpSessionState`!
        std::fs::write(
            fc_home_dir.join("config.toml"),
            format!(
                "[mounts.\"{}\"]\nbackend = \"remote\"\nurl = \"https://new-server-y.example.test\"\n",
                canon_valid.display()
            ),
        )?;

        let state = McpSessionState::new_backend(backend_x, canon_valid.clone(), &cfg_x, overrides);
        let live_cfg_y = fc_core::ResolvedConfig::load_for_home(&canon_valid, &fc_home, &|_| None)?;
        let fp_y =
            fingerprint_from_resolved_config(&live_cfg_y, &BackendSelectionOverrides::default());

        assert_eq!(
            state.default_backend_fp.as_ref().map(|fp| fp.mode),
            Some(fc_core::BackendMode::Local),
            "R5-H2: state fingerprint must reflect snapshot X (Local) that built backend_x, NOT live config Y"
        );
        assert_ne!(
            state.default_backend_fp.as_ref(),
            Some(&fp_y),
            "R5-H2: stored fingerprint X must differ from live config Y so next call reopens backend Y"
        );

        // R6-H5: Standard Windows RFC 8089 `file:///C:/...` + case-insensitive `FILE://` URIs
        // MUST parse cleanly without rejecting Windows clients, and partially invalid
        // `initialize.workspaceFolders` MUST fail closed (`BindError`)!
        assert_eq!(
            parse_file_uri_path("file:///C:/work/proj/repo", true),
            Some(PathBuf::from("C:/work/proj/repo"))
        );
        assert_eq!(
            parse_file_uri_path("file://localhost/c%3A/work/proj/repo", true),
            Some(PathBuf::from("c:/work/proj/repo"))
        );
        assert_eq!(
            parse_file_uri_path("FILE:///C:/work/proj/repo", true),
            Some(PathBuf::from("C:/work/proj/repo"))
        );
        assert!(parse_file_uri_path("file:///C:/work/../etc", true).is_none());
        assert_eq!(
            parse_file_uri_dir(&format!("FILE://{}", canon_valid.display())),
            Some(canon_valid.clone())
        );

        let init_res = extract_init_workspace_roots(&json!({
            "workspaceFolders": [
                { "uri": format!("file://{}", canon_valid.display()) },
                { "uri": "file:///nonexistent-r6-unmounted-root" }
            ]
        }));
        assert_eq!(init_res.valid_roots, vec![canon_valid.clone()]);
        assert_eq!(
            init_res.invalid_roots,
            vec!["file:///nonexistent-r6-unmounted-root".to_string()],
            "R6-H5: initialize workspaceFolders must report invalid roots instead of silently dropping them"
        );

        // R6-L9: Whitespace-only override `remote_url` matches `open_backend_from_resolved_config` (Local).
        let ws_overrides = BackendSelectionOverrides {
            mode: None,
            remote_url: Some("   ".to_string()),
        };
        let ws_fp = fingerprint_from_resolved_config(&cfg_x, &ws_overrides);
        assert_eq!(ws_fp.mode, fc_core::BackendMode::Local);
        assert_eq!(ws_fp.url, None);

        // R6-M1: Malformed `workspaceFolders` container (object instead of array) MUST NOT fall
        // back to `rootUri`!
        let bad_wf = extract_init_workspace_roots(&json!({
            "workspaceFolders": { "uri": "file:///missing" },
            "rootUri": format!("file://{}", canon_valid.display())
        }));
        assert!(bad_wf.valid_roots.is_empty());
        assert_eq!(
            bad_wf.invalid_roots,
            vec!["<malformed workspaceFolders>".to_string()],
            "R6-M1: malformed workspaceFolders must fail closed without falling back to rootUri"
        );

        // R6-H8 + R6-L1: Configured second workspace under `temp_dir` MUST NOT be discarded as
        // ambient in `roots/list`, and `evict_cached_backend` must prune `cache_order` too!
        let ws_b_under_tmp = tmp.path().join("configured-tmp-ws");
        std::fs::create_dir_all(ws_b_under_tmp.join(".fireclick"))?;
        std::fs::write(
            ws_b_under_tmp.join(".fireclick/config.toml"),
            "layers = [\"knowledge\"]\n[projection]\nformat = \"none\"\n",
        )?;
        let canon_b_tmp = std::fs::canonicalize(&ws_b_under_tmp)?;
        let mut state_h8 = state;
        state_h8.pending_roots_req_id = Some("r6-h8-roots".to_string());
        state_h8.handle_client_response(&json!({
            "jsonrpc": "2.0",
            "id": "r6-h8-roots",
            "result": {
                "roots": [
                    { "uri": format!("file://{}", canon_valid.display()) },
                    { "uri": format!("file://{}", canon_b_tmp.display()) }
                ]
            }
        }));
        assert!(
            state_h8.is_ambiguous_multi_root(),
            "R6-H8: configured non-Git project under temp_dir must enforce multi-root, not be discarded as ambient"
        );
        state_h8.cache_order.push_back(canon_b_tmp.clone());
        state_h8.evict_cached_backend(&canon_b_tmp);
        assert!(
            !state_h8.cache_order.contains(&canon_b_tmp),
            "R6-L1: evict_cached_backend must remove path from cache_order too"
        );
        Ok(())
    }
}
