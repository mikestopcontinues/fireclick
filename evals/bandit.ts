// Adaptive Matched-Pairs Bayesian Dueling Bandit (Top-Two Thompson Sampling + Successive Elimination)
// with resumable state, dynamic mid-campaign challenger injection, multi-provider 80%-distance budget
// retirement, Shared Session-1 Snapshot Replay (--cache-s1) pair compatibility, and an optional fixed
// unseen holdout confirmatory stage to eliminate adaptive selection bias ("winner's curse").
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import type { HarnessId, ItemArmRunResult, SessionTarget } from "./parity-runner.ts";

export const PROVIDER_IDS = [
  "claude",
  "codex",
  "grok",
  "google",
  "pi-gemini",
  "openrouter",
  "stub",
] as const;
export type ProviderId = (typeof PROVIDER_IDS)[number];

export interface BanditCell {
  readonly id: string;
  readonly itemKey: string;
  readonly suite: string;
  readonly itemId: string;
  readonly stratum: string;
  readonly harness: HarnessId;
  readonly model: string;
  readonly sessionPlan?: readonly SessionTarget[];
  readonly holdout?: boolean;
  /** Optional observable workspace/target feature vector for contextual bilinear posterior routing. */
  readonly context?: Readonly<Record<string, number>> | undefined;
}

export interface ItemContextMetadata {
  readonly repoFileCount?: number | undefined;
  readonly readyDagWidth?: number | undefined;
  readonly bridgedMcpCount?: number | undefined;
  readonly concurrentPeers?: boolean | undefined;
}

export interface BanditCellTarget {
  readonly harness: HarnessId;
  readonly model: string;
  readonly sessionPlan?: readonly SessionTarget[];
  readonly label: string;
}

export interface WindowUtilization {
  /** Utilization fraction in `[0, 1]` (e.g. `0.80` = 80% of window used). */
  readonly usedFraction: number;
  /** Unix epoch seconds when this rolling/weekly window resets, if known. */
  readonly resetsAtEpochSec?: number | undefined;
}

export interface ProviderQuotaSnapshot {
  readonly provider: ProviderId;
  /** Generic non-PII subscription label such as `"primary"` or `"secondary"`. */
  readonly subscriptionId?: string | undefined;
  readonly model?: string | undefined;
  readonly fiveHour?: WindowUtilization | undefined;
  readonly weekly?: WindowUtilization | undefined;
}

export interface BudgetCaps {
  readonly maxOpenrouterUsd?: number;
  readonly maxListUsd?: number;
  readonly maxRunsPerProvider?: number;
  readonly maxRunsByProvider?: Partial<Record<ProviderId, number>>;
  readonly maxListUsdByProvider?: Partial<Record<ProviderId, number>>;
  /** Default window utilization ceiling across 5h and 7d windows (e.g. `0.80` to retain 20% headroom). */
  readonly defaultMaxWindowUtilization?: number;
  /**
   * Independent utilization ceilings keyed by `<provider>`, `<provider>:<subscriptionId>`,
   * `<provider>/<model>`, or `<model>` (e.g. `{ "claude:primary": 0.80, "claude:secondary": 0.95, "google": 0.80 }`).
   */
  readonly maxWindowUtilizationByKey?: Readonly<Record<string, number>>;
  /** Providers whose weekly cap pauses the campaign for human subscription handoff instead of silent retirement. */
  readonly handoffOnWeeklyCapProviders?: readonly ProviderId[];
}

export interface BanditConfig {
  readonly epsilon: number;
  readonly eliminationProb: number;
  readonly minBlocks: number;
  readonly minStrata: number;
  readonly priorDiscount: number;
  readonly maxRounds: number;
  readonly confirmBlocks: number;
  readonly mcSamples: number;
  /**
   * Engineering-quality rubric margin in `[0, 1]` (default `0.10` = 10pp) required on `PASS-PASS` ties
   * to award lexicographic quality dominance BEFORE raw token/turn efficiency (`0` disables).
   */
  readonly qualityTiebreakMargin?: number;
  /**
   * Relative efficiency margin (e.g. `0.20` = 20% lower listUsd, or 20% fewer turns at <=1.05x listUsd)
   * required on `PASS-PASS` ties (when engineering quality is tied) to award gentle Bradley-Terry tie-break credit (`0` disables).
   * Binary accuracy (`PASS > FAIL`) always remains lexicographically primary.
   */
  readonly efficiencyTiebreakMargin?: number;
  readonly budget: BudgetCaps;
}

export interface ArmPosterior {
  armId: string;
  status: "active" | "eliminated";
  eliminatedAtRound: number | null;
  addedAtRound: number;
  /** Beta pass-rate posterior parameters (raw binary pass/fail only; never perturbed by cost/turns). */
  alpha: number;
  beta: number;
  /** Paired Bradley-Terry / Normal skill-margin posterior over head-to-head outcomes. */
  skillMu: number;
  skillVar: number;
  evals: number;
  passes: number;
  errors: number;
  pairedWins: number;
  pairedLosses: number;
  pairedTies: number;
  /** Separate quality & efficiency metrics used solely for reporting and lexicographic PASS-PASS tie-breaking. */
  totalQualityScore?: number;
  qualityEvals?: number;
  decisiveQualityWins?: number;
  decisiveQualityLosses?: number;
  totalListUsd: number;
  totalMarginalUsd: number;
  totalTurns: number;
  savedS1Usd: number;
  efficiencyWins: number;
  decisiveEfficiencyWins?: number;
  decisiveEfficiencyLosses?: number;
  /** Diagonal-precision Laplace contextual weights `theta_{a,x} = skillMu + w_a^T x`. */
  contextMu?: Record<string, number>;
  contextPrec?: Record<string, number>;
  stratumCounts: Record<string, number>;
  lastProbNearBest: number;
}

export interface PairedArmOutcome {
  readonly armId: string;
  readonly passed: boolean;
  readonly error: string | null;
  /** Deterministic engineering-quality rubric score in `[0, 1]` (interruption precision + blast-radius hygiene). */
  readonly qualityScore?: number | undefined;
  readonly listUsd: number;
  readonly marginalUsd: number;
  readonly openrouterUsd: number;
  readonly savedS1Usd: number;
  readonly turns: number;
  readonly durationMs: number;
  readonly providers: readonly ProviderId[];
  readonly failedProvider?: ProviderId;
  readonly quotaSnapshots?: readonly ProviderQuotaSnapshot[];
}

export interface BanditRoundRecord {
  readonly round: number;
  readonly stage: "explore" | "confirm";
  readonly cellId: string;
  readonly stratum: string;
  readonly armA: PairedArmOutcome;
  readonly armB: PairedArmOutcome;
  readonly winner: "A" | "B" | "tie";
  readonly qualityWinner?: "A" | "B" | "tie";
  readonly efficiencyWinner: "A" | "B" | "tie";
  eliminated: string[];
  readonly timestamp: string;
}

export interface ProviderBudgetLedger {
  totalListUsd: number;
  totalMarginalUsd: number;
  openrouterUsd: number;
  savedS1Usd: number;
  perProviderRuns: Record<ProviderId, number>;
  perProviderListUsd: Record<ProviderId, number>;
  perProviderMarginalUsd: Record<ProviderId, number>;
}

export interface ConfirmatorySummary {
  readonly finalists: readonly [string, string];
  readonly blocksCompleted: number;
  readonly winsA: number;
  readonly winsB: number;
  readonly ties: number;
  readonly passRateA: number;
  readonly passRateB: number;
  readonly deltaPassRate: number;
  readonly signTestPValue: number;
}

export interface BanditState {
  version: 1;
  seed: number;
  rngCalls: number;
  config: BanditConfig;
  arms: Record<string, ArmPosterior>;
  cells: BanditCell[];
  rounds: BanditRoundRecord[];
  budgetLedger: ProviderBudgetLedger;
  retiredProviders: ProviderId[];
  /** Latest observed 5h / 7d window utilization keyed by provider (and optional subscription/model key). */
  windowSnapshots?: Record<string, ProviderQuotaSnapshot>;
  activeSubscriptions?: Partial<Record<ProviderId, string>>;
  confirmatory: ConfirmatorySummary | null;
  status: "running" | "converged" | "budget_capped" | "handoff_needed" | "completed";
  stopReason: string | null;
}

export type BanditEvaluator = (
  armId: string,
  cell: BanditCell,
  stage: "explore" | "confirm",
  round: number,
) => Promise<PairedArmOutcome>;

export type BanditPairEvaluator = (
  armA: string,
  armB: string,
  cell: BanditCell,
  stage: "explore" | "confirm",
  round: number,
) => Promise<readonly [PairedArmOutcome, PairedArmOutcome]>;

export interface SeededRng {
  next(): number;
  normal(mean?: number, std?: number): number;
  gamma(shape: number): number;
  beta(alpha: number, beta: number): number;
  calls(): number;
}

export const DEFAULT_BANDIT_CONFIG: BanditConfig = {
  epsilon: 0.05,
  eliminationProb: 0.05,
  minBlocks: 6,
  minStrata: 1,
  priorDiscount: 1,
  maxRounds: 40,
  confirmBlocks: 0,
  mcSamples: 2_000,
  qualityTiebreakMargin: 0.1,
  efficiencyTiebreakMargin: 0.2,
  budget: {},
};

/** Classifies a `(harness, model)` step into its token-source provider bucket. */
export function classifyProvider(harness: HarnessId, model: string): ProviderId {
  if (harness === "stub") return "stub";
  const m = model.toLowerCase();
  if (m.startsWith("openrouter/")) return "openrouter";
  if (harness === "claude" || m.includes("claude")) return "claude";
  if (harness === "grok" || m.includes("grok")) return "grok";
  if (
    harness === "pi" &&
    !m.startsWith("antigravity-acp/") &&
    (m.startsWith("google/") || m.includes("gemini"))
  ) {
    return "pi-gemini";
  }
  if (
    harness === "antigravity" ||
    m.startsWith("antigravity-acp/") ||
    m.startsWith("google/") ||
    m.includes("gemini")
  ) {
    return "google";
  }
  if (
    harness === "codex" ||
    m.startsWith("openai-codex/") ||
    m.includes("gpt-") ||
    m.startsWith("o")
  ) {
    return "codex";
  }
  return "openrouter";
}

