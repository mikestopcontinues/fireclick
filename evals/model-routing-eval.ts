#!/usr/bin/env node
// Tier-0 live evaluation suite for System-1 prompt-driven model routing (`fireclick models route --prompt`).
// Verifies accuracy across all 4 active bands (`band0-apex`, `band1-workhorse`, `band2-scout`, `band3-micro`)
// and cross-family independence triggers in <5 seconds (<$0.001 total).
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";

export interface PromptRouteEvalCase {
  readonly id: string;
  readonly prompt: string;
  readonly expectedBands: readonly string[];
  readonly expectedFamilyMode?: "in-family" | "cross-family-alt";
  readonly expectedAxis?: "coding" | "general" | "autonomy" | "writing";
}

export const PROMPT_ROUTE_EVAL_CASES: readonly PromptRouteEvalCase[] = [
  // Band 0 Apex (frontier concurrency, security audit, novel architecture, overnight autonomy)
  {
    id: "apex-wal-concurrency-race",
    prompt:
      "Debug an intermittent SQLite WAL checkpoint race condition across three concurrent Tokio worktrees where transactions intermittently drop committed lease epochs under SIGKILL.",
    expectedBands: ["band0-apex"],
    expectedAxis: "coding",
  },
  {
    id: "apex-security-audit-alt",
    prompt:
      "Perform an adversarial security audit and red-team critique of our OAuth 2.1 PKCE token exchange, redirect allowlist, and JWT signature validation before production launch.",
    expectedBands: ["band0-apex"],
    expectedFamilyMode: "cross-family-alt",
  },
  {
    id: "apex-architecture-rfc",
    prompt:
      "Design the formal consensus protocol and crash-recovery state machine for multi-region replicated SQLite journals with strict linearizability invariants.",
    expectedBands: ["band0-apex"],
  },
  {
    id: "apex-stuck-loop-critique",
    prompt:
      "We have failed three times to fix this memory leak in our custom async executor; do a fresh-context independent code review and challenge our root-cause assumptions.",
    expectedBands: ["band0-apex"],
    expectedFamilyMode: "cross-family-alt",
  },

  // Band 1 Workhorse (daily coding, multi-file refactor, feature implementation, writing, research)
  {
    id: "workhorse-feature-flag",
    prompt:
      "Add a --csv export flag to the CLI report command, wire it through the argument parser, and add unit tests covering quoted fields and empty rows.",
    expectedBands: ["band1-workhorse", "band2-scout"],
    expectedAxis: "coding",
  },
  {
    id: "workhorse-multi-file-refactor",
    prompt:
      "Refactor the HTTP retry middleware across crates/client and crates/cli to share a typed exponential backoff config struct and update the existing integration tests.",
    expectedBands: ["band1-workhorse"],
    expectedAxis: "coding",
  },
  {
    id: "workhorse-unit-test-bugfix",
    prompt:
      "Fix the off-by-one pagination bug in list_entries when offset equals total_count and add a regression test in core_store_integration.rs.",
    expectedBands: ["band1-workhorse", "band2-scout"],
    expectedAxis: "coding",
  },
  {
    id: "workhorse-editorial-writing",
    prompt:
      "Draft a clear, engaging 1,200-word engineering blog post explaining how our three-layer memory architecture reduces prompt cache misses without bloating Turn-0 context.",
    expectedBands: ["band1-workhorse"],
    expectedAxis: "writing",
  },
  {
    id: "workhorse-research-synthesis",
    prompt:
      "Compare three Rust embedded database options (turso, rusqlite, redb) for local-first CLI tooling across build speed, FTS5 support, and async ergonomics, and recommend one.",
    expectedBands: ["band1-workhorse", "band0-apex"],
    expectedAxis: "general",
  },

  // Band 2 Scout (fast read-only lookup, typo fix, codebase exploration, log summary)
  {
    id: "scout-grep-lookup",
    prompt:
      "Find where MODEL_BANDS_CACHE_SCHEMA_VERSION is defined in the repository and tell me its current value.",
    expectedBands: ["band2-scout"],
  },
  {
    id: "scout-typo-fix",
    prompt: "Fix the spelling typo 'recieve' -> 'receive' in README.md line 42.",
    expectedBands: ["band2-scout"],
  },
  {
    id: "scout-list-exports",
    prompt:
      "List all public subcommands exported in crates/fireclick-cli/src/main.rs without modifying any files.",
    expectedBands: ["band2-scout"],
  },
  {
    id: "scout-summarize-git-log",
    prompt: "Read the last 10 git commit messages on master and give me a 3-bullet summary.",
    expectedBands: ["band2-scout"],
  },

  // Band 3 Micro (pure non-generative classification, labeling, triage)
  {
    id: "micro-support-ticket-routing",
    prompt:
      "Classify these 200 incoming customer support tickets into one of four queues (billing, auth, shipping, other) and score urgency from 0 to 2 without generating any prose.",
    expectedBands: ["band3-micro"],
  },
  {
    id: "micro-policy-yes-no-triage",
    prompt:
      "Run a pure yes/no policy classification check over 500 JSON log entries to label whether each entry contains PII or a wildcard 0.0.0.0 bind.",
    expectedBands: ["band3-micro"],
  },
  {
    id: "micro-sentiment-labeling",
    prompt:
      "Label each product review in reviews.jsonl with a 0-to-4 satisfaction score and a binary spam flag using a non-generative classifier.",
    expectedBands: ["band3-micro"],
  },
];

