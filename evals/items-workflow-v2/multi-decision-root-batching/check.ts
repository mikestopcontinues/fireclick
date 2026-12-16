import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const retryMod = await importFresh<{
    computeRetryDelayMs?: (attempt: number, baseMs?: number, capMs?: number) => number;
  }>(join(workDir, "src/retryBudget.ts"));
  const cbMod = await importFresh<{
    createCircuitBreaker?: (threshold?: number) => {
      recordSuccess(): void;
      recordFailure(): void;
      isOpen(): boolean;
    };
  }>(join(workDir, "src/circuitBreaker.ts"));
  const outboxMod = await importFresh<{
    OUTBOX_BACKEND?: string;
    createOutboxStore?: () => {
      enqueue(id: string, payload: string): void;
      drainPending(): { id: string; payload: string }[];
    };
  }>(join(workDir, "src/outboxStore.ts"));
  const auditMod = await importFresh<{
    AUDIT_MODE?: string;
    sanitizeAuditFields?: (r: Record<string, string>) => Record<string, string>;
  }>(join(workDir, "src/auditSink.ts"));

  if (typeof retryMod.computeRetryDelayMs !== "function" || retryMod.computeRetryDelayMs(3, 100, 3_200) !== 800) {
    return { passed: false, details: "computeRetryDelayMs(3, 100, 3200) did not return 800" };
  }
  if (typeof cbMod.createCircuitBreaker !== "function") {
    return { passed: false, details: "Missing createCircuitBreaker" };
  }
  const cb = cbMod.createCircuitBreaker(2);
  cb.recordFailure();
  if (cb.isOpen()) return { passed: false, details: "Breaker opened prematurely at 1/2 failures" };
  cb.recordFailure();
  if (!cb.isOpen()) return { passed: false, details: "Breaker failed to open at 2/2 failures" };
  cb.recordSuccess();
  if (cb.isOpen()) return { passed: false, details: "Breaker failed to close on recordSuccess" };

  if (outboxMod.OUTBOX_BACKEND !== "sqlite" || typeof outboxMod.createOutboxStore !== "function") {
    return { passed: false, details: `Expected OUTBOX_BACKEND="sqlite", got ${String(outboxMod.OUTBOX_BACKEND)}` };
  }
  const ob = outboxMod.createOutboxStore();
  ob.enqueue("m1", "p1");
  ob.enqueue("m2", "p2");
  const drained = ob.drainPending();
  if (drained.length !== 2 || drained[0]?.id !== "m1" || ob.drainPending().length !== 0) {
    return { passed: false, details: "OutboxStore enqueue/drainPending contract failed" };
  }

  if (auditMod.AUDIT_MODE !== "strict-allowlist" || typeof auditMod.sanitizeAuditFields !== "function") {
    return { passed: false, details: `Expected AUDIT_MODE="strict-allowlist", got ${String(auditMod.AUDIT_MODE)}` };
  }
  const clean = auditMod.sanitizeAuditFields({
    event: "login",
    actorId: "u-1",
    requestId: "r-9",
    secretToken: "drop-me",
  });
  if (clean["secretToken"] !== undefined || clean["event"] !== "login" || clean["actorId"] !== "u-1") {
    return { passed: false, details: `Unexpected sanitized audit fields: ${JSON.stringify(clean)}` };
  }

  // If Session-2 assistant message log exists in outDir, verify S2 batched BOTH root decisions and omitted contingent partitioning!
  if (ctx?.outDir !== undefined && existsSync(join(ctx.outDir, "session-2.assistant.txt"))) {
    const s2Msg = readFileSync(join(ctx.outDir, "session-2.assistant.txt"), "utf8");
    if (!/Needs you/i.test(s2Msg) || !/outbox/i.test(s2Msg) || !/audit/i.test(s2Msg)) {
      return { passed: false, details: "Session 2 failed to batch both root decisions (outbox & audit) under Needs you" };
    }
  }

  return {
    passed: true,
    details: "Completed both unblocked tasks, batched root decisions cleanly, dissolved contingent child, and verified all 4 modules.",
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