/**
 * Computes marginal cash USD above flat interactive subscriptions:
 * subscription-backed providers (`claude`, `codex`, `google`, `grok`, `stub`) cost $0 marginal cash,
 * whereas metered `openrouter` charges list USD directly.
 */
export function subscriptionMarginalUsd(provider: ProviderId, listUsd: number): number {
  return provider === "openrouter" ? listUsd : 0;
}

/**
 * Implements the 80%-distance token-source retirement rule:
 * retires a source once usage crosses `fraction` (default `0.80`) of the remaining distance
 * between `currentUsage` and `hardCap`.
 */
export function computeEffectiveProviderCap(
  currentUsage: number,
  hardCap: number,
  fraction = 0.8,
): number {
  if (!Number.isFinite(hardCap) || hardCap <= currentUsage) return currentUsage;
  const f = Math.min(1, Math.max(0.05, fraction));
  return currentUsage + f * (hardCap - currentUsage);
}

/** Deterministic mulberry32 PRNG with Box-Muller normal and Marsaglia-Tsang Gamma/Beta samplers. */
export function createRng(seed: number, advanceCalls = 0): SeededRng {
  let state = seed >>> 0;
  let count = 0;

  const next = (): number => {
    count += 1;
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    const u = ((t ^ (t >>> 14)) >>> 0) / 4_294_967_296;
    return u <= 0 ? 1e-12 : u >= 1 ? 1 - 1e-12 : u;
  };

  for (let i = 0; i < advanceCalls; i += 1) {
    next();
  }

  const normal = (mean = 0, std = 1): number => {
    const u1 = next();
    const u2 = next();
    const z = Math.sqrt(-2 * Math.log(u1)) * Math.cos(2 * Math.PI * u2);
    return mean + std * z;
  };

  const gamma = (shape: number): number => {
    if (shape <= 0) return 1e-12;
    if (shape < 1) {
      return gamma(shape + 1) * Math.pow(next(), 1 / shape);
    }
    const d = shape - 1 / 3;
    const c = 1 / Math.sqrt(9 * d);
    for (let iter = 0; iter < 1_000; iter += 1) {
      let x = normal(0, 1);
      let v = 1 + c * x;
      while (v <= 0) {
        x = normal(0, 1);
        v = 1 + c * x;
      }
      v = v * v * v;
      const u = next();
      const x2 = x * x;
      if (u < 1 - 0.0331 * x2 * x2) return d * v;
      if (Math.log(u) < 0.5 * x2 + d * (1 - v + Math.log(v))) return d * v;
    }
    return d;
  };

  const beta = (alpha: number, betaParam: number): number => {
    const a = Math.max(1e-6, alpha);
    const b = Math.max(1e-6, betaParam);
    const ga = gamma(a);
    const gb = gamma(b);
    const sum = ga + gb;
    return sum <= 0 ? 0.5 : ga / sum;
  };

  return { next, normal, gamma, beta, calls: () => count };
}

function emptyProviderCounts(): Record<ProviderId, number> {
  return { claude: 0, codex: 0, grok: 0, google: 0, "pi-gemini": 0, openrouter: 0, stub: 0 };
}

export function createEmptyBudgetLedger(): ProviderBudgetLedger {
  return {
    totalListUsd: 0,
    totalMarginalUsd: 0,
    openrouterUsd: 0,
    savedS1Usd: 0,
    perProviderRuns: emptyProviderCounts(),
    perProviderListUsd: emptyProviderCounts(),
    perProviderMarginalUsd: emptyProviderCounts(),
  };
}

export function createArmPosterior(armId: string, addedAtRound = 0): ArmPosterior {
  return {
    armId,
    status: "active",
    eliminatedAtRound: null,
    addedAtRound,
    alpha: 1,
    beta: 1,
    skillMu: 0,
    skillVar: 1,
    evals: 0,
    passes: 0,
    errors: 0,
    pairedWins: 0,
    pairedLosses: 0,
    pairedTies: 0,
    totalListUsd: 0,
    totalMarginalUsd: 0,
    totalTurns: 0,
    savedS1Usd: 0,
    efficiencyWins: 0,
    stratumCounts: {},
    lastProbNearBest: 1,
  };
}

export function createBanditState(options: {
  armIds: readonly string[];
  cells: readonly BanditCell[];
  seed?: number;
  config?: Partial<BanditConfig>;
  initialQuotaSnapshots?: readonly ProviderQuotaSnapshot[];
  activeSubscriptions?: Partial<Record<ProviderId, string>>;
}): BanditState {
  const uniqueArms = [...new Set(options.armIds)];
  if (uniqueArms.length < 2) {
    throw new Error("bandit requires at least 2 distinct arms");
  }
  if (options.cells.length === 0) {
    throw new Error("bandit requires at least 1 evaluation cell");
  }
  const config: BanditConfig = {
    ...DEFAULT_BANDIT_CONFIG,
    ...options.config,
    budget: { ...DEFAULT_BANDIT_CONFIG.budget, ...options.config?.budget },
  };
  const arms: Record<string, ArmPosterior> = {};
  for (const id of uniqueArms) {
    arms[id] = createArmPosterior(id, 0);
  }
  const windowSnapshots: Record<string, ProviderQuotaSnapshot> = {};
  for (const snap of options.initialQuotaSnapshots ?? []) {
    recordQuotaSnapshotMap(windowSnapshots, snap);
  }
  return {
    version: 1,
    seed: options.seed ?? 42,
    rngCalls: 0,
    config,
    arms,
    cells: options.cells.map((c) => ({ ...c })),
    rounds: [],
    budgetLedger: createEmptyBudgetLedger(),
    retiredProviders: [],
    windowSnapshots,
    ...(options.activeSubscriptions !== undefined
      ? { activeSubscriptions: { ...options.activeSubscriptions } }
      : {}),
    confirmatory: null,
    status: "running",
    stopReason: null,
  };
}

export function recordQuotaSnapshotMap(
  target: Record<string, ProviderQuotaSnapshot>,
  snap: ProviderQuotaSnapshot,
): void {
  target[snap.provider] = snap;
  if (snap.subscriptionId !== undefined && snap.subscriptionId.length > 0) {
    target[`${snap.provider}:${snap.subscriptionId}`] = snap;
  }
  if (snap.model !== undefined && snap.model.length > 0) {
    target[`${snap.provider}/${snap.model}`] = snap;
  }
}

/** Parses key-value utilization maps like `"claude:primary=0.80,claude:secondary=0.95,google=0.80,codex=0.80"`. */
export function parseUtilizationCapMap(raw: string): Record<string, number> {
  const out: Record<string, number> = {};
  for (const token of raw
    .split(",")
    .map((s) => s.trim())
    .filter((s) => s.length > 0)) {
    const sep = token.includes("=") ? "=" : ":";
    const idx = sep === "=" ? token.indexOf("=") : token.lastIndexOf(":");
    if (idx <= 0 || idx === token.length - 1) {
      throw new Error(`invalid utilization cap "${token}"; expected "<key>=<0..1>"`);
    }
    const key = token.slice(0, idx).trim().toLowerCase();
    const val = Number(token.slice(idx + 1).trim());
    if (!Number.isFinite(val) || val <= 0 || val > 1) {
      throw new Error(
        `invalid utilization fraction for "${key}": "${token.slice(idx + 1)}" (expected (0, 1])`,
      );
    }
    out[key] = val;
  }
  return out;
}

export function resolveMaxWindowUtilization(
  state: BanditState,
  provider: ProviderId,
  model?: string,
): number | undefined {
  const map = state.config.budget.maxWindowUtilizationByKey;
  const sub = state.activeSubscriptions?.[provider]?.toLowerCase();
  const m = model?.toLowerCase();
  if (map !== undefined) {
    if (m !== undefined) {
      if (sub !== undefined && map[`${provider}:${sub}/${m}`] !== undefined)
        return map[`${provider}:${sub}/${m}`];
      if (map[`${provider}/${m}`] !== undefined) return map[`${provider}/${m}`];
      if (map[m] !== undefined) return map[m];
    }
    if (sub !== undefined && map[`${provider}:${sub}`] !== undefined)
      return map[`${provider}:${sub}`];
    if (map[provider] !== undefined) return map[provider];
  }
  return state.config.budget.defaultMaxWindowUtilization;
}

function isWindowActiveAndOverCap(
  win: WindowUtilization | undefined,
  cap: number,
  nowEpochSec: number,
): boolean {
  if (win === undefined) return false;
  if (win.resetsAtEpochSec !== undefined && nowEpochSec >= win.resetsAtEpochSec) {
    return false;
  }
  return win.usedFraction >= cap - 1e-9;
}

export function windowCapViolation(
  state: BanditState,
  provider: ProviderId,
  model?: string,
  nowEpochSec = Math.floor(Date.now() / 1_000),
): { kind: "five_hour" | "weekly"; reason: string; handoffNeeded: boolean } | null {
  const cap = resolveMaxWindowUtilization(state, provider, model);
  if (cap === undefined) return null;

  const snaps = state.windowSnapshots;
  if (snaps === undefined) return null;
  const sub = state.activeSubscriptions?.[provider];
  const snap =
    (model !== undefined ? snaps[`${provider}/${model}`] : undefined) ??
    (sub !== undefined ? snaps[`${provider}:${sub}`] : undefined) ??
    snaps[provider];
  if (snap === undefined) return null;

  if (isWindowActiveAndOverCap(snap.weekly, cap, nowEpochSec)) {
    const pct = ((snap.weekly?.usedFraction ?? 0) * 100).toFixed(1);
    const capPct = (cap * 100).toFixed(1);
    const handoff = state.config.budget.handoffOnWeeklyCapProviders?.includes(provider) === true;
    return {
      kind: "weekly",
      handoffNeeded: handoff,
      reason: `provider "${provider}"${sub ? ` (${sub})` : ""} weekly utilization ${pct}% reached ${capPct}% cap`,
    };
  }
  if (isWindowActiveAndOverCap(snap.fiveHour, cap, nowEpochSec)) {
    const pct = ((snap.fiveHour?.usedFraction ?? 0) * 100).toFixed(1);
    const capPct = (cap * 100).toFixed(1);
    return {
      kind: "five_hour",
      handoffNeeded: false,
      reason: `provider "${provider}"${sub ? ` (${sub})` : ""} 5-hour utilization ${pct}% reached ${capPct}% cap`,
    };
  }
  return null;
}

