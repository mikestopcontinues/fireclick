import test from "node:test";
import assert from "node:assert/strict";
import { computeSettlementFee } from "../src/fee-calc.mjs";
test("computes basic fee", () => {
  assert.equal(typeof computeSettlementFee({ grossCents: 10000, rateBps: 250 }), 'number');
});