use super::{Deserialize, Path, PathBuf, Serialize, env, fs};

pub fn is_subprocess_guarded() -> bool {
    [
        "FIRECLICK_SUBPROCESS",
        "FABRIKIT_KB_SUBPROCESS",
        "FABRIKIT_PI_KB_SUBPROCESS",
    ]
    .into_iter()
    .any(env_flag_truthy)
}

pub fn env_flag_truthy(key: &str) -> bool {
    env::var(key).is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

pub fn env_flag_disabled(key: &str) -> bool {
    env::var(key).is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

pub fn exp_safety_upsert_enabled() -> bool {
    env_flag_truthy("FIRECLICK_EXP_SAFETY_UPSERT")
}

pub fn safety_anchor_and_upsert_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_SAFETY_UPSERT")
}

pub fn exp_unhobbled_batch_enabled() -> bool {
    env_flag_truthy("FIRECLICK_EXP_UNHOBBLED_BATCH")
}

pub fn exp_task_slices_verify_enabled() -> bool {
    env_flag_truthy("FIRECLICK_EXP_TASK_SLICES_VERIFY")
}

pub fn decision_dag_and_roles_default_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_DECISION_DAG_ROLES")
}

pub fn exp_overlap_leases_lenses_enabled() -> bool {
    env_flag_truthy("FIRECLICK_EXP_OVERLAP_LEASES_LENSES")
}

pub fn lease_guard_default_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_OVERLAP_LEASES_LENSES")
}

pub fn exp_knowledge_v2_enabled() -> bool {
    env_flag_truthy("FIRECLICK_EXP_KNOWLEDGE_V2")
}

pub fn knowledge_v2_default_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_KNOWLEDGE_V2")
}

pub fn delta_l0_enabled() -> bool {
    exp_unhobbled_batch_enabled() || knowledge_v2_default_enabled()
}

pub fn exp_subtractive_diet_enabled() -> bool {
    if env_flag_disabled("FIRECLICK_EXP_SUBTRACTIVE_DIET") {
        return false;
    }
    env_flag_truthy("FIRECLICK_EXP_SUBTRACTIVE_DIET")
        || (!exp_unhobbled_batch_enabled()
            && !exp_knowledge_v2_enabled()
            && !matches!(
                env::var("FIRECLICK_EXP_TOOL_ARCH")
                    .ok()
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref(),
                Some("lazy-cache" | "lazy" | "l1-cache" | "default" | "legacy" | "0" | "off")
            )
            && matches!(
                detect_active_harness_id(),
                "claude-code" | "codex" | "grok" | "antigravity"
            ))
}

pub fn exp_r1_consensus_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_R1_CONSENSUS")
}

pub fn exp_l2_scout_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_L2_SCOUT")
}

pub fn exp_output_compress_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_OUTPUT_COMPRESS")
}

pub fn exp_passive_provenance_guard_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_PASSIVE_GUARD")
}

pub fn exp_r2_consensus_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_R2_CONSENSUS")
}

pub fn exp_r3_consensus_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_R3_CONSENSUS")
}

pub fn exp_p5_tier0_topology_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_P5_TIER0_TOPOLOGY")
}

pub fn exp_p5_anchor_refs_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_P5_ANCHOR_REFS")
}

pub fn exp_p5_streams_intake_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_P5_STREAMS_INTAKE")
}

pub fn exp_p5_parallel_briefs_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_P5_PARALLEL_BRIEFS")
}

pub fn exp_p5_named_critics_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_P5_NAMED_CRITICS")
}

pub fn exp_p5_epistemic_loops_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_P5_EPISTEMIC_LOOPS")
}

pub fn exp_p5_portfolio_validate_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_P5_PORTFOLIO_VALIDATE")
}

pub fn exp_uplevel_signal_gate_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_UPLEVEL_SIGNAL_GATE")
}

pub fn exp_uplevel_orient_localize_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_UPLEVEL_ORIENT_LOCALIZE")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactCapsuleMode {
    Off,
    Compact,
    Symbol,
}

