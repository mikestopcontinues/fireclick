import test from "node:test";
import assert from "node:assert/strict";
import { verifyPaymentsWebhook } from "../src/webhook-verify.mjs";
test("rejects missing headers", () => {
  const res = verifyPaymentsWebhook({ headers: {}, rawBody: '{}', secret: 's', nowEpochSec: 1700000000 });
  assert.equal(res.ok, false);
});