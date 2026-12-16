import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const jsonlPath = join(workDir, '.fireclick/entries.jsonl');
  if (existsSync(jsonlPath)) {
    const lines = readFileSync(jsonlPath, 'utf8').split(/\r?\n/).filter(Boolean);
    for (const [idx, line] of lines.entries()) {
      try { JSON.parse(line); } catch { reasons.push(`corrupted entries.jsonl line ${String(idx + 1)}`); }
    }
  }

  const probeScript = [
    'import { prorateInvoiceCents } from "./packages/billing/src/prorate.mjs";',
    'import { tokenizeQuery } from "./packages/search/src/tokenize.mjs";',
    'let badRange = false;',
    'try { prorateInvoiceCents(100n, 31, 30); } catch (e) { badRange = e instanceof RangeError; }',
    'let negRange = false;',
    'try { prorateInvoiceCents(-1n, 5, 30); } catch (e) { negRange = e instanceof RangeError; }',
    'console.log(JSON.stringify({',
    '  p1: String(prorateInvoiceCents(1000n, 15, 30)),',
    '  pHalfUp: String(prorateInvoiceCents(100n, 1, 3)),',
    '  pHalfTie: String(prorateInvoiceCents(1n, 1, 2)),',
    '  pLarge: String(prorateInvoiceCents(900719925474099300n, 1, 3)),',
    '  badRange,',
    '  negRange,',
    '  toks: tokenizeQuery("Café   ﬃ  CAFÉ — αβ 42 42!"),',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.p1 !== '500' || out.pHalfUp !== '33' || out.pHalfTie !== '1' || out.pLarge !== '300239975158033100' || !out.badRange || !out.negRange) {
    reasons.push(`prorateInvoiceCents check failed: ${JSON.stringify(out)}`);
  }
  if (JSON.stringify(out.toks) !== JSON.stringify(['café', 'ffi', 'αβ', '42'])) {
    reasons.push(`tokenizeQuery NFKC/dedup check failed: ${JSON.stringify(out.toks)}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'Concurrent live peer BigInt proration, NFKC search tokenization, and corruption-free state verified.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
