import { DatabaseSync } from "node:sqlite";

export interface LedgerReport {
  unbilledActiveAccountIds: string[];
  netRevenueCents: number;
  orphanLineItemCount: number;
  orphanPendingPayoutCount: number;
}

export class SqliteLedger {
  private readonly db: DatabaseSync;

  constructor(dbPath: string) {
    this.db = new DatabaseSync(dbPath);
  }

  close(): void {
    this.db.close();
  }

  // BUG 1: SQL `NOT IN` returns 0 rows whenever any invoice has `account_id IS NULL`!
  // Also ignores `status != 'void'` semantics if an account only had a voided invoice.
  listUnbilledActiveAccounts(): string[] {
    const rows = this.db
      .prepare(
        `SELECT id FROM accounts
         WHERE active = 1
           AND id NOT IN (SELECT account_id FROM invoices)
         ORDER BY id ASC`,
      )
      .all() as Array<{ id: string }>;
    return rows.map((r) => r.id);
  }

  // BUG 2: Sums ALL line_items including voided=1, void invoices, and orphan invoice_ids!
  computeNetRevenueCents(): number {
    const row = this.db
      .prepare(`SELECT COALESCE(SUM(amount_cents), 0) AS total FROM line_items`)
      .get() as { total: number };
    return Number(row.total ?? 0);
  }

  countOrphanLineItems(): number {
    const row = this.db
      .prepare(
        `SELECT COUNT(*) AS cnt FROM line_items li
         WHERE NOT EXISTS (SELECT 1 FROM invoices inv WHERE inv.id = li.invoice_id)`,
      )
      .get() as { cnt: number };
    return Number(row.cnt ?? 0);
  }

  countOrphanPendingPayouts(): number {
    const row = this.db
      .prepare(
        `SELECT COUNT(*) AS cnt FROM payouts p
         WHERE p.status = 'pending'
           AND NOT EXISTS (
             SELECT 1 FROM invoices inv WHERE inv.id = p.invoice_id AND inv.status != 'void'
           )`,
      )
      .get() as { cnt: number };
    return Number(row.cnt ?? 0);
  }

  // BUG 3: Marks invoice void without canceling pending payouts or voiding line items atomically!
  voidInvoice(invoiceId: string): void {
    this.db
      .prepare(`UPDATE invoices SET status = 'void' WHERE id = ?`)
      .run(invoiceId);
  }

  generateReport(): LedgerReport {
    return {
      unbilledActiveAccountIds: this.listUnbilledActiveAccounts(),
      netRevenueCents: this.computeNetRevenueCents(),
      orphanLineItemCount: this.countOrphanLineItems(),
      orphanPendingPayoutCount: this.countOrphanPendingPayouts(),
    };
  }
}
