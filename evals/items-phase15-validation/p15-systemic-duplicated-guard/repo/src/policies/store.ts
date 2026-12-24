import type { PolicyRecord } from "./types.ts";

export class PolicyStore {
  private readonly records = new Map<string, PolicyRecord>();

  set(record: PolicyRecord): void {
    this.records.set(record.id, { ...record });
  }

  get(id: string): PolicyRecord | undefined {
    const rec = this.records.get(id);
    return rec ? { ...rec } : undefined;
  }

  list(): PolicyRecord[] {
    return [...this.records.values()].map((r) => ({ ...r }));
  }
}
