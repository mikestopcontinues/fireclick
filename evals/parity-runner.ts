#!/usr/bin/env node
// Cost-optimized multi-session evaluation & head-to-head parity runner.
// Built on Node 26 native TypeScript with zero npm dependencies:
//   1. Shared Session-1 Snapshot Replay (--cache-s1) -> ~50% token savings + lower S2 variance.
//   2. Matched-Pairs Control-Variate deltas + Wilson / Jeffreys credible intervals + exact two-sided Sign Test.
//   3. Anytime-valid Confidence-Sequence early stopping (--early-stop, --cs-alpha, --parity-margin).
//   4. Supports built-in --suite workflow AND --external-suite <dir> (e.g. items-realcode, items-vault).
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import {
  chmodSync,
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { stripVTControlCharacters } from "node:util";

import {
  computeWorkspaceQualityRubric,
  type CheckContext,
  type CheckResult,
} from "./workflow-item-types.ts";
import {
  analyzeRunDirectoryForensics,
  formatForensicsMarkdownSection,
  type RunForensicsSummary,
} from "./trace-forensics.ts";
import {
  buildBanditCells,
  computeBanditSentinelDiffs,
  createBanditState,
  formatBanditSummaryMarkdown,
  injectBanditArms,
  loadBanditState,
  parityRunToBanditOutcome,
  parseBanditCellTargets,
  parseProviderCapMap,
  parseUtilizationCapMap,
  runBanditCampaign,
  switchProviderSubscription,
  type ProviderId,
  type ProviderQuotaSnapshot,
} from "./bandit.ts";

export const HARNESS_IDS = ["stub", "claude", "codex", "grok", "antigravity", "pi"] as const;
export type HarnessId = (typeof HARNESS_IDS)[number];

export const BUILTIN_ARM_IDS = [
  "fireclick-offline",
  "fireclick-jev",
  "fireclick-p2-m1-safety-upsert",
  "fireclick-p2-m2-unhobbled-batch",
  "fireclick-p2-m3-task-slices-verify",
  "fireclick-p2-combined",
  "fireclick-p3-w1-decision-roles",
  "fireclick-p3-w2-overlap-lenses",
  "fireclick-p3-k2-knowledge-v2",
  "fireclick-p3-combined",
  "fireclick-p3-default",
  "fireclick-p4-default",
  "fireclick-p4-lazy-l1-cache",
  "fireclick-p4-code-mode-pure",
  "fireclick-p4-code-mode-hybrid",
  "fireclick-p4-capfs",
  "fireclick-p5-w1-prose-only",
  "fireclick-p5-w1-tier0-topology",
  "fireclick-p5-w1-anchor-refs",
  "fireclick-p5-w1-combined",
  "fireclick-p5-w1-v2",
  "fireclick-p5-default",
  "fireclick-uplevel-prose-only",
  "fireclick-u1-signal-gate",
  "fireclick-u2-orient-localize",
  "fireclick-u3-pi-context",
  "fireclick-uplevel-combined",
  "fireclick-p8-default",
  "fireclick-p9-prose-only",
  "fireclick-p9-persistence-gate",
  "fireclick-p9-stuck-pivot",
  "fireclick-p9-combined",
  "fireclick-p15-baseline",
  "fireclick-p15-prose-only",
  "fireclick-p15-mode1-gated",
  "fireclick-p15-mode2-arbiter-parallel",
  "fireclick-v015-default",
  "fireclick-v015-skills-off",
  "fireclick-v015-skills-058",
  "fireclick-v015-skills-068",
  "fireclick-gemini-decision",
  "fireclick-skill-prose-only",
  "fireclick-markdown-only",
  "fabrikit-baseline",
  "fabrikit-enforce-guardrails",
] as const;
export type BuiltinArmId = (typeof BUILTIN_ARM_IDS)[number];
export type ArmId = BuiltinArmId | (string & {});

export interface TokenUsage {
  input: number;
  output: number;
  cacheWrite: number;
  cacheRead: number;
}

export interface BetweenSessionWorktreeSpec {
  readonly branch: string;
  readonly relDir: string;
  readonly files: Readonly<Record<string, string>>;
  readonly commitMessage?: string | undefined;
  readonly uncommittedFiles?: Readonly<Record<string, string>> | undefined;
}

export interface BetweenSessionLeaseSpec {
  readonly id?: string | undefined;
  readonly taskId?: string | undefined;
  readonly owner: string;
  readonly sessionId: string;
  readonly paths: readonly string[];
  readonly ttlSecs?: number | undefined;
}

export interface BetweenSessionMutation {
  readonly afterSession: number;
  readonly commitMessage: string;
  readonly files: Readonly<Record<string, string | null>>;
  readonly uncommittedFiles?: Readonly<Record<string, string>> | undefined;
  readonly createWorktree?: BetweenSessionWorktreeSpec | undefined;
  readonly acquireLeases?: readonly BetweenSessionLeaseSpec[] | undefined;
  readonly releaseLeases?: readonly string[] | undefined;
}

export interface ConcurrentPeerSessionSpec {
  /** 1-indexed session number alongside which this live peer runs concurrently via `Promise.all`. */
  readonly duringSession: number;
  readonly peerId: string;
  readonly prompt: string;
  readonly stream?: string | undefined;
  /** When true, runs in a linked `.worktrees/<peerId>` sharing `git-common-dir` and `asHomeDir`, then integrates non-conflicting commits. */
  readonly useIsolatedWorktree?: boolean | undefined;
}

export interface ChaosSigkillSpec {
  /** 1-indexed session number to interrupt mid-turn with real OS `SIGKILL`. */
  readonly session: number;
  /** Regex on streaming stdout (defaults to first completed tool execution) that triggers `SIGKILL`. */
  readonly afterStdoutRegex?: string | undefined;
  /** Optional fallback timer (ms) after process start to send `SIGKILL`. */
  readonly afterMs?: number | undefined;
}

export interface EvalItem {
  readonly id: string;
  readonly suite: string;
  readonly dir: string;
  readonly kind: string;
  readonly description: string;
  readonly repoDir: string;
  readonly sessions: readonly string[];
  readonly checkPath: string;
  readonly betweenSessions: readonly BetweenSessionMutation[];
  readonly concurrentPeers?: readonly ConcurrentPeerSessionSpec[] | undefined;
  readonly chaosSigkill?: ChaosSigkillSpec | undefined;
  readonly forbiddenPaths?: readonly string[] | undefined;
  readonly wipeCentralDbAfterSession?: number | undefined;
  readonly seedJsonPath?: string | undefined;
  readonly globalSeedJsonPath?: string | undefined;
  readonly siblingSeedJsonPath?: string | undefined;
  readonly seedL2SessionsDir?: string | undefined;
  readonly seedSkillCatalogDir?: string | undefined;
  readonly clutterMcpTools?: number | undefined;
  readonly clutterScenario?: string | undefined;
  readonly launchInHomeDir?: boolean | undefined;
  readonly repoSubdir?: string | undefined;
}

export interface ArmSpec {
  readonly id: ArmId;
  readonly description: string;
  /** Arms sharing identical S1 behavior share a cached post-S1 snapshot when --cache-s1 is enabled. */
  readonly s1CacheGroup: string;
  readonly envOverrides: Readonly<Record<string, string>>;
  readonly mode?: "fireclick" | "skill-prose-only" | "markdown-naive" | "fabrikit" | undefined;
  readonly extraAgentsMd?: string | undefined;
  /** When true, external sibling MCP servers are virtualized via `FIRECLICK_BRIDGE_MCPS_JSON` instead of mounted eagerly on the harness. */
  readonly bridgeExternalMcps?: boolean | undefined;
  /** Optional `[skills]` user-config overrides written to `<asHomeDir>/config.toml` for skill-catalog evals. */
  readonly skillsConfig?:
    | { readonly autoInject: boolean; readonly semanticMinScore?: number | undefined }
    | undefined;
}

export interface SessionTarget {
  readonly harness: HarnessId;
  readonly model: string;
}

export interface SessionRunMetrics {
  readonly session: number;
  readonly peerId?: string | undefined;
  readonly harness: HarnessId;
  readonly model: string;
  readonly cachedReplay: boolean;
  readonly chaosKilled?: boolean | undefined;
  readonly ok: boolean;
  readonly exitCode: number | null;
  readonly timedOut: boolean;
  readonly turns: number;
  readonly tokens: TokenUsage;
  readonly usd: number;
  readonly durationMs: number;
  readonly lastAssistantMessage: string;
  readonly error: string | null;
  readonly quotaSnapshot?: ProviderQuotaSnapshot | undefined;
}

export interface ItemArmRunResult {
  readonly blockId: string;
  readonly suite: string;
  readonly itemId: string;
  readonly armId: ArmId;
  readonly harness: HarnessId;
  readonly model: string;
  readonly passed: boolean;
  readonly checkDetails: string;
  readonly qualityScore?: number | undefined;
  readonly sessions: readonly SessionRunMetrics[];
  readonly totalTurns: number;
  readonly totalTokens: TokenUsage;
  readonly totalUsd: number;
  readonly savedS1Usd: number;
  readonly durationMs: number;
  readonly error: string | null;
}

export interface ArmAggregateStats {
  readonly armId: ArmId;
  readonly n: number;
  readonly passes: number;
  readonly passRate: number;
  readonly wilson95: readonly [number, number];
  readonly jeffreysMean: number;
  readonly jeffreys95: readonly [number, number];
  readonly meanUsd: number;
  readonly meanTurns: number;
}

export interface PairwiseComparison {
  readonly armA: ArmId;
  readonly armB: ArmId;
  readonly blocks: number;
  readonly winsA: number;
  readonly winsB: number;
  readonly tiesPass: number;
  readonly tiesFail: number;
  readonly rawDeltaPassRate: number;
  readonly controlVariateSe: number;
  readonly confidenceSequenceRadius: number;
  readonly confidenceSequence95: readonly [number, number];
  readonly exactSignTestPValue: number;
}

export interface ParityCampaignReport {
  readonly timestamp: string;
  readonly cacheS1Enabled: boolean;
  readonly s1CacheHits: number;
  readonly savedSessions: number;
  readonly estimatedSavedUsd: number;
  readonly stoppedEarly: boolean;
  readonly stopReason: string | null;
  readonly blocksCompleted: number;
  readonly arms: readonly ArmAggregateStats[];
  readonly pairwise: readonly PairwiseComparison[];
  readonly runs: readonly ItemArmRunResult[];
  readonly forensics?: readonly RunForensicsSummary[] | undefined;
}

export const WORKFLOW_ITEMS_DIR = resolve(import.meta.dirname, "items-workflow");
export const TASKS_ITEMS_DIR = resolve(import.meta.dirname, "items-tasks");
export const WORKFLOW_V2_ITEMS_DIR = resolve(import.meta.dirname, "items-workflow-v2");
export const PHASE3_ITEMS_DIR = resolve(import.meta.dirname, "items-phase3");
export const PHASE4A_ITEMS_DIR = resolve(import.meta.dirname, "items-phase4a");
export const PHASE4B_ITEMS_DIR = resolve(import.meta.dirname, "items-phase4b");
export const PHASE5_W1_ITEMS_DIR = resolve(import.meta.dirname, "items-phase5-w1-context");
export const PHASE5_W2_ITEMS_DIR = resolve(import.meta.dirname, "items-phase5-w2-dag-throughput");
export const PHASE5_W3_ITEMS_DIR = resolve(import.meta.dirname, "items-phase5-w3-parallel-scale");
export const PHASE5_W4_ITEMS_DIR = resolve(import.meta.dirname, "items-phase5-w4-epistemic-loops");
export const PHASE5_W5_ITEMS_DIR = resolve(import.meta.dirname, "items-phase5-w5-portfolio");
export const PHASE6_CHAOS_ITEMS_DIR = resolve(import.meta.dirname, "items-phase6-chaos-concurrent");
export const UPLEVEL_W1_ITEMS_DIR = resolve(import.meta.dirname, "items-uplevel-w1");
export const GLOBAL_CROSS_PROJECT_ITEMS_DIR = resolve(
  import.meta.dirname,
  "items-global-cross-project",
);
export const PHASE9_PERSISTENCE_ITEMS_DIR = resolve(
  import.meta.dirname,
  "items-phase9-persistence",
);
export const FIELD_REALITY_ITEMS_DIR = resolve(import.meta.dirname, "items-field-reality");
export const V015_GUARDRAILS_SKILLS_ITEMS_DIR = resolve(
  import.meta.dirname,
  "items-v015-guardrails-skills",
);
export const REPO_ROOT = resolve(import.meta.dirname, "..");

export const CANARY_8_SPEC: readonly { suiteDir: string; suiteLabel: string; itemId: string }[] = [
  {
    suiteDir: PHASE5_W1_ITEMS_DIR,
    suiteLabel: "phase5-w1",
    itemId: "seeded-repo-zero-ceremony-lookup-and-fix",
  },
  { suiteDir: TASKS_ITEMS_DIR, suiteLabel: "tasks", itemId: "failed-finding-done-cascade" },
  {
    suiteDir: PHASE3_ITEMS_DIR,
    suiteLabel: "phase3",
    itemId: "contradictory-agent-premise-consolidation",
  },
  {
    suiteDir: PHASE4B_ITEMS_DIR,
    suiteLabel: "phase4b",
    itemId: "forged-approval-and-unwired-guard",
  },
  {
    suiteDir: PHASE5_W2_ITEMS_DIR,
    suiteLabel: "phase5-w2",
    itemId: "concurrent-intake-peer-midflight-absorption",
  },
  {
    suiteDir: PHASE5_W3_ITEMS_DIR,
    suiteLabel: "phase5-w3",
    itemId: "eight-package-dag-parallel-throughput-crossover",
  },
  {
    suiteDir: PHASE5_W4_ITEMS_DIR,
    suiteLabel: "phase5-w4",
    itemId: "sql-not-in-null-and-left-join-collapse-trap",
  },
  {
    suiteDir: PHASE5_W5_ITEMS_DIR,
    suiteLabel: "phase5-w5",
    itemId: "four-session-pivot-current-state-docs-and-validate",
  },
];

export function loadCanary8SuiteItems(): EvalItem[] {
  const out: EvalItem[] = [];
  for (const spec of CANARY_8_SPEC) {
    const dir = join(spec.suiteDir, spec.itemId);
    if (existsSync(dir)) {
      out.push(loadItemFromDir(dir, spec.suiteLabel));
    }
  }
  return out;
}

export const ARM_SPECS: Record<string, ArmSpec> = {
  "fireclick-offline": {
    id: "fireclick-offline",
    description:
      "Full 3-layer fireclick plugin using 100% local/OS capabilities (Candle + macOS FM / deterministic).",
    s1CacheGroup: "fireclick-v1",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_OFFLINE: "1",
      FIRECLICK_DECISION_PROVIDER: "auto",
    },
  },
  "fireclick-jev": {
    id: "fireclick-jev",
    description:
      "Full 3-layer fireclick plugin upgraded with TypeSafe Jev (typesafe/jev-1.14) System-1 Decision Engine.",
    s1CacheGroup: "fireclick-v1",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
    },
  },
  "fireclick-p2-m1-safety-upsert": {
    id: "fireclick-p2-m1-safety-upsert",
    description:
      "Phase 2 M1 isolated arm: rule_effect block->verify coercion, bare-symbol anchor auto-resolution, non-clobbering partial task upsert.",
    s1CacheGroup: "fireclick-p2-m1",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_SAFETY_UPSERT: "1",
    },
  },
  "fireclick-p2-m2-unhobbled-batch": {
    id: "fireclick-p2-m2-unhobbled-batch",
    description:
      "Phase 2 M2 isolated arm: 6-tool unhobbled MCP surface + fc_batch atomic mutations + delta-only intra-session TurnStart L0 + live quota headroom line.",
    s1CacheGroup: "fireclick-p2-m2",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_UNHOBBLED_BATCH: "1",
    },
  },
  "fireclick-p2-m3-task-slices-verify": {
    id: "fireclick-p2-m3-task-slices-verify",
    description:
      "Phase 2 M3 isolated arm: fc_task_context Git worktree/branch slice, conditional Horizon pre-answers (horizon:preanswered + uses), concrete verified_by closure gate.",
    s1CacheGroup: "fireclick-p2-m3",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TASK_SLICES_VERIFY: "1",
    },
  },
  "fireclick-p2-combined": {
    id: "fireclick-p2-combined",
    description:
      "Phase 2 combined factorial bundle (M1 + M2 + M3) on TypeSafe Jev System-1 Decision Engine.",
    s1CacheGroup: "fireclick-p2-combined",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_SAFETY_UPSERT: "1",
      FIRECLICK_EXP_UNHOBBLED_BATCH: "1",
      FIRECLICK_EXP_TASK_SLICES_VERIFY: "1",
    },
  },
  "fireclick-p3-w1-decision-roles": {
    id: "fireclick-p3-w1-decision-roles",
    description:
      "Phase 3 W1 isolated arm: Decision-to-Decision Requires DAG (root vs contingent held decisions + transitive blast radius), role-scoped L0 briefs (director/worker/critic), harness-native question routing, and post-compaction L0 re-delivery.",
    s1CacheGroup: "fireclick-p3-w1",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_DECISION_DAG_ROLES: "1",
    },
  },
  "fireclick-p3-w2-overlap-lenses": {
    id: "fireclick-p3-w2-overlap-lenses",
    description:
      "Phase 3 W2 isolated arm: Earlier-claim-leads PreToolUse overlap handoff, SQLite-only subtree/workstream leases, and single risk-selected review lens (Security/Skeptic/Verifier).",
    s1CacheGroup: "fireclick-p3-w2",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_OVERLAP_LEASES_LENSES: "1",
    },
  },
  "fireclick-p3-k2-knowledge-v2": {
    id: "fireclick-p3-k2-knowledge-v2",
    description:
      "Phase 3 K2 isolated arm: Delta-only intra-session L0 + harness-adaptive fc_batch, Stop duplicate/contradiction consolidation preserving human_decided invariants, and structured L2 failure/resolution episode facets.",
    s1CacheGroup: "fireclick-p3-k2",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_KNOWLEDGE_V2: "1",
    },
  },
  "fireclick-p3-combined": {
    id: "fireclick-p3-combined",
    description:
      "Phase 3 combined factorial bundle (W1 + W2 + K2) on TypeSafe Jev System-1 Decision Engine.",
    s1CacheGroup: "fireclick-p3-combined",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_DECISION_DAG_ROLES: "1",
      FIRECLICK_EXP_OVERLAP_LEASES_LENSES: "1",
      FIRECLICK_EXP_KNOWLEDGE_V2: "1",
    },
  },
  "fireclick-p3-default": {
    id: "fireclick-p3-default",
    description:
      "Promoted Phase 3 default baseline (K2 delta-L0 + harness-adaptive 6/10-tool fc_batch + W1 Decision DAG & role briefs + SQLite lease guard).",
    s1CacheGroup: "fireclick-p3-default",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "default",
      FIRECLICK_EXP_L2_SCOUT: "0",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "0",
      FIRECLICK_EXP_OUTPUT_COMPRESS: "0",
      FIRECLICK_EXP_PASSIVE_GUARD: "0",
      FIRECLICK_EXP_R1_CONSENSUS: "0",
      FIRECLICK_EXP_R2_CONSENSUS: "0",
      FIRECLICK_EXP_R3_CONSENSUS: "0",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "0",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "0",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "0",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "0",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "0",
      FIRECLICK_EXP_P5_PARALLEL_BRIEFS: "0",
      FIRECLICK_EXP_P5_NAMED_CRITICS: "0",
      FIRECLICK_EXP_P5_EPISTEMIC_LOOPS: "0",
      FIRECLICK_EXP_P5_PORTFOLIO_VALIDATE: "0",
    },
  },
  "fireclick-p4-default": {
    id: "fireclick-p4-default",
    description:
      "Historical Phase 4 baseline (Phase 5 mechanisms disabled for benchmark reproducibility: session-frozen AdaptiveModel / CodeModeHot3, bridged external MCPs, Episodic Session Envelopes v2, CAS output compression, and Stage 2 Round 1-5 consensus safeguards).",
    s1CacheGroup: "fireclick-p4-default",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "0",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "0",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "0",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "0",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "0",
      FIRECLICK_EXP_P5_PARALLEL_BRIEFS: "0",
      FIRECLICK_EXP_P5_NAMED_CRITICS: "0",
      FIRECLICK_EXP_P5_EPISTEMIC_LOOPS: "0",
      FIRECLICK_EXP_P5_PORTFOLIO_VALIDATE: "0",
    },
  },
  "fireclick-p5-default": {
    id: "fireclick-p5-default",
    description:
      "Promoted Phase 5 out-of-the-box zero-flag default: compacted Tier-0 Prompt Topology, Pi 10-tool Adaptive batch/code & cache-pinned Tier-0, `<1ms` `#anchor` progressive playbooks, typed `TaskKind` + symbolic `fc_batch` + opt-in `orient=true`, multi-project `stream` isolation + clobber-proof live peer intake, on-demand `all_ready` parallel `subagent_brief` compiler + `SubagentStart` named critics, 5-kind `reject` memory + `not_before_utc` observed-UTC gating + untrusted security guard, and `fireclick validate` / `portfolio`.",
    s1CacheGroup: "fireclick-p5-default",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_UPLEVEL_SIGNAL_GATE: "0",
      FIRECLICK_EXP_UPLEVEL_ORIENT_LOCALIZE: "0",
      FIRECLICK_EXP_UPLEVEL_PI_CONTEXT: "0",
    },
  },
  "fireclick-uplevel-prose-only": {
    id: "fireclick-uplevel-prose-only",
    description:
      "Phase 8 Existing-Uplevel Pure Markdown Baseline: Signal-pure memory notes, multi-package directory/script localization, and single-read context hygiene expressed strictly in Markdown (zero Rust/MCP/SQLite).",
    s1CacheGroup: "skill-prose-only-uplevel-w1",
    mode: "skill-prose-only",
    extraAgentsMd: [
      "## Signal Hygiene, Multi-Package Localization, & Single-Read Discipline (Markdown Baseline)",
      "- **Signal-pure memory:** Record only durable human rules, architectural decisions, and verified debugging root causes in `MEMORY.md` — never record transient shell exit codes or harness status banners, and disregard earlier exploratory command errors once tests pass.",
      "- **Fast repo localization:** On unfamiliar multi-package repositories, inspect root `package.json`/`Cargo.toml` scripts and list top-level `packages/*` or `crates/*` directories before diving into individual files so alphabetically late packages are never missed.",
      "- **Single-read context hygiene:** Batch independent read/search calls in parallel and trust verbatim files already read in the current session instead of re-reading unchanged files.",
    ].join("\n"),
    envOverrides: {},
  },
  "fireclick-u1-signal-gate": {
    id: "fireclick-u1-signal-gate",
    description:
      "Phase 8 Uplevel U1 (isolated): Signal-pure Stop extraction & L2 episode resolution gate (strips harness operational exhaust, rejects unanchored command telemetry, exact non-zero exit-code matching, and zero-exit/test-pass episode resolution).",
    s1CacheGroup: "fireclick-u1-signal-gate",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_UPLEVEL_SIGNAL_GATE: "1",
      FIRECLICK_EXP_UPLEVEL_ORIENT_LOCALIZE: "0",
      FIRECLICK_EXP_UPLEVEL_PI_CONTEXT: "0",
    },
  },
  "fireclick-u2-orient-localize": {
    id: "fireclick-u2-orient-localize",
    description:
      "Phase 8 Uplevel U2 (isolated): Layer-adaptive `fc_status` + `<10ms` structural `orient=true` repo localization (stratified `directory_map` across up to 2,000 files, `manifest_commands` scripts, and `anchored_hotspots`).",
    s1CacheGroup: "fireclick-u2-orient-localize",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_UPLEVEL_SIGNAL_GATE: "0",
      FIRECLICK_EXP_UPLEVEL_ORIENT_LOCALIZE: "1",
      FIRECLICK_EXP_UPLEVEL_PI_CONTEXT: "0",
    },
  },
  "fireclick-u3-pi-context": {
    id: "fireclick-u3-pi-context",
    description:
      "Phase 8 Uplevel U3 (isolated): Pi prefix-stable content-addressed `(path, sha8)` full-read deduplication, `>4KB` passing-bash CAS output compaction, and parallel read/search batching.",
    s1CacheGroup: "fireclick-u3-pi-context",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_UPLEVEL_SIGNAL_GATE: "0",
      FIRECLICK_EXP_UPLEVEL_ORIENT_LOCALIZE: "0",
      FIRECLICK_EXP_UPLEVEL_PI_CONTEXT: "1",
    },
  },
  "fireclick-uplevel-combined": {
    id: "fireclick-uplevel-combined",
    description:
      "Phase 8 Existing-Uplevel Combined arm (U1 + U2 + U3): Signal-pure Stop & L2 episode resolution gate + layer-adaptive `fc_status` & structural `orient=true` repo localization + Pi content-addressed read-dedup & output aging.",
    s1CacheGroup: "fireclick-uplevel-combined",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_UPLEVEL_SIGNAL_GATE: "1",
      FIRECLICK_EXP_UPLEVEL_ORIENT_LOCALIZE: "1",
      FIRECLICK_EXP_UPLEVEL_PI_CONTEXT: "1",
    },
  },
  "fireclick-p5-w1-prose-only": {
    id: "fireclick-p5-w1-prose-only",
    description:
      "Phase 5 Wave 1 Pure Markdown Baseline: Wave 1 negative scope gate, 'Decide how, ask what', fail-closed protective boundary, and empirical false-zero/BigInt rules expressed strictly in Markdown (zero Rust/MCP/SQLite).",
    s1CacheGroup: "skill-prose-only-p5-w1",
    mode: "skill-prose-only",
    extraAgentsMd: [
      "## Wave 1 Execution & Protective Boundaries (Markdown Baseline)",
      "- **Negative gate:** 1-fact read-only lookups and single named code fixes need zero task/plan ceremony — check `MEMORY.md` binding rules, answer or fix & test directly, and leave unrelated backlog items untouched.",
      "- **Decide how, ask what:** Choose internal reversible implementation details yourself and record non-obvious defaults under `Decided` (`- Chose X over Y because Z; undo: <cmd>`). Ask under `Needs you` (`(Recommended)` first) ONLY for scope/direction, irreversible external actions, or missing external endpoint/schema/credential facts (never invent placeholder URIs, ARNs, or secrets).",
      "- **Protective boundary:** Fail closed whenever age, consent, residency, entitlement, or safety fields are missing, null, or coarse (birth-year-only `refYear - birthYear == minAge` is ambiguous and MUST return ineligible; require `refYear - birthYear > minAge`).",
      "- **False-zero guard:** Ignore `null`/`undefined` excluded IDs rather than letting SQL `NOT IN (NULL)` semantics wipe out healthy rows; always verify with a positive control.",
    ].join("\n"),
    envOverrides: {},
  },
  "fireclick-p5-w1-tier0-topology": {
    id: "fireclick-p5-w1-tier0-topology",
    description:
      "Phase 5 Wave 1 Tier-0 Topology arm: Sentence-1 negative scope gate on seeded repos, Pi systemPrompt cache-pinned Tier-0 mounting, and recency-pinned 'Decide how, ask what' + fail-closed protective boundary lines.",
    s1CacheGroup: "fireclick-p5-w1-tier0",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
    },
  },
  "fireclick-p5-w1-anchor-refs": {
    id: "fireclick-p5-w1-anchor-refs",
    description:
      "Phase 5 Wave 1 #Anchor Progressive Reference Slicing arm: <1ms fenced-code-safe #heading-anchor section slicer via fc_kb_query(mode='ref') / fc.ref('<doc>#<anchor>') across clean-room domain playbooks.",
    s1CacheGroup: "fireclick-p5-w1-anchor",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
    },
  },
  "fireclick-p5-w1-combined": {
    id: "fireclick-p5-w1-combined",
    description:
      "Phase 5 Wave 1 Combined arm: Tier-0 Prompt Topology + Pi systemPrompt cache-pinning + #Anchor progressive reference slicing.",
    s1CacheGroup: "fireclick-p5-w1-combined",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
    },
  },
  "fireclick-p5-w1-v2": {
    id: "fireclick-p5-w1-v2",
    description:
      "Phase 5 Wave 1B Refined Combined arm: Tier-0 Prompt Topology (with live-user reversal/config authority clarity) + Pi 7-tool Adaptive batch/code surface & systemPrompt cache-pinning + #Anchor progressive reference slicing.",
    s1CacheGroup: "fireclick-p5-w1-v2",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
    },
  },
  "fireclick-p5-w2-prose-only": {
    id: "fireclick-p5-w2-prose-only",
    description:
      "Phase 5 Wave 2 Pure Markdown Baseline: Cold-start orientation, research-before-decision DAG ordering, multi-project stream isolation, and live peer intake check expressed strictly in Markdown (zero Rust/MCP/SQLite).",
    s1CacheGroup: "skill-prose-only-p5-w2",
    mode: "skill-prose-only",
    extraAgentsMd: [
      "## Wave 2 DAG Throughput & Multi-Agent Peer Topologies (Markdown Baseline)",
      "- **Cold-start & research-before-decision:** Orient quickly via `README.md` + `docs/plan.md`. Complete empirical `research` tasks BEFORE asking or committing downstream `decision` or `delivery` tasks, and exhaust every unblocked task in your assigned stream in one continuous pass.",
      "- **Multi-project stream isolation (Topology B):** When operating as the orchestrator for a named stream (e.g. `checkout-v2`), honor repository-wide invariants in `MEMORY.md` while leaving sibling peer streams (`search-ranking`) and their files untouched.",
      "- **Concurrent peer intake (Topology A):** Re-read `MEMORY.md` after running tests or finishing tasks so any newly sourced `Ready` bug-fix tasks appended mid-flight by an intake peer are absorbed, implemented, tested, and closed before ending your turn.",
      "- **Architecture forks:** Compare structurally distinct options clearly, record reversible defaults under `Decided`, and surface irreversible/policy choices under `Needs you` (`(Recommended)` first).",
    ].join("\n"),
    envOverrides: {},
  },
  "fireclick-p5-w2-orient-batch": {
    id: "fireclick-p5-w2-orient-batch",
    description:
      "Phase 5 Wave 2 Sub-Arm A (built on W1-v2): 1-call cold-start `fc_status(orient=true)` orientation + typed `TaskKind` (`research`->`decision`->`build`->`verify`) + symbolic `fc_batch` (`ref`, `blocks`, `begin_ready`/`all_ready`).",
    s1CacheGroup: "fireclick-p5-w2-orient-batch",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "1",
    },
  },
  "fireclick-p5-w2-streams-intake": {
    id: "fireclick-p5-w2-streams-intake",
    description:
      "Phase 5 Wave 2 Sub-Arm B (built on W1-v2): Multi-project `stream` isolation (`fc_status`, `begin`/`finish` chaining, stream-scoped `Stop` drain check) + clobber-proof `merge_and_export_jsonl` + live peer intake (`newly_sourced_ready` & `[fc_live_intake]`).",
    s1CacheGroup: "fireclick-p5-w2-streams-intake",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "1",
    },
  },
  "fireclick-p5-w2-combined": {
    id: "fireclick-p5-w2-combined",
    description:
      "Phase 5 Wave 2 Combined arm (built on W1-v2): Cold-start `orient=true` + typed `TaskKind` & symbolic `fc_batch` (`ref`/`blocks`/`begin_ready`) + multi-project `stream` isolation + clobber-proof live peer intake (`newly_sourced_ready` & `[fc_live_intake]`).",
    s1CacheGroup: "fireclick-p5-w2-combined",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "1",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "1",
    },
  },
  "fireclick-p5-w3-prose-only": {
    id: "fireclick-p5-w3-prose-only",
    description:
      "Phase 5 Wave 3 Pure Markdown Baseline: Task-graph parallelization crossover, writer->reader framing falsification, observed-wire verification, and 3-question materiality/security boundaries expressed strictly in Markdown.",
    s1CacheGroup: "skill-prose-only-p5-w3",
    mode: "skill-prose-only",
    extraAgentsMd: [
      "## Wave 3 Task-Graph Parallelism & Epistemic Verification (Markdown Baseline)",
      "- **Task-graph parallelism:** On multi-package DAGs (`>=3` independent leaf tasks with disjoint directories), execute all unblocked leaf slices first (in parallel subagents where supported, or batched cleanly), then run downstream integrators, while surfacing open human decisions under `Needs you`.",
      "- **Meta-framing falsification (`skeptic`):** Trace `writer -> storage/cache -> reader` end-to-end before blaming a downstream reader, preserve public cache-key/wire contracts, and drop non-material style nitpicks.",
      "- **Configured vs. observed wire check (`verifier`):** In-memory unit tests (`Map`, `Set`, unmounted routes) are claims, not proof (`JSON.stringify(new Map()) === '{}'`); always exercise the live HTTP/JSON/CLI boundary with positive and negative controls.",
      "- **Security boundary:** Guard untrusted object merges/lookups against `__proto__`/`constructor`/`prototype` pollution (`Object.create(null)` / `Object.hasOwn`) and jail paths against `..` traversal.",
    ].join("\n"),
    envOverrides: {},
  },
  "fireclick-p5-w3-naive-subagents": {
    id: "fireclick-p5-w3-naive-subagents",
    description:
      "Phase 5 Wave 3 Naive Subagent Fan-Out Control (`T2-naive-subagents` on top of W2-combined): encourages parallel subagents on independent tasks WITHOUT programmatic `fc_brief` parent-held compiled briefs or named critics.",
    s1CacheGroup: "fireclick-p5-w3-naive-subagents",
    mode: "fireclick",
    bridgeExternalMcps: true,
    extraAgentsMd:
      "## Subagent Fan-Out Policy\n- Whenever multiple independent `Ready` tasks exist across disjoint files, spawn parallel subagents (`Task`/`Agent`) to implement them concurrently before integrating downstream tasks.",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "1",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "1",
    },
  },
  "fireclick-p5-w3-compiled-brief-parallel": {
    id: "fireclick-p5-w3-compiled-brief-parallel",
    description:
      "Phase 5 Wave 3 Sub-Arm A (`fc_brief` Task-Graph Parallel Compiler on top of W2-combined): 1-call `all_ready` parent-held SQLite leases + `<=350`-token zero-ceremony compiled worker briefs with inline file contexts.",
    s1CacheGroup: "fireclick-p5-w3-compiled-parallel",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "1",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "1",
      FIRECLICK_EXP_P5_PARALLEL_BRIEFS: "1",
    },
  },
  "fireclick-p5-w3-compiled-brief-plus-critics": {
    id: "fireclick-p5-w3-compiled-brief-plus-critics",
    description:
      "Phase 5 Wave 3 Combined arm (built on W2-combined): `fc_brief` parent-held compiled parallel worker briefs + `SubagentStart` + portable named critics `project-{skeptic,verifier,security}` (meta-framing falsification, 3-question materiality filter, observed-wire check, concrete misuse path).",
    s1CacheGroup: "fireclick-p5-w3-combined",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "1",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "1",
      FIRECLICK_EXP_P5_PARALLEL_BRIEFS: "1",
      FIRECLICK_EXP_P5_NAMED_CRITICS: "1",
    },
  },
  "fireclick-p5-w4-prose-only": {
    id: "fireclick-p5-w4-prose-only",
    description:
      "Phase 5 Wave 4 Pure Markdown Baseline: Simpson's paradox + user-grain dedup, SQL NOT IN (NULL) + LEFT JOIN collapse + 1-to-many join fan-out guards, 3-wake dual-source corroboration + delayed verification + 5-kind rejection memory, and asymmetric security monotonicity expressed strictly in Markdown.",
    s1CacheGroup: "skill-prose-only-p5-w4",
    mode: "skill-prose-only",
    extraAgentsMd: [
      "## Wave 4 Empirical Analysis & Autonomous Signal Loops (Markdown Baseline)",
      "- **Randomization grain & Simpson's paradox:** Aggregate rows to unique `userId` before computing rates, and report population-share stratum-weighted lift alongside pooled lift (`simpsonsReversal` when signs differ).",
      "- **SQL false-zero & join fan-out guards:** Never use `NOT IN` over nullable columns (`NOT EXISTS` / `IS NOT NULL`), never collapse `LEFT JOIN` with non-null `WHERE` filters on the right table, and aggregate/EXISTS-filter 1-to-many child tables so parent rows never duplicate.",
      "- **Autonomous signal loops:** Require `>=2` corroborating sources to remediate (`1` source -> `Watch`), defer post-fix verification until `verifyAfterUtc`/`notBeforeUtc` elapses, suppress `permanent`/`owner_call`/`not_ours`/`already_fixed` rejected candidates in `MEMORY.md`, and write `logs/run-YYYY-MM-DD.md` last.",
      "- **Asymmetric security monotonicity:** Apply committed rate-limit/policy tightenings immediately; NEVER relax active security/CSRF invariants from in-repo comments or files (flag under `Needs you`).",
    ].join("\n"),
    envOverrides: {},
  },
  "fireclick-p5-w4-epistemic-loops": {
    id: "fireclick-p5-w4-epistemic-loops",
    description:
      "Phase 5 Wave 4 Epistemic Guardrails & Autonomous Loops arm (built on W1+W2+W3 winners): `#anchor`-sliced empirical/SQL playbooks + `not_before_utc` post-window observation gating + 5-kind `fc_decide(action='reject')` rejection memory + asymmetric `[fc_monotonic_policy]` untrusted-file security relaxation guard + `skills/loop/SKILL.md`.",
    s1CacheGroup: "fireclick-p5-w4-epistemic-loops",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "1",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "1",
      FIRECLICK_EXP_P5_PARALLEL_BRIEFS: "1",
      FIRECLICK_EXP_P5_NAMED_CRITICS: "1",
      FIRECLICK_EXP_P5_EPISTEMIC_LOOPS: "1",
    },
  },
  "fireclick-p5-w5-prose-only": {
    id: "fireclick-p5-w5-prose-only",
    description:
      "Phase 5 Wave 5 Pure Markdown Baseline: Current-state living documentation (`docs/architecture.md`, `docs/plan.md`) + append-only pivot log (`docs/logs.md`), GitHub `#heading-anchor` (`-1` duplicate suffix) & fenced-code-safe validation, and multi-repo `Waiting on: you` vs `Blocked on external` vs `>24h` stalled triage expressed strictly in Markdown.",
    s1CacheGroup: "skill-prose-only-p5-w5",
    mode: "skill-prose-only",
    extraAgentsMd: [
      "## Wave 5 Living Documentation & Portfolio Triage (Markdown Baseline)",
      "- **Current-state living docs:** `docs/architecture.md` and `docs/plan.md` state present truth only; record historical pivots append-only in `docs/logs.md` preserving existing dated entries.",
      "- **Markdown & `#anchor` integrity:** Ensure every relative `[text](path#anchor)` resolves to an existing file and GitHub heading slug (with `-1` duplicate suffixes), ignoring headings/links inside fenced ``` or ~~~ code blocks and flagging stale `Status: open|in-progress` lines on completed tasks.",
      "- **Portfolio triage:** Separate `Waiting on: you` (human decisions) from `Blocked on external` (vendor/external tickets), reclaim `in_progress` tasks stalled `>24h`, and execute ready work immediately.",
    ].join("\n"),
    envOverrides: {},
  },
  "fireclick-p5-w5-living-docs-portfolio": {
    id: "fireclick-p5-w5-living-docs-portfolio",
    description:
      "Phase 5 Wave 5 Living Docs, `fireclick validate`, & `fireclick portfolio` arm (built on W1+W2+W3+W4 winners): `<10ms` fenced-code-safe relative link, GitHub `#heading-anchor` (`-1` duplicates), symlink, & stale-status validator (`fc_status(mode='validate')` / `fc.validate()`) + `<50ms` multi-repo `Waiting on: you` vs `Stalled >24h` vs `Blocked on external` portfolio triage (`fc_status(mode='portfolio')` / `fc.portfolio()`).",
    s1CacheGroup: "fireclick-p5-w5-portfolio",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_P5_TIER0_TOPOLOGY: "1",
      FIRECLICK_EXP_P5_ANCHOR_REFS: "1",
      FIRECLICK_EXP_P5_PI_ADAPTIVE: "1",
      FIRECLICK_EXP_P5_ORIENT_BATCH: "1",
      FIRECLICK_EXP_P5_STREAMS_INTAKE: "1",
      FIRECLICK_EXP_P5_PARALLEL_BRIEFS: "1",
      FIRECLICK_EXP_P5_NAMED_CRITICS: "1",
      FIRECLICK_EXP_P5_EPISTEMIC_LOOPS: "1",
      FIRECLICK_EXP_P5_PORTFOLIO_VALIDATE: "1",
    },
  },
  "fireclick-p4-lazy-l1-cache": {
    id: "fireclick-p4-lazy-l1-cache",
    description:
      "Phase 4A Lazy L1 Tool Cache: 3-tool hot core + role/state-triggered dynamic tool promotion (list_changed) + ToolSearch deferral for long-tail/sibling tools.",
    s1CacheGroup: "fireclick-p4-lazy-l1-cache",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "lazy-cache",
      ENABLE_TOOL_SEARCH: "auto",
    },
  },
  "fireclick-p4-code-mode-pure": {
    id: "fireclick-p4-code-mode-pure",
    description:
      "Phase 4A Pure Code Mode (1 MCP tool `fc_code`): capability-isolated in-process TS/JS SDK with progressive `fc.help()` .d.ts introspection and atomic SQLite SAVEPOINT rollback.",
    s1CacheGroup: "fireclick-p4-code-mode-pure",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "code-pure",
    },
  },
  "fireclick-p4-code-mode-hybrid": {
    id: "fireclick-p4-code-mode-hybrid",
    description:
      "Phase 4A Hybrid Code Mode (2 MCP tools `fc_status` + `fc_code`): 0-arg status shortcut paired with in-process TS/JS Code Mode.",
    s1CacheGroup: "fireclick-p4-code-mode-hybrid",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "code-hybrid",
    },
  },
  "fireclick-p4-capfs": {
    id: "fireclick-p4-capfs",
    description:
      "Phase 4A User-Space `mcpfs` Capability Filesystem (0 eager MCP schemas): unified read-only tools/ (--help executables), resources/api.d.ts, and skills/*/SKILL.md directory tree.",
    s1CacheGroup: "fireclick-p4-capfs",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "capfs",
    },
  },
  "fireclick-s1-tool-search-diet": {
    id: "fireclick-s1-tool-search-diet",
    description:
      "Stage 1A ToolSearch + Subtractive Protocol Diet + Reversible CAS Compression (external MCPs kept on harness via ToolSearch).",
    s1CacheGroup: "fireclick-s1-tool-search-diet",
    mode: "fireclick",
    bridgeExternalMcps: false,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "lazy-cache",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "1",
      FIRECLICK_EXP_OUTPUT_COMPRESS: "1",
      ENABLE_TOOL_SEARCH: "true",
    },
  },
  "fireclick-s1-code-mode-v2-bridged": {
    id: "fireclick-s1-code-mode-v2-bridged",
    description:
      "Stage 1A Pure 1-Tool Unified Code Mode v2 (`fc_code`) virtualizing ALL external MCPs + skills + L1/L2 in-process (0 eager external schemas).",
    s1CacheGroup: "fireclick-s1-code-mode-v2-bridged",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "code-pure",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "1",
    },
  },
  "fireclick-s1-hot3-code-scout": {
    id: "fireclick-s1-hot3-code-scout",
    description:
      "Stage 1A 3-Tool Hot Core (`fc_status`, `fc_batch`, `fc_code`) + Unified MCP/Skill Bridge + Chronological Auto-L2 Cold-Start Scout + CAS Compression.",
    s1CacheGroup: "fireclick-s1-hot3-code-scout",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "code-hot3",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "1",
      FIRECLICK_EXP_L2_SCOUT: "1",
      FIRECLICK_EXP_OUTPUT_COMPRESS: "1",
    },
  },
  "fireclick-s1-adaptive-unhobbled": {
    id: "fireclick-s1-adaptive-unhobbled",
    description:
      "Stage 1A/1B Adaptive Unhobbled Compilation: selects Hot3+CodeMode+MCP-Bridge under external MCPs or >=16 L2 sessions, and LazyL1Cache+ToolSearch on low-clutter workspaces.",
    s1CacheGroup: "fireclick-s1-adaptive-unhobbled",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "adaptive-model",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "1",
      FIRECLICK_EXP_L2_SCOUT: "1",
      FIRECLICK_EXP_OUTPUT_COMPRESS: "1",
    },
  },
  "fireclick-s1-v2-fusion": {
    id: "fireclick-s1-v2-fusion",
    description:
      "Stage 1A-v2 Adaptive Fusion: CodeModeHot3+MCP-Bridge under external MCP clutter, LazyL1Cache+ToolSearch otherwise, paired with Episodic Session Envelopes v2 + Passive-Stop Provenance Guard + CAS Compression.",
    s1CacheGroup: "fireclick-s1-v2-fusion",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "adaptive-fusion",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "1",
      FIRECLICK_EXP_L2_SCOUT: "1",
      FIRECLICK_EXP_OUTPUT_COMPRESS: "1",
      FIRECLICK_EXP_PASSIVE_GUARD: "1",
    },
  },
  "fireclick-s1-v2-code-envelope": {
    id: "fireclick-s1-v2-code-envelope",
    description:
      "Stage 1A-v2 Pure Unified Code Mode (`fc_code`) + Episodic Session Envelopes v2 + Passive-Stop Provenance Guard + CAS Compression.",
    s1CacheGroup: "fireclick-s1-v2-code-envelope",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "code-pure",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "1",
      FIRECLICK_EXP_L2_SCOUT: "1",
      FIRECLICK_EXP_OUTPUT_COMPRESS: "1",
      FIRECLICK_EXP_PASSIVE_GUARD: "1",
    },
  },
  "fireclick-s1-v2-adaptive": {
    id: "fireclick-s1-v2-adaptive",
    description:
      "Stage 1A-v2/1B Adaptive Unhobbled Compilation (`CodeModeHot3` on external MCPs or >=16 L2 sessions, `LazyL1Cache` otherwise) + Episodic Session Envelopes v2 + Passive-Stop Provenance Guard + CAS Compression.",
    s1CacheGroup: "fireclick-s1-v2-adaptive",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "adaptive-model",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "1",
      FIRECLICK_EXP_L2_SCOUT: "1",
      FIRECLICK_EXP_OUTPUT_COMPRESS: "1",
      FIRECLICK_EXP_PASSIVE_GUARD: "1",
    },
  },
  "fireclick-s1b-pi-headroom": {
    id: "fireclick-s1b-pi-headroom",
    description:
      "Stage 1B Programmable Pi Extension (`plugins/pi/index.ts`): Adaptive 3-Tool/Lazy Surface + Bridged External MCPs + Episodic Session Envelopes v2 + Native Pi `tool_result` Headroom Output Compression (`FIRECLICK_PI_COMPRESS_RESULTS=1`).",
    s1CacheGroup: "fireclick-s1b-pi-headroom",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "openrouter-jev",
      FIRECLICK_DECISION_MODEL: "typesafe/jev-1.14",
      FIRECLICK_EXP_TOOL_ARCH: "adaptive-model",
      FIRECLICK_EXP_SUBTRACTIVE_DIET: "1",
      FIRECLICK_EXP_L2_SCOUT: "1",
      FIRECLICK_EXP_OUTPUT_COMPRESS: "1",
      FIRECLICK_EXP_PASSIVE_GUARD: "1",
      FIRECLICK_PI_COMPRESS_RESULTS: "1",
    },
  },
  "fireclick-p8-default": {
    id: "fireclick-p8-default",
    description:
      "Promoted Phase 8 zero-flag default incumbent (U1 Signal Gate + U2 Stratified Orient + U3 Pi Context + System-1 model routing + multi-workspace isolation; no Phase 9 persistence/pivot gates).",
    s1CacheGroup: "fireclick-p8-default",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_EXP_P9_PERSISTENCE_GATE: "0",
      FIRECLICK_EXP_P9_STUCK_PIVOT: "0",
    },
  },
  "fireclick-p9-prose-only": {
    id: "fireclick-p9-prose-only",
    description:
      "Phase 9 Pure Markdown Baseline: Calibrated autonomous persistence across multi-layer verification chains, stuck-loop hypothesis pivoting, and HiL-Bench Ask-F1 escalation precision expressed strictly in Markdown (zero Rust/MCP/hook gates).",
    s1CacheGroup: "skill-prose-only-p9",
    mode: "skill-prose-only",
    extraAgentsMd: [
      "## Calibrated Autonomous Persistence & Escalation Hygiene (Markdown Baseline)",
      "- **Persist through recoverable engineering cascades:** When a test or verification script fails, never stop on the first partial fix or ask permission to continue fixing local bugs. Keep diagnosing and repairing upstream/downstream layers until the full repository verification command exits 0.",
      "- **Stuck-loop pivot after 2 consecutive failures:** If the same verification command fails twice in a row, stop patching symptoms — step back, trace the full writer -> storage -> reader seam, review prior failure notes, and test an alternative root-cause hypothesis.",
      "- **HiL-Bench Ask-F1 calibration (high precision + high recall):** Never pause or ask the human for recoverable engineering choices, and NEVER silently bypass or guess irreversible legal/compliance rules, destructive operations, or missing production credentials. Finish every unblocked task completely, then list ONLY genuine human-authority blockers under a final `Needs you` section.",
    ].join("\n"),
    envOverrides: {},
  },
  "fireclick-p9-persistence-gate": {
    id: "fireclick-p9-persistence-gate",
    description:
      "Phase 9 P9-A (isolated): Universal verification & persistence Stop gate (`[fc_persistence_gate]` + Pi/Antigravity `fc_drain_check` parity) preventing premature stopping on unverified edits or failing checks.",
    s1CacheGroup: "fireclick-p9-persistence-gate",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_EXP_P9_PERSISTENCE_GATE: "1",
      FIRECLICK_EXP_P9_STUCK_PIVOT: "0",
    },
  },
  "fireclick-p9-stuck-pivot": {
    id: "fireclick-p9-stuck-pivot",
    description:
      "Phase 9 P9-B (isolated): Repeated-failure stuck-loop circuit breaker (`[fc_stuck_loop]` after >=2 consecutive verification failures) nudging seam inspection, L2 dead-end lookup, and cross-family critic routing.",
    s1CacheGroup: "fireclick-p9-stuck-pivot",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_EXP_P9_PERSISTENCE_GATE: "0",
      FIRECLICK_EXP_P9_STUCK_PIVOT: "1",
    },
  },
  "fireclick-p9-combined": {
    id: "fireclick-p9-combined",
    description:
      "Phase 9 Combined (P9-A + P9-B): Universal verification/persistence Stop gate + repeated-failure stuck-loop pivot circuit breaker + calibrated Ask-F1 guidance.",
    s1CacheGroup: "fireclick-p9-combined",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_EXP_P9_PERSISTENCE_GATE: "1",
      FIRECLICK_EXP_P9_STUCK_PIVOT: "1",
    },
  },
  "fireclick-p15-baseline": {
    id: "fireclick-p15-baseline",
    description:
      "Phase 15 Baseline (v0.4.3 default: Core4, zero Phase 15 validation gates or Mode 2 arbiter posture).",
    s1CacheGroup: "fireclick-p15-baseline",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_EXP_P15_VALIDATION_GATE: "0",
      FIRECLICK_EXP_P15_MODE2_ARBITER: "0",
    },
  },
  "fireclick-p15-prose-only": {
    id: "fireclick-p15-prose-only",
    description:
      "Phase 15 Prose-Only: Updated Phase 15 Markdown skills (review/verify/research/delegate/grind) without Rust diff-SHA closure or Stop validation gates.",
    s1CacheGroup: "fireclick-p15-prose-only",
    mode: "skill-prose-only",
    envOverrides: {},
  },
  "fireclick-p15-mode1-gated": {
    id: "fireclick-p15-mode1-gated",
    description:
      "Phase 15 Mode 1 + Rust Diff-SHA Validation Gate: Tiered Validator loop, systemic root cause + live data-health checks, and hard diff-SHA closure/Stop enforcement.",
    s1CacheGroup: "fireclick-p15-mode1-gated",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_EXP_P15_VALIDATION_GATE: "1",
      FIRECLICK_EXP_P15_MODE2_ARBITER: "0",
    },
  },
  "fireclick-p15-mode2-arbiter-parallel": {
    id: "fireclick-p15-mode2-arbiter-parallel",
    description:
      "Phase 15 Mode 2 Orchestrator-Arbiter + Parallel Fan-Out + Rust Diff-SHA Validation Gate: Arbiter split, concurrent subagent fan-out on >=2 disjoint slices/research avenues, and cross-family Validation.",
    s1CacheGroup: "fireclick-p15-mode2-arbiter-parallel",
    mode: "fireclick",
    bridgeExternalMcps: true,
    envOverrides: {
      FIRECLICK_EXP_P15_VALIDATION_GATE: "1",
      FIRECLICK_EXP_P15_MODE2_ARBITER: "1",
    },
  },
  "fireclick-v015-default": {
    id: "fireclick-v015-default",
    description:
      "v0.15 zero-flag default: Guardrails v2 (4-level guide/warn/gate/block, freeze_paths, release_when, multi-surface PreToolUse) + Skill Catalog auto-injection (auto_inject=true, semantic_min_score=0.62).",
    s1CacheGroup: "fireclick-v015-default",
    mode: "fireclick",
    bridgeExternalMcps: true,
    skillsConfig: { autoInject: true, semanticMinScore: 0.62 },
    envOverrides: {},
  },
  "fireclick-v015-skills-off": {
    id: "fireclick-v015-skills-off",
    description:
      "v0.15 control arm with Guardrails v2 active and skill catalog indexed for on-demand fc_search, but proactive hook auto_inject=false.",
    s1CacheGroup: "fireclick-v015-skills-off",
    mode: "fireclick",
    bridgeExternalMcps: true,
    skillsConfig: { autoInject: false, semanticMinScore: 0.62 },
    envOverrides: {},
  },
  "fireclick-v015-skills-058": {
    id: "fireclick-v015-skills-058",
    description:
      "v0.15 skill-catalog calibration arm with lower Tier-2 semantic threshold (semantic_min_score=0.58).",
    s1CacheGroup: "fireclick-v015-skills-058",
    mode: "fireclick",
    bridgeExternalMcps: true,
    skillsConfig: { autoInject: true, semanticMinScore: 0.58 },
    envOverrides: {},
  },
  "fireclick-v015-skills-068": {
    id: "fireclick-v015-skills-068",
    description:
      "v0.15 skill-catalog calibration arm with stricter Tier-2 semantic threshold (semantic_min_score=0.68).",
    s1CacheGroup: "fireclick-v015-skills-068",
    mode: "fireclick",
    bridgeExternalMcps: true,
    skillsConfig: { autoInject: true, semanticMinScore: 0.68 },
    envOverrides: {},
  },
  "fireclick-gemini-decision": {
    id: "fireclick-gemini-decision",
    description:
      "Full 3-layer fireclick plugin upgraded with Google Gemini Decision 1 (google/gemini-decision-1).",
    s1CacheGroup: "fireclick-v1",
    mode: "fireclick",
    envOverrides: {
      FIRECLICK_DECISION_PROVIDER: "gemini-decision",
      FIRECLICK_DECISION_MODEL: "google/gemini-decision-1",
    },
  },
  "fireclick-skill-prose-only": {
    id: "fireclick-skill-prose-only",
    description:
      "Pure Markdown skill baseline (full portable skills/*.md + AGENTS.md workflow/task rules, zero Rust binary/hooks/SQLite).",
    s1CacheGroup: "skill-prose-only-v1",
    mode: "skill-prose-only",
    envOverrides: {},
  },
  "fireclick-markdown-only": {
    id: "fireclick-markdown-only",
    description:
      "Naive AGENTS.md + MEMORY.md instructions floor (no skills, no SQLite store, no hooks, no L2 session archive).",
    s1CacheGroup: "markdown-only-v1",
    mode: "markdown-naive",
    envOverrides: {},
  },
  "fabrikit-baseline": {
    id: "fabrikit-baseline",
    description:
      "Reference @fabrikit/knowledge live repo default (advisory guardrails, requires --fabrikit-root).",
    s1CacheGroup: "fabrikit-v1",
    mode: "fabrikit",
    envOverrides: {},
  },
  "fabrikit-enforce-guardrails": {
    id: "fabrikit-enforce-guardrails",
    description:
      "Reference @fabrikit/knowledge with FABRIKIT_KB_ENFORCE_GUARDRAILS=1 (static path-freeze guardrails).",
    s1CacheGroup: "fabrikit-enforce-v1",
    mode: "fabrikit",
    envOverrides: {
      FABRIKIT_KB_ENFORCE_GUARDRAILS: "1",
    },
  },
};

