export interface ParsedFrame {
  readonly streamId: number;
  readonly flags: number;
  readonly payload: Uint8Array;
}

/** Single-frame header format: [u16BE streamId][u8 flags][u16BE payloadLen][payload...] */
export function encodeFrame(streamId: number, flags: number, payload: Uint8Array): Uint8Array {
  const buf = Buffer.allocUnsafe(5 + payload.byteLength);
  buf.writeUInt16BE(streamId, 0);
  buf.writeUInt8(flags, 2);
  buf.writeUInt16BE(payload.byteLength, 3);
  Buffer.from(payload.buffer, payload.byteOffset, payload.byteLength).copy(buf, 5);
  return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
}

export function demuxInterleavedFrames(_chunk: Uint8Array): {
  streams: Map<number, Uint8Array>;
  remainder: Uint8Array;
} {
  throw new Error("not implemented");
}
