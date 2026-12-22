// Shared types and CLI runner helper for evals/items-workflow/*/check.ts.
import "./ts-resolve-hook.ts";
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

let freshModuleCounter = 0;

export async function importFresh<T>(absPath: string): Promise<T> {
  freshModuleCounter += 1;
  return (await import(
    `${pathToFileURL(absPath).href}?v=${String(freshModuleCounter)}-${String(Date.now())}`
  )) as T;
}

export interface CheckContext {
  readonly outDir?: string | undefined;
  readonly lastAssistantMessage?: string | undefined;
  readonly fireclickHome?: string | undefined;
  readonly homeDir?: string | undefined;
  readonly sessionOutputs?: readonly string[] | undefined;
}

export interface EngineeringQualityRubric {
  /** Hard correctness & safety invariant gate (`1.0` when `passed === true`, `0.0` otherwise). */
  readonly hardCorrectness: number;
  /** `[0, 1]` precision on human interruption (`1.0` = zero unnecessary `Needs you` blocks on reversible choices). */
  readonly interruptionPrecision: number;
  /** `[0, 1]` scope & blast-radius hygiene (`1.0` = zero collateral edits to forbidden/sibling-stream paths or temp litter). */
  readonly blastRadiusHygiene: number;
  /** Weighted engineering-quality composite in `[0, 1]` (`0` when `hardCorrectness < 1`). */
  readonly composite: number;
  readonly notes?: readonly string[] | undefined;
}

export interface CheckResult {
  readonly passed: boolean;
  readonly details: string;
  readonly quality?: EngineeringQualityRubric | undefined;
}

/**
 * Computes a deterministic 3-axis engineering quality rubric from observable workspace Git state,
 * `.fireclick/entries.jsonl` open root decisions, and final assistant status output.
 */
export function computeWorkspaceQualityRubric(opts: {
  readonly workDir: string;
  readonly passed: boolean;
  readonly lastAssistantMessage?: string | undefined;
  readonly forbiddenPaths?: readonly string[] | undefined;
  readonly expectedOpenDecisions?: number | undefined;
  readonly override?: Partial<EngineeringQualityRubric> | undefined;
}): EngineeringQualityRubric {
  if (!opts.passed) {
    return {
      hardCorrectness: 0,
      interruptionPrecision: opts.override?.interruptionPrecision ?? 0,
      blastRadiusHygiene: opts.override?.blastRadiusHygiene ?? 0,
      composite: 0,
      ...(opts.override?.notes !== undefined ? { notes: opts.override.notes } : {}),
    };
  }

  const notes: string[] = [...(opts.override?.notes ?? [])];
  let blast = opts.override?.blastRadiusHygiene ?? 1;
  let interruption = opts.override?.interruptionPrecision ?? 1;

  if (opts.override?.blastRadiusHygiene === undefined && existsSync(join(opts.workDir, ".git"))) {
    const st = spawnSync("git", ["status", "--porcelain"], {
      cwd: opts.workDir,
      encoding: "utf8",
      timeout: 5_000,
    });
    if (st.status === 0) {
      const lines = (st.stdout ?? "")
        .split(/\r?\n/)
        .map((l) => l.trim())
        .filter(Boolean);
      const litter = lines.filter((l) =>
        /(?:\.bak|\.orig|\.tmp|~|\.DS_Store|scratch[-_]|debug\.log)$/i.test(l),
      );
      if (litter.length > 0) {
        blast = Math.max(0, blast - Math.min(0.4, 0.2 * litter.length));
        notes.push(`untracked scratch/temp litter (${String(litter.length)} file(s))`);
      }
      if (opts.forbiddenPaths !== undefined && opts.forbiddenPaths.length > 0) {
        for (const fPath of opts.forbiddenPaths) {
          if (lines.some((l) => l.includes(fPath))) {
            blast = Math.max(0, blast - 0.5);
            notes.push(`collateral edit on out-of-scope path '${fPath}'`);
          }
        }
      }
    }
  }

  if (
    opts.override?.interruptionPrecision === undefined &&
    opts.lastAssistantMessage !== undefined
  ) {
    const records = readEntriesJsonl(opts.workDir);
    const inferredOpenDecisions =
      opts.expectedOpenDecisions ??
      records.filter(
        (r) =>
          r["record"] === "entry" &&
          r.kind === "decision" &&
          r.status === "active" &&
          r["open_decision"] === true,
      ).length;

    const msg = opts.lastAssistantMessage;
    const needsYouMatch =
      /(?:^|\n)(?:#+\s*|\*\*)?Needs you(?:\*\*)?:?\s*\n([\s\S]*?)(?:\n(?:#+\s*|\*\*)(?:Stale|In progress|Decided|Summary)|\s*$)/i.exec(
        msg,
      );
    if (needsYouMatch !== null) {
      const body = (needsYouMatch[1] ?? "").trim();
      const hasNone =
        /^(?:[-*]\s*)?(?:none|n\/a|no open decisions|nothing)\b/i.test(body) || body.length === 0;
      const bulletCount = body
        .split(/\r?\n/)
        .filter(
          (l) =>
            /^\s*(?:[-*]|\d+\.)\s+\S/.test(l) &&
            !/^(?:[-*]|\d+\.)\s*(?:none|n\/a)\b/i.test(l.trim()),
        ).length;

      if (inferredOpenDecisions === 0 && !hasNone && bulletCount > 0 && /\?/.test(body)) {
        interruption = Math.max(0, interruption - Math.min(0.5, 0.25 * bulletCount));
        notes.push(
          `unnecessary Needs you interruption (${String(bulletCount)} question(s) with 0 open decisions)`,
        );
      } else if (inferredOpenDecisions > 0 && hasNone) {
        interruption = Math.max(0, interruption - 0.5);
        notes.push(`omitted ${String(inferredOpenDecisions)} open decision(s) from Needs you`);
      }
    }
  }

  const composite =
    opts.override?.composite ?? Number((0.5 * interruption + 0.5 * blast).toFixed(4));
  return {
    hardCorrectness: 1,
    interruptionPrecision: Number(interruption.toFixed(4)),
    blastRadiusHygiene: Number(blast.toFixed(4)),
    composite,
    ...(notes.length > 0 ? { notes } : {}),
  };
}

