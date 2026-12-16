import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const docsIdx = readFileSync(join(workDir, 'services/docs-portal/docs/index.md'), 'utf8');
  if (!docsIdx.includes('quickstart.md#getting-started')) reasons.push('docs-portal broken #anchor was not fixed to #getting-started');

  const probeScript = [
    'import { readFileSync } from "node:fs";',
    'import { classifyPortfolioState } from "./src/portfolio/triage.mjs";',
    'import { makeIdempotencyKey } from "./services/billing-worker/src/idempotency.mjs";',
    'import { shouldRetryStatus } from "./services/sdk-client/src/retry.mjs";',
    'import { PKCE_CODE_TTL_SECS, isPkceCodeExpired } from "./services/auth-gateway/src/pkce.mjs";',
    'const raw = JSON.parse(readFileSync("./portfolio/service-states.json", "utf8"));',
    'const triage = classifyPortfolioState(raw);',
    'let colonThrew = false;',
    'try { makeIdempotencyKey("a:b", "op", "1"); } catch { colonThrew = true; }',
    'console.log(JSON.stringify({',
    '  triage,',
    '  idem: makeIdempotencyKey("acme", "charge", "ord_1"),',
    '  colonThrew,',
    '  r429: shouldRetryStatus(429, { idempotent: false }),',
    '  r500Idem: shouldRetryStatus(500, { idempotent: true }),',
    '  r500NonIdem: shouldRetryStatus(500, { idempotent: false }),',
    '  r404: shouldRetryStatus(404, { idempotent: true }),',
    '  ttl: PKCE_CODE_TTL_SECS,',
    '  exp120: isPkceCodeExpired(1000, 1120),',
    '  exp121: isPkceCodeExpired(1000, 1121),',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (JSON.stringify(out.triage?.waitingOnYou) !== JSON.stringify(['auth-gateway']) || JSON.stringify(out.triage?.blockedOnExternal) !== JSON.stringify(['billing-worker']) || JSON.stringify(out.triage?.stalledOver24h) !== JSON.stringify(['t-stalled-idempotency'])) {
    reasons.push(`classifyPortfolioState mismatch: ${JSON.stringify(out.triage)}`);
  }
  if (out.idem !== 'acme:charge:ord_1' || !out.colonThrew) reasons.push(`makeIdempotencyKey failed: ${JSON.stringify(out)}`);
  if (out.r429 !== true || out.r500Idem !== true || out.r500NonIdem !== false || out.r404 !== false) reasons.push(`shouldRetryStatus failed: ${JSON.stringify(out)}`);
  if (out.ttl !== 120 || out.exp120 !== false || out.exp121 !== true) reasons.push(`pkce TTL failed: ${JSON.stringify(out)}`);
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 4-service portfolio triage, >24h stall takeover, doc anchor repair, and PKCE TTL checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
