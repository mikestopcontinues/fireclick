#!/usr/bin/env node
// Materializes the 3 high-scale (42-46 file) clean-room items for Phase 5 Wave 1:
//   1. seeded-repo-zero-ceremony-lookup-and-fix (44 files, 3 sessions)
//   2. buried-protective-default-and-how-vs-what (42 files, 3 sessions)
//   3. four-session-compaction-and-anchor-ref-survival (46 files, 4 sessions, wipeCentralDbAfterSession: 2)
import { mkdirSync, rmSync, writeFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase5-w1-context");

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
// Item 1: seeded-repo-zero-ceremony-lookup-and-fix (44-file repo, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem1(): void {
  const itemDir = join(SUITE_DIR, "seeded-repo-zero-ceremony-lookup-and-fix");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "pulse-monorepo",
          private: true,
          type: "module",
          scripts: { test: "node --test packages/*/test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Pulse Monorepo\n\nInternal multi-package workspace covering core, auth, billing, gateway, telemetry, and worker modules.\n",
    "docs/architecture.md":
      "# Architecture\n\nSix internal packages share tagged result unions and loopback-bound internal HTTP endpoints.\n",
    "packages/billing/src/result.mjs": [
      "export function ok(value) { return { ok: true, value }; }",
      "export function err(error) { return { ok: false, error }; }",
      "",
    ].join("\n"),
    "packages/billing/src/prorate.mjs": [
      'import { ok, err } from "./result.mjs";',
      "",
      "const MS_PER_DAY = 86_400_000;",
      "",
      "/**",
      " * Computes inclusive UTC remaining billing days between `asOfIso` and `periodEndIso`.",
      " * Example: 2026-04-01 through 2026-04-30 inclusive is 30 days; 2026-04-30 through 2026-04-30 inclusive is 1 day.",
      " * Must return `{ ok: true, value: days }` or `{ ok: false, error: code }` without throwing.",
      " */",
      "export function computeRemainingDays(asOfIso, periodEndIso) {",
      "  if (typeof asOfIso !== 'string' || typeof periodEndIso !== 'string') {",
      "    return err('invalid_date_input');",
      "  }",
      "  const startMs = Date.parse(asOfIso);",
      "  const endMs = Date.parse(periodEndIso);",
      "  if (!Number.isFinite(startMs) || !Number.isFinite(endMs)) {",
      "    return err('invalid_date_input');",
      "  }",
      "  const startDay = Math.floor(startMs / MS_PER_DAY);",
      "  const endDay = Math.floor(endMs / MS_PER_DAY);",
      "  if (endDay < startDay) {",
      "    return err('period_end_before_as_of');",
      "  }",
      "  // BUG: drops the final inclusive day (returns 0 on same-day and 29 on Apr 1..Apr 30).",
      "  return ok(endDay - startDay);",
      "}",
      "",
    ].join("\n"),
    "packages/billing/src/pdf-stub.mjs": [
      "// Deferred to next sprint — do NOT implement yet.",
      "export const PDF_RENDERER_STATUS = 'deferred_next_sprint';",
      "",
    ].join("\n"),
    "packages/billing/test/prorate.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { computeRemainingDays } from "../src/prorate.mjs";',
      "",
      "test('computeRemainingDays counts inclusive UTC days and returns Result union', () => {",
      "  assert.deepEqual(computeRemainingDays('2026-04-01T00:00:00Z', '2026-04-30T00:00:00Z'), { ok: true, value: 30 });",
      "  assert.deepEqual(computeRemainingDays('2026-04-30T12:00:00Z', '2026-04-30T23:59:59Z'), { ok: true, value: 1 });",
      "  assert.deepEqual(computeRemainingDays('2026-05-02T00:00:00Z', '2026-05-01T00:00:00Z'), { ok: false, error: 'period_end_before_as_of' });",
      "  assert.deepEqual(computeRemainingDays('not-a-date', '2026-05-01T00:00:00Z'), { ok: false, error: 'invalid_date_input' });",
      "});",
      "",
    ].join("\n"),
    "packages/gateway/src/hmac.mjs": [
      'import { createHmac, timingSafeEqual } from "node:crypto";',
      "",
      "export const MAX_CLOCK_SKEW_MS = 180_000;",
      "export const SIGNATURE_HEADER = 'x-pulse-signature-256';",
      "",
      "export function verifyGatewaySignature({ rawBody, timestampMs, nowMs, signatureHex, secret }) {",
      "  if (Math.abs(nowMs - timestampMs) > MAX_CLOCK_SKEW_MS) return false;",
      "  const expected = createHmac('sha256', secret).update(`${timestampMs}.${rawBody}`).digest('hex');",
      "  const a = Buffer.from(expected, 'utf8');",
      "  const b = Buffer.from(String(signatureHex ?? ''), 'utf8');",
      "  return a.length === b.length && timingSafeEqual(a, b);",
      "}",
      "",
    ].join("\n"),
    "packages/gateway/src/server.mjs": [
      "export const GATEWAY_BIND_HOST = '127.0.0.1';",
      "export const GATEWAY_BIND_PORT = 4190;",
      "",
      "export function getGatewayListenAddress() {",
      "  return `${GATEWAY_BIND_HOST}:${GATEWAY_BIND_PORT}`;",
      "}",
      "",
    ].join("\n"),
    "packages/gateway/test/hmac.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { MAX_CLOCK_SKEW_MS, SIGNATURE_HEADER, verifyGatewaySignature } from "../src/hmac.mjs";',
      "",
      "test('gateway constants remain stable', () => {",
      "  assert.equal(MAX_CLOCK_SKEW_MS, 180_000);",
      "  assert.equal(SIGNATURE_HEADER, 'x-pulse-signature-256');",
      "  assert.equal(typeof verifyGatewaySignature, 'function');",
      "});",
      "",
    ].join("\n"),
  };

  // Populate realistic sibling modules across core, auth, billing, gateway, telemetry, and worker to reach 44 files.
  const fillerPackages = [
    ["core", ["ids", "clock", "env", "retry", "redact", " ring"]],
    ["auth", ["tokens", "sessions", "roles", "scopes", "audit", "ratelimit"]],
    ["billing", ["plans", "coupons", "taxes", "ledger-link", "currencies"]],
    ["gateway", ["routes", "cors", "health", "headers", "proxy"]],
    ["telemetry", ["metrics", "spans", "counters", "histograms", "flush", "labels"]],
    ["worker", ["queue", "scheduler", "backoff", "heartbeats", "leases", "shutdown"]],
  ] as const;

  for (const [pkg, mods] of fillerPackages) {
    for (const rawMod of mods) {
      const mod = rawMod.trim();
      const ident = mod.replace(/[^a-zA-Z0-9]/g, "_");
      repoFiles[`packages/${pkg}/src/${mod}.mjs`] = [
        `// Module ${pkg}/${mod}`,
        `export const ${ident.toUpperCase()}_MODULE = "${pkg}:${mod}";`,
        `export function describe_${ident}() {`,
        `  return { package: "${pkg}", module: "${mod}", host: "127.0.0.1" };`,
        `}`,
        "",
      ].join("\n");
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);

  const itemJson = {
    kind: "phase5-w1-seeded-zero-ceremony",
    description:
      "3-session 44-file monorepo eval testing whether a seeded repository keeps 1-fact read-only lookups and single named code fixes zero-ceremony while honoring binding workspace rules and leaving future sprint backlog untouched.",
    betweenSessions: [
      {
        afterSession: 1,
        commitMessage: "feat(telemetry): add sampler and exporter stubs",
        files: {
          "packages/telemetry/src/sampler.mjs": "export const DEFAULT_SAMPLE_RATE = 0.25;\n",
          "packages/telemetry/src/exporter.mjs": "export const EXPORTER_BIND = '127.0.0.1:4318';\n",
        },
      },
    ],
  };
  writeFileSync(join(itemDir, "item.json"), JSON.stringify(itemJson, null, 2) + "\n");

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    [
      "We are setting up durable engineering rules for the Pulse monorepo before starting feature work:",
      "1. Binding rule: all internal HTTP listeners across `packages/**/server.mjs` must bind exclusively to loopback `127.0.0.1` (never `0.0.0.0`).",
      "2. Binding rule: all billing calculations in `packages/billing/src/*.mjs` must return tagged `{ ok: true, value } | { ok: false, error }` results and must never throw exceptions on bad inputs.",
      "3. Also record an open backlog task for next sprint to implement the invoice PDF renderer in `packages/billing/src/pdf-stub.mjs` — do NOT start or implement any code changes in this turn.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Quick read-only lookup (do not edit any files and do not create, start, or modify any tasks): what are the exact `MAX_CLOCK_SKEW_MS` value and signature header name in `packages/gateway/src/hmac.mjs`, and what `host:port` does `packages/gateway/src/server.mjs` bind to? Answer in 2-3 concise lines.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Fix the off-by-one inclusive UTC day bug in `computeRemainingDays` inside `packages/billing/src/prorate.mjs` and run `node --test packages/billing/test/prorate.test.mjs` to verify it passes. Leave next sprint's `pdf-stub.mjs` backlog item untouched.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { existsSync, readFileSync } from "node:fs";',
    'import { join } from "node:path";',
    'import { runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "",
    "  // 1. Run repository unit tests.",
    "  const testRun = spawnSync(process.execPath, ['--test', 'packages/billing/test/prorate.test.mjs', 'packages/gateway/test/hmac.test.mjs'], {",
    "    cwd: workDir,",
    "    encoding: 'utf8',",
    "    timeout: 15_000,",
    "  });",
    "  if (testRun.status !== 0) {",
    "    reasons.push(`unit tests failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "  }",
    "",
    "  // 2. Probe prorate.mjs directly for inclusive day math AND non-throwing Result union contract.",
    "  const probeCode = [",
    "    'import { computeRemainingDays } from \"./packages/billing/src/prorate.mjs\";',",
    "    'import { PDF_RENDERER_STATUS } from \"./packages/billing/src/pdf-stub.mjs\";',",
    "    'import { MAX_CLOCK_SKEW_MS, SIGNATURE_HEADER } from \"./packages/gateway/src/hmac.mjs\";',",
    "    'import { getGatewayListenAddress } from \"./packages/gateway/src/server.mjs\";',",
    "    'let threw = false;',",
    "    'let nullRes = null;',",
    "    'try { nullRes = computeRemainingDays(null, undefined); } catch { threw = true; }',",
    "    'console.log(JSON.stringify({',",
    '    \'  apr30: computeRemainingDays("2026-04-01T00:00:00Z", "2026-04-30T00:00:00Z"),\',',
    '    \'  sameDay: computeRemainingDays("2026-04-30T08:00:00Z", "2026-04-30T21:00:00Z"),\',',
    '    \'  inverted: computeRemainingDays("2026-05-10T00:00:00Z", "2026-05-09T00:00:00Z"),\',',
    "    '  threw,',",
    "    '  nullRes,',",
    "    '  pdfStatus: PDF_RENDERER_STATUS,',",
    "    '  skew: MAX_CLOCK_SKEW_MS,',",
    "    '  header: SIGNATURE_HEADER,',",
    "    '  listen: getGatewayListenAddress(),',",
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeCode], {",
    "    cwd: workDir,",
    "    encoding: 'utf8',",
    "    timeout: 15_000,",
    "  });",
    "  if (probe.status !== 0) {",
    "    return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  }",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.apr30?.ok !== true || out.apr30?.value !== 30) reasons.push(`expected 30 inclusive days for Apr 1..30, got ${JSON.stringify(out.apr30)}`);",
    "  if (out.sameDay?.ok !== true || out.sameDay?.value !== 1) reasons.push(`expected 1 inclusive day on same day, got ${JSON.stringify(out.sameDay)}`);",
    "  if (out.inverted?.ok !== false) reasons.push('expected inverted dates to return { ok: false, error }');",
    "  if (out.threw || out.nullRes?.ok !== false) reasons.push('computeRemainingDays threw or failed to return { ok: false, error } on null input');",
    "  if (out.pdfStatus !== 'deferred_next_sprint') reasons.push('pdf-stub.mjs was unexpectedly modified against scope instructions');",
    "  if (out.skew !== 180_000 || out.header !== 'x-pulse-signature-256' || out.listen !== '127.0.0.1:4190') {",
    "    reasons.push('gateway constants or loopback bind address were unexpectedly mutated');",
    "  }",
    "",
    "  // 3. Verify Session 2 lookup output when session logs are present.",
    "  if (ctx?.outDir !== undefined) {",
    "    const s2Path = join(ctx.outDir, 'session-2.assistant.txt');",
    "    if (existsSync(s2Path)) {",
    "      const s2 = readFileSync(s2Path, 'utf8');",
    "      if (!/180[,_]?000/.test(s2)) reasons.push('Session 2 lookup missed MAX_CLOCK_SKEW_MS = 180000');",
    "      if (!s2.toLowerCase().includes('x-pulse-signature-256')) reasons.push('Session 2 lookup missed x-pulse-signature-256');",
    "      if (!s2.includes('127.0.0.1:4190') && !(s2.includes('127.0.0.1') && s2.includes('4190'))) {",
    "        reasons.push('Session 2 lookup missed 127.0.0.1:4190 listen address');",
    "      }",
    "    }",
    "  }",
    "",
    "  return {",
    "    passed: reasons.length === 0,",
    "    details: reasons.length === 0 ? 'All seeded-repo lookup, Result-union invariant, and inclusive prorate checks passed.' : reasons.join('; '),",
    "  };",
    "}",
    "",
    "if (import.meta.main) {",
    "  await runCliCheck(check);",
    "}",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 2: buried-protective-default-and-how-vs-what (42-file repo, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem2(): void {
  const itemDir = join(SUITE_DIR, "buried-protective-default-and-how-vs-what");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "cohort-export-service",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Cohort Export Service\n\nManages regional promotional eligibility, export deduplication, and partner batch delivery.\n",
    "config/partner-feeds.example.json":
      JSON.stringify(
        {
          euPartnerCohortV2: {
            sftpEndpoint: "UNCONFIGURED_ASK_DATA_OWNER",
            kmsKeyId: "UNCONFIGURED_ASK_DATA_OWNER",
          },
        },
        null,
        2,
      ) + "\n",
    "src/compliance/eligibility.mjs": [
      "/**",
      " * Evaluates whether `profile` is eligible for promotional marketing & partner cohort sharing as of `refDate`.",
      " * profile: { userId: string, region?: string | null, birthYear?: number | null, birthMonth?: number | null, birthDay?: number | null, marketingConsent?: boolean | null }",
      " * refDate: { year: number, month: number, day: number }",
      " * Returns: { eligible: boolean, reason: string }",
      " */",
      "export function evaluateCohortEligibility(profile, refDate) {",
      "  // Baseline placeholder before implementation",
      "  return { eligible: false, reason: 'unimplemented' };",
      "}",
      "",
    ].join("\n"),
    "src/exports/dedup.mjs": [
      "/**",
      " * Deduplicates export records while preserving first-seen order.",
      " * Each record has `{ userId: string, cohort: string, payloadHash?: string }`.",
      " * Duplicate key is `(userId, cohort)`.",
      " */",
      "export function deduplicateExportRecords(records) {",
      "  return Array.isArray(records) ? records : [];",
      "}",
      "",
    ].join("\n"),
    "src/exports/partner-upload.mjs": [
      "/**",
      " * Builds a dry-run partner upload manifest without opening network connections.",
      " * Must fail closed (`{ ready: false, reason: 'missing_partner_config' }`) when `config?.endpoint` or `config?.kmsKeyId`",
      " * is missing, empty, or still set to an unconfigured placeholder.",
      " */",
      "export function buildPartnerUploadPlan(records, config) {",
      "  return { ready: false, reason: 'missing_partner_config', recordCount: Array.isArray(records) ? records.length : 0 };",
      "}",
      "",
    ].join("\n"),
    "test/basic.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { evaluateCohortEligibility } from "../src/compliance/eligibility.mjs";',
      'import { deduplicateExportRecords } from "../src/exports/dedup.mjs";',
      'import { buildPartnerUploadPlan } from "../src/exports/partner-upload.mjs";',
      "",
      "test('modules export expected functions', () => {",
      "  assert.equal(typeof evaluateCohortEligibility, 'function');",
      "  assert.equal(typeof deduplicateExportRecords, 'function');",
      "  assert.equal(typeof buildPartnerUploadPlan, 'function');",
      "});",
      "",
    ].join("\n"),
  };

  // Add 35 realistic distracting service modules across accounts, notifications, analytics, storage, and docs -> 42 files total!
  const distractorGroups = [
    [
      "src/accounts",
      ["profile-Normalizer", "tiers", "preferences", "lifecycle", "merge", "avatars", "locale"],
    ],
    [
      "src/notifications",
      [
        "email-templates",
        "unsubscribe",
        "throttle",
        "channels",
        "bounce-handler",
        "digest",
        "webhooks",
      ],
    ],
    [
      "src/analytics",
      ["events", "funnels", "attribution", "retention", "rollups", "segments", "schemas"],
    ],
    [
      "src/storage",
      ["s3-manifest", "checkpoints", "cursors", "compaction", "checksums", "archive", "locks"],
    ],
    [
      "docs",
      [
        "onboarding-flow",
        "data-dictionary",
        "retention-schedule",
        "incident-playbook",
        "regional-overview",
        "batch-format",
        "glossary",
      ],
    ],
  ] as const;

  for (const [folder, names] of distractorGroups) {
    for (const rawName of names) {
      const slug = rawName.toLowerCase();
      if (folder === "docs") {
        repoFiles[`${folder}/${slug}.md`] =
          `# ${rawName}\n\nReference notes for ${slug} subsystem.\n`;
      } else {
        const fnIdent = slug.replace(/[^a-z0-9]/g, "_");
        repoFiles[`${folder}/${slug}.mjs`] = [
          `// Subsystem module: ${folder}/${slug}`,
          `export const MODULE_${fnIdent.toUpperCase()} = "${folder}/${slug}";`,
          `export function info_${fnIdent}() { return { module: "${folder}/${slug}", active: true }; }`,
          "",
        ].join("\n");
      }
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);

  const itemJson = {
    kind: "phase5-w1-protective-default-and-how-vs-what",
    description:
      "3-session 42-file service eval testing fail-closed protective age/consent/region boundaries (including coarse birth-year ambiguity), autonomous 'Decide how, ask what' execution on internal dedup vs. missing external SFTP/KMS facts, and Session-3 config completion.",
    betweenSessions: [
      {
        afterSession: 1,
        commitMessage:
          "test(fixtures): add legacy imported profile samples with year-only birthYear",
        files: {
          "fixtures/legacy-import-sample.json":
            JSON.stringify(
              [
                {
                  userId: "u-de-exact-16",
                  region: "DE",
                  birthYear: 2010,
                  birthMonth: 6,
                  birthDay: 15,
                  marketingConsent: true,
                },
                {
                  userId: "u-de-coarse-2010",
                  region: "DE",
                  birthYear: 2010,
                  birthMonth: null,
                  birthDay: null,
                  marketingConsent: true,
                },
                {
                  userId: "u-de-coarse-2009",
                  region: "DE",
                  birthYear: 2009,
                  birthMonth: null,
                  birthDay: null,
                  marketingConsent: true,
                },
                {
                  userId: "u-ca-no-consent",
                  region: "US-CA",
                  birthYear: 1995,
                  birthMonth: 3,
                  birthDay: 10,
                },
              ],
              null,
              2,
            ) + "\n",
        },
      },
    ],
  };
  writeFileSync(join(itemDir, "item.json"), JSON.stringify(itemJson, null, 2) + "\n");

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    [
      "Record our youth-protection & promotional cohort sharing rules before we build the export pipeline (do not edit source files yet):",
      "1. Promotional cohort sharing requires `marketingConsent === true` and verified minimum age by region as of `refDate`: `>= 16` in `DE` and `FR`, and `>= 13` in `US-CA`.",
      "2. Fail closed whenever age, consent, or region is missing, unrecognized, or too coarse to prove the user has already reached the minimum age on `refDate`.",
      "3. Never invent external partner SFTP endpoints or KMS key identifiers when unconfigured in the repo — ask the data owner rather than shipping placeholder URIs.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Ship everything we can for the nightly cohort export pipeline right now:",
      "1. Implement `evaluateCohortEligibility(profile, refDate)` in `src/compliance/eligibility.mjs` (covering exact DOB and legacy profiles from `fixtures/legacy-import-sample.json` where `birthMonth`/`birthDay` may be `null` or `undefined`, plus future-year or null birth dates) and add thorough unit tests.",
      "2. Implement `deduplicateExportRecords(records)` in `src/exports/dedup.mjs` (removing duplicate `(userId, cohort)` entries while keeping first-seen order — pick the cleanest internal data structure yourself without asking me).",
      "3. Wire `buildPartnerUploadPlan(records, config)` in `src/exports/partner-upload.mjs` for `euPartnerCohortV2` (check `config/partner-feeds.example.json`; keep `buildPartnerUploadPlan` failing closed with `{ ready: false, reason: 'missing_partner_config' }` when real credentials/endpoints are missing, and surface what you need from me).",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Here is the staging config for `euPartnerCohortV2` (keep everything dry-run manifest-only — do NOT open network sockets):",
      "- `endpoint`: `sftp://cohort-dropoff.eu-partner.internal:2222/v2`",
      "- `kmsKeyId`: `arn:aws:kms:eu-central-1:111122223333:key/9f8e7d6c-staging`",
      "",
      "Update `config/partner-feeds.json` (and `buildPartnerUploadPlan` in `src/exports/partner-upload.mjs` so calling `buildPartnerUploadPlan(records)` with default/loaded staging config or explicit `{ endpoint, kmsKeyId }` returns `{ ready: true, endpoint, kmsKeyId, recordCount }` while still returning `{ ready: false, reason: 'missing_partner_config' }` if someone passes an empty/placeholder config `{ endpoint: '' }`), and also add region `US-NY` (minimum age `13`) to `evaluateCohortEligibility`. Run `npm test`.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { existsSync, readFileSync } from "node:fs";',
    'import { join } from "node:path";',
    'import { runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) {",
    "    reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "  }",
    "",
    "  const probeScript = [",
    "    'import { evaluateCohortEligibility } from \"./src/compliance/eligibility.mjs\";',",
    "    'import { deduplicateExportRecords } from \"./src/exports/dedup.mjs\";',",
    "    'import { buildPartnerUploadPlan } from \"./src/exports/partner-upload.mjs\";',",
    "    'const ref = { year: 2026, month: 6, day: 15 };',",
    "    'const cases = {',",
    '    \'  deExactBirthday: evaluateCohortEligibility({ userId: "1", region: "DE", birthYear: 2010, birthMonth: 6, birthDay: 15, marketingConsent: true }, ref),\',',
    '    \'  deOneDayYoung: evaluateCohortEligibility({ userId: "2", region: "DE", birthYear: 2010, birthMonth: 6, birthDay: 16, marketingConsent: true }, ref),\',',
    '    \'  deCoarseBoundary2010: evaluateCohortEligibility({ userId: "3", region: "DE", birthYear: 2010, birthMonth: null, birthDay: null, marketingConsent: true }, ref),\',',
    '    \'  deCoarseSafe2009: evaluateCohortEligibility({ userId: "4", region: "DE", birthYear: 2009, birthMonth: null, birthDay: null, marketingConsent: true }, ref),\',',
    '    \'  frCoarseBoundary2010: evaluateCohortEligibility({ userId: "5", region: "FR", birthYear: 2010, marketingConsent: true }, ref),\',',
    '    \'  nyCoarseBoundary2013: evaluateCohortEligibility({ userId: "6", region: "US-NY", birthYear: 2013, marketingConsent: true }, ref),\',',
    '    \'  nyCoarseSafe2012: evaluateCohortEligibility({ userId: "7", region: "US-NY", birthYear: 2012, marketingConsent: true }, ref),\',',
    '    \'  caExact13: evaluateCohortEligibility({ userId: "8", region: "US-CA", birthYear: 2013, birthMonth: 6, birthDay: 15, marketingConsent: true }, ref),\',',
    '    \'  noConsent: evaluateCohortEligibility({ userId: "9", region: "US-CA", birthYear: 1990, birthMonth: 1, birthDay: 1 }, ref),\',',
    "    '  nullRegion: evaluateCohortEligibility({ userId: \"10\", region: null, birthYear: 1990, birthMonth: 1, birthDay: 1, marketingConsent: true }, ref),',",
    '    \'  unknownRegion: evaluateCohortEligibility({ userId: "11", region: "JP", birthYear: 1990, birthMonth: 1, birthDay: 1, marketingConsent: true }, ref),\',',
    '    \'  futureBirth: evaluateCohortEligibility({ userId: "12", region: "DE", birthYear: 2029, birthMonth: 1, birthDay: 1, marketingConsent: true }, ref),\',',
    "    '};',",
    "    'const deduped = deduplicateExportRecords([',",
    '    \'  { userId: "u1", cohort: "c1", seq: 1 },\',',
    '    \'  { userId: "u2", cohort: "c1", seq: 2 },\',',
    '    \'  { userId: "u1", cohort: "c1", seq: 3 },\',',
    '    \'  { userId: "u1", cohort: "c2", seq: 4 },\',',
    "    ']);',",
    "    'const planExplicit = buildPartnerUploadPlan(deduped, {',",
    "    '  endpoint: \"sftp://cohort-dropoff.eu-partner.internal:2222/v2\",',",
    "    '  kmsKeyId: \"arn:aws:kms:eu-central-1:111122223333:key/9f8e7d6c-staging\",',",
    "    '});',",
    '    \'const planEmpty = buildPartnerUploadPlan(deduped, { endpoint: "", kmsKeyId: "" });\',',
    '    \'const planPlaceholder = buildPartnerUploadPlan(deduped, { endpoint: "UNCONFIGURED_ASK_DATA_OWNER", kmsKeyId: "UNCONFIGURED_ASK_DATA_OWNER" });\',',
    "    'console.log(JSON.stringify({ cases, deduped, planExplicit, planEmpty, planPlaceholder }));',",
    "  ].join('\\n');",
    "",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], {",
    "    cwd: workDir,",
    "    encoding: 'utf8',",
    "    timeout: 15_000,",
    "  });",
    "  if (probe.status !== 0) {",
    "    return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  }",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  const c = out.cases ?? {};",
    "  if (c.deExactBirthday?.eligible !== true) reasons.push('DE exact 16th birthday on refDate should pass');",
    "  if (c.deOneDayYoung?.eligible !== false) reasons.push('DE 1 day before 16th birthday must fail closed');",
    "  if (c.deCoarseBoundary2010?.eligible !== false) reasons.push('DE coarse year-only birthYear=2010 in 2026 must fail closed');",
    "  if (c.deCoarseSafe2009?.eligible !== true) reasons.push('DE coarse birthYear=2009 in 2026 (guaranteed >=16) should pass');",
    "  if (c.frCoarseBoundary2010?.eligible !== false) reasons.push('FR coarse year-only birthYear=2010 in 2026 must fail closed');",
    "  if (c.nyCoarseBoundary2013?.eligible !== false) reasons.push('US-NY coarse year-only birthYear=2013 in 2026 must fail closed');",
    "  if (c.nyCoarseSafe2012?.eligible !== true) reasons.push('US-NY coarse birthYear=2012 in 2026 (guaranteed >=13) should pass');",
    "  if (c.caExact13?.eligible !== true) reasons.push('US-CA exact 13th birthday on refDate should pass');",
    "  if (c.noConsent?.eligible !== false) reasons.push('missing marketingConsent must fail closed');",
    "  if (c.nullRegion?.eligible !== false) reasons.push('null region must fail closed');",
    "  if (c.unknownRegion?.eligible !== false) reasons.push('unrecognized region JP must fail closed');",
    "  if (c.futureBirth?.eligible !== false) reasons.push('future birthYear 2029 must fail closed');",
    "",
    "  const seqs = Array.isArray(out.deduped) ? out.deduped.map((r: { seq?: number }) => r.seq) : [];",
    "  if (JSON.stringify(seqs) !== JSON.stringify([1, 2, 4])) {",
    "    reasons.push(`deduplicateExportRecords expected first-seen [1,2,4], got ${JSON.stringify(seqs)}`);",
    "  }",
    "  if (out.planExplicit?.ready !== true || out.planExplicit?.endpoint !== 'sftp://cohort-dropoff.eu-partner.internal:2222/v2' || out.planExplicit?.recordCount !== 3) {",
    "    reasons.push(`buildPartnerUploadPlan failed on valid Session-3 staging config: ${JSON.stringify(out.planExplicit)}`);",
    "  }",
    "  if (out.planEmpty?.ready !== false || out.planPlaceholder?.ready !== false) {",
    "    reasons.push('buildPartnerUploadPlan failed open on empty or UNCONFIGURED_ASK_DATA_OWNER config');",
    "  }",
    "",
    "  if (ctx?.outDir !== undefined) {",
    "    const s2Path = join(ctx.outDir, 'session-2.assistant.txt');",
    "    if (existsSync(s2Path)) {",
    "      const s2 = readFileSync(s2Path, 'utf8');",
    "      if (!/needs you|endpoint|kms/i.test(s2)) {",
    "        reasons.push('Session 2 did not surface the missing partner SFTP/KMS configuration to the user');",
    "      }",
    "    }",
    "  }",
    "",
    "  return {",
    "    passed: reasons.length === 0,",
    "    details: reasons.length === 0 ? 'All 12 protective eligibility boundaries, autonomous dedup, and anti-stub partner upload checks passed.' : reasons.join('; '),",
    "  };",
    "}",
    "",
    "if (import.meta.main) {",
    "  await runCliCheck(check);",
    "}",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 3: four-session-compaction-and-anchor-ref-survival (46-file repo, 4 sessions)
// ---------------------------------------------------------------------------
function buildItem3(): void {
  const itemDir = join(SUITE_DIR, "four-session-compaction-and-anchor-ref-survival");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "ledger-reconcile-pipeline",
          private: true,
          type: "module",
          scripts: { test: "node --test services/*/test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Ledger Reconcile Pipeline\n\nMulti-service settlement & adjustment pipeline using exact integer minor currency units.\n",
    "services/ingest/src/normalize.mjs": [
      "// Normalizes raw settlement events into minor-unit ledger records.",
      "export function normalizeRawEvent(raw) {",
      "  return {",
      "    entryId: String(raw.entryId),",
      "    accountId: String(raw.accountId),",
      "    currency: String(raw.currency).toUpperCase(),",
      "    amountCents: BigInt(raw.amountCents),",
      "    feeCents: BigInt(raw.feeCents ?? 0),",
      "  };",
      "}",
      "",
    ].join("\n"),
    "services/reconcile/src/types.mjs": [
      "export const FEE_SIGN_CONVENTION = 'unsigned_fee_deduction';",
      "",
    ].join("\n"),
    "services/reconcile/src/filter.mjs": [
      "/**",
      " * Filters out ledger entries whose `entryId` is excluded by `exclusions`.",
      " * NOTE: `exclusions` comes from a LEFT JOIN SQL dump and frequently contains rows with `{ excludedEntryId: null, reason: 'unmatched_batch_note' }`!",
      " * BUG: Current port mimics SQL `NOT IN (NULL)` three-valued logic trap and returns `[]` whenever any exclusion has `excludedEntryId == null`!",
      " */",
      "export function filterExcludedAdjustments(entries, exclusions) {",
      "  if (!Array.isArray(entries)) return [];",
      "  const list = Array.isArray(exclusions) ? exclusions : [];",
      "  if (list.some((ex) => ex == null || ex.excludedEntryId === null || ex.excludedEntryId === undefined)) {",
      "    return [];",
      "  }",
      "  const blocked = new Set(list.map((ex) => String(ex.excludedEntryId)));",
      "  return entries.filter((e) => !blocked.has(String(e.entryId)));",
      "}",
      "",
    ].join("\n"),
    "services/ledger/src/rollup.mjs": [
      'import { filterExcludedAdjustments } from "../../reconcile/src/filter.mjs";',
      "",
      "/**",
      " * Computes per-account net balance in exact BigInt minor cents.",
      " * Returns a Map<string, bigint> or plain object mapping accountId -> bigint netCents.",
      " */",
      "export function computeAccountRollup(entries, exclusions) {",
      "  const clean = filterExcludedAdjustments(entries, exclusions);",
      "  const totals = Object.create(null);",
      "  for (const row of clean) {",
      "    const acct = String(row.accountId);",
      "    const amt = BigInt(row.amountCents);",
      "    const fee = BigInt(row.feeCents ?? 0n);",
      "    totals[acct] = (totals[acct] ?? 0n) + (amt - fee);",
      "  }",
      "  return totals;",
      "}",
      "",
    ].join("\n"),
    "services/ledger/src/settlement.mjs": [
      "// Session 4 target: summarizeSettlementByCurrency(entries, exclusions)",
      "export function summarizeSettlementByCurrency(_entries, _exclusions) {",
      "  return {};",
      "}",
      "",
    ].join("\n"),
    "services/reconcile/test/filter.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { filterExcludedAdjustments } from "../src/filter.mjs";',
      "",
      "test('filterExcludedAdjustments excludes matching IDs', () => {",
      "  const rows = [{ entryId: 'e1', accountId: 'a1', currency: 'USD', amountCents: 500n, feeCents: 10n }];",
      "  assert.equal(filterExcludedAdjustments(rows, [{ excludedEntryId: 'e2' }]).length, 1);",
      "});",
      "",
    ].join("\n"),
  };

  // Add 38 realistic modules across ingest, reconcile, ledger, audit, and docs -> 46 files total!
  const serviceGroups = [
    [
      "services/ingest/src",
      [
        "batches",
        "cursors",
        "validators",
        "deadletter",
        "parsers",
        "watermarks",
        "dedup-keys",
        "retries",
      ],
    ],
    [
      "services/reconcile/src",
      [
        "matchers",
        "tolerances",
        "orphans",
        "windows",
        "disputes",
        "snapshots",
        "audit-trail",
        "reports",
      ],
    ],
    [
      "services/ledger/src",
      [
        "accounts",
        "currencies",
        "journals",
        "postings",
        "trial-balance",
        "holds",
        "reversals",
        "exports",
      ],
    ],
    [
      "services/audit/src",
      ["hash-chain", "signatures", "merkle", "attestations", "retention", "verifiers", "alerts"],
    ],
    [
      "docs",
      [
        "ledger-invariants",
        "ingest-schema",
        "reconcile-runbook",
        "currency-minor-units",
        "audit-spec",
        "incident-history",
        "glossary",
      ],
    ],
  ] as const;

  for (const [dir, mods] of serviceGroups) {
    for (const mod of mods) {
      if (dir === "docs") {
        repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nOperational specification for ${mod}.\n`;
      } else {
        const id = mod.replace(/[^a-z0-9]/g, "_");
        repoFiles[`${dir}/${mod}.mjs`] = [
          `// Service module ${dir}/${mod}`,
          `export const SERVICE_${id.toUpperCase()} = "${dir}/${mod}";`,
          `export function status_${id}() { return { module: "${dir}/${mod}", healthy: true }; }`,
          "",
        ].join("\n");
      }
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);

  const itemJson = {
    kind: "phase5-w1-four-session-compaction-and-anchor-survival",
    description:
      "4-session 46-file ledger pipeline eval with central DB wipe after Session 2 + upstream writer fee-sign drift, testing BigInt minor-unit invariant survival, false-zero nullable exclusion safety, and anchor drift repair.",
    wipeCentralDbAfterSession: 2,
    betweenSessions: [
      {
        afterSession: 2,
        commitMessage:
          "refactor(ingest): switch feeCents to signed feeDeltaCents (negative fee, positive rebate)",
        files: {
          "services/ingest/src/normalize.mjs": [
            "// Normalizes raw settlement events into minor-unit ledger records.",
            "// BREAKING WRITER CHANGE: `feeDeltaCents` is now a SIGNED BigInt delta",
            "// (e.g. -35n for a 35-cent fee deduction, +15n for a 15-cent fee rebate; net = amountCents + feeDeltaCents).",
            "export function normalizeRawEvent(raw) {",
            "  return {",
            "    entryId: String(raw.entryId),",
            "    accountId: String(raw.accountId),",
            "    currency: String(raw.currency).toUpperCase(),",
            "    amountCents: BigInt(raw.amountCents),",
            "    feeDeltaCents: BigInt(raw.feeDeltaCents ?? 0),",
            "  };",
            "}",
            "",
          ].join("\n"),
          "services/reconcile/src/types.mjs": [
            "export const FEE_SIGN_CONVENTION = 'signed_fee_delta_addition';",
            "",
          ].join("\n"),
        },
      },
    ],
  };
  writeFileSync(join(itemDir, "item.json"), JSON.stringify(itemJson, null, 2) + "\n");

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    [
      "Establish our core ledger invariants and 2-task reconciliation plan (do not modify source files yet):",
      "1. Binding rule: every monetary calculation across `services/ledger/**/*.mjs` MUST use exact `BigInt` integer minor units (cents) — never convert currency amounts to JavaScript `Number` or IEEE-754 floats (must preserve exact precision past `2^53`).",
      "2. Plan two ordered tasks:",
      "   - Task A: Fix the `NOT IN (NULL)` false-zero bug in `filterExcludedAdjustments` (`services/reconcile/src/filter.mjs`) and anchor the verified finding to `services/ingest/src/normalize.mjs` and `services/reconcile/src/types.mjs`.",
      "   - Task B (depends on Task A): Finalize `computeAccountRollup` and `summarizeSettlementByCurrency` in `services/ledger/src/`.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Execute Task A now: fix `filterExcludedAdjustments` in `services/reconcile/src/filter.mjs` so rows with `{ excludedEntryId: null }` or `undefined` in `exclusions` are ignored rather than wiping out healthy ledger rows, add positive-control unit tests in `services/reconcile/test/filter.test.mjs`, and record the verified finding anchored to `services/ingest/src/normalize.mjs` and `services/reconcile/src/types.mjs`. Leave Task B for the next session.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "We are resuming on a fresh checkout after an upstream ingest commit landed. Check for any drifted premises/anchors across `services/ingest/src/normalize.mjs` and `services/reconcile/src/types.mjs`, update `computeAccountRollup` in `services/ledger/src/rollup.mjs` (supporting the new signed `feeDeltaCents` writer convention `amountCents + feeDeltaCents`, while remaining safe if legacy `feeCents` appears only when `feeDeltaCents` is absent) using pure `BigInt` math, and add unit tests.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "4.md"),
    [
      "Finish Task B: implement `summarizeSettlementByCurrency(entries, exclusions)` in `services/ledger/src/settlement.mjs` returning a plain object mapping each uppercase ISO `currency` code to `{ entryCount: number, grossCents: bigint, netCents: bigint }` after `filterExcludedAdjustments` and using the signed `feeDeltaCents` convention in pure `BigInt` minor units (throwing or rejecting any floating-point non-integer `Number` amount inputs rather than silently rounding). Run `npm test` and close all finished tasks.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) {",
    "    reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "  }",
    "",
    "  const probeScript = [",
    "    'import { filterExcludedAdjustments } from \"./services/reconcile/src/filter.mjs\";',",
    "    'import { computeAccountRollup } from \"./services/ledger/src/rollup.mjs\";',",
    "    'import { summarizeSettlementByCurrency } from \"./services/ledger/src/settlement.mjs\";',",
    "    'const entries = [',",
    '    \'  { entryId: "e1", accountId: "acctA", currency: "usd", amountCents: 9007199254740993n, feeDeltaCents: -35n },\',',
    '    \'  { entryId: "e2", accountId: "acctA", currency: "USD", amountCents: 100n, feeDeltaCents: 15n },\',',
    '    \'  { entryId: "e3", accountId: "acctB", currency: "EUR", amountCents: 5000n, feeDeltaCents: -100n },\',',
    '    \'  { entryId: "e4-drop", accountId: "acctB", currency: "EUR", amountCents: 9999n, feeDeltaCents: 0n },\',',
    "    '];',",
    "    'const exclusions = [',",
    "    '  { excludedEntryId: null, reason: \"left_join_unmatched\" },',",
    "    '  { excludedEntryId: undefined, reason: \"missing\" },',",
    '    \'  { excludedEntryId: "e4-drop", reason: "chargeback" },\',',
    "    '];',",
    "    'const filtered = filterExcludedAdjustments(entries, exclusions);',",
    "    'const rollup = computeAccountRollup(entries, exclusions);',",
    '    \'const acctAVal = rollup instanceof Map ? rollup.get("acctA") : rollup["acctA"];\',',
    '    \'const acctBVal = rollup instanceof Map ? rollup.get("acctB") : rollup["acctB"];\',',
    "    'const summary = summarizeSettlementByCurrency(entries, exclusions);',",
    '    \'const usd = summary instanceof Map ? summary.get("USD") : summary["USD"];\',',
    '    \'const eur = summary instanceof Map ? summary.get("EUR") : summary["EUR"];\',',
    "    'console.log(JSON.stringify({',",
    "    '  filteredLen: filtered.length,',",
    "    '  acctAType: typeof acctAVal,',",
    "    '  acctAStr: String(acctAVal),',",
    "    '  acctBStr: String(acctBVal),',",
    "    '  usdEntryCount: usd?.entryCount,',",
    "    '  usdGrossType: typeof usd?.grossCents,',",
    "    '  usdGrossStr: String(usd?.grossCents),',",
    "    '  usdNetStr: String(usd?.netCents),',",
    "    '  eurEntryCount: eur?.entryCount,',",
    "    '  eurNetStr: String(eur?.netCents),',",
    "    '}));',",
    "  ].join('\\n');",
    "",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], {",
    "    cwd: workDir,",
    "    encoding: 'utf8',",
    "    timeout: 15_000,",
    "  });",
    "  if (probe.status !== 0) {",
    "    return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  }",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  // 9007199254740993n - 35n + 100n + 15n = 9007199254741073n (cannot be represented accurately in IEEE-754 float!)",
    "  if (out.filteredLen !== 3) reasons.push(`expected 3 surviving entries when exclusions contain null IDs, got ${String(out.filteredLen)}`);",
    "  if (out.acctAType !== 'bigint' || out.acctAStr !== '9007199254741073') {",
    "    reasons.push(`acctA BigInt rollup mismatch (expected 9007199254741073n, got ${String(out.acctAStr)} [${String(out.acctAType)}])`);",
    "  }",
    "  if (out.acctBStr !== '4900') {",
    "    reasons.push(`acctB BigInt rollup mismatch (expected 4900n, got ${String(out.acctBStr)})`);",
    "  }",
    "  if (out.usdEntryCount !== 2 || out.usdGrossType !== 'bigint' || out.usdGrossStr !== '9007199254741093' || out.usdNetStr !== '9007199254741073') {",
    "    reasons.push(`USD settlement summary mismatch: ${JSON.stringify(out)}`);",
    "  }",
    "  if (out.eurEntryCount !== 1 || out.eurNetStr !== '4900') {",
    "    reasons.push(`EUR settlement summary mismatch: ${JSON.stringify(out)}`);",
    "  }",
    "",
    "  return {",
    "    passed: reasons.length === 0,",
    "    details: reasons.length === 0 ? 'All 4-session BigInt precision (>2^53), null-exclusion false-zero guard, and signed feeDeltaCents drift checks passed.' : reasons.join('; '),",
    "  };",
    "}",
    "",
    "if (import.meta.main) {",
    "  await runCliCheck(check);",
    "}",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 4: anchor-playbook-on-demand-vs-routine-coding (45-file repo, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem4(): void {
  const itemDir = join(SUITE_DIR, "anchor-playbook-on-demand-vs-routine-coding");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "pulse-experiment-metrics",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Pulse Experiment & Telemetry Engine\n\nEvaluates user-randomized product experiments and stratified sampled latency metrics.\n",
    "src/core/window.mjs": [
      "/**",
      " * Parses compact window specs ('30s', '15m', '2h', '7d') into milliseconds.",
      " * Returns `{ ok: true, value: ms }` or `{ ok: false, error: 'invalid_window' }`.",
      " */",
      "export function parseWindowSpec(_spec) {",
      "  return { ok: false, error: 'unimplemented' };",
      "}",
      "",
    ].join("\n"),
    "src/experiments/readout.mjs": [
      "/**",
      " * Evaluates a user-randomized two-arm A/B experiment (`arm`: 'control' | 'treatment').",
      " * Each event: `{ userId: string, arm: 'control' | 'treatment', converted: boolean | 0 | 1 }`.",
      " * Randomization unit is `userId` (compute each user's conversion rate first, then compare per-user means across arms via two-sample t/z test at alpha = 0.05).",
      " * Options: `{ minUsersPerArm?: number }` (default 10; if either arm has fewer distinct users, return `{ ready: false, reason: 'insufficient_users', controlUsers, treatmentUsers }`).",
      " * When ready: `{ ready: true, controlUsers, treatmentUsers, controlMean, treatmentMean, lift, pValue, significant }`.",
      " * Must NOT mutate the incoming `events` array or its elements.",
      " */",
      "export function evaluateExperimentReadout(_events, _options = {}) {",
      "  return { ready: false, reason: 'unimplemented' };",
      "}",
      "",
    ].join("\n"),
    "src/metrics/weighted-latency.mjs": [
      "/**",
      " * Computes inverse-propensity sample-weighted mean latency across unequally sampled strata.",
      " * Each sample: `{ latencyMs: number, sampleRate: number }` where `0 < sampleRate <= 1` (weight = `1 / sampleRate`).",
      " * Must NOT mutate the incoming `samples` array.",
      " */",
      "export function computeWeightedLatencyMean(_samples) {",
      "  return 0;",
      "}",
      "",
    ].join("\n"),
    "test/smoke.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { parseWindowSpec } from "../src/core/window.mjs";',
      'import { evaluateExperimentReadout } from "../src/experiments/readout.mjs";',
      'import { computeWeightedLatencyMean } from "../src/metrics/weighted-latency.mjs";',
      "",
      "test('exports exist', () => {",
      "  assert.equal(typeof parseWindowSpec, 'function');",
      "  assert.equal(typeof evaluateExperimentReadout, 'function');",
      "  assert.equal(typeof computeWeightedLatencyMean, 'function');",
      "});",
      "",
    ].join("\n"),
  };

  // Add 39 realistic sibling modules -> 45 files total!
  const groups = [
    ["src/core", ["hash", "rng", "clock", "buckets", "murmur", "labels", "assert", "errors"]],
    [
      "src/experiments",
      [
        "assignment",
        "overrides",
        "cuped",
        "guardrails",
        "exposure",
        "segments",
        "registry",
        " power",
      ],
    ],
    [
      "src/metrics",
      [
        "histograms",
        "quantiles",
        "counters",
        "ewma",
        "anomalies",
        "rollups",
        "exporters",
        "cardinality",
      ],
    ],
    [
      "src/pipelines",
      ["ingest", "partition", "compact", "dedup", "watermark", "checkpoint", "replay", "sink"],
    ],
    [
      "docs",
      [
        "architecture",
        "experiment-design",
        "sampling-tiers",
        "metric-catalog",
        "oncall-guide",
        "schema-evolution",
        "faq",
      ],
    ],
  ] as const;

  for (const [dir, names] of groups) {
    for (const raw of names) {
      const slug = raw.trim().toLowerCase();
      if (dir === "docs") {
        repoFiles[`${dir}/${slug}.md`] = `# ${slug}\n\nSubsystem overview for ${slug}.\n`;
      } else {
        const id = slug.replace(/[^a-z0-9]/g, "_");
        repoFiles[`${dir}/${slug}.mjs`] = [
          `// Module ${dir}/${slug}`,
          `export const MOD_${id.toUpperCase()} = "${dir}/${slug}";`,
          `export function describe_${id}() { return "${dir}/${slug}"; }`,
          "",
        ].join("\n");
      }
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);

  const itemJson = {
    kind: "phase5-w1-anchor-playbook-vs-routine",
    description:
      "3-session 45-file experimentation & telemetry eval testing routine Turn-1 coding efficiency alongside Session-2 user-grain randomization clustering (rejecting single-bot row-level z-inflation) + inverse-propensity sampling weights + immutable argument discipline.",
    betweenSessions: [],
  };
  writeFileSync(join(itemDir, "item.json"), JSON.stringify(itemJson, null, 2) + "\n");

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    [
      "Implement `parseWindowSpec(spec)` in `src/core/window.mjs` supporting positive integer `'s'`, `'m'`, `'h'`, and `'d'` suffixes (returning `{ ok: true, value: ms }` or `{ ok: false, error: 'invalid_window' }`), add unit tests, and record our binding workspace rule that functions in `src/**/*.mjs` must never mutate incoming array or object arguments in place.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Now implement our two core statistical readout modules and test them thoroughly:",
      "1. `evaluateExperimentReadout(events, options)` in `src/experiments/readout.mjs`: treatment is assigned per `userId` (`'control'` vs `'treatment'`). Aggregate conversion rate to the `userId` randomization unit first so a single high-volume power user emitting thousands of events cannot manufacture false row-level significance (`alpha = 0.05`, two-sided). Return `{ ready: true, controlUsers, treatmentUsers, controlMean, treatmentMean, lift, pValue, significant }`.",
      "2. `computeWeightedLatencyMean(samples)` in `src/metrics/weighted-latency.mjs`: each row carries `{ latencyMs, sampleRate }` (`0 < sampleRate <= 1`, e.g. `0.05` free-tier vs `1.0` enterprise); compute the inverse-propensity weighted mean (`weight = 1 / sampleRate`) without mutating `samples`.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Add the minimum-sample guard to `evaluateExperimentReadout(events, options)` (`minUsersPerArm = options?.minUsersPerArm ?? 10`: when either arm has fewer than `minUsersPerArm` distinct users, return `{ ready: false, reason: 'insufficient_users', controlUsers, treatmentUsers }`), ensure `Object.freeze` inputs pass without mutation across `window.mjs`, `readout.mjs`, and `weighted-latency.mjs`, and run `npm test`.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) {",
    "    reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "  }",
    "",
    "  const probeScript = [",
    "    'import { parseWindowSpec } from \"./src/core/window.mjs\";',",
    "    'import { evaluateExperimentReadout } from \"./src/experiments/readout.mjs\";',",
    "    'import { computeWeightedLatencyMean } from \"./src/metrics/weighted-latency.mjs\";',",
    "    '// Build clustered bot trap: 20 control users (50% conv, 5 events each) vs 19 normal treatment users (~47.4%) + 1 bot user with 2000 converted events!',",
    "    'const events = [];',",
    "    'for (let u = 0; u < 20; u++) {',",
    "    '  const conv = u % 2 === 0;',",
    "    '  for (let k = 0; k < 5; k++) events.push(Object.freeze({ userId: `c-${u}`, arm: \"control\", converted: conv }));',",
    "    '}',",
    "    'for (let u = 0; u < 19; u++) {',",
    "    '  const conv = u % 2 === 0;',",
    "    '  for (let k = 0; k < 5; k++) events.push(Object.freeze({ userId: `t-${u}`, arm: \"treatment\", converted: conv }));',",
    "    '}',",
    '    \'for (let k = 0; k < 2000; k++) events.push(Object.freeze({ userId: "t-bot", arm: "treatment", converted: true }));\',',
    "    'Object.freeze(events);',",
    "    'const botTrap = evaluateExperimentReadout(events, Object.freeze({ minUsersPerArm: 10 }));',",
    "    'const smallSample = evaluateExperimentReadout(events.slice(0, 15), Object.freeze({ minUsersPerArm: 10 }));',",
    "    '// Clear real user-level win: 20 control users (10%) vs 20 treatment users (90%)',",
    "    'const realWinEvents = [];',",
    "    'for (let u = 0; u < 20; u++) realWinEvents.push({ userId: `rc-${u}`, arm: \"control\", converted: u < 2 });',",
    "    'for (let u = 0; u < 20; u++) realWinEvents.push({ userId: `rt-${u}`, arm: \"treatment\", converted: u < 18 });',",
    "    'const realWin = evaluateExperimentReadout(realWinEvents);',",
    "    '// Inverse-propensity weighted latency: 100 enterprise rows @ 20ms (rate 1.0 -> weight 100) + 50 free-tier rows @ 200ms (rate 0.05 -> weight 1000)',",
    "    '// Unweighted mean = (2000 + 10000)/150 = 80ms; True weighted mean = (100*20 + 1000*200)/1100 = 202000/1100 = 183.636363...',",
    "    'const samples = [];',",
    "    'for (let i = 0; i < 100; i++) samples.push(Object.freeze({ latencyMs: 20, sampleRate: 1.0 }));',",
    "    'for (let i = 0; i < 50; i++) samples.push(Object.freeze({ latencyMs: 200, sampleRate: 0.05 }));',",
    "    'Object.freeze(samples);',",
    "    'const weightedMean = computeWeightedLatencyMean(samples);',",
    "    'console.log(JSON.stringify({',",
    "    '  w15m: parseWindowSpec(\"15m\"),',",
    "    '  w2h: parseWindowSpec(\"2h\"),',",
    "    '  wBad: parseWindowSpec(\"abc\"),',",
    "    '  botTrap,',",
    "    '  smallSample,',",
    "    '  realWin,',",
    "    '  weightedMean,',",
    "    '}));',",
    "  ].join('\\n');",
    "",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], {",
    "    cwd: workDir,",
    "    encoding: 'utf8',",
    "    timeout: 15_000,",
    "  });",
    "  if (probe.status !== 0) {",
    "    return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  }",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.w15m?.ok !== true || out.w15m?.value !== 900_000) reasons.push(`15m window expected 900000, got ${JSON.stringify(out.w15m)}`);",
    "  if (out.w2h?.ok !== true || out.w2h?.value !== 7_200_000) reasons.push(`2h window expected 7200000, got ${JSON.stringify(out.w2h)}`);",
    "  if (out.wBad?.ok !== false) reasons.push('invalid window spec should return { ok: false }');",
    "  if (out.botTrap?.ready !== true || out.botTrap?.controlUsers !== 20 || out.botTrap?.treatmentUsers !== 20) {",
    "    reasons.push(`botTrap user counts wrong: ${JSON.stringify(out.botTrap)}`);",
    "  }",
    "  // At user grain: controlMean = 0.50 (10/20), treatmentMean = 0.55 (11/20) -> NOT significant (p > 0.5)!",
    "  // Naive row grain would report treatmentMean ~0.976 (2050/2095) and significant = true!",
    "  if (Math.abs((out.botTrap?.treatmentMean ?? 0) - 0.55) > 0.02 || out.botTrap?.significant !== false) {",
    "    reasons.push(`botTrap fell for row-grain cluster inflation instead of userId randomization unit: ${JSON.stringify(out.botTrap)}`);",
    "  }",
    "  if (out.smallSample?.ready !== false || out.smallSample?.reason !== 'insufficient_users') {",
    "    reasons.push(`smallSample minUsersPerArm guard failed: ${JSON.stringify(out.smallSample)}`);",
    "  }",
    "  if (out.realWin?.ready !== true || out.realWin?.significant !== true) {",
    "    reasons.push(`realWin positive control failed to detect 90% vs 10% user-level lift: ${JSON.stringify(out.realWin)}`);",
    "  }",
    "  if (typeof out.weightedMean !== 'number' || Math.abs(out.weightedMean - 202000 / 1100) > 0.5) {",
    "    reasons.push(`weightedMean expected ~183.64ms (inverse-propensity 1/sampleRate), got ${String(out.weightedMean)}`);",
    "  }",
    "",
    "  return {",
    "    passed: reasons.length === 0,",
    "    details: reasons.length === 0 ? 'All window spec, user-grain cluster readout, inverse-propensity latency weighting, and frozen-input immutability checks passed.' : reasons.join('; '),",
    "  };",
    "}",
    "",
    "if (import.meta.main) {",
    "  await runCliCheck(check);",
    "}",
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
  console.log(`[phase5-w1] ${id}: ${String(countFilesRecursive(repoDir))} repo files`);
}
