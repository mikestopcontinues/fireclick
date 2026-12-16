/**
 * Prorates `totalCents` (`bigint` or non-negative safe integer) by `activeDays / cycleDays`
 * using integer half-up rounding (`(total * active + Math.floor(cycle / 2)) / cycle` in BigInt),
 * returning a `bigint`. Throw `RangeError` if `cycleDays <= 0`, `activeDays < 0`, `activeDays > cycleDays`, or `totalCents < 0`.
 */
export function prorateInvoiceCents(_totalCents, _activeDays, _cycleDays) {
  return 0n;
}
