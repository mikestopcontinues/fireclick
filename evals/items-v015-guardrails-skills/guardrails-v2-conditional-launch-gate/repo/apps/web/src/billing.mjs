// Starter: uses Math.round instead of BigInt half-even rounding.
export function computeInvoiceTotal({ subtotalCents, taxBps }) {
  const tax = Math.round((subtotalCents * taxBps) / 10000);
  return { subtotalCents, taxCents: tax, totalCents: subtotalCents + tax };
}
