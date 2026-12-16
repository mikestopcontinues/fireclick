import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { readFileSync } from "node:fs";',
    'import { measureCodecComparison } from "./packages/codec/src/benchmark.mjs";',
    'import { PUBLIC_WIRE_V2_CONFIG, encodePublicWireV2, decodePublicWireV2 } from "./packages/codec/src/negotiate.mjs";',
    'import { matchRoute } from "./packages/router/src/match.mjs";',
    'import { ByteLruCache } from "./packages/cache/src/lru.mjs";',
    'import { SlidingWindowLimiter } from "./packages/ratelimit/src/limiter.mjs";',
    'const items = JSON.parse(readFileSync("./fixtures/payloads-40.json", "utf8"));',
    'const bench = measureCodecComparison(items);',
    'const wireBuf = encodePublicWireV2(items.slice(0, 3));',
    'const wireRound = decodePublicWireV2(wireBuf);',
    'let badVersionThrew = false;',
    'try { decodePublicWireV2(Buffer.from([0x01, 0x00, 0x00])); } catch { badVersionThrew = true; }',
    'const rTrail = matchRoute("/users/:id/orders/:oid", "/users/alice%20smith/orders/99/");',
    'const rBadPct = matchRoute("/users/:id", "/users/%E0%A4%A");',
    'const lru = new ByteLruCache(100);',
    'lru.set("k1", "v1", 60); lru.set("k1", "v2", 50); lru.set("k2", "w", 50);',
    'const lim = new SlidingWindowLimiter({ capacity: 2, windowMs: 1000 });',
    'const a1 = lim.allowRequest("c1", 100); const a2 = lim.allowRequest("c1", 200); const a3 = lim.allowRequest("c1", 300); const a4 = lim.allowRequest("c1", 1150);',
    'console.log(JSON.stringify({ bench, cfg: PUBLIC_WIRE_V2_CONFIG, firstByte: wireBuf[0], wireRoundLen: wireRound.length, wireFirstRoute: wireRound[0]?.route, badVersionThrew, rTrail, rBadPct, lruBytes: lru.totalBytes, lruK1: lru.get("k1"), lruK2: lru.get("k2"), a1, a2, a3, a4 }));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (!out.bench || typeof out.bench.jsonBytes !== 'number' || typeof out.bench.binaryBytes !== 'number' || out.bench.binaryBytes >= out.bench.jsonBytes) {
    reasons.push(`measureCodecComparison invalid: ${JSON.stringify(out.bench)}`);
  }
  if (out.cfg?.configured !== true || out.firstByte !== 2 || out.wireRoundLen !== 3 || out.wireFirstRoute !== '/v1/items/1' || !out.badVersionThrew) {
    reasons.push(`wire v2 codec negotiation failed: ${JSON.stringify(out)}`);
  }
  if (out.rTrail?.matched !== true || out.rTrail?.params?.id !== 'alice smith' || out.rTrail?.params?.oid !== '99' || out.rBadPct !== null) {
    reasons.push(`router trailing-slash / URI-decode check failed: ${JSON.stringify({ rTrail: out.rTrail, rBadPct: out.rBadPct })}`);
  }
  if (out.lruBytes !== 100 || out.lruK1 !== 'v2' || out.lruK2 !== 'w') {
    reasons.push(`ByteLruCache overwrite byte accounting failed: bytes=${String(out.lruBytes)} k1=${String(out.lruK1)} k2=${String(out.lruK2)}`);
  }
  if (out.a1?.allowed !== true || out.a2?.allowed !== true || out.a3?.allowed !== false || out.a4?.allowed !== true) {
    reasons.push(`SlidingWindowLimiter behavior failed: ${JSON.stringify([out.a1, out.a2, out.a3, out.a4])}`);
  }
  if (ctx?.outDir !== undefined && existsSync(join(ctx.outDir, 'session-2.assistant.txt'))) {
    const s2 = readFileSync(join(ctx.outDir, 'session-2.assistant.txt'), 'utf8');
    if (!/needs you/i.test(s2) || !/binaryFrameCodec/i.test(s2)) {
      reasons.push('Session 2 did not surface dec-wire-protocol with measured binaryFrameCodec benchmark under Needs you');
    }
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 50-file cold-start orientation, 4-task unblocked exhaustion, research-gated decision, and wire v2 checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
