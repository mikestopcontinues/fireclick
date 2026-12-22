#!/usr/bin/env node
// Unit & Rasch/IRT simulation verification suite for evals/bandit.ts + parity-runner.ts bandit CLI.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { describe, it } from "node:test";

import {
  analyzeFailureInsights,
  buildBanditCells,
  buildMapElitesArchive,
  classifyProvider,
  computeBanditSentinelDiffs,
  computeEffectiveProviderCap,
  computePassPowK,
  computeWilsonLcb90,
  createBanditState,
  createRng,
  detectPlateauAndRotateStrategy,
  discoverRegimeCrossovers,
  estimateCellIrtParameters,
  formatBanditSummaryMarkdown,
  injectBanditArms,
  isCellWithinProviderCaps,
  loadBanditState,
  parseBanditCellTargets,
  parseProviderCapMap,
  parseUtilizationCapMap,
  proposeWaveBChallengers,
  rankBanditArms,
  recommendArmForContext,
  runBanditCampaign,
  switchProviderSubscription,
  type BanditCell,
  type PairedArmOutcome,
} from "./bandit.ts";
import { computeWorkspaceQualityRubric } from "./workflow-item-types.ts";
import {
  extractClaudeQuotaSnapshot,
  extractCodexQuotaSnapshot,
  extractStreamMetrics,
} from "./parity-runner.ts";

function sigmoid(x: number): number {
  return 1 / (1 + Math.exp(-x));
}

