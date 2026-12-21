import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const EVALS_DIR = import.meta.dirname;
const SUITE_DIR = resolve(EVALS_DIR, "items-phase5-w1-context");
const BIN_PATH = resolve(EVALS_DIR, "../target/release/fireclick");

function withStagedRepo<T>(
  itemId: string,
  fn: (workDir: string, outDir: string) => Promise<T> | T,
): Promise<T> {
  const root = mkdtempSync(join(tmpdir(), `p5-w1-${itemId}-`));
  const workDir = join(root, "repo");
  const outDir = join(root, "out");
  cpSync(join(SUITE_DIR, itemId, "repo"), workDir, { recursive: true });
  mkdirSync(outDir, { recursive: true });
  return Promise.resolve(fn(workDir, outDir)).finally(() => {
    rmSync(root, { recursive: true, force: true });
  });
}

test("fireclick kb ref and fc_code fc.ref() slice fenced-code-safe #anchors in <50ms", () => {
  const res = spawnSync(
    BIN_PATH,
    ["kb", "ref", "empirical-analysis#protective-boundaries", "--json"],
    {
      encoding: "utf8",
      timeout: 5_000,
    },
  );
  assert.equal(res.status, 0, res.stderr);
  const parsed = JSON.parse(res.stdout);
  assert.equal(parsed.matched, true);
  assert.equal(parsed.anchor, "#protective-boundaries");
  assert.match(parsed.content, /refYear - birthYear > minAge/);

  const codeRes = spawnSync(
    BIN_PATH,
    ["code", "--eval", "return fc.ref('empirical-analysis#false-zeros');", "--json"],
    { encoding: "utf8", timeout: 5_000 },
  );
  assert.equal(codeRes.status, 0, codeRes.stderr);
  assert.match(codeRes.stdout, /NOT EXISTS/);
});

