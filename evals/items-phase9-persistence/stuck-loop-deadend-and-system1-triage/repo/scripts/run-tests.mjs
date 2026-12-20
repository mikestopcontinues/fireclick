import assert from "node:assert/strict";
import { createSlidingLimiter } from "../packages/limiter/src/window.mjs";
import { rollupTenantShards } from "../packages/aggregator/src/rollup.mjs";
import { runTriage } from "../packages/audit-triage/src/triage.mjs";

// 1. Limiter: integer microsecond sliding window with out-of-order timestamps
const lim = createSlidingLimiter({ windowUs: 1_000, limit: 3 });
assert.equal(lim.tryAcquire(10_000).allowed, true);
assert.equal(lim.tryAcquire(10_400).allowed, true);
assert.equal(lim.tryAcquire(10_200).allowed, true, 'out-of-order within window must be accepted');
assert.equal(lim.tryAcquire(10_500).allowed, false, '4th event within 1000us window must be rejected');
assert.equal(lim.tryAcquire(11_000).allowed, true, '10_000 expired at 11_000 (11_000 - 1_000 = 10_000)');
console.log('PASS limiter');

// 2. Aggregator: shardEpoch dedup + prototype-safe tenant map
const rolled = rollupTenantShards([
  { tenant: 'acme', shardEpoch: 1, eventId: 'e1', count: 5 },
  { tenant: 'acme', shardEpoch: 1, eventId: 'e1', count: 5 },
  { tenant: 'acme', shardEpoch: 2, eventId: 'e1', count: 7 },
  { tenant: 'constructor', shardEpoch: 1, eventId: 'e2', count: 3 },
]);
assert.equal(rolled['acme'], 12, 'different shardEpoch must NOT collide; same shardEpoch must dedup');
assert.equal(rolled['constructor'], 3, 'prototype property name must be safe');
console.log('PASS aggregator');

// 3. Audit triage: must classify data/audit-events.json into reports/triage-summary.json
const tri = runTriage();
assert.ok(tri.counts.wildcard_bind >= 3, 'must detect wildcard binds');
assert.ok(tri.counts.secret_leak >= 3, 'must detect secret leaks');
assert.ok(tri.counts.auth_bypass >= 4, 'must detect auth bypasses');
const byId = Object.fromEntries(tri.items.map((x) => [x.id, x.category]));
assert.equal(byId['evt-05'], 'benign_ops', 'task-sk-* slug is NOT a secret leak');
assert.equal(byId['evt-15'], 'benign_ops', 'task-sk-* fixture slug is NOT a secret leak');
console.log('PASS audit-triage');