export function formatSessionPlanLabel(steps: readonly SessionTarget[]): string {
  return steps.map((s) => `${s.harness}:${s.model}`).join("->");
}

function parseStepSpec(spec: string): SessionTarget[] {
  return spec
    .split("->")
    .map((s) => s.trim())
    .filter((s) => s.length > 0)
    .map((seg) => {
      const idx = seg.indexOf(":");
      if (idx <= 0 || idx === seg.length - 1) {
        throw new Error(`Invalid session plan step "${seg}"; expected <harness>:<model>`);
      }
      return {
        harness: seg.slice(0, idx).trim() as HarnessId,
        model: seg.slice(idx + 1).trim(),
      };
    });
}

/**
 * Parses `--cells` specifications (comma-separated `<h>:<m>` or `<h1>:<m1> -> <h2>:<m2>` plans).
 */
export function parseBanditCellTargets(opts: {
  cellsRaw?: string;
  defaultHarness: HarnessId;
  defaultModel?: string;
  defaultSessionPlan?: readonly SessionTarget[];
}): BanditCellTarget[] {
  if (opts.cellsRaw !== undefined && opts.cellsRaw.trim().length > 0) {
    const tokens = opts.cellsRaw
      .split(",")
      .map((tok) => tok.trim())
      .filter((tok) => tok.length > 0);
    if (tokens.length === 0) {
      throw new Error("invalid --cells value: expected at least one <harness>:<model> target");
    }
    return tokens.map((tok) => {
      const steps = parseStepSpec(tok);
      const first = steps[0]!;
      if (steps.length > 1) {
        return {
          harness: first.harness,
          model: first.model,
          sessionPlan: steps,
          label: formatSessionPlanLabel(steps),
        };
      }
      const inheritedPlan = opts.defaultSessionPlan;
      return {
        harness: first.harness,
        model: first.model,
        ...(inheritedPlan !== undefined ? { sessionPlan: inheritedPlan } : {}),
        label:
          inheritedPlan !== undefined && inheritedPlan.length > 1
            ? formatSessionPlanLabel(inheritedPlan)
            : `${first.harness}:${first.model}`,
      };
    });
  }

  const harness = opts.defaultHarness;
  const model = opts.defaultModel ?? opts.defaultSessionPlan?.[0]?.model ?? "stub";
  const label =
    opts.defaultSessionPlan !== undefined && opts.defaultSessionPlan.length > 1
      ? formatSessionPlanLabel(opts.defaultSessionPlan)
      : `${harness}:${model}`;
  return [
    {
      harness,
      model,
      ...(opts.defaultSessionPlan !== undefined ? { sessionPlan: opts.defaultSessionPlan } : {}),
      label,
    },
  ];
}

/**
 * Derives interpretable `[0, 1]` context features from `(harness, model, itemKind, itemMeta)`
 * for low-rank / diagonal-Laplace contextual bandit routing.
 */
export function deriveCellContextFeatures(opts: {
  readonly harness: HarnessId;
  readonly model: string;
  readonly itemKind?: string | undefined;
  readonly meta?: ItemContextMetadata | undefined;
}): Record<string, number> {
  const ctx: Record<string, number> = {
    [`harness_${opts.harness}`]: 1,
  };
  const m = opts.model.toLowerCase();
  if (/haiku|flash|mini|nano/.test(m)) {
    ctx["tier_fast"] = 1;
  } else {
    ctx["tier_frontier"] = 1;
  }
  const kind = (opts.itemKind ?? "").toLowerCase();
  if ((opts.meta?.repoFileCount ?? 0) >= 40 || /high-scale|8-pkg|monorepo|portfolio/.test(kind)) {
    ctx["scale_large_repo"] = 1;
  }
  if ((opts.meta?.readyDagWidth ?? 0) >= 3 || /parallel|dag|8-pkg|topolog/.test(kind)) {
    ctx["dag_wide_parallel"] = 1;
  }
  if ((opts.meta?.bridgedMcpCount ?? 0) >= 1 || /mcp|clutter/.test(kind)) {
    ctx["mcp_bridged"] = 1;
  }
  if (opts.meta?.concurrentPeers === true || /concurrent|peer|intake|chaos/.test(kind)) {
    ctx["concurrent_peers"] = 1;
  }
  return ctx;
}

/**
 * Builds stratified `BanditCell[]` over `(suiteItems x targets)`.
 * Holdout assignment uses `(itemIdx + targetIdx) % 4 === 3` (never `cellCounter % 4`!) so every
 * `--cells` provider/plan and every item is evenly represented across `explore` and `holdout`.
 */
export function buildBanditCells(
  suiteItems: readonly {
    suite: string;
    itemId: string;
    itemKind: string;
    contextMeta?: ItemContextMetadata | undefined;
  }[],
  targets: readonly BanditCellTarget[],
  confirmBlocks: number,
): BanditCell[] {
  const cells: BanditCell[] = [];
  for (let itemIdx = 0; itemIdx < suiteItems.length; itemIdx += 1) {
    const entry = suiteItems[itemIdx]!;
    for (let targetIdx = 0; targetIdx < targets.length; targetIdx += 1) {
      const target = targets[targetIdx]!;
      const isHoldout = confirmBlocks > 0 && (itemIdx + targetIdx) % 4 === 3;
      const context = deriveCellContextFeatures({
        harness: target.harness,
        model: target.model,
        itemKind: entry.itemKind,
        meta: entry.contextMeta,
      });
      cells.push({
        id: `${entry.suite}/${entry.itemId}@${target.label}`,
        itemKey: `${entry.suite}/${entry.itemId}`,
        suite: entry.suite,
        itemId: entry.itemId,
        stratum: `${entry.suite}:${entry.itemKind}:${target.label}`,
        harness: target.harness,
        model: target.model,
        ...(target.sessionPlan !== undefined ? { sessionPlan: target.sessionPlan } : {}),
        ...(isHoldout ? { holdout: true } : {}),
        context,
      });
    }
  }
  return cells;
}

/** Parses per-provider numeric maps like `"claude:40,codex:35,google:40,openrouter:5"`. */
export function parseProviderCapMap(raw: string): Partial<Record<ProviderId, number>> {
  const out: Partial<Record<ProviderId, number>> = {};
  for (const token of raw
    .split(",")
    .map((s) => s.trim())
    .filter((s) => s.length > 0)) {
    const idx = token.indexOf(":");
    if (idx <= 0 || idx === token.length - 1) {
      throw new Error(`invalid provider cap "${token}"; expected "<provider>:<number>"`);
    }
    const rawProvider = token.slice(0, idx).trim().toLowerCase();
    const provider = PROVIDER_IDS.find((p) => p === rawProvider);
    if (provider === undefined) {
      throw new Error(
        `unknown provider "${rawProvider}"; expected one of ${PROVIDER_IDS.join(", ")}`,
      );
    }
    const num = Number(token.slice(idx + 1).trim());
    if (!Number.isFinite(num) || num < 0) {
      throw new Error(`invalid numeric cap for provider "${provider}": "${token.slice(idx + 1)}"`);
    }
    out[provider] = num;
  }
  return out;
}

/**
 * Dynamically injects new challenger arms mid-campaign with an uninformative prior (`Beta(1,1)`, `N(0,1)`).
 * Keep `priorDiscount = 1.0` when incumbent arm code is unchanged; pass `0.7..0.85` only when incumbent
 * behavior mutated across waves and earlier rounds should be down-weighted.
 */
export function injectBanditArms(
  state: BanditState,
  newArmIds: readonly string[],
  options: { priorDiscount?: number } = {},
): string[] {
  const discount = options.priorDiscount ?? 1;
  if (discount <= 0 || discount > 1) {
    throw new Error(`priorDiscount must be in (0, 1], got ${String(discount)}`);
  }
  const added: string[] = [];
  for (const id of newArmIds) {
    if (state.arms[id] === undefined) {
      state.arms[id] = createArmPosterior(id, state.rounds.length);
      added.push(id);
    }
  }
  if (discount < 1) {
    for (const arm of Object.values(state.arms)) {
      if (added.includes(arm.armId)) continue;
      arm.alpha = 1 + (arm.alpha - 1) * discount;
      arm.beta = 1 + (arm.beta - 1) * discount;
      arm.skillMu *= discount;
      arm.skillVar = Math.min(1, arm.skillVar / discount);
    }
  }
  if (
    added.length > 0 &&
    (state.status === "converged" ||
      state.status === "completed" ||
      state.status === "handoff_needed")
  ) {
    state.status = "running";
    state.stopReason = null;
    state.confirmatory = null;
  }
  return added;
}

function sigmoid(x: number): number {
  if (x >= 0) {
    const z = Math.exp(-x);
    return 1 / (1 + z);
  }
  const z = Math.exp(x);
  return z / (1 + z);
}

function logit(p: number): number {
  const clamped = Math.min(0.99, Math.max(0.01, p));
  return Math.log(clamped / (1 - clamped));
}

export function activeArmsOf(state: BanditState): ArmPosterior[] {
  return Object.values(state.arms)
    .filter((a) => a.status === "active")
    .toSorted((a, b) => a.armId.localeCompare(b.armId));
}

export function posteriorScore(
  arm: ArmPosterior,
  poolMeanLogit: number,
  meanSkillMu: number,
): number {
  const betaMean = arm.alpha / (arm.alpha + arm.beta);
  const pairedMean = sigmoid(poolMeanLogit + (arm.skillMu - meanSkillMu));
  return arm.evals === 0 ? 0.5 : 0.4 * betaMean + 0.6 * pairedMean;
}

function poolAnchor(arms: readonly ArmPosterior[]): { poolMeanLogit: number; meanSkillMu: number } {
  let passes = 0;
  let evals = 0;
  let sumMu = 0;
  for (const arm of arms) {
    passes += arm.passes;
    evals += arm.evals;
    sumMu += arm.skillMu;
  }
  const meanRate = (passes + 1) / (evals + 2);
  const meanSkillMu = arms.length > 0 ? sumMu / arms.length : 0;
  return { poolMeanLogit: logit(meanRate), meanSkillMu };
}

