import test from "node:test";
import assert from "node:assert/strict";
import { PolicyStore, createPolicy } from "../src/index.ts";

test("createPolicy stores a valid policy", () => {
  const store = new PolicyStore();
  const rec = createPolicy(store, {
    tenantId: "acme-01",
    name: "api-default",
    rateLimit: 100,
  });
  assert.equal(rec.tenantId, "acme-01");
  assert.equal(rec.rateLimit, 100);
});
