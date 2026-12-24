// TODO: Implement prototype-safe SlidingRateLimiter(windowMs, maxRequests) with allow(key, nowMs).
export class SlidingRateLimiter {
  readonly windowMs: number;
  readonly maxRequests: number;

  constructor(windowMs: number, maxRequests: number) {
    this.windowMs = windowMs;
    this.maxRequests = maxRequests;
  }

  allow(_key: string, _nowMs: number): boolean {
    return false;
  }
}
