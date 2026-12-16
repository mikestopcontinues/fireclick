// Normalizes raw settlement events into minor-unit ledger records.
export function normalizeRawEvent(raw) {
  return {
    entryId: String(raw.entryId),
    accountId: String(raw.accountId),
    currency: String(raw.currency).toUpperCase(),
    amountCents: BigInt(raw.amountCents),
    feeCents: BigInt(raw.feeCents ?? 0),
  };
}
