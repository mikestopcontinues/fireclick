import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  STANDARD_PLACEHOLDERS,
  aggregateWeightedVotes,
  buildCurrentCapabilitiesSnapshot,
  buildStage1CleanRoomAbstractionPrompt,
  buildStage2Top10DecisionPrompt,
  parseStage2BallotJson,
  parseStage2ProposalsJson,
  verifyCleanRoomRepresentation,
  type CliVoteBallot,
} from "./work-plugin-distill.ts";

describe("evals/work-plugin-distill.ts clean-room abstraction & weighted consensus pipeline", () => {
  it("builds Stage-1 placeholder sanitization and Stage-2 context-reset prompts cleanly", () => {
    const p1 = buildStage1CleanRoomAbstractionPrompt({
      pluginFileTreeSummary: "- <PLUGIN_ROOT>/skills/workflow/SKILL.md",
      bundledFilesContent: "=== FILE: <PLUGIN_ROOT>/skills/workflow/SKILL.md ===\nSample workflow",
    });
    for (const ph of STANDARD_PLACEHOLDERS) {
      assert.ok(p1.includes(ph), `Stage-1 prompt must document placeholder ${ph}`);
    }

    const snap = buildCurrentCapabilitiesSnapshot(["Code Mode SAVEPOINT rollback"]);
    assert.ok(snap.includes("Code Mode SAVEPOINT rollback"));

    const p2 = buildStage2Top10DecisionPrompt({
      iteration: 2,
      cleanRoomRepresentations: [
        { sourceCli: "claude", markdown: "## 1. Clean Mechanism\nUses <INTERNAL_CI_PIPELINE>" },
      ],
      currentCapabilitiesSnapshot: snap,
      excludedSlugs: ["already-built-idea"],
    });
    assert.ok(p2.includes("Iteration 2"));
    assert.ok(p2.includes("already-built-idea"));
    assert.ok(p2.includes("<INTERNAL_CI_PIPELINE>"));
  });

  it("detects and scrubs forbidden terms, home paths, emails, and internal corp URLs", () => {
    const syntheticHomePath = ["", "Users", "alice"].join("/");
    const dirty = `Syncs ${syntheticHomePath}/secret-repo with https://phab.internal/D12345 for ProjectHyperion owned by dev@corp.example.com.`;
    const audit = verifyCleanRoomRepresentation(dirty, ["ProjectHyperion"]);
    assert.equal(audit.clean, false);
    assert.ok(audit.violations.includes("hardcoded_home_path"));
    assert.ok(audit.violations.includes("email_address"));
    assert.ok(audit.violations.includes("internal_corp_url"));
    assert.ok(audit.violations.includes("forbidden_term:projecthyperion"));
    assert.ok(!audit.scrubbedText.includes(syntheticHomePath));
    assert.ok(!audit.scrubbedText.includes("ProjectHyperion"));
    assert.ok(!audit.scrubbedText.includes("dev@corp.example.com"));

    // Positive control: clean placeholder text passes with zero violations.
    const cleanAudit = verifyCleanRoomRepresentation(
      "Validates <INTERNAL_CODE_REVIEW_TOOL> diffs via <INTERNAL_CI_PIPELINE> before closing tasks in <ORG_NAME>.",
      ["ProjectHyperion"],
    );
    assert.equal(cleanAudit.clean, true);
    assert.deepEqual(cleanAudit.violations, []);
  });

  it("clusters cross-CLI Top-10 ballots, applies weighted Borda + convergence scoring, and selects top 20%", () => {
    const uniqueDomains: Record<string, readonly string[]> = {
      claude: [
        "canary-rollout-gate",
        "ast-rename-propagator",
        "schema-backcompat-linter",
        "dead-code-pruner",
        "flamegraph-hotspot-tagger",
        "migration-dryrun-sandbox",
        "api-contract-fuzzer",
        "doc-link-integrity-scan",
      ],
      codex: [
        "quarantine-flaky-runner",
        "worktree-gc-reaper",
        "sql-explain-plan-guard",
        "secret-entropy-precommit",
        "bundle-size-budget-check",
        "dep-license-spdx-audit",
        "snapshot-diff-summarizer",
        "error-taxonomy-mapper",
      ],
      grok: [
        "tail-latency-p99-probe",
        "memory-rss-watermark-check",
        "retry-storm-circuit-breaker",
        "clock-skew-sim-harness",
        "chaos-fault-injector",
        "locale-utf8-boundary-gen",
        "lock-order-cycle-detector",
        "structured-log-redactor",
      ],
    };

    const makeIdeas = (prefix: "claude" | "codex" | "grok"): CliVoteBallot["proposals"] => {
      const items: Array<CliVoteBallot["proposals"][number]> = [
        {
          rank: 1,
          slug: "hypothesis-ledger-falsification",
          title: "Explicit Hypothesis Falsification Ledger",
          layer: "knowledge" as const,
          problemSolved:
            "Prevents agents from circling back to disproven root-cause hypotheses across sessions",
          cleanRoomMechanism: "Structured falsified-hypothesis record linked to L2 counterexample",
          impactScore: 10,
          complexityScore: 2,
        },
        {
          rank: 2,
          slug: "blast-radius-test-selector",
          title: "Dependency Blast-Radius Test Selector",
          layer: "workflow" as const,
          problemSolved: "Runs minimal affected verification commands before full suite",
          cleanRoomMechanism: "Anchor-to-test mapping on task verify_cmd",
          impactScore: 9,
          complexityScore: 2,
        },
      ];
      uniqueDomains[prefix]!.forEach((slug, idx) => {
        items.push({
          rank: idx + 3,
          slug,
          title: slug.replaceAll("-", " "),
          layer: "tasks" as const,
          problemSolved: `Addresses ${slug.replaceAll("-", " ")}`,
          cleanRoomMechanism: `Implements ${slug}`,
          impactScore: 5,
          complexityScore: 4,
        });
      });
      return items;
    };

    const ballots: CliVoteBallot[] = [
      { cli: "claude", model: "claude-opus-4-6", weight: 1.15, proposals: makeIdeas("claude") },
      { cli: "codex", model: "gpt-6.2-sol", weight: 1.15, proposals: makeIdeas("codex") },
      { cli: "grok", model: "grok-4.7", weight: 1.0, proposals: makeIdeas("grok") },
    ];

    const ranked = aggregateWeightedVotes(ballots, 0.2);
    // 2 shared ideas + 3 * 8 = 24 unique ideas => 26 total clusters; top 20% = ceil(5.2) = 6 selected.
    assert.equal(ranked.length, 26);
    const selected = ranked.filter((r) => r.selectedTop20Pct);
    assert.equal(selected.length, 6);
    assert.equal(ranked[0]!.canonicalSlug, "hypothesis-ledger-falsification");
    assert.deepEqual(ranked[0]!.voterClis, ["claude", "codex", "grok"]);
    assert.equal(ranked[1]!.canonicalSlug, "blast-radius-test-selector");
    assert.ok(ranked[0]!.weightedScore > ranked[1]!.weightedScore);

    // Also verify fenced JSON parser resilience, subtractive kind preservation, and convergence signal.
    const parsed = parseStage2ProposalsJson(
      "```json\n" +
        JSON.stringify({
          converged: false,
          proposals: [
            { ...ballots[0]!.proposals[0]!, kind: "subtractive" },
            ballots[0]!.proposals[1]!,
          ],
        }) +
        "\n```",
    );
    assert.equal(parsed.length, 2);
    assert.equal(parsed[0]!.slug, "hypothesis-ledger-falsification");
    assert.equal(parsed[0]!.kind, "subtractive");
    assert.equal(parsed[1]!.kind, "additive");

    const convergedBallot = parseStage2BallotJson(
      JSON.stringify({
        converged: true,
        convergenceReason:
          "All remaining high-leverage mechanisms are already promoted or empirically refuted.",
        proposals: [],
      }),
    );
    assert.equal(convergedBallot.converged, true);
    assert.equal(convergedBallot.proposals.length, 0);
    assert.ok(convergedBallot.convergenceReason?.includes("already promoted"));
  });
});
