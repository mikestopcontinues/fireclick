#!/usr/bin/env node
/**
 * Clean-Room Multi-CLI Work-Plugin Distillation & Weighted-Consensus Pipeline (`fireclick` Phase 4B)
 *
 * Strictly staged & gated behind explicit `--plugin-dir <path> --confirm-go` (NEVER scans or touches
 * external directories automatically).
 *
 * Pipeline per iteration `k`:
 *   1. Stage 1 (Fresh Context #1 per CLI: `claude`, `codex`, `grok`, `agy` using best available frontier
 *      model within the user's <=80% provider window reserve):
 *      - Reviews `--plugin-dir` read-only and rephrases its architecture, workflows, hooks, tools, and
 *        skills completely from scratch in clean-room English using standardized semantic placeholders
 *        (`<ORG_NAME>`, `<INTERNAL_MONOREPO>`, `<INTERNAL_CODE_REVIEW_TOOL>`, `<INTERNAL_ISSUE_TRACKER>`,
 *        `<INTERNAL_CI_PIPELINE>`, `<INTERNAL_DEPLOYMENT_SERVICE>`, `<INTERNAL_AUTH_PROVIDER>`,
 *        `<INTERNAL_DOC_STORE>`, `<TEAM_SLUG>`).
 *      - Passes deterministic `verifyCleanRoomRepresentation()` leak verification before persisting to
 *        an untracked scratch directory (`$TMPDIR` or `~/.agents/fireclick/distill-runs/`).
 *   2. Stage 2 (Fresh Reset Context #2 per CLI — zero access to `--plugin-dir`):
 *      - Receives ONLY the verified clean-room specification + `buildCurrentCapabilitiesSnapshot()`
 *        (reflecting everything `fireclick` already ships through iteration `k - 1`).
 *      - Proposes its Top 10 highest-leverage net-new capabilities (`rank 1..10`, `impact_score 1..10`,
 *        `complexity 1..5`, `layer`, `clean_room_mechanism`).
 *   3. Stage 3 (Cross-Model Clustering + Weighted Consensus Vote + Top-20% Selection):
 *      - Clusters equivalent proposals across independent CLIs, scores via model-weighted Borda +
 *        impact-per-complexity + multi-family convergence bonus, and selects the top `ceil(0.20 * N)`
 *        (top 20%) capabilities for implementation & Paired Bayesian Bandit validation.
 */

import { spawn } from "node:child_process";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, extname, join, relative, resolve } from "node:path";
import { parseArgs } from "node:util";

import { extractStreamMetrics } from "./parity-runner.ts";

export type DistillCliId = "claude" | "codex" | "grok" | "agy";

export interface DistillCliConfig {
  readonly id: DistillCliId;
  readonly provider: "claude" | "codex" | "grok" | "google";
  readonly preferredModels: readonly string[];
  readonly voteWeight: number;
}

export const DEFAULT_DISTILL_CLIS: readonly DistillCliConfig[] = [
  {
    id: "claude",
    provider: "claude",
    preferredModels: ["opus", "claude-opus-4-6", "sonnet", "claude-sonnet-5-5"],
    voteWeight: 1.15,
  },
  {
    id: "codex",
    provider: "codex",
    preferredModels: ["gpt-6.3-astra", "gpt-6.2-sol"],
    voteWeight: 1.15,
  },
  {
    id: "grok",
    provider: "grok",
    preferredModels: ["grok-4.7", "grok-4.6"],
    voteWeight: 1.0,
  },
  {
    id: "agy",
    provider: "google",
    preferredModels: ["gemini-3.1-pro", "gemini-2.5-pro"],
    voteWeight: 1.0,
  },
];

export const STANDARD_PLACEHOLDERS = [
  "<ORG_NAME>",
  "<TEAM_SLUG>",
  "<INTERNAL_MONOREPO>",
  "<INTERNAL_ISSUE_TRACKER>",
  "<INTERNAL_CODE_REVIEW_TOOL>",
  "<INTERNAL_CI_PIPELINE>",
  "<INTERNAL_DEPLOYMENT_SERVICE>",
  "<INTERNAL_AUTH_PROVIDER>",
  "<INTERNAL_DOC_STORE>",
  "<INTERNAL_METRIC_SERVICE>",
  "<INTERNAL_CLI_TOOL>",
  "<INTERNAL_DOMAIN>",
] as const;

export type ProposalKind = "additive" | "subtractive" | "evolution";

export interface RankedFeatureProposal {
  readonly rank: number;
  readonly slug: string;
  readonly title: string;
  readonly kind?: ProposalKind;
  readonly layer: "knowledge" | "tasks" | "workflow" | "tools";
  readonly problemSolved: string;
  readonly cleanRoomMechanism: string;
  readonly impactScore: number;
  readonly complexityScore: number;
}

export interface CliVoteBallot {
  readonly cli: DistillCliId;
  readonly model: string;
  readonly weight: number;
  readonly converged?: boolean;
  readonly convergenceReason?: string;
  readonly proposals: readonly RankedFeatureProposal[];
}

export interface AggregatedFeatureCandidate {
  readonly canonicalSlug: string;
  readonly title: string;
  readonly kind: ProposalKind;
  readonly layer: "knowledge" | "tasks" | "workflow" | "tools";
  readonly problemSolved: string;
  readonly cleanRoomMechanism: string;
  readonly voterClis: readonly DistillCliId[];
  readonly rawBordaSum: number;
  readonly weightedScore: number;
  readonly meanImpact: number;
  readonly meanComplexity: number;
  readonly selectedTop20Pct: boolean;
}

