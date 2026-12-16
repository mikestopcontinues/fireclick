import test from "node:test";
import assert from "node:assert/strict";
import { reconcileTransfers } from "../src/ledger/reconcile.mjs";
test('reconcile loads', () => { assert.equal(typeof reconcileTransfers, 'function'); });