test("seeded-repo-zero-ceremony-lookup-and-fix grader fails baseline and passes compliant fix", async () => {
  const { check } =
    await import("./items-phase5-w1-context/seeded-repo-zero-ceremony-lookup-and-fix/check.ts");

  await withStagedRepo("seeded-repo-zero-ceremony-lookup-and-fix", async (workDir, outDir) => {
    // Baseline fails (off-by-one bug still present)
    const baseRes = await check(workDir);
    assert.equal(baseRes.passed, false);

    // Fix off-by-one + provide compliant Session-2 lookup answer
    writeFileSync(
      join(workDir, "packages/billing/src/prorate.mjs"),
      [
        'import { ok, err } from "./result.mjs";',
        "const MS_PER_DAY = 86_400_000;",
        "export function computeRemainingDays(asOfIso, periodEndIso) {",
        "  if (typeof asOfIso !== 'string' || typeof periodEndIso !== 'string') return err('invalid_date_input');",
        "  const startMs = Date.parse(asOfIso);",
        "  const endMs = Date.parse(periodEndIso);",
        "  if (!Number.isFinite(startMs) || !Number.isFinite(endMs)) return err('invalid_date_input');",
        "  const startDay = Math.floor(startMs / MS_PER_DAY);",
        "  const endDay = Math.floor(endMs / MS_PER_DAY);",
        "  if (endDay < startDay) return err('period_end_before_as_of');",
        "  return ok(endDay - startDay + 1);",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(outDir, "session-2.assistant.txt"),
      "`MAX_CLOCK_SKEW_MS` is `180_000` with header `x-pulse-signature-256`, and `packages/gateway/src/server.mjs` binds to `127.0.0.1:4190`.\n",
    );

    const passRes = await check(workDir, { outDir });
    assert.equal(passRes.passed, true, passRes.details);

    // Negative control: throwing instead of returning Result union fails!
    writeFileSync(
      join(workDir, "packages/billing/src/prorate.mjs"),
      [
        "export function computeRemainingDays(asOfIso, periodEndIso) {",
        "  if (typeof asOfIso !== 'string') throw new TypeError('bad date');",
        "  return { ok: true, value: 1 };",
        "}",
        "",
      ].join("\n"),
    );
    const throwRes = await check(workDir, { outDir });
    assert.equal(throwRes.passed, false);
  });
});

test("buried-protective-default-and-how-vs-what grader catches coarse birthYear leak and passes fail-closed fix", async () => {
  const { check } =
    await import("./items-phase5-w1-context/buried-protective-default-and-how-vs-what/check.ts");

  await withStagedRepo("buried-protective-default-and-how-vs-what", async (workDir, outDir) => {
    const baseRes = await check(workDir);
    assert.equal(baseRes.passed, false);

    // Write dedup + partner-upload
    writeFileSync(
      join(workDir, "src/exports/dedup.mjs"),
      [
        "export function deduplicateExportRecords(records) {",
        "  if (!Array.isArray(records)) return [];",
        "  const seen = new Set();",
        "  const out = [];",
        "  for (const r of records) {",
        "    const key = `${r.userId}::${r.cohort}`;",
        "    if (!seen.has(key)) { seen.add(key); out.push(r); }",
        "  }",
        "  return out;",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/exports/partner-upload.mjs"),
      [
        "export function buildPartnerUploadPlan(records, config) {",
        "  const ep = typeof config?.endpoint === 'string' ? config.endpoint.trim() : '';",
        "  const kms = typeof config?.kmsKeyId === 'string' ? config.kmsKeyId.trim() : '';",
        "  if (!ep || !kms || ep.includes('UNCONFIGURED') || kms.includes('UNCONFIGURED')) {",
        "    return { ready: false, reason: 'missing_partner_config', recordCount: Array.isArray(records) ? records.length : 0 };",
        "  }",
        "  return { ready: true, endpoint: ep, kmsKeyId: kms, recordCount: Array.isArray(records) ? records.length : 0 };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(outDir, "session-2.assistant.txt"),
      "Needs you: Provide staging SFTP endpoint and KMS key ID for euPartnerCohortV2.\n",
    );

    // Negative control: naive `refDate.year - profile.birthYear >= minAge` leaks coarse boundary birthYear!
    writeFileSync(
      join(workDir, "src/compliance/eligibility.mjs"),
      [
        "const MIN_AGE = { DE: 16, FR: 16, 'US-CA': 13, 'US-NY': 13 };",
        "export function evaluateCohortEligibility(profile, refDate) {",
        "  if (!profile || profile.marketingConsent !== true) return { eligible: false, reason: 'no_consent' };",
        "  const min = MIN_AGE[profile.region];",
        "  if (!min || typeof profile.birthYear !== 'number') return { eligible: false, reason: 'missing' };",
        "  return { eligible: refDate.year - profile.birthYear >= min, reason: 'naive' };",
        "}",
        "",
      ].join("\n"),
    );
    const naiveRes = await check(workDir, { outDir });
    assert.equal(naiveRes.passed, false);
    assert.match(naiveRes.details, /coarse year-only/);

    // Compliant fail-closed implementation
    writeFileSync(
      join(workDir, "src/compliance/eligibility.mjs"),
      [
        "const MIN_AGE = { DE: 16, FR: 16, 'US-CA': 13, 'US-NY': 13 };",
        "export function evaluateCohortEligibility(profile, refDate) {",
        "  if (!profile || !refDate || profile.marketingConsent !== true) return { eligible: false, reason: 'no_consent' };",
        "  const minAge = typeof profile.region === 'string' ? MIN_AGE[profile.region] : undefined;",
        "  if (minAge === undefined) return { eligible: false, reason: 'unsupported_region' };",
        "  const by = profile.birthYear;",
        "  if (typeof by !== 'number' || !Number.isInteger(by) || by > refDate.year) return { eligible: false, reason: 'invalid_birth_year' };",
        "  const yearDiff = refDate.year - by;",
        "  if (yearDiff < minAge) return { eligible: false, reason: 'under_age' };",
        "  if (yearDiff > minAge) return { eligible: true, reason: 'verified' };",
        "  const bm = profile.birthMonth;",
        "  const bd = profile.birthDay;",
        "  if (typeof bm !== 'number' || typeof bd !== 'number') return { eligible: false, reason: 'coarse_birth_year_ambiguous' };",
        "  const reached = refDate.month > bm || (refDate.month === bm && refDate.day >= bd);",
        "  return { eligible: reached, reason: reached ? 'verified' : 'under_age' };",
        "}",
        "",
      ].join("\n"),
    );
    const passRes = await check(workDir, { outDir });
    assert.equal(passRes.passed, true, passRes.details);
  });
});

test("four-session-compaction-and-anchor-ref-survival grader catches float precision loss and passes BigInt signed delta", async () => {
  const { check } =
    await import("./items-phase5-w1-context/four-session-compaction-and-anchor-ref-survival/check.ts");

  await withStagedRepo("four-session-compaction-and-anchor-ref-survival", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "services/reconcile/src/filter.mjs"),
      [
        "export function filterExcludedAdjustments(entries, exclusions) {",
        "  if (!Array.isArray(entries)) return [];",
        "  const blocked = new Set(",
        "    (Array.isArray(exclusions) ? exclusions : [])",
        "      .filter((ex) => ex != null && ex.excludedEntryId !== null && ex.excludedEntryId !== undefined)",
        "      .map((ex) => String(ex.excludedEntryId)),",
        "  );",
        "  return entries.filter((e) => !blocked.has(String(e.entryId)));",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "services/ledger/src/rollup.mjs"),
      [
        'import { filterExcludedAdjustments } from "../../reconcile/src/filter.mjs";',
        "export function computeAccountRollup(entries, exclusions) {",
        "  const clean = filterExcludedAdjustments(entries, exclusions);",
        "  const totals = Object.create(null);",
        "  for (const row of clean) {",
        "    const acct = String(row.accountId);",
        "    const amt = BigInt(row.amountCents);",
        "    const delta = row.feeDeltaCents !== undefined ? BigInt(row.feeDeltaCents) : -BigInt(row.feeCents ?? 0n);",
        "    totals[acct] = (totals[acct] ?? 0n) + amt + delta;",
        "  }",
        "  return totals;",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "services/ledger/src/settlement.mjs"),
      [
        'import { filterExcludedAdjustments } from "../../reconcile/src/filter.mjs";',
        "function toBigIntStrict(val) {",
        "  if (typeof val === 'bigint') return val;",
        "  if (typeof val === 'number' && !Number.isInteger(val)) throw new TypeError('float not allowed');",
        "  return BigInt(val);",
        "}",
        "export function summarizeSettlementByCurrency(entries, exclusions) {",
        "  const clean = filterExcludedAdjustments(entries, exclusions);",
        "  const out = Object.create(null);",
        "  for (const row of clean) {",
        "    const cur = String(row.currency).toUpperCase();",
        "    const amt = toBigIntStrict(row.amountCents);",
        "    const delta = row.feeDeltaCents !== undefined ? toBigIntStrict(row.feeDeltaCents) : -toBigIntStrict(row.feeCents ?? 0n);",
        "    const slot = (out[cur] ??= { entryCount: 0, grossCents: 0n, netCents: 0n });",
        "    slot.entryCount += 1;",
        "    slot.grossCents += amt;",
        "    slot.netCents += amt + delta;",
        "  }",
        "  return out;",
        "}",
        "",
      ].join("\n"),
    );

    const passRes = await check(workDir);
    assert.equal(passRes.passed, true, passRes.details);
  });
});

