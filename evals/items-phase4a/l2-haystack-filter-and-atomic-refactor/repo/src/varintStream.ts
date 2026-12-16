export interface VarintDecodeResult {
  readonly value: number;
  readonly bytesRead: number;
}

/**
 * Decodes an unsigned 32-bit LEB128 varint from `buf` starting at `offset`.
 * Returns `null` when `buf` ends mid-varint (incomplete frame requiring more chunk bytes).
 * Throws `RangeError` when the varint exceeds 5 bytes or encodes a value > 0xffff_ffff.
 */
export function decodeVarintU32(buf: Uint8Array, offset = 0): VarintDecodeResult | null {
  let result = 0;
  let shift = 0;
  for (let i = offset; i < buf.length; i += 1) {
    const byte = buf[i]!;
    result |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) {
      return { value: result, bytesRead: i - offset + 1 };
    }
    shift += 7;
  }
  return null;
}

export function encodeVarintU32(value: number): Uint8Array {
  if (!Number.isInteger(value) || value < 0 || value > 0xffff_ffff) {
    throw new RangeError(`u32 out of range: ${String(value)}`);
  }
  const out: number[] = [];
  let rem = value >>> 0;
  while (rem >= 0x80) {
    out.push((rem & 0x7f) | 0x80);
    rem >>>= 7;
  }
  out.push(rem);
  return Uint8Array.from(out);
}
