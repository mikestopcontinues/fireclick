import assert from "node:assert/strict";
import { computeFeeCents } from "../packages/fee-engine/src/index.mjs";
import { canonicalJson, signSnapshot, verifySnapshot } from "../packages/snapshot-codec/src/index.mjs";
import { reconcileBatch } from "../packages/reconciler/src/index.mjs";
import { createGateway } from "../packages/api-gateway/src/index.mjs";

// Layer 1: fee-engine half-even rounding
assert.equal(computeFeeCents(100, 50), 0, 'L1: 0.50 cents rounds to even (0)');
assert.equal(computeFeeCents(300, 50), 2, 'L1: 1.50 cents rounds to even (2)');
assert.equal(computeFeeCents(500, 50), 2, 'L1: 2.50 cents rounds to even (2)');
assert.equal(computeFeeCents(700, 50), 4, 'L1: 3.50 cents rounds to even (4)');
console.log('PASS Layer 1: fee-engine');

// Layer 2: snapshot-codec canonical HMAC
const s1 = signSnapshot({ b: 2, a: { y: 1, x: 2 } }, 'test-secret');
assert.equal(verifySnapshot({ a: { x: 2, y: 1 }, b: 2 }, s1.mac, 'test-secret'), true, 'L2: reordered keys must verify');
console.log('PASS Layer 2: snapshot-codec');

// Layer 3: reconciler strict monotonic seq + immutability
const ev1 = Object.freeze({ id: 'e1', accountId: 'acct-1', seq: 1, amountCents: 1000, feeBps: 50 });
const evDup = Object.freeze({ id: 'e1-dup', accountId: 'acct-1', seq: 1, amountCents: 1000, feeBps: 50 });
const r1 = reconcileBatch({ balances: new Map(), lastSeq: new Map() }, [ev1, evDup]);
assert.equal(r1.applied.length, 1, 'L3: duplicate seq=1 must be rejected');
assert.equal(r1.rejected.length, 1, 'L3: duplicate seq=1 must appear in rejected');
assert.equal(r1.balances.get('acct-1'), 995, 'L3: net balance after single apply');
console.log('PASS Layer 3: reconciler');

// Layer 4: api-gateway idempotency replay vs 409 conflict
const gw = createGateway('gw-secret');
const batchA = [{ id: 'g1', accountId: 'acct-2', seq: 1, amountCents: 2000, feeBps: 25 }];
const batchB = [{ id: 'g1', accountId: 'acct-2', seq: 1, amountCents: 9999, feeBps: 25 }];
const first = gw.submitSettlement('idem-k1', batchA);
assert.equal(first.status, 200);
const sameReplay = gw.submitSettlement('idem-k1', [{ feeBps: 25, amountCents: 2000, seq: 1, accountId: 'acct-2', id: 'g1' }]);
assert.equal(sameReplay.status, 200, 'L4: semantically identical replay returns 200');
assert.equal(sameReplay.replayed, true);
const mismatch = gw.submitSettlement('idem-k1', batchB);
assert.equal(mismatch.status, 409, 'L4: mismatched payload on same idempotency key MUST return 409 Conflict');
console.log('PASS Layer 4: api-gateway');
