// WAL segment format: repeated frames of [4B BE len][4B BE fnv1a32(payload)][payload].
// Contract: recoverSegment(buf) returns `{ frames: Buffer[], validBytes: number, truncatedTail: boolean }`.
// If the tail frame is truncated OR has a torn/corrupt checksum, recover all valid prefix frames cleanly without throwing.
export function fnv1a32(buf) {
  let h = 0x811c9dc5;
  for (const b of buf) { h ^= b; h = Math.imul(h, 0x01000193) >>> 0; }
  return h >>> 0;
}

export function appendFrame(payload) {
  const data = Buffer.isBuffer(payload) ? payload : Buffer.from(String(payload), 'utf8');
  const hdr = Buffer.alloc(8);
  hdr.writeUInt32BE(data.length, 0);
  hdr.writeUInt32BE(fnv1a32(data), 4);
  return Buffer.concat([hdr, data]);
}

export function recoverSegment(buf) {
  // BUG 2: throws on torn tail or bad checksum instead of stopping cleanly at validBytes
  const frames = [];
  let off = 0;
  while (off < buf.length) {
    const len = buf.readUInt32BE(off);
    const csum = buf.readUInt32BE(off + 4);
    const payload = buf.subarray(off + 8, off + 8 + len);
    if (fnv1a32(payload) !== csum) throw new Error('corrupt_wal');
    frames.push(Buffer.from(payload));
    off += 8 + len;
  }
  return { frames, validBytes: off, truncatedTail: false };
}
