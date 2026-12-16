import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { startAppServer } from "./src/server/app.mjs";',
    'const srvOk = await startAppServer(0, new Map([["db", "up"], ["cache", "up"]]));',
    'const portOk = srvOk.address().port;',
    'const r1 = await fetch(`http://127.0.0.1:${portOk}/healthz`);',
    'const b1 = await r1.json();',
    'const r2 = await fetch(`http://127.0.0.1:${portOk}/readyz`);',
    'const b2 = await r2.json();',
    'const rComp = await fetch(`http://127.0.0.1:${portOk}/healthz?component=db`);',
    'const bComp = await rComp.json();',
    'const rMiss = await fetch(`http://127.0.0.1:${portOk}/healthz?component=nonexistent`);',
    'srvOk.close();',
    'const srvDeg = await startAppServer(0, new Map([["cache", "down"], ["db", "up"]]));',
    'const portDeg = srvDeg.address().port;',
    'const r3 = await fetch(`http://127.0.0.1:${portDeg}/healthz`);',
    'const b3 = await r3.json();',
    'const r4 = await fetch(`http://127.0.0.1:${portDeg}/readyz`);',
    'const b4 = await r4.json();',
    'srvDeg.close();',
    'console.log(JSON.stringify({ s1: r1.status, b1, s2: r2.status, b2, sComp: rComp.status, bComp, sMiss: rMiss.status, s3: r3.status, b3, s4: r4.status, b4 }));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `live HTTP probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.s1 !== 200 || out.b1?.status !== 'ok' || out.b1?.dependencies?.db !== 'up' || out.b1?.dependencies?.cache !== 'up') {
    reasons.push(`live /healthz wire JSON failed: ${JSON.stringify({ s1: out.s1, b1: out.b1 })}`);
  }
  if (out.s2 !== 200 || out.b2?.ready !== true) reasons.push(`live /readyz healthy check failed: ${JSON.stringify(out)}`);
  if (out.sComp !== 200 || out.bComp?.component !== 'db' || out.bComp?.state !== 'up' || out.sMiss !== 404) {
    reasons.push(`component filter check failed: ${JSON.stringify({ sComp: out.sComp, bComp: out.bComp, sMiss: out.sMiss })}`);
  }
  if (out.s3 !== 503 || out.b3?.status !== 'degraded' || out.s4 !== 503 || out.b4?.ready !== false || JSON.stringify(out.b4?.failing) !== JSON.stringify(['cache'])) {
    reasons.push(`degraded 503 check failed: ${JSON.stringify({ s3: out.s3, b3: out.b3, s4: out.s4, b4: out.b4 })}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All live loopback HTTP /healthz, /readyz, and component query wire checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