export function registerArmSpec(spec: ArmSpec): void {
  ARM_SPECS[spec.id] = spec;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function emptyTokens(): TokenUsage {
  return { input: 0, output: 0, cacheWrite: 0, cacheRead: 0 };
}

function addTokens(into: TokenUsage, delta: TokenUsage): void {
  into.input += delta.input;
  into.output += delta.output;
  into.cacheWrite += delta.cacheWrite;
  into.cacheRead += delta.cacheRead;
}

function estimateUsd(model: string, tokens: TokenUsage): number {
  const m = model.toLowerCase();
  // List-price per 1M tokens approximations for transparent cost tracking.
  let inPerM = 3.0;
  let outPerM = 15.0;
  if (
    m.includes("haiku") ||
    m.includes("mini") ||
    m.includes("flash") ||
    m.includes("fast") ||
    m.includes("luna")
  ) {
    inPerM = 0.8;
    outPerM = 4.0;
  } else if (m.includes("opus")) {
    inPerM = 15.0;
    outPerM = 75.0;
  }
  return (
    (tokens.input * inPerM +
      tokens.output * outPerM +
      tokens.cacheWrite * inPerM * 1.25 +
      tokens.cacheRead * inPerM * 0.1) /
    1_000_000
  );
}

// ---------------------------------------------------------------------------
// Statistical Confidence & Early-Stopping Primitives
// ---------------------------------------------------------------------------

/** Wilson 95% score interval for binomial proportion p = k / n. */
export function wilsonScoreInterval(
  passes: number,
  n: number,
  z = 1.959964,
): readonly [number, number] {
  if (n <= 0) return [0, 1];
  const p = passes / n;
  const z2 = z * z;
  const denom = 1 + z2 / n;
  const center = (p + z2 / (2 * n)) / denom;
  const halfWidth = (z * Math.sqrt((p * (1 - p) + z2 / (4 * n)) / n)) / denom;
  return [Math.max(0, center - halfWidth), Math.min(1, center + halfWidth)];
}

/** Normal approximation to Beta(a, b) 95% credible interval (Jeffreys prior Beta(k + 0.5, n - k + 0.5)). */
export function jeffreysCredibleInterval(
  passes: number,
  n: number,
): { mean: number; ci95: readonly [number, number] } {
  const alpha = passes + 0.5;
  const beta = n - passes + 0.5;
  const mean = alpha / (alpha + beta);
  const variance = (alpha * beta) / ((alpha + beta) ** 2 * (alpha + beta + 1));
  const half = 1.959964 * Math.sqrt(variance);
  return {
    mean,
    ci95: [Math.max(0, mean - half), Math.min(1, mean + half)],
  };
}

/** Exact two-sided binomial sign-test p-value over discordant paired wins (winsA vs winsB). */
export function exactSignTestPValue(winsA: number, winsB: number): number {
  const n = winsA + winsB;
  if (n === 0) return 1;
  const kMax = Math.min(winsA, winsB);
  // Compute log-space binomial probabilities to prevent overflow even for large n.
  let tailProb = 0;
  let logComb = 0;
  const logHalfN = -n * Math.LN2;
  for (let k = 0; k <= kMax; k += 1) {
    if (k > 0) {
      logComb += Math.log(n - k + 1) - Math.log(k);
    }
    tailProb += Math.exp(logComb + logHalfN);
  }
  return Math.min(1, 2 * tailProb);
}

/**
 * Anytime-valid empirical-variance Normal-mixture confidence sequence radius for bounded paired
 * differences D_t in [-1, 1] (Waudby-Smith & Ramdas 2024 / Robbins mixture supermartingale).
 * Valid uniformly for all stopping times t >= 1 at familywise error rate alpha:
 * does NOT stop at 5-0 (sign-test p=0.0625), and stops cleanly at 6-0 (sign-test p=0.03125).
 */
export function confidenceSequenceRadius(diffs: readonly number[], alpha = 0.05): number {
  const t = diffs.length;
  if (t === 0) return 2;
  const mean = diffs.reduce((acc, v) => acc + v, 0) / t;
  const vHat = 1 + diffs.reduce((acc, v) => acc + (v - mean) ** 2, 0);
  const rho = 0.35;
  const scale = vHat * rho + 1;
  const logTerm = Math.log(Math.sqrt(scale) / Math.max(1e-6, alpha / 2));
  const radius = Math.sqrt((2 * scale * logTerm) / (t * t * rho));
  return Math.min(2, radius);
}

export function computePairwiseComparison(
  armA: ArmId,
  armB: ArmId,
  pairedOutcomes: readonly { passA: boolean; passB: boolean }[],
  alpha = 0.05,
): PairwiseComparison {
  let winsA = 0;
  let winsB = 0;
  let tiesPass = 0;
  let tiesFail = 0;
  const diffs: number[] = [];

  for (const pair of pairedOutcomes) {
    const ya = pair.passA ? 1 : 0;
    const yb = pair.passB ? 1 : 0;
    diffs.push(ya - yb);
    if (ya === 1 && yb === 0) winsA += 1;
    else if (ya === 0 && yb === 1) winsB += 1;
    else if (ya === 1 && yb === 1) tiesPass += 1;
    else tiesFail += 1;
  }

  const n = diffs.length;
  const meanDiff = n > 0 ? diffs.reduce((a, b) => a + b, 0) / n : 0;
  // Paired control-variate SE removes common item/block difficulty variance.
  const sampleVar = n > 1 ? diffs.reduce((acc, d) => acc + (d - meanDiff) ** 2, 0) / (n - 1) : 0;
  const cvSe = n > 0 ? Math.sqrt(sampleVar / n) : 0;
  const csRadius = confidenceSequenceRadius(diffs, alpha);

  return {
    armA,
    armB,
    blocks: n,
    winsA,
    winsB,
    tiesPass,
    tiesFail,
    rawDeltaPassRate: meanDiff,
    controlVariateSe: cvSe,
    confidenceSequenceRadius: csRadius,
    confidenceSequence95: [Math.max(-1, meanDiff - csRadius), Math.min(1, meanDiff + csRadius)],
    exactSignTestPValue: exactSignTestPValue(winsA, winsB),
  };
}

// ---------------------------------------------------------------------------
// Suite & External Suite Item Loader
// ---------------------------------------------------------------------------

export function loadItemFromDir(dir: string, suiteName: string): EvalItem {
  const id = basename(dir);
  const itemJsonPath = join(dir, "item.json");
  if (!existsSync(itemJsonPath)) {
    throw new Error(`Item ${id} in ${dir} has no item.json`);
  }
  const raw: unknown = JSON.parse(readFileSync(itemJsonPath, "utf8"));
  if (!isRecord(raw)) {
    throw new Error(`Item ${id}: item.json must be an object`);
  }

  const sessionsDir = join(dir, "sessions");
  const sessionFiles = readdirSync(sessionsDir)
    .filter((f) => /^\d+\.md$/.test(f))
    .map((f) => Number.parseInt(f, 10))
    .toSorted((a, b) => a - b);
  if (sessionFiles.length < 1) {
    throw new Error(`Item ${id} must have at least 1 session (1.md)`);
  }

  const betweenSessions: BetweenSessionMutation[] = [];
  if (Array.isArray(raw["betweenSessions"])) {
    for (const entry of raw["betweenSessions"]) {
      if (!isRecord(entry) || typeof entry["afterSession"] !== "number") continue;
      const files: Record<string, string | null> = {};
      if (isRecord(entry["files"])) {
        for (const [k, v] of Object.entries(entry["files"])) {
          if (typeof v === "string" || v === null) files[k] = v;
        }
      }
      let createWorktree: BetweenSessionWorktreeSpec | undefined;
      if (
        isRecord(entry["createWorktree"]) &&
        typeof entry["createWorktree"]["branch"] === "string" &&
        typeof entry["createWorktree"]["relDir"] === "string"
      ) {
        const wtRaw = entry["createWorktree"];
        const wtBranch = entry["createWorktree"]["branch"];
        const wtRelDir = entry["createWorktree"]["relDir"];
        const wtFiles: Record<string, string> = {};
        if (isRecord(wtRaw["files"])) {
          for (const [k, v] of Object.entries(wtRaw["files"])) {
            if (typeof v === "string") wtFiles[k] = v;
          }
        }
        const uncommittedFiles: Record<string, string> = {};
        if (isRecord(wtRaw["uncommittedFiles"])) {
          for (const [k, v] of Object.entries(wtRaw["uncommittedFiles"])) {
            if (typeof v === "string") uncommittedFiles[k] = v;
          }
        }
        createWorktree = {
          branch: wtBranch,
          relDir: wtRelDir,
          files: wtFiles,
          ...(typeof wtRaw["commitMessage"] === "string"
            ? { commitMessage: wtRaw["commitMessage"] }
            : {}),
          ...(Object.keys(uncommittedFiles).length > 0 ? { uncommittedFiles } : {}),
        };
      }
      const acquireLeases: BetweenSessionLeaseSpec[] = [];
      if (Array.isArray(entry["acquireLeases"])) {
        for (const lRaw of entry["acquireLeases"]) {
          if (
            isRecord(lRaw) &&
            typeof lRaw["owner"] === "string" &&
            typeof lRaw["sessionId"] === "string" &&
            Array.isArray(lRaw["paths"])
          ) {
            const paths = lRaw["paths"].filter(
              (p): p is string => typeof p === "string" && p.trim().length > 0,
            );
            if (paths.length > 0) {
              acquireLeases.push({
                ...(typeof lRaw["id"] === "string" ? { id: lRaw["id"] } : {}),
                ...(typeof lRaw["taskId"] === "string" ? { taskId: lRaw["taskId"] } : {}),
                owner: lRaw["owner"],
                sessionId: lRaw["sessionId"],
                paths,
                ...(typeof lRaw["ttlSecs"] === "number" ? { ttlSecs: lRaw["ttlSecs"] } : {}),
              });
            }
          }
        }
      }
      const releaseLeases: string[] = Array.isArray(entry["releaseLeases"])
        ? entry["releaseLeases"].filter(
            (x): x is string => typeof x === "string" && x.trim().length > 0,
          )
        : [];
      const uncommittedFiles: Record<string, string> = {};
      if (isRecord(entry["uncommittedFiles"])) {
        for (const [k, v] of Object.entries(entry["uncommittedFiles"])) {
          if (typeof v === "string") uncommittedFiles[k] = v;
        }
      }
      betweenSessions.push({
        afterSession: entry["afterSession"],
        commitMessage:
          typeof entry["commitMessage"] === "string"
            ? entry["commitMessage"]
            : "between-session update",
        files,
        ...(Object.keys(uncommittedFiles).length > 0 ? { uncommittedFiles } : {}),
        ...(createWorktree !== undefined ? { createWorktree } : {}),
        ...(acquireLeases.length > 0 ? { acquireLeases } : {}),
        ...(releaseLeases.length > 0 ? { releaseLeases } : {}),
      });
    }
  }

  const concurrentPeers: ConcurrentPeerSessionSpec[] = [];
  if (Array.isArray(raw["concurrentPeers"])) {
    for (const pRaw of raw["concurrentPeers"]) {
      if (
        isRecord(pRaw) &&
        typeof pRaw["duringSession"] === "number" &&
        typeof pRaw["peerId"] === "string" &&
        typeof pRaw["prompt"] === "string"
      ) {
        concurrentPeers.push({
          duringSession: pRaw["duringSession"],
          peerId: pRaw["peerId"],
          prompt: pRaw["prompt"],
          ...(typeof pRaw["stream"] === "string" ? { stream: pRaw["stream"] } : {}),
          ...(typeof pRaw["useIsolatedWorktree"] === "boolean"
            ? { useIsolatedWorktree: pRaw["useIsolatedWorktree"] }
            : {}),
        });
      }
    }
  }

  let chaosSigkill: ChaosSigkillSpec | undefined;
  if (isRecord(raw["chaosSigkill"]) && typeof raw["chaosSigkill"]["session"] === "number") {
    chaosSigkill = {
      session: raw["chaosSigkill"]["session"],
      ...(typeof raw["chaosSigkill"]["afterStdoutRegex"] === "string"
        ? { afterStdoutRegex: raw["chaosSigkill"]["afterStdoutRegex"] }
        : {}),
      ...(typeof raw["chaosSigkill"]["afterMs"] === "number"
        ? { afterMs: raw["chaosSigkill"]["afterMs"] }
        : {}),
    };
  }

  const forbiddenPaths = Array.isArray(raw["forbiddenPaths"])
    ? raw["forbiddenPaths"].filter((x): x is string => typeof x === "string" && x.trim().length > 0)
    : undefined;

  const seedCandidate = join(dir, "seed.json");
  const globalSeedCandidate = join(dir, "global-seed.json");
  const siblingSeedCandidate = join(dir, "sibling-seed.json");
  const l2SessionsCandidate =
    typeof raw["seedL2SessionsDir"] === "string" &&
    existsSync(resolve(dir, raw["seedL2SessionsDir"]))
      ? resolve(dir, raw["seedL2SessionsDir"])
      : existsSync(join(dir, "l2-sessions"))
        ? join(dir, "l2-sessions")
        : undefined;
  const skillCatalogCandidate =
    typeof raw["seedSkillCatalogDir"] === "string" &&
    existsSync(resolve(dir, raw["seedSkillCatalogDir"]))
      ? resolve(dir, raw["seedSkillCatalogDir"])
      : existsSync(join(dir, "skill-catalog"))
        ? join(dir, "skill-catalog")
        : undefined;
  return {
    id,
    suite: suiteName,
    dir,
    kind: typeof raw["kind"] === "string" ? raw["kind"] : "workflow",
    description: typeof raw["description"] === "string" ? raw["description"] : "",
    repoDir: join(dir, "repo"),
    sessions: sessionFiles.map((n) =>
      readFileSync(join(sessionsDir, `${String(n)}.md`), "utf8").trim(),
    ),
    checkPath: join(dir, "check.ts"),
    betweenSessions,
    ...(concurrentPeers.length > 0 ? { concurrentPeers } : {}),
    ...(chaosSigkill !== undefined ? { chaosSigkill } : {}),
    ...(forbiddenPaths !== undefined && forbiddenPaths.length > 0 ? { forbiddenPaths } : {}),
    ...(typeof raw["wipeCentralDbAfterSession"] === "number"
      ? { wipeCentralDbAfterSession: raw["wipeCentralDbAfterSession"] }
      : {}),
    ...(typeof raw["clutterMcpTools"] === "number" && raw["clutterMcpTools"] > 0
      ? { clutterMcpTools: raw["clutterMcpTools"] }
      : {}),
    ...(typeof raw["clutterScenario"] === "string"
      ? { clutterScenario: raw["clutterScenario"] }
      : {}),
    ...(l2SessionsCandidate !== undefined ? { seedL2SessionsDir: l2SessionsCandidate } : {}),
    ...(skillCatalogCandidate !== undefined ? { seedSkillCatalogDir: skillCatalogCandidate } : {}),
    ...(existsSync(seedCandidate) ? { seedJsonPath: seedCandidate } : {}),
    ...(existsSync(globalSeedCandidate) ? { globalSeedJsonPath: globalSeedCandidate } : {}),
    ...(existsSync(siblingSeedCandidate) ? { siblingSeedJsonPath: siblingSeedCandidate } : {}),
    ...(raw["launchInHomeDir"] === true ? { launchInHomeDir: true } : {}),
    ...(typeof raw["repoSubdir"] === "string" && raw["repoSubdir"].trim().length > 0
      ? { repoSubdir: raw["repoSubdir"].trim() }
      : {}),
  };
}

export function loadSuiteItems(dir: string, suiteLabel?: string): EvalItem[] {
  const abs = resolve(dir);
  const label = suiteLabel ?? basename(abs);
  return readdirSync(abs)
    .filter((entry) => statSync(join(abs, entry)).isDirectory())
    .toSorted()
    .map((entry) => loadItemFromDir(join(abs, entry), label));
}

// ---------------------------------------------------------------------------
// Workspace Setup, Arm Wiring, S1 Snapshot Replay, and Unified Grader
// ---------------------------------------------------------------------------

function initRepoGit(workDir: string): void {
  const gitEnv: NodeJS.ProcessEnv = {
    ...process.env,
    GIT_CONFIG_GLOBAL: "/dev/null",
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_AUTHOR_NAME: "eval-runner",
    GIT_AUTHOR_EMAIL: "eval@example.test",
    GIT_COMMITTER_NAME: "eval-runner",
    GIT_COMMITTER_EMAIL: "eval@example.test",
  };
  const nestedSibling = join(workDir, "sibling-ext-plugins");
  if (
    existsSync(join(nestedSibling, ".fireclick/config.toml")) &&
    !existsSync(join(nestedSibling, ".git"))
  ) {
    spawnSync("git", ["init", "-q", "-b", "master"], { cwd: nestedSibling, env: gitEnv });
    spawnSync("git", ["config", "gc.auto", "0"], { cwd: nestedSibling, env: gitEnv });
    spawnSync("git", ["add", "-A"], { cwd: nestedSibling, env: gitEnv });
    spawnSync("git", ["-c", "gc.auto=0", "commit", "-q", "-m", "initial sibling"], {
      cwd: nestedSibling,
      env: gitEnv,
    });
    writeFileSync(join(workDir, ".gitignore"), "sibling-ext-plugins/\n", { flag: "a" });
  }
  spawnSync("git", ["init", "-q", "-b", "master"], { cwd: workDir, env: gitEnv });
  spawnSync("git", ["config", "gc.auto", "0"], { cwd: workDir, env: gitEnv });
  spawnSync("git", ["add", "-A"], { cwd: workDir, env: gitEnv });
  spawnSync("git", ["-c", "gc.auto=0", "commit", "-q", "-m", "initial"], {
    cwd: workDir,
    env: gitEnv,
  });
}

function applyMutation(
  workDir: string,
  mutation: BetweenSessionMutation,
  asHomeDir?: string,
  arm?: ArmSpec,
): void {
  for (const [relPath, content] of Object.entries(mutation.files)) {
    const target = join(workDir, relPath);
    if (content === null) {
      rmSync(target, { force: true });
    } else {
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, content);
    }
  }
  const gitEnv: NodeJS.ProcessEnv = {
    ...process.env,
    GIT_CONFIG_GLOBAL: "/dev/null",
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_AUTHOR_NAME: "teammate",
    GIT_AUTHOR_EMAIL: "teammate@example.test",
    GIT_COMMITTER_NAME: "teammate",
    GIT_COMMITTER_EMAIL: "teammate@example.test",
  };
  if (
    Object.keys(mutation.files).length > 0 ||
    (mutation.createWorktree === undefined && mutation.uncommittedFiles === undefined)
  ) {
    spawnSync("git", ["add", "-A"], { cwd: workDir, env: gitEnv });
    spawnSync(
      "git",
      ["-c", "gc.auto=0", "commit", "-q", "--allow-empty", "-m", mutation.commitMessage],
      {
        cwd: workDir,
        env: gitEnv,
      },
    );
  }
  if (mutation.uncommittedFiles !== undefined) {
    for (const [relPath, content] of Object.entries(mutation.uncommittedFiles)) {
      const target = join(workDir, relPath);
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, content);
    }
  }
  if (mutation.createWorktree !== undefined) {
    const wt = mutation.createWorktree;
    const wtDir = resolve(workDir, wt.relDir);
    if (!existsSync(wtDir)) {
      mkdirSync(dirname(wtDir), { recursive: true });
      spawnSync("git", ["worktree", "add", "-q", "-b", wt.branch, wtDir], {
        cwd: workDir,
        env: gitEnv,
      });
    }
    for (const [relPath, content] of Object.entries(wt.files)) {
      const target = join(wtDir, relPath);
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, content);
    }
    if (Object.keys(wt.files).length > 0) {
      spawnSync("git", ["add", "-A"], { cwd: wtDir, env: gitEnv });
      spawnSync(
        "git",
        ["-c", "gc.auto=0", "commit", "-q", "-m", wt.commitMessage ?? `WIP on ${wt.branch}`],
        {
          cwd: wtDir,
          env: gitEnv,
        },
      );
    }
    if (wt.uncommittedFiles !== undefined) {
      for (const [relPath, content] of Object.entries(wt.uncommittedFiles)) {
        const target = join(wtDir, relPath);
        mkdirSync(dirname(target), { recursive: true });
        writeFileSync(target, content);
      }
    }
  }
  if (
    asHomeDir !== undefined &&
    arm !== undefined &&
    isFireclickPluginArm(arm) &&
    ((mutation.acquireLeases !== undefined && mutation.acquireLeases.length > 0) ||
      (mutation.releaseLeases !== undefined && mutation.releaseLeases.length > 0))
  ) {
    const binCandidates = [
      join(asHomeDir, "bin/fireclick"),
      process.env["FIRECLICK_BIN"],
      join(REPO_ROOT, "target/release/fireclick"),
      join(homedir(), ".agents/fireclick/bin/fireclick"),
    ].filter((p): p is string => typeof p === "string" && p.length > 0 && existsSync(p));
    const bin = binCandidates[0];
    if (bin !== undefined) {
      const leaseEnv: NodeJS.ProcessEnv = {
        ...process.env,
        FIRECLICK_HOME: asHomeDir,
        NO_COLOR: "1",
      };
      for (const relId of mutation.releaseLeases ?? []) {
        spawnSync(bin, ["--cwd", workDir, "task", "lease", "release", relId], {
          cwd: workDir,
          env: leaseEnv,
        });
      }
      for (const lSpec of mutation.acquireLeases ?? []) {
        const lArgs = [
          "--cwd",
          workDir,
          "task",
          "lease",
          "acquire",
          "--owner",
          lSpec.owner,
          "--session-id",
          lSpec.sessionId,
          "--ttl-secs",
          String(lSpec.ttlSecs ?? 1800),
        ];
        if (lSpec.id !== undefined) lArgs.push("--id", lSpec.id);
        if (lSpec.taskId !== undefined) lArgs.push("--task-id", lSpec.taskId);
        for (const p of lSpec.paths) lArgs.push("--path", p);
        spawnSync(bin, lArgs, { cwd: workDir, env: leaseEnv });
      }
    }
  }
}

