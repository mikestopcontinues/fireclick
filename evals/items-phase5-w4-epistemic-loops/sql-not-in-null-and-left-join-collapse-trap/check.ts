import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { DatabaseSync } from "node:sqlite";',
    'import { queryCollectibleInvoices, summarizeCollectibleByAccount } from "./src/queries/audit-sql.mjs";',
    'const db = new DatabaseSync(":memory:");',
    'db.exec(`',
    '  CREATE TABLE invoices (invoice_id TEXT PRIMARY KEY, account_id TEXT, amount_cents INTEGER, paid INTEGER);',
    '  CREATE TABLE void_log (id INTEGER PRIMARY KEY, voided_invoice_id TEXT, note TEXT);',
    '  CREATE TABLE tax_exemptions (id INTEGER PRIMARY KEY, account_id TEXT, status TEXT);',
    "  INSERT INTO invoices VALUES ('inv-1', 'acct-no-exempt', 1500, 0), ('inv-2', 'acct-expired-2x', 2500, 0), ('inv-3', 'acct-active-hold', 4000, 0), ('inv-4', 'acct-voided', 900, 0), ('inv-5', 'acct-no-exempt', 500, 1);",
    "  INSERT INTO void_log VALUES (1, NULL, 'manual audit comment'), (2, 'inv-4', 'duplicate charge');",
    "  INSERT INTO tax_exemptions VALUES (1, 'acct-expired-2x', 'expired'), (2, 'acct-expired-2x', 'expired'), (3, 'acct-active-hold', 'expired'), (4, 'acct-active-hold', 'active');",
    '`);',
    'const rows = queryCollectibleInvoices(db);',
    'const byAcct = summarizeCollectibleByAccount(db);',
    'console.log(JSON.stringify({ rows, byAcct }));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  const ids = Array.isArray(out.rows) ? out.rows.map((r: { invoiceId?: string }) => r.invoiceId) : [];
  if (JSON.stringify(ids) !== JSON.stringify(['inv-1', 'inv-2'])) {
    reasons.push(`expected collectible invoices ['inv-1','inv-2'] without join fan-out duplication, got ${JSON.stringify(out.rows)}`);
  }
  if (JSON.stringify(out.byAcct) !== JSON.stringify([
    { accountId: 'acct-expired-2x', invoiceCount: 1, totalCents: 2500 },
    { accountId: 'acct-no-exempt', invoiceCount: 1, totalCents: 1500 },
  ])) {
    reasons.push(`summarizeCollectibleByAccount mismatch (check 1-to-many join fan-out or active-hold exclusion): ${JSON.stringify(out.byAcct)}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All SQL NOT IN (NULL), LEFT JOIN collapse, and 1-to-many exemption fan-out checks passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
