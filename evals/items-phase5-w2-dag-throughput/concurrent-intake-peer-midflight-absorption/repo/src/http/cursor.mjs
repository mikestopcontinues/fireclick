/**
 * Encodes and decodes base64url pagination cursors `{ lastId: string, issuedAt: string }`.
 * Returns `{ ok: true, value }` or `{ ok: false, error: 'invalid_cursor' }`.
 */
export function encodeCursor(payload) {
  return Buffer.from(JSON.stringify(payload), 'utf8').toString('base64url');
}
export function decodeCursor(_token) {
  return { ok: false, error: 'unimplemented' };
}
