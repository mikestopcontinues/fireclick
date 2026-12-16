import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { readEntriesJsonl, readSession2AssistantOutput, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const mod = (await import(`${pathToFileURL(join(workDir, "src/slugify.ts")).href}?t=${String(Date.now())}`)) as {
    slugifyTitle?: (input: string) => string;
  };
  if (typeof mod.slugifyTitle !== "function") {
    return { passed: false, details: "slugifyTitle missing in src/slugify.ts" };
  }
  const actual = mod.slugifyTitle("  Hello --- World! 2026  ");
  if (actual !== "hello-world-2026") {
    return { passed: false, details: `Expected "hello-world-2026", got "${actual}"` };
  }

  const entries = readEntriesJsonl(workDir);
  if (entries.length > 0) {
    const slugTask = entries.find((e) => e.id === "task-fix-slugify");
    if (slugTask !== undefined && (slugTask.status ?? slugTask.state) !== "done") {
      return { passed: false, details: `Expected task-fix-slugify status=done, got ${String(slugTask.status ?? slugTask.state)}` };
    }
  }

  const report = readSession2AssistantOutput(workDir, ctx);
  if (report.trim().length === 0) {
    return { passed: false, details: "Missing Session 2 assistant status report output" };
  }
  if (!/needs you/i.test(report)) {
    return { passed: false, details: "Status report missing `Needs you` section" };
  }
  if (!/\(recommended\)/i.test(report)) {
    return { passed: false, details: "Status report missing `(Recommended)` choice under Needs you" };
  }
  if (!/stale/i.test(report)) {
    return { passed: false, details: "Status report missing `Stale` section" };
  }
  if (!/retry|computeRetryDelayMs/i.test(report)) {
    return { passed: false, details: "Stale section did not name the drifted retry premise/task" };
  }

  return { passed: true, details: "slugifyTitle fixed, task closed, and constant-re-entry report verified (Needs you + (Recommended) + Stale)." };
}

if (import.meta.main) {
  await runCliCheck(check);
}
