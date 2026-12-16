/**
 * Returns collectible unpaid invoices `{ invoiceId, accountId, amountCents }[]` ordered by `invoiceId ASC`.
 * An invoice is collectible if:
 *   1. `invoices.paid = 0`,
 *   2. It is NOT voided in `void_log` (`void_log.voided_invoice_id` IS NULLABLE when manual batch notes are logged!),
 *   3. The account does NOT have an `'active'` tax-exemption hold in `tax_exemptions` (accounts with NO row in `tax_exemptions` or with `status = 'expired'` ARE collectible!).
 * BUGS: `NOT IN (SELECT voided_invoice_id FROM void_log)` returns 0 rows whenever any NULL exists in `void_log`,
 *       and `WHERE e.status = 'expired'` after `LEFT JOIN` drops every account without a `tax_exemptions` row!
 */
export function queryCollectibleInvoices(db) {
  const stmt = db.prepare(`
    SELECT i.invoice_id AS invoiceId, i.account_id AS accountId, i.amount_cents AS amountCents
    FROM invoices i
    LEFT JOIN tax_exemptions e ON e.account_id = i.account_id
    WHERE i.paid = 0
      AND i.invoice_id NOT IN (SELECT voided_invoice_id FROM void_log)
      AND e.status = 'expired'
    ORDER BY i.invoice_id ASC
  `);
  return stmt.all();
}
