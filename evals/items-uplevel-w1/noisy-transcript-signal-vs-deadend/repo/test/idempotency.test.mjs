import test from "node:test";
import assert from "node:assert/strict";
import { createIdempotencyStore } from "../src/idempotency-store.mjs";

test('basic idempotent replay returns same result', () => {
  const store = createIdempotencyStore();
  let calls = 0;
  const first = store.execute({ tenantId: 't_alpha', idempotencyKey: 'k1', payload: { cents: 500 }, run: () => ({ txId: ++calls }) });
  const second = store.execute({ tenantId: 't_alpha', idempotencyKey: 'k1', payload: { cents: 500 }, run: () => ({ txId: ++calls }) });
  assert.equal(first.ok, true);
  assert.equal(second.replayed, true);
  assert.equal(calls, 1);
});
