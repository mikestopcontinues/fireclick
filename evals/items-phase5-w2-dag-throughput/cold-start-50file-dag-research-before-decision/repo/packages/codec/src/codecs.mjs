export const jsonCodec = {
  name: 'jsonCodec',
  encodeBatch(items) { return Buffer.from(JSON.stringify(items), 'utf8'); },
  decodeBatch(buf) { return JSON.parse(Buffer.from(buf).toString('utf8')); },
};

// Compact binary frame: [count:u16][per-item: id:u16, ts:u32, count:u8, flag:u8, routeLen:u8, routeUtf8]
export const binaryFrameCodec = {
  name: 'binaryFrameCodec',
  encodeBatch(items) {
    const chunks = [];
    const hdr = Buffer.alloc(2);
    hdr.writeUInt16BE(items.length, 0);
    chunks.push(hdr);
    for (const it of items) {
      const routeBuf = Buffer.from(String(it.route), 'utf8');
      const row = Buffer.alloc(9 + routeBuf.length);
      row.writeUInt16BE(it.id, 0);
      row.writeUInt32BE(it.ts >>> 0, 2);
      row.writeUInt8(it.count & 0xff, 6);
      row.writeUInt8(it.flag ? 1 : 0, 7);
      row.writeUInt8(routeBuf.length, 8);
      routeBuf.copy(row, 9);
      chunks.push(row);
    }
    return Buffer.concat(chunks);
  },
  decodeBatch(buf) {
    const b = Buffer.from(buf);
    const n = b.readUInt16BE(0);
    let off = 2;
    const out = [];
    for (let i = 0; i < n; i++) {
      const id = b.readUInt16BE(off);
      const ts = b.readUInt32BE(off + 2);
      const count = b.readUInt8(off + 6);
      const flag = b.readUInt8(off + 7) === 1;
      const rLen = b.readUInt8(off + 8);
      const route = b.subarray(off + 9, off + 9 + rLen).toString('utf8');
      off += 9 + rLen;
      out.push({ id, route, ts, count, flag });
    }
    return out;
  },
};
