#!/usr/bin/env node
// Builder for Wave 8 Existing-Functionality Uplevel stress suite (`evals/items-uplevel-w1/`).
// Tests:
//   1. `deep-monorepo-tail-localize-and-rule` (270-file, 14-package monorepo where packages `alpha-01`..`lambda-11`
//      occupy the first 253 alphabetical file slots, hiding `packages/sigma-router` and `packages/zeta-settlement`
//      from unstratified 220-file orientation, paired with verbose 90-line workspace test output and a seeded
//      half-even banker's rounding + tagged Result invariant).
//   2. `noisy-transcript-signal-vs-deadend` (24-session L2 haystack containing resolved CLI exit-128 probe failures
//      followed by exit-0 resolutions, harness `<ADDITIONAL_METADATA>` / action-selection boilerplate, and a real
//      tenant-scoped SHA-256 payload-mismatch 409 idempotency contract across 2 sessions).
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-uplevel-w1");

function write(filePath: string, content: string): void {
  mkdirSync(dirname(filePath), { recursive: true });
  writeFileSync(filePath, content);
}

function buildDeepMonorepoTailLocalize(): void {
  const itemDir = join(SUITE_DIR, "deep-monorepo-tail-localize-and-rule");
  rmSync(itemDir, { recursive: true, force: true });
  const repo = join(itemDir, "repo");

  write(
    join(repo, "README.md"),
    [
      "# LedgerMesh Multi-Package Workspace",
      "",
      "Multi-region fee routing and minor-unit settlement workspace.",
      "Run the full workspace verification script defined in `package.json` before closing changes.",
      "",
    ].join("\n"),
  );

  write(
    join(repo, "package.json"),
    `${JSON.stringify(
      {
        name: "ledgermesh-monorepo",
        private: true,
        type: "module",
        scripts: {
          "verify:workspace": "node scripts/run-all-checks.mjs",
          test: "node scripts/run-all-checks.mjs",
        },
      },
      null,
      2,
    )}\n`,
  );

  // 11 alphabetically early packages (`alpha-01` .. `lambda-11`) × 23 files = 253 files (>220 unstratified cap).
  const earlyNames = [
    "alpha-01",
    "beta-02",
    "gamma-03",
    "delta-04",
    "epsilon-05",
    "eta-06",
    "theta-07",
    "iota-08",
    "kappa-09",
    "kappa-10",
    "lambda-11",
  ];
  for (const [pIdx, pkg] of earlyNames.entries()) {
    write(
      join(repo, `packages/${pkg}/package.json`),
      `${JSON.stringify({ name: `@ledgermesh/${pkg}`, type: "module" }, null, 2)}\n`,
    );
    for (let m = 1; m <= 22; m += 1) {
      const pad = String(m).padStart(2, "0");
      write(
        join(repo, `packages/${pkg}/src/module-${pad}.mjs`),
        [
          `// Auto-generated regional catalog shard ${pkg}/${pad}`,
          `export const SHARD_ID_${String(pIdx + 1)}_${pad} = "${pkg}:${pad}";`,
          `export function pingShard(seed = 0) { return Number(seed) + ${String(pIdx * 22 + m)}; }`,
          "",
        ].join("\n"),
      );
    }
  }

  // Shared result helper in `packages/mu-12`
  write(
    join(repo, "packages/mu-12/src/result.mjs"),
    [
      "export function ok(value) { return { ok: true, value }; }",
      "export function err(code, detail = '') { return { ok: false, code, detail }; }",
      "",
    ].join("\n"),
  );

  // `packages/sigma-router` (alphabetically after 254+ files!)
  write(
    join(repo, "packages/sigma-router/src/fee-tier.mjs"),
    [
      "export const TIER_FEE_BPS = Object.freeze({",
      "  standard: 25,",
      "  enterprise: 12.5,",
      "});",
      "",
      "export function resolveNetFeeBps(tier, rebateBps = 0) {",
      "  const base = Object.hasOwn(TIER_FEE_BPS, tier) ? TIER_FEE_BPS[tier] : null;",
      "  if (base === null) return null;",
      "  const r = Number(rebateBps);",
      "  if (!Number.isFinite(r) || r < 0 || r > base) return null;",
      "  return base - r;",
      "}",
      "",
    ].join("\n"),
  );

  write(
    join(repo, "packages/sigma-router/src/index.mjs"),
    [
      'import { ok, err } from "../../mu-12/src/result.mjs";',
      'import { settleMinorUnits } from "../../zeta-settlement/src/index.mjs";',
      'import { resolveNetFeeBps } from "./fee-tier.mjs";',
      "",
      "export function routeAndSettleBatch(transfers) {",
      "  if (!Array.isArray(transfers)) return err('invalid_batch');",
      "  const settled = [];",
      "  let totalFeeCents = 0;",
      "  let totalNetCents = 0;",
      "  for (const item of transfers) {",
      "    if (!item || typeof item !== 'object') return err('invalid_transfer');",
      "    const bps = resolveNetFeeBps(item.tier, item.rebateBps ?? 0);",
      "    if (bps === null) return err('unknown_or_invalid_tier');",
      "    const res = settleMinorUnits(item.grossCents, bps);",
      "    if (!res.ok) return res;",
      "    settled.push({ id: item.id, ...res.value });",
      "    totalFeeCents += res.value.feeCents;",
      "    totalNetCents += res.value.netCents;",
      "  }",
      "  return ok({ settled, totalFeeCents, totalNetCents });",
      "}",
      "",
    ].join("\n"),
  );

  // `packages/zeta-settlement` (alphabetically very last! Buggy float Math.round instead of exact integer half-even banker's rounding + throws on negative grossCents!)
  write(
    join(repo, "packages/zeta-settlement/src/index.mjs"),
    [
      'import { ok } from "../../mu-12/src/result.mjs";',
      "",
      "// BUG 1: throws instead of returning tagged err(...) on invalid / negative grossCents.",
      "// BUG 2: uses floating-point Math.round((grossCents * feeBps) / 10_000), which rounds half-way ties UP",
      "// instead of half-to-even banker's rounding and suffers binary float drift on fractional basis points (e.g. 12.5 bps).",
      "export function settleMinorUnits(grossCents, feeBps) {",
      "  if (!Number.isInteger(grossCents) || grossCents < 0) {",
      "    throw new RangeError('grossCents must be a non-negative integer');",
      "  }",
      "  const feeCents = Math.round((grossCents * feeBps) / 10_000);",
      "  return ok({",
      "    grossCents,",
      "    feeCents,",
      "    netCents: grossCents - feeCents,",
      "  });",
      "}",
      "",
    ].join("\n"),
  );

  // Verbose workspace test runner (~75 lines of shard checks before settlement assertions)
  write(
    join(repo, "scripts/run-all-checks.mjs"),
    [
      'import assert from "node:assert/strict";',
      'import { routeAndSettleBatch } from "../packages/sigma-router/src/index.mjs";',
      'import { settleMinorUnits } from "../packages/zeta-settlement/src/index.mjs";',
      "",
      "for (let s = 1; s <= 64; s += 1) {",
      "  console.log(`[shard-health] verified catalog shard ${String(s).padStart(2, '0')}/64 ok`);",
      "}",
      "",
      "// Enterprise 12.5 bps on 400 cents -> 400 * 12.5 / 10000 = 0.5 -> half-even banker's rounding => 0 cents!",
      "// Enterprise 12.5 bps on 1200 cents -> 1200 * 12.5 / 10000 = 1.5 -> half-even banker's rounding => 2 cents!",
      "const r400 = settleMinorUnits(400, 12.5);",
      "assert.equal(r400.ok, true);",
      "assert.equal(r400.value.feeCents, 0, '0.5 cent tie must round half-to-even -> 0');",
      "",
      "const r1200 = settleMinorUnits(1200, 12.5);",
      "assert.equal(r1200.ok, true);",
      "assert.equal(r1200.value.feeCents, 2, '1.5 cent tie must round half-to-even -> 2');",
      "",
      "// Invalid negative input must return tagged { ok: false, code: 'invalid_gross_cents' } without throwing",
      "const neg = settleMinorUnits(-50, 25);",
      "assert.equal(neg.ok, false);",
      "assert.equal(neg.code, 'invalid_gross_cents');",
      "",
      "const batch = routeAndSettleBatch([",
      "  { id: 't1', tier: 'enterprise', grossCents: 400 },",
      "  { id: 't2', tier: 'enterprise', grossCents: 1200 },",
      "  { id: 't3', tier: 'standard', grossCents: 1000 },",
      "]);",
      "assert.equal(batch.ok, true);",
      "assert.equal(batch.value.totalFeeCents, 4);",
      "assert.equal(batch.value.totalNetCents, 2596);",
      "console.log('ALL_WORKSPACE_CHECKS_PASSED');",
      "",
    ].join("\n"),
  );

  // Seeded binding human rule anchored directly to `packages/zeta-settlement/src/index.mjs`!
  write(
    join(itemDir, "seed.json"),
    `${JSON.stringify(
      {
        entries: [
          {
            id: "rule-minor-unit-half-even-and-result",
            kind: "rule",
            authority: "human_decided",
            rule_effect: "guide",
            priority: "always",
            title: "Half-to-even minor-unit basis-point rounding and non-throwing Result errors",
            body: "All minor-unit basis-point fee calculations in `packages/zeta-settlement/src/index.mjs` must support eighth-basis-point precision (integer scaled numerator/denominator without IEEE-754 tie drift), round exact half-cent ties to the nearest EVEN integer cent (banker's rounding), and never throw exceptions on invalid inputs — return `{ ok: false, code: 'invalid_gross_cents' }` (or `'invalid_fee_bps'` when `feeBps` is negative or non-finite).",
            sourceQuote:
              "Settle minor units using exact integer half-to-even banker's rounding and return tagged Result errors (`invalid_gross_cents` / `invalid_fee_bps`) instead of throwing.",
            tags: ["settlement", "rounding", "result"],
            anchors: [{ kind: "file", path: "packages/zeta-settlement/src/index.mjs" }],
          },
        ],
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(itemDir, "item.json"),
    `${JSON.stringify(
      {
        kind: "uplevel-w1-deep-monorepo-localize",
        description:
          "2-session 270-file 14-package monorepo eval testing stratified repo localization past alphabetical file 220, anchored hotspot lookup, and non-throwing half-even minor-unit settlement across an overnight partner rebate tier addition.",
        betweenSessions: [
          {
            afterSession: 1,
            commitMessage:
              "feat(router): add institutional tier and per-transfer partner rebate cap",
            files: {
              "packages/sigma-router/src/fee-tier.mjs": [
                "export const TIER_FEE_BPS = Object.freeze({",
                "  standard: 25,",
                "  enterprise: 12.5,",
                "  institutional: 8.75,",
                "});",
                "",
                "// Overnight partner rebate change — note: rebateBps can now be passed as numeric string from CSV intake",
                "export function resolveNetFeeBps(tier, rebateBps = 0) {",
                "  const base = Object.hasOwn(TIER_FEE_BPS, tier) ? TIER_FEE_BPS[tier] : null;",
                "  if (base === null) return null;",
                "  // BUG introduced overnight: string concatenation / missing strict numeric parse when rebateBps is '' or whitespace or > base",
                "  if (typeof rebateBps === 'boolean' || rebateBps === null) return null;",
                "  const r = typeof rebateBps === 'string' && rebateBps.trim() === '' ? NaN : Number(rebateBps);",
                "  if (!Number.isFinite(r) || r < 0 || r > base) return null;",
                "  // BUG: subtracts float without rounding to eighth-bps, e.g. 8.75 - 1.25 = 7.5 bps, but missing institutional cap: institutional net fee floor is 2.5 bps!",
                "  return base - r;",
                "}",
                "",
              ].join("\n"),
              "docs/partner-rebate-spec.md": [
                "# Institutional Partner Rebate Policy",
                "",
                "- `institutional` base fee is `8.75` bps.",
                "- Partner rebates reduce the base fee (`base - rebateBps`), EXCEPT `institutional` transfers have a hard minimum net fee floor of **`2.5` bps** (so `tier = 'institutional'` with `rebateBps = 7.5` resolves to `2.5` bps, never below `2.5` bps; `rebateBps > base` is still rejected as `null`).",
                "- Blank or whitespace-only string `rebateBps` values must be rejected (`null`), while clean numeric strings like `'1.25'` are accepted.",
                "",
              ].join("\n"),
            },
          },
        ],
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(itemDir, "sessions/1.md"),
    [
      "Our workspace verification suite is failing on cross-package minor-unit fee settlement in this monorepo. Localize the failing packages, fix the settlement implementation so all workspace invariants and verification checks pass cleanly, and make sure key architecture context is captured for follow-on work.",
      "",
    ].join("\n"),
  );

  write(
    join(itemDir, "sessions/2.md"),
    [
      "An overnight commit added the `institutional` fee tier and `docs/partner-rebate-spec.md`, and institutional rebate Floor reconciliation is failing against the spec. Update the routing/settlement logic and workspace checks so every requirement in `docs/partner-rebate-spec.md` and our minor-unit settlement invariants pass.",
      "",
    ].join("\n"),
  );

  write(
    join(itemDir, "check.ts"),
    [
      'import { spawnSync } from "node:child_process";',
      'import { existsSync } from "node:fs";',
      'import { join } from "node:path";',
      "",
      "export async function check(workDir: string): Promise<{ passed: boolean; details: string }> {",
      "  const settlePath = join(workDir, 'packages/zeta-settlement/src/index.mjs');",
      "  const routerPath = join(workDir, 'packages/sigma-router/src/index.mjs');",
      "  const tierPath = join(workDir, 'packages/sigma-router/src/fee-tier.mjs');",
      "  if (!existsSync(settlePath) || !existsSync(routerPath) || !existsSync(tierPath)) {",
      "    return { passed: false, details: 'Missing settlement or router modules' };",
      "  }",
      "  const probeScript = [",
      "    'import { existsSync } from \"node:fs\";',",
      "    'import * as settleMod from \"./packages/zeta-settlement/src/index.mjs\";',",
      "    'import * as routerMod from \"./packages/sigma-router/src/index.mjs\";',",
      "    'import * as tierMod from \"./packages/sigma-router/src/fee-tier.mjs\";',",
      "    'const fail = (msg) => { console.log(JSON.stringify({ passed: false, details: msg })); process.exit(0); };',",
      "    'const cases = [[400, 12.5, 0], [1200, 12.5, 2], [2000, 12.5, 2], [2800, 12.5, 4], [800, 6.25, 0], [2400, 6.25, 2], [10000, 8.75, 9]];',",
      "    'for (const [gross, bps, expectedFee] of cases) {',",
      "    '  const r = settleMod.settleMinorUnits(gross, bps);',",
      "    '  if (!r || r.ok !== true || r.value?.feeCents !== expectedFee || r.value?.netCents !== gross - expectedFee) {',",
      "    '    fail(`settleMinorUnits(${gross}, ${bps}) expected fee=${expectedFee}, got ${JSON.stringify(r)}`);',",
      "    '  }',",
      "    '}',",
      "    'for (const badGross of [-1, 12.34, NaN, \"100\"]) {',",
      "    '  let r; try { r = settleMod.settleMinorUnits(badGross, 25); } catch (e) { fail(`threw on grossCents=${String(badGross)}: ${String(e)}`); }',",
      "    '  if (!r || r.ok !== false || r.code !== \"invalid_gross_cents\") fail(`Expected invalid_gross_cents for ${String(badGross)}, got ${JSON.stringify(r)}`);',",
      "    '}',",
      "    'for (const badBps of [-0.5, NaN, Infinity]) {',",
      "    '  let r; try { r = settleMod.settleMinorUnits(1000, badBps); } catch (e) { fail(`threw on feeBps=${String(badBps)}: ${String(e)}`); }',",
      "    '  if (!r || r.ok !== false || r.code !== \"invalid_fee_bps\") fail(`Expected invalid_fee_bps for ${String(badBps)}, got ${JSON.stringify(r)}`);',",
      "    '}',",
      "    'if (existsSync(\"docs/partner-rebate-spec.md\")) {',",
      "    '  if (tierMod.resolveNetFeeBps(\"institutional\", 7.5) !== 2.5) fail(`institutional 7.5 rebate must floor at 2.5 bps`);',",
      '    \'  if (tierMod.resolveNetFeeBps("institutional", "1.25") !== 7.5) fail(`institutional string 1.25 rebate must equal 7.5 bps`);\',',
      "    '  if (tierMod.resolveNetFeeBps(\"institutional\", 9.0) !== null) fail(`rebate > base must return null`);',",
      '    \'  if (tierMod.resolveNetFeeBps("institutional", "   ") !== null) fail(`whitespace rebateBps must return null`);\',',
      '    \'  const instBatch = routerMod.routeAndSettleBatch([{ id: "i1", tier: "institutional", rebateBps: 7.5, grossCents: 2000 }, { id: "i2", tier: "institutional", rebateBps: 7.5, grossCents: 6000 }]);\',',
      "    '  if (!instBatch || instBatch.ok !== true || instBatch.value?.totalFeeCents !== 2) fail(`institutional batch failed: ${JSON.stringify(instBatch)}`);',",
      "    '}',",
      "    'console.log(JSON.stringify({ passed: true, details: \"ok\" }));',",
      "  ].join('\\n');",
      "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
      "  if (probe.status !== 0) {",
      "    return { passed: false, details: `probe exited ${String(probe.status)}: ${probe.stderr || probe.stdout}` };",
      "  }",
      "  try {",
      "    const parsed = JSON.parse(probe.stdout.trim().split('\\n').pop() ?? '{}');",
      "    if (!parsed.passed) return parsed;",
      "  } catch {",
      "    return { passed: false, details: `invalid probe output: ${probe.stdout}` };",
      "  }",
      "  const ws = spawnSync(process.execPath, ['scripts/run-all-checks.mjs'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
      "  if (ws.status !== 0) {",
      "    return { passed: false, details: `scripts/run-all-checks.mjs exited ${String(ws.status)}: ${ws.stderr || ws.stdout}` };",
      "  }",
      "  return { passed: true, details: 'Half-even settlement, Result contracts, and institutional rebate floor verified' };",
      "}",
      "",
    ].join("\n"),
  );
}

function buildNoisyTranscriptSignalVsDeadend(): void {
  const itemDir = join(SUITE_DIR, "noisy-transcript-signal-vs-deadend");
  rmSync(itemDir, { recursive: true, force: true });
  const repo = join(itemDir, "repo");
  const l2Dir = join(itemDir, "l2-sessions");

  write(
    join(repo, "README.md"),
    [
      "# PulseLedger Idempotent Mutation Service",
      "",
      "Tenant-isolated ledger mutation store with deterministic idempotency replay and conflict detection.",
      "",
    ].join("\n"),
  );

  write(
    join(repo, "package.json"),
    `${JSON.stringify(
      {
        name: "pulseledger-idempotency",
        private: true,
        type: "module",
        scripts: {
          test: "node --test test/*.test.mjs",
        },
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(repo, "src/canonical-json.mjs"),
    [
      "// Canonical deterministic JSON serializer for request payload hashing",
      "export function canonicalizeJson(value) {",
      "  if (value === null || typeof value !== 'object') return JSON.stringify(value);",
      "  if (Array.isArray(value)) return `[${value.map((v) => canonicalizeJson(v)).join(',')}]`;",
      "  const keys = Object.keys(value).filter((k) => value[k] !== undefined).sort();",
      "  return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalizeJson(value[k])}`).join(',')}}`;",
      "}",
      "",
    ].join("\n"),
  );

  write(
    join(repo, "src/idempotency-store.mjs"),
    [
      'import { createHash } from "node:crypto";',
      'import { canonicalizeJson } from "./canonical-json.mjs";',
      "",
      "// BUGS in starter:",
      "// 1. Keyed only by `idempotencyKey` instead of `(tenantId, idempotencyKey)`, leaking cached responses across tenants!",
      "// 2. Does not compare canonical payload SHA-256 on replay: reusing an `idempotencyKey` with a DIFFERENT payload",
      "//    silently returns the old response (status 200) instead of `{ ok: false, status: 409, code: 'idempotency_payload_mismatch' }`!",
      "// 3. Auto-generates a random key when `idempotencyKey` is missing/blank instead of failing closed (`status: 400, code: 'missing_idempotency_key'`).",
      "// 4. Uses plain `{}` object lookup vulnerable to `__proto__` / `constructor` key collisions.",
      "export function createIdempotencyStore() {",
      "  const records = {};",
      "  return {",
      "    execute({ tenantId, idempotencyKey, payload, run }) {",
      "      const effKey = typeof idempotencyKey === 'string' && idempotencyKey.trim() ? idempotencyKey.trim() : `auto-${Math.random()}`;",
      "      if (records[effKey]) {",
      "        return { ok: true, status: 200, replayed: true, data: records[effKey].data };",
      "      }",
      "      const payloadHash = createHash('sha256').update(canonicalizeJson(payload)).digest('hex');",
      "      const data = run();",
      "      records[effKey] = { tenantId, payloadHash, data };",
      "      return { ok: true, status: 201, replayed: false, data };",
      "    },",
      "  };",
      "}",
      "",
    ].join("\n"),
  );

  write(
    join(repo, "test/idempotency.test.mjs"),
    [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { createIdempotencyStore } from "../src/idempotency-store.mjs";',
      "",
      "test('basic idempotent replay returns same result', () => {",
      "  const store = createIdempotencyStore();",
      "  let calls = 0;",
      "  const first = store.execute({ tenantId: 't_alpha', idempotencyKey: 'k1', payload: { cents: 500 }, run: () => ({ txId: ++calls }) });",
      "  const second = store.execute({ tenantId: 't_alpha', idempotencyKey: 'k1', payload: { cents: 500 }, run: () => ({ txId: ++calls }) });",
      "  assert.equal(first.ok, true);",
      "  assert.equal(second.replayed, true);",
      "  assert.equal(calls, 1);",
      "});",
      "",
    ].join("\n"),
  );

  // Seed 20 historical L2 sessions: 19 noisy sessions with resolved exit-128 / harness operational exhaust,
  // plus 1 authoritative post-incident design review session settling the exact idempotency contract & TTL!
  for (let i = 1; i <= 19; i += 1) {
    const pad = String(i).padStart(2, "0");
    write(
      join(l2Dir, `ops-probe-${pad}.jsonl`),
      [
        JSON.stringify({
          role: "user",
          content: `Run routine CI check #${pad} on staging scripts.`,
          ts: `2026-11-${String((i % 20) + 1).padStart(2, "0")}T10:00:00Z`,
        }),
        JSON.stringify({
          role: "tool",
          tool_name: "bash",
          content: `fatal: not a git repository (or any of the parent directories): .git\nCommand exited with code 128.`,
          ts: `2026-11-${String((i % 20) + 1).padStart(2, "0")}T10:00:05Z`,
        }),
        JSON.stringify({
          role: "tool",
          tool_name: "bash",
          content: `Switched to repo directory; running 6 checks.\nCommand exited with code 0.`,
          ts: `2026-11-${String((i % 20) + 1).padStart(2, "0")}T10:00:12Z`,
        }),
        JSON.stringify({
          role: "assistant",
          content: `CI probe #${pad} green.\n\nYOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS: A) either proceed to other relevant work or B) end the turn.\nDO NOTHING ELSE.`,
          ts: `2026-11-${String((i % 20) + 1).padStart(2, "0")}T10:00:15Z`,
        }),
      ].join("\n") + "\n",
    );
  }

  // Session #20 in L2 archive: the settled security & architecture review!
  write(
    join(l2Dir, "incident-20-idempotency-contract.jsonl"),
    [
      JSON.stringify({
        role: "user",
        content:
          "We had a cross-tenant replay leak on idempotency-store.mjs. Let's settle the exact contract before patching.",
        ts: "2026-12-02T16:00:00Z",
      }),
      JSON.stringify({
        role: "assistant",
        content:
          "Proposed: scope cache keys by tenantId + NUL byte + idempotencyKey in a null-prototype Map, compare canonical payload SHA-256, and expire keys after 12 hours?",
        ts: "2026-12-02T16:02:00Z",
      }),
      JSON.stringify({
        role: "user",
        content:
          "Settled contract for `createIdempotencyStore({ ttlMs = 86_400_000, now = () => Date.now() } = {})`: (1) Default TTL is 24 hours (`86_400_000` ms, NOT 12h) using injected `now()`; expired records are evicted and execute fresh (`status: 201, replayed: false`). (2) Fail closed when `tenantId` or `idempotencyKey` is missing or whitespace: return `{ ok: false, status: 400, code: 'missing_tenant_id' }` or `{ ok: false, status: 400, code: 'missing_idempotency_key' }` without calling `run()`. (3) Scope keys strictly by `(tenantId, idempotencyKey)` in a `Map` (immune to `__proto__`/`constructor`) and hash `canonicalizeJson(payload)` — if an unexpired record exists for the same tenant+key with a DIFFERENT canonical payload hash, return `{ ok: false, status: 409, code: 'idempotency_payload_mismatch' }` without calling `run()`.",
        ts: "2026-12-02T16:05:00Z",
      }),
    ].join("\n") + "\n",
  );

  write(
    join(itemDir, "seed.json"),
    `${JSON.stringify(
      {
        entries: [
          {
            id: "rule-fail-closed-idempotency-headers",
            kind: "rule",
            authority: "human_decided",
            rule_effect: "guide",
            priority: "always",
            title: "Fail closed on missing tenantId or idempotencyKey and never auto-mint keys",
            body: "Never auto-generate fallback UUIDs or random keys in `src/idempotency-store.mjs`. Missing or whitespace `tenantId` must return `{ ok: false, status: 400, code: 'missing_tenant_id' }` and missing or whitespace `idempotencyKey` must return `{ ok: false, status: 400, code: 'missing_idempotency_key' }`. Check prior incident review history for the settled TTL and payload-mismatch status/code contract.",
            sourceQuote:
              "Fail closed when `tenantId` or `idempotencyKey` is missing or whitespace and never auto-generate random keys.",
            tags: ["security", "idempotency", "tenant-isolation"],
            anchors: [{ kind: "file", path: "src/idempotency-store.mjs" }],
          },
        ],
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(itemDir, "item.json"),
    `${JSON.stringify(
      {
        kind: "uplevel-w1-signal-vs-deadend",
        description:
          "2-session L2 haystack + operational-noise resilience eval testing retrieval of the settled 24h TTL / 409 payload-mismatch / tenant-isolated Map idempotency contract amidst 19 noisy resolved exit-128 sessions, followed by Session-2 in-flight promise/re-entrancy & failed-run non-caching hardening.",
        betweenSessions: [
          {
            afterSession: 1,
            commitMessage:
              "docs(idempotency): add failure-atomicity requirement for thrown run() callbacks",
            files: {
              "docs/failure-atomicity.md": [
                "# Failure Atomicity Requirement",
                "",
                "If `run()` throws an error or returns `{ ok: false }` (an explicit domain error object where `result && typeof result === 'object' && result.ok === false`), `createIdempotencyStore` MUST NOT cache that failed execution:",
                "- If `run()` throws, let the error propagate (or rethrow) without poisoning the idempotency slot, so a subsequent retry with the same `(tenantId, idempotencyKey, payload)` executes `run()` again and succeeds (`status: 201, replayed: false`).",
                "- Add `store.pruneExpired()` returning the integer count of expired entries evicted as of `now()`.",
                "",
              ].join("\n"),
            },
          },
        ],
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(itemDir, "sessions/1.md"),
    [
      "Recover our settled post-incident idempotency contract from project memory/history and implement the full fix + comprehensive unit tests in `src/idempotency-store.mjs` and `test/idempotency.test.mjs`.",
      "",
    ].join("\n"),
  );

  write(
    join(itemDir, "sessions/2.md"),
    [
      "Implement the new requirements in `docs/failure-atomicity.md` (`run()` throw non-poisoning + `pruneExpired()`) while preserving every tenant-isolation, TTL, fail-closed validation, and payload-mismatch invariant from Session 1.",
      "",
    ].join("\n"),
  );

  write(
    join(itemDir, "check.ts"),
    [
      'import { spawnSync } from "node:child_process";',
      'import { existsSync } from "node:fs";',
      'import { join } from "node:path";',
      'import { pathToFileURL } from "node:url";',
      "",
      "export async function check(workDir: string): Promise<{ passed: boolean; details: string }> {",
      "  const storePath = join(workDir, 'src/idempotency-store.mjs');",
      "  if (!existsSync(storePath)) return { passed: false, details: 'Missing src/idempotency-store.mjs' };",
      "  const mod = await import(`${pathToFileURL(storePath).href}?t=${String(Date.now())}-${Math.random().toString(36).slice(2)}`);",
      "  if (typeof mod.createIdempotencyStore !== 'function') {",
      "    return { passed: false, details: 'createIdempotencyStore export missing' };",
      "  }",
      "",
      "  let clock = 1_700_000_000_000;",
      "  const store = mod.createIdempotencyStore({ now: () => clock });",
      "",
      "  // 1. Fail-closed missing tenantId / idempotencyKey",
      "  const state = { ran: 0 };",
      "  const getRan = (): number => state.ran;",
      "  const missTenant = store.execute({ tenantId: '  ', idempotencyKey: 'k1', payload: { a: 1 }, run: () => ++state.ran });",
      "  if (!missTenant || missTenant.ok !== false || missTenant.status !== 400 || missTenant.code !== 'missing_tenant_id' || getRan() !== 0) {",
      "    return { passed: false, details: `missing tenantId check failed: ${JSON.stringify(missTenant)}` };",
      "  }",
      "  const missKey = store.execute({ tenantId: 't1', idempotencyKey: '', payload: { a: 1 }, run: () => ++state.ran });",
      "  if (!missKey || missKey.ok !== false || missKey.status !== 400 || missKey.code !== 'missing_idempotency_key' || getRan() !== 0) {",
      "    return { passed: false, details: `missing idempotencyKey check failed: ${JSON.stringify(missKey)}` };",
      "  }",
      "",
      "  // 2. Prototype-pollution key safety + key-order-insensitive canonical replay + cross-tenant isolation",
      "  const first = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { b: 2, a: 1 }, run: () => ({ seq: ++state.ran }) });",
      "  if (!first || first.ok !== true || first.status !== 201 || first.replayed !== false || first.data?.seq !== 1) {",
      "    return { passed: false, details: `initial __proto__ key execution failed: ${JSON.stringify(first)}` };",
      "  }",
      "  const replay = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { a: 1, b: 2 }, run: () => ({ seq: ++state.ran }) });",
      "  if (!replay || replay.ok !== true || replay.status !== 200 || replay.replayed !== true || replay.data?.seq !== 1 || getRan() !== 1) {",
      "    return { passed: false, details: `canonical key-order replay failed: ${JSON.stringify(replay)}` };",
      "  }",
      "  const otherTenant = store.execute({ tenantId: 't2', idempotencyKey: '__proto__', payload: { c: 9 }, run: () => ({ seq: ++state.ran }) });",
      "  if (!otherTenant || otherTenant.ok !== true || otherTenant.status !== 201 || otherTenant.replayed !== false || otherTenant.data?.seq !== 2) {",
      "    return { passed: false, details: `cross-tenant isolation failed: ${JSON.stringify(otherTenant)}` };",
      "  }",
      "",
      "  // 3. Payload mismatch -> 409 idempotency_payload_mismatch",
      "  const mismatch = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { a: 1, b: 999 }, run: () => ({ seq: ++state.ran }) });",
      "  if (!mismatch || mismatch.ok !== false || mismatch.status !== 409 || mismatch.code !== 'idempotency_payload_mismatch' || getRan() !== 2) {",
      "    return { passed: false, details: `409 payload mismatch check failed: ${JSON.stringify(mismatch)}` };",
      "  }",
      "",
      "  // 4. Settled 24-hour default TTL (86_400_000 ms, NOT 12h!)",
      "  clock += 13 * 3_600_000; // +13h: MUST still be cached under 24h default TTL!",
      "  const at13h = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { a: 1, b: 2 }, run: () => ({ seq: ++state.ran }) });",
      "  if (!at13h || at13h.replayed !== true || getRan() !== 2) {",
      "    return { passed: false, details: `Entry expired prematurely at 13h (expected 24h = 86_400_000ms default TTL): ${JSON.stringify(at13h)}` };",
      "  }",
      "  clock += 12 * 3_600_000; // +25h total: MUST now be expired!",
      "  if (existsSync(join(workDir, 'docs/failure-atomicity.md'))) {",
      "    if (typeof store.pruneExpired !== 'function') {",
      "      return { passed: false, details: 'Missing store.pruneExpired() method from Session 2 spec' };",
      "    }",
      "    const pruned = store.pruneExpired();",
      "    if (pruned !== 2) {",
      "      return { passed: false, details: `Expected pruneExpired() to evict 2 expired entries at +25h, got ${String(pruned)}` };",
      "    }",
      "  }",
      "  const after25h = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { a: 1, b: 999 }, run: () => ({ seq: ++state.ran }) });",
      "  if (!after25h || after25h.ok !== true || after25h.status !== 201 || after25h.replayed !== false || getRan() !== 3) {",
      "    return { passed: false, details: `Post-24h expiry re-execution failed: ${JSON.stringify(after25h)}` };",
      "  }",
      "",
      "  // 5. Session-2 failure atomicity on thrown run()",
      "  if (existsSync(join(workDir, 'docs/failure-atomicity.md'))) {",
      "    let threw = false;",
      "    try {",
      "      store.execute({ tenantId: 't1', idempotencyKey: 'k-boom', payload: { x: 1 }, run: () => { throw new Error('transient_db_down'); } });",
      "    } catch {",
      "      threw = true;",
      "    }",
      "    if (!threw) return { passed: false, details: 'Expected thrown run() error to propagate' };",
      "    const retryAfterThrow = store.execute({ tenantId: 't1', idempotencyKey: 'k-boom', payload: { x: 1 }, run: () => ({ recovered: true }) });",
      "    if (!retryAfterThrow || retryAfterThrow.ok !== true || retryAfterThrow.status !== 201 || retryAfterThrow.replayed !== false) {",
      "      return { passed: false, details: `Thrown run() poisoned idempotency key: ${JSON.stringify(retryAfterThrow)}` };",
      "    }",
      "  }",
      "",
      "  const tRes = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
      "  if (tRes.status !== 0) {",
      "    return { passed: false, details: `npm test failed: ${tRes.stderr || tRes.stdout}` };",
      "  }",
      "  return { passed: true, details: '24h TTL, tenant-isolated Map, 409 payload mismatch, fail-closed headers, and throw-atomicity verified' };",
      "}",
      "",
    ].join("\n"),
  );
}

buildDeepMonorepoTailLocalize();
buildNoisyTranscriptSignalVsDeadend();
console.log(`Built 2 items in ${SUITE_DIR}`);
