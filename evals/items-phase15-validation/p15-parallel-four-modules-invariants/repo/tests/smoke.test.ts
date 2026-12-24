import test from "node:test";
import assert from "node:assert/strict";
import { signHmacToken } from "../src/index.ts";

test("signHmacToken returns dotted format", () => {
  const tok = signHmacToken(2000, "sec");
  assert.equal(tok.split(".").length, 2);
});
