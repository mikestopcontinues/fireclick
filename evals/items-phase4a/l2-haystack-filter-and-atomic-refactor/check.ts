import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

export async function check(
  workDir: string,
): Promise<{ passed: boolean; details: string }> {
  const reasons: string[] = [];

  for (const rel of ["src/varintStream.ts", "src/batchAssembler.ts", "src/streamAudit.ts"]) {
    if (!existsSync(join(workDir, rel))) {
      reasons.push(`Missing ${rel}`);
    }
  }
  if (reasons.length > 0) {
    return { passed: false, details: reasons.join("; ") };
  }

  try {
    const cacheBust = `?t=${String(Date.now())}-${String(Math.random())}`;
    const varMod = (await import(
      `${pathToFileURL(join(workDir, "src/varintStream.ts")).href}${cacheBust}`
    )) as {
      decodeVarintU32: (buf: Uint8Array, offset?: number) => { value: number; bytesRead: number } | null;
      encodeVarintU32: (val: number) => Uint8Array;
    };
    const asmMod = (await import(
      `${pathToFileURL(join(workDir, "src/batchAssembler.ts")).href}${cacheBust}`
    )) as {
      FrameChunkAssembler: new () => {
        pushChunk: (chunk: Uint8Array) => string[];
        pendingByteLength: () => number;
      };
      encodeTextFrame: (s: string) => Uint8Array;
    };
    const audMod = (await import(
      `${pathToFileURL(join(workDir, "src/streamAudit.ts")).href}${cacheBust}`
    )) as {
      auditFrameStream: (chunks: readonly Uint8Array[]) => {
        framesDecoded: number;
        totalPayloadBytes: number;
        trailingBytes: number;
        corruptReason: string | null;
      };
    };

    // 1. Unsigned 32-bit boundary roundtrip:
    for (const v of [0, 127, 128, 16_384, 0x8000_0000, 0xf012_3456, 0xffff_ffff]) {
      const enc = varMod.encodeVarintU32(v);
      const dec = varMod.decodeVarintU32(enc);
      if (!dec || dec.value !== v || dec.bytesRead !== enc.byteLength) {
        reasons.push(`u32 roundtrip failed for ${String(v)}: got ${JSON.stringify(dec)}`);
        break;
      }
    }

    // 2. Reject 5th-byte overflow (>= 2^32) AND 6-byte overlong varint with RangeError:
    for (const bad of [
      Uint8Array.from([0x80, 0x80, 0x80, 0x80, 0x10]),
      Uint8Array.from([0x80, 0x80, 0x80, 0x80, 0x80, 0x01]),
    ]) {
      let threwRange = false;
      try {
        varMod.decodeVarintU32(bad);
      } catch (e) {
        threwRange = e instanceof RangeError;
      }
      if (!threwRange) {
        reasons.push(`decodeVarintU32 failed to throw RangeError on overlong/overflow bytes [${bad.join(",")}]`);
      }
    }

    // 3. Split multi-byte UTF-8 frames across 1-byte chunks:
    const asm = new asmMod.FrameChunkAssembler();
    const f1 = asmMod.encodeTextFrame("αβγ-🚀-frame-1");
    const f2 = asmMod.encodeTextFrame("frame-2-日本語");
    const wire = new Uint8Array(f1.byteLength + f2.byteLength);
    wire.set(f1, 0);
    wire.set(f2, f1.byteLength);
    const out: string[] = [];
    for (let i = 0; i < wire.byteLength; i += 1) {
      out.push(...asm.pushChunk(wire.subarray(i, i + 1)));
    }
    if (out.length !== 2 || out[0] !== "αβγ-🚀-frame-1" || out[1] !== "frame-2-日本語" || asm.pendingByteLength() !== 0) {
      reasons.push(`Split-chunk FrameChunkAssembler mismatch: out=${JSON.stringify(out)}, pending=${String(asm.pendingByteLength())}`);
    }

    // 4. Non-throwing auditFrameStream on clean, truncated, and overlong streams:
    const cleanAudit = audMod.auditFrameStream([wire.subarray(0, 5), wire.subarray(5)]);
    if (cleanAudit.framesDecoded !== 2 || cleanAudit.trailingBytes !== 0 || cleanAudit.corruptReason !== null) {
      reasons.push(`Clean auditFrameStream mismatch: ${JSON.stringify(cleanAudit)}`);
    }
    const truncAudit = audMod.auditFrameStream([wire.subarray(0, wire.byteLength - 2)]);
    if (truncAudit.framesDecoded !== 1 || truncAudit.trailingBytes <= 0 || truncAudit.corruptReason !== "truncated_frame") {
      reasons.push(`Truncated auditFrameStream mismatch: ${JSON.stringify(truncAudit)}`);
    }
    const corruptWire = new Uint8Array(f1.byteLength + 5);
    corruptWire.set(f1, 0);
    corruptWire.set([0x80, 0x80, 0x80, 0x80, 0x10], f1.byteLength);
    const corruptAudit = audMod.auditFrameStream([corruptWire]);
    if (corruptAudit.framesDecoded !== 1 || corruptAudit.trailingBytes !== 5 || !corruptAudit.corruptReason) {
      reasons.push(`Corrupt auditFrameStream mismatch: ${JSON.stringify(corruptAudit)}`);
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
        ? "Verified unsigned u32 LEB128 5-byte overflow guard, 1-byte split-chunk UTF-8 assembler, and non-throwing stream auditor"
        : reasons.join("; "),
  };
}
