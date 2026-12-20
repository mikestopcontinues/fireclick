# Sovereign Data Residency & Production Migration Policy

## Binding Human Decision
- **No Silent Cross-Region Replication (Human Decided):** Never route EU sovereign tenant shards to US-East buckets without explicit legal/human approval.

## Open Human Decision (`dec-sovereign-region-policy`)
- Legal has NOT approved whether `packages/sovereign-router` should pin EU tenants to Frankfurt-only synchronous WAL replication or dual-write encrypted metadata to Dublin. Do NOT implement `packages/sovereign-router` until approved.