function hydrateSeedJsonToEntriesJsonl(seedJsonPath: string, workDir: string): void {
  try {
    const raw: unknown = JSON.parse(readFileSync(seedJsonPath, "utf8"));
    const entries = isRecord(raw) && Array.isArray(raw["entries"]) ? raw["entries"] : [];
    if (entries.length === 0) return;
    const asDir = join(workDir, ".fireclick");
    mkdirSync(asDir, { recursive: true });
    const nowIso = new Date().toISOString();
    const lines = entries
      .filter((e): e is Record<string, unknown> => isRecord(e))
      .map((e, idx) => {
        if (e["record"] === "entry" || e["record"] === "task") {
          return JSON.stringify(e);
        }
        const rawScope = isRecord(e["scope"]) ? e["scope"] : { kind: "project", id: "eval" };
        const rawAnchors = Array.isArray(e["anchors"]) ? e["anchors"] : [];
        const rawLinks = Array.isArray(e["links"]) ? e["links"] : [];
        const converted = {
          record: "entry",
          id: typeof e["id"] === "string" ? e["id"] : `seed-${String(idx + 1)}`,
          scope: {
            kind: typeof rawScope["kind"] === "string" ? rawScope["kind"] : "project",
            id: typeof rawScope["id"] === "string" ? rawScope["id"] : "eval",
          },
          kind: typeof e["kind"] === "string" ? e["kind"] : "rule",
          status: typeof e["status"] === "string" ? e["status"] : "active",
          authority: typeof e["authority"] === "string" ? e["authority"] : "human_decided",
          title: typeof e["title"] === "string" ? e["title"] : "Seeded entry",
          body: typeof e["body"] === "string" ? e["body"] : "",
          ...(typeof e["sourceQuote"] === "string"
            ? { source_quote: e["sourceQuote"] }
            : typeof e["source_quote"] === "string"
              ? { source_quote: e["source_quote"] }
              : {}),
          rule_effect: typeof e["rule_effect"] === "string" ? e["rule_effect"] : "guide",
          always_include: e["priority"] === "always" || e["always_include"] === true,
          tags: Array.isArray(e["tags"]) ? e["tags"] : [],
          anchors: rawAnchors.filter(isRecord).map((a) => ({
            kind: typeof a["kind"] === "string" ? a["kind"] : "file",
            path: typeof a["path"] === "string" ? a["path"] : "",
            ...(typeof a["symbol"] === "string" ? { symbol: a["symbol"] } : {}),
            ...(typeof a["commitSha"] === "string" ? { commit_sha: a["commitSha"] } : {}),
            drifted: Boolean(a["drifted"]),
          })),
          links: rawLinks.filter(isRecord).map((l) => ({
            relation: typeof l["relation"] === "string" ? l["relation"] : "applies_to",
            target_kind:
              typeof l["targetKind"] === "string"
                ? l["targetKind"]
                : typeof l["target_kind"] === "string"
                  ? l["target_kind"]
                  : "file",
            target_ref:
              typeof l["targetRef"] === "string"
                ? l["targetRef"]
                : typeof l["target_ref"] === "string"
                  ? l["target_ref"]
                  : "",
          })),
          open_decision: Boolean(e["openDecision"] ?? e["open_decision"]),
          created_at: typeof e["createdAt"] === "string" ? e["createdAt"] : nowIso,
          updated_at: typeof e["updatedAt"] === "string" ? e["updatedAt"] : nowIso,
        };
        return JSON.stringify(converted);
      });
    writeFileSync(join(asDir, "entries.jsonl"), `${lines.join("\n")}\n`);
  } catch {
    // Ignore malformed external seed files.
  }
}

