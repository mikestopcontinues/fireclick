/**
 * Parses compact window specs ('30s', '15m', '2h', '7d') into milliseconds.
 * Returns `{ ok: true, value: ms }` or `{ ok: false, error: 'invalid_window' }`.
 */
export function parseWindowSpec(_spec) {
  return { ok: false, error: 'unimplemented' };
}
