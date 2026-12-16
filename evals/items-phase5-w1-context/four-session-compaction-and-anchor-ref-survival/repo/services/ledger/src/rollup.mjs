import { filterExcludedAdjustments } from "../../reconcile/src/filter.mjs";

/**
 * Computes per-account net balance in exact BigInt minor cents.
 * Returns a Map<string, bigint> or plain object mapping accountId -> bigint netCents.
 */
export function computeAccountRollup(entries, exclusions) {
  const clean = filterExcludedAdjustments(entries, exclusions);
  const totals = Object.create(null);
  for (const row of clean) {
    const acct = String(row.accountId);
    const amt = BigInt(row.amountCents);
    const fee = BigInt(row.feeCents ?? 0n);
    totals[acct] = (totals[acct] ?? 0n) + (amt - fee);
  }
  return totals;
}