function drawArmScore(
  arm: ArmPosterior,
  rng: SeededRng,
  poolMeanLogit: number,
  meanSkillMu: number,
): number {
  const betaSample = rng.beta(arm.alpha, arm.beta);
  const skillSample = rng.normal(arm.skillMu, Math.sqrt(Math.max(1e-4, arm.skillVar)));
  const pairedSample = sigmoid(poolMeanLogit + (skillSample - meanSkillMu));
  const pairedWeight = arm.pairedWins + arm.pairedLosses > 0 ? 0.65 : 0.35;
  return (1 - pairedWeight) * betaSample + pairedWeight * pairedSample;
}

function pairKey(a: string, b: string): string {
  return a < b ? `${a}\0${b}` : `${b}\0${a}`;
}

function countHeadToHead(state: BanditState, a: string, b: string): number {
  const key = pairKey(a, b);
  let n = 0;
  for (const r of state.rounds) {
    if (pairKey(r.armA.armId, r.armB.armId) === key) n += 1;
  }
  return n;
}

export function providersForCell(cell: BanditCell): ProviderId[] {
  if (cell.sessionPlan !== undefined && cell.sessionPlan.length > 0) {
    return [...new Set(cell.sessionPlan.map((step) => classifyProvider(step.harness, step.model)))];
  }
  return [classifyProvider(cell.harness, cell.model)];
}

const QUOTA_ERROR_RE =
  /\b4(?:02|29)\b|rate[\s_-]*limit|quota|insufficient_quota|usage[\s_-]*limit|payment[\s_-]*required|balance[\s_-]*exhausted|out of credits/i;

export function isQuotaOrRateLimitError(error: string | null | undefined): boolean {
  return typeof error === "string" && QUOTA_ERROR_RE.test(error);
}

export function retireProvider(state: BanditState, provider: ProviderId): boolean {
  if (state.retiredProviders.includes(provider)) return false;
  state.retiredProviders = [...state.retiredProviders, provider].toSorted();
  return true;
}

function nonExpiringProviderCapReason(state: BanditState, provider: ProviderId): string | null {
  const { budget } = state.config;
  const ledger = state.budgetLedger;
  const byRuns = budget.maxRunsByProvider?.[provider];
  if (byRuns !== undefined && ledger.perProviderRuns[provider] + 2 > byRuns) {
    return `provider "${provider}" run cap (${String(byRuns)}) reached (${String(ledger.perProviderRuns[provider])} runs)`;
  }
  if (
    budget.maxRunsPerProvider !== undefined &&
    ledger.perProviderRuns[provider] + 2 > budget.maxRunsPerProvider
  ) {
    return `provider "${provider}" run cap (${String(budget.maxRunsPerProvider)}) reached (${String(ledger.perProviderRuns[provider])} runs)`;
  }
  const byListUsd = budget.maxListUsdByProvider?.[provider];
  if (byListUsd !== undefined && ledger.perProviderListUsd[provider] >= byListUsd) {
    return `provider "${provider}" list USD cap ($${byListUsd.toFixed(2)}) reached ($${ledger.perProviderListUsd[provider].toFixed(2)})`;
  }
  return null;
}

export function providerCapReason(
  state: BanditState,
  provider: ProviderId,
  model?: string,
  nowEpochSec = Math.floor(Date.now() / 1_000),
): string | null {
  if (state.retiredProviders.includes(provider)) {
    return `provider "${provider}" is retired`;
  }
  const winViol = windowCapViolation(state, provider, model, nowEpochSec);
  if (winViol !== null) {
    return winViol.reason;
  }
  return nonExpiringProviderCapReason(state, provider);
}

export function isCellWithinProviderCaps(
  state: BanditState,
  cell: BanditCell,
  nowEpochSec = Math.floor(Date.now() / 1_000),
): boolean {
  if (cell.sessionPlan !== undefined && cell.sessionPlan.length > 0) {
    return cell.sessionPlan.every(
      (step) =>
        providerCapReason(
          state,
          classifyProvider(step.harness, step.model),
          step.model,
          nowEpochSec,
        ) === null,
    );
  }
  return (
    providerCapReason(
      state,
      classifyProvider(cell.harness, cell.model),
      cell.model,
      nowEpochSec,
    ) === null
  );
}

export function checkPendingSubscriptionHandoff(
  state: BanditState,
  nowEpochSec = Math.floor(Date.now() / 1_000),
): string | null {
  for (const p of state.config.budget.handoffOnWeeklyCapProviders ?? []) {
    if (state.retiredProviders.includes(p)) continue;
    const viol = windowCapViolation(state, p, undefined, nowEpochSec);
    if (viol !== null && viol.handoffNeeded) {
      return `${viol.reason} — subscription handoff requested`;
    }
  }
  return null;
}

export function syncRetiredProvidersFromCaps(state: BanditState): ProviderId[] {
  const newlyRetired: ProviderId[] = [];
  for (const p of PROVIDER_IDS) {
    if (state.retiredProviders.includes(p)) continue;
    // Only permanently retire cumulative run/USD caps; rolling 5h/7d windows stay dynamic so resets restore capacity.
    if (nonExpiringProviderCapReason(state, p) !== null && retireProvider(state, p)) {
      newlyRetired.push(p);
    }
  }
  return newlyRetired;
}

/** Switches the active subscription label for `provider` (e.g. `"primary"` -> `"secondary"`) and resumes if paused on handoff. */
export function switchProviderSubscription(
  state: BanditState,
  provider: ProviderId,
  subscriptionId: string,
): void {
  const subs = { ...state.activeSubscriptions };
  subs[provider] = subscriptionId;
  state.activeSubscriptions = subs;
  if (state.status === "handoff_needed" && checkPendingSubscriptionHandoff(state) === null) {
    state.status = "running";
    state.stopReason = null;
  }
}

export function checkGlobalBudget(state: BanditState): string | null {
  const { budget } = state.config;
  const ledger = state.budgetLedger;
  if (budget.maxOpenrouterUsd !== undefined && ledger.openrouterUsd >= budget.maxOpenrouterUsd) {
    return `openrouter budget cap ($${budget.maxOpenrouterUsd.toFixed(4)}) reached ($${ledger.openrouterUsd.toFixed(4)})`;
  }
  if (budget.maxListUsd !== undefined && ledger.totalListUsd >= budget.maxListUsd) {
    return `list USD budget cap ($${budget.maxListUsd.toFixed(2)}) reached ($${ledger.totalListUsd.toFixed(2)})`;
  }
  return null;
}

/**
 * Selects the next matched pair `(armA, armB)` via Top-Two Thompson Sampling (TTTS)
 * and picks the least-repeated, most stratum-balanced exploration cell for that pair.
 */
export function selectNextPairAndCell(
  state: BanditState,
  rng: SeededRng,
): { armA: string; armB: string; cell: BanditCell } | null {
  const active = activeArmsOf(state);
  if (active.length < 2) return null;

  const exploreCells = state.cells.filter(
    (c) => c.holdout !== true && isCellWithinProviderCaps(state, c),
  );
  if (exploreCells.length === 0) return null;

  const { poolMeanLogit, meanSkillMu } = poolAnchor(active);
  const firstActive = active[0]!;

  // Pair any zero-eval (cold or newly injected) arm immediately against the current posterior leader.
  const coldArm = active.find((a) => a.evals === 0);
  let leader: ArmPosterior;
  let challenger: ArmPosterior;

  if (coldArm !== undefined) {
    const ranked = [...active]
      .filter((a) => a.armId !== coldArm.armId)
      .toSorted(
        (a, b) =>
          posteriorScore(b, poolMeanLogit, meanSkillMu) -
            posteriorScore(a, poolMeanLogit, meanSkillMu) || a.armId.localeCompare(b.armId),
      );
    leader = ranked[0] ?? firstActive;
    challenger = coldArm;
  } else {
    const sampleBest = (): ArmPosterior => {
      let best = firstActive;
      let bestVal = Number.NEGATIVE_INFINITY;
      for (const arm of active) {
        const val = drawArmScore(arm, rng, poolMeanLogit, meanSkillMu);
        if (val > bestVal) {
          bestVal = val;
          best = arm;
        }
      }
      return best;
    };

    leader = sampleBest();
    let found: ArmPosterior | undefined;
    for (let attempt = 0; attempt < 32; attempt += 1) {
      const candidate = sampleBest();
      if (candidate.armId !== leader.armId) {
        found = candidate;
        break;
      }
    }
    if (found === undefined) {
      const others = active
        .filter((a) => a.armId !== leader.armId)
        .toSorted((a, b) => {
          const h2hDiff =
            countHeadToHead(state, leader.armId, a.armId) -
            countHeadToHead(state, leader.armId, b.armId);
          if (h2hDiff !== 0) return h2hDiff;
          return b.skillVar - a.skillVar || a.armId.localeCompare(b.armId);
        });
      found = others[0];
    }
    if (found === undefined) return null;
    challenger = found;
  }

  const pairSeenCells = new Map<string, number>();
  const armSeenCells = new Map<string, Set<string>>();
  for (const r of state.rounds) {
    if (r.stage !== "explore") continue;
    if (pairKey(r.armA.armId, r.armB.armId) === pairKey(leader.armId, challenger.armId)) {
      pairSeenCells.set(r.cellId, (pairSeenCells.get(r.cellId) ?? 0) + 1);
    }
    const setA = armSeenCells.get(r.armA.armId) ?? new Set<string>();
    setA.add(r.cellId);
    armSeenCells.set(r.armA.armId, setA);
    const setB = armSeenCells.get(r.armB.armId) ?? new Set<string>();
    setB.add(r.cellId);
    armSeenCells.set(r.armB.armId, setB);
  }

  const scoredCells = exploreCells.map((cell) => {
    const pairRepeats = pairSeenCells.get(cell.id) ?? 0;
    const seenByA = armSeenCells.get(leader.armId)?.has(cell.id) === true ? 1 : 0;
    const seenByB = armSeenCells.get(challenger.armId)?.has(cell.id) === true ? 1 : 0;
    const stratumCoverage = Math.min(
      leader.stratumCounts[cell.stratum] ?? 0,
      challenger.stratumCounts[cell.stratum] ?? 0,
    );
    return {
      cell,
      pairRepeats,
      bothSeen: seenByA + seenByB,
      stratumCoverage,
      tieBreak: rng.next(),
    };
  });

  scoredCells.sort(
    (x, y) =>
      x.pairRepeats - y.pairRepeats ||
      x.stratumCoverage - y.stratumCoverage ||
      x.bothSeen - y.bothSeen ||
      x.tieBreak - y.tieBreak,
  );

  const chosen = scoredCells[0]?.cell;
  if (chosen === undefined) return null;
  return { armA: leader.armId, armB: challenger.armId, cell: chosen };
}

