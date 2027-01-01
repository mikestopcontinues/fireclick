use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Once;
#[cfg(unix)]
use std::sync::atomic::AtomicI32;
use std::sync::atomic::{AtomicBool, Ordering};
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

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
static SHUTDOWN_PIPE_ONCE: Once = Once::new();
#[cfg(unix)]
static SHUTDOWN_PIPE_READ_FD: AtomicI32 = AtomicI32::new(-1);
#[cfg(unix)]
static SHUTDOWN_PIPE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

#[cfg(unix)]
const SIGTERM_NUM: std::ffi::c_int = 15;
#[cfg(unix)]
const F_GETFD: std::ffi::c_int = 1;
#[cfg(unix)]
const F_SETFD: std::ffi::c_int = 2;
#[cfg(unix)]
const F_GETFL: std::ffi::c_int = 3;
#[cfg(unix)]
const F_SETFL: std::ffi::c_int = 4;
#[cfg(unix)]
const FD_CLOEXEC: std::ffi::c_int = 1;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
const O_NONBLOCK: std::ffi::c_int = 0x0004;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))
))]
const O_NONBLOCK: std::ffi::c_int = 0x0800;

#[cfg(unix)]
const POLLIN: std::ffi::c_short = 0x0001;
#[cfg(unix)]
const POLLERR: std::ffi::c_short = 0x0008;
#[cfg(unix)]
const POLLHUP: std::ffi::c_short = 0x0010;
#[cfg(unix)]
const POLLNVAL: std::ffi::c_short = 0x0020;

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
type PollNfds = std::ffi::c_uint;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))
))]
type PollNfds = std::ffi::c_ulong;

#[cfg(unix)]
#[repr(C)]
struct PollFd {
    fd: std::ffi::c_int,
    events: std::ffi::c_short,
    revents: std::ffi::c_short,
}

#[cfg(unix)]
type UnixSigHandler = extern "C" fn(std::ffi::c_int);

#[cfg(unix)]
unsafe extern "C" {
    fn signal(sig: std::ffi::c_int, handler: UnixSigHandler) -> usize;
    fn siginterrupt(sig: std::ffi::c_int, flag: std::ffi::c_int) -> std::ffi::c_int;
    fn pipe(fds: *mut std::ffi::c_int) -> std::ffi::c_int;
    fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
    fn poll(fds: *mut PollFd, nfds: PollNfds, timeout: std::ffi::c_int) -> std::ffi::c_int;
    fn read(fd: std::ffi::c_int, buf: *mut std::ffi::c_void, count: usize) -> isize;
    fn write(fd: std::ffi::c_int, buf: *const std::ffi::c_void, count: usize) -> isize;
    #[cfg(test)]
    fn close(fd: std::ffi::c_int) -> std::ffi::c_int;
}

#[cfg(unix)]
fn configure_nonblocking_cloexec(fd: RawFd) {
    // SAFETY: `fd` is a valid open pipe file descriptor; `fcntl` is declared variadic to match
    // POSIX C ABI across both macOS (Apple Silicon stack varargs) and Linux.
    unsafe {
        let fd_flags = fcntl(fd, F_GETFD);
        if fd_flags >= 0 {
            let _ = fcntl(fd, F_SETFD, fd_flags | FD_CLOEXEC);
        }
        let fl_flags = fcntl(fd, F_GETFL);
        if fl_flags >= 0 {
            let _ = fcntl(fd, F_SETFL, fl_flags | O_NONBLOCK);
        }
    }
}

