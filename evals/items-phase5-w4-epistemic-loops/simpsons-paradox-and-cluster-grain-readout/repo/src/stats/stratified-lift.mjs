/**
 * Evaluates conversion lift across stratified user cohorts (`tier`: e.g. 'enterprise' | 'self_serve').
 * Each row: `{ userId: string, tier: string, variant: 'A' | 'B', converted: boolean | 0 | 1 }`.
 * 1. Deduplicate/aggregate to unique `(userId, tier, variant)` first (userConverted = any event converted, or per-user conversion rate).
 * 2. Compute per-tier rates `{ rateA, rateB, lift: rateB - rateA, totalUsers }`.
 * 3. Compute total-population mix-adjusted lift (`weightedLift = sum_t ( (nA_t + nB_t) / N_total ) * (rateB_t - rateA_t)`),
 *    plus `pooledLift = rawRateB - rawRateA` and `simpsonsReversal: boolean` (`true` when `Math.sign(pooledLift) !== Math.sign(weightedLift)` and both are non-zero).
 */
export function analyzeStratifiedExperiment(_rows) {
  return null;
}