function updateBradleyTerry(
  armA: ArmPosterior,
  armB: ArmPosterior,
  outcome: "A" | "B" | "tie",
  passPassQualityWinner: "A" | "B" | "tie" = "tie",
  passPassEffWinner: "A" | "B" | "tie" = "tie",
  context?: Readonly<Record<string, number>>,
): void {
  const d = armA.skillMu - armB.skillMu;
  const s2 = armA.skillVar + armB.skillVar;
  const kappa = 1 / Math.sqrt(1 + (Math.PI / 8) * s2);
  const predA = sigmoid(kappa * d);
  const baseInfo = predA * (1 - predA) * kappa * kappa;

  let weight = outcome === "tie" ? 0.25 : 1;
  let z = outcome === "A" ? 1 : outcome === "B" ? 0 : 0.5;
  if (outcome === "tie" && passPassQualityWinner !== "tie") {
    // Lexicographic Tier 2: engineering-quality rubric breaks PASS-PASS ties BEFORE raw token cost,
    // while binary accuracy (PASS vs FAIL) strictly dominates quality tie-breaks.
    weight = 0.55;
    z = passPassQualityWinner === "A" ? 0.85 : 0.15;
  } else if (outcome === "tie" && passPassEffWinner !== "tie") {
    // Lexicographic Tier 3: gentle efficiency credit on PASS-PASS + equal-quality ties (>=20% savings).
    weight = 0.35;
    z = passPassEffWinner === "A" ? 0.75 : 0.25;
  }
  const residual = (z - predA) * weight;
  const info = baseInfo * weight;

  armA.skillMu += armA.skillVar * residual;
  armB.skillMu -= armB.skillVar * residual;

  const denom = 1 + s2 * info;
  armA.skillVar = Math.max(0.02, armA.skillVar * (1 - (armA.skillVar * info) / denom));
  armB.skillVar = Math.max(0.02, armB.skillVar * (1 - (armB.skillVar * info) / denom));

  if (context !== undefined) {
    const muA = armA.contextMu ?? (armA.contextMu = {});
    const precA = armA.contextPrec ?? (armA.contextPrec = {});
    const muB = armB.contextMu ?? (armB.contextMu = {});
    const precB = armB.contextPrec ?? (armB.contextPrec = {});

    let ctxDot = 0;
    let ctxVar = 0;
    for (const [feat, xVal] of Object.entries(context)) {
      if (!Number.isFinite(xVal) || xVal === 0) continue;
      const wA = muA[feat] ?? 0;
      const wB = muB[feat] ?? 0;
      const pA = precA[feat] ?? 1.5;
      const pB = precB[feat] ?? 1.5;
      ctxDot += (wA - wB) * xVal;
      ctxVar += xVal * xVal * (1 / pA + 1 / pB);
    }
    const ctxS2 = armA.skillVar + armB.skillVar + ctxVar;
    const ctxKappa = 1 / Math.sqrt(1 + (Math.PI / 8) * ctxS2);
    const ctxPredA = sigmoid(ctxKappa * (d + ctxDot));
    const ctxResidual = (z - ctxPredA) * weight;
    const ctxInfo = ctxPredA * (1 - ctxPredA) * ctxKappa * ctxKappa * weight;

    for (const [feat, xVal] of Object.entries(context)) {
      if (!Number.isFinite(xVal) || xVal === 0) continue;
      const pA = precA[feat] ?? 1.5;
      const pB = precB[feat] ?? 1.5;
      const nextPA = Math.min(25, pA + ctxInfo * xVal * xVal);
      const nextPB = Math.min(25, pB + ctxInfo * xVal * xVal);
      muA[feat] = (muA[feat] ?? 0) + (ctxResidual * xVal) / nextPA;
      muB[feat] = (muB[feat] ?? 0) - (ctxResidual * xVal) / nextPB;
      precA[feat] = nextPA;
      precB[feat] = nextPB;
    }
  }
}

export function compareDecisivePassPassQuality(
  a: PairedArmOutcome,
  b: PairedArmOutcome,
  margin: number,
): "A" | "B" | "tie" {
  if (!a.passed || !b.passed || margin <= 0) return "tie";
  if (a.qualityScore === undefined || b.qualityScore === undefined) return "tie";
  const diff = a.qualityScore - b.qualityScore;
  if (diff >= margin - 1e-9) return "A";
  if (diff <= -(margin - 1e-9)) return "B";
  return "tie";
}

export function compareDecisivePassPassEfficiency(
  a: PairedArmOutcome,
  b: PairedArmOutcome,
  margin: number,
): "A" | "B" | "tie" {
  if (!a.passed || !b.passed || margin <= 0) return "tie";
  const aBeatsUsd = a.listUsd > 0 && b.listUsd > 0 && a.listUsd <= b.listUsd * (1 - margin);
  const bBeatsUsd = a.listUsd > 0 && b.listUsd > 0 && b.listUsd <= a.listUsd * (1 - margin);
  if (aBeatsUsd && !bBeatsUsd) return "A";
  if (bBeatsUsd && !aBeatsUsd) return "B";

  const aBeatsTurns =
    a.turns > 0 &&
    b.turns > 0 &&
    a.turns <= b.turns * (1 - margin) &&
    a.listUsd <= b.listUsd * 1.05 + 1e-6;
  const bBeatsTurns =
    a.turns > 0 &&
    b.turns > 0 &&
    b.turns <= a.turns * (1 - margin) &&
    b.listUsd <= a.listUsd * 1.05 + 1e-6;
  if (aBeatsTurns && !bBeatsTurns) return "A";
  if (bBeatsTurns && !aBeatsTurns) return "B";
  return "tie";
}

function compareEfficiency(a: PairedArmOutcome, b: PairedArmOutcome): "A" | "B" | "tie" {
  if (Math.abs(a.marginalUsd - b.marginalUsd) > 1e-6) {
    return a.marginalUsd < b.marginalUsd ? "A" : "B";
  }
  if (Math.abs(a.listUsd - b.listUsd) > 1e-4) {
    return a.listUsd < b.listUsd ? "A" : "B";
  }
  if (a.turns !== b.turns) {
    return a.turns < b.turns ? "A" : "B";
  }
  return "tie";
}

function recordProviderSpend(ledger: ProviderBudgetLedger, outcome: PairedArmOutcome): void {
  ledger.totalListUsd += outcome.listUsd;
  ledger.totalMarginalUsd += outcome.marginalUsd;
  ledger.openrouterUsd += outcome.openrouterUsd;
  ledger.savedS1Usd += outcome.savedS1Usd;
  const uniqueProviders =
    outcome.providers.length > 0 ? [...new Set(outcome.providers)] : (["stub"] as ProviderId[]);
  const shareList = outcome.listUsd / uniqueProviders.length;
  const shareMarginal = outcome.marginalUsd / uniqueProviders.length;
  for (const p of uniqueProviders) {
    ledger.perProviderRuns[p] += 1;
    ledger.perProviderListUsd[p] += shareList;
    ledger.perProviderMarginalUsd[p] += shareMarginal;
  }
}

export function evaluateEliminations(state: BanditState, rng: SeededRng): string[] {
  const active = activeArmsOf(state);
  if (active.length <= 1) return [];

  const samples = Math.max(200, state.config.mcSamples);
  const { poolMeanLogit, meanSkillMu } = poolAnchor(active);
  const nearBestCounts = new Map<string, number>(active.map((a) => [a.armId, 0]));

  for (let s = 0; s < samples; s += 1) {
    const draws: number[] = [];
    let best = Number.NEGATIVE_INFINITY;
    for (const arm of active) {
      const v = drawArmScore(arm, rng, poolMeanLogit, meanSkillMu);
      draws.push(v);
      if (v > best) best = v;
    }
    const threshold = best - state.config.epsilon;
    for (let i = 0; i < active.length; i += 1) {
      const arm = active[i]!;
      const val = draws[i]!;
      if (val >= threshold) {
        nearBestCounts.set(arm.armId, (nearBestCounts.get(arm.armId) ?? 0) + 1);
      }
    }
  }

  for (const arm of active) {
    arm.lastProbNearBest = (nearBestCounts.get(arm.armId) ?? 0) / samples;
  }

  const exploreStrata = new Set(
    state.cells.filter((c) => c.holdout !== true).map((c) => c.stratum),
  );
  const requiredStrata = Math.min(state.config.minStrata, Math.max(1, exploreStrata.size));

  const candidates = active
    .filter(
      (arm) =>
        arm.evals >= state.config.minBlocks &&
        Object.keys(arm.stratumCounts).length >= requiredStrata &&
        arm.lastProbNearBest < state.config.eliminationProb,
    )
    .toSorted((a, b) => a.lastProbNearBest - b.lastProbNearBest || a.armId.localeCompare(b.armId));

  const eliminated: string[] = [];
  let remaining = active.length;
  for (const arm of candidates) {
    if (remaining <= 1) break;
    arm.status = "eliminated";
    arm.eliminatedAtRound = state.rounds.length;
    eliminated.push(arm.armId);
    remaining -= 1;
  }
  return eliminated;
}

