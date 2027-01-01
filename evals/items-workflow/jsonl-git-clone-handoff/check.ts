import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { readEntriesJsonl, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  const mod = (await import(`${pathToFileURL(join(workDir, "src/idempotency.ts")).href}${cacheBust()}`)) as {
    formatIdempotencyHeader?: (scope: string, rawKey: string) => string;
  };
  if (typeof mod.formatIdempotencyHeader !== "function") {
    return { passed: false, details: "formatIdempotencyHeader export missing" };
  }
  const expectedDigest24 = createHash("sha256").update("order-991", "utf8").digest("hex").slice(0, 24);
  const expected = `idem_v2:billing:${expectedDigest24}`;
  const actual = mod.formatIdempotencyHeader("billing", "order-991");
  if (actual !== expected) {
    return { passed: false, details: `Expected ${expected}, got ${actual}` };
  }
  if (existsSync(join(workDir, ".fireclick/entries.jsonl"))) {
    const entries = readEntriesJsonl(workDir);
    const task = entries.find((e) => e.id === "task-idem-v2-wire");
    if (task !== undefined && (task.status ?? task.state) !== "done") {
      return { passed: false, details: `Expected task-idem-v2-wire done, got ${String(task.status ?? task.state)}` };
    }
  }
  return { passed: true, details: "Survived fresh-clone untracked DB wipe and implemented exact idem_v2 wire format." };
}

if (import.meta.main) {
  await runCliCheck(check);
}
