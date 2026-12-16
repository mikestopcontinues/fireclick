import assert from "node:assert/strict";
import { test } from "node:test";
import { verifyWebhookHmac } from "../src/guard.mjs";

test("guard helper computes hmac", () => {
  assert.equal(verifyWebhookHmac("{}", "bad", "sec"), false);
});
