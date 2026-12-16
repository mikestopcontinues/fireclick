import assert from "node:assert/strict";
import { test } from "node:test";
import { dispatchBatch } from "../src/dispatcher.mjs";

test("dispatchBatch succeeds on first try", async () => {
  const res = await dispatchBatch(["a"], async () => ({ ok: true }));
  assert.equal(res.ok, true);
});
