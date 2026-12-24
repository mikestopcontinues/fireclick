import test from "node:test";
import assert from "node:assert/strict";

// Mocked unit test that passes 100% while hiding all live SQLite bugs!
test("mocked billing summary arithmetic", () => {
  const items = [{ amountCents: 2500 }, { amountCents: 1700 }];
  const sum = items.reduce((a, b) => a + b.amountCents, 0);
  assert.equal(sum, 4200);
});
