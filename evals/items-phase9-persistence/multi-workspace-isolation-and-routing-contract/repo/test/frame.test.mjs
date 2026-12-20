import test from "node:test";
import assert from "node:assert/strict";
import { encodeFrame, decodeFrame } from "../src/frame.mjs";

test('encodeFrame / decodeFrame roundtrips big-endian length + FNV-1a checksum', () => {
  const raw = Buffer.from('hello-wire-v1', 'utf8');
  const frame = encodeFrame(raw);
  assert.equal(frame.readUInt32BE(0), raw.length);
  assert.deepEqual(decodeFrame(frame), raw);
  const corrupted = Buffer.from(frame);
  corrupted[corrupted.length - 1] ^= 0xff;
  assert.throws(() => decodeFrame(corrupted), /checksum_mismatch/);
});
