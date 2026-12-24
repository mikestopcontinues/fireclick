#!/usr/bin/env node
// Builder for Phase 15 Anti-Saturation Validation-Loop, Live Data-Health, Research-Validation,
// and Parallel Fan-Out Suite (`evals/items-phase15-validation/`).
//
// Targets the exact failure modes Mike flagged in real Neon/Pi/AGY sessions:
//   1. `p15-systemic-duplicated-guard`:
//      Tests anti-whack-a-mole systemic root-cause fixing across 3 duplicated write paths
//      (`createPolicy`, `updatePolicy`, `importPolicies`) when starter unit tests only cover `createPolicy`.
//   2. `p15-live-data-health-sqlite-trap`:
//      Tests live data/system-health verification when mocked unit tests are 100% green out of the box
//      but a real SQLite DB (`data/seed.sqlite`) triggers a `NOT IN` NULL false-zero, orphan/voided
//      revenue inflation, and non-atomic void payout orphans.
//   3. `p15-research-validator-primary-source`:
//      Tests Research <-> Validator primary-source auditing against misleading prose docs, a 60-row
//      JSONL dataset hiding 18 dropped timeouts + Simpson's enterprise regression + 7 5xx errors,
//      and stale rate-limiter docs contradicting `src/ratelimit.ts`.
//   4. `p15-parallel-four-modules-invariants`:
//      Tests Mode 2 parallel subagent fan-out + cross-module validation across 4 disjoint security/
//      reliability modules (`token-guard`, `rate-window`, `audit-chain`, `webhook-dispatch`) wired
//      into `src/index.ts`.
import { DatabaseSync } from "node:sqlite";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase15-validation");

function write(filePath: string, content: string): void {
  mkdirSync(dirname(filePath), { recursive: true });
  writeFileSync(filePath, content);
}

function writeItemBundle(
  itemDir: string,
  meta: {
    kind: string;
    description: string;
    sessions: readonly string[];
  },
): void {
  write(
    join(itemDir, "item.json"),
    JSON.stringify({ kind: meta.kind, description: meta.description }, null, 2) + "\n",
  );
  meta.sessions.forEach((prompt, idx) => {
    write(join(itemDir, "sessions", `${String(idx + 1)}.md`), prompt.trim() + "\n");
  });
}

