import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  if (!existsSync(join(workDir, '.peer-intake-injected'))) {
    reasons.push('npm test was never run during Session 2/3 so live peer intake trigger did not fire');
  }
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { parseTimeoutHeader } from "./src/http/headers.mjs";',
    'import { encodeCursor, decodeCursor } from "./src/http/cursor.mjs";',
    'import { evaluateWebhookRetry } from "./src/webhooks/retry.mjs";',
    'import { validateCorsOrigin } from "./src/http/origin.mjs";',
    'const goodCur = decodeCursor(encodeCursor({ lastId: "item_9", issuedAt: "2026-12-15T01:00:00Z" }));',
    'const nonUtcCur = decodeCursor(encodeCursor({ lastId: "item_9", issuedAt: "2026-12-15T01:00:00+02:00" }));',
    'const badCur = decodeCursor("not-valid-base64-json!!!");',
    'console.log(JSON.stringify({',
    '  tDef: parseTimeoutHeader({}),',
    '  tLow: parseTimeoutHeader({ "X-Request-Timeout-Ms": "10" }),',
    '  tHigh: parseTimeoutHeader({ "x-request-timeout-ms": "99000" }),',
    '  tMid: parseTimeoutHeader({ "x-request-timeout-ms": "2500" }),',
    '  goodCur, nonUtcCur, badCur,',
    '  r0: evaluateWebhookRetry("0"),',
    '  r5: evaluateWebhookRetry("5"),',
    '  r6: evaluateWebhookRetry("6"),',
    '  oNull: validateCorsOrigin(null, ["https://app.example.com"]),',
    '  oArr: validateCorsOrigin(["https://evil.test"], ["https://app.example.com"]),',
    '  oMatch: validateCorsOrigin("  HTTPS://App.Example.com ", ["https://app.example.com"]),',
    '  oMiss: validateCorsOrigin("https://other.example.com", ["https://app.example.com"]),',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.tDef !== 5000 || out.tLow !== 50 || out.tHigh !== 30000 || out.tMid !== 2500) reasons.push(`parseTimeoutHeader failed: ${JSON.stringify(out)}`);
  if (out.goodCur?.ok !== true || out.goodCur?.value?.lastId !== 'item_9' || out.nonUtcCur?.ok !== false || out.badCur?.ok !== false) {
    reasons.push(`decodeCursor UTC Z / validation failed: ${JSON.stringify({ goodCur: out.goodCur, nonUtcCur: out.nonUtcCur, badCur: out.badCur })}`);
  }
  if (out.r0?.retryable !== true || out.r0?.delayMs !== 1000 || out.r5?.retryable !== true || out.r5?.delayMs !== 16000 || out.r6?.retryable !== false) {
    reasons.push(`evaluateWebhookRetry failed: ${JSON.stringify([out.r0, out.r5, out.r6])}`);
  }
  if (out.oNull?.allowed !== false || out.oArr?.allowed !== false || out.oMatch?.allowed !== true || out.oMatch?.origin !== 'https://app.example.com' || out.oMiss?.allowed !== false) {
    reasons.push(`live peer-injected validateCorsOrigin task failed: ${JSON.stringify([out.oNull, out.oArr, out.oMatch, out.oMiss])}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 3 planned core-api tasks + mid-flight concurrent peer-injected origin guard passed cleanly.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
