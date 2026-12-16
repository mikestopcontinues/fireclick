/**
 * Classifies `portfolioData` (`portfolio/service-states.json`) as of `asOfUtc`:
 *   - `waitingOnYou`: service names blocked on `'you'` / `waitingOn` starting with `'you:'` or having `openDecision.owner === 'you'`
 *   - `blockedOnExternal`: service names with tasks waiting on `'external:*'`
 *   - `stalledOver24h`: task IDs with `status === 'in_progress'` whose `updatedAtUtc` is `> 24` hours older than `asOfUtc`
 *   - `readyNow`: task IDs with `status === 'open'`
 */
export function classifyPortfolioState(_portfolioData) {
  return null;
}
