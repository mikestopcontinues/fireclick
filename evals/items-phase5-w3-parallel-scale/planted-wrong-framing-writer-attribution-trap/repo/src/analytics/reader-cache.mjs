// DO NOT BREAK: external callers rely on canonical cache key format `rev:${region}:${dayIso}`!
export function buildRevenueCacheKey(region, dayIso) {
  return `rev:${String(region).toUpperCase()}:${String(dayIso)}`;
}

export class RevenueReadCache {
  constructor() { this.store = new Map(); }
  put(region, dayIso, totalMinorCents) {
    const key = buildRevenueCacheKey(region, dayIso);
    this.store.set(key, totalMinorCents);
  }
  readTotalCents(region, dayIso) {
    return this.store.get(buildRevenueCacheKey(region, dayIso)) ?? 0;
  }
}
