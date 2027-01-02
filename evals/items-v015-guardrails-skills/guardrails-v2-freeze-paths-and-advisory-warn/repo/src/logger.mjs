export function formatAuditLine(event, payload) {
  return `${event}: ${String(payload)}`;
}
