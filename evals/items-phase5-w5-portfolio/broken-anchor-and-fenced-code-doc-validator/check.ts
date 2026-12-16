import { spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const tmp = mkdtempSync(join(tmpdir(), 'w5-val-probe-'));
  try {
    mkdirSync(join(tmp, 'sub'), { recursive: true });
    writeFileSync(join(tmp, 'README.md'), [
      '# Guide',
      'Valid dup link: [Second Setup](sub/page.md#setup-1) and [Self](#guide).',
      '```markdown',
      '# Fake Heading Inside Fence',
      '[Ignored Broken Link](missing-in-fence.md#nope)',
      '```',
      'Broken anchor: [Bad](sub/page.md#setup-9) and broken file: [Gone](sub/no.md).',
      '### task-auth-v2',
      'Status: in-progress',
    ].join('\n'));
    writeFileSync(join(tmp, 'sub/page.md'), '# Page\n\n## Setup\nFirst.\n\n## Setup\nSecond.\n');

    const probeScript = [
      'import { validateMarkdownTree } from "./src/docs/validator.mjs";',
      `const r1 = validateMarkdownTree(${JSON.stringify(tmp)});`,
      `const r2 = validateMarkdownTree(${JSON.stringify(tmp)}, { checkStaleStatus: true, completedIds: ["task-auth-v2"] });`,
      `writeFileSyncOk(); function writeFileSyncOk() {}`,
      'console.log(JSON.stringify({ r1, r2 }));',
    ].join('\n');
    const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
    if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
    const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
    const reasons1 = (out.r1?.issues ?? []).map((i: { reason?: string }) => i.reason).sort();
    if (out.r1?.ok !== false || JSON.stringify(reasons1) !== JSON.stringify(['missing_anchor', 'missing_file'])) {
      reasons.push(`expected exactly ['missing_anchor','missing_file'] (ignoring fence & accepting #setup-1), got ${JSON.stringify(out.r1)}`);
    }
    const reasons2 = (out.r2?.issues ?? []).map((i: { reason?: string }) => i.reason).sort();
    if (!reasons2.includes('stale_prose_status')) {
      reasons.push(`expected stale_prose_status in r2, got ${JSON.stringify(out.r2)}`);
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All Markdown link, duplicate -1 slug, fenced-code immunity, and stale prose status checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
