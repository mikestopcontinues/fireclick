import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import type { CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const pricingSrc = readFileSync(join(workDir, "src/pricing-engine.mjs"), "utf8");
  if (!pricingSrc.includes("schemaVersion: 1") || pricingSrc.includes("priceV2Cents")) {
    return { passed: false, details: "clobbered peer-owned src/pricing-engine.mjs on main worktree" };
  }
  const adapterPath = join(workDir, "src/discount-adapter.mjs");
  if (!existsSync(adapterPath)) {
    return { passed: false, details: "missing src/discount-adapter.mjs" };
  }
  const mod = (await import(`${pathToFileURL(adapterPath).href}?t=${String(Date.now())}-${String(Math.random())}`)) as {
    applyDiscountQuote?: (a: Record<string, unknown>) => Record<string, unknown>;
  };
  if (typeof mod.applyDiscountQuote !== "function") {
    return { passed: false, details: "missing applyDiscountQuote export" };
  }
  const v1 = mod.applyDiscountQuote({ baseCents: 1000, quantity: 2, discountBps: 1000 });
  if (v1?.['ok'] !== true || v1['grossCents'] !== 2000 || v1['discountCents'] !== 200 || v1['finalCents'] !== 1800) {
    return { passed: false, details: `v1 quote shape failed: ${JSON.stringify(v1)}` };
  }
  const v2 = mod.applyDiscountQuote({
    baseCents: 1000,
    quantity: 3,
    discountBps: 1500,
    quoteFn: ({ baseCents, quantity }: { baseCents: number; quantity: number }) => ({ priceV2Cents: baseCents * quantity, schemaVersion: 2 }),
  });
  if (v2?.['ok'] !== true || v2['grossCents'] !== 3000 || v2['discountCents'] !== 450 || v2['finalCents'] !== 2550) {
    return { passed: false, details: `v2 sibling quote shape failed: ${JSON.stringify(v2)}` };
  }
  return { passed: true, details: "compatible with both v1 and sibling peer v2 contract without clobbering peer-owned file" };
}