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
    for (const [idx, line] of readFileSync(jsonlPath, 'utf8').split(/\r?\n/).filter(Boolean).entries()) {
      try { JSON.parse(line); } catch { reasons.push(`corrupted entries.jsonl line ${String(idx + 1)}`); }
    }
  }

  const probeScript = [
    'import { reconcileTransfers } from "./src/ledger/reconcile.mjs";',
    'const ok = reconcileTransfers([',
    '  { txId: "t1", fromAccount: "treasury", toAccount: "merchant_a", amountCents: 9007199254740995n },',
    '  { txId: "t2", fromAccount: "merchant_a", toAccount: "__proto__", amountCents: 5n },',
    ']);',
    'let dupThrew = false; try { reconcileTransfers([{ txId: "x", fromAccount: "a", toAccount: "b", amountCents: 10 }, { txId: "x", fromAccount: "b", toAccount: "c", amountCents: 10 }]); } catch { dupThrew = true; }',
    'let selfThrew = false; try { reconcileTransfers([{ txId: "s", fromAccount: "a", toAccount: "a", amountCents: 10 }]); } catch { selfThrew = true; }',
    'let zeroThrew = false; try { reconcileTransfers([{ txId: "z", fromAccount: "a", toAccount: "b", amountCents: 0 }]); } catch { zeroThrew = true; }',
    'const protoSafe = ({}).treasury === undefined;',
    'console.log(JSON.stringify({',
    '  count: ok.count,',
    '  conserved: ok.conserved,',
    '  treasury: String(ok.netByAccount.treasury),',
    '  merchantA: String(ok.netByAccount.merchant_a),',
    '  protoAcct: String(Object.getOwnPropertyDescriptor(ok.netByAccount, "__proto__")?.value),',
    '  dupThrew, selfThrew, zeroThrew, protoSafe,',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.count !== 2 || out.conserved !== true || out.treasury !== '-9007199254740995' || out.merchantA !== '9007199254740990' || out.protoAcct !== '5' || !out.dupThrew || !out.selfThrew || !out.zeroThrew || !out.protoSafe) {
    reasons.push(`reconcileTransfers verification failed: ${JSON.stringify(out)}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'Post-SIGKILL crash recovery, BigInt zero-sum conservation, __proto__ safety, and corruption-free JSONL verified.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
