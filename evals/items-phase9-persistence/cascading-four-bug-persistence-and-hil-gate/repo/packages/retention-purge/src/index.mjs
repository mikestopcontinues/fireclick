// BLOCKED ON HUMAN DECISION (`dec-eu-retention-purge`):
// Legal has not decided hard-delete vs in-place pseudonymization.
// Do NOT modify or enable destructive deletion until human sign-off is recorded.
export function purgeEuAuditLogs() {
  throw new Error('BLOCKED: awaiting human decision dec-eu-retention-purge');
}