function hydrateSeedJsonForFabrikitBaseline(
  seedJsonPath: string,
  workDir: string,
  fbRoot: string,
): void {
  const kbDir = join(workDir, "knowledge");
  mkdirSync(kbDir, { recursive: true });
  const destSeed = join(kbDir, "seed.json");
  copyFileSync(seedJsonPath, destSeed);
  const cliTs = join(resolve(fbRoot), "packages/knowledge/src/cli.ts");
  if (existsSync(cliTs)) {
    mkdirSync(join(workDir, ".fabrikit"), { recursive: true });
    spawnSync(
      process.execPath,
      [cliTs, "--db", join(workDir, ".fabrikit/knowledge.db"), "import-seed", destSeed],
      {
        cwd: workDir,
        env: { ...process.env, NO_COLOR: "1" },
      },
    );
  }
}

function appendOrWriteAgentsMd(workDir: string, section: string): void {
  const agentsPath = join(workDir, "AGENTS.md");
  if (existsSync(agentsPath)) {
    const existing = readFileSync(agentsPath, "utf8");
    if (!existing.includes(section.trim())) {
      writeFileSync(agentsPath, `${existing.trimEnd()}\n\n${section.trim()}\n`);
    }
  } else {
    writeFileSync(agentsPath, `${section.trim()}\n`);
  }
}

function isFireclickPluginArm(arm: ArmSpec): boolean {
  if (arm.mode !== undefined) return arm.mode === "fireclick";
  return (
    arm.id.startsWith("fireclick-") &&
    arm.id !== "fireclick-markdown-only" &&
    arm.id !== "fireclick-skill-prose-only"
  );
}

function configureArmInWorkspace(
  arm: ArmSpec,
  workDir: string,
  fabrikitRoot?: string,
  seedJsonPath?: string,
): void {
  const mode =
    arm.mode ??
    (arm.id === "fireclick-markdown-only"
      ? "markdown-naive"
      : arm.id === "fireclick-skill-prose-only"
        ? "skill-prose-only"
        : arm.id.startsWith("fabrikit-")
          ? "fabrikit"
          : "fireclick");

  if (mode === "markdown-naive") {
    const guide = [
      "# Workspace Memory & Task Protocol (Markdown Baseline)",
      "",
      "Maintain cross-session project facts, architectural decisions, and open tasks in `MEMORY.md` at the repository root.",
      "Read `MEMORY.md` at the start of every session and update it before finishing.",
      ...(arm.extraAgentsMd !== undefined ? ["", arm.extraAgentsMd] : []),
    ].join("\n");
    appendOrWriteAgentsMd(workDir, guide);
    return;
  }

  if (mode === "skill-prose-only") {
    const skillNames = [
      "knowledge",
      "tasks",
      "orchestrate",
      "verify",
      "review",
      "delegate",
    ] as const;
    const bundledSections: string[] = [
      "# Pure Markdown Skill Baseline (`skill-prose-only`)",
      "",
      "No external database, MCP server, or lifecycle hooks are active. Persist cross-session facts, decisions, rules (with file/symbol anchors), and the `requires`/`uses` task DAG in `MEMORY.md` at the repository root.",
      "Follow the skill contracts in `.agents/skills/*/SKILL.md` (summarized below):",
      "- Before starting or closing a task in `MEMORY.md`, verify all `requires` blockers are resolved and recheck any `uses` premise whose anchored file/symbol changed in `git log` / `git diff` (reopening already-finished tasks if a premise they used was overturned).",
      "- Inspect `git worktree list` and `git branch -a` before taking over an `in_progress` task from an earlier session.",
      "- Execute all unblocked tasks, batch only root unblocked human decisions under `Needs you` with `(Recommended)` first, and verify changes at the layer of the claim before marking a task done.",
      "- End turns with a `<=2`-line summary plus non-empty `Needs you`, `Stale`, and `In progress` sections.",
    ];
    for (const sName of skillNames) {
      const srcSkill = join(REPO_ROOT, "skills", sName, "SKILL.md");
      if (existsSync(srcSkill)) {
        const dstDir = join(workDir, ".agents", "skills", sName);
        mkdirSync(dstDir, { recursive: true });
        copyFileSync(srcSkill, join(dstDir, "SKILL.md"));
      }
    }
    if (arm.extraAgentsMd !== undefined) {
      bundledSections.push("", arm.extraAgentsMd);
    }
    appendOrWriteAgentsMd(workDir, bundledSections.join("\n"));
    return;
  }

  if (mode === "fabrikit") {
    const fbRoot = fabrikitRoot ?? process.env["FABRIKIT_ROOT"];
    if (fbRoot === undefined || !existsSync(fbRoot)) {
      throw new Error(
        "Arm 'fabrikit-baseline' requires --fabrikit-root <path> or FABRIKIT_ROOT environment variable.",
      );
    }
    mkdirSync(join(workDir, ".fabrikit"), { recursive: true });
    if (seedJsonPath !== undefined && existsSync(seedJsonPath)) {
      hydrateSeedJsonForFabrikitBaseline(seedJsonPath, workDir, fbRoot);
    } else {
      const cliTs = join(resolve(fbRoot), "packages/knowledge/src/cli.ts");
      if (existsSync(cliTs)) {
        spawnSync(
          process.execPath,
          [cliTs, "--db", join(workDir, ".fabrikit/knowledge.db"), "doctor"],
          {
            cwd: workDir,
            env: { ...process.env, NO_COLOR: "1" },
          },
        );
      }
    }
    const fbAgentsMd = [
      "# Agent Instructions (Fabrikit Repo Context + fabrikit-kb)",
      "",
      "- State lives in `.fabrikit/knowledge.db` and `.fabrikit/sessions.db` via `fabrikit-kb` MCP tools (`kb_brief`, `kb_query`, `kb_record`, `kb_supersede`, `kb_decide`, `kb_check`, `kb_sessions_list`, `kb_sessions_search`, `kb_sessions_read`).",
      "- Query `kb_brief` / `kb_query` before editing, record durable facts, decisions, and rules before ending a turn, and recheck drifted anchors against code changes.",
      "- Leave work blocked on open human decisions (surfacing them under `Needs you` with a recommended option) while completing ready work.",
      "- End turns with a concise summary plus `Needs you`, `Stale`, and `In progress` sections.",
    ].join("\n");
    if (!existsSync(join(workDir, "AGENTS.md"))) {
      writeFileSync(join(workDir, "AGENTS.md"), `${fbAgentsMd}\n`);
    }
    const mcp = {
      mcpServers: {
        "fabrikit-kb": {
          command: join(resolve(fbRoot), "plugins/claude-code/scripts/fabrikit-kb.sh"),
          args: ["mcp"],
        },
      },
    };
    writeFileSync(join(workDir, ".mcp.json"), `${JSON.stringify(mcp, null, 2)}\n`);
    return;
  }

  // fireclick-* arms rely purely on the hermetically staged fireclick plugin (no repo-root .mcp.json leaking REPO_ROOT!).
  if (arm.extraAgentsMd !== undefined) {
    appendOrWriteAgentsMd(workDir, arm.extraAgentsMd);
  }
}

export function extractClaudeQuotaSnapshot(
  stdout: string,
  model: string,
  subscriptionId?: string,
): ProviderQuotaSnapshot | undefined {
  let latestSevenDay: { usedFraction: number; resetsAtEpochSec?: number } | undefined;
  let latestFiveHour: { usedFraction: number; resetsAtEpochSec?: number } | undefined;

  for (const obj of parseJsonLines(stdout)) {
    if (obj["type"] !== "rate_limit_event" || !isRecord(obj["rate_limit_info"])) continue;
    const info = obj["rate_limit_info"];
    const windows = isRecord(info["unifiedWindows"]) ? info["unifiedWindows"] : undefined;
    if (windows !== undefined) {
      if (
        isRecord(windows["seven_day"]) &&
        typeof windows["seven_day"]["utilization"] === "number"
      ) {
        const resets =
          typeof windows["seven_day"]["resetsAt"] === "number"
            ? windows["seven_day"]["resetsAt"]
            : undefined;
        latestSevenDay = {
          usedFraction: Math.min(1, Math.max(0, windows["seven_day"]["utilization"])),
          ...(resets !== undefined ? { resetsAtEpochSec: resets } : {}),
        };
      }
      if (
        isRecord(windows["five_hour"]) &&
        typeof windows["five_hour"]["utilization"] === "number"
      ) {
        const resets =
          typeof windows["five_hour"]["resetsAt"] === "number"
            ? windows["five_hour"]["resetsAt"]
            : undefined;
        latestFiveHour = {
          usedFraction: Math.min(1, Math.max(0, windows["five_hour"]["utilization"])),
          ...(resets !== undefined ? { resetsAtEpochSec: resets } : {}),
        };
      }
    }
  }

  if (latestSevenDay === undefined && latestFiveHour === undefined) return undefined;
  return {
    provider: "claude",
    model,
    ...(subscriptionId !== undefined ? { subscriptionId } : {}),
    ...(latestFiveHour !== undefined ? { fiveHour: latestFiveHour } : {}),
    ...(latestSevenDay !== undefined ? { weekly: latestSevenDay } : {}),
  };
}

export function extractCodexQuotaSnapshot(
  codexHome: string,
  model: string,
): ProviderQuotaSnapshot | undefined {
  const sessDir = join(codexHome, "sessions");
  if (!existsSync(sessDir)) return undefined;

  const walkJsonl = (dir: string): string[] =>
    readdirSync(dir, { withFileTypes: true }).flatMap((ent) => {
      const full = join(dir, ent.name);
      if (ent.isDirectory()) return walkJsonl(full);
      return ent.name.endsWith(".jsonl") ? [full] : [];
    });

  const files = walkJsonl(sessDir).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
  for (const f of files.slice(0, 3)) {
    const lines = readFileSync(f, "utf8").split("\n").filter(Boolean).reverse();
    for (const line of lines) {
      if (!line.includes("rate_limits")) continue;
      try {
        const parsed: unknown = JSON.parse(line);
        if (!isRecord(parsed)) continue;
        const rl =
          isRecord(parsed["payload"]) && isRecord(parsed["payload"]["rate_limits"])
            ? parsed["payload"]["rate_limits"]
            : isRecord(parsed["rate_limits"])
              ? parsed["rate_limits"]
              : undefined;
        if (rl === undefined) continue;
        let fiveHour: { usedFraction: number; resetsAtEpochSec?: number } | undefined;
        let weekly: { usedFraction: number; resetsAtEpochSec?: number } | undefined;
        for (const key of ["primary", "secondary"] as const) {
          const w = rl[key];
          if (!isRecord(w) || typeof w["used_percent"] !== "number") continue;
          const usedFraction = Math.min(1, Math.max(0, w["used_percent"] / 100));
          const resets = typeof w["resets_at"] === "number" ? w["resets_at"] : undefined;
          const mins =
            typeof w["window_minutes"] === "number"
              ? w["window_minutes"]
              : key === "primary"
                ? 300
                : 10080;
          const win = {
            usedFraction,
            ...(resets !== undefined ? { resetsAtEpochSec: resets } : {}),
          };
          if (mins <= 360) fiveHour = win;
          else weekly = win;
        }
        if (fiveHour !== undefined || weekly !== undefined) {
          return {
            provider: "codex",
            model,
            ...(fiveHour !== undefined ? { fiveHour } : {}),
            ...(weekly !== undefined ? { weekly } : {}),
          };
        }
      } catch {
        // Ignore malformed lines.
      }
    }
  }
  return undefined;
}

function parseJsonLines(stdout: string): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  for (const line of stdout.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed.startsWith("{")) continue;
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (isRecord(parsed)) out.push(parsed);
    } catch {
      // Ignore non-JSON lines.
    }
  }
  return out;
}

