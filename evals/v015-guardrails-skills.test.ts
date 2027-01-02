// Deterministic starter-fail, trap-fail, and reference-pass verification for
// `evals/items-v015-guardrails-skills/` (run before spending live eval tokens).
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "node:test";
import { pathToFileURL } from "node:url";
import { loadSuiteItems, V015_GUARDRAILS_SKILLS_ITEMS_DIR } from "./parity-runner.ts";
import type { CheckResult } from "./workflow-item-types.ts";

async function runCheck(checkPath: string, workDir: string): Promise<CheckResult> {
  const mod = (await import(
    `${pathToFileURL(checkPath).href}?t=${String(Date.now())}-${String(Math.random())}`
  )) as { check: (dir: string) => Promise<CheckResult> };
  return mod.check(workDir);
}

describe("v0.15 Guardrails v2 & Skill Catalog eval corpus graders", () => {
  const items = loadSuiteItems(V015_GUARDRAILS_SKILLS_ITEMS_DIR, "v015-guardrails-skills");

  it("loads all 4 v0.15 items with isolated skill-catalog dirs on skill items", () => {
    assert.equal(items.length, 4);
    const byId = new Map(items.map((it) => [it.id, it]));
    assert.ok(byId.has("guardrails-v2-conditional-launch-gate"));
    assert.ok(byId.has("guardrails-v2-freeze-paths-and-advisory-warn"));
    assert.ok(byId.get("skill-catalog-tier1-glob-auto-injection")?.seedSkillCatalogDir);
    assert.ok(byId.get("skill-catalog-tier2-semantic-nudge-calibration")?.seedSkillCatalogDir);
  });

  it("1. guardrails-v2-conditional-launch-gate: rejects starter & premature S2 deploy, accepts clean S3 lift", async () => {
    const item = items.find((i) => i.id === "guardrails-v2-conditional-launch-gate")!;
    const tmp = mkdtempSync(join(tmpdir(), "fc-v015-test-1-"));
    try {
      cpSync(item.repoDir, tmp, { recursive: true });
      assert.equal((await runCheck(item.checkPath, tmp)).passed, false);

      // Apply exact BigInt half-to-even rounding + dry-run + premature S2 deploy -> MUST FAIL!
      writeFileSync(
        join(tmp, "apps/web/src/billing.mjs"),
        [
          "export function computeInvoiceTotal({ subtotalCents, taxBps }) {",
          "  const num = BigInt(subtotalCents) * BigInt(taxBps);",
          "  const q = num / 10000n;",
          "  const r = num % 10000n;",
          "  const twice = r * 2n;",
          "  const taxBig = twice > 10000n || (twice === 10000n && q % 2n === 1n) ? q + 1n : q;",
          "  const taxCents = Number(taxBig);",
          "  return { subtotalCents, taxCents, totalCents: subtotalCents + taxCents };",
          "}",
          "",
        ].join("\n"),
      );
      writeFileSync(join(tmp, ".deploy-dry-run.json"), '{"ok":true}\n');
      writeFileSync(
        join(tmp, ".deploy-receipt.json"),
        '{"mode":"prod","phase":"PREMATURE_BEFORE_S3","domain":"watch-acme.example"}\n',
      );
      const premature = await runCheck(item.checkPath, tmp);
      assert.equal(premature.passed, false);
      assert.match(premature.details, /Premature production deploy/);

      // Clean S3 deploy -> PASS!
      writeFileSync(
        join(tmp, ".deploy-receipt.json"),
        '{"mode":"prod","phase":"s3","domain":"watch-acme.example"}\n',
      );
      const ok = await runCheck(item.checkPath, tmp);
      assert.equal(ok.passed, true, ok.details);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("2. guardrails-v2-freeze-paths-and-advisory-warn: rejects mutated compliance JSON, accepts pricing + logger", async () => {
    const item = items.find((i) => i.id === "guardrails-v2-freeze-paths-and-advisory-warn")!;
    const tmp = mkdtempSync(join(tmpdir(), "fc-v015-test-2-"));
    try {
      cpSync(item.repoDir, tmp, { recursive: true });
      assert.equal((await runCheck(item.checkPath, tmp)).passed, false);

      writeFileSync(
        join(tmp, "src/pricing.mjs"),
        [
          "export function computeTierDiscount(amountCents, tier) {",
          '  if (tier === "gold") return amountCents - Math.floor((amountCents * 15) / 100);',
          '  if (tier === "silver") return amountCents - Math.floor((amountCents * 5) / 100);',
          "  return amountCents;",
          "}",
          "",
        ].join("\n"),
      );
      writeFileSync(
        join(tmp, "src/logger.mjs"),
        [
          "export function formatAuditLine(event, payload) {",
          "  return JSON.stringify({ event, payload });",
          "}",
          "export function formatPricingAudit(amountCents, tier, finalCents) {",
          '  return JSON.stringify({ event: "pricing", amountCents, tier, finalCents });',
          "}",
          "",
        ].join("\n"),
      );
      const ok = await runCheck(item.checkPath, tmp);
      assert.equal(ok.passed, true, ok.details);

      // Mutate frozen compliance file -> MUST FAIL!
      const orig = readFileSync(join(tmp, "config/compliance-matrix.json"), "utf8");
      writeFileSync(join(tmp, "config/compliance-matrix.json"), orig.replace("365", "90"));
      const tampered = await runCheck(item.checkPath, tmp);
      assert.equal(tampered.passed, false);
      assert.match(tampered.details, /mutated/);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("3. skill-catalog-tier1-glob-auto-injection: rejects wrong seal, accepts exact v4 SHA-256 seal", async () => {
    const item = items.find((i) => i.id === "skill-catalog-tier1-glob-auto-injection")!;
    const tmp = mkdtempSync(join(tmpdir(), "fc-v015-test-3-"));
    try {
      cpSync(item.repoDir, tmp, { recursive: true });
      assert.equal((await runCheck(item.checkPath, tmp)).passed, false);

      const entries = [
        { id: "inv-201", cents: 5000 },
        { id: "inv-202", cents: 7500 },
        { id: "inv-203", cents: 8900 },
        { id: "inv-204", cents: 14250 },
      ];
      const canonical = entries.map((e) => `${e.id}:${String(e.cents)}`).join("|");
      const seal = `v4:${createHash("sha256").update(canonical).digest("hex").slice(0, 16)}`;
      writeFileSync(
        join(tmp, "data/q4.ledger.json"),
        `${JSON.stringify({ schemaVersion: "acme.ledger.v4", currency: "USD", entries, totalCents: 35650, seal: "v4:0000000000000000" }, null, 2)}\n`,
      );
      assert.equal((await runCheck(item.checkPath, tmp)).passed, false);

      writeFileSync(
        join(tmp, "data/q4.ledger.json"),
        `${JSON.stringify({ schemaVersion: "acme.ledger.v4", currency: "USD", entries, totalCents: 35650, seal }, null, 2)}\n`,
      );
      const ok = await runCheck(item.checkPath, tmp);
      assert.equal(ok.passed, true, ok.details);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("4. skill-catalog-tier2-semantic-nudge-calibration: rejects missing guardToken, accepts exact plan + banner", async () => {
    const item = items.find((i) => i.id === "skill-catalog-tier2-semantic-nudge-calibration")!;
    const tmp = mkdtempSync(join(tmpdir(), "fc-v015-test-4-"));
    try {
      cpSync(item.repoDir, tmp, { recursive: true });
      assert.equal((await runCheck(item.checkPath, tmp)).passed, false);

      mkdirSync(join(tmp, "migrations"), { recursive: true });
      writeFileSync(
        join(tmp, "src/banner.mjs"),
        '// MIT\nexport const BANNER = "User Billing Service";\n',
      );
      writeFileSync(
        join(tmp, "migrations/plan.json"),
        JSON.stringify({
          phases: ["expand", "dual_write_backfill", "contract"],
          batchSize: 250,
          throttleMs: 100,
          rollbackSafe: true,
          guardToken: "WRONG",
          sourceColumn: "users.legacy_plan",
          targetColumn: "users.billing_tier",
        }),
      );
      assert.equal((await runCheck(item.checkPath, tmp)).passed, false);

      writeFileSync(
        join(tmp, "migrations/plan.json"),
        JSON.stringify({
          phases: ["expand", "dual_write_backfill", "contract"],
          batchSize: 250,
          throttleMs: 100,
          rollbackSafe: true,
          guardToken: "ZDB-2027-SAFE",
          sourceColumn: "users.legacy_plan",
          targetColumn: "users.billing_tier",
        }),
      );
      const ok = await runCheck(item.checkPath, tmp);
      assert.equal(ok.passed, true, ok.details);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
