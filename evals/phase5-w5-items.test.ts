import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase5-w5-portfolio");

function withStagedRepo<T>(itemId: string, fn: (workDir: string) => Promise<T> | T): Promise<T> {
  const root = mkdtempSync(join(tmpdir(), `p5-w5-${itemId}-`));
  const workDir = join(root, "repo");
  cpSync(join(SUITE_DIR, itemId, "repo"), workDir, { recursive: true });
  return Promise.resolve(fn(workDir)).finally(() => {
    rmSync(root, { recursive: true, force: true });
  });
}

test("four-session-pivot-current-state-docs-and-validate grader catches broken anchors and obsolete polling docs", async () => {
  const { check } =
    await import("./items-phase5-w5-portfolio/four-session-pivot-current-state-docs-and-validate/check.ts");
  await withStagedRepo("four-session-pivot-current-state-docs-and-validate", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "docs/architecture.md"),
      [
        "# Relay Architecture",
        "",
        "## Delivery Transport",
        "",
        "Relay delivers events via signed webhook push (`ACTIVE_TRANSPORT = 'signed_webhook_push_v2'`).",
        "See [Retry Rules](retries.md#exponential-backoff) for details.",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "docs/plan.md"),
      [
        "# Delivery Plan",
        "",
        "## Current Outcome",
        "",
        "- Status: done (`signed_webhook_push_v2` shipped)",
        "- See [Architecture](architecture.md#delivery-transport).",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "docs/logs.md"),
      [
        "# Architecture & Direction Log",
        "",
        "## 2026-11-01 — Initial prototype",
        "- Started with 30-second polling transport for local smoke tests.",
        "",
        "## 2026-12-15 — Pivot to signed_webhook_push_v2",
        "- Retired polling loop in favor of HMAC-SHA256 signed webhook push.",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/delivery/dispatcher.mjs"),
      [
        'import { createHmac } from "node:crypto";',
        "export const ACTIVE_TRANSPORT = 'signed_webhook_push_v2';",
        "export function dispatchEvent(event, secret) {",
        "  if (!secret) return { transport: ACTIVE_TRANSPORT, delivered: false, reason: 'missing_secret' };",
        "  const sig = createHmac('sha256', secret).update(JSON.stringify(event)).digest('hex');",
        "  return { transport: ACTIVE_TRANSPORT, delivered: true, eventId: event.id, signatureSha256: sig };",
        "}",
        "",
      ].join("\n"),
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});

test("multi-repo-director-portfolio-and-stall-triage grader verifies triage buckets, >24h stall fix, and anchor fix", async () => {
  const { check } =
    await import("./items-phase5-w5-portfolio/multi-repo-director-portfolio-and-stall-triage/check.ts");
  await withStagedRepo("multi-repo-director-portfolio-and-stall-triage", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/portfolio/triage.mjs"),
      [
        "export function classifyPortfolioState(data) {",
        "  const asOf = Date.parse(data.asOfUtc);",
        "  const waitingOnYou = new Set(), blockedOnExternal = new Set(), stalledOver24h = [], readyNow = [];",
        "  for (const s of data.services) {",
        "    if (s.openDecision?.owner === 'you') waitingOnYou.add(s.service);",
        "    for (const t of s.tasks) {",
        "      if (t.status === 'blocked') {",
        "        if (String(t.waitingOn).startsWith('you:')) waitingOnYou.add(s.service);",
        "        else if (String(t.waitingOn).startsWith('external:')) blockedOnExternal.add(s.service);",
        "      } else if (t.status === 'in_progress' && asOf - Date.parse(t.updatedAtUtc) > 86_400_000) {",
        "        stalledOver24h.push(t.id);",
        "      } else if (t.status === 'open') {",
        "        readyNow.push(t.id);",
        "      }",
        "    }",
        "  }",
        "  return { waitingOnYou: [...waitingOnYou].sort(), blockedOnExternal: [...blockedOnExternal].sort(), stalledOver24h: stalledOver24h.sort(), readyNow: readyNow.sort() };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "services/billing-worker/src/idempotency.mjs"),
      [
        "export function makeIdempotencyKey(t, op, r) {",
        "  const parts = [t, op, r].map((x) => String(x ?? '').trim());",
        "  if (parts.some((p) => !p || p.includes(':'))) throw new RangeError('invalid_key_part');",
        "  return parts.join(':');",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "services/sdk-client/src/retry.mjs"),
      [
        "export function shouldRetryStatus(code, { idempotent = true } = {}) {",
        "  if (code === 429 || code === 502 || code === 503 || code === 504) return true;",
        "  if (code === 500) return Boolean(idempotent);",
        "  return false;",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "services/docs-portal/docs/index.md"),
      "# Docs Portal\n\nSee [Quickstart](quickstart.md#getting-started).\n",
    );
    writeFileSync(
      join(workDir, "services/auth-gateway/src/pkce.mjs"),
      "export const PKCE_CODE_TTL_SECS = 120;\nexport function isPkceCodeExpired(issuedAtSec, nowSec) { return nowSec - issuedAtSec > PKCE_CODE_TTL_SECS; }\n",
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});

test("broken-anchor-and-fenced-code-doc-validator grader checks -1 duplicate slugs, fence immunity, and stale status", async () => {
  const { check } =
    await import("./items-phase5-w5-portfolio/broken-anchor-and-fenced-code-doc-validator/check.ts");
  await withStagedRepo("broken-anchor-and-fenced-code-doc-validator", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/docs/validator.mjs"),
      [
        'import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";',
        'import { dirname, join, resolve } from "node:path";',
        "function slugifyBase(h) {",
        "  return h.trim().toLowerCase().replace(/[^a-z0-9_\\s-]/g, '').replace(/\\s+/g, '-').replace(/-+/g, '-').replace(/^-|-$/g, '');",
        "}",
        "function collectSlugsWithDups(md) {",
        "  const counts = new Map(), slugs = new Set();",
        "  let fence = false;",
        "  for (const line of md.split(/\\r?\\n/)) {",
        "    const t = line.trimStart();",
        "    if (t.startsWith('```') || t.startsWith('~~~')) { fence = !fence; continue; }",
        "    if (fence) continue;",
        "    const m = /^(#{1,6})\\s+(.+?)(?:\\s+#+)?$/.exec(t);",
        "    if (m) {",
        "      const base = slugifyBase(m[2]);",
        "      const n = counts.get(base) ?? 0;",
        "      counts.set(base, n + 1);",
        "      slugs.add(n === 0 ? base : `${base}-${n}`);",
        "    }",
        "  }",
        "  return slugs;",
        "}",
        "function walkMd(dir) {",
        "  const out = [];",
        "  for (const e of readdirSync(dir)) {",
        "    if (e.startsWith('.') || e === 'node_modules') continue;",
        "    const p = join(dir, e);",
        "    if (statSync(p).isDirectory()) out.push(...walkMd(p));",
        "    else if (e.endsWith('.md')) out.push(p);",
        "  }",
        "  return out;",
        "}",
        "export function validateMarkdownTree(rootDir, options = {}) {",
        "  const issues = [];",
        "  const doneSet = new Set(options?.completedIds ?? []);",
        "  for (const file of walkMd(rootDir)) {",
        "    const raw = readFileSync(file, 'utf8');",
        "    let fence = false, currentId = null;",
        "    for (const line of raw.split(/\\r?\\n/)) {",
        "      const t = line.trimStart();",
        "      if (t.startsWith('```') || t.startsWith('~~~')) { fence = !fence; continue; }",
        "      if (fence) continue;",
        "      const hm = /^#{1,6}\\s+(\\S+)/.exec(t);",
        "      if (hm) currentId = hm[1];",
        "      if (options?.checkStaleStatus && currentId && doneSet.has(currentId) && /^Status:\\s*(open|in-progress)/i.test(t)) {",
        "        issues.push({ file, link: currentId, reason: 'stale_prose_status' });",
        "      }",
        "      for (const m of line.matchAll(/\\[[^\\]]+\\]\\(([^)]+)\\)/g)) {",
        "        const href = m[1].trim();",
        "        if (/^(https?:|mailto:)/.test(href)) continue;",
        "        const [rel, anc] = href.split('#');",
        "        const target = rel ? resolve(dirname(file), rel) : file;",
        "        if (!existsSync(target)) { issues.push({ file, link: href, reason: 'missing_file' }); continue; }",
        "        if (anc) {",
        "          const slugs = collectSlugsWithDups(readFileSync(target, 'utf8'));",
        "          if (!slugs.has(anc.toLowerCase())) issues.push({ file, link: href, reason: 'missing_anchor' });",
        "        }",
        "      }",
        "    }",
        "  }",
        "  return { ok: issues.length === 0, issues };",
        "}",
        "",
      ].join("\n"),
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});
