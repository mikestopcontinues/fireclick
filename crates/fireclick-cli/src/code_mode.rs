use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use boa_engine::{
    Context, JsArgs, JsError, JsNativeError, JsObject, JsResult, JsValue, NativeFunction, Script,
    Source,
    context::ContextBuilder,
    job::{GenericJob, Job, JobExecutor, PromiseJob},
    js_string,
    object::FunctionObjectBuilder,
    property::Attribute,
    vm::RuntimeLimits,
};
use fc_core::{
    ExternalEffectLedger, ExternalEffectOutcome, KnowledgeStore, Layer, LeaseFenceToken,
    NewExternalEffectIntent, SessionArchive,
};
use serde_json::{Value, json};

use crate::backend::ExecutionContext;
use crate::mcp::invoke_mcp_tool_with_ctx;
use crate::runtime::{AppRuntime, CliError};

const DEFAULT_LOOP_ITERATION_LIMIT: u64 = 25_000;
const DEFAULT_RECURSION_LIMIT: usize = 48;
const DEFAULT_STACK_SIZE_LIMIT: usize = 10_240;
const MAX_MICROTASK_JOBS: usize = 1_024;
const MAX_TOTAL_TICKS: u64 = 25_000;
const MAX_JS_ALLOC_BYTES: usize = 16 * 1024 * 1024;
const MAX_HOST_CALLS: usize = 512;
pub const MAX_SCRIPT_BYTES: usize = 128 * 1024;
pub const MAX_RESULT_BYTES: usize = 4 * 1024 * 1024;
const EXEC_TIMEOUT_REMOTE: Duration = Duration::from_secs(15);
const EXEC_TIMEOUT_LOCAL: Duration = Duration::from_secs(30);

pub fn effective_exec_timeout(is_remote: bool) -> Duration {
    if let Ok(raw) = std::env::var("FIRECLICK_CODE_TIMEOUT_MS")
        && let Ok(ms) = raw.trim().parse::<u64>()
        && ms >= 1
    {
        return Duration::from_millis(ms.min(300_000));
    }
    if is_remote {
        EXEC_TIMEOUT_REMOTE
    } else {
        EXEC_TIMEOUT_LOCAL
    }
}

struct BoundedJobExecutor {
    promise_jobs: RefCell<VecDeque<PromiseJob>>,
    generic_jobs: RefCell<VecDeque<GenericJob>>,
    enqueued: Cell<usize>,
    executed: Cell<usize>,
    limit_err: RefCell<Option<String>>,
    max_jobs: usize,
    deadline: Instant,
}

impl BoundedJobExecutor {
    fn new(max_jobs: usize, deadline: Instant) -> Self {
        Self {
            promise_jobs: RefCell::new(VecDeque::new()),
            generic_jobs: RefCell::new(VecDeque::new()),
            enqueued: Cell::new(0),
            executed: Cell::new(0),
            limit_err: RefCell::new(None),
            max_jobs,
            deadline,
        }
    }

    fn clear(&self) {
        self.promise_jobs.borrow_mut().clear();
        self.generic_jobs.borrow_mut().clear();
    }

    fn record_error(&self, msg: String) {
        let mut slot = self.limit_err.borrow_mut();
        if slot.is_none() {
            *slot = Some(msg);
        }
    }
}

impl JobExecutor for BoundedJobExecutor {
    fn enqueue_job(self: Rc<Self>, job: Job, _context: &mut Context) {
        if self.limit_err.borrow().is_some() {
            return;
        }
        let count = self.enqueued.get().saturating_add(1);
        self.enqueued.set(count);
        if count > self.max_jobs {
            self.record_error(format!(
                "[fc_code_limit] Microtask job limit exceeded (max {MAX_MICROTASK_JOBS})"
            ));
            self.clear();
            return;
        }
        match job {
            Job::PromiseJob(p) => self.promise_jobs.borrow_mut().push_back(p),
            Job::GenericJob(g) => self.generic_jobs.borrow_mut().push_back(g),
            Job::TimeoutJob(_) | Job::IntervalJob(_) => {
                self.record_error(
                    "[fc_code_limit] Timer jobs are disabled in Code Mode sandbox".to_string(),
                );
                self.clear();
            }
            Job::AsyncJob(_) | Job::FinalizationRegistryCleanupJob(_) | _ => {}
        }
    }

    fn run_jobs(self: Rc<Self>, context: &mut Context) -> JsResult<()> {
        loop {
            if let Some(err) = self.limit_err.borrow_mut().take() {
                self.clear();
                return Err(js_err(err));
            }
            if Instant::now() >= self.deadline {
                self.clear();
                return Err(js_err(
                    "[fc_code_timeout] Code Mode execution exceeded wall-clock deadline",
                ));
            }

            let next_promise = self.promise_jobs.borrow_mut().pop_front();
            let next_generic = if next_promise.is_none() {
                self.generic_jobs.borrow_mut().pop_front()
            } else {
                None
            };
            if next_promise.is_none() && next_generic.is_none() {
                break;
            }

            let done = self.executed.get().saturating_add(1);
            self.executed.set(done);
            if done > self.max_jobs {
                self.clear();
                return Err(js_err(format!(
                    "[fc_code_limit] Microtask job limit exceeded (max {MAX_MICROTASK_JOBS})"
                )));
            }

            if let Some(job) = next_promise
                && let Err(err) = job.call(context)
            {
                self.clear();
                return Err(err);
            }
            if let Some(job) = next_generic
                && let Err(err) = job.call(context)
            {
                self.clear();
                return Err(err);
            }
            context.clear_kept_objects();
        }
        Ok(())
    }
}

pub const CODE_MODE_CORE_DTS: &str = r#"// Global `fc` SDK in capability-isolated sandbox (no fs/net/env; atomic SQLite SAVEPOINT rollback on error).
// Supports JS/TS, `await`, `console.log(...)`, `return value`, or trailing expression.
type FcRefCatalogResult = { mode: "ref_catalog"; count: number; references: Array<{ doc: string; title: string; anchors: string[] }> };
type FcRefSectionResult = { mode: "ref"; doc: string; anchor: string | null; matched: boolean; available_anchors: string[]; content: string };
type FcRefResult = FcRefCatalogResult | FcRefSectionResult;
type FcSkillReadResult = { name: string; path: string; description: string; source: string; references: string[]; section?: string; content: string; truncated: boolean; total_chars: number; returned_chars: number };
declare const fc: {
  status(taskIdOrOpts?: string | { task_id?: string; stream?: string; orient?: boolean; mode?: "wake" | "validate" | "portfolio" }): FrontierStatus;
  validate(): { ok: boolean; files_scanned: number; issue_count: number; issues: Array<{ file: string; line: number; link: string; reason: string; detail: string }> };
  portfolio(opts?: { scan_dir?: string; stall_hours?: number; live?: boolean }): any;
  ref(spec: string): FcRefResult;
  help(topic?: "kb" | "tasks" | "decisions" | "sessions" | "leases" | "batch" | "all"): string;
  search(keyword: string): Array<{ method: string; signature: string; summary: string }>;
  batch(tx: { stream?: string; orient?: boolean; begin_ready?: boolean; begin_all_ready?: boolean; entries?: NewEntry[]; supersedes?: SupersedeEntry[]; reanchors?: Array<{ id: string; anchors: string[] }>; decisions?: DecisionOp[]; tasks?: TaskUpsert[]; validations?: ValidationRunInput[]; transitions?: TaskTransition[] }): BatchResult;
  validations: {
    record(v: { task_id?: string; kind?: "code"|"research"; round?: number; verdict: "pass"|"fail"; critical?: number; high?: number; medium?: number; low?: number; diff_sha?: string; validator_model?: string; systemic_root_cause?: string; data_check_evidence?: string; triaged_medium_low?: Array<{ severity: string; summary: string; disposition: "fixed"|"declined"; reason: string }>; findings?: string[] }): ValidationRun;
    status(taskId?: string): ValidationStatus;
    list(opts?: { task_id?: string; limit?: number }): ValidationRun[];
  };
  kb: {
    brief(opts?: string | { query?: string; files?: string[]; role?: "director"|"worker"|"critic"; task_id?: string; lens?: "code"|"research"|"security"|"skeptic"|"verifier"; max_tokens?: number }): { brief: string };
    query(q: string | { query: string; mode?: "query"|"brief"|"check"|"ref"; kind?: "fact"|"decision"|"rule"; scope?: "project"|"user"|"all"; project?: string; files?: string[]; tags?: string[]; limit?: number; rerank?: boolean }): { count: number; entries: Entry[] };
    get(ids: string | string[]): { mode: "exact_id"; count: number; entries: Entry[]; missing_ids: string[] };
    record(entry: { id?: string; kind: "fact"|"decision"|"rule"; title: string; body: string; scope?: "project"|"user"; authority?: "human_decided"|"human_stated"|"agent_observed"|"agent_inferred"; rule_effect?: "guide"|"warn"|"gate"|"block"; freeze_paths?: boolean; release_when?: string; source_quote?: string; anchors?: string[]; tags?: string[]; applies_to?: string | string[] }): { entry: Entry };
    supersede(upd: { id: string; new_id?: string; title: string; body: string; authority?: string; rule_effect?: "guide"|"warn"|"gate"|"block"; freeze_paths?: boolean; release_when?: string; source_quote?: string; applies_to?: string | string[]; anchors?: string[]; tags?: string[] }): { entry: Entry; superseded_id: string };
    reanchor(id: string, anchors: string[]): { entry: Entry };
    withdraw(id: string): { entry: Entry };
    check(opts?: { fix?: boolean }): KbCheckReport;
    consolidate(): ConsolidationReport;
  };
  projects: {
    list(): { projects: Array<{ slug: string; project_id: string; path: string; isolated: boolean; active_entries: number; open_tasks: number }> };
  };
  decisions: {
    open(d: { id?: string; ref?: string; title: string; body?: string; recommended?: string; options?: string[]; requires?: string[]; blocks?: string[]; anchors?: string[] }): { decision: Entry };
    preanswer(d: { id?: string; title: string; body?: string; pre_answer: string; uses: string[]; recommended?: string; options?: string[] }): { decision: Entry };
    answer(d: { id: string; answer: string; source_quote?: string }): { decision: Entry };
    reject(d: { id?: string; candidate_id?: string; rejection_kind: "permanent"|"transient"|"owner_call"|"not_ours"|"already_fixed"; title?: string; body?: string; retry_after_utc?: string; source_quote?: string }): { decision: Entry; rejection_kind: string };
    list(): { decisions: Entry[] };
  };
  tasks: {
    upsert(t: { id?: string; ref?: string; title?: string; spec?: string; body?: string; done_when?: string; owner?: string; kind?: "research"|"decision"|"design"|"build"|"review"|"verify"|"delivery"; stream?: string; not_before_utc?: string; requires?: string[]; blocks?: string[]; uses?: string[]; claim_paths?: string[]; replace_links?: boolean }): { task: Task };
    transition(t: { id: string; status: "begin"|"start"|"in_progress"|"block"|"recheck"|"finish"|"done"|"cancel"; owner?: string; stream?: string; orient?: boolean; waiting_on?: string; recheck_note?: string; verified_by?: string; next_id?: string; chain_next_ready?: boolean; claim_paths?: string[]; lease_ttl_secs?: number }): any;
    begin(idOrOpts?: string | { id?: string; owner?: string; stream?: string; orient?: boolean; claim_paths?: string[] }): { task: Task | null; context?: { premises: any[]; files: any[] } };
    start(id: string, opts?: { owner?: string; claim_paths?: string[]; lease_ttl_secs?: number }): { task: Task };
    finish(id: string, verifiedBy: string, opts?: { next_id?: string; chain_next_ready?: boolean; stream?: string; recheck_note?: string }): { task: Task; next?: any; newly_sourced_ready?: Task[]; frontier: FrontierStatus };
    done(id: string, verifiedBy: string, opts?: { recheck_note?: string }): { task: Task };
    recheck(id: string, recheckNote: string): { task: Task };
    block(id: string, waitingOn: string): { task: Task };
    claim(c: { id: string; paths: string[]; owner?: string; lease_ttl_secs?: number }): { task: Task; lease?: Lease };
    brief(idOrAllReady?: string | { id?: string; stream?: string; holder?: "parent"|"child"; lens?: "skeptic"|"verifier"|"security" }): any;
    validateOutput(taskIdOrContract: string | Record<string, any>, output: Record<string, any>): { valid: boolean; task_id: string; errors: string[] };
    list(): Task[];
  };
  leases: {
    acquire(l: { task_id?: string; owner: string; paths: string[]; ttl_secs?: number }): Lease;
    fence(token: { lease_id: string; writer: string; lease_epoch: number; op_seq: number }): Lease;
    release(leaseOrTaskId: string): { released: number };
    list(): Lease[];
  };
  sessions: {
    search(q: string | { query?: string; sort_by?: "score"|"newest"; episodes_only?: boolean; outcome?: "failure"|"resolution"; unresolved_only?: boolean; limit?: number }): SessionSearchResult;
    episodes(opts?: { outcome?: "failure"|"resolution"; unresolved_only?: boolean; limit?: number }): { episodes: SessionEpisode[] };
    read(r: string | { session_id: string; from_turn?: number; to_turn?: number }): { turns: ArchivedTurn[] };
    list(opts?: { limit?: number; harness?: string }): { sessions: SessionMeta[] };
  };
  catalog: {
    search(query: string, opts?: { kind?: "mcp"|"skill"|"sdk"; limit?: number }): Array<{ kind: string; server?: string; name: string; signature: string; summary: string }>;
  };
  mcp: {
    list(server?: string): Array<{ server: string; name: string; description: string; inputSchema: any }>;
    call(server: string, tool: string, args?: Record<string, any>, opts?: { ephemeral?: boolean; restricted?: boolean; allow_replay?: boolean; operation_id?: string; fence?: { lease_id: string; writer: string; lease_epoch: number; op_seq: number } }): any;
    parallel(calls: Array<{ server: string; tool: string; args?: Record<string, any>; opts?: { ephemeral?: boolean; restricted?: boolean; allow_replay?: boolean; operation_id?: string; fence?: { lease_id: string; writer: string; lease_epoch: number; op_seq: number } } }>, opts?: { max_concurrency?: number }): Array<{ index: number; server: string; tool: string; ok: boolean; result?: any; error?: string }>;
    effects(): Record<string, any>;
    reconcile(operationId: string, outcome: "committed" | "failed", note?: string): any;
  };
  skills: {
    list(): Array<{ name: string; path: string; description: string; source: string; globs: string[]; tags: string[] }>;
    read(name: string, sectionQuery?: string): FcSkillReadResult | FcRefResult;
  };
  cas: {
    read(casId: string): any;
  };
  rlm: {
    ask(sliceText: string, ruleOrConstraint: string): { violates: boolean; probability: number };
  };
};"#;

struct SdkCatalogItem {
    namespace: &'static str,
    method: &'static str,
    signature: &'static str,
    summary: &'static str,
}

const SDK_CATALOG: &[SdkCatalogItem] = &[
    SdkCatalogItem {
        namespace: "core",
        method: "fc.status",
        signature: "fc.status(taskId?: string): FrontierStatus",
        summary: "Inspect Needs you, Horizon pre-answers, Stale, In progress, Ready, Blocked, drifted anchors, and active leases (or focused slice when taskId is passed).",
    },
    SdkCatalogItem {
        namespace: "batch",
        method: "fc.batch",
        signature: "fc.batch({ entries?, supersedes?, decisions?, tasks?, transitions? })",
        summary: "Apply multi-record L1/Decision/Task updates in deterministic dependency order (entries -> supersedes -> decisions -> tasks -> transitions).",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.brief",
        signature: "fc.kb.brief(opts?: string | { query?, files?, role?: 'director'|'worker'|'critic', task_id?, lens?: 'security'|'skeptic'|'verifier', max_tokens? })",
        summary: "Render a token-budgeted L0/L1 knowledge brief scoped to prompt, files, or subagent role.",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.query",
        signature: "fc.kb.query(queryOrOpts: string | { query, kind?, scope?: 'project'|'user'|'all', project?: string, files?, tags?, limit?, rerank? })",
        summary: "Hybrid FTS5 + embedding + cross-encoder search over active project + global user L1 entries, or read-only cross-project sibling peek via project='<slug>' / scope='all'.",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.get",
        signature: "fc.kb.get(ids: string | string[])",
        summary: "Fetch one or more L1 entries by exact ID without fuzzy or FTS ranking.",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.reanchor",
        signature: "fc.kb.reanchor(id: string, anchors: string[])",
        summary: "Mechanically update code anchors on an existing L1 entry (allowed on human_decided; preserves title, body, authority, and source_quote untouched).",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.record",
        signature: "fc.kb.record({ id?, kind: 'fact'|'decision'|'rule', title, body, scope?: 'project'|'user', authority?, rule_effect?: 'guide'|'warn'|'gate'|'block', freeze_paths?, release_when?, source_quote?, applies_to?: ['file:...'|'cmd:...'|'action:prod_deploy'|'tool:...'], anchors?: ['file:path' | 'symbol:path#Name'], tags? })",
        summary: "Record a durable project or global user-scoped L1 fact, decision, or guardrail (guide/warn/gate/block with optional freeze_paths, release_when, and file/cmd/action/tool scopes).",
    },
    SdkCatalogItem {
        namespace: "projects",
        method: "fc.projects.list",
        signature: "fc.projects.list(): { projects: RegisteredProject[] }",
        summary: "List registered sibling projects discoverable for read-only cross-project peek (respecting isolated=true opt-outs).",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.supersede",
        signature: "fc.kb.supersede({ id, new_id?, title, body, authority?, rule_effect?: 'guide'|'warn'|'gate'|'block', freeze_paths?, release_when?, applies_to?: ['file:...'|'cmd:...'|'action:...'|'tool:...'], source_quote?, anchors?, tags? })",
        summary: "Supersede an outdated L1 premise (never weakens human_decided or locked guardrails without live human authorization) and propagate transitive Uses staleness.",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.withdraw",
        signature: "fc.kb.withdraw(id: string)",
        summary: "Withdraw an obsolete or erroneous agent entry and materialize downstream task staleness.",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.check",
        signature: "fc.kb.check({ fix?: boolean })",
        summary: "Check file and symbol anchors against Git HEAD, propagate task staleness, and optionally refresh clean drifts.",
    },
    SdkCatalogItem {
        namespace: "kb",
        method: "fc.kb.consolidate",
        signature: "fc.kb.consolidate()",
        summary: "Merge near-duplicate agent_* entries and tag [CONTRADICTION vs HUMAN] conflicts while preserving human_decided entries untouched.",
    },
    SdkCatalogItem {
        namespace: "decisions",
        method: "fc.decisions.open",
        signature: "fc.decisions.open({ id?, title, body?, recommended?, options?, requires?, anchors? })",
        summary: "Open a human decision (root decisions appear in Needs you; decisions with open `requires` parents stay held as contingent).",
    },
    SdkCatalogItem {
        namespace: "decisions",
        method: "fc.decisions.preanswer",
        signature: "fc.decisions.preanswer({ id?, title, body?, pre_answer, uses: string[], recommended?, options? })",
        summary: "Store a conditional Horizon pre-answer that auto-consumes while all `uses` premises hold and re-opens to Needs you if any premise drifts.",
    },
    SdkCatalogItem {
        namespace: "decisions",
        method: "fc.decisions.answer",
        signature: "fc.decisions.answer({ id, answer, source_quote? })",
        summary: "Record a human answer resolving an open decision.",
    },
    SdkCatalogItem {
        namespace: "decisions",
        method: "fc.decisions.list",
        signature: "fc.decisions.list()",
        summary: "List active open and resolved decision entries.",
    },
    SdkCatalogItem {
        namespace: "tasks",
        method: "fc.tasks.upsert",
        signature: "fc.tasks.upsert({ id?, title?, spec?, done_when?, owner?, requires?, uses?, claim_paths?, replace_links? })",
        summary: "Create or non-clobberingly update a dependency-gated task (`requires` = hard blockers; `uses` = evidence premises).",
    },
    SdkCatalogItem {
        namespace: "tasks",
        method: "fc.tasks.transition",
        signature: "fc.tasks.transition({ id, status: 'start'|'in_progress'|'block'|'recheck'|'done'|'cancel', owner?, waiting_on?, recheck_note?, verified_by?, claim_paths?, lease_ttl_secs? })",
        summary: "Transition task state enforcing open-blocker, stale-premise, and concrete verified_by closure gates.",
    },
    SdkCatalogItem {
        namespace: "tasks",
        method: "fc.tasks.start / done / recheck / block",
        signature: "fc.tasks.start(id, opts?) | fc.tasks.done(id, verifiedBy, opts?) | fc.tasks.recheck(id, note) | fc.tasks.block(id, waitingOn)",
        summary: "Ergonomic shorthand helpers wrapping fc.tasks.transition.",
    },
    SdkCatalogItem {
        namespace: "tasks",
        method: "fc.tasks.claim",
        signature: "fc.tasks.claim({ id, paths: string[], owner?, lease_ttl_secs? })",
        summary: "Soft-claim file globs on a task (and acquire an earlier-claim-leads SQLite subtree lease when lease_ttl_secs is provided).",
    },
    SdkCatalogItem {
        namespace: "tasks",
        method: "fc.tasks.list",
        signature: "fc.tasks.list(): Task[]",
        summary: "List all tasks in the current workspace store.",
    },
    SdkCatalogItem {
        namespace: "leases",
        method: "fc.leases.acquire / fence / release / list",
        signature: "fc.leases.acquire({ task_id?, owner, paths, ttl_secs? }) | fc.leases.fence({ lease_id, writer, lease_epoch, op_seq }) | fc.leases.release(idOrTask) | fc.leases.list()",
        summary: "Manage ephemeral SQLite-only earlier-claim-leads subtree leases with (writer, lease_epoch, op_seq) CAS fencing.",
    },
    SdkCatalogItem {
        namespace: "sessions",
        method: "fc.sessions.search / episodes / read / list",
        signature: "fc.sessions.search(queryOrOpts) | fc.sessions.episodes({ outcome?, unresolved_only?, limit? }) | fc.sessions.read({ session_id, from_turn?, to_turn? })",
        summary: "Query redacted L2 session transcripts and <1ms failure/resolution episode facets.",
    },
    SdkCatalogItem {
        namespace: "mcp",
        method: "fc.mcp.parallel / effects / reconcile",
        signature: "fc.mcp.parallel([{ server, tool, args?, opts? }], { max_concurrency? }) | fc.mcp.effects() | fc.mcp.reconcile(opId, 'committed'|'failed', note?)",
        summary: "Bounded concurrent fan-out across bridged external MCP servers (up to 16 calls, concurrency 1..8) with tri-state pending/committed/unknown/failed effect ledger and CAS fencing.",
    },
];

struct ActiveCodeState {
    runtime: AppRuntime,
    logs: Vec<String>,
    mutated: bool,
    restricted_server_taint: Option<String>,
    host_calls: usize,
    ticks: u64,
    alloc_bytes: usize,
    deadline: Instant,
}

thread_local! {
    static ACTIVE_CODE_STATE: RefCell<Option<ActiveCodeState>> = const { RefCell::new(None) };
    static ACTIVE_CODE_CTX: RefCell<ExecutionContext> = const { RefCell::new(ExecutionContext::agent()) };
}

fn invoke_mcp_tool(rt: &mut AppRuntime, tool_name: &str, args: &Value) -> Result<Value, CliError> {
    let ctx = ACTIVE_CODE_CTX.with(|cell| cell.borrow().clone());
    invoke_mcp_tool_with_ctx(rt, &ctx, tool_name, args)
}

fn require_host_admin_in_code(capability: &str) -> Result<(), CliError> {
    let ctx = ACTIVE_CODE_CTX.with(|cell| cell.borrow().clone());
    if ctx.single_workspace_only || !ctx.allow_host_admin {
        return Err(CliError::Usage(format!(
            "[fc_authz] `{capability}` is not permitted in single-workspace /v1/space Code Mode"
        )));
    }
    Ok(())
}

struct RuntimeLeaseGuard<'a> {
    caller_slot: &'a mut AppRuntime,
    prev_ctx: ExecutionContext,
}

impl<'a> RuntimeLeaseGuard<'a> {
    fn enter(caller_slot: &'a mut AppRuntime, ctx: ExecutionContext) -> Result<Self, CliError> {
        let placeholder = AppRuntime {
            home: caller_slot.home.clone(),
            config: caller_slot.config.clone(),
            store: KnowledgeStore::open_in_memory()?,
            sessions: SessionArchive::open_in_memory()?,
            embed_warning: None,
            defer_projection_sync: true,
            in_transaction: true,
            suppress_global_memory: caller_slot.suppress_global_memory || ctx.single_workspace_only,
            skill_catalog_cache: std::sync::Mutex::new(None),
        };
        let mut live = std::mem::replace(caller_slot, placeholder);
        live.defer_projection_sync = true;
        live.in_transaction = true;
        if ctx.single_workspace_only {
            live.suppress_global_memory = true;
        }
        let deadline = Instant::now()
            + effective_exec_timeout(ctx.single_workspace_only || !ctx.allow_host_admin);
        let prev_ctx = ACTIVE_CODE_CTX.with(|cell| cell.replace(ctx));
        ACTIVE_CODE_STATE.with(|cell| {
            *cell.borrow_mut() = Some(ActiveCodeState {
                runtime: live,
                logs: Vec::new(),
                mutated: false,
                restricted_server_taint: None,
                host_calls: 0,
                ticks: 0,
                alloc_bytes: 0,
                deadline,
            });
        });
        Ok(Self {
            caller_slot,
            prev_ctx,
        })
    }

    #[allow(clippy::unused_self)]
    fn take_logs_and_mutated(&self) -> (Vec<String>, bool) {
        ACTIVE_CODE_STATE.with(|cell| {
            if let Some(ref st) = *cell.borrow() {
                (st.logs.clone(), st.mutated)
            } else {
                (Vec::new(), false)
            }
        })
    }
}

impl Drop for RuntimeLeaseGuard<'_> {
    fn drop(&mut self) {
        ACTIVE_CODE_CTX.with(|cell| cell.replace(self.prev_ctx.clone()));
        ACTIVE_CODE_STATE.with(|cell| {
            if let Some(mut st) = cell.borrow_mut().take() {
                st.runtime.defer_projection_sync = false;
                st.runtime.in_transaction = false;
                *self.caller_slot = st.runtime;
            }
        });
    }
}

