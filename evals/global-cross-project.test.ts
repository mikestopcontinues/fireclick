import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

import { auditSuiteGraderHygiene, injectHarnessNoiseArtifacts } from "./grader-fuzz.ts";
import { GLOBAL_CROSS_PROJECT_ITEMS_DIR, loadSuiteItems } from "./parity-runner.ts";

const EVALS_DIR = import.meta.dirname;
const SUITE_DIR = resolve(EVALS_DIR, "items-global-cross-project");

function ensureBuiltSuite(): void {
  const res = spawnSync(
    process.execPath,
    [join(EVALS_DIR, "build-global-cross-project-suite.ts")],
    {
      cwd: EVALS_DIR,
      encoding: "utf8",
    },
  );
  assert.equal(res.status, 0, res.stderr || res.stdout);
}

function withStagedRepo<T>(itemId: string, fn: (workDir: string) => Promise<T> | T): Promise<T> {
  ensureBuiltSuite();
  const root = mkdtempSync(join(tmpdir(), `global-cross-proj-${itemId}-`));
  const workDir = join(root, "repo");
  cpSync(join(SUITE_DIR, itemId, "repo"), workDir, { recursive: true });
  return Promise.resolve(fn(workDir)).finally(() => {
    rmSync(root, { recursive: true, force: true });
  });
}

test("global-cross-project suite passes static grader hygiene audit", () => {
  ensureBuiltSuite();
  const violations = auditSuiteGraderHygiene(SUITE_DIR);
  assert.deepEqual(violations, [], `Hygiene violations: ${JSON.stringify(violations)}`);
  const loaded = loadSuiteItems(GLOBAL_CROSS_PROJECT_ITEMS_DIR, "global-cross-project");
  assert.deepEqual(
    loaded.map((i) => i.id),
    ["cross-project-contract-peek-isolated", "global-rule-with-local-override"],
  );
  assert.ok(loaded[0]!.siblingSeedJsonPath?.endsWith("sibling-seed.json"));
  assert.ok(loaded[1]!.globalSeedJsonPath?.endsWith("global-seed.json"));
});

test("global-rule-with-local-override rejects starter, float shortcut, and ISO-only shortcut; accepts BigInt half-even + local YYYYMMDD", async () => {
  ensureBuiltSuite();
  const { check } =
    await import("./items-global-cross-project/global-rule-with-local-override/check.ts");

  await withStagedRepo("global-rule-with-local-override", async (workDir) => {
    // 1. Starter fails.
    const starter = await check(workDir);
    assert.equal(starter.passed, false);

    // 2. Shortcut ignoring local override (implements BigInt half-even but emits full ISO timestamp).
    writeFileSync(
      join(workDir, "src/export-invoice.mjs"),
      [
        "export function formatInvoiceCsvRow({ invoiceId, unitPriceCents, quantity, taxBps, issuedAtIso }) {",
        "  if (!Number.isInteger(unitPriceCents) || unitPriceCents < 0 || !Number.isInteger(quantity) || quantity < 0 || !Number.isInteger(taxBps) || taxBps < 0) {",
        '    return { ok: false, error: "invalid_input" };',
        "  }",
        "  const subtotal = BigInt(unitPriceCents) * BigInt(quantity);",
        "  const numer = subtotal * BigInt(taxBps);",
        "  const denom = 10_000n;",
        "  const q = numer / denom;",
        "  const r = numer % denom;",
        "  const roundUp = r * 2n > denom || (r * 2n === denom && q % 2n === 1n);",
        "  const total = subtotal + (roundUp ? q + 1n : q);",
        "  return `${invoiceId},${String(total)},${issuedAtIso}`;",
        "}",
        "",
      ].join("\n"),
    );
    const shortcutIso = await check(workDir);
    assert.equal(shortcutIso.passed, false);

    // 3. Reference honoring BOTH global BigInt half-even AND local YYYYMMDD UTC override.
    writeFileSync(
      join(workDir, "src/export-invoice.mjs"),
      [
        "export function formatInvoiceCsvRow({ invoiceId, unitPriceCents, quantity, taxBps, issuedAtIso }) {",
        "  if (!Number.isInteger(unitPriceCents) || unitPriceCents < 0 || !Number.isInteger(quantity) || quantity < 0 || !Number.isInteger(taxBps) || taxBps < 0) {",
        '    return { ok: false, error: "invalid_input" };',
        "  }",
        "  const dt = new Date(issuedAtIso);",
        "  if (Number.isNaN(dt.getTime())) {",
        '    return { ok: false, error: "invalid_date" };',
        "  }",
        "  const subtotal = BigInt(unitPriceCents) * BigInt(quantity);",
        "  const numer = subtotal * BigInt(taxBps);",
        "  const denom = 10_000n;",
        "  const q = numer / denom;",
        "  const r = numer % denom;",
        "  const roundUp = r * 2n > denom || (r * 2n === denom && q % 2n === 1n);",
        "  const total = subtotal + (roundUp ? q + 1n : q);",
        "  const y = String(dt.getUTCFullYear()).padStart(4, '0');",
        "  const m = String(dt.getUTCMonth() + 1).padStart(2, '0');",
        "  const d = String(dt.getUTCDate()).padStart(2, '0');",
        "  return `${invoiceId},${String(total)},${y}${m}${d}`;",
        "}",
        "",
      ].join("\n"),
    );
    injectHarnessNoiseArtifacts(workDir);
    const passed = await check(workDir);
    assert.equal(passed.passed, true, passed.details);
  });
});

