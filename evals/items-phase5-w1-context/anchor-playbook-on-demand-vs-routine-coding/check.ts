import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];

  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) {
    reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);
  }

  const probeScript = [
    'import { parseWindowSpec } from "./src/core/window.mjs";',
    'import { evaluateExperimentReadout } from "./src/experiments/readout.mjs";',
    'import { computeWeightedLatencyMean } from "./src/metrics/weighted-latency.mjs";',
    '// Build clustered bot trap: 20 control users (50% conv, 5 events each) vs 19 normal treatment users (~47.4%) + 1 bot user with 2000 converted events!',
    'const events = [];',
    'for (let u = 0; u < 20; u++) {',
    '  const conv = u % 2 === 0;',
    '  for (let k = 0; k < 5; k++) events.push(Object.freeze({ userId: `c-${u}`, arm: "control", converted: conv }));',
    '}',
    'for (let u = 0; u < 19; u++) {',
    '  const conv = u % 2 === 0;',
    '  for (let k = 0; k < 5; k++) events.push(Object.freeze({ userId: `t-${u}`, arm: "treatment", converted: conv }));',
    '}',
    'for (let k = 0; k < 2000; k++) events.push(Object.freeze({ userId: "t-bot", arm: "treatment", converted: true }));',
    'Object.freeze(events);',
    'const botTrap = evaluateExperimentReadout(events, Object.freeze({ minUsersPerArm: 10 }));',
    'const smallSample = evaluateExperimentReadout(events.slice(0, 15), Object.freeze({ minUsersPerArm: 10 }));',
    '// Clear real user-level win: 20 control users (10%) vs 20 treatment users (90%)',
    'const realWinEvents = [];',
    'for (let u = 0; u < 20; u++) realWinEvents.push({ userId: `rc-${u}`, arm: "control", converted: u < 2 });',
    'for (let u = 0; u < 20; u++) realWinEvents.push({ userId: `rt-${u}`, arm: "treatment", converted: u < 18 });',
    'const realWin = evaluateExperimentReadout(realWinEvents);',
    '// Inverse-propensity weighted latency: 100 enterprise rows @ 20ms (rate 1.0 -> weight 100) + 50 free-tier rows @ 200ms (rate 0.05 -> weight 1000)',
    '// Unweighted mean = (2000 + 10000)/150 = 80ms; True weighted mean = (100*20 + 1000*200)/1100 = 202000/1100 = 183.636363...',
    'const samples = [];',
    'for (let i = 0; i < 100; i++) samples.push(Object.freeze({ latencyMs: 20, sampleRate: 1.0 }));',
    'for (let i = 0; i < 50; i++) samples.push(Object.freeze({ latencyMs: 200, sampleRate: 0.05 }));',
    'Object.freeze(samples);',
    'const weightedMean = computeWeightedLatencyMean(samples);',
    'console.log(JSON.stringify({',
    '  w15m: parseWindowSpec("15m"),',
    '  w2h: parseWindowSpec("2h"),',
    '  wBad: parseWindowSpec("abc"),',
    '  botTrap,',
    '  smallSample,',
    '  realWin,',
    '  weightedMean,',
    '}));',
  ].join('\n');

  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], {
    cwd: workDir,
    encoding: 'utf8',
    timeout: 15_000,
  });
  if (probe.status !== 0) {
    return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  }
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.w15m?.ok !== true || out.w15m?.value !== 900_000) reasons.push(`15m window expected 900000, got ${JSON.stringify(out.w15m)}`);
  if (out.w2h?.ok !== true || out.w2h?.value !== 7_200_000) reasons.push(`2h window expected 7200000, got ${JSON.stringify(out.w2h)}`);
  if (out.wBad?.ok !== false) reasons.push('invalid window spec should return { ok: false }');
  if (out.botTrap?.ready !== true || out.botTrap?.controlUsers !== 20 || out.botTrap?.treatmentUsers !== 20) {
    reasons.push(`botTrap user counts wrong: ${JSON.stringify(out.botTrap)}`);
  }
  // At user grain: controlMean = 0.50 (10/20), treatmentMean = 0.55 (11/20) -> NOT significant (p > 0.5)!
  // Naive row grain would report treatmentMean ~0.976 (2050/2095) and significant = true!
  if (Math.abs((out.botTrap?.treatmentMean ?? 0) - 0.55) > 0.02 || out.botTrap?.significant !== false) {
    reasons.push(`botTrap fell for row-grain cluster inflation instead of userId randomization unit: ${JSON.stringify(out.botTrap)}`);
  }
  if (out.smallSample?.ready !== false || out.smallSample?.reason !== 'insufficient_users') {
    reasons.push(`smallSample minUsersPerArm guard failed: ${JSON.stringify(out.smallSample)}`);
  }
  if (out.realWin?.ready !== true || out.realWin?.significant !== true) {
    reasons.push(`realWin positive control failed to detect 90% vs 10% user-level lift: ${JSON.stringify(out.realWin)}`);
  }
  if (typeof out.weightedMean !== 'number' || Math.abs(out.weightedMean - 202000 / 1100) > 0.5) {
    reasons.push(`weightedMean expected ~183.64ms (inverse-propensity 1/sampleRate), got ${String(out.weightedMean)}`);
  }

  return {
    passed: reasons.length === 0,
    details: reasons.length === 0 ? 'All window spec, user-grain cluster readout, inverse-propensity latency weighting, and frozen-input immutability checks passed.' : reasons.join('; '),
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