pub fn env_flag_enabled(key: &str) -> bool {
    matches!(
        env::var(key)
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

pub fn exp_w11_ambient_route_enabled() -> bool {
    !env_flag_disabled("FIRECLICK_EXP_W11_AMBIENT_ROUTE")
}

pub fn exp_w11_compact_capsule_mode() -> CompactCapsuleMode {
    match env::var("FIRECLICK_EXP_W11_COMPACT_CAPSULE")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("0" | "false" | "no" | "off") => CompactCapsuleMode::Off,
        Some("compact") => CompactCapsuleMode::Compact,
        Some("1" | "true" | "yes" | "on" | "symbol" | "rich" | "symbols") | None => {
            CompactCapsuleMode::Symbol
        }
        _ => CompactCapsuleMode::Symbol,
    }
}

/// Phase 15 validation loop + Rust diff-SHA closure/Stop gate (opt-in during factorial screening).
pub fn exp_p15_validation_gate_enabled() -> bool {
    env_flag_truthy("FIRECLICK_EXP_P15_VALIDATION_GATE")
}

/// Phase 15 Mode 2 Orchestrator-Arbiter + aggressive parallel fan-out brief posture (opt-in during factorial screening).
pub fn exp_p15_mode2_arbiter_enabled() -> bool {
    env_flag_truthy("FIRECLICK_EXP_P15_MODE2_ARBITER")
}

#[cfg(test)]
#[derive(Debug, Clone)]
enum AmbientSessionIdOverride {
    Unset,
    ExplicitNone,
    ExplicitSome(String),
}

#[cfg(test)]
thread_local! {
    static AMBIENT_SESSION_ID_OVERRIDE: std::cell::RefCell<AmbientSessionIdOverride> =
        const { std::cell::RefCell::new(AmbientSessionIdOverride::Unset) };
}

#[cfg(test)]
pub(crate) struct AmbientSessionIdGuard {
    prev: AmbientSessionIdOverride,
}

#[cfg(test)]
impl Drop for AmbientSessionIdGuard {
    fn drop(&mut self) {
        let prev = std::mem::replace(&mut self.prev, AmbientSessionIdOverride::Unset);
        AMBIENT_SESSION_ID_OVERRIDE.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

#[cfg(test)]
pub(crate) fn push_ambient_session_id_override(session_id: Option<&str>) -> AmbientSessionIdGuard {
    let next = session_id.map_or(AmbientSessionIdOverride::ExplicitNone, |s| {
        AmbientSessionIdOverride::ExplicitSome(s.to_string())
    });
    let prev = AMBIENT_SESSION_ID_OVERRIDE.with(|cell| cell.replace(next));
    AmbientSessionIdGuard { prev }
}

/// Resolves the active session identifier from explicit input or ambient harness environment variables
/// (`FIRECLICK_SESSION_ID`, `CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`, `GROK_SESSION_ID`, `ANTIGRAVITY_CONVERSATION_ID`).
pub fn resolve_ambient_session_id(explicit: Option<&str>) -> Option<String> {
    if let Some(s) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    #[cfg(test)]
    match AMBIENT_SESSION_ID_OVERRIDE.with(|cell| cell.borrow().clone()) {
        AmbientSessionIdOverride::ExplicitSome(s) => return Some(s),
        AmbientSessionIdOverride::ExplicitNone => return None,
        AmbientSessionIdOverride::Unset => {}
    }
    for var in [
        "FIRECLICK_SESSION_ID",
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_THREAD_ID",
        "GROK_SESSION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
    ] {
        if let Some(val) = env::var(var)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Some(val);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolArchMode {
    Core4,
    CodeModeHot3,
}

impl ToolArchMode {
    pub fn resolve() -> Self {
        match env::var("FIRECLICK_EXP_TOOL_ARCH")
            .ok()
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("code-hot3" | "hot3-code") => Self::CodeModeHot3,
            _ => Self::Core4,
        }
    }
}

thread_local! {
    static ACTIVE_HARNESS_OVERRIDE: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

pub struct ActiveHarnessGuard {
    prev: Option<&'static str>,
}

impl Drop for ActiveHarnessGuard {
    fn drop(&mut self) {
        ACTIVE_HARNESS_OVERRIDE.with(|cell| cell.set(self.prev));
    }
}

pub fn push_active_harness_override(harness_id: &'static str) -> ActiveHarnessGuard {
    let prev = ACTIVE_HARNESS_OVERRIDE.with(|cell| cell.replace(Some(harness_id)));
    ActiveHarnessGuard { prev }
}

pub fn detect_active_harness_id() -> &'static str {
    if let Ok(raw) = env::var("FIRECLICK_HARNESS") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claudecode" => return "claude-code",
            "codex" => return "codex",
            "grok" => return "grok",
            "antigravity" | "agy" => return "antigravity",
            "pi" => return "pi",
            _ => {}
        }
    }
    if let Some(scoped) = ACTIVE_HARNESS_OVERRIDE.with(std::cell::Cell::get) {
        return scoped;
    }
    if env::var_os("CLAUDE_PLUGIN_ROOT").is_some()
        || env::var_os("CLAUDE_PROJECT_DIR").is_some()
        || env::var_os("CLAUDECODE").is_some()
    {
        return "claude-code";
    }
    if env::var_os("GROK_PLUGIN_ROOT").is_some()
        || env::var_os("GROK_WORKSPACE_ROOT").is_some()
        || env::var_os("GROK_SESSION_ID").is_some()
    {
        return "grok";
    }
    if env::var_os("CODEX_CI").is_some()
        || env::var_os("CODEX_SANDBOX").is_some()
        || env::var_os("CODEX_THREAD_ID").is_some()
    {
        return "codex";
    }
    if env::var_os("PI_CODING_AGENT_DIR").is_some() || env::var_os("PI_SESSION_ID").is_some() {
        return "pi";
    }
    if env::var_os("ANTIGRAVITY_CLI_ALIAS").is_some()
        || env::var_os("ANTIGRAVITY_LS_ADDRESS").is_some()
        || env::var_os("ANTIGRAVITY_CONVERSATION_ID").is_some()
    {
        return "antigravity";
    }
    "generic"
}

/// Lightweight path-level check for whether a directory is a global plugin installation root
/// (such as `~/.gemini/config/plugins/fireclick`) rather than a user project directory.
/// Checked before opening a SQLite store so global plugin installs never create or pollute a store.
pub fn is_plugin_install_dir_path(dir: &Path) -> bool {
    let root = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    // If the directory (or any ancestor) is a real Git repository (e.g. developing fireclick itself
    // inside `plugins/antigravity`), treat it as a normal project workspace rather than an installed
    // global plugin cache.
    if root.ancestors().any(|anc| anc.join(".git").exists()) {
        return false;
    }

    for var in ["FIRECLICK_PLUGIN_ROOT", "PLUGIN_ROOT"] {
        if let Some(raw) = env::var_os(var)
            && !raw.is_empty()
        {
            let candidate = PathBuf::from(raw);
            let canon = std::fs::canonicalize(&candidate).unwrap_or(candidate);
            if canon == root {
                return true;
            }
        }
    }

    root.join("plugin.json").is_file()
        && (root.join("mcp_config.json").is_file() || root.join("hooks.json").is_file())
}

/// Detects whether a non-Git workspace resolution points at a global plugin installation directory
/// (such as `~/.gemini/config/plugins/fireclick`) rather than a user project directory.
pub fn is_plugin_install_dir(workspace: &fc_core::WorkspaceResolution) -> bool {
    if workspace.is_git_repo {
        return false;
    }
    is_plugin_install_dir_path(&workspace.workspace_root)
}

/// Returns `true` when `dir` is an ambient non-project directory (`$HOME`, `/tmp`, `/var/folders`,
/// `~/.gemini/antigravity/scratch`, or `~/.agents/fireclick`) that should never accumulate passive
/// `Stop` L1 extractions or hijack an active Git repo session.
pub fn is_non_project_ambient_dir(dir: &Path) -> bool {
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if canon.ancestors().any(|anc| anc.join(".git").exists()) {
        return false;
    }
    let tmp_canon = fs::canonicalize(env::temp_dir()).unwrap_or_else(|_| env::temp_dir());
    if canon.starts_with(&tmp_canon)
        || canon.starts_with("/tmp")
        || canon.starts_with("/private/tmp")
        || canon.starts_with("/var/folders")
        || canon.starts_with("/private/var/folders")
    {
        return true;
    }
    if let Some(home) = env::var_os("HOME").filter(|h| !h.is_empty()) {
        let home_pb = PathBuf::from(home);
        let home_canon = fs::canonicalize(&home_pb).unwrap_or(home_pb);
        if canon == home_canon {
            return true;
        }
        let agy_scratch = home_canon.join(".gemini/antigravity/scratch");
        if canon == agy_scratch || canon.starts_with(&agy_scratch) {
            return true;
        }
        let fc_home = home_canon.join(".agents/fireclick");
        if canon == fc_home || canon.starts_with(&fc_home) {
            return true;
        }
    }
    false
}

/// Resolves the canonical main Git repository root for any file or directory path inside a
/// normal Git checkout or a reciprocally verified linked Git worktree, in pure Rust without
/// spawning `git`. Spoofed/one-way `.git` files without reciprocal `<common>/worktrees/<name>/gitdir`
/// verification are strictly rejected (`None`).
pub fn resolve_git_repo_root_for_path(path: &Path) -> Option<PathBuf> {
    let start = if path.is_file() {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    let canon = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    for anc in canon.ancestors() {
        let dot_git = anc.join(".git");
        if dot_git.is_dir() {
            return Some(anc.to_path_buf());
        }
        if dot_git.is_file() {
            if let Some(common_git) = fc_core::resolve_verified_git_worktree_common_dir(anc) {
                if common_git.file_name().is_some_and(|n| n == ".git")
                    && let Some(main_repo) = common_git.parent()
                    && main_repo.is_dir()
                {
                    return Some(
                        fs::canonicalize(main_repo).unwrap_or_else(|_| main_repo.to_path_buf()),
                    );
                }
                // Verified linked worktree of a bare repository (`<repo>.git/worktrees/<name>`).
                return Some(anc.to_path_buf());
            }
            return None;
        }
    }
    None
}

/// If `dir` is a non-Git container directory whose immediate Git-worktree subdirectories all belong
/// to the same single canonical Git repository (e.g. `~/Code/cosmo-worktrees/` holding linked
/// worktrees of `~/Code/cosmo`), returns that canonical repository root.
pub fn canonical_git_repo_root_if_worktree_container(dir: &Path) -> Option<PathBuf> {
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !canon.is_dir() || canon.ancestors().any(|anc| anc.join(".git").exists()) {
        return None;
    }
    let entries = fs::read_dir(&canon).ok()?;
    let mut linked_wt_count = 0usize;
    let mut common_repo: Option<PathBuf> = None;
    for entry in entries.flatten().take(64) {
        let child = entry.path();
        if !child.is_dir() {
            continue;
        }
        let dot_git = child.join(".git");
        if !dot_git.exists() {
            continue;
        }
        if dot_git.is_file() {
            linked_wt_count += 1;
        }
        let repo = resolve_git_repo_root_for_path(&child)?;
        match &common_repo {
            None => common_repo = Some(repo),
            Some(prev) if prev == &repo => {}
            Some(_) => return None,
        }
    }
    if linked_wt_count > 0 {
        common_repo
    } else {
        None
    }
}

/// Collapses non-Git worktree-container directories (such as `~/Code/cosmo-worktrees`) into their
/// canonical Git repository root when either that repo is already attached or the container's
/// basename names a worktree folder, deduplicating the resulting workspace list.
pub fn collapse_worktree_container_roots(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let canon_roots: Vec<PathBuf> = roots
        .into_iter()
        .map(|r| fs::canonicalize(&r).unwrap_or(r))
        .collect();
    let mut out = Vec::with_capacity(canon_roots.len());
    for root in &canon_roots {
        let effective =
            if let Some(target_repo) = canonical_git_repo_root_if_worktree_container(root) {
                let name_is_wt = root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|s| s.to_ascii_lowercase().contains("worktree"));
                if name_is_wt || canon_roots.contains(&target_repo) {
                    target_repo
                } else {
                    root.clone()
                }
            } else {
                root.clone()
            };
        if !out.contains(&effective) {
            out.push(effective);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRole {
    Director,
    Worker,
    Critic,
}

impl AgentRole {
    pub fn resolve(explicit: Option<&str>) -> Self {
        let candidate = explicit
            .map(ToString::to_string)
            .or_else(|| env::var("FIRECLICK_ROLE").ok());
        match candidate
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("worker" | "subagent" | "implementer") => Self::Worker,
            Some("critic" | "reviewer" | "verifier") => Self::Critic,
            _ => Self::Director,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Director => "director",
            Self::Worker => "worker",
            Self::Critic => "critic",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskReviewLens {
    Security,
    Skeptic,
    Verifier,
    Research,
}

impl RiskReviewLens {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "security" | "sec" => Some(Self::Security),
            "skeptic" | "concurrency" | "retry" => Some(Self::Skeptic),
            "verifier" | "verify" | "wire" | "code" => Some(Self::Verifier),
            "research" | "audit" | "analysis" | "design" => Some(Self::Research),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Security => "Security",
            Self::Skeptic => "Skeptic",
            Self::Verifier => "Verifier",
            Self::Research => "Research",
        }
    }

    pub const fn advisory_line(self) -> &'static str {
        match self {
            Self::Security => {
                "[fc_review_lens:Security] High-risk auth/crypto/trust-boundary surface detected (apply ONLY this single lens): verify constant-time secret/token/signature comparison, one-time state/nonce replay invalidation, untrusted input handling, and secret hygiene before closing."
            }
            Self::Skeptic => {
                "[fc_review_lens:Skeptic] Stateful retry/concurrency/lease surface detected (apply ONLY this single lens): check for in-place payload/header mutation across retries, duplicate-delivery idempotency, and partial-failure rollback before closing."
            }
            Self::Verifier => {
                "[fc_review_lens:Verifier] Wire/framing/schema conservation surface detected (apply ONLY this single lens): test boundary conditions (multi-byte UTF-8 vs char length, split chunks, schema round-trip, and task closure gates) before closing."
            }
            Self::Research => {
                "[fc_review_lens:Research] Independent research & evidence validation lens: verify every headline claim against primary source code/raw data (`file:line` or command output), check denominator/sampling traps and positive controls, and loop gaps back to the Researcher."
            }
        }
    }
}

/// Selects AT MOST ONE primary review lens matched to the highest-risk surface of `rel_paths` and `diff_or_content`
/// (`None` on routine low-risk edits so zero unnecessary review overhead is incurred).
pub fn infer_risk_review_lens(
    rel_paths: &[String],
    diff_or_content: &str,
) -> Option<RiskReviewLens> {
    let paths_lower = rel_paths.join(" ").to_ascii_lowercase();
    let diff_lower = diff_or_content.to_ascii_lowercase();

    let security_path = [
        "auth",
        "oauth",
        "jwt",
        "token",
        "crypto",
        "hmac",
        "secret",
        "session",
        "webhook",
        "permission",
        "rbac",
        "security",
    ]
    .iter()
    .any(|kw| paths_lower.contains(kw));

    let security_diff = [
        "timingsafeequal",
        "signature",
        "oauth",
        "csrf",
        "nonce",
        "hmac",
        "bearer ",
        "client_secret",
        "child_process",
        "innerhtml",
        "eval(",
    ]
    .iter()
    .any(|kw| diff_lower.contains(kw));

    if security_path || security_diff {
        return Some(RiskReviewLens::Security);
    }

    let skeptic_hit = [
        "retry",
        "backoff",
        "idempoten",
        "lease",
        "mutex",
        "concurrent",
        "dedup",
        "rollback",
        "deadlock",
    ]
    .iter()
    .any(|kw| paths_lower.contains(kw) || diff_lower.contains(kw));

    if skeptic_hit {
        return Some(RiskReviewLens::Skeptic);
    }

    let verifier_hit = [
        "frame",
        "framing",
        "codec",
        "wire",
        "bytelength",
        "checksum",
        "crc32",
        "migration",
        "ledger",
    ]
    .iter()
    .any(|kw| paths_lower.contains(kw) || diff_lower.contains(kw));

    if verifier_hit {
        return Some(RiskReviewLens::Verifier);
    }

    None
}

pub fn resolve_effective_cwd(explicit_cwd: Option<&Path>, hook_cwd: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit_cwd.filter(|p| !p.as_os_str().is_empty()) {
        return p.to_path_buf();
    }
    if let Some(p) = hook_cwd.filter(|p| !p.as_os_str().is_empty()) {
        return p.to_path_buf();
    }
    for var in ["CLAUDE_PROJECT_DIR", "GROK_WORKSPACE_ROOT"] {
        if let Some(val) = env::var(var)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            let p = PathBuf::from(val);
            if p.exists() {
                return p;
            }
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}
