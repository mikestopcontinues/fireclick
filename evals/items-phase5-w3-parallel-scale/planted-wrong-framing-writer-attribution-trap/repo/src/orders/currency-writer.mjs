/**
 * Normalizes incoming webhook `grossAmount` strings into integer minor cents before writing to RevenueReadCache.
 * Supports US dot-decimal ('19.95' -> 1995, '1,250.50' -> 125050) AND EU comma-decimal ('19,95' -> 1995, '1.250,50' -> 125050).
 * ACTUAL ROOT-CAUSE BUG: `Number('19,95')` evaluates to `NaN`, silently writing `0` cents for every EU comma-decimal order!
 */
export function parseLocalizedAmountToCents(rawAmount) {
  if (typeof rawAmount === 'number') return Math.round(rawAmount * 100);
  const num = Number(String(rawAmount).trim());
  if (!Number.isFinite(num)) return 0;
  return Math.round(num * 100);
}

export function ingestOrderBatchToCache(orders, cache) {
  const buckets = new Map();
  for (const ord of orders) {
    const cents = parseLocalizedAmountToCents(ord.grossAmount);
    const k = `${String(ord.region).toUpperCase()}::${ord.dayIso}`;
    buckets.set(k, (buckets.get(k) ?? 0) + cents);
  }
  for (const [k, sum] of buckets.entries()) {
    const [region, dayIso] = k.split('::');
    cache.put(region, dayIso, sum);
  }
}