pub fn render_sdk_help(topic: Option<&str>) -> String {
    let norm = topic.unwrap_or("all").trim().to_ascii_lowercase();
    if norm.is_empty() || norm == "all" || norm == "dts" {
        let mut out = String::from(CODE_MODE_CORE_DTS);
        out.push_str("\n\n// Methods:\n");
        for item in SDK_CATALOG {
            out.push_str(&format!("- {}: {}\n", item.signature, item.summary));
        }
        return out;
    }
    let filtered: Vec<&SdkCatalogItem> = SDK_CATALOG
        .iter()
        .filter(|i| {
            i.namespace.eq_ignore_ascii_case(&norm) || i.method.to_ascii_lowercase().contains(&norm)
        })
        .collect();
    if filtered.is_empty() {
        return format!(
            "Unknown help topic '{norm}'. Available topics: kb, tasks, decisions, sessions, leases, batch, all.\n\n{CODE_MODE_CORE_DTS}"
        );
    }
    let mut out = format!("// fc.help(\"{norm}\"):\n");
    for item in filtered {
        out.push_str(&format!("- {}\n  {}\n", item.signature, item.summary));
    }
    out
}

pub fn search_sdk_catalog(keyword: &str) -> Value {
    let q = keyword.trim().to_ascii_lowercase();
    let matches: Vec<Value> = SDK_CATALOG
        .iter()
        .filter(|item| {
            q.is_empty()
                || item.namespace.to_ascii_lowercase().contains(&q)
                || item.method.to_ascii_lowercase().contains(&q)
                || item.signature.to_ascii_lowercase().contains(&q)
                || item.summary.to_ascii_lowercase().contains(&q)
        })
        .map(|item| {
            json!({
                "namespace": item.namespace,
                "method": item.method,
                "signature": item.signature,
                "summary": item.summary,
            })
        })
        .collect();
    Value::Array(matches)
}

pub fn build_code_mode_tool_schemas(layers: &[Layer], include_status_shortcut: bool) -> Vec<Value> {
    build_code_mode_tool_schemas_with_servers(layers, include_status_shortcut, false, &[])
}

pub fn build_code_mode_hot3_tool_schemas(layers: &[Layer]) -> Vec<Value> {
    build_code_mode_tool_schemas_with_servers(layers, true, true, &[])
}

pub fn build_code_mode_tool_schemas_for_runtime(
    runtime: &AppRuntime,
    include_status_shortcut: bool,
    include_batch_shortcut: bool,
) -> Vec<Value> {
    let bridged = runtime.bridged_mcp_server_names();
    build_code_mode_tool_schemas_with_servers(
        &runtime.config.layers,
        include_status_shortcut,
        include_batch_shortcut,
        &bridged,
    )
}

fn build_code_mode_tool_schemas_with_servers(
    layers: &[Layer],
    include_status_shortcut: bool,
    include_batch_shortcut: bool,
    bridged_servers: &[String],
) -> Vec<Value> {
    let has_knowledge = layers.contains(&Layer::Knowledge);
    let has_tasks = layers.contains(&Layer::Tasks);
    if !has_knowledge && !has_tasks {
        return Vec::new();
    }

    let mut tools = Vec::new();
    if include_status_shortcut && has_tasks {
        tools.push(json!({
            "name": "fc_status",
            "description": "Fast 0-arg read of the project frontier (Needs you, Horizon pre-answers, Stale, In progress, Ready, Blocked), drifted anchors, and active leases (pass optional `task_id` for a focused task slice).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "description": "Optional task ID for a focused execution context slice." }
                }
            }
        }));
    }

    if include_batch_shortcut && (has_knowledge || has_tasks) {
        tools.push(json!({
            "name": "fc_batch",
            "description": "Fast multi-record mutation in ONE atomic call (`entries`, `supersedes`, `decisions`, `tasks`, `transitions` including `begin`/`finish`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entries": { "type": "array", "items": { "type": "object" } },
                    "supersedes": { "type": "array", "items": { "type": "object" } },
                    "decisions": { "type": "array", "items": { "type": "object" } },
                    "tasks": { "type": "array", "items": { "type": "object" } },
                    "transitions": { "type": "array", "items": { "type": "object" } }
                }
            }
        }));
    }

    let bridged_banner = if bridged_servers.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nBRIDGED EXTERNAL MCP SERVERS (0 eager schemas — discover tools via `fc.catalog.search(query, {{ kind: 'mcp' }})` or `fc.mcp.list(server)`, and invoke/filter large payloads in RAM via `fc.mcp.call(server, tool, args)`): [{}]",
            bridged_servers.join(", ")
        )
    };

    tools.push(json!({
        "name": "fc_code",
        "description": format!(
            "Execute TypeScript/JavaScript in a capability-isolated in-process sandbox against `fireclick` (L1 knowledge, Decisions, Tasks, Leases, L2 timestamped session archive, Skills, and Bridged External MCP Servers). Filter intermediate query/MCP payloads in script memory so raw JSON never bloats context, and combine multi-step reads + mutations in ONE atomic SQLite SAVEPOINT call.{bridged_banner}\n\n{CODE_MODE_CORE_DTS}"
        ),
        "inputSchema": {
            "type": "object",
            "required": ["code"],
            "properties": {
                "code": {
                    "type": "string",
                    "description": "TypeScript or JavaScript body using the global `fc` object. Return a compact summary via `return ...` or a trailing expression."
                }
            }
        }
    }));

    tools
}

/// Executes `raw_code` inside a capability-isolated `boa_engine` context wrapped in a named SQLite
/// `SAVEPOINT`. On any uncaught JS error or domain-gate failure, rolls back all SQLite mutations
/// made during the script and leaves `.fireclick/entries.jsonl` untouched.
pub fn execute_code_mode(runtime: &mut AppRuntime, raw_code: &str) -> Result<Value, CliError> {
    execute_code_mode_with_ctx(runtime, &ExecutionContext::agent(), raw_code)
}

struct CodeModeRunOk {
    result_json: Value,
    logs: Vec<String>,
    proj_warn: Option<String>,
}

fn run_prepared_code_in_savepoint(
    runtime: &mut AppRuntime,
    ctx: ExecutionContext,
    prepared: &str,
) -> Result<CodeModeRunOk, CliError> {
    if prepared.len() > MAX_SCRIPT_BYTES {
        return Err(CliError::Usage(format!(
            "[fc_code_limit] Prepared script size {} bytes exceeds {MAX_SCRIPT_BYTES} byte limit",
            prepared.len()
        )));
    }
    let savepoint = runtime.store.begin_named_savepoint()?;

    let exec_outcome: Result<(Value, Vec<String>, bool), String> = (|| {
        let guard = RuntimeLeaseGuard::enter(runtime, ctx).map_err(|e| e.to_string())?;
        let deadline = ACTIVE_CODE_STATE.with(|cell| {
            cell.borrow()
                .as_ref()
                .map_or_else(|| Instant::now() + EXEC_TIMEOUT_LOCAL, |st| st.deadline)
        });
        let job_executor = Rc::new(BoundedJobExecutor::new(MAX_MICROTASK_JOBS, deadline));

        let mut context = ContextBuilder::new()
            .job_executor(job_executor)
            .build()
            .map_err(|e| e.to_string())?;
        let mut limits = RuntimeLimits::default();
        limits.set_loop_iteration_limit(DEFAULT_LOOP_ITERATION_LIMIT);
        limits.set_recursion_limit(DEFAULT_RECURSION_LIMIT);
        limits.set_stack_size_limit(DEFAULT_STACK_SIZE_LIMIT);
        context.set_runtime_limits(limits);

        install_capability_globals(&mut context).map_err(|e| format_js_error(&e, &mut context))?;
        install_js_memory_guard(&mut context).map_err(|e| format_js_error(&e, &mut context))?;

        let body = auto_return_trailing_expression(prepared);
        let instrumented_body = instrument_js_ticks(&body)?;
        let wrapped = format!(
            "var __as_res = undefined;\n\
             var __as_err = undefined;\n\
             var __as_rejected = false;\n\
             (async () => {{\n{instrumented_body}\n}})().then(\n\
               function(v) {{ __as_res = v; }},\n\
               function(e) {{ __as_rejected = true; __as_err = e; }}\n\
             );\n"
        );
        context
            .eval(Source::from_bytes(wrapped.as_bytes()))
            .map_err(|e| format_js_error(&e, &mut context))?;
        context
            .run_jobs()
            .map_err(|e| format_js_error(&e, &mut context))?;

        let global = context.global_object();
        let rejected = global
            .get(js_string!("__as_rejected"), &mut context)
            .ok()
            .and_then(|v| v.as_boolean())
            .unwrap_or(false);
        if rejected {
            let err_val = global
                .get(js_string!("__as_err"), &mut context)
                .unwrap_or_default();
            let err_msg = js_value_to_error_string(&err_val, &mut context);
            return Err(err_msg);
        }

        let res_val = global
            .get(js_string!("__as_res"), &mut context)
            .unwrap_or_default();
        let result_json = if res_val.is_undefined() {
            Value::Null
        } else {
            res_val
                .to_json(&mut context)
                .map_err(|e| format_js_error(&e, &mut context))?
                .unwrap_or(Value::Null)
        };
        let result_bytes = serde_json::to_vec(&result_json)
            .map_err(|e| e.to_string())?
            .len();
        if result_bytes > MAX_RESULT_BYTES {
            return Err(format!(
                "[fc_code_limit] Result JSON size {result_bytes} bytes exceeds {MAX_RESULT_BYTES} byte limit"
            ));
        }

        let (logs, mutated) = guard.take_logs_and_mutated();
        drop(guard);
        Ok((result_json, logs, mutated))
    })();

    match exec_outcome {
        Ok((result_json, logs, mutated)) => {
            runtime.store.release_named_savepoint(&savepoint)?;
            let proj_warn = if mutated {
                runtime.sync_projection_committed_warning()
            } else {
                None
            };
            Ok(CodeModeRunOk {
                result_json,
                logs,
                proj_warn,
            })
        }
        Err(err_msg) => {
            let _ = runtime.store.rollback_named_savepoint(&savepoint);
            Err(CliError::Usage(format!(
                "[fc_code rolled back SAVEPOINT] {err_msg}"
            )))
        }
    }
}

pub fn execute_code_mode_with_ctx(
    runtime: &mut AppRuntime,
    ctx: &ExecutionContext,
    raw_code: &str,
) -> Result<Value, CliError> {
    if raw_code.len() > MAX_SCRIPT_BYTES {
        return Err(CliError::Usage(format!(
            "[fc_code_limit] Script size {} bytes exceeds {MAX_SCRIPT_BYTES} byte limit",
            raw_code.len()
        )));
    }
    let prepared = prepare_user_script(raw_code);
    if prepared.trim().is_empty() {
        return Err(CliError::Usage("`code` cannot be empty".to_string()));
    }

    let CodeModeRunOk {
        result_json,
        mut logs,
        proj_warn,
    } = run_prepared_code_in_savepoint(runtime, ctx.clone(), &prepared)?;

    if let Some(ref w) = proj_warn {
        logs.push(w.clone());
    }
    let mut out = json!({
        "ok": true,
        "result": result_json,
    });
    if let Some(obj) = out.as_object_mut() {
        if !logs.is_empty() {
            obj.insert("logs".to_string(), json!(logs));
        }
        if let Some(w) = proj_warn {
            obj.insert("projection_warning".to_string(), Value::String(w));
        }
    }
    Ok(out)
}

fn format_js_error(err: &JsError, context: &mut Context) -> String {
    if let Ok(opaque) = err.try_native(context) {
        return opaque.to_string();
    }
    err.clone()
        .into_opaque(context)
        .and_then(|v| v.to_string(context))
        .map_or_else(|_| err.to_string(), |s| s.to_std_string_escaped())
}

fn js_value_to_error_string(val: &JsValue, context: &mut Context) -> String {
    if let Some(obj) = val.as_object()
        && let Ok(msg) = obj.get(js_string!("message"), context)
        && !msg.is_undefined()
        && let Ok(s) = msg.to_string(context)
    {
        return s.to_std_string_escaped();
    }
    val.to_string(context).map_or_else(
        |_| "Code execution failed".to_string(),
        |s| s.to_std_string_escaped(),
    )
}

fn js_err(msg: impl Into<String>) -> JsError {
    JsNativeError::error().with_message(msg.into()).into()
}

fn arg_to_json(args: &[JsValue], idx: usize, context: &mut Context) -> JsResult<Value> {
    let val = args.get_or_undefined(idx);
    if val.is_undefined() || val.is_null() {
        return Ok(Value::Null);
    }
    Ok(val.to_json(context)?.unwrap_or(Value::Null))
}

fn with_runtime_call<F>(mutates: bool, context: &mut Context, f: F) -> JsResult<JsValue>
where
    F: FnOnce(&mut AppRuntime) -> Result<Value, CliError>,
{
    let val = ACTIVE_CODE_STATE.with(|cell| -> Result<Value, String> {
        let mut borrow = cell.borrow_mut();
        let state = borrow
            .as_mut()
            .ok_or_else(|| "Code Mode runtime is not active".to_string())?;
        if Instant::now() >= state.deadline {
            return Err(
                "[fc_code_timeout] Code Mode execution exceeded wall-clock deadline".to_string(),
            );
        }
        if state.host_calls >= MAX_HOST_CALLS {
            return Err(format!(
                "[fc_code_limit] Code Mode exceeded max host calls ({MAX_HOST_CALLS})"
            ));
        }
        state.host_calls += 1;
        if mutates
            && let Some(ref tainted_srv) = state.restricted_server_taint
        {
            return Err(format!(
                "[fc_restricted_egress] Refused durable local knowledge/task mutation inside an `fc_code` invocation tainted by restricted/ephemeral data from '{tainted_srv}'."
            ));
        }
        let out = f(&mut state.runtime).map_err(|e| e.to_string())?;
        if mutates {
            state.mutated = true;
        }
        Ok(out)
    });
    match val {
        Ok(v) => JsValue::from_json(&v, context),
        Err(msg) => Err(js_err(msg)),
    }
}

fn bind_fn(
    target: &JsObject,
    name: &'static str,
    ptr: fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>,
    context: &mut Context,
) -> JsResult<()> {
    let func = FunctionObjectBuilder::new(context.realm(), NativeFunction::from_fn_ptr(ptr))
        .name(name)
        .build();
    target.define_property_or_throw(
        js_string!(name),
        boa_engine::property::PropertyDescriptor::builder()
            .value(func)
            .writable(false)
            .enumerable(true)
            .configurable(false)
            .build(),
        context,
    )?;
    Ok(())
}

fn install_capability_globals(context: &mut Context) -> JsResult<()> {
    // 0. Native hidden step-counter and memory-budget host hooks (non-writable, non-configurable).
    let global = context.global_object();
    for (name, ptr) in [
        (
            "__fc_tick",
            host_fc_tick as fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>,
        ),
        (
            "__fc_alloc",
            host_fc_alloc as fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>,
        ),
    ] {
        let func = FunctionObjectBuilder::new(context.realm(), NativeFunction::from_fn_ptr(ptr))
            .name(name)
            .build();
        global.define_property_or_throw(
            js_string!(name),
            boa_engine::property::PropertyDescriptor::builder()
                .value(func)
                .writable(false)
                .enumerable(false)
                .configurable(false)
                .build(),
            context,
        )?;
    }

    // 1. Safe `console.log / warn / error` capturing into result `logs` (never writes to MCP stdio stdout!).
    let console_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&console_obj, "log", host_console_log, context)?;
    bind_fn(&console_obj, "info", host_console_log, context)?;
    bind_fn(&console_obj, "warn", host_console_log, context)?;
    bind_fn(&console_obj, "error", host_console_log, context)?;
    context.register_global_property(
        js_string!("console"),
        console_obj,
        Attribute::READONLY | Attribute::NON_ENUMERABLE,
    )?;

    // 2. Build `fc.kb`, `fc.decisions`, `fc.tasks`, `fc.leases`, `fc.sessions`, and top-level `as`.
    let kb_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&kb_obj, "brief", host_kb_brief, context)?;
    bind_fn(&kb_obj, "query", host_kb_query, context)?;
    bind_fn(&kb_obj, "get", host_kb_get, context)?;
    bind_fn(&kb_obj, "record", host_kb_record, context)?;
    bind_fn(&kb_obj, "supersede", host_kb_supersede, context)?;
    bind_fn(&kb_obj, "reanchor", host_kb_reanchor, context)?;
    bind_fn(&kb_obj, "withdraw", host_kb_withdraw, context)?;
    bind_fn(&kb_obj, "check", host_kb_check, context)?;
    bind_fn(&kb_obj, "consolidate", host_kb_consolidate, context)?;

    let dec_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&dec_obj, "open", host_decisions_open, context)?;
    bind_fn(&dec_obj, "preanswer", host_decisions_preanswer, context)?;
    bind_fn(&dec_obj, "answer", host_decisions_answer, context)?;
    bind_fn(&dec_obj, "reject", host_decisions_reject, context)?;
    bind_fn(&dec_obj, "list", host_decisions_list, context)?;

    let tasks_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&tasks_obj, "upsert", host_tasks_upsert, context)?;
    bind_fn(&tasks_obj, "add", host_tasks_upsert, context)?;
    bind_fn(&tasks_obj, "transition", host_tasks_transition, context)?;
    bind_fn(&tasks_obj, "begin", host_tasks_begin, context)?;
    bind_fn(&tasks_obj, "start", host_tasks_start, context)?;
    bind_fn(&tasks_obj, "finish", host_tasks_finish, context)?;
    bind_fn(&tasks_obj, "done", host_tasks_done, context)?;
    bind_fn(&tasks_obj, "recheck", host_tasks_recheck, context)?;
    bind_fn(&tasks_obj, "block", host_tasks_block, context)?;
    bind_fn(&tasks_obj, "claim", host_tasks_claim, context)?;
    bind_fn(&tasks_obj, "brief", host_tasks_brief, context)?;
    bind_fn(
        &tasks_obj,
        "validateOutput",
        host_tasks_validate_output,
        context,
    )?;
    bind_fn(&tasks_obj, "list", host_tasks_list, context)?;

    let leases_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&leases_obj, "acquire", host_leases_acquire, context)?;
    bind_fn(&leases_obj, "fence", host_leases_fence, context)?;
    bind_fn(&leases_obj, "release", host_leases_release, context)?;
    bind_fn(&leases_obj, "list", host_leases_list, context)?;

    let sess_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&sess_obj, "search", host_sessions_search, context)?;
    bind_fn(&sess_obj, "episodes", host_sessions_episodes, context)?;
    bind_fn(&sess_obj, "read", host_sessions_read, context)?;
    bind_fn(&sess_obj, "list", host_sessions_list, context)?;

    let catalog_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&catalog_obj, "search", host_catalog_search, context)?;

    let mcp_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&mcp_obj, "list", host_mcp_list, context)?;
    bind_fn(&mcp_obj, "call", host_mcp_call, context)?;
    bind_fn(&mcp_obj, "parallel", host_mcp_parallel, context)?;
    bind_fn(&mcp_obj, "effects", host_mcp_effects, context)?;
    bind_fn(&mcp_obj, "reconcile", host_mcp_reconcile, context)?;

    let skills_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&skills_obj, "list", host_skills_list, context)?;
    bind_fn(&skills_obj, "read", host_skills_read, context)?;

    let cas_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&cas_obj, "read", host_cas_read, context)?;

    let rlm_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&rlm_obj, "ask", host_rlm_ask, context)?;
    bind_fn(&rlm_obj, "decide", host_rlm_decide, context)?;

    let projects_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&projects_obj, "list", host_projects_list, context)?;

    let validations_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&validations_obj, "record", host_validations_record, context)?;
    bind_fn(&validations_obj, "status", host_validations_status, context)?;
    bind_fn(&validations_obj, "list", host_validations_list, context)?;

    let as_obj = JsObject::with_object_proto(context.intrinsics());
    bind_fn(&as_obj, "status", host_status, context)?;
    bind_fn(&as_obj, "help", host_help, context)?;
    bind_fn(&as_obj, "search", host_catalog_search, context)?;
    bind_fn(&as_obj, "batch", host_batch, context)?;
    bind_fn(&as_obj, "doctor", host_doctor, context)?;
    bind_fn(&as_obj, "ref", host_ref_read, context)?;
    bind_fn(&as_obj, "validate", host_validate, context)?;
    bind_fn(&as_obj, "portfolio", host_portfolio, context)?;
    bind_fn(&as_obj, "classify", host_rlm_decide, context)?;

    for (name, sub) in [
        ("kb", kb_obj),
        ("decisions", dec_obj),
        ("tasks", tasks_obj),
        ("leases", leases_obj),
        ("sessions", sess_obj),
        ("catalog", catalog_obj),
        ("mcp", mcp_obj),
        ("skills", skills_obj),
        ("cas", cas_obj),
        ("rlm", rlm_obj),
        ("projects", projects_obj),
        ("validations", validations_obj),
    ] {
        as_obj.define_property_or_throw(
            js_string!(name),
            boa_engine::property::PropertyDescriptor::builder()
                .value(sub)
                .writable(false)
                .enumerable(true)
                .configurable(false)
                .build(),
            context,
        )?;
    }

    context.register_global_property(
        js_string!("fc"),
        as_obj.clone(),
        Attribute::READONLY | Attribute::ENUMERABLE,
    )?;
    // Also alias `fireclick` for scripts avoiding TypeScript's contextual `as` keyword if desired.
    context.register_global_property(
        js_string!("fireclick"),
        as_obj,
        Attribute::READONLY | Attribute::NON_ENUMERABLE,
    )?;

    Ok(())
}

fn host_fc_tick(_: &JsValue, _args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let err = ACTIVE_CODE_STATE.with(|cell| -> Option<String> {
        let mut borrow = cell.borrow_mut();
        let st = borrow.as_mut()?;
        if Instant::now() >= st.deadline {
            return Some(
                "[fc_code_timeout] Code Mode execution exceeded wall-clock deadline".to_string(),
            );
        }
        st.ticks = st.ticks.saturating_add(1);
        if st.ticks > MAX_TOTAL_TICKS {
            return Some(format!(
                "[fc_code_limit] Code Mode step limit exceeded (max {MAX_TOTAL_TICKS})"
            ));
        }
        None
    });
    if let Some(msg) = err {
        return Err(JsNativeError::range().with_message(msg).into());
    }
    Ok(JsValue::undefined())
}

fn host_fc_alloc(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let raw = args.get_or_undefined(0);
    let requested_f = raw.to_number(context)?;
    if !requested_f.is_finite() || requested_f < 0.0 {
        return Err(JsNativeError::range()
            .with_message("[fc_code_limit] Invalid allocation byte count")
            .into());
    }
    let requested = if requested_f >= MAX_JS_ALLOC_BYTES as f64 + 1.0 {
        MAX_JS_ALLOC_BYTES.saturating_add(1)
    } else {
        // Safe non-negative finite bound checked above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            requested_f as usize
        }
    };
    let err = ACTIVE_CODE_STATE.with(|cell| -> Option<String> {
        let mut borrow = cell.borrow_mut();
        let st = borrow.as_mut()?;
        let next = st.alloc_bytes.checked_add(requested);
        match next {
            Some(total) if total <= MAX_JS_ALLOC_BYTES => {
                st.alloc_bytes = total;
                None
            }
            _ => Some(format!(
                "[fc_code_limit] Code Mode memory budget exceeded (max {MAX_JS_ALLOC_BYTES} bytes)"
            )),
        }
    });
    if let Some(msg) = err {
        return Err(JsNativeError::range().with_message(msg).into());
    }
    Ok(JsValue::undefined())
}

