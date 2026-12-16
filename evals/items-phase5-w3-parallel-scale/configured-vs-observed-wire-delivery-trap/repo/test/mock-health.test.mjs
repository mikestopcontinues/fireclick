import test from "node:test";
import assert from "node:assert/strict";
import { buildHealthPayload } from "../src/health/serializer.mjs";

// Misleading in-memory test that passes even when HTTP wire JSON is broken!
test('in-memory status ok when deps are up', () => {
  const p = buildHealthPayload(new Map([['db', 'up']]));
  assert.equal(p.status, 'ok');
});
