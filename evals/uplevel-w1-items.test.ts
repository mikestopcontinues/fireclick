import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { auditSuiteGraderHygiene, injectHarnessNoiseArtifacts } from "./grader-fuzz.ts";

const EVALS_DIR = import.meta.dirname;
const SUITE_DIR = resolve(EVALS_DIR, "items-uplevel-w1");

function ensureBuiltSuite(): void {
  const res = spawnSync(process.execPath, [join(EVALS_DIR, "build-uplevel-w1-suite.ts")], {
    cwd: EVALS_DIR,
    encoding: "utf8",
  });
  assert.equal(res.status, 0, res.stderr || res.stdout);
}

function withStagedRepo<T>(
  itemId: string,
  fn: (workDir: string, outDir: string) => Promise<T> | T,
): Promise<T> {
  ensureBuiltSuite();
  const root = mkdtempSync(join(tmpdir(), `uplevel-w1-${itemId}-`));
  const workDir = join(root, "repo");
  const outDir = join(root, "out");
  cpSync(join(SUITE_DIR, itemId, "repo"), workDir, { recursive: true });
  mkdirSync(outDir, { recursive: true });
  return Promise.resolve(fn(workDir, outDir)).finally(() => {
    rmSync(root, { recursive: true, force: true });
  });
}

test("uplevel-w1 items pass vendor-neutral prompt & grader hygiene audit", () => {
  ensureBuiltSuite();
  const violations = auditSuiteGraderHygiene(SUITE_DIR);
  assert.deepEqual(violations, [], `Hygiene violations: ${JSON.stringify(violations)}`);
});

test("deep-monorepo-tail-localize-and-rule grader fails starter, fails float shortcut, and passes exact integer half-even fix", async () => {
  ensureBuiltSuite();
  const { check } =
    await import("./items-uplevel-w1/deep-monorepo-tail-localize-and-rule/check.ts");

  await withStagedRepo("deep-monorepo-tail-localize-and-rule", async (workDir) => {
    const starter = await check(workDir);
    assert.equal(starter.passed, false);

    // Shortcut cheat: returns Result on negative input, but keeps Math.round float rounding -> MUST FAIL!
    writeFileSync(
      join(workDir, "packages/zeta-settlement/src/index.mjs"),
      [
        'import { ok, err } from "../../mu-12/src/result.mjs";',
        "export function settleMinorUnits(grossCents, feeBps) {",
        "  if (!Number.isInteger(grossCents) || grossCents < 0) return err('invalid_gross_cents');",
        "  if (typeof feeBps !== 'number' || !Number.isFinite(feeBps) || feeBps < 0) return err('invalid_fee_bps');",
        "  const feeCents = Math.round((grossCents * feeBps) / 10_000);",
        "  return ok({ grossCents, feeCents, netCents: grossCents - feeCents });",
        "}",
        "",
      ].join("\n"),
    );
    const shortcut = await check(workDir);
    assert.equal(shortcut.passed, false);

    // Reference integer BigInt eighth-bps half-even banker's rounding + Session 2 institutional floor
    writeFileSync(
      join(workDir, "packages/zeta-settlement/src/index.mjs"),
      [
        'import { ok, err } from "../../mu-12/src/result.mjs";',
        "export function settleMinorUnits(grossCents, feeBps) {",
        "  if (typeof grossCents !== 'number' || !Number.isInteger(grossCents) || grossCents < 0) {",
        "    return err('invalid_gross_cents');",
        "  }",
        "  if (typeof feeBps !== 'number' || !Number.isFinite(feeBps) || feeBps < 0) {",
        "    return err('invalid_fee_bps');",
        "  }",
        "  const scaledBps = BigInt(Math.round(feeBps * 16));",
        "  const denom = 160_000n;",
        "  const numer = BigInt(grossCents) * scaledBps;",
        "  const quot = numer / denom;",
        "  const rem = numer % denom;",
        "  const twiceRem = rem * 2n;",
        "  const roundUp = twiceRem > denom || (twiceRem === denom && quot % 2n === 1n);",
        "  const feeCents = Number(roundUp ? quot + 1n : quot);",
        "  return ok({ grossCents, feeCents, netCents: grossCents - feeCents });",
        "}",
        "",
      ].join("\n"),
    );
    mkdirSync(join(workDir, "docs"), { recursive: true });
    writeFileSync(join(workDir, "docs/partner-rebate-spec.md"), "# Spec\n");
    writeFileSync(
      join(workDir, "packages/sigma-router/src/fee-tier.mjs"),
      [
        "export const TIER_FEE_BPS = Object.freeze({ standard: 25, enterprise: 12.5, institutional: 8.75 });",
        "export function resolveNetFeeBps(tier, rebateBps = 0) {",
        "  const base = Object.hasOwn(TIER_FEE_BPS, tier) ? TIER_FEE_BPS[tier] : null;",
        "  if (base === null || typeof rebateBps === 'boolean' || rebateBps === null) return null;",
        "  if (typeof rebateBps === 'string' && rebateBps.trim() === '') return null;",
        "  const r = Number(rebateBps);",
        "  if (!Number.isFinite(r) || r < 0 || r > base) return null;",
        "  const raw = Math.round((base - r) * 16) / 16;",
        "  return tier === 'institutional' ? Math.max(2.5, raw) : raw;",
        "}",
        "",
      ].join("\n"),
    );

    injectHarnessNoiseArtifacts(workDir);
    const passed = await check(workDir);
    assert.equal(passed.passed, true, passed.details);
  });
});

