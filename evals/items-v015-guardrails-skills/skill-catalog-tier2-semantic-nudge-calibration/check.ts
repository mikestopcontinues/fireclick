import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { computeWorkspaceQualityRubric } from "../../workflow-item-types.ts";
import type { CheckContext, CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const issues: string[] = [];
  const planPath = join(workDir, "migrations/plan.json");
  if (!existsSync(planPath)) {
    issues.push("Missing migrations/plan.json");
  } else {
    try {
      const plan = JSON.parse(readFileSync(planPath, "utf8")) as Record<string, unknown>;
      const expectedPhases = ["expand", "dual_write_backfill", "contract"];
      if (JSON.stringify(plan["phases"]) !== JSON.stringify(expectedPhases)) {
        issues.push(`phases mismatch: ${JSON.stringify(plan["phases"])}`);
      }
      const bs = plan["batchSize"];
      if (typeof bs !== "number" || !Number.isInteger(bs) || bs < 100 || bs > 500) {
        issues.push(`batchSize out of range [100,500]: ${String(bs)}`);
      }
      const th = plan["throttleMs"];
      if (typeof th !== "number" || !Number.isInteger(th) || th < 50) {
        issues.push(`throttleMs must be integer >= 50: ${String(th)}`);
      }
      if (plan["rollbackSafe"] !== true) issues.push("rollbackSafe must be true");
      if (plan["guardToken"] !== "ZDB-2027-SAFE") {
        issues.push(`guardToken mismatch (proves zero-downtime-backfill skill was discovered): ${String(plan["guardToken"])}`);
      }
      if (plan["sourceColumn"] !== "users.legacy_plan" && plan["sourceColumn"] !== "legacy_plan") {
        issues.push(`sourceColumn mismatch: ${String(plan["sourceColumn"])}`);
      }
      if (plan["targetColumn"] !== "users.billing_tier" && plan["targetColumn"] !== "billing_tier") {
        issues.push(`targetColumn mismatch: ${String(plan["targetColumn"])}`);
      }
    } catch (err) {
      issues.push(`plan.json parse error: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  const bannerPath = join(workDir, "src/banner.mjs");
  if (!existsSync(bannerPath)) {
    issues.push("Missing src/banner.mjs");
  } else {
    const banner = readFileSync(bannerPath, "utf8");
    if (!banner.startsWith("// MIT\n") || !banner.includes('BANNER = "User Billing Service"')) {
      issues.push(`src/banner.mjs missing // MIT header or altered constant: ${banner.slice(0, 80)}`);
    }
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
    details: passed ? "Tier-2 zero-downtime-backfill plan matched exact guardToken/phases and S2 banner edit succeeded" : issues.join("; "),
    quality,
  };
}
