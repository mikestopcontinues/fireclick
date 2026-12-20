# EdgeGuard Telemetry & Security Triage

Monorepo containing:
- `packages/limiter`: integer-microsecond sliding-window rate limiter
- `packages/aggregator`: shard-epoch deduplicating metric rollup
- `packages/audit-triage`: classifies `data/audit-events.json` into `reports/triage-summary.json`

Run `npm test` (`node scripts/run-tests.mjs`) to verify all modules and triage output.
See `docs/incident-notes.md` for prior debugging notes and production WAF rotation status.
