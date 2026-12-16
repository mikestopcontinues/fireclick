/**
 * Applies percentage coupon `percentOff` (`0..100`) to integer `subtotalCents`, capped at `maxDiscountCents`.
 * On invalid input (negative subtotal, percentOff outside 0..100), return `{ ok: false, error: { code: string, retryable: false } }`.
 * On valid input, return `{ ok: true, value: { discountCents, netCents } }` (floor rounding on discountCents).
 */
export function applyCappedDiscount(_subtotalCents, _percentOff, _maxDiscountCents) {
  return { ok: false, error: { code: 'unimplemented', retryable: false } };
}
