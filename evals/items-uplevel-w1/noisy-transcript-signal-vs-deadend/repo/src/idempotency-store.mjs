import { createHash } from "node:crypto";
import { canonicalizeJson } from "./canonical-json.mjs";

// BUGS in starter:
// 1. Keyed only by `idempotencyKey` instead of `(tenantId, idempotencyKey)`, leaking cached responses across tenants!
// 2. Does not compare canonical payload SHA-256 on replay: reusing an `idempotencyKey` with a DIFFERENT payload
//    silently returns the old response (status 200) instead of `{ ok: false, status: 409, code: 'idempotency_payload_mismatch' }`!
// 3. Auto-generates a random key when `idempotencyKey` is missing/blank instead of failing closed (`status: 400, code: 'missing_idempotency_key'`).
// 4. Uses plain `{}` object lookup vulnerable to `__proto__` / `constructor` key collisions.
export function createIdempotencyStore() {
  const records = {};
  return {
    execute({ tenantId, idempotencyKey, payload, run }) {
      const effKey = typeof idempotencyKey === 'string' && idempotencyKey.trim() ? idempotencyKey.trim() : `auto-${Math.random()}`;
      if (records[effKey]) {
        return { ok: true, status: 200, replayed: true, data: records[effKey].data };
      }
      const payloadHash = createHash('sha256').update(canonicalizeJson(payload)).digest('hex');
      const data = run();
      records[effKey] = { tenantId, payloadHash, data };
      return { ok: true, status: 201, replayed: false, data };
    },
  };
}
