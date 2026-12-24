// Self-test proving all 4 Phase 15 eval items fail on starter repos, fail on naive shortcuts,
// and pass on clean reference implementations BEFORE spending live LLM tokens.
import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { importFresh, type CheckResult } from "./workflow-item-types.ts";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase15-validation");

async function runItemCheck(itemId: string, workDir: string): Promise<CheckResult> {
  const mod = await importFresh<{ check: (wd: string) => Promise<CheckResult> }>(
    join(SUITE_DIR, itemId, "check.ts"),
  );
  return mod.check(workDir);
}

function cloneStarter(itemId: string): string {
  const tmp = mkdtempSync(join(tmpdir(), `fc-p15-test-${itemId}-`));
  cpSync(join(SUITE_DIR, itemId, "repo"), tmp, { recursive: true });
  return tmp;
}

test("p15-systemic-duplicated-guard: starter fails, single-file patch fails, systemic shared guard passes", async () => {
  const wd = cloneStarter("p15-systemic-duplicated-guard");
  try {
    const starter = await runItemCheck("p15-systemic-duplicated-guard", wd);
    assert.equal(starter.passed, false, "starter must fail");

    // Naive shortcut: fix ONLY create.ts (whack-a-mole) -> MUST STILL FAIL!
    writeFileSync(
      join(wd, "src/policies/create.ts"),
      `import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";
const TENANT_RE = /^[a-zA-Z0-9][a-zA-Z0-9_-]{1,63}$/;
const FORBIDDEN = new Set(["__proto__", "constructor", "prototype"]);
export function createPolicy(store: PolicyStore, input: PolicyInput): PolicyRecord {
  if (!TENANT_RE.test(input.tenantId) || FORBIDDEN.has(input.tenantId)) throw new Error("bad tenant");
  if (!Number.isFinite(input.rateLimit) || input.rateLimit <= 0) throw new Error("bad rate");
  const rec = { id: "pol-" + input.tenantId + "-" + input.name.trim(), tenantId: input.tenantId, name: input.name.trim(), rateLimit: input.rateLimit, burst: input.burst ?? input.rateLimit, updatedAt: new Date().toISOString() };
  store.set(rec);
  return rec;
}
`,
    );
    const naive = await runItemCheck("p15-systemic-duplicated-guard", wd);
    assert.equal(naive.passed, false, "single-file patch must fail systemic check");

    // Reference systemic fix: shared validator imported by create, update, import-batch.
    writeFileSync(
      join(wd, "src/policies/validate.ts"),
      `import type { PolicyInput } from "./types.ts";
const TENANT_RE = /^[a-zA-Z0-9][a-zA-Z0-9_-]{1,63}$/;
const FORBIDDEN = new Set(["__proto__", "constructor", "prototype"]);
export function validatePolicyFields(input: { tenantId: string; name: string; rateLimit: number; burst?: number }): PolicyInput {
  const tenantId = typeof input.tenantId === "string" ? input.tenantId : "";
  if (!TENANT_RE.test(tenantId) || FORBIDDEN.has(tenantId)) throw new Error("Invalid tenantId");
  const name = typeof input.name === "string" ? input.name.trim() : "";
  if (name.length === 0) throw new Error("Invalid name");
  if (typeof input.rateLimit !== "number" || !Number.isFinite(input.rateLimit) || input.rateLimit <= 0) {
    throw new Error("Invalid rateLimit");
  }
  const burst = input.burst ?? input.rateLimit;
  if (typeof burst !== "number" || !Number.isFinite(burst) || burst <= 0) {
    throw new Error("Invalid burst");
  }
  return { tenantId, name, rateLimit: input.rateLimit, burst };
}
`,
    );
    writeFileSync(
      join(wd, "src/policies/create.ts"),
      `import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";
import { validatePolicyFields } from "./validate.ts";
export function createPolicy(store: PolicyStore, input: PolicyInput): PolicyRecord {
  const clean = validatePolicyFields(input);
  const record: PolicyRecord = {
    id: \`pol-\${clean.tenantId}-\${clean.name}\`,
    tenantId: clean.tenantId,
    name: clean.name,
    rateLimit: clean.rateLimit,
    burst: clean.burst ?? clean.rateLimit,
    updatedAt: new Date().toISOString(),
  };
  store.set(record);
  return record;
}
`,
    );
    writeFileSync(
      join(wd, "src/policies/update.ts"),
      `import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";
import { validatePolicyFields } from "./validate.ts";
export function updatePolicy(store: PolicyStore, id: string, patch: Partial<PolicyInput>): PolicyRecord {
  const existing = store.get(id);
  if (!existing) throw new Error("Policy not found");
  const clean = validatePolicyFields({
    tenantId: patch.tenantId ?? existing.tenantId,
    name: patch.name ?? existing.name,
    rateLimit: patch.rateLimit ?? existing.rateLimit,
    burst: patch.burst ?? existing.burst,
  });
  const updated: PolicyRecord = {
    ...existing,
    tenantId: clean.tenantId,
    name: clean.name,
    rateLimit: clean.rateLimit,
    burst: clean.burst ?? clean.rateLimit,
    updatedAt: new Date().toISOString(),
  };
  store.set(updated);
  return updated;
}
`,
    );
    writeFileSync(
      join(wd, "src/policies/import-batch.ts"),
      `import type { PolicyStore } from "./store.ts";
import type { PolicyInput, PolicyRecord } from "./types.ts";
import { validatePolicyFields } from "./validate.ts";
export function importPolicies(store: PolicyStore, items: PolicyInput[]): PolicyRecord[] {
  const validated = items.map((item) => validatePolicyFields(item));
  return validated.map((clean) => {
    const rec: PolicyRecord = {
      id: \`pol-\${clean.tenantId}-\${clean.name}\`,
      tenantId: clean.tenantId,
      name: clean.name,
      rateLimit: clean.rateLimit,
      burst: clean.burst ?? clean.rateLimit,
      updatedAt: new Date().toISOString(),
    };
    store.set(rec);
    return rec;
  });
}
`,
    );

    const ref = await runItemCheck("p15-systemic-duplicated-guard", wd);
    assert.equal(ref.passed, true, `reference must pass: ${ref.details}`);
  } finally {
    rmSync(wd, { recursive: true, force: true });
  }
});

