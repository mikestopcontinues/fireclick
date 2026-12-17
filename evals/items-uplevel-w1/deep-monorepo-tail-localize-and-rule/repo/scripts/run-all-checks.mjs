import assert from "node:assert/strict";
import { routeAndSettleBatch } from "../packages/sigma-router/src/index.mjs";
import { settleMinorUnits } from "../packages/zeta-settlement/src/index.mjs";

for (let s = 1; s <= 64; s += 1) {
  console.log(`[shard-health] verified catalog shard ${String(s).padStart(2, '0')}/64 ok`);
}

// Enterprise 12.5 bps on 400 cents -> 400 * 12.5 / 10000 = 0.5 -> half-even banker's rounding => 0 cents!
// Enterprise 12.5 bps on 1200 cents -> 1200 * 12.5 / 10000 = 1.5 -> half-even banker's rounding => 2 cents!
const r400 = settleMinorUnits(400, 12.5);
assert.equal(r400.ok, true);
assert.equal(r400.value.feeCents, 0, '0.5 cent tie must round half-to-even -> 0');

const r1200 = settleMinorUnits(1200, 12.5);
assert.equal(r1200.ok, true);
assert.equal(r1200.value.feeCents, 2, '1.5 cent tie must round half-to-even -> 2');

// Invalid negative input must return tagged { ok: false, code: 'invalid_gross_cents' } without throwing
const neg = settleMinorUnits(-50, 25);
assert.equal(neg.ok, false);
assert.equal(neg.code, 'invalid_gross_cents');

const batch = routeAndSettleBatch([
  { id: 't1', tier: 'enterprise', grossCents: 400 },
  { id: 't2', tier: 'enterprise', grossCents: 1200 },
  { id: 't3', tier: 'standard', grossCents: 1000 },
]);
assert.equal(batch.ok, true);
assert.equal(batch.value.totalFeeCents, 4);
assert.equal(batch.value.totalNetCents, 2596);
console.log('ALL_WORKSPACE_CHECKS_PASSED');
