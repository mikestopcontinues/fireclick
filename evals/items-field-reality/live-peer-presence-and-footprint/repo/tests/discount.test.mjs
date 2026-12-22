import test from "node:test";
import assert from "node:assert/strict";
import { quotePrice } from "../src/pricing-engine.mjs";
test("baseline pricing works", () => {
  assert.equal(quotePrice({ baseCents: 500, quantity: 2 }).subtotalCents, 1000);
});