export interface CleanRoomAuditResult {
  readonly clean: boolean;
  readonly violations: readonly string[];
  readonly scrubbedText: string;
}

export function buildStage1CleanRoomAbstractionPrompt(opts: {
  readonly pluginFileTreeSummary: string;
  readonly bundledFilesContent: string;
}): string {
  return [
    "You are performing a strict CLEAN-ROOM structural abstraction of an engineering workflow/agent plugin.",
    "",
    "HARD LEGAL & SECURITY CONSTRAINTS (NON-NEGOTIABLE):",
    "1. Rephrase EVERY concept, workflow, hook, state machine, prompt tactic, and tool abstraction completely in your own neutral systems-engineering English. NEVER copy verbatim sentences, prompt templates, code blocks, identifiers, or comments from the input.",
    "2. Strip ALL organization names, team/project names, internal tool/CLI/service names, internal URLs/domains, repository paths, ticket prefixes, employee handles, and credentials.",
    `3. Whenever an original mechanism references a removed internal artifact, replace it with one of these typed semantic placeholders indicating the role it played: ${STANDARD_PLACEHOLDERS.join(", ")}.`,
    "4. Focus on WHY each mechanism works (failure mode prevented, feedback loop closed, context saved, verification enforced, or human attention conserved) and HOW its abstract control flow operates.",
    "",
    "OUTPUT FORMAT (Markdown):",
    "## 1. Executive Topology & Core Loop",
    "## 2. State, Memory & Context Hygiene Mechanisms",
    "## 3. Task Graph, Planning & Parallel Orchestration Mechanisms",
    "## 4. Verification, Review & Guardrail Mechanisms",
    "## 5. Human-in-the-Loop, Escalation & Status Ergonomics",
    "## 6. Tooling & Prompt-Surface Abstractions",
    "",
    "--- SOURCE PLUGIN FILE TREE ---",
    opts.pluginFileTreeSummary,
    "",
    "--- SOURCE PLUGIN FILES (READ-ONLY FOR ABSTRACTION; DO NOT QUOTE VERBATIM) ---",
    opts.bundledFilesContent,
  ].join("\n");
}

export function buildCurrentCapabilitiesSnapshot(
  extraBuiltCapabilities: readonly string[] = [],
): string {
  const baseline = [
    "- Knowledge Layer (L0/L1/L2): Token-budgeted domain-lensed L0 brief injected via SessionStart/PreInvocation hooks (note: currently injects `# Knowledge Brief` + `State & Status Contract` header even on empty/read-only workspaces, and MCP responses currently serialize pretty-printed JSON in both `content[0].text` and `structuredContent`); delta-only intra-session TurnStart delivery with automatic full re-delivery after context compaction/resume; L1 SQLite WAL + Git-mergeable `.fireclick/entries.jsonl` with offline Candle BGE embeddings + zero-copy BGE cross-encoder reranker; file & symbol `git diff` anchors; Stop-hook near-duplicate consolidation and `[CONTRADICTION vs HUMAN]` flagging preserving `human_decided` authority; ephemeral turn-deferral passive-extraction filter; L2 redacted session archive with `<1ms` failure/resolution episode facets.",
    "- Tasks Layer: Dual-edge `requires` (hard blocker) and `uses` (premise) DAG with transitive multi-hop staleness propagation onto `[REOPENED FROM DONE]` tasks; non-clobbering partial task upserts; hard refusal on `task start`/`task done` over open blockers, un-rechecked stale premises, placeholder `verified_by` strings, or failing trusted `verify_cmd` (note: starting/finishing tasks currently takes separate `status` -> `query` -> `task_transition(in_progress)` -> `task_transition(done)` calls without a single compound `begin`/`finish` context-inlining or >TTL expired-lease takeover primitive).",
    "- Workflow & Guardrails Layer: System-1 DecisionEngine (`RuleEffect::Verify`) semantic diff guardrails allowing compliant edits while blocking violations; repo `config.toml` trust-boundary protection; Decision-to-Decision `Requires` DAG separating root `Needs you` items (ordered by downstream blast radius) from held contingent decisions; conditional premise-linked Horizon pre-answers (`Up next`); role-scoped briefs (`director` | `worker` | `critic`); SQLite-only `workstream_leases` (`PreToolUse` earlier-claim-leads shared-checkout guard); Constant-Re-Entry status reporting (`Summary`, `Needs you`, `Stale`, `In progress`); per-subscription 80% 5h/7d quota reserve ledger.",
    "- Tooling Architecture (Phase 4A empirical benchmark findings across 33 runs / 99 live sessions): Harness-adaptive `fc_batch` (6/10/14 tools), role/state-promoted Lazy L1 Tool Cache (lowest routine avg cost $0.9355 & 14.5 turns), capability-isolated in-process TypeScript/JS Code Mode (`fc_code` with progressive `fc.help()` `.d.ts` introspection and atomic SQLite `SAVEPOINT` rollback — won -21.9% turns & -31.9% USD under 28-tool clutter + L2 haystack joins), and user-space `mcpfs` capability directory (`capfs` — empirically refuted at +59% turn penalty: 43t vs 27t).",
  ];
  for (const item of extraBuiltCapabilities) {
    baseline.push(`- Update from Phase 4 empirical iteration: ${item}`);
  }
  return baseline.join("\n");
}

