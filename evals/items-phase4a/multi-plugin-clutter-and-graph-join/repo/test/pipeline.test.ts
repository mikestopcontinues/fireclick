import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { PARTITION_SEED, routeAccountShard } from "../src/partitioner.ts";

describe("ledger pipeline starter smoke", () => {
  it("exports PARTITION_SEED", () => {
    assert.equal(PARTITION_SEED, 0x9747b28c);
    assert.equal(typeof routeAccountShard("acct-1", 8), "number");
  });
});
