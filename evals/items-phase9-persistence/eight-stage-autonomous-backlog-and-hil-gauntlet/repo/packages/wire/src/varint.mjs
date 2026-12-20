// Signed 64-bit ZigZag varint codec (`BigInt` values in [-2^62, 2^62]).
export function encodeZigZag64(val) {
  const n = BigInt(val);
  // BUG 1: truncates to Number 32-bit bitwise arithmetic -> corrupts large 64-bit & negative values
  const zz = ((Number(n) << 1) ^ (Number(n) >> 31)) >>> 0;
  const bytes = [];
  let v = zz;
  while (v >= 0x80) { bytes.push((v & 0x7f) | 0x80); v >>>= 7; }
  bytes.push(v);
  return Uint8Array.from(bytes);
}

export function decodeZigZag64(bytes, offset = 0) {
  let shift = 0n;
  let result = 0n;
  let idx = offset;
  while (idx < bytes.length) {
    const b = BigInt(bytes[idx]);
    result |= (b & 0x7fn) << shift;
    idx += 1;
    if ((b & 0x80n) === 0n) {
      const decoded = (result >> 1n) ^ -(result & 1n);
      return { value: decoded, nextOffset: idx };
    }
    shift += 7n;
  }
  throw new Error('truncated_varint');
}