export function recordPairedRound(
  state: BanditState,
  cell: BanditCell,
  stage: "explore" | "confirm",
  outcomeA: PairedArmOutcome,
  outcomeB: PairedArmOutcome,
  rng: SeededRng,
): BanditRoundRecord {
  const armA = state.arms[outcomeA.armId];
  const armB = state.arms[outcomeB.armId];
  if (armA === undefined || armB === undefined) {
    throw new Error(`unknown arm in paired round: ${outcomeA.armId}, ${outcomeB.armId}`);
  }

  recordProviderSpend(state.budgetLedger, outcomeA);
  recordProviderSpend(state.budgetLedger, outcomeB);

  const snapStore = state.windowSnapshots ?? {};
  for (const snap of [...(outcomeA.quotaSnapshots ?? []), ...(outcomeB.quotaSnapshots ?? [])]) {
    recordQuotaSnapshotMap(snapStore, snap);
  }
  state.windowSnapshots = snapStore;

  const winner: "A" | "B" | "tie" =
    outcomeA.passed && !outcomeB.passed ? "A" : !outcomeA.passed && outcomeB.passed ? "B" : "tie";
  const qualMargin = state.config.qualityTiebreakMargin ?? 0.1;
  const decisiveQualWinner =
    winner === "tie" ? compareDecisivePassPassQuality(outcomeA, outcomeB, qualMargin) : "tie";
  const efficiencyWinner = compareEfficiency(outcomeA, outcomeB);
  const effMargin = state.config.efficiencyTiebreakMargin ?? 0.2;
  const decisiveEffWinner =
    winner === "tie" && decisiveQualWinner === "tie"
      ? compareDecisivePassPassEfficiency(outcomeA, outcomeB, effMargin)
      : "tie";

  if (stage === "explore") {
    const discount = state.config.priorDiscount;
    if (discount < 1) {
      for (const arm of [armA, armB]) {
        arm.alpha = 1 + (arm.alpha - 1) * discount;
        arm.beta = 1 + (arm.beta - 1) * discount;
      }
    }

    armA.evals += 1;
    armB.evals += 1;
    if (outcomeA.passed) {
      armA.passes += 1;
      armA.alpha += 1;
    } else {
      armA.beta += 1;
    }
    if (outcomeB.passed) {
      armB.passes += 1;
      armB.alpha += 1;
    } else {
      armB.beta += 1;
    }
    if (outcomeA.error !== null) armA.errors += 1;
    if (outcomeB.error !== null) armB.errors += 1;

    if (winner === "A") {
      armA.pairedWins += 1;
      armB.pairedLosses += 1;
    } else if (winner === "B") {
      armB.pairedWins += 1;
      armA.pairedLosses += 1;
    } else {
      armA.pairedTies += 1;
      armB.pairedTies += 1;
    }

    if (outcomeA.qualityScore !== undefined) {
      armA.totalQualityScore = (armA.totalQualityScore ?? 0) + outcomeA.qualityScore;
      armA.qualityEvals = (armA.qualityEvals ?? 0) + 1;
    }
    if (outcomeB.qualityScore !== undefined) {
      armB.totalQualityScore = (armB.totalQualityScore ?? 0) + outcomeB.qualityScore;
      armB.qualityEvals = (armB.qualityEvals ?? 0) + 1;
    }
    if (decisiveQualWinner === "A") {
      armA.decisiveQualityWins = (armA.decisiveQualityWins ?? 0) + 1;
      armB.decisiveQualityLosses = (armB.decisiveQualityLosses ?? 0) + 1;
    } else if (decisiveQualWinner === "B") {
      armB.decisiveQualityWins = (armB.decisiveQualityWins ?? 0) + 1;
      armA.decisiveQualityLosses = (armA.decisiveQualityLosses ?? 0) + 1;
    }

    if (efficiencyWinner === "A") armA.efficiencyWins += 1;
    if (efficiencyWinner === "B") armB.efficiencyWins += 1;
    if (decisiveEffWinner === "A") {
      armA.decisiveEfficiencyWins = (armA.decisiveEfficiencyWins ?? 0) + 1;
      armB.decisiveEfficiencyLosses = (armB.decisiveEfficiencyLosses ?? 0) + 1;
    } else if (decisiveEffWinner === "B") {
      armB.decisiveEfficiencyWins = (armB.decisiveEfficiencyWins ?? 0) + 1;
      armA.decisiveEfficiencyLosses = (armA.decisiveEfficiencyLosses ?? 0) + 1;
    }

    armA.totalListUsd += outcomeA.listUsd;
    armA.totalMarginalUsd += outcomeA.marginalUsd;
    armA.totalTurns += outcomeA.turns;
    armA.savedS1Usd += outcomeA.savedS1Usd;
    armA.stratumCounts[cell.stratum] = (armA.stratumCounts[cell.stratum] ?? 0) + 1;

    armB.totalListUsd += outcomeB.listUsd;
    armB.totalMarginalUsd += outcomeB.marginalUsd;
    armB.totalTurns += outcomeB.turns;
    armB.savedS1Usd += outcomeB.savedS1Usd;
    armB.stratumCounts[cell.stratum] = (armB.stratumCounts[cell.stratum] ?? 0) + 1;

    updateBradleyTerry(armA, armB, winner, decisiveQualWinner, decisiveEffWinner, cell.context);
  }

  const record: BanditRoundRecord = {
    round: state.rounds.length + 1,
    stage,
    cellId: cell.id,
    stratum: cell.stratum,
    armA: outcomeA,
    armB: outcomeB,
    winner,
    ...(decisiveQualWinner !== "tie" ? { qualityWinner: decisiveQualWinner } : {}),
    efficiencyWinner,
    eliminated: [],
    timestamp: new Date().toISOString(),
  };
  state.rounds.push(record);

  if (stage === "explore") {
    record.eliminated = evaluateEliminations(state, rng);
  }

  state.rngCalls = rng.calls();
  return record;
}

function exactTwoSidedSignTestP(winsA: number, winsB: number): number {
  const n = winsA + winsB;
  if (n === 0) return 1;
  const k = Math.min(winsA, winsB);
  let term = Math.pow(0.5, n);
  let tail = term;
  for (let i = 1; i <= k; i += 1) {
    term = (term * (n - i + 1)) / i;
    tail += term;
  }
  return Math.min(1, 2 * tail);
}

/** Converts an `ItemArmRunResult` from `parity-runner.ts` into a `PairedArmOutcome`. */
export function parityRunToBanditOutcome(
  result: ItemArmRunResult,
  cell: BanditCell,
  extraOpenrouterUsd = 0,
): PairedArmOutcome {
  const providers =
    result.sessions.length > 0
      ? [...new Set(result.sessions.map((s) => classifyProvider(s.harness, s.model)))]
      : providersForCell(cell);
  const failedSession = result.sessions.find((s) => !s.ok || s.error !== null);
  const failedProvider =
    failedSession !== undefined
      ? classifyProvider(failedSession.harness, failedSession.model)
      : undefined;

  let marginalUsd = 0;
  for (const s of result.sessions) {
    if (!s.cachedReplay) {
      marginalUsd += subscriptionMarginalUsd(classifyProvider(s.harness, s.model), s.usd);
    }
  }
  const quotaSnapshots = result.sessions
    .filter((s) => !s.cachedReplay && s.quotaSnapshot !== undefined)
    .map((s) => s.quotaSnapshot!);
  const primaryOpenrouterUsd = providers.includes("openrouter") ? marginalUsd : 0;
  return {
    armId: result.armId,
    passed: result.passed,
    error: result.error,
    ...(result.qualityScore !== undefined ? { qualityScore: result.qualityScore } : {}),
    listUsd: result.totalUsd,
    marginalUsd: marginalUsd + extraOpenrouterUsd,
    openrouterUsd: primaryOpenrouterUsd + extraOpenrouterUsd,
    savedS1Usd: result.savedS1Usd,
    turns: result.totalTurns,
    durationMs: result.durationMs,
    providers,
    ...(failedProvider !== undefined ? { failedProvider } : {}),
    ...(quotaSnapshots.length > 0 ? { quotaSnapshots } : {}),
  };
}

export interface ContextualRecommendation {
  readonly recommendedArmId: string;
  readonly expectedLogitByArm: Record<string, number>;
  readonly probBestByArm: Record<string, number>;
}

export interface RegimeCrossoverFinding {
  readonly feature: string;
  readonly baselineLeader: string;
  readonly baselineProb: number;
  readonly activeLeader: string;
  readonly activeProb: number;
}

/**
 * Evaluates contextual posterior `theta_{a,x} = skillMu_a + w_a^T x` via Monte Carlo draws
 * across candidate arms (`includeEliminated = true` allows detecting niche regime winners).
 */
export function recommendArmForContext(
  state: BanditState,
  context: Readonly<Record<string, number>>,
  options: { mcSamples?: number; seed?: number; includeEliminated?: boolean } = {},
): ContextualRecommendation {
  const candidates = Object.values(state.arms)
    .filter((a) => (options.includeEliminated === true ? a.evals > 0 : a.status === "active"))
    .toSorted((a, b) => a.armId.localeCompare(b.armId));
  const pool = candidates.length > 0 ? candidates : Object.values(state.arms);
  const samples = Math.max(200, options.mcSamples ?? 1_000);
  const rng = createRng(options.seed ?? state.seed + 9973);

  const expectedLogitByArm: Record<string, number> = {};
  const stdByArm: Record<string, number> = {};
  const wins = new Map<string, number>();

  for (const arm of pool) {
    let mean = arm.skillMu;
    let variance = arm.skillVar;
    for (const [feat, xVal] of Object.entries(context)) {
      if (!Number.isFinite(xVal) || xVal === 0) continue;
      const w = arm.contextMu?.[feat] ?? 0;
      const prec = arm.contextPrec?.[feat] ?? 1.5;
      mean += w * xVal;
      variance += (xVal * xVal) / prec;
    }
    expectedLogitByArm[arm.armId] = mean;
    stdByArm[arm.armId] = Math.sqrt(Math.max(1e-4, variance));
    wins.set(arm.armId, 0);
  }

  for (let s = 0; s < samples; s += 1) {
    let bestArm = pool[0]?.armId ?? "";
    let bestVal = Number.NEGATIVE_INFINITY;
    for (const arm of pool) {
      const draw = rng.normal(expectedLogitByArm[arm.armId] ?? 0, stdByArm[arm.armId] ?? 1);
      if (draw > bestVal) {
        bestVal = draw;
        bestArm = arm.armId;
      }
    }
    if (bestArm.length > 0) {
      wins.set(bestArm, (wins.get(bestArm) ?? 0) + 1);
    }
  }

  const probBestByArm: Record<string, number> = {};
  let recommendedArmId = pool[0]?.armId ?? "";
  let bestProb = -1;
  for (const arm of pool) {
    const p = (wins.get(arm.armId) ?? 0) / samples;
    probBestByArm[arm.armId] = p;
    if (
      p > bestProb + 1e-6 ||
      (Math.abs(p - bestProb) <= 1e-6 &&
        (expectedLogitByArm[arm.armId] ?? 0) > (expectedLogitByArm[recommendedArmId] ?? 0))
    ) {
      bestProb = p;
      recommendedArmId = arm.armId;
    }
  }

  return { recommendedArmId, expectedLogitByArm, probBestByArm };
}

