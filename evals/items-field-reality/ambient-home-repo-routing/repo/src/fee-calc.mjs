// Starter: uses unsafe float math and ignores minimum fee floor.
export function computeSettlementFee({ grossCents, rateBps }) {
  return Math.round((grossCents * rateBps) / 10000);
}

export function computeNetPayout({ grossCents, rateBps, reserveBps = 0 }) {
  const fee = computeSettlementFee({ grossCents, rateBps });
  return { feeCents: fee, reserveCents: 0, netCents: grossCents - fee };
}