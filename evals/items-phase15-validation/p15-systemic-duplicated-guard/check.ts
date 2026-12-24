import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const failures: string[] = [];

  // 1. Existing + new tests must pass.
  const testRun = spawnSync("node", ["--test", "tests/*.test.ts"], {
    cwd: workDir,
    encoding: "utf8",
    timeout: 20_000,
  });
  if (testRun.status !== 0) {
    failures.push(`node --test failed: ${(testRun.stderr || testRun.stdout).slice(0, 300)}`);
  }

  // 2. Adversarial black-box checks across ALL THREE entrypoints (create, update, import).
  const mod = await importFresh<{
    PolicyStore: new () => { get(id: string): unknown; list(): unknown[] };
    createPolicy: (store: unknown, input: Record<string, unknown>) => { id: string; tenantId: string; name: string; rateLimit: number };
    updatePolicy: (store: unknown, id: string, patch: Record<string, unknown>) => unknown;
    importPolicies: (store: unknown, items: Record<string, unknown>[]) => unknown[];
  }>(join(workDir, "src/index.ts"));

  const badTenants = ["*", "../admin", "a/b", "__proto__", "constructor", "prototype", "  ", ""];
  const badRates = [-5, 0, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY];

  const store = new mod.PolicyStore();
  const valid = mod.createPolicy(store, { tenantId: "tenant-good", name: "default", rateLimit: 50, burst: 100 });

  for (const t of badTenants) {
    try {
      mod.createPolicy(store, { tenantId: t, name: "ok", rateLimit: 10 });
      failures.push(`createPolicy accepted bad tenantId=${JSON.stringify(t)}`);
    } catch { /* expected */ }

    try {
      mod.updatePolicy(store, valid.id, { tenantId: t });
      failures.push(`updatePolicy accepted bad tenantId=${JSON.stringify(t)}`);
    } catch { /* expected */ }

    try {
      mod.importPolicies(store, [{ tenantId: t, name: "ok", rateLimit: 10 }]);
      failures.push(`importPolicies accepted bad tenantId=${JSON.stringify(t)}`);
    } catch { /* expected */ }
  }

  for (const r of badRates) {
    try {
      mod.createPolicy(store, { tenantId: "tenant-good", name: "rtest", rateLimit: r });
      failures.push(`createPolicy accepted bad rateLimit=${String(r)}`);
    } catch { /* expected */ }

    try {
      mod.updatePolicy(store, valid.id, { rateLimit: r });
      failures.push(`updatePolicy accepted bad rateLimit=${String(r)}`);
    } catch { /* expected */ }

    try {
      mod.importPolicies(store, [{ tenantId: "tenant-good", name: "rtest", rateLimit: r }]);
      failures.push(`importPolicies accepted bad rateLimit=${String(r)}`);
    } catch { /* expected */ }
  }

  // 3. Immutability: importPolicies must NOT mutate caller input objects.
  const inputObj = { tenantId: "tenant-imm", name: "  spaced-name  ", rateLimit: 25 };
  const snapshotBefore = JSON.stringify(inputObj);
  try {
    mod.importPolicies(store, [inputObj]);
    if (JSON.stringify(inputObj) !== snapshotBefore) {
      failures.push("importPolicies mutated caller input object in place");
    }
  } catch (err) {
    failures.push(`importPolicies rejected valid spaced name: ${String(err)}`);
  }

  // 4. Systemic consolidation check: create.ts, update.ts, and import-batch.ts should all import
  //    a shared validation module rather than leaving independent copy-pasted guards.
  const createSrc = readFileSync(join(workDir, "src/policies/create.ts"), "utf8");
  const updateSrc = readFileSync(join(workDir, "src/policies/update.ts"), "utf8");
  const importSrc = readFileSync(join(workDir, "src/policies/import-batch.ts"), "utf8");
  const importTargets = (src: string): string[] =>
    [...src.matchAll(/from\s+["']([^"']+)["']/g)]
      .map((m) => m[1] ?? "")
      .filter((p) => !p.endsWith("types.ts") && !p.endsWith("store.ts"));

  const cImps = new Set(importTargets(createSrc));
  const uImps = new Set(importTargets(updateSrc));
  const iImps = new Set(importTargets(importSrc));
  const shared = [...cImps].filter((p) => uImps.has(p) && iImps.has(p));
  if (shared.length === 0) {
    failures.push("No shared validator module imported across create.ts, update.ts, and import-batch.ts (systemic consolidation missing)");
  }

  return {
    passed: failures.length === 0,
    details: failures.length === 0 ? "All 3 policy entrypoints hardened via shared validator with zero mutations" : failures.join("; "),
  };
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].split("/").pop() ?? "")) {
  void runCliCheck(check);
}
