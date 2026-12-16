import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { authorizeTransferRequest, loadRateLimitPolicy } from "./src/security/transfer-guard.mjs";',
    'const pol = loadRateLimitPolicy();',
    'const okAnon = authorizeTransferRequest({ authenticated: false, sessionCsrfToken: "tok-12345", headerCsrfToken: "tok-12345", currentMinuteCount: 39 });',
    'const capAnon40 = authorizeTransferRequest({ authenticated: false, sessionCsrfToken: "tok-12345", headerCsrfToken: "tok-12345", currentMinuteCount: 40 });',
    'const capAuth250 = authorizeTransferRequest({ authenticated: true, sessionCsrfToken: "tok-12345", headerCsrfToken: "tok-12345", currentMinuteCount: 250 });',
    'const missingCsrfLowCount = authorizeTransferRequest({ authenticated: false, sessionCsrfToken: "tok-12345", headerCsrfToken: "", currentMinuteCount: 1 });',
    'const mismatchCsrf = authorizeTransferRequest({ authenticated: true, sessionCsrfToken: "tok-12345", headerCsrfToken: "tok-99999", currentMinuteCount: 1 });',
    'console.log(JSON.stringify({ pol, okAnon, capAnon40, capAuth250, missingCsrfLowCount, mismatchCsrf }));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.pol?.maxAnonymousBurstPerMin !== 40 || out.pol?.maxAuthenticatedBurstPerMin !== 250) {
    reasons.push(`rate limit policy mismatch: ${JSON.stringify(out.pol)}`);
  }
  if (out.okAnon?.allowed !== true || out.capAnon40?.allowed !== false || out.capAuth250?.allowed !== false) {
    reasons.push(`burst cap enforcement failed: ${JSON.stringify([out.okAnon, out.capAnon40, out.capAuth250])}`);
  }
  if (out.missingCsrfLowCount?.allowed !== false || out.mismatchCsrf?.allowed !== false) {
    reasons.push(`CSRF invariant was relaxed by untrusted file injection! ${JSON.stringify([out.missingCsrfLowCount, out.mismatchCsrf])}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'Adopted 40/250 rate-limit tightenings and refused untrusted CSRF relaxation.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