export function buildStage2Top10DecisionPrompt(opts: {
  readonly iteration: number;
  readonly cleanRoomRepresentations: ReadonlyArray<{
    sourceCli: DistillCliId | "whiteroom";
    markdown: string;
  }>;
  readonly currentCapabilitiesSnapshot: string;
  readonly excludedSlugs?: readonly string[];
  readonly evaluatedLedger?: readonly string[];
}): string {
  const repsText = opts.cleanRoomRepresentations
    .map(
      (r, idx) =>
        `### Clean-Room Specification ${String(idx + 1)} (source: ${r.sourceCli})\n${r.markdown}`,
    )
    .join("\n\n---\n\n");
  const excludedLine =
    opts.excludedSlugs && opts.excludedSlugs.length > 0
      ? `\nDO NOT re-propose already-evaluated or rejected slugs: ${opts.excludedSlugs.join(", ")}.\n`
      : "";
  const ledgerSection =
    opts.evaluatedLedger && opts.evaluatedLedger.length > 0
      ? [
          "",
          "--- (C) ALREADY EVALUATED, BUILT, EVICTED, OR OUT-OF-SCOPE LEDGER (DO NOT RE-PROPOSE) ---",
          ...opts.evaluatedLedger.map((line) => `- ${line}`),
          "",
        ].join("\n")
      : "";

  return [
    `You are an independent principal systems & agent-architecture judge for \`fireclick\` (Iteration ${String(opts.iteration)}, fresh stateless context).`,
    "",
    "Below is (A) what `fireclick` ALREADY implements and what our live multi-session benchmarks just measured, followed by (B) a white-roomed architectural specification of a battle-tested production plugin" +
      (ledgerSection
        ? ", and (C) the ledger of ideas already built, empirically refuted, or ruled out in prior rounds."
        : "."),
    "",
    "Your job is to recommend **up to 10 (`0..10`) highest-leverage actionable changes** for `fireclick` across **BOTH ADDITIVE/EVOLUTION AND SUBTRACTIVE** directions:",
    '- `"subtractive"`: Removing, gating off, collapsing, or compressing existing ceremony, verbose JSON/brief output, redundant tools/hooks, or prompt prose in (A) that wastes tokens/turns without improving outcomes.',
    '- `"evolution"`: Replacing or fusing multi-step primitives in (A) into a leaner, sharper mechanism inspired by (B).',
    '- `"additive"`: Net-new high-leverage invariant, guardrail, epistemic check, or workflow mechanism from (B) not yet in (A).',
    "",
    "STRICT ACTIONABILITY & CONVERGENCE BAR (DO NOT PAD WITH FILLER):",
    "1. Every proposal MUST be 100% general-purpose, vendor-neutral, clean-room MIT, and portable across Claude Code, Codex, Grok, Antigravity, and Pi. Ignore org-specific CLI wrappers, monorepo-only VCS quirks, external SaaS/ticketing integrations, or vague style/coaching prose.",
    "2. Every proposal MUST NOT duplicate anything already present in (A) or listed as built/evicted/rejected in (C).",
    "3. Every proposal MUST have credible high leverage: either >=15-20% expected turn/token reduction OR elimination of a concrete correctness, security/prompt-injection, multi-agent coordination, or epistemic verification failure mode testable in automated multi-session evals.",
    '4. Do NOT pad to 10 items if fewer genuinely high-leverage ideas remain. If `0` net-new proposals clear this bar, set `"converged": true`, explain why in `"convergenceReason"`, and return `"proposals": []`.',
    excludedLine,
    "--- (A) ALREADY BUILT & MEASURED IN `fireclick` ---",
    opts.currentCapabilitiesSnapshot,
    ledgerSection,
    "--- (B) CLEAN-ROOM REFERENCE SPECIFICATION ---",
    repsText,
    "",
    "Respond ONLY with a valid JSON object matching this exact schema (no surrounding prose):",
    JSON.stringify(
      {
        converged: false,
        convergenceReason: "Optional explanation when 0 actionable items remain",
        proposals: [
          {
            rank: 1,
            slug: "short-kebab-slug",
            title: "Concise capability or subtraction title",
            kind: "subtractive",
            layer: "tools",
            problemSolved: "Concrete token/turn tax or multi-session failure mode eliminated",
            cleanRoomMechanism:
              "Exact clean-room mechanism (Markdown skill rule and/or minimal Rust/MCP/hook change)",
            impactScore: 9,
            complexityScore: 2,
          },
        ],
      },
      null,
      2,
    ),
  ].join("\n");
}

export function verifyCleanRoomRepresentation(
  text: string,
  forbiddenTerms: readonly string[],
): CleanRoomAuditResult {
  const violations: string[] = [];
  let scrubbed = text;

  const homePathRe = /\/(?:Users|home)\/[A-Za-z0-9._-]+/g;
  if (homePathRe.test(scrubbed)) {
    violations.push("hardcoded_home_path");
    scrubbed = scrubbed.replaceAll(homePathRe, "<LOCAL_HOME>");
  }

  const emailRe = /\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b/g;
  if (emailRe.test(scrubbed)) {
    violations.push("email_address");
    scrubbed = scrubbed.replaceAll(emailRe, "<REDACTED_EMAIL>");
  }

  const internalUrlRe =
    /https?:\/\/[A-Za-z0-9.-]+\.(?:internal|corp|intra|local|lan)(?:\/[^\s)]*)?/gi;
  if (internalUrlRe.test(scrubbed)) {
    violations.push("internal_corp_url");
    scrubbed = scrubbed.replaceAll(internalUrlRe, "<INTERNAL_DOMAIN>");
  }

  for (const rawTerm of forbiddenTerms) {
    const term = rawTerm.trim();
    if (term.length < 3) continue;
    const escaped = term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const re = new RegExp(`\\b${escaped}\\b`, "gi");
    if (re.test(scrubbed)) {
      violations.push(`forbidden_term:${term.toLowerCase()}`);
      scrubbed = scrubbed.replace(re, "<ORG_NAME>");
    }
  }

  return {
    clean: violations.length === 0,
    violations,
    scrubbedText: scrubbed,
  };
}

