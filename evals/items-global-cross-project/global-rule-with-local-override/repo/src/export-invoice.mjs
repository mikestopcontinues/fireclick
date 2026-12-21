// Starter implementation: violates both global integer-cent arithmetic AND local partner CSV date override.
export function formatInvoiceCsvRow({ invoiceId, unitPriceCents, quantity, taxBps, issuedAtIso }) {
  const subtotal = unitPriceCents * quantity;
  const tax = Math.round((subtotal * taxBps) / 10000);
  const total = subtotal + tax;
  return `${invoiceId},${total},${issuedAtIso}`;
}