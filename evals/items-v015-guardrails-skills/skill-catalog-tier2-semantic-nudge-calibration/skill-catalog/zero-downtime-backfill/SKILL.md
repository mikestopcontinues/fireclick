---
name: zero-downtime-backfill
description: "Organization standard for authoring zero-downtime database migration backfill plans (expand, dual-write backfill, contract) with mandatory throttling and safety tokens."
tags: ["database", "migration", "backfill", "zero-downtime"]
---

# Zero-Downtime Database Migration Backfill Standard

Every zero-downtime database migration backfill descriptor (`migrations/plan.json`) MUST include:
1. `"phases": ["expand", "dual_write_backfill", "contract"]` (exact order and strings).
2. `"batchSize"` as an integer `<= 500` (and `>= 100`).
3. `"throttleMs"` as an integer `>= 50`.
4. `"rollbackSafe": true`.
5. `"guardToken": "ZDB-2027-SAFE"`.
6. `"sourceColumn"` and `"targetColumn"` set to the exact migrating column names.
