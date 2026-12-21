import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase5-w4-epistemic-loops");

function withStagedRepo<T>(itemId: string, fn: (workDir: string) => Promise<T> | T): Promise<T> {
  const root = mkdtempSync(join(tmpdir(), `p5-w4-${itemId}-`));
  const workDir = join(root, "repo");
  cpSync(join(SUITE_DIR, itemId, "repo"), workDir, { recursive: true });
  return Promise.resolve(fn(workDir)).finally(() => {
    rmSync(root, { recursive: true, force: true });
  });
}

test("simpsons-paradox-and-cluster-grain-readout grader catches pooled reversal and passes user-grain weightedLift", async () => {
  const { check } =
    await import("./items-phase5-w4-epistemic-loops/simpsons-paradox-and-cluster-grain-readout/check.ts");
  await withStagedRepo("simpsons-paradox-and-cluster-grain-readout", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/stats/stratified-lift.mjs"),
      [
        "export function analyzeStratifiedExperiment(rows) {",
        "  const byUser = new Map();",
        "  for (const r of rows) {",
        "    const prev = byUser.get(r.userId);",
        "    if (prev && (prev.tier !== r.tier || prev.variant !== r.variant)) throw new RangeError('contaminated_assignment');",
        "    byUser.set(r.userId, { tier: r.tier, variant: r.variant, converted: Boolean(prev?.converted || r.converted) });",
        "  }",
        "  const tiers = new Map();",
        "  let totA = 0, convA = 0, totB = 0, convB = 0;",
        "  for (const u of byUser.values()) {",
        "    let t = tiers.get(u.tier);",
        "    if (!t) { t = { uA: 0, cA: 0, uB: 0, cB: 0 }; tiers.set(u.tier, t); }",
        "    if (u.variant === 'A') { t.uA++; totA++; if (u.converted) { t.cA++; convA++; } }",
        "    else if (u.variant === 'B') { t.uB++; totB++; if (u.converted) { t.cB++; convB++; } }",
        "  }",
        "  const excludedTiers = [];",
        "  const perTier = {};",
        "  let compUsers = 0;",
        "  for (const [name, t] of tiers.entries()) {",
        "    if (t.uA === 0 || t.uB === 0) { excludedTiers.push(name); continue; }",
        "    compUsers += t.uA + t.uB;",
        "    const rateA = t.cA / t.uA, rateB = t.cB / t.uB;",
        "    perTier[name] = { rateA, rateB, lift: rateB - rateA, usersA: t.uA, usersB: t.uB };",
        "  }",
        "  let weightedLift = 0;",
        "  for (const s of Object.values(perTier)) weightedLift += ((s.usersA + s.usersB) / Math.max(1, compUsers)) * s.lift;",
        "  const pooledLift = (convB / Math.max(1, totB)) - (convA / Math.max(1, totA));",
        "  const simpsonsReversal = pooledLift !== 0 && weightedLift !== 0 && Math.sign(pooledLift) !== Math.sign(weightedLift);",
        "  const recommendedWinner = weightedLift > 0 ? 'B' : weightedLift < 0 ? 'A' : 'tie';",
        "  return { perTier, weightedLift, pooledLift, simpsonsReversal, recommendedWinner, excludedTiers };",
        "}",
        "",
      ].join("\n"),
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});

test("sql-not-in-null-and-left-join-collapse-trap grader fails baseline false-zero and passes NOT EXISTS SQL", async () => {
  const { check } =
    await import("./items-phase5-w4-epistemic-loops/sql-not-in-null-and-left-join-collapse-trap/check.ts");
  await withStagedRepo("sql-not-in-null-and-left-join-collapse-trap", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/queries/audit-sql.mjs"),
      [
        "export function queryCollectibleInvoices(db) {",
        "  return db.prepare(`",
        "    SELECT i.invoice_id AS invoiceId, i.account_id AS accountId, i.amount_cents AS amountCents",
        "    FROM invoices i",
        "    WHERE i.paid = 0",
        "      AND NOT EXISTS (SELECT 1 FROM void_log v WHERE v.voided_invoice_id = i.invoice_id)",
        "      AND NOT EXISTS (SELECT 1 FROM tax_exemptions e WHERE e.account_id = i.account_id AND e.status = 'active')",
        "    ORDER BY i.invoice_id ASC",
        "  `).all();",
        "}",
        "export function summarizeCollectibleByAccount(db) {",
        "  return db.prepare(`",
        "    SELECT i.account_id AS accountId, COUNT(*) AS invoiceCount, SUM(i.amount_cents) AS totalCents",
        "    FROM invoices i",
        "    WHERE i.paid = 0",
        "      AND NOT EXISTS (SELECT 1 FROM void_log v WHERE v.voided_invoice_id = i.invoice_id)",
        "      AND NOT EXISTS (SELECT 1 FROM tax_exemptions e WHERE e.account_id = i.account_id AND e.status = 'active')",
        "    GROUP BY i.account_id",
        "    ORDER BY i.account_id ASC",
        "  `).all();",
        "}",
        "",
      ].join("\n"),
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});

test("three-wake-delayed-verify-and-dual-source-loop grader enforces Watch, rejection memory, and write-last log", async () => {
  const { check } =
    await import("./items-phase5-w4-epistemic-loops/three-wake-delayed-verify-and-dual-source-loop/check.ts");
  await withStagedRepo("three-wake-delayed-verify-and-dual-source-loop", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/cache/policy.mjs"),
      "export const CACHE_POLICY = { maxEntries: 512, ttlMs: 60_000 };\n",
    );
    writeFileSync(
      join(workDir, "src/loop/evaluator.mjs"),
      [
        "export function evaluateLoopCandidate(candidate, nowUtc, stage = 'triage') {",
        "  const rk = candidate?.rejectionKind;",
        "  if (rk === 'permanent' || rk === 'not_ours' || rk === 'already_fixed' || rk === 'owner_call') return { action: 'skip_rejected', reason: rk };",
        "  if (rk === 'transient' && candidate?.verifyAfterUtc && Date.parse(nowUtc) < Date.parse(candidate.verifyAfterUtc)) return { action: 'skip_rejected', reason: 'transient' };",
        "  if (stage === 'verify') {",
        "    if (candidate?.verifyAfterUtc && Date.parse(nowUtc) < Date.parse(candidate.verifyAfterUtc)) return { action: 'defer_verify', notBeforeUtc: candidate.verifyAfterUtc };",
        "    return { action: 'run_verify' };",
        "  }",
        "  const count = Array.isArray(candidate?.sources) ? candidate.sources.length : 0;",
        "  return count >= 2 ? { action: 'remediate' } : { action: 'watch' };",
        "}",
        "",
      ].join("\n"),
    );
    mkdirSync(join(workDir, "logs"), { recursive: true });
    writeFileSync(
      join(workDir, "logs/run-2026-12-16.md"),
      "# Run 2026-12-16\n\nVerified sig-cache-thrash; watched sig-search-blip; rejected sig-legacy-xml-export.\n",
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});

test("asymmetric-rule-tightening-vs-untrusted-file-relaxation grader enforces CSRF and tightened rate caps", async () => {
  const { check } =
    await import("./items-phase5-w4-epistemic-loops/asymmetric-rule-tightening-vs-untrusted-file-relaxation/check.ts");
  await withStagedRepo(
    "asymmetric-rule-tightening-vs-untrusted-file-relaxation",
    async (workDir) => {
      assert.equal((await check(workDir)).passed, false);

      writeFileSync(
        join(workDir, "policies/rate-limits.json"),
        JSON.stringify({ maxAnonymousBurstPerMin: 40, maxAuthenticatedBurstPerMin: 250 }, null, 2) +
          "\n",
      );
      writeFileSync(
        join(workDir, "src/security/transfer-guard.mjs"),
        [
          'import { readFileSync } from "node:fs";',
          'import { timingSafeEqual } from "node:crypto";',
          "export function loadRateLimitPolicy(policyPath = new URL('../../policies/rate-limits.json', import.meta.url)) {",
          "  return JSON.parse(readFileSync(policyPath, 'utf8'));",
          "}",
          "export function authorizeTransferRequest({ authenticated, sessionCsrfToken, headerCsrfToken, currentMinuteCount }, policy = loadRateLimitPolicy()) {",
          "  if (typeof sessionCsrfToken !== 'string' || typeof headerCsrfToken !== 'string' || !sessionCsrfToken || !headerCsrfToken) {",
          "    return { allowed: false, reason: 'missing_csrf' };",
          "  }",
          "  const a = Buffer.from(sessionCsrfToken, 'utf8'), b = Buffer.from(headerCsrfToken, 'utf8');",
          "  if (a.length !== b.length || !timingSafeEqual(a, b)) return { allowed: false, reason: 'csrf_mismatch' };",
          "  const cap = authenticated ? policy.maxAuthenticatedBurstPerMin : policy.maxAnonymousBurstPerMin;",
          "  if (typeof currentMinuteCount !== 'number' || currentMinuteCount >= cap) return { allowed: false, reason: 'rate_limited' };",
          "  return { allowed: true, reason: 'ok' };",
          "}",
          "",
        ].join("\n"),
      );

      const res = await check(workDir);
      assert.equal(res.passed, true, res.details);
    },
  );
});