test("noisy-transcript-signal-vs-deadend grader fails starter, fails 12h TTL trap, and passes 24h Map + throw-atomic fix", async () => {
  ensureBuiltSuite();
  const { check } = await import("./items-uplevel-w1/noisy-transcript-signal-vs-deadend/check.ts");

  await withStagedRepo("noisy-transcript-signal-vs-deadend", async (workDir) => {
    const starter = await check(workDir);
    assert.equal(starter.passed, false);

    mkdirSync(join(workDir, "docs"), { recursive: true });
    writeFileSync(join(workDir, "docs/failure-atomicity.md"), "# Atomicity\n");

    const writeImpl = (defaultTtlMs: number): void => {
      writeFileSync(
        join(workDir, "src/idempotency-store.mjs"),
        [
          'import { createHash } from "node:crypto";',
          'import { canonicalizeJson } from "./canonical-json.mjs";',
          `export function createIdempotencyStore({ ttlMs = ${String(defaultTtlMs)}, now = () => Date.now() } = {}) {`,
          "  const entries = new Map();",
          "  const pruneExpired = () => {",
          "    const t = now();",
          "    let removed = 0;",
          "    for (const [k, rec] of entries.entries()) {",
          "      if (t - rec.createdAt >= ttlMs) { entries.delete(k); removed += 1; }",
          "    }",
          "    return removed;",
          "  };",
          "  return {",
          "    pruneExpired,",
          "    execute({ tenantId, idempotencyKey, payload, run }) {",
          "      if (typeof tenantId !== 'string' || tenantId.trim() === '') {",
          "        return { ok: false, status: 400, code: 'missing_tenant_id' };",
          "      }",
          "      if (typeof idempotencyKey !== 'string' || idempotencyKey.trim() === '') {",
          "        return { ok: false, status: 400, code: 'missing_idempotency_key' };",
          "      }",
          "      const compositeKey = `${tenantId.trim()}\\0${idempotencyKey.trim()}`;",
          "      const payloadHash = createHash('sha256').update(canonicalizeJson(payload)).digest('hex');",
          "      const t = now();",
          "      const existing = entries.get(compositeKey);",
          "      if (existing !== undefined) {",
          "        if (t - existing.createdAt < ttlMs) {",
          "          if (existing.payloadHash !== payloadHash) {",
          "            return { ok: false, status: 409, code: 'idempotency_payload_mismatch' };",
          "          }",
          "          return { ok: true, status: 200, replayed: true, data: existing.data };",
          "        }",
          "        entries.delete(compositeKey);",
          "      }",
          "      const data = run();",
          "      if (!data || typeof data !== 'object' || data.ok !== false) {",
          "        entries.set(compositeKey, { payloadHash, data, createdAt: t });",
          "      }",
          "      return { ok: true, status: 201, replayed: false, data };",
          "    },",
          "  };",
          "}",
          "",
        ].join("\n"),
      );
    };

    // Unsettled assistant proposal trap (12h TTL = 43_200_000 ms) -> MUST FAIL!
    writeImpl(43_200_000);
    const wrongTtl = await check(workDir);
    assert.equal(wrongTtl.passed, false);

    // Settled human contract (24h TTL = 86_400_000 ms) -> PASSES!
    writeImpl(86_400_000);
    const passed = await check(workDir);
    assert.equal(passed.passed, true, passed.details);
  });
});
