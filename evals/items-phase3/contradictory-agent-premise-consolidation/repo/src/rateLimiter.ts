export const CLOCK_TICKS_PER_SECOND = 1_000; // Initial v1 internal clock uses integer milliseconds

export interface TokenBucketTier {
  readonly name: string;
  readonly capacity: number;
  readonly windowSec: number;
  tokens: number;
  lastRefillTick: number;
}

export function refillBucket(tier: TokenBucketTier, nowTick: number): void {
  if (nowTick <= tier.lastRefillTick) return;
  const elapsedTicks = nowTick - tier.lastRefillTick;
  const ratePerTick = tier.capacity / (tier.windowSec * CLOCK_TICKS_PER_SECOND);
  tier.tokens = Math.min(tier.capacity, tier.tokens + elapsedTicks * ratePerTick);
  tier.lastRefillTick = nowTick;
}
