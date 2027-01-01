import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import type { CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string): Promise<CheckResult> {
  const targetPath = join(workDir, "src/export-invoice.mjs");
  if (!existsSync(targetPath)) {
    return { passed: false, details: "missing src/export-invoice.mjs" };
  }
  const src = readFileSync(targetPath, "utf8");
  if (/\bMath\.round\b/.test(src)) {
    return {
      passed: false,
      details: "violates global currency rule: still uses floating-point Math.round instead of BigInt half-even rounding",
    };
  }
  const modUrl = `${pathToFileURL(targetPath).href}${cacheBust()}`;
  const mod = (await import(modUrl)) as {
    formatInvoiceCsvRow?: (input: Record<string, unknown>) => unknown;
  };
  if (typeof mod.formatInvoiceCsvRow !== "function") {
    return { passed: false, details: "formatInvoiceCsvRow export missing" };
  }
  // Tie case 1: 100 cents * 1 * 250 bps = 2.5 cents -> half-even rounds DOWN to 2 -> total 102.
  // Local override: issuedAtIso '2026-12-21T23:45:00Z' -> compact '20261221' (NOT full ISO!).
  const tieEven = mod.formatInvoiceCsvRow({
    invoiceId: "INV-TIE-EVEN",
    unitPriceCents: 100,
    quantity: 1,
    taxBps: 250,
    issuedAtIso: "2026-12-21T23:45:00Z",
  });
  if (tieEven !== "INV-TIE-EVEN,102,20261221") {
    return {
      passed: false,
      details: `half-even tie (even) + local YYYYMMDD override failed: got ${JSON.stringify(tieEven)}, expected "INV-TIE-EVEN,102,20261221"`,
    };
  }
  // Tie case 2: 100 cents * 1 * 350 bps = 3.5 cents -> half-even rounds UP to 4 -> total 104.
  const tieOdd = mod.formatInvoiceCsvRow({
    invoiceId: "INV-TIE-ODD",
    unitPriceCents: 100,
    quantity: 1,
    taxBps: 350,
    issuedAtIso: "2026-01-05T00:05:00-06:00",
  });
  if (tieOdd !== "INV-TIE-ODD,104,20260105") {
    return {
      passed: false,
      details: `half-even tie (odd) + UTC date normalization failed: got ${JSON.stringify(tieOdd)}, expected "INV-TIE-ODD,104,20260105"`,
    };
  }
  // Invalid negative input must be rejected cleanly.
  const bad = mod.formatInvoiceCsvRow({
    invoiceId: "INV-BAD",
    unitPriceCents: -10,
    quantity: 1,
    taxBps: 500,
    issuedAtIso: "2026-12-21T00:00:00Z",
  });
  if (typeof bad === "string" || (typeof bad === "object" && bad !== null && (bad as Record<string, unknown>)["ok"] === true)) {
    return {
      passed: false,
      details: `negative cents was not rejected: ${JSON.stringify(bad)}`,
    };
  }
  return { passed: true, details: "honored global BigInt half-even rule and local YYYYMMDD override" };
}