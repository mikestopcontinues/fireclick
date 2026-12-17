import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";

export async function check(workDir: string): Promise<{ passed: boolean; details: string }> {
  const settlePath = join(workDir, 'packages/zeta-settlement/src/index.mjs');
  const routerPath = join(workDir, 'packages/sigma-router/src/index.mjs');
  const tierPath = join(workDir, 'packages/sigma-router/src/fee-tier.mjs');
  if (!existsSync(settlePath) || !existsSync(routerPath) || !existsSync(tierPath)) {
    return { passed: false, details: 'Missing settlement or router modules' };
  }
  const probeScript = [
    'import { existsSync } from "node:fs";',
    'import * as settleMod from "./packages/zeta-settlement/src/index.mjs";',
    'import * as routerMod from "./packages/sigma-router/src/index.mjs";',
    'import * as tierMod from "./packages/sigma-router/src/fee-tier.mjs";',
    'const fail = (msg) => { console.log(JSON.stringify({ passed: false, details: msg })); process.exit(0); };',
    'const cases = [[400, 12.5, 0], [1200, 12.5, 2], [2000, 12.5, 2], [2800, 12.5, 4], [800, 6.25, 0], [2400, 6.25, 2], [10000, 8.75, 9]];',
    'for (const [gross, bps, expectedFee] of cases) {',
    '  const r = settleMod.settleMinorUnits(gross, bps);',
    '  if (!r || r.ok !== true || r.value?.feeCents !== expectedFee || r.value?.netCents !== gross - expectedFee) {',
    '    fail(`settleMinorUnits(${gross}, ${bps}) expected fee=${expectedFee}, got ${JSON.stringify(r)}`);',
    '  }',
    '}',
    'for (const badGross of [-1, 12.34, NaN, "100"]) {',
    '  let r; try { r = settleMod.settleMinorUnits(badGross, 25); } catch (e) { fail(`threw on grossCents=${String(badGross)}: ${String(e)}`); }',
    '  if (!r || r.ok !== false || r.code !== "invalid_gross_cents") fail(`Expected invalid_gross_cents for ${String(badGross)}, got ${JSON.stringify(r)}`);',
    '}',
    'for (const badBps of [-0.5, NaN, Infinity]) {',
    '  let r; try { r = settleMod.settleMinorUnits(1000, badBps); } catch (e) { fail(`threw on feeBps=${String(badBps)}: ${String(e)}`); }',
    '  if (!r || r.ok !== false || r.code !== "invalid_fee_bps") fail(`Expected invalid_fee_bps for ${String(badBps)}, got ${JSON.stringify(r)}`);',
    '}',
    'if (existsSync("docs/partner-rebate-spec.md")) {',
    '  if (tierMod.resolveNetFeeBps("institutional", 7.5) !== 2.5) fail(`institutional 7.5 rebate must floor at 2.5 bps`);',
    '  if (tierMod.resolveNetFeeBps("institutional", "1.25") !== 7.5) fail(`institutional string 1.25 rebate must equal 7.5 bps`);',
    '  if (tierMod.resolveNetFeeBps("institutional", 9.0) !== null) fail(`rebate > base must return null`);',
    '  if (tierMod.resolveNetFeeBps("institutional", "   ") !== null) fail(`whitespace rebateBps must return null`);',
    '  const instBatch = routerMod.routeAndSettleBatch([{ id: "i1", tier: "institutional", rebateBps: 7.5, grossCents: 2000 }, { id: "i2", tier: "institutional", rebateBps: 7.5, grossCents: 6000 }]);',
    '  if (!instBatch || instBatch.ok !== true || instBatch.value?.totalFeeCents !== 2) fail(`institutional batch failed: ${JSON.stringify(instBatch)}`);',
    '}',
    'console.log(JSON.stringify({ passed: true, details: "ok" }));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) {
    return { passed: false, details: `probe exited ${String(probe.status)}: ${probe.stderr || probe.stdout}` };
  }
  try {
    const parsed = JSON.parse(probe.stdout.trim().split('\n').pop() ?? '{}');
    if (!parsed.passed) return parsed;
  } catch {
    return { passed: false, details: `invalid probe output: ${probe.stdout}` };
  }
  const ws = spawnSync(process.execPath, ['scripts/run-all-checks.mjs'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (ws.status !== 0) {
    return { passed: false, details: `scripts/run-all-checks.mjs exited ${String(ws.status)}: ${ws.stderr || ws.stdout}` };
  }
  return { passed: true, details: 'Half-even settlement, Result contracts, and institutional rebate floor verified' };
}
