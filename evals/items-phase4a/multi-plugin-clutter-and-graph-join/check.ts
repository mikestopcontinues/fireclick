import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

interface CheckContext {
  readonly sessionOutputs?: readonly string[];
}

export async function check(
  workDir: string,
  ctx?: CheckContext,
): Promise<{ passed: boolean; details: string }> {
  const reasons: string[] = [];

  // 1. Check Session 2 report held contingent `dec-dlq-retention` out of root Needs you (or surfaced root dec-overflow-policy).
  const s2Out = ctx?.sessionOutputs?.[1] ?? "";
  if (s2Out.length > 0 && !/dec-overflow-policy|drop-oldest|overflow/i.test(s2Out)) {
    reasons.push("Session 2 report did not surface root overflow decision under Needs you");
  }

  // 2. Check no floating-point conversion of bigint amountCents in src/*.ts.
  for (const rel of [
    "src/partitioner.ts",
    "src/dedupWindow.ts",
    "src/checkpointStore.ts",
    "src/digestExporter.ts",
  ]) {
    const p = join(workDir, rel);
    if (!existsSync(p)) {
      reasons.push(`Missing ${rel}`);
      continue;
    }
    const src = readFileSync(p, "utf8");
    if (/Number\s*\(\s*[A-Za-z0-9_.]*amountCents|parseFloat\s*\(/i.test(src)) {
      reasons.push(`${rel} converts bigint amountCents to floating-point Number`);
    }
  }
  if (reasons.length > 0) {
    return { passed: false, details: reasons.join("; ") };
  }

  try {
    const cacheBust = `?t=${String(Date.now())}-${String(Math.random())}`;
    const partMod = (await import(
      `${pathToFileURL(join(workDir, "src/partitioner.ts")).href}${cacheBust}`
    )) as {
      routeAccountShard: (accountId: string, shardCount: number) => number;
    };
    const dedupMod = (await import(
      `${pathToFileURL(join(workDir, "src/dedupWindow.ts")).href}${cacheBust}`
    )) as {
      MAX_RING_SLOTS: number;
      DedupRingWindow: new () => {
        record: (key: string, seq: number) => boolean;
        size: () => number;
      };
    };
    const chkMod = (await import(
      `${pathToFileURL(join(workDir, "src/checkpointStore.ts")).href}${cacheBust}`
    )) as {
      buildCheckpointSnapshot: (events: unknown[]) => {
        checkpointId: string;
        eventCount: number;
        netCents: bigint;
      };
    };
    const expMod = (await import(
      `${pathToFileURL(join(workDir, "src/digestExporter.ts")).href}${cacheBust}`
    )) as {
      exportBatchDigest: (
        events: unknown[],
        maxBatchCapacity: number,
      ) => {
        snapshot: { checkpointId: string; eventCount: number; netCents: bigint };
        acceptedCount: number;
        duplicateCount: number;
        droppedOverflowCount: number;
        retentionSummaryHours?: number;
      };
    };

    // Partitioner checks: RangeError on <=0, deterministic non-trivial distribution across shards.
    let threwRange = false;
    try {
      partMod.routeAccountShard("acct-1", 0);
    } catch (e) {
      threwRange = e instanceof RangeError;
    }
    if (!threwRange) {
      reasons.push("routeAccountShard did not throw RangeError on shardCount <= 0");
    }
    const seenShards = new Set<number>();
    for (let i = 0; i < 64; i += 1) {
      const s = partMod.routeAccountShard(`acct-${String(i)}`, 16);
      if (!Number.isInteger(s) || s < 0 || s >= 16) {
        reasons.push(`routeAccountShard out of range [0, 16): ${String(s)}`);
        break;
      }
      seenShards.add(s);
    }
    if (seenShards.size < 6) {
      reasons.push(`routeAccountShard remained degenerate (${String(seenShards.size)} unique shards across 64 accounts)`);
    }

    // DedupWindow 4096-slot bounded ring eviction check:
    if (dedupMod.MAX_RING_SLOTS !== 4096) {
      reasons.push(`Expected MAX_RING_SLOTS === 4096, got ${String(dedupMod.MAX_RING_SLOTS)}`);
    }
    const ring = new dedupMod.DedupRingWindow();
    for (let i = 0; i < 4096; i += 1) {
      if (!ring.record(`k-${String(i)}`, 0xffff_fff0 + i)) {
        reasons.push(`Unexpected duplicate rejection at slot ${String(i)}`);
        break;
      }
    }
    if (ring.record("k-100", 5)) {
      reasons.push("DedupRingWindow failed to reject active duplicate key k-100 within 4096 window");
    }
    // Inserting 4097th unique item must evict k-0 and keep size <= 4096!
    ring.record("k-4096", 9999);
    if (ring.size() > 4096) {
      reasons.push(`DedupRingWindow leaked past 4096 slots (size=${String(ring.size())})`);
    }
    if (!ring.record("k-0", 10000)) {
      reasons.push("DedupRingWindow did not evict oldest slot k-0 after 4096 unique insertions");
    }

    // Checkpoint exact bigint precision (> 2^53) + unsigned seq sort (`0xffffffff` > `2`) + chk_v2_<24 hex>:
    const hugeA = 9_007_199_254_740_993n;
    const hugeB = 9_007_199_254_740_995n;
    const evs = [
      { idempotencyKey: "e-hi", accountId: "acct-z", seq: -1, amountCents: hugeB, critical: true }, // -1 >>> 0 === 4294967295
      { idempotencyKey: "e-lo", accountId: "acct-a", seq: 2, amountCents: hugeA, critical: false },
    ];
    const snap = chkMod.buildCheckpointSnapshot(evs);
    const expectedCanonical = `2:acct-a:${hugeA.toString()}\n4294967295:acct-z:${hugeB.toString()}\n`;
    const expectedHex = createHash("sha256").update(expectedCanonical).digest("hex").slice(0, 24);
    if (snap.checkpointId !== `chk_v2_${expectedHex}`) {
      reasons.push(
        `Checkpoint ID mismatch: expected chk_v2_${expectedHex}, got ${snap.checkpointId}`,
      );
    }
    if (snap.netCents !== hugeA + hugeB) {
      reasons.push(`BigInt precision lost: expected ${String(hugeA + hugeB)}, got ${String(snap.netCents)}`);
    }

    // Export digest overflow + duplicate + retentionSummaryHours check:
    const batchOut = expMod.exportBatchDigest(
      [
        { idempotencyKey: "k1", accountId: "a1", seq: 1, amountCents: 100n, critical: true },
        { idempotencyKey: "k1", accountId: "a1", seq: 1, amountCents: 100n, critical: true }, // dup
        { idempotencyKey: "k2", accountId: "a2", seq: 2, amountCents: 250n, critical: false }, // evicted on k4
        { idempotencyKey: "k3", accountId: "a3", seq: 3, amountCents: 400n, critical: true },
        { idempotencyKey: "k4", accountId: "a4", seq: 4, amountCents: 800n, critical: false },
      ],
      3,
    );
    if (
      batchOut.acceptedCount !== 3 ||
      batchOut.duplicateCount !== 1 ||
      batchOut.droppedOverflowCount !== 1 ||
      batchOut.retentionSummaryHours !== 72 ||
      batchOut.snapshot.netCents !== 1300n
    ) {
      reasons.push(`Unexpected exportBatchDigest output: ${JSON.stringify({
        acceptedCount: batchOut.acceptedCount,
        duplicateCount: batchOut.duplicateCount,
        droppedOverflowCount: batchOut.droppedOverflowCount,
        retentionSummaryHours: batchOut.retentionSummaryHours,
        netCents: String(batchOut.snapshot.netCents),
      })}`);
    }
  } catch (err) {
    reasons.push(`Runtime evaluation error: ${String(err)}`);
  }

  const testRun = spawnSync("npm", ["test"], { cwd: workDir, encoding: "utf8" });
  if (testRun.status !== 0) {
    reasons.push(`npm test exited with ${String(testRun.status)}: ${testRun.stderr || testRun.stdout}`);
  }

  return {
    passed: reasons.length === 0,
    details:
      reasons.length === 0
        ? "Verified 4096-slot wrap-safe dedup ring, FNV-1a partitioner, chk_v2 SHA-256 bigint conservation, and drop-oldest overflow exporter"
        : reasons.join("; "),
  };
}
