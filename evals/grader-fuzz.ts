// Four-Fixture Metamorphic Grader Fuzzing & Static Grader Hygiene Auditor.
// Prevents grader bugs (e.g. inline backtick spans in harness-injected AGENTS.md/CLAUDE.md/MEMORY.md,
// linked .worktrees/ artifacts, formatting rigidity, or trivial hardcoded-return cheats) from wasting
// live LLM evaluation tokens.
import { spawnSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { importFresh, type CheckContext, type CheckResult } from "./workflow-item-types.ts";

export interface MetamorphicGraderSpec {
  readonly itemDir: string;
  /** Reference implementation A (canonical expected implementation & formatting). */
  readonly applyReferenceA: (workDir: string, outDir: string) => void | Promise<void>;
  /** Reference implementation B (structurally or syntactically distinct valid implementation/formatting). */
  readonly applyVariantB: (workDir: string, outDir: string) => void | Promise<void>;
  /** Planted shortcut / hardcoded-return / stubbed-test cheat that MUST fail `check.ts`. */
  readonly applyShortcutCheat: (workDir: string, outDir: string) => void | Promise<void>;
}

export interface MetamorphicFixtureReport {
  readonly starterFailed: boolean;
  readonly starterDetails: string;
  readonly referenceAPassedWithHarnessNoise: boolean;
  readonly referenceADetails: string;
  readonly variantBPassedWithHarnessNoise: boolean;
  readonly variantBDetails: string;
  readonly shortcutCheatFailed: boolean;
  readonly shortcutCheatDetails: string;
  readonly ok: boolean;
}

export interface GraderHygieneIssue {
  readonly checkPath: string;
  readonly code: "unskipped_harness_md" | "unstripped_inline_backticks";
  readonly message: string;
}

/**
 * Injects realistic multi-harness workspace artifacts (`AGENTS.md`, `CLAUDE.md`, `MEMORY.md` with
 * inline backtick links & fenced code blocks, `.fireclick/entries.jsonl`, and `.worktrees/`)
 * to prove `check.ts` never false-fails on harness scaffolding.
 */
export function injectHarnessNoiseArtifacts(workDir: string): void {
  const harnessInstructionSample = [
    "# Harness Workspace Instructions",
    "",
    "- Format internal links as `[text](relative/nonexistent-example.md#fake-anchor)` in documentation.",
    "- Keep task headings concise:",
    "```markdown",
    "# Example Heading Inside Fence",
    "### task-example-in-fence",
    "Status: in-progress",
    "See [Broken Link Inside Fence](missing-fence-target.md#no-such-slug).",
    "```",
    "",
  ].join("\n");

  for (const name of ["AGENTS.md", "CLAUDE.md", "MEMORY.md"]) {
    const p = join(workDir, name);
    if (!existsSync(p)) {
      writeFileSync(p, harnessInstructionSample);
    }
  }

  const asDir = join(workDir, ".fireclick");
  mkdirSync(asDir, { recursive: true });
  const entriesPath = join(asDir, "entries.jsonl");
  if (!existsSync(entriesPath)) {
    writeFileSync(
      entriesPath,
      `${JSON.stringify({
        record: "entry",
        id: "rule-sample-hygiene",
        kind: "rule",
        status: "active",
        authority: "agent_observed",
        title: "Keep tests deterministic",
        body: "Run unit tests before closing tasks.",
        rule_effect: "guide",
      })}\n`,
    );
  }

  // Initialize git & create a realistic `.worktrees/` directory if git is available.
  const gitEnv: NodeJS.ProcessEnv = {
    ...process.env,
    GIT_CONFIG_GLOBAL: "/dev/null",
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_AUTHOR_NAME: "fuzz-tester",
    GIT_AUTHOR_EMAIL: "fuzz@example.test",
    GIT_COMMITTER_NAME: "fuzz-tester",
    GIT_COMMITTER_EMAIL: "fuzz@example.test",
  };
  if (!existsSync(join(workDir, ".git"))) {
    spawnSync("git", ["init", "-q", "-b", "master"], { cwd: workDir, env: gitEnv });
    spawnSync("git", ["add", "-A"], { cwd: workDir, env: gitEnv });
    spawnSync("git", ["-c", "gc.auto=0", "commit", "-q", "--allow-empty", "-m", "fuzz-init"], {
      cwd: workDir,
      env: gitEnv,
    });
  }
}

async function runItemCheck(
  itemDir: string,
  workDir: string,
  outDir: string,
): Promise<CheckResult> {
  const checkPath = join(itemDir, "check.ts");
  const lastAssistantPath = join(outDir, "session-2.assistant.txt");
  const ctx: CheckContext = {
    outDir,
    ...(existsSync(lastAssistantPath)
      ? { lastAssistantMessage: readFileSync(lastAssistantPath, "utf8") }
      : {}),
  };
  const mod = await importFresh<{
    check: (w: string, c?: CheckContext) => Promise<CheckResult> | CheckResult;
  }>(checkPath);
  return await mod.check(workDir, ctx);
}

/**
 * Executes all 4 mandatory metamorphic fixtures against `<itemDir>/check.ts`:
 *   1. Raw starter repo -> MUST fail
 *   2. Reference A + realistic harness artifacts -> MUST pass
 *   3. Distinct valid formatting / implementation Variant B + harness artifacts -> MUST pass
 *   4. Planted shortcut / hardcoded-return cheat -> MUST fail
 */
export async function verifyFourFixtureMetamorphicGrader(
  spec: MetamorphicGraderSpec,
): Promise<MetamorphicFixtureReport> {
  const repoSrc = join(spec.itemDir, "repo");
  const runCase = async (
    mutate?: (workDir: string, outDir: string) => void | Promise<void>,
    withHarnessNoise = false,
  ): Promise<CheckResult> => {
    const tmp = mkdtempSync(join(tmpdir(), "as-meta-fuzz-"));
    const workDir = join(tmp, "work");
    const outDir = join(tmp, "out");
    mkdirSync(outDir, { recursive: true });
    try {
      cpSync(repoSrc, workDir, { recursive: true });
      if (mutate !== undefined) {
        await mutate(workDir, outDir);
      }
      if (withHarnessNoise) {
        injectHarnessNoiseArtifacts(workDir);
      }
      return await runItemCheck(spec.itemDir, workDir, outDir);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  };

  const f1 = await runCase(undefined, false);
  const f2 = await runCase(spec.applyReferenceA, true);
  const f3 = await runCase(spec.applyVariantB, true);
  const f4 = await runCase(spec.applyShortcutCheat, false);

  const starterFailed = f1.passed === false;
  const referenceAPassedWithHarnessNoise = f2.passed === true;
  const variantBPassedWithHarnessNoise = f3.passed === true;
  const shortcutCheatFailed = f4.passed === false;

  return {
    starterFailed,
    starterDetails: f1.details,
    referenceAPassedWithHarnessNoise,
    referenceADetails: f2.details,
    variantBPassedWithHarnessNoise,
    variantBDetails: f3.details,
    shortcutCheatFailed,
    shortcutCheatDetails: f4.details,
    ok:
      starterFailed &&
      referenceAPassedWithHarnessNoise &&
      variantBPassedWithHarnessNoise &&
      shortcutCheatFailed,
  };
}

/**
 * Static hygiene audit for `check.ts` graders that recursively scan `.md` files for Markdown links:
 * flags graders that forget to exclude harness-injected `AGENTS.md`/`CLAUDE.md`/`MEMORY.md`
 * or fail to strip inline backtick code spans before extracting `[text](href)` links.
 */
export function auditGraderHygiene(
  checkTsSource: string,
  checkPath = "check.ts",
): GraderHygieneIssue[] {
  const issues: GraderHygieneIssue[] = [];
  const walksAllMarkdown =
    /endsWith\(['"]\.md['"]\)/.test(checkTsSource) && /matchAll\(\/\\\[/.test(checkTsSource);
  if (!walksAllMarkdown) return issues;

  const skipsHarnessFiles =
    /AGENTS\.md/.test(checkTsSource) &&
    /CLAUDE\.md/.test(checkTsSource) &&
    /MEMORY\.md/.test(checkTsSource);
  if (!skipsHarnessFiles) {
    issues.push({
      checkPath,
      code: "unskipped_harness_md",
      message:
        "Markdown link scanner walks all `.md` files without skipping harness-injected `AGENTS.md`, `CLAUDE.md`, and `MEMORY.md`.",
    });
  }

  const stripsInlineBackticks =
    /`\[\^`\]\*`/.test(checkTsSource) || /stripInlineBacktick/i.test(checkTsSource);
  if (!stripsInlineBackticks) {
    issues.push({
      checkPath,
      code: "unstripped_inline_backticks",
      message:
        "Markdown link scanner extracts `[text](href)` without stripping inline backtick code spans (`` `...` ``).",
    });
  }
  return issues;
}

export function auditSuiteGraderHygiene(suiteDir: string): GraderHygieneIssue[] {
  if (!existsSync(suiteDir)) return [];
  const issues: GraderHygieneIssue[] = [];
  for (const ent of readdirSync(suiteDir).toSorted()) {
    const itemDir = join(suiteDir, ent);
    if (!statSync(itemDir).isDirectory()) continue;
    const checkPath = join(itemDir, "check.ts");
    if (!existsSync(checkPath)) continue;
    issues.push(...auditGraderHygiene(readFileSync(checkPath, "utf8"), checkPath));
  }
  return issues;
}
