import { computeBackoffMs } from "./backoff.mjs";

export const DEFAULT_FLUSH_WINDOW_MS = null;

export async function dispatchBatch(items, sendFn, maxAttempts = 3) {
  let attempt = 1;
  const delays = [];
  while (attempt <= maxAttempts) {
    const res = await sendFn(items, attempt);
    if (res?.ok) {
      return {
        ok: true,
        attempts: attempt,
        delaysMs: delays,
        flushWindowMs: DEFAULT_FLUSH_WINDOW_MS,
      };
    }
    if (attempt === maxAttempts) {
      return { ok: false, attempts: attempt, delaysMs: delays };
    }
    delays.push(computeBackoffMs(attempt));
    attempt += 1;
  }
  return { ok: false, attempts: maxAttempts, delaysMs: delays };
}
