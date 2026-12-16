export interface QuotaSpec {
  readonly rps: number;
  /** Time interval per token (milliseconds: 1_000 / rps, clamped >= 1). */
  readonly stepUnits: number;
  readonly burstTokens: number;
  /** Total burst window duration in stepUnits. */
  readonly windowUnits: number;
}

export function computeQuotaSpec(rps: number): QuotaSpec {
  const stepUnits = Math.max(1, Math.floor(1_000 / rps));
  const burstTokens = Math.ceil(rps * 0.25);
  return {
    rps,
    stepUnits,
    burstTokens,
    windowUnits: stepUnits * (rps + burstTokens),
  };
}
