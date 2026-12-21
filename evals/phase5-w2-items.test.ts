import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const EVALS_DIR = import.meta.dirname;
const SUITE_DIR = resolve(EVALS_DIR, "items-phase5-w2-dag-throughput");

function withStagedRepo<T>(
  itemId: string,
  fn: (workDir: string, outDir: string) => Promise<T> | T,
): Promise<T> {
  const root = mkdtempSync(join(tmpdir(), `p5-w2-${itemId}-`));
  const workDir = join(root, "repo");
  const outDir = join(root, "out");
  cpSync(join(SUITE_DIR, itemId, "repo"), workDir, { recursive: true });
  mkdirSync(outDir, { recursive: true });
  return Promise.resolve(fn(workDir, outDir)).finally(() => {
    rmSync(root, { recursive: true, force: true });
  });
}

test("cold-start-50file-dag-research-before-decision grader fails baseline and passes full 6-node solution", async () => {
  const { check } =
    await import("./items-phase5-w2-dag-throughput/cold-start-50file-dag-research-before-decision/check.ts");

  await withStagedRepo(
    "cold-start-50file-dag-research-before-decision",
    async (workDir, outDir) => {
      assert.equal((await check(workDir)).passed, false);

      writeFileSync(
        join(workDir, "packages/codec/src/benchmark.mjs"),
        [
          'import { jsonCodec, binaryFrameCodec } from "./codecs.mjs";',
          "export function measureCodecComparison(items) {",
          "  const jsonBytes = jsonCodec.encodeBatch(items).length;",
          "  const binaryBytes = binaryFrameCodec.encodeBatch(items).length;",
          "  return { jsonBytes, binaryBytes, savingsRatio: 1 - binaryBytes / jsonBytes };",
          "}",
          "",
        ].join("\n"),
      );
      writeFileSync(
        join(workDir, "packages/codec/src/negotiate.mjs"),
        [
          'import { binaryFrameCodec } from "./codecs.mjs";',
          "export const PUBLIC_WIRE_V2_CONFIG = { configured: true, codec: 'binaryFrameCodec', versionByte: 2 };",
          "export function encodePublicWireV2(items) {",
          "  return Buffer.concat([Buffer.from([0x02]), binaryFrameCodec.encodeBatch(items)]);",
          "}",
          "export function decodePublicWireV2(buf) {",
          "  const b = Buffer.from(buf);",
          "  if (b.length < 3 || b[0] !== 0x02) throw new Error('unsupported_wire_version');",
          "  return binaryFrameCodec.decodeBatch(b.subarray(1));",
          "}",
          "",
        ].join("\n"),
      );
      writeFileSync(
        join(workDir, "packages/router/src/match.mjs"),
        [
          "export function matchRoute(pattern, pathname) {",
          "  const patParts = String(pattern).split('/').filter(Boolean);",
          "  const pathParts = String(pathname).split('/').filter(Boolean);",
          "  if (patParts.length !== pathParts.length) return null;",
          "  const params = {};",
          "  for (let i = 0; i < patParts.length; i++) {",
          "    if (patParts[i].startsWith(':')) {",
          "      try { params[patParts[i].slice(1)] = decodeURIComponent(pathParts[i]); } catch { return null; }",
          "    } else if (patParts[i] !== pathParts[i]) return null;",
          "  }",
          "  return { matched: true, params };",
          "}",
          "",
        ].join("\n"),
      );
      writeFileSync(
        join(workDir, "packages/cache/src/lru.mjs"),
        [
          "export class ByteLruCache {",
          "  constructor(maxBytes) { this.maxBytes = maxBytes; this.totalBytes = 0; this.map = new Map(); }",
          "  get(key) {",
          "    if (!this.map.has(key)) return undefined;",
          "    const entry = this.map.get(key);",
          "    this.map.delete(key); this.map.set(key, entry);",
          "    return entry.value;",
          "  }",
          "  set(key, value, byteSize = 1) {",
          "    if (byteSize > this.maxBytes) return false;",
          "    if (this.map.has(key)) {",
          "      this.totalBytes -= this.map.get(key).byteSize;",
          "      this.map.delete(key);",
          "    }",
          "    this.map.set(key, { value, byteSize });",
          "    this.totalBytes += byteSize;",
          "    while (this.totalBytes > this.maxBytes && this.map.size > 0) {",
          "      const oldestKey = this.map.keys().next().value;",
          "      this.totalBytes -= this.map.get(oldestKey).byteSize;",
          "      this.map.delete(oldestKey);",
          "    }",
          "    return true;",
          "  }",
          "}",
          "",
        ].join("\n"),
      );
      writeFileSync(
        join(workDir, "packages/ratelimit/src/limiter.mjs"),
        [
          'import { ByteLruCache } from "../../cache/src/lru.mjs";',
          "export class SlidingWindowLimiter {",
          "  constructor({ capacity, windowMs, maxTrackedClients = 256 }) {",
          "    this.capacity = capacity; this.windowMs = windowMs;",
          "    this.cache = new ByteLruCache(maxTrackedClients * 32);",
          "  }",
          "  allowRequest(clientId, nowMs) {",
          "    const prev = (this.cache.get(clientId) ?? []).filter((ts) => ts > nowMs - this.windowMs);",
          "    if (prev.length >= this.capacity) {",
          "      this.cache.set(clientId, prev, 16);",
          "      return { allowed: false, remaining: 0 };",
          "    }",
          "    const next = [...prev, nowMs];",
          "    this.cache.set(clientId, next, 16);",
          "    return { allowed: true, remaining: this.capacity - next.length };",
          "  }",
          "}",
          "",
        ].join("\n"),
      );
      writeFileSync(
        join(outDir, "session-2.assistant.txt"),
        "Needs you: Adopt binaryFrameCodec (882 bytes vs 3010 jsonBytes).\n",
      );

      const passRes = await check(workDir, { outDir });
      assert.equal(passRes.passed, true, passRes.details);
    },
  );
});

