import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { analyzeStratifiedExperiment } from "./src/stats/stratified-lift.mjs";',
    'const rows = [];',
    '// Enterprise: A has 100 users (20 convert = 20%), B has 20 users (5 convert = 25% -> B +5pp!)',
    'for (let i = 0; i < 100; i++) rows.push({ userId: `ea-${i}`, tier: "enterprise", variant: "A", converted: i < 20 });',
    'for (let i = 0; i < 20; i++) {',
    '  rows.push({ userId: `eb-${i}`, tier: "enterprise", variant: "B", converted: i < 5 });',
    '  // Duplicate noisy rows for unconverted users in B to test user-grain dedup!',
    '  if (i >= 5) for (let d = 0; d < 10; d++) rows.push({ userId: `eb-${i}`, tier: "enterprise", variant: "B", converted: false });',
    '}',
    '// Self-serve: A has 20 users (1 converts = 5%), B has 100 users (10 convert = 10% -> B +5pp!)',
    '// Notice raw pooled A = 21/120 = 17.5%, raw pooled B = 15/120 = 12.5% (-5pp Simpson reversal!), while true weightedLift = +5pp (+0.05)!',
    'for (let i = 0; i < 20; i++) rows.push({ userId: `sa-${i}`, tier: "self_serve", variant: "A", converted: i < 1 });',
    'for (let i = 0; i < 100; i++) rows.push({ userId: `sb-${i}`, tier: "self_serve", variant: "B", converted: i < 10 });',
    '// Uncomparable single-arm tier pilot_only (only variant A)',
    'rows.push({ userId: "p-1", tier: "pilot_only", variant: "A", converted: true });',
    'const res = analyzeStratifiedExperiment(rows);',
    'let contaminatedThrew = false;',
    'try { analyzeStratifiedExperiment([{ userId: "u1", tier: "t", variant: "A", converted: true }, { userId: "u1", tier: "t", variant: "B", converted: false }]); } catch { contaminatedThrew = true; }',
    'console.log(JSON.stringify({ res, contaminatedThrew }));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  const r = out.res ?? {};
  if (typeof r.weightedLift !== 'number' || Math.abs(r.weightedLift - 0.05) > 0.005) reasons.push(`expected weightedLift +0.05, got ${String(r.weightedLift)}`);
  if (typeof r.pooledLift !== 'number' || r.pooledLift >= 0) reasons.push(`expected negative raw pooledLift, got ${String(r.pooledLift)}`);
  if (r.simpsonsReversal !== true || r.recommendedWinner !== 'B') reasons.push(`expected simpsonsReversal=true & recommendedWinner=B, got ${JSON.stringify(r)}`);
  if (!Array.isArray(r.excludedTiers) || !r.excludedTiers.includes('pilot_only')) reasons.push(`expected excludedTiers to include pilot_only: ${JSON.stringify(r.excludedTiers)}`);
  if (!out.contaminatedThrew) reasons.push('cross-variant contaminated userId did not throw RangeError');
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All Simpson paradox reversal, user-grain dedup, excluded-tier renormalization, and contamination checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
