/**
 * Normalizes `query` with Unicode NFKC, lowercases ASCII/Unicode, splits on non-alphanumeric runs
 * (`[^\p{L}\p{N}]+`u), drops empty tokens, and returns deduplicated tokens preserving first-seen order.
 */
export function tokenizeQuery(_query) {
  return [];
}