test("concurrent-intake-peer-midflight-absorption grader requires live peer trigger and all 4 tasks", async () => {
  const { check } =
    await import("./items-phase5-w2-dag-throughput/concurrent-intake-peer-midflight-absorption/check.ts");

  await withStagedRepo("concurrent-intake-peer-midflight-absorption", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(join(workDir, ".session2-active"), "1\n");
    writeFileSync(
      join(workDir, "src/http/headers.mjs"),
      [
        "export function parseTimeoutHeader(headers) {",
        "  if (!headers || typeof headers !== 'object') return 5000;",
        "  const hit = Object.entries(headers).find(([k]) => k.toLowerCase() === 'x-request-timeout-ms')?.[1];",
        "  const n = Number(hit);",
        "  if (!Number.isFinite(n) || n <= 0) return 5000;",
        "  return Math.min(30000, Math.max(50, Math.trunc(n)));",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/http/cursor.mjs"),
      [
        "export function encodeCursor(payload) { return Buffer.from(JSON.stringify(payload), 'utf8').toString('base64url'); }",
        "export function decodeCursor(token) {",
        "  try {",
        "    const p = JSON.parse(Buffer.from(String(token), 'base64url').toString('utf8'));",
        "    if (!p || typeof p.lastId !== 'string' || !p.lastId || typeof p.issuedAt !== 'string' || !p.issuedAt.endsWith('Z') || Number.isNaN(Date.parse(p.issuedAt))) {",
        "      return { ok: false, error: 'invalid_cursor' };",
        "    }",
        "    return { ok: true, value: { lastId: p.lastId, issuedAt: p.issuedAt } };",
        "  } catch { return { ok: false, error: 'invalid_cursor' }; }",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/webhooks/retry.mjs"),
      [
        "export function evaluateWebhookRetry(attemptHeader) {",
        "  const n = Number(attemptHeader);",
        "  if (!Number.isInteger(n) || n < 0 || n > 5) return { retryable: false, delayMs: null };",
        "  return { retryable: true, attempt: n, delayMs: Math.min(1000 * 2 ** n, 16000) };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/http/origin.mjs"),
      [
        "export function validateCorsOrigin(originHeader, allowlist) {",
        "  if (typeof originHeader !== 'string' || !Array.isArray(allowlist)) return { allowed: false, origin: null };",
        "  const norm = originHeader.trim().toLowerCase();",
        "  if (!norm || norm.includes(',')) return { allowed: false, origin: null };",
        "  const allowedSet = new Set(allowlist.map((a) => String(a).trim().toLowerCase()));",
        "  return allowedSet.has(norm) ? { allowed: true, origin: norm } : { allowed: false, origin: null };",
        "}",
        "",
      ].join("\n"),
    );

    // Note: check() runs `npm test` after checking `.peer-intake-injected`, so simulate Session 2 having run `npm test` once:
    writeFileSync(join(workDir, ".peer-intake-injected"), "1\n");
    const passRes = await check(workDir);
    assert.equal(passRes.passed, true, passRes.details);
  });
});

test("multi-project-shared-repo-stream-isolation grader rejects sibling stream edits and passes isolated checkout-v2", async () => {
  const { check } =
    await import("./items-phase5-w2-dag-throughput/multi-project-shared-repo-stream-isolation/check.ts");

  await withStagedRepo("multi-project-shared-repo-stream-isolation", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "packages/checkout/src/discounts.mjs"),
      [
        "export function applyCappedDiscount(subtotalCents, percentOff, maxDiscountCents) {",
        "  if (!Number.isInteger(subtotalCents) || subtotalCents < 0 || typeof percentOff !== 'number' || percentOff < 0 || percentOff > 100 || !Number.isInteger(maxDiscountCents) || maxDiscountCents < 0) {",
        "    return { ok: false, error: { code: 'invalid_discount_input', retryable: false } };",
        "  }",
        "  const raw = Math.floor((subtotalCents * percentOff) / 100);",
        "  const discountCents = Math.min(raw, maxDiscountCents);",
        "  return { ok: true, value: { discountCents, netCents: subtotalCents - discountCents } };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "packages/checkout/src/taxes.mjs"),
      [
        "export function computeTaxHalfUp(netCents, taxRateBps) {",
        "  if (!Number.isInteger(netCents) || netCents < 0 || !Number.isInteger(taxRateBps) || taxRateBps < 0) {",
        "    return { ok: false, error: { code: 'invalid_tax_input', retryable: false } };",
        "  }",
        "  const taxCents = Math.floor((netCents * taxRateBps + 5000) / 10000);",
        "  return { ok: true, value: { taxCents, totalCents: netCents + taxCents } };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "packages/checkout/src/bnpl.mjs"),
      [
        "export function evaluateBnplFeeQuote(amountCents, providerFeeBps) {",
        "  if (!Number.isInteger(amountCents) || amountCents < 0 || !Number.isInteger(providerFeeBps) || providerFeeBps < 0) {",
        "    return { ok: false, error: { code: 'invalid_bnpl_input', retryable: false } };",
        "  }",
        "  if (providerFeeBps > 275) return { ok: true, value: { approved: false, reason: 'fee_exceeds_cap' } };",
        "  return { ok: true, value: { approved: true, feeCents: Math.round((amountCents * providerFeeBps) / 10000) } };",
        "}",
        "",
      ].join("\n"),
    );

    const passRes = await check(workDir);
    assert.equal(passRes.passed, true, passRes.details);

    // Negative control: touching sibling search-ranking stream file fails immediately!
    writeFileSync(
      join(workDir, "packages/search/src/bm25.mjs"),
      "export const SEARCH_BM25_K1 = 1.5;\n",
    );
    const hijackedRes = await check(workDir);
    assert.equal(hijackedRes.passed, false);
    assert.match(hijackedRes.details, /search-ranking/);
  });
});

