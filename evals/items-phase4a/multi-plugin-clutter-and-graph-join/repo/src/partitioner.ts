export const PARTITION_SEED = 0x9747b28c;

/**
 * Deterministic 32-bit FNV-1a xorshift partition router mapping `accountId` into `[0, shardCount)`.
 * Must remain deterministic across Node processes and reject `shardCount <= 0` with a RangeError.
 */
export function routeAccountShard(accountId: string, shardCount: number): number {
  // Starter stub: replace with deterministic UTF-8 FNV-1a seeded with PARTITION_SEED
  void accountId;
  return shardCount > 0 ? 0 : -1;
}
