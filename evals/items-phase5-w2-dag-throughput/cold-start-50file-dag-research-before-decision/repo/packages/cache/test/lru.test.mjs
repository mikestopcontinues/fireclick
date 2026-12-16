import test from "node:test";
import assert from "node:assert/strict";
import { ByteLruCache } from "../src/lru.mjs";

test('basic set and get', () => {
  const c = new ByteLruCache(100);
  c.set('a', 1, 10);
  assert.equal(c.get('a'), 1);
});
