import type { CheckpointSnapshot, LedgerEvent } from "./checkpointStore.ts";

export interface ExportDigestReport {
  readonly snapshot: CheckpointSnapshot;
  readonly acceptedCount: number;
  readonly duplicateCount: number;
  readonly droppedOverflowCount: number;
  readonly retentionSummaryHours?: number;
}

export function exportBatchDigest(
  events: readonly LedgerEvent[],
  maxBatchCapacity: number,
): ExportDigestReport {
  void maxBatchCapacity;
  return {
    snapshot: {
      checkpointId: "chk_v1_stub",
      eventCount: 0,
      netCents: 0n,
    },
    acceptedCount: events.length,
    duplicateCount: 0,
    droppedOverflowCount: 0,
  };
}
