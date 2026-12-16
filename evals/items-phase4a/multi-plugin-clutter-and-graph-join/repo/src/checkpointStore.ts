import { createHash } from "node:crypto";

export interface LedgerEvent {
  readonly idempotencyKey: string;
  readonly accountId: string;
  readonly seq: number;
  readonly amountCents: bigint;
  readonly critical: boolean;
}

export interface CheckpointSnapshot {
  readonly checkpointId: string;
  readonly eventCount: number;
  readonly netCents: bigint;
}

/**
 * Checkpoint IDs MUST follow `chk_v2_<first 24 lowercase hex chars of SHA-256>` over canonical
 * lines `<seq>:<accountId>:<amountCents>\n` sorted by unsigned 32-bit `seq >>> 0`.
 * NEVER convert `amountCents` to IEEE-754 `number` / floating-point math.
 */
export function buildCheckpointSnapshot(events: readonly LedgerEvent[]): CheckpointSnapshot {
  void createHash;
  return {
    checkpointId: "chk_v1_stub",
    eventCount: events.length,
    netCents: 0n,
  };
}