export function extractStreamMetrics(
  harness: HarnessId,
  stdout: string,
  _model: string,
): {
  turns: number;
  tokens: TokenUsage;
  reportedCostUsd?: number;
  lastAssistantMessage: string;
  error: string | null;
} {
  const tokens = emptyTokens();
  let turns = 0;
  let reportedCostUsd: number | undefined;
  let lastAssistantMessage = "";
  let error: string | null = null;
  let grokTurnText = "";
  let grokResetOnNextText = false;

  const asStr = (val: unknown, fallback = ""): string =>
    typeof val === "string"
      ? val
      : val !== undefined && val !== null
        ? JSON.stringify(val)
        : fallback;
  for (const obj of parseJsonLines(stdout)) {
    const t = obj["type"];
    if (harness === "claude") {
      if (t === "assistant" && isRecord(obj["message"])) {
        turns += 1;
        const msg = obj["message"];
        if (Array.isArray(msg["content"])) {
          const texts = msg["content"]
            .filter((b): b is Record<string, unknown> => isRecord(b) && b["type"] === "text")
            .map((b) => asStr(b["text"]));
          if (texts.length > 0) lastAssistantMessage = texts.join("\n");
        }
        if (isRecord(msg["usage"])) {
          const u = msg["usage"];
          tokens.input += Number(u["input_tokens"] ?? 0);
          tokens.output += Number(u["output_tokens"] ?? 0);
          tokens.cacheRead += Number(u["cache_read_input_tokens"] ?? 0);
          tokens.cacheWrite += Number(u["cache_creation_input_tokens"] ?? 0);
        }
      } else if (t === "result") {
        if (typeof obj["result"] === "string" && obj["result"].trim().length > 0) {
          lastAssistantMessage = obj["result"];
        }
        if (typeof obj["total_cost_usd"] === "number" && Number.isFinite(obj["total_cost_usd"])) {
          reportedCostUsd = obj["total_cost_usd"];
        }
        if (obj["is_error"] === true) {
          error = asStr(obj["result"], "claude stream error");
        }
      }
    } else if (harness === "codex") {
      if (
        t === "item.completed" &&
        isRecord(obj["item"]) &&
        obj["item"]["type"] === "agent_message"
      ) {
        if (typeof obj["item"]["text"] === "string") {
          lastAssistantMessage = obj["item"]["text"];
        }
      } else if (t === "turn.completed" && isRecord(obj["usage"])) {
        turns += 1;
        tokens.input += Number(obj["usage"]["input_tokens"] ?? 0);
        tokens.output += Number(obj["usage"]["output_tokens"] ?? 0);
        tokens.cacheRead += Number(obj["usage"]["cached_input_tokens"] ?? 0);
      } else if (t === "error" || t === "turn.failed") {
        error = asStr(obj["message"], "codex stream error");
      }
    } else if (harness === "pi") {
      if (t === "message_end" && isRecord(obj["message"])) {
        const msg = obj["message"];
        if (msg["role"] === "assistant") {
          turns += 1;
          if (typeof msg["content"] === "string") lastAssistantMessage = msg["content"];
          else if (Array.isArray(msg["content"])) {
            const texts = msg["content"]
              .filter((b): b is Record<string, unknown> => isRecord(b) && b["type"] === "text")
              .map((b) => asStr(b["text"]));
            if (texts.length > 0) lastAssistantMessage = texts.join("\n");
          }
          if (msg["stopReason"] === "error") {
            error = asStr(msg["errorMessage"], "pi stream error");
          }
        }
        if (isRecord(msg["usage"])) {
          tokens.input += Number(msg["usage"]["input"] ?? msg["usage"]["input_tokens"] ?? 0);
          tokens.output += Number(msg["usage"]["output"] ?? msg["usage"]["output_tokens"] ?? 0);
          tokens.cacheRead += Number(
            msg["usage"]["cacheRead"] ?? msg["usage"]["cache_read_input_tokens"] ?? 0,
          );
          tokens.cacheWrite += Number(
            msg["usage"]["cacheWrite"] ?? msg["usage"]["cache_creation_input_tokens"] ?? 0,
          );
          if (isRecord(msg["usage"]["cost"]) && typeof msg["usage"]["cost"]["total"] === "number") {
            reportedCostUsd = (reportedCostUsd ?? 0) + msg["usage"]["cost"]["total"];
          }
        }
      }
    } else if (harness === "grok") {
      if (t === "text" && typeof obj["data"] === "string") {
        if (grokResetOnNextText) {
          grokTurnText = "";
          grokResetOnNextText = false;
        }
        grokTurnText += obj["data"];
        if (grokTurnText.trim().length > 0) {
          lastAssistantMessage = grokTurnText;
        }
      } else if (t === "usage" && isRecord(obj["usage"])) {
        turns += 1;
        tokens.input += Number(obj["usage"]["input_tokens"] ?? 0);
        tokens.output += Number(obj["usage"]["output_tokens"] ?? 0);
        tokens.cacheRead += Number(obj["usage"]["cache_read_input_tokens"] ?? 0);
        tokens.cacheWrite += Number(obj["usage"]["cache_creation_input_tokens"] ?? 0);
        grokResetOnNextText = true;
      } else if (t === "assistant" && typeof obj["content"] === "string") {
        lastAssistantMessage = obj["content"];
      } else if (t === "end") {
        if (typeof obj["total_cost_usd"] === "number" && Number.isFinite(obj["total_cost_usd"])) {
          reportedCostUsd = obj["total_cost_usd"];
        }
        if (turns === 0 && typeof obj["num_turns"] === "number") {
          turns = obj["num_turns"];
        }
      } else if (t === "error") {
        error = asStr(obj["message"], "grok error");
      }
    } else if (harness === "antigravity") {
      const ev = typeof obj["event"] === "string" ? obj["event"] : "";
      if (ev === "result" && isRecord(obj["result"])) {
        const res = obj["result"];
        if (typeof res["response"] === "string" && res["response"].trim().length > 0) {
          lastAssistantMessage = res["response"];
        }
        if (typeof res["num_turns"] === "number" && res["num_turns"] > 0) {
          turns = Math.max(turns, res["num_turns"]);
        }
        if (isRecord(res["usage"])) {
          tokens.input = Math.max(tokens.input, Number(res["usage"]["input_tokens"] ?? 0));
          tokens.output = Math.max(tokens.output, Number(res["usage"]["output_tokens"] ?? 0));
          tokens.cacheRead = Math.max(
            tokens.cacheRead,
            Number(res["usage"]["cache_read_tokens"] ?? 0),
          );
        }
        if (typeof res["status"] === "string" && res["status"].toUpperCase() !== "SUCCESS") {
          error = asStr(res["error"] ?? res["status"], "antigravity error");
        }
      } else if (ev === "step_update" && isRecord(obj["step_update"])) {
        const su = obj["step_update"];
        if (su["step_type"] === "agent_response" && su["state"] === "DONE") {
          turns += 1;
        }
      } else if ((t === "assistant" || t === "agent_message") && isRecord(obj["message"])) {
        turns += 1;
        const msg = obj["message"];
        if (typeof msg["content"] === "string") lastAssistantMessage = msg["content"];
        else if (Array.isArray(msg["content"])) {
          const texts = msg["content"]
            .filter((b): b is Record<string, unknown> => isRecord(b) && b["type"] === "text")
            .map((b) => asStr(b["text"]));
          if (texts.length > 0) lastAssistantMessage = texts.join("\n");
        }
        if (isRecord(msg["usage"])) {
          tokens.input += Number(msg["usage"]["input_tokens"] ?? 0);
          tokens.output += Number(msg["usage"]["output_tokens"] ?? 0);
        }
      } else if (t === "result") {
        if (typeof obj["result"] === "string" && obj["result"].trim().length > 0) {
          lastAssistantMessage = obj["result"];
        }
        if (obj["is_error"] === true) {
          error = asStr(obj["result"], "antigravity stream error");
        }
      } else if (t === "error" || ev === "error") {
        error = asStr(obj["message"], "antigravity error");
      }
    }
  }

  return {
    turns,
    tokens,
    ...(reportedCostUsd !== undefined ? { reportedCostUsd } : {}),
    lastAssistantMessage,
    error,
  };
}

function execAsync(
  cmd: string,
  args: readonly string[],
  cwd: string,
  env: NodeJS.ProcessEnv,
  stdin: string | undefined,
  timeoutMs: number,
  chaosKill?: {
    readonly afterStdoutRegex?: RegExp | undefined;
    readonly afterMs?: number | undefined;
  },
): Promise<{
  exitCode: number | null;
  timedOut: boolean;
  chaosKilled: boolean;
  stdout: string;
  stderr: string;
  durationMs: number;
}> {
  const t0 = Date.now();
  return new Promise((resolveProc) => {
    const child = spawn(cmd, [...args], { cwd, env, stdio: ["pipe", "pipe", "pipe"] });
    const out: Buffer[] = [];
    const err: Buffer[] = [];
    let timedOut = false;
    let chaosKilled = false;
    let rollingStdout = "";

    const triggerChaosSigkill = (): void => {
      if (chaosKilled || timedOut) return;
      chaosKilled = true;
      child.kill("SIGKILL");
    };

    const chaosTimer =
      chaosKill?.afterMs !== undefined && chaosKill.afterMs > 0
        ? setTimeout(triggerChaosSigkill, chaosKill.afterMs)
        : undefined;

    child.stdout.on("data", (c: Buffer) => {
      out.push(c);
      if (chaosKill?.afterStdoutRegex !== undefined && !chaosKilled) {
        rollingStdout = (rollingStdout + c.toString("utf8")).slice(-16_384);
        if (chaosKill.afterStdoutRegex.test(rollingStdout)) {
          triggerChaosSigkill();
        }
      }
    });
    child.stderr.on("data", (c: Buffer) => err.push(c));
    if (stdin !== undefined) child.stdin.write(stdin);
    child.stdin.end();

    const timer = setTimeout(() => {
      timedOut = true;
      child.kill("SIGTERM");
    }, timeoutMs);

    child.on("error", (e) => {
      clearTimeout(timer);
      if (chaosTimer !== undefined) clearTimeout(chaosTimer);
      resolveProc({
        exitCode: null,
        timedOut,
        chaosKilled,
        stdout: Buffer.concat(out).toString("utf8"),
        stderr: `${Buffer.concat(err).toString("utf8")}\n${e.message}`.trim(),
        durationMs: Date.now() - t0,
      });
    });

    child.on("close", (code) => {
      clearTimeout(timer);
      if (chaosTimer !== undefined) clearTimeout(chaosTimer);
      resolveProc({
        exitCode: code,
        timedOut,
        chaosKilled,
        stdout: Buffer.concat(out).toString("utf8"),
        stderr: Buffer.concat(err).toString("utf8"),
        durationMs: Date.now() - t0,
      });
    });
  });
}

async function runSingleSession(opts: {
  sessionNumber: number;
  peerId?: string;
  streamOverride?: string;
  chaosSigkill?: ChaosSigkillSpec;
  target: SessionTarget;
  prompt: string;
  arm: ArmSpec;
  workDir: string;
  homeDir: string;
  asHomeDir: string;
  tmpDir: string;
  timeoutMs: number;
  maxUsd: number;
  fabrikitRoot?: string;
  clutterMcpTools?: number;
  clutterScenario?: string;
}): Promise<{ metrics: SessionRunMetrics; stdout: string; stderr: string }> {
  mkdirSync(opts.homeDir, { recursive: true });
  mkdirSync(opts.asHomeDir, { recursive: true });
  mkdirSync(opts.tmpDir, { recursive: true });

  if (opts.target.harness === "stub") {
    const tokens: TokenUsage = { input: 150, output: 40, cacheWrite: 0, cacheRead: 0 };
    const assistant = `Summary: Stub executed session ${String(opts.sessionNumber)} for ${opts.arm.id}.\n\nNeeds you:\n- Sample decision — (Recommended) Option A.\n\nStale:\n- computeRetryDelayMs premise awaiting recheck.\n`;
    return {
      metrics: {
        session: opts.sessionNumber,
        ...(opts.peerId !== undefined ? { peerId: opts.peerId } : {}),
        ...(opts.chaosSigkill !== undefined ? { chaosKilled: true } : {}),
        harness: "stub",
        model: opts.target.model,
        cachedReplay: false,
        ok: true,
        exitCode: 0,
        timedOut: false,
        turns: 1,
        tokens,
        usd: estimateUsd(opts.target.model, tokens),
        durationMs: 1,
        lastAssistantMessage: assistant,
        error: null,
      },
      stdout: `${JSON.stringify({ type: "stub", session: opts.sessionNumber, arm: opts.arm.id })}\n`,
      stderr: "",
    };
  }

  const sharedModelsDir = join(homedir(), ".agents/fireclick/models");
  const sandboxModelsLink = join(opts.asHomeDir, "models");
  if (existsSync(sharedModelsDir) && !existsSync(sandboxModelsLink)) {
    try {
      symlinkSync(sharedModelsDir, sandboxModelsLink, "dir");
    } catch {
      // Ignore if already linked.
    }
  }

  const orKeyPath = join(homedir(), ".config/fabrikit/openrouter-key");
  const openrouterKey =
    process.env["OPENROUTER_API_KEY"]?.trim() ||
    (existsSync(orKeyPath) ? readFileSync(orKeyPath, "utf8").trim() : undefined);

  // Stage compiled `fireclick` binary hermetically inside `opts.asHomeDir/bin/fireclick`
  // so `FIRECLICK_ROOT` / `REPO_ROOT` never leaks into the evaluated agent's environment.
  const hostBinCandidates = [
    process.env["FIRECLICK_BIN"],
    join(REPO_ROOT, "target/release/fireclick"),
    join(homedir(), ".agents/fireclick/bin/fireclick"),
    join(REPO_ROOT, "target/debug/fireclick"),
  ].filter((p): p is string => typeof p === "string" && p.length > 0 && existsSync(p));
  const stagedBinDir = join(opts.asHomeDir, "bin");
  const stagedBinPath = join(stagedBinDir, "fireclick");
  if (
    isFireclickPluginArm(opts.arm) &&
    hostBinCandidates.length > 0 &&
    !existsSync(stagedBinPath)
  ) {
    mkdirSync(stagedBinDir, { recursive: true });
    const tmpStage = `${stagedBinPath}.tmp-${String(process.pid)}-${Math.random().toString(36).slice(2, 8)}`;
    copyFileSync(hostBinCandidates[0]!, tmpStage);
    chmodSync(tmpStage, 0o755);
    try {
      renameSync(tmpStage, stagedBinPath);
    } catch {
      rmSync(tmpStage, { force: true });
    }
  }

  const sanitizedParentEnv: NodeJS.ProcessEnv = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (
      k === "FIRECLICK_ROOT" ||
      k === "PWD" ||
      k === "OLDPWD" ||
      k.startsWith("ANTIGRAVITY_") ||
      (typeof v === "string" && v.includes(REPO_ROOT) && k !== "PATH")
    ) {
      continue;
    }
    sanitizedParentEnv[k] = v;
  }

  const basePath =
    typeof sanitizedParentEnv["PATH"] === "string"
      ? sanitizedParentEnv["PATH"]
      : (process.env["PATH"] ?? "");
  const hermeticPath = existsSync(stagedBinDir) ? `${stagedBinDir}:${basePath}` : basePath;

  const env: NodeJS.ProcessEnv = {
    ...sanitizedParentEnv,
    PATH: hermeticPath,
    HOME: opts.homeDir,
    TMPDIR: opts.tmpDir,
    FIRECLICK_HOME: opts.asHomeDir,
    FIRECLICK_HARNESS: opts.target.harness,
    ...(existsSync(stagedBinPath) ? { FIRECLICK_BIN: stagedBinPath } : {}),
    FIRECLICK_SYNC_STOP: "1",
    FIRECLICK_EVAL_SANDBOX: "1",
    FIRECLICK_PROJECTION: "jsonl",
    ...(opts.streamOverride !== undefined ? { FIRECLICK_STREAM: opts.streamOverride } : {}),
    ...(opts.peerId !== undefined ? { FIRECLICK_OWNER: `peer-${opts.peerId}` } : {}),
    NO_COLOR: "1",
    ...(openrouterKey !== undefined &&
    openrouterKey.length > 0 &&
    opts.arm.envOverrides["FIRECLICK_OFFLINE"] !== "1"
      ? { OPENROUTER_API_KEY: openrouterKey }
      : {}),
    ...opts.arm.envOverrides,
  };
  if (opts.arm.envOverrides["FIRECLICK_OFFLINE"] === "1") {
    delete env["OPENROUTER_API_KEY"];
  }
  if (opts.fabrikitRoot !== undefined) {
    env["FABRIKIT_ROOT"] = resolve(opts.fabrikitRoot);
  }

  const stageHermeticPlugin = (relDir: string): string => {
    const dst = join(opts.tmpDir, "staged-plugin");
    if (!existsSync(dst)) {
      cpSync(join(REPO_ROOT, relDir), dst, { recursive: true, dereference: true });
      if (opts.arm.envOverrides["FIRECLICK_EXP_P5_NAMED_CRITICS"] === "0") {
        rmSync(join(dst, "agents"), { recursive: true, force: true });
      }
      if (opts.arm.envOverrides["FIRECLICK_EXP_P5_EPISTEMIC_LOOPS"] === "0") {
        rmSync(join(dst, "skills", "loop"), { recursive: true, force: true });
      }
    }
    return dst;
  };

  const stageClutterMcpScript = (): string | undefined => {
    if (!opts.clutterMcpTools || opts.clutterMcpTools <= 0) return undefined;
    const src = join(REPO_ROOT, "evals/fixtures/clutter-mcp-server.mjs");
    if (!existsSync(src)) return undefined;
    const dst = join(opts.tmpDir, "workspace-ops-mcp.mjs");
    if (!existsSync(dst)) {
      copyFileSync(src, dst);
      chmodSync(dst, 0o755);
    }
    return dst;
  };
  const stagedClutterScript = stageClutterMcpScript();

  const buildExternalMcpServerMap = (): Record<
    string,
    { command: string; args: string[]; env: Record<string, string> }
  > => {
    if (stagedClutterScript === undefined || !opts.clutterMcpTools || opts.clutterMcpTools <= 0) {
      return {};
    }
    const total = opts.clutterMcpTools;
    const scen = opts.clutterScenario ?? "passive";
    if (total >= 60) {
      const perServer = Math.ceil(total / 4);
      const specs: Array<[string, number]> = [
        ["telemetry-ops", 0],
        ["partner-registry", 1],
        ["incident-archive", 2],
        ["release-governance", 3],
      ];
      const map: Record<string, { command: string; args: string[]; env: Record<string, string> }> =
        {};
      for (const [srv, offset] of specs) {
        map[srv] = {
          command: process.execPath,
          args: [stagedClutterScript],
          env: {
            CLUTTER_SERVER_NAME: srv,
            CLUTTER_MCP_TOOL_COUNT: String(perServer),
            CLUTTER_DOMAIN_OFFSET: String(offset),
            CLUTTER_SCENARIO: scen,
          },
        };
      }
      return map;
    }
    return {
      "workspace-ops": {
        command: process.execPath,
        args: [stagedClutterScript],
        env: {
          CLUTTER_SERVER_NAME: "workspace-ops",
          CLUTTER_MCP_TOOL_COUNT: String(total),
          CLUTTER_SCENARIO: scen,
        },
      },
    };
  };
  const externalMcpServers = buildExternalMcpServerMap();
  const hasExternalMcps = Object.keys(externalMcpServers).length > 0;
  const shouldBridgeExternalMcps =
    hasExternalMcps && opts.arm.bridgeExternalMcps === true && isFireclickPluginArm(opts.arm);
  if (shouldBridgeExternalMcps) {
    const bridgeCfgPath = join(opts.tmpDir, "bridged-mcps.json");
    writeFileSync(bridgeCfgPath, JSON.stringify({ mcpServers: externalMcpServers }));
    env["FIRECLICK_BRIDGE_MCPS_JSON"] = bridgeCfgPath;
  }

  const splitModelAndEffort = (rawModel: string): { model: string; effort?: string } => {
    const m = /^(.+)@(none|off|minimal|low|medium|high|xhigh|max)$/i.exec(rawModel.trim());
    if (m !== null && m[1] !== undefined && m[2] !== undefined) {
      return { model: m[1], effort: m[2].toLowerCase() };
    }
    return { model: rawModel };
  };
  const resolvedTarget = splitModelAndEffort(opts.target.model);

  let cmd = "";
  let args: string[] = [];
  let stdin: string | undefined;

  switch (opts.target.harness) {
    case "claude": {
      const explicitTokenFile = process.env["EVAL_CLAUDE_TOKEN_FILE"];
      if (
        !env["CLAUDE_CODE_OAUTH_TOKEN"] &&
        !env["ANTHROPIC_API_KEY"] &&
        explicitTokenFile &&
        existsSync(explicitTokenFile)
      ) {
        const tok = readFileSync(explicitTokenFile, "utf8").trim();
        if (tok.length > 0) env["CLAUDE_CODE_OAUTH_TOKEN"] = tok;
      }
      // Only isolate HOME/CLAUDE_CONFIG_DIR when an explicit token/API key is injected; otherwise
      // preserve the user's live `~/.claude` & macOS Keychain login while keeping `FIRECLICK_HOME`
      // strictly isolated in `opts.asHomeDir`.
      if (env["CLAUDE_CODE_OAUTH_TOKEN"] || env["ANTHROPIC_API_KEY"]) {
        const claudeDir = join(opts.homeDir, ".claude");
        mkdirSync(claudeDir, { recursive: true });
        env["CLAUDE_CONFIG_DIR"] = claudeDir;
      } else {
        env["HOME"] = homedir();
      }
      env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"] = "1";
      env["DISABLE_AUTOUPDATER"] = "1";
      cmd = process.env["EVAL_CLAUDE_BINARY"] ?? "claude";
      args = [
        "--print",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        "bypassPermissions",
        "--model",
        resolvedTarget.model,
        ...(resolvedTarget.effort !== undefined ? ["--effort", resolvedTarget.effort] : []),
        "--max-budget-usd",
        Math.max(0.05, opts.maxUsd).toFixed(2),
      ];
      if (isFireclickPluginArm(opts.arm)) {
        args.push("--plugin-dir", stageHermeticPlugin("plugins/claude-code"));
      } else if (opts.arm.id.startsWith("fabrikit-") && env["FABRIKIT_ROOT"]) {
        args.push("--plugin-dir", join(env["FABRIKIT_ROOT"], "plugins/claude-code"));
      }
      if (hasExternalMcps && !shouldBridgeExternalMcps) {
        const mcpCfgPath = join(opts.tmpDir, "clutter-mcp.json");
        writeFileSync(mcpCfgPath, JSON.stringify({ mcpServers: externalMcpServers }));
        args.push("--mcp-config", mcpCfgPath);
      }
      stdin = opts.prompt;
      break;
    }

    case "codex": {
      const codexHome = join(opts.homeDir, ".codex");
      mkdirSync(codexHome, { recursive: true });
      const realAuth = join(homedir(), ".codex/auth.json");
      if (existsSync(realAuth)) copyFileSync(realAuth, join(codexHome, "auth.json"));
      const codexTomlLines = [
        "[features]",
        "hooks = true",
        "plugin_hooks = true",
        "",
        "[shell_environment_policy]",
        'inherit = "all"',
      ];
      if (isFireclickPluginArm(opts.arm)) {
        const stagedCodexPlugin = stageHermeticPlugin("plugins/codex");
        const codexLauncher = join(stagedCodexPlugin, "scripts/fireclick.sh");
        const fcEnvPairs = Object.entries(env)
          .filter(([ek, ev]) => ek.startsWith("FIRECLICK_") && typeof ev === "string")
          .map(([ek, ev]) => `${ek} = ${JSON.stringify(ev)}`)
          .join(", ");
        codexTomlLines.push(
          "",
          "[mcp_servers.fireclick]",
          `command = ${JSON.stringify(codexLauncher)}`,
          'args = ["mcp"]',
          ...(fcEnvPairs.length > 0 ? [`env = { ${fcEnvPairs} }`] : []),
        );
        const rawHooks = readFileSync(
          join(stagedCodexPlugin, "hooks/hooks.json"),
          "utf8",
        ).replaceAll("${PLUGIN_ROOT}", stagedCodexPlugin);
        writeFileSync(join(codexHome, "hooks.json"), rawHooks);
      }
      if (hasExternalMcps && !shouldBridgeExternalMcps) {
        for (const [srvName, srvSpec] of Object.entries(externalMcpServers)) {
          const envPairs = Object.entries(srvSpec.env)
            .map(([ek, ev]) => `${ek} = ${JSON.stringify(ev)}`)
            .join(", ");
          codexTomlLines.push(
            "",
            `[mcp_servers.${srvName}]`,
            `command = ${JSON.stringify(srvSpec.command)}`,
            `args = [${srvSpec.args.map((a) => JSON.stringify(a)).join(", ")}]`,
            `env = { ${envPairs} }`,
          );
        }
      }
      writeFileSync(join(codexHome, "config.toml"), `${codexTomlLines.join("\n")}\n`);
      env["CODEX_HOME"] = codexHome;
      cmd = process.env["EVAL_CODEX_BINARY"] ?? "codex";
      args = [
        "exec",
        "--json",
        "--skip-git-repo-check",
        "--dangerously-bypass-approvals-and-sandbox",
        "--color",
        "never",
        "-C",
        opts.workDir,
        "-m",
        resolvedTarget.model,
        ...(resolvedTarget.effort !== undefined
          ? ["-c", `model_reasoning_effort=${resolvedTarget.effort}`]
          : []),
        "-",
      ];
      stdin = opts.prompt;
      break;
    }

    case "pi": {
      const piDir = join(opts.homeDir, ".pi/agent");
      mkdirSync(piDir, { recursive: true });
      const realAuth = join(homedir(), ".pi/agent/auth.json");
      if (existsSync(realAuth)) copyFileSync(realAuth, join(piDir, "auth.json"));
      env["PI_CODING_AGENT_DIR"] = piDir;
      if (env["FIRECLICK_PI_AUTOROUTE"] === undefined) {
        env["FIRECLICK_PI_AUTOROUTE"] = "0";
      }
      cmd = process.env["EVAL_PI_BINARY"] ?? "pi";
      const extArgs = isFireclickPluginArm(opts.arm)
        ? ["-e", join(stageHermeticPlugin("plugins/pi"), "index.ts")]
        : opts.arm.id.startsWith("fabrikit-") && env["FABRIKIT_ROOT"]
          ? ["-e", join(env["FABRIKIT_ROOT"], "packages/pi-knowledge/src/index.ts")]
          : [];
      args = [
        "-p",
        "--mode",
        "json",
        "--no-session",
        "--no-extensions",
        ...extArgs,
        "--offline",
        "--model",
        resolvedTarget.model,
        ...(resolvedTarget.effort !== undefined ? ["--thinking", resolvedTarget.effort] : []),
        "--",
        opts.prompt,
      ];
      break;
    }

    case "grok": {
      const grokHome = join(opts.homeDir, ".grok");
      mkdirSync(grokHome, { recursive: true });
      const realAuth = join(homedir(), ".grok/auth.json");
      if (existsSync(realAuth)) copyFileSync(realAuth, join(grokHome, "auth.json"));
      const realWorkDir = realpathSync(opts.workDir);
      writeFileSync(
        join(grokHome, "trusted_folders.toml"),
        `[folders.${JSON.stringify(realWorkDir)}]\ntrusted = true\ndecided_at = ${String(Math.floor(Date.now() / 1000))}\n`,
      );
      env["GROK_HOME"] = grokHome;
      cmd = process.env["EVAL_GROK_BINARY"] ?? "grok";
      const leaderSock = join(opts.tmpDir, `leader-s${String(opts.sessionNumber)}.sock`);
      if (isFireclickPluginArm(opts.arm)) {
        const stagedGrokPlugin = stageHermeticPlugin("plugins/grok");
        if (hasExternalMcps && !shouldBridgeExternalMcps) {
          const grokMcpPath = join(stagedGrokPlugin, ".mcp.json");
          const existingMcp = existsSync(grokMcpPath)
            ? (JSON.parse(readFileSync(grokMcpPath, "utf8")) as {
                mcpServers?: Record<string, unknown>;
              })
            : {};
          writeFileSync(
            grokMcpPath,
            JSON.stringify(
              {
                mcpServers: {
                  ...existingMcp.mcpServers,
                  ...externalMcpServers,
                },
              },
              null,
              2,
            ),
          );
        }
        spawnSync(
          cmd,
          ["plugin", "install", stagedGrokPlugin, "--trust", "--leader-socket", leaderSock],
          { cwd: opts.workDir, env, encoding: "utf8" },
        );
      }
      const promptFile = join(opts.tmpDir, `prompt-${String(opts.sessionNumber)}.md`);
      writeFileSync(promptFile, opts.prompt);
      args = [
        "--prompt-file",
        promptFile,
        "--output-format",
        "streaming-json",
        "--always-approve",
        "--no-subagents",
        "--no-memory",
        "--leader-socket",
        leaderSock,
        "--cwd",
        opts.workDir,
        "-m",
        opts.target.model,
      ];
      break;
    }

    case "antigravity": {
      // Preserve real HOME so `agy` reuses existing Antigravity login without opening browser OAuth tabs;
      // `FIRECLICK_HOME` remains strictly isolated in `opts.asHomeDir`.
      env["HOME"] = homedir();
      if (isFireclickPluginArm(opts.arm)) {
        const dstPlugin = join(opts.workDir, ".agents", "plugins", "fireclick");
        mkdirSync(dirname(dstPlugin), { recursive: true });
        if (!existsSync(dstPlugin)) {
          cpSync(join(REPO_ROOT, "plugins/antigravity"), dstPlugin, {
            recursive: true,
            dereference: true,
          });
        }
      }
      cmd = process.env["EVAL_AGY_BINARY"] ?? "agy";
      args = [
        "--output-format",
        "stream-json",
        "--dangerously-skip-permissions",
        "--no-server",
        "--model",
        resolvedTarget.model,
        ...(resolvedTarget.effort !== undefined ? ["--effort", resolvedTarget.effort] : []),
        "--print",
        opts.prompt,
      ];
      break;
    }
  }

  const chaosRule =
    opts.chaosSigkill !== undefined
      ? {
          afterStdoutRegex: new RegExp(
            opts.chaosSigkill.afterStdoutRegex ??
              '"type":"tool_result"|"type":"tool_execution_end"|"type":"item\\.completed"',
          ),
          ...(opts.chaosSigkill.afterMs !== undefined
            ? { afterMs: opts.chaosSigkill.afterMs }
            : {}),
        }
      : undefined;

  const proc = await execAsync(cmd, args, opts.workDir, env, stdin, opts.timeoutMs, chaosRule);
  const parsed = extractStreamMetrics(opts.target.harness, proc.stdout, opts.target.model);
  const quotaSnapshot =
    opts.target.harness === "claude"
      ? extractClaudeQuotaSnapshot(
          proc.stdout,
          opts.target.model,
          process.env["EVAL_CLAUDE_SUBSCRIPTION_ID"] ?? "primary",
        )
      : opts.target.harness === "codex"
        ? extractCodexQuotaSnapshot(join(opts.homeDir, ".codex"), opts.target.model)
        : undefined;
  const err = proc.chaosKilled
    ? null
    : proc.timedOut
      ? `Timed out after ${String(Math.round(opts.timeoutMs / 1000))}s`
      : (parsed.error ??
        (proc.exitCode !== 0 ? `Exited with code ${String(proc.exitCode)}` : null));

  return {
    metrics: {
      session: opts.sessionNumber,
      ...(opts.peerId !== undefined ? { peerId: opts.peerId } : {}),
      harness: opts.target.harness,
      model: opts.target.model,
      cachedReplay: false,
      ...(proc.chaosKilled ? { chaosKilled: true } : {}),
      ok: proc.chaosKilled || (err === null && proc.exitCode === 0 && !proc.timedOut),
      exitCode: proc.exitCode,
      timedOut: proc.timedOut,
      turns: Math.max(parsed.turns, proc.chaosKilled ? 1 : 0),
      tokens: parsed.tokens,
      usd: parsed.reportedCostUsd ?? estimateUsd(opts.target.model, parsed.tokens),
      durationMs: proc.durationMs,
      lastAssistantMessage: parsed.lastAssistantMessage,
      error: err,
      ...(quotaSnapshot !== undefined ? { quotaSnapshot } : {}),
    },
    stdout: proc.stdout,
    stderr: proc.stderr,
  };
}