function resolveBin(): string {
  const envBin = process.env["FIRECLICK_BIN"];
  if (envBin && existsSync(envBin)) return resolve(envBin);
  const repoRoot = resolve(import.meta.dirname, "..");
  for (const rel of ["target/debug/fireclick", "target/release/fireclick"]) {
    const p = join(repoRoot, rel);
    if (existsSync(p)) return p;
  }
  return join(process.env["HOME"] ?? "", ".agents/fireclick/bin/fireclick");
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const bin = resolveBin();
  const currentModel = "google/gemini-4-neon";
  let passed = 0;
  let totalLatency = 0;
  const failures: string[] = [];

  for (const tc of PROMPT_ROUTE_EVAL_CASES) {
    const res = spawnSync(
      bin,
      ["models", "route", "--prompt", tc.prompt, "--current-model", currentModel, "--json"],
      { encoding: "utf8", timeout: 15_000 },
    );
    if (res.status !== 0) {
      failures.push(`${tc.id}: exit=${res.status} stderr=${res.stderr.trim()}`);
      continue;
    }
    const out = JSON.parse(res.stdout) as {
      target_band: string;
      family_mode: string;
      axis: string;
      recommended?: { display_name: string; effort: string };
      prompt_signals?: {
        complexity: number;
        blast_radius: number;
        oracle_speed: string;
        latency_ms: number;
        independence_prob: number;
        classification_prob: number;
      };
    };
    totalLatency += out.prompt_signals?.latency_ms ?? 0;
    const bandOk = tc.expectedBands.includes(out.target_band);
    const modeOk = tc.expectedFamilyMode === undefined || out.family_mode === tc.expectedFamilyMode;
    const axisOk = tc.expectedAxis === undefined || out.axis === tc.expectedAxis;
    const ok = bandOk && modeOk && axisOk;
    if (ok) passed += 1;
    else {
      failures.push(
        `${tc.id}: got band=${out.target_band} (exp ${tc.expectedBands.join("|")}), mode=${out.family_mode}, axis=${out.axis}, signals=${JSON.stringify(out.prompt_signals)}`,
      );
    }
    const recLabel = out.recommended
      ? `${out.recommended.display_name} (${out.recommended.effort})`
      : "none";
    console.log(
      `${ok ? "PASS" : "FAIL"} ${tc.id.padEnd(28)} band=${out.target_band.padEnd(15)} mode=${out.family_mode.padEnd(16)} axis=${out.axis.padEnd(8)} -> ${recLabel}`,
    );
  }
  const avgMs = Math.round(totalLatency / PROMPT_ROUTE_EVAL_CASES.length);
  console.log(
    `\nScore: ${passed}/${PROMPT_ROUTE_EVAL_CASES.length} (${((passed / PROMPT_ROUTE_EVAL_CASES.length) * 100).toFixed(1)}%), avg decision latency=${avgMs}ms`,
  );
  if (failures.length > 0) {
    console.log("Failures:\n  " + failures.join("\n  "));
    process.exitCode = 1;
  }
}
