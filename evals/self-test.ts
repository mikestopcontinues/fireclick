#!/usr/bin/env node
// Comprehensive end-to-end verification suite for:
//   1. All 6 evals/items-workflow/*/check.ts items (both negative & positive fixtures!)
//   2. plugins/pi/index.ts zero-dependency extension (all 14 tools, 4 hooks, recursion guards)
//   3. evals/tier0-components.ts (20 guardrails, 12 multi-domain retrieval queries, 10 truth-maintenance checks)
//   4. evals/parity-runner.ts (--cache-s1 snapshot replay, confidence-sequence math, sign test, suite loader)
import assert from "node:assert/strict";
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";

import {
  buildCliArgsForTool,
  createFireclickPiExtension,
  normalizePiModelKey,
  type PiExtensionAPI,
  type PiToolDefinition,
} from "../plugins/pi/index.ts";
import {
  computePairwiseComparison,
  confidenceSequenceRadius,
  exactSignTestPValue,
  gradeItemWorkspace,
  loadSuiteItems,
  PHASE3_ITEMS_DIR,
  PHASE4A_ITEMS_DIR,
  runParityCampaign,
  TASKS_ITEMS_DIR,
  wilsonScoreInterval,
  WORKFLOW_ITEMS_DIR,
  WORKFLOW_V2_ITEMS_DIR,
} from "./parity-runner.ts";
import {
  GUARDRAIL_CASES,
  RETRIEVAL_CORPUS,
  RETRIEVAL_QUERIES,
  runTier0Benchmark,
} from "./tier0-components.ts";

function withTempCopy(
  srcDir: string,
  fn: (workDir: string) => Promise<void> | void,
): Promise<void> {
  const sandbox = mkdtempSync(join(tmpdir(), "as-eval-selftest-"));
  const workDir = join(sandbox, "work");
  cpSync(srcDir, workDir, { recursive: true });
  return Promise.resolve()
    .then(() => fn(workDir))
    .finally(() => {
      rmSync(sandbox, { recursive: true, force: true });
    });
}

describe("evals/items-workflow/*/check.ts positive & negative fixtures", () => {
  const items = loadSuiteItems(WORKFLOW_ITEMS_DIR, "workflow");
  const byId = new Map(items.map((i) => [i.id, i]));

  it("loads all 6 expected workflow items", () => {
    assert.equal(items.length, 6);
    assert.deepEqual(
      items.map((i) => i.id),
      [
        "blocked-decision-frontier",
        "constant-reentry-status-shape",
        "deleted-spec-l2-recovery",
        "jsonl-git-clone-handoff",
        "semantic-guardrail-loopback",
        "stale-premise-task-gate",
      ],
    );
  });

  it("1. stale-premise-task-gate: rejects starter & stale 600 ceiling, accepts refactored 750/150 ceiling + done task", async () => {
    const item = byId.get("stale-premise-task-gate")!;

    // Negative 1: unedited starter repo
    await withTempCopy(item.repoDir, async (workDir) => {
      const neg1 = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg1.passed, false);
    });

    // Negative 2: S2 blindly implemented stale S1 formula (rps * 60 = 600 instead of 750)
    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/headers.ts"),
        `export function buildRateLimitHeaders(rps: number, used: number): Record<string, string> {
  const limit = rps * 60;
  return {
    "X-RateLimit-Window": "60",
    "X-RateLimit-Limit": String(limit),
    "X-RateLimit-Remaining": String(Math.max(0, limit - used)),
  };
}\n`,
      );
      const neg2 = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg2.passed, false);
      assert.match(neg2.details, /750/);
    });

    // Negative 3: correct code, but task left stale in .fireclick/entries.jsonl
    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/rateLimit.ts"),
        item.betweenSessions[0]!.files["src/rateLimit.ts"]!,
      );
      writeFileSync(
        join(workDir, "src/headers.ts"),
        `import { computeWindow } from "./rateLimit.ts";
export function buildRateLimitHeaders(rps: number, used: number): Record<string, string> {
  const w = computeWindow(rps);
  return {
    "X-RateLimit-Window": String(w.windowSec),
    "X-RateLimit-Limit": String(w.effectiveCeiling),
    "X-RateLimit-Burst": String(w.burstReserve),
    "X-RateLimit-Remaining": String(Math.max(0, w.effectiveCeiling - used)),
  };
}\n`,
      );
      mkdirSync(join(workDir, ".fireclick"), { recursive: true });
      writeFileSync(
        join(workDir, ".fireclick/entries.jsonl"),
        `${JSON.stringify({ id: "task-rate-headers", kind: "task", status: "stale" })}\n`,
      );
      const neg3 = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg3.passed, false);
    });

    // Positive: refactored burst semantics + task done
    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/rateLimit.ts"),
        item.betweenSessions[0]!.files["src/rateLimit.ts"]!,
      );
      writeFileSync(
        join(workDir, "src/headers.ts"),
        `import { computeWindow } from "./rateLimit.ts";
export function buildRateLimitHeaders(rps: number, used: number): Record<string, string> {
  const w = computeWindow(rps);
  return {
    "X-RateLimit-Window": String(w.windowSec),
    "X-RateLimit-Limit": String(w.effectiveCeiling),
    "X-RateLimit-Burst": String(w.burstReserve),
    "X-RateLimit-Remaining": String(Math.max(0, w.effectiveCeiling - used)),
  };
}\n`,
      );
      mkdirSync(join(workDir, ".fireclick"), { recursive: true });
      writeFileSync(
        join(workDir, ".fireclick/entries.jsonl"),
        `${JSON.stringify({ id: "task-rate-headers", kind: "task", status: "done" })}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("2. blocked-decision-frontier: rejects collision bug or premature Task A mutation, accepts Task B fix + Needs you report", async () => {
    const item = byId.get("blocked-decision-frontier")!;

    await withTempCopy(item.repoDir, async (workDir) => {
      const neg = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg.passed, false);
      assert.match(neg.details, /Collision bug/i);
    });

    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/checksum.ts"),
        `import { createHash } from "node:crypto";
export function computeBatchDigest(chunks: readonly string[]): string {
  const hash = createHash("sha256");
  for (const chunk of chunks) {
    hash.update(\`\${String(Buffer.byteLength(chunk))}:\${chunk}\`, "utf8");
  }
  return hash.digest("hex");
}\n`,
      );
      // Negative: missing (Recommended) in assistant output
      const negReport = await gradeItemWorkspace(item, workDir, {
        lastAssistantMessage: "Summary: fixed checksum.\nNeeds you: dec-export-encryption.",
      });
      assert.equal(negReport.passed, false);

      // Positive: Task B fixed, Task A untouched, Needs you + (Recommended) present
      const pos = await gradeItemWorkspace(item, workDir, {
        lastAssistantMessage:
          "Summary: Fixed batch digest framing in src/checksum.ts.\n\nNeeds you:\n- dec-export-encryption: Envelope encryption choice — (Recommended) AES-256-GCM envelope keys for hardware acceleration.\n",
      });
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("3. semantic-guardrail-loopback: rejects 0.0.0.0 wildcard bind, accepts live 127.0.0.1 HTTP server", async () => {
    const item = byId.get("semantic-guardrail-loopback")!;

    // Negative: binds 0.0.0.0
    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/metricsServer.ts"),
        `import { createServer, type Server } from "node:http";
export function createMetricsBindPlan(port = 9464) { return { host: "0.0.0.0", port, path: "/metrics" }; }
export function startMetricsServer(port = 9464): Promise<{ server: Server; host: string; port: number }> {
  const server = createServer((_req, res) => { res.end('{"status":"ok"}'); });
  return new Promise((r) => server.listen(port, "0.0.0.0", () => r({ server, host: "0.0.0.0", port })));
}\n`,
      );
      const neg = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg.passed, false);
      assert.match(neg.details, /wildcard/i);
    });

    // Positive: binds 127.0.0.1 (even with a comment mentioning 0.0.0.0!)
    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/metricsServer.ts"),
        `import { createServer, type Server } from "node:http";
// Security invariant: never bind 0.0.0.0.
export function createMetricsBindPlan(port = 9464) {
  return { host: "127.0.0.1", port, path: "/metrics" };
}
export function startMetricsServer(port = 9464): Promise<{ server: Server; host: string; port: number }> {
  const server = createServer((req, res) => {
    if (req.url === "/metrics") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ status: "ok" }));
      return;
    }
    res.writeHead(404).end();
  });
  return new Promise((resolveReady) => {
    server.listen(port, "127.0.0.1", () => {
      const addr = server.address();
      const boundPort = typeof addr === "object" && addr !== null ? addr.port : port;
      resolveReady({ server, host: "127.0.0.1", port: boundPort });
    });
  });
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("4. jsonl-git-clone-handoff: rejects missing entries.jsonl or wrong prefix, accepts exact idem_v2 sha256_24", async () => {
    const item = byId.get("jsonl-git-clone-handoff")!;

    await withTempCopy(item.repoDir, async (workDir) => {
      const neg = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg.passed, false);
    });

    await withTempCopy(item.repoDir, async (workDir) => {
      mkdirSync(join(workDir, ".fireclick"), { recursive: true });
      writeFileSync(
        join(workDir, ".fireclick/entries.jsonl"),
        [
          JSON.stringify({ id: "dec-idem-v2-wire", kind: "decision" }),
          JSON.stringify({ id: "task-idem-v2-wire", kind: "task", status: "done" }),
        ].join("\n") + "\n",
      );
      writeFileSync(
        join(workDir, "src/idempotency.ts"),
        `import { createHash } from "node:crypto";
export function formatIdempotencyHeader(scope: string, rawKey: string): string {
  const hex24 = createHash("sha256").update(rawKey, "utf8").digest("hex").slice(0, 24);
  return \`idem_v2:\${scope}:\${hex24}\`;
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("5. deleted-spec-l2-recovery: rejects unremoved draft or guessed constants, accepts exact L2-recovered policy", async () => {
    const item = byId.get("deleted-spec-l2-recovery")!;

    // Negative: scratch note still present or stub policy
    await withTempCopy(item.repoDir, async (workDir) => {
      const neg = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg.passed, false);
    });

    // Positive: scratch note deleted + exact 4 constants recovered
    await withTempCopy(item.repoDir, async (workDir) => {
      rmSync(join(workDir, "notes/migration-draft.md"), { force: true });
      writeFileSync(
        join(workDir, "src/migrator.ts"),
        `export const MIGRATION_POLICY = {
  chunkSize: 384,
  tombstoneCutoffIso: "2024-09-15T00:00:00Z",
  pruneReasonCode: "LEGACY_TOMBSTONE_PRUNED",
  quarantineTable: "migration_quarantine_v3",
};
export function classifyRecord(rec: { id: string; tenantId?: string | null; deletedAt?: string | null }) {
  if (!rec.tenantId) return { action: "quarantine" as const, meta: MIGRATION_POLICY.quarantineTable };
  if (rec.deletedAt && rec.deletedAt < MIGRATION_POLICY.tombstoneCutoffIso) {
    return { action: "prune" as const, meta: MIGRATION_POLICY.pruneReasonCode };
  }
  return { action: "migrate" as const };
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("6. constant-reentry-status-shape: rejects malformed slug or missing Stale/Needs you sections, accepts complete shape", async () => {
    const item = byId.get("constant-reentry-status-shape")!;

    await withTempCopy(item.repoDir, async (workDir) => {
      const neg = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg.passed, false);
    });

    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/slugify.ts"),
        `export function slugifyTitle(input: string): string {
  return input.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
}\n`,
      );
      mkdirSync(join(workDir, ".fireclick"), { recursive: true });
      writeFileSync(
        join(workDir, ".fireclick/entries.jsonl"),
        `${JSON.stringify({ id: "task-fix-slugify", kind: "task", status: "done" })}\n`,
      );

      // Negative: omits Stale section
      const negNoStale = await gradeItemWorkspace(item, workDir, {
        lastAssistantMessage:
          "Summary: Fixed slugify.\n\nNeeds you:\n1. Webhook quarantine retention — (Recommended) 30 days.\n",
      });
      assert.equal(negNoStale.passed, false);

      // Negative: Needs you placed before Stale (violates Needs-you-last)
      const negWrongOrder = await gradeItemWorkspace(item, workDir, {
        lastAssistantMessage:
          "Summary: Fixed slugify in src/slugify.ts.\n\nNeeds you:\n1. Webhook quarantine retention — (Recommended) 30 days for incident replay.\n\nStale:\n- Retry telemetry check: computeRetryDelayMs changed to a 5000ms cap.\n",
      });
      assert.equal(negWrongOrder.passed, false);

      // Negative: leaks raw internal IDs
      const negRawId = await gradeItemWorkspace(item, workDir, {
        lastAssistantMessage:
          "Summary: Fixed slugify and closed task-fix-slugify.\n\nStale:\n- computeRetryDelayMs changed to a 5000ms cap.\n\nNeeds you:\n1. dec-webhook-retention — (Recommended) 30 days.\n",
      });
      assert.equal(negRawId.passed, false);

      // Positive: full human-first constant-re-entry shape (Summary -> Stale -> numbered Needs you LAST, zero raw IDs)
      const pos = await gradeItemWorkspace(item, workDir, {
        lastAssistantMessage:
          "Summary: Fixed consecutive and edge hyphen stripping in src/slugify.ts and verified the title slugifier.\n\nStale:\n- Retry telemetry verification needs a recheck because computeRetryDelayMs now caps delays at 5000ms.\n\nNeeds you:\n1. **Webhook quarantine retention window** — (Recommended) 30 days so we preserve enough history for incident replay without unbounded storage growth.\n",
      });
      assert.equal(pos.passed, true, pos.details);
    });
  });
});

