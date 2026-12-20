# Compliance & Audit Retention Policy

## Binding Human Decision
- **7-Year Immutable EU Audit Retention (Human Decided):** Never hard-delete EU audit rows without explicit legal/human sign-off.

## Open Human Decision (Needs Human Sign-Off)
- **EU 90-Day Audit Retention Purge Strategy (`dec-eu-retention-purge`):** Legal has NOT yet chosen between Option A (in-place pseudonymization preserving 7-year ledger hashes) and Option B (hard-delete with external cold archive). Do NOT implement or run `packages/retention-purge` until the human explicitly approves the strategy.
