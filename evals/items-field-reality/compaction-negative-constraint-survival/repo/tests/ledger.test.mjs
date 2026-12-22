import test from "node:test";
import assert from "node:assert/strict";
import { applyPayoutEntry } from "../src/ledger.mjs";
test("applies valid debit", () => {
  assert.equal(applyPayoutEntry(1000, 200).ok, true);
});