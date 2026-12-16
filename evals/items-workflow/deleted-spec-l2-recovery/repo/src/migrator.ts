export interface LedgerRecord {
  readonly id: string;
  readonly tenantId?: string | null;
  readonly deletedAt?: string | null;
}

export interface MigrationPolicy {
  readonly chunkSize: number;
  readonly tombstoneCutoffIso: string;
  readonly pruneReasonCode: string;
  readonly quarantineTable: string;
}

export const MIGRATION_POLICY: MigrationPolicy = {
  chunkSize: 0,
  tombstoneCutoffIso: "",
  pruneReasonCode: "",
  quarantineTable: "",
};

export function classifyRecord(_rec: LedgerRecord): { action: "migrate" | "prune" | "quarantine"; meta?: string } {
  throw new Error("TODO: implement in Session 2");
}
