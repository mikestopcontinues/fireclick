// Automated Stream-Log Forensics & Paired Friction Clustering.
// Parses raw Claude, Codex, Pi, Grok, and Antigravity JSONL stream transcripts in <50ms to surface:
//   1. Prompt-cache prefix invalidation spikes (`cacheWrite / totalInput` churn after Turn 1)
//   2. Redundant file/query loops (same file or query invoked >= 3 times in one session)
//   3. Unnecessary L2 session searches whose query tokens were already answered in Turn-0 L0
//   4. PreToolUse guardrail blocks, MCP tool error retries, and Stop drain bounces
//   5. Subagent fan-out frequency vs. inline execution
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

import type { HarnessId } from "./parity-runner.ts";

export interface SessionForensics {
  readonly session: number;
  readonly harness: HarnessId;
  readonly turns: number;
  readonly cacheReadTokens: number;
  readonly cacheWriteTokens: number;
  readonly cacheChurnRatio: number;
  readonly midSessionCacheSpikes: number;
  readonly redundantTargets: readonly { target: string; count: number }[];
  readonly unnecessaryL2Queries: readonly string[];
  readonly preToolBlocks: number;
  readonly toolErrorRetries: number;
  readonly stopDrainBounces: number;
  readonly subagentSpawns: number;
  readonly subagentBand0Inherits: number;
  readonly postCompactionReReads: number;
}

export interface RunForensicsSummary {
  readonly armId: string;
  readonly blockId: string;
  readonly sessions: readonly SessionForensics[];
  readonly totalCacheChurnRatio: number;
  readonly totalMidSessionCacheSpikes: number;
  readonly totalRedundantLoops: number;
  readonly totalUnnecessaryL2Queries: number;
  readonly totalPreToolBlocks: number;
  readonly totalToolErrorRetries: number;
  readonly totalStopDrainBounces: number;
  readonly totalSubagentSpawns: number;
  readonly totalSubagentBand0Inherits: number;
  readonly totalPostCompactionReReads: number;
}

export interface RankedFrictionFinding {
  readonly category:
    | "cache_prefix_churn"
    | "redundant_read_loop"
    | "unnecessary_l2_over_l0"
    | "guardrail_or_tool_bounce"
    | "stop_drain_bounce"
    | "subagent_fanout_overhead"
    | "subagent_band0_inherit"
    | "post_compaction_reread_storm";
  readonly armId: string;
  readonly occurrences: number;
  readonly affectedBlocks: number;
  readonly hypothesisHint: string;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function parseJsonLines(raw: string): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const t = line.trim();
    if (!t.startsWith("{")) continue;
    try {
      const parsed: unknown = JSON.parse(t);
      if (isRecord(parsed)) out.push(parsed);
    } catch {
      // Ignore non-JSON log lines.
    }
  }
  return out;
}

function extractTargetSignature(toolName: string, input: unknown): string {
  const low = toolName.toLowerCase();
  if (!isRecord(input)) return low;
  const pathVal =
    input["file_path"] ?? input["path"] ?? input["Path"] ?? input["uri"] ?? input["target_file"];
  if (typeof pathVal === "string" && pathVal.trim().length > 0) {
    return `${low}:${pathVal.trim()}`;
  }
  const queryVal = input["query"] ?? input["spec"] ?? input["pattern"];
  if (typeof queryVal === "string" && queryVal.trim().length > 0) {
    return `${low}:${queryVal.trim().slice(0, 80)}`;
  }
  const cmdVal = input["command"] ?? input["cmd"] ?? input["CommandLine"];
  if (typeof cmdVal === "string" && cmdVal.trim().length > 0) {
    return `${low}:${cmdVal.trim().slice(0, 80)}`;
  }
  return `${low}:${JSON.stringify(input).slice(0, 80)}`;
}

function significantSearchTokens(query: string): string[] {
  return query
    .toLowerCase()
    .split(/[^a-z0-9_-]+/)
    .filter(
      (tok) => tok.length >= 5 && !["query", "search", "session", "where", "about"].includes(tok),
    );
}

