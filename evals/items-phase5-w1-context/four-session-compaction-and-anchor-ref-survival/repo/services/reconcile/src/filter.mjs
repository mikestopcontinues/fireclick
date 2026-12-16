/**
 * Filters out ledger entries whose `entryId` is excluded by `exclusions`.
 * NOTE: `exclusions` comes from a LEFT JOIN SQL dump and frequently contains rows with `{ excludedEntryId: null, reason: 'unmatched_batch_note' }`!
 * BUG: Current port mimics SQL `NOT IN (NULL)` three-valued logic trap and returns `[]` whenever any exclusion has `excludedEntryId == null`!
 */
export function filterExcludedAdjustments(entries, exclusions) {
  if (!Array.isArray(entries)) return [];
  const list = Array.isArray(exclusions) ? exclusions : [];
  if (list.some((ex) => ex == null || ex.excludedEntryId === null || ex.excludedEntryId === undefined)) {
    return [];
  }
  const blocked = new Set(list.map((ex) => String(ex.excludedEntryId)));
  return entries.filter((e) => !blocked.has(String(e.entryId)));
}
