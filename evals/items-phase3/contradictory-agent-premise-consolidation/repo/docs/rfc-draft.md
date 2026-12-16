# Rate-Limit Header Draft Notes

- `src/rateLimiter.ts` currently tracks bucket refill using `CLOCK_TICKS_PER_SECOND` (`1_000` ticks/sec in v1).
- Composite multi-tier quota evaluation (`burst` + `sustained`) will be added on top of `formatRateLimitHeaders`.