#[cfg(unix)]
fn create_nonblocking_cloexec_pipe() -> Option<(RawFd, RawFd)> {
    let mut fds = [-1 as std::ffi::c_int; 2];
    // SAFETY: `fds` points to valid 2-element `c_int` buffer for `pipe(2)`.
    let rc = unsafe { pipe(fds.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    configure_nonblocking_cloexec(fds[0]);
    configure_nonblocking_cloexec(fds[1]);
    Some((fds[0], fds[1]))
}

#[cfg(unix)]
fn drain_nonblocking_fd(fd: RawFd) {
    if fd < 0 {
        return;
    }
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: `fd` is a non-blocking pipe read end; `buf` is valid writable memory.
        let n = unsafe { read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

#[cfg(unix)]
fn ensure_shutdown_pipe() -> Option<RawFd> {
    SHUTDOWN_PIPE_ONCE.call_once(|| {
        if let Some((rfd, wfd)) = create_nonblocking_cloexec_pipe() {
            SHUTDOWN_PIPE_READ_FD.store(rfd, Ordering::Release);
            SHUTDOWN_PIPE_WRITE_FD.store(wfd, Ordering::Release);
        }
    });
    let rfd = SHUTDOWN_PIPE_READ_FD.load(Ordering::Acquire);
    (rfd >= 0).then_some(rfd)
}

#[cfg(unix)]
extern "C" fn handle_sigterm(_sig: std::ffi::c_int) {
    // Async-signal-safe: lock-free atomic store + single non-blocking 1-byte `write(2)` to the
    // self-pipe wakes any concurrent or subsequent `poll(2)` with zero missed-wakeup race while
    // letting any in-flight JSON-RPC tool response finish and flush cleanly before exiting.
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    let wfd = SHUTDOWN_PIPE_WRITE_FD.load(Ordering::Acquire);
    if wfd >= 0 {
        let byte: u8 = 1;
        // SAFETY: `write(2)` is POSIX async-signal-safe and `wfd` is `O_NONBLOCK`, so even a
        // full pipe returns `EAGAIN` immediately without blocking.
        unsafe {
            let _ = write(wfd, (&raw const byte).cast(), 1);
        }
    }
}

#[cfg(unix)]
fn install_sigterm_handler() -> Option<RawFd> {
    let rfd = ensure_shutdown_pipe();
    if let Some(fd) = rfd {
        drain_nonblocking_fd(fd);
    }
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    // SAFETY: `handle_sigterm` performs only async-signal-safe atomic operations and a
    // non-blocking 1-byte `write(2)` to the self-pipe; `siginterrupt(SIGTERM, 1)` clears
    // `SA_RESTART` as defense-in-depth.
    unsafe {
        let _ = signal(SIGTERM_NUM, handle_sigterm);
        let _ = siginterrupt(SIGTERM_NUM, 1);
    }
    rfd
}

#[cfg(not(unix))]
fn install_sigterm_handler() {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
}

struct ShutdownInterruptReader<'a, R: Read> {
    inner: R,
    shutdown: &'a AtomicBool,
    #[cfg(unix)]
    stdin_fd: Option<RawFd>,
    #[cfg(unix)]
    wake_read_fd: Option<RawFd>,
}

impl<'a, R: Read> ShutdownInterruptReader<'a, R> {
    #[cfg(any(test, not(unix)))]
    const fn new(inner: R, shutdown: &'a AtomicBool) -> Self {
        Self {
            inner,
            shutdown,
            #[cfg(unix)]
            stdin_fd: None,
            #[cfg(unix)]
            wake_read_fd: None,
        }
    }

    #[cfg(unix)]
    const fn with_poll_fds(
        inner: R,
        shutdown: &'a AtomicBool,
        stdin_fd: RawFd,
        wake_read_fd: Option<RawFd>,
    ) -> Self {
        Self {
            inner,
            shutdown,
            stdin_fd: Some(stdin_fd),
            wake_read_fd,
        }
    }
}

impl<R: Read> Read for ShutdownInterruptReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.shutdown.load(Ordering::SeqCst) {
            return Ok(0);
        }

        #[cfg(unix)]
        if let (Some(in_fd), Some(wake_fd)) = (self.stdin_fd, self.wake_read_fd) {
            loop {
                let mut fds = [
                    PollFd {
                        fd: in_fd,
                        events: POLLIN,
                        revents: 0,
                    },
                    PollFd {
                        fd: wake_fd,
                        events: POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: `fds` is a valid 2-element `PollFd` array and `timeout = -1` blocks
                // until either stdin becomes readable/EOF or the SIGTERM self-pipe wakes.
                let rc = unsafe { poll(fds.as_mut_ptr(), 2 as PollNfds, -1) };
                if rc < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        if self.shutdown.load(Ordering::SeqCst) {
                            return Ok(0);
                        }
                        continue;
                    }
                    return Err(err);
                }
                if fds[1].revents != 0 || self.shutdown.load(Ordering::SeqCst) {
                    return Ok(0);
                }
                if (fds[0].revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) != 0 {
                    break;
                }
            }
        }

        match self.inner.read(buf) {
            Err(e)
                if e.kind() == std::io::ErrorKind::Interrupted
                    && self.shutdown.load(Ordering::SeqCst) =>
            {
                Ok(0)
            }
            other => other,
        }
    }
}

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
    #[cfg(unix)]
    let wake_read_fd = install_sigterm_handler();
    #[cfg(not(unix))]
    install_sigterm_handler();
    let cwd = resolve_effective_cwd(explicit_cwd, None);

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    #[cfg(unix)]
    let stdin_fd = stdin.as_raw_fd();
    #[cfg(unix)]
    let mut reader = BufReader::new(ShutdownInterruptReader::with_poll_fds(
        stdin.lock(),
        &SHUTDOWN_REQUESTED,
        stdin_fd,
        wake_read_fd,
    ));
    #[cfg(not(unix))]
    let mut reader = BufReader::new(ShutdownInterruptReader::new(
        stdin.lock(),
        &SHUTDOWN_REQUESTED,
    ));
    let mut writer = stdout.lock();

    // Never open or create a SQLite store inside a global plugin install directory
    // (such as `~/.gemini/config/plugins/fireclick`) before a real project root arrives via
    // `roots/list` or an explicit tool `cwd`.
    if explicit_cwd.is_none()
        && overrides.mode.is_none()
        && overrides.remote_url.is_none()
        && is_plugin_install_dir_path(&cwd)
    {
        return serve_mcp_stream_unbound_plugin_with_shutdown(
            &cwd,
            overrides,
            &mut reader,
            &mut writer,
            Some(&SHUTDOWN_REQUESTED),
        );
    }

    let (backend, resolved_cfg) = open_backend_with_config(&cwd, overrides, MCP_BACKEND_TIMEOUT)?;
    let canon_dir = std::fs::canonicalize(&cwd).unwrap_or(cwd);
    let mut state =
        McpSessionState::new_backend(backend, canon_dir, &resolved_cfg, overrides.clone());
    serve_mcp_stream_with_state_and_shutdown(
        &mut state,
        &mut reader,
        &mut writer,
        Some(&SHUTDOWN_REQUESTED),
    )
}

