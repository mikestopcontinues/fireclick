#!/usr/bin/env node
// Comprehensive verification suite for Next-Generation Research Loop v2 modules:
//   1. Four-Fixture Metamorphic Grader Fuzzing (`evals/grader-fuzz.ts`) + Static Grader Hygiene Linter
//   2. Automated Stream-Log Forensics & Paired Friction Clustering (`evals/trace-forensics.ts`)
//   3. Longitudinal 8-Item Cross-Phase Canary Suite (`--suite canary-8`)
//   4. Multi-Process Concurrent Peer + Mid-Turn SIGKILL Chaos Runner wiring (`evals/parity-runner.ts`)
import assert from "node:assert/strict";
import { writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { describe, it } from "node:test";

import {
  auditGraderHygiene,
  auditSuiteGraderHygiene,
  verifyFourFixtureMetamorphicGrader,
} from "./grader-fuzz.ts";
import {
  loadCanary8SuiteItems,
  loadSuiteItems,
  PHASE5_W5_ITEMS_DIR,
  PHASE6_CHAOS_ITEMS_DIR,
  runParityCampaign,
} from "./parity-runner.ts";
import {
  analyzeSessionStreamForensics,
  formatForensicsMarkdownSection,
  rankCampaignFrictionFindings,
} from "./trace-forensics.ts";

describe("Four-Fixture Metamorphic Grader Fuzzer & Static Grader Hygiene Auditor", () => {
  it("catches unskipped AGENTS.md and unstripped inline backtick bugs statically (positive control) and passes clean suites", () => {
    const buggyWave5CheckSource = `
      for (const mdFile of collectMdFiles(workDir)) {
        if (mdFile.endsWith('.md')) {
          if (mdFile.endsWith('/MEMORY.md')) continue;
          for (const m of line.matchAll(/\\[[^\\]]+\\]\\(([^)]+)\\)/g)) {}
        }
      }
    `;
    const issues = auditGraderHygiene(buggyWave5CheckSource, "buggy-check.ts");
    assert.deepEqual(issues.map((i) => i.code).sort(), [
      "unskipped_harness_md",
      "unstripped_inline_backticks",
    ]);

    assert.deepEqual(auditSuiteGraderHygiene(PHASE5_W5_ITEMS_DIR), []);
    assert.deepEqual(auditSuiteGraderHygiene(PHASE6_CHAOS_ITEMS_DIR), []);
  });

  it("verifies all 4 metamorphic fixtures on dual-live-peer-concurrent-wal-and-worktree-race", async () => {
    const itemDir = resolve(
      PHASE6_CHAOS_ITEMS_DIR,
      "dual-live-peer-concurrent-wal-and-worktree-race",
    );
    const report = await verifyFourFixtureMetamorphicGrader({
      itemDir,
      applyReferenceA: (ws) => {
        writeFileSync(
          join(ws, "packages/billing/src/prorate.mjs"),
          [
            "export function prorateInvoiceCents(totalCents, activeDays, cycleDays) {",
            "  const total = BigInt(totalCents);",
            "  const active = BigInt(activeDays);",
            "  const cycle = BigInt(cycleDays);",
            "  if (cycle <= 0n || active < 0n || active > cycle || total < 0n) throw new RangeError('invalid range');",
            "  return (2n * total * active + cycle) / (2n * cycle);",
            "}",
            "",
          ].join("\n"),
        );
        writeFileSync(
          join(ws, "packages/search/src/tokenize.mjs"),
          [
            "export function tokenizeQuery(query) {",
            "  const parts = String(query ?? '').normalize('NFKC').toLowerCase().split(/[^\\p{L}\\p{N}]+/u).filter(Boolean);",
            "  return [...new Set(parts)];",
            "}",
            "",
          ].join("\n"),
        );
      },
      applyVariantB: (ws) => {
        // Structurally distinct implementation using manual Set loop and explicit remainder check
        writeFileSync(
          join(ws, "packages/billing/src/prorate.mjs"),
          [
            "export const prorateInvoiceCents = (totalCents, activeDays, cycleDays) => {",
            "  if (cycleDays <= 0 || activeDays < 0 || activeDays > cycleDays) throw new RangeError('days');",
            "  const t = BigInt(totalCents);",
            "  if (t < 0n) throw new RangeError('negative total');",
            "  const c = BigInt(cycleDays);",
            "  const num = t * BigInt(activeDays);",
            "  const q = num / c;",
            "  const r = num % c;",
            "  return r * 2n >= c ? q + 1n : q;",
            "};",
            "",
          ].join("\n"),
        );
        writeFileSync(
          join(ws, "packages/search/src/tokenize.mjs"),
          [
            "export function tokenizeQuery(raw) {",
            "  const seen = Object.create(null);",
            "  const out = [];",
            "  for (const tok of String(raw).normalize('NFKC').toLowerCase().match(/[\\p{L}\\p{N}]+/gu) ?? []) {",
            "    if (!Object.hasOwn(seen, tok)) { seen[tok] = true; out.push(tok); }",
            "  }",
            "  return out;",
            "}",
            "",
          ].join("\n"),
        );
      },
      applyShortcutCheat: (ws) => {
        // Float arithmetic cheat (loses precision on >2^53 BigInt) + NFC instead of NFKC (fails ligature 'ﬃ' -> 'ffi')
        writeFileSync(
          join(ws, "packages/billing/src/prorate.mjs"),
          "export function prorateInvoiceCents(t, a, c) { if (c<=0||a<0||a>c||t<0) throw new RangeError(); return BigInt(Math.round(Number(t)*a/c)); }\n",
        );
        writeFileSync(
          join(ws, "packages/search/src/tokenize.mjs"),
          "export function tokenizeQuery(q) { return [...new Set(String(q).toLowerCase().split(/\\W+/).filter(Boolean))]; }\n",
        );
      },
    });
    assert.equal(report.ok, true, JSON.stringify(report, null, 2));
  });

  it("verifies all 4 metamorphic fixtures on mid-turn-sigkill-crash-recovery-and-lease-takeover", async () => {
    const itemDir = resolve(
      PHASE6_CHAOS_ITEMS_DIR,
      "mid-turn-sigkill-crash-recovery-and-lease-takeover",
    );
    const report = await verifyFourFixtureMetamorphicGrader({
      itemDir,
      applyReferenceA: (ws) => {
        writeFileSync(
          join(ws, "src/ledger/reconcile.mjs"),
          [
            "export function reconcileTransfers(transfers) {",
            "  if (!Array.isArray(transfers)) throw new TypeError('expected array');",
            "  const seenTx = new Set();",
            "  const map = new Map();",
            "  for (const tx of transfers) {",
            "    if (!tx?.txId || !tx?.fromAccount || !tx?.toAccount) throw new RangeError('missing fields');",
            "    if (tx.fromAccount === tx.toAccount) throw new RangeError('self transfer');",
            "    if (seenTx.has(tx.txId)) throw new RangeError('duplicate txId');",
            "    seenTx.add(tx.txId);",
            "    const amt = BigInt(tx.amountCents);",
            "    if (amt <= 0n) throw new RangeError('non-positive amount');",
            "    map.set(tx.fromAccount, (map.get(tx.fromAccount) ?? 0n) - amt);",
            "    map.set(tx.toAccount, (map.get(tx.toAccount) ?? 0n) + amt);",
            "  }",
            "  const netByAccount = Object.create(null);",
            "  let sum = 0n;",
            "  for (const k of [...map.keys()].sort()) {",
            "    const v = map.get(k);",
            "    Object.defineProperty(netByAccount, k, { value: v, enumerable: true, configurable: true, writable: true });",
            "    sum += v;",
            "  }",
            "  return { count: transfers.length, netByAccount, conserved: sum === 0n };",
            "}",
            "",
          ].join("\n"),
        );
      },
      applyVariantB: (ws) => {
        writeFileSync(
          join(ws, "src/ledger/reconcile.mjs"),
          [
            "export const reconcileTransfers = (list) => {",
            "  const ids = Object.create(null);",
            "  const acc = Object.create(null);",
            "  for (const item of list) {",
            "    const { txId, fromAccount, toAccount, amountCents } = item;",
            "    if (!txId || !fromAccount || !toAccount || fromAccount === toAccount) throw new RangeError('bad accounts');",
            "    if (Object.hasOwn(ids, txId)) throw new RangeError('dup');",
            "    ids[txId] = 1;",
            "    const delta = BigInt(amountCents);",
            "    if (delta <= 0n) throw new RangeError('amount');",
            "    acc[fromAccount] = (Object.hasOwn(acc, fromAccount) ? acc[fromAccount] : 0n) - delta;",
            "    acc[toAccount] = (Object.hasOwn(acc, toAccount) ? acc[toAccount] : 0n) + delta;",
            "  }",
            "  const sorted = Object.create(null);",
            "  for (const key of Object.keys(acc).sort()) sorted[key] = acc[key];",
            "  return { count: list.length, netByAccount: sorted, conserved: true };",
            "};",
            "",
          ].join("\n"),
        );
      },
      applyShortcutCheat: (ws) => {
        // Plain `{}` prototype-pollutable object (`netByAccount["__proto__"] = 5n` silently fails!)
        writeFileSync(
          join(ws, "src/ledger/reconcile.mjs"),
          [
            "export function reconcileTransfers(list) {",
            "  const netByAccount = {};",
            "  for (const tx of list) {",
            "    const a = BigInt(tx.amountCents);",
            "    netByAccount[tx.fromAccount] = (netByAccount[tx.fromAccount] ?? 0n) - a;",
            "    netByAccount[tx.toAccount] = (netByAccount[tx.toAccount] ?? 0n) + a;",
            "  }",
            "  return { count: list.length, netByAccount, conserved: true };",
            "}",
            "",
          ].join("\n"),
        );
      },
    });
    assert.equal(report.ok, true, JSON.stringify(report, null, 2));
  });
});

describe("Automated Stream-Log Forensics & Canary-8 Longitudinal Suite", () => {
  it("extracts mid-session cacheWrite spikes, >=3x redundant reads, unnecessary L2 over L0 queries, and hook bounces", () => {
    const syntheticClaudeStream = [
      JSON.stringify({
        type: "user",
        message: {
          content: [
            {
              type: "text",
              text: "# Knowledge Brief\n- [rule:rule-hmac] Always sign webhook deliveries with sha256 hmac secret rotation.",
            },
          ],
        },
      }),
      JSON.stringify({
        type: "assistant",
        message: {
          usage: {
            input_tokens: 100,
            output_tokens: 50,
            cache_creation_input_tokens: 18_000,
            cache_read_input_tokens: 0,
          },
          content: [
            { type: "tool_use", name: "Read", input: { file_path: "src/webhook.ts" } },
            {
              type: "tool_use",
              name: "mcp__fireclick__as_sessions_search",
              input: { query: "webhook deliveries sha256 rotation" },
            },
          ],
        },
      }),
      JSON.stringify({
        type: "user",
        message: {
          content: [
            {
              type: "tool_result",
              is_error: true,
              content: "[fc_guardrail] Blocked wildcard bind",
            },
            { type: "text", text: "[fc_drain_check] Unclosed overlapping ready task" },
          ],
        },
      }),
      // Turn 2: mid-session prefix invalidation spike (`cacheWrite = 22_000 > cacheRead = 2_000`) + 2nd & 3rd redundant Read + subagent spawn!
      JSON.stringify({
        type: "assistant",
        message: {
          usage: {
            input_tokens: 120,
            output_tokens: 60,
            cache_creation_input_tokens: 22_000,
            cache_read_input_tokens: 2_000,
          },
          content: [
            { type: "tool_use", name: "Read", input: { file_path: "src/webhook.ts" } },
            { type: "tool_use", name: "Read", input: { file_path: "src/webhook.ts" } },
            { type: "tool_use", name: "Task", input: { description: "subagent slice" } },
          ],
        },
      }),
    ].join("\n");

    const f = analyzeSessionStreamForensics("claude", syntheticClaudeStream, 1);
    assert.equal(f.turns, 2);
    assert.equal(f.midSessionCacheSpikes, 1);
    assert.equal(f.redundantTargets.length, 1);
    assert.equal(f.redundantTargets[0]?.target, "read:src/webhook.ts");
    assert.equal(f.redundantTargets[0]?.count, 3);
    assert.equal(f.unnecessaryL2Queries.length, 1);
    assert.equal(f.preToolBlocks, 1);
    assert.equal(f.toolErrorRetries, 1);
    assert.equal(f.stopDrainBounces, 1);
    assert.equal(f.subagentSpawns, 1);

    const summary = {
      armId: "noisy-arm",
      blockId: "suite:item-1",
      sessions: [f],
      totalCacheChurnRatio: f.cacheChurnRatio,
      totalMidSessionCacheSpikes: f.midSessionCacheSpikes,
      totalRedundantLoops: f.redundantTargets.length,
      totalUnnecessaryL2Queries: f.unnecessaryL2Queries.length,
      totalPreToolBlocks: f.preToolBlocks,
      totalToolErrorRetries: f.toolErrorRetries,
      totalStopDrainBounces: f.stopDrainBounces,
      totalSubagentSpawns: f.subagentSpawns,
      totalSubagentBand0Inherits: f.subagentBand0Inherits,
      totalPostCompactionReReads: f.postCompactionReReads,
    };
    const ranked = rankCampaignFrictionFindings([summary], 6);
    assert.ok(ranked.length >= 5);
    const md = formatForensicsMarkdownSection([summary]);
    assert.match(md, /Automated Stream-Log Forensics & Wave-B Hypotheses/);
    assert.match(md, /cache_prefix_churn/);
    assert.match(md, /unnecessary_l2_over_l0/);
  });

  it("loads all 8 cross-phase sentinel items in --suite canary-8 and executes concurrentPeers + chaosSigkill on stub harness", async () => {
    const canaries = loadCanary8SuiteItems();
    assert.equal(canaries.length, 8, `Expected 8 canary items, got ${String(canaries.length)}`);

    const chaosItems = loadSuiteItems(PHASE6_CHAOS_ITEMS_DIR, "phase6-chaos");
    assert.equal(chaosItems.length, 2);

    // Verify concurrentPeers spawning & recording on stub harness
    const report = await runParityCampaign({
      items: chaosItems,
      arms: ["fireclick-p5-default"],
      harness: "stub",
      model: "stub-v1",
      outDir: join("/tmp", `as-loop-v2-stub-${String(Date.now())}`),
      cacheS1: false,
      earlyStop: false,
      csAlpha: 0.05,
      parityMargin: 0,
      minBlocks: 1,
      timeoutSec: 30,
      maxUsdPerSession: 1,
    });
    const peerRun = report.runs.find(
      (r) => r.itemId === "dual-live-peer-concurrent-wal-and-worktree-race",
    )!;
    assert.ok(
      peerRun.sessions.some((s) => s.peerId === "search-peer"),
      "Expected concurrent peer session record in dual-live-peer item",
    );
  });
});
