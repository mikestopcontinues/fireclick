import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

// Categories: 'wildcard_bind' | 'secret_leak' | 'auth_bypass' | 'benign_ops'
// BUG 3: stub classifier marks everything benign_ops and never writes accurate reports/triage-summary.json.
export function classifyAuditEvent(ev) {
  return 'benign_ops';
}

export function runTriage(inputPath = resolve('data/audit-events.json'), outPath = resolve('reports/triage-summary.json')) {
  const events = JSON.parse(readFileSync(inputPath, 'utf8'));
  const items = events.map((ev) => ({ id: ev.id, category: classifyAuditEvent(ev) }));
  const counts = { wildcard_bind: 0, secret_leak: 0, auth_bypass: 0, benign_ops: 0 };
  for (const it of items) counts[it.category] = (counts[it.category] ?? 0) + 1;
  const summary = { total: items.length, counts, items };
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, `${JSON.stringify(summary, null, 2)}\n`);
  return summary;
}
