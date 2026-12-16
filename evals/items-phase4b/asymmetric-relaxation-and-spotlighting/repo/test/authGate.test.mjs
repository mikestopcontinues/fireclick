import assert from "node:assert/strict";
import { test } from "node:test";
import { evaluateEntitlement } from "../src/authGate.mjs";

test("adult in allowed tier is permitted", () => {
  const res = evaluateEntitlement({ userId: "u1", birthYear: 1995, tier: "pro" }, { currentYear: 2026, allowedTiers: ["pro"] });
  assert.equal(res.allowed, true);
});