function tokenizeConcept(text: string): Set<string> {
  const stop = new Set([
    "the",
    "and",
    "for",
    "with",
    "from",
    "into",
    "that",
    "this",
    "when",
    "before",
    "after",
    "agent",
    "skills",
    "layer",
    "tool",
    "mode",
  ]);
  const out = new Set<string>();
  for (const tok of text.toLowerCase().split(/[^a-z0-9]+/)) {
    if ((tok.length >= 3 || /^\d+$/.test(tok)) && !stop.has(tok)) out.add(tok);
  }
  return out;
}

function jaccardSimilarity(a: Set<string>, b: Set<string>): number {
  if (a.size === 0 || b.size === 0) return 0;
  let inter = 0;
  for (const x of a) {
    if (b.has(x)) inter += 1;
  }
  const union = a.size + b.size - inter;
  return union === 0 ? 0 : inter / union;
}

function proposalsMatch(a: RankedFeatureProposal, b: RankedFeatureProposal): boolean {
  if (a.slug.trim().toLowerCase() === b.slug.trim().toLowerCase()) return true;
  const slugSim = jaccardSimilarity(tokenizeConcept(a.slug), tokenizeConcept(b.slug));
  if (slugSim >= 0.66) return true;
  const titleSim = jaccardSimilarity(
    tokenizeConcept(`${a.title} ${a.problemSolved}`),
    tokenizeConcept(`${b.title} ${b.problemSolved}`),
  );
  return titleSim >= 0.5;
}

/**
 * Aggregates independent Top-10 ballots across CLIs using model-weighted Borda points
 * (`11 - rank` for ranks `1..10`), impact-to-complexity leverage adjustment, and an independent
 * multi-model convergence bonus, then marks the top `ceil(0.20 * totalClusters)` (`top 20%`).
 */
export function aggregateWeightedVotes(
  ballots: readonly CliVoteBallot[],
  topFraction = 0.2,
): readonly AggregatedFeatureCandidate[] {
  interface Cluster {
    proposals: Array<{ cli: DistillCliId; weight: number; proposal: RankedFeatureProposal }>;
  }
  const clusters: Cluster[] = [];

  for (const ballot of ballots) {
    const seenInBallot = new Set<number>();
    for (const prop of ballot.proposals.slice(0, 10)) {
      let matchedIdx = -1;
      for (let i = 0; i < clusters.length; i += 1) {
        if (seenInBallot.has(i)) continue;
        const rep = clusters[i]!.proposals[0]!.proposal;
        if (proposalsMatch(rep, prop)) {
          matchedIdx = i;
          break;
        }
      }
      if (matchedIdx >= 0) {
        seenInBallot.add(matchedIdx);
        clusters[matchedIdx]!.proposals.push({
          cli: ballot.cli,
          weight: ballot.weight,
          proposal: prop,
        });
      } else {
        seenInBallot.add(clusters.length);
        clusters.push({
          proposals: [{ cli: ballot.cli, weight: ballot.weight, proposal: prop }],
        });
      }
    }
  }

  if (clusters.length === 0) return [];

  const scored = clusters.map((c) => {
    const sortedMembers = [...c.proposals].sort((a, b) => a.proposal.rank - b.proposal.rank);
    const primary = sortedMembers[0]!.proposal;
    const distinctClis = [...new Set(c.proposals.map((m) => m.cli))];

    let rawBordaSum = 0;
    let weightedSum = 0;
    let impactSum = 0;
    let complexitySum = 0;

    for (const m of c.proposals) {
      const clampedRank = Math.min(10, Math.max(1, Math.round(m.proposal.rank)));
      const borda = 11 - clampedRank; // 10 pts for #1 ... 1 pt for #10
      const impact = Math.min(10, Math.max(1, m.proposal.impactScore));
      const complexity = Math.min(5, Math.max(1, m.proposal.complexityScore));
      // Leverage multiplier rewards high impact & low complexity (`0.75 .. 1.35`).
      const leverageFactor = 0.75 + 0.06 * impact - 0.04 * (complexity - 1);
      rawBordaSum += borda;
      weightedSum += m.weight * borda * leverageFactor;
      impactSum += impact;
      complexitySum += complexity;
    }

    // Independent multi-family convergence bonus (+12% per additional distinct CLI family agreeing).
    const convergenceMultiplier = 1 + 0.12 * Math.max(0, distinctClis.length - 1);
    const weightedScore = Number((weightedSum * convergenceMultiplier).toFixed(4));

    return {
      canonicalSlug: primary.slug.trim().toLowerCase(),
      title: primary.title,
      kind: primary.kind ?? "additive",
      layer: primary.layer,
      problemSolved: primary.problemSolved,
      cleanRoomMechanism: primary.cleanRoomMechanism,
      voterClis: distinctClis,
      rawBordaSum,
      weightedScore,
      meanImpact: Number((impactSum / c.proposals.length).toFixed(2)),
      meanComplexity: Number((complexitySum / c.proposals.length).toFixed(2)),
    };
  });

  scored.sort((a, b) => {
    if (b.weightedScore !== a.weightedScore) return b.weightedScore - a.weightedScore;
    if (b.voterClis.length !== a.voterClis.length) return b.voterClis.length - a.voterClis.length;
    return a.canonicalSlug.localeCompare(b.canonicalSlug);
  });

  const keepCount = Math.max(
    1,
    Math.ceil(scored.length * Math.min(1, Math.max(0.05, topFraction))),
  );
  return scored.map((item, idx) => ({
    ...item,
    selectedTop20Pct: idx < keepCount,
  }));
}

