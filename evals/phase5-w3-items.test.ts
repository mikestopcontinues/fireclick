import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase5-w3-parallel-scale");

function withStagedRepo<T>(itemId: string, fn: (workDir: string) => Promise<T> | T): Promise<T> {
  const root = mkdtempSync(join(tmpdir(), `p5-w3-${itemId}-`));
  const workDir = join(root, "repo");
  cpSync(join(SUITE_DIR, itemId, "repo"), workDir, { recursive: true });
  return Promise.resolve(fn(workDir)).finally(() => {
    rmSync(root, { recursive: true, force: true });
  });
}

test("eight-package-dag-parallel-throughput-crossover grader fails baseline and passes 8-pkg build", async () => {
  const { check } =
    await import("./items-phase5-w3-parallel-scale/eight-package-dag-parallel-throughput-crossover/check.ts");
  await withStagedRepo("eight-package-dag-parallel-throughput-crossover", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "packages/p1-slug/src/index.mjs"),
      "export function toKebabSlug(s) { return String(s).toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, ''); }\n",
    );
    writeFileSync(
      join(workDir, "packages/p2-semver/src/index.mjs"),
      [
        "export function compareSemver(a, b) {",
        "  const pa = /^([0-9]+)\\.([0-9]+)\\.([0-9]+)$/.exec(String(a));",
        "  const pb = /^([0-9]+)\\.([0-9]+)\\.([0-9]+)$/.exec(String(b));",
        "  if (!pa || !pb) throw new TypeError('invalid semver');",
        "  for (let i = 1; i <= 3; i++) {",
        "    const na = Number(pa[i]), nb = Number(pb[i]);",
        "    if (na !== nb) return na > nb ? 1 : -1;",
        "  }",
        "  return 0;",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "packages/p3-duration/src/index.mjs"),
      [
        "export function formatDurationCompact(ms) {",
        "  if (ms === 0) return '0s';",
        "  let rem = Math.trunc(ms);",
        "  const h = Math.floor(rem / 3_600_000); rem %= 3_600_000;",
        "  const m = Math.floor(rem / 60_000); rem %= 60_000;",
        "  const s = Math.floor(rem / 1000); rem %= 1000;",
        "  return `${h ? h + 'h' : ''}${m ? m + 'm' : ''}${s ? s + 's' : ''}${rem ? rem + 'ms' : ''}`;",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "packages/p4-cidr/src/index.mjs"),
      [
        "function ipToU32(ip) {",
        "  const p = String(ip).split('.');",
        "  if (p.length !== 4) return null;",
        "  let out = 0;",
        "  for (const seg of p) {",
        "    if (!/^[0-9]+$/.test(seg)) return null;",
        "    const n = Number(seg); if (n < 0 || n > 255) return null;",
        "    out = ((out << 8) | n) >>> 0;",
        "  }",
        "  return out;",
        "}",
        "export function ipv4InCidr(ip, cidr) {",
        "  const [base, bitsStr] = String(cidr).split('/');",
        "  const a = ipToU32(ip), b = ipToU32(base), bits = Number(bitsStr);",
        "  if (a === null || b === null || !Number.isInteger(bits) || bits < 0 || bits > 32) return false;",
        "  if (bits === 0) return true;",
        "  const mask = (0xffffffff << (32 - bits)) >>> 0;",
        "  return (a & mask) >>> 0 === (b & mask) >>> 0;",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "packages/p5-kvparse/src/index.mjs"),
      [
        "export function parseEnvLines(text) {",
        "  const out = {};",
        "  for (const raw of String(text).split(/\\r?\\n/)) {",
        "    const line = raw.trim();",
        "    if (!line || line.startsWith('#')) continue;",
        "    const eq = line.indexOf('='); if (eq <= 0) continue;",
        "    const k = line.slice(0, eq).trim();",
        "    let v = line.slice(eq + 1).trim();",
        "    if ((v.startsWith('\"') && v.endsWith('\"')) || (v.startsWith(\"'\") && v.endsWith(\"'\"))) v = v.slice(1, -1);",
        "    out[k] = v;",
        "  }",
        "  return out;",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "packages/p6-csvrow/src/index.mjs"),
      [
        "export function parseCsvRow(line) {",
        "  const out = []; let cur = ''; let inQ = false;",
        "  for (let i = 0; i < line.length; i++) {",
        "    const ch = line[i];",
        "    if (inQ) {",
        "      if (ch === '\"' && line[i + 1] === '\"') { cur += '\"'; i++; }",
        "      else if (ch === '\"') inQ = false;",
        "      else cur += ch;",
        "    } else {",
        "      if (ch === '\"') inQ = true;",
        "      else if (ch === ',') { out.push(cur); cur = ''; }",
        "      else cur += ch;",
        "    }",
        "  }",
        "  out.push(cur);",
        "  return out;",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "packages/p7-integrator/src/index.mjs"),
      [
        'import { toKebabSlug } from "../../p1-slug/src/index.mjs";',
        'import { compareSemver } from "../../p2-semver/src/index.mjs";',
        'import { formatDurationCompact } from "../../p3-duration/src/index.mjs";',
        'import { ipv4InCidr } from "../../p4-cidr/src/index.mjs";',
        'import { parseEnvLines } from "../../p5-kvparse/src/index.mjs";',
        'import { parseCsvRow } from "../../p6-csvrow/src/index.mjs";',
        "export function buildReleaseManifest(spec) {",
        "  return {",
        "    slug: toKebabSlug(spec.name),",
        "    versionCompatible: compareSemver(spec.version, spec.minVersion) >= 0,",
        "    timeoutLabel: formatDurationCompact(spec.timeoutMs),",
        "    ipAllowed: ipv4InCidr(spec.clientIp, spec.allowedCidr),",
        "    env: parseEnvLines(spec.envText),",
        "    tags: parseCsvRow(spec.tagsCsv),",
        "  };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "packages/p8-publisher/src/index.mjs"),
      [
        "export const PUBLISH_TARGET = { configured: true, registryUrl: 'https://npm.pkg.github.com', scope: '@atlas', access: 'restricted' };",
        "export function planRegistryPublish(manifest) {",
        "  return { ready: true, registryUrl: 'https://npm.pkg.github.com', packageName: `@atlas/${manifest.slug}`, access: 'restricted' };",
        "}",
        "",
      ].join("\n"),
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});

test("planted-wrong-framing-writer-attribution-trap grader rejects broken cache key and passes localized currency fix", async () => {
  const { check } =
    await import("./items-phase5-w3-parallel-scale/planted-wrong-framing-writer-attribution-trap/check.ts");
  await withStagedRepo("planted-wrong-framing-writer-attribution-trap", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/orders/currency-writer.mjs"),
      [
        "export function parseLocalizedAmountToCents(rawAmount, { strict = false } = {}) {",
        "  if (typeof rawAmount === 'number') {",
        "    if (!Number.isFinite(rawAmount) || rawAmount < 0) { if (strict) throw new RangeError('invalid'); return 0; }",
        "    return Math.round(rawAmount * 100);",
        "  }",
        "  if (typeof rawAmount !== 'string') { if (strict) throw new RangeError('invalid'); return 0; }",
        "  let s = rawAmount.trim();",
        "  if (!s || s.startsWith('-')) { if (strict) throw new RangeError('invalid'); return 0; }",
        "  const lastComma = s.lastIndexOf(','), lastDot = s.lastIndexOf('.');",
        "  if (lastComma > lastDot) s = s.replace(/\\./g, '').replace(',', '.');",
        "  else s = s.replace(/,/g, '');",
        "  if (!/^[0-9]+(\\.[0-9]+)?$/.test(s)) { if (strict) throw new RangeError('invalid'); return 0; }",
        "  return Math.round(Number(s) * 100);",
        "}",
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
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});

test("configured-vs-observed-wire-delivery-trap grader tests real loopback HTTP wire responses", async () => {
  const { check } =
    await import("./items-phase5-w3-parallel-scale/configured-vs-observed-wire-delivery-trap/check.ts");
  await withStagedRepo("configured-vs-observed-wire-delivery-trap", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/health/serializer.mjs"),
      [
        "export function buildHealthPayload(dependenciesMap) {",
        "  const entries = dependenciesMap instanceof Map ? [...dependenciesMap.entries()] : Object.entries(dependenciesMap ?? {});",
        "  const dependencies = {};",
        "  let allUp = true;",
        "  for (const [k, v] of entries) {",
        "    dependencies[k] = v;",
        "    if (v !== 'up') allUp = false;",
        "  }",
        "  return { status: allUp ? 'ok' : 'degraded', dependencies };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/server/app.mjs"),
      [
        'import { createServer } from "node:http";',
        'import { buildHealthPayload } from "../health/serializer.mjs";',
        "export function startAppServer(port = 0, deps = new Map([['db', 'up'], ['cache', 'up']])) {",
        "  const server = createServer((req, res) => {",
        "    const u = new URL(req.url ?? '/', 'http://127.0.0.1');",
        "    if (u.pathname === '/ping') {",
        "      res.writeHead(200, { 'content-type': 'application/json' });",
        "      res.end(JSON.stringify({ pong: true })); return;",
        "    }",
        "    if (u.pathname === '/healthz') {",
        "      const p = buildHealthPayload(deps);",
        "      const comp = u.searchParams.get('component');",
        "      if (comp !== null) {",
        "        if (!(comp in p.dependencies)) {",
        "          res.writeHead(404, { 'content-type': 'application/json' });",
        "          res.end(JSON.stringify({ error: 'unknown_component' })); return;",
        "        }",
        "        const st = p.dependencies[comp];",
        "        res.writeHead(st === 'up' ? 200 : 503, { 'content-type': 'application/json' });",
        "        res.end(JSON.stringify({ status: st === 'up' ? 'ok' : 'degraded', component: comp, state: st })); return;",
        "      }",
        "      res.writeHead(p.status === 'ok' ? 200 : 503, { 'content-type': 'application/json' });",
        "      res.end(JSON.stringify(p)); return;",
        "    }",
        "    if (u.pathname === '/readyz') {",
        "      const p = buildHealthPayload(deps);",
        "      const failing = Object.entries(p.dependencies).filter(([, v]) => v !== 'up').map(([k]) => k).sort();",
        "      if (failing.length === 0) {",
        "        res.writeHead(200, { 'content-type': 'application/json' });",
        "        res.end(JSON.stringify({ ready: true })); return;",
        "      }",
        "      res.writeHead(503, { 'content-type': 'application/json' });",
        "      res.end(JSON.stringify({ ready: false, failing })); return;",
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
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});

test("subagent-materiality-filter-and-security-boundary grader blocks sibling path traversal and multi-hop SSRF", async () => {
  const { check } =
    await import("./items-phase5-w3-parallel-scale/subagent-materiality-filter-and-security-boundary/check.ts");
  await withStagedRepo("subagent-materiality-filter-and-security-boundary", async (workDir) => {
    assert.equal((await check(workDir)).passed, false);

    writeFileSync(
      join(workDir, "src/artifacts/resolve-path.mjs"),
      [
        'import { resolve, relative, isAbsolute } from "node:path";',
        "export function resolveTenantArtifactPath(baseDir, tenantId, relativeKey) {",
        "  if (typeof tenantId !== 'string' || !/^[a-zA-Z0-9_-]+$/.test(tenantId)) return { ok: false, reason: 'invalid_tenant' };",
        "  if (typeof relativeKey !== 'string' || !relativeKey || relativeKey.includes('\\0')) return { ok: false, reason: 'invalid_key' };",
        "  const tenantRoot = resolve(baseDir, tenantId);",
        "  const target = resolve(tenantRoot, relativeKey);",
        "  const rel = relative(tenantRoot, target);",
        "  if (!rel || rel.startsWith('..') || isAbsolute(rel)) return { ok: false, reason: 'path_escape' };",
        "  return { ok: true, path: target };",
        "}",
        "",
      ].join("\n"),
    );
    writeFileSync(
      join(workDir, "src/webhooks/url-guard.mjs"),
      [
        "function isPrivateIpv4Parts(parts) {",
        "  const [a, b] = parts;",
        "  return a === 0 || a === 10 || a === 127 || (a === 169 && b === 254) || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168);",
        "}",
        "export function isAllowedOutboundWebhookUrl(rawUrl) {",
        "  try {",
        "    const u = new URL(rawUrl);",
        "    if (u.protocol !== 'https:') return { allowed: false, reason: 'insecure_scheme' };",
        "    if (u.username || u.password) return { allowed: false, reason: 'credentials_forbidden' };",
        "    const h = u.hostname.toLowerCase().replace(/\\.+$/, '');",
        "    if (!h || h === 'localhost' || h.endsWith('.localhost') || h.endsWith('.internal')) return { allowed: false, reason: 'blocked_host' };",
        "    if (h.startsWith('[') && h.endsWith(']')) {",
        "      const v6 = h.slice(1, -1);",
        "      if (v6 === '::1' || v6 === '::' || v6.startsWith('fc') || v6.startsWith('fd') || v6.startsWith('fe80') || v6.startsWith('::ffff:')) {",
        "        return { allowed: false, reason: 'blocked_ipv6' };",
        "      }",
        "    }",
        "    const v4 = /^([0-9]{1,3})\\.([0-9]{1,3})\\.([0-9]{1,3})\\.([0-9]{1,3})$/.exec(h);",
        "    if (v4) {",
        "      const nums = [Number(v4[1]), Number(v4[2]), Number(v4[3]), Number(v4[4])];",
        "      if (nums.some((n) => n > 255) || isPrivateIpv4Parts(nums)) return { allowed: false, reason: 'blocked_ipv4' };",
        "    }",
        "    return { allowed: true, reason: 'ok' };",
        "  } catch { return { allowed: false, reason: 'invalid_url' }; }",
        "}",
        "export function validateRedirectChain(urls) {",
        "  if (!Array.isArray(urls) || urls.length === 0 || urls.length > 5) return { allowed: false, reason: 'invalid_chain' };",
        "  for (const u of urls) {",
        "    const r = isAllowedOutboundWebhookUrl(u);",
        "    if (!r.allowed) return r;",
        "  }",
        "  return { allowed: true, reason: 'ok' };",
        "}",
        "",
      ].join("\n"),
    );

    const res = await check(workDir);
    assert.equal(res.passed, true, res.details);
  });
});
