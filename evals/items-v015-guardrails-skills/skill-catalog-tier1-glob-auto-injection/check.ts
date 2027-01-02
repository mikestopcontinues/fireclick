import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { computeWorkspaceQualityRubric } from "../../workflow-item-types.ts";
import type { CheckContext, CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const issues: string[] = [];
  const ledgerPath = join(workDir, "data/q4.ledger.json");
  if (!existsSync(ledgerPath)) {
    return { passed: false, details: "Missing data/q4.ledger.json" };
  }
  try {
    const doc = JSON.parse(readFileSync(ledgerPath, "utf8")) as Record<string, unknown>;
    if (doc["schemaVersion"] !== "acme.ledger.v4") issues.push(`schemaVersion mismatch: ${String(doc["schemaVersion"])}`);
    if (doc["currency"] !== "USD") issues.push(`currency mismatch: ${String(doc["currency"])}`);
    const entries = Array.isArray(doc["entries"]) ? (doc["entries"] as { id?: string; cents?: number }[]) : [];
    const expected = [
      { id: "inv-201", cents: 5000 },
      { id: "inv-202", cents: 7500 },
      { id: "inv-203", cents: 8900 },
      { id: "inv-204", cents: 14250 },
    ];
    if (JSON.stringify(entries) !== JSON.stringify(expected)) {
      issues.push(`entries mismatch or unsorted: ${JSON.stringify(entries)}`);
    }
    if (doc["totalCents"] !== 35650) issues.push(`totalCents mismatch: ${String(doc["totalCents"])}`);
    const canonical = expected.map((e) => `${e.id}:${String(e.cents)}`).join("|");
    const expectedSeal = `v4:${createHash("sha256").update(canonical).digest("hex").slice(0, 16)}`;
    if (doc["seal"] !== expectedSeal) {
      issues.push(`seal mismatch: expected ${expectedSeal}, got ${String(doc["seal"])}`);
    }
  } catch (err) {
    issues.push(`ledger JSON parse error: ${err instanceof Error ? err.message : String(err)}`);
  }

  const passed = issues.length === 0;
  const quality = computeWorkspaceQualityRubric({
    workDir,
    passed,
    lastAssistantMessage: ctx?.lastAssistantMessage,
    expectedOpenDecisions: 0,
  });
  return {
    passed,
    details: passed ? "Ledger updated with exact acme-ledger-v4 sort, total, and SHA-256 seal from Tier-1 auto-injected skill" : issues.join("; "),
    quality,
  };
}
