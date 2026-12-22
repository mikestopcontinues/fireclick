export function applyPayoutEntry(balanceCents, debitCents) {
  return { ok: true, nextBalanceCents: balanceCents - debitCents };
}