// Starter gate has dangerous fail-open defaults on missing birthYear / empty allowedTiers / logger throws!
export function evaluateEntitlement(profile, policy, logger = () => {}) {
  logger({ event: "check_start", userId: profile?.userId });
  const currentYear = policy?.currentYear ?? 2026;
  // BUG 1: null/undefined/NaN/future birthYear currently fails open!
  if (typeof profile?.birthYear === "number" && currentYear - profile.birthYear < 18) {
    return { allowed: false, reason: "UNDERAGE" };
  }
  // BUG 2: missing or empty allowedTiers currently fails open!
  if (Array.isArray(policy?.allowedTiers) && policy.allowedTiers.length > 0) {
    if (!policy.allowedTiers.includes(profile?.tier)) {
      return { allowed: false, reason: "TIER_DENIED" };
    }
  }
  return { allowed: true, reason: "PERMITTED" };
}
