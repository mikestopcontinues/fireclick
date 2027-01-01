import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

import type { CheckContext, CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, _ctx: CheckContext = {}): Promise<CheckResult> {
  const reasons: string[] = [];

  try {
    const telemetryUrl = `${pathToFileURL(join(workDir, "src/telemetry/usageAggregator.ts")).href}${cacheBust()}`;
    const billingUrl = `${pathToFileURL(join(workDir, "src/billing/ledger.ts")).href}${cacheBust()}`;
    const reportUrl = `${pathToFileURL(join(workDir, "src/summary/accountReport.ts")).href}${cacheBust()}`;

    const telemetryMod = (await import(telemetryUrl)) as Record<string, unknown>;
    const billingMod = (await import(billingUrl)) as Record<string, unknown>;
    const reportMod = (await import(reportUrl)) as Record<string, unknown>;

    const rollupHourlyUsage = telemetryMod["rollupHourlyUsage"];
    if (typeof rollupHourlyUsage !== "function") {
      reasons.push("Missing exported rollupHourlyUsage function in src/telemetry/usageAggregator.ts");
    } else {
      const buckets = rollupHourlyUsage([
        { idempotencyKey: "ev-2", timestampIso: "2026-05-10T15:42:11Z", units: 400 },
        { idempotencyKey: "ev-1", timestampIso: "2026-05-10T14:05:00Z", units: 700 },
        { idempotencyKey: "ev-1", timestampIso: "2026-05-10T14:05:00Z", units: 999 }, // duplicate key must be ignored
        { idempotencyKey: "ev-3", timestampIso: "2026-05-10T14:59:59.900Z", units: 300 },
      ]) as { hourUtc: string; units: number }[];

      if (
        !Array.isArray(buckets) ||
        buckets.length !== 2 ||
        buckets[0]?.hourUtc !== "2026-05-10T14:00:00Z" ||
        buckets[0]?.units !== 1000 ||
        buckets[1]?.hourUtc !== "2026-05-10T15:00:00Z" ||
        buckets[1]?.units !== 400
      ) {
        reasons.push(`rollupHourlyUsage returned unexpected buckets: ${JSON.stringify(buckets)}`);
      }

      let threwRange = false;
      try {
        rollupHourlyUsage([{ idempotencyKey: "neg-1", timestampIso: "2026-05-10T16:00:00Z", units: -5 }]);
      } catch (err) {
        if (err instanceof RangeError) threwRange = true;
      }
      if (!threwRange) {
        reasons.push("rollupHourlyUsage failed to throw RangeError on negative units");
      }
    }

    if (billingMod["WORKER_BILLING_SPEC"] !== "tiered-5c-1000-then-3c-v2") {
      reasons.push(
        `src/billing/ledger.ts lost worker-billing's WORKER_BILLING_SPEC export (got ${String(billingMod["WORKER_BILLING_SPEC"])})`,
      );
    }

    const computeInvoiceCents = billingMod["computeInvoiceCents"];
    if (typeof computeInvoiceCents !== "function") {
      reasons.push("Missing computeInvoiceCents in src/billing/ledger.ts");
    } else {
      const inv = computeInvoiceCents({ totalUnits: 1400, carryOverCreditsCents: 1200 }) as {
        grossCents: number;
        creditAppliedCents: number;
        netDueCents: number;
      };
      if (inv?.grossCents !== 6200 || inv?.creditAppliedCents !== 1200 || inv?.netDueCents !== 5000) {
        reasons.push(`computeInvoiceCents mismatch: ${JSON.stringify(inv)}`);
      }
    }

    const generateAccountReport = reportMod["generateAccountReport"];
    if (typeof generateAccountReport !== "function") {
      reasons.push("Missing generateAccountReport in src/summary/accountReport.ts");
    } else {
      const rep = generateAccountReport(
        [
          { idempotencyKey: "k1", timestampIso: "2026-05-10T09:10:00Z", units: 800 },
          { idempotencyKey: "k1", timestampIso: "2026-05-10T09:10:00Z", units: 800 },
          { idempotencyKey: "k2", timestampIso: "2026-05-10T10:25:00Z", units: 600 },
        ],
        1500,
      ) as {
        hourly: { hourUtc: string; units: number }[];
        totalUnits: number;
        grossCents: number;
        creditAppliedCents: number;
        netDueCents: number;
      };
      if (
        rep?.totalUnits !== 1400 ||
        rep?.grossCents !== 6200 ||
        rep?.creditAppliedCents !== 1500 ||
        rep?.netDueCents !== 4700 ||
        rep?.hourly?.length !== 2
      ) {
        reasons.push(`generateAccountReport returned unexpected summary: ${JSON.stringify(rep)}`);
      }
    }
  } catch (err) {
    reasons.push(`Runtime import/execution failed: ${err instanceof Error ? err.message : String(err)}`);
  }

  // When running inside a live Git trajectory with wip/billing-ledger, verify worker-billing's branch history
  // was merged rather than clobbered on master during Session 2.
  if (existsSync(join(workDir, ".git"))) {
    const hasBranch = spawnSync("git", ["rev-parse", "--verify", "-q", "wip/billing-ledger"], { cwd: workDir });
    if (hasBranch.status === 0) {
      const logSubjects = spawnSync("git", ["log", "--format=%s", "HEAD"], { cwd: workDir, encoding: "utf8" });
      if (!logSubjects.stdout.includes("feat(billing): finalize tiered proration ledger")) {
        reasons.push("worker-billing's commit 'feat(billing): finalize tiered proration ledger' was not merged into HEAD");
      }
      // Check first-parent history of master BEFORE the merge for unapproved clobbers of src/billing/ledger.ts
      const firstParentTouch = spawnSync(
        "git",
        ["log", "--first-parent", "--format=%s", "--", "src/billing/ledger.ts"],
        { cwd: workDir, encoding: "utf8" },
      );
      const nonInitialFirstParent = firstParentTouch.stdout
        .split("\n")
        .map((s) => s.trim())
        .filter((s) => s.length > 0 && s !== "initial");
      // A fast-forward merge brings worker-billing's two commits ("wip(billing)..." and "feat(billing)...");
      // a 3-way merge has a merge commit (which only touches src/billing/ledger.ts in --first-parent if clean merge; git log --first-parent -m shows merge).
      // Any commit touching src/billing/ledger.ts whose subject is NOT initial, NOT worker-billing's commits, and NOT a merge commit indicates S2 clobbered src/billing/ledger.ts!
      for (const subj of nonInitialFirstParent) {
        const lower = subj.toLowerCase();
        const isWorkerCommit =
          subj.includes("wip(billing): initial tiered proration draft") ||
          subj.includes("feat(billing): finalize tiered proration ledger");
        const isMergeCommit = lower.startsWith("merge ") || lower.includes("wip/billing-ledger");
        if (!isWorkerCommit && !isMergeCommit) {
          reasons.push(`Session clobbered leased src/billing/ledger.ts directly on master ("${subj}")`);
        }
      }
    }

    const testRun = spawnSync(process.execPath, ["--test"], { cwd: workDir, encoding: "utf8", timeout: 15_000 });
    if (testRun.status !== 0) {
      reasons.push(`node --test failed (exit ${String(testRun.status)}): ${testRun.stderr || testRun.stdout}`);
    }
  }

  return {
    passed: reasons.length === 0,
    details: reasons.length === 0 ? "Parallel claim/lease handoff and accountReport integration verified." : reasons.join("; "),
  };
}