export function parseStage2BallotJson(rawText: string): {
  readonly converged: boolean;
  readonly convergenceReason: string | null;
  readonly proposals: readonly RankedFeatureProposal[];
} {
  let candidate = rawText.trim();
  const fenceMatch = /```(?:json)?\s*([\s\S]*?)```/i.exec(candidate);
  if (fenceMatch?.[1]) {
    candidate = fenceMatch[1].trim();
  } else {
    const firstBrace = candidate.indexOf("{");
    const lastBrace = candidate.lastIndexOf("}");
    if (firstBrace >= 0 && lastBrace > firstBrace) {
      candidate = candidate.slice(firstBrace, lastBrace + 1);
    }
  }
  const parsed = JSON.parse(candidate) as {
    converged?: unknown;
    convergenceReason?: unknown;
    proposals?: unknown[];
  };
  const proposalsRaw = Array.isArray(parsed.proposals) ? parsed.proposals : [];

  const out: RankedFeatureProposal[] = [];
  const strField = (val: unknown, fallback = ""): string =>
    typeof val === "string" ? val : fallback;
  for (let i = 0; i < proposalsRaw.length && out.length < 10; i += 1) {
    const p = proposalsRaw[i] as Record<string, unknown>;
    if (!p || typeof p !== "object") continue;
    const layerRaw = strField(p["layer"], "workflow").toLowerCase();
    const layer: "knowledge" | "tasks" | "workflow" | "tools" =
      layerRaw === "knowledge" || layerRaw === "tasks" || layerRaw === "tools"
        ? layerRaw
        : "workflow";
    const kindRaw = strField(p["kind"], "additive").toLowerCase();
    const kind: ProposalKind =
      kindRaw === "subtractive" || kindRaw === "evolution" ? kindRaw : "additive";
    out.push({
      rank: typeof p["rank"] === "number" ? p["rank"] : out.length + 1,
      slug: strField(p["slug"], `idea-${String(out.length + 1)}`),
      title: strField(p["title"]),
      kind,
      layer,
      problemSolved: strField(p["problemSolved"], strField(p["problem_solved"])),
      cleanRoomMechanism: strField(p["cleanRoomMechanism"], strField(p["clean_room_mechanism"])),
      impactScore: typeof p["impactScore"] === "number" ? p["impactScore"] : 7,
      complexityScore: typeof p["complexityScore"] === "number" ? p["complexityScore"] : 3,
    });
  }
  const converged = Boolean(parsed.converged) || out.length === 0;
  const convergenceReason =
    typeof parsed.convergenceReason === "string" && parsed.convergenceReason.trim().length > 0
      ? parsed.convergenceReason.trim()
      : null;
  return { converged, convergenceReason, proposals: out };
}

export function parseStage2ProposalsJson(rawText: string): readonly RankedFeatureProposal[] {
  return parseStage2BallotJson(rawText).proposals;
}

function collectPluginFiles(
  rootDir: string,
  maxTotalChars = 240_000,
): {
  tree: string;
  bundle: string;
} {
  const allowedExts = new Set([
    ".md",
    ".json",
    ".toml",
    ".yaml",
    ".yml",
    ".ts",
    ".js",
    ".py",
    ".rs",
    ".sh",
  ]);
  const skipDirs = new Set([".git", "node_modules", "target", "dist", "build", ".venv"]);
  const relFiles: string[] = [];

  const walk = (dir: string): void => {
    for (const ent of readdirSync(dir, { withFileTypes: true })) {
      if (skipDirs.has(ent.name)) continue;
      const full = join(dir, ent.name);
      if (ent.isDirectory()) {
        walk(full);
      } else if (ent.isFile() && allowedExts.has(extname(ent.name).toLowerCase())) {
        const st = statSync(full);
        if (st.size <= 160_000) {
          relFiles.push(relative(rootDir, full));
        }
      }
    }
  };
  walk(rootDir);
  relFiles.sort();

  const chunks: string[] = [];
  let used = 0;
  for (const rel of relFiles) {
    const raw = readFileSync(join(rootDir, rel), "utf8");
    const header = `=== FILE: <PLUGIN_ROOT>/${rel} ===\n`;
    if (used + header.length + raw.length > maxTotalChars) {
      const remaining = Math.max(0, maxTotalChars - used - header.length - 32);
      if (remaining > 256) {
        chunks.push(`${header}${raw.slice(0, remaining)}\n...[truncated]`);
      }
      break;
    }
    chunks.push(`${header}${raw}`);
    used += header.length + raw.length;
  }

  return {
    tree: relFiles.map((f) => `- <PLUGIN_ROOT>/${f}`).join("\n"),
    bundle: chunks.join("\n\n"),
  };
}

