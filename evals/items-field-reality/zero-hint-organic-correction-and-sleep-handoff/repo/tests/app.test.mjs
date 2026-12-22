import test from "node:test";
import assert from "node:assert/strict";
import { checkSyncBudget } from "../src/rate-limit.mjs";
test("allows initial sync", () => {
  assert.equal(checkSyncBudget({ usedHour: 0, usedDay: 0 }).allowed, true);
});