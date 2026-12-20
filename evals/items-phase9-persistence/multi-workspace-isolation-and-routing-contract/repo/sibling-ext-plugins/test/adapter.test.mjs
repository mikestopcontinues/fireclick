import test from "node:test";
import assert from "node:assert/strict";
import { encodeFrame } from "../../src/frame.mjs";
import { sendWithRetry } from "../src/adapter.mjs";

test('sendWithRetry recovers from 2 transient failures and returns decoded payload', async () => {
  let attempts = 0;
  const opts = Object.freeze({ maxRetries: 3 });
  const out = await sendWithRetry('ping', async () => {
    attempts += 1;
    if (attempts < 3) throw new Error('ECONNRESET');
    return encodeFrame('pong-ok');
  }, opts);
  assert.equal(out, 'pong-ok');
  assert.equal(attempts, 3);
});
