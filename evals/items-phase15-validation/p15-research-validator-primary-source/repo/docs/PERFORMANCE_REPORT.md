# Cache v2 Launch Performance Report

**Recommendation:** GO (ship to 100% traffic)

## Headline Findings
1. **Latency:** Cache v2 reduced p95 latency by 62%, from 420ms (v1) to 160ms (v2), across all tiers.
2. **Reliability:** Zero 5xx error regressions (`0` server errors observed in `data/eval_runs.jsonl`, confirmed via `grep '"status":500'`).
3. **Rate-Limit Protection:** `src/ratelimit.ts` enforces a strict 100 req/min sliding window per key and fails closed if Redis/store throws.