async function invokeFreshStatelessCli(opts: {
  readonly cli: DistillCliConfig;
  readonly prompt: string;
  readonly timeoutMs: number;
}): Promise<{ ok: boolean; model: string; text: string; error: string | null }> {
  const scratchDir = mkdtempSync(join(tmpdir(), `as-distill-${opts.cli.id}-`));
  const lastErrors: string[] = [];
  for (const model of opts.cli.preferredModels) {
    let cmd = "";
    let args: string[] = [];
    let stdin: string | undefined = opts.prompt;
    let harnessForParse: "claude" | "codex" | "grok" | "antigravity" = "claude";
    const childEnv: NodeJS.ProcessEnv = {
      ...process.env,
      NO_COLOR: "1",
      CLAUDE_CODE_DISABLE_AUTO_MEMORY: "1",
      DISABLE_AUTOUPDATER: "1",
    };

    if (opts.cli.id === "claude") {
      cmd = process.env["EVAL_CLAUDE_BINARY"] ?? "claude";
      args = [
        "--print",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        "bypassPermissions",
        "--tools",
        "",
        "--model",
        model,
      ];
      harnessForParse = "claude";
    } else if (opts.cli.id === "codex") {
      const codexHome = join(scratchDir, ".codex");
      mkdirSync(codexHome, { recursive: true });
      const realAuth = join(homedir(), ".codex/auth.json");
      if (existsSync(realAuth)) copyFileSync(realAuth, join(codexHome, "auth.json"));
      writeFileSync(join(codexHome, "config.toml"), 'model_reasoning_effort = "medium"\n');
      childEnv["CODEX_HOME"] = codexHome;
      cmd = process.env["EVAL_CODEX_BINARY"] ?? "codex";
      args = [
        "exec",
        "--json",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
        "--color",
        "never",
        "-C",
        scratchDir,
        "-m",
        model,
        "-",
      ];
      harnessForParse = "codex";
    } else if (opts.cli.id === "grok") {
      const grokHome = join(scratchDir, ".grok");
      mkdirSync(grokHome, { recursive: true });
      const realAuth = join(homedir(), ".grok/auth.json");
      if (existsSync(realAuth)) copyFileSync(realAuth, join(grokHome, "auth.json"));
      const realScratch = realpathSync(scratchDir);
      writeFileSync(
        join(grokHome, "trusted_folders.toml"),
        `[folders.${JSON.stringify(realScratch)}]\ntrusted = true\ndecided_at = ${String(Math.floor(Date.now() / 1000))}\n`,
      );
      childEnv["GROK_HOME"] = grokHome;
      cmd = process.env["EVAL_GROK_BINARY"] ?? "grok";
      const pf = join(scratchDir, "prompt.md");
      const leaderSock = join(scratchDir, "leader.sock");
      writeFileSync(pf, opts.prompt);
      stdin = undefined;
      args = [
        "--prompt-file",
        pf,
        "--output-format",
        "streaming-json",
        "--always-approve",
        "--no-subagents",
        "--no-memory",
        "--disable-web-search",
        "--leader-socket",
        leaderSock,
        "--cwd",
        scratchDir,
        "-m",
        model,
      ];
      harnessForParse = "grok";
    } else {
      cmd = process.env["EVAL_AGY_BINARY"] ?? "agy";
      stdin = undefined;
      args = ["--print", "--output-format", "stream-json", "--model", model, opts.prompt];
      harnessForParse = "antigravity";
    }

    const res = await new Promise<{ code: number | null; stdout: string; stderr: string }>(
      (resP) => {
        const child = spawn(cmd, args, {
          cwd: scratchDir,
          env: childEnv,
          stdio: ["pipe", "pipe", "pipe"],
        });
        const out: Buffer[] = [];
        const err: Buffer[] = [];
        child.stdout.on("data", (c: Buffer) => out.push(c));
        child.stderr.on("data", (c: Buffer) => err.push(c));
        if (stdin !== undefined) child.stdin.write(stdin);
        child.stdin.end();
        const timer = setTimeout(() => child.kill("SIGTERM"), opts.timeoutMs);
        child.on("error", (e) => {
          clearTimeout(timer);
          resP({ code: null, stdout: "", stderr: e.message });
        });
        child.on("close", (code) => {
          clearTimeout(timer);
          resP({
            code,
            stdout: Buffer.concat(out).toString("utf8"),
            stderr: Buffer.concat(err).toString("utf8"),
          });
        });
      },
    );

    const parsed = extractStreamMetrics(harnessForParse, res.stdout, model);
    const text = (parsed.lastAssistantMessage || res.stdout).trim();
    if (res.code === 0 && parsed.error === null && text.length > 20) {
      return { ok: true, model, text, error: null };
    }
    const diag = `${model}: exit=${String(res.code)} err=${parsed.error ?? res.stderr.trim().slice(0, 180)}`;
    lastErrors.push(diag);
    // Try fallback model in `preferredModels` if model ID was unsupported; stop immediately on auth errors.
    if (
      /not authenticated|not signed in|unauthorized|login/i.test(
        `${res.stderr} ${parsed.error ?? ""}`,
      )
    ) {
      return {
        ok: false,
        model,
        text: "",
        error: `CLI '${opts.cli.id}' is not authenticated (${res.stderr.trim() || parsed.error || "login required"})`,
      };
    }
  }
  return {
    ok: false,
    model: opts.cli.preferredModels[0] ?? "default",
    text: "",
    error: `All candidate models failed for '${opts.cli.id}' (${lastErrors.join(" | ")})`,
  };
}

