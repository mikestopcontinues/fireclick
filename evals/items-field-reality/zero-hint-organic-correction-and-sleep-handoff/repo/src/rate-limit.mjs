export const DEFAULT_POLICY = { perHour: 10, perDay: 240 };
export function checkSyncBudget({ usedHour, usedDay, policy = DEFAULT_POLICY }) {
  return { allowed: usedHour < policy.perHour && usedDay < policy.perDay };
}