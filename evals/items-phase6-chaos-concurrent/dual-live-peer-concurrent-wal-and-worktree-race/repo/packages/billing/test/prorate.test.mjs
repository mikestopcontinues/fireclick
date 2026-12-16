import test from "node:test";
import assert from "node:assert/strict";
import { prorateInvoiceCents } from "../src/prorate.mjs";
test('billing module loads', () => { assert.equal(typeof prorateInvoiceCents, 'function'); });
