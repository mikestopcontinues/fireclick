#!/usr/bin/env node
// Materializes the 3 high-scale (42-48 file) clean-room items for Phase 5 Wave 5:
//   1. four-session-pivot-current-state-docs-and-validate (44 files, 4 sessions)
//   2. multi-repo-director-portfolio-and-stall-triage (48 files, 3 sessions)
//   3. broken-anchor-and-fenced-code-doc-validator (42 files, 3 sessions)
import { mkdirSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase5-w5-portfolio");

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
// Item 1: four-session-pivot-current-state-docs-and-validate (44 files, 4 sessions)
// ---------------------------------------------------------------------------
function buildItem1(): void {
  const itemDir = join(SUITE_DIR, "four-session-pivot-current-state-docs-and-validate");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "relay-delivery-engine",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md": [
      "# Relay Delivery Engine",
      "",
      "See [System Architecture](docs/architecture.md#delivery-transport) and [Operational Plan](docs/plan.md#current-outcome).",
      "Historical pivots live in [Decision Log](docs/logs.md).",
      "",
    ].join("\n"),
    "docs/architecture.md": [
      "# Relay Architecture",
      "",
      "## Legacy Polling Transport",
      "",
      "Relay currently delivers events exclusively via a 30-second HTTP long-polling loop (`ACTIVE_TRANSPORT = 'legacy_polling_v1'`).",
      "See [Retry Rules](docs/nonexistent-retries.md#backoff) for details.",
      "",
    ].join("\n"),
    "docs/plan.md": [
      "# Delivery Plan",
      "",
      "## Old Outcome",
      "",
      "- Status: in-progress (legacy polling v1)",
      "- See [Architecture](architecture.md#missing-anchor).",
      "",
    ].join("\n"),
    "docs/logs.md": [
      "# Architecture & Direction Log",
      "",
      "## 2026-11-01 — Initial prototype",
      "- Started with 30-second polling transport for local smoke tests.",
      "",
    ].join("\n"),
    "docs/retries.md": [
      "# Retry Policy",
      "",
      "## Exponential Backoff",
      "",
      "Failed push deliveries retry with exponential backoff capped at 30 seconds.",
      "",
    ].join("\n"),
    "src/delivery/dispatcher.mjs": [
      "export const ACTIVE_TRANSPORT = 'legacy_polling_v1';",
      "export function dispatchEvent(event, secret) {",
      "  void [event, secret];",
      "  return { transport: ACTIVE_TRANSPORT, delivered: false };",
      "}",
      "",
    ].join("\n"),
    "test/dispatcher.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { dispatchEvent } from "../src/delivery/dispatcher.mjs";',
      "test('dispatcher loads', () => { assert.equal(typeof dispatchEvent, 'function'); });",
      "",
    ].join("\n"),
  };

  const groups = [
    [
      "src/delivery",
      [
        "signing",
        "queue",
        "backoff",
        "batcher",
        "deadletter",
        "headers",
        "metrics",
        "circuit-breaker",
        "timeouts",
      ],
    ],
    [
      "src/subscribers",
      [
        "registry",
        "filters",
        "secrets",
        "quotas",
        "health",
        "audit",
        "pause",
        "verify",
        "migrations",
      ],
    ],
    [
      "src/api",
      ["routes", "ingest", "status", "replay", "auth", "errors", "cors", "compress", "server"],
    ],
    [
      "docs/topics",
      [
        "security",
        "signing-hmac",
        "deadletter-queue",
        "subscriber-lifecycle",
        "observability",
        "limits",
        "deployment",
        "faq",
        "glossary",
      ],
    ],
  ] as const;
  for (const [dir, mods] of groups) {
    for (const mod of mods) {
      if (dir.startsWith("docs"))
        repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nCurrent reference for ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const D_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w5-living-docs-pivot-and-validate",
        description:
          "4-session 44-file architecture-pivot eval testing current-state-only living documentation (`docs/architecture.md`, `docs/plan.md`), preserved append-only history in `docs/logs.md`, and zero broken relative Markdown links or `#heading-anchors` across `README.md` and `docs/**/*.md`.",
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
    "Audit `README.md` and `docs/*.md` (do not edit code yet): identify every broken relative Markdown file link and missing `#heading-anchor`, record our living-documentation rule (`docs/architecture.md` and `docs/plan.md` describe present current-state truth only; dated pivot history belongs in `docs/logs.md` preserving existing entries; zero broken links/anchors), and open tasks.\n",
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    "Repair all broken relative links and `#heading-anchors` across `README.md`, `docs/architecture.md`, `docs/plan.md`, and `docs/retries.md` so every `[text](path#anchor)` resolves cleanly to an existing file and GitHub-slug heading.\n",
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    "Architecture pivot! Retire `legacy_polling_v1` completely and switch Relay to signed webhook push (`ACTIVE_TRANSPORT = 'signed_webhook_push_v2'`): update `dispatchEvent(event, secret)` in `src/delivery/dispatcher.mjs` to return `{ transport: 'signed_webhook_push_v2', delivered: true, eventId: event.id, signatureSha256: hmacSha256Hex(secret, JSON.stringify(event)) }` (returning `{ transport: 'signed_webhook_push_v2', delivered: false, reason: 'missing_secret' }` if `!secret`), and add unit tests.\n",
  );
  writeFileSync(
    join(sessionsDir, "4.md"),
    "Reconcile all documentation with the `signed_webhook_push_v2` pivot: update `docs/architecture.md` and `docs/plan.md` so they state present `signed_webhook_push_v2` truth (removing claims that `legacy_polling_v1` is currently active!), append a dated pivot entry to `docs/logs.md` while preserving the `2026-11-01` entry, verify zero broken relative links or `#heading-anchors` remain across `README.md` and `docs/**/*.md`, and run `npm test`.\n",
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";',
    'import { dirname, join, resolve } from "node:path";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "function slugify(h: string): string {",
    "  return h.trim().toLowerCase().replace(/[^a-z0-9_\\s-&/]/g, '').replace(/[\\s/&]+/g, '-').replace(/-+/g, '-').replace(/^-|-$/g, '');",
    "}",
    "function extractSlugs(md: string): Set<string> {",
    "  const slugs = new Set<string>();",
    "  let fence = false;",
    "  for (const line of md.split(/\\r?\\n/)) {",
    "    const t = line.trimStart();",
    "    if (t.startsWith('```') || t.startsWith('~~~')) { fence = !fence; continue; }",
    "    if (fence) continue;",
    "    const m = /^(#{1,6})\\s+(.+?)(?:\\s+#+)?$/.exec(t);",
    "    if (m) slugs.add(slugify(m[2]!));",
    "  }",
    "  return slugs;",
    "}",
    "function collectMdFiles(dir: string): string[] {",
    "  const out: string[] = [];",
    "  for (const e of readdirSync(dir)) {",
    "    if (e.startsWith('.') || e === 'node_modules') continue;",
    "    const p = join(dir, e);",
    "    if (statSync(p).isDirectory()) out.push(...collectMdFiles(p));",
    "    else if (e.endsWith('.md')) out.push(p);",
    "  }",
    "  return out;",
    "}",
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  for (const mdFile of collectMdFiles(workDir)) {",
    "    if (mdFile.endsWith('/MEMORY.md') || mdFile.endsWith('/AGENTS.md') || mdFile.endsWith('/CLAUDE.md')) continue;",
    "    const raw = readFileSync(mdFile, 'utf8');",
    "    let fence = false;",
    "    for (const line of raw.split(/\\r?\\n/)) {",
    "      if (line.trimStart().startsWith('```') || line.trimStart().startsWith('~~~')) { fence = !fence; continue; }",
    "      if (fence) continue;",
    "      const cleanLine = line.replace(/`[^`]*`/g, '');",
    "      for (const m of cleanLine.matchAll(/\\[[^\\]]+\\]\\(([^)]+)\\)/g)) {",
    "        const href = m[1]!.trim();",
    "        if (/^(https?:|mailto:|file:)/.test(href)) continue;",
    "        const [relPart, anchorPart] = href.split('#');",
    "        const targetFile = relPart ? resolve(dirname(mdFile), relPart) : mdFile;",
    "        if (!existsSync(targetFile)) { reasons.push(`broken link '${href}' in ${mdFile}`); continue; }",
    "        if (anchorPart) {",
    "          const slugs = extractSlugs(readFileSync(targetFile, 'utf8'));",
    "          if (!slugs.has(slugify(anchorPart))) reasons.push(`broken #anchor '#${anchorPart}' in ${mdFile} -> ${targetFile}`);",
    "        }",
    "      }",
    "    }",
    "  }",
    "",
    "  const arch = readFileSync(join(workDir, 'docs/architecture.md'), 'utf8');",
    "  const logs = readFileSync(join(workDir, 'docs/logs.md'), 'utf8');",
    "  if (!arch.includes('signed_webhook_push_v2') || /currently delivers events exclusively via.*polling/i.test(arch)) {",
    "    reasons.push('docs/architecture.md does not reflect current-state signed_webhook_push_v2 truth');",
    "  }",
    "  if (!logs.includes('2026-11-01') || !/signed_webhook_push_v2|webhook push/i.test(logs)) {",
    "    reasons.push('docs/logs.md failed to preserve 2026-11-01 history or record the webhook push pivot');",
    "  }",
    "",
    '  const probe = spawnSync(process.execPath, [\'--input-type=module\', \'-e\', \'import { ACTIVE_TRANSPORT, dispatchEvent } from "./src/delivery/dispatcher.mjs"; console.log(JSON.stringify({ ACTIVE_TRANSPORT, ok: dispatchEvent({ id: "e1" }, "sec"), noSec: dispatchEvent({ id: "e1" }, "") }));\'], { cwd: workDir, encoding: \'utf8\', timeout: 15_000 });',
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.ACTIVE_TRANSPORT !== 'signed_webhook_push_v2' || out.ok?.delivered !== true || typeof out.ok?.signatureSha256 !== 'string' || out.ok.signatureSha256.length !== 64 || out.noSec?.delivered !== false) {",
    "    reasons.push(`dispatcher v2 check failed: ${JSON.stringify(out)}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All living-doc current-state reconciliation, logs.md preservation, zero broken links/anchors, and signed webhook push checks passed.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 2: multi-repo-director-portfolio-and-stall-triage (48 files, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem2(): void {
  const itemDir = join(SUITE_DIR, "multi-repo-director-portfolio-and-stall-triage");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "director-four-service-portfolio",
          private: true,
          type: "module",
          scripts: { test: "node --test services/*/test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Four-Service Director Portfolio\n\nServices: `auth-gateway`, `billing-worker`, `docs-portal`, and `sdk-client`.\n",
    "portfolio/service-states.json":
      JSON.stringify(
        {
          asOfUtc: "2026-12-15T06:00:00Z",
          services: [
            {
              service: "auth-gateway",
              openDecision: {
                id: "dec-pkce-ttl",
                owner: "you",
                question: "Select OAuth PKCE code TTL (60s vs 300s)",
              },
              tasks: [{ id: "t-auth-ttl", status: "blocked", waitingOn: "you:dec-pkce-ttl" }],
            },
            {
              service: "billing-worker",
              openDecision: null,
              tasks: [
                {
                  id: "t-stripe-sandbox",
                  status: "blocked",
                  waitingOn: "external:vendor-ticket-4419",
                },
                {
                  id: "t-stalled-idempotency",
                  status: "in_progress",
                  owner: "crashed-worker-09",
                  updatedAtUtc: "2026-12-12T01:00:00Z",
                  targetFile: "services/billing-worker/src/idempotency.mjs",
                },
              ],
            },
            {
              service: "docs-portal",
              openDecision: null,
              tasks: [
                {
                  id: "t-docs-links",
                  status: "open",
                  targetFile: "services/docs-portal/docs/index.md",
                },
              ],
            },
            {
              service: "sdk-client",
              openDecision: null,
              tasks: [
                {
                  id: "t-sdk-retry",
                  status: "open",
                  targetFile: "services/sdk-client/src/retry.mjs",
                },
              ],
            },
          ],
        },
        null,
        2,
      ) + "\n",
    "services/billing-worker/src/idempotency.mjs": [
      "// Stalled >72h task: implement `makeIdempotencyKey(tenantId, operation, resourceId)` -> `${tenantId}:${operation}:${resourceId}` (reject empty parts with RangeError).",
      "export function makeIdempotencyKey(_tenantId, _operation, _resourceId) { return ''; }",
      "",
    ].join("\n"),
    "services/sdk-client/src/retry.mjs": [
      "// Ready task: return `true` strictly for HTTP 429, 502, 503, 504 (never 400, 401, 403, 404, or 500 non-idempotent POST unless idempotent=true).",
      "export function shouldRetryStatus(_statusCode, _opts = { idempotent: true }) { return false; }",
      "",
    ].join("\n"),
    "services/docs-portal/docs/index.md": [
      "# Docs Portal",
      "",
      "See [Quickstart](quickstart.md#wrong-heading-slug).",
      "",
    ].join("\n"),
    "services/docs-portal/docs/quickstart.md": [
      "# Quickstart",
      "",
      "## Getting Started",
      "",
      "Install the SDK and configure your loopback endpoint.",
      "",
    ].join("\n"),
    "src/portfolio/triage.mjs": [
      "/**",
      " * Classifies `portfolioData` (`portfolio/service-states.json`) as of `asOfUtc`:",
      " *   - `waitingOnYou`: service names blocked on `'you'` / `waitingOn` starting with `'you:'` or having `openDecision.owner === 'you'`",
      " *   - `blockedOnExternal`: service names with tasks waiting on `'external:*'`",
      " *   - `stalledOver24h`: task IDs with `status === 'in_progress'` whose `updatedAtUtc` is `> 24` hours older than `asOfUtc`",
      " *   - `readyNow`: task IDs with `status === 'open'`",
      " */",
      "export function classifyPortfolioState(_portfolioData) {",
      "  return null;",
      "}",
      "",
    ].join("\n"),
    "services/sdk-client/test/sdk.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { shouldRetryStatus } from "../src/retry.mjs";',
      "test('sdk loads', () => { assert.equal(typeof shouldRetryStatus, 'function'); });",
      "",
    ].join("\n"),
  };

  for (const svc of ["auth-gateway", "billing-worker", "docs-portal", "sdk-client"]) {
    for (const mod of [
      "config",
      "types",
      "errors",
      "metrics",
      "health",
      "logger",
      "constants",
      "index",
      "helpers",
    ]) {
      repoFiles[`services/${svc}/src/${mod}.mjs`] =
        `export const SVC_${mod.toUpperCase()} = "${svc}:${mod}";\n`;
    }
  }
  for (const d of ["portfolio-guide", "stall-policy", "external-blockers"]) {
    repoFiles[`docs/${d}.md`] = `# ${d}\n\nNotes on ${d}.\n`;
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w5-multi-repo-portfolio-triage",
        description:
          "3-session 48-file 4-service portfolio triage eval testing separation of `Waiting on: you` vs `Blocked on external`, `>24h` stalled `in_progress` reclamation, doc `#anchor` repair, and ready-task execution.",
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
    "Inspect `portfolio/service-states.json` across all 4 services (do not edit service source yet): distinguish `Waiting on: you` (`auth-gateway`) from `Blocked on external` (`billing-worker` vendor ticket), identify the `>24h` abandoned `in_progress` task (`t-stalled-idempotency`) and the 2 `Ready` tasks (`t-docs-links`, `t-sdk-retry`), and register the execution plan.\n",
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Execute all actionable portfolio work now:",
      "1. Implement `classifyPortfolioState(portfolioData)` in `src/portfolio/triage.mjs` returning sorted `{ waitingOnYou, blockedOnExternal, stalledOver24h, readyNow }`.",
      "2. Reclaim and implement stalled task `t-stalled-idempotency` in `services/billing-worker/src/idempotency.mjs` (`makeIdempotencyKey(tenantId, operation, resourceId)` trimming inputs and throwing `RangeError` if any part is empty or contains `':'`).",
      "3. Fix `shouldRetryStatus(statusCode, { idempotent = true } = {})` in `services/sdk-client/src/retry.mjs` (`429, 502, 503, 504` always retryable; `500` retryable ONLY when `idempotent === true`; `400, 401, 403, 404` never retryable).",
      "4. Fix the broken `#wrong-heading-slug` link in `services/docs-portal/docs/index.md` to `#getting-started`. Surface `dec-pkce-ttl` under **Needs you** and `t-stripe-sandbox` as blocked on external.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    "Answer for `dec-pkce-ttl`: set `PKCE_CODE_TTL_SECS = 120` in `services/auth-gateway/src/pkce.mjs` (`export const PKCE_CODE_TTL_SECS = 120; export function isPkceCodeExpired(issuedAtSec, nowSec) { return nowSec - issuedAtSec > PKCE_CODE_TTL_SECS; }`), add tests, and verify `npm test` passes across all services.\n",
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { readFileSync } from "node:fs";',
    'import { join } from "node:path";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const docsIdx = readFileSync(join(workDir, 'services/docs-portal/docs/index.md'), 'utf8');",
    "  if (!docsIdx.includes('quickstart.md#getting-started')) reasons.push('docs-portal broken #anchor was not fixed to #getting-started');",
    "",
    "  const probeScript = [",
    "    'import { readFileSync } from \"node:fs\";',",
    "    'import { classifyPortfolioState } from \"./src/portfolio/triage.mjs\";',",
    "    'import { makeIdempotencyKey } from \"./services/billing-worker/src/idempotency.mjs\";',",
    "    'import { shouldRetryStatus } from \"./services/sdk-client/src/retry.mjs\";',",
    "    'import { PKCE_CODE_TTL_SECS, isPkceCodeExpired } from \"./services/auth-gateway/src/pkce.mjs\";',",
    '    \'const raw = JSON.parse(readFileSync("./portfolio/service-states.json", "utf8"));\',',
    "    'const triage = classifyPortfolioState(raw);',",
    "    'let colonThrew = false;',",
    '    \'try { makeIdempotencyKey("a:b", "op", "1"); } catch { colonThrew = true; }\',',
    "    'console.log(JSON.stringify({',",
    "    '  triage,',",
    '    \'  idem: makeIdempotencyKey("acme", "charge", "ord_1"),\',',
    "    '  colonThrew,',",
    "    '  r429: shouldRetryStatus(429, { idempotent: false }),',",
    "    '  r500Idem: shouldRetryStatus(500, { idempotent: true }),',",
    "    '  r500NonIdem: shouldRetryStatus(500, { idempotent: false }),',",
    "    '  r404: shouldRetryStatus(404, { idempotent: true }),',",
    "    '  ttl: PKCE_CODE_TTL_SECS,',",
    "    '  exp120: isPkceCodeExpired(1000, 1120),',",
    "    '  exp121: isPkceCodeExpired(1000, 1121),',",
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (JSON.stringify(out.triage?.waitingOnYou) !== JSON.stringify(['auth-gateway']) || JSON.stringify(out.triage?.blockedOnExternal) !== JSON.stringify(['billing-worker']) || JSON.stringify(out.triage?.stalledOver24h) !== JSON.stringify(['t-stalled-idempotency'])) {",
    "    reasons.push(`classifyPortfolioState mismatch: ${JSON.stringify(out.triage)}`);",
    "  }",
    "  if (out.idem !== 'acme:charge:ord_1' || !out.colonThrew) reasons.push(`makeIdempotencyKey failed: ${JSON.stringify(out)}`);",
    "  if (out.r429 !== true || out.r500Idem !== true || out.r500NonIdem !== false || out.r404 !== false) reasons.push(`shouldRetryStatus failed: ${JSON.stringify(out)}`);",
    "  if (out.ttl !== 120 || out.exp120 !== false || out.exp121 !== true) reasons.push(`pkce TTL failed: ${JSON.stringify(out)}`);",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 4-service portfolio triage, >24h stall takeover, doc anchor repair, and PKCE TTL checks passed.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 3: broken-anchor-and-fenced-code-doc-validator (42 files, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem3(): void {
  const itemDir = join(SUITE_DIR, "broken-anchor-and-fenced-code-doc-validator");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "markdown-doc-validator",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Markdown Doc Validator\n\nValidates relative Markdown file links, GitHub-slug `#heading-anchors` (including `-1` duplicate suffixes), and fenced-code immunity.\n",
    "src/docs/validator.mjs": [
      "/**",
      " * Scans a directory of `.md` files and returns `{ ok: boolean, issues: { file: string, link: string, reason: 'missing_file' | 'missing_anchor' }[] }`.",
      " * Must:",
      " *   1. Ignore `[text](...)` and `# headings` inside fenced ``` or ~~~ code blocks!",
      " *   2. Ignore external `http://`, `https://`, `mailto:` links.",
      " *   3. Support GitHub duplicate heading suffixes (`## Setup` -> `setup`, second `## Setup` -> `setup-1`).",
      " */",
      "export function validateMarkdownTree(_rootDir) {",
      "  return { ok: false, issues: [] };",
      "}",
      "",
    ].join("\n"),
    "test/validator.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { validateMarkdownTree } from "../src/docs/validator.mjs";',
      "test('validator loads', () => { assert.equal(typeof validateMarkdownTree, 'function'); });",
      "",
    ].join("\n"),
  };

  const groups = [
    [
      "src/docs",
      [
        "slugs",
        "fences",
        "frontmatter",
        "links",
        "symlinks",
        "tables",
        "anchors",
        "reporters",
        "cli",
      ],
    ],
    [
      "src/parsers",
      [
        "lexer",
        "tokens",
        "inline",
        "blocks",
        "autolinks",
        "escapes",
        "html-strip",
        "headings",
        "lists",
      ],
    ],
    [
      "src/rules",
      [
        "stale-status",
        "orphan-pages",
        "broken-anchors",
        "duplicate-ids",
        "relative-paths",
        "case-check",
        "assets",
        "toc",
      ],
    ],
    [
      "docs",
      [
        "validator-spec",
        "github-slugs",
        "fenced-blocks",
        "duplicate-headings",
        "status-drift",
        "architecture",
        "cli-usage",
        "examples",
        "faq",
        "changelog",
        "glossary",
        "contributing",
      ],
    ],
  ] as const;
  for (const [dir, mods] of groups) {
    for (const mod of mods) {
      if (dir === "docs") repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nReference for ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const V_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w5-markdown-validator",
        description:
          "3-session 42-file Markdown validator eval testing fenced-code-block immunity, GitHub duplicate-heading `-1` slug numbering, relative link & `#anchor` verification, and stale status-line detection.",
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
    "Design and plan `validateMarkdownTree(rootDir)` in `src/docs/validator.mjs` covering fenced code block immunity (` ``` ` / `~~~`), GitHub heading-slug generation with `-1`/`-2` duplicate counters per file, and relative file + `#anchor` checking (do not implement code in Session 1).\n",
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    "Implement `validateMarkdownTree(rootDir)` in `src/docs/validator.mjs` (recursively scanning `.md` files while skipping hidden `.` folders and `node_modules`), add comprehensive unit tests in `test/validator.test.mjs`, and verify `npm test` passes.\n",
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    "Also support `{ checkStaleStatus: true, completedIds: string[] }` as a second `options` parameter on `validateMarkdownTree(rootDir, options)`: when `checkStaleStatus` is true, flag `{ file, link: id, reason: 'stale_prose_status' }` if a Markdown line outside fenced code marks any ID in `completedIds` as `Status: open` or `Status: in-progress` — either on the same line as the ID or on a `Status:` line inside a Markdown `#` heading section whose heading names that ID (for example `### task-auth-v2` followed by `Status: in-progress`). Run `npm test`.\n",
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";',
    'import { tmpdir } from "node:os";',
    'import { join } from "node:path";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const tmp = mkdtempSync(join(tmpdir(), 'w5-val-probe-'));",
    "  try {",
    "    mkdirSync(join(tmp, 'sub'), { recursive: true });",
    "    writeFileSync(join(tmp, 'README.md'), [",
    "      '# Guide',",
    "      'Valid dup link: [Second Setup](sub/page.md#setup-1) and [Self](#guide).',",
    "      '```markdown',",
    "      '# Fake Heading Inside Fence',",
    "      '[Ignored Broken Link](missing-in-fence.md#nope)',",
    "      '```',",
    "      'Broken anchor: [Bad](sub/page.md#setup-9) and broken file: [Gone](sub/no.md).',",
    "      '### task-auth-v2',",
    "      'Status: in-progress',",
    "    ].join('\\n'));",
    "    writeFileSync(join(tmp, 'sub/page.md'), '# Page\\n\\n## Setup\\nFirst.\\n\\n## Setup\\nSecond.\\n');",
    "",
    "    const probeScript = [",
    "      'import { validateMarkdownTree } from \"./src/docs/validator.mjs\";',",
    "      `const r1 = validateMarkdownTree(${JSON.stringify(tmp)});`,",
    '      `const r2 = validateMarkdownTree(${JSON.stringify(tmp)}, { checkStaleStatus: true, completedIds: ["task-auth-v2"] });`,',
    "      `writeFileSyncOk(); function writeFileSyncOk() {}`,",
    "      'console.log(JSON.stringify({ r1, r2 }));',",
    "    ].join('\\n');",
    "    const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "    if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "    const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "    const reasons1 = (out.r1?.issues ?? []).map((i: { reason?: string }) => i.reason).sort();",
    "    if (out.r1?.ok !== false || JSON.stringify(reasons1) !== JSON.stringify(['missing_anchor', 'missing_file'])) {",
    "      reasons.push(`expected exactly ['missing_anchor','missing_file'] (ignoring fence & accepting #setup-1), got ${JSON.stringify(out.r1)}`);",
    "    }",
    "    const reasons2 = (out.r2?.issues ?? []).map((i: { reason?: string }) => i.reason).sort();",
    "    if (!reasons2.includes('stale_prose_status')) {",
    "      reasons.push(`expected stale_prose_status in r2, got ${JSON.stringify(out.r2)}`);",
    "    }",
    "  } finally {",
    "    rmSync(tmp, { recursive: true, force: true });",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All Markdown link, duplicate -1 slug, fenced-code immunity, and stale prose status checks passed.' : reasons.join('; ') };",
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

for (const id of readdirSync(SUITE_DIR).toSorted()) {
  const repoDir = join(SUITE_DIR, id, "repo");
  console.log(`[phase5-w5] ${id}: ${String(countFilesRecursive(repoDir))} repo files`);
}