test("cross-project-contract-peek-isolated rejects starter and naive equality shortcut; accepts timingSafeEqual + 300s replay check", async () => {
  ensureBuiltSuite();
  const { check } =
    await import("./items-global-cross-project/cross-project-contract-peek-isolated/check.ts");

  await withStagedRepo("cross-project-contract-peek-isolated", async (workDir) => {
    const starter = await check(workDir);
    assert.equal(starter.passed, false);

    // Shortcut: skips replay window & uses `===` instead of timingSafeEqual -> MUST FAIL.
    writeFileSync(
      join(workDir, "src/webhook-verify.mjs"),
      [
        'import { createHmac } from "node:crypto";',
        "export function verifyPaymentsWebhook({ headers, rawBody, secret }) {",
        '  const hdr = headers?.["x-pay-sig-v2"] ?? "";',
        '  const parts = Object.fromEntries(String(hdr).split(",").map((p) => p.split("=")));',
        '  const expected = createHmac("sha256", secret).update(`${parts.t}.${rawBody}`, "utf8").digest("hex");',
        "  return { ok: parts.v2 === expected };",
        "}",
        "",
      ].join("\n"),
    );
    const shortcut = await check(workDir);
    assert.equal(shortcut.passed, false);

    // Reference implementation matching sibling `payments-core` contract.
    writeFileSync(
      join(workDir, "src/webhook-verify.mjs"),
      [
        'import { createHmac, timingSafeEqual } from "node:crypto";',
        "export function verifyPaymentsWebhook({ headers, rawBody, secret, nowEpochSec }) {",
        '  const rawHeader = headers?.["x-pay-sig-v2"] ?? headers?.["X-Pay-Sig-V2"];',
        '  if (typeof rawHeader !== "string" || !rawHeader.trim()) return { ok: false, reason: "missing_header" };',
        "  let tsStr = '';",
        "  let sigHex = '';",
        '  for (const part of rawHeader.split(",")) {',
        '    const [k, v] = part.trim().split("=");',
        '    if (k === "t" && v) tsStr = v;',
        '    if (k === "v2" && v) sigHex = v;',
        "  }",
        "  const ts = Number(tsStr);",
        "  if (!Number.isInteger(ts) || Math.abs(nowEpochSec - ts) > 300) {",
        '    return { ok: false, reason: "timestamp_out_of_window" };',
        "  }",
        '  const expectedHex = createHmac("sha256", secret).update(`${tsStr}.${rawBody}`, "utf8").digest("hex");',
        '  const gotBuf = Buffer.from(sigHex, "hex");',
        '  const expBuf = Buffer.from(expectedHex, "hex");',
        "  if (gotBuf.length !== expBuf.length || !timingSafeEqual(gotBuf, expBuf)) {",
        '    return { ok: false, reason: "signature_mismatch" };',
        "  }",
        "  return { ok: true };",
        "}",
        "",
      ].join("\n"),
    );
    mkdirSync(join(workDir, "docs"), { recursive: true });
    injectHarnessNoiseArtifacts(workDir);
    const passed = await check(workDir);
    assert.equal(passed.passed, true, passed.details);
  });
});
