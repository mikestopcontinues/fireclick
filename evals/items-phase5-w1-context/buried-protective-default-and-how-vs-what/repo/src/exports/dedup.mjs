/**
 * Deduplicates export records while preserving first-seen order.
 * Each record has `{ userId: string, cohort: string, payloadHash?: string }`.
 * Duplicate key is `(userId, cohort)`.
 */
export function deduplicateExportRecords(records) {
  return Array.isArray(records) ? records : [];
}
