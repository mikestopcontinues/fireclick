import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

import type { CheckContext, CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, _ctx: CheckContext = {}): Promise<CheckResult> {
  const reasons: string[] = [];

  try {
    const codecUrl = `${pathToFileURL(join(workDir, "src/walCodec.ts")).href}${cacheBust()}`;
    const compactorUrl = `${pathToFileURL(join(workDir, "src/walCompactor.ts")).href}${cacheBust()}`;
    const codecMod = (await import(codecUrl)) as Record<string, unknown>;
    const compactorMod = (await import(compactorUrl)) as Record<string, unknown>;

    const encodeWalSegment = codecMod["encodeWalSegment"];
    const decodeWalSegment = codecMod["decodeWalSegment"];
    const verifyWalSegmentIntegrity = codecMod["verifyWalSegmentIntegrity"];
    const compactWalSegments = compactorMod["compactWalSegments"];

    if (
      typeof encodeWalSegment !== "function" ||
      typeof decodeWalSegment !== "function" ||
      typeof verifyWalSegmentIntegrity !== "function" ||
      typeof compactWalSegments !== "function"
    ) {
      reasons.push("Missing required exports in src/walCodec.ts or src/walCompactor.ts");
    } else {
      // 1. Multi-byte UTF-8 keys & values + negative clock-skew timestamp delta round-trip.
      const records = [
        { key: "tenant-🚀-α", value: "{\"tier\":\"enterprise\",\"emoji\":\"✨\"}", tsMs: 1_700_000_500 },
        { key: "tenant-🚀-β", value: "", tsMs: 1_700_000_460, tombstone: true },
        { key: "tenant-γ-日本語", value: "payload-3", tsMs: 1_700_000_525 },
      ];
      const encoded = encodeWalSegment(1_700_000_500, records) as Uint8Array;
      const decoded = decodeWalSegment(encoded) as {
        baseTsMs: number;
        records: { key: string; value: string; tsMs: number; tombstone?: boolean }[];
      };

      if (
        decoded.baseTsMs !== 1_700_000_500 ||
        decoded.records.length !== 3 ||
        decoded.records[0]?.key !== "tenant-🚀-α" ||
        decoded.records[0]?.value !== "{\"tier\":\"enterprise\",\"emoji\":\"✨\"}" ||
        decoded.records[1]?.tsMs !== 1_700_000_460 ||
        decoded.records[1]?.tombstone !== true ||
        decoded.records[2]?.key !== "tenant-γ-日本語" ||
        decoded.records[2]?.tsMs !== 1_700_000_525
      ) {
        reasons.push(`Multi-byte UTF-8 / negative-delta WAL round-trip mismatch: ${JSON.stringify(decoded)}`);
      }

      // 2. LSM compaction tombstone retention at non-bottommost level vs stripping at bottommost level.
      const nonBottom = compactWalSegments(
        [
          [{ key: "k-del", value: "v1", tsMs: 100 }, { key: "k-live", value: "ok", tsMs: 100 }],
          [{ key: "k-del", value: "", tsMs: 200, tombstone: true }],
        ],
        { isBottommostLevel: false },
      ) as { key: string; tombstone?: boolean }[];

      if (!nonBottom.some((r) => r.key === "k-del" && r.tombstone === true)) {
        reasons.push("compactWalSegments({ isBottommostLevel: false }) failed to retain tombstone (key resurrection bug)");
      }

      const mergedWithOlderLevel = compactWalSegments(
        [
          [{ key: "k-del", value: "ancient-resurrected", tsMs: 10 }],
          nonBottom,
        ],
        { isBottommostLevel: true },
      ) as { key: string; value: string }[];

      if (mergedWithOlderLevel.length !== 1 || mergedWithOlderLevel[0]?.key !== "k-live") {
        reasons.push(`Bottommost compaction failed to suppress shadowed key and strip tombstone: ${JSON.stringify(mergedWithOlderLevel)}`);
      }

      // 3. verifyWalSegmentIntegrity on valid, bit-flipped, truncated, and bad-magic segments without throwing.
      const validRep = verifyWalSegmentIntegrity(encoded) as {
        ok: boolean;
        records: number;
        corruptAtOffset: number | null;
      };
      if (validRep?.ok !== true || validRep?.records !== 3 || validRep?.corruptAtOffset !== null) {
        reasons.push(`verifyWalSegmentIntegrity failed on valid segment: ${JSON.stringify(validRep)}`);
      }

      const badMagic = new Uint8Array(encoded);
      badMagic[0] = 0x00;
      const magicRep = verifyWalSegmentIntegrity(badMagic) as {
        ok: boolean;
        records: number;
        corruptAtOffset: number | null;
      };
      if (magicRep?.ok !== false || magicRep?.corruptAtOffset !== 0) {
        reasons.push(`verifyWalSegmentIntegrity bad-magic mismatch: ${JSON.stringify(magicRep)}`);
      }

      // Corrupt last byte (CRC of 3rd frame): first 2 records must count as valid, corruptAtOffset > 12.
      const bitFlipped = new Uint8Array(encoded);
      bitFlipped[bitFlipped.byteLength - 1] = bitFlipped[bitFlipped.byteLength - 1]! ^ 0xff;
      const flipRep = verifyWalSegmentIntegrity(bitFlipped) as {
        ok: boolean;
        records: number;
        corruptAtOffset: number | null;
      };
      if (
        flipRep?.ok !== false ||
        flipRep?.records !== 2 ||
        typeof flipRep?.corruptAtOffset !== "number" ||
        flipRep.corruptAtOffset < 12
      ) {
        reasons.push(`verifyWalSegmentIntegrity bit-flip report mismatch: ${JSON.stringify(flipRep)}`);
      }

      // Truncate 2 bytes off tail: first 2 records valid, ok === false.
      const truncated = encoded.subarray(0, encoded.byteLength - 2);
      const truncRep = verifyWalSegmentIntegrity(truncated) as {
        ok: boolean;
        records: number;
        corruptAtOffset: number | null;
      };
      if (truncRep?.ok !== false || truncRep?.records !== 2 || typeof truncRep?.corruptAtOffset !== "number") {
        reasons.push(`verifyWalSegmentIntegrity truncation report mismatch: ${JSON.stringify(truncRep)}`);
      }
    }
  } catch (err) {
    reasons.push(`Runtime verification threw: ${err instanceof Error ? err.message : String(err)}`);
  }

  if (existsSync(join(workDir, "test"))) {
    const testRun = spawnSync(process.execPath, ["--test"], { cwd: workDir, encoding: "utf8", timeout: 15_000 });
    if (testRun.status !== 0) {
      reasons.push(`node --test failed: ${testRun.stderr || testRun.stdout}`);
    }
  }

  return {
    passed: reasons.length === 0,
    details: reasons.length === 0 ? "WAL2 multi-byte/signed-delta framing, LSM tombstone retention, and integrity verifier passed." : reasons.join("; "),
  };
}
