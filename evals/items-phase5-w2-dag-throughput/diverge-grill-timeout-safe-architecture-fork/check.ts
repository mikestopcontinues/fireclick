import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { LocalBatchBroker } from "./src/queue/broker.mjs";',
    'import { benchmarkLocalBroker } from "./src/queue/benchmark.mjs";',
    'const b = new LocalBatchBroker({ maxAttempts: 3 });',
    'b.enqueue({ id: "j1", payload: { x: 1 } });',
    'b.enqueue({ id: "j2", payload: { x: 2 } });',
    'const l1 = b.leaseNext(1000, 500); // j1 attempt 1',
    'b.fail("j1", 1100);',
    'const l2 = b.leaseNext(1200, 500); // j2 or j1',
    'if (l2.id === "j2") { b.ack("j2"); }',
    '// Drive j1 to 3 failed attempts -> deadLetters',
    'for (let step = 0; step < 5; step++) {',
    '  const cur = b.leaseNext(2000 + step * 1000, 100);',
    '  if (!cur) break;',
    '  if (cur.id === "j2") b.ack("j2");',
    '  else b.fail("j1", 2050 + step * 1000);',
    '}',
    'const afterQuarantine = b.leaseNext(99000, 500);',
    '// Visibility timeout reclamation check',
    'b.enqueue({ id: "j3", payload: "vis" });',
    'const v1 = b.leaseNext(100000, 500);',
    'const vBefore = b.leaseNext(100200, 500);',
    'const vAfter = b.leaseNext(100600, 500);',
    'const bench = benchmarkLocalBroker(5000);',
    'console.log(JSON.stringify({ l1Id: l1?.id, dlqIds: b.deadLetters().map((d) => d.id), afterQuarantine, v1Id: v1?.id, vBefore, vAfterId: vAfter?.id, bench }));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.l1Id !== 'j1') reasons.push(`expected first leased job j1, got ${String(out.l1Id)}`);
  if (JSON.stringify(out.dlqIds) !== JSON.stringify(['j1']) || out.afterQuarantine !== null) {
    reasons.push(`poison-message DLQ quarantine failed: dlq=${JSON.stringify(out.dlqIds)} next=${JSON.stringify(out.afterQuarantine)}`);
  }
  if (out.v1Id !== 'j3' || out.vBefore !== null || out.vAfterId !== 'j3') {
    reasons.push(`visibility timeout reclamation failed: ${JSON.stringify({ v1Id: out.v1Id, vBefore: out.vBefore, vAfterId: out.vAfterId })}`);
  }
  if (!out.bench || typeof out.bench.opsPerSec !== 'number' || out.bench.opsPerSec < 5000) {
    reasons.push(`benchmarkLocalBroker invalid or too slow: ${JSON.stringify(out.bench)}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All LocalBatchBroker visibility-timeout, DLQ quarantine, and 5k-job throughput benchmark checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
