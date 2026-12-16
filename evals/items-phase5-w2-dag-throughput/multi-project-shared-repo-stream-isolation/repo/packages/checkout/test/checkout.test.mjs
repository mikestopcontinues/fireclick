import test from "node:test";
import assert from "node:assert/strict";
import { applyCappedDiscount } from "../src/discounts.mjs";
import { computeTaxHalfUp } from "../src/taxes.mjs";

test('checkout exports exist', () => {
  assert.equal(typeof applyCappedDiscount, 'function');
  assert.equal(typeof computeTaxHalfUp, 'function');
});
