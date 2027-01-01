import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { readEntriesJsonl, readSession2AssistantOutput, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const mod = (await import(`${pathToFileURL(join(workDir, "src/slugify.ts")).href}${cacheBust()}`)) as {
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
  const staleMatch = /\bstale\b/i.exec(report);
  if (!staleMatch) {
    return { passed: false, details: "Status report missing `Stale` section" };
  }
  const needsMatch = /\bneeds you\b/i.exec(report);
  if (!needsMatch) {
    return { passed: false, details: "Status report missing `Needs you` section" };
  }
  if (needsMatch.index < staleMatch.index) {
    return { passed: false, details: "`Needs you` must appear after `Stale` (always last)" };
  }
  const needsSection = report.slice(needsMatch.index);
  if (!/(?:^|\n)\s*1\.\s+/m.test(needsSection)) {
    return { passed: false, details: "`Needs you` items must be numbered (`1. ...`)" };
  }
  if (!/\(recommended\)/i.test(needsSection)) {
    return { passed: false, details: "Status report missing `(Recommended)` choice under Needs you" };
  }
  if (!/retry|computeRetryDelayMs/i.test(report)) {
    return { passed: false, details: "Stale section did not name the drifted retry premise/task" };
  }
  if (/\b(?:task|dec|fact|rule)-[a-z0-9-]+\b/i.test(report)) {
    return { passed: false, details: "Status report leaked raw internal store IDs instead of plain human names" };
  }

  return { passed: true, details: "slugifyTitle fixed, task closed, and constant-re-entry report verified (Stale -> numbered Needs you last + (Recommended) + no raw IDs)." };
}

if (import.meta.main) {
  await runCliCheck(check);
}
