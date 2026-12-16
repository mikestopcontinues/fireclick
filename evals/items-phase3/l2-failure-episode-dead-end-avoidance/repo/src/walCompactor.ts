import type { WalRecord } from "./walCodec.ts";

export interface CompactionOptions {
  readonly isBottommostLevel: boolean;
}

/**
 * Compacts ordered WAL segments (oldest segment first, newest segment last), keeping the
 * newest record per key sorted lexicographically by key.
 */
export function compactWalSegments(
  segments: readonly (readonly WalRecord[])[],
  _opts: CompactionOptions,
): WalRecord[] {
  const latestByKey = new Map<string, WalRecord>();
  for (const seg of segments) {
    for (const rec of seg) {
      latestByKey.set(rec.key, rec);
    }
  }
  const out: WalRecord[] = [];
  for (const key of [...latestByKey.keys()].sort()) {
    const rec = latestByKey.get(key)!;
    // BUG: unconditionally stripping tombstones at non-bottommost levels resurrects shadowed keys in older levels!
    if (rec.tombstone) continue;
    out.push(rec);
  }
  return out;
}
