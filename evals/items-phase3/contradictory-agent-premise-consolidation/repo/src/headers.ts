// Legacy v0 prototype comment (OBSOLETE): RateLimit-Reset previously emitted Unix epoch milliseconds.
export interface RateLimitSnapshot {
  readonly capacity: number;
  readonly windowSec: number;
  readonly remaining: number;
  /** Time remaining until full or needed token refill, in the limiter's internal clock unit. */
  readonly resetAfterUs: number;
}

export interface IetfRateLimitHeaders {
  readonly "RateLimit-Limit": string;
  readonly "RateLimit-Remaining": string;
  readonly "RateLimit-Reset": string;
  readonly "RateLimit-Policy": string;
}

export function formatRateLimitHeaders(_snap: RateLimitSnapshot): IetfRateLimitHeaders {
  throw new Error("TODO: implement formatRateLimitHeaders in Session 2");
}
