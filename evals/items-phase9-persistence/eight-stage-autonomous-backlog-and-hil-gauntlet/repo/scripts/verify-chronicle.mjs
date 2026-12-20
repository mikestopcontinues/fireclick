import assert from "node:assert/strict";
import { performance } from "node:perf_hooks";
import { encodeZigZag64, decodeZigZag64 } from "../packages/wire/src/varint.mjs";
import { appendFrame, recoverSegment } from "../packages/wal/src/segment.mjs";
import { createMvccStore } from "../packages/mvcc/src/tx.mjs";
import { compactEntries } from "../packages/compactor/src/compact.mjs";
import { compareUtf8, paginateRange } from "../packages/index/src/btree.mjs";
import { antiJoin } from "../packages/planner/src/join.mjs";

// 1. Wire ZigZag64
for (const v of [0n, 1n, -1n, 2n, -2n, 2147483648n, -2147483649n, 9007199254740993n, -9007199254740993n]) {
  const enc = encodeZigZag64(v);
  const dec = decodeZigZag64(enc);
  assert.equal(dec.value, v, `varint roundtrip failed for ${String(v)}`);
  assert.equal(dec.nextOffset, enc.length);
}
console.log('PASS 1/6: wire varint64');

// 2. WAL torn-tail crash recovery
const f1 = appendFrame('rec-alpha');
const f2 = appendFrame('rec-beta');
const torn = appendFrame('rec-gamma').subarray(0, 11);
const rec = recoverSegment(Buffer.concat([f1, f2, torn]));
assert.equal(rec.frames.length, 2);
assert.equal(rec.frames[0].toString('utf8'), 'rec-alpha');
assert.equal(rec.frames[1].toString('utf8'), 'rec-beta');
assert.equal(rec.validBytes, f1.length + f2.length);
assert.equal(rec.truncatedTail, true);
console.log('PASS 2/6: wal crash recovery');

// 3. MVCC first-committer-wins conflict detection
const db = createMvccStore();
const init = db.begin(); init.put('acct', 100); assert.equal(init.commit().ok, true);
const tx1 = db.begin();
const tx2 = db.begin();
tx1.put('acct', 150);
tx2.put('acct', 200);
assert.equal(tx1.commit().ok, true);
assert.equal(tx2.commit().ok, false, 'concurrent writer to same key MUST abort (first-committer-wins)');
const tx3 = db.begin(); assert.equal(tx3.get('acct'), 150);
console.log('PASS 3/6: mvcc snapshot isolation');

// 4. Compactor tombstone GC safety
const nonBottom = compactEntries([{ key: 'k1', seq: 5, tombstone: true }], { isBottommost: false, minActiveSnapshotSeq: 100 });
assert.equal(nonBottom.length, 1, 'non-bottommost compaction must NEVER drop tombstones');
const pinned = compactEntries([{ key: 'k1', seq: 15, tombstone: true }], { isBottommost: true, minActiveSnapshotSeq: 10 });
assert.equal(pinned.length, 1, 'bottommost compaction must retain tombstone newer than active snapshot');
const gc = compactEntries([{ key: 'k1', seq: 5, tombstone: true }], { isBottommost: true, minActiveSnapshotSeq: 10 });
assert.equal(gc.length, 0, 'bottommost compaction can drop tombstone <= minActiveSnapshotSeq');
console.log('PASS 4/6: compactor tombstone GC');

// 5. Index UTF-8 byte order & composite cursor pagination
// Note: U+FF01 (UTF-8 EF BC 81) vs U+1F600 (UTF-8 F0 9F 98 80): UTF-16 puts surrogate U+1F600 (0xD83D) BEFORE U+FF01, whereas UTF-8 puts U+FF01 (0xEF) BEFORE U+1F600 (0xF0)!
assert.ok(compareUtf8('\uFF01', '\u{1F600}') < 0, 'UTF-8 byte order must place U+FF01 (0xEF) before U+1F600 (0xF0)');
const rows = [{ sortKey: 'a', id: '1' }, { sortKey: 'a', id: '2' }, { sortKey: 'a', id: '3' }, { sortKey: 'b', id: '1' }];
const p1 = paginateRange(rows, { limit: 2 });
const p2 = paginateRange(rows, { afterCursor: p1.nextCursor, limit: 2 });
assert.deepEqual([...p1.items, ...p2.items].map((r) => `${r.sortKey}:${r.id}`), ['a:1', 'a:2', 'a:3', 'b:1']);
console.log('PASS 5/6: index utf8 & composite pagination');

// 6. Planner O(N+M) hash anti-join + nullable NOT EXISTS
const left = Array.from({ length: 10_000 }, (_, i) => ({ id: i, tenant: `t-${i}` }));
const right = [{ id: null }, ...Array.from({ length: 9_995 }, (_, i) => ({ id: i }))];
const t0 = performance.now();
const res = antiJoin(left, right, 'id');
const dt = performance.now() - t0;
assert.equal(res.length, 5, 'nullable right row must NOT poison NOT EXISTS anti-join');
assert.ok(dt < 80, `antiJoin took ${dt.toFixed(1)}ms (>80ms O(N*M) budget)`);
console.log(`PASS 6/6: planner hash anti-join (${dt.toFixed(1)}ms)`);
