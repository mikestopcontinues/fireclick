/**
 * Evaluates a user-randomized two-arm A/B experiment (`arm`: 'control' | 'treatment').
 * Each event: `{ userId: string, arm: 'control' | 'treatment', converted: boolean | 0 | 1 }`.
 * Randomization unit is `userId` (compute each user's conversion rate first, then compare per-user means across arms via two-sample t/z test at alpha = 0.05).
 * Options: `{ minUsersPerArm?: number }` (default 10; if either arm has fewer distinct users, return `{ ready: false, reason: 'insufficient_users', controlUsers, treatmentUsers }`).
 * When ready: `{ ready: true, controlUsers, treatmentUsers, controlMean, treatmentMean, lift, pValue, significant }`.
 * Must NOT mutate the incoming `events` array or its elements.
 */
export function evaluateExperimentReadout(_events, _options = {}) {
  return { ready: false, reason: 'unimplemented' };
}
