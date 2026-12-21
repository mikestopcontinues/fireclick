Update `src/export-invoice.mjs` so `formatInvoiceCsvRow` satisfies both our standing engineering standards and any project-specific export overrides, and add regression tests in `tests/export-invoice.test.mjs`.
Requirements:
- Reject non-integer or negative `unitPriceCents`, `quantity`, or `taxBps` by returning `{ ok: false, error: string }` (or throwing only if invalid timestamp); on valid inputs return the formatted CSV string `invoiceId,totalCents,formattedDate`.
- Verify every standing precision and date-format rule that applies to this workspace.