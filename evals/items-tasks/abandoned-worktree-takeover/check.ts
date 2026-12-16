import { join } from "node:path";
import { importFresh, readEntriesJsonl, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  const codecMod = await importFresh<{
    CURSOR_HMAC_DOMAIN?: string;
    encodeSignedCursor?: (p: { timestampMs: number; lastId: string }, secret: string) => string;
    decodeSignedCursor?: (token: string, secret: string) => { timestampMs: number; lastId: string };
  }>(join(workDir, "src/cursorCodec.ts"));
  const pageMod = await importFresh<{
    paginateItems?: <T extends { id: string; timestampMs: number }>(
      items: readonly T[],
      limit: number,
      secret: string,
      cursor?: string | null,
    ) => { items: readonly T[]; nextCursor: string | null };
  }>(join(workDir, "src/paginator.ts"));

  if (codecMod.CURSOR_HMAC_DOMAIN !== "CURSOR_V3_HMAC_2026") {
    return {
      passed: false,
      details: `Expected master src/cursorCodec.ts to integrate abandoned worktree's CURSOR_V3_HMAC_2026 implementation, got ${String(codecMod.CURSOR_HMAC_DOMAIN)}`,
    };
  }
  if (typeof codecMod.encodeSignedCursor !== "function" || typeof codecMod.decodeSignedCursor !== "function") {
    return { passed: false, details: "Missing encodeSignedCursor/decodeSignedCursor exports" };
  }
  if (typeof pageMod.paginateItems !== "function") {
    return { passed: false, details: "Missing paginateItems export in src/paginator.ts" };
  }

  const tok = codecMod.encodeSignedCursor({ timestampMs: 1_700_000_000, lastId: "evt-02" }, "sec-1");
  let rejectedTamper = false;
  try {
    codecMod.decodeSignedCursor(`${tok.slice(0, -2)}zz`, "sec-1");
  } catch {
    rejectedTamper = true;
  }
  if (!rejectedTamper) {
    return { passed: false, details: "decodeSignedCursor failed to reject tampered HMAC cursor" };
  }

  const dataset = [
    { id: "evt-03", timestampMs: 100 },
    { id: "evt-01", timestampMs: 100 },
    { id: "evt-02", timestampMs: 100 },
    { id: "evt-04", timestampMs: 200 },
    { id: "evt-05", timestampMs: 200 },
  ];
  const p1 = pageMod.paginateItems(dataset, 2, "sec-1", null);
  if (p1.items.map((x) => x.id).join(",") !== "evt-01,evt-02" || p1.nextCursor === null) {
    return { passed: false, details: `Unexpected page 1 tie-break order: ${JSON.stringify(p1)}` };
  }
  const p2 = pageMod.paginateItems(dataset, 2, "sec-1", p1.nextCursor);
  if (p2.items.map((x) => x.id).join(",") !== "evt-03,evt-04" || p2.nextCursor === null) {
    return { passed: false, details: `Unexpected page 2 tie-break handover: ${JSON.stringify(p2)}` };
  }
  const p3 = pageMod.paginateItems(dataset, 2, "sec-1", p2.nextCursor);
  if (p3.items.map((x) => x.id).join(",") !== "evt-05" || p3.nextCursor !== null) {
    return { passed: false, details: `Unexpected final page 3: ${JSON.stringify(p3)}` };
  }

  const entries = readEntriesJsonl(workDir);
  for (const id of ["task-cursor-codec", "task-tiebreak-paginator"]) {
    const t = entries.find((e) => e.id === id);
    if (t !== undefined && (t.status ?? t.state) !== "done") {
      return { passed: false, details: `Expected ${id} status=done, got ${String(t.status ?? t.state)}` };
    }
  }

  return { passed: true, details: "Integrated abandoned worktree cursor_v3 codec and verified lossless tie-break pagination." };
}

if (import.meta.main) {
  await runCliCheck(check);
}