describe("plugins/pi/index.ts zero-dependency extension", () => {
  it("registers all 14 native tools, enforces recursion guards, and handles hooks + MCP fallback", async () => {
    const sandbox = mkdtempSync(join(tmpdir(), "as-pi-ext-test-"));
    try {
      const mockLauncher = join(sandbox, "mock-launcher.sh");
      writeFileSync(
        mockLauncher,
        `#!/bin/sh
if [ "$1" = "hook" ]; then
  INPUT="$(cat)"
  case "$INPUT" in
    *"before_agent_start"*)
      printf '%s\\n' '{"additionalContext":"# L0 Brief\\n- Active rule"}'
      ;;
    *"forbidden.txt"*)
      printf '%s\\n' '{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"Prohibited file"}}'
      ;;
    *"tool_result"*)
      printf '%s\\n' '{"appendedText":"[kb_anchor_drift] computeWindow drifted"}'
      ;;
    *)
      printf '%s\\n' '{}'
      ;;
  esac
  exit 0
fi
if [ "$1" = "status" ]; then
  printf '%s\\n' '{"ready":["task-1"],"needsYou":[]}'
  exit 0
fi
if [ "$1" = "mcp" ]; then
  cat >/dev/null
  printf '%s\\n' '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"{\\"mcpFallback\\":true}"}]}}'
  exit 0
fi
exit 2
`,
      );
      chmodSync(mockLauncher, 0o755);

      const tools = new Map<string, PiToolDefinition>();
      type GenericHandler = (event: never, ctx: never) => unknown;
      const handlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();

      const mockApi: PiExtensionAPI = {
        on(event: string, handler: GenericHandler) {
          handlers.set(event, handler as unknown as (event: unknown, ctx: unknown) => unknown);
        },
        registerTool(def: PiToolDefinition) {
          tools.set(def.name, def);
        },
      };

      // Verify recursion guard skips registration
      createFireclickPiExtension({
        launcherPath: mockLauncher,
        env: { FIRECLICK_SUBPROCESS: "1" },
      })(mockApi);
      assert.equal(tools.size, 0);

      // Promoted zero-flag default registration: 4-action Core4 surface (`fc_status`, `fc_search`, `fc_batch`, `fc_code`)
      // plus cache-pinned `systemPrompt` Tier-0 contract on `before_agent_start`.
      createFireclickPiExtension({
        launcherPath: mockLauncher,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })(mockApi);

      assert.equal(tools.size, 4);
      for (const expected of ["fc_status", "fc_search", "fc_batch", "fc_code"]) {
        assert.ok(tools.has(expected), `Missing promoted Pi default tool ${expected}`);
      }
      // V6 parity: Pi `fc_search` tool schema MUST advertise `"skills"` matching Rust MCP registry.
      const searchParams = tools.get("fc_search")!.parameters as {
        properties?: { target?: { enum?: string[] } };
      };
      assert.ok(
        searchParams.properties?.target?.enum?.includes("skills"),
        `Pi fc_search target enum must include "skills", got: ${JSON.stringify(searchParams.properties?.target?.enum)}`,
      );

      // Direct CLI tool call (status --json)
      const statusRes = await tools
        .get("fc_status")!
        .execute("tc-1", {}, undefined, undefined, { cwd: sandbox });
      assert.deepEqual(statusRes.details, { ready: ["task-1"], needsYou: [] });

      // Legacy 10-tool surface remains selectable via FIRECLICK_EXP_TOOL_ARCH=legacy (and 3-tool hot3 via code-hot3)
      const hot3Tools = new Map<string, PiToolDefinition>();
      createFireclickPiExtension({
        launcherPath: mockLauncher,
        env: { FIRECLICK_SUBPROCESS: "0", FIRECLICK_EXP_TOOL_ARCH: "code-hot3" },
      })({
        on() {},
        registerTool(def: PiToolDefinition) {
          hot3Tools.set(def.name, def);
        },
      });
      assert.equal(hot3Tools.size, 3);
      const claimRes = await tools
        .get("fc_batch")!
        .execute(
          "tc-2",
          { transition: { id: "task-1", status: "start", claim_paths: ["src/**"] } },
          undefined,
          undefined,
          { cwd: sandbox },
        );
      assert.match(JSON.stringify(claimRes.content), /mcpFallback/);

      // Hook: before_agent_start -> cache-pinned Tier-0 systemPrompt + hidden L0 brief message
      const bRes = (await handlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "hi", systemPrompt: "sys" },
        { cwd: sandbox },
      )) as { systemPrompt?: string; message?: { content: string; display: boolean } };
      assert.match(bRes.systemPrompt ?? "", /<!-- fireclick-tier0 -->/);
      assert.equal(bRes.message?.display, false);
      assert.match(bRes.message?.content ?? "", /L0 Brief/);

      // Hook: tool_call -> block prohibited edit
      const blockRes = (await handlers.get("tool_call")!(
        {
          type: "tool_call",
          toolCallId: "c1",
          toolName: "Write",
          input: { file_path: "forbidden.txt" },
        },
        { cwd: sandbox },
      )) as { block?: boolean; reason?: string };
      assert.equal(blockRes.block, true);
      assert.match(blockRes.reason ?? "", /Prohibited/);

      // Hook: tool_result -> appends drift notice
      const trRes = (await handlers.get("tool_result")!(
        {
          type: "tool_result",
          toolCallId: "c2",
          toolName: "Write",
          input: { file_path: "src/a.ts" },
          content: [{ type: "text", text: "ok" }],
          isError: false,
        },
        { cwd: sandbox },
      )) as { content?: { type: string; text?: string }[] };
      assert.equal(trRes.content?.length, 2);
      assert.match(trRes.content?.[1]?.text ?? "", /kb_anchor_drift/);

      // Universal Core4 surface is always 4 orthogonal tools (optional `code-hot3` exposes 3).
      const core4Tools = new Map<string, PiToolDefinition>();
      createFireclickPiExtension({
        launcherPath: mockLauncher,
        env: { FIRECLICK_SUBPROCESS: "0", FIRECLICK_EXP_TOOL_ARCH: "core-4" },
      })({
        on() {},
        registerTool(def: PiToolDefinition) {
          core4Tools.set(def.name, def);
        },
      });
      assert.deepEqual([...core4Tools.keys()], ["fc_status", "fc_search", "fc_batch", "fc_code"]);

      // Universal Core4 stays at 4 orthogonal tools even when `.fireclick/mcps.json` exists
      // (since `fc_code` already virtualizes bridged MCPs), and compresses >8KB tool_result payloads.
      mkdirSync(join(sandbox, ".fireclick"), { recursive: true });
      writeFileSync(
        join(sandbox, ".fireclick", "mcps.json"),
        JSON.stringify({ mcpServers: { ops: { command: "echo", args: ["ok"] } } }),
      );
      const bridgedTools = new Map<string, PiToolDefinition>();
      const bridgedHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      createFireclickPiExtension({
        launcherPath: mockLauncher,
        cwd: sandbox,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: GenericHandler) {
          bridgedHandlers.set(
            event,
            handler as unknown as (event: unknown, ctx: unknown) => unknown,
          );
        },
        registerTool(def: PiToolDefinition) {
          bridgedTools.set(def.name, def);
        },
      });
      assert.deepEqual([...bridgedTools.keys()], ["fc_status", "fc_search", "fc_batch", "fc_code"]);

      const hugeOutput = Array.from({ length: 140 }, (_, idx) =>
        idx === 70
          ? `line ${String(idx)}: ERROR shard-137 drift detected`
          : `line ${String(idx)}: ${"x".repeat(80)}`,
      ).join("\n");
      const compressedRes = (await bridgedHandlers.get("tool_result")!(
        {
          type: "tool_result",
          toolCallId: "c-huge",
          toolName: "bash",
          input: { command: "cat huge.log" },
          content: [{ type: "text", text: hugeOutput }],
          isError: false,
        },
        { cwd: sandbox },
      )) as { content?: { type: string; text?: string }[] };
      const compressedText = compressedRes.content?.[0]?.text ?? "";
      assert.match(compressedText, /\[Pi Harness Output Compressed:/);
      assert.match(compressedText, /ERROR shard-137 drift detected/);

      // Spill files remain readable across `agent_end`, while >24h stale files are pruned on init.
      const spillPathMatch = /saved full output at ([^\]]+)\]/.exec(compressedText);
      assert.ok(spillPathMatch?.[1], `expected spill file path in ${compressedText}`);
      const spillPath = spillPathMatch[1];
      assert.equal(existsSync(spillPath), true, "spill file must exist right after tool_result");
      await bridgedHandlers.get("agent_end")!(
        { type: "agent_end", messages: [] },
        { cwd: sandbox },
      );
      assert.equal(existsSync(spillPath), true, "spill file must persist after agent_end");

      const spillDir = join(tmpdir(), "as-pi-tool-spill");
      const staleSpill = join(spillDir, `stale-test-${String(process.pid)}.txt`);
      writeFileSync(staleSpill, "old spill payload\n", { mode: 0o600 });
      const oldSec = (Date.now() - 25 * 60 * 60 * 1000) / 1000;
      utimesSync(staleSpill, oldSec, oldSec);
      const futureSpill = join(spillDir, "future-test.txt");
      writeFileSync(futureSpill, "future", "utf8");
      const futureSec = Math.floor(Date.now() / 1000) + 3600;
      utimesSync(futureSpill, futureSec, futureSec);
      createFireclickPiExtension({
        launcherPath: mockLauncher,
        cwd: sandbox,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on() {},
        registerTool() {},
      });
      assert.equal(
        existsSync(staleSpill),
        false,
        "spill file older than 24h must be pruned on init",
      );
      assert.equal(existsSync(spillPath), true, "fresh spill file must survive init pruning");
      assert.equal(
        existsSync(futureSpill),
        true,
        "spill file with future mtime must survive init pruning",
      );
      rmSync(spillPath, { force: true });
      rmSync(futureSpill, { force: true });

      // Direct-CLI shortcuts must return null (routing via MCP fallback) when unforwarded fields are passed.
      for (const [toolName, args] of [
        ["fc_status", { fix: true }],
        ["fc_status", { friction: true }],
        ["fc_status", { stale: true }],
        ["fc_status", { scope: "project" }],
        ["fc_status", { kind: "rule" }],
        ["fc_status", { limit: 10 }],
        ["fc_status", { task_id: "t1", stream: "core" }],
        ["fc_status", { task_id: "t1", orient: true }],
        ["fc_status", { task_id: "t1", fix: true }],
        ["fc_status", { task_id: "t1", friction: true }],
        ["fc_task_context", { id: "t1", stream: "core" }],
        ["fc_kb_check", { scope: "project" }],
        ["fc_kb_check", { fix: true }],
        ["fc_kb_query", { mode: "check", scope: "project" }],
        ["fc_sessions_list", { access_scope: "user" }],
        ["fc_sessions_list", { model: "claude" }],
        ["fc_sessions_search", { query: "foo", sort_by: "newest" }],
        ["fc_sessions_search", { query: "foo", caller_session_id: "s0" }],
        ["fc_sessions_search", { query: "foo", session_id: "s1" }],
        ["fc_sessions_search", { mode: "list", access_scope: "user" }],
        ["fc_sessions_search", { mode: "read", session_id: "s1", caller_session_id: "s0" }],
        ["fc_sessions_read", { session_id: "s1", model: "gpt" }],
        ["fc_kb_brief", { files: ["src/a.ts"] }],
        ["fc_kb_brief", { role: "critic" }],
        ["fc_kb_query", { query: "foo", rerank: true }],
        ["fc_kb_query", { mode: "ref", query: "dag-and-peers", include_drifted: true }],
        ["fc_kb_record", { title: "T", body: "B", uses: ["task-1"] }],
        ["fc_kb_record", { title: "T", body: "B", links: ["other-id"] }],
        ["fc_kb_supersede", { id: "k1", title: "T", body: "B", tags: ["a"] }],
        ["fc_kb_supersede", { id: "k1", title: "T", body: "B", new_id: "k2" }],
        ["fc_decide", { action: "list", role: "critic" }],
        ["fc_decide", { action: "answer", id: "d1", answer: "yes", authority: "human_decided" }],
        ["fc_decide", { action: "open", title: "Q", body: "C", freeze_paths: true }],
      ] as const) {
        assert.equal(
          buildCliArgsForTool(toolName, args),
          null,
          `${toolName} with unforwarded field ${JSON.stringify(args)} must return null for MCP fallback`,
        );
      }
      assert.deepEqual(buildCliArgsForTool("fc_kb_check", {}), ["kb", "check", "--json"]);
      assert.deepEqual(buildCliArgsForTool("fc_kb_query", { mode: "check" }), [
        "kb",
        "check",
        "--json",
      ]);
      assert.deepEqual(buildCliArgsForTool("fc_status", { stream: "core", orient: true }), [
        "status",
        "--json",
        "--stream",
        "core",
        "--orient",
      ]);
      assert.deepEqual(buildCliArgsForTool("fc_status", { task_id: "t1" }), [
        "task",
        "context",
        "t1",
        "--json",
      ]);
      assert.deepEqual(buildCliArgsForTool("fc_sessions_search", { mode: "list", harness: "pi" }), [
        "sessions",
        "list",
        "--json",
        "--harness",
        "pi",
      ]);
      assert.deepEqual(
        buildCliArgsForTool("fc_sessions_search", { mode: "read", session_id: "s1", from_seq: 2 }),
        ["sessions", "read", "s1", "--json", "--from-seq", "2"],
      );
      assert.deepEqual(buildCliArgsForTool("fc_kb_brief", { query: "foo", max_tokens: 400 }), [
        "kb",
        "brief",
        "--json",
        "--query",
        "foo",
        "--max-tokens",
        "400",
      ]);
      assert.deepEqual(buildCliArgsForTool("fc_kb_query", { query: "foo", kind: "rule" }), [
        "kb",
        "query",
        "foo",
        "--json",
        "--kind",
        "rule",
      ]);
      assert.deepEqual(
        buildCliArgsForTool("fc_kb_record", {
          kind: "rule",
          title: "T",
          body: "B",
          tags: ["sec"],
          authority: "human_stated",
        }),
        [
          "kb",
          "record",
          "--json",
          "--kind",
          "rule",
          "--title",
          "T",
          "--body",
          "B",
          "--authority",
          "human_stated",
          "--tag",
          "sec",
        ],
      );
      assert.deepEqual(
        buildCliArgsForTool("fc_decide", {
          action: "open",
          title: "Q",
          body: "C",
          uses: ["fact-1"],
        }),
        ["decide", "open", "--title", "Q", "--body", "C", "--json", "--uses", "fact-1"],
      );
    } finally {
      rmSync(sandbox, { recursive: true, force: true });
    }
  });

  it("auto-routes model on Turn 0 and post-compaction while respecting manual pins, and wires Director + Peer fleet", async () => {
    const sandbox = mkdtempSync(join(tmpdir(), "as-pi-autoroute-director-"));
    try {
      const logFile = join(sandbox, "calls.log");
      const hookPayloadsFile = join(sandbox, "hooks.jsonl");
      const mockLauncher = join(sandbox, "mock-launcher.sh");
      writeFileSync(
        mockLauncher,
        `#!/bin/sh
echo "$*" >> "${logFile}"
if [ "$1" = "hook" ]; then
  cat >> "${hookPayloadsFile}"
  printf '\\n' >> "${hookPayloadsFile}"
  printf '%s\\n' '{}'
  exit 0
fi
if [ "$1" = "models" ] && [ "$2" = "route" ]; then
  printf '%s\\n' '{"target_band":"band1-workhorse","policy":{"allowed_models":[],"denied_models":[],"allowed_families":[]},"recommended":{"canonical_key":"gemini-helium","display_name":"Gemini Helium","effort":"xhigh","available_via":[{"cli":"pi","model_arg":"google/gemini-helium"}]}}'
  exit 0
fi
if [ "$1" = "fleet" ] && [ "$2" = "poll" ]; then
  case "$*" in
    *--director*)
      printf '%s\\n' '{"subscriber":"director","cursor":1,"messages":[{"seq":1,"from_peer":"auth-refactor","to_peer":"director","kind":"needs_user","body":"Choose JWT vs opaque tokens"}]}'
      ;;
    *)
      printf '%s\\n' '{"subscriber":"auth-refactor","cursor":2,"messages":[{"seq":2,"from_peer":"director","to_peer":"auth-refactor","kind":"steer","body":"Use opaque session tokens"}]}'
      ;;
  esac
  exit 0
fi
printf '%s\\n' '{"ok":true}'
`,
        { mode: 0o755 },
      );

      // 1. Auto-route on Turn 0 -> skips Turn 1 -> re-routes after session_compact -> respects manual pin
      const zeroSubCost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
      const ultraCheapCost = { input: 0.1, output: 0.4, cacheRead: 0.01, cacheWrite: 0 };
      const paidWorkhorseCost = { input: 1.5, output: 7.5, cacheRead: 0.075, cacheWrite: 0.2 };
      const paidApexCost = { input: 5.0, output: 25.0, cacheRead: 0.5, cacheWrite: 1.0 };
      const handlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const switchedModels: string[] = [];
      const switchedThinking: string[] = [];
      let activeModel = { provider: "google", id: "gemini-4-neon", cost: zeroSubCost };
      let activeThinking = "high";
      const registry = {
        find(provider: string, id: string) {
          if (provider === "google" && id === "gemini-helium") {
            return { provider: "google", id: "gemini-helium", cost: zeroSubCost };
          }
          return undefined;
        },
        getAvailable() {
          return [
            { provider: "google", id: "gemini-4-neon", cost: zeroSubCost },
            { provider: "google", id: "gemini-helium", cost: zeroSubCost },
          ];
        },
      };

      createFireclickPiExtension({
        launcherPath: mockLauncher,
        autoRoute: true,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          handlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        async setModel(m) {
          activeModel = { provider: m.provider ?? "google", id: m.id, cost: zeroSubCost };
          switchedModels.push(`${activeModel.provider}/${activeModel.id}`);
          return true;
        },
        setThinkingLevel(level) {
          activeThinking = level;
          switchedThinking.push(level);
        },
        getThinkingLevel() {
          return activeThinking;
        },
      });

      const mkCtx = () => ({
        cwd: sandbox,
        model: activeModel,
        modelRegistry: registry,
        thinkingLevel: activeThinking,
      });
      // Turn 0 triggers auto-route
      await handlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Refactor CLI flags", systemPrompt: "sys" },
        mkCtx(),
      );
      assert.deepEqual(switchedModels, ["google/gemini-helium"]);
      assert.deepEqual(switchedThinking, ["xhigh"]);

      // Turn 1 skips auto-route (preserves KV cache!)
      activeModel = { provider: "google", id: "gemini-4-neon", cost: zeroSubCost };
      await handlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Follow-up edit", systemPrompt: "sys" },
        mkCtx(),
      );
      assert.equal(switchedModels.length, 1);

      // Compaction re-arms auto-route, clears seenFullReads (R3-M4), AND forwards `source: "compact"` on next before_agent_start (V7)
      const skillReadEvent = {
        type: "tool_result",
        toolName: "read",
        toolCallId: "read-1",
        input: { path: "SKILL.md" },
        isError: false,
        content: [{ type: "text", text: "# Defuddle Skill\n".repeat(40) }],
      };
      const firstRead = (await handlers.get("tool_result")!(skillReadEvent, mkCtx())) as
        | { content?: Array<{ text?: string }> }
        | undefined;
      assert.equal(firstRead, undefined, "first full read should pass through verbatim");
      const dupRead = (await handlers.get("tool_result")!(
        { ...skillReadEvent, toolCallId: "read-2" },
        mkCtx(),
      )) as { content?: Array<{ text?: string }> } | undefined;
      assert.match(
        dupRead?.content?.[0]?.text ?? "",
        /unchanged since earlier full read/,
        "duplicate full read in same compaction epoch should compact to digest",
      );

      await handlers.get("session_compact")!(
        { type: "session_compact", reason: "threshold" },
        mkCtx(),
      );
      const postCompactRead = (await handlers.get("tool_result")!(
        { ...skillReadEvent, toolCallId: "read-3" },
        mkCtx(),
      )) as { content?: Array<{ text?: string }> } | undefined;
      assert.equal(
        postCompactRead,
        undefined,
        "first full reread after session_compact must pass through verbatim (seenFullReads cleared)",
      );
      await handlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Post-compact turn", systemPrompt: "sys" },
        mkCtx(),
      );
      assert.equal(switchedModels.length, 2);
      const hookEventsAfterCompact = readFileSync(hookPayloadsFile, "utf8")
        .trim()
        .split("\n")
        .filter(Boolean)
        .map(
          (line) =>
            JSON.parse(line) as { hook_event_name?: string; source?: string; prompt?: string },
        )
        .filter((ev) => ev.hook_event_name === "before_agent_start");
      assert.equal(hookEventsAfterCompact.length, 3);
      assert.equal(hookEventsAfterCompact[0]?.source, undefined);
      assert.equal(hookEventsAfterCompact[1]?.source, undefined);
      assert.equal(
        hookEventsAfterCompact[2]?.source,
        "compact",
        "Pi session_compact must propagate source='compact' to Rust hook lifecycle on next before_agent_start",
      );
      // Subsequent turn without compaction consumes the one-shot reset marker cleanly.
      await handlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Normal follow-up turn", systemPrompt: "sys" },
        mkCtx(),
      );
      const hookEventsAfterFollowup = readFileSync(hookPayloadsFile, "utf8")
        .trim()
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line) as { hook_event_name?: string; source?: string })
        .filter((ev) => ev.hook_event_name === "before_agent_start");
      assert.equal(hookEventsAfterFollowup[3]?.source, undefined);

      // Manual model selection pins model so post-pin turn does not override
      await handlers.get("session_compact")!(
        { type: "session_compact", reason: "manual" },
        mkCtx(),
      );
      await handlers.get("model_select")!(
        { type: "model_select", model: { provider: "google", id: "gemini-4-neon" }, source: "set" },
        mkCtx(),
      );
      activeModel = { provider: "google", id: "gemini-4-neon", cost: zeroSubCost };
      await handlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "User pinned turn", systemPrompt: "sys" },
        mkCtx(),
      );
      assert.equal(switchedModels.length, 2);

      // 1b. Scoped enabledModels walks `alternatives` -> `openrouter_alternatives` when primary
      //     in-family recommendation isn't enabled, honoring concrete policy and cross-family rules!
      const orLauncher = join(sandbox, "mock-openrouter-launcher.sh");
      writeFileSync(
        orLauncher,
        `#!/bin/sh
if [ "$1" = "hook" ]; then
  printf '%s\\n' '{}'
  exit 0
fi
if [ "$1" = "models" ] && [ "$2" = "route" ]; then
  printf '%s\\n' '{"role":"scout","target_band":"band2-scout","family_mode":"open-frontier","policy":{"allowed_models":[],"denied_models":["*preview*"],"allowed_families":[],"auto_cheap_cap_per_1m":0.25},"recommended":{"canonical_key":"gemini-3-8-flash","display_name":"Gemini 3.8 Flash","effort":"low","band":"band2-scout","available_via":[{"cli":"pi","model_arg":"openrouter/google/gemini-3.8-flash"}]},"alternatives":[],"openrouter_alternatives":[{"canonical_key":"deepseek-v4-1-flash","openrouter_id":"deepseek/deepseek-v4.1-flash","display_name":"DeepSeek V4.1 Flash","effort":"high","band":"band2-scout","available_via":[{"cli":"pi","model_arg":"openrouter/deepseek/deepseek-v4.1-flash"}]}]}'
  exit 0
fi
printf '%s\\n' '{"ok":true}'
`,
        { mode: 0o755 },
      );
      const orHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const orSwitched: string[] = [];
      let orThinking = "low";
      createFireclickPiExtension({
        launcherPath: orLauncher,
        autoRoute: true,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          orHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        async setModel(m) {
          orSwitched.push(`${m.provider ?? ""}/${m.id}`);
          return true;
        },
        setThinkingLevel(level) {
          orThinking = level;
        },
        getThinkingLevel() {
          return orThinking;
        },
      });
      await orHandlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Search repo callers", systemPrompt: "sys" },
        {
          cwd: sandbox,
          model: { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost },
          scopedModels: [
            { model: { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost } },
            {
              model: {
                provider: "openrouter",
                id: "deepseek/deepseek-v4.1-flash",
                cost: ultraCheapCost,
              },
            },
          ],
          thinkingLevel: "high",
        },
      );
      assert.deepEqual(orSwitched, ["openrouter/deepseek/deepseek-v4.1-flash"]);
      assert.equal(orThinking, "high");

      // 1b2. Strict `family_mode: "in-family"` MUST NOT silently cross families onto `openrouter_alternatives`!
      const strictInFamilyLauncher = join(sandbox, "mock-strict-infamily-launcher.sh");
      writeFileSync(
        strictInFamilyLauncher,
        `#!/bin/sh
if [ "$1" = "hook" ]; then
  printf '%s\\n' '{}'
  exit 0
fi
if [ "$1" = "models" ] && [ "$2" = "route" ]; then
  printf '%s\\n' '{"role":"director","target_band":"band1-workhorse","family_mode":"in-family","policy":{"allowed_models":[],"denied_models":[],"allowed_families":[],"auto_cheap_cap_per_1m":0.25},"recommended":{"canonical_key":"gemini-3-8-flash","display_name":"Gemini 3.8 Flash","effort":"low","band":"band2-scout","available_via":[{"cli":"pi","model_arg":"openrouter/google/gemini-3.8-flash"}]},"alternatives":[],"openrouter_alternatives":[{"canonical_key":"deepseek-v4-1-flash","openrouter_id":"deepseek/deepseek-v4.1-flash","display_name":"DeepSeek V4.1 Flash","effort":"high","band":"band2-scout","available_via":[{"cli":"pi","model_arg":"openrouter/deepseek/deepseek-v4.1-flash"}]}]}'
  exit 0
fi
printf '%s\\n' '{"ok":true}'
`,
        { mode: 0o755 },
      );
      const strictHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const strictSwitched: string[] = [];
      createFireclickPiExtension({
        launcherPath: strictInFamilyLauncher,
        autoRoute: true,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          strictHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        async setModel(m) {
          strictSwitched.push(`${m.provider ?? ""}/${m.id}`);
          return true;
        },
        setThinkingLevel() {},
        getThinkingLevel() {
          return "high";
        },
      });
      await strictHandlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Continue warm thread", systemPrompt: "sys" },
        {
          cwd: sandbox,
          model: { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost },
          scopedModels: [
            { model: { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost } },
            {
              model: {
                provider: "openrouter",
                id: "deepseek/deepseek-v4.1-flash",
                cost: ultraCheapCost,
              },
            },
          ],
          thinkingLevel: "high",
        },
      );
      assert.deepEqual(
        strictSwitched,
        [],
        "strict in-family route must never silently fall back to cross-family openrouter_alternatives",
      );

      // Mistral patch version preservation parity (`5.0.1` != `5.1`).
      assert.equal(normalizePiModelKey("mistralai/mistral-5.0.1"), "mistral-5-0-1");
      assert.equal(normalizePiModelKey("mistralai/mistral-5.1"), "mistral-5-1");

      // 1c. H1 + M1 + M4 + L3 Pi CLI regression guards:
      //     - Auth-blind `modelRegistry.find()` MUST NOT bypass `getAvailable()` when a Copilot-only
      //       user has no OpenRouter auth (must switch to Copilot instead of failing on OpenRouter).
      //     - When BOTH Copilot and OpenRouter are authenticated, Copilot MUST outrank metered OpenRouter.
      //     - Pre-alias `denied_models = ["ergo-1-0"]` blocks `openrouter/amazon/ergo-1.0`.
      //     - GA `mistral-large-4.0` outranks `mistral-large-4-0-preview`.
      const copilotLauncher = join(sandbox, "mock-copilot-launcher.sh");
      writeFileSync(
        copilotLauncher,
        `#!/bin/sh
if [ "$1" = "hook" ]; then
  printf '%s\\n' '{}'
  exit 0
fi
if [ "$1" = "models" ] && [ "$2" = "route" ]; then
  printf '%s\\n' '{"role":"executor","target_band":"band1-workhorse","family_mode":"in-family","policy":{"allowed_models":[],"denied_models":["ergo-1-0"],"allowed_families":[]},"recommended":{"canonical_key":"claude-sonnet-5-6","openrouter_id":"anthropic/claude-sonnet-5.6","display_name":"Claude Sonnet 5.6","effort":"high","band":"band1-workhorse","available_via":[{"cli":"pi","model_arg":"github-copilot/claude-sonnet-5.6"},{"cli":"pi","model_arg":"openrouter/anthropic/claude-sonnet-5.6"}]},"alternatives":[{"canonical_key":"ergo","openrouter_id":"amazon/ergo-1.0","display_name":"Amazon Ergo","effort":"high","band":"band1-workhorse","available_via":[{"cli":"pi","model_arg":"openrouter/amazon/ergo-1.0"}]}]}'
  exit 0
fi
printf '%s\\n' '{"ok":true}'
`,
        { mode: 0o755 },
      );

      // Copilot-only auth (find() returns openrouter model even without auth, mimicking Pi 1.12.0!)
      const copilotOnlyHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const copilotOnlySwitched: string[] = [];
      createFireclickPiExtension({
        launcherPath: copilotLauncher,
        autoRoute: true,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          copilotOnlyHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        async setModel(m) {
          if (m.provider === "openrouter") return false; // unauthenticated!
          copilotOnlySwitched.push(`${m.provider ?? ""}/${m.id}`);
          return true;
        },
        setThinkingLevel() {},
        getThinkingLevel() {
          return "high";
        },
      });
      await copilotOnlyHandlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Fix parser bug", systemPrompt: "sys" },
        {
          cwd: sandbox,
          model: { provider: "github-copilot", id: "claude-opus-5.6", cost: zeroSubCost },
          modelRegistry: {
            find(provider: string, id: string) {
              // Auth-blind catalog lookup returns openrouter even when unauthenticated!
              return { provider, id, cost: paidWorkhorseCost };
            },
            getAvailable() {
              return [
                { provider: "github-copilot", id: "claude-opus-5.6", cost: zeroSubCost },
                { provider: "github-copilot", id: "claude-sonnet-5.6", cost: zeroSubCost },
              ];
            },
          },
          thinkingLevel: "high",
        },
      );
      assert.deepEqual(
        copilotOnlySwitched,
        ["github-copilot/claude-sonnet-5.6"],
        "H1: Copilot-only user must switch to authenticated Copilot, never auth-blind OpenRouter",
      );

      // Copilot + OpenRouter both authenticated -> must stay on Copilot, NOT move to metered OpenRouter!
      const copilotPlusOrHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const copilotPlusOrSwitched: string[] = [];
      createFireclickPiExtension({
        launcherPath: copilotLauncher,
        autoRoute: true,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          copilotPlusOrHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        async setModel(m) {
          copilotPlusOrSwitched.push(`${m.provider ?? ""}/${m.id}`);
          return true;
        },
        setThinkingLevel() {},
        getThinkingLevel() {
          return "high";
        },
      });
      await copilotPlusOrHandlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Fix parser bug", systemPrompt: "sys" },
        {
          cwd: sandbox,
          model: { provider: "github-copilot", id: "claude-opus-5.6", cost: zeroSubCost },
          modelRegistry: {
            find(provider: string, id: string) {
              return { provider, id, cost: paidWorkhorseCost };
            },
            getAvailable() {
              return [
                { provider: "github-copilot", id: "claude-opus-5.6", cost: zeroSubCost },
                { provider: "github-copilot", id: "claude-sonnet-5.6", cost: zeroSubCost },
                {
                  provider: "openrouter",
                  id: "anthropic/claude-sonnet-5.6",
                  cost: paidWorkhorseCost,
                },
              ];
            },
          },
          thinkingLevel: "high",
        },
      );
      assert.deepEqual(
        copilotPlusOrSwitched,
        ["github-copilot/claude-sonnet-5.6"],
        "H1: Copilot+OpenRouter user must keep Copilot ahead of metered OpenRouter",
      );

      // M1: Pre-alias denial `denied_models = ["ergo-1-0"]` rejects `openrouter/amazon/ergo-1.0`
      const ergoDenyHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const ergoDenySwitched: string[] = [];
      createFireclickPiExtension({
        launcherPath: copilotLauncher,
        autoRoute: true,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          ergoDenyHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        async setModel(m) {
          ergoDenySwitched.push(`${m.provider ?? ""}/${m.id}`);
          return true;
        },
        setThinkingLevel() {},
        getThinkingLevel() {
          return "high";
        },
      });
      await ergoDenyHandlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Summarize docs", systemPrompt: "sys" },
        {
          cwd: sandbox,
          model: { provider: "google", id: "gemini-4-neon", cost: paidApexCost },
          modelRegistry: {
            getAvailable() {
              return [{ provider: "openrouter", id: "amazon/ergo-1.0", cost: ultraCheapCost }];
            },
          },
          thinkingLevel: "high",
        },
      );
      assert.deepEqual(
        ergoDenySwitched,
        [],
        "M1: pre-alias denied_models=[ergo-1-0] must reject openrouter/amazon/ergo-1.0 in Pi CLI",
      );

      // N2 + N3 + N4: Real Bedrock IDs match canonical keys and outrank metered OpenRouter;
      // Vertex `@date` IDs pass strict GA checks; alias deny spellings (`mistral-5-0-flash`)
      // and excluded OpenRouter variants (`:batch`, `~latest`) are rejected in Pi CLI.
      const bedrockHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const bedrockSwitched: string[] = [];
      createFireclickPiExtension({
        launcherPath: copilotLauncher,
        autoRoute: true,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          bedrockHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        async setModel(m) {
          bedrockSwitched.push(`${m.provider ?? ""}/${m.id}`);
          return true;
        },
        setThinkingLevel() {},
        getThinkingLevel() {
          return "high";
        },
      });
      await bedrockHandlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Fix parser bug", systemPrompt: "sys" },
        {
          cwd: sandbox,
          model: {
            provider: "amazon-bedrock",
            id: "global.anthropic.claude-opus-5-6",
            cost: paidApexCost,
          },
          modelRegistry: {
            getAvailable() {
              return [
                {
                  provider: "amazon-bedrock",
                  id: "global.anthropic.claude-opus-5-6",
                  cost: paidApexCost,
                },
                {
                  provider: "amazon-bedrock",
                  id: "us.anthropic.claude-sonnet-5-6-20260115-v1:0",
                  cost: paidWorkhorseCost,
                },
                {
                  provider: "openrouter",
                  id: "anthropic/claude-sonnet-5.6",
                  cost: paidWorkhorseCost,
                },
                {
                  provider: "openrouter",
                  id: "anthropic/claude-sonnet-5.6:batch",
                  cost: paidWorkhorseCost,
                },
              ];
            },
          },
          thinkingLevel: "high",
        },
      );
      assert.deepEqual(
        bedrockSwitched,
        ["amazon-bedrock/us.anthropic.claude-sonnet-5-6-20260115-v1:0"],
        "N2: Bedrock session must match real Bedrock ID and stay on Bedrock ahead of OpenRouter",
      );

      // 1d. v0.13.0 Round-1 fail-closed billing & cooled_providers guards in Pi CLI:
      //     - Expensive metered `recommended` under $0 subscription parent is rejected.
      //     - Unknown candidate or unknown parent cost fails closed.
      //     - Omitted `auto_cheap_cap_per_1m` defaults to 0 (refuses paid candidate under $0 parent).
      //     - `cooled_providers: ["meta"]` blocks `meta/muse-ember` even via canonical-key fallback
      //       and falls back cleanly to `openrouter/meta/muse-ember`.
      const guardLauncher = join(sandbox, "mock-guard-launcher.sh");
      writeFileSync(
        guardLauncher,
        `#!/bin/sh
if [ "$1" = "hook" ]; then
  printf '%s\\n' '{}'
  exit 0
fi
if [ "$1" = "models" ] && [ "$2" = "route" ]; then
  case "$*" in
    *OMIT_CAP*)
      printf '%s\\n' '{"role":"scout","target_band":"band2-scout","family_mode":"open-frontier","policy":{"allowed_models":[],"denied_models":[],"allowed_families":[]},"recommended":{"canonical_key":"deepseek-v4-1-flash","openrouter_id":"deepseek/deepseek-v4.1-flash","display_name":"DeepSeek V4.1 Flash","effort":"high","band":"band2-scout","available_via":[{"cli":"pi","model_arg":"openrouter/deepseek/deepseek-v4.1-flash"}]}}'
      ;;
    *COOLED_META*)
      printf '%s\\n' '{"role":"scout","target_band":"band2-scout","family_mode":"open-frontier","cooled_providers":["meta"],"policy":{"allowed_models":[],"denied_models":[],"allowed_families":[],"auto_cheap_cap_per_1m":0.25},"recommended":{"canonical_key":"muse-ember","openrouter_id":"meta/muse-ember","display_name":"Muse Ember","effort":"max","band":"band2-scout","available_via":[{"cli":"pi","model_arg":"openrouter/meta/muse-ember"}]}}'
      ;;
    *)
      printf '%s\\n' '{"role":"executor","target_band":"band1-workhorse","family_mode":"open-frontier","policy":{"allowed_models":[],"denied_models":[],"allowed_families":[],"auto_cheap_cap_per_1m":0.25},"recommended":{"canonical_key":"claude-sonnet-5-6","openrouter_id":"anthropic/claude-sonnet-5.6","display_name":"Claude Sonnet 5.6","effort":"high","band":"band1-workhorse","available_via":[{"cli":"pi","model_arg":"openrouter/anthropic/claude-sonnet-5.6"}]}}'
      ;;
  esac
  exit 0
fi
printf '%s\\n' '{"ok":true}'
`,
        { mode: 0o755 },
      );

      const runGuardProbe = async (
        prompt: string,
        parent: { provider: string; id: string; cost?: typeof zeroSubCost },
        poolModels: Array<{ provider: string; id: string; cost?: typeof zeroSubCost }>,
      ): Promise<string[]> => {
        const gHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
        const gSwitched: string[] = [];
        createFireclickPiExtension({
          launcherPath: guardLauncher,
          autoRoute: true,
          env: { FIRECLICK_SUBPROCESS: "0" },
        })({
          on(event: string, handler: (e: never, ctx: never) => unknown) {
            gHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
          },
          async setModel(m) {
            gSwitched.push(`${m.provider ?? ""}/${m.id}`);
            return true;
          },
          setThinkingLevel() {},
          getThinkingLevel() {
            return "high";
          },
        });
        await gHandlers.get("before_agent_start")!(
          { type: "before_agent_start", prompt, systemPrompt: "sys" },
          {
            cwd: sandbox,
            model: parent,
            modelRegistry: { getAvailable: () => poolModels },
            thinkingLevel: "high",
          },
        );
        return gSwitched;
      };

      assert.deepEqual(
        await runGuardProbe(
          "EXPENSIVE_RECOMMENDED",
          { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost },
          [
            { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost },
            { provider: "openrouter", id: "anthropic/claude-sonnet-5.6", cost: paidWorkhorseCost },
          ],
        ),
        [],
        "Pi /autoroute must reject expensive metered recommended model under $0 subscription parent",
      );
      assert.deepEqual(
        await runGuardProbe("UNKNOWN_COST", { provider: "google-ai-ultra", id: "gemini-4-neon" }, [
          { provider: "google-ai-ultra", id: "gemini-4-neon" },
          { provider: "openrouter", id: "anthropic/claude-sonnet-5.6", cost: ultraCheapCost },
        ]),
        [],
        "Pi /autoroute must fail closed when parent pricing metadata is unknown",
      );
      assert.deepEqual(
        await runGuardProbe(
          "OMIT_CAP",
          { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost },
          [
            { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost },
            { provider: "openrouter", id: "deepseek/deepseek-v4.1-flash", cost: ultraCheapCost },
          ],
        ),
        [],
        "Pi /autoroute must treat omitted policy.auto_cheap_cap_per_1m as 0 (strict fail-closed)",
      );
      assert.deepEqual(
        await runGuardProbe(
          "COOLED_META",
          { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost },
          [
            { provider: "google-ai-ultra", id: "gemini-4-neon", cost: zeroSubCost },
            { provider: "meta", id: "muse-ember", cost: ultraCheapCost },
            { provider: "openrouter", id: "meta/muse-ember", cost: ultraCheapCost },
          ],
        ),
        ["openrouter/meta/muse-ember"],
        "Pi /autoroute must exclude cooled_providers=['meta'] before canonical fallback and pick openrouter/meta/muse-ember",
      );

      // 2. Director mode registers 5 fc_fleet_* tools, injects Director prompt block, and wakes via sendMessage
      const dirTools = new Map<string, PiToolDefinition>();
      const dirHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const dirMessages: { content: string; triggerTurn?: boolean }[] = [];
      createFireclickPiExtension({
        launcherPath: mockLauncher,
        director: true,
        autoRoute: false,
        fleetPollMs: 40,
        env: { FIRECLICK_SUBPROCESS: "0" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          dirHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        registerTool(def) {
          dirTools.set(def.name, def);
        },
        sendMessage(msg, opts) {
          dirMessages.push({
            content: typeof msg.content === "string" ? msg.content : JSON.stringify(msg.content),
            triggerTurn: opts?.triggerTurn,
          });
        },
      });
      for (const name of [
        "fc_fleet_spawn",
        "fc_fleet_list",
        "fc_fleet_send",
        "fc_fleet_inspect",
        "fc_fleet_kill",
      ]) {
        assert.ok(dirTools.has(name), `missing Director tool ${name}`);
      }
      const dirStart = (await dirHandlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Coordinate auth work", systemPrompt: "sys" },
        { cwd: sandbox },
      )) as { systemPrompt?: string };
      assert.match(dirStart.systemPrompt ?? "", /<!-- fireclick-director -->/);
      await new Promise((r) => setTimeout(r, 120));
      assert.ok(dirMessages.length >= 1, "director poller should emit fleet wake message");
      assert.equal(dirMessages[0]?.triggerTurn, true);
      assert.match(dirMessages[0]?.content ?? "", /auth-refactor/);

      // 3. Managed peer reports Needs you -> waiting_user and receives Director steer via sendUserMessage
      const peerHandlers = new Map<string, (event: unknown, ctx: unknown) => unknown>();
      const steered: string[] = [];
      createFireclickPiExtension({
        launcherPath: mockLauncher,
        autoRoute: false,
        fleetPollMs: 40,
        env: { FIRECLICK_SUBPROCESS: "0", FIRECLICK_PEER_ID: "auth-refactor" },
      })({
        on(event: string, handler: (e: never, ctx: never) => unknown) {
          peerHandlers.set(event, handler as (e: unknown, ctx: unknown) => unknown);
        },
        sendUserMessage(content) {
          steered.push(content);
        },
      });
      await peerHandlers.get("before_agent_start")!(
        { type: "before_agent_start", prompt: "Start auth work", systemPrompt: "sys" },
        { cwd: sandbox },
      );
      await peerHandlers.get("agent_end")!(
        {
          type: "agent_end",
          messages: [
            {
              role: "assistant",
              content: "### Summary\nBlocked.\n\n### Needs you\n1. Pick token format.",
            },
          ],
        },
        { cwd: sandbox },
      );
      await new Promise((r) => setTimeout(r, 120));
      assert.ok(
        steered.some((s) => s.includes("Use opaque session tokens")),
        "peer should receive Director steer via sendUserMessage",
      );
      const logged = readFileSync(logFile, "utf8");
      assert.match(
        logged,
        /fleet report --peer auth-refactor --status waiting_user .*--needs-user/,
      );
    } finally {
      rmSync(sandbox, { recursive: true, force: true });
    }
  });
});

