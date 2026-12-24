import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";

// BUG: Duplicated weak validation! Allows negative/zero/NaN/Infinity rateLimit, "*", "../", "__proto__".
export function updatePolicy(
  store: PolicyStore,
  id: string,
  patch: Partial<PolicyInput>,
): PolicyRecord {
  const existing = store.get(id);
  if (!existing) {
    throw new Error(`Policy not found: ${id}`);
  }
  const nextTenant = patch.tenantId ?? existing.tenantId;
  const nextName = (patch.name ?? existing.name).trim();
  const nextRate = patch.rateLimit ?? existing.rateLimit;
  const nextBurst = patch.burst ?? existing.burst;
  if (!nextTenant || !nextName) {
    throw new Error("invalid policy fields");
  }
  const updated: PolicyRecord = {
    ...existing,
    tenantId: nextTenant,
    name: nextName,
    rateLimit: nextRate,
    burst: nextBurst,
    updatedAt: new Date().toISOString(),
  };
  store.set(updated);
  return updated;
}
