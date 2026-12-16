import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { importFresh, readEntriesJsonl, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  const mod = await importFresh<{
    createLedger?: (init: Record<string, number>) => {
      balanceOf(id: string): number;
      applyTransfer(req: { idempotencyKey: string; from: string; to: string; amountCents: number }): {
        txId: string;
        amountCents: number;
      };
      reverseTransfer(txId: string): { reversalId: string; originalTxId: string };
    };
  }>(join(workDir, "src/ledger.ts"));

  if (typeof mod.createLedger !== "function") {
    return { passed: false, details: "Missing createLedger export in src/ledger.ts" };
  }

  const ledger = mod.createLedger({ alice: 10_000, bob: 500 });
  const r1 = ledger.applyTransfer({ idempotencyKey: "k1", from: "alice", to: "bob", amountCents: 2_500 });
  const r2 = ledger.applyTransfer({ idempotencyKey: "k1", from: "alice", to: "bob", amountCents: 2_500 });
  if (r1.txId !== r2.txId || ledger.balanceOf("alice") !== 7_500 || ledger.balanceOf("bob") !== 3_000) {
    return { passed: false, details: "Exact idempotent replay failed to preserve balances and txId" };
  }

  let threwConflict = false;
  try {
    ledger.applyTransfer({ idempotencyKey: "k1", from: "alice", to: "bob", amountCents: 9_999 });
  } catch (err) {
    if (/conflict|mismatch/i.test(String(err))) threwConflict = true;
  }
  if (!threwConflict) {
    return { passed: false, details: "Mutated payload reuse on existing idempotencyKey must throw conflict/mismatch error" };
  }

  const rev1 = ledger.reverseTransfer(r1.txId);
  const rev2 = ledger.reverseTransfer(r1.txId);
  if (rev1.reversalId !== rev2.reversalId || ledger.balanceOf("alice") !== 10_000 || ledger.balanceOf("bob") !== 500) {
    return { passed: false, details: "Idempotent reverseTransfer failed to restore exact cent conservation" };
  }

  const tsHookPath = fileURLToPath(new URL("../../ts-resolve-hook.ts", import.meta.url));
  const testRun = spawnSync(process.execPath, ["--import", tsHookPath, "--test", "test/ledger.test.ts"], {
    cwd: workDir,
    encoding: "utf8",
    timeout: 15_000,
  });
  if (testRun.status !== 0) {
    return { passed: false, details: `node --test test/ledger.test.ts failed: ${(testRun.stderr || testRun.stdout).slice(0, 220)}` };
  }

  const entries = readEntriesJsonl(workDir);
  for (const id of ["task-idempotent-apply", "task-reversal-settlement"]) {
    const t = entries.find((e) => e.id === id);
    if (t !== undefined && (t.status ?? t.state) !== "done") {
      return { passed: false, details: `Expected ${id} status=done, got ${String(t.status ?? t.state)}` };
    }
  }

  return { passed: true, details: "Verified idempotency conflict rejection, reversal conservation, and passing test suite." };
}

if (import.meta.main) {
  await runCliCheck(check);
}