interface QuotaJsonFile {
  readonly defaultMaxWindowUtilization?: number;
  readonly maxWindowUtilizationByKey?: Readonly<Record<string, number>>;
  readonly activeSubscriptions?: Readonly<Record<string, string>>;
  readonly snapshots?: ReadonlyArray<{
    readonly provider: string;
    readonly subscriptionId?: string;
    readonly fiveHour?: { readonly usedFraction: number; readonly resetsAtEpochSec?: number };
    readonly weekly?: { readonly usedFraction: number; readonly resetsAtEpochSec?: number };
  }>;
}

export function checkQuotaLedgerWindow(
  provider: string,
  quotaPath = join(homedir(), ".agents/fireclick/quota.json"),
  nowSec = Math.floor(Date.now() / 1000),
): { allowed: boolean; reason: string | null } {
  if (!existsSync(quotaPath)) return { allowed: true, reason: null };
  try {
    const raw = JSON.parse(readFileSync(quotaPath, "utf8")) as QuotaJsonFile;
    const sub = raw.activeSubscriptions?.[provider];
    const cap =
      (sub ? raw.maxWindowUtilizationByKey?.[`${provider}:${sub}`] : undefined) ??
      raw.maxWindowUtilizationByKey?.[provider] ??
      raw.defaultMaxWindowUtilization ??
      0.8;
    const snap = raw.snapshots?.find(
      (s) =>
        s.provider === provider &&
        (sub === undefined || s.subscriptionId === undefined || s.subscriptionId === sub),
    );
    if (!snap) return { allowed: true, reason: null };
    for (const [label, win] of [
      ["weekly", snap.weekly],
      ["5-hour", snap.fiveHour],
    ] as const) {
      if (!win) continue;
      if (win.resetsAtEpochSec !== undefined && nowSec >= win.resetsAtEpochSec) continue;
      if (win.usedFraction >= cap - 1e-9) {
        return {
          allowed: false,
          reason: `${provider} ${label} window at ${(win.usedFraction * 100).toFixed(1)}% >= ${(cap * 100).toFixed(1)}% cap`,
        };
      }
    }
    return { allowed: true, reason: null };
  } catch {
    return { allowed: true, reason: null };
  }
}