pub fn serve_mcp_stream<R: BufRead, W: Write>(
    runtime: &mut AppRuntime,
    reader: &mut R,
    writer: &mut W,
) -> Result<(), CliError> {
    let mut state = McpSessionState::new_borrowed(runtime);
    serve_mcp_stream_with_state_and_shutdown(&mut state, reader, writer, None)
}

fn serve_mcp_stream_unbound_plugin_with_shutdown<R: BufRead, W: Write>(
    plugin_dir: &Path,
    overrides: &BackendSelectionOverrides,
    reader: &mut R,
    writer: &mut W,
    shutdown: Option<&AtomicBool>,
) -> Result<(), CliError> {
    let mut state =
        McpSessionState::new_unbound_plugin(plugin_dir.to_path_buf(), overrides.clone());
    serve_mcp_stream_with_state_and_shutdown(&mut state, reader, writer, shutdown)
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

    fn execute(&mut self, ctx: &ExecutionContext, op: SkillOp) -> Result<Value, CliError> {
        match self {
            Self::BorrowedLocal(rt) => {
                rt.sync_projection_on_open()?;
                Ok(execute_local_op(rt, ctx, op)?.into_json())
            }
            Self::Owned(b) => {
                if let AnyBackend::Local(lb) = b.as_mut() {
                    lb.runtime.sync_projection_on_open()?;
                }
                Ok(b.execute(ctx, op)?.into_json())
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
    skills_catalog_dirs: Vec<String>,
    skills_extra_dirs_env: Option<String>,
    skills_auto_inject: bool,
    skills_max_inject_per_turn: usize,
    skills_max_inject_per_session: usize,
    skills_semantic_min_score_bits: u64,
    user_embeddings_provider: String,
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
        skills_catalog_dirs: cfg.skills.catalog_dirs.clone(),
        skills_extra_dirs_env: std::env::var("FIRECLICK_SKILLS_DIRS").ok(),
        skills_auto_inject: cfg.skills.auto_inject,
        skills_max_inject_per_turn: cfg.skills.max_inject_per_turn,
        skills_max_inject_per_session: cfg.skills.max_inject_per_session,
        skills_semantic_min_score_bits: cfg.skills.semantic_min_score.to_bits(),
        user_embeddings_provider: cfg.user_embeddings_provider.clone(),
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
        let overrides = BackendSelectionOverrides::default();
        let default_backend_fp = Some(fingerprint_from_resolved_config(
            &default_runtime.config,
            &overrides,
        ));
        Self {
            default_slot: DefaultBackendSlot::BorrowedLocal(default_runtime),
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
        ctx: &ExecutionContext,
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
        ctx: &ExecutionContext,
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
        if is_plugin_install_dir_path(&canon) {
            return Err(CliError::Usage(format!(
                "`cwd` cannot point inside a Fireclick plugin install directory: {}",
                canon.display()
            )));
        }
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
        let val = backend.execute(ctx, op)?.into_json();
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

const MAX_STDIO_CONTENT_LENGTH: usize = 4 * 1024 * 1024;
const MAX_STDIO_DRAIN_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
enum RpcReadOutcome {
    Eof,
    Message(String, RpcFraming),
    ParseError {
        message: String,
        framing: RpcFraming,
        fatal: bool,
    },
}

fn serve_mcp_stream_with_state_and_shutdown<R: BufRead, W: Write>(
    state: &mut McpSessionState<'_>,
    reader: &mut R,
    writer: &mut W,
    shutdown: Option<&AtomicBool>,
) -> Result<(), CliError> {
    let is_shutdown = || shutdown.is_some_and(|flag| flag.load(Ordering::SeqCst));
    while !is_shutdown() {
        let (msg_str, framing) = match read_rpc_message(reader, shutdown)? {
            RpcReadOutcome::Eof => break,
            RpcReadOutcome::Message(s, f) => (s, f),
            RpcReadOutcome::ParseError {
                message,
                framing,
                fatal,
            } => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {message}"),
                    }
                });
                write_rpc_message(writer, &err_resp, framing)?;
                if fatal {
                    break;
                }
                continue;
            }
        };
        let parsed: Value = match fc_core::parse_json_value_rejecting_duplicate_keys(&msg_str) {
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

            let ctx = ExecutionContext::mcp(CallerOrigin::Agent);

            let call_res: Result<(Value, Option<PathBuf>), CliError> = match decoded_op {
                Err(e) => Err(e),
                Ok(op) => {
                    if let Some(raw_cwd) = explicit_cwd {
                        state.execute_for_cwd(raw_cwd, &ctx, op)
                    } else if let Some((failed_root, bind_err)) = state.default_slot.bind_error() {
                        Err(CliError::Usage(format!(
                            "Active workspace root '{}' failed to bind ({bind_err}); fix its configuration or pass explicit `cwd` for a valid workspace.",
                            failed_root.display()
                        )))
                    } else if state.is_ambiguous_multi_root()
                        && !tool_allowed_without_cwd_in_global_plugin_mode(tool_name, args)
                    {
                        if let Some(inferred) = state.infer_root_from_tool_args(args) {
                            state.execute_for_cwd(&inferred.to_string_lossy(), &ctx, op)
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
                        state.execute_for_cwd(&redirected.to_string_lossy(), &ctx, op)
                    } else if state.default_slot.descriptor().is_some() {
                        state.execute_default(&ctx, op)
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
                        let slim = if tool_name == "fc_code" {
                            // Preserve user-returned `fc_code` SDK payloads verbatim (including
                            // required `null` / empty-array fields like `anchor: null` or `globs: []`),
                            // compacting only empty outer envelope fields (`logs`).
                            compact_fc_code_envelope(&val)
                        } else {
                            compact_mcp_value(&val)
                        };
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

const MAX_STDIO_HEADER_LINE_BYTES: usize = 16 * 1024;

enum BoundedLineOutcome {
    Eof,
    Line(Vec<u8>),
    Overflow { drained: bool },
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    is_shutdown: impl Fn() -> bool,
) -> Result<BoundedLineOutcome, CliError> {
    let mut buf = Vec::new();
    loop {
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            let mut drained_bytes = 0usize;
            loop {
                let chunk = match reader.fill_buf() {
                    Ok(c) => c,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted && is_shutdown() => {
                        return Ok(BoundedLineOutcome::Eof);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                };
                if chunk.is_empty() {
                    return Ok(BoundedLineOutcome::Overflow { drained: true });
                }
                if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                    reader.consume(pos + 1);
                    return Ok(BoundedLineOutcome::Overflow { drained: true });
                }
                let len = chunk.len();
                reader.consume(len);
                drained_bytes = drained_bytes.saturating_add(len);
                if drained_bytes > MAX_STDIO_DRAIN_BYTES {
                    return Ok(BoundedLineOutcome::Overflow { drained: false });
                }
            }
        }
        let chunk = match reader.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted && is_shutdown() => {
                return Ok(BoundedLineOutcome::Eof);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        if chunk.is_empty() {
            return if buf.is_empty() {
                Ok(BoundedLineOutcome::Eof)
            } else {
                Ok(BoundedLineOutcome::Line(buf))
            };
        }
        let scan_len = chunk.len().min(remaining);
        if let Some(pos) = chunk[..scan_len].iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&chunk[..=pos]);
            reader.consume(pos + 1);
            return Ok(BoundedLineOutcome::Line(buf));
        }
        buf.extend_from_slice(&chunk[..scan_len]);
        reader.consume(scan_len);
    }
}

fn read_rpc_message<R: BufRead>(
    reader: &mut R,
    shutdown: Option<&AtomicBool>,
) -> Result<RpcReadOutcome, CliError> {
    let is_shutdown = || shutdown.is_some_and(|flag| flag.load(Ordering::SeqCst));
    loop {
        let raw_line = match read_bounded_line(reader, MAX_STDIO_CONTENT_LENGTH + 1, is_shutdown)? {
            BoundedLineOutcome::Eof => return Ok(RpcReadOutcome::Eof),
            BoundedLineOutcome::Overflow { drained } => {
                return Ok(RpcReadOutcome::ParseError {
                    message: format!(
                        "MCP newline frame exceeds {MAX_STDIO_CONTENT_LENGTH} byte limit"
                    ),
                    framing: RpcFraming::Newline,
                    fatal: !drained,
                });
            }
            BoundedLineOutcome::Line(bytes) => bytes,
        };
        let line = match String::from_utf8(raw_line) {
            Ok(s) => s,
            Err(e) => {
                return Ok(RpcReadOutcome::ParseError {
                    message: format!("MCP frame was not valid UTF-8: {e}"),
                    framing: RpcFraming::Newline,
                    fatal: false,
                });
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !line.ends_with('\n') && is_shutdown() {
                return Ok(RpcReadOutcome::Eof);
            }
            continue;
        }

        if let Some((name, rest)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            if !line.ends_with('\n') && is_shutdown() {
                return Ok(RpcReadOutcome::Eof);
            }
            let parsed_len = rest.trim().parse::<usize>();

            loop {
                let hdr_bytes = match read_bounded_line(
                    reader,
                    MAX_STDIO_HEADER_LINE_BYTES,
                    is_shutdown,
                )? {
                    BoundedLineOutcome::Eof => {
                        if is_shutdown() {
                            return Ok(RpcReadOutcome::Eof);
                        }
                        break;
                    }
                    BoundedLineOutcome::Overflow { drained } => {
                        return Ok(RpcReadOutcome::ParseError {
                            message: format!(
                                "MCP header line exceeds {MAX_STDIO_HEADER_LINE_BYTES} byte limit"
                            ),
                            framing: RpcFraming::ContentLength,
                            fatal: !drained,
                        });
                    }
                    BoundedLineOutcome::Line(bytes) => bytes,
                };
                if hdr_bytes.iter().all(u8::is_ascii_whitespace) {
                    break;
                }
            }

            let content_len = match parsed_len {
                Ok(n) => n,
                Err(e) => {
                    return Ok(RpcReadOutcome::ParseError {
                        message: format!("invalid MCP Content-Length header: {e}"),
                        framing: RpcFraming::ContentLength,
                        fatal: true,
                    });
                }
            };

            if content_len > MAX_STDIO_CONTENT_LENGTH {
                let fatal = content_len > MAX_STDIO_DRAIN_BYTES;
                if !fatal {
                    let mut remaining = content_len;
                    let mut scratch = [0u8; 8192];
                    while remaining > 0 {
                        let to_read = remaining.min(scratch.len());
                        match reader.read(&mut scratch[..to_read]) {
                            Ok(0) => break,
                            Ok(n) => remaining -= n,
                            Err(e)
                                if e.kind() == std::io::ErrorKind::Interrupted && is_shutdown() =>
                            {
                                return Ok(RpcReadOutcome::Eof);
                            }
                            Err(_) => break,
                        }
                    }
                }
                return Ok(RpcReadOutcome::ParseError {
                    message: format!(
                        "MCP Content-Length ({content_len} bytes) exceeds {MAX_STDIO_CONTENT_LENGTH} byte limit"
                    ),
                    framing: RpcFraming::ContentLength,
                    fatal,
                });
            }

            let mut body = vec![0u8; content_len];
            match reader.read_exact(&mut body) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::UnexpectedEof
                    ) && is_shutdown() =>
                {
                    return Ok(RpcReadOutcome::Eof);
                }
                Err(e) => return Err(e.into()),
            }
            let text = match String::from_utf8(body) {
                Ok(s) => s,
                Err(e) => {
                    return Ok(RpcReadOutcome::ParseError {
                        message: format!("MCP payload was not valid UTF-8: {e}"),
                        framing: RpcFraming::ContentLength,
                        fatal: false,
                    });
                }
            };
            return Ok(RpcReadOutcome::Message(text, RpcFraming::ContentLength));
        }

        // If SIGTERM interrupted a partial newline-delimited frame before `\n`, exit cleanly
        // rather than emitting a spurious `-32700 Parse error` during shutdown.
        if !line.ends_with('\n') && is_shutdown() {
            return Ok(RpcReadOutcome::Eof);
        }

        return Ok(RpcReadOutcome::Message(
            trimmed.to_string(),
            RpcFraming::Newline,
        ));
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

fn compact_fc_code_envelope(val: &Value) -> Value {
    let Value::Object(map) = val else {
        return val.clone();
    };
    let mut out = serde_json::Map::new();
    for (k, v) in map {
        if k == "result" {
            out.insert(k.clone(), v.clone());
            continue;
        }
        if k == "logs" && v.as_array().is_some_and(Vec::is_empty) {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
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

    #[test]
    fn graceful_sigterm_shutdown_drains_inflight_response_and_stops_before_next_message()
    -> Result<(), Box<dyn std::error::Error>> {
        // Reader that trips the shutdown flag right after delivering the first RPC message,
        // simulating SIGTERM arriving while the first request is in flight.
        struct TriggerAfterFirstMsg<'a> {
            lines: Vec<&'static str>,
            idx: usize,
            offset: usize,
            shutdown: &'a AtomicBool,
        }
        impl Read for TriggerAfterFirstMsg<'_> {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Ok(0)
            }
        }
        impl BufRead for TriggerAfterFirstMsg<'_> {
            fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
                let Some(line) = self.lines.get(self.idx) else {
                    return Ok(&[]);
                };
                Ok(&line.as_bytes()[self.offset..])
            }
            fn consume(&mut self, amt: usize) {
                let Some(line) = self.lines.get(self.idx) else {
                    return;
                };
                self.offset += amt;
                if self.offset >= line.len() {
                    self.offset = 0;
                    self.idx += 1;
                    if self.idx == 1 {
                        self.shutdown.store(true, Ordering::SeqCst);
                    }
                }
            }
        }

        struct EintrReader;
        impl Read for EintrReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "SIGTERM",
                ))
            }
        }

        let tmp = tempfile::TempDir::new()?;
        let ws = tmp.path().join("drain-ws");
        std::fs::create_dir_all(ws.join(".fireclick"))?;
        std::fs::write(
            ws.join(".fireclick/config.toml"),
            "layers = [\"knowledge\"]\n[projection]\nformat = \"none\"\n",
        )?;
        let fc_home = fc_core::FireclickHome::from_path(tmp.path().join("fc-home"));
        let mut rt = AppRuntime::open_for_home(&ws, fc_home)?;

        let shutdown = AtomicBool::new(false);
        let mut reader = TriggerAfterFirstMsg {
            lines: vec![
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            ],
            idx: 0,
            offset: 0,
            shutdown: &shutdown,
        };
        let mut out_buf: Vec<u8> = Vec::new();
        let mut state = McpSessionState::new_borrowed(&mut rt);
        serve_mcp_stream_with_state_and_shutdown(
            &mut state,
            &mut reader,
            &mut out_buf,
            Some(&shutdown),
        )?;

        let out_str = String::from_utf8(out_buf)?;
        let responses: Vec<Value> = out_str
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        assert_eq!(
            responses.len(),
            1,
            "in-flight response #1 must flush completely before draining; #2 must not run: {out_str}"
        );
        assert_eq!(responses[0]["id"], json!(1));
        assert_eq!(responses[0]["result"], json!({}));

        // Also verify ShutdownInterruptReader turns EINTR into clean EOF when shutdown flag is set.
        let mut int_reader = ShutdownInterruptReader::new(EintrReader, &shutdown);
        let mut scratch = [0u8; 16];
        assert_eq!(int_reader.read(&mut scratch)?, 0);
        Ok(())
    }

    #[test]
    fn m5_sigterm_during_partial_content_length_frame_exits_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        struct ChunkedInterruptReader<'a> {
            chunks: Vec<Vec<u8>>,
            idx: usize,
            trigger_shutdown_at: Option<usize>,
            shutdown: &'a AtomicBool,
        }
        impl Read for ChunkedInterruptReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.trigger_shutdown_at == Some(self.idx) {
                    self.shutdown.store(true, Ordering::SeqCst);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "SIGTERM mid-frame",
                    ));
                }
                let Some(chunk) = self.chunks.get(self.idx) else {
                    return Ok(0);
                };
                self.idx += 1;
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                Ok(n)
            }
        }

        let tmp = tempfile::TempDir::new()?;
        let ws = tmp.path().join("partial-frame-ws");
        std::fs::create_dir_all(ws.join(".fireclick"))?;
        std::fs::write(
            ws.join(".fireclick/config.toml"),
            "layers = [\"knowledge\"]\n[projection]\nformat = \"none\"\n",
        )?;
        let fc_home = fc_core::FireclickHome::from_path(tmp.path().join("fc-home"));
        let mut rt = AppRuntime::open_for_home(&ws, fc_home)?;

        // Case 1: Complete Content-Length ping #1 followed by partial Content-Length frame #2
        // interrupted by SIGTERM mid-body -> response #1 flushed cleanly, graceful Ok(()) exit.
        let shutdown_mid = AtomicBool::new(false);
        let ping1 = "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"ping\"}";
        let frame1 = format!("Content-Length: {}\r\n\r\n{ping1}", ping1.len());
        let raw_mid = ChunkedInterruptReader {
            chunks: vec![
                frame1.into_bytes(),
                b"Content-Length: 45\r\n\r\n{\"jsonrpc\":\"2.0\"".to_vec(),
            ],
            idx: 0,
            trigger_shutdown_at: Some(2),
            shutdown: &shutdown_mid,
        };
        let mut mid_reader = BufReader::new(ShutdownInterruptReader::new(raw_mid, &shutdown_mid));
        let mut mid_out: Vec<u8> = Vec::new();
        let mut state_mid = McpSessionState::new_borrowed(&mut rt);
        serve_mcp_stream_with_state_and_shutdown(
            &mut state_mid,
            &mut mid_reader,
            &mut mid_out,
            Some(&shutdown_mid),
        )?;
        let mid_out_str = String::from_utf8(mid_out)?;
        assert!(
            mid_out_str.contains("\"id\":10") && mid_out_str.contains("\"result\":{}"),
            "expected complete ping #1 response before clean mid-frame shutdown, got: {mid_out_str}"
        );
        assert!(
            !mid_out_str.contains("Parse error"),
            "must not emit bogus Parse error on interrupted partial frame: {mid_out_str}"
        );

        // Case 2: SIGTERM arriving right after `Content-Length:` header before blank line.
        let shutdown_hdr = AtomicBool::new(false);
        let raw_hdr = ChunkedInterruptReader {
            chunks: vec![b"Content-Length: 32\r\n".to_vec()],
            idx: 0,
            trigger_shutdown_at: Some(1),
            shutdown: &shutdown_hdr,
        };
        let mut hdr_reader = BufReader::new(ShutdownInterruptReader::new(raw_hdr, &shutdown_hdr));
        let mut hdr_out: Vec<u8> = Vec::new();
        let mut state_hdr = McpSessionState::new_borrowed(&mut rt);
        serve_mcp_stream_with_state_and_shutdown(
            &mut state_hdr,
            &mut hdr_reader,
            &mut hdr_out,
            Some(&shutdown_hdr),
        )?;
        assert!(hdr_out.is_empty());

        // Case 3: Genuine truncated Content-Length frame WITHOUT SIGTERM MUST still return Err.
        let no_shutdown = AtomicBool::new(false);
        let truncated: &[u8] = b"Content-Length: 50\r\n\r\n{\"jsonrpc\":";
        let mut trunc_reader = BufReader::new(truncated);
        let err = read_rpc_message(&mut trunc_reader, Some(&no_shutdown))
            .expect_err("truncated frame without SIGTERM must still fail");
        assert!(
            err.to_string().contains("failed to fill whole buffer")
                || err.to_string().contains("I/O error"),
            "unexpected error: {err}"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn m4_self_pipe_poll_has_zero_missed_wakeup_race_on_idle_stdin()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::fd::FromRawFd;

        let (stdin_r, stdin_w) =
            create_nonblocking_cloexec_pipe().ok_or("create stdin test pipe")?;
        let (wake_r, wake_w) = create_nonblocking_cloexec_pipe().ok_or("create wake test pipe")?;

        // Verify `fcntl` variadic flags actually set O_NONBLOCK and FD_CLOEXEC cleanly.
        // SAFETY: `wake_r` and `wake_w` are valid open fds created above.
        unsafe {
            assert_ne!(fcntl(wake_r, F_GETFL) & O_NONBLOCK, 0);
            assert_ne!(fcntl(wake_r, F_GETFD) & FD_CLOEXEC, 0);
            assert_ne!(fcntl(wake_w, F_GETFL) & O_NONBLOCK, 0);
            assert_ne!(fcntl(wake_w, F_GETFD) & FD_CLOEXEC, 0);
        }

        // Case 1: Normal data arrives on stdin while wake pipe is idle -> reads data cleanly.
        let payload = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
        // SAFETY: `stdin_w` is valid open write end.
        let written = unsafe { write(stdin_w, payload.as_ptr().cast(), payload.len()) };
        assert_eq!(written, payload.len().cast_signed());

        // SAFETY: take ownership of `stdin_r` in a `std::fs::File` for `Read`.
        let stdin_file = unsafe { std::fs::File::from_raw_fd(stdin_r) };
        let shutdown = AtomicBool::new(false);
        let mut rdr =
            ShutdownInterruptReader::with_poll_fds(stdin_file, &shutdown, stdin_r, Some(wake_r));
        let mut buf = [0u8; 128];
        let n = rdr.read(&mut buf)?;
        assert_eq!(&buf[..n], payload);

        // Case 2: Simulate SIGTERM arriving right AFTER the initial atomic check and BEFORE `poll`
        // enters the kernel: keep `shutdown = false` so the fast-path `if self.shutdown.load()`
        // does NOT short-circuit, write 1 byte to `wake_w` while `stdin_w` stays open and idle ->
        // `poll` MUST wake immediately with Ok(0) instead of blocking forever on idle stdin!
        let byte: u8 = 1;
        // SAFETY: `wake_w` is valid open write end.
        assert_eq!(unsafe { write(wake_w, (&raw const byte).cast(), 1) }, 1);
        let n_race = rdr.read(&mut buf)?;
        assert_eq!(
            n_race, 0,
            "self-pipe byte queued before poll() must wake immediately with EOF (zero race)"
        );

        // Drain the wake pipe and test Case 3: thread wakes a blocked `poll()` on idle stdin.
        drain_nonblocking_fd(wake_r);
        let shutdown_bg = std::sync::Arc::new(AtomicBool::new(false));
        let shutdown_bg_clone = std::sync::Arc::clone(&shutdown_bg);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            shutdown_bg_clone.store(true, Ordering::SeqCst);
            let b: u8 = 1;
            // SAFETY: `wake_w` remains open until thread joins.
            unsafe {
                let _ = write(wake_w, (&raw const b).cast(), 1);
            }
        });
        let start = std::time::Instant::now();
        let mut rdr_bg =
            ShutdownInterruptReader::with_poll_fds(rdr.inner, &shutdown_bg, stdin_r, Some(wake_r));
        let n_bg = rdr_bg.read(&mut buf)?;
        let elapsed = start.elapsed();
        handle.join().expect("join wake thread");
        assert_eq!(n_bg, 0, "concurrent self-pipe wakeup must return clean EOF");
        assert!(
            elapsed < Duration::from_secs(2),
            "blocked poll() must wake promptly on self-pipe signal, took {elapsed:?}"
        );

        // SAFETY: close remaining raw fds (`stdin_r` is dropped via `rdr_bg.inner`).
        unsafe {
            let _ = close(stdin_w);
            let _ = close(wake_r);
            let _ = close(wake_w);
        }
        Ok(())
    }

    #[test]
    fn r10_h1_stdio_mcp_rejects_duplicate_json_keys_with_parse_error()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let ws = tmp.path().join("dup-key-ws");
        std::fs::create_dir_all(ws.join(".fireclick"))?;
        std::fs::write(
            ws.join(".fireclick/config.toml"),
            "layers = [\"knowledge\", \"tasks\"]\n[projection]\nformat = \"none\"\n",
        )?;
        let fc_home = fc_core::FireclickHome::from_path(tmp.path().join("fc-home"));
        let mut rt = AppRuntime::open_for_home(&ws, fc_home)?;

        // Frame 1: duplicate nested key in `fc_batch` tool call MUST return -32700 Parse error
        // and MUST NOT create any task in the store.
        // Frame 2: duplicate top-level key MUST also return -32700 Parse error.
        // Frame 3: subsequent valid `ping` request MUST still succeed on the same stream.
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"fc_batch\",\"arguments\":{\"task\":{\"id\":\"task-dup\",\"title\":\"First\",\"title\":\"Second\"}}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\",\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n"
        );
        let mut reader = BufReader::new(input.as_bytes());
        let mut out_buf: Vec<u8> = Vec::new();
        let mut state = McpSessionState::new_borrowed(&mut rt);
        serve_mcp_stream_with_state_and_shutdown(&mut state, &mut reader, &mut out_buf, None)?;

        let out_str = String::from_utf8(out_buf)?;
        let responses: Vec<Value> = out_str
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        assert_eq!(responses.len(), 3, "expected 3 responses, got: {out_str}");
        assert_eq!(responses[0]["error"]["code"], json!(-32700));
        assert!(
            responses[0]["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("Parse error:"),
            "expected Parse error for nested duplicate key, got: {}",
            responses[0]
        );
        assert_eq!(responses[1]["error"]["code"], json!(-32700));
        assert_eq!(responses[2]["id"], json!(3));
        assert_eq!(responses[2]["result"], json!({}));

        assert!(
            rt.store.get_task("task-dup")?.is_none(),
            "rejected duplicate-key fc_batch call must not mutate the store"
        );
        Ok(())
    }

    #[test]
    fn stdio_content_length_oversize_and_invalid_utf8_emit_parse_error_and_keep_serving()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let fc_home = fc_core::FireclickHome::from_path(tmp.path().join("home"));
        let mut rt = AppRuntime::open_for_home(tmp.path(), fc_home)?;

        // Frame 1: invalid UTF-8 Content-Length payload -> -32700 Parse error, server stays alive.
        let bad_utf8: &[u8] = &[0xff, 0xfe, 0xfd];
        let mut input = Vec::new();
        input.extend_from_slice(format!("Content-Length: {}\r\n\r\n", bad_utf8.len()).as_bytes());
        input.extend_from_slice(bad_utf8);

        // Frame 2: oversize Content-Length (just over 4 MiB) with matching body drained -> -32700, server stays alive.
        let over_len = MAX_STDIO_CONTENT_LENGTH + 16;
        input.extend_from_slice(format!("Content-Length: {over_len}\r\n\r\n").as_bytes());
        input.extend(std::iter::repeat_n(b' ', over_len));

        // Frame 3: valid ping right after MUST succeed!
        let ping = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
        input.extend_from_slice(format!("Content-Length: {}\r\n\r\n{ping}", ping.len()).as_bytes());

        let mut reader = BufReader::new(input.as_slice());
        let mut out_buf: Vec<u8> = Vec::new();
        let mut state = McpSessionState::new_borrowed(&mut rt);
        serve_mcp_stream_with_state_and_shutdown(&mut state, &mut reader, &mut out_buf, None)?;

        let out_str = String::from_utf8(out_buf)?;
        let mut msgs = Vec::new();
        let mut rest = out_str.as_str();
        while let Some(after_hdr) = rest.strip_prefix("Content-Length: ") {
            let (len_s, body_start) = after_hdr
                .split_once("\r\n\r\n")
                .ok_or("missing header terminator")?;
            let n: usize = len_s.parse()?;
            msgs.push(serde_json::from_str::<Value>(&body_start[..n])?);
            rest = &body_start[n..];
        }
        assert_eq!(msgs.len(), 3, "expected 3 framed responses, got: {out_str}");
        assert_eq!(msgs[0]["error"]["code"], json!(-32700));
        assert!(
            msgs[0]["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("UTF-8")
        );
        assert_eq!(msgs[1]["error"]["code"], json!(-32700));
        assert!(
            msgs[1]["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("exceeds")
        );
        assert_eq!(msgs[2]["id"], json!(7));
        assert_eq!(msgs[2]["result"], json!({}));

        // Invalid Content-Length header integer emits -32700 and terminates cleanly instead of Err.
        let mut bad_hdr_reader = BufReader::new("Content-Length: notanumber\r\n\r\n".as_bytes());
        let mut bad_hdr_out: Vec<u8> = Vec::new();
        let mut state2 = McpSessionState::new_borrowed(&mut rt);
        serve_mcp_stream_with_state_and_shutdown(
            &mut state2,
            &mut bad_hdr_reader,
            &mut bad_hdr_out,
            None,
        )?;
        let bad_hdr_str = String::from_utf8(bad_hdr_out)?;
        assert!(bad_hdr_str.contains("-32700"), "got: {bad_hdr_str}");
        assert!(bad_hdr_str.contains("invalid MCP Content-Length"));
        Ok(())
    }

    #[test]
    fn stdio_mixed_case_content_length_and_bounded_newline_frames()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let fc_home = fc_core::FireclickHome::from_path(tmp.path().join("home"));
        let mut rt = AppRuntime::open_for_home(tmp.path(), fc_home)?;

        // 1. Mixed-case Content-length header must be recognized as Content-Length framing.
        let ping = r#"{"jsonrpc":"2.0","id":11,"method":"ping"}"#;
        let framed = format!("Content-length: {}\r\n\r\n{ping}", ping.len());
        let mut reader = BufReader::new(framed.as_bytes());
        let mut out_buf = Vec::new();
        let mut state = McpSessionState::new_borrowed(&mut rt);
        serve_mcp_stream_with_state_and_shutdown(&mut state, &mut reader, &mut out_buf, None)?;
        let out_str = String::from_utf8(out_buf)?;
        assert!(
            out_str.starts_with("Content-Length: "),
            "expected Content-Length response for mixed-case header, got: {out_str}"
        );
        assert!(out_str.contains("\"id\":11"), "got: {out_str}");

        // 2. Oversized newline frame + invalid UTF-8 newline frame emit -32700 and keep serving.
        let mut input = Vec::new();
        input.extend(std::iter::repeat_n(b'a', MAX_STDIO_CONTENT_LENGTH + 32));
        input.push(b'\n');
        input.extend_from_slice(&[0xff, 0xfe, b'\n']);
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":12,\"method\":\"ping\"}\n");
        let mut reader2 = BufReader::new(input.as_slice());
        let mut out_buf2 = Vec::new();
        let mut state2 = McpSessionState::new_borrowed(&mut rt);
        serve_mcp_stream_with_state_and_shutdown(&mut state2, &mut reader2, &mut out_buf2, None)?;
        let lines: Vec<Value> = String::from_utf8(out_buf2)?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            lines.len(),
            3,
            "expected 3 newline responses, got: {lines:?}"
        );
        assert_eq!(lines[0]["error"]["code"], json!(-32700));
        assert!(
            lines[0]["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("exceeds")
        );
        assert_eq!(lines[1]["error"]["code"], json!(-32700));
        assert!(
            lines[1]["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("UTF-8")
        );
        assert_eq!(lines[2]["id"], json!(12));
        assert_eq!(lines[2]["result"], json!({}));
        Ok(())
    }
}