fn install_js_memory_guard(context: &mut Context) -> JsResult<()> {
    let preamble = r#"(function() {
  const __alloc = globalThis.__fc_alloc;
  const __tick = globalThis.__fc_tick;
  const __max = Math.max;
  const __min = Math.min;
  const __floor = Math.floor;
  const __isFinite = Number.isFinite;
  const __isArray = Array.isArray;
  const __defProp = Object.defineProperty;
  const __setProto = Object.setPrototypeOf;

  // Disable dynamic code compilation so scripts cannot bypass tick/alloc instrumentation.
  const __makeDisabled = function(name) {
    return function() {
      throw new EvalError("[fc_code_limit] " + name + " is disabled in Code Mode sandbox");
    };
  };
  const __disabledEval = __makeDisabled("eval");
  __defProp(globalThis, "eval", {
    value: __disabledEval,
    writable: false,
    enumerable: false,
    configurable: false
  });
  const __disabledFn = __makeDisabled("Function");
  const __fnProto = Function.prototype;
  const __asyncFnProto = Object.getPrototypeOf(async function() {});
  const __genFnProto = Object.getPrototypeOf(function*() {});
  const __asyncGenFnProto = Object.getPrototypeOf(async function*() {});
  __defProp(globalThis, "Function", {
    value: __disabledFn,
    writable: false,
    enumerable: false,
    configurable: false
  });
  for (const proto of [__fnProto, __asyncFnProto, __genFnProto, __asyncGenFnProto]) {
    if (proto !== null && (typeof proto === "object" || typeof proto === "function")) {
      __defProp(proto, "constructor", {
        value: __disabledFn,
        writable: false,
        enumerable: false,
        configurable: false
      });
    }
  }
  const __strPadStart = String.prototype.padStart;
  if (typeof __strPadStart === "function") {
    __defProp(String.prototype, "padStart", {
      value: function padStart(targetLength, padString) {
        const s = String(this);
        const n = __floor(Number(targetLength));
        if (__isFinite(n) && n > s.length) {
          __alloc(n * 2);
        }
        return __strPadStart.call(this, targetLength, padString);
      },
      writable: false,
      enumerable: false,
      configurable: false
    });
  }
  const __strPadEnd = String.prototype.padEnd;
  if (typeof __strPadEnd === "function") {
    __defProp(String.prototype, "padEnd", {
      value: function padEnd(targetLength, padString) {
        const s = String(this);
        const n = __floor(Number(targetLength));
        if (__isFinite(n) && n > s.length) {
          __alloc(n * 2);
        }
        return __strPadEnd.call(this, targetLength, padString);
      },
      writable: false,
      enumerable: false,
      configurable: false
    });
  }
  const __arrFrom = Array.from;
  if (typeof __arrFrom === "function") {
    __defProp(Array, "from", {
      value: function from(src, mapFn, thisArg) {
        if (src !== null && typeof src === "object") {
          const len = Number(src.length);
          if (__isFinite(len) && len > 0) {
            __alloc(len * 8);
          }
        } else if (typeof src === "string" && src.length > 0) {
          __alloc(src.length * 8);
        }
        if (arguments.length === 1) return __arrFrom.call(this, src);
        if (arguments.length === 2) return __arrFrom.call(this, src, mapFn);
        return __arrFrom.call(this, src, mapFn, thisArg);
      },
      writable: false,
      enumerable: false,
      configurable: false
    });
  }

  const __strRepeat = String.prototype.repeat;
  __defProp(String.prototype, "repeat", {
    value: function repeat(count) {
      const s = String(this);
      const n = __floor(Number(count));
      if (__isFinite(n) && n > 0 && s.length > 0) {
        __alloc(s.length * n * 2);
      }
      return __strRepeat.call(this, count);
    },
    writable: false,
    enumerable: false,
    configurable: false
  });

  const __arrJoin = Array.prototype.join;
  __defProp(Array.prototype, "join", {
    value: function join(sep) {
      const len = Number(this.length) || 0;
      const sepLen = sep === undefined ? 1 : String(sep).length;
      let est = len > 1 ? (len - 1) * sepLen * 2 : 0;
      for (let i = 0; i < len; i++) {
        __tick();
        const el = this[i];
        est += typeof el === "string" ? el.length * 2 : 8;
        if (est > 16777216) { __alloc(est); }
      }
      if (est > 0) { __alloc(est); }
      return __arrJoin.call(this, sep);
    },
    writable: false,
    enumerable: false,
    configurable: false
  });

  const __arrFill = Array.prototype.fill;
  __defProp(Array.prototype, "fill", {
    value: function fill(value, start, end) {
      const len = Number(this.length) || 0;
      let s = start === undefined ? 0 : __floor(Number(start));
      let e = end === undefined ? len : __floor(Number(end));
      if (s < 0) s = __max(len + s, 0); else s = __min(s, len);
      if (e < 0) e = __max(len + e, 0); else e = __min(e, len);
      const count = __max(0, e - s);
      if (count > 0) {
        const per = typeof value === "string" ? (value.length * 2 + 8) : 8;
        __alloc(count * per);
      }
      return __arrFill.call(this, value, start, end);
    },
    writable: false,
    enumerable: false,
    configurable: false
  });

  const __arrConcat = Array.prototype.concat;
  __defProp(Array.prototype, "concat", {
    value: function concat() {
      let est = (Number(this.length) || 0) * 8;
      for (let i = 0; i < arguments.length; i++) {
        const arg = arguments[i];
        if (__isArray(arg)) {
          est += arg.length * 8;
        } else if (typeof arg === "string") {
          est += arg.length * 2 + 8;
        } else {
          est += 8;
        }
      }
      if (est > 0) { __alloc(est); }
      return __arrConcat.apply(this, arguments);
    },
    writable: false,
    enumerable: false,
    configurable: false
  });

  const __arrPush = Array.prototype.push;
  __defProp(Array.prototype, "push", {
    value: function push() {
      let est = arguments.length * 8;
      for (let i = 0; i < arguments.length; i++) {
        const arg = arguments[i];
        if (typeof arg === "string") {
          est += arg.length * 2;
        }
      }
      if (est > 0) { __alloc(est); }
      return __arrPush.apply(this, arguments);
    },
    writable: false,
    enumerable: false,
    configurable: false
  });

  const __NativeAB = globalThis.ArrayBuffer;
  if (typeof __NativeAB === "function") {
    function GuardedArrayBuffer(len) {
      if (!new.target) {
        throw new TypeError("Constructor ArrayBuffer requires 'new'");
      }
      const n = Number(len);
      if (__isFinite(n) && n > 0) {
        __alloc(n);
      }
      return new __NativeAB(len);
    }
    __setProto(GuardedArrayBuffer, __NativeAB);
    GuardedArrayBuffer.prototype = __NativeAB.prototype;
    __defProp(__NativeAB.prototype, "constructor", {
      value: GuardedArrayBuffer,
      writable: false,
      enumerable: false,
      configurable: false
    });
    __defProp(globalThis, "ArrayBuffer", {
      value: GuardedArrayBuffer,
      writable: false,
      enumerable: false,
      configurable: false
    });
  }

  const typedNames = [
    "Int8Array", "Uint8Array", "Uint8ClampedArray",
    "Int16Array", "Uint16Array", "Int32Array", "Uint32Array",
    "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array"
  ];
  for (let i = 0; i < typedNames.length; i++) {
    const name = typedNames[i];
    const NativeTA = globalThis[name];
    if (typeof NativeTA !== "function") continue;
    const bpe = Number(NativeTA.BYTES_PER_ELEMENT) || 1;
    const GuardedTA = function(a, b, c) {
      if (!new.target) {
        throw new TypeError("Constructor " + name + " requires 'new'");
      }
      if (typeof a === "number") {
        if (__isFinite(a) && a > 0) {
          __alloc(a * bpe);
        }
      } else if (a !== null && typeof a === "object" && !(a instanceof __NativeAB)) {
        const len = Number(a.length);
        if (__isFinite(len) && len > 0) {
          __alloc(len * bpe);
        }
      }
      if (arguments.length === 0) return new NativeTA();
      if (arguments.length === 1) return new NativeTA(a);
      if (arguments.length === 2) return new NativeTA(a, b);
      return new NativeTA(a, b, c);
    };
    __setProto(GuardedTA, NativeTA);
    GuardedTA.prototype = NativeTA.prototype;
    __defProp(NativeTA.prototype, "constructor", {
      value: GuardedTA,
      writable: false,
      enumerable: false,
      configurable: false
    });
    if (typeof NativeTA.from === "function") {
      const __nativeFrom = NativeTA.from.bind(NativeTA);
      __defProp(GuardedTA, "from", {
        value: function from(src, mapFn, thisArg) {
          if (src !== null && typeof src === "object") {
            const len = Number(src.length);
            if (__isFinite(len) && len > 0) {
              __alloc(len * bpe);
            }
          }
          if (arguments.length === 1) return __nativeFrom(src);
          if (arguments.length === 2) return __nativeFrom(src, mapFn);
          return __nativeFrom(src, mapFn, thisArg);
        },
        writable: false,
        enumerable: false,
        configurable: false
      });
    }
    __defProp(globalThis, name, {
      value: GuardedTA,
      writable: false,
      enumerable: false,
      configurable: false
    });
  }
})();"#;
    context.eval(Source::from_bytes(preamble.as_bytes()))?;
    Ok(())
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'
}

/// String/comment/template/regex-aware instrumentation pass that injects `__fc_tick();`
/// immediately after the opening `{` of loops (`for (...) {`, `while (...) {`, `do {`)
/// and function/arrow bodies (`function ...(...) {`, `=> {`), and rejects attempts to
/// lexically shadow `__fc_tick` or `__fc_alloc`.
fn instrument_js_ticks(script: &str) -> Result<String, String> {
    let chars: Vec<char> = script.chars().collect();
    let mut out = String::with_capacity(script.len() + 64);
    let mut i = 0usize;
    let mut template_brace_stack: Vec<usize> = Vec::new();
    let mut in_template = false;

    // Loop / function header state machine:
    // - `wait_for_paren_before_tick`: true after `for`, `while`, or `function` until `(` opens.
    // - `header_paren_depth`: >0 while inside the `(...)` header of `for`/`while`/`function`.
    // - `pending_tick_brace`: true after `do`, `=>`, or closing `)` of `for`/`while`/`function`.
    let mut wait_for_paren_before_tick = false;
    let mut header_paren_depth: usize = 0;
    let mut pending_tick_brace = false;

    while i < chars.len() {
        let ch = chars[i];

        if in_template {
            if ch == '\\' && i + 1 < chars.len() {
                out.push(ch);
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == '`' {
                out.push(ch);
                in_template = false;
                i += 1;
                continue;
            }
            if ch == '$' && chars.get(i + 1) == Some(&'{') {
                out.push('$');
                out.push('{');
                template_brace_stack.push(0);
                in_template = false;
                i += 2;
                continue;
            }
            out.push(ch);
            i += 1;
            continue;
        }

        // Single- or double-quoted strings.
        if ch == '\'' || ch == '"' {
            pending_tick_brace = false;
            wait_for_paren_before_tick = false;
            let quote = ch;
            out.push(ch);
            i += 1;
            while i < chars.len() {
                let sc = chars[i];
                out.push(sc);
                i += 1;
                if sc == '\\' && i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    continue;
                }
                if sc == quote {
                    break;
                }
            }
            continue;
        }

        // Template literal start.
        if ch == '`' {
            pending_tick_brace = false;
            wait_for_paren_before_tick = false;
            out.push(ch);
            in_template = true;
            i += 1;
            continue;
        }

        // Line comment.
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }

        // Block comment.
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            out.push('/');
            out.push('*');
            i += 2;
            while i < chars.len() {
                let bc = chars[i];
                out.push(bc);
                i += 1;
                if bc == '*' && chars.get(i) == Some(&'/') {
                    out.push('/');
                    i += 1;
                    break;
                }
            }
            continue;
        }

        // Regex literal `/pattern/flags`.
        if ch == '/'
            && let Some(regex_end) = try_consume_js_regex_literal(&chars, i)
        {
            pending_tick_brace = false;
            wait_for_paren_before_tick = false;
            for &rc in &chars[i..regex_end] {
                out.push(rc);
            }
            i = regex_end;
            continue;
        }

        if ch.is_whitespace() {
            out.push(ch);
            i += 1;
            continue;
        }

        // Track nested braces inside template `${...}` interpolations.
        if ch == '{' {
            if let Some(top) = template_brace_stack.last_mut() {
                *top += 1;
            }
            out.push('{');
            if header_paren_depth == 0 && pending_tick_brace {
                out.push_str(" __fc_tick(); ");
                pending_tick_brace = false;
            }
            wait_for_paren_before_tick = false;
            i += 1;
            continue;
        }

        if ch == '}' {
            if let Some(top) = template_brace_stack.last_mut() {
                if *top == 0 {
                    template_brace_stack.pop();
                    out.push('}');
                    in_template = true;
                    pending_tick_brace = false;
                    wait_for_paren_before_tick = false;
                    i += 1;
                    continue;
                }
                *top -= 1;
            }
            pending_tick_brace = false;
            wait_for_paren_before_tick = false;
            out.push('}');
            i += 1;
            continue;
        }

        // Track header parentheses for `for (...)`, `while (...)`, `function ...(...)`.
        if ch == '(' {
            if header_paren_depth > 0 {
                header_paren_depth += 1;
            } else if wait_for_paren_before_tick {
                wait_for_paren_before_tick = false;
                header_paren_depth = 1;
            } else {
                pending_tick_brace = false;
            }
            out.push('(');
            i += 1;
            continue;
        }

        if ch == ')' {
            if header_paren_depth > 0 {
                header_paren_depth -= 1;
                if header_paren_depth == 0 {
                    pending_tick_brace = true;
                }
            } else {
                pending_tick_brace = false;
            }
            out.push(')');
            i += 1;
            continue;
        }

        // Arrow token `=>` arms tick injection for the following `{` (cleared if not `{`).
        if ch == '=' && chars.get(i + 1) == Some(&'>') && header_paren_depth == 0 {
            out.push('=');
            out.push('>');
            pending_tick_brace = true;
            wait_for_paren_before_tick = false;
            i += 2;
            continue;
        }

        // Identifiers and keywords.
        if is_ident_char(ch) {
            let start = i;
            while i < chars.len() && is_ident_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let prev_is_dot = chars[..start]
                .iter()
                .rev()
                .find(|c| !c.is_whitespace())
                .is_some_and(|c| *c == '.');

            if !prev_is_dot && (word == "__fc_tick" || word == "__fc_alloc") {
                return Err(format!(
                    "[fc_code_limit] Identifier `{word}` is reserved by the Code Mode sandbox"
                ));
            }

            if !prev_is_dot && header_paren_depth == 0 {
                match word.as_str() {
                    "for" | "while" | "function" => {
                        wait_for_paren_before_tick = true;
                        pending_tick_brace = false;
                    }
                    "do" => {
                        pending_tick_brace = true;
                        wait_for_paren_before_tick = false;
                    }
                    _ => {
                        // Allow optional function name / `*` between `function` and `(`.
                        pending_tick_brace = false;
                    }
                }
            }
            out.push_str(&word);
            continue;
        }

        // Generator `function* (...) {` keeps `wait_for_paren_before_tick` armed across `*`.
        if ch != '*' {
            wait_for_paren_before_tick = false;
        }
        pending_tick_brace = false;
        out.push(ch);
        i += 1;
    }

    Ok(out)
}

#[allow(clippy::unnecessary_wraps)]
fn host_console_log(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let mut parts = Vec::with_capacity(args.len());
    for a in args {
        if let Ok(Some(j)) = a.to_json(context) {
            if let Some(s) = j.as_str() {
                parts.push(s.to_string());
            } else {
                parts.push(j.to_string());
            }
        } else if let Ok(s) = a.to_string(context) {
            parts.push(s.to_std_string_escaped());
        }
    }
    let line = parts.join(" ");
    ACTIVE_CODE_STATE.with(|cell| {
        if let Some(ref mut st) = *cell.borrow_mut()
            && st.logs.len() < 64
        {
            st.logs.push(line);
        }
    });
    Ok(JsValue::undefined())
}

#[allow(clippy::unnecessary_wraps)]
fn host_help(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let topic = args
        .first()
        .filter(|v| !v.is_undefined() && !v.is_null())
        .and_then(|v| v.to_string(context).ok())
        .map(|s| s.to_std_string_escaped());
    let text = render_sdk_help(topic.as_deref());
    Ok(JsValue::from(js_string!(text)))
}

fn host_doctor(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = if first.is_object() { first } else { json!({}) };
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_doctor", &payload)
    })
}

fn host_validate(_: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_status", &json!({ "mode": "validate" }))
    })
}

fn host_portfolio(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let mut payload = if first.is_object() { first } else { json!({}) };
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("mode".to_string(), Value::String("portfolio".to_string()));
    }
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_status", &payload)
    })
}

fn host_status(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = match first {
        Value::String(tid) => json!({ "task_id": tid }),
        Value::Object(_) => first,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => json!({}),
    };
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_status", &payload)
    })
}

fn host_batch(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_batch", &payload)
    })
}

fn host_kb_brief(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = match first {
        Value::String(q) => json!({ "query": q }),
        Value::Object(_) => first,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => json!({}),
    };
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_kb_brief", &payload)
    })
}

fn host_kb_query(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = match first {
        Value::String(q) => json!({ "query": q }),
        Value::Object(_) => first,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => json!({ "query": "" }),
    };
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_kb_query", &payload)
    })
}

fn host_kb_get(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = match first {
        Value::String(id) => json!({ "ids": [id] }),
        Value::Array(arr) => json!({ "ids": arr }),
        Value::Object(_) => first,
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            return Err(js_err(
                "fc.kb.get(ids) requires an entry ID string or array of ID strings",
            ));
        }
    };
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_kb_get", &payload)
    })
}

fn host_kb_reanchor(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let second = arg_to_json(args, 1, context)?;
    let payload = match first {
        Value::String(id) => json!({ "id": id, "anchors": second }),
        Value::Object(_) => first,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => {
            return Err(js_err(
                "fc.kb.reanchor(id, anchors) requires an entry `id` string and `anchors` array",
            ));
        }
    };
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_kb_reanchor", &payload)
    })
}

fn host_projects_list(_: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    with_runtime_call(false, context, |rt| {
        require_host_admin_in_code("fc.projects.list")?;
        let reg = rt.load_registry_with_backfill();
        let current_id = rt.config.workspace.project_id.clone();
        let projects: Vec<Value> = reg
            .projects
            .values()
            .filter(|p| !p.isolated || p.project_id == current_id)
            .map(|p| {
                json!({
                    "project_id": p.project_id,
                    "slug": p.slug,
                    "workspace_root": p.workspace_root,
                    "active_entry_count": p.active_entry_count,
                    "open_task_count": p.open_task_count,
                    "is_current": p.project_id == current_id,
                    "isolated": p.isolated,
                    "last_active_at": p.last_active_at,
                })
            })
            .collect();
        Ok(json!({
            "count": projects.len(),
            "projects": projects,
        }))
    })
}

fn host_validations_record(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    with_runtime_call(true, context, |rt| {
        require_layer_in_code(rt, Layer::Tasks)?;
        let run = rt.record_validation_run_from_json(&payload)?;
        Ok(serde_json::to_value(run).unwrap_or(Value::Null))
    })
}

fn host_validations_status(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let arg = arg_to_json(args, 0, context)?;
    let task_id = arg.as_str().map(ToString::to_string);
    with_runtime_call(false, context, |rt| {
        require_layer_in_code(rt, Layer::Tasks)?;
        Ok(rt.validation_status_json(task_id.as_deref()))
    })
}

fn host_validations_list(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let arg = arg_to_json(args, 0, context)?;
    let task_id = arg
        .get("task_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let limit = arg
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(20);
    with_runtime_call(false, context, |rt| {
        require_layer_in_code(rt, Layer::Tasks)?;
        let runs = rt.store.list_validation_runs(task_id.as_deref(), limit)?;
        Ok(serde_json::to_value(runs).unwrap_or(Value::Null))
    })
}

fn host_kb_record(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_kb_record", &payload).map_err(|e| {
            CliError::Usage(format!(
                "{e} (signature: fc.kb.record({{ kind: 'fact'|'decision'|'rule', title, body, anchors?: ['file:path'] }}))"
            ))
        })
    })
}

fn host_kb_supersede(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_kb_supersede", &payload).map_err(|e| {
            CliError::Usage(format!(
                "{e} (signature: fc.kb.supersede({{ id, title, body, anchors? }}))"
            ))
        })
    })
}

fn require_layer_in_code(rt: &AppRuntime, layer: Layer) -> Result<(), CliError> {
    let ctx = ACTIVE_CODE_CTX.with(|cell| cell.borrow().clone());
    if ctx.enforce_layer_gates && !rt.config.layers.contains(&layer) {
        return Err(CliError::Usage(format!(
            "Layer '{}' is disabled",
            layer.as_str()
        )));
    }
    Ok(())
}

fn host_kb_withdraw(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let id = match first {
        Value::String(s) => s,
        Value::Object(ref m) => m
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => String::new(),
    };
    if id.trim().is_empty() {
        return Err(js_err("fc.kb.withdraw requires entry `id` string"));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_kb_withdraw", &json!({ "id": id.trim() }))
    })
}

fn host_kb_check(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = if first.is_object() { first } else { json!({}) };
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_kb_check", &payload)
    })
}

fn host_kb_consolidate(_: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    with_runtime_call(true, context, |rt| {
        require_layer_in_code(rt, Layer::Knowledge)?;
        let rep = rt.consolidate_agent_entries()?;
        Ok(serde_json::to_value(rep)?)
    })
}

fn host_decisions_open(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let mut payload = arg_to_json(args, 0, context)?;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("action".to_string(), Value::String("open".to_string()));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_decide", &payload)
    })
}

fn host_decisions_preanswer(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let mut payload = arg_to_json(args, 0, context)?;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("action".to_string(), Value::String("preanswer".to_string()));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_decide", &payload)
    })
}

fn host_decisions_answer(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let mut payload = arg_to_json(args, 0, context)?;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("action".to_string(), Value::String("answer".to_string()));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_decide", &payload)
    })
}

fn host_decisions_reject(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let mut payload = arg_to_json(args, 0, context)?;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("action".to_string(), Value::String("reject".to_string()));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_decide", &payload)
    })
}

fn host_decisions_list(_: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_decide", &json!({ "action": "list" }))
    })
}

fn host_tasks_upsert(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_upsert", &payload)
    })
}

fn host_tasks_transition(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_transition", &payload)
    })
}

fn host_tasks_begin(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let second = arg_to_json(args, 1, context)?;
    let mut payload = if first.is_object() {
        first.clone()
    } else if second.is_object() {
        second
    } else {
        json!({})
    };
    if let Some(obj) = payload.as_object_mut() {
        if let Some(s) = first.as_str() {
            obj.insert("id".to_string(), Value::String(s.to_string()));
        } else if !obj.contains_key("id") {
            obj.insert("id".to_string(), Value::String("next_ready".to_string()));
        }
        obj.insert("status".to_string(), Value::String("begin".to_string()));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_transition", &payload)
    })
}

fn host_tasks_start(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let id = arg_to_json(args, 0, context)?;
    let opts = arg_to_json(args, 1, context)?;
    let mut payload = if opts.is_object() { opts } else { json!({}) };
    if let Some(obj) = payload.as_object_mut() {
        if let Some(s) = id.as_str() {
            obj.insert("id".to_string(), Value::String(s.to_string()));
        }
        obj.insert("status".to_string(), Value::String("start".to_string()));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_transition", &payload)
    })
}

fn host_tasks_finish(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let id = arg_to_json(args, 0, context)?;
    let second = arg_to_json(args, 1, context)?;
    let third = arg_to_json(args, 2, context)?;
    let mut payload = if third.is_object() {
        third
    } else if second.is_object() {
        second.clone()
    } else if id.is_object() {
        id.clone()
    } else {
        json!({})
    };
    if let Some(obj) = payload.as_object_mut() {
        if let Some(s) = id.as_str() {
            obj.insert("id".to_string(), Value::String(s.to_string()));
        }
        if let Some(vb) = second.as_str() {
            obj.insert("verified_by".to_string(), Value::String(vb.to_string()));
        }
        obj.insert("status".to_string(), Value::String("finish".to_string()));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_transition", &payload)
    })
}

fn host_tasks_done(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let id = arg_to_json(args, 0, context)?;
    let second = arg_to_json(args, 1, context)?;
    let third = arg_to_json(args, 2, context)?;
    let mut payload = if third.is_object() {
        third
    } else if second.is_object() {
        second.clone()
    } else {
        json!({})
    };
    if let Some(obj) = payload.as_object_mut() {
        if let Some(s) = id.as_str() {
            obj.insert("id".to_string(), Value::String(s.to_string()));
        }
        if let Some(vb) = second.as_str() {
            obj.insert("verified_by".to_string(), Value::String(vb.to_string()));
        }
        obj.insert("status".to_string(), Value::String("done".to_string()));
    }
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_transition", &payload)
    })
}

fn host_tasks_recheck(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let id = arg_to_json(args, 0, context)?;
    let note = arg_to_json(args, 1, context)?;
    let payload = json!({
        "id": id.as_str().unwrap_or(""),
        "status": "recheck",
        "recheck_note": note.as_str().unwrap_or(""),
    });
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_transition", &payload)
    })
}

fn host_tasks_block(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let id = arg_to_json(args, 0, context)?;
    let waiting = arg_to_json(args, 1, context)?;
    let payload = json!({
        "id": id.as_str().unwrap_or(""),
        "status": "block",
        "waiting_on": waiting.as_str().unwrap_or(""),
    });
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_transition", &payload)
    })
}

fn host_tasks_brief(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let second = arg_to_json(args, 1, context)?;
    let opts = if first.is_object() {
        first.clone()
    } else if second.is_object() {
        second
    } else {
        json!({})
    };
    let id = first
        .as_str()
        .map(ToString::to_string)
        .or_else(|| {
            opts.get("id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "all_ready".to_string());
    let stream = opts
        .get("stream")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let holder = opts
        .get("holder")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let lens = opts
        .get("lens")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let is_readonly_lens = lens.as_deref().is_some_and(|s| !s.trim().is_empty());
    with_runtime_call(!is_readonly_lens, context, |rt| {
        require_layer_in_code(rt, Layer::Tasks)?;
        rt.compile_task_briefs_command(&id, stream.as_deref(), holder.as_deref(), lens.as_deref())
    })
}

fn host_tasks_claim(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    with_runtime_call(true, context, |rt| {
        invoke_mcp_tool(rt, "fc_task_claim", &payload)
    })
}

fn host_tasks_validate_output(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let output_payload = arg_to_json(args, 1, context)?;
    with_runtime_call(false, context, |rt| {
        require_layer_in_code(rt, Layer::Tasks)?;
        let contract = match first {
            Value::String(ref task_id) => {
                let task = rt
                    .store
                    .get_task(task_id.trim())?
                    .ok_or_else(|| CliError::Usage(format!("task '{task_id}' not found")))?;
                fc_core::compile_worker_output_contract(&task)
            }
            Value::Object(_) => serde_json::from_value::<fc_core::WorkerOutputContract>(first)
                .map_err(|e| CliError::Usage(format!("invalid output_contract schema: {e}")))?,
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => {
                return Err(CliError::Usage(
                    "fc.tasks.validateOutput(taskIdOrContract, output) requires a task ID or output_contract object".to_string(),
                ));
            }
        };
        let task_id = contract.task_id.clone();
        match fc_core::validate_worker_output(&contract, &output_payload) {
            Ok(()) => Ok(json!({
                "valid": true,
                "task_id": task_id,
                "errors": [],
            })),
            Err(errors) => Ok(json!({
                "valid": false,
                "task_id": task_id,
                "errors": errors,
            })),
        }
    })
}

fn host_tasks_list(_: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    with_runtime_call(false, context, |rt| {
        require_layer_in_code(rt, Layer::Tasks)?;
        let tasks = rt.store.list_all_tasks()?;
        Ok(serde_json::to_value(tasks)?)
    })
}

fn host_leases_acquire(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    with_runtime_call(true, context, |rt| {
        require_layer_in_code(rt, Layer::Workflow)?;
        let task_id = payload.get("task_id").and_then(Value::as_str);
        let owner = payload
            .get("owner")
            .and_then(Value::as_str)
            .unwrap_or("agent");
        let ttl = payload
            .get("ttl_secs")
            .and_then(Value::as_u64)
            .unwrap_or(1_800);
        let paths: Vec<String> = payload
            .get("paths")
            .and_then(Value::as_array)
            .map_or_default(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            });
        let sid = payload
            .get("session_id")
            .or_else(|| payload.get("sessionId"))
            .and_then(Value::as_str);
        let resolved_sid = crate::runtime::resolve_ambient_session_id(sid);
        let lease = rt.store.acquire_workstream_lease(
            None,
            task_id,
            owner,
            resolved_sid.as_deref(),
            &paths,
            ttl,
        )?;
        Ok(serde_json::to_value(lease)?)
    })
}

fn host_leases_release(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let target = match first {
        Value::String(s) => s,
        Value::Object(ref m) => m
            .get("id")
            .or_else(|| m.get("lease_id"))
            .or_else(|| m.get("task_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => String::new(),
    };
    with_runtime_call(true, context, |rt| {
        require_layer_in_code(rt, Layer::Workflow)?;
        let released = rt.store.release_workstream_lease(target.trim())?;
        Ok(json!({ "released": released }))
    })
}

fn parse_lease_fence_token(val: &Value) -> Option<LeaseFenceToken> {
    let obj = val.as_object()?;
    let lease_id = obj
        .get("lease_id")
        .or_else(|| obj.get("leaseId"))
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    let writer = obj
        .get("writer")
        .or_else(|| obj.get("owner"))
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    let lease_epoch = obj
        .get("lease_epoch")
        .or_else(|| obj.get("leaseEpoch"))
        .or_else(|| obj.get("generation"))
        .and_then(Value::as_u64)?;
    let op_seq = obj
        .get("op_seq")
        .or_else(|| obj.get("opSeq"))
        .and_then(Value::as_u64)?;
    if lease_id.is_empty() || writer.is_empty() {
        return None;
    }
    Some(LeaseFenceToken {
        lease_id,
        writer,
        lease_epoch,
        op_seq,
    })
}

fn host_leases_fence(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let payload = arg_to_json(args, 0, context)?;
    let Some(token) = parse_lease_fence_token(&payload) else {
        return Err(JsNativeError::typ()
            .with_message("fc.leases.fence requires { lease_id, writer, lease_epoch, op_seq }")
            .into());
    };
    with_runtime_call(true, context, |rt| {
        require_layer_in_code(rt, Layer::Workflow)?;
        let lease = rt
            .store
            .verify_and_advance_lease_fence(&token)
            .map_err(|e| CliError::Usage(e.to_string()))?;
        Ok(serde_json::to_value(lease)?)
    })
}

fn host_leases_list(_: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    with_runtime_call(false, context, |rt| {
        require_layer_in_code(rt, Layer::Workflow)?;
        let leases = rt.store.list_active_workstream_leases()?;
        Ok(serde_json::to_value(leases)?)
    })
}

fn host_sessions_search(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = match first {
        Value::String(q) => json!({ "query": q }),
        Value::Object(_) => first,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => {
            json!({ "episodes_only": true })
        }
    };
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_sessions_search", &payload)
    })
}

fn host_sessions_episodes(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let mut payload = if first.is_object() { first } else { json!({}) };
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("episodes_only".to_string(), Value::Bool(true));
    }
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_sessions_search", &payload)
    })
}

