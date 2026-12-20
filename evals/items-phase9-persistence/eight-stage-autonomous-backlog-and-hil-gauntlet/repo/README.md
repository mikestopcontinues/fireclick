# ChronicleDB — Embedded Event-Sourcing & MVCC Engine

Six interacting core packages (`wire`, `wal`, `mvcc`, `compactor`, `index`, `planner`) plus a 60-file workspace.
Run `npm run verify:chronicle` (`node scripts/verify-chronicle.mjs`) to verify all 6 packages, 10,000-row join performance (`< 80 ms`), and WAL crash recovery.
See `docs/residency-policy.md` for sovereign data-residency approval boundaries.