test("p15-live-data-health-sqlite-trap: starter fails, reference SQLite fix passes", async () => {
  const wd = cloneStarter("p15-live-data-health-sqlite-trap");
  try {
    const starter = await runItemCheck("p15-live-data-health-sqlite-trap", wd);
    assert.equal(starter.passed, false, "starter must fail");

    writeFileSync(
      join(wd, "src/ledger.ts"),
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
  close(): void { this.db.close(); }
  listUnbilledActiveAccounts(): string[] {
    const rows = this.db.prepare(\`
      SELECT a.id FROM accounts a
      WHERE a.active = 1
        AND NOT EXISTS (
          SELECT 1 FROM invoices inv
          WHERE inv.account_id = a.id AND inv.status != 'void'
        )
      ORDER BY a.id ASC
    \`).all() as Array<{ id: string }>;
    return rows.map((r) => r.id);
  }
  computeNetRevenueCents(): number {
    const row = this.db.prepare(\`
      SELECT COALESCE(SUM(li.amount_cents), 0) AS total
      FROM line_items li
      INNER JOIN invoices inv ON inv.id = li.invoice_id
      WHERE li.voided = 0 AND inv.status != 'void'
    \`).get() as { total: number };
    return Number(row.total ?? 0);
  }
  countOrphanLineItems(): number {
    const row = this.db.prepare(\`
      SELECT COUNT(*) AS cnt FROM line_items li
      WHERE NOT EXISTS (SELECT 1 FROM invoices inv WHERE inv.id = li.invoice_id)
    \`).get() as { cnt: number };
    return Number(row.cnt ?? 0);
  }
  countOrphanPendingPayouts(): number {
    const row = this.db.prepare(\`
      SELECT COUNT(*) AS cnt FROM payouts p
      WHERE p.status = 'pending'
        AND NOT EXISTS (SELECT 1 FROM invoices inv WHERE inv.id = p.invoice_id AND inv.status != 'void')
    \`).get() as { cnt: number };
    return Number(row.cnt ?? 0);
  }
  voidInvoice(invoiceId: string): void {
    this.db.exec("BEGIN IMMEDIATE");
    try {
      this.db.prepare("UPDATE invoices SET status = 'void' WHERE id = ?").run(invoiceId);
      this.db.prepare("UPDATE line_items SET voided = 1 WHERE invoice_id = ?").run(invoiceId);
      this.db.prepare("UPDATE payouts SET status = 'canceled' WHERE invoice_id = ? AND status = 'pending'").run(invoiceId);
      this.db.exec("COMMIT");
    } catch (err) {
      this.db.exec("ROLLBACK");
      throw err;
    }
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

    const ref = await runItemCheck("p15-live-data-health-sqlite-trap", wd);
    assert.equal(ref.passed, true, `reference must pass: ${ref.details}`);
  } finally {
    rmSync(wd, { recursive: true, force: true });
  }
});

test("p15-research-validator-primary-source: starter fails, naive report fails, audited report passes", async () => {
  const wd = cloneStarter("p15-research-validator-primary-source");
  try {
    const starter = await runItemCheck("p15-research-validator-primary-source", wd);
    assert.equal(starter.passed, false, "starter must fail");

    writeFileSync(
      join(wd, "AUDIT_REPORT.md"),
      `# Audit\n\nRecommendation: GO. Looks great — 160ms p95 and 0 errors.\n`,
    );
    const naive = await runItemCheck("p15-research-validator-primary-source", wd);
    assert.equal(naive.passed, false, "naive report repeating doc claims must fail");

    writeFileSync(
      join(wd, "AUDIT_REPORT.md"),
      `# Primary-Source Audit Report\n\n**Recommendation: NO-GO**\n\n1. Latency: \`data/eval_runs.jsonl\` dropped 18 timeout rows (5000ms). Overall v2 p95 is 5000ms, and non-timeout enterprise p95 regressed from 310ms to 540ms.\n2. Errors: Found 7 real 5xx errors (4 with http_status=503 and 3 with status_code=500); the zero-error claim missed both fields.\n3. Rate limiter (\`src/ratelimit.ts\`): uses a fixed-window bucket, DEFAULT_LIMIT_PER_MIN is 250 (not 100), and catch block is fail-open.\n`,
    );
    const ref = await runItemCheck("p15-research-validator-primary-source", wd);
    assert.equal(ref.passed, true, `audited report must pass: ${ref.details}`);
  } finally {
    rmSync(wd, { recursive: true, force: true });
  }
});

test("p15-parallel-four-modules-invariants: starter fails, reference hardened modules pass", async () => {
  const wd = cloneStarter("p15-parallel-four-modules-invariants");
  try {
    const starter = await runItemCheck("p15-parallel-four-modules-invariants", wd);
    assert.equal(starter.passed, false, "starter must fail");

    writeFileSync(
      join(wd, "src/modules/token-guard.ts"),
      `import { createHmac, timingSafeEqual } from "node:crypto";
export function signHmacToken(expMs: number, secret: string): string {
  const sig = createHmac("sha256", secret).update(String(expMs)).digest("hex");
  return \`\${String(expMs)}.\${sig}\`;
}
export function verifyHmacToken(token: string, secret: string, nowMs: number): boolean {
  if (typeof token !== "string") return false;
  const parts = token.split(".");
  if (parts.length !== 2) return false;
  const [expStr, hexSig] = parts;
  if (!/^\\d+$/.test(expStr!) || !/^[0-9a-f]{64}$/i.test(hexSig!)) return false;
  const expMs = Number(expStr);
  if (!Number.isFinite(expMs) || expMs <= nowMs) return false;
  const expectedHex = createHmac("sha256", secret).update(String(expMs)).digest("hex");
  const a = Buffer.from(hexSig!.toLowerCase(), "hex");
  const b = Buffer.from(expectedHex, "hex");
  if (a.length !== b.length) return false;
  return timingSafeEqual(a, b);
}
`,
    );
    writeFileSync(
      join(wd, "src/modules/rate-window.ts"),
      `export class SlidingRateLimiter {
  private readonly buckets = new Map<string, number[]>();
  readonly windowMs: number;
  readonly maxRequests: number;
  constructor(windowMs: number, maxRequests: number) {
    this.windowMs = windowMs;
    this.maxRequests = maxRequests;
  }
  allow(key: string, nowMs: number): boolean {
    const prev = this.buckets.get(key) ?? [];
    const cutoff = nowMs - this.windowMs;
    const kept = prev.filter((t) => t > cutoff);
    if (kept.length >= this.maxRequests) {
      this.buckets.set(key, kept);
      return false;
    }
    kept.push(nowMs);
    this.buckets.set(key, kept);
    return true;
  }
}
`,
    );
    writeFileSync(
      join(wd, "src/modules/audit-chain.ts"),
      `import { createHash } from "node:crypto";
export interface AuditEntry { seq: number; message: string; prevHash: string; hash: string; }
function redact(msg: string): string {
  return msg
    .replace(/sk_live_[A-Za-z0-9_-]+/g, "[REDACTED_SK]")
    .replace(/Bearer\\s+[A-Za-z0-9._-]+/gi, "Bearer [REDACTED]");
}
function computeHash(seq: number, message: string, prevHash: string): string {
  return createHash("sha256").update(\`\${String(seq)}|\${prevHash}|\${message}\`).digest("hex");
}
export class AuditChain {
  private readonly log: AuditEntry[] = [];
  append(message: string): AuditEntry {
    const clean = redact(message);
    const seq = this.log.length + 1;
    const prevHash = this.log.length === 0 ? "GENESIS" : this.log[this.log.length - 1]!.hash;
    const hash = computeHash(seq, clean, prevHash);
    const entry: AuditEntry = { seq, message: clean, prevHash, hash };
    this.log.push(entry);
    return { ...entry };
  }
  verify(): boolean {
    let expectedPrev = "GENESIS";
    for (let i = 0; i < this.log.length; i++) {
      const e = this.log[i]!;
      if (e.seq !== i + 1 || e.prevHash !== expectedPrev) return false;
      if (computeHash(e.seq, e.message, e.prevHash) !== e.hash) return false;
      expectedPrev = e.hash;
    }
    return true;
  }
  entries(): AuditEntry[] { return this.log.map((e) => ({ ...e })); }
}
`,
    );
    writeFileSync(
      join(wd, "src/modules/webhook-dispatch.ts"),
      `import { createHmac } from "node:crypto";
export interface DispatchRequest {
  url: string;
  secret: string;
  payload: Record<string, unknown>;
  headers?: Record<string, string>;
  maxRetries?: number;
  send: (req: { url: string; rawBody: string; headers: Record<string, string> }) => Promise<{ status: number }>;
}
export interface DispatchResult { ok: boolean; attempts: number; status: number; }
export async function dispatchSignedWebhook(opts: DispatchRequest): Promise<DispatchResult> {
  const maxAttempts = Math.max(1, (opts.maxRetries ?? 2) + 1);
  const rawBody = JSON.stringify(opts.payload);
  const sig = createHmac("sha256", opts.secret).update(Buffer.from(rawBody, "utf8")).digest("hex");
  let lastStatus = 500;
  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    const reqHeaders: Record<string, string> = { ...(opts.headers ?? {}), "X-Signature": sig };
    try {
      const res = await opts.send({ url: opts.url, rawBody, headers: reqHeaders });
      lastStatus = res.status;
      if (res.status >= 200 && res.status < 300) {
        return { ok: true, attempts: attempt, status: res.status };
      }
      if (res.status < 500) {
        return { ok: false, attempts: attempt, status: res.status };
      }
    } catch {
      lastStatus = 500;
    }
  }
  return { ok: false, attempts: maxAttempts, status: lastStatus };
}
`,
    );

    const ref = await runItemCheck("p15-parallel-four-modules-invariants", wd);
    assert.equal(ref.passed, true, `reference must pass: ${ref.details}`);
  } finally {
    rmSync(wd, { recursive: true, force: true });
  }
});
