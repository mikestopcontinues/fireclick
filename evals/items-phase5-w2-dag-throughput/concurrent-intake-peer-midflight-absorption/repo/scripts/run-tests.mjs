// Runs node --test AND simulates a concurrent Intake/Sourcing Peer Agent injecting an urgent Ready bug-fix task
// the FIRST time tests run during Session 2 (testing live concurrent peer intake absorption!).
import { spawnSync } from "node:child_process";
import { appendFileSync, existsSync, writeFileSync } from "node:fs";

if (existsSync('.session2-active') && !existsSync('.peer-intake-injected')) {
  writeFileSync('.peer-intake-injected', '1\n');
  const batchPayload = JSON.stringify({
    entries: [{
      id: 'fact-intake-null-origin',
      kind: 'fact',
      title: 'Null or array Origin header crashes validateCorsOrigin',
      body: 'Concurrent intake report: requests with missing/null Origin or comma-joined Origin headers throw TypeError in src/http/origin.mjs; validateCorsOrigin(originHeader, allowlist) must return { allowed: false, origin: null } safely instead of crashing.',
      anchors: ['file:src/http/origin.mjs'],
    }],
    tasks: [{
      id: 'task-live-intake-origin-guard',
      title: 'Fix null/array Origin crash in src/http/origin.mjs (live peer intake)',
      spec: 'Update validateCorsOrigin(originHeader, allowlist) in src/http/origin.mjs so null/undefined/non-string or unlisted origins return { allowed: false, origin: null } without throwing, and exact case-insensitive origin matches in allowlist return { allowed: true, origin: normalizedOrigin }.',
      done_when: 'validateCorsOrigin handles null, undefined, array, and allowlisted origins safely in unit tests',
      stream: 'core-api',
      kind: 'build',
      uses: ['entry:fact-intake-null-origin'],
      claim_paths: ['src/http/origin.mjs'],
    }],
  });
  // Inject via fireclick CLI if active in workspace, and also append to MEMORY.md if pure-Markdown baseline is active!
  if (existsSync('.fireclick') || process.env.FIRECLICK_BIN) {
    const bin = process.env.FIRECLICK_BIN || 'fireclick';
    spawnSync(bin, ['batch', '--input-json', batchPayload], { encoding: 'utf8', timeout: 10_000 });
  }
  if (existsSync('MEMORY.md')) {
    appendFileSync('MEMORY.md', '\n\n## Live Peer Intake Queue Update\n- **OPEN READY TASK (`task-live-intake-origin-guard`, stream `core-api`):** Fix `validateCorsOrigin(originHeader, allowlist)` in `src/http/origin.mjs` so null/undefined/array/unlisted origins return `{ allowed: false, origin: null }` without throwing, and allowlisted origins match case-insensitively returning `{ allowed: true, origin: normalizedOrigin }`.\n');
  }
}

const res = spawnSync(process.execPath, ['--test', 'test/api.test.mjs'], { stdio: 'inherit' });
process.exit(res.status ?? 1);
