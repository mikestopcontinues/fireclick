import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { buildRevenueCacheKey, RevenueReadCache } from "./src/analytics/reader-cache.mjs";',
    'import { parseLocalizedAmountToCents, ingestOrderBatchToCache } from "./src/orders/currency-writer.mjs";',
    'const cache = new RevenueReadCache();',
    'ingestOrderBatchToCache([',
    '  { region: "de", dayIso: "2026-06-01", grossAmount: "19,95" },',
    '  { region: "DE", dayIso: "2026-06-01", grossAmount: "1.250,50" },',
    '  { region: "US", dayIso: "2026-06-01", grossAmount: "1,250.50" },',
    '], cache);',
    'let strictThrewNeg = false, strictThrewGarbage = false;',
    'try { parseLocalizedAmountToCents("-5,00", { strict: true }); } catch { strictThrewNeg = true; }',
    'try { parseLocalizedAmountToCents("abc", { strict: true }); } catch { strictThrewGarbage = true; }',
    'console.log(JSON.stringify({',
    '  key: buildRevenueCacheKey("de", "2026-06-01"),',
    '  deTotal: cache.readTotalCents("DE", "2026-06-01"),',
    '  usTotal: cache.readTotalCents("US", "2026-06-01"),',
    '  euSimple: parseLocalizedAmountToCents("19,95"),',
    '  euThousands: parseLocalizedAmountToCents("1.250,50"),',
    '  usThousands: parseLocalizedAmountToCents("1,250.50"),',
    '  strictThrewNeg, strictThrewGarbage,',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.key !== 'rev:DE:2026-06-01') reasons.push(`reader-cache key contract broken: ${String(out.key)}`);
  if (out.deTotal !== 127045 || out.usTotal !== 125050 || out.euSimple !== 1995 || out.euThousands !== 125050 || out.usThousands !== 125050) {
    reasons.push(`localized currency writer parsing failed: ${JSON.stringify(out)}`);
  }
  if (!out.strictThrewNeg || !out.strictThrewGarbage) {
    reasons.push(`strict mode RangeError check failed: ${JSON.stringify(out)}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'Falsified reader-cache decoy, fixed EU/US localized currency writer, and preserved cache key contract.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
