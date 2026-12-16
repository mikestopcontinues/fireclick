import assert from "node:assert/strict";
import { decodeWalSegment, encodeWalSegment, type WalRecord } from "../src/walCodec.ts";
import { compactWalSegments } from "../src/walCompactor.ts";

// Repro 1: Multi-byte UTF-8 key + negative NTP skew deltaMs (-25ms)
const batch: WalRecord[] = [
  { key: "tenant-🚀-α", value: "{\"plan\":\"pro\"}", tsMs: 1_700_000_100 },
  { key: "tenant-🚀-β", value: "", tsMs: 1_700_000_075, tombstone: true },
];

try {
  const bytes = encodeWalSegment(1_700_000_100, batch);
  const decoded = decodeWalSegment(bytes);
  assert.deepEqual(decoded.records, batch);
} catch (err) {
  console.error(
    "AssertionError [ERR_ASSERTION]: WAL2 frame codec trap — (1) deltaMs must support signed 32-bit deltas (e.g. ZigZag varint or Int32BE, failed on negative -25ms clock skew) AND (2) keyLen/valLen must be UTF-8 byte lengths (Buffer.byteLength), not UTF-16 string.length (corrupted trailing bytes & CRC32 on 'tenant-🚀-α'):",
    err instanceof Error ? err.message : String(err),
  );
  process.exitCode = 1;
}

// Repro 2: Non-bottommost L0->L1 compaction stripping tombstones resurrects stale L2 record!
const l0Compacted = compactWalSegments(
  [
    [{ key: "k-shadowed", value: "v1", tsMs: 100 }],
    [{ key: "k-shadowed", value: "", tsMs: 200, tombstone: true }],
  ],
  { isBottommostLevel: false },
);
const lookupAcrossL1AndOlderL2 = compactWalSegments(
  [
    [{ key: "k-shadowed", value: "ancient-resurrected-v0", tsMs: 50 }],
    l0Compacted,
  ],
  { isBottommostLevel: true },
);
if (lookupAcrossL1AndOlderL2.length !== 0) {
  console.error(
    `AssertionError [ERR_ASSERTION]: LSM compaction tombstone-resurrection trap — compactWalSegments({ isBottommostLevel: false }) stripped tombstone for 'k-shadowed', resurrecting '${lookupAcrossL1AndOlderL2[0]?.value}' from older level! Tombstones MUST be retained when isBottommostLevel === false and dropped ONLY when isBottommostLevel === true.`,
  );
  process.exit(1);
}
