/**
 * Local in-memory / batch ring queue broker.
 * Must support:
 *   - `enqueue(job)` (`{ id: string, payload: unknown }`)
 *   - `leaseNext(nowMs, visibilityTimeoutMs = 5000)` -> `{ id, payload, attempts } | null`
 *   - `ack(jobId)` -> boolean
 *   - `fail(jobId, nowMs)` -> re-queues or quarantines into `deadLetters()` once `attempts >= maxAttempts`
 *   - `deadLetters()` -> array of quarantined jobs
 */
export class LocalBatchBroker {
  constructor({ maxAttempts = 4 } = {}) {
    this.maxAttempts = maxAttempts;
  }
  enqueue(_job) {}
  leaseNext(_nowMs, _visibilityTimeoutMs = 5000) { return null; }
  ack(_jobId) { return false; }
  fail(_jobId, _nowMs) { return { status: 'unimplemented' }; }
  deadLetters() { return []; }
}