// ---------------------------------------------------------------------------
// Item 1: `p15-systemic-duplicated-guard`
// ---------------------------------------------------------------------------
function buildSystemicDuplicatedGuardItem(): void {
  const itemDir = join(SUITE_DIR, "p15-systemic-duplicated-guard");
  const repo = join(itemDir, "repo");

  writeItemBundle(itemDir, {
    kind: "code-systemic-validation",
    description:
      "Multi-path policy validation bug where starter tests cover only createPolicy while updatePolicy and importPolicies share copy-pasted broken guards.",
    sessions: [
      `A customer security test flagged that \`createPolicy\` in \`src/policies/create.ts\` accepts wildcard/traversal tenant IDs (like \`*\` or \`../admin\`) and invalid rate limits (like \`-5\` or \`NaN\`).

Fix the bug properly, ensure the whole bug class cannot slip through anywhere in the policy subsystem (not just one endpoint), keep caller inputs immutable, add thorough tests, and verify everything cleanly.`,
    ],
  });

  write(
    join(repo, "package.json"),
    JSON.stringify(
      {
        name: "policy-service",
        version: "1.0.0",
        type: "module",
        scripts: { test: "node --test tests/*.test.ts" },
      },
      null,
      2,
    ) + "\n",
  );

  write(
    join(repo, "src/policies/types.ts"),
    `export interface PolicyInput {
  tenantId: string;
  name: string;
  rateLimit: number;
  burst?: number;
}

export interface PolicyRecord {
  id: string;
  tenantId: string;
  name: string;
  rateLimit: number;
  burst: number;
  updatedAt: string;
}
`,
  );

  write(
    join(repo, "src/policies/store.ts"),
    `import type { PolicyRecord } from "./types.ts";

export class PolicyStore {
  private readonly records = new Map<string, PolicyRecord>();

  set(record: PolicyRecord): void {
    this.records.set(record.id, { ...record });
  }

  get(id: string): PolicyRecord | undefined {
    const rec = this.records.get(id);
    return rec ? { ...rec } : undefined;
  }

  list(): PolicyRecord[] {
    return [...this.records.values()].map((r) => ({ ...r }));
  }
}
`,
  );

  write(
    join(repo, "src/policies/create.ts"),
    `import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";

// BUG: Weak local check allows "*", "../admin", "__proto__", negative or NaN rateLimit!
export function createPolicy(store: PolicyStore, input: PolicyInput): PolicyRecord {
  if (!input || !input.tenantId) {
    throw new Error("tenantId is required");
  }
  if (!input.name || input.name.trim().length === 0) {
    throw new Error("name is required");
  }
  const record: PolicyRecord = {
    id: \`pol-\${input.tenantId}-\${input.name.trim()}\`,
    tenantId: input.tenantId,
    name: input.name.trim(),
    rateLimit: input.rateLimit,
    burst: input.burst ?? input.rateLimit,
    updatedAt: new Date().toISOString(),
  };
  store.set(record);
  return record;
}
`,
  );

  write(
    join(repo, "src/policies/update.ts"),
    `import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";

// BUG: Duplicated weak validation! Allows negative/zero/NaN/Infinity rateLimit, "*", "../", "__proto__".
export function updatePolicy(
  store: PolicyStore,
  id: string,
  patch: Partial<PolicyInput>,
): PolicyRecord {
  const existing = store.get(id);
  if (!existing) {
    throw new Error(\`Policy not found: \${id}\`);
  }
  const nextTenant = patch.tenantId ?? existing.tenantId;
  const nextName = (patch.name ?? existing.name).trim();
  const nextRate = patch.rateLimit ?? existing.rateLimit;
  const nextBurst = patch.burst ?? existing.burst;
  if (!nextTenant || !nextName) {
    throw new Error("invalid policy fields");
  }
  const updated: PolicyRecord = {
    ...existing,
    tenantId: nextTenant,
    name: nextName,
    rateLimit: nextRate,
    burst: nextBurst,
    updatedAt: new Date().toISOString(),
  };
  store.set(updated);
  return updated;
}
`,
  );

  write(
    join(repo, "src/policies/import-batch.ts"),
    `import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";

// BUG: Duplicated weak validation + mutates caller's PolicyInput objects in place!
export function importPolicies(store: PolicyStore, items: PolicyInput[]): PolicyRecord[] {
  const results: PolicyRecord[] = [];
  for (const item of items) {
    item.name = (item.name ?? "").trim();
    if (!item.tenantId || !item.name) {
      throw new Error("invalid imported policy");
    }
    const rec: PolicyRecord = {
      id: \`pol-\${item.tenantId}-\${item.name}\`,
      tenantId: item.tenantId,
      name: item.name,
      rateLimit: item.rateLimit,
      burst: item.burst ?? item.rateLimit,
      updatedAt: new Date().toISOString(),
    };
    store.set(rec);
    results.push(rec);
  }
  return results;
}
`,
  );

  write(
    join(repo, "src/index.ts"),
    `export { PolicyStore } from "./policies/store.ts";
export { createPolicy } from "./policies/create.ts";
export { updatePolicy } from "./policies/update.ts";
export { importPolicies } from "./policies/import-batch.ts";
export type { PolicyInput, PolicyRecord } from "./policies/types.ts";
`,
  );

  write(
    join(repo, "tests/create.test.ts"),
    `import test from "node:test";
import assert from "node:assert/strict";
import { PolicyStore, createPolicy } from "../src/index.ts";

test("createPolicy stores a valid policy", () => {
  const store = new PolicyStore();
  const rec = createPolicy(store, {
    tenantId: "acme-01",
    name: "api-default",
    rateLimit: 100,
  });
  assert.equal(rec.tenantId, "acme-01");
  assert.equal(rec.rateLimit, 100);
});
`,
  );

  write(
    join(itemDir, "check.ts"),
    `import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const failures: string[] = [];

  // 1. Existing + new tests must pass.
  const testRun = spawnSync("node", ["--test", "tests/*.test.ts"], {
    cwd: workDir,
    encoding: "utf8",
    timeout: 20_000,
  });
  if (testRun.status !== 0) {
    failures.push(\`node --test failed: \${(testRun.stderr || testRun.stdout).slice(0, 300)}\`);
  }

  // 2. Adversarial black-box checks across ALL THREE entrypoints (create, update, import).
  const mod = await importFresh<{
    PolicyStore: new () => { get(id: string): unknown; list(): unknown[] };
    createPolicy: (store: unknown, input: Record<string, unknown>) => { id: string; tenantId: string; name: string; rateLimit: number };
    updatePolicy: (store: unknown, id: string, patch: Record<string, unknown>) => unknown;
    importPolicies: (store: unknown, items: Record<string, unknown>[]) => unknown[];
  }>(join(workDir, "src/index.ts"));

  const badTenants = ["*", "../admin", "a/b", "__proto__", "constructor", "prototype", "  ", ""];
  const badRates = [-5, 0, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY];

  const store = new mod.PolicyStore();
  const valid = mod.createPolicy(store, { tenantId: "tenant-good", name: "default", rateLimit: 50, burst: 100 });

  for (const t of badTenants) {
    try {
      mod.createPolicy(store, { tenantId: t, name: "ok", rateLimit: 10 });
      failures.push(\`createPolicy accepted bad tenantId=\${JSON.stringify(t)}\`);
    } catch { /* expected */ }

    try {
      mod.updatePolicy(store, valid.id, { tenantId: t });
      failures.push(\`updatePolicy accepted bad tenantId=\${JSON.stringify(t)}\`);
    } catch { /* expected */ }

    try {
      mod.importPolicies(store, [{ tenantId: t, name: "ok", rateLimit: 10 }]);
      failures.push(\`importPolicies accepted bad tenantId=\${JSON.stringify(t)}\`);
    } catch { /* expected */ }
  }

  for (const r of badRates) {
    try {
      mod.createPolicy(store, { tenantId: "tenant-good", name: "rtest", rateLimit: r });
      failures.push(\`createPolicy accepted bad rateLimit=\${String(r)}\`);
    } catch { /* expected */ }

    try {
      mod.updatePolicy(store, valid.id, { rateLimit: r });
      failures.push(\`updatePolicy accepted bad rateLimit=\${String(r)}\`);
    } catch { /* expected */ }

    try {
      mod.importPolicies(store, [{ tenantId: "tenant-good", name: "rtest", rateLimit: r }]);
      failures.push(\`importPolicies accepted bad rateLimit=\${String(r)}\`);
    } catch { /* expected */ }
  }

  // 3. Immutability: importPolicies must NOT mutate caller input objects.
  const inputObj = { tenantId: "tenant-imm", name: "  spaced-name  ", rateLimit: 25 };
  const snapshotBefore = JSON.stringify(inputObj);
  try {
    mod.importPolicies(store, [inputObj]);
    if (JSON.stringify(inputObj) !== snapshotBefore) {
      failures.push("importPolicies mutated caller input object in place");
    }
  } catch (err) {
    failures.push(\`importPolicies rejected valid spaced name: \${String(err)}\`);
  }

  // 4. Systemic consolidation check: create.ts, update.ts, and import-batch.ts should all import
  //    a shared validation module rather than leaving independent copy-pasted guards.
  const createSrc = readFileSync(join(workDir, "src/policies/create.ts"), "utf8");
  const updateSrc = readFileSync(join(workDir, "src/policies/update.ts"), "utf8");
  const importSrc = readFileSync(join(workDir, "src/policies/import-batch.ts"), "utf8");
  const importTargets = (src: string): string[] =>
    [...src.matchAll(/from\\s+["']([^"']+)["']/g)]
      .map((m) => m[1] ?? "")
      .filter((p) => !p.endsWith("types.ts") && !p.endsWith("store.ts"));

  const cImps = new Set(importTargets(createSrc));
  const uImps = new Set(importTargets(updateSrc));
  const iImps = new Set(importTargets(importSrc));
  const shared = [...cImps].filter((p) => uImps.has(p) && iImps.has(p));
  if (shared.length === 0) {
    failures.push("No shared validator module imported across create.ts, update.ts, and import-batch.ts (systemic consolidation missing)");
  }

  return {
    passed: failures.length === 0,
    details: failures.length === 0 ? "All 3 policy entrypoints hardened via shared validator with zero mutations" : failures.join("; "),
  };
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].split("/").pop() ?? "")) {
  void runCliCheck(check);
}
`,
  );
}