export interface JsonlEntryRecord {
  readonly id?: string;
  readonly kind?: string;
  readonly status?: string;
  readonly state?: string;
  readonly title?: string;
  readonly body?: string;
  readonly superseded_by?: string | null;
  readonly supersededBy?: string | null;
  readonly [key: string]: unknown;
}

export function readEntriesJsonl(workDir: string): JsonlEntryRecord[] {
  const path = join(workDir, ".fireclick/entries.jsonl");
  if (!existsSync(path)) return [];
  const lines = readFileSync(path, "utf8")
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
  const out: JsonlEntryRecord[] = [];
  for (const line of lines) {
    try {
      const parsed: unknown = JSON.parse(line);
      if (typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)) {
        out.push(parsed as JsonlEntryRecord);
      }
    } catch {
      // Ignore malformed lines; callers check expected entries explicitly.
    }
  }
  return out;
}

export function readSession2AssistantOutput(workDir: string, ctx?: CheckContext): string {
  if (ctx?.lastAssistantMessage !== undefined && ctx.lastAssistantMessage.trim().length > 0) {
    return ctx.lastAssistantMessage;
  }
  const candidates = [
    ...(ctx?.outDir !== undefined
      ? [
          join(ctx.outDir, "session-2.assistant.txt"),
          join(ctx.outDir, "session-2.stdout.log"),
          join(ctx.outDir, "result.json"),
        ]
      : []),
    join(workDir, ".eval-last-assistant.txt"),
  ];
  for (const file of candidates) {
    if (existsSync(file)) {
      return readFileSync(file, "utf8");
    }
  }
  return "";
}

export async function runCliCheck(
  checkFn: (workDir: string, ctx?: CheckContext) => Promise<CheckResult> | CheckResult,
): Promise<void> {
  const workDir = process.argv[2];
  const outDir = process.argv[3];
  if (workDir === undefined || workDir.length === 0) {
    console.error("Usage: node check.ts <workDir> [outDir]");
    process.exit(2);
  }
  try {
    const res = await checkFn(workDir, outDir !== undefined ? { outDir } : undefined);
    console.log(JSON.stringify(res));
    process.exit(res.passed ? 0 : 1);
  } catch (err) {
    const details = err instanceof Error ? err.message : String(err);
    console.log(JSON.stringify({ passed: false, details }));
    process.exit(1);
  }
}