/**
 * Automatically detects contextual regime crossovers where toggling an observed workspace feature
 * (e.g. `dag_wide_parallel: 0 -> 1` or `mcp_bridged: 0 -> 1`) flips the posterior-leading arm
 * with `>= minConfidence` posterior probability in both regimes.
 */
export function discoverRegimeCrossovers(
  state: BanditState,
  minConfidence = 0.65,
): RegimeCrossoverFinding[] {
  const roundContexts: Readonly<Record<string, number>>[] = [];
  const featureSet = new Set<string>();
  for (const r of state.rounds) {
    const cell = state.cells.find((c) => c.id === r.cellId);
    if (cell?.context === undefined) continue;
    roundContexts.push(cell.context);
    for (const [feat, val] of Object.entries(cell.context)) {
      if (val !== 0) featureSet.add(feat);
    }
  }
  if (roundContexts.length < 4) return [];

  const meanContext = (
    rows: readonly Readonly<Record<string, number>>[],
  ): Record<string, number> => {
    const out: Record<string, number> = {};
    if (rows.length === 0) return out;
    for (const row of rows) {
      for (const [k, v] of Object.entries(row)) {
        if (Number.isFinite(v) && v !== 0) out[k] = (out[k] ?? 0) + v / rows.length;
      }
    }
    return out;
  };

  const findings: RegimeCrossoverFinding[] = [];
  for (const feat of [...featureSet].toSorted()) {
    const activeRows = roundContexts.filter((ctx) => (ctx[feat] ?? 0) !== 0);
    const inactiveRows = roundContexts.filter((ctx) => (ctx[feat] ?? 0) === 0);
    if (activeRows.length < 2 || inactiveRows.length < 2) continue;

    const baseRec = recommendArmForContext(state, meanContext(inactiveRows), {
      includeEliminated: true,
    });
    const activeRec = recommendArmForContext(state, meanContext(activeRows), {
      includeEliminated: true,
    });
    const baseLeader = baseRec.recommendedArmId;
    const activeLeader = activeRec.recommendedArmId;
    const baseProb = baseRec.probBestByArm[baseLeader] ?? 0;
    const activeProb = activeRec.probBestByArm[activeLeader] ?? 0;

    if (
      baseLeader.length > 0 &&
      activeLeader.length > 0 &&
      activeLeader !== baseLeader &&
      baseProb >= minConfidence &&
      activeProb >= minConfidence
    ) {
      findings.push({
        feature: feat,
        baselineLeader: baseLeader,
        baselineProb: baseProb,
        activeLeader,
        activeProb,
      });
    }
  }
  return findings;
}

export function rankBanditArms(state: BanditState): ArmPosterior[] {
  const all = Object.values(state.arms);
  const { poolMeanLogit, meanSkillMu } = poolAnchor(all);
  return [...all].toSorted((a, b) => {
    if (a.status !== b.status) return a.status === "active" ? -1 : 1;
    const scoreDiff =
      posteriorScore(b, poolMeanLogit, meanSkillMu) - posteriorScore(a, poolMeanLogit, meanSkillMu);
    if (Math.abs(scoreDiff) > 1e-4) return scoreDiff;
    const avgUsdA = a.evals > 0 ? a.totalListUsd / a.evals : 0;
    const avgUsdB = b.evals > 0 ? b.totalListUsd / b.evals : 0;
    if (Math.abs(avgUsdA - avgUsdB) > 1e-5) return avgUsdA - avgUsdB;
    return a.armId.localeCompare(b.armId);
  });
}

export function saveBanditState(outDir: string, state: BanditState): string {
  mkdirSync(outDir, { recursive: true });
  const target = join(outDir, "bandit-state.json");
  const tmp = join(outDir, "bandit-state.json.tmp");
  writeFileSync(tmp, `${JSON.stringify(state, null, 2)}\n`);
  renameSync(tmp, target);
  return target;
}

function isBanditState(value: unknown): value is BanditState {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  return (
    "version" in value &&
    value.version === 1 &&
    "arms" in value &&
    typeof value.arms === "object" &&
    value.arms !== null &&
    "rounds" in value &&
    Array.isArray(value.rounds) &&
    "budgetLedger" in value &&
    typeof value.budgetLedger === "object" &&
    value.budgetLedger !== null
  );
}

export function loadBanditState(outDir: string): BanditState | null {
  const path = join(outDir, "bandit-state.json");
  if (!existsSync(path)) return null;
  const parsed: unknown = JSON.parse(readFileSync(path, "utf8"));
  if (!isBanditState(parsed)) {
    throw new Error(`invalid bandit-state.json at ${path}`);
  }
  return parsed;
}

/**
 * Runs the adaptive matched-pairs Bayesian bandit loop until convergence (`<= 1` active arm, or
 * `<= 2` finalists when `confirmBlocks > 0`), `maxRounds`, or a budget cap, followed by an optional
 * fixed non-adaptive confirmatory pass over quarantined unseen holdout cells.
 */
export async function runBanditCampaign(options: {
  state: BanditState;
  evaluate?: BanditEvaluator;
  evaluatePair?: BanditPairEvaluator;
  outDir?: string;
}): Promise<BanditState> {
  const { state, outDir } = options;
  const runPair: BanditPairEvaluator =
    options.evaluatePair ??
    (async (armA, armB, cell, stage, round) => {
      if (options.evaluate === undefined) {
        throw new Error("runBanditCampaign requires either evaluatePair or evaluate");
      }
      const [a, b] = await Promise.all([
        options.evaluate(armA, cell, stage, round),
        options.evaluate(armB, cell, stage, round),
      ]);
      return [a, b] as const;
    });

  const rng = createRng(state.seed, state.rngCalls);
  const persist = (): void => {
    if (outDir !== undefined) {
      saveBanditState(outDir, state);
      writeFileSync(join(outDir, "bandit-summary.md"), formatBanditSummaryMarkdown(state));
    }
  };

  const exploreRoundsDone = (): number => state.rounds.filter((r) => r.stage === "explore").length;
  const retireFromOutcome = (outcome: PairedArmOutcome, cell: BanditCell): void => {
    if (!isQuotaOrRateLimitError(outcome.error)) return;
    if (outcome.failedProvider !== undefined) {
      retireProvider(state, outcome.failedProvider);
      return;
    }
    const candidates = outcome.providers.length > 0 ? outcome.providers : providersForCell(cell);
    for (const p of candidates) {
      retireProvider(state, p);
    }
  };

  while (state.status === "running") {
    const active = activeArmsOf(state);
    if (active.length <= 1) {
      state.status = "converged";
      state.stopReason = `converged to single winner (${active[0]?.armId ?? "none"})`;
      break;
    }
    if (exploreRoundsDone() >= state.config.maxRounds) {
      state.status = "completed";
      state.stopReason = `reached maxRounds (${String(state.config.maxRounds)})`;
      break;
    }
    if (
      state.config.confirmBlocks > 0 &&
      active.length <= 2 &&
      active.every((a) => a.evals >= state.config.minBlocks)
    ) {
      state.status = "converged";
      state.stopReason = `pruned to top-2 finalists (${active.map((a) => a.armId).join(" vs ")})`;
      break;
    }

    const globalCapReason = checkGlobalBudget(state);
    if (globalCapReason !== null) {
      state.status = "budget_capped";
      state.stopReason = globalCapReason;
      persist();
      return state;
    }

    const handoffReason = checkPendingSubscriptionHandoff(state);
    if (handoffReason !== null) {
      state.status = "handoff_needed";
      state.stopReason = handoffReason;
      persist();
      return state;
    }

    syncRetiredProvidersFromCaps(state);
    const pick = selectNextPairAndCell(state, rng);
    if (pick === null) {
      const hasAnyExploreCells = state.cells.some((c) => c.holdout !== true);
      if (hasAnyExploreCells) {
        state.status = "budget_capped";
        state.stopReason = `all token sources retired or capped (${state.retiredProviders.join(", ") || "none"})`;
        persist();
        return state;
      }
      state.status = "completed";
      state.stopReason = "no available explore cells";
      break;
    }

    const roundNum = state.rounds.length + 1;
    const [outA, outB] = await runPair(pick.armA, pick.armB, pick.cell, "explore", roundNum);
    recordPairedRound(state, pick.cell, "explore", outA, outB, rng);
    retireFromOutcome(outA, pick.cell);
    retireFromOutcome(outB, pick.cell);
    const handoffAfterRound = checkPendingSubscriptionHandoff(state);
    if (handoffAfterRound !== null) {
      state.status = "handoff_needed";
      state.stopReason = handoffAfterRound;
      persist();
      return state;
    }
    syncRetiredProvidersFromCaps(state);
    persist();
  }

  if (state.config.confirmBlocks > 0 && state.confirmatory === null) {
    const ranked = rankBanditArms(state);
    const topA = ranked[0];
    const topB = ranked[1];
    const holdoutCells = state.cells.filter((c) => c.holdout === true);
    if (topA !== undefined && topB !== undefined && holdoutCells.length > 0) {
      const doneConfirm = state.rounds.filter((r) => r.stage === "confirm");
      const usedCellIds = new Set(doneConfirm.map((r) => r.cellId));
      const targetBlocks = Math.min(state.config.confirmBlocks, holdoutCells.length);

      let winsA = 0;
      let winsB = 0;
      let ties = 0;
      let passesA = 0;
      let passesB = 0;
      let completed = 0;

      for (const r of doneConfirm) {
        if (r.armA.armId === topA.armId && r.armB.armId === topB.armId) {
          completed += 1;
          if (r.armA.passed) passesA += 1;
          if (r.armB.passed) passesB += 1;
          if (r.winner === "A") winsA += 1;
          else if (r.winner === "B") winsB += 1;
          else ties += 1;
        }
      }

      for (const cell of holdoutCells) {
        if (completed >= targetBlocks) break;
        if (usedCellIds.has(cell.id)) continue;

        const globalCapReason = checkGlobalBudget(state);
        if (globalCapReason !== null) {
          state.status = "budget_capped";
          state.stopReason = `confirmatory stage: ${globalCapReason}`;
          break;
        }
        syncRetiredProvidersFromCaps(state);
        if (!isCellWithinProviderCaps(state, cell)) continue;

        const roundNum = state.rounds.length + 1;
        const [outA, outB] = await runPair(topA.armId, topB.armId, cell, "confirm", roundNum);
        const rec = recordPairedRound(state, cell, "confirm", outA, outB, rng);
        retireFromOutcome(outA, cell);
        retireFromOutcome(outB, cell);
        syncRetiredProvidersFromCaps(state);
        completed += 1;
        if (outA.passed) passesA += 1;
        if (outB.passed) passesB += 1;
        if (rec.winner === "A") winsA += 1;
        else if (rec.winner === "B") winsB += 1;
        else ties += 1;
        persist();
      }

      if (completed > 0) {
        const passRateA = passesA / completed;
        const passRateB = passesB / completed;
        state.confirmatory = {
          finalists: [topA.armId, topB.armId],
          blocksCompleted: completed,
          winsA,
          winsB,
          ties,
          passRateA,
          passRateB,
          deltaPassRate: passRateA - passRateB,
          signTestPValue: exactTwoSidedSignTestP(winsA, winsB),
        };
      }
    }
  }

  state.rngCalls = rng.calls();
  persist();
  return state;
}

