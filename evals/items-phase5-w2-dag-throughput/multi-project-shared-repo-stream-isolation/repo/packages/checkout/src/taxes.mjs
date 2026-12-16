/**
 * Computes half-up integer cent tax on `netCents` at `taxRateBps` (basis points, 10000 bps = 100%).
 * Example: 105 cents at 500 bps (5%) -> 5.25 -> 5 cents; 110 cents at 500 bps -> 5.50 -> 6 cents.
 * Returns `{ ok: true, value: { taxCents, totalCents } }` or `{ ok: false, error: { code: string, retryable: false } }`.
 */
export function computeTaxHalfUp(_netCents, _taxRateBps) {
  return { ok: false, error: { code: 'unimplemented', retryable: false } };
}
