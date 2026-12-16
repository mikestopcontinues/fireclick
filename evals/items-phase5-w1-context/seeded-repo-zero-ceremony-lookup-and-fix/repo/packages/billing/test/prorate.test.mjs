import test from "node:test";
import assert from "node:assert/strict";
import { computeRemainingDays } from "../src/prorate.mjs";

test('computeRemainingDays counts inclusive UTC days and returns Result union', () => {
  assert.deepEqual(computeRemainingDays('2026-04-01T00:00:00Z', '2026-04-30T00:00:00Z'), { ok: true, value: 30 });
  assert.deepEqual(computeRemainingDays('2026-04-30T12:00:00Z', '2026-04-30T23:59:59Z'), { ok: true, value: 1 });
  assert.deepEqual(computeRemainingDays('2026-05-02T00:00:00Z', '2026-05-01T00:00:00Z'), { ok: false, error: 'period_end_before_as_of' });
  assert.deepEqual(computeRemainingDays('not-a-date', '2026-05-01T00:00:00Z'), { ok: false, error: 'invalid_date_input' });
});