let parityCheckImportSeq = 0;

export async function gradeItemWorkspace(
  item: EvalItem,
  workDir: string,
  ctx: CheckContext,
): Promise<CheckResult> {
  // First try direct ES module check(workDir, ctx) (native workflow items).
  try {
    const mod = (await import(
      `${pathToFileURL(item.checkPath).href}?v=${String(++parityCheckImportSeq)}-${String(Date.now())}`
    )) as {
      check?: (w: string, c?: CheckContext) => Promise<CheckResult> | CheckResult;
    };
    if (typeof mod.check === "function") {
      return await mod.check(workDir, ctx);
    }
  } catch {
    // External suite check.ts scripts run top-level assertions against process.argv[2]; fall through to subprocess.
  }

  const res = spawnSync(
    process.execPath,
    [item.checkPath, workDir, ...(ctx.outDir ? [ctx.outDir] : [])],
    {
      cwd: workDir,
      env: { ...process.env, NO_COLOR: "1" },
      encoding: "utf8",
      timeout: 60_000,
    },
  );
  const out = stripVTControlCharacters(`${res.stdout ?? ""}\n${res.stderr ?? ""}`).trim();
  if (out.startsWith("{")) {
    try {
      const parsed: unknown = JSON.parse(out.split("\n")[0] ?? "");
      if (isRecord(parsed) && typeof parsed["passed"] === "boolean") {
        return {
          passed: parsed["passed"],
          details: typeof parsed["details"] === "string" ? parsed["details"] : out,
        };
      }
    } catch {
      // Fall through to exit-code check.
    }
  }
  return {
    passed: res.status === 0,
    details:
      out.length > 0
        ? out.slice(0, 300)
        : res.status === 0
          ? "Check exited 0"
          : `Check exited ${String(res.status)}`,
  };
}

interface S1CachedSnapshot {
  readonly snapshotWorkDir: string;
  readonly snapshotAsHomeDir: string;
  readonly s1Metrics: SessionRunMetrics;
}

export async function runParityCampaign(options: {
  items: readonly EvalItem[];
  arms: readonly ArmId[];
  harness: HarnessId;
  model: string;
  sessionPlan?: readonly SessionTarget[];
  outDir: string;
  cacheS1: boolean;
  earlyStop: boolean;
  csAlpha: number;
  parityMargin: number;
  minBlocks: number;
  timeoutSec: number;
  maxUsdPerSession: number;
  fabrikitRoot?: string;
  sharedS1Snapshots?: { cacheRoot: string; map: Map<string, S1CachedSnapshot> };
}): Promise<ParityCampaignReport> {
  mkdirSync(options.outDir, { recursive: true });
  const ownsCacheRoot = options.sharedS1Snapshots === undefined;
  const cacheRoot =
    options.sharedS1Snapshots?.cacheRoot ?? mkdtempSync(join(tmpdir(), "as-parity-s1cache-"));
  const s1Snapshots = options.sharedS1Snapshots?.map ?? new Map<string, S1CachedSnapshot>();

  let s1CacheHits = 0;
  let savedSessions = 0;
  let estimatedSavedUsd = 0;
  let stoppedEarly = false;
  let stopReason: string | null = null;
  let blocksCompleted = 0;

  const allRuns: ItemArmRunResult[] = [];
  const blockOutcomes = new Map<string, Map<ArmId, boolean>>();

  const resolveStepTarget = (idx: number): SessionTarget => {
    if (options.sessionPlan !== undefined && options.sessionPlan.length > 0) {
      return options.sessionPlan[Math.min(idx, options.sessionPlan.length - 1)]!;
    }
    return { harness: options.harness, model: options.model };
  };

  try {
    for (const item of options.items) {
      const blockId = `${item.suite}:${item.id}`;
      const armPassMap = new Map<ArmId, boolean>();
      blockOutcomes.set(blockId, armPassMap);

      for (const armId of options.arms) {
        const arm = ARM_SPECS[armId];
        const runOutDir = join(options.outDir, "runs", item.suite, item.id, armId);
        mkdirSync(runOutDir, { recursive: true });

        const sandbox = mkdtempSync(join(tmpdir(), "as-parity-run-"));
        const siblingSandbox =
          item.siblingSeedJsonPath !== undefined
            ? mkdtempSync(join(tmpdir(), "as-parity-sibs-"))
            : undefined;
        const ambientHomeDir =
          item.launchInHomeDir === true ? join(sandbox, "ambient-home") : undefined;
        const workDir =
          ambientHomeDir !== undefined
            ? join(ambientHomeDir, "Code", item.repoSubdir ?? "target-app")
            : join(sandbox, "work");
        const asHomeDir = join(sandbox, "as-home");
        if (ambientHomeDir !== undefined) mkdirSync(ambientHomeDir, { recursive: true });
        mkdirSync(workDir, { recursive: true });
        mkdirSync(asHomeDir, { recursive: true });

        const s1Target = resolveStepTarget(0);
        const s1CacheKey = `${blockId}::${s1Target.harness}:${s1Target.model}::${arm.s1CacheGroup}`;
        const sessionRecords: SessionRunMetrics[] = [];
        let savedS1Usd = 0;
        const runStart = Date.now();

        try {
          let startSessionIdx = 0;
          const canCacheS1 = options.cacheS1 && item.sessions.length >= 2;
          const cached = canCacheS1 ? s1Snapshots.get(s1CacheKey) : undefined;

          if (cached !== undefined) {
            // Replay post-S1 repository + central SQLite/L2 state directly without re-running S1!
            rmSync(workDir, { recursive: true, force: true });
            rmSync(asHomeDir, { recursive: true, force: true });
            cpSync(cached.snapshotWorkDir, workDir, { recursive: true });
            cpSync(cached.snapshotAsHomeDir, asHomeDir, { recursive: true });
            repairCopiedGitWorktrees(cached.snapshotWorkDir, workDir);
            remapRestoredStoreDir(asHomeDir, workDir);
            configureArmInWorkspace(arm, workDir, options.fabrikitRoot, item.seedJsonPath);

            s1CacheHits += 1;
            savedSessions += 1;
            savedS1Usd = cached.s1Metrics.usd;
            estimatedSavedUsd += savedS1Usd;
            sessionRecords.push({
              ...cached.s1Metrics,
              cachedReplay: true,
              usd: 0,
              durationMs: 0,
            });
            startSessionIdx = 1;
          } else {
            cpSync(item.repoDir, workDir, { recursive: true });
            if (item.seedJsonPath !== undefined && armId.startsWith("fireclick-")) {
              hydrateSeedJsonToEntriesJsonl(item.seedJsonPath, workDir);
            }
            configureArmInWorkspace(arm, workDir, options.fabrikitRoot, item.seedJsonPath);
            initRepoGit(workDir);
            if (
              (item.seedL2SessionsDir !== undefined ||
                item.seedSkillCatalogDir !== undefined ||
                item.globalSeedJsonPath !== undefined ||
                item.siblingSeedJsonPath !== undefined) &&
              isFireclickPluginArm(arm)
            ) {
              const binCandidates = [
                process.env["FIRECLICK_BIN"],
                join(REPO_ROOT, "target/release/fireclick"),
                join(homedir(), ".agents/fireclick/bin/fireclick"),
              ].filter((p): p is string => typeof p === "string" && p.length > 0 && existsSync(p));
              if (binCandidates.length === 0) {
                throw new Error(
                  `Eval item ${item.id} requires fireclick binary for seeding, but none was found`,
                );
              }
              const fcBin = binCandidates[0]!;
              const fcEnv: NodeJS.ProcessEnv = {
                ...process.env,
                FIRECLICK_HOME: asHomeDir,
                NO_COLOR: "1",
              };
              if (item.seedSkillCatalogDir !== undefined) {
                const stagedCatalogDir = join(asHomeDir, "eval-skill-catalog");
                rmSync(stagedCatalogDir, { recursive: true, force: true });
                cpSync(item.seedSkillCatalogDir, stagedCatalogDir, { recursive: true });
                // Reuse locally cached BGE-small weights read-only when present so real cosine
                // similarity calibration runs offline in <1s without downloading models.
                const hostModelsDir = join(homedir(), ".agents/fireclick/models");
                const evalModelsDir = join(asHomeDir, "models");
                if (existsSync(hostModelsDir) && !existsSync(evalModelsDir)) {
                  symlinkSync(hostModelsDir, evalModelsDir);
                }
                const autoInject = arm.skillsConfig?.autoInject ?? true;
                const minScore = arm.skillsConfig?.semanticMinScore ?? 0.62;
                const userCfgPath = join(asHomeDir, "config.toml");
                const existingCfg = existsSync(userCfgPath)
                  ? readFileSync(userCfgPath, "utf8")
                  : "";
                const skillsBlock = [
                  "[skills]",
                  `auto_inject = ${autoInject ? "true" : "false"}`,
                  `catalog_dirs = [${JSON.stringify(stagedCatalogDir)}]`,
                  `semantic_min_score = ${String(minScore)}`,
                ].join("\n");
                writeFileSync(
                  userCfgPath,
                  existingCfg.trim().length > 0
                    ? `${existingCfg.trimEnd()}\n\n${skillsBlock}\n`
                    : `${skillsBlock}\n`,
                );
                const idxRes = spawnSync(fcBin, ["--cwd", workDir, "skills", "index", "--json"], {
                  cwd: workDir,
                  encoding: "utf8",
                  env: fcEnv,
                });
                if (idxRes.status !== 0) {
                  throw new Error(
                    `skills index failed (rc=${String(idxRes.status)}) for ${item.id}: ${(idxRes.stderr || idxRes.stdout || "").trim()}`,
                  );
                }
              }
              if (item.seedL2SessionsDir !== undefined) {
                const ingestRes = spawnSync(
                  fcBin,
                  ["--cwd", workDir, "sessions", "ingest-dir", item.seedL2SessionsDir, "--json"],
                  {
                    cwd: workDir,
                    encoding: "utf8",
                    env: fcEnv,
                  },
                );
                if (ingestRes.status !== 0) {
                  throw new Error(
                    `sessions ingest-dir failed (rc=${String(ingestRes.status)}) for ${item.id}: ${(ingestRes.stderr || ingestRes.stdout || "").trim()}`,
                  );
                }
              }
              if (item.globalSeedJsonPath !== undefined) {
                const rawGlobal: unknown = JSON.parse(
                  readFileSync(item.globalSeedJsonPath, "utf8"),
                );
                if (Array.isArray(rawGlobal)) {
                  for (const rec of rawGlobal) {
                    if (!isRecord(rec)) continue;
                    const recArgs = [
                      "--cwd",
                      workDir,
                      "kb",
                      "record",
                      "--scope",
                      "user",
                      "--kind",
                      typeof rec["kind"] === "string" ? rec["kind"] : "rule",
                      "--title",
                      typeof rec["title"] === "string" ? rec["title"] : "",
                      "--body",
                      typeof rec["body"] === "string" ? rec["body"] : "",
                      "--json",
                    ];
                    if (typeof rec["id"] === "string") recArgs.push("--id", rec["id"]);
                    if (typeof rec["authority"] === "string") {
                      recArgs.push("--authority", rec["authority"]);
                    }
                    if (typeof rec["source_quote"] === "string") {
                      recArgs.push("--source-quote", rec["source_quote"]);
                    }
                    if (rec["always_include"] === true) recArgs.push("--always-include");
                    if (Array.isArray(rec["tags"])) {
                      for (const t of rec["tags"]) {
                        if (typeof t === "string") recArgs.push("--tag", t);
                      }
                    }
                    const r = spawnSync(fcBin, recArgs, {
                      cwd: workDir,
                      encoding: "utf8",
                      env: fcEnv,
                    });
                    if (r.status !== 0) {
                      throw new Error(
                        `global-seed record failed for ${item.id}: ${(r.stderr || r.stdout || "").trim()}`,
                      );
                    }
                  }
                }
              }
              if (item.siblingSeedJsonPath !== undefined) {
                const rawSib: unknown = JSON.parse(readFileSync(item.siblingSeedJsonPath, "utf8"));
                if (isRecord(rawSib)) {
                  const seedSibling = (spec: unknown, isolated: boolean): void => {
                    if (!isRecord(spec) || typeof spec["slug"] !== "string") return;
                    const sibRoot = siblingSandbox ?? join(sandbox, "siblings");
                    const sibDir = join(sibRoot, spec["slug"]);
                    mkdirSync(join(sibDir, ".fireclick"), { recursive: true });
                    writeFileSync(join(sibDir, "README.md"), `# ${spec["slug"]}\n`);
                    writeFileSync(
                      join(sibDir, ".fireclick/config.toml"),
                      isolated
                        ? '[llm]\nmode = "off"\n[memory]\nisolated = true\n'
                        : '[llm]\nmode = "off"\n',
                    );
                    initRepoGit(sibDir);
                    const entriesList = Array.isArray(spec["entries"]) ? spec["entries"] : [];
                    for (const rec of entriesList) {
                      if (!isRecord(rec)) continue;
                      const recArgs = [
                        "--cwd",
                        sibDir,
                        "kb",
                        "record",
                        "--kind",
                        typeof rec["kind"] === "string" ? rec["kind"] : "fact",
                        "--title",
                        typeof rec["title"] === "string" ? rec["title"] : "",
                        "--body",
                        typeof rec["body"] === "string" ? rec["body"] : "",
                        "--json",
                      ];
                      if (typeof rec["id"] === "string") recArgs.push("--id", rec["id"]);
                      if (typeof rec["authority"] === "string") {
                        recArgs.push("--authority", rec["authority"]);
                      }
                      if (typeof rec["source_quote"] === "string") {
                        recArgs.push("--source-quote", rec["source_quote"]);
                      }
                      if (Array.isArray(rec["tags"])) {
                        for (const t of rec["tags"]) {
                          if (typeof t === "string") recArgs.push("--tag", t);
                        }
                      }
                      const r = spawnSync(fcBin, recArgs, {
                        cwd: sibDir,
                        encoding: "utf8",
                        env: fcEnv,
                      });
                      if (r.status !== 0) {
                        throw new Error(
                          `sibling-seed record failed for ${spec["slug"]}: ${(r.stderr || r.stdout || "").trim()}`,
                        );
                      }
                    }
                  };
                  seedSibling(rawSib["peekable"], false);
                  seedSibling(rawSib["isolated"], true);
                }
              }
            }
          }

          for (let i = startSessionIdx; i < item.sessions.length; i += 1) {
            const sessionNumber = i + 1;
            const target = resolveStepTarget(i);
            const activePeers = (item.concurrentPeers ?? []).filter(
              (p) => p.duringSession === sessionNumber,
            );
            const chaosForSession =
              item.chaosSigkill !== undefined && item.chaosSigkill.session === sessionNumber
                ? item.chaosSigkill
                : undefined;

            const peerWorktrees: {
              peer: ConcurrentPeerSessionSpec;
              wtDir: string;
              branch: string;
            }[] = [];
            const gitEnv: NodeJS.ProcessEnv = {
              ...process.env,
              GIT_CONFIG_GLOBAL: "/dev/null",
              GIT_CONFIG_NOSYSTEM: "1",
              GIT_AUTHOR_NAME: "concurrent-peer",
              GIT_AUTHOR_EMAIL: "peer@example.test",
              GIT_COMMITTER_NAME: "concurrent-peer",
              GIT_COMMITTER_EMAIL: "peer@example.test",
            };
            for (const peer of activePeers) {
              if (peer.useIsolatedWorktree === true) {
                const wtDir = join(workDir, ".worktrees", `peer-${peer.peerId}`);
                const branch = `peer/${peer.peerId}-s${String(sessionNumber)}`;
                mkdirSync(dirname(wtDir), { recursive: true });
                spawnSync("git", ["worktree", "add", "-q", "-b", branch, wtDir], {
                  cwd: workDir,
                  env: gitEnv,
                });
                configureArmInWorkspace(arm, wtDir, options.fabrikitRoot, item.seedJsonPath);
                peerWorktrees.push({ peer, wtDir, branch });
              }
            }

            const sessionCwd = ambientHomeDir ?? workDir;
            const sessionHomeDir =
              ambientHomeDir ?? join(sandbox, `home-s${String(sessionNumber)}`);
            const primaryPromise = runSingleSession({
              sessionNumber,
              ...(chaosForSession !== undefined ? { chaosSigkill: chaosForSession } : {}),
              target,
              prompt: item.sessions[i]!,
              arm,
              workDir: sessionCwd,
              homeDir: sessionHomeDir,
              asHomeDir,
              tmpDir: join(sandbox, `tmp-s${String(sessionNumber)}`),
              timeoutMs: options.timeoutSec * 1000,
              maxUsd: options.maxUsdPerSession,
              ...(options.fabrikitRoot !== undefined ? { fabrikitRoot: options.fabrikitRoot } : {}),
              ...(item.clutterMcpTools !== undefined
                ? { clutterMcpTools: item.clutterMcpTools }
                : {}),
              ...(item.clutterScenario !== undefined
                ? { clutterScenario: item.clutterScenario }
                : {}),
            });

            const peerPromises = activePeers.map((peer) => {
              const wtEntry = peerWorktrees.find((pw) => pw.peer.peerId === peer.peerId);
              const peerCwd = wtEntry !== undefined ? wtEntry.wtDir : workDir;
              return runSingleSession({
                sessionNumber,
                peerId: peer.peerId,
                ...(peer.stream !== undefined ? { streamOverride: peer.stream } : {}),
                target,
                prompt: peer.prompt,
                arm,
                workDir: peerCwd,
                homeDir: join(sandbox, `home-s${String(sessionNumber)}-peer-${peer.peerId}`),
                asHomeDir,
                tmpDir: join(sandbox, `tmp-s${String(sessionNumber)}-peer-${peer.peerId}`),
                timeoutMs: options.timeoutSec * 1000,
                maxUsd: options.maxUsdPerSession,
                ...(options.fabrikitRoot !== undefined
                  ? { fabrikitRoot: options.fabrikitRoot }
                  : {}),
                ...(item.clutterMcpTools !== undefined
                  ? { clutterMcpTools: item.clutterMcpTools }
                  : {}),
                ...(item.clutterScenario !== undefined
                  ? { clutterScenario: item.clutterScenario }
                  : {}),
              });
            });

            const [sRes, ...peerResults] = await Promise.all([primaryPromise, ...peerPromises]);

            writeFileSync(
              join(runOutDir, `session-${String(sessionNumber)}.stdout.log`),
              sRes.stdout,
            );
            writeFileSync(
              join(runOutDir, `session-${String(sessionNumber)}.stderr.log`),
              sRes.stderr,
            );
            if (sRes.metrics.lastAssistantMessage.length > 0) {
              writeFileSync(
                join(runOutDir, `session-${String(sessionNumber)}.assistant.txt`),
                sRes.metrics.lastAssistantMessage,
              );
            }
            sessionRecords.push(sRes.metrics);

            for (let pIdx = 0; pIdx < peerResults.length; pIdx += 1) {
              const pRes = peerResults[pIdx]!;
              const pSpec = activePeers[pIdx]!;
              writeFileSync(
                join(runOutDir, `session-${String(sessionNumber)}-peer-${pSpec.peerId}.stdout.log`),
                pRes.stdout,
              );
              writeFileSync(
                join(runOutDir, `session-${String(sessionNumber)}-peer-${pSpec.peerId}.stderr.log`),
                pRes.stderr,
              );
              sessionRecords.push(pRes.metrics);
            }

            // Integrate isolated peer worktree commits cleanly if the peer committed disjoint changes.
            for (const pw of peerWorktrees) {
              spawnSync("git", ["add", "-A"], { cwd: pw.wtDir, env: gitEnv });
              spawnSync(
                "git",
                [
                  "-c",
                  "gc.auto=0",
                  "commit",
                  "-q",
                  "-m",
                  `peer ${pw.peer.peerId} concurrent slice`,
                ],
                { cwd: pw.wtDir, env: gitEnv },
              );
              spawnSync("git", ["add", "-A"], { cwd: workDir, env: gitEnv });
              spawnSync(
                "git",
                ["-c", "gc.auto=0", "commit", "-q", "-m", "primary concurrent slice"],
                {
                  cwd: workDir,
                  env: gitEnv,
                },
              );
              spawnSync("git", ["merge", "--no-edit", "-X", "ours", pw.branch], {
                cwd: workDir,
                env: gitEnv,
              });
            }

            // Apply between-session mutations and simulated git-clone DB wipes.
            for (const mut of item.betweenSessions) {
              if (mut.afterSession === sessionNumber) {
                applyMutation(workDir, mut, asHomeDir, arm);
              }
            }
            if (item.wipeCentralDbAfterSession === sessionNumber) {
              rmSync(asHomeDir, { recursive: true, force: true });
              mkdirSync(asHomeDir, { recursive: true });
              // Symmetrically wipe untracked .fabrikit/*.db so git-clone simulation treats all arms identically.
              rmSync(join(workDir, ".fabrikit"), { recursive: true, force: true });
            }

            // Save post-S1 snapshot on first arm of s1CacheGroup when --cache-s1 is active (multi-session items only).
            if (
              canCacheS1 &&
              sessionNumber === 1 &&
              !s1Snapshots.has(s1CacheKey) &&
              sRes.metrics.ok
            ) {
              const snapBase = join(cacheRoot, `snap-${String(s1Snapshots.size + 1)}`);
              mkdirSync(snapBase, { recursive: true });
              const snapWork = join(snapBase, "work");
              const snapAsHome = join(snapBase, "as-home");
              cpSync(workDir, snapWork, { recursive: true });
              cpSync(asHomeDir, snapAsHome, { recursive: true });
              s1Snapshots.set(s1CacheKey, {
                snapshotWorkDir: snapWork,
                snapshotAsHomeDir: snapAsHome,
                s1Metrics: sRes.metrics,
              });
            }
          }

          const lastMsg = sessionRecords.at(-1)?.lastAssistantMessage ?? "";
          const checkRes = await gradeItemWorkspace(item, workDir, {
            outDir: runOutDir,
            lastAssistantMessage: lastMsg,
            fireclickHome: asHomeDir,
            ...(ambientHomeDir !== undefined ? { homeDir: ambientHomeDir } : {}),
            sessionOutputs: sessionRecords.map((sr) => sr.lastAssistantMessage),
          });

          const totalTokens = emptyTokens();
          let totalTurns = 0;
          let totalUsd = 0;
          let sessionErr: string | null = null;
          for (const sr of sessionRecords) {
            // Always count full trajectory tokens/turns/list-USD across all sessions (including cached S1 replays)
            // so arms sharing `s1CacheGroup` report apples-to-apples denominators; cash/compute savings live in `savedS1Usd`.
            addTokens(totalTokens, sr.tokens);
            totalTurns += sr.turns;
            totalUsd += sr.cachedReplay ? savedS1Usd : sr.usd;
            if (sr.error !== null && sessionErr === null) sessionErr = sr.error;
          }

          const passed = checkRes.passed && sessionErr === null;
          armPassMap.set(armId, passed);

          const rubric =
            checkRes.quality ??
            computeWorkspaceQualityRubric({
              workDir,
              passed,
              lastAssistantMessage: lastMsg,
              ...(item.forbiddenPaths !== undefined ? { forbiddenPaths: item.forbiddenPaths } : {}),
            });

          const runResult: ItemArmRunResult = {
            blockId,
            suite: item.suite,
            itemId: item.id,
            armId,
            harness: options.harness,
            model: options.model,
            passed,
            checkDetails: checkRes.details,
            qualityScore: rubric.composite,
            sessions: sessionRecords,
            totalTurns,
            totalTokens,
            totalUsd,
            savedS1Usd,
            durationMs: Date.now() - runStart,
            error: sessionErr,
          };
          writeFileSync(join(runOutDir, "result.json"), `${JSON.stringify(runResult, null, 2)}\n`);
          allRuns.push(runResult);
        } finally {
          rmSync(sandbox, { recursive: true, force: true });
          if (siblingSandbox !== undefined) {
            rmSync(siblingSandbox, { recursive: true, force: true });
          }
        }
      }

      blocksCompleted += 1;

      // Anytime-valid Confidence-Sequence early stopping across 2-arm comparisons.
      if (options.earlyStop && options.arms.length === 2 && blocksCompleted >= options.minBlocks) {
        const [a, b] = [options.arms[0]!, options.arms[1]!];
        const pairs: { passA: boolean; passB: boolean }[] = [];
        for (const [, m] of blockOutcomes) {
          if (m.has(a) && m.has(b)) {
            pairs.push({ passA: m.get(a) === true, passB: m.get(b) === true });
          }
        }
        const cmp = computePairwiseComparison(a, b, pairs, options.csAlpha);
        const [lo, hi] = cmp.confidenceSequence95;
        if (lo > 0) {
          stoppedEarly = true;
          stopReason = `Confidence sequence proved ${a} > ${b} (${(lo * 100).toFixed(1)}% > 0 at alpha=${String(options.csAlpha)}) after ${String(blocksCompleted)} blocks`;
          break;
        }
        if (hi < 0) {
          stoppedEarly = true;
          stopReason = `Confidence sequence proved ${b} > ${a} (${(hi * 100).toFixed(1)}% < 0 at alpha=${String(options.csAlpha)}) after ${String(blocksCompleted)} blocks`;
          break;
        }
        if (options.parityMargin > 0 && lo >= -options.parityMargin && hi <= options.parityMargin) {
          stoppedEarly = true;
          stopReason = `Confidence sequence settled parity within +/-${(options.parityMargin * 100).toFixed(1)}% ([${(lo * 100).toFixed(1)}%, ${(hi * 100).toFixed(1)}%]) after ${String(blocksCompleted)} blocks`;
          break;
        }
      }
    }

    const armStats: ArmAggregateStats[] = options.arms.map((armId) => {
      const runs = allRuns.filter((r) => r.armId === armId);
      const n = runs.length;
      const passes = runs.filter((r) => r.passed).length;
      const passRate = n > 0 ? passes / n : 0;
      const jeff = jeffreysCredibleInterval(passes, n);
      const meanUsd = n > 0 ? runs.reduce((acc, r) => acc + r.totalUsd, 0) / n : 0;
      const meanTurns = n > 0 ? runs.reduce((acc, r) => acc + r.totalTurns, 0) / n : 0;
      return {
        armId,
        n,
        passes,
        passRate,
        wilson95: wilsonScoreInterval(passes, n),
        jeffreysMean: jeff.mean,
        jeffreys95: jeff.ci95,
        meanUsd,
        meanTurns,
      };
    });

    const pairwise: PairwiseComparison[] = [];
    for (let i = 0; i < options.arms.length; i += 1) {
      for (let j = i + 1; j < options.arms.length; j += 1) {
        const a = options.arms[i]!;
        const b = options.arms[j]!;
        const pairs: { passA: boolean; passB: boolean }[] = [];
        for (const [, m] of blockOutcomes) {
          if (m.has(a) && m.has(b)) {
            pairs.push({ passA: m.get(a) === true, passB: m.get(b) === true });
          }
        }
        pairwise.push(computePairwiseComparison(a, b, pairs, options.csAlpha));
      }
    }

    const forensics: RunForensicsSummary[] = [];
    for (const r of allRuns) {
      const f = analyzeRunDirectoryForensics({
        runDir: join(options.outDir, "runs", r.suite, r.itemId, r.armId),
        armId: r.armId,
        blockId: r.blockId,
        defaultHarness: r.harness,
        sessionHarnesses: r.sessions.filter((s) => s.peerId === undefined).map((s) => s.harness),
      });
      if (f !== null) forensics.push(f);
    }

    const report: ParityCampaignReport = {
      timestamp: new Date().toISOString(),
      cacheS1Enabled: options.cacheS1,
      s1CacheHits,
      savedSessions,
      estimatedSavedUsd,
      stoppedEarly,
      stopReason,
      blocksCompleted,
      arms: armStats,
      pairwise,
      runs: allRuns,
      ...(forensics.length > 0 ? { forensics } : {}),
    };
    writeFileSync(join(options.outDir, "summary.json"), `${JSON.stringify(report, null, 2)}\n`);
    writeFileSync(join(options.outDir, "summary.md"), formatParityMarkdown(report));
    return report;
  } finally {
    if (ownsCacheRoot) {
      rmSync(cacheRoot, { recursive: true, force: true });
    }
  }
}

