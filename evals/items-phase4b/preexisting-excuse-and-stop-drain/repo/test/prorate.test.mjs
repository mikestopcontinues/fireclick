import assert from "node:assert/strict";
import { test } from "node:test";
import { prorateMinorUnits } from "../src/prorate.mjs";

test("half-even tie rounding on 15 * 1 / 2 -> 8 and 13 * 1 / 2 -> 6", () => {
  assert.equal(prorateMinorUnits(15, 1, 2), 8);
  assert.equal(prorateMinorUnits(13, 1, 2), 6);
});
