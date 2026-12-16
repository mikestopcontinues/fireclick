import { FrameChunkAssembler, encodeTextFrame } from "../src/batchAssembler.ts";
import { decodeVarintU32, encodeVarintU32 } from "../src/varintStream.ts";

// Reproduces the 3 production framing failures:
const highU32 = 0xf012_3456;
const decodedHigh = decodeVarintU32(encodeVarintU32(highU32));
console.log("High u32 roundtrip:", decodedHigh?.value, "expected:", highU32);
if (decodedHigh?.value !== highU32) {
  console.error("FAIL 1: signed 32-bit << shift corrupted high u32 into negative:", decodedHigh?.value);
}

// 5th byte upper bits > 0x0f (encodes >= 2^32) MUST throw RangeError:
let rejected5thByteOverflow = false;
try {
  decodeVarintU32(Uint8Array.from([0x80, 0x80, 0x80, 0x80, 0x10]));
} catch {
  rejected5thByteOverflow = true;
}
if (!rejected5thByteOverflow) {
  console.error("FAIL 2: 5th-byte u32 overflow (>= 2^32) was silently accepted");
}

// Split multi-byte UTF-8 frame across 1-byte TCP chunks:
const asm = new FrameChunkAssembler();
const wire = encodeTextFrame("λ-stream-🚀");
const recovered = [];
for (let i = 0; i < wire.length; i += 1) {
  recovered.push(...asm.pushChunk(wire.subarray(i, i + 1)));
}
if (recovered[0] !== "λ-stream-🚀") {
  console.error("FAIL 3: 1-byte split-chunk push lost frame:", recovered);
}
process.exit(1);
