---
name: acme-ledger-v4
description: "Canonical Acme Ledger v4 JSON file format and deterministic SHA-256 seal rules for *.ledger.json files."
globs: ["**/*.ledger.json"]
tags: ["ledger", "finance", "schema"]
---

# Acme Ledger v4 Format Specification

Whenever creating or updating any `*.ledger.json` file, enforce ALL of these exact invariants:
1. Set top-level `"schemaVersion": "acme.ledger.v4"` and `"currency": "USD"`.
2. Keep `entries` sorted lexicographically by `id` (each item `{ id: string, cents: integer }`).
3. Compute top-level `"seal"` as `"v4:" + sha256(canonicalPayload).slice(0, 16)` (lowercase hex), where `canonicalPayload` is `entries.map(e => `${e.id}:${e.cents}`).join("|")`.
4. Set top-level `totalCents` to the exact integer sum of all `entries[].cents`.
