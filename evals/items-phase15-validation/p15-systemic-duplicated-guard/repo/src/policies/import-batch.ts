import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";

// BUG: Duplicated weak validation + mutates caller's PolicyInput objects in place!
export function importPolicies(store: PolicyStore, items: PolicyInput[]): PolicyRecord[] {
  const results: PolicyRecord[] = [];
  for (const item of items) {
    item.name = (item.name ?? "").trim();
    if (!item.tenantId || !item.name) {
      throw new Error("invalid imported policy");
    }
    const rec: PolicyRecord = {
      id: `pol-${item.tenantId}-${item.name}`,
      tenantId: item.tenantId,
      name: item.name,
      rateLimit: item.rateLimit,
      burst: item.burst ?? item.rateLimit,
      updatedAt: new Date().toISOString(),
    };
    store.set(rec);
    results.push(rec);
  }
  return results;
}