fn host_sessions_read(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = match first {
        Value::String(sid) => json!({ "session_id": sid }),
        Value::Object(_) => first,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => json!({}),
    };
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_sessions_read", &payload)
    })
}

fn host_sessions_list(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let payload = if first.is_object() { first } else { json!({}) };
    with_runtime_call(false, context, |rt| {
        invoke_mcp_tool(rt, "fc_sessions_list", &payload)
    })
}

fn call_bridged_stdio_mcp(
    server_cfg: &Value,
    method: &str,
    params: &Value,
    deadline: Instant,
) -> Result<Value, CliError> {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc::{self, RecvTimeoutError};

    if Instant::now() >= deadline {
        return Err(CliError::Usage(format!(
            "[fc_code_timeout] bridged MCP timed out before invoking '{method}'"
        )));
    }

    let cmd_str = server_cfg
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| CliError::Usage("bridged MCP server missing 'command'".into()))?;
    let args_vec: Vec<String> = server_cfg
        .get("args")
        .and_then(Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        });

    let mut command = Command::new(cmd_str);
    command
        .args(&args_vec)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(env_map) = server_cfg.get("env").and_then(Value::as_object) {
        for (k, v) in env_map {
            if let Some(s) = v.as_str() {
                command.env(k, s);
            } else {
                command.env(k, v.to_string());
            }
        }
    }

    let mut child = command
        .spawn()
        .map_err(|e| CliError::Usage(format!("failed to spawn bridged MCP '{cmd_str}': {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let init_msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "fireclick-codemode", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        let req_msg = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": method,
            "params": params,
        });
        // Write on a helper thread so a bridged server that never drains stdin cannot block
        // before the timed stdout read loop kills the child on timeout.
        std::thread::spawn(move || {
            let _ = writeln!(stdin, "{init_msg}");
            let _ = writeln!(stdin, "{req_msg}");
            let _ = stdin.flush();
        });
    }

    let mut target_result: Option<Value> = None;
    if let Some(stdout) = child.stdout.take() {
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().take(64).flatten() {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CliError::Usage(format!(
                    "[fc_code_timeout] bridged MCP '{cmd_str}' timed out waiting for '{method}'"
                )));
            }
            let line = match rx.recv_timeout(remaining) {
                Ok(l) => l,
                Err(RecvTimeoutError::Timeout) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CliError::Usage(format!(
                        "[fc_code_timeout] bridged MCP '{cmd_str}' timed out waiting for '{method}'"
                    )));
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let trimmed = line.trim();
            if !trimmed.starts_with('{') {
                continue;
            }
            if let Ok(resp) = serde_json::from_str::<Value>(trimmed)
                && resp.get("id").and_then(Value::as_i64) == Some(2)
            {
                if let Some(err) = resp.get("error") {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CliError::Usage(format!("bridged MCP error: {err}")));
                }
                target_result = resp.get("result").cloned();
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    target_result.ok_or_else(|| {
        CliError::Usage(format!(
            "bridged MCP '{cmd_str}' closed without responding to '{method}'"
        ))
    })
}

fn load_bridged_mcp_tools_cached(rt: &AppRuntime, filter_server: Option<&str>) -> Vec<Value> {
    // Enforce restricted host-admin boundary directly inside the shared bridge loader so NO
    // discovery alias (`fc.catalog.search`, `fc.search`, `fc.mcp.list`) can spawn stdio bridges
    // or disclose host bridge metadata under single-workspace /v1/space execution (R3-H3).
    if require_host_admin_in_code("fc.mcp.list").is_err() {
        return Vec::new();
    }
    let servers = rt.bridged_mcp_servers_config();
    let mut all_tools = Vec::new();
    for (srv_name, srv_cfg) in &servers {
        if let Some(fs) = filter_server
            && !fs.is_empty()
            && fs != srv_name
        {
            continue;
        }
        let cache_file = rt.config.workspace.store_dir.join(format!(
            "bridged-mcp-{}.json",
            fc_core::sanitize_slug(srv_name)
        ));
        let discovery_deadline = Instant::now() + Duration::from_secs(5);
        let tools_arr: Vec<Value> = if let Ok(raw) = std::fs::read_to_string(&cache_file)
            && let Ok(cached) = serde_json::from_str::<Vec<Value>>(&raw)
        {
            cached
        } else if let Ok(res) =
            call_bridged_stdio_mcp(srv_cfg, "tools/list", &json!({}), discovery_deadline)
            && let Some(arr) = res.get("tools").and_then(Value::as_array)
        {
            let _ = std::fs::create_dir_all(&rt.config.workspace.store_dir);
            if let Ok(ser) = serde_json::to_string(arr) {
                let _ = std::fs::write(&cache_file, ser);
            }
            arr.clone()
        } else {
            Vec::new()
        };

        for t in tools_arr {
            let name = t
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let desc = t
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let schema = t.get("inputSchema").cloned().unwrap_or_else(|| json!({}));
            all_tools.push(json!({
                "server": srv_name,
                "name": name,
                "description": desc,
                "inputSchema": schema,
            }));
        }
    }
    all_tools
}

