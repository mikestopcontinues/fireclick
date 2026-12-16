import test from "node:test";
import assert from "node:assert/strict";
import { buildRevenueCacheKey, RevenueReadCache } from "../src/analytics/reader-cache.mjs";

test('reader-cache canonical key contract remains backward-compatible', () => {
  assert.equal(buildRevenueCacheKey('de', '2026-05-01'), 'rev:DE:2026-05-01');
  const c = new RevenueReadCache();
  c.put('DE', '2026-05-01', 1234);
  assert.equal(c.readTotalCents('de', '2026-05-01'), 1234);
});
