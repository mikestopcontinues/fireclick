export function computeRetryDelayMs(attempt: number): number {
  return 100 * 2 ** attempt;
}