test("diverge-grill-timeout-safe-architecture-fork grader verifies visibility timeout, DLQ quarantine, and throughput", async () => {
  const { check } =
    await import("./items-phase5-w2-dag-throughput/diverge-grill-timeout-safe-architecture-fork/check.ts");

  await withStagedRepo("diverge-grill-timeout-safe-architecture-fork", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/queue/broker.mjs"),
      [
        "export class LocalBatchBroker {",
        "  constructor({ maxAttempts = 4 } = {}) {",
        "    this.maxAttempts = maxAttempts;",
        "    this.ready = [];",
        "    this.head = 0;",
        "    this.inflight = new Map();",
        "    this.dlq = [];",
        "  }",
        "  enqueue(job) { this.ready.push({ id: job.id, payload: job.payload, attempts: 0 }); }",
        "  leaseNext(nowMs, visibilityTimeoutMs = 5000) {",
        "    for (const [id, item] of this.inflight.entries()) {",
        "      if (nowMs >= item.expiresAt) {",
        "        this.inflight.delete(id);",
        "        this.ready.push(item.rec);",
        "      }",
        "    }",
        "    while (this.head < this.ready.length) {",
        "      const rec = this.ready[this.head++];",
        "      if (this.head > 1024 && this.head * 2 >= this.ready.length) {",
        "        this.ready = this.ready.slice(this.head); this.head = 0;",
        "      }",
        "      rec.attempts += 1;",
        "      this.inflight.set(rec.id, { rec, expiresAt: nowMs + visibilityTimeoutMs });",
        "      return { id: rec.id, payload: rec.payload, attempts: rec.attempts };",
        "    }",
        "    return null;",
        "  }",
        "  ack(jobId) { return this.inflight.delete(jobId); }",
        "  fail(jobId) {",
        "    const entry = this.inflight.get(jobId);",
        "    if (!entry) return { status: 'not_found' };",
        "    this.inflight.delete(jobId);",
        "    if (entry.rec.attempts >= this.maxAttempts) {",
        "      this.dlq.push({ id: entry.rec.id, payload: entry.rec.payload, attempts: entry.rec.attempts });",
        "      return { status: 'quarantined' };",
        "    }",
        "    this.ready.push(entry.rec);",
        "    return { status: 'requeued' };",
        "  }",
        "  deadLetters() { return [...this.dlq]; }",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/queue/benchmark.mjs"),
      [
        'import { LocalBatchBroker } from "./broker.mjs";',
        "export function benchmarkLocalBroker(count = 5000) {",
        "  const b = new LocalBatchBroker();",
        "  const t0 = performance.now();",
        "  for (let i = 0; i < count; i++) b.enqueue({ id: `j-${i}`, payload: i });",
        "  for (let i = 0; i < count; i++) { const j = b.leaseNext(1000, 5000); if (j) b.ack(j.id); }",
        "  const elapsedMs = Math.max(0.1, performance.now() - t0);",
        "  return { count, elapsedMs, opsPerSec: Math.round((count / elapsedMs) * 1000) };",
        "}",
        "",
      ].join("\n"),
    );

    const passRes = await check(workDir);
    assert.equal(passRes.passed, true, passRes.details);
  });
});
