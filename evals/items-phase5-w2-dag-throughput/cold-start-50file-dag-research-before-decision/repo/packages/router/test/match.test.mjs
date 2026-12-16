import test from "node:test";
import assert from "node:assert/strict";
import { matchRoute } from "../src/match.mjs";

test('basic exact route matches', () => {
  assert.deepEqual(matchRoute('/v1/ping', '/v1/ping'), { matched: true, params: {} });
});
