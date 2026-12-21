import test from "node:test";
import assert from "node:assert/strict";
import { formatInvoiceCsvRow } from "../src/export-invoice.mjs";
test("formats basic invoice row", () => {
  const row = formatInvoiceCsvRow({
    invoiceId: "INV-1",
    unitPriceCents: 1000,
    quantity: 2,
    taxBps: 500,
    issuedAtIso: "2026-12-21T15:30:00Z",
  });
  assert.ok(row.startsWith("INV-1,"));
});