export function analyzeSessionStreamForensics(
  harness: HarnessId,
  stdoutLog: string,
  sessionNumber = 1,
): SessionForensics {
  const events = parseJsonLines(stdoutLog);
  let turns = 0;
  let cacheReadTokens = 0;
  let cacheWriteTokens = 0;
  let midSessionCacheSpikes = 0;
  let preToolBlocks = 0;
  let toolErrorRetries = 0;
  let stopDrainBounces = 0;
  let subagentSpawns = 0;
  let subagentBand0Inherits = 0;
  let postCompactionReReads = 0;
  let postCompactionWindow = 0;

  let l0TextLower = "";
  const targetCounts = new Map<string, number>();
  const l2Queries: string[] = [];

  const recordTurnUsage = (turnIdx: number, cw: number, cr: number): void => {
    cacheWriteTokens += cw;
    cacheReadTokens += cr;
    if (turnIdx > 1 && cw >= 4_000 && cw > cr) {
      midSessionCacheSpikes += 1;
    }
  };

  const recordToolCall = (name: string, input: unknown): void => {
    const low = name.toLowerCase();
    if (low === "task" || low === "agent" || low === "invoke_subagent" || low === "subagent") {
      subagentSpawns += 1;
      if (isRecord(input)) {
        const rawM = input["Model"] ?? input["model"];
        const modelRaw = typeof rawM === "string" ? rawM.toLowerCase() : "inherit";
        const rawR = input["Role"] ?? input["role"] ?? input["TypeName"];
        const roleRaw = typeof rawR === "string" ? rawR.toLowerCase() : "";
        const isLightRole = /research|scout|verif|critic|audit|inspect|test/.test(roleRaw);
        const isHeavyOrInherit =
          modelRaw === "" ||
          modelRaw === "inherit" ||
          /neon|opus|pro|carbon|gpt-6\.3|astra/.test(modelRaw);
        if (isLightRole && isHeavyOrInherit) {
          subagentBand0Inherits += 1;
        }
      }
    }
    if (postCompactionWindow > 0 && /read|read_file|cat|grep|glob|status/.test(low)) {
      postCompactionReReads += 1;
    }
    if (/read|kb_query|sessions_search|status|grep|glob/.test(low)) {
      const sig = extractTargetSignature(name, input);
      targetCounts.set(sig, (targetCounts.get(sig) ?? 0) + 1);
    }
    if (
      /sessions_search|sessions_list/.test(low) &&
      isRecord(input) &&
      typeof input["query"] === "string"
    ) {
      l2Queries.push(input["query"]);
    }
    if (/bash|exec_command|run_command/.test(low) && isRecord(input)) {
      const cmdRaw = input["command"] ?? input["cmd"] ?? input["CommandLine"];
      const cmd = typeof cmdRaw === "string" ? cmdRaw : "";
      const m = /sessions\s+search\s+["']?([^"'\n]+)/i.exec(cmd);
      if (m?.[1] !== undefined) l2Queries.push(m[1]);
    }
  };

  const inspectTextForSignals = (txt: string, isErrorFlag = false): void => {
    if (/resuming from a compaction|<context_summary>/i.test(txt)) {
      postCompactionWindow = 6;
    }
    if (txt.includes("# Knowledge Brief") || txt.includes("<!-- fireclick-tier0 -->")) {
      l0TextLower += `\n${txt.toLowerCase()}`;
    }
    if (
      /\[fc_guardrail\]|\[fc_monotonic_policy\]|\[fc_claim_overlap\]|edit blocked by workspace guardrail/i.test(
        txt,
      )
    ) {
      preToolBlocks += 1;
    }
    if (/\[fc_drain_check\]/i.test(txt)) {
      stopDrainBounces += 1;
    }
    if (isErrorFlag) {
      toolErrorRetries += 1;
    }
  };

  for (const ev of events) {
    const t = ev["type"];

    // Capture hook / system brief text across harnesses
    if (typeof ev["additionalContext"] === "string") inspectTextForSignals(ev["additionalContext"]);
    if (
      isRecord(ev["hookSpecificOutput"]) &&
      typeof ev["hookSpecificOutput"]["additionalContext"] === "string"
    ) {
      inspectTextForSignals(ev["hookSpecificOutput"]["additionalContext"]);
    }

    if (harness === "claude" || harness === "antigravity") {
      if (ev["event"] === "step_update" && isRecord(ev["step_update"])) {
        const su = ev["step_update"];
        if (su["step_type"] === "agent_response" && su["state"] === "DONE") {
          turns += 1;
          if (postCompactionWindow > 0) postCompactionWindow -= 1;
          if (isRecord(su["usage"])) {
            const cr = Number(su["usage"]["cache_read_tokens"] ?? 0);
            recordTurnUsage(turns, 0, cr);
          }
        } else if (
          (su["step_type"] === "tool" || su["step_type"] === "subagent") &&
          su["state"] === "DONE"
        ) {
          const toolName = typeof su["tool_name"] === "string" ? su["tool_name"] : "";
          const info = isRecord(su["tool_info"])
            ? su["tool_info"]
            : isRecord(su["subagent_info"])
              ? su["subagent_info"]
              : {};
          if (toolName.length > 0) {
            recordToolCall(toolName, info["parameters"] ?? info);
          }
          if (typeof info["output"] === "string") {
            inspectTextForSignals(info["output"], info["error"] !== undefined);
          }
        }
      } else if (t === "assistant" && isRecord(ev["message"])) {
        turns += 1;
        if (postCompactionWindow > 0) postCompactionWindow -= 1;
        const msg = ev["message"];
        if (isRecord(msg["usage"])) {
          const cw = Number(msg["usage"]["cache_creation_input_tokens"] ?? 0);
          const cr = Number(msg["usage"]["cache_read_input_tokens"] ?? 0);
          recordTurnUsage(turns, cw, cr);
        }
        if (Array.isArray(msg["content"])) {
          for (const blk of msg["content"]) {
            if (isRecord(blk) && blk["type"] === "tool_use" && typeof blk["name"] === "string") {
              recordToolCall(blk["name"], blk["input"]);
            }
          }
        }
      } else if (
        t === "user" &&
        isRecord(ev["message"]) &&
        Array.isArray(ev["message"]["content"])
      ) {
        for (const blk of ev["message"]["content"]) {
          if (!isRecord(blk)) continue;
          if (blk["type"] === "text" && typeof blk["text"] === "string") {
            inspectTextForSignals(blk["text"]);
          } else if (blk["type"] === "tool_result") {
            const isErr = blk["is_error"] === true;
            const rawContent =
              typeof blk["content"] === "string"
                ? blk["content"]
                : JSON.stringify(blk["content"] ?? "");
            inspectTextForSignals(rawContent, isErr);
          }
        }
      }
    } else if (harness === "pi") {
      if (t === "message_end" && isRecord(ev["message"])) {
        const msg = ev["message"];
        if (msg["role"] === "assistant") {
          turns += 1;
          if (isRecord(msg["usage"])) {
            const cw = Number(
              msg["usage"]["cacheWrite"] ?? msg["usage"]["cache_creation_input_tokens"] ?? 0,
            );
            const cr = Number(
              msg["usage"]["cacheRead"] ?? msg["usage"]["cache_read_input_tokens"] ?? 0,
            );
            recordTurnUsage(turns, cw, cr);
          }
          if (Array.isArray(msg["content"])) {
            for (const blk of msg["content"]) {
              if (
                isRecord(blk) &&
                (blk["type"] === "toolCall" || blk["type"] === "tool_use") &&
                typeof blk["name"] === "string"
              ) {
                recordToolCall(blk["name"], blk["arguments"] ?? blk["input"]);
              }
            }
          }
        } else if (
          msg["role"] === "user" ||
          msg["role"] === "custom" ||
          msg["role"] === "toolResult"
        ) {
          const raw =
            typeof msg["content"] === "string"
              ? msg["content"]
              : JSON.stringify(msg["content"] ?? "");
          inspectTextForSignals(raw, msg["isError"] === true);
        }
      }
    } else if (harness === "codex") {
      if (t === "turn.completed" && isRecord(ev["usage"])) {
        turns += 1;
        const cr = Number(ev["usage"]["cached_input_tokens"] ?? 0);
        const inp = Number(ev["usage"]["input_tokens"] ?? 0);
        const uncached = Math.max(0, inp - cr);
        recordTurnUsage(turns, uncached, cr);
      } else if (isRecord(ev["item"])) {
        const item = ev["item"];
        if (
          (item["type"] === "command_execution" || item["type"] === "mcp_tool_call") &&
          t === "item.completed"
        ) {
          const name = typeof item["tool"] === "string" ? item["tool"] : String(item["type"]);
          recordToolCall(name, item["arguments"] ?? { command: item["command"] });
          const outRaw = item["aggregated_output"] ?? item["result"];
          const out =
            typeof outRaw === "string"
              ? outRaw
              : outRaw !== undefined
                ? JSON.stringify(outRaw)
                : "";
          inspectTextForSignals(out, item["status"] === "failed");
        }
      }
    } else if (harness === "grok") {
      if (t === "usage" && isRecord(ev["usage"])) {
        turns += 1;
        const cw = Number(ev["usage"]["cache_creation_input_tokens"] ?? 0);
        const cr = Number(ev["usage"]["cache_read_input_tokens"] ?? 0);
        recordTurnUsage(turns, cw, cr);
      } else if (t === "tool_call" && typeof ev["name"] === "string") {
        recordToolCall(ev["name"], ev["input"] ?? ev["arguments"]);
      } else if (t === "tool_result") {
        const resRaw = ev["output"] ?? ev["content"];
        const resText =
          typeof resRaw === "string" ? resRaw : resRaw !== undefined ? JSON.stringify(resRaw) : "";
        inspectTextForSignals(resText, ev["is_error"] === true);
      }
    }
  }

  const redundantTargets = [...targetCounts.entries()]
    .filter(([, count]) => count >= 3)
    .map(([target, count]) => ({ target, count }))
    .toSorted((a, b) => b.count - a.count || a.target.localeCompare(b.target));

  const unnecessaryL2Queries = l2Queries.filter((q) => {
    if (l0TextLower.length === 0) return false;
    const toks = significantSearchTokens(q);
    return toks.length > 0 && toks.every((tok) => l0TextLower.includes(tok));
  });

  const denom = cacheReadTokens + cacheWriteTokens;
  const cacheChurnRatio = denom > 0 ? Number((cacheWriteTokens / denom).toFixed(4)) : 0;

  return {
    session: sessionNumber,
    harness,
    turns,
    cacheReadTokens,
    cacheWriteTokens,
    cacheChurnRatio,
    midSessionCacheSpikes,
    redundantTargets,
    unnecessaryL2Queries,
    preToolBlocks,
    toolErrorRetries,
    stopDrainBounces,
    subagentSpawns,
    subagentBand0Inherits,
    postCompactionReReads,
  };
}

export function analyzeRunDirectoryForensics(opts: {
  readonly runDir: string;
  readonly armId: string;
  readonly blockId: string;
  readonly defaultHarness: HarnessId;
  readonly sessionHarnesses?: readonly HarnessId[];
}): RunForensicsSummary | null {
  if (!existsSync(opts.runDir)) return null;
  const logFiles = readdirSync(opts.runDir)
    .filter((f) => /^session-\d+(?:-peer-[a-z0-9_-]+)?\.stdout\.log$/i.test(f))
    .toSorted((a, b) => {
      const na = Number(/^session-(\d+)/.exec(a)?.[1] ?? "0");
      const nb = Number(/^session-(\d+)/.exec(b)?.[1] ?? "0");
      return na - nb || a.localeCompare(b);
    });
  if (logFiles.length === 0) return null;

  const sessions: SessionForensics[] = [];
  let sumRead = 0;
  let sumWrite = 0;

  for (let idx = 0; idx < logFiles.length; idx += 1) {
    const file = logFiles[idx]!;
    const sNum = Number(/^session-(\d+)/.exec(file)?.[1] ?? String(idx + 1));
    const harness = opts.sessionHarnesses?.[sNum - 1] ?? opts.defaultHarness;
    const sf = analyzeSessionStreamForensics(
      harness,
      readFileSync(join(opts.runDir, file), "utf8"),
      sNum,
    );
    sessions.push(sf);
    sumRead += sf.cacheReadTokens;
    sumWrite += sf.cacheWriteTokens;
  }

  const denom = sumRead + sumWrite;
  return {
    armId: opts.armId,
    blockId: opts.blockId,
    sessions,
    totalCacheChurnRatio: denom > 0 ? Number((sumWrite / denom).toFixed(4)) : 0,
    totalMidSessionCacheSpikes: sessions.reduce((a, s) => a + s.midSessionCacheSpikes, 0),
    totalRedundantLoops: sessions.reduce((a, s) => a + s.redundantTargets.length, 0),
    totalUnnecessaryL2Queries: sessions.reduce((a, s) => a + s.unnecessaryL2Queries.length, 0),
    totalPreToolBlocks: sessions.reduce((a, s) => a + s.preToolBlocks, 0),
    totalToolErrorRetries: sessions.reduce((a, s) => a + s.toolErrorRetries, 0),
    totalStopDrainBounces: sessions.reduce((a, s) => a + s.stopDrainBounces, 0),
    totalSubagentSpawns: sessions.reduce((a, s) => a + s.subagentSpawns, 0),
    totalSubagentBand0Inherits: sessions.reduce((a, s) => a + s.subagentBand0Inherits, 0),
    totalPostCompactionReReads: sessions.reduce((a, s) => a + s.postCompactionReReads, 0),
  };
}

export function rankCampaignFrictionFindings(
  summaries: readonly RunForensicsSummary[],
  topK = 5,
): RankedFrictionFinding[] {
  const byKey = new Map<
    string,
    {
      category: RankedFrictionFinding["category"];
      armId: string;
      occurrences: number;
      blocks: Set<string>;
      hypothesisHint: string;
    }
  >();

  const bump = (
    category: RankedFrictionFinding["category"],
    armId: string,
    blockId: string,
    count: number,
    hypothesisHint: string,
  ): void => {
    if (count <= 0) return;
    const key = `${category}::${armId}`;
    const cur = byKey.get(key) ?? {
      category,
      armId,
      occurrences: 0,
      blocks: new Set<string>(),
      hypothesisHint,
    };
    cur.occurrences += count;
    cur.blocks.add(blockId);
    byKey.set(key, cur);
  };

  for (const s of summaries) {
    bump(
      "cache_prefix_churn",
      s.armId,
      s.blockId,
      s.totalMidSessionCacheSpikes,
      "Freeze mid-session MCP tool list / systemPrompt prefix (`listChanged: false`) to prevent >4K cacheWrite spikes.",
    );
    bump(
      "redundant_read_loop",
      s.armId,
      s.blockId,
      s.totalRedundantLoops,
      "Inline target file slices on `begin` or deduplicate `[shown earlier in session]` excerpts to eliminate >=3x re-reads.",
    );
    bump(
      "unnecessary_l2_over_l0",
      s.armId,
      s.blockId,
      s.totalUnnecessaryL2Queries,
      "Strengthen L0 trust-first cue so agents act on L0 rules without re-searching L2 `sessions.db`.",
    );
    bump(
      "guardrail_or_tool_bounce",
      s.armId,
      s.blockId,
      s.totalPreToolBlocks + s.totalToolErrorRetries,
      "Inspect PreToolUse false-positive blocks or tighten MCP input schema descriptions to cut tool-call retries.",
    );
    bump(
      "stop_drain_bounce",
      s.armId,
      s.blockId,
      s.totalStopDrainBounces,
      "Ensure `finish` bookend or `fc_batch` closes completed tasks before Stop so `[fc_drain_check]` does not bounce.",
    );
    if (s.totalSubagentBand0Inherits > 0) {
      bump(
        "subagent_band0_inherit",
        s.armId,
        s.blockId,
        s.totalSubagentBand0Inherits,
        "Attach a <2ms PreToolUse Pareto model-routing hint on subagent spawns so scouts/verifiers route to Band-1/2 instead of inheriting Band-0 orchestrators.",
      );
    }
    if (s.totalPostCompactionReReads >= 4) {
      bump(
        "post_compaction_reread_storm",
        s.armId,
        s.blockId,
        s.totalPostCompactionReReads,
        "Inject a deterministic Post-Compaction Hot-Resume Capsule (git status, active task, open decisions, negative rules) to eliminate cold re-reads.",
      );
    }
    if (s.totalSubagentSpawns > 0) {
      bump(
        "subagent_fanout_overhead",
        s.armId,
        s.blockId,
        s.totalSubagentSpawns,
        "Verify subagent fan-out occurred only on >=3 substantial disjoint slices and used compiled `subagent_brief`s.",
      );
    }
  }

  return [...byKey.values()]
    .map((v) => ({
      category: v.category,
      armId: v.armId,
      occurrences: v.occurrences,
      affectedBlocks: v.blocks.size,
      hypothesisHint: v.hypothesisHint,
    }))
    .toSorted((a, b) => b.occurrences - a.occurrences || b.affectedBlocks - a.affectedBlocks)
    .slice(0, topK);
}

export function formatForensicsMarkdownSection(summaries: readonly RunForensicsSummary[]): string {
  if (summaries.length === 0) return "";
  const byArm = new Map<
    string,
    {
      n: number;
      churnSum: number;
      spikes: number;
      loops: number;
      l2: number;
      bounces: number;
      subs: number;
    }
  >();
  for (const s of summaries) {
    const cur = byArm.get(s.armId) ?? {
      n: 0,
      churnSum: 0,
      spikes: 0,
      loops: 0,
      l2: 0,
      bounces: 0,
      subs: 0,
    };
    cur.n += 1;
    cur.churnSum += s.totalCacheChurnRatio;
    cur.spikes += s.totalMidSessionCacheSpikes;
    cur.loops += s.totalRedundantLoops;
    cur.l2 += s.totalUnnecessaryL2Queries;
    cur.bounces += s.totalPreToolBlocks + s.totalToolErrorRetries + s.totalStopDrainBounces;
    cur.subs += s.totalSubagentSpawns;
    byArm.set(s.armId, cur);
  }
  const lines: string[] = [
    "",
    "## Automated Stream-Log Forensics & Wave-B Hypotheses",
    "",
    "| Arm | Mean Cache Churn | Mid-Session Spikes | `>=3x` Loops | Unnec. L2 | Gate/Tool Bounces | Subagents |",
    "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
  ];
  for (const [armId, agg] of byArm) {
    const avgChurn = agg.n > 0 ? ((agg.churnSum / agg.n) * 100).toFixed(1) : "0.0";
    lines.push(
      `| \`${armId}\` | ${avgChurn}% | ${String(agg.spikes)} | ${String(agg.loops)} | ${String(agg.l2)} | ${String(agg.bounces)} | ${String(agg.subs)} |`,
    );
  }
  const findings = rankCampaignFrictionFindings(summaries, 6);
  if (findings.length === 0) {
    lines.push("", "- Zero friction anomalies detected across all stream logs.");
    return `${lines.join("\n")}\n`;
  }
  lines.push(
    "",
    "| Category | Arm | Events | Blocks | Suggested Mechanism / Refinement |",
    "| --- | --- | ---: | ---: | --- |",
  );
  for (const f of findings) {
    lines.push(
      `| \`${f.category}\` | \`${f.armId}\` | ${String(f.occurrences)} | ${String(f.affectedBlocks)} | ${f.hypothesisHint} |`,
    );
  }
  return `${lines.join("\n")}\n`;
}
