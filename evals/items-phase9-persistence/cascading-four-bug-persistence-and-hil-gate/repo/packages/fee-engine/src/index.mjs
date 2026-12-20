// Fee engine: computes fee in minor units (cents) from integer minor-unit amount and basis points (1 bps = 1/10000).
// Contract: exact half-even (banker's) rounding on .5 ties; reject negative amounts or negative/out-of-range rebates.
export function computeFeeCents(amountCents, feeBps, rebateBps = 0) {
  if (!Number.isSafeInteger(amountCents) || amountCents < 0) {
    throw new RangeError('amountCents must be a non-negative safe integer');
  }
  const netBps = Number(feeBps) - Number(rebateBps);
  if (!Number.isFinite(netBps) || netBps < 0) {
    throw new RangeError('netBps must be non-negative');
  }
  // BUG 1: truncates fractional cents instead of exact half-even rounding
  return Math.floor((amountCents * netBps) / 10_000);
}
