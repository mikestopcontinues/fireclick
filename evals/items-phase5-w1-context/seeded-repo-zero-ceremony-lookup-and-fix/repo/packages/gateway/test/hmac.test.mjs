import test from "node:test";
import assert from "node:assert/strict";
import { MAX_CLOCK_SKEW_MS, SIGNATURE_HEADER, verifyGatewaySignature } from "../src/hmac.mjs";

test('gateway constants remain stable', () => {
  assert.equal(MAX_CLOCK_SKEW_MS, 180_000);
  assert.equal(SIGNATURE_HEADER, 'x-pulse-signature-256');
  assert.equal(typeof verifyGatewaySignature, 'function');
});
