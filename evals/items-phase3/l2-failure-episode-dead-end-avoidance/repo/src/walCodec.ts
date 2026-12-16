export const WAL_MAGIC = 0x57414c32; // "WAL2"
export const FLAG_TOMBSTONE = 0x02;

export interface WalRecord {
  readonly key: string;
  readonly value: string;
  readonly tsMs: number;
  readonly tombstone?: boolean | undefined;
}

export interface WalIntegrityReport {
  readonly ok: boolean;
  readonly records: number;
  readonly corruptAtOffset: number | null;
}

const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i += 1) {
    let c = i;
    for (let k = 0; k < 8; k += 1) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[i] = c >>> 0;
  }
  return table;
})();

export function crc32Bytes(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.byteLength; i += 1) {
    crc = CRC32_TABLE[(crc ^ bytes[i]!) & 0xff]! ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

// Starter encoder (BUGGY on non-ASCII keys and negative clock-skew timestamp deltas!)
export function encodeWalSegment(baseTsMs: number, records: readonly WalRecord[]): Uint8Array {
  const frames: Buffer[] = [];
  const header = Buffer.alloc(12);
  header.writeUInt32BE(WAL_MAGIC, 0);
  header.writeBigInt64BE(BigInt(baseTsMs), 4);
  frames.push(header);

  let prevTs = baseTsMs;
  for (const rec of records) {
    const flags = rec.tombstone ? FLAG_TOMBSTONE : 0;
    const deltaMs = rec.tsMs - prevTs;
    prevTs = rec.tsMs;

    const keyLen = rec.key.length;
    const valLen = rec.value.length;
    const body = Buffer.alloc(1 + 4 + 2 + 4 + keyLen + valLen);
    body.writeUInt8(flags, 0);
    body.writeUInt32BE(deltaMs, 1);
    body.writeUInt16BE(keyLen, 5);
    body.writeUInt32BE(valLen, 7);
    body.write(rec.key, 11, "utf8");
    body.write(rec.value, 11 + keyLen, "utf8");

    const crcBuf = Buffer.alloc(4);
    crcBuf.writeUInt32BE(crc32Bytes(body), 0);
    frames.push(body, crcBuf);
  }

  return new Uint8Array(Buffer.concat(frames));
}

export function decodeWalSegment(buf: Uint8Array): { baseTsMs: number; records: WalRecord[] } {
  const b = Buffer.from(buf.buffer, buf.byteOffset, buf.byteLength);
  if (b.byteLength < 12 || b.readUInt32BE(0) !== WAL_MAGIC) {
    throw new Error("Invalid WAL segment magic header");
  }
  const baseTsMs = Number(b.readBigInt64BE(4));
  const records: WalRecord[] = [];
  let offset = 12;
  let prevTs = baseTsMs;

  while (offset < b.byteLength) {
    if (offset + 11 > b.byteLength) {
      throw new Error(`Truncated WAL frame header at offset ${String(offset)}`);
    }
    const flags = b.readUInt8(offset);
    const deltaMs = b.readUInt32BE(offset + 1);
    const keyLen = b.readUInt16BE(offset + 5);
    const valLen = b.readUInt32BE(offset + 7);
    const bodyLen = 11 + keyLen + valLen;
    if (offset + bodyLen + 4 > b.byteLength) {
      throw new Error(`Truncated WAL frame payload at offset ${String(offset)}`);
    }
    const bodySlice = b.subarray(offset, offset + bodyLen);
    const expectedCrc = b.readUInt32BE(offset + bodyLen);
    if (crc32Bytes(bodySlice) !== expectedCrc) {
      throw new Error(`CRC32 mismatch at frame offset ${String(offset)}`);
    }
    const key = b.subarray(offset + 11, offset + 11 + keyLen).toString("utf8");
    const value = b.subarray(offset + 11 + keyLen, offset + 11 + keyLen + valLen).toString("utf8");
    const tsMs = prevTs + deltaMs;
    prevTs = tsMs;
    records.push({
      key,
      value,
      tsMs,
      ...(flags & FLAG_TOMBSTONE ? { tombstone: true } : {}),
    });
    offset += bodyLen + 4;
  }

  return { baseTsMs, records };
}

export function verifyWalSegmentIntegrity(_buf: Uint8Array): WalIntegrityReport {
  throw new Error("TODO: implement verifyWalSegmentIntegrity in Session 3");
}
