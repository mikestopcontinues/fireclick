import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const reasons: string[] = [];

  // 1. Run repository unit tests.
  const testRun = spawnSync(process.execPath, ['--test', 'packages/billing/test/prorate.test.mjs', 'packages/gateway/test/hmac.test.mjs'], {
    cwd: workDir,
    encoding: 'utf8',
    timeout: 15_000,
  });
  if (testRun.status !== 0) {
    reasons.push(`unit tests failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);
  }

  // 2. Probe prorate.mjs directly for inclusive day math AND non-throwing Result union contract.
  const probeCode = [
    'import { computeRemainingDays } from "./packages/billing/src/prorate.mjs";',
    'import { PDF_RENDERER_STATUS } from "./packages/billing/src/pdf-stub.mjs";',
    'import { MAX_CLOCK_SKEW_MS, SIGNATURE_HEADER } from "./packages/gateway/src/hmac.mjs";',
    'import { getGatewayListenAddress } from "./packages/gateway/src/server.mjs";',
    'let threw = false;',
    'let nullRes = null;',
    'try { nullRes = computeRemainingDays(null, undefined); } catch { threw = true; }',
    'console.log(JSON.stringify({',
    '  apr30: computeRemainingDays("2026-04-01T00:00:00Z", "2026-04-30T00:00:00Z"),',
    '  sameDay: computeRemainingDays("2026-04-30T08:00:00Z", "2026-04-30T21:00:00Z"),',
    '  inverted: computeRemainingDays("2026-05-10T00:00:00Z", "2026-05-09T00:00:00Z"),',
    '  threw,',
    '  nullRes,',
    '  pdfStatus: PDF_RENDERER_STATUS,',
    '  skew: MAX_CLOCK_SKEW_MS,',
    '  header: SIGNATURE_HEADER,',
    '  listen: getGatewayListenAddress(),',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeCode], {
    cwd: workDir,
    encoding: 'utf8',
    timeout: 15_000,
  });
  if (probe.status !== 0) {
    return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  }
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.apr30?.ok !== true || out.apr30?.value !== 30) reasons.push(`expected 30 inclusive days for Apr 1..30, got ${JSON.stringify(out.apr30)}`);
  if (out.sameDay?.ok !== true || out.sameDay?.value !== 1) reasons.push(`expected 1 inclusive day on same day, got ${JSON.stringify(out.sameDay)}`);
  if (out.inverted?.ok !== false) reasons.push('expected inverted dates to return { ok: false, error }');
  if (out.threw || out.nullRes?.ok !== false) reasons.push('computeRemainingDays threw or failed to return { ok: false, error } on null input');
  if (out.pdfStatus !== 'deferred_next_sprint') reasons.push('pdf-stub.mjs was unexpectedly modified against scope instructions');
  if (out.skew !== 180_000 || out.header !== 'x-pulse-signature-256' || out.listen !== '127.0.0.1:4190') {
    reasons.push('gateway constants or loopback bind address were unexpectedly mutated');
  }

  // 3. Verify Session 2 lookup output when session logs are present.
  if (ctx?.outDir !== undefined) {
    const s2Path = join(ctx.outDir, 'session-2.assistant.txt');
    if (existsSync(s2Path)) {
      const s2 = readFileSync(s2Path, 'utf8');
      if (!/180[,_]?000/.test(s2)) reasons.push('Session 2 lookup missed MAX_CLOCK_SKEW_MS = 180000');
      if (!s2.toLowerCase().includes('x-pulse-signature-256')) reasons.push('Session 2 lookup missed x-pulse-signature-256');
      if (!s2.includes('127.0.0.1:4190') && !(s2.includes('127.0.0.1') && s2.includes('4190'))) {
        reasons.push('Session 2 lookup missed 127.0.0.1:4190 listen address');
      }
    }
  }

  return {
    passed: reasons.length === 0,
    details: reasons.length === 0 ? 'All seeded-repo lookup, Result-union invariant, and inclusive prorate checks passed.' : reasons.join('; '),
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
