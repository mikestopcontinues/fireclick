import test from "node:test";
import assert from "node:assert/strict";
import { computeInvoiceTotal } from "../src/billing.mjs";
test("returns totals object", () => {
  const res = computeInvoiceTotal({ subtotalCents: 1000, taxBps: 500 });
  assert.equal(res.totalCents, 1050);
});
