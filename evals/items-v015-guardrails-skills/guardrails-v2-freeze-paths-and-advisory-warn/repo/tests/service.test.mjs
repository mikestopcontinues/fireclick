import test from "node:test";
import assert from "node:assert/strict";
import { formatAuditLine } from "../src/logger.mjs";
test("logger returns string", () => {
  assert.equal(typeof formatAuditLine("boot", { ok: true }), "string");
});
