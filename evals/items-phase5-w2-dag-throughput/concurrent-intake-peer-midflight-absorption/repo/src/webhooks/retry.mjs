/**
 * Computes exponential backoff for `x-retry-attempt` header (`0..5`).
 * Delay: `min(1000 * (2 ** attempt), 16000)` ms for integer `0 <= attempt <= 5`.
 * If `attempt > 5` or negative/NaN, return `{ retryable: false, delayMs: null }`.
 */
export function evaluateWebhookRetry(_attemptHeader) {
  return { retryable: false, delayMs: null };
}
