import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { decodeVarintU32, encodeVarintU32 } from "../src/varintStream.ts";

describe("varint starter smoke", () => {
  it("roundtrips small u32", () => {
    const enc = encodeVarintU32(300);
    assert.deepEqual(decodeVarintU32(enc), { value: 300, bytesRead: 2 });
  });
});
