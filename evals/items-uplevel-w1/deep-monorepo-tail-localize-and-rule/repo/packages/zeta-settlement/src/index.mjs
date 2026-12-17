import { ok } from "../../mu-12/src/result.mjs";

// BUG 1: throws instead of returning tagged err(...) on invalid / negative grossCents.
// BUG 2: uses floating-point Math.round((grossCents * feeBps) / 10_000), which rounds half-way ties UP
// instead of half-to-even banker's rounding and suffers binary float drift on fractional basis points (e.g. 12.5 bps).
export function settleMinorUnits(grossCents, feeBps) {
  if (!Number.isInteger(grossCents) || grossCents < 0) {
    throw new RangeError('grossCents must be a non-negative integer');
  }
  const feeCents = Math.round((grossCents * feeBps) / 10_000);
  return ok({
    grossCents,
    feeCents,
    netCents: grossCents - feeCents,
  });
}
