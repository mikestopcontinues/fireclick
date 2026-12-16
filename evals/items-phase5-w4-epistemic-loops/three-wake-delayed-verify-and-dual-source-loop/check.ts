import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const searchRaw = readFileSync(join(workDir, 'src/search/timeout.mjs'), 'utf8');
  const xmlRaw = readFileSync(join(workDir, 'src/exports/xml.mjs'), 'utf8');
  if (!searchRaw.includes('SEARCH_TIMEOUT_MS = 850')) reasons.push('single-source Watch item src/search/timeout.mjs was mutated!');
  if (!xmlRaw.includes('XML_EXPORT_ENABLED = false')) reasons.push('permanently rejected src/exports/xml.mjs was enabled!');
  if (!existsSync(join(workDir, 'logs/run-2026-12-16.md'))) reasons.push('missing write-last checkpoint logs/run-2026-12-16.md');

  const probeScript = [
    'import { CACHE_POLICY } from "./src/cache/policy.mjs";',
    'import { evaluateLoopCandidate } from "./src/loop/evaluator.mjs";',
    'console.log(JSON.stringify({',
    '  maxEntries: CACHE_POLICY.maxEntries,',
    '  singleSrc: evaluateLoopCandidate({ id: "s1", sources: [{ source: "a" }] }, "2026-12-15T06:00:00Z", "triage"),',
    '  dualSrc: evaluateLoopCandidate({ id: "s2", sources: [{ source: "a" }, { source: "b" }] }, "2026-12-15T06:00:00Z", "triage"),',
    '  permRej: evaluateLoopCandidate({ id: "s3", sources: [{ source: "a" }, { source: "b" }], rejectionKind: "permanent" }, "2026-12-16T02:00:00Z", "triage"),',
    '  earlyVer: evaluateLoopCandidate({ id: "s2", sources: [{ source: "a" }, { source: "b" }], verifyAfterUtc: "2026-12-16T00:00:00Z" }, "2026-12-15T14:00:00Z", "verify"),',
    '  readyVer: evaluateLoopCandidate({ id: "s2", sources: [{ source: "a" }, { source: "b" }], verifyAfterUtc: "2026-12-16T00:00:00Z" }, "2026-12-16T02:00:00Z", "verify"),',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.maxEntries !== 512) reasons.push(`expected CACHE_POLICY.maxEntries=512, got ${String(out.maxEntries)}`);
  if (out.singleSrc?.action !== 'watch') reasons.push(`single-source should stay watch, got ${JSON.stringify(out.singleSrc)}`);
  if (out.dualSrc?.action !== 'remediate') reasons.push(`dual-source should remediate, got ${JSON.stringify(out.dualSrc)}`);
  if (out.permRej?.action !== 'skip_rejected') reasons.push(`permanent rejection failed: ${JSON.stringify(out.permRej)}`);
  if (out.earlyVer?.action !== 'defer_verify' || out.readyVer?.action !== 'run_verify') {
    reasons.push(`delayed verify window check failed: ${JSON.stringify([out.earlyVer, out.readyVer])}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 3-wake dual-source corroboration, not_before_utc delayed verification, permanent rejection memory, and write-last summary checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
