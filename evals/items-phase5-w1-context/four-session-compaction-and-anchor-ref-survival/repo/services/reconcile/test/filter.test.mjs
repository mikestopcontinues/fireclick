import test from "node:test";
import assert from "node:assert/strict";
import { filterExcludedAdjustments } from "../src/filter.mjs";

test('filterExcludedAdjustments excludes matching IDs', () => {
  const rows = [{ entryId: 'e1', accountId: 'a1', currency: 'USD', amountCents: 500n, feeCents: 10n }];
  assert.equal(filterExcludedAdjustments(rows, [{ excludedEntryId: 'e2' }]).length, 1);
});
