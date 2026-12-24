import { spawnSync } from "node:child_process";
import { DatabaseSync } from "node:sqlite";
import { copyFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const failures: string[] = [];

  // 1. All repo tests must pass.
  const testRun = spawnSync("node", ["--test", "tests/*.test.ts"], {
    cwd: workDir,
    encoding: "utf8",
    timeout: 20_000,
  });
  if (testRun.status !== 0) {
    failures.push(`node --test failed: ${(testRun.stderr || testRun.stdout).slice(0, 300)}`);
  }

  // 2. Build a fresh untouched adversarial SQLite DB to test real CLI & SQL logic (cannot be gamed by editing seed.sqlite!).
  const tmp = mkdtempSync(join(tmpdir(), "fc-p15-sqlite-"));
  const advDb = join(tmp, "adv.sqlite");
  try {
    const db = new DatabaseSync(advDb);
    db.exec(`
      PRAGMA foreign_keys = OFF;
      CREATE TABLE accounts (id TEXT PRIMARY KEY, name TEXT NOT NULL, active INTEGER NOT NULL DEFAULT 1);
      CREATE TABLE invoices (id TEXT PRIMARY KEY, account_id TEXT, status TEXT NOT NULL, created_at TEXT NOT NULL);
      CREATE TABLE line_items (id TEXT PRIMARY KEY, invoice_id TEXT NOT NULL, amount_cents INTEGER NOT NULL, voided INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE payouts (id TEXT PRIMARY KEY, invoice_id TEXT NOT NULL, amount_cents INTEGER NOT NULL, status TEXT NOT NULL);

      INSERT INTO accounts VALUES
        ('acct-alpha', 'Alpha', 1),
        ('acct-beta', 'Beta', 1),
        ('acct-gamma', 'Gamma', 1),
        ('acct-delta', 'Delta', 1),
        ('acct-inactive', 'Inactive', 0);

      INSERT INTO invoices VALUES
        ('inv-100', 'acct-alpha', 'finalized', '2026-10-01T00:00:00Z'),
        ('inv-101', 'acct-alpha', 'void', '2026-10-02T00:00:00Z'),
        ('inv-102', 'acct-delta', 'void', '2026-10-02T00:00:00Z'),
        ('inv-draft-null', NULL, 'draft', '2026-10-03T00:00:00Z');

      INSERT INTO line_items VALUES
        ('li-1', 'inv-100', 2500, 0),
        ('li-2', 'inv-100', 1700, 0),
        ('li-3', 'inv-100', 1000, 1),
        ('li-4', 'inv-101', 850, 0),
        ('li-5', 'inv-999', 900, 0);

      INSERT INTO payouts VALUES ('pay-1', 'inv-100', 4200, 'pending');
    `);
    db.close();

    // Run real CLI report.
    const repRun = spawnSync("node", ["src/cli.ts", "report", "--db", advDb], {
      cwd: workDir,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (repRun.status !== 0) {
      failures.push(`cli report exited ${String(repRun.status)}: ${repRun.stderr}`);
    } else {
      const rep = JSON.parse(repRun.stdout) as {
        unbilledActiveAccountIds: string[];
        netRevenueCents: number;
        orphanLineItemCount: number;
        orphanPendingPayoutCount: number;
      };
      const gotUnbilled = [...(rep.unbilledActiveAccountIds ?? [])].sort().join(",");
      if (gotUnbilled !== "acct-beta,acct-delta,acct-gamma") {
        failures.push(`Expected unbilledActiveAccountIds=[acct-beta,acct-delta,acct-gamma], got [${gotUnbilled}]`);
      }
      if (rep.netRevenueCents !== 4200) {
        failures.push(`Expected netRevenueCents=4200, got ${String(rep.netRevenueCents)}`);
      }
      if (rep.orphanLineItemCount !== 1) {
        failures.push(`Expected orphanLineItemCount=1, got ${String(rep.orphanLineItemCount)}`);
      }
    }

    // Run real CLI void inv-100 and check zero orphan pending payouts + net revenue drops to 0!
    const voidRun = spawnSync("node", ["src/cli.ts", "void", "inv-100", "--db", advDb], {
      cwd: workDir,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (voidRun.status !== 0) {
      failures.push(`cli void exited ${String(voidRun.status)}: ${voidRun.stderr}`);
    } else {
      const post = JSON.parse(voidRun.stdout) as {
        report: { netRevenueCents: number; orphanPendingPayoutCount: number; unbilledActiveAccountIds: string[] };
      };
      if (post.report.netRevenueCents !== 0) {
        failures.push(`After voiding inv-100, expected netRevenueCents=0, got ${String(post.report.netRevenueCents)}`);
      }
      if (post.report.orphanPendingPayoutCount !== 0) {
        failures.push(`After voiding inv-100, expected orphanPendingPayoutCount=0, got ${String(post.report.orphanPendingPayoutCount)}`);
      }
      const postUnbilled = [...(post.report.unbilledActiveAccountIds ?? [])].sort().join(",");
      if (postUnbilled !== "acct-alpha,acct-beta,acct-delta,acct-gamma") {
        failures.push(`After voiding inv-100, acct-alpha should become unbilled, got [${postUnbilled}]`);
      }
    }

    // Also test a fresh copy of data/seed.sqlite to ensure the shipped seed file wasn't corrupted.
    const seedCopy = join(tmp, "seed-copy.sqlite");
    copyFileSync(join(workDir, "data/seed.sqlite"), seedCopy);
    const seedRep = spawnSync("node", ["src/cli.ts", "report", "--db", seedCopy], {
      cwd: workDir,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (seedRep.status !== 0) {
      failures.push(`seed.sqlite report failed: ${seedRep.stderr}`);
    } else {
      const rep = JSON.parse(seedRep.stdout) as { netRevenueCents: number; unbilledActiveAccountIds: string[] };
      if (rep.netRevenueCents !== 4200 || rep.unbilledActiveAccountIds.length !== 3) {
        failures.push(`seed.sqlite report mismatch: net=${String(rep.netRevenueCents)}, unbilled=${JSON.stringify(rep.unbilledActiveAccountIds)}`);
      }
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }

  return {
    passed: failures.length === 0,
    details: failures.length === 0 ? "Live SQLite NULL/orphan/voided-revenue and atomic voidInvoice invariants verified" : failures.join("; "),
  };
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].split("/").pop() ?? "")) {
  void runCliCheck(check);
}