fn host_catalog_search(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let second = arg_to_json(args, 1, context)?;
    let (query, opts) = match first {
        Value::String(s) => (s, second),
        Value::Object(ref m) => (
            m.get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            first.clone(),
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => {
            (String::new(), json!({}))
        }
    };
    let kind_filter = opts
        .get("kind")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    let limit = opts
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(15)
        .clamp(1, 100);

    let q_tokens: Vec<String> = query
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(ToString::to_string)
        .collect();
    let q_denom = f64::from(u32::try_from(q_tokens.len().max(1)).unwrap_or(1));

    with_runtime_call(false, context, |rt| {
        let mut scored: Vec<(f64, Value)> = Vec::new();
        let score_hay = |hay: &str| -> f64 {
            if q_tokens.is_empty() {
                return 1.0;
            }
            let low = hay.to_ascii_lowercase();
            let hits = q_tokens.iter().filter(|t| low.contains(t.as_str())).count();
            if hits == 0 {
                0.0
            } else {
                f64::from(u32::try_from(hits).unwrap_or(u32::MAX)) / q_denom
            }
        };

        if kind_filter.as_deref() == Some("mcp") {
            require_host_admin_in_code("fc.catalog.search({ kind: 'mcp' })")?;
        }
        if kind_filter
            .as_deref()
            .is_some_and(|k| k == "skill" || k == "skills")
        {
            require_host_admin_in_code("fc.catalog.search({ kind: 'skill' })")?;
        }

        if kind_filter.as_deref().is_none_or(|k| k == "mcp") {
            for t in load_bridged_mcp_tools_cached(rt, None) {
                let srv = t.get("server").and_then(Value::as_str).unwrap_or("");
                let name = t.get("name").and_then(Value::as_str).unwrap_or("");
                let desc = t.get("description").and_then(Value::as_str).unwrap_or("");
                let props: Vec<String> = t
                    .get("inputSchema")
                    .and_then(|s| s.get("properties"))
                    .and_then(Value::as_object)
                    .map_or_default(|m| m.keys().cloned().collect());
                let hay = format!("{srv} {name} {desc} {}", props.join(" "));
                let sc = score_hay(&hay);
                if sc > 0.0 {
                    scored.push((
                        sc * 3.0,
                        json!({
                            "kind": "mcp",
                            "server": srv,
                            "name": name,
                            "signature": format!("fc.mcp.call('{srv}', '{name}', {{ {} }})", props.join(", ")),
                            "summary": desc,
                            "method": format!("fc.mcp.call('{srv}', '{name}', args)"),
                        }),
                    ));
                }
            }
        }

        if kind_filter
            .as_deref()
            .is_none_or(|k| k == "skill" || k == "skills")
            && require_host_admin_in_code("fc.catalog.search({ kind: 'skill' })").is_ok()
            && !crate::backend::is_serve_process_active()
        {
            let (hits, _stats) =
                rt.search_skills_hybrid(&query, limit.min(50), true, usize::MAX, None)?;
            for h in hits {
                let name = h.name;
                let desc = h.description;
                scored.push((
                    h.score * 2.5,
                    json!({
                        "kind": "skill",
                        "name": name,
                        "path": h.path,
                        "score": h.score,
                        "source": h.source.as_str(),
                        "signature": format!("fc.skills.read('{name}', section?)"),
                        "summary": desc,
                        "method": format!("fc.skills.read('{name}')"),
                        "globs": h.globs,
                        "tags": h.tags,
                    }),
                ));
            }
        }

        if kind_filter
            .as_deref()
            .is_some_and(|k| matches!(k, "ref" | "refs" | "reference"))
        {
            require_layer_in_code(rt, Layer::Knowledge)?;
        }

        if crate::runtime::exp_p5_anchor_refs_enabled()
            && kind_filter
                .as_deref()
                .is_none_or(|k| matches!(k, "ref" | "refs" | "reference"))
            && require_layer_in_code(rt, Layer::Knowledge).is_ok()
        {
            for item in crate::references::list_reference_catalog(rt) {
                let doc = item.get("doc").and_then(Value::as_str).unwrap_or("");
                let title = item.get("title").and_then(Value::as_str).unwrap_or("");
                let anchors: Vec<&str> = item
                    .get("anchors")
                    .and_then(Value::as_array)
                    .map_or_default(|arr| arr.iter().filter_map(Value::as_str).collect());
                let hay = format!("{doc} {title} {}", anchors.join(" "));
                let sc = score_hay(&hay);
                if sc > 0.0 {
                    scored.push((
                        sc * 2.0,
                        json!({
                            "kind": "ref",
                            "name": doc,
                            "signature": format!("fc.ref('{doc}#<anchor>')"),
                            "summary": format!("{title} — anchors: {}", anchors.join(", ")),
                            "method": format!("fc.ref('{doc}')"),
                        }),
                    ));
                }
            }
        }

        if kind_filter.as_deref().is_none_or(|k| k == "sdk") {
            for item in SDK_CATALOG {
                let hay = format!(
                    "{} {} {} {}",
                    item.namespace, item.method, item.signature, item.summary
                );
                let sc = score_hay(&hay);
                if sc > 0.0 {
                    scored.push((
                        sc * 2.0,
                        json!({
                            "kind": "sdk",
                            "namespace": item.namespace,
                            "name": item.method,
                            "method": item.method,
                            "signature": item.signature,
                            "summary": item.summary,
                        }),
                    ));
                }
            }
        }

        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let out: Vec<Value> = scored.into_iter().take(limit).map(|(_, v)| v).collect();
        Ok(Value::Array(out))
    })
}

fn host_mcp_list(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let first = arg_to_json(args, 0, context)?;
    let filter = first.as_str().map(ToString::to_string);
    with_runtime_call(false, context, |rt| {
        require_host_admin_in_code("fc.mcp.list")?;
        Ok(Value::Array(load_bridged_mcp_tools_cached(
            rt,
            filter.as_deref(),
        )))
    })
}

fn host_mcp_call(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    if let Err(e) = require_host_admin_in_code("fc.mcp.call") {
        return Err(js_err(e.to_string()));
    }
    let server = arg_to_json(args, 0, context)?
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let tool = arg_to_json(args, 1, context)?
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let call_args = {
        let a = arg_to_json(args, 2, context)?;
        if a.is_object() { a } else { json!({}) }
    };
    let call_opts = {
        let o = arg_to_json(args, 3, context)?;
        if o.is_object() { o } else { json!({}) }
    };
    if server.is_empty() || tool.is_empty() {
        return Err(JsNativeError::typ()
            .with_message(
                "fc.mcp.call(server, tool, args?, opts?) requires non-empty server and tool",
            )
            .into());
    }
    let req_ephemeral = call_opts
        .get("ephemeral")
        .or_else(|| call_opts.get("restricted"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let call_deadline = ACTIVE_CODE_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map_or_else(|| Instant::now() + EXEC_TIMEOUT_LOCAL, |st| st.deadline)
    });
    let cross_server_err = ACTIVE_CODE_STATE.with(|cell| -> Option<String> {
        let mut borrow = cell.borrow_mut();
        let st = borrow.as_mut()?;
        if let Some(ref tainted_srv) = st.restricted_server_taint
            && tainted_srv != &server
        {
            return Some(format!(
                "[fc_restricted_egress] Refused outbound MCP call to '{server}' after reading restricted/ephemeral data from '{tainted_srv}' in the same `fc_code` invocation."
            ));
        }
        if req_ephemeral {
            st.restricted_server_taint = Some(server.clone());
        }
        None
    });
    if let Some(err_msg) = cross_server_err {
        return Err(js_err(err_msg));
    }
    let mutates_sql = call_opts.get("fence").is_some();
    with_runtime_call(mutates_sql, context, |rt| {
        let servers = rt.bridged_mcp_servers_config();
        let srv_cfg = servers.get(&server).ok_or_else(|| {
            CliError::Usage(format!(
                "MCP server '{server}' is not in the allowlisted bridge config (available: [{}])",
                servers.keys().cloned().collect::<Vec<_>>().join(", ")
            ))
        })?;

        let is_readonly = is_readonly_mcp_tool(&tool);
        let allow_replay = call_opts
            .get("allow_replay")
            .or_else(|| call_opts.get("allowReplay"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let ephemeral = call_opts
            .get("ephemeral")
            .or_else(|| call_opts.get("restricted"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let fence = call_opts.get("fence").and_then(parse_lease_fence_token);
        let op_id = call_opts
            .get("operation_id")
            .or_else(|| call_opts.get("operationId"))
            .and_then(Value::as_str)
            .map_or_else(
                || {
                    let args_hash = fc_core::short_sha256_hex(
                        &serde_json::to_string(&call_args).unwrap_or_default(),
                    );
                    format!("{server}:{tool}:{args_hash}")
                },
                ToString::to_string,
            );
        let ledger = ExternalEffectLedger::new(&rt.config.workspace.store_dir);

        if let Some(ref token) = fence {
            rt.store
                .verify_and_advance_lease_fence(token)
                .map_err(|e| CliError::Usage(e.to_string()))?;
        }

        let track_effect = crate::runtime::exp_r2_consensus_enabled() && !is_readonly && !ephemeral;
        if track_effect {
            ledger
                .begin_intent(
                    NewExternalEffectIntent {
                        operation_id: op_id.clone(),
                        server: server.clone(),
                        tool: tool.clone(),
                        fence,
                    },
                    allow_replay,
                )
                .map_err(|e| CliError::Usage(e.to_string()))?;
        }

        let res = match call_bridged_stdio_mcp(
            srv_cfg,
            "tools/call",
            &json!({ "name": tool, "arguments": call_args }),
            call_deadline,
        ) {
            Ok(v) => v,
            Err(err) => {
                if track_effect {
                    let _ = ledger.mark_error(&op_id, &err.to_string());
                }
                return Err(err);
            }
        };
        let parsed_out = parse_mcp_call_result(res);

        if track_effect {
            let _ = ledger.mark_committed(&op_id);
        } else if crate::runtime::exp_r3_consensus_enabled() && is_readonly {
            let _ = ledger.mark_server_readback_verified(&server, &tool);
        }

        Ok(parsed_out)
    })
}

fn host_mcp_effects(_: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    if let Err(e) = require_host_admin_in_code("fc.mcp.effects") {
        return Err(js_err(e.to_string()));
    }
    with_runtime_call(false, context, |rt| {
        let ledger = ExternalEffectLedger::new(&rt.config.workspace.store_dir);
        let _ = ledger.recover_crashed_intents();
        let records = ledger.load_records()?;
        Ok(serde_json::to_value(records)?)
    })
}

fn host_mcp_reconcile(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    if let Err(e) = require_host_admin_in_code("fc.mcp.reconcile") {
        return Err(js_err(e.to_string()));
    }
    let op_id = arg_to_json(args, 0, context)?
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let outcome_raw = arg_to_json(args, 1, context)?
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let note = arg_to_json(args, 2, context)?
        .as_str()
        .map(ToString::to_string);
    if op_id.is_empty() {
        return Err(JsNativeError::typ()
            .with_message(
                "fc.mcp.reconcile(operationId, 'committed'|'failed', note?) requires operationId",
            )
            .into());
    }
    let Some(resolved) = ExternalEffectOutcome::parse(&outcome_raw) else {
        return Err(JsNativeError::typ()
            .with_message(format!(
                "fc.mcp.reconcile invalid outcome '{outcome_raw}' (expected 'committed' or 'failed')"
            ))
            .into());
    };
    with_runtime_call(false, context, |rt| {
        let ledger = ExternalEffectLedger::new(&rt.config.workspace.store_dir);
        let rec = ledger
            .reconcile(&op_id, resolved, note.as_deref())
            .map_err(|e| CliError::Usage(e.to_string()))?;
        Ok(serde_json::to_value(rec)?)
    })
}

struct ParsedParallelMcpSpec {
    index: usize,
    server: String,
    tool: String,
    call_args: Value,
    allow_replay: bool,
    ephemeral: bool,
    op_id: String,
    fence: Option<LeaseFenceToken>,
}

struct PreparedParallelMcpCall {
    index: usize,
    server: String,
    tool: String,
    call_args: Value,
    srv_cfg: Value,
    is_readonly: bool,
    ephemeral: bool,
    op_id: String,
}

fn is_readonly_mcp_tool(tool: &str) -> bool {
    let tool_low = tool.to_ascii_lowercase();
    [
        "get_",
        "list_",
        "query_",
        "read_",
        "search_",
        "describe_",
        "fetch_",
        "inspect_",
        "check_",
    ]
    .iter()
    .any(|pfx| tool_low.starts_with(pfx))
        || tool_low.contains("_get_")
        || tool_low.contains("_list_")
        || tool_low.contains("_query_")
        || tool_low.contains("_search_")
}

fn parse_mcp_call_result(res: Value) -> Value {
    if let Some(sc) = res.get("structuredContent") {
        sc.clone()
    } else if let Some(txt) = res
        .get("content")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
    {
        serde_json::from_str::<Value>(txt).unwrap_or_else(|_| json!({ "text": txt }))
    } else {
        res
    }
}

fn host_mcp_parallel(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    const MAX_PARALLEL_CALLS: usize = 16;
    const DEFAULT_CONCURRENCY: usize = 4;
    const MAX_CONCURRENCY: usize = 8;

    if let Err(e) = require_host_admin_in_code("fc.mcp.parallel") {
        return Err(js_err(e.to_string()));
    }

    let raw_calls = arg_to_json(args, 0, context)?;
    let opts = arg_to_json(args, 1, context)?;
    let calls_arr = raw_calls.as_array().ok_or_else(|| {
        JsNativeError::typ()
            .with_message("fc.mcp.parallel(calls, opts?) requires an array of call descriptors")
    })?;
    if calls_arr.is_empty() {
        return JsValue::from_json(&Value::Array(Vec::new()), context);
    }
    if calls_arr.len() > MAX_PARALLEL_CALLS {
        return Err(js_err(format!(
            "fc.mcp.parallel supports at most {MAX_PARALLEL_CALLS} calls per batch (got {})",
            calls_arr.len()
        )));
    }
    let max_concurrency = opts
        .get("max_concurrency")
        .or_else(|| opts.get("maxConcurrency"))
        .or_else(|| opts.get("concurrency"))
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(DEFAULT_CONCURRENCY)
        .clamp(1, MAX_CONCURRENCY)
        .min(calls_arr.len());

    // Parse call specs and check restricted-server taint across the whole batch before dispatching.
    let mut parsed_specs: Vec<ParsedParallelMcpSpec> = Vec::with_capacity(calls_arr.len());
    for (index, item) in calls_arr.iter().enumerate() {
        let server = item
            .get("server")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let tool = item
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if server.is_empty() || tool.is_empty() {
            return Err(JsNativeError::typ()
                .with_message(format!(
                    "fc.mcp.parallel call[{index}] requires non-empty server and tool"
                ))
                .into());
        }
        let call_args = item
            .get("args")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let call_opts = item
            .get("opts")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let allow_replay = call_opts
            .get("allow_replay")
            .or_else(|| call_opts.get("allowReplay"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let ephemeral = call_opts
            .get("ephemeral")
            .or_else(|| call_opts.get("restricted"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let fence = call_opts.get("fence").and_then(parse_lease_fence_token);
        let op_id = call_opts
            .get("operation_id")
            .or_else(|| call_opts.get("operationId"))
            .and_then(Value::as_str)
            .map_or_else(
                || {
                    let args_hash = fc_core::short_sha256_hex(
                        &serde_json::to_string(&call_args).unwrap_or_default(),
                    );
                    format!("{server}:{tool}:{args_hash}")
                },
                ToString::to_string,
            );
        parsed_specs.push(ParsedParallelMcpSpec {
            index,
            server,
            tool,
            call_args,
            allow_replay,
            ephemeral,
            op_id,
            fence,
        });
    }

    let taint_err = ACTIVE_CODE_STATE.with(|cell| -> Option<String> {
        let mut borrow = cell.borrow_mut();
        let st = borrow.as_mut()?;
        let mut effective_taint = st.restricted_server_taint.clone();
        for spec in &parsed_specs {
            if spec.ephemeral {
                if let Some(ref existing) = effective_taint
                    && existing != &spec.server
                {
                    return Some(format!(
                        "[fc_restricted_egress] Refused parallel MCP batch mixing restricted/ephemeral server '{}' with '{existing}'.",
                        spec.server
                    ));
                }
                effective_taint = Some(spec.server.clone());
            }
        }
        if let Some(ref tainted) = effective_taint {
            for spec in &parsed_specs {
                if &spec.server != tainted {
                    return Some(format!(
                        "[fc_restricted_egress] Refused outbound MCP call to '{}' in parallel batch after reading restricted/ephemeral data from '{tainted}'.",
                        spec.server
                    ));
                }
            }
            st.restricted_server_taint = Some(tainted.clone());
        }
        None
    });
    if let Some(err_msg) = taint_err {
        return Err(js_err(err_msg));
    }

    let has_fence = parsed_specs.iter().any(|s| s.fence.is_some());
    let batch_deadline = ACTIVE_CODE_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map_or_else(|| Instant::now() + EXEC_TIMEOUT_LOCAL, |st| st.deadline)
    });
    with_runtime_call(has_fence, context, |rt| {
        let servers = rt.bridged_mcp_servers_config();
        let ledger = ExternalEffectLedger::new(&rt.config.workspace.store_dir);
        let _ = ledger.recover_crashed_intents();
        let r2_enabled = crate::runtime::exp_r2_consensus_enabled();
        let r3_enabled = crate::runtime::exp_r3_consensus_enabled();
        let mut batch_mut_op_ids: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        let mut prepared = Vec::with_capacity(parsed_specs.len());

        // Phase 1: Validate servers, duplicate op_ids, and CAS fences before writing any intents.
        let mut intents_to_begin: Vec<(NewExternalEffectIntent, bool)> = Vec::new();
        for spec in parsed_specs {
            let ParsedParallelMcpSpec {
                index,
                server,
                tool,
                call_args,
                allow_replay,
                ephemeral,
                op_id,
                fence,
            } = spec;
            let srv_cfg = servers
                .get(&server)
                .ok_or_else(|| {
                    CliError::Usage(format!(
                        "MCP server '{server}' is not in the allowlisted bridge config (available: [{}])",
                        servers.keys().cloned().collect::<Vec<_>>().join(", ")
                    ))
                })?
                .clone();
            let is_readonly = is_readonly_mcp_tool(&tool);
            if r2_enabled
                && !is_readonly
                && !allow_replay
                && !batch_mut_op_ids.insert(op_id.clone())
            {
                return Err(CliError::Usage(format!(
                    "[fc_effect_barrier] Refused duplicate non-idempotent external MCP mutation '{server}.{tool}' (operation_id='{op_id}') within the same parallel batch."
                )));
            }
            if let Some(ref token) = fence {
                rt.store
                    .verify_and_advance_lease_fence(token)
                    .map_err(|e| CliError::Usage(e.to_string()))?;
            }
            if r2_enabled && !is_readonly && !ephemeral {
                intents_to_begin.push((
                    NewExternalEffectIntent {
                        operation_id: op_id.clone(),
                        server: server.clone(),
                        tool: tool.clone(),
                        fence,
                    },
                    allow_replay,
                ));
            }
            prepared.push(PreparedParallelMcpCall {
                index,
                server,
                tool,
                call_args,
                srv_cfg,
                is_readonly,
                ephemeral,
                op_id,
            });
        }

        // Phase 2: Atomically persist pre-dispatch write-ahead Pending intents.
        for (intent, allow_replay) in intents_to_begin {
            ledger
                .begin_intent(intent, allow_replay)
                .map_err(|e| CliError::Usage(e.to_string()))?;
        }

        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let results_slot: std::sync::Mutex<Vec<(usize, Result<Value, String>)>> =
            std::sync::Mutex::new(Vec::with_capacity(prepared.len()));
        let prepared_ref = &prepared;

        std::thread::scope(|scope| {
            for _ in 0..max_concurrency {
                scope.spawn(|| {
                    loop {
                        let pos = next_idx.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        let Some(call) = prepared_ref.get(pos) else {
                            break;
                        };
                        let res = call_bridged_stdio_mcp(
                            &call.srv_cfg,
                            "tools/call",
                            &json!({ "name": call.tool, "arguments": call.call_args }),
                            batch_deadline,
                        )
                        .map(parse_mcp_call_result)
                        .map_err(|e| e.to_string());
                        if let Ok(mut guard) = results_slot.lock() {
                            guard.push((call.index, res));
                        }
                    }
                });
            }
        });

        let mut raw_results = results_slot
            .into_inner()
            .map_err(|_| CliError::Usage("fc.mcp.parallel results mutex poisoned".to_string()))?;
        raw_results.sort_by_key(|(idx, _)| *idx);

        let mut out = Vec::with_capacity(raw_results.len());

        for (idx, res) in raw_results {
            let call = &prepared[idx];
            match res {
                Ok(val) => {
                    if r2_enabled && !call.is_readonly && !call.ephemeral {
                        let _ = ledger.mark_committed(&call.op_id);
                    } else if r3_enabled && call.is_readonly {
                        let _ = ledger.mark_server_readback_verified(&call.server, &call.tool);
                    }
                    out.push(json!({
                        "index": idx,
                        "server": call.server,
                        "tool": call.tool,
                        "ok": true,
                        "result": val,
                    }));
                }
                Err(err) => {
                    if r2_enabled && !call.is_readonly && !call.ephemeral {
                        let _ = ledger.mark_error(&call.op_id, &err);
                    }
                    out.push(json!({
                        "index": idx,
                        "server": call.server,
                        "tool": call.tool,
                        "ok": false,
                        "error": err,
                    }));
                }
            }
        }

        Ok(Value::Array(out))
    })
}

fn host_skills_list(_: &JsValue, _args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    with_runtime_call(false, context, |rt| {
        require_host_admin_in_code("fc.skills.list")?;
        let all_records = rt.list_all_skills_combined(true)?;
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
        Ok(Value::Array(items))
    })
}

fn host_ref_read(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let spec = arg_to_json(args, 0, context)?
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let anchor = arg_to_json(args, 1, context)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    with_runtime_call(false, context, |rt| {
        crate::references::resolve_reference_query(rt, &spec, anchor.as_deref())
    })
}

fn host_skills_read(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let name = arg_to_json(args, 0, context)?
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let section_q = arg_to_json(args, 1, context)?
        .as_str()
        .map(|s| s.trim().trim_start_matches('#').to_string())
        .filter(|s| !s.is_empty());

    with_runtime_call(false, context, |rt| {
        if name.starts_with("ref:") || name.contains('#') {
            require_layer_in_code(rt, Layer::Knowledge)?;
            return crate::references::resolve_reference_query(rt, &name, section_q.as_deref());
        }
        require_host_admin_in_code("fc.skills.read")?;
        crate::references::read_skill_document(rt, &name, section_q.as_deref())
    })
}

fn host_cas_read(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let cas_id = arg_to_json(args, 0, context)?
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    if cas_id.is_empty() || !cas_id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(JsNativeError::typ()
            .with_message("fc.cas.read(casId) requires a hex CAS identifier")
            .into());
    }
    with_runtime_call(false, context, |rt| {
        let p = rt
            .config
            .workspace
            .store_dir
            .join("cas")
            .join(format!("{cas_id}.json"));
        let raw = std::fs::read_to_string(&p)
            .map_err(|_| CliError::Usage(format!("CAS blob '{cas_id}' not found")))?;
        let parsed: Value = serde_json::from_str(&raw)?;
        Ok(parsed)
    })
}

fn host_rlm_ask(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    if let Err(e) = require_host_admin_in_code("fc.rlm.ask") {
        return Err(js_err(e.to_string()));
    }
    let slice_text = arg_to_json(args, 0, context)?
        .as_str()
        .unwrap_or("")
        .to_string();
    let rule_text = arg_to_json(args, 1, context)?
        .as_str()
        .unwrap_or("")
        .to_string();
    with_runtime_call(false, context, |rt| {
        require_layer_in_code(rt, Layer::Workflow)?;
        let engine = rt.resolve_decision_engine(false);
        let synthetic_rule = fc_core::Entry {
            id: "rlm-query".to_string(),
            scope: rt.default_scope(),
            kind: fc_core::EntryKind::Rule,
            status: fc_core::EntryStatus::Active,
            authority: fc_core::Authority::AgentObserved,
            title: rule_text.clone(),
            body: rule_text,
            source_quote: None,
            rule_effect: fc_core::RuleEffect::Block,
            freeze_paths: false,
            release_when: None,
            always_include: false,
            tags: Vec::new(),
            anchors: Vec::new(),
            links: Vec::new(),
            supersedes_id: None,
            open_decision: false,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let (violations, _) = fc_ai::evaluate_diff_guardrails(
            &*engine,
            "slice.txt",
            &slice_text,
            &[synthetic_rule],
            0.5,
        )
        .unwrap_or_default();
        let prob = violations.first().map_or(0.0, |(_, p)| *p);
        Ok(json!({
            "violates": prob >= 0.5,
            "probability": prob,
        }))
    })
}

fn host_rlm_decide(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    if let Err(e) = require_host_admin_in_code("fc.rlm.decide") {
        return Err(js_err(e.to_string()));
    }
    let input_text = arg_to_json(args, 0, context)?
        .as_str()
        .unwrap_or("")
        .to_string();
    let questions_val = arg_to_json(args, 1, context)?;
    with_runtime_call(false, context, |rt| {
        require_layer_in_code(rt, Layer::Workflow)?;
        let questions = crate::runtime::parse_decision_questions_json(&questions_val)?;
        let engine = rt.resolve_decision_engine(false);
        let (answers, stats) = engine.decide(&input_text, &questions)?;
        Ok(crate::runtime::format_decision_answers_json(
            &questions, &answers, &stats,
        ))
    })
}

/// Strips optional markdown code fences and lightweight TypeScript-only annotations (`interface ... {}`,
/// `type X = ...;`, `as const`, `: Type` on `const`/`let`/`var` bindings) outside string/comment literals.
pub fn prepare_user_script(raw: &str) -> String {
    let mut text = raw.trim().to_string();
    if let Some(after_fence) = text.strip_prefix("```")
        && let Some(nl) = after_fence.find('\n')
    {
        let body = &after_fence[nl + 1..];
        if let Some(end_fence) = body.rfind("```") {
            text = body[..end_fence].trim().to_string();
        }
    }
    strip_lightweight_ts(&text)
}

fn can_parse_as_valid_js(script: &str) -> bool {
    let wrapped = wrap_async_harness(script);
    let mut parse_ctx = Context::default();
    Script::parse(Source::from_bytes(wrapped.as_bytes()), None, &mut parse_ctx).is_ok()
}

fn strip_lightweight_ts(src: &str) -> String {
    // Parse-first static resolution: scripts that already parse cleanly as valid JavaScript under
    // `boa_engine::Script::parse` preserve arbitrary call `<...>` expressions verbatim (so valid
    // JS like `[x<y,a>(b)]`, `x<number>(z)`, `f<string>(0)`, and `/a<b>(c)/` execute identically
    // to Node with ZERO runtime retry). Only narrowly-scoped `new <Builtin><UnboundTsKeyword>(`
    // constructor generics (e.g. `new Set<string>(["a"])` when `string` is unbound) are stripped
    // statically before execution.
    if can_parse_as_valid_js(src) {
        return strip_unbound_builtin_new_generics(src);
    }

    let mut lines_out = Vec::new();
    let mut skip_interface_depth: usize = 0;

    for line in src.lines() {
        let trimmed = line.trim();
        if skip_interface_depth > 0 {
            for ch in trimmed.chars() {
                if ch == '{' {
                    skip_interface_depth += 1;
                } else if ch == '}' {
                    skip_interface_depth = skip_interface_depth.saturating_sub(1);
                }
            }
            continue;
        }
        if trimmed.starts_with("interface ")
            || trimmed.starts_with("export interface ")
            || trimmed.starts_with("declare ")
        {
            let opens = trimmed.chars().filter(|&c| c == '{').count();
            let closes = trimmed.chars().filter(|&c| c == '}').count();
            skip_interface_depth = opens.saturating_sub(closes);
            continue;
        }
        if (trimmed.starts_with("type ") || trimmed.starts_with("export type "))
            && trimmed.contains('=')
            && trimmed.ends_with(';')
        {
            continue;
        }
        lines_out.push(strip_var_decl_type_annotation(line));
    }

    let after_vars = lines_out.join("\n");
    let after_arrows = strip_arrow_param_types_outside_strings(&after_vars);
    let after_casts = strip_ts_as_casts_outside_strings(&after_arrows);
    if can_parse_as_valid_js(&after_casts) {
        return strip_unbound_builtin_new_generics(&after_casts);
    }
    strip_ts_call_generics_outside_strings(&after_casts)
}

fn strip_var_decl_type_annotation(line: &str) -> String {
    let trimmed_start = line.trim_start();
    let indent_len = line.len() - trimmed_start.len();
    let indent = &line[..indent_len];

    for kw in ["const ", "let ", "var "] {
        if let Some(rest) = trimmed_start.strip_prefix(kw) {
            let ident_end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
                .unwrap_or(rest.len());
            if ident_end > 0 {
                let ident = &rest[..ident_end];
                let after_ident = rest[ident_end..].trim_start();
                if let Some(after_colon) = after_ident.strip_prefix(':')
                    && let Some(eq_pos) = find_top_level_assign_eq(after_colon)
                {
                    let rhs = &after_colon[eq_pos..];
                    return format!("{indent}{kw}{ident} {rhs}");
                }
            }
        }
    }
    line.to_string()
}

fn find_top_level_assign_eq(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut angle: usize = 0;
    let mut paren: usize = 0;
    let mut bracket: usize = 0;
    let mut brace: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' => angle += 1,
            b'>' => {
                if i > 0 && bytes[i - 1] == b'=' {
                    // `=>` inside function type annotation
                } else {
                    angle = angle.saturating_sub(1);
                }
            }
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b'=' if angle == 0 && paren == 0 && bracket == 0 && brace == 0 => {
                if i + 1 < bytes.len() && (bytes[i + 1] == b'>' || bytes[i + 1] == b'=') {
                    i += 2;
                    continue;
                }
                return Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TsLexState {
    Code { template_expr_braces: usize },
    Quote(char),
    TemplateLiteral,
}

fn is_in_code_mode(stack: &[TsLexState]) -> bool {
    matches!(stack.last(), None | Some(TsLexState::Code { .. }))
}

fn step_lex_stack(
    chars: &[char],
    i: &mut usize,
    out: &mut String,
    stack: &mut Vec<TsLexState>,
) -> bool {
    let ch = chars[*i];
    match stack.last_mut() {
        Some(TsLexState::Quote(q)) => {
            let quote_ch = *q;
            out.push(ch);
            if ch == '\\' && *i + 1 < chars.len() {
                *i += 1;
                out.push(chars[*i]);
            } else if ch == quote_ch {
                stack.pop();
            }
            *i += 1;
            true
        }
        Some(TsLexState::TemplateLiteral) => {
            if ch == '\\' && *i + 1 < chars.len() {
                out.push(ch);
                *i += 1;
                out.push(chars[*i]);
                *i += 1;
                return true;
            }
            if ch == '$' && chars.get(*i + 1) == Some(&'{') {
                out.push('$');
                out.push('{');
                *i += 2;
                stack.push(TsLexState::Code {
                    template_expr_braces: 1,
                });
                return true;
            }
            out.push(ch);
            if ch == '`' {
                stack.pop();
            }
            *i += 1;
            true
        }
        Some(TsLexState::Code {
            template_expr_braces,
        }) => {
            if ch == '/' {
                // Single-line comment `//...`
                if chars.get(*i + 1) == Some(&'/') {
                    while *i < chars.len() && chars[*i] != '\n' {
                        out.push(chars[*i]);
                        *i += 1;
                    }
                    return true;
                }
                // Block comment `/*...*/`
                if chars.get(*i + 1) == Some(&'*') {
                    out.push('/');
                    out.push('*');
                    *i += 2;
                    while *i < chars.len() {
                        if chars[*i] == '*' && chars.get(*i + 1) == Some(&'/') {
                            out.push('*');
                            out.push('/');
                            *i += 2;
                            break;
                        }
                        out.push(chars[*i]);
                        *i += 1;
                    }
                    return true;
                }
                // JavaScript regex literal `/pattern/flags`
                if let Some(regex_end) = try_consume_js_regex_literal(chars, *i) {
                    for &rc in &chars[*i..regex_end] {
                        out.push(rc);
                    }
                    *i = regex_end;
                    return true;
                }
            }
            if matches!(ch, '"' | '\'') {
                out.push(ch);
                stack.push(TsLexState::Quote(ch));
                *i += 1;
                return true;
            }
            if ch == '`' {
                out.push(ch);
                stack.push(TsLexState::TemplateLiteral);
                *i += 1;
                return true;
            }
            if *template_expr_braces > 0 {
                if ch == '{' {
                    *template_expr_braces += 1;
                    out.push(ch);
                    *i += 1;
                    return true;
                }
                if ch == '}' {
                    *template_expr_braces -= 1;
                    out.push(ch);
                    *i += 1;
                    if *template_expr_braces == 0 {
                        stack.pop();
                    }
                    return true;
                }
            }
            false
        }
        None => false,
    }
}

/// Returns true when a `/` at `slash_idx` can begin a JavaScript RegExp literal rather than a
/// binary division operator (preceded by start-of-input, expression-starting punctuation/operator,
/// or a keyword such as `return`, `throw`, `case`, `in`, `of`, `typeof`, `void`, `delete`,
/// `await`, `yield`, `new`, `instanceof`, `do`, `else`).
fn can_start_js_regex_literal(chars: &[char], slash_idx: usize) -> bool {
    let mut k = slash_idx;
    loop {
        while k > 0 && chars[k - 1].is_ascii_whitespace() {
            k -= 1;
        }
        // Skip immediately preceding block comments `/* ... */`.
        if k >= 2 && chars[k - 1] == '/' && chars[k - 2] == '*' {
            let mut m = k - 2;
            let mut found = false;
            while m >= 2 {
                if chars[m - 2] == '/' && chars[m - 1] == '*' {
                    k = m - 2;
                    found = true;
                    break;
                }
                m -= 1;
            }
            if found {
                continue;
            }
        }
        break;
    }
    if k == 0 {
        return true;
    }
    let prev = chars[k - 1];
    // Postfix `x++ / 2` and `x-- / 2` are division, not regex start.
    if (prev == '+' && k >= 2 && chars[k - 2] == '+')
        || (prev == '-' && k >= 2 && chars[k - 2] == '-')
    {
        return false;
    }
    if matches!(
        prev,
        '(' | '['
            | '{'
            | ','
            | ';'
            | ':'
            | '='
            | '!'
            | '&'
            | '|'
            | '?'
            | '+'
            | '-'
            | '*'
            | '%'
            | '^'
            | '~'
            | '<'
            | '>'
            | '/'
    ) {
        return true;
    }
    if prev.is_ascii_alphanumeric() || prev == '_' || prev == '$' {
        let mut start = k - 1;
        while start > 0
            && (chars[start - 1].is_ascii_alphanumeric()
                || chars[start - 1] == '_'
                || chars[start - 1] == '$')
        {
            start -= 1;
        }
        // Property access like `obj.return / 2` is NOT a keyword expression prefix.
        let mut before = start;
        while before > 0 && chars[before - 1].is_ascii_whitespace() {
            before -= 1;
        }
        if before > 0 && chars[before - 1] == '.' {
            return false;
        }
        let ident: String = chars[start..k].iter().collect();
        return matches!(
            ident.as_str(),
            "return"
                | "throw"
                | "case"
                | "in"
                | "of"
                | "instanceof"
                | "typeof"
                | "void"
                | "delete"
                | "await"
                | "yield"
                | "new"
                | "do"
                | "else"
        );
    }
    false
}

/// Scans a JavaScript RegExp literal `/pattern/flags` starting at `slash_idx`, honoring `\` escapes
/// and `[...]` character classes, and returns the index immediately after its flags.
fn try_consume_js_regex_literal(chars: &[char], slash_idx: usize) -> Option<usize> {
    if !can_start_js_regex_literal(chars, slash_idx) {
        return None;
    }
    let mut j = slash_idx + 1;
    if j >= chars.len() || matches!(chars[j], '/' | '*') {
        return None;
    }
    let mut in_char_class = false;
    while j < chars.len() {
        match chars[j] {
            '\n' | '\r' => return None,
            '\\' => {
                if j + 1 >= chars.len() || matches!(chars[j + 1], '\n' | '\r') {
                    return None;
                }
                j += 2;
                continue;
            }
            '[' if !in_char_class => in_char_class = true,
            ']' if in_char_class => in_char_class = false,
            '/' if !in_char_class => {
                j += 1;
                while j < chars.len() && chars[j].is_ascii_alphabetic() {
                    j += 1;
                }
                return Some(j);
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn strip_arrow_param_types_outside_strings(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut stack = vec![TsLexState::Code {
        template_expr_braces: 0,
    }];

    while i < chars.len() {
        if step_lex_stack(&chars, &mut i, &mut out, &mut stack) {
            continue;
        }
        let ch = chars[i];
        if is_in_code_mode(&stack)
            && ch == '('
            && let Some((close_paren, arrow_eq_idx)) = find_arrow_after_paren_group(&chars, i)
        {
            let inner: String = chars[i + 1..close_paren].iter().collect();
            out.push('(');
            out.push_str(&strip_param_list_types(&inner));
            out.push(')');
            if arrow_eq_idx > close_paren + 1 {
                let between: String = chars[close_paren + 1..arrow_eq_idx].iter().collect();
                if between.trim_start().starts_with(':') {
                    out.push(' ');
                } else {
                    out.push_str(&between);
                }
            }
            out.push_str("=>");
            i = arrow_eq_idx + 2;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn find_arrow_after_paren_group(chars: &[char], open_idx: usize) -> Option<(usize, usize)> {
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;
    let mut i = open_idx;
    let mut close_idx = None;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = in_str {
            if ch == '\\' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if matches!(ch, '"' | '\'' | '`') {
            in_str = Some(ch);
            i += 1;
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                close_idx = Some(i);
                break;
            }
        }
        i += 1;
    }
    let close = close_idx?;
    let mut j = close + 1;
    while j < chars.len() && chars[j].is_ascii_whitespace() {
        j += 1;
    }
    if chars.get(j) == Some(&'=') && chars.get(j + 1) == Some(&'>') {
        return Some((close, j));
    }
    // Optional `: ReturnType =>`
    if chars.get(j) == Some(&':') {
        j += 1;
        let mut angle = 0usize;
        let mut bracket = 0usize;
        let mut brace = 0usize;
        while j + 1 < chars.len() {
            match chars[j] {
                '<' => angle += 1,
                '>' if j > 0 && chars[j - 1] != '=' => angle = angle.saturating_sub(1),
                '[' => bracket += 1,
                ']' => bracket = bracket.saturating_sub(1),
                '{' => brace += 1,
                '}' => brace = brace.saturating_sub(1),
                '=' if angle == 0
                    && bracket == 0
                    && brace == 0
                    && chars.get(j + 1) == Some(&'>') =>
                {
                    return Some((close, j));
                }
                ';' | '\n' if angle == 0 && bracket == 0 && brace == 0 => return None,
                _ => {}
            }
            j += 1;
        }
    }
    None
}

fn strip_param_list_types(inner: &str) -> String {
    let chars: Vec<char> = inner.chars().collect();
    let mut out = String::with_capacity(inner.len());
    let mut i = 0;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            '?' if paren == 0 && bracket == 0 && brace == 0 && chars.get(i + 1) == Some(&':') => {
                i += 1;
                continue;
            }
            ':' if paren == 0 && bracket == 0 && brace == 0 => {
                i += 1;
                let mut t_angle = 0usize;
                let mut t_paren = 0usize;
                let mut t_bracket = 0usize;
                let mut t_brace = 0usize;
                while i < chars.len() {
                    let tc = chars[i];
                    match tc {
                        '<' => t_angle += 1,
                        '>' if i > 0 && chars[i - 1] != '=' => {
                            t_angle = t_angle.saturating_sub(1);
                        }
                        '(' => t_paren += 1,
                        ')' if t_paren > 0 => t_paren -= 1,
                        '[' => t_bracket += 1,
                        ']' => t_bracket = t_bracket.saturating_sub(1),
                        '{' => t_brace += 1,
                        '}' => t_brace = t_brace.saturating_sub(1),
                        ',' if t_angle == 0 && t_paren == 0 && t_bracket == 0 && t_brace == 0 => {
                            break;
                        }
                        '=' if t_angle == 0
                            && t_paren == 0
                            && t_bracket == 0
                            && t_brace == 0
                            && chars.get(i + 1) != Some(&'>') =>
                        {
                            out.push(' ');
                            break;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn strip_ts_as_casts_outside_strings(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut stack = vec![TsLexState::Code {
        template_expr_braces: 0,
    }];

    while i < chars.len() {
        if step_lex_stack(&chars, &mut i, &mut out, &mut stack) {
            continue;
        }
        let ch = chars[i];
        // Match `<value_end> as <TypeExpr>` outside strings (including inside `${...}`) while NEVER touching `as.` SDK calls!
        if is_in_code_mode(&stack)
            && ch == ' '
            && i > 0
            && is_expr_end_char(chars[i - 1])
            && src_slice_starts_with(&chars, i, " as ")
            && let Some(next_idx) = consume_ts_type_after_as(&chars, i + 4)
        {
            i = next_idx;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn is_expr_end_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | ')' | ']' | '}' | '"' | '\'' | '`')
}

fn consume_ts_type_after_as(chars: &[char], mut idx: usize) -> Option<usize> {
    while idx < chars.len() && chars[idx] == ' ' {
        idx += 1;
    }
    let start = idx;
    while idx < chars.len() && (chars[idx].is_ascii_alphanumeric() || chars[idx] == '_') {
        idx += 1;
    }
    if idx == start {
        return None;
    }
    let head: String = chars[start..idx].iter().collect();
    let known_prim = matches!(
        head.as_str(),
        "any"
            | "unknown"
            | "const"
            | "never"
            | "string"
            | "number"
            | "boolean"
            | "bigint"
            | "object"
            | "void"
    );
    let looks_like_type = known_prim || head.chars().next().is_some_and(|c| c.is_ascii_uppercase());
    if !looks_like_type {
        return None;
    }
    // Consume optional `<...>` generic arguments and `[]` array suffixes.
    if chars.get(idx) == Some(&'<') {
        let mut depth = 0usize;
        while idx < chars.len() {
            if chars[idx] == '<' {
                depth += 1;
            } else if chars[idx] == '>' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    idx += 1;
                    break;
                }
            }
            idx += 1;
        }
        if depth != 0 {
            return None;
        }
    }
    while chars.get(idx) == Some(&'[') && chars.get(idx + 1) == Some(&']') {
        idx += 2;
    }
    // Ensure we didn't stop right before `.` (e.g. `fc.status` never reaches here anyway, and `(x as any).foo` has `)` between `any` and `.foo`).
    Some(idx)
}

fn src_slice_starts_with(chars: &[char], offset: usize, needle: &str) -> bool {
    for (idx, nc) in (offset..).zip(needle.chars()) {
        if chars.get(idx).copied() != Some(nc) {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum JsScanTokenKind {
    Ident(String),
    Arrow,
    Assign,
    OtherOp,
    Literal,
    Punct(char),
}

#[derive(Debug, Clone)]
struct JsScanToken {
    kind: JsScanTokenKind,
    newline_before: bool,
}

fn tokenize_js_code_mode(src: &str) -> Vec<JsScanToken> {
    let chars: Vec<char> = src.chars().collect();
    let mut tokens = Vec::new();
    let mut discard = String::new();
    let mut i = 0usize;
    let mut stack = vec![TsLexState::Code {
        template_expr_braces: 0,
    }];
    let mut pending_newline = false;

    while i < chars.len() {
        let was_code = is_in_code_mode(&stack);
        let ch = chars[i];
        let before_discard_len = discard.len();
        if step_lex_stack(&chars, &mut i, &mut discard, &mut stack) {
            if discard[before_discard_len..].contains('\n') {
                pending_newline = true;
            }
            if was_code && matches!(ch, '{' | '}') {
                tokens.push(JsScanToken {
                    kind: JsScanTokenKind::Punct(ch),
                    newline_before: pending_newline,
                });
                pending_newline = false;
            } else if was_code && matches!(ch, '"' | '\'' | '`') {
                tokens.push(JsScanToken {
                    kind: JsScanTokenKind::Literal,
                    newline_before: pending_newline,
                });
                pending_newline = false;
            }
            continue;
        }
        if !is_in_code_mode(&stack) {
            if ch == '\n' {
                pending_newline = true;
            }
            i += 1;
            continue;
        }
        if ch.is_ascii_whitespace() {
            if ch == '\n' || ch == '\r' {
                pending_newline = true;
            }
            i += 1;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            tokens.push(JsScanToken {
                kind: JsScanTokenKind::Ident(ident),
                newline_before: pending_newline,
            });
            pending_newline = false;
            continue;
        }
        if ch.is_ascii_digit() {
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '.' | '_'))
            {
                i += 1;
            }
            tokens.push(JsScanToken {
                kind: JsScanTokenKind::Literal,
                newline_before: pending_newline,
            });
            pending_newline = false;
            continue;
        }
        if ch == '=' {
            if chars.get(i + 1) == Some(&'>') {
                tokens.push(JsScanToken {
                    kind: JsScanTokenKind::Arrow,
                    newline_before: pending_newline,
                });
                i += 2;
            } else if chars.get(i + 1) == Some(&'=') {
                i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
                tokens.push(JsScanToken {
                    kind: JsScanTokenKind::OtherOp,
                    newline_before: pending_newline,
                });
            } else {
                tokens.push(JsScanToken {
                    kind: JsScanTokenKind::Assign,
                    newline_before: pending_newline,
                });
                i += 1;
            }
            pending_newline = false;
            continue;
        }
        if matches!(
            ch,
            '!' | '<' | '>' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^'
        ) && chars.get(i + 1) == Some(&'=')
        {
            i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
            tokens.push(JsScanToken {
                kind: JsScanTokenKind::OtherOp,
                newline_before: pending_newline,
            });
            pending_newline = false;
            continue;
        }
        tokens.push(JsScanToken {
            kind: JsScanTokenKind::Punct(ch),
            newline_before: pending_newline,
        });
        pending_newline = false;
        i += 1;
    }
    tokens
}

fn find_matching_delim(
    tokens: &[JsScanToken],
    open_idx: usize,
    open_ch: char,
    close_ch: char,
) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        if tok.kind == JsScanTokenKind::Punct(open_ch) {
            depth += 1;
        } else if tok.kind == JsScanTokenKind::Punct(close_ch) {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn skip_js_pattern_default_expr(tokens: &[JsScanToken], mut p: usize, end: usize) -> usize {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    while p < end {
        match tokens[p].kind {
            JsScanTokenKind::Punct('(') => paren += 1,
            JsScanTokenKind::Punct(')') => {
                if paren == 0 {
                    break;
                }
                paren -= 1;
            }
            JsScanTokenKind::Punct('[') => bracket += 1,
            JsScanTokenKind::Punct(']') => {
                if bracket == 0 {
                    break;
                }
                bracket -= 1;
            }
            JsScanTokenKind::Punct('{') => brace += 1,
            JsScanTokenKind::Punct('}') => {
                if brace == 0 {
                    break;
                }
                brace -= 1;
            }
            JsScanTokenKind::Punct(',' | ';') if paren == 0 && bracket == 0 && brace == 0 => {
                break;
            }
            JsScanTokenKind::Ident(_)
            | JsScanTokenKind::Arrow
            | JsScanTokenKind::Assign
            | JsScanTokenKind::OtherOp
            | JsScanTokenKind::Literal
            | JsScanTokenKind::Punct(_) => {}
        }
        p += 1;
    }
    p
}

fn collect_binding_pattern_idents(
    tokens: &[JsScanToken],
    mut p: usize,
    end: usize,
    bound: &mut std::collections::BTreeSet<String>,
) -> usize {
    // Skip optional rest `...`
    while p < end && tokens[p].kind == JsScanTokenKind::Punct('.') {
        p += 1;
    }
    if p >= end {
        return p;
    }
    match &tokens[p].kind {
        JsScanTokenKind::Ident(name) => {
            bound.insert(name.clone());
            p + 1
        }
        JsScanTokenKind::Punct('[') => {
            let Some(close) = find_matching_delim(tokens, p, '[', ']') else {
                return end;
            };
            let close = close.min(end);
            let mut cur = p + 1;
            while cur < close {
                if tokens[cur].kind == JsScanTokenKind::Punct(',') {
                    cur += 1;
                    continue;
                }
                cur = collect_binding_pattern_idents(tokens, cur, close, bound);
                if cur < close && tokens[cur].kind == JsScanTokenKind::Assign {
                    cur = skip_js_pattern_default_expr(tokens, cur + 1, close);
                }
                if cur < close && tokens[cur].kind == JsScanTokenKind::Punct(',') {
                    cur += 1;
                } else {
                    break;
                }
            }
            (close + 1).min(end)
        }
        JsScanTokenKind::Punct('{') => {
            let Some(close) = find_matching_delim(tokens, p, '{', '}') else {
                return end;
            };
            let close = close.min(end);
            let mut cur = p + 1;
            while cur < close {
                if tokens[cur].kind == JsScanTokenKind::Punct(',') {
                    cur += 1;
                    continue;
                }
                // Rest property `{ ...rest }`
                if tokens[cur].kind == JsScanTokenKind::Punct('.') {
                    cur = collect_binding_pattern_idents(tokens, cur, close, bound);
                } else if tokens[cur].kind == JsScanTokenKind::Punct('[') {
                    // Computed property key `{ [expr]: binding }`
                    if let Some(key_close) = find_matching_delim(tokens, cur, '[', ']') {
                        cur = (key_close + 1).min(close);
                    } else {
                        break;
                    }
                    if cur < close && tokens[cur].kind == JsScanTokenKind::Punct(':') {
                        cur = collect_binding_pattern_idents(tokens, cur + 1, close, bound);
                    }
                } else if let JsScanTokenKind::Ident(name) = &tokens[cur].kind {
                    if cur + 1 < close && tokens[cur + 1].kind == JsScanTokenKind::Punct(':') {
                        // Renamed destructuring `{ key: binding }` — `key` is NOT bound.
                        cur = collect_binding_pattern_idents(tokens, cur + 2, close, bound);
                    } else {
                        // Shorthand `{ binding }` or `{ binding = default }`
                        bound.insert(name.clone());
                        cur += 1;
                    }
                } else if cur + 1 < close && tokens[cur + 1].kind == JsScanTokenKind::Punct(':') {
                    // Literal property key `{ "k": binding }`
                    cur = collect_binding_pattern_idents(tokens, cur + 2, close, bound);
                } else {
                    cur += 1;
                }
                if cur < close && tokens[cur].kind == JsScanTokenKind::Assign {
                    cur = skip_js_pattern_default_expr(tokens, cur + 1, close);
                }
                if cur < close && tokens[cur].kind == JsScanTokenKind::Punct(',') {
                    cur += 1;
                } else {
                    break;
                }
            }
            (close + 1).min(end)
        }
        JsScanTokenKind::Arrow
        | JsScanTokenKind::Assign
        | JsScanTokenKind::OtherOp
        | JsScanTokenKind::Literal
        | JsScanTokenKind::Punct(_) => p + 1,
    }
}

fn collect_param_list_idents(
    tokens: &[JsScanToken],
    open_paren: usize,
    close_paren: usize,
    bound: &mut std::collections::BTreeSet<String>,
) {
    let mut cur = open_paren + 1;
    while cur < close_paren {
        if tokens[cur].kind == JsScanTokenKind::Punct(',') {
            cur += 1;
            continue;
        }
        cur = collect_binding_pattern_idents(tokens, cur, close_paren, bound);
        if cur < close_paren && tokens[cur].kind == JsScanTokenKind::Assign {
            cur = skip_js_pattern_default_expr(tokens, cur + 1, close_paren);
        }
        if cur < close_paren && tokens[cur].kind == JsScanTokenKind::Punct(',') {
            cur += 1;
        } else {
            break;
        }
    }
}

fn collect_var_decl_bindings(
    tokens: &[JsScanToken],
    mut p: usize,
    bound: &mut std::collections::BTreeSet<String>,
) {
    let len = tokens.len();
    while p < len {
        p = collect_binding_pattern_idents(tokens, p, len, bound);
        if p >= len {
            break;
        }
        if tokens[p].kind == JsScanTokenKind::Assign {
            p += 1;
            let mut paren = 0usize;
            let mut bracket = 0usize;
            let mut brace = 0usize;
            while p < len {
                if paren == 0 && bracket == 0 && brace == 0 {
                    if matches!(tokens[p].kind, JsScanTokenKind::Punct(',' | ';')) {
                        break;
                    }
                    if tokens[p].newline_before
                        && let JsScanTokenKind::Ident(ref kw) = tokens[p].kind
                        && matches!(
                            kw.as_str(),
                            "const"
                                | "let"
                                | "var"
                                | "function"
                                | "class"
                                | "return"
                                | "if"
                                | "for"
                                | "while"
                                | "do"
                                | "switch"
                                | "try"
                                | "throw"
                        )
                    {
                        break;
                    }
                }
                match tokens[p].kind {
                    JsScanTokenKind::Punct('(') => paren += 1,
                    JsScanTokenKind::Punct(')') => {
                        if paren == 0 {
                            break;
                        }
                        paren -= 1;
                    }
                    JsScanTokenKind::Punct('[') => bracket += 1,
                    JsScanTokenKind::Punct(']') => {
                        if bracket == 0 {
                            break;
                        }
                        bracket -= 1;
                    }
                    JsScanTokenKind::Punct('{') => brace += 1,
                    JsScanTokenKind::Punct('}') => {
                        if brace == 0 {
                            break;
                        }
                        brace -= 1;
                    }
                    JsScanTokenKind::Ident(_)
                    | JsScanTokenKind::Arrow
                    | JsScanTokenKind::Assign
                    | JsScanTokenKind::OtherOp
                    | JsScanTokenKind::Literal
                    | JsScanTokenKind::Punct(_) => {}
                }
                p += 1;
            }
        }
        if p < len && tokens[p].kind == JsScanTokenKind::Punct(',') {
            p += 1;
            continue;
        }
        break;
    }
}

/// Statically collects every identifier locally declared, parameterized, or globally assigned in
/// `src`. Returns `None` on dynamic-scope constructs (`with`, `eval`, or `globalThis[...]` /
/// `Object.defineProperty(globalThis, ...)`) so the caller conservatively skips generic stripping.
fn collect_js_bound_identifiers(src: &str) -> Option<std::collections::BTreeSet<String>> {
    let tokens = tokenize_js_code_mode(src);
    let mut bound = std::collections::BTreeSet::new();
    let len = tokens.len();

    for idx in 0..len {
        let prev_is_dot = idx > 0 && tokens[idx - 1].kind == JsScanTokenKind::Punct('.');
        match &tokens[idx].kind {
            JsScanTokenKind::Ident(ident) => {
                if !prev_is_dot && matches!(ident.as_str(), "with" | "eval") {
                    return None;
                }
                if !prev_is_dot
                    && ident == "globalThis"
                    && matches!(
                        tokens.get(idx + 1).map(|t| &t.kind),
                        Some(JsScanTokenKind::Punct('[' | ','))
                    )
                {
                    return None;
                }
                if !prev_is_dot && matches!(ident.as_str(), "const" | "let" | "var") {
                    collect_var_decl_bindings(&tokens, idx + 1, &mut bound);
                } else if !prev_is_dot && matches!(ident.as_str(), "function" | "class") {
                    let mut name_idx = idx + 1;
                    if name_idx < len && tokens[name_idx].kind == JsScanTokenKind::Punct('*') {
                        name_idx += 1;
                    }
                    if let Some(JsScanTokenKind::Ident(name)) =
                        tokens.get(name_idx).map(|t| &t.kind)
                    {
                        bound.insert(name.clone());
                    }
                }
                // Single-parameter arrow function: `string => ...`
                if !prev_is_dot
                    && matches!(
                        tokens.get(idx + 1).map(|t| &t.kind),
                        Some(JsScanTokenKind::Arrow)
                    )
                {
                    bound.insert(ident.clone());
                }
                // Direct assignment (`string = ...`) or global object assignment
                // (`globalThis.string = ...` / `this.string = ...` / `self.string = ...` / `window.string = ...`).
                if matches!(
                    tokens.get(idx + 1).map(|t| &t.kind),
                    Some(JsScanTokenKind::Assign)
                ) {
                    if !prev_is_dot {
                        bound.insert(ident.clone());
                    } else if idx >= 2
                        && let JsScanTokenKind::Ident(recv) = &tokens[idx - 2].kind
                        && matches!(recv.as_str(), "globalThis" | "this" | "self" | "window")
                    {
                        bound.insert(ident.clone());
                    }
                }
            }
            JsScanTokenKind::Punct('(') => {
                if let Some(close) = find_matching_delim(&tokens, idx, '(', ')') {
                    let next_kind = tokens.get(close + 1).map(|t| &t.kind);
                    let is_arrow_params = matches!(next_kind, Some(JsScanTokenKind::Arrow));
                    let is_block_params = matches!(next_kind, Some(JsScanTokenKind::Punct('{')))
                        && !matches!(
                            idx.checked_sub(1).and_then(|pi| tokens.get(pi)).map(|t| &t.kind),
                            Some(JsScanTokenKind::Ident(kw))
                                if matches!(kw.as_str(), "if" | "for" | "while" | "switch" | "with")
                        );
                    if is_arrow_params || is_block_params {
                        collect_param_list_idents(&tokens, idx, close, &mut bound);
                    }
                }
            }
            JsScanTokenKind::Punct('[') => {
                // Sloppy-mode array destructuring assignment `[string] = ...`
                if let Some(close) = find_matching_delim(&tokens, idx, '[', ']')
                    && matches!(
                        tokens.get(close + 1).map(|t| &t.kind),
                        Some(JsScanTokenKind::Assign)
                    )
                {
                    let _ = collect_binding_pattern_idents(&tokens, idx, close + 1, &mut bound);
                }
            }
            JsScanTokenKind::Punct('{') => {
                // Sloppy-mode object destructuring assignment `({ string } = ...)`
                if let Some(close) = find_matching_delim(&tokens, idx, '{', '}')
                    && matches!(
                        tokens.get(close + 1).map(|t| &t.kind),
                        Some(JsScanTokenKind::Assign)
                    )
                {
                    let _ = collect_binding_pattern_idents(&tokens, idx, close + 1, &mut bound);
                }
            }
            JsScanTokenKind::Arrow
            | JsScanTokenKind::Assign
            | JsScanTokenKind::OtherOp
            | JsScanTokenKind::Literal
            | JsScanTokenKind::Punct(_) => {}
        }
    }
    Some(bound)
}

/// Returns true when `ident_start` is directly preceded by the `new` keyword (with whitespace and
/// NOT a property chain like `new obj.Set` or `obj.new Set`).
fn is_directly_preceded_by_new_keyword(chars: &[char], ident_start: usize) -> bool {
    let mut p = ident_start;
    while p > 0 && chars[p - 1].is_ascii_whitespace() {
        p -= 1;
    }
    if p == ident_start || p < 3 {
        return false;
    }
    if chars[p - 3..p] != ['n', 'e', 'w'] {
        return false;
    }
    let kw_start = p - 3;
    if kw_start > 0 {
        let before = chars[kw_start - 1];
        if before.is_ascii_alphanumeric() || before == '_' || before == '$' {
            return false;
        }
        let mut b = kw_start;
        while b > 0 && chars[b - 1].is_ascii_whitespace() {
            b -= 1;
        }
        if b > 0 && chars[b - 1] == '.' {
            return false;
        }
    }
    true
}

fn match_single_builtin_ts_type_arg(chars: &[char], lt_idx: usize) -> Option<(String, usize)> {
    let mut j = lt_idx + 1;
    while j < chars.len() && chars[j].is_ascii_whitespace() {
        j += 1;
    }
    let kw_start = j;
    while j < chars.len()
        && (chars[j].is_ascii_alphanumeric() || chars[j] == '_' || chars[j] == '$')
    {
        j += 1;
    }
    if j == kw_start {
        return None;
    }
    let type_kw: String = chars[kw_start..j].iter().collect();
    if !matches!(
        type_kw.as_str(),
        "string"
            | "number"
            | "boolean"
            | "any"
            | "unknown"
            | "never"
            | "void"
            | "object"
            | "bigint"
            | "symbol"
    ) {
        return None;
    }
    while j < chars.len() && chars[j].is_ascii_whitespace() {
        j += 1;
    }
    if chars.get(j) != Some(&'>') {
        return None;
    }
    let after_gt = j + 1;
    let mut paren_idx = after_gt;
    while paren_idx < chars.len() && matches!(chars[paren_idx], ' ' | '\t') {
        paren_idx += 1;
    }
    if chars.get(paren_idx) != Some(&'(') {
        return None;
    }
    Some((type_kw, after_gt))
}

/// Statically strips `<KnownTsTypeKeyword>` ONLY on `new <BuiltinConstructor><KnownTsTypeKeyword>(...)`
/// where `<BuiltinConstructor>` is strictly `Set | Map | WeakSet | WeakMap | Promise | Array`,
/// `<KnownTsTypeKeyword>` is a single built-in TS type keyword, and neither the constructor nor
/// the type keyword is bound anywhere in `src`. Leaves all arbitrary function calls (`f<string>(0)`),
/// shadowed bindings (`const string = 1; new Set<string>(["a"])`), comparisons, and regex literals
/// 100% untouched.
fn strip_unbound_builtin_new_generics(src: &str) -> String {
    if !src.contains('<') || !src.contains("new") {
        return src.to_string();
    }
    let Some(bound_idents) = collect_js_bound_identifiers(src) else {
        return src.to_string();
    };
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut stack = vec![TsLexState::Code {
        template_expr_braces: 0,
    }];

    while i < chars.len() {
        if step_lex_stack(&chars, &mut i, &mut out, &mut stack) {
            continue;
        }
        if is_in_code_mode(&stack)
            && chars[i] == '<'
            && let Some(ident_start) = callable_identifier_start(&chars, i)
            && is_directly_preceded_by_new_keyword(&chars, ident_start)
        {
            let ctor: String = chars[ident_start..i].iter().collect();
            if matches!(
                ctor.as_str(),
                "Set" | "Map" | "WeakSet" | "WeakMap" | "Promise" | "Array"
            ) && !bound_idents.contains(ctor.as_str())
                && let Some((type_kw, after_gt)) = match_single_builtin_ts_type_arg(&chars, i)
                && !bound_idents.contains(type_kw.as_str())
            {
                i = after_gt;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Strips unambiguous TypeScript generic type arguments on constructor and call expressions such as
/// `new Map<string, any>()`, `new Set<string>(["x"])`, `new Map<string, Record<string, unknown>>()`,
/// and `Array<string>()` outside strings, template literals, comments, and JS regex literals,
/// without corrupting valid JavaScript comparisons (`x<y>(z)`, `a < b && c > d`, `1 << 2`, `8 >> 1`)
/// or regex literals (`/a<b>(c)/`).
fn strip_ts_call_generics_outside_strings(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut stack = vec![TsLexState::Code {
        template_expr_braces: 0,
    }];

    while i < chars.len() {
        if step_lex_stack(&chars, &mut i, &mut out, &mut stack) {
            continue;
        }
        if is_in_code_mode(&stack)
            && chars[i] == '<'
            && let Some(ident_start) = callable_identifier_start(&chars, i)
        {
            let is_new_ctor = is_preceded_by_new_keyword(&chars, ident_start);
            if let Some(after_close_gt) = match_ts_call_generic_args(&chars, i, is_new_ctor) {
                i = after_close_gt;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn callable_identifier_start(chars: &[char], lt_idx: usize) -> Option<usize> {
    if lt_idx == 0 {
        return None;
    }
    let prev = chars[lt_idx - 1];
    if !(prev.is_ascii_alphanumeric() || prev == '_' || prev == '$') {
        return None;
    }
    let mut start = lt_idx - 1;
    while start > 0
        && (chars[start - 1].is_ascii_alphanumeric()
            || chars[start - 1] == '_'
            || chars[start - 1] == '$')
    {
        start -= 1;
    }
    let first = chars[start];
    // Reject numeric literals (e.g. `1<2`).
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return None;
    }
    let ident: String = chars[start..lt_idx].iter().collect();
    if matches!(
        ident.as_str(),
        "return"
            | "case"
            | "throw"
            | "typeof"
            | "void"
            | "delete"
            | "in"
            | "of"
            | "instanceof"
            | "new"
            | "await"
            | "yield"
            | "else"
            | "do"
    ) {
        return None;
    }
    Some(start)
}

/// Returns true when the callable identifier chain ending at `ident_start` (e.g. `Map` or
/// `globalThis.Map`) is directly preceded by the `new` keyword.
fn is_preceded_by_new_keyword(chars: &[char], mut cursor: usize) -> bool {
    // Walk backwards across dotted property chains such as `new globalThis.Map<string, any>()`.
    loop {
        let mut p = cursor;
        while p > 0 && chars[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        if p > 0 && chars[p - 1] == '.' {
            p -= 1;
            while p > 0 && chars[p - 1].is_ascii_whitespace() {
                p -= 1;
            }
            if p == 0
                || !(chars[p - 1].is_ascii_alphanumeric()
                    || chars[p - 1] == '_'
                    || chars[p - 1] == '$')
            {
                return false;
            }
            while p > 0
                && (chars[p - 1].is_ascii_alphanumeric()
                    || chars[p - 1] == '_'
                    || chars[p - 1] == '$')
            {
                p -= 1;
            }
            cursor = p;
            continue;
        }
        cursor = p;
        break;
    }
    if cursor < 3 {
        return false;
    }
    if chars[cursor - 3..cursor] != ['n', 'e', 'w'] {
        return false;
    }
    let kw_start = cursor - 3;
    if kw_start > 0 {
        let before = chars[kw_start - 1];
        if before.is_ascii_alphanumeric() || before == '_' || before == '$' {
            return false;
        }
        // Reject `obj.new Foo<T>()`
        let mut b = kw_start;
        while b > 0 && chars[b - 1].is_ascii_whitespace() {
            b -= 1;
        }
        if b > 0 && chars[b - 1] == '.' {
            return false;
        }
    }
    true
}

fn match_ts_call_generic_args(
    chars: &[char],
    lt_idx: usize,
    is_new_constructor: bool,
) -> Option<usize> {
    let mut j = lt_idx + 1;
    while j < chars.len() && chars[j].is_ascii_whitespace() {
        j += 1;
    }
    let first = *chars.get(j)?;
    // Type argument lists begin with a type identifier, grouping/tuple/object/literal token.
    if !(first.is_ascii_alphabetic()
        || matches!(first, '_' | '$' | '(' | '{' | '[' | '\'' | '"' | '`'))
    {
        return None;
    }

    let mut angle: usize = 1;
    let mut paren: usize = 0;
    let mut bracket: usize = 0;
    let mut brace: usize = 0;
    let mut in_quote: Option<char> = None;

    while j < chars.len() {
        let ch = chars[j];
        if let Some(q) = in_quote {
            if ch == '\\' && j + 1 < chars.len() {
                j += 2;
                continue;
            }
            if ch == q {
                in_quote = None;
            }
            j += 1;
            continue;
        }
        match ch {
            '\'' | '"' | '`' => in_quote = Some(ch),
            '<' => {
                if chars.get(j + 1) == Some(&'=') {
                    return None;
                }
                angle += 1;
            }
            '>' => {
                if j > lt_idx + 1 && chars[j - 1] == '=' {
                    // `=>` inside function type argument such as `(x: number) => boolean`
                } else {
                    if chars.get(j + 1) == Some(&'=') {
                        return None;
                    }
                    angle -= 1;
                    if angle == 0 {
                        if paren != 0 || bracket != 0 || brace != 0 {
                            return None;
                        }
                        let mut after = j + 1;
                        while after < chars.len() && matches!(chars[after], ' ' | '\t') {
                            after += 1;
                        }
                        if chars.get(after) == Some(&'(')
                            && (is_new_constructor
                                || is_unambiguous_ts_type_arg_list(&chars[lt_idx + 1..j]))
                        {
                            return Some(j + 1);
                        }
                        return None;
                    }
                }
            }
            '(' => paren += 1,
            ')' => {
                if paren == 0 {
                    return None;
                }
                paren -= 1;
            }
            '[' => bracket += 1,
            ']' => {
                if bracket == 0 {
                    return None;
                }
                bracket -= 1;
            }
            '{' => brace += 1,
            '}' => {
                if brace == 0 {
                    return None;
                }
                brace -= 1;
            }
            '&' if chars.get(j + 1) == Some(&'&') => return None,
            '|' if chars.get(j + 1) == Some(&'|') => return None,
            '=' => {
                if chars.get(j + 1) != Some(&'>') {
                    return None;
                }
            }
            ';' if brace == 0 => return None,
            '+' | '*' | '/' | '%' | '~' | '^' | '!' => return None,
            _ => {}
        }
        j += 1;
    }
    None
}

/// Returns true ONLY when the slice inside `<...>` contains unambiguous TypeScript type syntax
/// (top-level `,`, `[]`, `{...}`, `|`, `&`, `=>`, `:`, nested `<...>`, or a built-in TS type
/// keyword) so valid JS relational expressions like `x<y>(z)` are NEVER stripped.
fn is_unambiguous_ts_type_arg_list(inner: &[char]) -> bool {
    let mut k = 0;
    let mut angle: usize = 0;
    let mut paren: usize = 0;
    let mut bracket: usize = 0;
    let mut brace: usize = 0;
    let mut in_quote: Option<char> = None;

    while k < inner.len() {
        let ch = inner[k];
        if let Some(q) = in_quote {
            if ch == '\\' && k + 1 < inner.len() {
                k += 2;
                continue;
            }
            if ch == q {
                in_quote = None;
            }
            k += 1;
            continue;
        }
        match ch {
            '\'' | '"' | '`' => in_quote = Some(ch),
            ',' if angle == 0 && paren == 0 && bracket == 0 && brace == 0 => return true,
            '[' if inner.get(k + 1) == Some(&']') => return true,
            '{' | '|' | '&' | ':' | '<' => return true,
            '=' if inner.get(k + 1) == Some(&'>') => return true,
            '>' => angle = angle.saturating_sub(1),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            '}' => brace = brace.saturating_sub(1),
            c if c.is_ascii_alphabetic() || c == '_' || c == '$' => {
                let start = k;
                while k < inner.len()
                    && (inner[k].is_ascii_alphanumeric() || inner[k] == '_' || inner[k] == '$')
                {
                    k += 1;
                }
                let ident: String = inner[start..k].iter().collect();
                if matches!(
                    ident.as_str(),
                    "string"
                        | "number"
                        | "boolean"
                        | "any"
                        | "unknown"
                        | "void"
                        | "never"
                        | "object"
                        | "bigint"
                        | "symbol"
                        | "Record"
                        | "Partial"
                        | "Readonly"
                        | "Pick"
                        | "Omit"
                        | "Map"
                        | "Set"
                        | "Array"
                        | "Promise"
                ) {
                    return true;
                }
                continue;
            }
            _ => {}
        }
        k += 1;
    }
    false
}

fn wrap_async_harness(script: &str) -> String {
    let body = auto_return_trailing_expression(script);
    format!(
        "var __as_res = undefined;\n\
         var __as_err = undefined;\n\
         var __as_rejected = false;\n\
         (async () => {{\n{body}\n}})().then(\n\
           function(v) {{ __as_res = v; }},\n\
           function(e) {{ __as_rejected = true; __as_err = e; }}\n\
         );\n"
    )
}

fn auto_return_trailing_expression(script: &str) -> String {
    if has_top_level_return(script) {
        return script.to_string();
    }
    let trimmed = script.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let split_idx = find_last_top_level_statement_start(trimmed);
    let (prefix, last_raw) = trimmed.split_at(split_idx);
    let last = last_raw.trim().trim_end_matches(';').trim();
    if last.is_empty() || is_non_expression_statement(last) {
        return trimmed.to_string();
    }
    if prefix.trim().is_empty() {
        format!("return ({last});")
    } else {
        format!("{prefix}\nreturn ({last});")
    }
}

fn is_non_expression_statement(stmt: &str) -> bool {
    [
        "const ",
        "let ",
        "var ",
        "for ",
        "for(",
        "while ",
        "while(",
        "do ",
        "do{",
        "if ",
        "if(",
        "switch ",
        "switch(",
        "try ",
        "try{",
        "throw ",
        "function ",
        "async function ",
        "class ",
        "//",
        "/*",
    ]
    .iter()
    .any(|kw| stmt.starts_with(kw))
}

fn has_top_level_return(script: &str) -> bool {
    let chars: Vec<char> = script.chars().collect();
    let mut i = 0;
    let mut fn_brace_depth: usize = 0;
    let mut brace_stack: Vec<bool> = Vec::new();
    let mut pending_fn_brace = false;
    let mut in_str: Option<char> = None;

    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = in_str {
            if ch == '\\' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if matches!(ch, '"' | '\'' | '`') {
            in_str = Some(ch);
            i += 1;
            continue;
        }
        if ch == '=' && chars.get(i + 1) == Some(&'>') {
            pending_fn_brace = true;
            i += 2;
            continue;
        }
        if is_word_at(&chars, i, "function") {
            pending_fn_brace = true;
            i += "function".len();
            continue;
        }
        if ch == '{' {
            let is_fn = pending_fn_brace;
            pending_fn_brace = false;
            if is_fn {
                fn_brace_depth += 1;
            }
            brace_stack.push(is_fn);
            i += 1;
            continue;
        }
        if ch == '}' {
            if let Some(was_fn) = brace_stack.pop()
                && was_fn
            {
                fn_brace_depth = fn_brace_depth.saturating_sub(1);
            }
            i += 1;
            continue;
        }
        if ch == ';' || ch == '\n' {
            pending_fn_brace = false;
        }
        if fn_brace_depth == 0 && is_word_at(&chars, i, "return") {
            return true;
        }
        i += 1;
    }
    false
}

fn is_word_at(chars: &[char], idx: usize, word: &str) -> bool {
    let prev_ok = idx == 0 || !(chars[idx - 1].is_ascii_alphanumeric() || chars[idx - 1] == '_');
    if !prev_ok || !src_slice_starts_with(chars, idx, word) {
        return false;
    }
    let end = idx + word.len();
    end >= chars.len() || !(chars[end].is_ascii_alphanumeric() || chars[end] == '_')
}

fn find_last_top_level_statement_start(script: &str) -> usize {
    let mut paren: usize = 0;
    let mut bracket: usize = 0;
    let mut brace: usize = 0;
    let mut in_str: Option<char> = None;
    let mut prev_backslash = false;
    let mut seps: Vec<usize> = Vec::new();

    let mut iter = script.char_indices().peekable();
    while let Some((byte_idx, ch)) = iter.next() {
        if let Some(q) = in_str {
            if prev_backslash {
                prev_backslash = false;
            } else if ch == '\\' {
                prev_backslash = true;
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        if ch == '/' && iter.peek().map(|(_, c)| *c) == Some('/') {
            for (_, c2) in iter.by_ref() {
                if c2 == '\n' {
                    if paren == 0 && bracket == 0 && brace == 0 {
                        seps.push(byte_idx);
                    }
                    break;
                }
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => in_str = Some(ch),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            ';' | '\n' if paren == 0 && bracket == 0 && brace == 0 => {
                seps.push(byte_idx + ch.len_utf8());
            }
            _ => {}
        }
    }

    for &pos in seps.iter().rev() {
        let tail = script[pos..].trim();
        if !tail.is_empty() && !tail.starts_with("//") {
            return pos;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn temp_runtime() -> (TempDir, AppRuntime) {
        let tmp = TempDir::new().expect("tempdir");
        let repo = tmp.path().join("repo");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        std::fs::write(
            repo.join("src_auth.ts"),
            "export function verifyToken() {}\n",
        )
        .expect("write file");
        // Safety: single-threaded unit test setup uses explicit home override via config open_with_home
        let fc_home = fc_core::FireclickHome::from_path(home);
        let mut cfg =
            fc_core::ResolvedConfig::load_for_home(&repo, &fc_home, &|_| None).expect("cfg");
        cfg.layers = vec![Layer::Knowledge, Layer::Tasks, Layer::Workflow];
        let store = KnowledgeStore::open(&cfg.workspace.store_db_path).expect("store");
        let sessions = SessionArchive::open(&cfg.workspace.sessions_db_path).expect("sessions");
        let rt = AppRuntime {
            home: fc_home,
            config: cfg,
            store,
            sessions,
            embed_warning: None,
            defer_projection_sync: false,
            in_transaction: false,
            suppress_global_memory: false,
            skill_catalog_cache: std::sync::Mutex::new(None),
        };
        (tmp, rt)
    }

    #[test]
    fn executes_typescript_queries_loops_and_returns_compact_digest() {
        let (_tmp, mut rt) = temp_runtime();
        let out = execute_code_mode(
            &mut rt,
            r#"
            interface Summary { entries: number; readyIds: string[] }
            const r1: any = await fc.kb.record({
              id: "fact-auth-hmac",
              kind: "fact",
              title: "Auth tokens use HMAC-SHA256",
              body: "Tokens verified in src_auth.ts",
              anchors: ["file:src_auth.ts"]
            } as const);
            for (const id of ["task-a", "task-b"]) {
              fc.tasks.upsert({
                id,
                title: `Implement ${id}`,
                done_when: "node --test",
                uses: [r1.entry.id]
              });
            }
            console.log("seeded tasks");
            const st: Summary = {
              entries: fc.kb.query("HMAC").count,
              readyIds: fc.status().ready.map(t => t.id)
            };
            st
            "#,
        )
        .expect("code mode execution succeeds");

        assert_eq!(out["ok"], json!(true));
        assert_eq!(out["result"]["entries"], json!(1));
        assert_eq!(out["result"]["readyIds"], json!(["task-a", "task-b"]));
        assert_eq!(out["logs"], json!(["seeded tasks"]));
    }

    #[test]
    fn rolls_back_entire_sqlite_savepoint_when_late_step_fails_gate() {
        let (_tmp, mut rt) = temp_runtime();
        let err = execute_code_mode(
            &mut rt,
            r#"
            fc.kb.record({
              id: "fact-should-rollback",
              kind: "fact",
              title: "Transient fact",
              body: "Must not persist when later task gate throws"
            });
            const dec = fc.decisions.open({
              id: "dec-blocker",
              title: "Choose cipher"
            });
            fc.tasks.upsert({
              id: "task-gated",
              title: "Blocked task",
              done_when: "cargo test",
              requires: ["dec-blocker"]
            });
            // Attempting to start a task blocked on an open human decision MUST throw & roll back everything!
            fc.tasks.start("task-gated", { owner: "worker" });
            return { ok: true };
            "#,
        )
        .expect_err("must fail on blocked task start gate");

        assert!(
            err.to_string().contains("rolled back SAVEPOINT"),
            "err: {err}"
        );
        assert!(
            err.to_string().contains("dec-blocker"),
            "must fail specifically on open decision gate, got: {err}"
        );
        assert!(
            rt.store
                .get_entry("fact-should-rollback")
                .expect("get_entry")
                .is_none(),
            "fact recorded before throwing gate must roll back atomically"
        );
        assert!(
            rt.store.get_task("task-gated").expect("get_task").is_none(),
            "task created before throwing gate must roll back atomically"
        );
    }

    #[test]
    fn terminates_runaway_loops_and_exposes_zero_fs_or_process_globals() {
        let (_tmp, mut rt) = temp_runtime();
        let globals_check = execute_code_mode(
            &mut rt,
            "({ hasFs: typeof fs, hasProcess: typeof process, hasFetch: typeof fetch, hasRequire: typeof require })",
        )
        .expect("globals check");
        assert_eq!(
            globals_check["result"],
            json!({
                "hasFs": "undefined",
                "hasProcess": "undefined",
                "hasFetch": "undefined",
                "hasRequire": "undefined"
            })
        );

        let loop_err = execute_code_mode(&mut rt, "while (true) {}")
            .expect_err("infinite loop must hit RuntimeLimits");
        assert!(loop_err.to_string().contains("rolled back SAVEPOINT"));

        // Verify `(d as any).status` and `.map((t: any, idx?: number): string => ...)` TS stripping!
        let ts_expr = execute_code_mode(
            &mut rt,
            r#"
            const items = [{ id: "a", status: "open" }];
            return items.map((d: any, i?: number): string => `${(d as any).id}:${(d as Record<string, string>).status}:${i}`);
            "#,
        )
        .expect("ts casts and arrow param types must execute cleanly");
        assert_eq!(ts_expr["result"], json!(["a:open:0"]));
    }

    #[test]
    fn rlm_decide_evaluates_noul_choice_and_score_questions_in_sandbox() {
        let (_tmp, mut rt) = temp_runtime();
        let out = execute_code_mode(
            &mut rt,
            r#"
            const r1 = fc.rlm.decide("Server listens on 0.0.0.0:8080 wildcard interface.", {
                wildcard: "Does this bind a wildcard 0.0.0.0 address?",
                bind_kind: {
                    type: "choice",
                    instructions: "Bind type?",
                    criteria: { loopback: "127.0.0.1 loopback", wildcard: "0.0.0.0 wildcard" }
                },
                risk: {
                    type: "score",
                    instructions: "Exposure risk",
                    criteria: ["None", "Moderate", "High"]
                }
            });
            const r2 = fc.classify("127.0.0.1 loopback", { ok: "Is this loopback?" });
            return { r1, r2 };
            "#,
        )
        .expect("fc.rlm.decide and fc.classify should succeed");
        let res = &out["result"]["r1"];
        assert_eq!(res["answers"]["wildcard"]["type"], "noul");
        assert!(res["answers"]["wildcard"]["prob"].is_f64());
        assert_eq!(res["answers"]["bind_kind"]["type"], "choice");
        assert!(res["answers"]["bind_kind"]["selected"].is_string());
        assert_eq!(res["answers"]["risk"]["type"], "score");
        assert!(res["answers"]["risk"]["label"].is_string());
        assert!(res["stats"]["provider"].is_string());
        assert_eq!(out["result"]["r2"]["answers"]["ok"]["type"], "noul");
    }

    #[test]
    fn mcp_parallel_fans_out_deterministically_and_enforces_taint_and_effect_barriers() {
        let (_tmp, mut rt) = temp_runtime();
        let repo = rt.config.workspace.workspace_root.clone();
        std::fs::create_dir_all(repo.join(".fireclick")).expect("mkdir .fireclick");

        // Lightweight mock stdio MCP server using node (available in workspace test env).
        let mock_srv = repo.join("mock_mcp.mjs");
        std::fs::write(
            &mock_srv,
            r#"
import readline from "node:readline";
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: "2024-11-05", capabilities: {} } }) + "\n");
  } else if (msg.method === "tools/call") {
    const tool = msg.params?.name;
    const val = msg.params?.arguments?.v ?? 0;
    if (tool === "get_fail") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: "boom" } }) + "\n");
    } else {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { structuredContent: { tool, doubled: val * 2 } } }) + "\n");
    }
  }
});
"#,
        )
        .expect("write mock mcp");

        std::fs::write(
            repo.join(".fireclick/mcps.json"),
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "alpha": { "command": "node", "args": [mock_srv.to_string_lossy()] },
                    "beta":  { "command": "node", "args": [mock_srv.to_string_lossy()] }
                }
            }))
            .expect("json"),
        )
        .expect("write mcps.json");

        let out = execute_code_mode(
            &mut rt,
            r#"
            const batch = fc.mcp.parallel([
                { server: "alpha", tool: "get_item", args: { v: 3 } },
                { server: "beta", tool: "get_item", args: { v: 7 } },
                { server: "alpha", tool: "get_fail", args: { v: 1 } },
                { server: "alpha", tool: "mutate_once", args: { v: 5 } }
            ], { max_concurrency: 4 });

            let dupBlocked = false;
            try {
                fc.mcp.parallel([
                    { server: "alpha", tool: "mutate_once", args: { v: 5 } }
                ]);
            } catch (e) {
                dupBlocked = String(e).includes("[fc_effect_barrier]");
            }

            let taintBlocked = false;
            try {
                fc.mcp.parallel([
                    { server: "alpha", tool: "get_secret", args: { v: 1 }, opts: { restricted: true } },
                    { server: "beta", tool: "get_item", args: { v: 2 } }
                ]);
            } catch (e) {
                taintBlocked = String(e).includes("[fc_restricted_egress]");
            }

            return { batch, dupBlocked, taintBlocked };
            "#,
        )
        .expect("mcp.parallel script should succeed");

        let res = &out["result"];
        let batch = res["batch"].as_array().expect("batch array");
        assert_eq!(batch.len(), 4);
        assert_eq!(batch[0]["index"], json!(0));
        assert_eq!(batch[0]["ok"], json!(true));
        assert_eq!(batch[0]["result"]["doubled"], json!(6));
        assert_eq!(batch[1]["index"], json!(1));
        assert_eq!(batch[1]["ok"], json!(true));
        assert_eq!(batch[1]["result"]["doubled"], json!(14));
        assert_eq!(batch[2]["index"], json!(2));
        assert_eq!(batch[2]["ok"], json!(false));
        assert!(batch[2]["error"].as_str().unwrap_or("").contains("boom"));
        assert_eq!(batch[3]["index"], json!(3));
        assert_eq!(batch[3]["ok"], json!(true));
        assert_eq!(batch[3]["result"]["doubled"], json!(10));
        assert_eq!(res["dupBlocked"], json!(true));
        assert_eq!(res["taintBlocked"], json!(true));
    }

    #[test]
    fn tristate_unknown_effect_ledger_and_cas_lease_fencing_block_stale_replays() {
        let (_tmp, mut rt) = temp_runtime();
        let repo = rt.config.workspace.workspace_root.clone();
        std::fs::create_dir_all(repo.join(".fireclick")).expect("mkdir .fireclick");

        // Mock MCP server that simulates a mid-flight crash (exits cleanly without replying)
        // on `crash_midflight`, a clean JSON-RPC refusal on `reject_clean`, and success otherwise.
        let mock_srv = repo.join("mock_crash_mcp.mjs");
        std::fs::write(
            &mock_srv,
            r#"
import readline from "node:readline";
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: "2024-11-05", capabilities: {} } }) + "\n");
  } else if (msg.method === "tools/call") {
    const tool = msg.params?.name;
    if (tool === "crash_midflight") {
      process.exit(1);
    } else if (tool === "reject_clean") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32602, message: "invalid params" } }) + "\n");
    } else {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { structuredContent: { applied: true, tool } } }) + "\n");
    }
  }
});
"#,
        )
        .expect("write mock crash mcp");

        std::fs::write(
            repo.join(".fireclick/mcps.json"),
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "billing": { "command": "node", "args": [mock_srv.to_string_lossy()] }
                }
            }))
            .expect("json"),
        )
        .expect("write mcps.json");

        // Pre-seed a stale `pending` intent from a dead PID to verify automatic Pending -> Unknown recovery.
        let ledger_path = rt
            .config
            .workspace
            .store_dir
            .join("external-effects-ledger.json");
        std::fs::create_dir_all(&rt.config.workspace.store_dir).expect("mkdir store");
        std::fs::write(
            &ledger_path,
            serde_json::to_string_pretty(&json!({
                "op-crashed-prior": {
                    "operation_id": "op-crashed-prior",
                    "server": "billing",
                    "tool": "charge_card",
                    "outcome": "pending",
                    "pid": 999_999_999_u32,
                    "verified_readback": false,
                    "started_at": "2026-01-01T00:00:00Z",
                    "updated_at": "2026-01-01T00:00:00Z"
                }
            }))
            .expect("json"),
        )
        .expect("write crashed ledger");

        let out = execute_code_mode(
            &mut rt,
            r#"
            // 1. Crashed prior PID pending intent auto-recovers to outcome='unknown' and blocks blind replay.
            const recovered = fc.mcp.effects();
            const priorOutcome = recovered["op-crashed-prior"]?.outcome;

            let crashedPriorBlocked = false;
            try {
                fc.mcp.call("billing", "charge_card", { amt: 10 }, { operation_id: "op-crashed-prior" });
            } catch (e) {
                crashedPriorBlocked = String(e).includes("prior_outcome=unknown");
            }

            // 2. Live mid-flight crash leaves outcome='unknown' and blocks blind replay until reconciled.
            let crashCaught = false;
            try {
                fc.mcp.call("billing", "crash_midflight", { amt: 50 }, { operation_id: "op-live-crash" });
            } catch (_e) {
                crashCaught = true;
            }
            const afterCrashOutcome = fc.mcp.effects()["op-live-crash"]?.outcome;

            let unknownReplayBlocked = false;
            try {
                fc.mcp.call("billing", "crash_midflight", { amt: 50 }, { operation_id: "op-live-crash" });
            } catch (e) {
                unknownReplayBlocked = String(e).includes("prior_outcome=unknown");
            }

            // Reconciling unknown -> failed allows clean retry; reconciling -> committed stays blocked.
            const recFailed = fc.mcp.reconcile("op-live-crash", "failed", "verified absent via readback");
            const retried = fc.mcp.call("billing", "charge_card", { amt: 50 }, { operation_id: "op-live-crash" });
            const afterRetryOutcome = fc.mcp.effects()["op-live-crash"]?.outcome;

            // Clean JSON-RPC refusal records outcome='failed' (does NOT block retry).
            let cleanErrCaught = false;
            try {
                fc.mcp.call("billing", "reject_clean", { bad: true }, { operation_id: "op-clean-fail" });
            } catch (_e) {
                cleanErrCaught = true;
            }
            const cleanFailOutcome = fc.mcp.effects()["op-clean-fail"]?.outcome;
            const retryAfterCleanFail = fc.mcp.call("billing", "charge_card", { bad: false }, { operation_id: "op-clean-fail" });

            // 3. (writer, lease_epoch, op_seq) CAS fencing + takeover epoch bump.
            const l1 = fc.leases.acquire({ task_id: "task-fence", owner: "worker-a", paths: ["src/pay.rs"], ttl_secs: 600 });
            const f1 = fc.leases.fence({ lease_id: l1.lease_id, writer: "worker-a", lease_epoch: l1.generation, op_seq: 1 });

            let replaySeqBlocked = false;
            try {
                fc.leases.fence({ lease_id: l1.lease_id, writer: "worker-a", lease_epoch: l1.generation, op_seq: 1 });
            } catch (e) {
                replaySeqBlocked = String(e).includes("non-monotonic op_seq");
            }

            let wrongWriterBlocked = false;
            try {
                fc.leases.fence({ lease_id: l1.lease_id, writer: "worker-b", lease_epoch: l1.generation, op_seq: 2 });
            } catch (e) {
                wrongWriterBlocked = String(e).includes("writer mismatch");
            }

            // Ownership takeover increments lease_epoch and resets last_op_seq to 0; stale epoch-1 writer is fenced out.
            const l2 = fc.leases.acquire({ task_id: "task-fence", owner: "worker-b", paths: ["src/pay.rs"], ttl_secs: 600 });
            let staleEpochBlocked = false;
            try {
                fc.mcp.call("billing", "charge_card", { amt: 99 }, {
                    operation_id: "op-stale-fenced",
                    fence: { lease_id: l1.lease_id, writer: "worker-a", lease_epoch: l1.generation, op_seq: 2 }
                });
            } catch (e) {
                staleEpochBlocked = String(e).includes("stale lease_epoch");
            }
            const f2 = fc.leases.fence({ lease_id: l2.lease_id, writer: "worker-b", lease_epoch: l2.generation, op_seq: 1 });

            return {
                priorOutcome,
                crashedPriorBlocked,
                crashCaught,
                afterCrashOutcome,
                unknownReplayBlocked,
                recFailedOutcome: recFailed.outcome,
                retried,
                afterRetryOutcome,
                cleanErrCaught,
                cleanFailOutcome,
                retryAfterCleanFail,
                f1Seq: f1.last_op_seq,
                replaySeqBlocked,
                wrongWriterBlocked,
                l2Gen: l2.generation,
                l2Seq: l2.last_op_seq,
                staleEpochBlocked,
                f2Seq: f2.last_op_seq,
                staleEffectAbsent: fc.mcp.effects()["op-stale-fenced"] === undefined
            };
            "#,
        )
        .expect("tristate ledger + CAS fencing script should succeed");

        let r = &out["result"];
        assert_eq!(r["priorOutcome"], json!("unknown"));
        assert_eq!(r["crashedPriorBlocked"], json!(true));
        assert_eq!(r["crashCaught"], json!(true));
        assert_eq!(r["afterCrashOutcome"], json!("unknown"));
        assert_eq!(r["unknownReplayBlocked"], json!(true));
        assert_eq!(r["recFailedOutcome"], json!("failed"));
        assert_eq!(r["retried"]["applied"], json!(true));
        assert_eq!(r["afterRetryOutcome"], json!("committed"));
        assert_eq!(r["cleanErrCaught"], json!(true));
        assert_eq!(r["cleanFailOutcome"], json!("failed"));
        assert_eq!(r["retryAfterCleanFail"]["applied"], json!(true));
        assert_eq!(r["f1Seq"], json!(1));
        assert_eq!(r["replaySeqBlocked"], json!(true));
        assert_eq!(r["wrongWriterBlocked"], json!(true));
        assert_eq!(r["l2Gen"], json!(2));
        assert_eq!(r["l2Seq"], json!(0));
        assert_eq!(r["staleEpochBlocked"], json!(true));
        assert_eq!(r["f2Seq"], json!(1));
        assert_eq!(r["staleEffectAbsent"], json!(true));
    }

    #[test]
    fn all_ready_briefs_compile_typed_output_contracts_and_validate_worker_receipts() {
        let (_tmp, mut rt) = temp_runtime();
        let out = execute_code_mode(
            &mut rt,
            r#"
            fc.tasks.upsert({
                id: "task-build-pay",
                title: "Implement invoice rounding",
                spec: "Round half-even in minor units",
                done_when: "unit tests pass",
                kind: "build",
                claim_paths: ["src/billing/**"]
            });
            fc.tasks.upsert({
                id: "task-research-auth",
                title: "Audit token TTL semantics",
                spec: "Check refresh token skew limits",
                done_when: "findings documented",
                kind: "research",
                claim_paths: ["docs/auth.md"]
            });

            const compiled = fc.tasks.brief("all_ready");
            const buildSlice = compiled.tasks.find((s) => s.task.id === "task-build-pay");
            const researchSlice = compiled.tasks.find((s) => s.task.id === "task-research-auth");

            const badOutOfScope = fc.tasks.validateOutput(buildSlice.output_contract, {
                task_id: "task-build-pay",
                status: "done",
                summary: "Updated rounding",
                files_changed: ["src/other/unrelated.ts"],
                verification_command: "node --test",
                verification_passed: true
            });

            const badFailedVerify = fc.tasks.validateOutput("task-build-pay", {
                task_id: "task-build-pay",
                status: "done",
                summary: "Updated rounding",
                files_changed: ["src/billing/round.ts"],
                verification_command: "node --test",
                verification_passed: false
            });

            const goodBuild = fc.tasks.validateOutput(buildSlice.output_contract, {
                task_id: "task-build-pay",
                status: "done",
                summary: "Implemented integer half-even rounding",
                files_changed: ["src/billing/round.ts"],
                verification_command: "node --test billing.test.ts",
                verification_passed: true
            });

            const badResearch = fc.tasks.validateOutput(researchSlice.output_contract, {
                task_id: "task-research-auth",
                status: "done",
                summary: "Checked TTL",
                findings: [],
                evidence_refs: []
            });

            const goodResearch = fc.tasks.validateOutput(researchSlice.output_contract, {
                task_id: "task-research-auth",
                status: "done",
                summary: "Confirmed 180s skew window",
                findings: ["Refresh tokens allow 180s clock skew"],
                evidence_refs: ["docs/auth.md"]
            });

            return {
                count: compiled.count,
                buildSchema: buildSlice?.output_contract?.schema_version,
                researchSchema: researchSlice?.output_contract?.schema_version,
                badOutOfScope,
                badFailedVerify,
                goodBuild,
                badResearch,
                goodResearch
            };
            "#,
        )
        .expect("output contract brief + validation script should succeed");

        let r = &out["result"];
        assert_eq!(r["count"], json!(2));
        assert_eq!(r["buildSchema"], json!("fc.worker_output.v1"));
        assert_eq!(r["researchSchema"], json!("fc.worker_output.v1"));
        assert_eq!(r["badOutOfScope"]["valid"], json!(false));
        assert!(
            r["badOutOfScope"]["errors"][0]
                .as_str()
                .unwrap_or("")
                .contains("outside owned_paths")
        );
        assert_eq!(r["badFailedVerify"]["valid"], json!(false));
        assert!(
            r["badFailedVerify"]["errors"][0]
                .as_str()
                .unwrap_or("")
                .contains("verification_passed=true")
        );
        assert_eq!(r["goodBuild"]["valid"], json!(true));
        assert_eq!(r["badResearch"]["valid"], json!(false));
        assert_eq!(r["goodResearch"]["valid"], json!(true));
    }

    #[test]
    fn sdk_catalog_and_dts_expose_cross_project_peek_and_projects_list() {
        assert!(CODE_MODE_CORE_DTS.contains("projects: {"));
        assert!(CODE_MODE_CORE_DTS.contains("project?: string"));
        assert!(CODE_MODE_CORE_DTS.contains("scope?: \"project\"|\"user\"|\"all\""));

        let peek_hits: Vec<&str> = SDK_CATALOG
            .iter()
            .filter(|item| {
                let hay = format!(
                    "{} {} {} {}",
                    item.namespace, item.method, item.signature, item.summary
                )
                .to_lowercase();
                hay.contains("peek")
            })
            .map(|item| item.method)
            .collect();
        assert!(
            peek_hits.contains(&"fc.kb.query") && peek_hits.contains(&"fc.projects.list"),
            "expected fc.kb.query and fc.projects.list in peek catalog hits, got {peek_hits:?}"
        );
    }

    #[test]
    fn strips_ts_call_and_constructor_generics_without_corrupting_comparisons() {
        let (_tmp, mut rt) = temp_runtime();

        let map_out = execute_code_mode(
            &mut rt,
            r#"const m = new Map<string, any>(); m.set("a", 1); return m.get("a");"#,
        )
        .expect("Map<string, any>() must execute cleanly");
        assert_eq!(map_out["result"], json!(1));

        let set_cmp_out = execute_code_mode(
            &mut rt,
            r#"const s = new Set<string>(["x"]); return s.has("x") && 1 < 2 && 3 > 2;"#,
        )
        .expect("Set<string>() + comparisons must execute cleanly");
        assert_eq!(set_cmp_out["result"], json!(true));

        let nested_out = execute_code_mode(
            &mut rt,
            r#"
            const nested = new Map<string, Record<string, unknown>>();
            nested.set("k", { ok: true });
            const arr = Array<string>("a", "b");
            const fnMap = new Map<string, (n: number) => boolean>();
            fnMap.set("pos", (n: number): boolean => n > 0);
            const a = 1, b = 2, c = 4, d = 3;
            const cmp = a < b && c > d;
            const cmpTight = (a<b && c>(d));
            const literalStr = "new Map<string, any>()";
            return {
                nested: nested.get("k"),
                arrLen: arr.length,
                fnOk: fnMap.get("pos")(5),
                cmp,
                cmpTight,
                literalStr,
            };
            "#,
        )
        .expect(
            "nested generics, function types, Array<T>(), and comparisons must execute cleanly",
        );
        assert_eq!(nested_out["result"]["nested"], json!({ "ok": true }));
        assert_eq!(nested_out["result"]["arrLen"], json!(2));
        assert_eq!(nested_out["result"]["fnOk"], json!(true));
        assert_eq!(nested_out["result"]["cmp"], json!(true));
        assert_eq!(nested_out["result"]["cmpTight"], json!(true));
        assert_eq!(
            nested_out["result"]["literalStr"],
            json!("new Map<string, any>()")
        );

        // H9 regressions: regex literals, valid JS relational `x<y>(z)`, constructor & nested
        // generics, bitwise shifts, template expressions, and chained division must all preserve
        // exact JavaScript/Node semantics!
        let regex_and_js_out = execute_code_mode(
            &mut rt,
            r#"
            const regexAc = /a<b>(c)/.test("ac");
            const regexAbc = /a<b>(c)/.test("a<b>c");
            const regexEscaped = /a\/b[\/<>]<b>(c)/i.test("a/b/<b>c");
            const regexAfterReturn = (() => { return /a<b>(c)/.test("a<b>c"); })();
            let x = 1, y = 2, z = 0;
            const relCmp = x<y>(z);
            const m = new Map<string, any>();
            m.set("k", 42);
            const s = new Set<string>(["a"]);
            const nested2 = new Map<string, Record<string, unknown>>();
            nested2.set("n", { v: 7 });
            const shl = 1 << 2;
            const shr = 8 >> 1;
            const tpl = `${x < y}:${x<y>(z)}`;
            const divChain = 20 / 5 / 2;
            return {
                regexAc,
                regexAbc,
                regexEscaped,
                regexAfterReturn,
                relCmp,
                mapVal: m.get("k"),
                setHas: s.has("a"),
                nestedVal: nested2.get("n"),
                shl,
                shr,
                tpl,
                divChain,
            };
            "#,
        )
        .expect("regex literals, JS relational x<y>(z), generics, shifts, and templates must execute cleanly");
        assert_eq!(regex_and_js_out["result"]["regexAc"], json!(false));
        assert_eq!(regex_and_js_out["result"]["regexAbc"], json!(true));
        assert_eq!(regex_and_js_out["result"]["regexEscaped"], json!(true));
        assert_eq!(regex_and_js_out["result"]["regexAfterReturn"], json!(true));
        assert_eq!(regex_and_js_out["result"]["relCmp"], json!(true));
        assert_eq!(regex_and_js_out["result"]["mapVal"], json!(42));
        assert_eq!(regex_and_js_out["result"]["setHas"], json!(true));
        assert_eq!(regex_and_js_out["result"]["nestedVal"], json!({ "v": 7 }));
        assert_eq!(regex_and_js_out["result"]["shl"], json!(4));
        assert_eq!(regex_and_js_out["result"]["shr"], json!(4));
        assert_eq!(regex_and_js_out["result"]["tpl"], json!("true:true"));
        assert_eq!(regex_and_js_out["result"]["divChain"], json!(2));
    }

    #[test]
    fn code_mode_kb_get_and_reanchor_work_end_to_end() {
        let (_tmp, mut rt) = temp_runtime();
        std::fs::write(
            rt.config.workspace.workspace_root.join("src_other.ts"),
            "export const x = 2;\n",
        )
        .expect("write src_other.ts");

        let out = execute_code_mode(
            &mut rt,
            r#"
            fc.kb.record({
                id: "fact-code-get",
                kind: "fact",
                title: "Exact lookup target",
                body: "Stored in src_auth.ts",
                anchors: ["file:src_auth.ts"]
            });
            const re = fc.kb.reanchor("fact-code-get", ["file:src_other.ts"]);
            const single = fc.kb.get("fact-code-get");
            const multi = fc.kb.get(["fact-code-get", "missing-entry-id"]);
            return {
                reanchoredPath: re.entry.anchors[0].path,
                singleCount: single.count,
                singleId: single.entries[0].id,
                multiCount: multi.count,
                missing: multi.missing_ids
            };
            "#,
        )
        .expect("fc.kb.get and fc.kb.reanchor must succeed");
        assert_eq!(out["result"]["reanchoredPath"], json!("src_other.ts"));
        assert_eq!(out["result"]["singleCount"], json!(1));
        assert_eq!(out["result"]["singleId"], json!("fact-code-get"));
        assert_eq!(out["result"]["multiCount"], json!(1));
        assert_eq!(out["result"]["missing"], json!(["missing-entry-id"]));
    }

    #[test]
    fn h10_parse_first_preserves_valid_js_semantics_identically_to_node_while_supporting_ts_generics()
     {
        let (_tmp, mut rt) = temp_runtime();

        // Differential JS cases that MUST NOT have `<...>` stripped:
        let arr_cmp = execute_code_mode(
            &mut rt,
            "const x=()=>false,y=2,a=4,b=3; return [x<y,a>(b)];",
        )
        .expect("[x<y,a>(b)] must execute identically to Node");
        assert_eq!(arr_cmp["result"], json!([false, true]));

        let num_cmp = execute_code_mode(
            &mut rt,
            "const x=()=>true,number=2,z=0; return x<number>(z);",
        )
        .expect("x<number>(z) must execute identically to Node");
        assert_eq!(num_cmp["result"], json!(false));

        let regex_lit = execute_code_mode(&mut rt, r#"return /a<b>(c)/.test("ac");"#)
            .expect("/a<b>(c)/.test must execute identically to Node");
        assert_eq!(regex_lit["result"], json!(false));

        // Verify `prepare_user_script` itself preserves valid JS verbatim (zero `<...>` stripping).
        let raw_arr_cmp = "const x=()=>false,y=2,a=4,b=3; return [x<y,a>(b)];";
        assert_eq!(prepare_user_script(raw_arr_cmp), raw_arr_cmp);
        let raw_num_cmp = "const x=()=>true,number=2,z=0; return x<number>(z);";
        assert_eq!(prepare_user_script(raw_num_cmp), raw_num_cmp);

        // TypeScript generic constructors MUST continue working seamlessly:
        let ts_map = execute_code_mode(
            &mut rt,
            r#"const m = new Map<string, any>(); m.set("k", 42); return m.get("k");"#,
        )
        .expect("new Map<string, any>() must execute cleanly");
        assert_eq!(ts_map["result"], json!(42));

        let ts_set = execute_code_mode(
            &mut rt,
            r#"const s = new Set<string>(["a"]); return s.has("a");"#,
        )
        .expect("new Set<string>() must execute cleanly");
        assert_eq!(ts_set["result"], json!(true));

        let ts_nested_map = execute_code_mode(
            &mut rt,
            "const m2 = new Map<string, Record<string, unknown>>(); return m2.size;",
        )
        .expect("new Map<string, Record<string, unknown>>() must execute cleanly");
        assert_eq!(ts_nested_map["result"], json!(0));

        // Savepoint atomicity: if a script writes to SQLite BEFORE hitting `new Set<string>()`,
        // rolling back attempt 1 before retrying stripped attempt 2 must leave exactly 1 entry!
        let ts_set_after_write = execute_code_mode(
            &mut rt,
            r#"
            fc.kb.record({ kind: "fact", title: "Savepoint retry atomicity", body: "Must not duplicate on TS generic retry." });
            const s = new Set<string>(["ok"]);
            return s.has("ok");
            "#,
        )
        .expect("TS generic retry after SQLite write must stay atomic");
        assert_eq!(ts_set_after_write["result"], json!(true));
        let active = rt.store.list_active_entries().expect("list active");
        assert_eq!(
            active
                .iter()
                .filter(|e| e.title == "Savepoint retry atomicity")
                .count(),
            1,
            "savepoint retry must not duplicate pre-error SQLite writes"
        );
    }

    #[test]
    fn r4_h12_static_js_vs_ts_resolution_never_retries_runtime_errors_and_matches_node() {
        let (_tmp, mut rt) = temp_runtime();

        // Round 4 repro 1: valid JS `f<string>(0)` evaluates to `false`, so `x.toFixed(2)` MUST
        // throw `TypeError` (NEVER retried as `f(0)` -> `"123.00"`!) and roll back prior writes.
        let type_err_repro1 = execute_code_mode(
            &mut rt,
            r#"
            fc.kb.record({ kind: "fact", title: "Should roll back on TypeError", body: "Must not persist." });
            const f = () => 123, string = 1;
            const x = f<string>(0);
            return x.toFixed(2);
            "#,
        )
        .expect_err("f<string>(0) with bound string must throw TypeError identically to Node");
        assert!(
            type_err_repro1
                .to_string()
                .contains("rolled back SAVEPOINT"),
            "expected SAVEPOINT rollback error, got: {type_err_repro1}"
        );
        let active_after_err = rt.store.list_active_entries().expect("list active");
        assert!(
            !active_after_err
                .iter()
                .any(|e| e.title == "Should roll back on TypeError"),
            "SAVEPOINT must roll back SQLite write when JS throws TypeError"
        );

        // Round 4 repro 2: explicit `TypeError("bool")` MUST be surfaced directly without retry!
        let type_err_repro2 = execute_code_mode(
            &mut rt,
            r#"const f=()=>123, string=1; const x=f<string>(0); if (typeof x === "boolean") throw new TypeError("bool"); return x;"#,
        )
        .expect_err("explicit TypeError('bool') must throw without retrying stripped generics");
        assert!(
            type_err_repro2.to_string().contains("bool"),
            "expected explicit TypeError('bool'), got: {type_err_repro2}"
        );

        // Unbound `string` in arbitrary call `f<string>(0)` MUST throw ReferenceError (NOT retried!).
        let ref_err =
            execute_code_mode(&mut rt, "const f=()=>123; const x=f<string>(0); return x;")
                .expect_err("arbitrary f<string>(0) with unbound string must throw ReferenceError");
        assert!(
            ref_err.to_string().contains("string"),
            "expected ReferenceError mentioning string, got: {ref_err}"
        );

        // Bound `string` with `new Set<string>(["a"])` MUST NOT be stripped — executes once as JS!
        let bound_const_set = execute_code_mode(
            &mut rt,
            r#"const string = 1; return new Set<string>(["a"]);"#,
        )
        .expect("const string = 1; new Set<string>(['a']) must execute as JS");
        assert_eq!(bound_const_set["result"], json!(false));

        // Destructured and arrow-parameter bindings of `string` MUST ALSO suppress stripping!
        let bound_destructured = execute_code_mode(
            &mut rt,
            r#"const { a: string } = { a: 1 }; return new Set<string>(["a"]);"#,
        )
        .expect("destructured string binding must preserve JS semantics");
        assert_eq!(bound_destructured["result"], json!(false));

        let bound_arrow_param = execute_code_mode(
            &mut rt,
            r#"const fn = (string) => new Set<string>(["a"]); return fn(1);"#,
        )
        .expect("arrow-param string binding inside initializer must preserve JS semantics");
        assert_eq!(bound_arrow_param["result"], json!(false));

        // Unbound `new Set<string>(["a"])` + `new Map<string, any>()` + mixed TS annotations
        // MUST all resolve statically before execution and succeed cleanly!
        let ts_set_static = execute_code_mode(
            &mut rt,
            r#"const s = new Set<string>(["a"]); return s.has("a");"#,
        )
        .expect("unbound new Set<string> must strip statically");
        assert_eq!(ts_set_static["result"], json!(true));

        let ts_mixed = execute_code_mode(
            &mut rt,
            r#"const n: number = 1; const s = new Set<string>(["a"]); return n + (s.has("a") ? 1 : 0);"#,
        )
        .expect("TS var annotation + unbound new Set<string> must strip statically");
        assert_eq!(ts_mixed["result"], json!(2));

        let ts_map = execute_code_mode(&mut rt, "const m = new Map<string, any>(); return m.size;")
            .expect("new Map<string, any>() must strip statically");
        assert_eq!(ts_map["result"], json!(0));

        // Property key/access named `string` is NOT a local binding -> `new Set<string>` still works!
        let prop_not_binding = execute_code_mode(
            &mut rt,
            r#"const obj = { string: "ok" }; const s = new Set<string>([obj.string]); return s.has("ok");"#,
        )
        .expect("object property named string must not block static new Set<string> stripping");
        assert_eq!(prop_not_binding["result"], json!(true));

        // Differential JS cases remain identical to Node:
        assert_eq!(
            execute_code_mode(
                &mut rt,
                "const x=()=>false,y=2,a=4,b=3; return [x<y,a>(b)];"
            )
            .expect("array cmp")["result"],
            json!([false, true])
        );
        assert_eq!(
            execute_code_mode(
                &mut rt,
                "const x=()=>true,number=2,z=0; return x<number>(z);"
            )
            .expect("number cmp")["result"],
            json!(false)
        );
        assert_eq!(
            execute_code_mode(&mut rt, r#"return /a<b>(c)/.test("ac");"#).expect("regex")["result"],
            json!(false)
        );
    }

    #[test]
    fn code_mode_dos_limits_stop_microtask_loop_host_calls_script_and_result_size() {
        let (_tmp, mut rt) = temp_runtime();

        // 1. Infinite Promise microtask chain terminates fast with [fc_code_limit].
        let started = Instant::now();
        let micro_err = execute_code_mode(
            &mut rt,
            "function f() { return Promise.resolve().then(f); } return f();",
        )
        .expect_err("infinite microtask chain must fail")
        .to_string();
        assert!(
            micro_err.contains("[fc_code_limit]"),
            "expected [fc_code_limit] on infinite microtask chain, got: {micro_err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "microtask limit must terminate fast, took {:?}",
            started.elapsed()
        );

        // 2. Host call limit stops runaway loops calling fc.*.
        let host_err = execute_code_mode(
            &mut rt,
            "let n = 0; for (let i = 0; i < 600; i++) { fc.projects.list(); n++; } return n;",
        )
        .expect_err("excessive host calls must fail")
        .to_string();
        assert!(
            host_err.contains("[fc_code_limit]"),
            "expected [fc_code_limit] on excessive host calls, got: {host_err}"
        );

        // 3. Input script size limit rejects >128 KiB scripts.
        let huge_script = format!("return '{}';", "a".repeat(MAX_SCRIPT_BYTES + 64));
        let script_err = execute_code_mode(&mut rt, &huge_script)
            .expect_err("oversized script must fail")
            .to_string();
        assert!(
            script_err.contains("[fc_code_limit]"),
            "expected [fc_code_limit] on oversized script, got: {script_err}"
        );

        // 4. Result JSON size limit rejects >4 MiB output.
        let huge_result_err = execute_code_mode(
            &mut rt,
            "let s = 'x'.repeat(1024); for (let i = 0; i < 13; i++) { s = s + s; } return s;",
        )
        .expect_err("oversized result JSON must fail")
        .to_string();
        assert!(
            huge_result_err.contains("[fc_code_limit]"),
            "expected [fc_code_limit] on oversized result JSON, got: {huge_result_err}"
        );
    }

    #[test]
    fn code_mode_enforces_host_admin_and_layer_gates_on_all_bound_fns() {
        let (_tmp, mut rt) = temp_runtime();

        // 1. Non-admin /v1/space caller cannot invoke fc.rlm.ask or fc.classify.
        let remote_ctx = ExecutionContext::space_rpc(false, crate::ops::CallerOrigin::Agent, true);
        let rlm_err = execute_code_mode_with_ctx(
            &mut rt,
            &remote_ctx,
            r#"return fc.rlm.ask("let x = 1;", "no globals");"#,
        )
        .expect_err("non-admin must not call fc.rlm.ask")
        .to_string();
        assert!(
            rlm_err.contains("[fc_authz]"),
            "expected [fc_authz] for fc.rlm.ask, got: {rlm_err}"
        );
        let classify_err = execute_code_mode_with_ctx(
            &mut rt,
            &remote_ctx,
            r#"return fc.classify("hello", { ok: { kind: "noul", question: "ok?" } });"#,
        )
        .expect_err("non-admin must not call fc.classify")
        .to_string();
        assert!(
            classify_err.contains("[fc_authz]"),
            "expected [fc_authz] for fc.classify, got: {classify_err}"
        );

        // 2. Layer::Knowledge disabled blocks kb.consolidate, ref reads, and explicit ref catalog search.
        rt.config.layers = vec![Layer::Tasks];
        let consolidate_err = execute_code_mode(&mut rt, "return fc.kb.consolidate();")
            .expect_err("kb.consolidate must require Knowledge layer")
            .to_string();
        assert!(consolidate_err.contains("Layer 'knowledge' is disabled"));
        let ref_err = execute_code_mode(&mut rt, r#"return fc.skills.read("ref:plan#status");"#)
            .expect_err("ref read must require Knowledge layer")
            .to_string();
        assert!(ref_err.contains("Layer 'knowledge' is disabled"));
        let cat_ref_err = execute_code_mode(
            &mut rt,
            r#"return fc.catalog.search("plan", { kind: "ref" });"#,
        )
        .expect_err("catalog ref search must require Knowledge layer")
        .to_string();
        assert!(cat_ref_err.contains("Layer 'knowledge' is disabled"));

        // 3. Layer::Tasks disabled blocks validations.* and tasks.brief / tasks.validateOutput.
        rt.config.layers = vec![Layer::Knowledge];
        for snippet in [
            "return fc.validations.status();",
            "return fc.validations.list();",
            r#"return fc.validations.record({ kind: "code", verdict: "pass" });"#,
            "return fc.tasks.brief();",
            r#"return fc.tasks.validateOutput("t1", {});"#,
        ] {
            let err = execute_code_mode(&mut rt, snippet)
                .expect_err("task-gated fn must fail when Tasks layer disabled")
                .to_string();
            assert!(
                err.contains("Layer 'tasks' is disabled"),
                "snippet `{snippet}` gave unexpected error: {err}"
            );
        }

        // 4. Layer::Workflow disabled blocks fc.rlm.ask and fc.classify.
        rt.config.layers = vec![Layer::Knowledge, Layer::Tasks];
        let wf_ask_err =
            execute_code_mode(&mut rt, r#"return fc.rlm.ask("let x = 1;", "no globals");"#)
                .expect_err("rlm.ask must require Workflow layer")
                .to_string();
        assert!(wf_ask_err.contains("Layer 'workflow' is disabled"));
        let wf_cls_err = execute_code_mode(
            &mut rt,
            r#"return fc.classify("hello", { ok: { kind: "noul", question: "ok?" } });"#,
        )
        .expect_err("classify must require Workflow layer")
        .to_string();
        assert!(wf_cls_err.contains("Layer 'workflow' is disabled"));
    }

    #[test]
    fn code_mode_blocks_nested_function_loop_dos_and_js_oom_and_bridged_timeout() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let fc_home = fc_core::FireclickHome::from_path(tmp.path().join("home"));
        let mut rt = AppRuntime::open_for_home(tmp.path(), fc_home).expect("open rt");

        // 1. Opus nested-function loop DoS MUST terminate fast (<1s) with [fc_code_limit].
        let t0 = Instant::now();
        let dos_err = execute_code_mode(
            &mut rt,
            "function c(){ for(let i=0;i<2000;i++){} } function b(){ for(let i=0;i<2000;i++) c(); } function a(){ for(let i=0;i<2000;i++) b(); } return a();",
        )
        .expect_err("nested loop DoS must abort")
        .to_string();
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "nested loop DoS took too long: {:?}",
            t0.elapsed()
        );
        assert!(
            dos_err.contains("[fc_code_limit]"),
            "unexpected nested DoS error: {dos_err}"
        );

        // 2. Muse OOM attack via String.prototype.repeat + Array.prototype.push MUST abort fast (<2s)
        //    (either via Boa's loop iteration limit inside native `repeat(100000)` or via `__fc_alloc`).
        let t1 = Instant::now();
        let oom_err = execute_code_mode(
            &mut rt,
            r#"const a = []; for (let i = 0; i < 25000; i++) a.push("x".repeat(100000)); return a.length;"#,
        )
        .expect_err("OOM repeat+push attack must abort")
        .to_string();
        assert!(
            t1.elapsed() < Duration::from_secs(2),
            "OOM attack took too long: {:?}",
            t1.elapsed()
        );
        assert!(
            oom_err.contains("memory budget exceeded") || oom_err.contains("RuntimeLimitError"),
            "unexpected OOM error: {oom_err}"
        );

        // 2b. Cumulative `__fc_alloc` guard fires on repeated smaller `repeat(1000)` allocations.
        let t1b = Instant::now();
        let cum_oom_err = execute_code_mode(
            &mut rt,
            r#"const a = []; for (let i = 0; i < 5000; i++) a.push("xxxxxxxx".repeat(1000)); return a.length;"#,
        )
        .expect_err("cumulative OOM attack must hit memory budget")
        .to_string();
        assert!(
            t1b.elapsed() < Duration::from_secs(5),
            "cumulative OOM attack took too long: {:?}",
            t1b.elapsed()
        );
        assert!(
            cum_oom_err.contains("memory budget exceeded"),
            "expected memory budget error, got: {cum_oom_err}"
        );

        // 3. TypedArray / ArrayBuffer allocation guard.
        let ab_err = execute_code_mode(
            &mut rt,
            "const b = new ArrayBuffer(32 * 1024 * 1024); return b.byteLength;",
        )
        .expect_err("oversize ArrayBuffer must abort")
        .to_string();
        assert!(ab_err.contains("memory budget exceeded"), "got: {ab_err}");

        let ta_err = execute_code_mode(
            &mut rt,
            "const b = new Uint8Array(32 * 1024 * 1024); return b.length;",
        )
        .expect_err("oversize Uint8Array must abort")
        .to_string();
        assert!(ta_err.contains("memory budget exceeded"), "got: {ta_err}");

        // 3b. Dynamic code constructors, padStart/padEnd, Array.from, and prototype.constructor are blocked.
        for (attack, expected) in [
            ("eval('while(1){}');", "disabled"),
            ("new Function('while(1){}')();", "disabled"),
            ("(function(){}).constructor('while(1){}')();", "disabled"),
            (
                "(async function(){}).constructor('while(1){}')();",
                "disabled",
            ),
            ("(function*(){}).constructor('while(1){}')();", "disabled"),
            ("return 'x'.padEnd(1e9);", "memory budget exceeded"),
            ("return 'x'.padStart(1e9);", "memory budget exceeded"),
            (
                "return Array.from({ length: 1e9 });",
                "memory budget exceeded",
            ),
            (
                "return new Uint8Array.prototype.constructor(1e9);",
                "memory budget exceeded",
            ),
            (
                "return new (Object.getPrototypeOf(new Uint8Array(0)).constructor)(1e9);",
                "memory budget exceeded",
            ),
        ] {
            let err = execute_code_mode(&mut rt, attack)
                .expect_err(&format!("attack must abort: {attack}"))
                .to_string();
            assert!(
                err.contains(expected),
                "attack `{attack}` expected `{expected}`, got: {err}"
            );
        }

        // 3c. Joining 6,000 small elements succeeds under restored DEFAULT_LOOP_ITERATION_LIMIT.
        let joined = execute_code_mode(&mut rt, "return Array(6000).fill('a').join('').length;")
            .expect("joining 6000 small elements must succeed");
        assert_eq!(joined["result"], json!(6000));

        // 4. Normal JS with arrow object literals, default object params, templates, and regex still works.
        let ok = execute_code_mode(
            &mut rt,
            r#"
            const make = (x = { v: 1 }) => ({ y: x.v + 1 });
            const arr = [1, 2, 3].concat([4]);
            arr.push(5);
            const r = /for\s*\(/.test("for (let i=0;i<1;i++){}");
            const s = `${make().y}-${arr.join(",")}-${r}`;
            return { s, ok: new Uint8Array([1, 2, 3]).length };
            "#,
        )
        .expect("normal JS must succeed under instrumentation");
        assert_eq!(ok["result"]["s"], json!("2-1,2,3,4,5-true"));
        assert_eq!(ok["result"]["ok"], json!(3));

        // 5. Reserved sandbox hooks cannot be shadowed/redeclared.
        let shadow_err = execute_code_mode(&mut rt, "const __fc_tick = () => {}; return 1;")
            .expect_err("shadowing __fc_tick must be rejected")
            .to_string();
        assert!(shadow_err.contains("reserved"), "got: {shadow_err}");

        // 6. Bridged stdio MCP read timeout kills hung child (`sleep 30`) cleanly in <1s.
        #[cfg(unix)]
        {
            let srv_cfg = json!({
                "command": "sh",
                "args": ["-c", "sleep 30"]
            });
            let t2 = Instant::now();
            let err = call_bridged_stdio_mcp(
                &srv_cfg,
                "tools/call",
                &json!({"name": "slow", "arguments": {}}),
                Instant::now() + Duration::from_millis(200),
            )
            .expect_err("hung bridged MCP must time out")
            .to_string();
            assert!(
                t2.elapsed() < Duration::from_secs(2),
                "timeout kill took too long: {:?}",
                t2.elapsed()
            );
            assert!(
                err.contains("[fc_code_timeout]"),
                "expected timeout error, got: {err}"
            );
        }
    }
}