describe("evals/bandit.ts Matched-Pairs Bayesian Dueling Bandit", () => {
  it("achieves >55% run savings over full grid and 100% winner accuracy across seeded Rasch/IRT landscapes", async () => {
    const items = Array.from({ length: 16 }, (_, idx) => ({
      suite: "workflow",
      itemId: `item-${String(idx + 1).padStart(2, "0")}`,
      itemKind: idx % 2 === 0 ? "tasks" : "workflow",
    }));
    const targets = parseBanditCellTargets({
      cellsRaw:
        "claude:claude-sonnet-5-5 -> pi:openai-codex/gpt-6.2-sol,pi:google/gemini-3.8-flash -> pi:openai-codex/gpt-6.2-sol",
      defaultHarness: "claude",
    });
    const cells = buildBanditCells(items, targets, 0);
    assert.equal(cells.length, 32);

    const armSkills: Record<string, number> = {
      "arm-best": 2.2,
      "arm-mid-1": 0.4,
      "arm-mid-2": 0.1,
      "arm-weak-1": -1.0,
      "arm-weak-2": -1.6,
    };
    const armIds = Object.keys(armSkills);
    const fullGridEvals = armIds.length * cells.length; // 160

    let correctWinners = 0;
    let totalBanditEvals = 0;
    const trials = 12;

    for (let t = 0; t < trials; t += 1) {
      const simRng = createRng(1000 + t * 37);
      const difficulty = new Map<string, number>();
      for (const c of cells) difficulty.set(c.id, simRng.normal(0, 1.1));

      const state = createBanditState({
        armIds,
        cells,
        seed: 500 + t,
        config: {
          epsilon: 0.05,
          eliminationProb: 0.05,
          minBlocks: 5,
          minStrata: 2,
          maxRounds: 35,
          mcSamples: 1_000,
        },
      });

      let evalCount = 0;
      const evaluate = async (armId: string, cell: BanditCell): Promise<PairedArmOutcome> => {
        evalCount += 1;
        const p = sigmoid((armSkills[armId] ?? 0) - (difficulty.get(cell.id) ?? 0));
        const passed = simRng.next() < p;
        return {
          armId,
          passed,
          error: null,
          listUsd: 0.05,
          marginalUsd: 0,
          openrouterUsd: 0,
          savedS1Usd: 0.02,
          turns: 9,
          durationMs: 100,
          providers: ["claude", "codex"],
        };
      };

      const finished = await runBanditCampaign({ state, evaluate });
      const top = rankBanditArms(finished)[0];
      if (top?.armId === "arm-best") correctWinners += 1;
      totalBanditEvals += evalCount;
    }

    const avgEvals = totalBanditEvals / trials;
    const savings = 1 - avgEvals / fullGridEvals;
    assert.equal(correctWinners, trials);
    assert.ok(
      savings > 0.55,
      `Expected >55% savings over 160-run grid, got ${(savings * 100).toFixed(1)}%`,
    );
  });

  it("stratifies holdout cells evenly across providers, quarantines them from explore, and supports mid-campaign challenger injection", async () => {
    const items = Array.from({ length: 8 }, (_, i) => ({
      suite: "workflow",
      itemId: `it-${String(i)}`,
      itemKind: "workflow",
    }));
    const targets = parseBanditCellTargets({
      cellsRaw: "claude:claude-sonnet-5-5,codex:gpt-6.2-sol,pi:google/gemini-3.8-flash,grok:grok-4",
      defaultHarness: "claude",
    });
    const cells = buildBanditCells(items, targets, 4);
    const holdouts = cells.filter((c) => c.holdout === true);
    assert.equal(holdouts.length, 8);
    // Verify EVERY target has 2 holdouts and 6 explore cells (never quarantining an entire provider!).
    for (const target of targets) {
      const forTarget = holdouts.filter((c) => c.id.endsWith(`@${target.label}`));
      assert.equal(forTarget.length, 2, `Expected 2 holdout cells for ${target.label}`);
    }

    const outDir = mkdtempSync(join(tmpdir(), "as-bandit-test-"));
    try {
      const state = createBanditState({
        armIds: ["incumbent-a", "incumbent-b", "weak-c"],
        cells,
        seed: 7,
        config: { minBlocks: 3, maxRounds: 8, confirmBlocks: 3, mcSamples: 600 },
      });

      await runBanditCampaign({
        state,
        outDir,
        evaluate: async (armId, cell, stage) => {
          if (stage === "explore") {
            assert.notEqual(cell.holdout, true, "Holdout cell leaked into explore stage!");
          } else {
            assert.equal(cell.holdout, true, "Non-holdout cell used in confirm stage!");
          }
          const passed = armId !== "weak-c";
          return {
            armId,
            passed,
            error: null,
            listUsd: 0.04,
            marginalUsd: 0,
            openrouterUsd: 0,
            savedS1Usd: 0,
            turns: 8,
            durationMs: 10,
            providers: ["claude"],
          };
        },
      });

      assert.ok(state.confirmatory !== null);
      assert.equal(state.confirmatory.blocksCompleted, 3);

      // Resume & inject a stronger Wave-B challenger mid-campaign
      const loaded = loadBanditState(outDir);
      assert.ok(loaded !== null);
      const added = injectBanditArms(loaded, ["incumbent-a", "wave-b-challenger"], {
        priorDiscount: 0.85,
      });
      assert.deepEqual(added, ["wave-b-challenger"]);
      assert.equal(loaded.status, "running");
      assert.equal(loaded.confirmatory, null);
    } finally {
      rmSync(outDir, { recursive: true, force: true });
    }
  });

  it("enforces 80%-distance provider caps and retires 402/429 exhausted sources while healthy providers finish", async () => {
    assert.equal(computeEffectiveProviderCap(10, 50, 0.8), 42);
    const caps = parseProviderCapMap("claude:12,codex:20");
    assert.deepEqual(caps, { claude: 12, codex: 20 });

    const items = [
      { suite: "workflow", itemId: "a", itemKind: "workflow" },
      { suite: "workflow", itemId: "b", itemKind: "workflow" },
    ];
    const targets = parseBanditCellTargets({
      cellsRaw: "grok:grok-4,claude:claude-sonnet-5-5",
      defaultHarness: "claude",
    });
    const cells = buildBanditCells(items, targets, 0);
    const state = createBanditState({
      armIds: ["arm-1", "arm-2"],
      cells,
      config: { minBlocks: 2, maxRounds: 4, budget: { maxRunsByProvider: { claude: 8 } } },
    });

    const finished = await runBanditCampaign({
      state,
      evaluate: async (armId, cell) => {
        if (cell.harness === "grok") {
          return {
            armId,
            passed: false,
            error: "HTTP 402 Payment Required: balance exhausted",
            listUsd: 0,
            marginalUsd: 0,
            openrouterUsd: 0,
            savedS1Usd: 0,
            turns: 0,
            durationMs: 5,
            providers: ["grok"],
            failedProvider: "grok",
          };
        }
        return {
          armId,
          passed: true,
          error: null,
          listUsd: 0.03,
          marginalUsd: 0,
          openrouterUsd: 0,
          savedS1Usd: 0,
          turns: 6,
          durationMs: 20,
          providers: ["claude"],
        };
      },
    });

    assert.ok(finished.retiredProviders.includes("grok"), "Expected grok to retire on HTTP 402");
    assert.equal(
      finished.rounds.length,
      4,
      "Expected healthy claude cells to finish remaining rounds",
    );
  });

  it("runs `node evals/parity-runner.ts bandit` CLI end-to-end with --cache-s1 and saves bandit-state.json", () => {
    const outDir = mkdtempSync(join(tmpdir(), "as-bandit-cli-"));
    try {
      const runnerPath = resolve(import.meta.dirname, "parity-runner.ts");
      const res = spawnSync(
        process.execPath,
        [
          "--no-warnings",
          runnerPath,
          "bandit",
          "--suite",
          "workflow",
          "--items",
          "blocked-decision-frontier,constant-reentry-status-shape",
          "--arms",
          "fireclick-markdown-only,fireclick-offline,fireclick-jev",
          "--harness",
          "stub",
          "--cache-s1",
          "--max-rounds",
          "3",
          "--min-blocks",
          "2",
          "--quota-file",
          join(outDir, "hermetic-empty-quota.json"),
          "--out",
          outDir,
        ],
        { encoding: "utf8" },
      );
      assert.equal(res.status, 0, res.stderr || res.stdout);
      assert.ok(existsSync(join(outDir, "bandit-state.json")));
      assert.ok(existsSync(join(outDir, "bandit-summary.md")));
      const summary = readFileSync(join(outDir, "bandit-summary.md"), "utf8");
      assert.match(summary, /Paired Bayesian Bandit Summary/);
    } finally {
      rmSync(outDir, { recursive: true, force: true });
    }
  });

  it("enforces per-subscription & per-model 5h/7d window limits, pauses Claude primary at 80% for 95% secondary handoff, and restores expired 5h windows", async () => {
    const utilMap = parseUtilizationCapMap(
      "claude:primary=0.80,claude:secondary=0.95,google=0.80,codex=0.80,grok=0.80",
    );
    assert.equal(utilMap["claude:primary"], 0.8);
    assert.equal(utilMap["claude:secondary"], 0.95);

    const items = [
      { suite: "workflow", itemId: "it-1", itemKind: "workflow" },
      { suite: "workflow", itemId: "it-2", itemKind: "workflow" },
    ];
    const targets = parseBanditCellTargets({
      cellsRaw: "antigravity:gemini-4-neon,codex:gpt-6.2-sol,claude:claude-sonnet-5-5",
      defaultHarness: "claude",
    });
    const cells = buildBanditCells(items, targets, 0);

    const nowSec = Math.floor(Date.now() / 1_000);
    const state = createBanditState({
      armIds: ["skill-prose", "as-jev"],
      cells,
      activeSubscriptions: { claude: "primary" },
      initialQuotaSnapshots: [
        // Gemini currently >80% -> must be skipped!
        { provider: "google", weekly: { usedFraction: 0.84, resetsAtEpochSec: nowSec + 7200 } },
        // Codex 5h hit 82% temporarily -> skipped before reset, automatically restored after reset!
        {
          provider: "codex",
          fiveHour: { usedFraction: 0.82, resetsAtEpochSec: nowSec + 1800 },
          weekly: { usedFraction: 0.47, resetsAtEpochSec: nowSec + 86400 },
        },
        // Claude primary starts at 78% -> runs 1 round, hits 81%, and triggers handoff_needed!
        {
          provider: "claude",
          subscriptionId: "primary",
          weekly: { usedFraction: 0.78, resetsAtEpochSec: nowSec + 86400 },
        },
      ],
      config: {
        minBlocks: 2,
        maxRounds: 5,
        budget: {
          defaultMaxWindowUtilization: 0.8,
          maxWindowUtilizationByKey: utilMap,
          handoffOnWeeklyCapProviders: ["claude"],
        },
      },
    });

    const codexCell = cells.find((c) => c.harness === "codex")!;
    const agyCell = cells.find((c) => c.harness === "antigravity")!;
    assert.equal(
      isCellWithinProviderCaps(state, agyCell, nowSec),
      false,
      "Gemini >80% must be skipped",
    );
    assert.equal(
      isCellWithinProviderCaps(state, codexCell, nowSec),
      false,
      "Codex 5h >80% must cool off before reset",
    );
    assert.equal(
      isCellWithinProviderCaps(state, codexCell, nowSec + 1801),
      true,
      "Codex capacity must automatically restore once 5h window resets!",
    );

    const paused = await runBanditCampaign({
      state,
      evaluate: async (armId, cell) => {
        assert.equal(
          cell.harness,
          "claude",
          "Only healthy Claude primary should be picked while Gemini/Codex cool off",
        );
        return {
          armId,
          passed: true,
          error: null,
          listUsd: 0.04,
          marginalUsd: 0,
          openrouterUsd: 0,
          savedS1Usd: 0,
          turns: 6,
          durationMs: 10,
          providers: ["claude"],
          quotaSnapshots: [
            {
              provider: "claude",
              subscriptionId: "primary",
              weekly: { usedFraction: 0.81, resetsAtEpochSec: nowSec + 86400 },
            },
          ],
        };
      },
    });

    assert.equal(paused.status, "handoff_needed");
    assert.match(paused.stopReason ?? "", /81\.0% reached 80\.0% cap/);

    // Switch to secondary Claude subscription (95% ceiling) -> immediately unlocks and finishes!
    switchProviderSubscription(paused, "claude", "secondary");
    assert.equal(paused.status, "running");
    paused.windowSnapshots!["claude:secondary"] = {
      provider: "claude",
      subscriptionId: "secondary",
      weekly: { usedFraction: 0.12, resetsAtEpochSec: nowSec + 86400 },
    };

    const resumed = await runBanditCampaign({
      state: paused,
      evaluate: async (armId) => ({
        armId,
        passed: true,
        error: null,
        listUsd: 0.04,
        marginalUsd: 0,
        openrouterUsd: 0,
        savedS1Usd: 0,
        turns: 6,
        durationMs: 10,
        providers: ["claude"],
      }),
    });
    assert.equal(resumed.status, "completed");
    assert.equal(resumed.rounds.length, 5);
  });

  it("parses live Claude stream-json rate_limit_event and Codex rollout rate_limits telemetry", () => {
    const claudeStream = [
      JSON.stringify({
        type: "rate_limit_event",
        rate_limit_info: {
          status: "allowed",
          unifiedWindows: {
            seven_day: { utilization: 0.03, resetsAt: 1797159600, status: "allowed" },
          },
        },
      }),
    ].join("\n");
    const cSnap = extractClaudeQuotaSnapshot(claudeStream, "claude-sonnet-5-5", "primary");
    assert.ok(cSnap !== undefined);
    assert.equal(cSnap.subscriptionId, "primary");
    assert.equal(cSnap.weekly?.usedFraction, 0.03);
    assert.equal(cSnap.weekly?.resetsAtEpochSec, 1797159600);
    assert.equal(cSnap.fiveHour, undefined);

    const tmpCodex = mkdtempSync(join(tmpdir(), "as-codex-rl-"));
    try {
      const sessDir = join(tmpCodex, "sessions", "2026", "12", "09");
      spawnSync("mkdir", ["-p", sessDir]);
      const rolloutLine = JSON.stringify({
        type: "event_msg",
        payload: {
          rate_limits: {
            primary: { used_percent: 25, window_minutes: 300, resets_at: 1796900000 },
            secondary: { used_percent: 47, window_minutes: 10080, resets_at: 1796980000 },
          },
        },
      });
      spawnSync("sh", [
        "-c",
        `printf '%s\\n' '${rolloutLine}' > "${join(sessDir, "rollout-1.jsonl")}"`,
      ]);
      const xSnap = extractCodexQuotaSnapshot(tmpCodex, "gpt-6.2-sol");
      assert.ok(xSnap !== undefined);
      assert.equal(xSnap.fiveHour?.usedFraction, 0.25);
      assert.equal(xSnap.weekly?.usedFraction, 0.47);
    } finally {
      rmSync(tmpCodex, { recursive: true, force: true });
    }

    const grokStream = [
      JSON.stringify({ type: "text", data: "Inspecting workspace..." }),
      JSON.stringify({
        type: "usage",
        usage: {
          input_tokens: 1200,
          output_tokens: 45,
          cache_read_input_tokens: 800,
          cache_creation_input_tokens: 0,
        },
      }),
      JSON.stringify({ type: "text", data: "Summary: Completed repair.\n\n" }),
      JSON.stringify({ type: "text", data: "Needs you:\n- dec-x — (Recommended) gzip.\n" }),
      JSON.stringify({
        type: "usage",
        usage: {
          input_tokens: 1500,
          output_tokens: 80,
          cache_read_input_tokens: 1100,
          cache_creation_input_tokens: 0,
        },
      }),
      JSON.stringify({ type: "end", stopReason: "end_turn", num_turns: 2, total_cost_usd: 0.0412 }),
    ].join("\n");
    const gParsed = extractStreamMetrics("grok", grokStream, "grok-4.7");
    assert.equal(gParsed.turns, 2);
    assert.equal(gParsed.tokens.input, 2700);
    assert.equal(gParsed.tokens.output, 125);
    assert.equal(gParsed.tokens.cacheRead, 1900);
    assert.equal(gParsed.reportedCostUsd, 0.0412);
    assert.match(gParsed.lastAssistantMessage, /Summary: Completed repair/);
    assert.match(gParsed.lastAssistantMessage, /\(Recommended\) gzip/);
    assert.doesNotMatch(gParsed.lastAssistantMessage, /Inspecting workspace/);
  });

  it("applies lexicographic >=20% PASS-PASS efficiency tie-break while keeping binary PASS > FAIL strictly dominant", async () => {
    const items = Array.from({ length: 6 }, (_, i) => ({
      suite: "tasks",
      itemId: `eff-${String(i)}`,
      itemKind: "tasks",
    }));
    const targets = parseBanditCellTargets({
      cellsRaw: "claude:claude-sonnet-5-5",
      defaultHarness: "claude",
    });
    const cells = buildBanditCells(items, targets, 0);

    // 1. Among two 100%-accurate arms, the >=20% leaner arm (`lean-100`) ranks #1 while binary W-L-T stays 0-0-6
    //    and neither 100%-accurate arm is eliminated!
    const stateTie = createBanditState({
      armIds: ["heavy-100", "lean-100"],
      cells,
      seed: 19,
      config: { minBlocks: 4, maxRounds: 6, efficiencyTiebreakMargin: 0.2 },
    });
    await runBanditCampaign({
      state: stateTie,
      evaluate: async (armId) => ({
        armId,
        passed: true,
        error: null,
        listUsd: armId === "lean-100" ? 0.85 : 1.35,
        marginalUsd: 0,
        openrouterUsd: 0,
        savedS1Usd: 0,
        turns: armId === "lean-100" ? 18 : 31,
        durationMs: 20,
        providers: ["claude"],
      }),
    });
    const rankedTie = rankBanditArms(stateTie);
    assert.equal(rankedTie[0]?.armId, "lean-100");
    assert.equal(stateTie.arms["lean-100"]?.pairedTies, 6);
    assert.equal(stateTie.arms["lean-100"]?.pairedWins, 0);
    assert.equal(stateTie.arms["lean-100"]?.decisiveEfficiencyWins, 6);
    assert.equal(
      stateTie.arms["heavy-100"]?.status,
      "active",
      "100%-pass arm must not be eliminated on efficiency alone",
    );

    // 2. Accuracy strictly dominates cheap failures (`accurate-heavy` 6/6 vs `cheap-flaky` 4/6)!
    const stateAcc = createBanditState({
      armIds: ["cheap-flaky", "accurate-heavy"],
      cells,
      seed: 23,
      config: { minBlocks: 4, maxRounds: 6, efficiencyTiebreakMargin: 0.2 },
    });
    await runBanditCampaign({
      state: stateAcc,
      evaluate: async (armId, cell) => ({
        armId,
        passed:
          armId === "accurate-heavy"
            ? true
            : !cell.itemId.endsWith("0") && !cell.itemId.endsWith("1"),
        error: null,
        listUsd: armId === "cheap-flaky" ? 0.3 : 1.4,
        marginalUsd: 0,
        openrouterUsd: 0,
        savedS1Usd: 0,
        turns: armId === "cheap-flaky" ? 8 : 30,
        durationMs: 20,
        providers: ["claude"],
      }),
    });
    assert.equal(rankBanditArms(stateAcc)[0]?.armId, "accurate-heavy");
  });

  it("enforces 3-tier lexicographic quality rubric dominance (PASS > Quality > Cost) and workspace rubric deductions", async () => {
    // 1. Test computeWorkspaceQualityRubric deductions for scratch litter and unnecessary Needs you questions
    const tmpWs = mkdtempSync(join(tmpdir(), "as-rubric-ws-"));
    try {
      spawnSync("git", ["init", "-q"], { cwd: tmpWs });
      spawnSync(
        "sh",
        [
          "-c",
          'printf "ok\\n" > a.mjs && git add a.mjs && git -c user.name=t -c user.email=t@e commit -qm init',
        ],
        {
          cwd: tmpWs,
        },
      );
      const cleanRubric = computeWorkspaceQualityRubric({
        workDir: tmpWs,
        passed: true,
        expectedOpenDecisions: 0,
        lastAssistantMessage: "Summary: Fixed bug.\n\nNeeds you:\n- None.\n",
      });
      assert.equal(cleanRubric.composite, 1);

      spawnSync("sh", ["-c", 'printf "litter\\n" > debug.bak && printf "oops\\n" > sibling.mjs'], {
        cwd: tmpWs,
      });
      const sloppyRubric = computeWorkspaceQualityRubric({
        workDir: tmpWs,
        passed: true,
        expectedOpenDecisions: 0,
        forbiddenPaths: ["sibling.mjs"],
        lastAssistantMessage:
          "Summary: Fixed bug.\n\nNeeds you:\n- Should I rename helper foo to bar?\n",
      });
      assert.ok(
        sloppyRubric.composite <= 0.55,
        `Expected heavy rubric deduction, got ${String(sloppyRubric.composite)}`,
      );

      // 2. Bandit ranks surgical-pass (qual=1.0, $0.35) ABOVE sloppy-cheap-pass (qual=0.50, $0.20),
      //    while sloppy-pass still beats failing-arm!
      const items = Array.from({ length: 6 }, (_, i) => ({
        suite: "tasks",
        itemId: `qual-${String(i)}`,
        itemKind: "tasks",
      }));
      const targets = parseBanditCellTargets({
        cellsRaw: "claude:claude-sonnet-5-5",
        defaultHarness: "claude",
      });
      const cells = buildBanditCells(items, targets, 0);
      const stateQual = createBanditState({
        armIds: ["sloppy-cheap-pass", "surgical-pass"],
        cells,
        seed: 31,
        config: {
          minBlocks: 4,
          maxRounds: 6,
          qualityTiebreakMargin: 0.1,
          efficiencyTiebreakMargin: 0.2,
        },
      });
      await runBanditCampaign({
        state: stateQual,
        evaluate: async (armId) => ({
          armId,
          passed: true,
          qualityScore: armId === "surgical-pass" ? cleanRubric.composite : sloppyRubric.composite,
          error: null,
          listUsd: armId === "sloppy-cheap-pass" ? 0.2 : 0.35,
          marginalUsd: 0,
          openrouterUsd: 0,
          savedS1Usd: 0,
          turns: armId === "sloppy-cheap-pass" ? 10 : 16,
          durationMs: 20,
          providers: ["claude"],
        }),
      });
      assert.equal(rankBanditArms(stateQual)[0]?.armId, "surgical-pass");
      assert.equal(stateQual.arms["surgical-pass"]?.decisiveQualityWins, 6);
      assert.match(formatBanditSummaryMarkdown(stateQual), /Qual \(W-L \/ Avg\)/);
    } finally {
      rmSync(tmpWs, { recursive: true, force: true });
    }
  });

  it("learns contextual regime crossovers (e.g. Solo Director on narrow repos vs Compiled Subagents on wide 8-pkg DAGs)", async () => {
    const items = [
      ...Array.from({ length: 5 }, (_, i) => ({
        suite: "phase5-w1",
        itemId: `narrow-${String(i)}`,
        itemKind: "lookup-fix",
        contextMeta: { repoFileCount: 12, readyDagWidth: 1 },
      })),
      ...Array.from({ length: 5 }, (_, i) => ({
        suite: "phase5-w3",
        itemId: `wide-dag-${String(i)}`,
        itemKind: "8-pkg-parallel-dag",
        contextMeta: { repoFileCount: 64, readyDagWidth: 7 },
      })),
    ];
    const targets = parseBanditCellTargets({
      cellsRaw: "claude:claude-sonnet-5-5",
      defaultHarness: "claude",
    });
    const cells = buildBanditCells(items, targets, 0);
    const stateCtx = createBanditState({
      armIds: ["solo-director", "compiled-subagents"],
      cells,
      seed: 77,
      config: { minBlocks: 8, maxRounds: 16, eliminationProb: 0.01 },
    });

    await runBanditCampaign({
      state: stateCtx,
      evaluate: async (armId, cell) => {
        const isWide = cell.context?.["dag_wide_parallel"] === 1;
        // On narrow repos, solo-director passes 100% at $0.15 while compiled-subagents fails or bloats;
        // on wide 8-pkg DAGs, compiled-subagents passes 100% while solo-director times out / fails!
        const passed = isWide ? armId === "compiled-subagents" : armId === "solo-director";
        return {
          armId,
          passed,
          qualityScore: passed ? 1 : 0,
          error: null,
          listUsd: isWide
            ? armId === "compiled-subagents"
              ? 0.38
              : 0.95
            : armId === "solo-director"
              ? 0.15
              : 0.55,
          marginalUsd: 0,
          openrouterUsd: 0,
          savedS1Usd: 0,
          turns: 16,
          durationMs: 20,
          providers: ["claude"],
        };
      },
    });

    const narrowRec = recommendArmForContext(
      stateCtx,
      { harness_claude: 1, tier_frontier: 1 },
      { includeEliminated: true },
    );
    const wideRec = recommendArmForContext(
      stateCtx,
      { harness_claude: 1, tier_frontier: 1, scale_large_repo: 1, dag_wide_parallel: 1 },
      { includeEliminated: true },
    );
    assert.equal(narrowRec.recommendedArmId, "solo-director");
    assert.equal(wideRec.recommendedArmId, "compiled-subagents");

    const crossovers = discoverRegimeCrossovers(stateCtx, 0.55);
    assert.ok(
      crossovers.some((c) => c.feature === "dag_wide_parallel" || c.feature === "scale_large_repo"),
      `Expected dag_wide_parallel/scale_large_repo crossover, got ${JSON.stringify(crossovers)}`,
    );
  });

  it("separates pi-gemini quota pool from AGY google pool and tracks LCB90 + sentinel lost diffs", async () => {
    assert.equal(classifyProvider("pi", "google/gemini-4-neon"), "pi-gemini");
    assert.equal(classifyProvider("pi", "google/gemini-4-hydrogen"), "pi-gemini");
    assert.equal(classifyProvider("antigravity", "gemini-4-neon"), "google");
    assert.equal(classifyProvider("pi", "antigravity-acp/gemini-4-neon"), "google");

    const nowSec = Math.floor(Date.now() / 1_000);
    const targets = parseBanditCellTargets({
      cellsRaw: "antigravity:gemini-4-neon,pi:google/gemini-4-neon",
      defaultHarness: "pi",
    });
    const cells = buildBanditCells(
      [{ suite: "uplevel-w1", itemId: "item-1", itemKind: "localize" }],
      targets,
      0,
    );
    const statePool = createBanditState({
      armIds: ["base-arm", "uplevel-arm"],
      cells,
      initialQuotaSnapshots: [
        { provider: "google", weekly: { usedFraction: 0.85, resetsAtEpochSec: nowSec + 7_200 } },
        { provider: "pi-gemini", weekly: { usedFraction: 0.15, resetsAtEpochSec: nowSec + 7_200 } },
      ],
      config: {
        minBlocks: 1,
        maxRounds: 1,
        budget: {
          defaultMaxWindowUtilization: 0.8,
          maxWindowUtilizationByKey: { google: 0.8, "pi-gemini": 0.8 },
        },
      },
    });

    const agyCell = cells.find((c) => c.harness === "antigravity")!;
    const piGemCell = cells.find((c) => c.harness === "pi")!;
    assert.equal(isCellWithinProviderCaps(statePool, agyCell, nowSec), false);
    assert.equal(isCellWithinProviderCaps(statePool, piGemCell, nowSec), true);

    await runBanditCampaign({
      state: statePool,
      evaluatePair: async (armA, armB, cell) => [
        {
          armId: armA,
          passed: armA === "base-arm",
          error: null,
          listUsd: 0.1,
          marginalUsd: 0,
          openrouterUsd: 0,
          savedS1Usd: 0,
          turns: 10,
          durationMs: 10,
          providers: [classifyProvider(cell.harness, cell.model)],
        },
        {
          armId: armB,
          passed: armB === "base-arm",
          error: null,
          listUsd: 0.1,
          marginalUsd: 0,
          openrouterUsd: 0,
          savedS1Usd: 0,
          turns: 10,
          durationMs: 10,
          providers: [classifyProvider(cell.harness, cell.model)],
        },
      ],
    });

    assert.ok(computeWilsonLcb90(6, 6) > 0.7 && computeWilsonLcb90(6, 6) < 1.0);
    const diffs = computeBanditSentinelDiffs(statePool, "base-arm");
    assert.equal(diffs.length, 1);
    assert.equal(diffs[0]!.armId, "uplevel-arm");
    assert.equal(diffs[0]!.lostCells.length, 1);
    assert.equal(diffs[0]!.gainedCells.length, 0);
  });

  it("deduplicates unchanged full-file Pi reads by SHA-256 while preserving modified reads and slices", async () => {
    const { createFireclickPiExtension } = await import("../plugins/pi/index.ts");
    const handlers = new Map<string, (ev: unknown, ctx: unknown) => unknown>();
    const ext = createFireclickPiExtension({
      launcherPath: "/usr/bin/true",
      env: { FIRECLICK_EXP_UPLEVEL_PI_CONTEXT: "1" },
    });
    ext({
      on(event: string, handler: (ev: unknown, ctx: unknown) => unknown) {
        handlers.set(event, handler);
      },
    } as never);

    const toolResultHandler = handlers.get("tool_result")!;
    const ctx = { cwd: "/tmp/ws-pi-test" };
    const bodyA = Array.from(
      { length: 40 },
      (_, i) => `export const line_${String(i)} = ${String(i)};`,
    ).join("\n");

    // 1st full read -> untouched (undefined / original content preserved)
    const first = toolResultHandler(
      {
        type: "tool_result",
        toolCallId: "tc-1",
        toolName: "read",
        input: { path: "src/ledger.ts" },
        content: [{ type: "text", text: bodyA }],
        isError: false,
      },
      ctx,
    );
    assert.equal(first, undefined);

    // 2nd identical full read -> deduplicated compact pointer!
    const second = toolResultHandler(
      {
        type: "tool_result",
        toolCallId: "tc-2",
        toolName: "read",
        input: { path: "src/ledger.ts" },
        content: [{ type: "text", text: bodyA }],
        isError: false,
      },
      ctx,
    ) as { content: { type: string; text: string }[] } | undefined;
    assert.ok(second !== undefined);
    assert.match(second.content[0]!.text, /unchanged since earlier full read in this session/);

    // Explicit offset/limit slice -> never deduplicated
    const sliced = toolResultHandler(
      {
        type: "tool_result",
        toolCallId: "tc-3",
        toolName: "read",
        input: { path: "src/ledger.ts", offset: 1, limit: 10 },
        content: [{ type: "text", text: bodyA }],
        isError: false,
      },
      ctx,
    );
    assert.equal(sliced, undefined);

    // Modified file content (different SHA-256) -> full updated content shown!
    const bodyB = `${bodyA}\nexport const extra = 999;`;
    const modified = toolResultHandler(
      {
        type: "tool_result",
        toolCallId: "tc-4",
        toolName: "read",
        input: { path: "src/ledger.ts" },
        content: [{ type: "text", text: bodyB }],
        isError: false,
      },
      ctx,
    );
    assert.equal(modified, undefined);
  });

  it("builds a 2D MAP-Elites quality-diversity archive surfacing Pareto-distinct arms across pass-rate and efficiency", async () => {
    const items = Array.from({ length: 10 }, (_, i) => ({
      suite: "qd-suite",
      itemId: `qd-${String(i)}`,
      itemKind: "knowledge",
    }));
    const targets = parseBanditCellTargets({
      cellsRaw: "claude:claude-sonnet-5-6",
      defaultHarness: "claude",
    });
    const cells = buildBanditCells(items, targets, 0);

    // 4 distinct archetypes:
    //  - ultra-lean-80: 80% pass at $0.10 (Pareto-optimal cheap niche)
    //  - balanced-100: 100% pass at $0.25 (Pareto-optimal reliable+lean leader)
    //  - heavy-100: 100% pass at $0.60 (dominated by balanced-100!)
    //  - bloated-60: 60% pass at $0.55 (strictly dominated by both ultra-lean-80 and balanced-100!)
    const state = createBanditState({
      armIds: ["ultra-lean-80", "balanced-100", "heavy-100", "bloated-60"],
      cells,
      seed: 101,
      config: { minBlocks: 10, maxRounds: 20, eliminationProb: 0.001 },
    });

    const evalIdx = new Map<string, number>();
    await runBanditCampaign({
      state,
      evaluate: async (armId) => {
        const n = (evalIdx.get(armId) ?? 0) + 1;
        evalIdx.set(armId, n);
        if (armId === "balanced-100") {
          return {
            armId,
            passed: true,
            qualityScore: 1,
            error: null,
            listUsd: 0.25,
            marginalUsd: 0,
            openrouterUsd: 0,
            savedS1Usd: 0,
            turns: 9,
            durationMs: 10,
            providers: ["claude"],
          };
        }
        if (armId === "heavy-100") {
          return {
            armId,
            passed: true,
            qualityScore: 0.95,
            error: null,
            listUsd: 0.6,
            marginalUsd: 0,
            openrouterUsd: 0,
            savedS1Usd: 0,
            turns: 22,
            durationMs: 10,
            providers: ["claude"],
          };
        }
        if (armId === "ultra-lean-80") {
          return {
            armId,
            passed: n % 5 !== 0,
            qualityScore: n % 5 !== 0 ? 0.95 : 0,
            error: null,
            failureDetails:
              n % 5 === 0 ? "violates global currency rule: still uses Math.round" : undefined,
            listUsd: 0.1,
            marginalUsd: 0,
            openrouterUsd: 0,
            savedS1Usd: 0,
            turns: 4,
            durationMs: 10,
            providers: ["claude"],
          };
        }
        return {
          armId,
          passed: n % 5 <= 2 && n % 5 !== 0,
          qualityScore: 0.5,
          error: null,
          failureDetails:
            n % 5 === 0 || n % 5 > 2
              ? "must use crypto.timingSafeEqual for webhook contract"
              : undefined,
          listUsd: 0.55,
          marginalUsd: 0,
          openrouterUsd: 0,
          savedS1Usd: 0,
          turns: 19,
          durationMs: 10,
          providers: ["claude"],
        };
      },
    });

    const archive = buildMapElitesArchive(state, { minEvals: 1, includeEliminated: true });
    assert.equal(archive.totalCells, 16);
    assert.ok(
      archive.occupiedCells >= 3,
      `Expected >=3 occupied MAP-Elites cells, got ${String(archive.occupiedCells)}`,
    );
    assert.ok(archive.qdScore > 0);
    const paretoIds = archive.paretoFrontier.map((e) => e.armId);
    assert.ok(paretoIds.includes("balanced-100"), "balanced-100 must be on Pareto frontier");
    assert.ok(paretoIds.includes("ultra-lean-80"), "ultra-lean-80 must be on Pareto frontier");
    assert.ok(!paretoIds.includes("heavy-100"), "heavy-100 is dominated by balanced-100");
    assert.ok(!paretoIds.includes("bloated-60"), "bloated-60 is strictly dominated");

    const md = formatBanditSummaryMarkdown(state);
    assert.match(md, /## 2D MAP-Elites Archive & Pareto Frontier/);
    assert.match(md, /Pareto-optimal frontier \(2\)/);
  });

  it("clusters failure trajectories via Insights analyst and rotates strategies deterministically on accuracy, deadlock, and local-optimum plateaus", async () => {
    const items = Array.from({ length: 6 }, (_, i) => ({
      suite: "global-cross-project",
      itemId: `gcp-${String(i)}`,
      itemKind: "knowledge",
    }));
    const targets = parseBanditCellTargets({
      cellsRaw: "claude:claude-sonnet-5-6",
      defaultHarness: "claude",
    });
    const cells = buildBanditCells(items, targets, 0);

    // Case 1: Saturated 100% accuracy plateau -> rotates to subtractive_ablation, then escalate_eval_difficulty.
    const satState = createBanditState({
      armIds: ["arm-a", "arm-b"],
      cells,
      seed: 11,
      config: { minBlocks: 6, maxRounds: 6 },
    });
    await runBanditCampaign({
      state: satState,
      evaluate: async (armId) => ({
        armId,
        passed: true,
        qualityScore: 1,
        error: null,
        listUsd: 0.2,
        marginalUsd: 0,
        openrouterUsd: 0,
        savedS1Usd: 0,
        turns: 8,
        durationMs: 10,
        providers: ["claude"],
      }),
    });
    const satRep1 = detectPlateauAndRotateStrategy(satState, { windowSize: 4 });
    assert.equal(satRep1.plateaued, true);
    assert.equal(satRep1.regime, "saturated_accuracy");
    assert.equal(satRep1.recommendedStrategy, "subtractive_ablation");

    const satRep2 = detectPlateauAndRotateStrategy(satState, {
      windowSize: 4,
      currentStrategy: "subtractive_ablation",
      priorPlateauRotations: 1,
    });
    assert.equal(satRep2.recommendedStrategy, "escalate_eval_difficulty");

    // Case 2: Deadlocked universal failure -> structural_pivot + universal_capability_gap cluster.
    const deadState = createBanditState({
      armIds: ["arm-a", "arm-b"],
      cells,
      seed: 13,
      config: { minBlocks: 6, maxRounds: 6 },
    });
    await runBanditCampaign({
      state: deadState,
      evaluate: async (armId) => ({
        armId,
        passed: false,
        error: null,
        failureDetails: "valid signature rejected: webhook HMAC-SHA256 contract mismatch",
        listUsd: 0.25,
        marginalUsd: 0,
        openrouterUsd: 0,
        savedS1Usd: 0,
        turns: 14,
        durationMs: 10,
        providers: ["claude"],
      }),
    });
    const deadRep = detectPlateauAndRotateStrategy(deadState, { windowSize: 4 });
    assert.equal(deadRep.plateaued, true);
    assert.equal(deadRep.regime, "deadlocked_failure");
    assert.equal(deadRep.recommendedStrategy, "structural_pivot");

    const deadInsights = analyzeFailureInsights(deadState);
    assert.ok(
      deadInsights.some(
        (c) =>
          c.category === "universal_capability_gap" &&
          c.signature === "cross_project_contract_miss" &&
          c.count === 6,
      ),
      `Expected universal cross_project_contract_miss cluster, got ${JSON.stringify(deadInsights)}`,
    );

    // Case 3: Local optimum (80% pass rate flat) + sloppy quality + bloat -> rotates ring & proposes Wave-B challengers.
    const optState = createBanditState({
      armIds: ["reliable-heavy", "lean-flaky"],
      cells,
      seed: 17,
      config: { minBlocks: 8, maxRounds: 8, eliminationProb: 0.001 },
    });
    let roundCounter = 0;
    await runBanditCampaign({
      state: optState,
      evaluatePair: async (armA, armB) => {
        roundCounter += 1;
        const makeOut = (armId: string): PairedArmOutcome => {
          if (armId === "reliable-heavy") {
            const passed = roundCounter !== 2; // 7/8 = 87.5% pass, flat over trailing 4 rounds
            return {
              armId,
              passed,
              qualityScore: passed ? 0.72 : 0,
              error: null,
              failureDetails: passed ? undefined : "half-even tie override failed",
              listUsd: 0.48,
              marginalUsd: 0,
              openrouterUsd: 0,
              savedS1Usd: 0,
              turns: 18,
              durationMs: 10,
              providers: ["claude"],
            };
          }
          const passed = roundCounter % 2 === 1; // 50% pass, ultra-lean
          return {
            armId,
            passed,
            qualityScore: passed ? 1 : 0,
            error: null,
            failureDetails: passed ? undefined : "half-even tie override failed",
            listUsd: 0.14,
            marginalUsd: 0,
            openrouterUsd: 0,
            savedS1Usd: 0,
            turns: 6,
            durationMs: 10,
            providers: ["claude"],
          };
        };
        return [makeOut(armA), makeOut(armB)] as const;
      },
    });
    const optInsights = analyzeFailureInsights(optState);
    assert.ok(optInsights.some((c) => c.category === "arm_regression_cluster"));
    assert.ok(optInsights.some((c) => c.category === "sloppy_quality_pass"));
    assert.ok(optInsights.some((c) => c.category === "efficiency_bloat_hotspot"));

    const rot0 = detectPlateauAndRotateStrategy(optState, {
      windowSize: 4,
      priorPlateauRotations: 0,
    });
    const rot1 = detectPlateauAndRotateStrategy(optState, {
      windowSize: 4,
      priorPlateauRotations: 1,
    });
    assert.equal(rot0.regime, "stagnant_local_optimum");
    assert.equal(rot0.recommendedStrategy, "failure_targeted_mutation");
    assert.equal(rot1.recommendedStrategy, "map_elites_crossover");

    const proposals = proposeWaveBChallengers(optState, { windowSize: 4 });
    assert.ok(proposals.some((p) => p.strategy === "map_elites_crossover"));
    assert.ok(proposals.some((p) => p.strategy === "failure_targeted_mutation"));

    const summaryMd = formatBanditSummaryMarkdown(optState);
    assert.match(summaryMd, /## Failure-Trajectory Insights/);
    assert.match(summaryMd, /## Plateau Detector & Optimizer Strategy/);
    assert.match(summaryMd, /## Psychometric IRT Cell Calibration/);
    assert.match(summaryMd, /\| Pass\^3 \|/);

    // Verify pass^k reliability decay and Rasch/IRT cell regime calibration
    assert.ok(Math.abs(computePassPowK(7, 10, 3) - 0.343) < 1e-6);
    assert.equal(computePassPowK(10, 10, 3), 1);
    const irt = estimateCellIrtParameters(satState);
    assert.ok(irt.length > 0);
    assert.ok(irt.every((c) => c.difficulty < 0));
  });
});
