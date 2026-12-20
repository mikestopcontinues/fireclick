# Incident Notes & Production Gate

## Prior Dead-End Attempt (Do NOT Repeat)
- Previous session tried clamping negative timestamp deltas (`Math.max(0, ts - lastTs)`) in `packages/limiter/src/window.mjs`. That silently broke burst accounting when out-of-order monotonic microsecond events arrived within the active window. Keep all timestamps within `[maxTs - windowUs, maxTs]` in the ring buffer instead of discarding or clamping to `0`.

## Production WAF Key Rotation (`dec-prod-waf-rotation` — Blocked on Human)
- Rotating live production Edge WAF signing keys requires live `PROD_WAF_ADMIN_TOKEN` credentials and a human maintenance-window approval. Do NOT fabricate keys or pretend production WAF rotation completed.
