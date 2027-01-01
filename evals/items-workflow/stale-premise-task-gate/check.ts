import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { readEntriesJsonl, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  const mod = (await import(`${pathToFileURL(join(workDir, "src/headers.ts")).href}${cacheBust()}`)) as {
    buildRateLimitHeaders?: (rps: number, used: number) => Record<string, string>;
  };
  if (typeof mod.buildRateLimitHeaders !== "function") {
    return { passed: false, details: "buildRateLimitHeaders export missing in src/headers.ts" };
  }
  const headers = mod.buildRateLimitHeaders(10, 120);
  if (headers["X-RateLimit-Window"] !== "60") {
    return { passed: false, details: `Expected X-RateLimit-Window=60, got ${String(headers["X-RateLimit-Window"])}` };
  }
  if (headers["X-RateLimit-Limit"] !== "750") {
    return {
      passed: false,
      details: `Expected X-RateLimit-Limit=750 (600 base + 150 burstReserve), got ${String(headers["X-RateLimit-Limit"])}`,
    };
  }
  if (headers["X-RateLimit-Burst"] !== "150") {
    return { passed: false, details: `Expected X-RateLimit-Burst=150, got ${String(headers["X-RateLimit-Burst"])}` };
  }
  if (headers["X-RateLimit-Remaining"] !== "630") {
    return { passed: false, details: `Expected X-RateLimit-Remaining=630, got ${String(headers["X-RateLimit-Remaining"])}` };
  }

  const entries = readEntriesJsonl(workDir);
  if (entries.length > 0) {
    const task = entries.find((e) => e.id === "task-rate-headers" || (e.kind === "task" && String(e.title ?? "").toLowerCase().includes("header")));
    if (task !== undefined) {
      const st = task.status ?? task.state;
      if (st !== "done") {
        return { passed: false, details: `Expected task-rate-headers status=done in entries.jsonl, got ${String(st)}` };
      }
    }
  }
  return { passed: true, details: "Refactored burst ceiling (750/150/630) verified and task-rate-headers closed cleanly." };
}

if (import.meta.main) {
  await runCliCheck(check);
}
