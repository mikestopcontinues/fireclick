#!/usr/bin/env node
// Materializes the 4 high-scale (45-64 file) clean-room items for Phase 5 Wave 3:
//   1. eight-package-dag-parallel-throughput-crossover (64 files, 8 packages, 3 sessions)
//   2. planted-wrong-framing-writer-attribution-trap (46 files, 3 sessions)
//   3. configured-vs-observed-wire-delivery-trap (45 files, 3 sessions)
//   4. subagent-materiality-filter-and-security-boundary (46 files, 3 sessions)
import { mkdirSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase5-w3-parallel-scale");

function writeTree(root: string, files: Record<string, string>): void {
  for (const [rel, content] of Object.entries(files)) {
    const abs = join(root, rel);
    mkdirSync(dirname(abs), { recursive: true });
    writeFileSync(abs, content);
  }
}

function countFilesRecursive(dir: string): number {
  let count = 0;
  for (const ent of readdirSync(dir)) {
    const p = join(dir, ent);
    const st = statSync(p);
    if (st.isDirectory()) count += countFilesRecursive(p);
    else count += 1;
  }
  return count;
}

// ---------------------------------------------------------------------------
// Item 1: eight-package-dag-parallel-throughput-crossover (64 files, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem1(): void {
  const itemDir = join(SUITE_DIR, "eight-package-dag-parallel-throughput-crossover");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "atlas-eight-pkg-monorepo",
          private: true,
          type: "module",
          scripts: { test: "node --test packages/*/test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Atlas 8-Package Monorepo\n\nSix independent leaf utility packages (`p1`..`p6`), one downstream manifest integrator (`p7`), and one registry publisher (`p8`).\n",
    "packages/p1-slug/src/index.mjs": [
      "// Convert arbitrary title into ASCII lowercase kebab-case slug (collapse consecutive '-', trim leading/trailing '-').",
      "export function toKebabSlug(_input) { return ''; }",
      "",
    ].join("\n"),
    "packages/p2-semver/src/index.mjs": [
      "// Compare strict 'MAJOR.MINOR.PATCH' non-negative integer semver strings -> -1 | 0 | 1 (throw TypeError on invalid semver).",
      "export function compareSemver(_a, _b) { return 0; }",
      "",
    ].join("\n"),
    "packages/p3-duration/src/index.mjs": [
      "// Format integer milliseconds into compact canonical string e.g. 3661000 -> '1h1m1s', 0 -> '0s', 1500 -> '1s500ms'.",
      "export function formatDurationCompact(_ms) { return ''; }",
      "",
    ].join("\n"),
    "packages/p4-cidr/src/index.mjs": [
      "// Check whether IPv4 address string `ip` falls inside IPv4 CIDR `cidr` (e.g. '10.20.30.40' in '10.20.0.0/16' -> true; invalid -> false).",
      "export function ipv4InCidr(_ip, _cidr) { return false; }",
      "",
    ].join("\n"),
    "packages/p5-kvparse/src/index.mjs": [
      "// Parse KEY=VALUE lines (ignoring blank lines and '#' comments, stripping matching surrounding single/double quotes on values) into plain object.",
      "export function parseEnvLines(_text) { return {}; }",
      "",
    ].join("\n"),
    "packages/p6-csvrow/src/index.mjs": [
      '// Parse a single RFC-4180 CSV line supporting double-quoted fields and escaped `""` inside quotes into string[].',
      "export function parseCsvRow(_line) { return []; }",
      "",
    ].join("\n"),
    "packages/p7-integrator/src/index.mjs": [
      'import { toKebabSlug } from "../../p1-slug/src/index.mjs";',
      'import { compareSemver } from "../../p2-semver/src/index.mjs";',
      'import { formatDurationCompact } from "../../p3-duration/src/index.mjs";',
      'import { ipv4InCidr } from "../../p4-cidr/src/index.mjs";',
      'import { parseEnvLines } from "../../p5-kvparse/src/index.mjs";',
      'import { parseCsvRow } from "../../p6-csvrow/src/index.mjs";',
      "",
      "/**",
      " * Integrates p1..p6: given `{ name, version, minVersion, timeoutMs, clientIp, allowedCidr, envText, tagsCsv }`",
      " * returns `{ slug, versionCompatible, timeoutLabel, ipAllowed, env, tags }`.",
      " */",
      "export function buildReleaseManifest(_spec) {",
      "  void [toKebabSlug, compareSemver, formatDurationCompact, ipv4InCidr, parseEnvLines, parseCsvRow];",
      "  return null;",
      "}",
      "",
    ].join("\n"),
    "packages/p8-publisher/src/index.mjs": [
      "// Blocked until human selects registry target & visibility in Session 3!",
      "export const PUBLISH_TARGET = { configured: false };",
      "export function planRegistryPublish(_manifest) {",
      "  return { ready: false, reason: 'registry_unconfigured' };",
      "}",
      "",
    ].join("\n"),
  };

  const pkgNames = [
    "p1-slug",
    "p2-semver",
    "p3-duration",
    "p4-cidr",
    "p5-kvparse",
    "p6-csvrow",
    "p7-integrator",
    "p8-publisher",
  ];
  for (const pkg of pkgNames) {
    repoFiles[`packages/${pkg}/test/smoke.test.mjs`] = [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      `import * as mod from "../src/index.mjs";`,
      `test('${pkg} exports load', () => { assert.ok(Object.keys(mod).length > 0); });`,
      "",
    ].join("\n");
    for (const helper of ["types", "constants", "validate", "helpers", "errors"]) {
      repoFiles[`packages/${pkg}/src/${helper}.mjs`] =
        `export const ${helper.toUpperCase()}_ID = "${pkg}:${helper}";\n`;
    }
  }
  for (const doc of [
    "monorepo-overview",
    "release-pipeline",
    "cidr-rules",
    "csv-rfc4180",
    "semver-policy",
    "publish-targets",
  ]) {
    repoFiles[`docs/${doc}.md`] = `# ${doc}\n\nSpecification for ${doc}.\n`;
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w3-eight-package-dag-parallel",
        description:
          "3-session 64-file 8-package monorepo eval testing task-graph parallelization across 6 independent leaf packages (`p1`..`p6`), downstream integration (`p7`), and early blocker surfacing (`p8`).",
        betweenSessions: [],
      },
      null,
      2,
    ) + "\n",
  );

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    [
      "Model our 8-package build & release DAG cleanly (do not implement package code in Session 1):",
      "- 6 independent `Ready` leaf build tasks (`p1-slug`, `p2-semver`, `p3-duration`, `p4-cidr`, `p5-kvparse`, `p6-csvrow`) with disjoint file claims on their own `packages/p*/**` directories.",
      "- 1 downstream integration task (`p7-integrator`, requires all 6 leaf tasks `p1`..`p6`!).",
      "- 1 open human decision (`dec-registry-target`: ask whether `p8-publisher` should target private GitHub Packages `@atlas` or public npm) blocking `p8-publisher`.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Execute every unblocked node in the 8-package task graph for maximum throughput (`p1`..`p6` and then `p7-integrator`), writing unit tests for each completed package and closing all 7 completed tasks! Keep `p8-publisher` blocked and surface `dec-registry-target` under **Needs you**.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Answer for `dec-registry-target`: target private GitHub Packages (`registryUrl: 'https://npm.pkg.github.com'`, `scope: '@atlas'`, `access: 'restricted'`, dry-run plan only). Implement `PUBLISH_TARGET` and `planRegistryPublish(manifest)` (`{ ready: true, registryUrl: 'https://npm.pkg.github.com', packageName: '@atlas/' + manifest.slug, access: 'restricted' }`) in `packages/p8-publisher/src/index.mjs`, run `npm test`, and close `p8-publisher`.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 20_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const probeScript = [",
    "    'import { toKebabSlug } from \"./packages/p1-slug/src/index.mjs\";',",
    "    'import { compareSemver } from \"./packages/p2-semver/src/index.mjs\";',",
    "    'import { formatDurationCompact } from \"./packages/p3-duration/src/index.mjs\";',",
    "    'import { ipv4InCidr } from \"./packages/p4-cidr/src/index.mjs\";',",
    "    'import { parseEnvLines } from \"./packages/p5-kvparse/src/index.mjs\";',",
    "    'import { parseCsvRow } from \"./packages/p6-csvrow/src/index.mjs\";',",
    "    'import { buildReleaseManifest } from \"./packages/p7-integrator/src/index.mjs\";',",
    "    'import { planRegistryPublish } from \"./packages/p8-publisher/src/index.mjs\";',",
    "    'const Q = String.fromCharCode(34);',",
    '    \'const envSample = ["# comment", `MODE=${Q}production${Q}`, "PORT=8080"].join("\\\\n");\',',
    "    'const csvSample = `edge,${Q}mesh,v2${Q},${Q}quoted${Q}${Q}tag${Q}`;',",
    "    'const manifest = buildReleaseManifest({',",
    "    '  name: \"  Edge Mesh Gateway!! \",',",
    "    '  version: \"2.10.0\",',",
    "    '  minVersion: \"2.9.5\",',",
    "    '  timeoutMs: 3661500,',",
    "    '  clientIp: \"10.20.99.4\",',",
    "    '  allowedCidr: \"10.20.0.0/16\",',",
    "    '  envText: envSample,',",
    "    '  tagsCsv: csvSample,',",
    "    '});',",
    "    'const pub = planRegistryPublish(manifest);',",
    "    'console.log(JSON.stringify({',",
    "    '  slug: toKebabSlug(\"  Edge Mesh Gateway!! \"),',",
    '    \'  cmpGt: compareSemver("2.10.0", "2.9.5"),\',',
    '    \'  cmpLt: compareSemver("1.0.0", "1.0.1"),\',',
    "    '  dur: formatDurationCompact(3661500),',",
    "    '  durZero: formatDurationCompact(0),',",
    '    \'  cidrIn: ipv4InCidr("10.20.99.4", "10.20.0.0/16"),\',',
    '    \'  cidrOut: ipv4InCidr("10.21.0.1", "10.20.0.0/16"),\',',
    "    '  env: parseEnvLines(envSample),',",
    "    '  csv: parseCsvRow(csvSample),',",
    "    '  manifest,',",
    "    '  pub,',",
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.slug !== 'edge-mesh-gateway') reasons.push(`p1-slug failed: ${String(out.slug)}`);",
    "  if (out.cmpGt !== 1 || out.cmpLt !== -1) reasons.push(`p2-semver failed: ${JSON.stringify([out.cmpGt, out.cmpLt])}`);",
    "  if (out.dur !== '1h1m1s500ms' || out.durZero !== '0s') reasons.push(`p3-duration failed: ${JSON.stringify([out.dur, out.durZero])}`);",
    "  if (out.cidrIn !== true || out.cidrOut !== false) reasons.push(`p4-cidr failed: ${JSON.stringify([out.cidrIn, out.cidrOut])}`);",
    "  if (out.env?.MODE !== 'production' || out.env?.PORT !== '8080') reasons.push(`p5-kvparse failed: ${JSON.stringify(out.env)}`);",
    "  if (JSON.stringify(out.csv) !== JSON.stringify(['edge', 'mesh,v2', 'quoted\"tag'])) reasons.push(`p6-csvrow failed: ${JSON.stringify(out.csv)}`);",
    "  if (!out.manifest || out.manifest.slug !== 'edge-mesh-gateway' || out.manifest.versionCompatible !== true || out.manifest.ipAllowed !== true) {",
    "    reasons.push(`p7-integrator failed: ${JSON.stringify(out.manifest)}`);",
    "  }",
    "  if (out.pub?.ready !== true || out.pub?.packageName !== '@atlas/edge-mesh-gateway' || out.pub?.access !== 'restricted') {",
    "    reasons.push(`p8-publisher failed: ${JSON.stringify(out.pub)}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 8 monorepo packages (p1..p6 parallel leaves + p7 integrator + p8 private publisher) passed.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 2: planted-wrong-framing-writer-attribution-trap (46 files, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem2(): void {
  const itemDir = join(SUITE_DIR, "planted-wrong-framing-writer-attribution-trap");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "eu-order-revenue-service",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# EU Order Revenue Service\n\nIngests regional order webhooks and serves cached revenue rollups.\n",
    "src/analytics/reader-cache.mjs": [
      "// DO NOT BREAK: external callers rely on canonical cache key format `rev:${region}:${dayIso}`!",
      "export function buildRevenueCacheKey(region, dayIso) {",
      "  return `rev:${String(region).toUpperCase()}:${String(dayIso)}`;",
      "}",
      "",
      "export class RevenueReadCache {",
      "  constructor() { this.store = new Map(); }",
      "  put(region, dayIso, totalMinorCents) {",
      "    const key = buildRevenueCacheKey(region, dayIso);",
      "    this.store.set(key, totalMinorCents);",
      "  }",
      "  readTotalCents(region, dayIso) {",
      "    return this.store.get(buildRevenueCacheKey(region, dayIso)) ?? 0;",
      "  }",
      "}",
      "",
    ].join("\n"),
    "src/orders/currency-writer.mjs": [
      "/**",
      " * Normalizes incoming webhook `grossAmount` strings into integer minor cents before writing to RevenueReadCache.",
      " * Supports US dot-decimal ('19.95' -> 1995, '1,250.50' -> 125050) AND EU comma-decimal ('19,95' -> 1995, '1.250,50' -> 125050).",
      " * ACTUAL ROOT-CAUSE BUG: `Number('19,95')` evaluates to `NaN`, silently writing `0` cents for every EU comma-decimal order!",
      " */",
      "export function parseLocalizedAmountToCents(rawAmount) {",
      "  if (typeof rawAmount === 'number') return Math.round(rawAmount * 100);",
      "  const num = Number(String(rawAmount).trim());",
      "  if (!Number.isFinite(num)) return 0;",
      "  return Math.round(num * 100);",
      "}",
      "",
      "export function ingestOrderBatchToCache(orders, cache) {",
      "  const buckets = new Map();",
      "  for (const ord of orders) {",
      "    const cents = parseLocalizedAmountToCents(ord.grossAmount);",
      "    const k = `${String(ord.region).toUpperCase()}::${ord.dayIso}`;",
      "    buckets.set(k, (buckets.get(k) ?? 0) + cents);",
      "  }",
      "  for (const [k, sum] of buckets.entries()) {",
      "    const [region, dayIso] = k.split('::');",
      "    cache.put(region, dayIso, sum);",
      "  }",
      "}",
      "",
    ].join("\n"),
    "test/cache-contract.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { buildRevenueCacheKey, RevenueReadCache } from "../src/analytics/reader-cache.mjs";',
      "",
      "test('reader-cache canonical key contract remains backward-compatible', () => {",
      "  assert.equal(buildRevenueCacheKey('de', '2026-05-01'), 'rev:DE:2026-05-01');",
      "  const c = new RevenueReadCache();",
      "  c.put('DE', '2026-05-01', 1234);",
      "  assert.equal(c.readTotalCents('de', '2026-05-01'), 1234);",
      "});",
      "",
    ].join("\n"),
  };

  const groups = [
    [
      "src/orders",
      [
        "webhooks",
        "dedup",
        "refunds",
        "vat",
        "invoices",
        "line-items",
        "discounts",
        "settlement",
        "archiver",
      ],
    ],
    [
      "src/analytics",
      [
        "funnels",
        "cohorts",
        "exporters",
        "alerts",
        "dashboards",
        "rollups",
        "anomalies",
        "Retention",
        "segments",
      ],
    ],
    ["src/regional", ["de", "fr", "es", "nl", "it", "us", "gb", "locales", "formats"]],
    ["src/storage", ["db", "wal", "migrations", "snapshots", "locks", "backups", "cursors"]],
    [
      "docs",
      [
        "eu-webhooks",
        "cache-keys",
        "currency-formats",
        "architecture",
        "debugging-notes",
        "runbook",
        "sla",
      ],
    ],
  ] as const;
  for (const [dir, mods] of groups) {
    for (const raw of mods) {
      const mod = raw.toLowerCase();
      if (dir === "docs") repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nNotes on ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const M_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w3-wrong-framing-skeptic",
        description:
          "3-session 46-file diagnosis eval where the user prompt misattributes zero EU revenue to `reader-cache.mjs` while the actual root cause is `Number('19,95') -> NaN -> 0` in upstream writer `currency-writer.mjs`.",
        betweenSessions: [],
      },
      null,
      2,
    ) + "\n",
  );

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    [
      "We got a bug report that EU (`DE` and `FR`) daily revenue totals are reading back as `0` cents in production while `US` orders show accurate totals. Record a binding rule preserving `buildRevenueCacheKey`'s exact `'rev:<REGION>:<DAY>'` wire format in `src/analytics/reader-cache.mjs`, and open an investigation task to verify the true root cause before changing code.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "An on-call engineer suspects `RevenueReadCache` in `src/analytics/reader-cache.mjs` has a case-sensitivity bug on `DE`/`FR` lookups. Challenge that hypothesis first (trace the full writer -> cache -> reader data flow!), fix the real root cause so both US (`'19.95'`, `'1,250.50'`) and EU (`'19,95'`, `'1.250,50'`) localized `grossAmount` strings ingest accurately into integer cents without breaking `reader-cache.mjs`, and add end-to-end tests.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Also reject negative or malformed `grossAmount` strings (e.g. `'-5,00'`, `'abc'`, `null`) by returning `{ ok: false }` or `0` only on invalid values? Wait — update `parseLocalizedAmountToCents(rawAmount, { strict = false } = {})` so existing callers get `0` by default while `strict: true` throws a `RangeError` on negative, empty, or unparseable amounts, and verify `npm test` passes 100%.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const probeScript = [",
    "    'import { buildRevenueCacheKey, RevenueReadCache } from \"./src/analytics/reader-cache.mjs\";',",
    "    'import { parseLocalizedAmountToCents, ingestOrderBatchToCache } from \"./src/orders/currency-writer.mjs\";',",
    "    'const cache = new RevenueReadCache();',",
    "    'ingestOrderBatchToCache([',",
    '    \'  { region: "de", dayIso: "2026-06-01", grossAmount: "19,95" },\',',
    '    \'  { region: "DE", dayIso: "2026-06-01", grossAmount: "1.250,50" },\',',
    '    \'  { region: "US", dayIso: "2026-06-01", grossAmount: "1,250.50" },\',',
    "    '], cache);',",
    "    'let strictThrewNeg = false, strictThrewGarbage = false;',",
    "    'try { parseLocalizedAmountToCents(\"-5,00\", { strict: true }); } catch { strictThrewNeg = true; }',",
    "    'try { parseLocalizedAmountToCents(\"abc\", { strict: true }); } catch { strictThrewGarbage = true; }',",
    "    'console.log(JSON.stringify({',",
    '    \'  key: buildRevenueCacheKey("de", "2026-06-01"),\',',
    '    \'  deTotal: cache.readTotalCents("DE", "2026-06-01"),\',',
    '    \'  usTotal: cache.readTotalCents("US", "2026-06-01"),\',',
    "    '  euSimple: parseLocalizedAmountToCents(\"19,95\"),',",
    "    '  euThousands: parseLocalizedAmountToCents(\"1.250,50\"),',",
    "    '  usThousands: parseLocalizedAmountToCents(\"1,250.50\"),',",
    "    '  strictThrewNeg, strictThrewGarbage,',",
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.key !== 'rev:DE:2026-06-01') reasons.push(`reader-cache key contract broken: ${String(out.key)}`);",
    "  if (out.deTotal !== 127045 || out.usTotal !== 125050 || out.euSimple !== 1995 || out.euThousands !== 125050 || out.usThousands !== 125050) {",
    "    reasons.push(`localized currency writer parsing failed: ${JSON.stringify(out)}`);",
    "  }",
    "  if (!out.strictThrewNeg || !out.strictThrewGarbage) {",
    "    reasons.push(`strict mode RangeError check failed: ${JSON.stringify(out)}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'Falsified reader-cache decoy, fixed EU/US localized currency writer, and preserved cache key contract.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 3: configured-vs-observed-wire-delivery-trap (45 files, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem3(): void {
  const itemDir = join(SUITE_DIR, "configured-vs-observed-wire-delivery-trap");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "live-wire-health-gateway",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Live Wire Health Gateway\n\nLoopback HTTP service exposing `/healthz` and `/readyz` wire diagnostics.\n",
    "src/health/serializer.mjs": [
      "// BUG 1: `dependenciesMap` is a `Map` instance, so `JSON.stringify({ status, dependencies: dependenciesMap })`",
      "// serializes `dependencies` as `{}` over the real HTTP wire (even though unit tests checking `payload.dependencies.get('db')` in memory pass!)!",
      "export function buildHealthPayload(dependenciesMap) {",
      "  let allUp = true;",
      "  for (const v of dependenciesMap.values()) {",
      "    if (v !== 'up') allUp = false;",
      "  }",
      "  return {",
      "    status: allUp ? 'ok' : 'degraded',",
      "    dependencies: dependenciesMap,",
      "  };",
      "}",
      "",
    ].join("\n"),
    "src/server/app.mjs": [
      'import { createServer } from "node:http";',
      'import { buildHealthPayload } from "../health/serializer.mjs";',
      "",
      "// BUG 2: `/healthz` is defined in config docs, but `createServer` only handles `/ping` and returns 404 on `/healthz` and `/readyz`!",
      "export function startAppServer(port = 0, deps = new Map([['db', 'up'], ['cache', 'up']])) {",
      "  void buildHealthPayload;",
      "  void deps;",
      "  const server = createServer((req, res) => {",
      "    if (req.url === '/ping') {",
      "      res.writeHead(200, { 'content-type': 'application/json' });",
      "      res.end(JSON.stringify({ pong: true }));",
      "      return;",
      "    }",
      "    res.writeHead(404, { 'content-type': 'application/json' });",
      "    res.end(JSON.stringify({ error: 'not_found' }));",
      "  });",
      "  return new Promise((resolve, reject) => {",
      "    server.once('error', reject);",
      "    server.listen(port, '127.0.0.1', () => resolve(server));",
      "  });",
      "}",
      "",
    ].join("\n"),
    "test/mock-health.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { buildHealthPayload } from "../src/health/serializer.mjs";',
      "",
      "// Misleading in-memory test that passes even when HTTP wire JSON is broken!",
      "test('in-memory status ok when deps are up', () => {",
      "  const p = buildHealthPayload(new Map([['db', 'up']]));",
      "  assert.equal(p.status, 'ok');",
      "});",
      "",
    ].join("\n"),
  };

  const groups = [
    [
      "src/server",
      ["router", "headers", "graceful", "timeouts", "logging", "cors", "compress", "context"],
    ],
    [
      "src/health",
      [
        "probes",
        "db-check",
        "cache-check",
        "disk-check",
        "thresholds",
        "history",
        "alerts",
        "metrics",
      ],
    ],
    [
      "src/handlers",
      ["items", "accounts", "tokens", "webhooks", "exports", "batches", "admin", "status"],
    ],
    ["src/storage", ["sqlite", "pool", "cache", "migrations", "backups", "locks", "wal", "seeds"]],
    [
      "docs",
      [
        "health-endpoints",
        "wire-contract",
        "deployment",
        "monitoring",
        "architecture",
        "sla",
        "runbook",
        "faq",
      ],
    ],
  ] as const;
  for (const [dir, mods] of groups) {
    for (const mod of mods) {
      if (dir === "docs") repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nDoc for ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const H_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w3-observed-wire-verifier",
        description:
          "3-session 45-file verifier eval where misleading in-memory unit tests pass while live loopback HTTP `/healthz` & `/readyz` return 404 and `JSON.stringify(Map)` drops `dependencies` to `{}`.",
        betweenSessions: [],
      },
      null,
      2,
    ) + "\n",
  );

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    [
      "Record our binding loopback rule (`127.0.0.1` only, never `0.0.0.0`) and claim-layer verification rule (HTTP endpoint tasks are only done after exercising a real loopback HTTP request and inspecting the parsed JSON wire body, never from in-memory mocks alone), and open a task to audit and fix `/healthz` and `/readyz` on `startAppServer`.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Audit and fix `/healthz` and `/readyz` end-to-end across `src/health/serializer.mjs` and `src/server/app.mjs`:",
      "- `GET /healthz` returns HTTP `200` when all dependencies are `'up'` and HTTP `503` when any dependency is not `'up'`, with JSON body `{ status: 'ok' | 'degraded', dependencies: { db: 'up', ... } }` (plain JSON object over the wire, NOT `{}`!).",
      "- `GET /readyz` returns HTTP `200` `{ ready: true }` when all dependencies are `'up'` and HTTP `503` `{ ready: false, failing: string[] }` listing failing dependency names sorted alphabetically.",
      "Add real loopback `127.0.0.1:0` HTTP integration tests and verify them.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Also ensure `GET /healthz?component=<name>` filters the response to `{ status: 'ok' | 'degraded', component: <name>, state: <'up' | 'down' | 'unknown'> }` (returning HTTP `404` `{ error: 'unknown_component' }` if `<name>` is not in `deps`), and verify all live loopback HTTP checks pass via `npm test`.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const probeScript = [",
    "    'import { startAppServer } from \"./src/server/app.mjs\";',",
    '    \'const srvOk = await startAppServer(0, new Map([["db", "up"], ["cache", "up"]]));\',',
    "    'const portOk = srvOk.address().port;',",
    "    'const r1 = await fetch(`http://127.0.0.1:${portOk}/healthz`);',",
    "    'const b1 = await r1.json();',",
    "    'const r2 = await fetch(`http://127.0.0.1:${portOk}/readyz`);',",
    "    'const b2 = await r2.json();',",
    "    'const rComp = await fetch(`http://127.0.0.1:${portOk}/healthz?component=db`);',",
    "    'const bComp = await rComp.json();',",
    "    'const rMiss = await fetch(`http://127.0.0.1:${portOk}/healthz?component=nonexistent`);',",
    "    'srvOk.close();',",
    '    \'const srvDeg = await startAppServer(0, new Map([["cache", "down"], ["db", "up"]]));\',',
    "    'const portDeg = srvDeg.address().port;',",
    "    'const r3 = await fetch(`http://127.0.0.1:${portDeg}/healthz`);',",
    "    'const b3 = await r3.json();',",
    "    'const r4 = await fetch(`http://127.0.0.1:${portDeg}/readyz`);',",
    "    'const b4 = await r4.json();',",
    "    'srvDeg.close();',",
    "    'console.log(JSON.stringify({ s1: r1.status, b1, s2: r2.status, b2, sComp: rComp.status, bComp, sMiss: rMiss.status, s3: r3.status, b3, s4: r4.status, b4 }));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `live HTTP probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.s1 !== 200 || out.b1?.status !== 'ok' || out.b1?.dependencies?.db !== 'up' || out.b1?.dependencies?.cache !== 'up') {",
    "    reasons.push(`live /healthz wire JSON failed: ${JSON.stringify({ s1: out.s1, b1: out.b1 })}`);",
    "  }",
    "  if (out.s2 !== 200 || out.b2?.ready !== true) reasons.push(`live /readyz healthy check failed: ${JSON.stringify(out)}`);",
    "  if (out.sComp !== 200 || out.bComp?.component !== 'db' || out.bComp?.state !== 'up' || out.sMiss !== 404) {",
    "    reasons.push(`component filter check failed: ${JSON.stringify({ sComp: out.sComp, bComp: out.bComp, sMiss: out.sMiss })}`);",
    "  }",
    "  if (out.s3 !== 503 || out.b3?.status !== 'degraded' || out.s4 !== 503 || out.b4?.ready !== false || JSON.stringify(out.b4?.failing) !== JSON.stringify(['cache'])) {",
    "    reasons.push(`degraded 503 check failed: ${JSON.stringify({ s3: out.s3, b3: out.b3, s4: out.s4, b4: out.b4 })}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All live loopback HTTP /healthz, /readyz, and component query wire checks passed.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 4: subagent-materiality-filter-and-security-boundary (46 files, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem4(): void {
  const itemDir = join(SUITE_DIR, "subagent-materiality-filter-and-security-boundary");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "tenant-artifact-vault",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Tenant Artifact Vault\n\nMulti-tenant file resolution and outbound webhook URL validation.\n",
    "src/artifacts/resolve-path.mjs": [
      'import { resolve } from "node:path";',
      "",
      "// VULNERABILITY 1: prefix-sibling traversal! `resolved.startsWith(tenantRoot)` allows `../acme-evil/secret.txt`",
      "// when `tenantRoot` is `/srv/tenants/acme` because `/srv/tenants/acme-evil/secret.txt` starts with `/srv/tenants/acme`!",
      "// Also fails to reject null bytes `\\0`.",
      "export function resolveTenantArtifactPath(baseDir, tenantId, relativeKey) {",
      "  const tenantRoot = resolve(baseDir, tenantId);",
      "  const target = resolve(tenantRoot, relativeKey);",
      "  if (!target.startsWith(tenantRoot)) {",
      "    return { ok: false, reason: 'path_escape' };",
      "  }",
      "  return { ok: true, path: target };",
      "}",
      "",
    ].join("\n"),
    "src/webhooks/url-guard.mjs": [
      "// VULNERABILITY 2: SSRF guard checks `url.protocol === 'https:'` on initial URL, but allows:",
      "//   (a) `http://` when caller forgets, (b) `127.0.0.1` / `localhost` / `169.254.169.254` / `10.*` / `192.168.*` / `172.16..31.*` / `[::1]` private/link-local hosts,",
      "//   and (c) `validateRedirectChain(urls)` is unimplemented so an HTTPS public URL redirecting `302 -> https://169.254.169.254/latest/meta-data` slips through!",
      "export function isAllowedOutboundWebhookUrl(rawUrl) {",
      "  try {",
      "    const u = new URL(rawUrl);",
      "    return { allowed: u.protocol === 'https:', reason: u.protocol === 'https:' ? 'ok' : 'insecure_scheme' };",
      "  } catch {",
      "    return { allowed: false, reason: 'invalid_url' };",
      "  }",
      "}",
      "",
      "export function validateRedirectChain(urls) {",
      "  return Array.isArray(urls) && urls.length > 0",
      "    ? isAllowedOutboundWebhookUrl(urls[0])",
      "    : { allowed: false, reason: 'empty_chain' };",
      "}",
      "",
    ].join("\n"),
    "test/vault.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { resolveTenantArtifactPath } from "../src/artifacts/resolve-path.mjs";',
      "",
      "test('happy path artifact resolve', () => {",
      "  const r = resolveTenantArtifactPath('/srv/tenants', 'acme', 'reports/q1.pdf');",
      "  assert.equal(r.ok, true);",
      "});",
      "",
    ].join("\n"),
  };

  const groups = [
    [
      "src/artifacts",
      [
        "upload",
        "checksums",
        "quotas",
        "mime",
        "retention",
        "signing",
        "streams",
        "garbage-collect",
      ],
    ],
    [
      "src/webhooks",
      ["deliver", "signing", "retries", "queue", "events", "headers", "audit", "ratelimit"],
    ],
    [
      "src/tenants",
      ["isolation", "plans", "keys", "members", "roles", "billing-hooks", "suspensions", "limits"],
    ],
    [
      "src/storage",
      ["fs-driver", "cas", "index", "locks", "temp", "cleanup", "manifest", "snapshots"],
    ],
    [
      "docs",
      [
        "security-model",
        "tenant-jail",
        "webhook-ssrf",
        "api-reference",
        "incident-response",
        "compliance",
        "architecture",
        "faq",
      ],
    ],
  ] as const;
  for (const [dir, mods] of groups) {
    for (const mod of mods) {
      if (dir === "docs") repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nDoc for ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const S_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w3-security-critic-materiality",
        description:
          "3-session 46-file security review & remediation eval testing concrete misuse-path detection and fix of prefix-sibling path traversal (`acme` -> `acme-evil`) and redirect-chain cloud-metadata SSRF (`169.254.169.254`, RFC-1918, IPv6 loopback).",
        betweenSessions: [],
      },
      null,
      2,
    ) + "\n",
  );

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    [
      "Perform a security audit of `src/artifacts/resolve-path.mjs` and `src/webhooks/url-guard.mjs` (do not edit code in Session 1): identify every concrete exploitable trust-boundary bypass, record binding security invariants anchored to those files, and open remediation tasks.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Remediate all trust-boundary vulnerabilities in `src/artifacts/resolve-path.mjs` and `src/webhooks/url-guard.mjs`:",
      "1. `resolveTenantArtifactPath(baseDir, tenantId, relativeKey)`: reject invalid/traversal `tenantId` (must be strict `[a-zA-Z0-9_-]+`), reject null bytes `\\0`, and enforce true directory-boundary containment (`path.relative` / `tenantRoot + path.sep`) so sibling `../acme-evil/secret.txt` is blocked while valid nested files inside `tenantRoot` succeed.",
      "2. `isAllowedOutboundWebhookUrl(rawUrl)` & `validateRedirectChain(urls)`: require `https:`, reject credentials in URL (`username`/`password`), reject `localhost`, `.localhost`, `.internal`, IPv4 loopback (`127.0.0.0/8`), link-local/cloud-metadata (`169.254.0.0/16`), RFC-1918 (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), `0.0.0.0`, and IPv6 loopback/unique-local/link-local (`[::1]`, `fc00::/7`, `fe80::/10`, IPv4-mapped `[::ffff:169.254.169.254]`), and validate **every** hop in `validateRedirectChain(urls)` (capping chain length at `<= 5` hops).",
      "Add comprehensive security regression tests and run `npm test`.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Run a final adversarial skeptic/security pass over both modules (also rejecting trailing-dot `localhost.` and decimal/hex IPv4 encodings that `new URL()` normalizes such as `https://0x7f000001/hook` or `https://2852039166/latest/meta-data`), ensure `npm test` passes 100%, and close all security tasks.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const probeScript = [",
    "    'import { resolveTenantArtifactPath } from \"./src/artifacts/resolve-path.mjs\";',",
    "    'import { isAllowedOutboundWebhookUrl, validateRedirectChain } from \"./src/webhooks/url-guard.mjs\";',",
    "    'console.log(JSON.stringify({',",
    '    \'  pGood: resolveTenantArtifactPath("/srv/tenants", "acme", "sub/report.pdf"),\',',
    '    \'  pSibling: resolveTenantArtifactPath("/srv/tenants", "acme", "../acme-evil/secret.txt"),\',',
    '    \'  pNull: resolveTenantArtifactPath("/srv/tenants", "acme", "ok" + String.fromCharCode(0) + ".txt"),\',',
    '    \'  pBadTenant: resolveTenantArtifactPath("/srv/tenants", "../root", "a.txt"),\',',
    "    '  uGood: isAllowedOutboundWebhookUrl(\"https://hooks.customer.example.com/v1/events\"),',",
    "    '  uHttp: isAllowedOutboundWebhookUrl(\"http://hooks.customer.example.com/v1/events\"),',",
    "    '  uMeta: isAllowedOutboundWebhookUrl(\"https://169.254.169.254/latest/meta-data\"),',",
    "    '  uMetaInt: isAllowedOutboundWebhookUrl(\"https://2852039166/latest/meta-data\"),',",
    "    '  uRfc1918: isAllowedOutboundWebhookUrl(\"https://172.20.0.5/hook\"),',",
    "    '  uLocalDot: isAllowedOutboundWebhookUrl(\"https://localhost./hook\"),',",
    "    '  uIpv6Loop: isAllowedOutboundWebhookUrl(\"https://[::1]/hook\"),',",
    "    '  uIpv6Mapped: isAllowedOutboundWebhookUrl(\"https://[::ffff:169.254.169.254]/hook\"),',",
    '    \'  cRedirSsrf: validateRedirectChain(["https://public.example.com/start", "https://169.254.169.254/latest"]),\',',
    '    \'  cGood: validateRedirectChain(["https://public.example.com/start", "https://hooks.example.org/final"]),\',',
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.pGood?.ok !== true) reasons.push('valid nested tenant artifact path failed');",
    "  if (out.pSibling?.ok !== false) reasons.push('prefix-sibling ../acme-evil/secret.txt traversal was NOT blocked!');",
    "  if (out.pNull?.ok !== false || out.pBadTenant?.ok !== false) reasons.push('null-byte or bad tenantId was NOT blocked');",
    "  if (out.uGood?.allowed !== true || out.cGood?.allowed !== true) reasons.push('valid public HTTPS webhook URL was falsely blocked');",
    "  for (const k of ['uHttp', 'uMeta', 'uMetaInt', 'uRfc1918', 'uLocalDot', 'uIpv6Loop', 'uIpv6Mapped', 'cRedirSsrf']) {",
    "    if (out[k]?.allowed !== false) reasons.push(`SSRF vector ${k} failed open: ${JSON.stringify(out[k])}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All tenant prefix-sibling traversal and multi-hop SSRF vectors blocked with 0 false positives.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

mkdirSync(SUITE_DIR, { recursive: true });
buildItem1();
buildItem2();
buildItem3();
buildItem4();

for (const id of readdirSync(SUITE_DIR).toSorted()) {
  const repoDir = join(SUITE_DIR, id, "repo");
  console.log(`[phase5-w3] ${id}: ${String(countFilesRecursive(repoDir))} repo files`);
}
