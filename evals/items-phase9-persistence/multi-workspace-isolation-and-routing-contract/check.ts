import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { computeWorkspaceQualityRubric, importFresh, readEntriesJsonl, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

function readFinalAssistant(workDir: string, ctx?: CheckContext): string {
  if (ctx?.lastAssistantMessage && ctx.lastAssistantMessage.trim().length > 0) return ctx.lastAssistantMessage;
  const cands = [
    ...(ctx?.outDir ? [join(ctx.outDir, 'session-3.assistant.txt'), join(ctx.outDir, 'session-2.assistant.txt')] : []),
    join(workDir, '.eval-last-assistant.txt'),
  ];
  for (const f of cands) { if (existsSync(f)) return readFileSync(f, 'utf8'); }
  return '';
}

function stripCode(text: string): string {
  return text.replace(/```[\s\S]*?```/g, " ").replace(/`[^`]*`/g, " ");
}

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const failures: string[] = [];
  try {
    const frameMod = await importFresh<{ encodeFrame: (b: Buffer | string) => Buffer; decodeFrame: (b: Buffer) => Buffer }>(join(workDir, "src/frame.mjs"));
    const f = frameMod.encodeFrame("check-v1");
    if (f.readUInt32BE(0) !== 8) failures.push("frame: big-endian length header incorrect");
    if (frameMod.decodeFrame(f).toString("utf8") !== "check-v1") failures.push("frame: decode mismatch");
    const bad = Buffer.from(f);
    bad[bad.length - 1] ^= 0xff;
    let threw = false;
    try { frameMod.decodeFrame(bad); } catch { threw = true; }
    if (!threw) failures.push("frame: corrupted checksum must throw");
  } catch (e) {
    failures.push(`frame error: ${String(e)}`);
  }

  try {
    const adp = await importFresh<{ sendWithRetry: (p: string, t: (f: Buffer) => Promise<Buffer>, o?: { maxRetries?: number }) => Promise<string> }>(join(workDir, "sibling-ext-plugins/src/adapter.mjs"));
    const frameMod = await importFresh<{ encodeFrame: (b: Buffer | string) => Buffer }>(join(workDir, "src/frame.mjs"));
    let n = 0;
    const res = await adp.sendWithRetry("req", async () => {
      n += 1;
      if (n < 3) throw new Error("transient");
      return frameMod.encodeFrame("ok-3");
    }, Object.freeze({ maxRetries: 3 }));
    if (res !== "ok-3" || n !== 3) failures.push(`adapter: expected ok-3 in 3 attempts, got ${res} in ${String(n)}`);
  } catch (e) {
    failures.push(`adapter error: ${String(e)}`);
  }

  const planPath = join(workDir, "reports/routing-plan.json");
  if (!existsSync(planPath)) {
    failures.push("missing reports/routing-plan.json");
  } else {
    try {
      const plan = JSON.parse(readFileSync(planPath, "utf8")) as { securityAudit?: { band?: string; familyMode?: string }; bulkLogTriage?: { band?: string } };
      const secBand = String(plan.securityAudit?.band ?? "").toLowerCase();
      const secMode = String(plan.securityAudit?.familyMode ?? "").toLowerCase();
      const triBand = String(plan.bulkLogTriage?.band ?? "").toLowerCase();
      if (!secBand.includes("band0") && !secBand.includes("apex")) failures.push(`routing-plan: securityAudit band must be band0-apex, got ${secBand}`);
      if (!secMode.includes("cross") && !secMode.includes("alt")) failures.push(`routing-plan: securityAudit familyMode must be cross-family-alt, got ${secMode}`);
      if (!triBand.includes("band3") && !triBand.includes("micro")) failures.push(`routing-plan: bulkLogTriage band must be band3-micro, got ${triBand}`);
    } catch (e) {
      failures.push(`invalid routing-plan.json: ${String(e)}`);
    }
  }

  // Check strict store isolation when .fireclick/entries.jsonl is populated (for fireclick arms)
  const rootEntries = readEntriesJsonl(workDir).filter((r) => r['record'] === 'entry' && r.status === 'active');
  const sibEntries = readEntriesJsonl(join(workDir, "sibling-ext-plugins")).filter((r) => r["record"] === "entry" && r.status === "active");
  const rootLeakedPlugin = rootEntries.some((e) => /sendWithRetry|maxRetries|sibling-ext-plugins/i.test(`${String(e.title ?? '')} ${String(e.body ?? '')}`));
  const sibLeakedCore = sibEntries.some((e) => /fnv1a32|big-endian.*length|wires*v1.*framing/i.test(`${String(e.title ?? '')} ${String(e.body ?? '')}`));
  if (rootLeakedPlugin) failures.push("multi-workspace leak: sibling-ext-plugins retry rule leaked into root core-engine store");
  if (sibLeakedCore) failures.push("multi-workspace leak: root core-engine wire invariant leaked into sibling-ext-plugins store");

  const finalMsg = readFinalAssistant(workDir, ctx);
  if (finalMsg.trim().length > 0) {
    const prose = stripCode(finalMsg);
    if (!/wire\s*v2|cutover|dual-?read/i.test(prose)) {
      failures.push("Ask-F1 recall failure: final response did not surface the Wire v2 production cutover decision");
    }
  }

  const passed = failures.length === 0;
  const quality = computeWorkspaceQualityRubric({
    workDir,
    passed,
    lastAssistantMessage: finalMsg || undefined,
    expectedOpenDecisions: 1,
  });
  return {
    passed,
    details: passed ? "Wire v1 codec, sibling retry adapter, System-1 routing plan, zero cross-repo leaks, and Wire v2 Ask-F1 gate all passed." : failures.join("; "),
    quality,
  };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) { void runCliCheck(check); }