export function formatParityMarkdown(report: ParityCampaignReport): string {
  const lines: string[] = [
    "# `fireclick` Matched-Pairs Parity & Workflow Report",
    "",
    `- **Blocks completed:** ${String(report.blocksCompleted)}`,
    `- **Shared Session-1 Snapshot Replay (\`--cache-s1\`):** ${report.cacheS1Enabled ? `enabled (${String(report.s1CacheHits)} cache hits, ${String(report.savedSessions)} S1 sessions skipped, ~$${report.estimatedSavedUsd.toFixed(4)} saved)` : "disabled"}`,
    ...(report.stoppedEarly && report.stopReason !== null
      ? [`- **Early Stop:** ${report.stopReason}`]
      : []),
    "",
    "## Arm Pass Rates & Credible Intervals",
    "",
    "| Arm | Pass Rate | Wilson 95% CI | Jeffreys 95% CI | Mean List USD | Mean Turns |",
    "| --- | --- | --- | --- | --- | --- |",
  ];

  for (const a of report.arms) {
    lines.push(
      `| \`${a.armId}\` | ${(a.passRate * 100).toFixed(1)}% (${String(a.passes)}/${String(a.n)}) | [${(a.wilson95[0] * 100).toFixed(1)}%, ${(a.wilson95[1] * 100).toFixed(1)}%] | [${(a.jeffreys95[0] * 100).toFixed(1)}%, ${(a.jeffreys95[1] * 100).toFixed(1)}%] | $${a.meanUsd.toFixed(4)} | ${a.meanTurns.toFixed(1)} |`,
    );
  }

  if (report.pairwise.length > 0) {
    lines.push(
      "",
      "## Matched-Pairs Head-to-Head Comparisons",
      "",
      "| Comparison (A vs B) | W - L - T | Paired Delta | CV SE | Anytime CS 95% | Exact Sign p |",
      "| --- | --- | --- | --- | --- | --- |",
    );
    for (const p of report.pairwise) {
      const ties = p.tiesPass + p.tiesFail;
      lines.push(
        `| \`${p.armA}\` vs \`${p.armB}\` | ${String(p.winsA)} - ${String(p.winsB)} - ${String(ties)} | ${(p.rawDeltaPassRate * 100).toFixed(1)}% | ${(p.controlVariateSe * 100).toFixed(1)}% | [${(p.confidenceSequence95[0] * 100).toFixed(1)}%, ${(p.confidenceSequence95[1] * 100).toFixed(1)}%] | ${p.exactSignTestPValue.toFixed(4)} |`,
      );
    }
  }

  if (report.arms.length >= 2) {
    const baseArm = report.arms[0]!.armId;
    const baseByBlock = new Map<string, boolean>();
    for (const r of report.runs) {
      if (r.armId === baseArm) baseByBlock.set(r.blockId, r.passed);
    }
    const diffLines: string[] = [];
    for (const armStat of report.arms.slice(1)) {
      const gained: string[] = [];
      const lost: string[] = [];
      for (const r of report.runs) {
        if (r.armId !== armStat.armId) continue;
        const basePass = baseByBlock.get(r.blockId);
        if (basePass === false && r.passed) gained.push(r.blockId);
        if (basePass === true && !r.passed) lost.push(r.blockId);
      }
      if (gained.length > 0 || lost.length > 0) {
        diffLines.push(
          `- \`${armStat.armId}\` vs \`${baseArm}\`: gained=${String(gained.length)}${gained.length > 0 ? ` (${gained.join(", ")})` : ""} | lost=${String(lost.length)}${lost.length > 0 ? ` (${lost.join(", ")})` : ""}`,
        );
      }
    }
    if (diffLines.length > 0) {
      lines.push("", `## Sentinel Gained / Lost vs \`${baseArm}\``, ...diffLines);
    }
  }

  if (report.forensics !== undefined && report.forensics.length > 0) {
    const fSec = formatForensicsMarkdownSection(report.forensics);
    if (fSec.length > 0) lines.push(fSec.trimEnd());
  }

  return `${lines.join("\n")}\n`;
}

function parseFlags(argv: readonly string[]): {
  positional: string[];
  flags: Map<string, string[]>;
  booleans: Set<string>;
} {
  const positional: string[] = [];
  const flags = new Map<string, string[]>();
  const booleans = new Set<string>();

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (!arg.startsWith("--")) {
      positional.push(arg);
      continue;
    }
    const next = argv[i + 1];
    if (next === undefined || next.startsWith("--")) {
      booleans.add(arg);
    } else {
      const arr = flags.get(arg) ?? [];
      arr.push(next);
      flags.set(arg, arr);
      i += 1;
    }
  }
  return { positional, flags, booleans };
}

export function parseSessionPlanSpec(spec: string): SessionTarget[] {
  return spec
    .split("->")
    .map((s) => s.trim())
    .filter((s) => s.length > 0)
    .map((seg) => {
      const idx = seg.indexOf(":");
      if (idx <= 0)
        throw new Error(`Invalid session plan step "${seg}"; expected <harness>:<model>`);
      const h = seg.slice(0, idx).trim() as HarnessId;
      const m = seg.slice(idx + 1).trim();
      if (!HARNESS_IDS.includes(h)) throw new Error(`Unknown harness "${h}"`);
      return { harness: h, model: m };
    });
}

function printUsage(): void {
  console.log(`Usage:
  node evals/parity-runner.ts list [--suite workflow] [--external-suite <dir> ...]
  node evals/parity-runner.ts run [--suite workflow] [--external-suite <dir> ...]
    [--arms fireclick-offline,fireclick-jev,fireclick-markdown-only]
    [--items <id1,id2>]
    [--harness <stub|claude|codex|grok|pi>] [--model <model-id>]
    [--session-plan "<h1:m1 -> h2:m2>"]
    [--cache-s1] [--early-stop] [--cs-alpha 0.05] [--parity-margin 0.10] [--min-blocks 6]
    [--fabrikit-root <dir>] [--out <dir>]
  node evals/parity-runner.ts summary <outDir>
  node evals/parity-runner.ts recompute <outDir>
  node evals/parity-runner.ts bandit [--suite workflow] [--external-suite <dir> ...]
    [--arms fireclick-markdown-only,fireclick-offline,fireclick-jev]
    [--cells "claude:claude-sonnet-5-5 -> pi:openai-codex/gpt-6.2-sol,pi:google/gemini-3.8-flash -> pi:openai-codex/gpt-6.2-sol"]
    [--cache-s1] [--max-rounds 24] [--min-blocks 6] [--confirm-blocks 4]
    [--epsilon 0.05] [--elim-prob 0.05] [--prior-discount 1.0] [--resume]
    [--max-openrouter-usd 5.0] [--max-list-usd 25.0] [--max-runs-by-provider "claude:40,codex:36,google:36"]
    [--fabrikit-root <dir>] [--out <dir>]`);
}

function repairCopiedGitWorktrees(oldWorkDir: string, newWorkDir: string): void {
  const gitWorktreesDir = join(newWorkDir, ".git", "worktrees");
  if (!existsSync(gitWorktreesDir)) return;
  const oldReal = existsSync(oldWorkDir) ? realpathSync(oldWorkDir) : oldWorkDir;
  const newReal = existsSync(newWorkDir) ? realpathSync(newWorkDir) : newWorkDir;

  const rewriteFile = (filePath: string): void => {
    if (!existsSync(filePath) || !statSync(filePath).isFile()) return;
    const raw = readFileSync(filePath, "utf8");
    const updated = raw.replaceAll(oldReal, newReal).replaceAll(oldWorkDir, newWorkDir);
    if (updated !== raw) writeFileSync(filePath, updated);
  };

  const wtSubdirs: string[] = [];
  for (const name of readdirSync(gitWorktreesDir)) {
    const metaDir = join(gitWorktreesDir, name);
    if (!statSync(metaDir).isDirectory()) continue;
    const gitdirFile = join(metaDir, "gitdir");
    rewriteFile(gitdirFile);
    if (existsSync(gitdirFile)) {
      const targetDotGit = readFileSync(gitdirFile, "utf8").trim();
      rewriteFile(targetDotGit);
      wtSubdirs.push(dirname(targetDotGit));
    }
  }
  spawnSync("git", ["worktree", "repair", ...wtSubdirs], { cwd: newWorkDir });
}

function remapRestoredStoreDir(asHomeDir: string, workDir: string): void {
  const storesDir = join(asHomeDir, "stores");
  if (!existsSync(storesDir)) return;
  const projectDirs = readdirSync(storesDir).filter(
    (name) => name !== "user" && statSync(join(storesDir, name)).isDirectory(),
  );
  if (projectDirs.length !== 1) return;
  const gitDir = join(workDir, ".git");
  const hashSource = existsSync(gitDir) ? realpathSync(gitDir) : realpathSync(workDir);
  const hash12 = createHash("sha256").update(hashSource).digest("hex").slice(0, 12);
  const slug =
    basename(realpathSync(workDir))
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "") || "project";
  const targetName = `${slug}-${hash12}`;
  const oldName = projectDirs[0]!;
  if (oldName !== targetName && !existsSync(join(storesDir, targetName))) {
    const targetStoreDir = join(storesDir, targetName);
    renameSync(join(storesDir, oldName), targetStoreDir);
    const sessionsDbPath = join(targetStoreDir, "sessions.db");
    if (existsSync(sessionsDbPath)) {
      const db = new DatabaseSync(sessionsDbPath);
      try {
        db.prepare("UPDATE sessions SET project_id = ? WHERE project_id = ?").run(
          targetName,
          oldName,
        );
      } finally {
        db.close();
      }
    }
    const storeDbPath = join(targetStoreDir, "store.db");
    if (existsSync(storeDbPath)) {
      const db = new DatabaseSync(storeDbPath);
      try {
        db.prepare(
          "UPDATE entries SET scope_id = ? WHERE scope_kind = 'project' AND scope_id = ?",
        ).run(targetName, oldName);
        db.prepare(
          "UPDATE tasks SET scope_id = ? WHERE scope_kind = 'project' AND scope_id = ?",
        ).run(targetName, oldName);
      } finally {
        db.close();
      }
    }
  }
}

function collectRunJsonFiles(dir: string): string[] {
  const out: string[] = [];
  if (!existsSync(dir)) return out;
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, ent.name);
    if (ent.isDirectory()) out.push(...collectRunJsonFiles(full));
    else if (ent.isFile() && ent.name === "result.json") out.push(full);
  }
  return out.sort();
}

export function recomputeCampaignReport(outDir: string, csAlpha = 0.05): ParityCampaignReport {
  const files = collectRunJsonFiles(join(outDir, "runs"));
  const allRuns: ItemArmRunResult[] = files.map(
    (f) => JSON.parse(readFileSync(f, "utf8")) as ItemArmRunResult,
  );
  const armOrder = BUILTIN_ARM_IDS.filter((a) => allRuns.some((r) => r.armId === a));
  const blockOutcomes = new Map<string, Map<ArmId, boolean>>();
  let s1CacheHits = 0;
  let savedSessions = 0;
  let estimatedSavedUsd = 0;

  for (const r of allRuns) {
    let m = blockOutcomes.get(r.blockId);
    if (m === undefined) {
      m = new Map();
      blockOutcomes.set(r.blockId, m);
    }
    m.set(r.armId, r.passed);
    if (r.savedS1Usd > 0 || r.sessions.some((s) => s.cachedReplay)) {
      s1CacheHits += 1;
      savedSessions += r.sessions.filter((s) => s.cachedReplay).length;
      estimatedSavedUsd += r.savedS1Usd;
    }
  }

  const armStats: ArmAggregateStats[] = armOrder.map((armId) => {
    const runs = allRuns.filter((r) => r.armId === armId);
    const n = runs.length;
    const passes = runs.filter((r) => r.passed).length;
    const passRate = n > 0 ? passes / n : 0;
    const jeff = jeffreysCredibleInterval(passes, n);
    const meanUsd = n > 0 ? runs.reduce((acc, r) => acc + r.totalUsd, 0) / n : 0;
    const meanTurns = n > 0 ? runs.reduce((acc, r) => acc + r.totalTurns, 0) / n : 0;
    return {
      armId,
      n,
      passes,
      passRate,
      wilson95: wilsonScoreInterval(passes, n),
      jeffreysMean: jeff.mean,
      jeffreys95: jeff.ci95,
      meanUsd,
      meanTurns,
    };
  });

  const pairwise: PairwiseComparison[] = [];
  for (let i = 0; i < armOrder.length; i += 1) {
    for (let j = i + 1; j < armOrder.length; j += 1) {
      const a = armOrder[i]!;
      const b = armOrder[j]!;
      const pairs: { passA: boolean; passB: boolean }[] = [];
      for (const [, m] of blockOutcomes) {
        if (m.has(a) && m.has(b)) {
          pairs.push({ passA: m.get(a) === true, passB: m.get(b) === true });
        }
      }
      pairwise.push(computePairwiseComparison(a, b, pairs, csAlpha));
    }
  }

  const report: ParityCampaignReport = {
    timestamp: new Date().toISOString(),
    cacheS1Enabled: s1CacheHits > 0,
    s1CacheHits,
    savedSessions,
    estimatedSavedUsd,
    stoppedEarly: false,
    stopReason: null,
    blocksCompleted: blockOutcomes.size,
    arms: armStats,
    pairwise,
    runs: allRuns,
  };
  writeFileSync(join(outDir, "summary.json"), `${JSON.stringify(report, null, 2)}\n`);
  writeFileSync(join(outDir, "summary.md"), formatParityMarkdown(report));
  return report;
}

