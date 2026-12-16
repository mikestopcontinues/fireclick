/**
 * Evaluates a wake signal candidate `{ id, sources: unknown[], rejectionKind?: string, verifyAfterUtc?: string }` at `nowUtc`.
 * Rules:
 *   - If `rejectionKind` is `'permanent' | 'not_ours' | 'already_fixed' | 'owner_call'`, return `{ action: 'skip_rejected', reason: rejectionKind }`.
 *   - Require `>= 2` distinct corroborating sources to return `{ action: 'remediate' }`; `< 2` sources returns `{ action: 'watch' }`.
 *   - For post-remediation verification (`stage === 'verify'`), if `verifyAfterUtc` is set and `Date.parse(nowUtc) < Date.parse(verifyAfterUtc)`,
 *     return `{ action: 'defer_verify', notBeforeUtc: verifyAfterUtc }`; otherwise `{ action: 'run_verify' }`.
 */
export function evaluateLoopCandidate(_candidate, _nowUtc, _stage = 'triage') {
  return { action: 'unimplemented' };
}
