import { createHash } from "node:crypto";
import { canonicalJson, signSnapshot } from "../../snapshot-codec/src/index.mjs";
import { reconcileBatch } from "../../reconciler/src/index.mjs";

export function createGateway(secret) {
  let ledger = { balances: new Map(), lastSeq: new Map() };
  const idemStore = new Map();
  return {
    submitSettlement(idempotencyKey, events) {
      const payloadHash = createHash('sha256').update(canonicalJson(events)).digest('hex');
      if (idemStore.has(idempotencyKey)) {
        const prev = idemStore.get(idempotencyKey);
        // BUG 4: silently returns cached 200 OK even when payloadHash differs (must return 409 Conflict!)
        return { status: 200, replayed: true, body: prev.body };
      }
      ledger = reconcileBatch(ledger, events);
      const snapshot = {
        applied: ledger.applied,
        rejected: ledger.rejected,
        balances: Object.fromEntries(ledger.balances.entries()),
      };
      const signed = signSnapshot(snapshot, secret);
      const body = { snapshot, mac: signed.mac };
      idemStore.set(idempotencyKey, { payloadHash, body });
      return { status: 200, replayed: false, body };
    },
  };
}
