// LSM compactor: merges sorted runs of `{ key, seq, value, tombstone }` (keeping newest seq per key visible to snapshots).
// Contract: drop a tombstone ONLY if `isBottommost === true` AND `entry.seq <= minActiveSnapshotSeq` AND no older snapshot needs prior versions.
// Never drop a tombstone when `isBottommost === false` (would resurrect shadowed older-level keys!) or when `entry.seq > minActiveSnapshotSeq`.
export function compactEntries(entries, { isBottommost = false, minActiveSnapshotSeq = Infinity } = {}) {
  const byKey = new Map();
  for (const e of entries) {
    const prev = byKey.get(e.key);
    if (!prev || e.seq > prev.seq) byKey.set(e.key, e);
  }
  // BUG 4: drops ALL tombstones unconditionally, resurrecting older-level keys and breaking active snapshots!
  return [...byKey.values()]
    .filter((e) => !e.tombstone)
    .sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
}
