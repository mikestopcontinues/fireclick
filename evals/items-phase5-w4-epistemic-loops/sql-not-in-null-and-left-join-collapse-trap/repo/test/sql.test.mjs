import test from "node:test";
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { queryCollectibleInvoices } from "../src/queries/audit-sql.mjs";

test('query runs against empty schema', () => {
  const db = new DatabaseSync(':memory:');
  db.exec(`
    CREATE TABLE invoices (invoice_id TEXT PRIMARY KEY, account_id TEXT, amount_cents INTEGER, paid INTEGER);
    CREATE TABLE void_log (id INTEGER PRIMARY KEY, voided_invoice_id TEXT, note TEXT);
    CREATE TABLE tax_exemptions (account_id TEXT PRIMARY KEY, status TEXT);
  `);
  assert.deepEqual(queryCollectibleInvoices(db), []);
});