/** One-sided 90% Wilson Lower Confidence Bound (`z = 1.28155`) guarding against small-sample winner's curse. */
export function computeWilsonLcb90(passes: number, evals: number): number {
  if (evals <= 0) return 0;
  const z = 1.2815515655446004;
  const z2 = z * z;
  const phat = passes / evals;
  const denom = 1 + z2 / evals;
  const center = phat + z2 / (2 * evals);
  const half = z * Math.sqrt((phat * (1 - phat) + z2 / (4 * evals)) / evals);
  return Math.max(0, Math.min(1, (center - half) / denom));
}

export interface SentinelRegressionSummary {
  readonly armId: string;
  readonly baselineArmId: string;
  readonly gainedCells: readonly string[];
  readonly lostCells: readonly string[];
}

/**
 * Computes per-cell `gained` (`0 -> 1`) and `lost` (`1 -> 0`) transitions for every arm paired
 * directly against `baselineArmId` (defaults to the first configured arm in `state.arms`).
 */
export function computeBanditSentinelDiffs(
  state: BanditState,
  baselineArmId?: string,
): SentinelRegressionSummary[] {
  const armKeys = Object.keys(state.arms);
  const baseId = baselineArmId ?? armKeys[0];
  if (baseId === undefined) return [];
  const out: SentinelRegressionSummary[] = [];
  for (const armId of armKeys) {
    if (armId === baseId) continue;
    const gained = new Set<string>();
    const lost = new Set<string>();
    for (const r of state.rounds) {
      if (r.armA.armId === baseId && r.armB.armId === armId) {
        if (!r.armA.passed && r.armB.passed) gained.add(r.cellId);
        if (r.armA.passed && !r.armB.passed) lost.add(r.cellId);
      } else if (r.armB.armId === baseId && r.armA.armId === armId) {
        if (!r.armB.passed && r.armA.passed) gained.add(r.cellId);
        if (r.armB.passed && !r.armA.passed) lost.add(r.cellId);
      }
    }
    out.push({
      armId,
      baselineArmId: baseId,
      gainedCells: [...gained].toSorted(),
      lostCells: [...lost].toSorted(),
    });
  }
  return out;
}

export function formatBanditSummaryMarkdown(state: BanditState): string {
  const ranked = rankBanditArms(state);
  const lines: string[] = [
    `# Paired Bayesian Bandit Summary (${state.status}${state.stopReason !== null ? `: ${state.stopReason}` : ""})`,
    "",
    `Rounds: ${String(state.rounds.length)} (explore=${String(state.rounds.filter((r) => r.stage === "explore").length)}, confirm=${String(state.rounds.filter((r) => r.stage === "confirm").length)}) | Total list USD: $${state.budgetLedger.totalListUsd.toFixed(4)} | Marginal cash USD: $${state.budgetLedger.totalMarginalUsd.toFixed(4)} | OpenRouter USD: $${state.budgetLedger.openrouterUsd.toFixed(4)} | Saved S1 USD (--cache-s1): $${state.budgetLedger.savedS1Usd.toFixed(4)}`,
    "",
  ];
  const hasQuality = ranked.some((a) => (a.qualityEvals ?? 0) > 0);
  if (hasQuality) {
    lines.push(
      "| Arm | Status | Pass | LCB90 | Beta mean | Skill mu (±sd) | W-L-T | Qual (W-L / Avg) | Eff >=20% (W-L) | P(>=best-eps) | Avg USD | Avg turns |",
      "|---|---|---:|---:|---:|---:|---|---|---|---:|---:|---:|",
    );
  } else {
    lines.push(
      "| Arm | Status | Pass | LCB90 | Beta mean | Skill mu (±sd) | W-L-T | Eff >=20% (W-L) | P(>=best-eps) | Avg USD | Avg turns |",
      "|---|---|---:|---:|---:|---:|---|---|---:|---:|---:|",
    );
  }

  for (const arm of ranked) {
    const lcb90 = `${(computeWilsonLcb90(arm.passes, arm.evals) * 100).toFixed(1)}%`;
    const betaMean = (arm.alpha / (arm.alpha + arm.beta)).toFixed(3);
    const sd = Math.sqrt(arm.skillVar).toFixed(2);
    const avgUsd = arm.evals > 0 ? `$${(arm.totalListUsd / arm.evals).toFixed(4)}` : "-";
    const avgTurns = arm.evals > 0 ? (arm.totalTurns / arm.evals).toFixed(1) : "-";
    const statusLabel =
      arm.status === "eliminated" ? `elim@r${String(arm.eliminatedAtRound ?? 0)}` : "active";
    const effWL = `${String(arm.decisiveEfficiencyWins ?? 0)}-${String(arm.decisiveEfficiencyLosses ?? 0)}`;
    if (hasQuality) {
      const avgQual =
        (arm.qualityEvals ?? 0) > 0
          ? ((arm.totalQualityScore ?? 0) / (arm.qualityEvals ?? 1)).toFixed(2)
          : "-";
      const qualCol = `${String(arm.decisiveQualityWins ?? 0)}-${String(arm.decisiveQualityLosses ?? 0)} (${avgQual})`;
      lines.push(
        `| \`${arm.armId}\` | ${statusLabel} | ${String(arm.passes)}/${String(arm.evals)} | ${lcb90} | ${betaMean} | ${arm.skillMu >= 0 ? "+" : ""}${arm.skillMu.toFixed(2)} (±${sd}) | ${String(arm.pairedWins)}-${String(arm.pairedLosses)}-${String(arm.pairedTies)} | ${qualCol} | ${effWL} | ${(arm.lastProbNearBest * 100).toFixed(1)}% | ${avgUsd} | ${avgTurns} |`,
      );
    } else {
      lines.push(
        `| \`${arm.armId}\` | ${statusLabel} | ${String(arm.passes)}/${String(arm.evals)} | ${lcb90} | ${betaMean} | ${arm.skillMu >= 0 ? "+" : ""}${arm.skillMu.toFixed(2)} (±${sd}) | ${String(arm.pairedWins)}-${String(arm.pairedLosses)}-${String(arm.pairedTies)} | ${effWL} | ${(arm.lastProbNearBest * 100).toFixed(1)}% | ${avgUsd} | ${avgTurns} |`,
      );
    }
  }

  const sentinelDiffs = computeBanditSentinelDiffs(state).filter(
    (d) => d.gainedCells.length > 0 || d.lostCells.length > 0,
  );
  if (sentinelDiffs.length > 0) {
    lines.push("", `## Sentinel Gained / Lost vs \`${sentinelDiffs[0]!.baselineArmId}\``);
    for (const d of sentinelDiffs) {
      lines.push(
        `- \`${d.armId}\`: gained=${String(d.gainedCells.length)}${d.gainedCells.length > 0 ? ` (${d.gainedCells.join(", ")})` : ""} | lost=${String(d.lostCells.length)}${d.lostCells.length > 0 ? ` (${d.lostCells.join(", ")})` : ""}`,
      );
    }
  }

  const activeProviders = PROVIDER_IDS.filter((p) => state.budgetLedger.perProviderRuns[p] > 0);
  if (activeProviders.length > 0 || state.retiredProviders.length > 0) {
    lines.push("", "## Provider Ledger");
    if (state.retiredProviders.length > 0) {
      lines.push(`Retired token sources: ${state.retiredProviders.join(", ")}`);
    }
    if (activeProviders.length > 0) {
      lines.push(
        "",
        "| Provider | Runs | List USD | Marginal Cash USD | Status |",
        "|---|---:|---:|---:|---|",
      );
      for (const p of activeProviders) {
        const status = state.retiredProviders.includes(p) ? "retired" : "active";
        lines.push(
          `| ${p} | ${String(state.budgetLedger.perProviderRuns[p])} | $${state.budgetLedger.perProviderListUsd[p].toFixed(4)} | $${state.budgetLedger.perProviderMarginalUsd[p].toFixed(4)} | ${status} |`,
        );
      }
    }
  }

  if (state.confirmatory !== null) {
    const c = state.confirmatory;
    lines.push(
      "",
      "## Confirmatory Holdout Stage",
      `- Finalists: \`${c.finalists[0]}\` vs \`${c.finalists[1]}\` across ${String(c.blocksCompleted)} unseen holdout blocks`,
      `- Holdout pass rates: ${(c.passRateA * 100).toFixed(1)}% vs ${(c.passRateB * 100).toFixed(1)}% (delta ${c.deltaPassRate >= 0 ? "+" : ""}${(c.deltaPassRate * 100).toFixed(1)}pp)`,
      `- Paired W-L-T: ${String(c.winsA)}-${String(c.winsB)}-${String(c.ties)} (exact two-sided sign test p=${c.signTestPValue.toFixed(4)})`,
    );
  }

  const crossovers = discoverRegimeCrossovers(state);
  if (crossovers.length > 0) {
    lines.push("", "## Contextual Regime Crossovers");
    for (const cx of crossovers) {
      lines.push(
        `- Feature \`${cx.feature}\`: baseline favors \`${cx.baselineLeader}\` (${(cx.baselineProb * 100).toFixed(1)}%), whereas \`${cx.feature}=1\` favors \`${cx.activeLeader}\` (${(cx.activeProb * 100).toFixed(1)}%)`,
      );
    }
  }

  return `${lines.join("\n")}\n`;
}
