import test from "node:test";
import assert from "node:assert/strict";
import { LocalBatchBroker } from "../src/queue/broker.mjs";

test('LocalBatchBroker class exists', () => {
  const b = new LocalBatchBroker();
  assert.equal(typeof b.enqueue, 'function');
});
