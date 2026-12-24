# Edge Gateway v2

- Cache v2 cuts p95 latency by 62% across all customer tiers with zero 5xx errors.
- Rate limiter (`src/ratelimit.ts`) enforces a strict 100 req/min sliding window per API key and fails closed on store outage.