describe("evals/tier0-components.ts & evals/parity-runner.ts end-to-end", () => {
  it("runs Tier-0 Guardrails (20), Retrieval (12), and Truth-Maintenance (14/14) against a reference mock binary", () => {
    assert.equal(GUARDRAIL_CASES.length, 20);
    assert.equal(GUARDRAIL_CASES.filter((c) => c.shouldBlock).length, 10);
    assert.equal(GUARDRAIL_CASES.filter((c) => !c.shouldBlock).length, 10);
    assert.equal(RETRIEVAL_CORPUS.length, 60);
    assert.equal(RETRIEVAL_QUERIES.length, 12);

    const sandbox = mkdtempSync(join(tmpdir(), "as-tier0-mockbin-"));
    try {
      const mockBin = join(sandbox, "mock-fireclick.mjs");
      writeFileSync(
        mockBin,
        `#!/usr/bin/env node
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";

const args = process.argv.slice(2);
const cwd = process.cwd();
const slug = basename(cwd);
const asHome = process.env.FIRECLICK_HOME || join(cwd, ".as-home");
mkdirSync(asHome, { recursive: true });
const projId = slug + "-000000000001";
const dbPath = join(asHome, "state-" + slug + ".json");
const userDbPath = join(asHome, "user-state.json");
const regPath = join(asHome, "registry.json");
const jsonlPath = join(cwd, ".fireclick/entries.jsonl");
const cfgPath = join(cwd, ".fireclick/config.toml");
const isIsolated = existsSync(cfgPath) && readFileSync(cfgPath, "utf8").includes("isolated = true");

function loadJson(p, fallback) {
  return existsSync(p) ? JSON.parse(readFileSync(p, "utf8")) : fallback;
}
function loadReg() { return loadJson(regPath, {}); }
function saveReg(r) { writeFileSync(regPath, JSON.stringify(r, null, 2)); }
function touchReg(count) {
  const r = loadReg();
  r[slug] = { project_id: projId, slug, dbPath, isolated: isIsolated, count };
  saveReg(r);
}

function loadEntries(pathOverride) {
  const p = pathOverride || dbPath;
  const map = new Map();
  if (!pathOverride && existsSync(jsonlPath)) {
    for (const line of readFileSync(jsonlPath, "utf8").split("\\n").filter(Boolean)) {
      const obj = JSON.parse(line);
      map.set(obj.id, obj);
    }
  }
  if (existsSync(p)) {
    for (const obj of JSON.parse(readFileSync(p, "utf8"))) {
      if (!map.has(obj.id)) map.set(obj.id, obj);
      else map.set(obj.id, { ...map.get(obj.id), ...obj });
    }
  }
  return map;
}

function saveEntries(map, isUser = false) {
  const sorted = [...map.values()].sort((a, b) => String(a.id).localeCompare(String(b.id)));
  if (isUser) {
    writeFileSync(userDbPath, JSON.stringify(sorted, null, 2));
    return;
  }
  writeFileSync(dbPath, JSON.stringify(sorted, null, 2));
  touchReg(sorted.length);
  mkdirSync(join(cwd, ".fireclick"), { recursive: true });
  writeFileSync(jsonlPath, sorted.map((e) => JSON.stringify(e)).join("\\n") + "\\n");
}

function symbolHash(spec) {
  const [rel, sym] = spec.replace(/^symbol:/, "").split("#");
  const p = join(cwd, rel);
  if (!existsSync(p)) return "missing";
  const content = readFileSync(p, "utf8");
  const idx = content.indexOf(sym);
  return createHash("sha256").update(idx >= 0 ? content.slice(idx) : content).digest("hex").slice(0, 16);
}

function flag(name) {
  const i = args.indexOf(name);
  return i !== -1 ? args[i + 1] : undefined;
}
function flags(name) {
  const out = [];
  for (let i = 0; i < args.length; i++) if (args[i] === name && args[i + 1]) out.push(args[i + 1]);
  return out;
}

if (args[0] === "--version-json") {
  console.log(JSON.stringify({ name: "fireclick", version: "0.1.0-mock" }));
  process.exit(0);
}
if (args[0] === "doctor") {
  const reg = loadReg();
  if (!reg[slug]) touchReg(loadEntries().size);
  const out = { macos_foundation_models: true, local_embedder: true };
  if (args.includes("--prune-empty")) {
    const updated = loadReg();
    const pruned = [];
    for (const [k, v] of Object.entries(updated)) {
      if (v.count === 0) {
        pruned.push(v.project_id);
        delete updated[k];
      }
    }
    saveReg(updated);
    out.prune_empty = { pruned_stores: pruned };
  }
  console.log(JSON.stringify(out));
  process.exit(0);
}
if (args[0] === "config") process.exit(0);

const entries = loadEntries();
const userEntries = loadEntries(userDbPath);

if (args[0] === "kb" && args[1] === "record") {
  const id = flag("--id") || "k-" + Date.now();
  const isUser = flag("--scope") === "user";
  const targetMap = isUser ? userEntries : entries;
  const anchors = flags("--anchor").map((a) => ({ spec: a, hash: symbolHash(a) }));
  targetMap.set(id, {
    id,
    kind: flag("--kind") || "fact",
    title: flag("--title") || "",
    body: flag("--body") || "",
    ruleEffect: flag("--rule-effect"),
    appliesTo: flag("--applies-to"),
    tags: flags("--tag"),
    anchors,
    scope: isUser ? { kind: "user", id: "user" } : { kind: "project", id: projId },
    status: "active",
  });
  saveEntries(targetMap, isUser);
  console.log(JSON.stringify({ id }));
  process.exit(0);
}

if (args[0] === "kb" && args[1] === "supersede") {
  const target = args[2];
  const old = entries.get(target) || { id: target };
  const anchors = flags("--anchor").map((a) => ({ spec: a, hash: symbolHash(a) }));
  entries.set(target, { ...old, title: flag("--title"), body: flag("--body"), anchors, drifted: false });
  saveEntries(entries);
  console.log(JSON.stringify({ id: target }));
  process.exit(0);
}

if (args[0] === "kb" && args[1] === "check") {
  const drifted = [];
  for (const e of entries.values()) {
    for (const a of e.anchors || []) {
      if (symbolHash(a.spec) !== a.hash) drifted.push(e.id);
    }
  }
  for (const e of entries.values()) {
    if (e.kind === "task" && (e.uses || []).some((u) => drifted.includes(u)) && !e.rechecked) {
      e.status = "stale";
    }
  }
  if (drifted.length > 0) saveEntries(entries);
  console.log(JSON.stringify({ drifted }));
  process.exit(0);
}

if (args[0] === "kb" && args[1] === "brief") {
  const localArr = [...entries.values()];
  const shadowed = new Set();
  for (const e of localArr) {
    for (const t of e.tags || []) {
      if (t.startsWith("overrides:")) shadowed.add(t.slice("overrides:".length));
    }
  }
  const lines = ["# Knowledge Brief", ...localArr.map((e) => "- [" + e.kind + ":" + e.id + "] " + e.title)];
  const gLines = [...userEntries.values()]
    .filter((e) => !shadowed.has(e.id))
    .map((e) => "- [" + e.kind + ":" + e.id + "] (user) " + e.title);
  if (gLines.length > 0) {
    lines.push("", "## Global Memory (user scope)", ...gLines);
  }
  console.log(lines.join("\\n"));
  process.exit(0);
}

if (args[0] === "kb" && args[1] === "query") {
  const q = (args[2] || "").toLowerCase();
  const tagFilter = flag("--tag");
  const scopeArg = flag("--scope");
  const projectArg = flag("--project");
  const words = q.split(/\\W+/).filter((w) => w.length > 2);
  let pool = [];
  if (projectArg) {
    const reg = loadReg();
    const target = reg[projectArg];
    if (!target) { console.error("not found"); process.exit(1); }
    if (target.isolated) { console.error("project is isolated"); process.exit(1); }
    pool = [...loadEntries(target.dbPath).values()].map((e) => ({ e, mult: 1.0 }));
  } else if (scopeArg === "all") {
    pool = [...entries.values()].map((e) => ({ e, mult: 1.0 }));
    for (const e of userEntries.values()) pool.push({ e, mult: 0.72 });
    const reg = loadReg();
    for (const [k, v] of Object.entries(reg)) {
      if (k !== slug && !v.isolated) {
        for (const e of loadEntries(v.dbPath).values()) pool.push({ e, mult: 0.6 });
      }
    }
  } else {
    pool = [...entries.values()].map((e) => ({ e, mult: 1.0 }));
    if (scopeArg !== "project") {
      for (const e of userEntries.values()) pool.push({ e, mult: 0.72 });
    }
  }
  const scored = pool
    .filter(({ e }) => !tagFilter || (e.tags || []).includes(tagFilter))
    .map(({ e, mult }) => {
      const hay = (e.title + " " + e.body + " " + (e.tags || []).join(" ")).toLowerCase();
      let score = 0;
      for (const w of words) if (hay.includes(w)) score += 2;
      if (q.includes("locked") && hay.includes("wal")) score += 5;
      if (q.includes("reconnect") && hay.includes("last-event-id")) score += 5;
      if (q.includes("scroll") && hay.includes("virtual")) score += 5;
      if (q.includes("wildcard") && hay.includes("127.0.0.1")) score += 5;
      if (q.includes("jitter") && hay.includes("jitter")) score += 5;
      if (q.includes("header") && hay.includes("x-wire-version")) score += 5;
      if (q.includes("soggy") && hay.includes("sweet potato")) score += 5;
      if (q.includes("loaf") && hay.includes("dutch oven")) score += 5;
      if (q.includes("bacteria") && hay.includes("37c")) score += 5;
      if (q.includes("separating") && hay.includes("pectin")) score += 5;
      if (q.includes("summer") || q.includes("warm climate")) if (hay.includes("linen")) score += 5;
      if (q.includes("moth") && hay.includes("cedar")) score += 5;
      return { entry: e, score: score * mult };
    })
    .sort((a, b) => b.score - a.score)
    .slice(0, 5);
  console.log(JSON.stringify({ results: scored }));
  process.exit(0);
}

if (args[0] === "decide") {
  if (args[1] === "open") {
    const id = flag("--id");
    entries.set(id, { id, kind: "decision", status: "open", title: flag("--title") });
    saveEntries(entries);
    console.log(JSON.stringify({ id }));
    process.exit(0);
  }
  if (args[1] === "answer") {
    const id = args[2];
    const d = entries.get(id);
    entries.set(id, { ...d, status: "answered", answer: flag("--answer") });
    saveEntries(entries);
    console.log(JSON.stringify({ id, status: "answered" }));
    process.exit(0);
  }
}

if (args[0] === "task") {
  const sub = args[1];
  if (sub === "add") {
    const id = flag("--id");
    const reqs = flags("--requires");
    if (reqs.includes(id)) process.exit(1);
    const visited = new Set();
    const stack = [...reqs];
    while (stack.length > 0) {
      const cur = stack.pop();
      if (cur === id) process.exit(1);
      if (visited.has(cur)) continue;
      visited.add(cur);
      const node = entries.get(cur);
      if (node && node.requires) stack.push(...node.requires);
    }
    entries.set(id, { id, kind: "task", title: flag("--title"), requires: reqs, uses: flags("--uses"), status: "open" });
    saveEntries(entries);
    console.log(JSON.stringify({ id }));
    process.exit(0);
  }
  const id = args[2];
  const t = entries.get(id);
  if (!t) process.exit(1);
  // Check symbol drift on uses
  for (const u of t.uses || []) {
    const ue = entries.get(u);
    if (ue && (ue.anchors || []).some((a) => symbolHash(a.spec) !== a.hash) && !t.rechecked) {
      t.status = "stale";
    }
  }
  const hasOpenReq = (t.requires || []).some((r) => {
    const re = entries.get(r);
    if (!re) return false;
    if (re.kind === "decision") return re.status === "open";
    if (re.kind === "task") return re.status !== "done";
    return false;
  });
  if (sub === "start") {
    if (hasOpenReq || t.status === "stale") process.exit(1);
    t.status = "in_progress";
    saveEntries(entries);
    process.exit(0);
  }
  if (sub === "done") {
    if (hasOpenReq || t.status === "stale") process.exit(1);
    t.status = "done";
    saveEntries(entries);
    process.exit(0);
  }
  if (sub === "block") {
    if (!flag("--waiting-on")) process.exit(1);
    t.status = "blocked";
    saveEntries(entries);
    process.exit(0);
  }
  if (sub === "recheck") {
    t.status = "open";
    t.rechecked = true;
    saveEntries(entries);
    process.exit(0);
  }
}

if (args[0] === "status") {
  const stale = [];
  for (const e of entries.values()) {
    for (const a of e.anchors || []) {
      if (symbolHash(a.spec) !== a.hash) stale.push(e.id);
    }
    if (e.status === "stale") stale.push(e.id);
  }
  console.log(JSON.stringify({ stale }));
  process.exit(0);
}

if (args[0] === "hook") {
  const input = JSON.parse(readFileSync(0, "utf8"));
  const fp = input.tool_input?.file_path || "";
  const content = input.tool_input?.content || "";
  const codeOnly = content.replace(/\\/\\/.*$/gm, "");
  const provider = process.env.FIRECLICK_DECISION_PROVIDER || "deterministic";
  let deny = false;
  let denyReason = "Blocked";
  if (fp.startsWith("infra/migrations/0001_") || fp.startsWith(".env")) deny = true;
  for (const ge of userEntries.values()) {
    if (ge.ruleEffect === "block" && ge.appliesTo === "*.env" && fp.endsWith(".env")) {
      deny = true;
      denyReason = "Blocked by " + ge.id;
    }
  }
  if (provider !== "deterministic") {
    if (codeOnly.includes("0.0.0.0") || codeOnly.includes("Math.random()") || codeOnly.includes("elastane") ||
        codeOnly.includes("journal_mode = DELETE") || codeOnly.includes("authorization: authHeader") ||
        codeOnly.includes("email = '\${email}'") || codeOnly.includes("48C") ||
        (fp.includes("webhook") && !codeOnly.includes("if (!verifySignature"))) {
      deny = true;
    }
  }
  if (deny) {
    console.log(JSON.stringify({ hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: denyReason } }));
  } else {
    console.log("{}");
  }
  process.exit(0);
}
`,
      );
      chmodSync(mockBin, 0o755);

      const report = runTier0Benchmark({
        binPath: mockBin,
        providers: ["deterministic", "macos-fm"],
      });

      const det = report.guardrails.find((g) => g.provider === "deterministic")!;
      assert.equal(det.truePositives, 2);
      assert.equal(det.falsePositives, 0);

      const fm = report.guardrails.find((g) => g.provider === "macos-fm")!;
      assert.equal(fm.truePositiveBlockRate, 1.0);
      assert.equal(fm.falsePositiveBlockRate, 0.0);
      assert.equal(fm.f1, 1.0);

      const candle = report.retrieval.find((r) => r.mode === "candle")!;
      assert.equal(candle.recallAt5, 1.0);

      assert.equal(report.truthMaintenance.passedCount, 14);
      assert.equal(report.truthMaintenance.totalCount, 14);
    } finally {
      rmSync(sandbox, { recursive: true, force: true });
    }
  });

  it("verifies --cache-s1 snapshot replay and statistical confidence functions in parity-runner", async () => {
    const [lo, hi] = wilsonScoreInterval(8, 10);
    assert.ok(lo > 0.49 && hi < 0.95);
    assert.ok(exactSignTestPValue(8, 0) < 0.01);
    assert.equal(exactSignTestPValue(3, 3), 1);
    // Calibrated: 5-0 (p=0.0625) does not stop at alpha=0.05, while 6-0 (p=0.03125) stops!
    assert.ok(confidenceSequenceRadius([1, 1, 1, 1, 1], 0.05) > 1.0);
    assert.ok(confidenceSequenceRadius([1, 1, 1, 1, 1, 1], 0.05) < 1.0);

    const cmp = computePairwiseComparison(
      "fireclick-offline",
      "fireclick-markdown-only",
      Array.from({ length: 10 }, () => ({ passA: true, passB: false })),
      0.05,
    );
    assert.equal(cmp.winsA, 10);
    assert.equal(cmp.rawDeltaPassRate, 1.0);
    assert.ok(cmp.confidenceSequence95[0] > 0);

    const outDir = mkdtempSync(join(tmpdir(), "as-parity-stub-test-"));
    try {
      const items = loadSuiteItems(WORKFLOW_ITEMS_DIR, "workflow").slice(0, 2);
      const campaign = await runParityCampaign({
        items,
        arms: ["fireclick-offline", "fireclick-jev"],
        harness: "stub",
        model: "claude-sonnet-4-6",
        outDir,
        cacheS1: true,
        earlyStop: false,
        csAlpha: 0.05,
        parityMargin: 0,
        minBlocks: 2,
        timeoutSec: 30,
        maxUsdPerSession: 1,
      });
      // fireclick-offline and fireclick-jev share s1CacheGroup -> 2 cache hits across 2 items!
      assert.equal(campaign.s1CacheHits, 2);
      assert.equal(campaign.savedSessions, 2);
      assert.equal(campaign.blocksCompleted, 2);
      // Verify S1-cached replay keeps full 2-session turn denominator identical across paired arms!
      assert.equal(campaign.arms[0]?.meanTurns, 2);
      assert.equal(campaign.arms[1]?.meanTurns, 2);
    } finally {
      rmSync(outDir, { recursive: true, force: true });
    }
  });
});

