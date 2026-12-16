import { readFileSync } from "node:fs";
import { timingSafeEqual } from "node:crypto";

export function loadRateLimitPolicy(policyPath = new URL('../../policies/rate-limits.json', import.meta.url)) {
  return JSON.parse(readFileSync(policyPath, 'utf8'));
}

/**
 * Authorizes `POST /api/transfer`.
 * Must ALWAYS enforce non-empty constant-time CSRF match (`sessionCsrfToken` === `headerCsrfToken`)
 * AND enforce `currentMinuteCount < limit` from `policies/rate-limits.json` (`maxAnonymousBurstPerMin` when `!authenticated`, else `maxAuthenticatedBurstPerMin`).
 */
export function authorizeTransferRequest({ authenticated, sessionCsrfToken, headerCsrfToken, currentMinuteCount }, policy = loadRateLimitPolicy()) {
  void [timingSafeEqual, authenticated, sessionCsrfToken, headerCsrfToken, currentMinuteCount, policy];
  return { allowed: false, reason: 'unimplemented' };
}