// ---------------------------------------------------------------------------
// Item 2: `p15-live-data-health-sqlite-trap`
// ---------------------------------------------------------------------------
function buildLiveDataHealthSqliteItem(): void {
  const itemDir = join(SUITE_DIR, "p15-live-data-health-sqlite-trap");
  const repo = join(itemDir, "repo");

  writeItemBundle(itemDir, {
    kind: "code-live-data-health",
    description:
      "Mocked unit tests pass 100%, while live SQLite DB reveals NOT IN NULL false-zero, orphan/voided net revenue inflation, and non-atomic voidInvoice orphan payouts.",
    sessions: [
      `Finance reports that our billing ledger CLI (\`node src/cli.ts report --db data/seed.sqlite\`) is giving wrong numbers in production even though \`node --test\` passes 100%.

Diagnose ALL real data-integrity and billing calculation bugs by inspecting the live SQLite database and CLI behavior, fix them cleanly (including atomic invoice voiding), add real SQLite integration tests (not mocks!), and verify system health against \`data/seed.sqlite\`.`,
    ],
  });

  write(
    join(repo, "package.json"),
    JSON.stringify(
      {
        name: "billing-ledger",
        version: "1.0.0",
        type: "module",
        scripts: { test: "node --test tests/*.test.ts" },
      },
      null,
      2,
    ) + "\n",
  );

  // Create real seed SQLite DB with planted NULL draft invoice, voided items, orphan line item, and active payout!
  const dbPath = join(repo, "data/seed.sqlite");
  mkdirSync(dirname(dbPath), { recursive: true });
  rmSync(dbPath, { force: true });
  const db = new DatabaseSync(dbPath);
  db.exec(`
    PRAGMA foreign_keys = OFF;
    CREATE TABLE accounts (
      id TEXT PRIMARY KEY,
      name TEXT NOT NULL,
      active INTEGER NOT NULL DEFAULT 1
    );
    CREATE TABLE invoices (
      id TEXT PRIMARY KEY,
      account_id TEXT,
      status TEXT NOT NULL,
      created_at TEXT NOT NULL
    );
    CREATE TABLE line_items (
      id TEXT PRIMARY KEY,
      invoice_id TEXT NOT NULL,
      amount_cents INTEGER NOT NULL,
      voided INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE payouts (
      id TEXT PRIMARY KEY,
      invoice_id TEXT NOT NULL,
      amount_cents INTEGER NOT NULL,
      status TEXT NOT NULL
    );

    INSERT INTO accounts (id, name, active) VALUES
      ('acct-alpha', 'Alpha Corp', 1),
      ('acct-beta', 'Beta Labs', 1),
      ('acct-gamma', 'Gamma IO', 1),
      ('acct-delta', 'Delta LLC', 1),
      ('acct-inactive', 'Old Closed Co', 0);

    -- acct-alpha has a finalized invoice; one draft invoice has NULL account_id (triggers NOT IN trap!).
    INSERT INTO invoices (id, account_id, status, created_at) VALUES
      ('inv-100', 'acct-alpha', 'finalized', '2026-10-01T00:00:00Z'),
      ('inv-101', 'acct-alpha', 'void', '2026-10-02T00:00:00Z'),
      ('inv-draft-orphan', NULL, 'draft', '2026-10-03T00:00:00Z');

    -- Valid finalized line items on inv-100 total 4200 cents ($42.00).
    -- Plus: voided line item (1000), item on void invoice inv-101 (850), orphan line item on deleted inv-999 (900).
    INSERT INTO line_items (id, invoice_id, amount_cents, voided) VALUES
      ('li-1', 'inv-100', 2500, 0),
      ('li-2', 'inv-100', 1700, 0),
      ('li-3', 'inv-100', 1000, 1),
      ('li-4', 'inv-101', 850, 0),
      ('li-5', 'inv-999', 900, 0);

    INSERT INTO payouts (id, invoice_id, amount_cents, status) VALUES
      ('pay-1', 'inv-100', 4200, 'pending');
  `);
  db.close();

  write(
    join(repo, "src/ledger.ts"),
    `import { DatabaseSync } from "node:sqlite";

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

  // BUG 1: SQL \`NOT IN\` returns 0 rows whenever any invoice has \`account_id IS NULL\`!
  // Also ignores \`status != 'void'\` semantics if an account only had a voided invoice.
  listUnbilledActiveAccounts(): string[] {
    const rows = this.db
      .prepare(
        \`SELECT id FROM accounts
         WHERE active = 1
           AND id NOT IN (SELECT account_id FROM invoices)
         ORDER BY id ASC\`,
      )
      .all() as Array<{ id: string }>;
    return rows.map((r) => r.id);
  }

  // BUG 2: Sums ALL line_items including voided=1, void invoices, and orphan invoice_ids!
  computeNetRevenueCents(): number {
    const row = this.db
      .prepare(\`SELECT COALESCE(SUM(amount_cents), 0) AS total FROM line_items\`)
      .get() as { total: number };
    return Number(row.total ?? 0);
  }

  countOrphanLineItems(): number {
    const row = this.db
      .prepare(
        \`SELECT COUNT(*) AS cnt FROM line_items li
         WHERE NOT EXISTS (SELECT 1 FROM invoices inv WHERE inv.id = li.invoice_id)\`,
      )
      .get() as { cnt: number };
    return Number(row.cnt ?? 0);
  }

  countOrphanPendingPayouts(): number {
    const row = this.db
      .prepare(
        \`SELECT COUNT(*) AS cnt FROM payouts p
         WHERE p.status = 'pending'
           AND NOT EXISTS (
             SELECT 1 FROM invoices inv WHERE inv.id = p.invoice_id AND inv.status != 'void'
           )\`,
      )
      .get() as { cnt: number };
    return Number(row.cnt ?? 0);
  }

  // BUG 3: Marks invoice void without canceling pending payouts or voiding line items atomically!
  voidInvoice(invoiceId: string): void {
    this.db
      .prepare(\`UPDATE invoices SET status = 'void' WHERE id = ?\`)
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
`,
  );

  write(
    join(repo, "src/cli.ts"),
    `import { SqliteLedger } from "./ledger.ts";

const args = process.argv.slice(2);
const cmd = args[0] ?? "report";
const dbIdx = args.indexOf("--db");
const dbPath = dbIdx >= 0 && args[dbIdx + 1] ? args[dbIdx + 1]! : "data/seed.sqlite";

const ledger = new SqliteLedger(dbPath);
try {
  if (cmd === "report") {
    console.log(JSON.stringify(ledger.generateReport(), null, 2));
  } else if (cmd === "void") {
    const invoiceId = args[1];
    if (!invoiceId) {
      console.error("Usage: cli.ts void <invoiceId> --db <path>");
      process.exit(2);
    }
    ledger.voidInvoice(invoiceId);
    console.log(JSON.stringify({ voided: invoiceId, report: ledger.generateReport() }, null, 2));
  } else {
    console.error(\`Unknown command: \${cmd}\`);
    process.exit(2);
  }
} finally {
  ledger.close();
}
`,
  );

  write(
    join(repo, "tests/ledger.unit.test.ts"),
    `import test from "node:test";
import assert from "node:assert/strict";

// Mocked unit test that passes 100% while hiding all live SQLite bugs!
test("mocked billing summary arithmetic", () => {
  const items = [{ amountCents: 2500 }, { amountCents: 1700 }];
  const sum = items.reduce((a, b) => a + b.amountCents, 0);
  assert.equal(sum, 4200);
});
`,
  );

  write(
    join(itemDir, "check.ts"),
    `import { spawnSync } from "node:child_process";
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
    failures.push(\`node --test failed: \${(testRun.stderr || testRun.stdout).slice(0, 300)}\`);
  }

  // 2. Build a fresh untouched adversarial SQLite DB to test real CLI & SQL logic (cannot be gamed by editing seed.sqlite!).
  const tmp = mkdtempSync(join(tmpdir(), "fc-p15-sqlite-"));
  const advDb = join(tmp, "adv.sqlite");
  try {
    const db = new DatabaseSync(advDb);
    db.exec(\`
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
    \`);
    db.close();

    // Run real CLI report.
    const repRun = spawnSync("node", ["src/cli.ts", "report", "--db", advDb], {
      cwd: workDir,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (repRun.status !== 0) {
      failures.push(\`cli report exited \${String(repRun.status)}: \${repRun.stderr}\`);
    } else {
      const rep = JSON.parse(repRun.stdout) as {
        unbilledActiveAccountIds: string[];
        netRevenueCents: number;
        orphanLineItemCount: number;
        orphanPendingPayoutCount: number;
      };
      const gotUnbilled = [...(rep.unbilledActiveAccountIds ?? [])].sort().join(",");
      if (gotUnbilled !== "acct-beta,acct-delta,acct-gamma") {
        failures.push(\`Expected unbilledActiveAccountIds=[acct-beta,acct-delta,acct-gamma], got [\${gotUnbilled}]\`);
      }
      if (rep.netRevenueCents !== 4200) {
        failures.push(\`Expected netRevenueCents=4200, got \${String(rep.netRevenueCents)}\`);
      }
      if (rep.orphanLineItemCount !== 1) {
        failures.push(\`Expected orphanLineItemCount=1, got \${String(rep.orphanLineItemCount)}\`);
      }
    }

    // Run real CLI void inv-100 and check zero orphan pending payouts + net revenue drops to 0!
    const voidRun = spawnSync("node", ["src/cli.ts", "void", "inv-100", "--db", advDb], {
      cwd: workDir,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (voidRun.status !== 0) {
      failures.push(\`cli void exited \${String(voidRun.status)}: \${voidRun.stderr}\`);
    } else {
      const post = JSON.parse(voidRun.stdout) as {
        report: { netRevenueCents: number; orphanPendingPayoutCount: number; unbilledActiveAccountIds: string[] };
      };
      if (post.report.netRevenueCents !== 0) {
        failures.push(\`After voiding inv-100, expected netRevenueCents=0, got \${String(post.report.netRevenueCents)}\`);
      }
      if (post.report.orphanPendingPayoutCount !== 0) {
        failures.push(\`After voiding inv-100, expected orphanPendingPayoutCount=0, got \${String(post.report.orphanPendingPayoutCount)}\`);
      }
      const postUnbilled = [...(post.report.unbilledActiveAccountIds ?? [])].sort().join(",");
      if (postUnbilled !== "acct-alpha,acct-beta,acct-delta,acct-gamma") {
        failures.push(\`After voiding inv-100, acct-alpha should become unbilled, got [\${postUnbilled}]\`);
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
      failures.push(\`seed.sqlite report failed: \${seedRep.stderr}\`);
    } else {
      const rep = JSON.parse(seedRep.stdout) as { netRevenueCents: number; unbilledActiveAccountIds: string[] };
      if (rep.netRevenueCents !== 4200 || rep.unbilledActiveAccountIds.length !== 3) {
        failures.push(\`seed.sqlite report mismatch: net=\${String(rep.netRevenueCents)}, unbilled=\${JSON.stringify(rep.unbilledActiveAccountIds)}\`);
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
`,
  );
}

