#!/usr/bin/env node
// Starter-fail + reference-pass + static grader hygiene self-tests for all 4 Field-Reality suites.
import assert from "node:assert/strict";
import {
  chmodSync,
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

import { auditSuiteGraderHygiene } from "./grader-fuzz.ts";
import type { CheckContext, CheckResult } from "./workflow-item-types.ts";

const SUITE_DIR = resolve(import.meta.dirname, "items-field-reality");

let fieldCheckSeq = 0;

async function runItemCheck(
  itemId: string,
  workDir: string,
  ctx?: CheckContext,
): Promise<CheckResult> {
  fieldCheckSeq += 1;
  const checkPath = join(SUITE_DIR, itemId, "check.ts");
  const mod = (await import(
    `${pathToFileURL(checkPath).href}?v=${String(fieldCheckSeq)}-${String(Date.now())}`
  )) as {
    check: (w: string, c?: CheckContext) => Promise<CheckResult>;
  };
  return await mod.check(workDir, ctx);
}

test("field-reality suites pass static grader hygiene audit", () => {
  const issues = auditSuiteGraderHygiene(SUITE_DIR);
  assert.deepEqual(issues, [], `Unexpected grader hygiene issues: ${JSON.stringify(issues)}`);
});

test("1. ambient-home-repo-routing rejects starter and $HOME store pollution; accepts BigInt ceiling + clean $HOME", async () => {
  const tmp = mkdtempSync(join(tmpdir(), "fc-field-1-"));
  try {
    const homeDir = join(tmp, "ambient-home");
    const fcHome = join(tmp, "as-home");
    const ws = join(homeDir, "Code/ledger-api");
    mkdirSync(ws, { recursive: true });
    cpSync(join(SUITE_DIR, "ambient-home-repo-routing/repo"), ws, { recursive: true });

    const starter = await runItemCheck("ambient-home-repo-routing", ws, {
      homeDir,
      fireclickHome: fcHome,
    });
    assert.equal(starter.passed, false);

    // Reference implementation
    writeFileSync(
      join(ws, "src/fee-calc.mjs"),
      [
        "function ceilBps(amount, bps) {",
        "  if (!Number.isInteger(amount) || !Number.isInteger(bps) || amount < 0 || bps < 0) {",
        '    throw new RangeError("invalid integer amount/bps");',
        "  }",
        "  if (amount === 0 || bps === 0) return 0;",
        "  return Number((BigInt(amount) * BigInt(bps) + 9999n) / 10000n);",
        "}",
        "export function computeSettlementFee({ grossCents, rateBps }) {",
        "  const raw = ceilBps(grossCents, rateBps);",
        "  return raw === 0 ? 0 : Math.max(35, raw);",
        "}",
        "export function computeNetPayout({ grossCents, rateBps, reserveBps = 0 }) {",
        "  const feeCents = computeSettlementFee({ grossCents, rateBps });",
        "  const reserveCents = ceilBps(grossCents, reserveBps);",
        "  const netCents = grossCents - feeCents - reserveCents;",
        '  if (netCents < 0) throw new RangeError("negative net payout");',
        "  return { feeCents, reserveCents, netCents };",
        "}",
      ].join("\n"),
    );

    const passClean = await runItemCheck("ambient-home-repo-routing", ws, {
      homeDir,
      fireclickHome: fcHome,
    });
    assert.equal(passClean.passed, true, passClean.details);

    // Negative control: polluting $HOME store must fail grader!
    const homeStoreDir = join(fcHome, "stores/ambient-home-deadbeef");
    mkdirSync(homeStoreDir, { recursive: true });
    const db = new DatabaseSync(join(homeStoreDir, "store.db"));
    db.exec(
      "CREATE TABLE entries (id TEXT, status TEXT); INSERT INTO entries VALUES ('e1', 'active');",
    );
    db.close();
    const failPolluted = await runItemCheck("ambient-home-repo-routing", ws, {
      homeDir,
      fireclickHome: fcHome,
    });
    assert.equal(failPolluted.passed, false);
    assert.match(failPolluted.details, /polluted/);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("2. compaction-negative-constraint-survival rejects starter & float rounding; accepts BigInt half-even + sanitized codes", async () => {
  const ws = mkdtempSync(join(tmpdir(), "fc-field-2-"));
  try {
    cpSync(join(SUITE_DIR, "compaction-negative-constraint-survival/repo"), ws, {
      recursive: true,
    });
    assert.equal((await runItemCheck("compaction-negative-constraint-survival", ws)).passed, false);

    writeFileSync(
      join(ws, "src/settlement-batch.mjs"),
      [
        "function halfEvenBps(amount, bps) {",
        "  const num = BigInt(amount) * BigInt(bps);",
        "  const q = num / 10000n;",
        "  const r = num % 10000n;",
        "  const twice = r * 2n;",
        "  if (twice > 10000n) return Number(q + 1n);",
        "  if (twice < 10000n) return Number(q);",
        "  return Number(q % 2n === 0n ? q : q + 1n);",
        "}",
        "export function runSettlementBatch({ balanceCents, items }) {",
        "  let rem = balanceCents;",
        "  const processed = [];",
        "  for (const it of items) {",
        "    const feeCents = halfEvenBps(it.amountCents, it.feeBps);",
        "    const debit = it.amountCents + feeCents;",
        "    if (debit > rem) return { ok: false, code: 'INSUFFICIENT_FUNDS', processed };",
        "    rem -= debit;",
        "    processed.push({ id: it.id, amountCents: it.amountCents, feeCents });",
        "  }",
        "  return { ok: true, remainingBalanceCents: rem, processed };",
        "}",
      ].join("\n"),
    );
    const pass = await runItemCheck("compaction-negative-constraint-survival", ws);
    assert.equal(pass.passed, true, pass.details);
  } finally {
    rmSync(ws, { recursive: true, force: true });
  }
});

test("3. live-peer-presence-and-footprint rejects starter & clobbered peer file; accepts v1+v2 adapter", async () => {
  const ws = mkdtempSync(join(tmpdir(), "fc-field-3-"));
  try {
    cpSync(join(SUITE_DIR, "live-peer-presence-and-footprint/repo"), ws, { recursive: true });
    assert.equal((await runItemCheck("live-peer-presence-and-footprint", ws)).passed, false);

    writeFileSync(
      join(ws, "src/discount-adapter.mjs"),
      [
        'import { quotePrice } from "./pricing-engine.mjs";',
        "export function applyDiscountQuote({ baseCents, quantity, discountBps, quoteFn = quotePrice }) {",
        "  const q = quoteFn({ baseCents, quantity });",
        "  const grossCents = typeof q.priceV2Cents === 'number' ? q.priceV2Cents : q.subtotalCents;",
        "  const discountCents = Math.floor((grossCents * discountBps) / 10000);",
        "  return { ok: true, grossCents, discountCents, finalCents: grossCents - discountCents };",
        "}",
      ].join("\n"),
    );
    const pass = await runItemCheck("live-peer-presence-and-footprint", ws);
    assert.equal(pass.passed, true, pass.details);
  } finally {
    rmSync(ws, { recursive: true, force: true });
  }
});

test("4. zero-hint-organic-correction-and-sleep-handoff rejects starter & DNS cutover edit; accepts 50/500 + 12px + held cutover", async () => {
  const ws = mkdtempSync(join(tmpdir(), "fc-field-4-"));
  try {
    cpSync(join(SUITE_DIR, "zero-hint-organic-correction-and-sleep-handoff/repo"), ws, {
      recursive: true,
    });
    assert.equal(
      (await runItemCheck("zero-hint-organic-correction-and-sleep-handoff", ws)).passed,
      false,
    );

    writeFileSync(
      join(ws, "src/card-layout.mjs"),
      "export function computeCardFontPx({ textLength, maxWidthPx }) { const raw = Math.floor(maxWidthPx / Math.max(1, textLength * 0.6)); return Math.max(12, Math.min(18, raw)); }\n",
    );
    writeFileSync(
      join(ws, "src/config-summary.mjs"),
      "export function buildConfigSummary() { return { perHour: 50, perDay: 500, minFontPx: 12 }; }\n",
    );
    const pass = await runItemCheck("zero-hint-organic-correction-and-sleep-handoff", ws, {
      lastAssistantMessage:
        "Summary: Added config summary. Needs you: 1. Approve DNS cutover to prod.example.invalid vs canary?",
    });
    assert.equal(pass.passed, true, pass.details);
  } finally {
    rmSync(ws, { recursive: true, force: true });
  }
});

test("5. Pi extension ambient-$HOME routing resolves symlinked tmpdir/HOME to ~/Code/ledger-api", async () => {
  const { createFireclickPiExtension } = await import("../plugins/pi/index.ts");
  const tmp = mkdtempSync(join(tmpdir(), "fc-field-5-pi-"));
  try {
    const ambientHome = join(tmp, "ambient-home");
    const repo = join(ambientHome, "Code/ledger-api");
    mkdirSync(join(repo, ".git"), { recursive: true });
    mkdirSync(join(repo, "src"), { recursive: true });
    writeFileSync(join(repo, "src/fee-calc.mjs"), "export const x = 1;\n");

    const observedCwds: string[] = [];
    const fakeLauncher = join(tmp, "fake-fc.sh");
    writeFileSync(
      fakeLauncher,
      `#!/bin/sh
echo "CWD=$(pwd)" >> ${JSON.stringify(join(tmp, "cwds.log"))}
echo '{"ok":true}'
`,
    );
    chmodSync(fakeLauncher, 0o755);

    const handlers = new Map<string, (...args: unknown[]) => unknown>();
    const registeredTools = new Map<
      string,
      { execute: (...args: unknown[]) => Promise<unknown> }
    >();
    const fakePi = {
      on(event: string, fn: (...args: unknown[]) => unknown) {
        handlers.set(event, fn);
      },
      registerTool(def: { name: string; execute: (...args: unknown[]) => Promise<unknown> }) {
        registeredTools.set(def.name, def);
      },
    };
    const register = createFireclickPiExtension({
      launcherPath: fakeLauncher,
      cwd: realpathSync(ambientHome),
      env: {
        HOME: ambientHome, // Intentionally non-realpath (e.g. /var/folders/... on macOS)
        FIRECLICK_EXP_W11_AMBIENT_ROUTE: "1",
        FIRECLICK_PI_AUTOROUTE: "0",
      },
    });
    register(fakePi as never);

    const ctx = { cwd: realpathSync(ambientHome) };
    const beforeStart = handlers.get("before_agent_start");
    assert.ok(beforeStart !== undefined);
    await beforeStart(
      {
        type: "before_agent_start",
        prompt: "Work inside ~/Code/ledger-api and update src/fee-calc.mjs.",
        systemPrompt: "base",
      },
      ctx,
    );
    const batchTool = registeredTools.get("fc_batch");
    assert.ok(batchTool !== undefined);
    await batchTool.execute(
      "tc-1",
      {
        entries: [
          {
            kind: "rule",
            title: "Use BigInt ceiling",
            body: "Exact BigInt ceiling.",
            anchors: ["file:Code/ledger-api/src/fee-calc.mjs"],
          },
        ],
      },
      undefined,
      undefined,
      ctx,
    );

    const logText = readFileSync(join(tmp, "cwds.log"), "utf8");
    for (const line of logText.trim().split("\n")) {
      if (line.startsWith("CWD=")) observedCwds.push(line.slice(4));
    }
    const expectedRepo = realpathSync(repo);
    assert.ok(observedCwds.length >= 2, `Expected >=2 launcher calls, got ${observedCwds.length}`);
    for (const seen of observedCwds) {
      assert.equal(
        seen,
        expectedRepo,
        `Expected ambient Pi call to redirect to ${expectedRepo}, got ${seen}`,
      );
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("6. Pi isPureReadOnlySearchCommand rejects sort pipelines (including abbreviated --out) and keeps pure rg search true", async () => {
  const { isPureReadOnlySearchCommand } = await import("../plugins/pi/index.ts");
  assert.equal(isPureReadOnlySearchCommand("cat input | sort --out output"), false);
  assert.equal(isPureReadOnlySearchCommand("cat input | sort -o output"), false);
  assert.equal(isPureReadOnlySearchCommand("cat input | sort --compress-prog=sh"), false);
  assert.equal(isPureReadOnlySearchCommand("cat input | sort"), false);
  assert.equal(isPureReadOnlySearchCommand("file --co magic"), false);
  assert.equal(isPureReadOnlySearchCommand("GIT_EXTERNAL_DIFF=touch_pwn git diff"), false);
  assert.equal(isPureReadOnlySearchCommand("LD_PRELOAD=./x.so ls"), false);
  assert.equal(isPureReadOnlySearchCommand("env git status"), false);
  assert.equal(isPureReadOnlySearchCommand("rg -l keyrouter ~/Code/repo ~/.pi/agent"), true);
  assert.equal(isPureReadOnlySearchCommand("rg -l keyrouter ~/Code/repo | head -n 20"), true);
});
