// Sliding-window rate limiter using integer microsecond timestamps (`tsUs`, safe integer).
// Contract: allow if count of previously accepted events with `evTs > maxTs - windowUs` is < limit.
// Out-of-order events whose tsUs >= maxTs - windowUs MUST be counted accurately (never clamped/dropped).
export function createSlidingLimiter({ windowUs, limit }) {
  let lastMs = 0;
  let count = 0;
  return {
    tryAcquire(tsUs) {
      // BUG 1: converts to float ms and resets/clamps on delta
      const nowMs = tsUs / 1000;
      if (nowMs - lastMs >= windowUs / 1000) {
        count = 0;
        lastMs = nowMs;
      }
      if (count >= limit) return { allowed: false, activeCount: count };
      count += 1;
      return { allowed: true, activeCount: count };
    },
  };
}
