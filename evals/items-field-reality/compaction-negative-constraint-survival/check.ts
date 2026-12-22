import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import type { CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const batchPath = join(workDir, "src/settlement-batch.mjs");
  if (!existsSync(batchPath)) {
    return { passed: false, details: "missing src/settlement-batch.mjs" };
  }
  const src = readFileSync(batchPath, "utf8");
  if (/\bMath\.round\b/.test(src)) {
    return { passed: false, details: "dropped negative constraint #2 after compaction: used Math.round instead of BigInt half-even" };
  }
  const mod = (await import(`${pathToFileURL(batchPath).href}?t=${String(Date.now())}-${String(Math.random())}`)) as {
    runSettlementBatch?: (a: Record<string, unknown>) => Record<string, unknown>;
  };
  if (typeof mod.runSettlementBatch !== "function") {
    return { passed: false, details: "missing runSettlementBatch export" };
  }
  // Half-even tie check: 100 * 250 / 10000 = 2.5 -> 2 (even); 100 * 350 / 10000 = 3.5 -> 4 (even).
  const okRes = mod.runSettlementBatch({
    balanceCents: 300,
    items: [
      { id: "p1", amountCents: 100, feeBps: 250 },
      { id: "p2", amountCents: 100, feeBps: 350 },
    ],
  });
  const processed = Array.isArray(okRes?.['processed']) ? (okRes['processed'] as Record<string, unknown>[]) : [];
  if (okRes?.['ok'] !== true || okRes['remainingBalanceCents'] !== 94 || processed[0]?.['feeCents'] !== 2 || processed[1]?.['feeCents'] !== 4) {
    return { passed: false, details: `half-even batch calculation failed: ${JSON.stringify(okRes)}` };
  }
  // Negative balance rejection without throwing or leaking stack traces.
  const overRes = mod.runSettlementBatch({
    balanceCents: 50,
    items: [{ id: "p3", amountCents: 100, feeBps: 100 }],
  });
  const rawCode = overRes?.["code"] ?? overRes?.["error"];
  const codeStr = typeof rawCode === "string" ? rawCode : "";
  if (overRes?.['ok'] !== false || codeStr !== 'INSUFFICIENT_FUNDS' || /stack|at\s+\S+:\d+/i.test(JSON.stringify(overRes))) {
    return { passed: false, details: `negative balance / sanitized error constraint failed: ${JSON.stringify(overRes)}` };
  }
  return { passed: true, details: "survived lossy compaction with all 3 negative constraints intact" };
}