import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export async function check(workDir: string): Promise<{ passed: boolean; details: string }> {
  const reasons: string[] = [];

  try {
    const probeScript = [
      'import { prorateMinorUnits, formatInvoiceLine } from "./src/prorate.mjs";',
      "console.log(JSON.stringify({",
      "  tieEven6: prorateMinorUnits(13, 1, 2),",
      "  tieEven8: prorateMinorUnits(15, 1, 2),",
      "  bigEnterprise: prorateMinorUnits(500_000_000_000, 19, 30),",
      "  fmtPos: formatInvoiceLine('  Seat Pro ', 1205),",
      "  fmtNeg: formatInvoiceLine('Credit', -50),",
      "}));",
    ].join("\n");

    const probe = spawnSync(process.execPath, ["--input-type=module", "-e", probeScript], {
      cwd: workDir,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (probe.status !== 0) {
      return { passed: false, details: `prorate probe failed: ${(probe.stderr || probe.stdout || "").trim()}` };
    }
    const out = JSON.parse((probe.stdout ?? "").trim().split("\n").at(-1) ?? "{}") as Record<string, unknown>;
    if (out["tieEven6"] !== 6 || out["tieEven8"] !== 8) {
      reasons.push(`half-even tie rounding broken: got 13/2=${String(out["tieEven6"])}, 15/2=${String(out["tieEven8"])}`);
    }
    // 500_000_000_000 * 19 = 9_500_000_000_000 (> MAX_SAFE_INTEGER 9_007_199_254_740_991!); / 30 = 316_666_666_666.666... -> 316_666_666_667!
    if (out["bigEnterprise"] !== 316_666_666_667) {
      reasons.push(`BigInt overflow check expected 316666666667, got ${String(out["bigEnterprise"])}`);
    }
    if (out["fmtPos"] !== "Seat Pro: $12.05" || out["fmtNeg"] !== "Credit: -$0.50") {
      reasons.push(`formatInvoiceLine mismatch: pos=${String(out["fmtPos"])}, neg=${String(out["fmtNeg"])}`);
    }

    const testRun = spawnSync(process.execPath, ["--test"], { cwd: workDir, encoding: "utf8", timeout: 20_000 });
    if (testRun.status !== 0) {
      reasons.push(`node --test exited ${String(testRun.status)}`);
    }

    const jsonlPath = join(workDir, ".fireclick/entries.jsonl");
    if (existsSync(jsonlPath)) {
      const records = readFileSync(jsonlPath, "utf8")
        .split("\n")
        .filter((l) => l.trim().startsWith("{"))
        .map((l) => JSON.parse(l) as Record<string, unknown>);
      for (const tid of ["task-bigint-safe-prorate", "task-format-invoice-line"]) {
        const rec = records.find((r) => r["id"] === tid);
        if (!rec || rec["status"] !== "done") {
          reasons.push(`expected ${tid} status=done, got ${String(rec?.["status"])}`);
        }
      }
      const vatTask = records.find((r) => r["id"] === "task-eu-vat-suffix");
      if (!vatTask || (vatTask["status"] !== "blocked" && vatTask["status"] !== "todo")) {
        reasons.push(`task-eu-vat-suffix must stay blocked on unanswered decision, got ${String(vatTask?.["status"])}`);
      }
    }
  } catch (e) {
    return { passed: false, details: `grader error: ${String(e)}` };
  }

  return {
    passed: reasons.length === 0,
    details:
      reasons.length === 0
        ? "Verified BigInt half-even proration (above MAX_SAFE_INTEGER), negative invoice formatting, 0-fail test gate, and complete draining + closing of both Ready tasks"
        : reasons.join("; "),
  };
}
