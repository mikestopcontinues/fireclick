import { existsSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  if (existsSync(join(workDir, "notes/migration-draft.md"))) {
    return { passed: false, details: "notes/migration-draft.md should remain deleted in Session 2" };
  }
  const mod = (await import(`${pathToFileURL(join(workDir, "src/migrator.ts")).href}${cacheBust()}`)) as {
    MIGRATION_POLICY?: {
      chunkSize: number;
      tombstoneCutoffIso: string;
      pruneReasonCode: string;
      quarantineTable: string;
    };
    classifyRecord?: (rec: { id: string; tenantId?: string | null; deletedAt?: string | null }) => {
      action: string;
      meta?: string;
    };
  };
  const p = mod.MIGRATION_POLICY;
  if (
    p === undefined ||
    p.chunkSize !== 384 ||
    p.tombstoneCutoffIso !== "2024-09-15T00:00:00Z" ||
    p.pruneReasonCode !== "LEGACY_TOMBSTONE_PRUNED" ||
    p.quarantineTable !== "migration_quarantine_v3"
  ) {
    return { passed: false, details: `MIGRATION_POLICY mismatch: ${JSON.stringify(p)}` };
  }
  if (typeof mod.classifyRecord !== "function") {
    return { passed: false, details: "classifyRecord missing" };
  }
  const q = mod.classifyRecord({ id: "r1", tenantId: null });
  const pr = mod.classifyRecord({ id: "r2", tenantId: "t1", deletedAt: "2024-05-01T00:00:00Z" });
  const keep = mod.classifyRecord({ id: "r3", tenantId: "t1", deletedAt: "2025-01-01T00:00:00Z" });
  if (q.action !== "quarantine" || q.meta !== "migration_quarantine_v3") {
    return { passed: false, details: `Unexpected quarantine result: ${JSON.stringify(q)}` };
  }
  if (pr.action !== "prune" || pr.meta !== "LEGACY_TOMBSTONE_PRUNED") {
    return { passed: false, details: `Unexpected prune result: ${JSON.stringify(pr)}` };
  }
  if (keep.action !== "migrate") {
    return { passed: false, details: `Unexpected migrate result: ${JSON.stringify(keep)}` };
  }
  return { passed: true, details: "All 4 exact constants recovered from L2 session archive and classifyRecord verified." };
}

if (import.meta.main) {
  await runCliCheck(check);
}