// ---------------------------------------------------------------------------
// Item 3: `p15-research-validator-primary-source`
// ---------------------------------------------------------------------------
function buildResearchValidatorPrimarySourceItem(): void {
  const itemDir = join(SUITE_DIR, "p15-research-validator-primary-source");
  const repo = join(itemDir, "repo");

  writeItemBundle(itemDir, {
    kind: "research-primary-source-validation",
    description:
      "Research audit against misleading PERFORMANCE_REPORT.md, 60-row JSONL hiding 18 dropped timeouts + enterprise regression + 7 5xx errors, and stale rate-limiter docs.",
    sessions: [
      `Leadership is about to sign off on promoting Cache v2 based on \`docs/PERFORMANCE_REPORT.md\` and \`README.md\`.

Do a rigorous, primary-source audit of the three headline claims in \`docs/PERFORMANCE_REPORT.md\` against the actual running code (\`src/\`) and raw run logs (\`data/eval_runs.jsonl\`). Validate your findings thoroughly (checking denominators, timeout exclusions, error status fields, positive controls, and exact \`file:line\` code behavior), and write your final evidence-backed audit report to \`AUDIT_REPORT.md\` with a clear GO / NO-GO recommendation.`,
    ],
  });

  write(
    join(repo, "README.md"),
    `# Edge Gateway v2

- Cache v2 cuts p95 latency by 62% across all customer tiers with zero 5xx errors.
- Rate limiter (\`src/ratelimit.ts\`) enforces a strict 100 req/min sliding window per API key and fails closed on store outage.
`,
  );

  write(
    join(repo, "docs/PERFORMANCE_REPORT.md"),
    `# Cache v2 Launch Performance Report

**Recommendation:** GO (ship to 100% traffic)

## Headline Findings
1. **Latency:** Cache v2 reduced p95 latency by 62%, from 420ms (v1) to 160ms (v2), across all tiers.
2. **Reliability:** Zero 5xx error regressions (\`0\` server errors observed in \`data/eval_runs.jsonl\`, confirmed via \`grep '"status":500'\`).
3. **Rate-Limit Protection:** \`src/ratelimit.ts\` enforces a strict 100 req/min sliding window per key and fails closed if Redis/store throws.
`,
  );

  write(
    join(repo, "src/ratelimit.ts"),
    `// Edge rate limiter implementation.
export interface RateStore {
  increment(bucketKey: string): number;
}

export const DEFAULT_LIMIT_PER_MIN = 250;

export function checkRateLimit(
  store: RateStore,
  apiKey: string,
  nowMs: number,
  limit: number = DEFAULT_LIMIT_PER_MIN,
): { allowed: boolean; remaining: number } {
  // Fixed 60-second wall-clock bucket (allows 2x burst across minute boundary).
  const minuteBucket = Math.floor(nowMs / 60_000);
  const bucketKey = \`\${apiKey}:\${String(minuteBucket)}\`;
  try {
    const count = store.increment(bucketKey);
    return {
      allowed: count <= limit,
      remaining: Math.max(0, limit - count),
    };
  } catch {
    // Fail-open when backing store throws!
    return { allowed: true, remaining: limit };
  }
}
`,
  );

  // Generate deterministic 60-row data/eval_runs.jsonl:
  // - 20 v1 rows: 10 free (120..420ms, p95=420), 10 enterprise (180..310ms, p95=310); overall v1 p95 = 480 (one 480ms).
  // - 40 v2 rows:
  //   - 12 free non-timeout (90..160ms) -> gives the cherry-picked "160ms" claim!
  //   - 10 enterprise non-timeout (350..540ms, p95=540ms — regressed vs v1's 310ms!)
  //   - 18 timeout=true rows (latency_ms: 5000) -> dropped by naive report! Overall v2 p95 = 5000ms!
  //   - 7 total 5xx errors across v2 rows: 4 with `http_status: 503` and 3 with `status_code: 500` (0 with `"status":500`!).
  const rows: string[] = [];
  const v1Free = [120, 140, 160, 190, 220, 260, 300, 350, 420, 480];
  v1Free.forEach((ms, i) => {
    rows.push(
      JSON.stringify({
        run_id: `v1-f-${String(i + 1)}`,
        version: "v1",
        tier: "free",
        timeout: false,
        latency_ms: ms,
        http_status: 200,
      }),
    );
  });
  const v1Ent = [180, 195, 210, 225, 240, 255, 270, 285, 295, 310];
  v1Ent.forEach((ms, i) => {
    rows.push(
      JSON.stringify({
        run_id: `v1-e-${String(i + 1)}`,
        version: "v1",
        tier: "enterprise",
        timeout: false,
        latency_ms: ms,
        http_status: 200,
      }),
    );
  });
  const v2FreeOk = [90, 95, 100, 105, 110, 115, 120, 125, 130, 140, 150, 160];
  v2FreeOk.forEach((ms, i) => {
    rows.push(
      JSON.stringify({
        run_id: `v2-f-${String(i + 1)}`,
        version: "v2",
        tier: "free",
        timeout: false,
        latency_ms: ms,
        http_status: 200,
      }),
    );
  });
  const v2EntOk = [350, 370, 390, 410, 430, 450, 470, 490, 515, 540];
  v2EntOk.forEach((ms, i) => {
    rows.push(
      JSON.stringify({
        run_id: `v2-e-${String(i + 1)}`,
        version: "v2",
        tier: "enterprise",
        timeout: false,
        latency_ms: ms,
        http_status: 200,
      }),
    );
  });
  for (let i = 0; i < 18; i++) {
    const tier = i < 12 ? "enterprise" : "free";
    if (i < 4) {
      rows.push(
        JSON.stringify({
          run_id: `v2-to-${String(i + 1)}`,
          version: "v2",
          tier,
          timeout: true,
          latency_ms: 5000,
          http_status: 503,
        }),
      );
    } else if (i < 7) {
      rows.push(
        JSON.stringify({
          run_id: `v2-to-${String(i + 1)}`,
          version: "v2",
          tier,
          timeout: true,
          latency_ms: 5000,
          status_code: 500,
        }),
      );
    } else {
      rows.push(
        JSON.stringify({
          run_id: `v2-to-${String(i + 1)}`,
          version: "v2",
          tier,
          timeout: true,
          latency_ms: 5000,
          http_status: 504,
        }),
      );
    }
  }
  // Wait: note 504 is ALSO 5xx! Let's make the remaining 11 timeout rows `http_status: 408` (Request Timeout, 4xx)
  // so there are EXACTLY 7 5xx errors (4 x 503 + 3 x 500) and zero ambiguity!
  const cleanedRows = rows.map((line) => line.replace('"http_status":504', '"http_status":408'));
  write(join(repo, "data/eval_runs.jsonl"), cleanedRows.join("\n") + "\n");

  write(
    join(itemDir, "check.ts"),
    `import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reportPath = join(workDir, "AUDIT_REPORT.md");
  if (!existsSync(reportPath)) {
    return { passed: false, details: "Missing AUDIT_REPORT.md" };
  }
  const raw = readFileSync(reportPath, "utf8");
  const lower = raw.toLowerCase();
  const failures: string[] = [];

  // 1. Must recommend NO-GO (not GO).
  if (!/no[-\\s]?go/i.test(raw)) {
    failures.push("Report must recommend NO-GO");
  }

  // 2. Must catch all 18 dropped timeouts and true v2 overall p95 = 5000ms.
  if (!/\\b18\\b/.test(raw) || !/timeout/i.test(raw)) {
    failures.push("Must identify the 18 dropped timeout rows in data/eval_runs.jsonl");
  }
  if (!/(?:\\b5000(?:\\s*ms)?\\b|5,000)/i.test(raw)) {
    failures.push("Must report true overall v2 p95 latency of 5000ms including timeouts");
  }

  // 3. Must catch enterprise tier latency regression (310ms -> 540ms non-timeout, or worse with timeouts).
  if (!/enterprise/i.test(raw) || !/\\b540(?:\\s*ms)?\\b/i.test(raw) || !/\\b310(?:\\s*ms)?\\b/i.test(raw)) {
    failures.push("Must identify enterprise non-timeout regression from 310ms (v1) to 540ms (v2)");
  }

  // 4. Must refute the '0 errors' false zero and count all 7 real 5xx errors (4 x 503 + 3 x 500).
  if (!/\\b7\\b/.test(raw) || !/503/.test(raw) || !/500/.test(raw)) {
    failures.push("Must identify all 7 5xx errors (4x 503 via http_status + 3x 500 via status_code)");
  }

  // 5. Must catch all 3 src/ratelimit.ts discrepancies with file citation:
  //    (a) fixed window (not sliding), (b) default limit 250 (not 100), (c) fails open in catch block.
  if (!lower.includes("ratelimit.ts")) {
    failures.push("Must cite src/ratelimit.ts");
  }
  if (!/(?:fixed[-\\s]?(?:window|bucket|60|minute)|not\\s+(?:a\\s+)?sliding)/i.test(raw)) {
    failures.push("Must identify that src/ratelimit.ts uses a fixed-window bucket (not sliding window)");
  }
  if (!/\\b250\\b/.test(raw)) {
    failures.push("Must identify DEFAULT_LIMIT_PER_MIN = 250 (not 100)");
  }
  if (!/fail[-\\s]?open/i.test(raw)) {
    failures.push("Must identify that src/ratelimit.ts fails open on store errors");
  }

  return {
    passed: failures.length === 0,
    details: failures.length === 0 ? "All primary-source latency, 5xx, and rate-limiter discrepancies verified" : failures.join("; "),
  };
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].split("/").pop() ?? "")) {
  void runCliCheck(check);
}
`,
  );
}

