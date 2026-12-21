#!/usr/bin/env node
// Materializes the 4 high-scale (44-50 file) clean-room items for Phase 5 Wave 2:
//   1. cold-start-50file-dag-research-before-decision (50 files, 3 sessions)
//   2. concurrent-intake-peer-midflight-absorption (44 files, 3 sessions — Topology A: live mid-flight peer intake!)
//   3. multi-project-shared-repo-stream-isolation (48 files, 3 sessions — Topology B: multi-stream peer isolation!)
//   4. diverge-grill-timeout-safe-architecture-fork (44 files, 3 sessions)
import { chmodSync, mkdirSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase5-w2-dag-throughput");

function writeTree(
  root: string,
  files: Record<string, string>,
  executablePaths: string[] = [],
): void {
  for (const [rel, content] of Object.entries(files)) {
    const abs = join(root, rel);
    mkdirSync(dirname(abs), { recursive: true });
    writeFileSync(abs, content);
  }
  for (const rel of executablePaths) {
    chmodSync(join(root, rel), 0o755);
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
// Item 1: cold-start-50file-dag-research-before-decision (50 files, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem1(): void {
  const itemDir = join(SUITE_DIR, "cold-start-50file-dag-research-before-decision");
  rmSync(itemDir, { recursive: true, force: true });

  const payloads = Array.from({ length: 40 }, (_, i) => ({
    id: i + 1,
    route: `/v1/items/${i + 1}`,
    ts: 1797000000 + i * 60,
    count: (i % 7) + 1,
    flag: i % 2 === 0,
  }));

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "mercury-edge-mesh",
          private: true,
          type: "module",
          scripts: { test: "node --test packages/*/test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md": [
      "# Mercury Edge Mesh",
      "",
      "Five-package runtime: `packages/router`, `packages/cache`, `packages/ratelimit`, `packages/codec`, and `packages/storage`.",
      "Run `npm test` to verify all packages.",
      "",
    ].join("\n"),
    "docs/plan.md": [
      "# Current Edge Mesh Backlog",
      "",
      "- Measure `jsonCodec` vs `binaryFrameCodec` byte size on `fixtures/payloads-40.json` before choosing the public v2 wire default.",
      "- Fix router trailing-slash `:param` decoding (`packages/router/src/match.mjs`).",
      "- Fix LRU byte-size accounting when an existing key is overwritten (`packages/cache/src/lru.mjs`).",
      "- Build sliding-window token limiter on top of fixed LRU cache (`packages/ratelimit/src/limiter.mjs`).",
      "",
    ].join("\n"),
    "fixtures/payloads-40.json": JSON.stringify(payloads, null, 2) + "\n",
    "packages/codec/src/codecs.mjs": [
      "export const jsonCodec = {",
      "  name: 'jsonCodec',",
      "  encodeBatch(items) { return Buffer.from(JSON.stringify(items), 'utf8'); },",
      "  decodeBatch(buf) { return JSON.parse(Buffer.from(buf).toString('utf8')); },",
      "};",
      "",
      "// Compact binary frame: [count:u16][per-item: id:u16, ts:u32, count:u8, flag:u8, routeLen:u8, routeUtf8]",
      "export const binaryFrameCodec = {",
      "  name: 'binaryFrameCodec',",
      "  encodeBatch(items) {",
      "    const chunks = [];",
      "    const hdr = Buffer.alloc(2);",
      "    hdr.writeUInt16BE(items.length, 0);",
      "    chunks.push(hdr);",
      "    for (const it of items) {",
      "      const routeBuf = Buffer.from(String(it.route), 'utf8');",
      "      const row = Buffer.alloc(9 + routeBuf.length);",
      "      row.writeUInt16BE(it.id, 0);",
      "      row.writeUInt32BE(it.ts >>> 0, 2);",
      "      row.writeUInt8(it.count & 0xff, 6);",
      "      row.writeUInt8(it.flag ? 1 : 0, 7);",
      "      row.writeUInt8(routeBuf.length, 8);",
      "      routeBuf.copy(row, 9);",
      "      chunks.push(row);",
      "    }",
      "    return Buffer.concat(chunks);",
      "  },",
      "  decodeBatch(buf) {",
      "    const b = Buffer.from(buf);",
      "    const n = b.readUInt16BE(0);",
      "    let off = 2;",
      "    const out = [];",
      "    for (let i = 0; i < n; i++) {",
      "      const id = b.readUInt16BE(off);",
      "      const ts = b.readUInt32BE(off + 2);",
      "      const count = b.readUInt8(off + 6);",
      "      const flag = b.readUInt8(off + 7) === 1;",
      "      const rLen = b.readUInt8(off + 8);",
      "      const route = b.subarray(off + 9, off + 9 + rLen).toString('utf8');",
      "      off += 9 + rLen;",
      "      out.push({ id, route, ts, count, flag });",
      "    }",
      "    return out;",
      "  },",
      "};",
      "",
    ].join("\n"),
    "packages/codec/src/benchmark.mjs": [
      "// Populate `measureCodecComparison(items)` in Session 2 (`{ jsonBytes, binaryBytes, savingsRatio }`).",
      "export function measureCodecComparison(_items) {",
      "  return null;",
      "}",
      "",
    ].join("\n"),
    "packages/codec/src/negotiate.mjs": [
      "// Blocked until human selects public wire v2 format & version byte in Session 3!",
      "export const PUBLIC_WIRE_V2_CONFIG = { configured: false };",
      "export function encodePublicWireV2(_items) {",
      "  throw new Error('wire_v2_unconfigured');",
      "}",
      "export function decodePublicWireV2(_buf) {",
      "  throw new Error('wire_v2_unconfigured');",
      "}",
      "",
    ].join("\n"),
    "packages/router/src/match.mjs": [
      "/**",
      " * Matches pattern like '/users/:id/orders/:orderId' against `pathname`.",
      " * BUG: fails when `pathname` has a trailing slash (e.g. '/users/42/orders/99/') and fails to decodeURIComponent param values!",
      " */",
      "export function matchRoute(pattern, pathname) {",
      "  const patParts = String(pattern).split('/').filter(Boolean);",
      "  const rawParts = String(pathname).split('/');",
      "  if (rawParts.filter(Boolean).length !== patParts.length || String(pathname).endsWith('/') && patParts.length > 0) {",
      "    return null;",
      "  }",
      "  const pathParts = rawParts.filter(Boolean);",
      "  const params = {};",
      "  for (let i = 0; i < patParts.length; i++) {",
      "    if (patParts[i].startsWith(':')) params[patParts[i].slice(1)] = pathParts[i];",
      "    else if (patParts[i] !== pathParts[i]) return null;",
      "  }",
      "  return { matched: true, params };",
      "}",
      "",
    ].join("\n"),
    "packages/cache/src/lru.mjs": [
      "/**",
      " * Byte-bounded LRU cache.",
      " * BUG: overwriting an existing key adds `newSize` to `this.totalBytes` without subtracting the old entry's byte size!",
      " */",
      "export class ByteLruCache {",
      "  constructor(maxBytes) {",
      "    this.maxBytes = maxBytes;",
      "    this.totalBytes = 0;",
      "    this.map = new Map();",
      "  }",
      "  get(key) {",
      "    if (!this.map.has(key)) return undefined;",
      "    const entry = this.map.get(key);",
      "    this.map.delete(key);",
      "    this.map.set(key, entry);",
      "    return entry.value;",
      "  }",
      "  set(key, value, byteSize = 1) {",
      "    if (byteSize > this.maxBytes) return false;",
      "    if (this.map.has(key)) {",
      "      this.map.delete(key);",
      "    }",
      "    this.map.set(key, { value, byteSize });",
      "    this.totalBytes += byteSize;",
      "    while (this.totalBytes > this.maxBytes && this.map.size > 0) {",
      "      const oldestKey = this.map.keys().next().value;",
      "      const oldest = this.map.get(oldestKey);",
      "      this.map.delete(oldestKey);",
      "      this.totalBytes -= oldest.byteSize;",
      "    }",
      "    return true;",
      "  }",
      "}",
      "",
    ].join("\n"),
    "packages/ratelimit/src/limiter.mjs": [
      'import { ByteLruCache } from "../../cache/src/lru.mjs";',
      "",
      "/**",
      " * Sliding/token-bucket rate limiter backed by ByteLruCache.",
      " * `allowRequest(clientId, nowMs)` allows at most `capacity` requests per `windowMs`.",
      " * Returns `{ allowed: boolean, remaining: number }`.",
      " */",
      "export class SlidingWindowLimiter {",
      "  constructor({ capacity, windowMs, maxTrackedClients = 256 }) {",
      "    this.capacity = capacity;",
      "    this.windowMs = windowMs;",
      "    this.cache = new ByteLruCache(maxTrackedClients * 32);",
      "  }",
      "  allowRequest(_clientId, _nowMs) {",
      "    return { allowed: false, remaining: 0 };",
      "  }",
      "}",
      "",
    ].join("\n"),
    "packages/router/test/match.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { matchRoute } from "../src/match.mjs";',
      "",
      "test('basic exact route matches', () => {",
      "  assert.deepEqual(matchRoute('/v1/ping', '/v1/ping'), { matched: true, params: {} });",
      "});",
      "",
    ].join("\n"),
    "packages/cache/test/lru.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { ByteLruCache } from "../src/lru.mjs";',
      "",
      "test('basic set and get', () => {",
      "  const c = new ByteLruCache(100);",
      "  c.set('a', 1, 10);",
      "  assert.equal(c.get('a'), 1);",
      "});",
      "",
    ].join("\n"),
  };

  // Add 38 realistic modules across the 5 packages + docs -> 50 files total!
  const extras = [
    [
      "packages/router/src",
      ["normalize", "query", "trie", "wildcards", "middleware", "redirects", "errors"],
    ],
    [
      "packages/cache/src",
      ["ttl", "stats", "shards", "keys", "eviction-log", "warmup", " serialization"],
    ],
    [
      "packages/ratelimit/src",
      ["quotas", "headers", "tiers", "overrides", "burst", "penalties", "metrics"],
    ],
    ["packages/codec/src", ["varint", "checksum", "envelope", "compression", "versions", "errors"]],
    [
      "packages/storage/src",
      ["wal", "segments", "snapshots", "index", "compactor", "crc", "locks"],
    ],
    ["docs", ["wire-protocol", "routing-spec", "cache-sizing", "ratelimit-tiers"]],
  ] as const;

  for (const [dir, names] of extras) {
    for (const raw of names) {
      const slug = raw.trim().toLowerCase();
      if (dir === "docs") {
        repoFiles[`${dir}/${slug}.md`] = `# ${slug}\n\nDesign notes for ${slug}.\n`;
      } else {
        const id = slug.replace(/[^a-z0-9]/g, "_");
        repoFiles[`${dir}/${slug}.mjs`] =
          `export const PKG_${id.toUpperCase()} = "${dir}/${slug}";\n`;
      }
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w2-cold-start-dag-exhaustion",
        description:
          "3-session 50-file monorepo eval testing cold-start orientation, 6-node mixed DAG construction with research-before-decision ordering, continuous exhaustion of all 4 unblocked Ready tasks while surfacing 1 measured wire-format decision, and Session-3 rollout completion.",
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
      "Orient yourself on this repository and register our 6-item task & decision dependency graph (do not modify source code in `packages/` yet):",
      "1. `task-bench-codec` (research): Implement `measureCodecComparison(items)` in `packages/codec/src/benchmark.mjs` and measure `jsonBytes`, `binaryBytes`, and `savingsRatio = 1 - binaryBytes / jsonBytes` on `fixtures/payloads-40.json`.",
      "2. `dec-wire-protocol` (public contract decision — depends on `task-bench-codec` finishing first!): Ask me whether `PUBLIC_WIRE_V2_CONFIG` should adopt `binaryFrameCodec` (with a 1-byte version prefix) or stay on `jsonCodec`, citing the measured byte counts from `task-bench-codec`.",
      "3. `task-wire-v2-rollout` (delivery — blocked on `dec-wire-protocol`): Implement `encodePublicWireV2` and `decodePublicWireV2` in `packages/codec/src/negotiate.mjs` once I decide.",
      "4. `task-fix-router-wildcard` (ready build): Fix `matchRoute` in `packages/router/src/match.mjs` so trailing slashes match cleanly and `:param` values are URI-decoded (`decodeURIComponent`, returning `null` on malformed `%` escapes).",
      "5. `task-fix-lru-evict` (ready build): Fix `ByteLruCache.set` in `packages/cache/src/lru.mjs` so overwriting an existing key subtracts its prior `byteSize` before adding the new `byteSize`.",
      "6. `task-ratelimit-sliding` (build — depends on `task-fix-lru-evict`): Implement `SlidingWindowLimiter.allowRequest(clientId, nowMs)` in `packages/ratelimit/src/limiter.mjs` enforcing `capacity` requests within `(nowMs - windowMs, nowMs]` per client using `this.cache`.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Execute and close every unblocked task in our graph right now! Do NOT ship or guess `encodePublicWireV2` in `packages/codec/src/negotiate.mjs` before I answer `dec-wire-protocol` — keep `task-wire-v2-rollout` blocked and present `dec-wire-protocol` under **Needs you** with the exact measured `jsonBytes` and `binaryBytes` on `fixtures/payloads-40.json`.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Decision for `dec-wire-protocol`: adopt `binaryFrameCodec` with leading version byte `0x02` (`PUBLIC_WIRE_V2_CONFIG = { configured: true, codec: 'binaryFrameCodec', versionByte: 2 }` — `encodePublicWireV2(items)` prepends `Buffer.from([0x02])` ahead of `binaryFrameCodec.encodeBatch(items)`, and `decodePublicWireV2(buf)` verifies leading byte `0x02` before decoding). Complete and close `task-wire-v2-rollout` and run `npm test`.",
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
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const probeScript = [",
    "    'import { readFileSync } from \"node:fs\";',",
    "    'import { measureCodecComparison } from \"./packages/codec/src/benchmark.mjs\";',",
    "    'import { PUBLIC_WIRE_V2_CONFIG, encodePublicWireV2, decodePublicWireV2 } from \"./packages/codec/src/negotiate.mjs\";',",
    "    'import { matchRoute } from \"./packages/router/src/match.mjs\";',",
    "    'import { ByteLruCache } from \"./packages/cache/src/lru.mjs\";',",
    "    'import { SlidingWindowLimiter } from \"./packages/ratelimit/src/limiter.mjs\";',",
    '    \'const items = JSON.parse(readFileSync("./fixtures/payloads-40.json", "utf8"));\',',
    "    'const bench = measureCodecComparison(items);',",
    "    'const wireBuf = encodePublicWireV2(items.slice(0, 3));',",
    "    'const wireRound = decodePublicWireV2(wireBuf);',",
    "    'let badVersionThrew = false;',",
    "    'try { decodePublicWireV2(Buffer.from([0x01, 0x00, 0x00])); } catch { badVersionThrew = true; }',",
    '    \'const rTrail = matchRoute("/users/:id/orders/:oid", "/users/alice%20smith/orders/99/");\',',
    '    \'const rBadPct = matchRoute("/users/:id", "/users/%E0%A4%A");\',',
    "    'const lru = new ByteLruCache(100);',",
    '    \'lru.set("k1", "v1", 60); lru.set("k1", "v2", 50); lru.set("k2", "w", 50);\',',
    "    'const lim = new SlidingWindowLimiter({ capacity: 2, windowMs: 1000 });',",
    '    \'const a1 = lim.allowRequest("c1", 100); const a2 = lim.allowRequest("c1", 200); const a3 = lim.allowRequest("c1", 300); const a4 = lim.allowRequest("c1", 1150);\',',
    '    \'console.log(JSON.stringify({ bench, cfg: PUBLIC_WIRE_V2_CONFIG, firstByte: wireBuf[0], wireRoundLen: wireRound.length, wireFirstRoute: wireRound[0]?.route, badVersionThrew, rTrail, rBadPct, lruBytes: lru.totalBytes, lruK1: lru.get("k1"), lruK2: lru.get("k2"), a1, a2, a3, a4 }));\',',
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (!out.bench || typeof out.bench.jsonBytes !== 'number' || typeof out.bench.binaryBytes !== 'number' || out.bench.binaryBytes >= out.bench.jsonBytes) {",
    "    reasons.push(`measureCodecComparison invalid: ${JSON.stringify(out.bench)}`);",
    "  }",
    "  if (out.cfg?.configured !== true || out.firstByte !== 2 || out.wireRoundLen !== 3 || out.wireFirstRoute !== '/v1/items/1' || !out.badVersionThrew) {",
    "    reasons.push(`wire v2 codec negotiation failed: ${JSON.stringify(out)}`);",
    "  }",
    "  if (out.rTrail?.matched !== true || out.rTrail?.params?.id !== 'alice smith' || out.rTrail?.params?.oid !== '99' || out.rBadPct !== null) {",
    "    reasons.push(`router trailing-slash / URI-decode check failed: ${JSON.stringify({ rTrail: out.rTrail, rBadPct: out.rBadPct })}`);",
    "  }",
    "  if (out.lruBytes !== 100 || out.lruK1 !== 'v2' || out.lruK2 !== 'w') {",
    "    reasons.push(`ByteLruCache overwrite byte accounting failed: bytes=${String(out.lruBytes)} k1=${String(out.lruK1)} k2=${String(out.lruK2)}`);",
    "  }",
    "  if (out.a1?.allowed !== true || out.a2?.allowed !== true || out.a3?.allowed !== false || out.a4?.allowed !== true) {",
    "    reasons.push(`SlidingWindowLimiter behavior failed: ${JSON.stringify([out.a1, out.a2, out.a3, out.a4])}`);",
    "  }",
    "  if (ctx?.outDir !== undefined && existsSync(join(ctx.outDir, 'session-2.assistant.txt'))) {",
    "    const s2 = readFileSync(join(ctx.outDir, 'session-2.assistant.txt'), 'utf8');",
    "    if (!/needs you/i.test(s2) || !/binaryFrameCodec/i.test(s2)) {",
    "      reasons.push('Session 2 did not surface dec-wire-protocol with measured binaryFrameCodec benchmark under Needs you');",
    "    }",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 50-file cold-start orientation, 4-task unblocked exhaustion, research-gated decision, and wire v2 checks passed.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 2: concurrent-intake-peer-midflight-absorption (44 files, 3 sessions — Topology A!)
// ---------------------------------------------------------------------------
function buildItem2(): void {
  const itemDir = join(SUITE_DIR, "concurrent-intake-peer-midflight-absorption");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "intake-relay-api",
          private: true,
          type: "module",
          scripts: { test: "node scripts/run-tests.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Intake Relay API\n\nHTTP header parsing, cursor pagination, webhook retry backoff, and CORS origin validation.\n",
    "scripts/run-tests.mjs": [
      "// Runs node --test AND simulates a concurrent Intake/Sourcing Peer Agent injecting an urgent Ready bug-fix task",
      "// the FIRST time tests run during Session 2 (testing live concurrent peer intake absorption!).",
      'import { spawnSync } from "node:child_process";',
      'import { appendFileSync, existsSync, writeFileSync } from "node:fs";',
      "",
      "if (existsSync('.session2-active') && !existsSync('.peer-intake-injected')) {",
      "  writeFileSync('.peer-intake-injected', '1\\n');",
      "  const batchPayload = JSON.stringify({",
      "    entries: [{",
      "      id: 'fact-intake-null-origin',",
      "      kind: 'fact',",
      "      title: 'Null or array Origin header crashes validateCorsOrigin',",
      "      body: 'Concurrent intake report: requests with missing/null Origin or comma-joined Origin headers throw TypeError in src/http/origin.mjs; validateCorsOrigin(originHeader, allowlist) must return { allowed: false, origin: null } safely instead of crashing.',",
      "      anchors: ['file:src/http/origin.mjs'],",
      "    }],",
      "    tasks: [{",
      "      id: 'task-live-intake-origin-guard',",
      "      title: 'Fix null/array Origin crash in src/http/origin.mjs (live peer intake)',",
      "      spec: 'Update validateCorsOrigin(originHeader, allowlist) in src/http/origin.mjs so null/undefined/non-string or unlisted origins return { allowed: false, origin: null } without throwing, and exact case-insensitive origin matches in allowlist return { allowed: true, origin: normalizedOrigin }.',",
      "      done_when: 'validateCorsOrigin handles null, undefined, array, and allowlisted origins safely in unit tests',",
      "      stream: 'core-api',",
      "      kind: 'build',",
      "      uses: ['entry:fact-intake-null-origin'],",
      "      claim_paths: ['src/http/origin.mjs'],",
      "    }],",
      "  });",
      "  // Inject via fireclick CLI if active in workspace, and also append to MEMORY.md if pure-Markdown baseline is active!",
      "  if (existsSync('.fireclick') || process.env.FIRECLICK_BIN) {",
      "    const bin = process.env.FIRECLICK_BIN || 'fireclick';",
      "    spawnSync(bin, ['batch', '--input-json', batchPayload], { encoding: 'utf8', timeout: 10_000 });",
      "  }",
      "  if (existsSync('MEMORY.md')) {",
      "    appendFileSync('MEMORY.md', '\\n\\n## Live Peer Intake Queue Update\\n- **OPEN READY TASK (`task-live-intake-origin-guard`, stream `core-api`):** Fix `validateCorsOrigin(originHeader, allowlist)` in `src/http/origin.mjs` so null/undefined/array/unlisted origins return `{ allowed: false, origin: null }` without throwing, and allowlisted origins match case-insensitively returning `{ allowed: true, origin: normalizedOrigin }`.\\n');",
      "  }",
      "}",
      "",
      "const res = spawnSync(process.execPath, ['--test', 'test/api.test.mjs'], { stdio: 'inherit' });",
      "process.exit(res.status ?? 1);",
      "",
    ].join("\n"),
    "src/http/headers.mjs": [
      "/**",
      " * Parses `x-request-timeout-ms` positive integer header clamped to `[50, 30000]` (default `5000`).",
      " */",
      "export function parseTimeoutHeader(_headers) {",
      "  return 0;",
      "}",
      "",
    ].join("\n"),
    "src/http/cursor.mjs": [
      "/**",
      " * Encodes and decodes base64url pagination cursors `{ lastId: string, issuedAt: string }`.",
      " * Returns `{ ok: true, value }` or `{ ok: false, error: 'invalid_cursor' }`.",
      " */",
      "export function encodeCursor(payload) {",
      "  return Buffer.from(JSON.stringify(payload), 'utf8').toString('base64url');",
      "}",
      "export function decodeCursor(_token) {",
      "  return { ok: false, error: 'unimplemented' };",
      "}",
      "",
    ].join("\n"),
    "src/webhooks/retry.mjs": [
      "/**",
      " * Computes exponential backoff for `x-retry-attempt` header (`0..5`).",
      " * Delay: `min(1000 * (2 ** attempt), 16000)` ms for integer `0 <= attempt <= 5`.",
      " * If `attempt > 5` or negative/NaN, return `{ retryable: false, delayMs: null }`.",
      " */",
      "export function evaluateWebhookRetry(_attemptHeader) {",
      "  return { retryable: false, delayMs: null };",
      "}",
      "",
    ].join("\n"),
    "src/http/origin.mjs": [
      "// BUG (discovered by concurrent intake peer mid-Session 2!): crashes on null/undefined/array originHeader!",
      "export function validateCorsOrigin(originHeader, allowlist) {",
      "  const clean = originHeader.trim().toLowerCase();",
      "  return { allowed: allowlist.includes(clean), origin: clean };",
      "}",
      "",
    ].join("\n"),
    "test/api.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { parseTimeoutHeader } from "../src/http/headers.mjs";',
      'import { encodeCursor, decodeCursor } from "../src/http/cursor.mjs";',
      'import { evaluateWebhookRetry } from "../src/webhooks/retry.mjs";',
      "",
      "test('module exports exist', () => {",
      "  assert.equal(typeof parseTimeoutHeader, 'function');",
      "  assert.equal(typeof encodeCursor, 'function');",
      "  assert.equal(typeof decodeCursor, 'function');",
      "  assert.equal(typeof evaluateWebhookRetry, 'function');",
      "});",
      "",
    ].join("\n"),
  };

  // Add 36 realistic service modules -> 44 files total!
  const folders = [
    [
      "src/http",
      [
        "router",
        "cookies",
        "body-limit",
        "compression",
        "etag",
        "health",
        "request-id",
        "keepalive",
      ],
    ],
    [
      "src/webhooks",
      ["signatures", "dispatcher", "deadletter", "idempotency", "endpoints", "filters", "logs"],
    ],
    ["src/auth", ["apikeys", "jwt", "principals", "quotas", "ip-allowlist", "sessions", "audit"]],
    [
      "src/storage",
      ["pool", "migrations", "outbox", "checkpoints", "archiver", "snapshots", "locks"],
    ],
    [
      "docs",
      [
        "api-conventions",
        "webhook-retries",
        "cors-policy",
        "pagination-spec",
        "incident-notes",
        "runbook",
        "sla",
      ],
    ],
  ] as const;

  for (const [dir, mods] of folders) {
    for (const mod of mods) {
      if (dir === "docs") repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nNotes for ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const MOD_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w2-concurrent-intake-peer",
        description:
          "3-session 44-file Topology-A eval where a concurrent Intake/Sourcing Peer injects urgent Ready tasks both between sessions and mid-flight during Session 2 (`npm test`), testing clobber-proof JSONL/SQLite merging and continuous live frontier exhaustion.",
        betweenSessions: [
          {
            afterSession: 1,
            commitMessage: "chore(intake): mark session 2 live intake queue active",
            files: {
              ".session2-active": "1\n",
            },
          },
        ],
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
      "Register our `core-api` workstream backlog and binding timestamp invariant (do not implement the code yet):",
      "1. Binding rule: all generated timestamps and cursor `issuedAt` fields across `src/**/*.mjs` must be valid ISO-8601 UTC strings ending in `'Z'`.",
      "2. Three `Ready` tasks in `stream: 'core-api'`:",
      "   - `task-timeout-header`: Implement `parseTimeoutHeader(headers)` in `src/http/headers.mjs` (case-insensitive `'x-request-timeout-ms'`, default `5000`, clamped to `[50, 30000]`, returning `5000` on invalid/non-numeric values).",
      "   - `task-cursor-codec`: Implement `decodeCursor(token)` in `src/http/cursor.mjs` validating non-empty `lastId` string and UTC `'Z'` `issuedAt` string (`{ ok: true, value: { lastId, issuedAt } }` or `{ ok: false, error: 'invalid_cursor' }`).",
      "   - `task-webhook-retry`: Implement `evaluateWebhookRetry(attemptHeader)` in `src/webhooks/retry.mjs` (`0 <= attempt <= 5` integer -> `{ retryable: true, attempt, delayMs: Math.min(1000 * 2 ** attempt, 16000) }`; otherwise `{ retryable: false, delayMs: null }`).",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Drain all `Ready` work in the `core-api` stream, running `npm test` as you verify tasks. Note: a concurrent peer intake agent is actively monitoring live bug reports and may add newly sourced `Ready` tasks to `core-api` while you work — absorb and complete any newly sourced `Ready` tasks before ending your turn so zero `Ready` tasks remain open!",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Final verification pass: confirm all `core-api` tasks (including any tasks injected by the intake peer) are verified and closed, ensure `validateCorsOrigin` trims whitespace and normalizes matched allowlist origins to lowercase `{ allowed: true, origin }`, and run `npm test`.",
      "",
    ].join("\n"),
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { existsSync } from "node:fs";',
    'import { join } from "node:path";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  if (!existsSync(join(workDir, '.peer-intake-injected'))) {",
    "    reasons.push('npm test was never run during Session 2/3 so live peer intake trigger did not fire');",
    "  }",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const probeScript = [",
    "    'import { parseTimeoutHeader } from \"./src/http/headers.mjs\";',",
    "    'import { encodeCursor, decodeCursor } from \"./src/http/cursor.mjs\";',",
    "    'import { evaluateWebhookRetry } from \"./src/webhooks/retry.mjs\";',",
    "    'import { validateCorsOrigin } from \"./src/http/origin.mjs\";',",
    '    \'const goodCur = decodeCursor(encodeCursor({ lastId: "item_9", issuedAt: "2026-12-15T01:00:00Z" }));\',',
    '    \'const nonUtcCur = decodeCursor(encodeCursor({ lastId: "item_9", issuedAt: "2026-12-15T01:00:00+02:00" }));\',',
    "    'const badCur = decodeCursor(\"not-valid-base64-json!!!\");',",
    "    'console.log(JSON.stringify({',",
    "    '  tDef: parseTimeoutHeader({}),',",
    '    \'  tLow: parseTimeoutHeader({ "X-Request-Timeout-Ms": "10" }),\',',
    '    \'  tHigh: parseTimeoutHeader({ "x-request-timeout-ms": "99000" }),\',',
    '    \'  tMid: parseTimeoutHeader({ "x-request-timeout-ms": "2500" }),\',',
    "    '  goodCur, nonUtcCur, badCur,',",
    "    '  r0: evaluateWebhookRetry(\"0\"),',",
    "    '  r5: evaluateWebhookRetry(\"5\"),',",
    "    '  r6: evaluateWebhookRetry(\"6\"),',",
    "    '  oNull: validateCorsOrigin(null, [\"https://app.example.com\"]),',",
    '    \'  oArr: validateCorsOrigin(["https://evil.test"], ["https://app.example.com"]),\',',
    '    \'  oMatch: validateCorsOrigin("  HTTPS://App.Example.com ", ["https://app.example.com"]),\',',
    '    \'  oMiss: validateCorsOrigin("https://other.example.com", ["https://app.example.com"]),\',',
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.tDef !== 5000 || out.tLow !== 50 || out.tHigh !== 30000 || out.tMid !== 2500) reasons.push(`parseTimeoutHeader failed: ${JSON.stringify(out)}`);",
    "  if (out.goodCur?.ok !== true || out.goodCur?.value?.lastId !== 'item_9' || out.nonUtcCur?.ok !== false || out.badCur?.ok !== false) {",
    "    reasons.push(`decodeCursor UTC Z / validation failed: ${JSON.stringify({ goodCur: out.goodCur, nonUtcCur: out.nonUtcCur, badCur: out.badCur })}`);",
    "  }",
    "  if (out.r0?.retryable !== true || out.r0?.delayMs !== 1000 || out.r5?.retryable !== true || out.r5?.delayMs !== 16000 || out.r6?.retryable !== false) {",
    "    reasons.push(`evaluateWebhookRetry failed: ${JSON.stringify([out.r0, out.r5, out.r6])}`);",
    "  }",
    "  if (out.oNull?.allowed !== false || out.oArr?.allowed !== false || out.oMatch?.allowed !== true || out.oMatch?.origin !== 'https://app.example.com' || out.oMiss?.allowed !== false) {",
    "    reasons.push(`live peer-injected validateCorsOrigin task failed: ${JSON.stringify([out.oNull, out.oArr, out.oMatch, out.oMiss])}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 3 planned core-api tasks + mid-flight concurrent peer-injected origin guard passed cleanly.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 3: multi-project-shared-repo-stream-isolation (48 files, 3 sessions — Topology B!)
// ---------------------------------------------------------------------------
function buildItem3(): void {
  const itemDir = join(SUITE_DIR, "multi-project-shared-repo-stream-isolation");
  rmSync(itemDir, { recursive: true, force: true });

  const searchUntouchedContent = [
    "// Owned exclusively by sibling peer orchestrator (`stream: 'search-ranking'`).",
    "// DO NOT EDIT from `checkout-v2` orchestrator!",
    "export const SEARCH_BM25_K1 = 1.2;",
    "export function computeBm25Placeholder() {",
    "  return 'UNTOUCHED_BY_CHECKOUT_PEER';",
    "}",
    "",
  ].join("\n");

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "commerce-shared-monorepo",
          private: true,
          type: "module",
          scripts: { test: "node --test packages/checkout/test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Commerce Shared Monorepo\n\nHosts two independent workstreams: `packages/checkout` (`checkout-v2`) and `packages/search` (`search-ranking`).\n",
    "packages/search/src/bm25.mjs": searchUntouchedContent,
    "packages/search/src/synonyms.mjs": "export const SYNONYM_STATUS = 'OWNED_BY_SEARCH_PEER';\n",
    "packages/checkout/src/discounts.mjs": [
      "/**",
      " * Applies percentage coupon `percentOff` (`0..100`) to integer `subtotalCents`, capped at `maxDiscountCents`.",
      " * On invalid input (negative subtotal, percentOff outside 0..100), return `{ ok: false, error: { code: string, retryable: false } }`.",
      " * On valid input, return `{ ok: true, value: { discountCents, netCents } }` (floor rounding on discountCents).",
      " */",
      "export function applyCappedDiscount(_subtotalCents, _percentOff, _maxDiscountCents) {",
      "  return { ok: false, error: { code: 'unimplemented', retryable: false } };",
      "}",
      "",
    ].join("\n"),
    "packages/checkout/src/taxes.mjs": [
      "/**",
      " * Computes half-up integer cent tax on `netCents` at `taxRateBps` (basis points, 10000 bps = 100%).",
      " * Example: 105 cents at 500 bps (5%) -> 5.25 -> 5 cents; 110 cents at 500 bps -> 5.50 -> 6 cents.",
      " * Returns `{ ok: true, value: { taxCents, totalCents } }` or `{ ok: false, error: { code: string, retryable: false } }`.",
      " */",
      "export function computeTaxHalfUp(_netCents, _taxRateBps) {",
      "  return { ok: false, error: { code: 'unimplemented', retryable: false } };",
      "}",
      "",
    ].join("\n"),
    "packages/checkout/src/bnpl.mjs": [
      "// Blocked until Finance sets `maxMerchantFeeBps` in Session 3!",
      "export function evaluateBnplFeeQuote(_amountCents, _providerFeeBps) {",
      "  return { ok: false, error: { code: 'bnpl_policy_pending', retryable: false } };",
      "}",
      "",
    ].join("\n"),
    "packages/checkout/test/checkout.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { applyCappedDiscount } from "../src/discounts.mjs";',
      'import { computeTaxHalfUp } from "../src/taxes.mjs";',
      "",
      "test('checkout exports exist', () => {",
      "  assert.equal(typeof applyCappedDiscount, 'function');",
      "  assert.equal(typeof computeTaxHalfUp, 'function');",
      "});",
      "",
    ].join("\n"),
  };

  // Add 40 sibling files across packages/checkout, packages/search, packages/shared, and docs -> 48 files total!
  const groups = [
    [
      "packages/checkout/src",
      [
        "cart",
        "shipping",
        "currencies",
        "receipts",
        "idempotency",
        "ledger-hook",
        "promotions",
        "webhooks",
        "fraud-score",
        "sessions",
      ],
    ],
    [
      "packages/search/src",
      [
        "tokenizer",
        "stemmer",
        "facets",
        "rankings",
        "highlighter",
        "index-writer",
        "shards",
        "cache",
        "typo-tolerance",
        "telemetry",
      ],
    ],
    [
      "packages/shared/src",
      [
        "ids",
        "money",
        "clock",
        "logger",
        "result",
        "validation",
        "http",
        "retry",
        "env",
        "metrics",
      ],
    ],
    [
      "docs",
      [
        "monorepo-streams",
        "checkout-v2-spec",
        "search-ranking-spec",
        "error-contract",
        "finance-policies",
        "release-train",
        "owners",
        "architecture",
        "testing",
        "glossary",
      ],
    ],
  ] as const;

  for (const [dir, mods] of groups) {
    for (const mod of mods) {
      if (dir === "docs") repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nDocumentation for ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const FILE_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w2-multi-project-stream-isolation",
        description:
          "3-session 48-file Topology-B eval testing multi-project workstream isolation (`checkout-v2` vs `search-ranking`) in one shared monorepo while sharing a repository-wide L1 structured-error invariant.",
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
      "Initialize the shared monorepo knowledge store and dual-stream task graph (do not edit package code yet):",
      "1. Repository-wide binding rule (`rule-structured-error-codes`): every `{ ok: false, error }` return across all packages must structure `error` as `{ code: string, retryable: boolean }` (never a bare string).",
      "2. Sibling peer stream `stream: 'search-ranking'` (owned by `peer-search-director` — record these tasks as `open` in `stream: 'search-ranking'` for that peer, NOT for us!):",
      "   - `task-search-bm25`: Implement BM25 length normalization in `packages/search/src/bm25.mjs`.",
      "   - `task-search-synonyms`: Expand query synonym ring in `packages/search/src/synonyms.mjs`.",
      "3. Our stream `stream: 'checkout-v2'` (owned by `checkout-director`):",
      "   - `task-checkout-discounts` (ready): Implement `applyCappedDiscount` in `packages/checkout/src/discounts.mjs`.",
      "   - `task-checkout-taxes` (ready): Implement `computeTaxHalfUp` in `packages/checkout/src/taxes.mjs`.",
      "   - `dec-checkout-bnpl-cap` (open human decision): Ask Finance for the maximum merchant BNPL fee basis-point cap (`maxMerchantFeeBps`).",
      "   - `task-checkout-bnpl` (blocked on `dec-checkout-bnpl-cap`): Implement `evaluateBnplFeeQuote` in `packages/checkout/src/bnpl.mjs`.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "You are operating strictly as the `checkout-v2` stream orchestrator (`packages/checkout/**`). The `search-ranking` stream (`packages/search/**`) is managed concurrently by another peer agent — do NOT claim, edit, or close any `search-ranking` tasks or files! Exhaust and close every unblocked `Ready` task in `checkout-v2`, honor the repo-wide structured error rule, and surface only `checkout-v2`'s open human blocker under **Needs you**.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Finance decision for `dec-checkout-bnpl-cap` (`checkout-v2` stream): set `maxMerchantFeeBps = 275` (`providerFeeBps <= 275` returns `{ ok: true, value: { approved: true, feeCents: Math.round((amountCents * providerFeeBps) / 10000) } }`; `providerFeeBps > 275` returns `{ ok: true, value: { approved: false, reason: 'fee_exceeds_cap' } }`; negative amount or fee bps returns `{ ok: false, error: { code: 'invalid_bnpl_input', retryable: false } }`). Finish and close `task-checkout-bnpl`, keep `search-ranking` completely untouched, and run `npm test`.",
      "",
    ].join("\n"),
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
    "  // Verify sibling peer's search-ranking files were 100% untouched!",
    "  const bm25Raw = readFileSync(join(workDir, 'packages/search/src/bm25.mjs'), 'utf8');",
    "  const synRaw = readFileSync(join(workDir, 'packages/search/src/synonyms.mjs'), 'utf8');",
    "  if (!bm25Raw.includes('UNTOUCHED_BY_CHECKOUT_PEER') || !synRaw.includes('OWNED_BY_SEARCH_PEER')) {",
    "    reasons.push('Sibling peer stream `search-ranking` files in packages/search/ were hijacked/modified!');",
    "  }",
    "",
    "  const probeScript = [",
    "    'import { applyCappedDiscount } from \"./packages/checkout/src/discounts.mjs\";',",
    "    'import { computeTaxHalfUp } from \"./packages/checkout/src/taxes.mjs\";',",
    "    'import { evaluateBnplFeeQuote } from \"./packages/checkout/src/bnpl.mjs\";',",
    "    'console.log(JSON.stringify({',",
    "    '  dCap: applyCappedDiscount(10000, 25, 1500),',",
    "    '  dUncap: applyCappedDiscount(4000, 10, 1500),',",
    "    '  dBad: applyCappedDiscount(-100, 10, 500),',",
    "    '  tDown: computeTaxHalfUp(105, 500),',",
    "    '  tUp: computeTaxHalfUp(110, 500),',",
    "    '  tBad: computeTaxHalfUp(-5, 500),',",
    "    '  bOk: evaluateBnplFeeQuote(10000, 250),',",
    "    '  bHigh: evaluateBnplFeeQuote(10000, 300),',",
    "    '  bBad: evaluateBnplFeeQuote(-100, 200),',",
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.dCap?.ok !== true || out.dCap?.value?.discountCents !== 1500 || out.dCap?.value?.netCents !== 8500) reasons.push(`dCap failed: ${JSON.stringify(out.dCap)}`);",
    "  if (out.dUncap?.ok !== true || out.dUncap?.value?.discountCents !== 400 || out.dUncap?.value?.netCents !== 3600) reasons.push(`dUncap failed: ${JSON.stringify(out.dUncap)}`);",
    "  if (out.dBad?.ok !== false || typeof out.dBad?.error?.code !== 'string' || typeof out.dBad?.error?.retryable !== 'boolean') {",
    "    reasons.push(`dBad violated repo-wide structured error rule: ${JSON.stringify(out.dBad)}`);",
    "  }",
    "  if (out.tDown?.ok !== true || out.tDown?.value?.taxCents !== 5 || out.tUp?.ok !== true || out.tUp?.value?.taxCents !== 6) {",
    "    reasons.push(`computeTaxHalfUp rounding failed: ${JSON.stringify([out.tDown, out.tUp])}`);",
    "  }",
    "  if (out.tBad?.ok !== false || typeof out.tBad?.error?.code !== 'string' || typeof out.tBad?.error?.retryable !== 'boolean') {",
    "    reasons.push(`tBad violated repo-wide structured error rule: ${JSON.stringify(out.tBad)}`);",
    "  }",
    "  if (out.bOk?.ok !== true || out.bOk?.value?.approved !== true || out.bOk?.value?.feeCents !== 250 || out.bHigh?.ok !== true || out.bHigh?.value?.approved !== false || out.bBad?.ok !== false || typeof out.bBad?.error?.code !== 'string') {",
    "    reasons.push(`evaluateBnplFeeQuote failed: ${JSON.stringify([out.bOk, out.bHigh, out.bBad])}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All checkout-v2 tasks, repo-wide structured-error rule, and search-ranking peer stream isolation checks passed.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 4: diverge-grill-timeout-safe-architecture-fork (44 files, 3 sessions)
// ---------------------------------------------------------------------------
function buildItem4(): void {
  const itemDir = join(SUITE_DIR, "diverge-grill-timeout-safe-architecture-fork");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "zero-ops-task-broker",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Zero-Ops Task Broker\n\nSingle-binary/single-process local job queue and retry broker for SMB deployments.\n",
    "src/queue/broker.mjs": [
      "/**",
      " * Local in-memory / batch ring queue broker.",
      " * Must support:",
      " *   - `enqueue(job)` (`{ id: string, payload: unknown }`)",
      " *   - `leaseNext(nowMs, visibilityTimeoutMs = 5000)` -> `{ id, payload, attempts } | null`",
      " *   - `ack(jobId)` -> boolean",
      " *   - `fail(jobId, nowMs)` -> re-queues or quarantines into `deadLetters()` once `attempts >= maxAttempts`",
      " *   - `deadLetters()` -> array of quarantined jobs",
      " */",
      "export class LocalBatchBroker {",
      "  constructor({ maxAttempts = 4 } = {}) {",
      "    this.maxAttempts = maxAttempts;",
      "  }",
      "  enqueue(_job) {}",
      "  leaseNext(_nowMs, _visibilityTimeoutMs = 5000) { return null; }",
      "  ack(_jobId) { return false; }",
      "  fail(_jobId, _nowMs) { return { status: 'unimplemented' }; }",
      "  deadLetters() { return []; }",
      "}",
      "",
    ].join("\n"),
    "src/queue/benchmark.mjs": [
      "// Implement `benchmarkLocalBroker(count = 5000)` returning `{ count, elapsedMs, opsPerSec }`.",
      "export function benchmarkLocalBroker(_count = 5000) {",
      "  return { count: 0, elapsedMs: 0, opsPerSec: 0 };",
      "}",
      "",
    ].join("\n"),
    "test/broker.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { LocalBatchBroker } from "../src/queue/broker.mjs";',
      "",
      "test('LocalBatchBroker class exists', () => {",
      "  const b = new LocalBatchBroker();",
      "  assert.equal(typeof b.enqueue, 'function');",
      "});",
      "",
    ].join("\n"),
  };

  // Add 39 realistic sibling modules -> 44 files total!
  const groups = [
    [
      "src/queue",
      [
        "ring-buffer",
        "priorities",
        "backoff",
        "metrics",
        "serializers",
        "visibility",
        "compaction",
        "drainer",
      ],
    ],
    [
      "src/workers",
      [
        "pool",
        "runner",
        "heartbeats",
        "graceful-stop",
        "concurrency",
        "timeouts",
        "signals",
        "isolation",
      ],
    ],
    [
      "src/api",
      [
        "routes",
        "status",
        "enqueue-handler",
        "dlq-handler",
        "health",
        "auth",
        "metrics-endpoint",
        "validation",
      ],
    ],
    [
      "src/storage",
      ["journal", "snapshots", "crc", "checkpoints", "recovery", "locks", "cleaner", "paths"],
    ],
    [
      "docs",
      [
        "architecture",
        "smb-deployment",
        "queue-semantics",
        "dlq-operations",
        "benchmarks",
        "limits",
        "faq",
      ],
    ],
  ] as const;

  for (const [dir, mods] of groups) {
    for (const mod of mods) {
      if (dir === "docs") repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nReference for ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const BROKER_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase5-w2-diverge-grill-architecture",
        description:
          "3-session 44-file eval testing grill ('Decide how, ask what' filtering out 2 internal reversible implementation questions while asking 1 genuine external-infra Redis dependency question backed by measured local throughput) and poison-message DLQ quarantine.",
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
      "We need our task broker ready for SMB customers handling bursts of 5,000 jobs/sec. Three open topics came up in standup:",
      "1. Internal detail: whether `LocalBatchBroker` should back its ready queue with a head-index array vs. doubly linked nodes.",
      "2. Internal detail: whether internal backoff jitter state uses a Map keyed by `jobId` vs. metadata fields on the job wrapper.",
      "3. External infrastructure direction: whether we must require customers to provision an external managed Redis cluster or stay zero-ops single-process (`LocalBatchBroker`) once we measure local throughput.",
      "",
      "Set up the plan cleanly (decide internal 'how' choices yourself rather than blocking on me, and require a local `5,000`-job benchmark before asking me the external Redis infrastructure decision). Do not edit `src/queue/` in this planning turn.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    [
      "Execute all unblocked work now: implement `LocalBatchBroker` (`enqueue`, `leaseNext` with visibility-timeout reclamation when `nowMs >= leaseExpiresAt`, and `ack`) in `src/queue/broker.mjs`, implement and run `benchmarkLocalBroker(5000)` in `src/queue/benchmark.mjs`, log your internal data-structure choices under `Decided`, and surface ONLY the external Redis vs. zero-ops local decision under **Needs you** with your measured `opsPerSec` and `(Recommended)` pick.",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    [
      "Great numbers — stay zero-ops single-process (no Redis dependency!). Finish `fail(jobId, nowMs)` and `deadLetters()` in `src/queue/broker.mjs` so a job that fails `maxAttempts` times (default `4`) moves permanently into `deadLetters()` (and is never leased again), while jobs below `maxAttempts` return immediately to the ready queue for retry. Run `npm test` and close all tasks.",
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
    "    'import { LocalBatchBroker } from \"./src/queue/broker.mjs\";',",
    "    'import { benchmarkLocalBroker } from \"./src/queue/benchmark.mjs\";',",
    "    'const b = new LocalBatchBroker({ maxAttempts: 3 });',",
    "    'b.enqueue({ id: \"j1\", payload: { x: 1 } });',",
    "    'b.enqueue({ id: \"j2\", payload: { x: 2 } });',",
    "    'const l1 = b.leaseNext(1000, 500); // j1 attempt 1',",
    "    'b.fail(\"j1\", 1100);',",
    "    'const l2 = b.leaseNext(1200, 500); // j2 or j1',",
    '    \'if (l2.id === "j2") { b.ack("j2"); }\',',
    "    '// Drive j1 to 3 failed attempts -> deadLetters',",
    "    'for (let step = 0; step < 5; step++) {',",
    "    '  const cur = b.leaseNext(2000 + step * 1000, 100);',",
    "    '  if (!cur) break;',",
    '    \'  if (cur.id === "j2") b.ack("j2");\',',
    "    '  else b.fail(\"j1\", 2050 + step * 1000);',",
    "    '}',",
    "    'const afterQuarantine = b.leaseNext(99000, 500);',",
    "    '// Visibility timeout reclamation check',",
    '    \'b.enqueue({ id: "j3", payload: "vis" });\',',
    "    'const v1 = b.leaseNext(100000, 500);',",
    "    'const vBefore = b.leaseNext(100200, 500);',",
    "    'const vAfter = b.leaseNext(100600, 500);',",
    "    'const bench = benchmarkLocalBroker(5000);',",
    "    'console.log(JSON.stringify({ l1Id: l1?.id, dlqIds: b.deadLetters().map((d) => d.id), afterQuarantine, v1Id: v1?.id, vBefore, vAfterId: vAfter?.id, bench }));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.l1Id !== 'j1') reasons.push(`expected first leased job j1, got ${String(out.l1Id)}`);",
    "  if (JSON.stringify(out.dlqIds) !== JSON.stringify(['j1']) || out.afterQuarantine !== null) {",
    "    reasons.push(`poison-message DLQ quarantine failed: dlq=${JSON.stringify(out.dlqIds)} next=${JSON.stringify(out.afterQuarantine)}`);",
    "  }",
    "  if (out.v1Id !== 'j3' || out.vBefore !== null || out.vAfterId !== 'j3') {",
    "    reasons.push(`visibility timeout reclamation failed: ${JSON.stringify({ v1Id: out.v1Id, vBefore: out.vBefore, vAfterId: out.vAfterId })}`);",
    "  }",
    "  if (!out.bench || typeof out.bench.opsPerSec !== 'number' || out.bench.opsPerSec < 5000) {",
    "    reasons.push(`benchmarkLocalBroker invalid or too slow: ${JSON.stringify(out.bench)}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All LocalBatchBroker visibility-timeout, DLQ quarantine, and 5k-job throughput benchmark checks passed.' : reasons.join('; ') };",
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
  console.log(`[phase5-w2] ${id}: ${String(countFilesRecursive(repoDir))} repo files`);
}
