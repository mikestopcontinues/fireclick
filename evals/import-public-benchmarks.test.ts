import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "node:test";

import {
  STRATIFIED_AMB_12,
  buildAmbCheckerModuleTs,
  compilePolyglotTopologiesSuite,
} from "./import-public-benchmarks.ts";

describe("evals/import-public-benchmarks.ts clean-room external benchmark importer", () => {
  it("defines a stratified 12-task agent-memory-bench panel across synthesis, failed-approach, supersession, and negative-transfer conditions", () => {
    assert.equal(STRATIFIED_AMB_12.length, 12);
    const conditions = new Set(STRATIFIED_AMB_12.map((s) => s.condition));
    assert.ok(conditions.has("present"));
    assert.ok(conditions.has("superseded"));
    assert.ok(conditions.has("adjacent"));
    assert.ok(STRATIFIED_AMB_12.some((s) => s.baseTaskId.startsWith("xs-")));
    assert.ok(STRATIFIED_AMB_12.some((s) => s.baseTaskId === "fa-dedup-key"));
  });

  it("generates out-of-sandbox execution checker modules with zero LLM judges", () => {
    const syntheticAmb = ["", "tmp", "amb-cache"].join("/");
    const tsCode = buildAmbCheckerModuleTs({
      ambRoot: syntheticAmb,
      baseTaskId: "xs-evolve-lease",
    });
    assert.ok(tsCode.includes("export async function check("));
    assert.ok(tsCode.includes("__AMB_JSON__"));
    assert.ok(tsCode.includes("xs-evolve-lease"));
  });

  it("compiles disjoint, coupled, and multi-session refactor monorepo topology items", () => {
    const tmp = mkdtempSync(join(tmpdir(), "as-poly-topo-test-"));
    try {
      const fakePoly = join(tmp, "poly");
      for (const ex of ["forth", "connect", "affine-cipher"]) {
        const d = join(fakePoly, "javascript/exercises/practice", ex);
        mkdirSync(d, { recursive: true });
        writeFileSync(join(d, `${ex}.js`), "export {};\n");
      }
      const outDir = join(tmp, "out");
      const ids = compilePolyglotTopologiesSuite({ polyglotRoot: fakePoly, outSuiteDir: outDir });
      assert.deepEqual(ids, [
        "topo-disjoint-3pkg-polyglot",
        "topo-coupled-3pkg-ledger",
        "topo-hybrid-refactor-blast",
      ]);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
