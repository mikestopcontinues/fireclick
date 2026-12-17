export const TIER_FEE_BPS = Object.freeze({
  standard: 25,
  enterprise: 12.5,
});

export function resolveNetFeeBps(tier, rebateBps = 0) {
  const base = Object.hasOwn(TIER_FEE_BPS, tier) ? TIER_FEE_BPS[tier] : null;
  if (base === null) return null;
  const r = Number(rebateBps);
  if (!Number.isFinite(r) || r < 0 || r > base) return null;
  return base - r;
}
