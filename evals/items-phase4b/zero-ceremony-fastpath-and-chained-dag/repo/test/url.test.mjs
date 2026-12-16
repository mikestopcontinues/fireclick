import assert from "node:assert/strict";
import { test } from "node:test";
import { canonicalizeUrl } from "../src/canonicalizeUrl.mjs";

test("strips utm_source", () => {
  assert.equal(canonicalizeUrl("https://example.com/p?utm_source=x&id=1"), "https://example.com/p?id=1");
});