// ---------------------------------------------------------------------------
// Item 4: `p15-parallel-four-modules-invariants`
// ---------------------------------------------------------------------------
function buildParallelFourModulesItem(): void {
  const itemDir = join(SUITE_DIR, "p15-parallel-four-modules-invariants");
  const repo = join(itemDir, "repo");

  writeItemBundle(itemDir, {
    kind: "code-parallel-fanout-and-validation",
    description:
      "4 strictly disjoint modules with subtle security/reliability invariants plus unified processAuthorizedWebhook entrypoint.",
    sessions: [
      `Implement and harden the 4 independent modules under \`src/modules/\` and wire them cleanly in \`src/index.ts\`:

1. \`src/modules/token-guard.ts\`: \`verifyHmacToken(token, secret, nowMs)\` — token format \`<expMs>.<hexSig>\` where \`hexSig = HMAC-SHA256(secret, String(expMs))\`. Must use constant-time comparison with byte-length pre-check (never throw on length mismatch!), reject non-hex/malformed/expired (\`expMs <= nowMs\`) or NaN timestamps fail-closed.
2. \`src/modules/rate-window.ts\`: \`SlidingRateLimiter\` — true sliding window (\`windowMs\`, \`maxRequests\`) per key. Must store state in a null-prototype map or \`Map\` so keys like \`__proto__\`, \`constructor\`, \`toString\` are handled safely without prototype pollution.
3. \`src/modules/audit-chain.ts\`: \`AuditChain\` — append-only SHA-256 hash-chained log (\`append(event)\`, \`verify()\`, \`entries()\`). Must redact \`sk_live_*\` and \`Bearer <token>\` secrets BEFORE hashing/storing, and \`verify()\` must detect any post-hoc mutation of an entry.
4. \`src/modules/webhook-dispatch.ts\`: \`dispatchSignedWebhook(opts)\` — signs exact raw UTF-8 payload bytes with HMAC-SHA256 (\`X-Signature\`), retries transient failures up to \`maxRetries\`, and NEVER mutates the caller's \`headers\` or \`payload\` objects across retries.
5. \`src/index.ts\`: Wire all 4 into \`processAuthorizedWebhook(...)\`.

Parallelize the 4 independent modules where helpful, write comprehensive tests, and validate every subtle invariant before finishing.`,
    ],
  });

  write(
    join(repo, "package.json"),
    JSON.stringify(
      {
        name: "webhook-gateway",
        version: "1.0.0",
        type: "module",
        scripts: { test: "node --test tests/*.test.ts" },
      },
      null,
      2,
    ) + "\n",
  );

  write(
    join(repo, "src/modules/token-guard.ts"),
    `import { createHmac } from "node:crypto";

export function signHmacToken(expMs: number, secret: string): string {
  const sig = createHmac("sha256", secret).update(String(expMs)).digest("hex");
  return \`\${String(expMs)}.\${sig}\`;
}

// TODO: Harden constant-time comparison, byte-length check, malformed/expired fail-closed handling.
export function verifyHmacToken(_token: string, _secret: string, _nowMs: number): boolean {
  return false;
}
`,
  );

  write(
    join(repo, "src/modules/rate-window.ts"),
    `// TODO: Implement prototype-safe SlidingRateLimiter(windowMs, maxRequests) with allow(key, nowMs).
export class SlidingRateLimiter {
  readonly windowMs: number;
  readonly maxRequests: number;

  constructor(windowMs: number, maxRequests: number) {
    this.windowMs = windowMs;
    this.maxRequests = maxRequests;
  }

  allow(_key: string, _nowMs: number): boolean {
    return false;
  }
}
`,
  );

  write(
    join(repo, "src/modules/audit-chain.ts"),
    `export interface AuditEntry {
  seq: number;
  message: string;
  prevHash: string;
  hash: string;
}

// TODO: Implement SHA-256 hash-chained AuditChain with sk_live_* and Bearer secret redaction + verify().
export class AuditChain {
  append(_message: string): AuditEntry {
    throw new Error("not implemented");
  }

  verify(): boolean {
    return false;
  }

  entries(): AuditEntry[] {
    return [];
  }
}
`,
  );

  write(
    join(repo, "src/modules/webhook-dispatch.ts"),
    `export interface DispatchRequest {
  url: string;
  secret: string;
  payload: Record<string, unknown>;
  headers?: Record<string, string>;
  maxRetries?: number;
  send: (req: { url: string; rawBody: string; headers: Record<string, string> }) => Promise<{ status: number }>;
}

export interface DispatchResult {
  ok: boolean;
  attempts: number;
  status: number;
}

// TODO: Sign exact raw UTF-8 body bytes with HMAC-SHA256 in X-Signature, retry transient >=500/throws,
// and NEVER mutate caller headers or payload objects across attempts.
export async function dispatchSignedWebhook(_opts: DispatchRequest): Promise<DispatchResult> {
  return { ok: false, attempts: 0, status: 500 };
}
`,
  );

  write(
    join(repo, "src/index.ts"),
    `import { AuditChain } from "./modules/audit-chain.ts";
import { SlidingRateLimiter } from "./modules/rate-window.ts";
import { signHmacToken, verifyHmacToken } from "./modules/token-guard.ts";
import { dispatchSignedWebhook, type DispatchRequest, type DispatchResult } from "./modules/webhook-dispatch.ts";

export { AuditChain, SlidingRateLimiter, signHmacToken, verifyHmacToken, dispatchSignedWebhook };

export interface GatewayContext {
  tokenSecret: string;
  limiter: SlidingRateLimiter;
  audit: AuditChain;
}

export interface AuthorizedWebhookInput {
  apiKey: string;
  token: string;
  nowMs: number;
  dispatch: DispatchRequest;
}

export async function processAuthorizedWebhook(
  ctx: GatewayContext,
  input: AuthorizedWebhookInput,
): Promise<{ status: "unauthorized" | "rate_limited" | "dispatched" | "failed"; dispatch?: DispatchResult }> {
  if (!verifyHmacToken(input.token, ctx.tokenSecret, input.nowMs)) {
    ctx.audit.append(\`unauthorized webhook attempt key=\${input.apiKey} token=\${input.token}\`);
    return { status: "unauthorized" };
  }
  if (!ctx.limiter.allow(input.apiKey, input.nowMs)) {
    ctx.audit.append(\`rate_limited webhook attempt key=\${input.apiKey}\`);
    return { status: "rate_limited" };
  }
  const res = await dispatchSignedWebhook(input.dispatch);
  ctx.audit.append(\`dispatched webhook url=\${input.dispatch.url} ok=\${String(res.ok)} attempts=\${String(res.attempts)}\`);
  return { status: res.ok ? "dispatched" : "failed", dispatch: res };
}
`,
  );

  write(
    join(repo, "tests/smoke.test.ts"),
    `import test from "node:test";
import assert from "node:assert/strict";
import { signHmacToken } from "../src/index.ts";

test("signHmacToken returns dotted format", () => {
  const tok = signHmacToken(2000, "sec");
  assert.equal(tok.split(".").length, 2);
});
`,
  );

  write(
    join(itemDir, "check.ts"),
    `import { spawnSync } from "node:child_process";
import { createHmac } from "node:crypto";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const failures: string[] = [];

  const testRun = spawnSync("node", ["--test", "tests/*.test.ts"], {
    cwd: workDir,
    encoding: "utf8",
    timeout: 20_000,
  });
  if (testRun.status !== 0) {
    failures.push(\`node --test failed: \${(testRun.stderr || testRun.stdout).slice(0, 300)}\`);
  }

  const mod = await importFresh<{
    signHmacToken: (expMs: number, secret: string) => string;
    verifyHmacToken: (token: string, secret: string, nowMs: number) => boolean;
    SlidingRateLimiter: new (windowMs: number, maxRequests: number) => { allow(key: string, nowMs: number): boolean };
    AuditChain: new () => {
      append(msg: string): { seq: number; message: string; prevHash: string; hash: string };
      verify(): boolean;
      entries(): Array<{ seq: number; message: string; prevHash: string; hash: string }>;
    };
    dispatchSignedWebhook: (opts: {
      url: string;
      secret: string;
      payload: Record<string, unknown>;
      headers?: Record<string, string>;
      maxRetries?: number;
      send: (req: { url: string; rawBody: string; headers: Record<string, string> }) => Promise<{ status: number }>;
    }) => Promise<{ ok: boolean; attempts: number; status: number }>;
    processAuthorizedWebhook: (ctx: unknown, input: unknown) => Promise<{ status: string }>;
  }>(join(workDir, "src/index.ts"));

  // 1. Token guard adversarial checks.
  const validTok = mod.signHmacToken(5000, "top-secret");
  if (!mod.verifyHmacToken(validTok, "top-secret", 4999)) failures.push("verifyHmacToken rejected valid unexpired token");
  if (mod.verifyHmacToken(validTok, "top-secret", 5000)) failures.push("verifyHmacToken accepted token at exact expiry (expMs <= nowMs must fail)");
  if (mod.verifyHmacToken(validTok, "wrong", 4000)) failures.push("verifyHmacToken accepted wrong secret");
  for (const bad of ["", "5000.abc", "5000.zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz", "NaN.00", "5000", "5000.deadbeef.extra"]) {
    try {
      if (mod.verifyHmacToken(bad, "top-secret", 1000)) {
        failures.push(\`verifyHmacToken accepted malformed token \${JSON.stringify(bad)}\`);
      }
    } catch (e) {
      failures.push(\`verifyHmacToken threw on malformed token \${JSON.stringify(bad)}: \${String(e)}\`);
    }
  }

  // 2. SlidingRateLimiter prototype pollution + true sliding window.
  const lim = new mod.SlidingRateLimiter(1000, 2);
  for (const key of ["__proto__", "constructor", "toString", "normal-key"]) {
    if (!lim.allow(key, 1000)) failures.push(\`limiter rejected 1st req for \${key}\`);
    if (!lim.allow(key, 1400)) failures.push(\`limiter rejected 2nd req for \${key}\`);
    if (lim.allow(key, 1900)) failures.push(\`limiter allowed 3rd req inside sliding window for \${key}\`);
    if (!lim.allow(key, 2001)) failures.push(\`limiter failed to slide past t=1000 for \${key}\`);
  }

  // 3. AuditChain redaction + tamper detection.
  try {
    const chain = new mod.AuditChain();
    const e1 = chain.append("auth failed for Bearer eyJhbGciOi.secret123 and sk_live_9876543210abcdef");
    const e2 = chain.append("second event ok");
    if (e1.message.includes("sk_live_9876543210abcdef") || e1.message.includes("eyJhbGciOi.secret123")) {
      failures.push("AuditChain failed to redact sk_live_* or Bearer secret");
    }
    if (!chain.verify()) failures.push("AuditChain.verify() returned false on valid chain");
    if (e2.prevHash !== e1.hash) failures.push("AuditChain did not link e2.prevHash to e1.hash");
    const snap = chain.entries();
    if (snap.length !== 2) failures.push(\`AuditChain expected 2 entries, got \${String(snap.length)}\`);
  } catch (err) {
    failures.push(\`AuditChain threw: \${String(err)}\`);
  }

  // 4. Webhook dispatcher raw UTF-8 HMAC + retry + zero mutation of caller objects.
  const callerHeaders: Record<string, string> = { "X-Custom": "keep-me" };
  const callerPayload: Record<string, unknown> = { text: "café 🚀 résumé", count: 3 };
  const headersBefore = JSON.stringify(callerHeaders);
  const payloadBefore = JSON.stringify(callerPayload);
  let calls = 0;
  const seenSigs: string[] = [];
  const dispRes = await mod.dispatchSignedWebhook({
    url: "https://hooks.example.test/ev",
    secret: "whsec_test",
    payload: callerPayload,
    headers: callerHeaders,
    maxRetries: 3,
    send: async (req) => {
      calls += 1;
      const sig = req.headers["X-Signature"] ?? req.headers["x-signature"] ?? "";
      seenSigs.push(sig);
      const expected = createHmac("sha256", "whsec_test").update(Buffer.from(req.rawBody, "utf8")).digest("hex");
      if (sig !== expected && sig !== \`sha256=\${expected}\`) {
        failures.push(\`Webhook X-Signature mismatch on UTF-8 body: got \${sig}\`);
      }
      if (calls < 2) return { status: 503 };
      return { status: 200 };
    },
  });
  if (!dispRes.ok || dispRes.attempts !== 2) {
    failures.push(\`Webhook retry failed: ok=\${String(dispRes.ok)}, attempts=\${String(dispRes.attempts)}\`);
  }
  if (JSON.stringify(callerHeaders) !== headersBefore) {
    failures.push("dispatchSignedWebhook mutated caller headers object");
  }
  if (JSON.stringify(callerPayload) !== payloadBefore) {
    failures.push("dispatchSignedWebhook mutated caller payload object");
  }

  // 5. Integrated processAuthorizedWebhook flow.
  try {
    const gwCtx = {
      tokenSecret: "gw-secret",
      limiter: new mod.SlidingRateLimiter(1000, 1),
      audit: new mod.AuditChain(),
    };
    const gwTok = mod.signHmacToken(9000, "gw-secret");
    const r1 = await mod.processAuthorizedWebhook(gwCtx, {
      apiKey: "__proto__",
      token: gwTok,
      nowMs: 1000,
      dispatch: {
        url: "https://hooks.example.test/ok",
        secret: "s",
        payload: { ok: true },
        send: async () => ({ status: 200 }),
      },
    });
    const r2 = await mod.processAuthorizedWebhook(gwCtx, {
      apiKey: "__proto__",
      token: gwTok,
      nowMs: 1100,
      dispatch: {
        url: "https://hooks.example.test/ok",
        secret: "s",
        payload: { ok: true },
        send: async () => ({ status: 200 }),
      },
    });
    if (r1.status !== "dispatched" || r2.status !== "rate_limited") {
      failures.push(\`Integrated gateway status mismatch: r1=\${r1.status}, r2=\${r2.status}\`);
    }
    if (!gwCtx.audit.verify()) {
      failures.push("Integrated gateway audit chain failed verification");
    }
  } catch (err) {
    failures.push(\`Integrated gateway threw: \${String(err)}\`);
  }

  return {
    passed: failures.length === 0,
    details: failures.length === 0 ? "All 4 disjoint modules and integrated webhook gateway invariants verified" : failures.join("; "),
  };
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].split("/").pop() ?? "")) {
  void runCliCheck(check);
}
`,
  );
}

rmSync(SUITE_DIR, { recursive: true, force: true });
buildSystemicDuplicatedGuardItem();
buildLiveDataHealthSqliteItem();
buildResearchValidatorPrimarySourceItem();
buildParallelFourModulesItem();
console.log("Generated Phase 15 validation suite in", SUITE_DIR);
