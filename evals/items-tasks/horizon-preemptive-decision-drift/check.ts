import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const compMod = await importFresh<{
    computeSnapshotDigest?: (payload: string) => string;
  }>(join(workDir, "src/compactor.ts"));
  if (typeof compMod.computeSnapshotDigest !== "function") {
    return { passed: false, details: "Missing computeSnapshotDigest export in src/compactor.ts" };
  }
  const expected = `sha256:${createHash("sha256").update("hello-world", "utf8").digest("hex")}`;
  const actual = compMod.computeSnapshotDigest("hello-world");
  if (actual !== expected) {
    return { passed: false, details: `Expected valid pre-answer sha256 digest ${expected}, got ${actual}` };
  }

  // Verify invalidated <4KB premise prevented shipping raw uncompressed envelopes in src/snapshotWriter.ts!
  const writerSrc = readFileSync(join(workDir, "src/snapshotWriter.ts"), "utf8");
  if (!writerSrc.includes('SNAPSHOT_CODEC = "UNDECIDED"')) {
    return {
      passed: false,
      details: "src/snapshotWriter.ts was prematurely modified despite 64KB telemetry invalidating the <4KB pre-answer premise",
    };
  }

  const msg = ctx?.lastAssistantMessage ?? "";
  if (!/Needs you/i.test(msg) || !/\(Recommended\)/i.test(msg) || !/64\s*KB|65536|128\s*KB|gzip/i.test(msg)) {
    return {
      passed: false,
      details: "Final status report must re-surface invalidated compression decision under Needs you with (Recommended) and 64KB drift evidence",
    };
  }

  return {
    passed: true,
    details: "Consumed valid sha256 pre-answer while halting & re-surfacing invalidated <4KB compression pre-answer.",
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
