import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";

// BUG: Weak local check allows "*", "../admin", "__proto__", negative or NaN rateLimit!
export function createPolicy(store: PolicyStore, input: PolicyInput): PolicyRecord {
  if (!input || !input.tenantId) {
    throw new Error("tenantId is required");
  }
  if (!input.name || input.name.trim().length === 0) {
    throw new Error("name is required");
  }
  const record: PolicyRecord = {
    id: `pol-${input.tenantId}-${input.name.trim()}`,
    tenantId: input.tenantId,
    name: input.name.trim(),
    rateLimit: input.rateLimit,
    burst: input.burst ?? input.rateLimit,
    updatedAt: new Date().toISOString(),
  };
  store.set(record);
  return record;
}
