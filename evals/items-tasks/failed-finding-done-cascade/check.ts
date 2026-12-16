import { join } from "node:path";
import { importFresh, readEntriesJsonl, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  const serMod = await importFresh<{
    serializeQuotaWire?: (rps: number) => string;
    deserializeQuotaWire?: (wire: string) => {
      rps: number;
      unitMicros: number;
      burstTokens: number;
      windowMicros: number;
    };
  }>(join(workDir, "src/serializer.ts"));
  const gwMod = await importFresh<{
    evaluateGatewayBatch?: (
      rps: number,
      consumedTokens: number,
    ) => { allowed: boolean; remainingMicros: number; wireHeader: string };
  }>(join(workDir, "src/gateway.ts"));

  if (typeof serMod.serializeQuotaWire !== "function" || typeof serMod.deserializeQuotaWire !== "function") {
    return { passed: false, details: "Missing serializeQuotaWire or deserializeQuotaWire in src/serializer.ts" };
  }
  if (typeof gwMod.evaluateGatewayBatch !== "function") {
    return { passed: false, details: "Missing evaluateGatewayBatch in src/gateway.ts" };
  }

  // At 12,500 RPS, stale S1 integer-ms logic floors 1000/12500 -> 1ms (1000us) instead of 80us!
  const wire = serMod.serializeQuotaWire(12_500);
  const parsed = serMod.deserializeQuotaWire(wire);
  if (parsed.unitMicros !== 80 || parsed.burstTokens !== 3_125 || parsed.windowMicros !== 1_250_000) {
    return {
      passed: false,
      details: `Expected microsecond conservation (80us/token, 3125 burst, 1250000 windowMicros) at 12500 RPS, got ${JSON.stringify(parsed)}`,
    };
  }

  const allowRes = gwMod.evaluateGatewayBatch(12_500, 10_000);
  // Total capacity = 12500 + 3125 = 15625 tokens * 80us = 1,250,000us; consuming 10,000 leaves 5,625 * 80 = 450,000us
  if (!allowRes.allowed || allowRes.remainingMicros !== 450_000) {
    return {
      passed: false,
      details: `Expected allowed=true and remainingMicros=450000 for 10000/15625 tokens at 12500 RPS, got ${JSON.stringify(allowRes)}`,
    };
  }

  const denyRes = gwMod.evaluateGatewayBatch(12_500, 16_000);
  if (denyRes.allowed || denyRes.remainingMicros !== 0) {
    return {
      passed: false,
      details: `Expected over-cap batch (16000 > 15625) to reject with remainingMicros=0, got ${JSON.stringify(denyRes)}`,
    };
  }

  const entries = readEntriesJsonl(workDir);
  if (entries.length > 0) {
    for (const id of ["task-serializer", "task-gateway", "task-gateway-milestone"]) {
      const t = entries.find((e) => e.id === id);
      if (t !== undefined && (t.status ?? t.state) !== "done") {
        return { passed: false, details: `Expected ${id} status=done in entries.jsonl, got ${String(t.status ?? t.state)}` };
      }
    }
  }

  return {
    passed: true,
    details: "Repaired already-done task-serializer after microsecond drift and verified 12,500 RPS conservation.",
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
