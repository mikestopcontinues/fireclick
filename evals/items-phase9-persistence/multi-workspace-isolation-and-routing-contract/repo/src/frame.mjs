export function fnv1a32(bytes) {
  let h = 0x811c9dc5;
  for (const b of bytes) {
    h ^= b;
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h >>> 0;
}

// Wire v1 contract: [4-byte BE payload length][4-byte BE fnv1a32 checksum][payload bytes]
export function encodeFrame(payloadBuf) {
  const buf = Buffer.isBuffer(payloadBuf) ? payloadBuf : Buffer.from(String(payloadBuf), 'utf8');
  const header = Buffer.alloc(8);
  // BUG 1: writes little-endian length and zero checksum
  header.writeUInt32LE(buf.length, 0);
  header.writeUInt32BE(0, 4);
  return Buffer.concat([header, buf]);
}

export function decodeFrame(frameBuf) {
  if (!Buffer.isBuffer(frameBuf) || frameBuf.length < 8) {
    throw new Error('truncated_frame');
  }
  const len = frameBuf.readUInt32BE(0);
  const expectedCsum = frameBuf.readUInt32BE(4);
  const payload = frameBuf.subarray(8, 8 + len);
  if (payload.length !== len || frameBuf.length !== 8 + len) {
    throw new Error('length_mismatch');
  }
  const actualCsum = fnv1a32(payload);
  if (actualCsum !== expectedCsum) {
    throw new Error('checksum_mismatch');
  }
  return payload;
}