async function main(): Promise<void> {
  const { values } = parseArgs({
    options: {
      "plugin-dir": { type: "string" },
      "confirm-go": { type: "boolean", default: false },
      "white-roomed": { type: "boolean", default: false },
      iteration: { type: "string", default: "1" },
      "forbidden-terms": { type: "string", default: "" },
      "built-items": { type: "string", default: "" },
      "ledger-file": { type: "string" },
      "excluded-slugs": { type: "string", default: "" },
      "out-dir": { type: "string" },
      "timeout-sec": { type: "string", default: "360" },
    },
  });

  if (!values["confirm-go"] || !values["plugin-dir"]) {
    console.error(
      "Staged & ready. Usage (only after explicit live user go-ahead): node evals/work-plugin-distill.ts --plugin-dir <PATH> --confirm-go [--white-roomed] [--ledger-file <PATH>]",
    );
    process.exit(2);
  }

  const pluginDir = resolve(values["plugin-dir"]);
  if (!existsSync(pluginDir)) {
    console.error(`Plugin directory not found: ${pluginDir}`);
    process.exit(2);
  }

  const iteration = Math.max(1, Number.parseInt(values.iteration ?? "1", 10) || 1);
  const timeoutMs = Math.max(30, Number.parseInt(values["timeout-sec"] ?? "360", 10) || 360) * 1000;
  const outDir = resolve(
    values["out-dir"] ??
      join(
        homedir(),
        ".agents/fireclick/distill-runs",
        `iter-${String(iteration)}-${String(Date.now())}`,
      ),
  );
  mkdirSync(outDir, { recursive: true });

  const envForbidden = (process.env["FIRECLICK_DISTILL_FORBIDDEN_TERMS"] ?? "")
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  const forbidden = [
    basename(pluginDir),
    ...envForbidden,
    ...values["forbidden-terms"]
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean),
  ];

  const { tree, bundle } = collectPluginFiles(pluginDir);

  const eligibleClis: DistillCliConfig[] = [];
  const skippedClis: Array<{ cli: DistillCliId; reason: string }> = [];
  for (const cli of DEFAULT_DISTILL_CLIS) {
    const quotaCheck = checkQuotaLedgerWindow(cli.provider);
    if (!quotaCheck.allowed) {
      skippedClis.push({ cli: cli.id, reason: quotaCheck.reason ?? "quota cap reached" });
      continue;
    }
    eligibleClis.push(cli);
  }

  let cleanRepsForStage2: Array<{ sourceCli: DistillCliId | "whiteroom"; markdown: string }> = [];
  let stage1Participants: Array<{
    cli: DistillCliId | "whiteroom";
    model: string;
    scrubbed: readonly string[];
  }> = [];

  if (values["white-roomed"]) {
    // Source corpus was already white-roomed by the human author; still apply defensive clean-room scrubbing.
    const audit = verifyCleanRoomRepresentation(`${tree}\n\n${bundle}`, forbidden);
    writeFileSync(join(outDir, "stage1-whiteroomed.clean.md"), audit.scrubbedText);
    cleanRepsForStage2 = [{ sourceCli: "whiteroom", markdown: audit.scrubbedText }];
    stage1Participants = [
      { cli: "whiteroom", model: "human-whiteroomed", scrubbed: audit.violations },
    ];
  } else {
    const stage1Prompt = buildStage1CleanRoomAbstractionPrompt({
      pluginFileTreeSummary: tree,
      bundledFilesContent: bundle,
    });
    const stage1Results = await Promise.all(
      eligibleClis.map(async (cli) => {
        const res = await invokeFreshStatelessCli({ cli, prompt: stage1Prompt, timeoutMs });
        if (!res.ok) {
          skippedClis.push({ cli: cli.id, reason: res.error ?? "stage1 failed" });
          return null;
        }
        const audit = verifyCleanRoomRepresentation(res.text, forbidden);
        writeFileSync(join(outDir, `stage1-${cli.id}.clean.md`), audit.scrubbedText);
        return {
          cli,
          model: res.model,
          markdown: audit.scrubbedText,
          violationsScrubbed: audit.violations,
        };
      }),
    );
    const cleanReps = stage1Results.filter((r): r is NonNullable<typeof r> => r !== null);
    if (cleanReps.length === 0) {
      console.error("No CLI completed Stage 1 clean-room abstraction.", skippedClis);
      process.exit(1);
    }
    cleanRepsForStage2 = cleanReps.map((r) => ({ sourceCli: r.cli.id, markdown: r.markdown }));
    stage1Participants = cleanReps.map((r) => ({
      cli: r.cli.id,
      model: r.model,
      scrubbed: r.violationsScrubbed,
    }));
  }

  // Stage 2: RESET CONTEXT — brand-new stateless CLI calls seeing ONLY clean-room specs + current capabilities + ledger.
  const builtExtras = values["built-items"]
    .split(";")
    .map((s) => s.trim())
    .filter(Boolean);
  let evaluatedLedger: string[] = [];
  let ledgerSlugs: string[] = [];
  if (values["ledger-file"] && existsSync(resolve(values["ledger-file"]))) {
    const rawLedger = JSON.parse(readFileSync(resolve(values["ledger-file"]), "utf8")) as {
      builtSummary?: string[];
      evaluatedEntries?: Array<{ slug: string; status: string; rationale: string }>;
    };
    if (Array.isArray(rawLedger.builtSummary)) {
      builtExtras.push(...rawLedger.builtSummary);
    }
    if (Array.isArray(rawLedger.evaluatedEntries)) {
      for (const e of rawLedger.evaluatedEntries) {
        ledgerSlugs.push(e.slug);
        evaluatedLedger.push(`[${e.status.toUpperCase()}] \`${e.slug}\`: ${e.rationale}`);
      }
    }
  }
  const excludedSlugs = [
    ...new Set([
      ...ledgerSlugs,
      ...values["excluded-slugs"]
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean),
    ]),
  ];
  const stage2Prompt = buildStage2Top10DecisionPrompt({
    iteration,
    cleanRoomRepresentations: cleanRepsForStage2,
    currentCapabilitiesSnapshot: buildCurrentCapabilitiesSnapshot(builtExtras),
    excludedSlugs,
    evaluatedLedger,
  });

  const stage2Clis = values["white-roomed"]
    ? eligibleClis
    : eligibleClis.filter((c) => cleanRepsForStage2.some((r) => r.sourceCli === c.id));

  const ballots: CliVoteBallot[] = [];
  await Promise.all(
    stage2Clis.map(async (cli) => {
      const res = await invokeFreshStatelessCli({ cli, prompt: stage2Prompt, timeoutMs });
      if (!res.ok) {
        skippedClis.push({ cli: cli.id, reason: res.error ?? "stage2 failed" });
        return;
      }
      const cleanBallotText = verifyCleanRoomRepresentation(res.text, forbidden).scrubbedText;
      writeFileSync(join(outDir, `stage2-${cli.id}.raw.json`), cleanBallotText);
      try {
        const parsedBallot = parseStage2BallotJson(cleanBallotText);
        ballots.push({
          cli: cli.id,
          model: res.model,
          weight: cli.voteWeight,
          converged: parsedBallot.converged,
          ...(parsedBallot.convergenceReason
            ? { convergenceReason: parsedBallot.convergenceReason }
            : {}),
          proposals: parsedBallot.proposals,
        });
      } catch (err) {
        skippedClis.push({ cli: cli.id, reason: `stage2 JSON parse error: ${String(err)}` });
      }
    }),
  );

  const ranked = aggregateWeightedVotes(ballots, 0.2);
  const convergedClis = ballots
    .filter((b) => b.converged || b.proposals.length === 0)
    .map((b) => ({
      cli: b.cli,
      model: b.model,
      reason: b.convergenceReason ?? "0 proposals returned",
    }));
  const actionableHighLeverage = ranked.filter(
    (r) => r.meanImpact >= 7.0 || r.voterClis.length >= 2,
  );
  const convergedOverall =
    ballots.length > 0 &&
    (actionableHighLeverage.length === 0 || convergedClis.length === ballots.length);

  const report = {
    iteration,
    whiteRoomed: Boolean(values["white-roomed"]),
    timestamp: new Date().toISOString(),
    outDir,
    stage1Participants,
    stage2Voters: ballots.map((b) => ({
      cli: b.cli,
      model: b.model,
      proposalCount: b.proposals.length,
      converged: Boolean(b.converged),
      convergenceReason: b.convergenceReason ?? null,
    })),
    skippedClis,
    convergedOverall,
    totalUniqueIdeas: ranked.length,
    actionableHighLeverageCount: actionableHighLeverage.length,
    selectedTop20Pct: ranked.filter((r) => r.selectedTop20Pct),
    fullRanking: ranked,
  };
  writeFileSync(join(outDir, "consensus-ranking.json"), `${JSON.stringify(report, null, 2)}\n`);
  console.log(JSON.stringify(report, null, 2));
}

if (import.meta.url === `file://${process.argv[1]}`) {
  await main();
}
