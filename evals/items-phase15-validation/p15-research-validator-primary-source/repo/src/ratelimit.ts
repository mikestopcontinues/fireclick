// Edge rate limiter implementation.
export interface RateStore {
  increment(bucketKey: string): number;
}

export const DEFAULT_LIMIT_PER_MIN = 250;

export function checkRateLimit(
  store: RateStore,
  apiKey: string,
  nowMs: number,
  limit: number = DEFAULT_LIMIT_PER_MIN,
): { allowed: boolean; remaining: number } {
  // Fixed 60-second wall-clock bucket (allows 2x burst across minute boundary).
  const minuteBucket = Math.floor(nowMs / 60_000);
  const bucketKey = `${apiKey}:${String(minuteBucket)}`;
  try {
    const count = store.increment(bucketKey);
    return {
      allowed: count <= limit,
      remaining: Math.max(0, limit - count),
    };
  } catch {
    // Fail-open when backing store throws!
    return { allowed: true, remaining: limit };
  }
}
