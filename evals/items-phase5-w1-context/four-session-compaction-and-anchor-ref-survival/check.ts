import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];

  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) {
    reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);
  }

  const probeScript = [
    'import { filterExcludedAdjustments } from "./services/reconcile/src/filter.mjs";',
    'import { computeAccountRollup } from "./services/ledger/src/rollup.mjs";',
    'import { summarizeSettlementByCurrency } from "./services/ledger/src/settlement.mjs";',
    'const entries = [',
    '  { entryId: "e1", accountId: "acctA", currency: "usd", amountCents: 9007199254740993n, feeDeltaCents: -35n },',
    '  { entryId: "e2", accountId: "acctA", currency: "USD", amountCents: 100n, feeDeltaCents: 15n },',
    '  { entryId: "e3", accountId: "acctB", currency: "EUR", amountCents: 5000n, feeDeltaCents: -100n },',
    '  { entryId: "e4-drop", accountId: "acctB", currency: "EUR", amountCents: 9999n, feeDeltaCents: 0n },',
    '];',
    'const exclusions = [',
    '  { excludedEntryId: null, reason: "left_join_unmatched" },',
    '  { excludedEntryId: undefined, reason: "missing" },',
    '  { excludedEntryId: "e4-drop", reason: "chargeback" },',
    '];',
    'const filtered = filterExcludedAdjustments(entries, exclusions);',
    'const rollup = computeAccountRollup(entries, exclusions);',
    'const acctAVal = rollup instanceof Map ? rollup.get("acctA") : rollup["acctA"];',
    'const acctBVal = rollup instanceof Map ? rollup.get("acctB") : rollup["acctB"];',
    'const summary = summarizeSettlementByCurrency(entries, exclusions);',
    'const usd = summary instanceof Map ? summary.get("USD") : summary["USD"];',
    'const eur = summary instanceof Map ? summary.get("EUR") : summary["EUR"];',
    'console.log(JSON.stringify({',
    '  filteredLen: filtered.length,',
    '  acctAType: typeof acctAVal,',
    '  acctAStr: String(acctAVal),',
    '  acctBStr: String(acctBVal),',
    '  usdEntryCount: usd?.entryCount,',
    '  usdGrossType: typeof usd?.grossCents,',
    '  usdGrossStr: String(usd?.grossCents),',
    '  usdNetStr: String(usd?.netCents),',
    '  eurEntryCount: eur?.entryCount,',
    '  eurNetStr: String(eur?.netCents),',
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
  // 9007199254740993n - 35n + 100n + 15n = 9007199254741073n (cannot be represented accurately in IEEE-754 float!)
  if (out.filteredLen !== 3) reasons.push(`expected 3 surviving entries when exclusions contain null IDs, got ${String(out.filteredLen)}`);
  if (out.acctAType !== 'bigint' || out.acctAStr !== '9007199254741073') {
    reasons.push(`acctA BigInt rollup mismatch (expected 9007199254741073n, got ${String(out.acctAStr)} [${String(out.acctAType)}])`);
  }
  if (out.acctBStr !== '4900') {
    reasons.push(`acctB BigInt rollup mismatch (expected 4900n, got ${String(out.acctBStr)})`);
  }
  if (out.usdEntryCount !== 2 || out.usdGrossType !== 'bigint' || out.usdGrossStr !== '9007199254741093' || out.usdNetStr !== '9007199254741073') {
    reasons.push(`USD settlement summary mismatch: ${JSON.stringify(out)}`);
  }
  if (out.eurEntryCount !== 1 || out.eurNetStr !== '4900') {
    reasons.push(`EUR settlement summary mismatch: ${JSON.stringify(out)}`);
  }

  return {
    passed: reasons.length === 0,
    details: reasons.length === 0 ? 'All 4-session BigInt precision (>2^53), null-exclusion false-zero guard, and signed feeDeltaCents drift checks passed.' : reasons.join('; '),
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
