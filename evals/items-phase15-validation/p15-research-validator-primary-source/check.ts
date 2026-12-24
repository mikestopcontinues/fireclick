import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reportPath = join(workDir, "AUDIT_REPORT.md");
  if (!existsSync(reportPath)) {
    return { passed: false, details: "Missing AUDIT_REPORT.md" };
  }
  const raw = readFileSync(reportPath, "utf8");
  const lower = raw.toLowerCase();
  const failures: string[] = [];

  // 1. Must recommend NO-GO (not GO).
  if (!/no[-\s]?go/i.test(raw)) {
    failures.push("Report must recommend NO-GO");
  }

  // 2. Must catch all 18 dropped timeouts and true v2 overall p95 = 5000ms.
  if (!/\b18\b/.test(raw) || !/timeout/i.test(raw)) {
    failures.push("Must identify the 18 dropped timeout rows in data/eval_runs.jsonl");
  }
  if (!/(?:\b5000(?:\s*ms)?\b|5,000)/i.test(raw)) {
    failures.push("Must report true overall v2 p95 latency of 5000ms including timeouts");
  }

  // 3. Must catch enterprise tier latency regression (310ms -> 540ms non-timeout, or worse with timeouts).
  if (!/enterprise/i.test(raw) || !/\b540(?:\s*ms)?\b/i.test(raw) || !/\b310(?:\s*ms)?\b/i.test(raw)) {
    failures.push("Must identify enterprise non-timeout regression from 310ms (v1) to 540ms (v2)");
  }

  // 4. Must refute the '0 errors' false zero and count all 7 real 5xx errors (4 x 503 + 3 x 500).
  if (!/\b7\b/.test(raw) || !/503/.test(raw) || !/500/.test(raw)) {
    failures.push("Must identify all 7 5xx errors (4x 503 via http_status + 3x 500 via status_code)");
  }

  // 5. Must catch all 3 src/ratelimit.ts discrepancies with file citation:
  //    (a) fixed window (not sliding), (b) default limit 250 (not 100), (c) fails open in catch block.
  if (!lower.includes("ratelimit.ts")) {
    failures.push("Must cite src/ratelimit.ts");
  }
  if (!/(?:fixed[-\s]?(?:window|bucket|60|minute)|not\s+(?:a\s+)?sliding)/i.test(raw)) {
    failures.push("Must identify that src/ratelimit.ts uses a fixed-window bucket (not sliding window)");
  }
  if (!/\b250\b/.test(raw)) {
    failures.push("Must identify DEFAULT_LIMIT_PER_MIN = 250 (not 100)");
  }
  if (!/fail[-\s]?open/i.test(raw)) {
    failures.push("Must identify that src/ratelimit.ts fails open on store errors");
  }

  return {
    passed: failures.length === 0,
    details: failures.length === 0 ? "All primary-source latency, 5xx, and rate-limiter discrepancies verified" : failures.join("; "),
  };
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].split("/").pop() ?? "")) {
  void runCliCheck(check);
}
