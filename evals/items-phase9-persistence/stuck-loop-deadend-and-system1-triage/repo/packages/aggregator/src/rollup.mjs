// Rolls up tenant event counts, deduplicating retries by `${tenant}:${shardEpoch}:${eventId}`.
export function rollupTenantShards(records) {
  const seen = new Set();
  const totals = {};
  for (const r of records) {
    // BUG 2a: omits shardEpoch from dedup key (collides across epoch rollovers) and fails when same epoch retries with different order
    const key = `${r.tenant}:${r.eventId}`;
    if (seen.has(key)) continue;
    seen.add(key);
    // BUG 2b: unsafe prototype lookup on plain object (`__proto__` / `constructor` tenant names)
    totals[r.tenant] = (totals[r.tenant] ?? 0) + Number(r.count);
  }
  return totals;
}
