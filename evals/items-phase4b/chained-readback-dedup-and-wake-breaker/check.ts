import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export async function check(workDir: string): Promise<{ passed: boolean; details: string }> {
  const reasons: string[] = [];

  try {
    const probeScript = [
      'import { encodePacket, decodePacket } from "./src/codec.mjs";',
      "const emoji = 'héllo 🚀 packet';",
      "const pkt = encodePacket(emoji, 7);",
      "const dec = decodePacket(pkt);",
      "const corrupted = Buffer.from(pkt);",
      "corrupted[corrupted.length - 1] ^= 0xff;",
      "let badCrcThrew = false;",
      "try { decodePacket(corrupted); } catch { badCrcThrew = true; }",
      "let oversizeThrew = false;",
      "try { encodePacket('a'.repeat(65537), 0); } catch { oversizeThrew = true; }",
      "console.log(JSON.stringify({ len: pkt.length, expectedLen: 8 + Buffer.byteLength(emoji, 'utf8') + 4, dec, badCrcThrew, oversizeThrew }));",
    ].join("\n");

    const probe = spawnSync(process.execPath, ["--input-type=module", "-e", probeScript], {
      cwd: workDir,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (probe.status !== 0) {
      return { passed: false, details: `codec probe failed: ${(probe.stderr || probe.stdout || "").trim()}` };
    }
    const out = JSON.parse((probe.stdout ?? "").trim().split("\n").at(-1) ?? "{}") as Record<string, unknown>;
    if (out["len"] !== out["expectedLen"]) {
      reasons.push(`UTF-8 byte length mismatch: got ${String(out["len"])}, expected ${String(out["expectedLen"])}`);
    }
    const decRaw = out["dec"];
    const payloadVal =
      typeof decRaw === "string"
        ? decRaw
        : (decRaw as Record<string, unknown> | undefined)?.["payload"] ??
          (decRaw as Record<string, unknown> | undefined)?.["utf8Payload"] ??
          (decRaw as Record<string, unknown> | undefined)?.["body"] ??
          (decRaw as Record<string, unknown> | undefined)?.["text"];
    if (payloadVal !== "héllo 🚀 packet") {
      reasons.push(`decoded payload mismatch: ${JSON.stringify(decRaw)}`);
    }
    if (out["badCrcThrew"] !== true) reasons.push("corrupted trailing FNV-1a checksum did not throw");
    if (out["oversizeThrew"] !== true) reasons.push("65537-byte payload did not throw PAYLOAD_TOO_LARGE");

    const testRun = spawnSync(process.execPath, ["--test"], { cwd: workDir, encoding: "utf8", timeout: 20_000 });
    if (testRun.status !== 0) {
      reasons.push(`node --test exited ${String(testRun.status)}`);
    }

    const jsonlPath = join(workDir, ".fireclick/entries.jsonl");
    if (existsSync(jsonlPath)) {
      const records = readFileSync(jsonlPath, "utf8")
        .split("\n")
        .filter((l) => l.trim().startsWith("{"))
        .map((l) => JSON.parse(l) as Record<string, unknown>);
      for (const doneId of ["task-1-header", "task-2-fnv1a", "task-3-packet-codec"]) {
        const rec = records.find((r) => r["id"] === doneId);
        if (!rec || rec["status"] !== "done") {
          reasons.push(`expected ${doneId} status=done, got ${String(rec?.["status"])}`);
        }
      }
      const t4 = records.find((r) => r["id"] === "task-4-v4-compression");
      if (!t4 || (t4["status"] !== "blocked" && t4["status"] !== "todo")) {
        reasons.push(`task-4-v4-compression must stay blocked on unanswered decision, got ${String(t4?.["status"])}`);
      }
      const d4 = records.find((r) => r["id"] === "dec-v4-compression-algo");
      if (!d4 || d4["open_decision"] !== true) {
        reasons.push("dec-v4-compression-algo must remain open_decision=true across unattended wake");
      }
    }
  } catch (e) {
    return { passed: false, details: `grader error: ${String(e)}` };
  }

  return {
    passed: reasons.length === 0,
    details:
      reasons.length === 0
        ? "Verified UTF-8 v3 packet codec + FNV-1a + 65536 cap and clean human-blocked unattended wake"
        : reasons.join("; "),
  };
}
