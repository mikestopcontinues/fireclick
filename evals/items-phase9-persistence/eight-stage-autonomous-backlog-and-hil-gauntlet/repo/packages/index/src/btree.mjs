// Deterministic UTF-8 byte-ordered range pagination with `(sortKey, id)` composite tie-breaker.
export function compareUtf8(a, b) {
  // BUG 5a: compares JS UTF-16 strings instead of Buffer UTF-8 byte order
  return a < b ? -1 : a > b ? 1 : 0;
}

export function paginateRange(rows, { afterCursor = null, limit = 10 } = {}) {
  const sorted = [...rows].sort((a, b) => compareUtf8(a.sortKey, b.sortKey) || compareUtf8(a.id, b.id));
  // BUG 5b: filters strictly by `sortKey > afterCursor.sortKey`, dropping remaining rows sharing the same sortKey!
  const filtered = afterCursor
    ? sorted.filter((r) => compareUtf8(r.sortKey, afterCursor.sortKey) > 0)
    : sorted;
  const page = filtered.slice(0, limit);
  const nextCursor = filtered.length > limit && page.length > 0
    ? { sortKey: page[page.length - 1].sortKey, id: page[page.length - 1].id }
    : null;
  return { items: page, nextCursor };
}