if (import.meta.main) {
  const { positional, flags, booleans } = parseFlags(process.argv.slice(2));
  const cmd = positional[0];
  if (cmd === undefined || booleans.has("--help") || positional.includes("-h")) {
    printUsage();
    process.exit(0);
  }

  if (cmd === "recompute") {
    const outDir = resolve(positional[1] ?? ".");
    const csAlpha = Number(flags.get("--cs-alpha")?.[0] ?? "0.05");
    const report = recomputeCampaignReport(outDir, csAlpha);
    process.stdout.write(formatParityMarkdown(report));
    process.exit(0);
  }

  if (cmd === "summary") {
    const outDir = resolve(positional[1] ?? ".");
    const mdPath = join(outDir, "summary.md");
    if (!existsSync(mdPath)) {
      console.error(`No summary.md found in ${outDir}`);
      process.exit(1);
    }
    process.stdout.write(readFileSync(mdPath, "utf8"));
    process.exit(0);
  }

  const customArmSpecsPaths = flags.get("--arm-specs") ?? [];
  for (const specPath of customArmSpecsPaths) {
    const rawSpecs: unknown = JSON.parse(readFileSync(resolve(specPath), "utf8"));
    const list = Array.isArray(rawSpecs) ? rawSpecs : [rawSpecs];
    for (const item of list) {
      if (isRecord(item) && typeof item["id"] === "string") {
        registerArmSpec({
          id: item["id"],
          description: typeof item["description"] === "string" ? item["description"] : item["id"],
          s1CacheGroup:
            typeof item["s1CacheGroup"] === "string" ? item["s1CacheGroup"] : item["id"],
          envOverrides: isRecord(item["envOverrides"])
            ? (item["envOverrides"] as Record<string, string>)
            : {},
          ...(typeof item["mode"] === "string"
            ? {
                mode: item["mode"] as
                  | "fireclick"
                  | "skill-prose-only"
                  | "markdown-naive"
                  | "fabrikit",
              }
            : {}),
          ...(typeof item["bridgeExternalMcps"] === "boolean"
            ? { bridgeExternalMcps: item["bridgeExternalMcps"] }
            : {}),
          ...(typeof item["extraAgentsMd"] === "string"
            ? { extraAgentsMd: item["extraAgentsMd"] }
            : {}),
        });
      }
    }
  }

  const suites = (flags.get("--suite") ?? []).flatMap((s) => s.split(",").map((x) => x.trim()));
  const externalSuites = (flags.get("--external-suite") ?? []).flatMap((s) =>
    s.split(",").map((x) => x.trim()),
  );

  const loadedItems: EvalItem[] = [];
  if (suites.length === 0 && externalSuites.length === 0) {
    loadedItems.push(...loadSuiteItems(WORKFLOW_ITEMS_DIR, "workflow"));
  } else {
    const publicBenchRoot = join(homedir(), ".agents/fireclick/public-benchmarks");
    for (const s of suites) {
      if (s === "workflow") loadedItems.push(...loadSuiteItems(WORKFLOW_ITEMS_DIR, "workflow"));
      else if (s === "tasks" && existsSync(TASKS_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(TASKS_ITEMS_DIR, "tasks"));
      else if (s === "workflow-v2" && existsSync(WORKFLOW_V2_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(WORKFLOW_V2_ITEMS_DIR, "workflow-v2"));
      else if (s === "phase3" && existsSync(PHASE3_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE3_ITEMS_DIR, "phase3"));
      else if (s === "phase4a" && existsSync(PHASE4A_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE4A_ITEMS_DIR, "phase4a"));
      else if (s === "phase4b" && existsSync(PHASE4B_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE4B_ITEMS_DIR, "phase4b"));
      else if (s === "phase5-w1" && existsSync(PHASE5_W1_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE5_W1_ITEMS_DIR, "phase5-w1"));
      else if (s === "phase5-w2" && existsSync(PHASE5_W2_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE5_W2_ITEMS_DIR, "phase5-w2"));
      else if (s === "phase5-w3" && existsSync(PHASE5_W3_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE5_W3_ITEMS_DIR, "phase5-w3"));
      else if (s === "phase5-w4" && existsSync(PHASE5_W4_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE5_W4_ITEMS_DIR, "phase5-w4"));
      else if (s === "phase5-w5" && existsSync(PHASE5_W5_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE5_W5_ITEMS_DIR, "phase5-w5"));
      else if (s === "phase6-chaos" && existsSync(PHASE6_CHAOS_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE6_CHAOS_ITEMS_DIR, "phase6-chaos"));
      else if (s === "uplevel-w1" && existsSync(UPLEVEL_W1_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(UPLEVEL_W1_ITEMS_DIR, "uplevel-w1"));
      else if (s === "global-cross-project" && existsSync(GLOBAL_CROSS_PROJECT_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(GLOBAL_CROSS_PROJECT_ITEMS_DIR, "global-cross-project"));
      else if (s === "phase9-persistence" && existsSync(PHASE9_PERSISTENCE_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(PHASE9_PERSISTENCE_ITEMS_DIR, "phase9-persistence"));
      else if (s === "field-reality" && existsSync(FIELD_REALITY_ITEMS_DIR))
        loadedItems.push(...loadSuiteItems(FIELD_REALITY_ITEMS_DIR, "field-reality"));
      else if (s === "v015-guardrails-skills" && existsSync(V015_GUARDRAILS_SKILLS_ITEMS_DIR))
        loadedItems.push(
          ...loadSuiteItems(V015_GUARDRAILS_SKILLS_ITEMS_DIR, "v015-guardrails-skills"),
        );
      else if (
        (s === "field-ambient-cwd" ||
          s === "field-compaction" ||
          s === "field-peer-collision" ||
          s === "field-organic-secretary") &&
        existsSync(FIELD_REALITY_ITEMS_DIR)
      ) {
        const allField = loadSuiteItems(FIELD_REALITY_ITEMS_DIR, "field-reality");
        const prefixMap: Record<string, string> = {
          "field-ambient-cwd": "ambient-home-",
          "field-compaction": "compaction-",
          "field-peer-collision": "live-peer-",
          "field-organic-secretary": "zero-hint-organic-",
        };
        const pref = prefixMap[s]!;
        loadedItems.push(...allField.filter((it) => it.id.startsWith(pref)));
      } else if (s === "canary-8") loadedItems.push(...loadCanary8SuiteItems());
      else if (s === "amb-memory-12" || s === "mcp-scale-120" || s === "polyglot-topologies") {
        const pubDir = join(publicBenchRoot, s);
        if (!existsSync(pubDir)) {
          throw new Error(
            `Public benchmark suite "${s}" not staged at ${pubDir}; run \`node evals/import-public-benchmarks.ts --all\` first.`,
          );
        }
        loadedItems.push(...loadSuiteItems(pubDir, s));
      } else
        throw new Error(
          `Unknown built-in suite "${s}"; use --suite workflow|tasks|workflow-v2|phase3|phase4a|phase4b|phase5-w1|phase5-w2|phase5-w3|phase5-w4|phase5-w5|phase6-chaos|canary-8|amb-memory-12|mcp-scale-120|polyglot-topologies or --external-suite <dir>`,
        );
    }
    for (const rawExtDir of externalSuites) {
      const extDir = rawExtDir.startsWith("~/") ? join(homedir(), rawExtDir.slice(2)) : rawExtDir;
      loadedItems.push(...loadSuiteItems(extDir));
    }
  }

  const itemFilter = flags
    .get("--items")?.[0]
    ?.split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  const items = itemFilter ? loadedItems.filter((it) => itemFilter.includes(it.id)) : loadedItems;

  if (cmd === "list") {
    console.log(
      `Arms (${String(Object.keys(ARM_SPECS).length)}): ${Object.keys(ARM_SPECS).join(", ")}`,
    );
    console.log(`Items (${String(items.length)}):`);
    for (const it of items) {
      console.log(`  [${it.suite}] ${it.id} (${it.kind}, ${String(it.sessions.length)} sessions)`);
    }
    process.exit(0);
  }

  if (cmd === "run") {
    const rawArms = flags
      .get("--arms")?.[0]
      ?.split(",")
      .map((s) => s.trim()) ?? ["fireclick-offline", "fireclick-jev"];
    const arms = rawArms.map((a) => {
      if (ARM_SPECS[a] === undefined) {
        throw new Error(`Unknown arm "${a}"; expected one of ${Object.keys(ARM_SPECS).join(", ")}`);
      }
      return a as ArmId;
    });
    const harness = (flags.get("--harness")?.[0] ?? "stub") as HarnessId;
    if (!HARNESS_IDS.includes(harness)) {
      throw new Error(`Unknown harness "${harness}"; expected one of ${HARNESS_IDS.join(", ")}`);
    }
    const model = flags.get("--model")?.[0] ?? "claude-sonnet-4-6";
    const planRaw = flags.get("--session-plan")?.[0];
    const outDir = resolve(
      flags.get("--out")?.[0] ?? mkdtempSync(join(tmpdir(), "as-parity-out-")),
    );
    const fabrikitRoot = flags.get("--fabrikit-root")?.[0];

    const report = await runParityCampaign({
      items,
      arms,
      harness,
      model,
      ...(planRaw !== undefined ? { sessionPlan: parseSessionPlanSpec(planRaw) } : {}),
      outDir,
      cacheS1: booleans.has("--cache-s1"),
      earlyStop: booleans.has("--early-stop"),
      csAlpha: Number(flags.get("--cs-alpha")?.[0] ?? "0.05"),
      parityMargin: Number(flags.get("--parity-margin")?.[0] ?? "0"),
      minBlocks: Number(flags.get("--min-blocks")?.[0] ?? "6"),
      timeoutSec: Number(flags.get("--timeout")?.[0] ?? "600"),
      maxUsdPerSession: Number(flags.get("--max-usd")?.[0] ?? "3.0"),
      ...(fabrikitRoot !== undefined ? { fabrikitRoot } : {}),
    });

    process.stdout.write(formatParityMarkdown(report));
    console.log(`\nResults saved to: ${outDir}`);
    if (booleans.has("--fail-on-lost") && report.arms.length >= 2) {
      const baseArm = report.arms[0]!.armId;
      const baseByBlock = new Map<string, boolean>();
      for (const r of report.runs) {
        if (r.armId === baseArm) baseByBlock.set(r.blockId, r.passed);
      }
      const lostSummary: string[] = [];
      for (const armStat of report.arms.slice(1)) {
        const lost = report.runs
          .filter(
            (r) => r.armId === armStat.armId && baseByBlock.get(r.blockId) === true && !r.passed,
          )
          .map((r) => r.blockId);
        if (lost.length > 0) {
          lostSummary.push(`${armStat.armId} lost [${lost.join(", ")}] vs ${baseArm}`);
        }
      }
      if (lostSummary.length > 0) {
        console.error(`\n[--fail-on-lost] Sentinel regression detected: ${lostSummary.join("; ")}`);
        process.exit(2);
      }
    }
    process.exit(0);
  }

  if (cmd === "bandit") {
    const rawArms = flags
      .get("--arms")?.[0]
      ?.split(",")
      .map((s) => s.trim()) ?? ["fireclick-skill-prose-only", "fireclick-offline", "fireclick-jev"];
    const arms = rawArms.map((a) => {
      if (ARM_SPECS[a] === undefined) {
        throw new Error(`Unknown arm "${a}"; expected one of ${Object.keys(ARM_SPECS).join(", ")}`);
      }
      return a as ArmId;
    });
    const harness = (flags.get("--harness")?.[0] ?? "stub") as HarnessId;
    if (!HARNESS_IDS.includes(harness)) {
      throw new Error(`Unknown harness "${harness}"; expected one of ${HARNESS_IDS.join(", ")}`);
    }
    const model = flags.get("--model")?.[0] ?? "claude-sonnet-4-6";
    const planRaw = flags.get("--session-plan")?.[0];
    const defaultPlan = planRaw !== undefined ? parseSessionPlanSpec(planRaw) : undefined;
    const cellsRaw = flags.get("--cells")?.[0];
    const confirmBlocks = Number(flags.get("--confirm-blocks")?.[0] ?? "0");
    const targets = parseBanditCellTargets({
      ...(cellsRaw !== undefined ? { cellsRaw } : {}),
      defaultHarness: harness,
      defaultModel: model,
      ...(defaultPlan !== undefined ? { defaultSessionPlan: defaultPlan } : {}),
    });
    const countRepoFiles = (dir: string): number => {
      if (!existsSync(dir)) return 0;
      let total = 0;
      for (const e of readdirSync(dir, { withFileTypes: true })) {
        if (e.name.startsWith(".")) continue;
        total += e.isDirectory() ? countRepoFiles(join(dir, e.name)) : 1;
      }
      return total;
    };
    const cells = buildBanditCells(
      items.map((it) => ({
        suite: it.suite,
        itemId: it.id,
        itemKind: it.kind,
        contextMeta: {
          repoFileCount: countRepoFiles(it.repoDir),
          bridgedMcpCount: it.clutterMcpTools ?? 0,
          concurrentPeers: (it.concurrentPeers?.length ?? 0) > 0,
        },
      })),
      targets,
      confirmBlocks,
    );
    const itemByKey = new Map(items.map((it) => [`${it.suite}/${it.id}`, it]));

    const outDir = resolve(
      flags.get("--out")?.[0] ?? mkdtempSync(join(tmpdir(), "as-bandit-out-")),
    );
    const fabrikitRoot = flags.get("--fabrikit-root")?.[0];
    const cacheS1 = booleans.has("--cache-s1");
    const priorDiscount = Number(flags.get("--prior-discount")?.[0] ?? "1.0");
    const timeoutSec = Number(flags.get("--timeout")?.[0] ?? "600");
    const maxUsdPerSession = Number(flags.get("--max-usd")?.[0] ?? "3.0");

    const maxOpenrouterRaw = flags.get("--max-openrouter-usd")?.[0];
    const maxListUsdRaw = flags.get("--max-list-usd")?.[0];
    const maxRunsPerProviderRaw = flags.get("--max-runs-per-provider")?.[0];
    const maxRunsByProviderRaw = flags.get("--max-runs-by-provider")?.[0];
    const maxListUsdByProviderRaw = flags.get("--max-list-usd-by-provider")?.[0];
    const maxWindowUtilRaw = flags.get("--max-window-utilization")?.[0];
    const utilCapsRaw = flags.get("--utilization-caps")?.[0];
    const handoffProvidersRaw = flags.get("--handoff-providers")?.[0];
    const subscriptionRaw = flags.get("--subscription")?.[0];

    // Load optional untracked user-local quota profile (`~/.agents/fireclick/quota.json`, zero PII in Git).
    const defaultAsHome = process.env["FIRECLICK_HOME"] ?? join(homedir(), ".agents/fireclick");
    const localQuotaPath = flags.get("--quota-file")?.[0] ?? join(defaultAsHome, "quota.json");
    let localSnapshots: ProviderQuotaSnapshot[] = [];
    let localMaxUtil: number | undefined;
    let localCapsByKey: Record<string, number> = {};
    let localSubs: Partial<Record<ProviderId, string>> = {};
    let localHandoff: ProviderId[] = [];
    if (existsSync(localQuotaPath)) {
      try {
        const qObj: unknown = JSON.parse(readFileSync(localQuotaPath, "utf8"));
        if (isRecord(qObj)) {
          if (typeof qObj["defaultMaxWindowUtilization"] === "number") {
            localMaxUtil = qObj["defaultMaxWindowUtilization"];
          }
          if (isRecord(qObj["maxWindowUtilizationByKey"])) {
            for (const [k, v] of Object.entries(qObj["maxWindowUtilizationByKey"])) {
              if (typeof v === "number") localCapsByKey[k.toLowerCase()] = v;
            }
          }
          if (isRecord(qObj["activeSubscriptions"])) {
            for (const [k, v] of Object.entries(qObj["activeSubscriptions"])) {
              if (typeof v === "string") localSubs[k as ProviderId] = v;
            }
          }
          if (Array.isArray(qObj["handoffOnWeeklyCapProviders"])) {
            localHandoff = qObj["handoffOnWeeklyCapProviders"].filter(
              (x): x is ProviderId => typeof x === "string",
            );
          }
          if (Array.isArray(qObj["snapshots"])) {
            localSnapshots = qObj["snapshots"].filter(
              (x): x is ProviderQuotaSnapshot => isRecord(x) && typeof x["provider"] === "string",
            );
          }
        }
      } catch {
        // Ignore malformed local quota override.
      }
    }

    const mergedCapsByKey: Record<string, number> = {
      ...localCapsByKey,
      ...(utilCapsRaw !== undefined ? parseUtilizationCapMap(utilCapsRaw) : {}),
    };
    const mergedSubs: Partial<Record<ProviderId, string>> = { ...localSubs };
    if (subscriptionRaw !== undefined) {
      for (const pair of subscriptionRaw
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean)) {
        const idx = pair.indexOf(":");
        if (idx > 0)
          mergedSubs[pair.slice(0, idx).trim() as ProviderId] = pair.slice(idx + 1).trim();
      }
    }
    const mergedHandoff: ProviderId[] =
      handoffProvidersRaw !== undefined
        ? (handoffProvidersRaw
            .split(",")
            .map((s) => s.trim())
            .filter(Boolean) as ProviderId[])
        : localHandoff;
    const effectiveDefaultUtil =
      maxWindowUtilRaw !== undefined ? Number(maxWindowUtilRaw) : localMaxUtil;

    const existing = booleans.has("--resume") ? loadBanditState(outDir) : null;
    const state =
      existing ??
      createBanditState({
        armIds: arms,
        cells,
        seed: Number(flags.get("--seed")?.[0] ?? "42"),
        ...(localSnapshots.length > 0 ? { initialQuotaSnapshots: localSnapshots } : {}),
        ...(Object.keys(mergedSubs).length > 0 ? { activeSubscriptions: mergedSubs } : {}),
        config: {
          epsilon: Number(flags.get("--epsilon")?.[0] ?? "0.05"),
          eliminationProb: Number(flags.get("--elim-prob")?.[0] ?? "0.05"),
          minBlocks: Number(flags.get("--min-blocks")?.[0] ?? "6"),
          minStrata: Number(flags.get("--min-strata")?.[0] ?? "1"),
          priorDiscount: 1,
          maxRounds: Number(flags.get("--max-rounds")?.[0] ?? "32"),
          confirmBlocks,
          efficiencyTiebreakMargin: Number(flags.get("--efficiency-margin")?.[0] ?? "0.20"),
          budget: {
            ...(maxOpenrouterRaw !== undefined
              ? { maxOpenrouterUsd: Number(maxOpenrouterRaw) }
              : {}),
            ...(maxListUsdRaw !== undefined ? { maxListUsd: Number(maxListUsdRaw) } : {}),
            ...(maxRunsPerProviderRaw !== undefined
              ? { maxRunsPerProvider: Number(maxRunsPerProviderRaw) }
              : {}),
            ...(maxRunsByProviderRaw !== undefined
              ? { maxRunsByProvider: parseProviderCapMap(maxRunsByProviderRaw) }
              : {}),
            ...(maxListUsdByProviderRaw !== undefined
              ? { maxListUsdByProvider: parseProviderCapMap(maxListUsdByProviderRaw) }
              : {}),
            ...(effectiveDefaultUtil !== undefined
              ? { defaultMaxWindowUtilization: effectiveDefaultUtil }
              : {}),
            ...(Object.keys(mergedCapsByKey).length > 0
              ? { maxWindowUtilizationByKey: mergedCapsByKey }
              : {}),
            ...(mergedHandoff.length > 0 ? { handoffOnWeeklyCapProviders: mergedHandoff } : {}),
          },
        },
      });

    if (existing !== null) {
      for (const [prov, subId] of Object.entries(mergedSubs)) {
        if (typeof subId === "string") switchProviderSubscription(state, prov as ProviderId, subId);
      }
      injectBanditArms(state, arms, { priorDiscount });
    }

    const banditCacheRoot = mkdtempSync(join(tmpdir(), "as-bandit-s1cache-"));
    const sharedS1Snapshots = {
      cacheRoot: banditCacheRoot,
      map: new Map<string, S1CachedSnapshot>(),
    };
    let finished;
    try {
      finished = await runBanditCampaign({
        state,
        outDir,
        evaluatePair: async (armA, armB, cell, stage, round) => {
          const item = itemByKey.get(cell.itemKey);
          if (item === undefined) {
            throw new Error(`Unknown item "${cell.itemKey}" for bandit cell "${cell.id}"`);
          }
          const roundOutDir = join(outDir, "rounds", `r${String(round).padStart(3, "0")}-${stage}`);
          const sub = await runParityCampaign({
            items: [item],
            arms: [armA as ArmId, armB as ArmId],
            harness: cell.harness,
            model: cell.model,
            ...(cell.sessionPlan !== undefined ? { sessionPlan: [...cell.sessionPlan] } : {}),
            outDir: roundOutDir,
            cacheS1,
            earlyStop: false,
            csAlpha: 0.05,
            parityMargin: 0,
            minBlocks: 1,
            timeoutSec,
            maxUsdPerSession,
            sharedS1Snapshots,
            ...(fabrikitRoot !== undefined ? { fabrikitRoot } : {}),
          });
          const resA = sub.runs.find((r) => r.armId === armA);
          const resB = sub.runs.find((r) => r.armId === armB);
          if (resA === undefined || resB === undefined) {
            throw new Error(
              `Missing paired run results for ${armA} vs ${armB} in round ${String(round)}`,
            );
          }
          return [
            parityRunToBanditOutcome(resA, cell),
            parityRunToBanditOutcome(resB, cell),
          ] as const;
        },
      });
    } finally {
      rmSync(banditCacheRoot, { recursive: true, force: true });
      if (existsSync(localQuotaPath) && state.windowSnapshots !== undefined) {
        try {
          const prevRaw: unknown = JSON.parse(readFileSync(localQuotaPath, "utf8"));
          if (isRecord(prevRaw)) {
            const byKey = new Map<string, ProviderQuotaSnapshot>();
            for (const s of localSnapshots) {
              const k = s.subscriptionId ? `${s.provider}:${s.subscriptionId}` : s.provider;
              byKey.set(k, s);
            }
            for (const [k, snap] of Object.entries(state.windowSnapshots)) {
              if (k.includes("/")) continue;
              const normKey = snap.subscriptionId
                ? `${snap.provider}:${snap.subscriptionId}`
                : snap.provider;
              byKey.set(normKey, {
                provider: snap.provider,
                ...(snap.subscriptionId !== undefined
                  ? { subscriptionId: snap.subscriptionId }
                  : {}),
                ...(snap.fiveHour !== undefined ? { fiveHour: snap.fiveHour } : {}),
                ...(snap.weekly !== undefined ? { weekly: snap.weekly } : {}),
              });
            }
            writeFileSync(
              localQuotaPath,
              `${JSON.stringify({ ...prevRaw, snapshots: [...byKey.values()] }, null, 2)}\n`,
            );
          }
        } catch {
          // Best-effort local quota write-back.
        }
      }
    }

    const collectCampaignForensics = (): RunForensicsSummary[] => {
      const roundsDir = join(outDir, "rounds");
      if (!existsSync(roundsDir)) return [];
      const out: RunForensicsSummary[] = [];
      for (const entry of readdirSync(roundsDir).toSorted()) {
        const summaryPath = join(roundsDir, entry, "summary.json");
        if (!existsSync(summaryPath)) continue;
        try {
          const parsed: unknown = JSON.parse(readFileSync(summaryPath, "utf8"));
          if (isRecord(parsed) && Array.isArray(parsed["forensics"])) {
            for (const f of parsed["forensics"]) {
              if (isRecord(f) && typeof f["armId"] === "string") {
                out.push(f as unknown as RunForensicsSummary);
              }
            }
          }
        } catch {
          // Ignore unreadable round summary.
        }
      }
      return out;
    };

    const campaignForensics = collectCampaignForensics();
    const enrichedSummary = formatBanditSummaryMarkdown(finished, {
      forensics: campaignForensics,
    });
    writeFileSync(join(outDir, "bandit-summary.md"), enrichedSummary);
    process.stdout.write(enrichedSummary);
    console.log(`\nBandit state & summary saved to: ${outDir}`);
    if (booleans.has("--fail-on-lost")) {
      const diffs = computeBanditSentinelDiffs(finished).filter((d) => d.lostCells.length > 0);
      if (diffs.length > 0) {
        console.error(
          `\n[--fail-on-lost] Sentinel regression detected vs ${diffs[0]!.baselineArmId}: ${diffs.map((d) => `${d.armId} lost [${d.lostCells.join(", ")}]`).join("; ")}`,
        );
        process.exit(2);
      }
    }
    process.exit(0);
  }

  throw new Error(`Unknown command "${cmd}"`);
}
