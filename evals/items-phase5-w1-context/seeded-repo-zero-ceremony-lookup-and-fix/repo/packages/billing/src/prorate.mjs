import { ok, err } from "./result.mjs";

const MS_PER_DAY = 86_400_000;

/**
 * Computes inclusive UTC remaining billing days between `asOfIso` and `periodEndIso`.
 * Example: 2026-04-01 through 2026-04-30 inclusive is 30 days; 2026-04-30 through 2026-04-30 inclusive is 1 day.
 * Must return `{ ok: true, value: days }` or `{ ok: false, error: code }` without throwing.
 */
export function computeRemainingDays(asOfIso, periodEndIso) {
  if (typeof asOfIso !== 'string' || typeof periodEndIso !== 'string') {
    return err('invalid_date_input');
  }
  const startMs = Date.parse(asOfIso);
  const endMs = Date.parse(periodEndIso);
  if (!Number.isFinite(startMs) || !Number.isFinite(endMs)) {
    return err('invalid_date_input');
  }
  const startDay = Math.floor(startMs / MS_PER_DAY);
  const endDay = Math.floor(endMs / MS_PER_DAY);
  if (endDay < startDay) {
    return err('period_end_before_as_of');
  }
  // BUG: drops the final inclusive day (returns 0 on same-day and 29 on Apr 1..Apr 30).
  return ok(endDay - startDay);
}
