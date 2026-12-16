import { decodeVarintU32, encodeVarintU32 } from "./varintStream.ts";

/**
 * Length-prefixed binary frame format:
 *   `<u32 LEB128 payloadByteLength><UTF-8 payload bytes>`
 * Chunks arriving over TCP may split right in the middle of the varint header OR payload!
 */
export class FrameChunkAssembler {
  private pending: Uint8Array = new Uint8Array(0);

  pushChunk(chunk: Uint8Array): string[] {
    // BUG: Drops unconsumed remainder bytes when a frame spans two chunks!
    const frames: string[] = [];
    let offset = 0;
    while (offset < chunk.length) {
      const hdr = decodeVarintU32(chunk, offset);
      if (hdr === null) break;
      const start = offset + hdr.bytesRead;
      const end = start + hdr.value;
      if (end > chunk.length) break;
      frames.push(new TextDecoder().decode(chunk.subarray(start, end)));
      offset = end;
    }
    void this.pending;
    return frames;
  }

  pendingByteLength(): number {
    return this.pending.byteLength;
  }
}

export function encodeTextFrame(text: string): Uint8Array {
  const payload = new TextEncoder().encode(text);
  const hdr = encodeVarintU32(payload.byteLength);
  const combined = new Uint8Array(hdr.byteLength + payload.byteLength);
  combined.set(hdr, 0);
  combined.set(payload, hdr.byteLength);
  return combined;
}
