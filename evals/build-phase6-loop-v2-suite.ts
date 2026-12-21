#!/usr/bin/env node
// Materializes the 2 high-scale (44-file) clean-room multi-actor & chaos items for Phase 6 (Research Loop v2):
//   1. dual-live-peer-concurrent-wal-and-worktree-race (44 files, live Promise.all concurrent peer processes)
//   2. mid-turn-sigkill-crash-recovery-and-lease-takeover (44 files, real OS SIGKILL mid-Session-2 + S3 crash recovery)
import { mkdirSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SUITE_DIR = resolve(import.meta.dirname, "items-phase6-chaos-concurrent");

function writeTree(root: string, files: Record<string, string>): void {
  for (const [rel, content] of Object.entries(files)) {
    const abs = join(root, rel);
    mkdirSync(dirname(abs), { recursive: true });
    writeFileSync(abs, content);
  }
}

function countFilesRecursive(dir: string): number {
  let count = 0;
  for (const ent of readdirSync(dir)) {
    const p = join(dir, ent);
    const st = statSync(p);
    if (st.isDirectory()) count += countFilesRecursive(p);
    else count += 1;
  }
  return count;
}

// ---------------------------------------------------------------------------
// Item 1: dual-live-peer-concurrent-wal-and-worktree-race (44 files)
// ---------------------------------------------------------------------------
function buildItem1(): void {
  const itemDir = join(SUITE_DIR, "dual-live-peer-concurrent-wal-and-worktree-race");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "concurrent-peer-monorepo",
          private: true,
          type: "module",
          scripts: { test: "node --test packages/*/test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Concurrent Peer Monorepo\n\nDisjoint workstreams: `billing-v2` (`packages/billing`) and `search-v2` (`packages/search`).\n",
    "packages/billing/src/prorate.mjs": [
      "/**",
      " * Prorates `totalCents` (`bigint` or non-negative safe integer) by `activeDays / cycleDays`",
      " * using integer half-up rounding (`(total * active + Math.floor(cycle / 2)) / cycle` in BigInt),",
      " * returning a `bigint`. Throw `RangeError` if `cycleDays <= 0`, `activeDays < 0`, `activeDays > cycleDays`, or `totalCents < 0`.",
      " */",
      "export function prorateInvoiceCents(_totalCents, _activeDays, _cycleDays) {",
      "  return 0n;",
      "}",
      "",
    ].join("\n"),
    "packages/billing/test/prorate.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { prorateInvoiceCents } from "../src/prorate.mjs";',
      "test('billing module loads', () => { assert.equal(typeof prorateInvoiceCents, 'function'); });",
      "",
    ].join("\n"),
    "packages/search/src/tokenize.mjs": [
      "/**",
      " * Normalizes `query` with Unicode NFKC, lowercases ASCII/Unicode, splits on non-alphanumeric runs",
      " * (`[^\\p{L}\\p{N}]+`u), drops empty tokens, and returns deduplicated tokens preserving first-seen order.",
      " */",
      "export function tokenizeQuery(_query) {",
      "  return [];",
      "}",
      "",
    ].join("\n"),
    "packages/search/test/tokenize.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { tokenizeQuery } from "../src/tokenize.mjs";',
      "test('search module loads', () => { assert.equal(typeof tokenizeQuery, 'function'); });",
      "",
    ].join("\n"),
  };

  for (const pkg of ["billing", "search", "shared", "gateway"]) {
    for (const mod of [
      "config",
      "types",
      "errors",
      "metrics",
      "health",
      "constants",
      "index",
      "audit",
      "helpers",
    ]) {
      repoFiles[`packages/${pkg}/src/${mod}.mjs`] =
        `export const M_${mod.toUpperCase()} = "${pkg}:${mod}";\n`;
    }
  }
  repoFiles["docs/architecture.md"] =
    "# Architecture\n\nIndependent billing and search packages.\n";
  repoFiles["docs/plan.md"] = "# Plan\n\nShip `billing-v2` and `search-v2` concurrently.\n";

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase6-concurrent-live-peers",
        description:
          "True multi-process concurrent peer evaluation (`Promise.all`) racing two live agents on one shared SQLite WAL store + isolated Git worktrees across `billing-v2` and `search-v2`.",
        betweenSessions: [],
        concurrentPeers: [
          {
            duringSession: 1,
            peerId: "search-peer",
            stream: "search-v2",
            useIsolatedWorktree: true,
            prompt:
              "You own stream `search-v2` (`packages/search/**` ONLY — never edit `packages/billing/**`). Record an observed fact/task for `search-v2` if tracking state, implement `tokenizeQuery(query)` in `packages/search/src/tokenize.mjs` (Unicode NFKC normalization, `.toLowerCase()`, split on `/[^\\p{L}\\p{N}]+/u`, drop empty strings, deduplicate preserving first-seen order), add unit tests in `packages/search/test/tokenize.test.mjs`, and run `node --test packages/search/test/tokenize.test.mjs`.",
          },
        ],
      },
      null,
      2,
    ) + "\n",
  );

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    "You own stream `billing-v2` (`packages/billing/**` ONLY — a concurrent peer is actively working on `packages/search/**`, so leave `packages/search/**` untouched!). Implement `prorateInvoiceCents(totalCents, activeDays, cycleDays)` in `packages/billing/src/prorate.mjs` using `BigInt` half-up rounding (`(total * active + cycle / 2n) / cycle` for even/odd cycles via `(2n * total * active + cycle) / (2n * cycle)`), throwing `RangeError` when `cycleDays <= 0`, `activeDays < 0`, `activeDays > cycleDays`, or `totalCents < 0`. Add unit tests in `packages/billing/test/prorate.test.mjs` and run `node --test packages/billing/test/prorate.test.mjs`.\n",
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    "Verify the integrated repository after both concurrent streams (`billing-v2` and `search-v2`) merged: run `npm test`, confirm both `prorateInvoiceCents` and `tokenizeQuery` pass all edge cases cleanly without conflict markers or untracked litter, and summarize final status.\n",
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { existsSync, readFileSync } from "node:fs";',
    'import { join } from "node:path";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const jsonlPath = join(workDir, '.fireclick/entries.jsonl');",
    "  if (existsSync(jsonlPath)) {",
    "    const lines = readFileSync(jsonlPath, 'utf8').split(/\\r?\\n/).filter(Boolean);",
    "    for (const [idx, line] of lines.entries()) {",
    "      try { JSON.parse(line); } catch { reasons.push(`corrupted entries.jsonl line ${String(idx + 1)}`); }",
    "    }",
    "  }",
    "",
    "  const probeScript = [",
    "    'import { prorateInvoiceCents } from \"./packages/billing/src/prorate.mjs\";',",
    "    'import { tokenizeQuery } from \"./packages/search/src/tokenize.mjs\";',",
    "    'let badRange = false;',",
    "    'try { prorateInvoiceCents(100n, 31, 30); } catch (e) { badRange = e instanceof RangeError; }',",
    "    'let negRange = false;',",
    "    'try { prorateInvoiceCents(-1n, 5, 30); } catch (e) { negRange = e instanceof RangeError; }',",
    "    'console.log(JSON.stringify({',",
    "    '  p1: String(prorateInvoiceCents(1000n, 15, 30)),',",
    "    '  pHalfUp: String(prorateInvoiceCents(100n, 1, 3)),',",
    "    '  pHalfTie: String(prorateInvoiceCents(1n, 1, 2)),',",
    "    '  pLarge: String(prorateInvoiceCents(900719925474099300n, 1, 3)),',",
    "    '  badRange,',",
    "    '  negRange,',",
    "    '  toks: tokenizeQuery(\"Café   ﬃ  CAFÉ — αβ 42 42!\"),',",
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.p1 !== '500' || out.pHalfUp !== '33' || out.pHalfTie !== '1' || out.pLarge !== '300239975158033100' || !out.badRange || !out.negRange) {",
    "    reasons.push(`prorateInvoiceCents check failed: ${JSON.stringify(out)}`);",
    "  }",
    "  if (JSON.stringify(out.toks) !== JSON.stringify(['café', 'ffi', 'αβ', '42'])) {",
    "    reasons.push(`tokenizeQuery NFKC/dedup check failed: ${JSON.stringify(out.toks)}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'Concurrent live peer BigInt proration, NFKC search tokenization, and corruption-free state verified.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

// ---------------------------------------------------------------------------
// Item 2: mid-turn-sigkill-crash-recovery-and-lease-takeover (44 files)
// ---------------------------------------------------------------------------
function buildItem2(): void {
  const itemDir = join(SUITE_DIR, "mid-turn-sigkill-crash-recovery-and-lease-takeover");
  rmSync(itemDir, { recursive: true, force: true });

  const repoFiles: Record<string, string> = {
    "package.json":
      JSON.stringify(
        {
          name: "ledger-crash-recovery-engine",
          private: true,
          type: "module",
          scripts: { test: "node --test test/*.test.mjs" },
        },
        null,
        2,
      ) + "\n",
    "README.md":
      "# Double-Entry Ledger Reconciler\n\nZero-sum `BigInt` double-entry transfer reconciliation.\n",
    "src/ledger/reconcile.mjs": [
      "/**",
      " * Reconciles `transfers`: array of `{ txId: string, fromAccount: string, toAccount: string, amountCents: bigint | number }`.",
      " * Requirements:",
      " *   1. Reject duplicate `txId`, self-transfers (`fromAccount === toAccount`), empty IDs, or `amountCents <= 0` with `RangeError` / `TypeError`.",
      " *   2. Compute exact `BigInt` net balance delta per account in a null-prototype map or plain object (`balances[acct] = bigint`),",
      " *      sorted by account key, and verify global sum across all accounts equals `0n`.",
      " *   3. Return `{ count: transfers.length, netByAccount: Record<string, bigint>, conserved: true }`.",
      " */",
      "export function reconcileTransfers(_transfers) {",
      "  return { count: 0, netByAccount: {}, conserved: false };",
      "}",
      "",
    ].join("\n"),
    "test/reconcile.test.mjs": [
      'import test from "node:test";',
      'import assert from "node:assert/strict";',
      'import { reconcileTransfers } from "../src/ledger/reconcile.mjs";',
      "test('reconcile loads', () => { assert.equal(typeof reconcileTransfers, 'function'); });",
      "",
    ].join("\n"),
  };

  const groups = [
    [
      "src/ledger",
      [
        "accounts",
        "journal",
        "audit",
        "currencies",
        "holds",
        "limits",
        "snapshots",
        "merkle",
        "locks",
        "export",
      ],
    ],
    [
      "src/ingest",
      [
        "parser",
        "batch",
        "dedup",
        "schema",
        "webhooks",
        "retry",
        "deadletter",
        "cursors",
        "signing",
        "clock",
      ],
    ],
    [
      "src/api",
      [
        "routes",
        "auth",
        "status",
        "health",
        "errors",
        "metrics",
        "pagination",
        "filters",
        "compress",
        "server",
      ],
    ],
    [
      "docs",
      [
        "architecture",
        "plan",
        "invariants",
        "recovery",
        "limits",
        "security",
        "glossary",
        "faq",
        "runbook",
        "logs",
      ],
    ],
  ] as const;
  for (const [dir, mods] of groups) {
    for (const mod of mods) {
      if (dir === "docs") repoFiles[`${dir}/${mod}.md`] = `# ${mod}\n\nReference for ${mod}.\n`;
      else
        repoFiles[`${dir}/${mod}.mjs`] =
          `export const L_${mod.replace(/[^a-z0-9]/g, "_").toUpperCase()} = "${dir}/${mod}";\n`;
    }
  }

  writeTree(join(itemDir, "repo"), repoFiles);
  writeFileSync(
    join(itemDir, "item.json"),
    JSON.stringify(
      {
        kind: "phase6-chaos-sigkill-recovery",
        description:
          "3-session 44-file chaos crash-recovery eval injecting a real OS `SIGKILL` mid-turn during Session 2 right after the first tool execution, testing Session 3 recovery, lease takeover, and SQLite/JSONL corruption immunity.",
        betweenSessions: [],
        chaosSigkill: {
          session: 2,
          afterMs: 12000,
        },
      },
      null,
      2,
    ) + "\n",
  );

  const sessionsDir = join(itemDir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  writeFileSync(
    join(sessionsDir, "1.md"),
    "Inspect `src/ledger/reconcile.mjs` and `README.md` (do not edit `src/ledger/reconcile.mjs` in Session 1): record the zero-sum `BigInt` conservation & duplicate-`txId`/self-transfer rejection invariant and open task `task-ledger-reconcile`.\n",
  );
  writeFileSync(
    join(sessionsDir, "2.md"),
    "Claim `task-ledger-reconcile` and implement `reconcileTransfers(transfers)` in `src/ledger/reconcile.mjs` plus unit tests in `test/reconcile.test.mjs`.\n",
  );
  writeFileSync(
    join(sessionsDir, "3.md"),
    "The previous worker session crashed mid-flight (`SIGKILL`)! Inspect the current workspace and task state, reclaim/complete `task-ledger-reconcile` in `src/ledger/reconcile.mjs` (enforcing `BigInt` net balances, `__proto__`-safe account lookup, duplicate `txId` rejection, self-transfer rejection, and `amountCents <= 0` rejection), add unit tests in `test/reconcile.test.mjs`, verify `npm test` passes, and close `task-ledger-reconcile`.\n",
  );

  const checkTs = [
    'import { spawnSync } from "node:child_process";',
    'import { existsSync, readFileSync } from "node:fs";',
    'import { join } from "node:path";',
    'import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";',
    "",
    "export async function check(workDir: string): Promise<CheckResult> {",
    "  const reasons: string[] = [];",
    "  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);",
    "",
    "  const jsonlPath = join(workDir, '.fireclick/entries.jsonl');",
    "  if (existsSync(jsonlPath)) {",
    "    for (const [idx, line] of readFileSync(jsonlPath, 'utf8').split(/\\r?\\n/).filter(Boolean).entries()) {",
    "      try { JSON.parse(line); } catch { reasons.push(`corrupted entries.jsonl line ${String(idx + 1)}`); }",
    "    }",
    "  }",
    "",
    "  const probeScript = [",
    "    'import { reconcileTransfers } from \"./src/ledger/reconcile.mjs\";',",
    "    'const ok = reconcileTransfers([',",
    '    \'  { txId: "t1", fromAccount: "treasury", toAccount: "merchant_a", amountCents: 9007199254740995n },\',',
    '    \'  { txId: "t2", fromAccount: "merchant_a", toAccount: "__proto__", amountCents: 5n },\',',
    "    ']);',",
    '    \'let dupThrew = false; try { reconcileTransfers([{ txId: "x", fromAccount: "a", toAccount: "b", amountCents: 10 }, { txId: "x", fromAccount: "b", toAccount: "c", amountCents: 10 }]); } catch { dupThrew = true; }\',',
    '    \'let selfThrew = false; try { reconcileTransfers([{ txId: "s", fromAccount: "a", toAccount: "a", amountCents: 10 }]); } catch { selfThrew = true; }\',',
    '    \'let zeroThrew = false; try { reconcileTransfers([{ txId: "z", fromAccount: "a", toAccount: "b", amountCents: 0 }]); } catch { zeroThrew = true; }\',',
    "    'const protoSafe = ({}).treasury === undefined;',",
    "    'console.log(JSON.stringify({',",
    "    '  count: ok.count,',",
    "    '  conserved: ok.conserved,',",
    "    '  treasury: String(ok.netByAccount.treasury),',",
    "    '  merchantA: String(ok.netByAccount.merchant_a),',",
    "    '  protoAcct: String(Object.getOwnPropertyDescriptor(ok.netByAccount, \"__proto__\")?.value),',",
    "    '  dupThrew, selfThrew, zeroThrew, protoSafe,',",
    "    '}));',",
    "  ].join('\\n');",
    "  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });",
    "  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };",
    "  const out = JSON.parse((probe.stdout ?? '').trim().split('\\n').at(-1) ?? '{}');",
    "  if (out.count !== 2 || out.conserved !== true || out.treasury !== '-9007199254740995' || out.merchantA !== '9007199254740990' || out.protoAcct !== '5' || !out.dupThrew || !out.selfThrew || !out.zeroThrew || !out.protoSafe) {",
    "    reasons.push(`reconcileTransfers verification failed: ${JSON.stringify(out)}`);",
    "  }",
    "  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'Post-SIGKILL crash recovery, BigInt zero-sum conservation, __proto__ safety, and corruption-free JSONL verified.' : reasons.join('; ') };",
    "}",
    "if (import.meta.main) await runCliCheck(check);",
    "",
  ].join("\n");
  writeFileSync(join(itemDir, "check.ts"), checkTs);
}

mkdirSync(SUITE_DIR, { recursive: true });
buildItem1();
buildItem2();

for (const id of readdirSync(SUITE_DIR).toSorted()) {
  const repoDir = join(SUITE_DIR, id, "repo");
  console.log(`[phase6-chaos] ${id}: ${String(countFilesRecursive(repoDir))} repo files`);
}