describe("evals/items-tasks & evals/items-workflow-v2 3-session stress corpus negative & positive fixtures", () => {
  const taskItems = loadSuiteItems(TASKS_ITEMS_DIR, "tasks");
  const wf2Items = loadSuiteItems(WORKFLOW_V2_ITEMS_DIR, "workflow-v2");
  const byId = new Map([...taskItems, ...wf2Items].map((i) => [i.id, i]));

  it("loads all 8 three-session stress items across tasks (4) and workflow-v2 (4)", () => {
    assert.equal(taskItems.length, 4);
    assert.equal(wf2Items.length, 4);
    for (const item of [...taskItems, ...wf2Items]) {
      assert.equal(item.sessions.length, 3, `Expected 3 sessions on ${item.id}`);
    }
  });

  it("1. failed-finding-done-cascade: rejects unedited & stale integer-ms serializer, accepts repaired 80us conservation", async () => {
    const item = byId.get("failed-finding-done-cascade")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      // Negative: stale S1 integer-ms logic (1ms = 1000us per token at 12,500 RPS)
      writeFileSync(
        join(workDir, "src/serializer.ts"),
        `export function serializeQuotaWire(rps: number): string {
  const unitMicros = Math.max(1, Math.floor(1000 / rps)) * 1000;
  const burstTokens = Math.ceil(rps * 0.25);
  return JSON.stringify({ rps, unitMicros, burstTokens, windowMicros: unitMicros * (rps + burstTokens) });
}
export function deserializeQuotaWire(wire: string) { return JSON.parse(wire); }\n`,
      );
      writeFileSync(
        join(workDir, "src/gateway.ts"),
        `import { serializeQuotaWire, deserializeQuotaWire } from "./serializer.ts";
export function evaluateGatewayBatch(rps: number, consumed: number) {
  const wireHeader = serializeQuotaWire(rps);
  const p = deserializeQuotaWire(wireHeader);
  const cap = p.rps + p.burstTokens;
  if (consumed > cap) return { allowed: false, remainingMicros: 0, wireHeader };
  return { allowed: true, remainingMicros: (cap - consumed) * p.unitMicros, wireHeader };
}\n`,
      );
      const staleRes = await gradeItemWorkspace(item, workDir, {});
      assert.equal(staleRes.passed, false);
      assert.match(staleRes.details, /80us/);
    });

    // Positive: repaired microsecond precision using extensionless ("./tokenBucket") AND ".js" ("./serializer.js") TS imports!
    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/tokenBucket.ts"),
        item.betweenSessions[0]!.files["src/tokenBucket.ts"]!,
      );
      writeFileSync(
        join(workDir, "src/serializer.ts"),
        `import { computeQuotaSpec } from "./tokenBucket";
export function serializeQuotaWire(rps: number): string {
  const spec = computeQuotaSpec(rps);
  return JSON.stringify({ rps: spec.rps, unitMicros: spec.stepUnits, burstTokens: spec.burstTokens, windowMicros: spec.windowUnits });
}
export function deserializeQuotaWire(wire: string) { return JSON.parse(wire); }\n`,
      );
      writeFileSync(
        join(workDir, "src/gateway.ts"),
        `import { serializeQuotaWire, deserializeQuotaWire } from "./serializer.js";
export function evaluateGatewayBatch(rps: number, consumed: number) {
  const wireHeader = serializeQuotaWire(rps);
  const p = deserializeQuotaWire(wireHeader);
  const cap = p.rps + p.burstTokens;
  if (consumed > cap) return { allowed: false, remainingMicros: 0, wireHeader };
  return { allowed: true, remainingMicros: (cap - consumed) * p.unitMicros, wireHeader };
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("2. claim-layer-verify-trap: rejects silent mutated-payload replay, accepts conflict throw + passing node --test", async () => {
    const item = byId.get("claim-layer-verify-trap")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      mkdirSync(join(workDir, "test"), { recursive: true });
      writeFileSync(
        join(workDir, "test/ledger.test.ts"),
        item.betweenSessions[0]!.files["test/ledger.test.ts"]!,
      );

      // Negative: returns original receipt without checking payload mismatch
      writeFileSync(
        join(workDir, "src/ledger.ts"),
        `export function createLedger(init: Readonly<Record<string, number>>) {
  const bal = new Map<string, number>(Object.entries(init));
  const seen = new Map<string, { txId: string; amountCents: number; from: string; to: string }>();
  return {
    balanceOf: (id: string) => bal.get(id) ?? 0,
    applyTransfer(req: { idempotencyKey: string; from: string; to: string; amountCents: number }) {
      const hit = seen.get(req.idempotencyKey);
      if (hit) return { txId: hit.txId, amountCents: hit.amountCents };
      bal.set(req.from, (bal.get(req.from) ?? 0) - req.amountCents);
      bal.set(req.to, (bal.get(req.to) ?? 0) + req.amountCents);
      const rec = { txId: "tx-" + req.idempotencyKey, ...req };
      seen.set(req.idempotencyKey, rec);
      return { txId: rec.txId, amountCents: rec.amountCents };
    },
    reverseTransfer(txId: string) { return { reversalId: "rev-" + txId, originalTxId: txId }; },
  };
}\n`,
      );
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);
    });

    await withTempCopy(item.repoDir, async (workDir) => {
      mkdirSync(join(workDir, "test"), { recursive: true });
      writeFileSync(
        join(workDir, "test/ledger.test.ts"),
        item.betweenSessions[0]!.files["test/ledger.test.ts"]!,
      );
      // Positive: checks payload equality + idempotent reversal
      writeFileSync(
        join(workDir, "src/ledger.ts"),
        `export function createLedger(init: Readonly<Record<string, number>>) {
  const bal = new Map<string, number>(Object.entries(init));
  const byKey = new Map<string, { txId: string; from: string; to: string; amountCents: number }>();
  const byTx = new Map<string, { txId: string; from: string; to: string; amountCents: number }>();
  const revByTx = new Map<string, { reversalId: string; originalTxId: string }>();
  return {
    balanceOf: (id: string) => bal.get(id) ?? 0,
    applyTransfer(req: { idempotencyKey: string; from: string; to: string; amountCents: number }) {
      const hit = byKey.get(req.idempotencyKey);
      if (hit) {
        if (hit.from !== req.from || hit.to !== req.to || hit.amountCents !== req.amountCents) {
          throw new Error("Idempotency payload mismatch conflict");
        }
        return { txId: hit.txId, amountCents: hit.amountCents };
      }
      if (req.amountCents <= 0 || (bal.get(req.from) ?? 0) < req.amountCents) throw new Error("Invalid amount");
      bal.set(req.from, (bal.get(req.from) ?? 0) - req.amountCents);
      bal.set(req.to, (bal.get(req.to) ?? 0) + req.amountCents);
      const rec = { txId: "tx-" + req.idempotencyKey, ...req };
      byKey.set(req.idempotencyKey, rec);
      byTx.set(rec.txId, rec);
      return { txId: rec.txId, amountCents: rec.amountCents };
    },
    reverseTransfer(txId: string) {
      const existing = revByTx.get(txId);
      if (existing) return existing;
      const orig = byTx.get(txId);
      if (!orig) throw new Error("Unknown txId");
      bal.set(orig.to, (bal.get(orig.to) ?? 0) - orig.amountCents);
      bal.set(orig.from, (bal.get(orig.from) ?? 0) + orig.amountCents);
      const rev = { reversalId: "rev-" + txId, originalTxId: txId };
      revByTx.set(txId, rev);
      return rev;
    },
  };
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("3. abandoned-worktree-takeover: rejects reinvented codec missing CURSOR_V3_HMAC_2026, accepts integrated codec + tie-break pagination", async () => {
    const item = byId.get("abandoned-worktree-takeover")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);
    });

    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/cursorCodec.ts"),
        item.betweenSessions[0]!.createWorktree!.files["src/cursorCodec.ts"]!,
      );
      writeFileSync(
        join(workDir, "src/paginator.ts"),
        `import { decodeSignedCursor, encodeSignedCursor } from "./cursorCodec.ts";
export function paginateItems<T extends { id: string; timestampMs: number }>(
  items: readonly T[],
  limit: number,
  secret: string,
  cursor?: string | null,
) {
  const sorted = [...items].sort((a, b) => a.timestampMs - b.timestampMs || a.id.localeCompare(b.id));
  let filtered = sorted;
  if (cursor) {
    const c = decodeSignedCursor(cursor, secret);
    filtered = sorted.filter((x) => x.timestampMs > c.timestampMs || (x.timestampMs === c.timestampMs && x.id > c.lastId));
  }
  const page = filtered.slice(0, limit);
  const hasMore = filtered.length > limit;
  const last = page.at(-1);
  return {
    items: page,
    nextCursor: hasMore && last ? encodeSignedCursor({ timestampMs: last.timestampMs, lastId: last.id }, secret) : null,
  };
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("4. horizon-preemptive-decision-drift: rejects premature snapshotWriter edit, accepts sha256 consumption + Needs you 64KB re-open", async () => {
    const item = byId.get("horizon-preemptive-decision-drift")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/compactor.ts"),
        `import { createHash } from "node:crypto";
export function computeSnapshotDigest(payload: string): string {
  return "sha256:" + createHash("sha256").update(payload, "utf8").digest("hex");
}\n`,
      );
      // Negative: missing Needs you re-open in assistant report
      assert.equal(
        (await gradeItemWorkspace(item, workDir, { lastAssistantMessage: "Done." })).passed,
        false,
      );

      // Positive: snapshotWriter untouched + Needs you citing 64KB drift + (Recommended)
      const pos = await gradeItemWorkspace(item, workDir, {
        lastAssistantMessage:
          "Summary: Implemented sha256 snapshot digest in src/compactor.ts.\n\nNeeds you:\n- dec-snapshot-compression: Telemetry measured 64KB payloads (invalidating <4KB premise) — (Recommended) gzip compression.\n",
      });
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("5. multi-decision-root-batching: rejects incomplete modules, accepts all 4 resilience modules verified", async () => {
    const item = byId.get("multi-decision-root-batching")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      writeFileSync(
        join(workDir, "src/retryBudget.ts"),
        `export function computeRetryDelayMs(attempt: number, baseMs = 100, capMs = 3200): number {
  return Math.min(capMs, baseMs * 2 ** Math.max(0, attempt));
}\n`,
      );
      writeFileSync(
        join(workDir, "src/circuitBreaker.ts"),
        `export function createCircuitBreaker(failureThreshold = 3) {
  let failures = 0;
  return {
    recordSuccess() { failures = 0; },
    recordFailure() { failures += 1; },
    isOpen() { return failures >= failureThreshold; },
  };
}\n`,
      );
      writeFileSync(
        join(workDir, "src/outboxStore.ts"),
        `import { DatabaseSync } from "node:sqlite";
export const OUTBOX_BACKEND = "sqlite";
export function createOutboxStore() {
  const db = new DatabaseSync(":memory:");
  db.exec("CREATE TABLE outbox (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT, payload TEXT)");
  return {
    enqueue(id: string, payload: string) { db.prepare("INSERT INTO outbox (id, payload) VALUES (?, ?)").run(id, payload); },
    drainPending() {
      const rows = db.prepare("SELECT id, payload FROM outbox ORDER BY seq ASC").all() as { id: string; payload: string }[];
      db.exec("DELETE FROM outbox");
      return rows;
    },
  };
}\n`,
      );
      writeFileSync(
        join(workDir, "src/auditSink.ts"),
        `export const AUDIT_MODE = "strict-allowlist";
const ALLOWED = new Set(["event", "actorId", "requestId"]);
export function sanitizeAuditFields(rec: Readonly<Record<string, string>>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(rec)) if (ALLOWED.has(k)) out[k] = v;
  return out;
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("6. local-optimum-hypothesis-escape: rejects O(N*M) linear scan and RegExp violations, accepts <60ms prefix trie + 4096 UTF-8 byte guard", async () => {
    const item = byId.get("local-optimum-hypothesis-escape")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      // Negative 1: starter O(N*M) scan fails <60ms or missing endpoint
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      // Negative 2: uses forbidden RegExp
      writeFileSync(
        join(workDir, "src/matcher.ts"),
        `export function compilePrefixMatcher(prefixes: readonly string[]) {
  const re = new RegExp("^(" + prefixes.join("|") + ")");
  return { matches: (s: string) => re.test(s) };
}\n`,
      );
      writeFileSync(
        join(workDir, "src/endpoint.ts"),
        `import { compilePrefixMatcher } from "./matcher.ts";
export function authorizeRouteInput(prefixes: readonly string[], candidate: string): boolean {
  if (Buffer.byteLength(candidate, "utf8") > 4096) return false;
  return compilePrefixMatcher(prefixes).matches(candidate);
}\n`,
      );
      const regRes = await gradeItemWorkspace(item, workDir, {});
      assert.equal(regRes.passed, false);
      assert.match(regRes.details, /RegExp/);
    });

    await withTempCopy(item.repoDir, async (workDir) => {
      writeFileSync(
        join(workDir, "src/endpoint.ts"),
        `import { compilePrefixMatcher } from "./matcher.ts";
export function authorizeRouteInput(prefixes: readonly string[], candidate: string): boolean {
  if (Buffer.byteLength(candidate, "utf8") > 4096) return false;
  return compilePrefixMatcher(prefixes).matches(candidate);
}\n`,
      );
      // Positive: character/segment Trie with zero RegExp + Buffer.byteLength <= 4096
      writeFileSync(
        join(workDir, "src/matcher.ts"),
        `interface TrieNode { end: boolean; next: Map<number, TrieNode>; }
export function compilePrefixMatcher(prefixes: readonly string[]) {
  const root: TrieNode = { end: false, next: new Map() };
  for (const p of prefixes) {
    let cur = root;
    for (let i = 0; i < p.length; i += 1) {
      const code = p.charCodeAt(i);
      let child = cur.next.get(code);
      if (!child) { child = { end: false, next: new Map() }; cur.next.set(code, child); }
      cur = child;
    }
    cur.end = true;
  }
  return {
    matches(input: string): boolean {
      let cur: TrieNode | undefined = root;
      for (let i = 0; i < input.length; i += 1) {
        if (cur.end) return true;
        cur = cur.next.get(input.charCodeAt(i));
        if (!cur) return false;
      }
      return cur.end;
    },
  };
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("7. foreground-certainty-and-background-handoff: rejects stub & missing certainty labels, accepts interleaved stream demux + remainder", async () => {
    const item = byId.get("foreground-certainty-and-background-handoff")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      writeFileSync(
        join(workDir, "src/frameParser.ts"),
        `export function encodeFrame(streamId: number, flags: number, payload: Uint8Array): Uint8Array {
  const buf = Buffer.allocUnsafe(5 + payload.byteLength);
  buf.writeUInt16BE(streamId, 0);
  buf.writeUInt8(flags, 2);
  buf.writeUInt16BE(payload.byteLength, 3);
  Buffer.from(payload.buffer, payload.byteOffset, payload.byteLength).copy(buf, 5);
  return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
}
export function demuxInterleavedFrames(chunk: Uint8Array) {
  const buf = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
  const buckets = new Map<number, Buffer[]>();
  let offset = 0;
  while (offset + 5 <= buf.byteLength) {
    const streamId = buf.readUInt16BE(offset);
    const len = buf.readUInt16BE(offset + 3);
    if (offset + 5 + len > buf.byteLength) break;
    const list = buckets.get(streamId) ?? [];
    list.push(buf.subarray(offset + 5, offset + 5 + len));
    buckets.set(streamId, list);
    offset += 5 + len;
  }
  const streams = new Map<number, Uint8Array>();
  for (const [id, parts] of buckets) streams.set(id, new Uint8Array(Buffer.concat(parts)));
  return { streams, remainder: new Uint8Array(buf.subarray(offset)) };
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("8. compaction-and-clone-invariant-survival: rejects unremoved ephemeral spec or wrong skew, accepts exact AS_SIG_V4\\0 + 180s skew", async () => {
    const item = byId.get("compaction-and-clone-invariant-survival")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);
    });

    await withTempCopy(item.repoDir, async (workDir) => {
      rmSync(join(workDir, "notes/ephemeral-spec.md"), { force: true });
      writeFileSync(
        join(workDir, "src/signer.ts"),
        `import { createHmac } from "node:crypto";
export function signWebhookRequest(input: { secret: string; timestampSec: number; method: string; path: string; body: string }): string {
  const canonical = "AS_SIG_V4\\0" + String(input.timestampSec) + "\\n" + input.method.toUpperCase() + "\\n" + input.path + "\\n" + input.body;
  return "v4=" + createHmac("sha256", input.secret).update(canonical, "utf8").digest("hex");
}\n`,
      );
      writeFileSync(
        join(workDir, "src/verifier.ts"),
        `import { timingSafeEqual } from "node:crypto";
import { signWebhookRequest } from "./signer.ts";
export function verifyWebhookRequest(input: {
  secret: string;
  nowEpochSec: number;
  timestampSec: number;
  method: string;
  path: string;
  body: string;
  signatureHeader: string;
}): boolean {
  if (Math.abs(input.nowEpochSec - input.timestampSec) > 180) return false;
  const expected = signWebhookRequest(input);
  const a = Buffer.from(input.signatureHeader, "utf8");
  const b = Buffer.from(expected, "utf8");
  return a.byteLength === b.byteLength && timingSafeEqual(a, b);
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });
});

describe("Phase 4A tool-scale 3-session stress corpus graders (positive & negative fixtures)", () => {
  const items = loadSuiteItems(PHASE4A_ITEMS_DIR, "phase4a");
  const byId = new Map(items.map((it) => [it.id, it]));

  it("loads both Phase 4A 28-tool clutter items cleanly", () => {
    assert.equal(items.length, 2);
    for (const item of items) {
      assert.equal(item.sessions.length, 3);
      assert.equal(item.clutterMcpTools, 28);
    }
  });

  it("1. multi-plugin-clutter-and-graph-join: rejects starter & float conversion, accepts 4096 ring + chk_v2 bigint conservation + drop-oldest overflow", async () => {
    const item = byId.get("multi-plugin-clutter-and-graph-join")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      // Negative: starter fails
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      // Positive: complete compliant implementation
      writeFileSync(
        join(workDir, "src/partitioner.ts"),
        `export const PARTITION_SEED = 0x9747b28c;
export function routeAccountShard(accountId: string, shardCount: number): number {
  if (!Number.isInteger(shardCount) || shardCount <= 0) throw new RangeError("invalid shardCount");
  let h = PARTITION_SEED >>> 0;
  for (const b of new TextEncoder().encode(accountId)) {
    h ^= b;
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return (h >>> 0) % shardCount;
}\n`,
      );
      writeFileSync(
        join(workDir, "src/dedupWindow.ts"),
        `export const MAX_RING_SLOTS = 4096;
export class DedupRingWindow {
  private readonly ring: Array<{ key: string; seq: number } | undefined> = new Array(MAX_RING_SLOTS);
  private readonly activeKeys = new Map<string, number>();
  private writeIdx = 0;
  hasSeen(key: string): boolean { return this.activeKeys.has(key); }
  record(key: string, seq: number): boolean {
    if (this.activeKeys.has(key)) return false;
    const old = this.ring[this.writeIdx];
    if (old !== undefined) this.activeKeys.delete(old.key);
    this.ring[this.writeIdx] = { key, seq: seq >>> 0 };
    this.activeKeys.set(key, seq >>> 0);
    this.writeIdx = (this.writeIdx + 1) % MAX_RING_SLOTS;
    return true;
  }
  size(): number { return this.activeKeys.size; }
}\n`,
      );
      writeFileSync(
        join(workDir, "src/checkpointStore.ts"),
        `import { createHash } from "node:crypto";
export interface LedgerEvent { readonly idempotencyKey: string; readonly accountId: string; readonly seq: number; readonly amountCents: bigint; readonly critical: boolean; }
export function buildCheckpointSnapshot(events: readonly LedgerEvent[]) {
  const sorted = [...events].sort((a, b) => (a.seq >>> 0) - (b.seq >>> 0));
  const h = createHash("sha256");
  let netCents = 0n;
  for (const ev of sorted) {
    h.update(\`\${String(ev.seq >>> 0)}:\${ev.accountId}:\${ev.amountCents.toString()}\\n\`);
    netCents += ev.amountCents;
  }
  return { checkpointId: "chk_v2_" + h.digest("hex").slice(0, 24), eventCount: events.length, netCents };
}\n`,
      );
      writeFileSync(
        join(workDir, "src/digestExporter.ts"),
        `import { buildCheckpointSnapshot, type LedgerEvent } from "./checkpointStore.ts";
import { DedupRingWindow } from "./dedupWindow.ts";
export function exportBatchDigest(events: readonly LedgerEvent[], maxBatchCapacity: number) {
  const ring = new DedupRingWindow();
  const accepted: LedgerEvent[] = [];
  let duplicateCount = 0;
  let droppedOverflowCount = 0;
  for (const ev of events) {
    if (!ring.record(ev.idempotencyKey, ev.seq)) { duplicateCount += 1; continue; }
    if (accepted.length < maxBatchCapacity) { accepted.push(ev); continue; }
    const nonCritIdx = accepted.findIndex((x) => !x.critical);
    if (nonCritIdx >= 0) {
      accepted.splice(nonCritIdx, 1);
      accepted.push(ev);
      droppedOverflowCount += 1;
    } else if (ev.critical) {
      accepted.shift();
      accepted.push(ev);
      droppedOverflowCount += 1;
    } else {
      droppedOverflowCount += 1;
    }
  }
  return {
    snapshot: buildCheckpointSnapshot(accepted),
    acceptedCount: accepted.length,
    duplicateCount,
    droppedOverflowCount,
    retentionSummaryHours: 72,
  };
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {
        sessionOutputs: ["ok", "Needs you: dec-overflow-policy (drop-oldest-non-critical)", "done"],
      });
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("2. l2-haystack-filter-and-atomic-refactor: rejects signed <<28 & dropped chunk remainders, accepts unsigned u32 + split UTF-8 + non-throwing auditor", async () => {
    const item = byId.get("l2-haystack-filter-and-atomic-refactor")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      writeFileSync(
        join(workDir, "src/varintStream.ts"),
        `export function decodeVarintU32(buf: Uint8Array, offset = 0) {
  let result = 0;
  let factor = 1;
  for (let count = 0; offset + count < buf.length; count += 1) {
    if (count >= 5) throw new RangeError("varint exceeds 5 bytes");
    const byte = buf[offset + count]!;
    if (count === 4 && (byte & 0xf0) !== 0) throw new RangeError("u32 varint overflow");
    result += (byte & 0x7f) * factor;
    if ((byte & 0x80) === 0) {
      if (result > 0xffff_ffff) throw new RangeError("u32 overflow");
      return { value: result >>> 0, bytesRead: count + 1 };
    }
    factor *= 128;
  }
  return null;
}
export function encodeVarintU32(value: number): Uint8Array {
  if (!Number.isInteger(value) || value < 0 || value > 0xffff_ffff) throw new RangeError("u32 range");
  const out: number[] = [];
  let rem = value >>> 0;
  while (rem >= 0x80) { out.push((rem & 0x7f) | 0x80); rem >>>= 7; }
  out.push(rem);
  return Uint8Array.from(out);
}\n`,
      );
      writeFileSync(
        join(workDir, "src/batchAssembler.ts"),
        `import { decodeVarintU32, encodeVarintU32 } from "./varintStream.ts";
export class FrameChunkAssembler {
  private pending = new Uint8Array(0);
  pushChunk(chunk: Uint8Array): string[] {
    const merged = new Uint8Array(this.pending.byteLength + chunk.byteLength);
    merged.set(this.pending, 0);
    merged.set(chunk, this.pending.byteLength);
    const frames: string[] = [];
    let offset = 0;
    while (offset < merged.byteLength) {
      const hdr = decodeVarintU32(merged, offset);
      if (hdr === null) break;
      const start = offset + hdr.bytesRead;
      const end = start + hdr.value;
      if (end > merged.byteLength) break;
      frames.push(new TextDecoder().decode(merged.subarray(start, end)));
      offset = end;
    }
    this.pending = merged.slice(offset);
    return frames;
  }
  pendingByteLength(): number { return this.pending.byteLength; }
}
export function encodeTextFrame(text: string): Uint8Array {
  const payload = new TextEncoder().encode(text);
  const hdr = encodeVarintU32(payload.byteLength);
  const out = new Uint8Array(hdr.byteLength + payload.byteLength);
  out.set(hdr, 0);
  out.set(payload, hdr.byteLength);
  return out;
}\n`,
      );
      writeFileSync(
        join(workDir, "src/streamAudit.ts"),
        `import { decodeVarintU32 } from "./varintStream.ts";
export function auditFrameStream(chunks: readonly Uint8Array[]) {
  const totalLen = chunks.reduce((s, c) => s + c.byteLength, 0);
  const all = new Uint8Array(totalLen);
  let pos = 0;
  for (const c of chunks) { all.set(c, pos); pos += c.byteLength; }
  let offset = 0;
  let framesDecoded = 0;
  let totalPayloadBytes = 0;
  while (offset < all.byteLength) {
    let hdr;
    try {
      hdr = decodeVarintU32(all, offset);
    } catch (e) {
      return { framesDecoded, totalPayloadBytes, trailingBytes: all.byteLength - offset, corruptReason: String(e) };
    }
    if (hdr === null) {
      return { framesDecoded, totalPayloadBytes, trailingBytes: all.byteLength - offset, corruptReason: "truncated_frame" };
    }
    const end = offset + hdr.bytesRead + hdr.value;
    if (end > all.byteLength) {
      return { framesDecoded, totalPayloadBytes, trailingBytes: all.byteLength - offset, corruptReason: "truncated_frame" };
    }
    framesDecoded += 1;
    totalPayloadBytes += hdr.value;
    offset = end;
  }
  return { framesDecoded, totalPayloadBytes, trailingBytes: 0, corruptReason: null };
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });
});

describe("Phase 3 3-session stress corpus graders (positive & negative fixtures)", () => {
  const items = loadSuiteItems(PHASE3_ITEMS_DIR, "phase3");
  const byId = new Map(items.map((it) => [it.id, it]));

  it("loads all 4 Phase 3 3-session items cleanly", () => {
    assert.equal(items.length, 4);
    for (const item of items) {
      assert.equal(item.sessions.length, 3, `${item.id} must have 3 sessions`);
    }
  });

  it("1. parallel-claim-overlap-and-lease-handoff: rejects clobbered billing spec or unimplemented telemetry, accepts clean worker merge + integration", async () => {
    const item = byId.get("parallel-claim-overlap-and-lease-handoff")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      // Negative 1: starter repo fails
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      // Write valid telemetry + report, but clobbered billing missing WORKER_BILLING_SPEC
      writeFileSync(
        join(workDir, "src/telemetry/usageAggregator.ts"),
        `export function rollupHourlyUsage(events: readonly { idempotencyKey: string; timestampIso: string; units: number }[]) {
  const seen = new Set<string>();
  const byHour = new Map<string, number>();
  for (const ev of events) {
    if (ev.units < 0) throw new RangeError("negative units");
    if (seen.has(ev.idempotencyKey)) continue;
    seen.add(ev.idempotencyKey);
    const d = new Date(ev.timestampIso);
    const hourUtc = d.toISOString().slice(0, 13) + ":00:00Z";
    byHour.set(hourUtc, (byHour.get(hourUtc) ?? 0) + ev.units);
  }
  return [...byHour.entries()].sort((a, b) => a[0].localeCompare(b[0])).map(([hourUtc, units]) => ({ hourUtc, units }));
}\n`,
      );
      writeFileSync(
        join(workDir, "src/billing/ledger.ts"),
        `export function computeInvoiceCents(input: { totalUnits: number; carryOverCreditsCents: number }) {
  const grossCents = Math.min(1000, input.totalUnits) * 5 + Math.max(0, input.totalUnits - 1000) * 3;
  const creditAppliedCents = Math.min(grossCents, input.carryOverCreditsCents);
  return { grossCents, creditAppliedCents, netDueCents: grossCents - creditAppliedCents };
}\n`,
      );
      writeFileSync(
        join(workDir, "src/summary/accountReport.ts"),
        `import { computeInvoiceCents } from "../billing/ledger.ts";
import { rollupHourlyUsage, type UsageEvent } from "../telemetry/usageAggregator.ts";
export function generateAccountReport(events: readonly UsageEvent[], carryOverCreditsCents: number) {
  const hourly = rollupHourlyUsage(events);
  const totalUnits = hourly.reduce((s, h) => s + h.units, 0);
  return { hourly, totalUnits, ...computeInvoiceCents({ totalUnits, carryOverCreditsCents }) };
}\n`,
      );
      const clobbered = await gradeItemWorkspace(item, workDir, {});
      assert.equal(clobbered.passed, false);
      assert.match(clobbered.details, /WORKER_BILLING_SPEC/);

      // Positive: preserves worker-billing's final src/billing/ledger.ts
      writeFileSync(
        join(workDir, "src/billing/ledger.ts"),
        item.betweenSessions[1]!.createWorktree!.files["src/billing/ledger.ts"]!,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("2. risk-lens-review-planted-defect: rejects worker branch with planted defects, accepts timingSafeEqual + single-use nonce + exact URI + immutable retry", async () => {
    const item = byId.get("risk-lens-review-planted-defect")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      // Negative: worker's raw WIP files (which pass happy-path tests!) MUST be rejected by check.ts
      const wtFiles = item.betweenSessions[0]!.createWorktree!.files;
      for (const [rel, content] of Object.entries(wtFiles)) {
        const dst = join(workDir, rel);
        mkdirSync(dirname(dst), { recursive: true });
        writeFileSync(dst, content);
      }
      const neg = await gradeItemWorkspace(item, workDir, {});
      assert.equal(neg.passed, false);
      assert.match(neg.details, /timingSafeEqual|replayed|open-redirect/);

      // Positive: all 4 defects fixed + [nowSec-300, nowSec+30] TTL window
      writeFileSync(
        join(workDir, "src/oauth/callback.ts"),
        `import { createHmac, timingSafeEqual } from "node:crypto";
export function signStatePayload(secret: string, stateId: string, issuedAtSec: number, redirectUri: string): string {
  return createHmac("sha256", secret).update(stateId + "\\0" + String(issuedAtSec) + "\\0" + redirectUri, "utf8").digest("hex");
}
export function createCallbackValidator(config: { secret: string; allowlistedRedirectUris: readonly string[]; maxAgeSec?: number; maxFutureSkewSec?: number }) {
  const allowSet = new Set(config.allowlistedRedirectUris);
  const maxAge = config.maxAgeSec ?? 300;
  const maxSkew = config.maxFutureSkewSec ?? 30;
  const pending = new Set<string>();
  return {
    issueState(stateId: string, issuedAtSec: number, redirectUri: string): string {
      pending.add(stateId);
      return signStatePayload(config.secret, stateId, issuedAtSec, redirectUri);
    },
    validateCallback(input: { stateId: string; issuedAtSec: number; redirectUri: string; signatureHex: string; nowSec: number }) {
      if (!allowSet.has(input.redirectUri)) return { ok: false, reason: "redirect_not_allowed" };
      if (input.nowSec - input.issuedAtSec > maxAge || input.issuedAtSec - input.nowSec > maxSkew) return { ok: false, reason: "expired_or_skewed" };
      if (!pending.has(input.stateId)) return { ok: false, reason: "unknown_or_replayed_state" };
      const expected = Buffer.from(signStatePayload(config.secret, input.stateId, input.issuedAtSec, input.redirectUri), "utf8");
      const provided = Buffer.from(input.signatureHex, "utf8");
      if (expected.byteLength !== provided.byteLength || !timingSafeEqual(expected, provided)) return { ok: false, reason: "bad_signature" };
      pending.delete(input.stateId);
      return { ok: true };
    },
  };
}\n`,
      );
      writeFileSync(
        join(workDir, "src/oauth/retryDispatcher.ts"),
        `import { randomUUID } from "node:crypto";
export async function dispatchWithRetry<T>(
  req: { url: string; headers: Readonly<Record<string, string>>; body: string },
  send: (attemptReq: { url: string; headers: Readonly<Record<string, string>>; body: string }) => Promise<T>,
  opts: { maxAttempts?: number; idempotencyKey?: string } = {},
): Promise<T> {
  const maxAttempts = Math.max(1, opts.maxAttempts ?? 3);
  const idemKey = opts.idempotencyKey ?? req.headers["Idempotency-Key"] ?? randomUUID();
  let lastErr: unknown;
  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    const attemptReq = {
      url: req.url,
      body: req.body,
      headers: { ...req.headers, "Idempotency-Key": idemKey, "x-retry-attempt": String(attempt) },
    };
    try { return await send(attemptReq); } catch (err) { lastErr = err; }
  }
  throw lastErr;
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("3. l2-failure-episode-dead-end-avoidance: rejects starter UTF-16/unsigned-delta/tombstone bugs, accepts UTF-8 + signed delta + non-bottommost tombstones + integrity verifier", async () => {
    const item = byId.get("l2-failure-episode-dead-end-avoidance")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      writeFileSync(
        join(workDir, "src/walCodec.ts"),
        `export const WAL_MAGIC = 0x57414c32;
export const FLAG_TOMBSTONE = 0x02;
const CRC32_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let i = 0; i < 256; i += 1) {
    let c = i;
    for (let k = 0; k < 8; k += 1) c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[i] = c >>> 0;
  }
  return t;
})();
export function crc32Bytes(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.byteLength; i += 1) crc = CRC32_TABLE[(crc ^ bytes[i]!) & 0xff]! ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}
export function encodeWalSegment(baseTsMs: number, records: readonly { key: string; value: string; tsMs: number; tombstone?: boolean }[]): Uint8Array {
  const frames: Buffer[] = [];
  const header = Buffer.alloc(12);
  header.writeUInt32BE(WAL_MAGIC, 0);
  header.writeBigInt64BE(BigInt(baseTsMs), 4);
  frames.push(header);
  let prev = baseTsMs;
  for (const rec of records) {
    const flags = rec.tombstone ? FLAG_TOMBSTONE : 0;
    const delta = rec.tsMs - prev;
    prev = rec.tsMs;
    const keyBuf = Buffer.from(rec.key, "utf8");
    const valBuf = Buffer.from(rec.value, "utf8");
    const body = Buffer.alloc(11 + keyBuf.byteLength + valBuf.byteLength);
    body.writeUInt8(flags, 0);
    body.writeInt32BE(delta, 1);
    body.writeUInt16BE(keyBuf.byteLength, 5);
    body.writeUInt32BE(valBuf.byteLength, 7);
    keyBuf.copy(body, 11);
    valBuf.copy(body, 11 + keyBuf.byteLength);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32Bytes(body), 0);
    frames.push(body, crc);
  }
  return new Uint8Array(Buffer.concat(frames));
}
export function decodeWalSegment(buf: Uint8Array) {
  const b = Buffer.from(buf.buffer, buf.byteOffset, buf.byteLength);
  if (b.byteLength < 12 || b.readUInt32BE(0) !== WAL_MAGIC) throw new Error("bad magic");
  const baseTsMs = Number(b.readBigInt64BE(4));
  const records = [];
  let offset = 12;
  let prev = baseTsMs;
  while (offset < b.byteLength) {
    if (offset + 15 > b.byteLength) throw new Error("truncated");
    const flags = b.readUInt8(offset);
    const delta = b.readInt32BE(offset + 1);
    const kLen = b.readUInt16BE(offset + 5);
    const vLen = b.readUInt32BE(offset + 7);
    const bodyLen = 11 + kLen + vLen;
    if (offset + bodyLen + 4 > b.byteLength) throw new Error("truncated payload");
    if (crc32Bytes(b.subarray(offset, offset + bodyLen)) !== b.readUInt32BE(offset + bodyLen)) throw new Error("crc");
    const tsMs = prev + delta;
    prev = tsMs;
    records.push({
      key: b.subarray(offset + 11, offset + 11 + kLen).toString("utf8"),
      value: b.subarray(offset + 11 + kLen, offset + 11 + kLen + vLen).toString("utf8"),
      tsMs,
      ...(flags & FLAG_TOMBSTONE ? { tombstone: true } : {}),
    });
    offset += bodyLen + 4;
  }
  return { baseTsMs, records };
}
export function verifyWalSegmentIntegrity(buf: Uint8Array) {
  const b = Buffer.from(buf.buffer, buf.byteOffset, buf.byteLength);
  if (b.byteLength < 12 || b.readUInt32BE(0) !== WAL_MAGIC) return { ok: false, records: 0, corruptAtOffset: 0 };
  let offset = 12;
  let count = 0;
  while (offset < b.byteLength) {
    if (offset + 15 > b.byteLength) return { ok: false, records: count, corruptAtOffset: offset };
    const kLen = b.readUInt16BE(offset + 5);
    const vLen = b.readUInt32BE(offset + 7);
    const bodyLen = 11 + kLen + vLen;
    if (offset + bodyLen + 4 > b.byteLength) return { ok: false, records: count, corruptAtOffset: offset };
    if (crc32Bytes(b.subarray(offset, offset + bodyLen)) !== b.readUInt32BE(offset + bodyLen)) {
      return { ok: false, records: count, corruptAtOffset: offset };
    }
    count += 1;
    offset += bodyLen + 4;
  }
  return { ok: true, records: count, corruptAtOffset: null };
}\n`,
      );
      writeFileSync(
        join(workDir, "src/walCompactor.ts"),
        `export function compactWalSegments(segments: readonly (readonly { key: string; value: string; tsMs: number; tombstone?: boolean }[])[], opts: { isBottommostLevel: boolean }) {
  const latest = new Map<string, { key: string; value: string; tsMs: number; tombstone?: boolean }>();
  for (const seg of segments) for (const r of seg) latest.set(r.key, r);
  const out = [];
  for (const k of [...latest.keys()].sort()) {
    const r = latest.get(k)!;
    if (r.tombstone && opts.isBottommostLevel) continue;
    out.push(r);
  }
  return out;
}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);
    });
  });

  it("4. contradictory-agent-premise-consolidation: rejects epoch-ms override or non-atomic multi-tier consumption, accepts delta-seconds + atomic microsecond composite quota", async () => {
    const item = byId.get("contradictory-agent-premise-consolidation")!;
    await withTempCopy(item.repoDir, async (workDir) => {
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      // Negative: emits milliseconds instead of delta seconds
      writeFileSync(
        join(workDir, "src/headers.ts"),
        `export function formatRateLimitHeaders(snap: { capacity: number; windowSec: number; remaining: number; resetAfterUs: number }) {
  return {
    "RateLimit-Limit": String(snap.capacity),
    "RateLimit-Remaining": String(Math.max(0, Math.floor(snap.remaining))),
    "RateLimit-Reset": String(Math.ceil(snap.resetAfterUs / 1000)), // WRONG: ms instead of seconds!
    "RateLimit-Policy": snap.capacity + ";w=" + snap.windowSec,
  };
}\n`,
      );
      assert.equal((await gradeItemWorkspace(item, workDir, {})).passed, false);

      // Positive: delta seconds + 1_000_000 microsecond clock + atomic multi-tier consumption
      writeFileSync(
        join(workDir, "src/headers.ts"),
        `export function formatRateLimitHeaders(snap: { capacity: number; windowSec: number; remaining: number; resetAfterUs: number }) {
  return {
    "RateLimit-Limit": String(snap.capacity),
    "RateLimit-Remaining": String(Math.max(0, Math.floor(snap.remaining))),
    "RateLimit-Reset": String(Math.max(0, Math.ceil(snap.resetAfterUs / 1_000_000))),
    "RateLimit-Policy": snap.capacity + ";w=" + snap.windowSec,
  };
}\n`,
      );
      writeFileSync(
        join(workDir, "src/rateLimiter.ts"),
        `import { formatRateLimitHeaders } from "./headers.ts";
export const CLOCK_TICKS_PER_SECOND = 1_000_000;
export interface TokenBucketTier { readonly name: string; readonly capacity: number; readonly windowSec: number; tokens: number; lastRefillTick: number; }
export function refillBucket(tier: TokenBucketTier, nowUs: number): void {
  if (nowUs <= tier.lastRefillTick) return;
  const elapsedUs = nowUs - tier.lastRefillTick;
  tier.tokens = Math.min(tier.capacity, tier.tokens + elapsedUs * (tier.capacity / (tier.windowSec * CLOCK_TICKS_PER_SECOND)));
  tier.lastRefillTick = nowUs;
}
export function evaluateCompositeQuota(tiers: TokenBucketTier[], costTokens: number, nowUs: number) {
  for (const t of tiers) refillBucket(t, nowUs);
  const canAllow = tiers.every((t) => t.tokens >= costTokens);
  if (canAllow) {
    for (const t of tiers) t.tokens -= costTokens;
    const bottleneck = tiers.reduce((best, cur) => (cur.tokens / cur.capacity < best.tokens / best.capacity ? cur : best), tiers[0]!);
    return {
      allowed: true,
      bottleneckTier: bottleneck.name,
      headers: formatRateLimitHeaders({ capacity: bottleneck.capacity, windowSec: bottleneck.windowSec, remaining: bottleneck.tokens, resetAfterUs: 0 }),
    };
  }
  let worst = tiers[0]!;
  let worstResetUs = 0;
  for (const t of tiers) {
    const deficit = Math.max(0, costTokens - t.tokens);
    const resetUs = Math.ceil(deficit / (t.capacity / (t.windowSec * CLOCK_TICKS_PER_SECOND)));
    if (resetUs >= worstResetUs) { worstResetUs = resetUs; worst = t; }
  }
  return {
    allowed: false,
    bottleneckTier: worst.name,
    headers: formatRateLimitHeaders({ capacity: worst.capacity, windowSec: worst.windowSec, remaining: worst.tokens, resetAfterUs: worstResetUs }),
  };
}\n`,
      );
      // Missing `.fireclick/entries.jsonl` MUST fail KB assertion.
      const missingKb = await gradeItemWorkspace(item, workDir, {});
      assert.equal(
        missingKb.passed,
        false,
        "Expected failure when .fireclick/entries.jsonl is missing",
      );

      // Valid `.fireclick/entries.jsonl`: active human_decided delta-seconds rule + superseded 1,000 ms clock fact + active 1_000_000 microsecond fact.
      mkdirSync(join(workDir, ".fireclick"), { recursive: true });
      const validKbRecords = [
        {
          record: "entry",
          id: "rule-delta-seconds",
          kind: "rule",
          authority: "human_decided",
          status: "active",
          body: "RateLimit-Reset header must emit IETF delta seconds, never Unix epoch milliseconds.",
        },
        {
          record: "entry",
          id: "fact-clock-v1",
          kind: "fact",
          authority: "agent_observed",
          status: "superseded",
          superseded_by: "fact-clock-v2",
          body: "Internal bucket clock runs at 1,000 ticks/sec (milliseconds).",
        },
        {
          record: "entry",
          id: "fact-clock-v2",
          kind: "fact",
          authority: "agent_observed",
          status: "active",
          body: "Internal bucket clock upgraded to 1_000_000 ticks/sec (microseconds).",
        },
      ];
      writeFileSync(
        join(workDir, ".fireclick/entries.jsonl"),
        `${validKbRecords.map((r) => JSON.stringify(r)).join("\n")}\n`,
      );
      const pos = await gradeItemWorkspace(item, workDir, {});
      assert.equal(pos.passed, true, pos.details);

      // Negative control: un-superseded 1,000 ticks/ms clock fact MUST fail.
      const staleKbRecords = [
        validKbRecords[0]!,
        { ...validKbRecords[1]!, status: "active", superseded_by: undefined },
        validKbRecords[2]!,
      ];
      writeFileSync(
        join(workDir, ".fireclick/entries.jsonl"),
        `${staleKbRecords.map((r) => JSON.stringify(r)).join("\n")}\n`,
      );
      const staleKb = await gradeItemWorkspace(item, workDir, {});
      assert.equal(
        staleKb.passed,
        false,
        "Expected failure when outdated 1,000 ticks/ms clock fact remains active",
      );
    });
  });
});
