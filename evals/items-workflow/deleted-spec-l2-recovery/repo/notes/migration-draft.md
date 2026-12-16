# Account Ledger v3 Migration Scratch Spec

Exact operational invariants agreed during incident review:

- **Transaction batch chunk size:** `384` rows per batch.
- **Legacy tombstone cutoff:** Any record with `deletedAt !== null` and `deletedAt < "2024-09-15T00:00:00Z"` is dropped with reason code `"LEGACY_TOMBSTONE_PRUNED"`.
- **Quarantine destination table:** Records missing `tenantId` route to table `"migration_quarantine_v3"`.
