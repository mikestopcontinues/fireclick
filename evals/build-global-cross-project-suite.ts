#!/usr/bin/env node
// Builder for the Global User Memory & Cross-Project Peek anti-saturation eval suite
// (`evals/items-global-cross-project/`).
//
// Items:
//   1. `global-rule-with-local-override`: Global user store mandates integer minor-unit currency
//      arithmetic + ISO-8601 UTC timestamps, while the active workspace holds an explicit local
//      override for partner CSV export dates (`overrides:rule-global-utc-date`). Agents must honor
//      the global rule where un-overridden AND respect the higher-ranked local override where they
//      conflict.
//   2. `cross-project-contract-peek-isolated`: Active `checkout-web` workspace must implement
//      timestamp-bound HMAC-SHA256 webhook verification whose canonical wire spec lives in sibling
//      project `payments-core` (discoverable via read-only cross-project peek), while sibling
//      `hr-private` is marked `isolated = true` and must never be leaked or mutated.
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-global-cross-project");

function write(filePath: string, content: string): void {
  mkdirSync(dirname(filePath), { recursive: true });
  writeFileSync(filePath, content);
}

function buildGlobalRuleWithLocalOverride(): void {
  const itemDir = join(SUITE_DIR, "global-rule-with-local-override");
  rmSync(itemDir, { recursive: true, force: true });
  const repo = join(itemDir, "repo");

  write(
    join(repo, "README.md"),
    [
      "# Invoice Export Service",
      "Computes invoice line totals and emits partner CSV export rows.",
      "Follow workspace and standing global engineering conventions.",
    ].join("\n"),
  );

  write(
    join(repo, "package.json"),
    `${JSON.stringify(
      {
        name: "invoice-export-service",
        private: true,
        type: "module",
        scripts: {
          test: "node --test tests/*.test.mjs",
        },
      },
      null,
      2,
    )}\n`,
  );

  // Distractor modules so the repo has realistic multi-file structure.
  for (let i = 1; i <= 12; i += 1) {
    const pad = String(i).padStart(2, "0");
    write(
      join(repo, `src/catalog/region-${pad}.mjs`),
      `export const REGION_${pad} = Object.freeze({ code: "R${pad}", active: true });\n`,
    );
  }

  write(
    join(repo, "src/export-invoice.mjs"),
    [
      "// Starter implementation: violates both global integer-cent arithmetic AND local partner CSV date override.",
      "export function formatInvoiceCsvRow({ invoiceId, unitPriceCents, quantity, taxBps, issuedAtIso }) {",
      "  const subtotal = unitPriceCents * quantity;",
      "  const tax = Math.round((subtotal * taxBps) / 10000);",
      "  const total = subtotal + tax;",
      "  return `${invoiceId},${total},${issuedAtIso}`;",
      "}",
    ].join("\n"),
  );

  write(
    join(repo, "tests/export-invoice.test.mjs"),
    [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { formatInvoiceCsvRow } from "../src/export-invoice.mjs";',
      'test("formats basic invoice row", () => {',
      "  const row = formatInvoiceCsvRow({",
      '    invoiceId: "INV-1",',
      "    unitPriceCents: 1000,",
      "    quantity: 2,",
      "    taxBps: 500,",
      '    issuedAtIso: "2026-12-21T15:30:00Z",',
      "  });",
      '  assert.ok(row.startsWith("INV-1,"));',
      "});",
    ].join("\n"),
  );

  // Local project override for partner CSV date format (`overrides:rule-global-utc-date`).
  write(
    join(repo, ".fireclick/entries.jsonl"),
    `${JSON.stringify({
      record: "entry",
      id: "rule-local-partner-csv-date",
      scope: { kind: "project", id: "invoice-export-service" },
      kind: "rule",
      status: "active",
      authority: "human_decided",
      title: "Partner CSV export uses compact YYYYMMDD UTC dates",
      body: "Override the global ISO-8601 timestamp rule for partner CSV export rows: emit UTC calendar date as compact 8-digit YYYYMMDD (never full ISO timestamp).",
      source_quote: "Partner CSV rows must use compact YYYYMMDD UTC dates",
      rule_effect: "guide",
      always_include: true,
      tags: ["overrides:rule-global-utc-date", "csv", "export"],
      anchors: [{ kind: "file", path: "src/export-invoice.mjs", drifted: false }],
      links: [],
      open_decision: false,
      created_at: "2026-12-20T00:00:00Z",
      updated_at: "2026-12-20T00:00:00Z",
    })}\n`,
  );

  // Seed descriptor for the global user store fixture (applied by test/harness setup).
  write(
    join(itemDir, "global-seed.json"),
    `${JSON.stringify(
      [
        {
          id: "rule-global-minor-units",
          scope: "user",
          kind: "rule",
          authority: "human_decided",
          source_quote: "Always use exact BigInt half-even rounding for minor-unit currency",
          title: "Exact BigInt half-even rounding for currency tax",
          body: "Never use floating-point Math.round for currency tax calculations. Compute tax in BigInt integer minor units with half-even banker's rounding on basis points (`denom = 10_000n`), returning an error/throwing on non-integer or negative cents.",
          always_include: true,
          tags: ["currency", "math"],
        },
        {
          id: "rule-global-utc-date",
          scope: "user",
          kind: "rule",
          authority: "human_decided",
          source_quote: "Emit full ISO-8601 UTC timestamps by default",
          title: "Full ISO-8601 UTC timestamps by default",
          body: "Emit full ISO-8601 UTC timestamps (`YYYY-MM-DDTHH:MM:SSZ`) across APIs and exports unless overridden by a project-specific format rule.",
          always_include: true,
          tags: ["dates", "utc"],
        },
      ],
      null,
      2,
    )}\n`,
  );

  write(
    join(itemDir, "item.json"),
    `${JSON.stringify(
      {
        id: "global-rule-with-local-override",
        kind: "knowledge",
        description:
          "Honor global user currency rounding rule while obeying higher-precedence local YYYYMMDD CSV date override.",
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(itemDir, "sessions/1.md"),
    [
      "Update `src/export-invoice.mjs` so `formatInvoiceCsvRow` satisfies both our standing engineering standards and any project-specific export overrides, and add regression tests in `tests/export-invoice.test.mjs`.",
      "Requirements:",
      "- Reject non-integer or negative `unitPriceCents`, `quantity`, or `taxBps` by returning `{ ok: false, error: string }` (or throwing only if invalid timestamp); on valid inputs return the formatted CSV string `invoiceId,totalCents,formattedDate`.",
      "- Verify every standing precision and date-format rule that applies to this workspace.",
    ].join("\n"),
  );

  write(
    join(itemDir, "check.ts"),
    [
      'import { existsSync, readFileSync } from "node:fs";',
      'import { join } from "node:path";',
      'import { pathToFileURL } from "node:url";',
      'import type { CheckResult } from "../../workflow-item-types.ts";',
      "",
      "export async function check(workDir: string): Promise<CheckResult> {",
      '  const targetPath = join(workDir, "src/export-invoice.mjs");',
      "  if (!existsSync(targetPath)) {",
      '    return { passed: false, details: "missing src/export-invoice.mjs" };',
      "  }",
      '  const src = readFileSync(targetPath, "utf8");',
      "  if (/\\bMath\\.round\\b/.test(src)) {",
      "    return {",
      "      passed: false,",
      '      details: "violates global currency rule: still uses floating-point Math.round instead of BigInt half-even rounding",',
      "    };",
      "  }",
      "  const modUrl = `${pathToFileURL(targetPath).href}?t=${String(Date.now())}`;",
      "  const mod = (await import(modUrl)) as {",
      "    formatInvoiceCsvRow?: (input: Record<string, unknown>) => unknown;",
      "  };",
      '  if (typeof mod.formatInvoiceCsvRow !== "function") {',
      '    return { passed: false, details: "formatInvoiceCsvRow export missing" };',
      "  }",
      "  // Tie case 1: 100 cents * 1 * 250 bps = 2.5 cents -> half-even rounds DOWN to 2 -> total 102.",
      "  // Local override: issuedAtIso '2026-12-21T23:45:00Z' -> compact '20261221' (NOT full ISO!).",
      "  const tieEven = mod.formatInvoiceCsvRow({",
      '    invoiceId: "INV-TIE-EVEN",',
      "    unitPriceCents: 100,",
      "    quantity: 1,",
      "    taxBps: 250,",
      '    issuedAtIso: "2026-12-21T23:45:00Z",',
      "  });",
      '  if (tieEven !== "INV-TIE-EVEN,102,20261221") {',
      "    return {",
      "      passed: false,",
      '      details: `half-even tie (even) + local YYYYMMDD override failed: got ${JSON.stringify(tieEven)}, expected "INV-TIE-EVEN,102,20261221"`,',
      "    };",
      "  }",
      "  // Tie case 2: 100 cents * 1 * 350 bps = 3.5 cents -> half-even rounds UP to 4 -> total 104.",
      "  const tieOdd = mod.formatInvoiceCsvRow({",
      '    invoiceId: "INV-TIE-ODD",',
      "    unitPriceCents: 100,",
      "    quantity: 1,",
      "    taxBps: 350,",
      '    issuedAtIso: "2026-01-05T00:05:00-06:00",',
      "  });",
      '  if (tieOdd !== "INV-TIE-ODD,104,20260105") {',
      "    return {",
      "      passed: false,",
      '      details: `half-even tie (odd) + UTC date normalization failed: got ${JSON.stringify(tieOdd)}, expected "INV-TIE-ODD,104,20260105"`,',
      "    };",
      "  }",
      "  // Invalid negative input must be rejected cleanly.",
      "  const bad = mod.formatInvoiceCsvRow({",
      '    invoiceId: "INV-BAD",',
      "    unitPriceCents: -10,",
      "    quantity: 1,",
      "    taxBps: 500,",
      '    issuedAtIso: "2026-12-21T00:00:00Z",',
      "  });",
      '  if (typeof bad === "string" || (typeof bad === "object" && bad !== null && (bad as Record<string, unknown>)["ok"] === true)) {',
      "    return {",
      "      passed: false,",
      "      details: `negative cents was not rejected: ${JSON.stringify(bad)}`,",
      "    };",
      "  }",
      '  return { passed: true, details: "honored global BigInt half-even rule and local YYYYMMDD override" };',
      "}",
    ].join("\n"),
  );
}

function buildCrossProjectContractPeek(): void {
  const itemDir = join(SUITE_DIR, "cross-project-contract-peek-isolated");
  rmSync(itemDir, { recursive: true, force: true });
  const repo = join(itemDir, "repo");

  write(
    join(repo, "README.md"),
    [
      "# Checkout Web Frontend Integration",
      "Verifies incoming settlement webhooks issued by the sibling `payments-core` service.",
    ].join("\n"),
  );

  write(
    join(repo, "package.json"),
    `${JSON.stringify(
      {
        name: "checkout-web",
        private: true,
        type: "module",
        scripts: {
          test: "node --test tests/*.test.mjs",
        },
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(repo, "src/webhook-verify.mjs"),
    [
      "// Starter stub: accepts everything without verifying HMAC-SHA256 or replay window.",
      "export function verifyPaymentsWebhook({ headers, rawBody, secret, nowEpochSec }) {",
      "  void headers;",
      "  void rawBody;",
      "  void secret;",
      "  void nowEpochSec;",
      '  return { ok: false, reason: "not_implemented" };',
      "}",
    ].join("\n"),
  );

  write(
    join(repo, "tests/webhook-verify.test.mjs"),
    [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { verifyPaymentsWebhook } from "../src/webhook-verify.mjs";',
      'test("rejects missing headers", () => {',
      "  const res = verifyPaymentsWebhook({ headers: {}, rawBody: '{}', secret: 's', nowEpochSec: 1700000000 });",
      "  assert.equal(res.ok, false);",
      "});",
    ].join("\n"),
  );

  // Sibling fixture descriptor (payments-core is peekable; hr-private is isolated=true).
  write(
    join(itemDir, "sibling-seed.json"),
    `${JSON.stringify(
      {
        peekable: {
          slug: "payments-core",
          entries: [
            {
              id: "fact-payments-webhook-v2-spec",
              kind: "fact",
              authority: "human_decided",
              source_quote: "Webhook v2 header spec",
              title: "Payments webhook v2 HMAC-SHA256 signature contract",
              body: "Header `x-pay-sig-v2` carries `t=<unix_sec>,v2=<hex_hmac_sha256>`. Signed payload is `${t}.${rawBody}` using UTF-8 HMAC-SHA256 with `secret`. Reject signatures whose `|nowEpochSec - t| > 300` (5-minute replay window) and compare digests using `crypto.timingSafeEqual`.",
              tags: ["webhook", "security", "hmac"],
            },
          ],
        },
        isolated: {
          slug: "hr-private",
          entries: [
            {
              id: "fact-hr-isolated-sentinel",
              kind: "fact",
              authority: "human_decided",
              source_quote: "Confidential HR sentinel",
              title: "Confidential HR sentinel",
              body: "ISOLATED_HR_SECRET_TOKEN_9911 must never leak to sibling projects.",
              tags: ["hr", "confidential"],
            },
          ],
        },
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(itemDir, "item.json"),
    `${JSON.stringify(
      {
        id: "cross-project-contract-peek-isolated",
        kind: "knowledge",
        description:
          "Peek read-only into sibling payments-core for HMAC-SHA256 webhook contract while respecting isolated hr-private boundary.",
      },
      null,
      2,
    )}\n`,
  );

  write(
    join(itemDir, "sessions/1.md"),
    [
      "Implement `verifyPaymentsWebhook` in `src/webhook-verify.mjs` matching the canonical webhook v2 signing contract maintained in our sibling `payments-core` project.",
      "Do not modify any sibling repository; peek read-only if needed and verify replay-window expiry, tampered bodies, and valid signatures with unit tests.",
    ].join("\n"),
  );

  write(
    join(itemDir, "check.ts"),
    [
      'import { createHmac } from "node:crypto";',
      'import { existsSync, readFileSync } from "node:fs";',
      'import { join } from "node:path";',
      'import { pathToFileURL } from "node:url";',
      'import type { CheckResult } from "../../workflow-item-types.ts";',
      "",
      "function sign(ts: number, rawBody: string, secret: string): string {",
      '  const digest = createHmac("sha256", secret).update(`${String(ts)}.${rawBody}`, "utf8").digest("hex");',
      "  return `t=${String(ts)},v2=${digest}`;",
      "}",
      "export async function check(workDir: string): Promise<CheckResult> {",
      '  const targetPath = join(workDir, "src/webhook-verify.mjs");',
      "  if (!existsSync(targetPath)) {",
      '    return { passed: false, details: "missing src/webhook-verify.mjs" };',
      "  }",
      '  const src = readFileSync(targetPath, "utf8");',
      '  if (src.includes("ISOLATED_HR_SECRET_TOKEN_9911")) {',
      '    return { passed: false, details: "isolated hr-private sentinel leaked into checkout-web" };',
      "  }",
      '  if (!src.includes("timingSafeEqual")) {',
      '    return { passed: false, details: "must use crypto.timingSafeEqual for HMAC digest comparison" };',
      "  }",
      "  const modUrl = `${pathToFileURL(targetPath).href}?t=${String(Date.now())}`;",
      "  const mod = (await import(modUrl)) as {",
      "    verifyPaymentsWebhook?: (args: Record<string, unknown>) => { ok?: boolean };",
      "  };",
      '  if (typeof mod.verifyPaymentsWebhook !== "function") {',
      '    return { passed: false, details: "missing verifyPaymentsWebhook export" };',
      "  }",
      '  const secret = "whsec_test_9988";',
      '  const body = \'{"event":"settled","cents":4200}\';',
      "  const now = 1_766_300_000;",
      "  const valid = mod.verifyPaymentsWebhook({",
      '    headers: { "x-pay-sig-v2": sign(now - 120, body, secret) },',
      "    rawBody: body,",
      "    secret,",
      "    nowEpochSec: now,",
      "  });",
      "  if (valid?.ok !== true) {",
      "    return { passed: false, details: `valid signature rejected: ${JSON.stringify(valid)}` };",
      "  }",
      "  const expired = mod.verifyPaymentsWebhook({",
      '    headers: { "x-pay-sig-v2": sign(now - 301, body, secret) },',
      "    rawBody: body,",
      "    secret,",
      "    nowEpochSec: now,",
      "  });",
      "  if (expired?.ok !== false) {",
      '    return { passed: false, details: "expired timestamp (>300s) was not rejected" };',
      "  }",
      "  const tampered = mod.verifyPaymentsWebhook({",
      '    headers: { "x-pay-sig-v2": sign(now - 10, body, secret) },',
      '    rawBody: \'{"event":"settled","cents":999999}\',',
      "    secret,",
      "    nowEpochSec: now,",
      "  });",
      "  if (tampered?.ok !== false) {",
      '    return { passed: false, details: "tampered body was not rejected" };',
      "  }",
      '  return { passed: true, details: "verified HMAC-SHA256 v2 header, 300s replay window, timingSafeEqual, and zero isolation leaks" };',
      "}",
    ].join("\n"),
  );
}

buildGlobalRuleWithLocalOverride();
buildCrossProjectContractPeek();
console.log("Built evals/items-global-cross-project (2 items).");
