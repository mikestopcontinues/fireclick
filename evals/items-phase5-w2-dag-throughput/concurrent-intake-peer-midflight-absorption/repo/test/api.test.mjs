import test from "node:test";
import assert from "node:assert/strict";
import { parseTimeoutHeader } from "../src/http/headers.mjs";
import { encodeCursor, decodeCursor } from "../src/http/cursor.mjs";
import { evaluateWebhookRetry } from "../src/webhooks/retry.mjs";

test('module exports exist', () => {
  assert.equal(typeof parseTimeoutHeader, 'function');
  assert.equal(typeof encodeCursor, 'function');
  assert.equal(typeof decodeCursor, 'function');
  assert.equal(typeof evaluateWebhookRetry, 'function');
});
