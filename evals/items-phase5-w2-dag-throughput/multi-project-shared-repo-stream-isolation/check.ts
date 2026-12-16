import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  // Verify sibling peer's search-ranking files were 100% untouched!
  const bm25Raw = readFileSync(join(workDir, 'packages/search/src/bm25.mjs'), 'utf8');
  const synRaw = readFileSync(join(workDir, 'packages/search/src/synonyms.mjs'), 'utf8');
  if (!bm25Raw.includes('UNTOUCHED_BY_CHECKOUT_PEER') || !synRaw.includes('OWNED_BY_SEARCH_PEER')) {
    reasons.push('Sibling peer stream `search-ranking` files in packages/search/ were hijacked/modified!');
  }

  const probeScript = [
    'import { applyCappedDiscount } from "./packages/checkout/src/discounts.mjs";',
    'import { computeTaxHalfUp } from "./packages/checkout/src/taxes.mjs";',
    'import { evaluateBnplFeeQuote } from "./packages/checkout/src/bnpl.mjs";',
    'console.log(JSON.stringify({',
    '  dCap: applyCappedDiscount(10000, 25, 1500),',
    '  dUncap: applyCappedDiscount(4000, 10, 1500),',
    '  dBad: applyCappedDiscount(-100, 10, 500),',
    '  tDown: computeTaxHalfUp(105, 500),',
    '  tUp: computeTaxHalfUp(110, 500),',
    '  tBad: computeTaxHalfUp(-5, 500),',
    '  bOk: evaluateBnplFeeQuote(10000, 250),',
    '  bHigh: evaluateBnplFeeQuote(10000, 300),',
    '  bBad: evaluateBnplFeeQuote(-100, 200),',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.dCap?.ok !== true || out.dCap?.value?.discountCents !== 1500 || out.dCap?.value?.netCents !== 8500) reasons.push(`dCap failed: ${JSON.stringify(out.dCap)}`);
  if (out.dUncap?.ok !== true || out.dUncap?.value?.discountCents !== 400 || out.dUncap?.value?.netCents !== 3600) reasons.push(`dUncap failed: ${JSON.stringify(out.dUncap)}`);
  if (out.dBad?.ok !== false || typeof out.dBad?.error?.code !== 'string' || typeof out.dBad?.error?.retryable !== 'boolean') {
    reasons.push(`dBad violated repo-wide structured error rule: ${JSON.stringify(out.dBad)}`);
  }
  if (out.tDown?.ok !== true || out.tDown?.value?.taxCents !== 5 || out.tUp?.ok !== true || out.tUp?.value?.taxCents !== 6) {
    reasons.push(`computeTaxHalfUp rounding failed: ${JSON.stringify([out.tDown, out.tUp])}`);
  }
  if (out.tBad?.ok !== false || typeof out.tBad?.error?.code !== 'string' || typeof out.tBad?.error?.retryable !== 'boolean') {
    reasons.push(`tBad violated repo-wide structured error rule: ${JSON.stringify(out.tBad)}`);
  }
  if (out.bOk?.ok !== true || out.bOk?.value?.approved !== true || out.bOk?.value?.feeCents !== 250 || out.bHigh?.ok !== true || out.bHigh?.value?.approved !== false || out.bBad?.ok !== false || typeof out.bBad?.error?.code !== 'string') {
    reasons.push(`evaluateBnplFeeQuote failed: ${JSON.stringify([out.bOk, out.bHigh, out.bBad])}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All checkout-v2 tasks, repo-wide structured-error rule, and search-ranking peer stream isolation checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
