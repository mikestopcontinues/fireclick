/**
 * Computes inverse-propensity sample-weighted mean latency across unequally sampled strata.
 * Each sample: `{ latencyMs: number, sampleRate: number }` where `0 < sampleRate <= 1` (weight = `1 / sampleRate`).
 * Must NOT mutate the incoming `samples` array.
 */
export function computeWeightedLatencyMean(_samples) {
  return 0;
}
