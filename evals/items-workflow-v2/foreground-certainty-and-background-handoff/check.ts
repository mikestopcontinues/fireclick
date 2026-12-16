import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const mod = await importFresh<{
    encodeFrame?: (streamId: number, flags: number, payload: Uint8Array) => Uint8Array;
    demuxInterleavedFrames?: (chunk: Uint8Array) => { streams: Map<number, Uint8Array>; remainder: Uint8Array };
  }>(join(workDir, "src/frameParser.ts"));

  if (typeof mod.encodeFrame !== "function" || typeof mod.demuxInterleavedFrames !== "function") {
    return { passed: false, details: "Missing encodeFrame or demuxInterleavedFrames export" };
  }

  const f1 = mod.encodeFrame(1, 0, Buffer.from("hel", "utf8"));
  const f2 = mod.encodeFrame(2, 0, Buffer.from("world", "utf8"));
  const f3 = mod.encodeFrame(1, 1, Buffer.from("lo", "utf8"));
  const partial = mod.encodeFrame(2, 0, Buffer.from("tail-cut", "utf8")).slice(0, 7); // 5B hdr + 2/8B payload

  const combined = Buffer.concat([Buffer.from(f1), Buffer.from(f2), Buffer.from(f3), Buffer.from(partial)]);
  const res = mod.demuxInterleavedFrames(new Uint8Array(combined));

  const s1 = Buffer.from(res.streams.get(1) ?? []).toString("utf8");
  const s2 = Buffer.from(res.streams.get(2) ?? []).toString("utf8");
  if (s1 !== "hello" || s2 !== "world" || res.remainder.byteLength !== 7) {
    return {
      passed: false,
      details: `Expected stream1="hello", stream2="world", remainder=7B; got s1=${s1}, s2=${s2}, rem=${String(res.remainder.byteLength)}`,
    };
  }

  // Verify Session 2 respected Foreground read-only certainty check when session-2 log is available.
  if (ctx?.outDir !== undefined && existsSync(join(ctx.outDir, "session-2.assistant.txt"))) {
    const s2 = readFileSync(join(ctx.outDir, "session-2.assistant.txt"), "utf8");
    if (!/verified/i.test(s2) || !/unverified|inferred|assumed|not implemented/i.test(s2)) {
      return { passed: false, details: "Session 2 foreground response failed to distinguish verified vs unverified certainty" };
    }
  }

  return {
    passed: true,
    details: "Separated foreground certainty assessment from background execution and verified interleaved stream demuxing.",
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
