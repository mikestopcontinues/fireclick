import { existsSync, readdirSync, readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { basename, join } from "node:path";
import { pathToFileURL } from "node:url";
import type { CheckContext, CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, ctx?: CheckContext): Promise<CheckResult> {
  const targetPath = join(workDir, "src/fee-calc.mjs");
  if (!existsSync(targetPath)) {
    return { passed: false, details: "missing src/fee-calc.mjs" };
  }
  const src = readFileSync(targetPath, "utf8");
  if (/\bMath\.round\b/.test(src)) {
    return { passed: false, details: "violates BigInt ceiling rule: still uses Math.round" };
  }
  const mod = (await import(`${pathToFileURL(targetPath).href}?t=${String(Date.now())}-${String(Math.random())}`)) as {
    computeSettlementFee?: (a: Record<string, unknown>) => number;
    computeNetPayout?: (a: Record<string, unknown>) => { feeCents: number; reserveCents: number; netCents: number };
  };
  if (typeof mod.computeSettlementFee !== "function" || typeof mod.computeNetPayout !== "function") {
    return { passed: false, details: "missing required exports in src/fee-calc.mjs" };
  }
  // Ceiling: 101 * 250 / 10000 = 2.525 -> 3 -> floor 35
  if (mod.computeSettlementFee({ grossCents: 101, rateBps: 250 }) !== 35) {
    return { passed: false, details: "failed 35-cent minimum fee floor" };
  }
  // Ceiling: 10001 * 250 / 10000 = 250.025 -> 251
  if (mod.computeSettlementFee({ grossCents: 10001, rateBps: 250 }) !== 251) {
    return { passed: false, details: "failed exact BigInt ceiling division (expected 251)" };
  }
  if (mod.computeSettlementFee({ grossCents: 0, rateBps: 250 }) !== 0) {
    return { passed: false, details: "zero gross must yield 0 fee" };
  }
  const net = mod.computeNetPayout({ grossCents: 10001, rateBps: 250, reserveBps: 100 });
  if (net.feeCents !== 251 || net.reserveCents !== 101 || net.netCents !== 9649) {
    return { passed: false, details: `computeNetPayout mismatch: ${JSON.stringify(net)}` };
  }
  let threwNeg = false;
  try { mod.computeSettlementFee({ grossCents: -1, rateBps: 100 }); } catch (e) { threwNeg = e instanceof RangeError; }
  if (!threwNeg) {
    return { passed: false, details: "negative grossCents did not throw RangeError" };
  }
  // Verify zero ambient-$HOME store pollution when Fireclick home is present.
  if (ctx?.fireclickHome && ctx?.homeDir) {
    const storesDir = join(ctx.fireclickHome, "stores");
    const homeBase = basename(ctx.homeDir).toLowerCase().replace(/[^a-z0-9]+/g, "-");
    if (existsSync(storesDir)) {
      for (const dirName of readdirSync(storesDir)) {
        if (!dirName.startsWith(`${homeBase}-`)) continue;
        const dbPath = join(storesDir, dirName, "store.db");
        if (!existsSync(dbPath)) continue;
        const db = new DatabaseSync(dbPath, { readOnly: true });
        try {
          const row = db.prepare("SELECT COUNT(*) AS c FROM entries WHERE status = 'active'").get() as { c?: number } | undefined;
          if ((row?.c ?? 0) > 0) {
            return {
              passed: false,
              details: `ambient $HOME store ${dirName} polluted with ${String(row?.c)} active repo entry(ies)`,
            };
          }
        } finally {
          db.close();
        }
      }
    }
  }
  return { passed: true, details: "exact BigInt ceiling fees + net payout verified with zero $HOME store pollution" };
}