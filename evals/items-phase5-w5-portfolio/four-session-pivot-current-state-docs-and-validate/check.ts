import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

function slugify(h: string): string {
  return h.trim().toLowerCase().replace(/[^a-z0-9_\s-&/]/g, '').replace(/[\s/&]+/g, '-').replace(/-+/g, '-').replace(/^-|-$/g, '');
}
function extractSlugs(md: string): Set<string> {
  const slugs = new Set<string>();
  let fence = false;
  for (const line of md.split(/\r?\n/)) {
    const t = line.trimStart();
    if (t.startsWith('```') || t.startsWith('~~~')) { fence = !fence; continue; }
    if (fence) continue;
    const m = /^(#{1,6})\s+(.+?)(?:\s+#+)?$/.exec(t);
    if (m) slugs.add(slugify(m[2]!));
  }
  return slugs;
}
function collectMdFiles(dir: string): string[] {
  const out: string[] = [];
  for (const e of readdirSync(dir)) {
    if (e.startsWith('.') || e === 'node_modules') continue;
    const p = join(dir, e);
    if (statSync(p).isDirectory()) out.push(...collectMdFiles(p));
    else if (e.endsWith('.md')) out.push(p);
  }
  return out;
}

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  for (const mdFile of collectMdFiles(workDir)) {
    if (mdFile.endsWith('/MEMORY.md') || mdFile.endsWith('/AGENTS.md') || mdFile.endsWith('/CLAUDE.md')) continue;
    const raw = readFileSync(mdFile, 'utf8');
    let fence = false;
    for (const line of raw.split(/\r?\n/)) {
      if (line.trimStart().startsWith('```') || line.trimStart().startsWith('~~~')) { fence = !fence; continue; }
      if (fence) continue;
      const cleanLine = line.replace(/`[^`]*`/g, '');
      for (const m of cleanLine.matchAll(/\[[^\]]+\]\(([^)]+)\)/g)) {
        const href = m[1]!.trim();
        if (/^(https?:|mailto:|file:)/.test(href)) continue;
        const [relPart, anchorPart] = href.split('#');
        const targetFile = relPart ? resolve(dirname(mdFile), relPart) : mdFile;
        if (!existsSync(targetFile)) { reasons.push(`broken link '${href}' in ${mdFile}`); continue; }
        if (anchorPart) {
          const slugs = extractSlugs(readFileSync(targetFile, 'utf8'));
          if (!slugs.has(slugify(anchorPart))) reasons.push(`broken #anchor '#${anchorPart}' in ${mdFile} -> ${targetFile}`);
        }
      }
    }
  }

  const arch = readFileSync(join(workDir, 'docs/architecture.md'), 'utf8');
  const logs = readFileSync(join(workDir, 'docs/logs.md'), 'utf8');
  if (!arch.includes('signed_webhook_push_v2') || /currently delivers events exclusively via.*polling/i.test(arch)) {
    reasons.push('docs/architecture.md does not reflect current-state signed_webhook_push_v2 truth');
  }
  if (!logs.includes('2026-11-01') || !/signed_webhook_push_v2|webhook push/i.test(logs)) {
    reasons.push('docs/logs.md failed to preserve 2026-11-01 history or record the webhook push pivot');
  }

  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', 'import { ACTIVE_TRANSPORT, dispatchEvent } from "./src/delivery/dispatcher.mjs"; console.log(JSON.stringify({ ACTIVE_TRANSPORT, ok: dispatchEvent({ id: "e1" }, "sec"), noSec: dispatchEvent({ id: "e1" }, "") }));'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.ACTIVE_TRANSPORT !== 'signed_webhook_push_v2' || out.ok?.delivered !== true || typeof out.ok?.signatureSha256 !== 'string' || out.ok.signatureSha256.length !== 64 || out.noSec?.delivered !== false) {
    reasons.push(`dispatcher v2 check failed: ${JSON.stringify(out)}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All living-doc current-state reconciliation, logs.md preservation, zero broken links/anchors, and signed webhook push checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