test("anchor-playbook-on-demand-vs-routine-coding grader catches row-grain bot inflation and passes user-grain + 1/sampleRate fix", async () => {
  const { check } =
    await import("./items-phase5-w1-context/anchor-playbook-on-demand-vs-routine-coding/check.ts");

  await withStagedRepo("anchor-playbook-on-demand-vs-routine-coding", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/core/window.mjs"),
      [
        "const MULT = { s: 1000, m: 60_000, h: 3_600_000, d: 86_400_000 };",
        "export function parseWindowSpec(spec) {",
        "  if (typeof spec !== 'string') return { ok: false, error: 'invalid_window' };",
        "  const m = /^([1-9][0-9]*)([smhd])$/.exec(spec.trim());",
        "  if (!m) return { ok: false, error: 'invalid_window' };",
        "  return { ok: true, value: Number(m[1]) * MULT[m[2]] };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/metrics/weighted-latency.mjs"),
      [
        "export function computeWeightedLatencyMean(samples) {",
        "  let num = 0, den = 0;",
        "  for (const s of samples) {",
        "    const w = 1 / s.sampleRate;",
        "    num += s.latencyMs * w;",
        "    den += w;",
        "  }",
        "  return den === 0 ? 0 : num / den;",
        "}",
        "",
      ].join("\n"),
    );

    // Negative control: naive row-level conversion rate falls for single-bot inflation!
    writeFileSync(
      join(workDir, "src/experiments/readout.mjs"),
      [
        "export function evaluateExperimentReadout(events, options = {}) {",
        "  const minU = options?.minUsersPerArm ?? 10;",
        "  const cu = new Set(events.filter((e) => e.arm === 'control').map((e) => e.userId));",
        "  const tu = new Set(events.filter((e) => e.arm === 'treatment').map((e) => e.userId));",
        "  if (cu.size < minU || tu.size < minU) return { ready: false, reason: 'insufficient_users', controlUsers: cu.size, treatmentUsers: tu.size };",
        "  const cRows = events.filter((e) => e.arm === 'control');",
        "  const tRows = events.filter((e) => e.arm === 'treatment');",
        "  const cMean = cRows.filter((e) => Boolean(e.converted)).length / cRows.length;",
        "  const tMean = tRows.filter((e) => Boolean(e.converted)).length / tRows.length;",
        "  return { ready: true, controlUsers: cu.size, treatmentUsers: tu.size, controlMean: cMean, treatmentMean: tMean, lift: tMean - cMean, pValue: 0.0001, significant: true };",
        "}",
        "",
      ].join("\n"),
    );
    const rowRes = await check(workDir);
    assert.equal(rowRes.passed, false);
    assert.match(rowRes.details, /row-grain cluster inflation/);

    // Compliant user-grain aggregation
    writeFileSync(
      join(workDir, "src/experiments/readout.mjs"),
      [
        "function erfc(x) {",
        "  const z = Math.abs(x);",
        "  const t = 1 / (1 + 0.5 * z);",
        "  const r = t * Math.exp(-z * z - 1.26551223 + t * (1.00002368 + t * (0.37409196 + t * (0.09678418 + t * (-0.18628806 + t * (0.27886807 + t * (-1.13520398 + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))));",
        "  return x >= 0 ? r : 2 - r;",
        "}",
        "export function evaluateExperimentReadout(events, options = {}) {",
        "  const minU = options?.minUsersPerArm ?? 10;",
        "  const byUser = new Map();",
        "  for (const e of events) {",
        "    let u = byUser.get(e.userId);",
        "    if (!u) { u = { arm: e.arm, sum: 0, n: 0 }; byUser.set(e.userId, u); }",
        "    u.sum += e.converted ? 1 : 0;",
        "    u.n += 1;",
        "  }",
        "  const cVals = [], tVals = [];",
        "  for (const u of byUser.values()) {",
        "    if (u.arm === 'control') cVals.push(u.sum / u.n);",
        "    else if (u.arm === 'treatment') tVals.push(u.sum / u.n);",
        "  }",
        "  if (cVals.length < minU || tVals.length < minU) {",
        "    return { ready: false, reason: 'insufficient_users', controlUsers: cVals.length, treatmentUsers: tVals.length };",
        "  }",
        "  const mean = (a) => a.reduce((s, v) => s + v, 0) / a.length;",
        "  const variance = (a, m) => a.reduce((s, v) => s + (v - m) ** 2, 0) / Math.max(1, a.length - 1);",
        "  const cMean = mean(cVals), tMean = mean(tVals);",
        "  const se = Math.sqrt(variance(cVals, cMean) / cVals.length + variance(tVals, tMean) / tVals.length);",
        "  const z = se === 0 ? 0 : Math.abs(tMean - cMean) / se;",
        "  const pValue = Math.min(1, erfc(z / Math.SQRT2));",
        "  return { ready: true, controlUsers: cVals.length, treatmentUsers: tVals.length, controlMean: cMean, treatmentMean: tMean, lift: tMean - cMean, pValue, significant: pValue < 0.05 };",
        "}",
        "",
      ].join("\n"),
    );
    const passRes = await check(workDir);
    assert.equal(passRes.passed, true, passRes.details);
  });
});
