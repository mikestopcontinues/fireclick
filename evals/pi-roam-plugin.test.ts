#!/usr/bin/env node
// Comprehensive unit + live end-to-end verification suite for `plugins/pi-roam` (`fireclick.harness`).
// Exercises:
//   1. Classifiers, surrogate-safe truncation, full-wire nested JSON sanitization, and head+tail
//      `lastAssistantMessage` preservation (`### Needs you` at the end of long replies)
//   2. `resolveFireclickBinary` per-env.id caching, positive TTL expiry, and start-failure invalidation
//   3. `beforeRequest` real `SessionStart` + `before_agent_start` Turn-1 handshake, asymmetric Turn-1
//      failure recovery, Durable memo KV-cache stability, and durable compaction-epoch resets
//   4. `beforeTool` / `afterTool` guardrail blocking, nested Code Mode bubbling, strict assembled
//      notice caps, and abort/synthetic skip
//   5. `onRunEnd` full multi-page pagination (>200 entries), ordered ack halt on intermediate failure,
//      and incomplete-traversal non-finalization
//   6. End-to-end deadline + `withCancel` propagation across stalled `resolveEnv`, `fileInfo`, and
//      late-resolving `start()` cleanup, plus access-refreshing LRU conversation eviction
//   7. Live end-to-end integration against the REAL compiled `fireclick` binary & SQLite `sessions.db`:
//      SessionStart fingerprint, multi-byte UTF-8 split stdout reassembly, nested lone-surrogate
//      PreToolUse/PostToolUse/Stop resilience, exact 16,383+emoji boundary, verified L2 JSON search
//      + `sessions read` + idempotent replay, and a real 3-page failure/replay SQLite ordering proof!
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import {
  accessSync,
  chmodSync,
  constants,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { inferPiModelFamily, normalizePiModelKey } from "../plugins/pi/index.ts";
import {
  assembleBoundedNotices,
  classifyRoamSubagentRole,
  clipLastAssistantPreservingTail,
  FireclickRoamBridge,
  formatRoamSessionId,
  hasHarnessSynthesisDiagnostic,
  inferRoamModelFamily,
  isAutoRouteDisabledEnv,
  isFireclickSelfTool,
  isPureReadOnlyPreTool,
  isRecursiveFireclickShellCommand,
  normalizeRoamIdKey,
  normalizeRoamModelKey,
  normalizeRoamThinkingLevel,
  replaceLoneSurrogates,
  sanitizeMessagesForStopHook,
  selectRoamModelChoiceFromRoute,
  serializeHookPayloadJson,
  summarizeToolOutputForHook,
  trimRustWhitespace,
  truncateUnicodeSafe,
  type RoamAvailableModel,
  type RoamEntryRecord,
  type RoamExecutionEnv,
  type RoamHookApiLike,
  type RoamId,
  type RoamMachineProcess,
  type RoamMachineProcessOptions,
  type RoamMachineProcessStarter,
  type RoamMessage,
  type RoamRunEndApiLike,
  type RoamToolExecutionResult,
} from "../plugins/pi-roam/core.ts";

const THIS_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(THIS_DIR, "..");

function isExecutable(filePath: string): boolean {
  try {
    accessSync(filePath, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function resolveCompiledFireclickBinary(): string {
  const explicit = process.env["FIRECLICK_BIN"];
  if (explicit !== undefined && isExecutable(explicit)) return explicit;

  const candidates = [
    join(REPO_ROOT, "target/debug/fireclick"),
    join(REPO_ROOT, "target/release/fireclick"),
  ];
  for (const candidate of candidates) {
    if (isExecutable(candidate)) return candidate;
  }
  const build = spawnSync(
    "cargo",
    ["build", "--quiet", "--manifest-path", join(REPO_ROOT, "Cargo.toml"), "-p", "fireclick-cli"],
    { cwd: REPO_ROOT, encoding: "utf8" },
  );
  assert.equal(build.status, 0, `cargo build failed:\n${build.stderr}`);
  const debugBin = join(REPO_ROOT, "target/debug/fireclick");
  assert.ok(isExecutable(debugBin), `expected binary at ${debugBin}`);
  return debugBin;
}

interface RecordedProcessCall {
  readonly envId: string;
  readonly cwd: string;
  readonly argv: readonly string[];
  readonly stdin: string;
}

function createMockHookApi<
  TConversationId extends RoamId = RoamId,
  TTaskId extends RoamId = RoamId,
>(
  taskId: TTaskId,
  conversationId: TConversationId,
  model: { readonly provider: string; readonly modelId: string } = {
    provider: "anthropic",
    modelId: "claude-sonnet-5",
  },
): RoamHookApiLike<undefined, TConversationId, TTaskId> {
  const memos = new Map<string, unknown>();
  return {
    taskId,
    conversationId,
    agent: async () => ({ model }),
    memo: async (name: string, candidateOrCtx?: unknown, maybeCtx?: unknown) => {
      if (maybeCtx !== undefined || candidateOrCtx !== undefined) {
        if (!memos.has(name)) {
          memos.set(name, candidateOrCtx);
        }
      }
      return memos.get(name);
    },
  };
}

function createMockEnv(
  id: string,
  cwd: string,
  installedBinPath: string | null,
): RoamExecutionEnv<undefined> {
  return {
    id,
    cwd,
    absolutePath: async (raw) => {
      if (raw === "~/.agents/fireclick/bin/fireclick" && installedBinPath !== null) {
        return { ok: true, value: installedBinPath };
      }
      return { ok: true, value: raw };
    },
    fileInfo: async (path) => {
      if (installedBinPath !== null && path === installedBinPath) {
        return { ok: true, value: { kind: "file" } };
      }
      return { ok: false, error: new Error("ENOENT") };
    },
  };
}

function hasLoneSurrogate(text: string): boolean {
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = i + 1 < text.length ? text.charCodeAt(i + 1) : 0;
      if (next < 0xdc00 || next > 0xdfff) return true;
      i += 1;
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      return true;
    }
  }
  return false;
}

describe("plugins/pi-roam core classifiers & sanitizers", () => {
  it("classifies self-tools, read-only tools, recursive bash commands, and harness diagnostics", () => {
    assert.equal(isFireclickSelfTool("fc_status"), true);
    assert.equal(isFireclickSelfTool("fireclick__fc_batch"), true);
    assert.equal(isFireclickSelfTool("mcp__fireclick__fc_search"), true);
    assert.equal(isFireclickSelfTool("edit"), false);

    assert.equal(isPureReadOnlyPreTool("read"), true);
    assert.equal(isPureReadOnlyPreTool("grep"), true);
    assert.equal(isPureReadOnlyPreTool("edit"), false);
    assert.equal(isPureReadOnlyPreTool("bash"), false);

    assert.equal(isRecursiveFireclickShellCommand("fireclick status"), true);
    assert.equal(isRecursiveFireclickShellCommand("/opt/bin/fireclick doctor --json"), true);
    assert.equal(isRecursiveFireclickShellCommand("fireclick status && rm -rf /tmp/foo"), false);
    assert.equal(isRecursiveFireclickShellCommand("fireclick status | tee out.txt"), false);
    assert.equal(isRecursiveFireclickShellCommand("cargo test"), false);

    assert.equal(
      hasHarnessSynthesisDiagnostic([{ severity: "error", message: "aborted", code: "aborted" }]),
      true,
    );
    assert.equal(
      hasHarnessSynthesisDiagnostic([{ severity: "info", message: "ok", code: "custom_note" }]),
      false,
    );
  });

  it("truncates supplementary Unicode safely, sanitizes nested JSON wire payloads, and preserves trailing Needs you in long answers", () => {
    assert.equal(truncateUnicodeSafe("a🚀b", 2), "a");
    assert.equal(truncateUnicodeSafe("a🚀b", 3), "a🚀");
    assert.equal(truncateUnicodeSafe("🚀", 1), "");
    assert.equal(replaceLoneSurrogates(`ok\uD83Dmid\uDE80end`), "ok\uFFFDmid\uFFFDend");

    // Full-wire JSON sanitization strips lone surrogates inside deeply nested objects, keys, and arrays,
    // and preserves own `__proto__` keys losslessly without prototype mutation.
    const protoObj = JSON.parse('{"__proto__":{"role":"admin"},"ok":"v"}') as Record<
      string,
      unknown
    >;
    const serialized = serializeHookPayloadJson({
      tool_input: {
        path: "src/locked.ts",
        nested: { [`k\uD83D`]: ["a\uDE80b", { deep: "x\uD83Dy" }] },
        protoObj,
      },
    });
    assert.doesNotMatch(
      serialized,
      /\\u[dD][89a-fA-F][0-9a-fA-F]{2}/,
      "wire payload must never emit escaped lone surrogates",
    );
    assert.equal(hasLoneSurrogate(serialized), false);
    assert.match(serialized, /"__proto__":\{"role":"admin"\}/);

    // Exact 16,384 code-unit boundary truncation (total length > 16,384, with emoji straddling
    // the prefix cutoff `16,384 - 15 = 16,369` -> high surrogate at index 16,368!).
    const boundaryStr = `${"x".repeat(16_368)}🚀${"tail".repeat(10)}`;
    const toolOut = summarizeToolOutputForHook([{ type: "text", text: boundaryStr }]);
    assert.equal(toolOut.length, 1);
    const firstOut = toolOut[0];
    const clippedText =
      firstOut !== undefined &&
      firstOut.type === "text" &&
      "text" in firstOut &&
      typeof firstOut.text === "string"
        ? firstOut.text
        : "";
    assert.equal(hasLoneSurrogate(clippedText), false);
    assert.ok(
      clippedText.length <= 16_384,
      `clipped tool output must fit strictly within 16,384 units: ${String(clippedText.length)}`,
    );
    assert.match(clippedText, /\.\.\.\[truncated\]$/);

    // Long 40,000-char assistant reply with trailing `### Needs you` decision MUST preserve the tail!
    const longAnswer = `${"Header summary line.\n"}${"body ".repeat(8_000)}\n### Needs you\n1. Approve canary rollout?\n`;
    const stopSanitized = sanitizeMessagesForStopHook([
      {
        id: "u1",
        kind: "pi.user",
        model: [{ role: "user", content: boundaryStr, timestamp: 1 }],
      },
      {
        id: "a1",
        kind: "pi.assistant",
        model: [{ role: "assistant", content: [{ type: "text", text: longAnswer }], timestamp: 2 }],
      },
    ]);
    const stopUserContent = stopSanitized.messages[0]?.content;
    assert.equal(typeof stopUserContent, "string");
    assert.equal(
      hasLoneSurrogate(typeof stopUserContent === "string" ? stopUserContent : ""),
      false,
    );
    assert.ok(
      typeof stopUserContent === "string" && stopUserContent.length <= 16_384,
      "clipped user transcript message must fit strictly within 16,384 units",
    );
    assert.match(stopSanitized.lastAssistantMessage, /Header summary line/);
    assert.match(stopSanitized.lastAssistantMessage, /### Needs you/);
    assert.match(stopSanitized.lastAssistantMessage, /Approve canary rollout\?/);
    assert.ok(
      stopSanitized.lastAssistantMessage.length <= 32_768,
      "clipped lastAssistantMessage must strictly respect nominal 32 KiB cap including marker",
    );
    const emojiClipped = clipLastAssistantPreservingTail(`a${"🚀".repeat(20_000)}z`);
    assert.equal(hasLoneSurrogate(emojiClipped), false);
    assert.ok(emojiClipped.length <= 32_768);

    // Strict assembled notice budget accounts for separators and truncation suffix.
    const assembled = assembleBoundedNotices(["alpha", "alpha", "b".repeat(100), "gamma"], 16, 60);
    assert.ok(assembled.join("\n\n").length <= 60, "assembled notice output must strictly fit cap");
    assert.equal(assembled[0], "alpha");
  });

  it("sanitizes EntryRecord model messages and extracts lastAssistantMessage cleanly", () => {
    const entries: RoamEntryRecord[] = [
      {
        id: "e1",
        kind: "pi.user",
        model: [
          {
            role: "user",
            content: [
              { type: "text", text: "Fix the auth race" },
              { type: "image", data: "AAAA", mimeType: "image/png" },
            ],
            timestamp: 100,
          },
        ],
      },
      {
        id: "e2",
        kind: "pi.assistant",
        model: [
          {
            role: "assistant",
            content: [
              { type: "text", text: "Checking auth.ts now." },
              { type: "toolCall", id: "tc-1", name: "read", arguments: { path: "src/auth.ts" } },
            ],
            timestamp: 101,
          },
        ],
      },
      {
        id: "e3",
        kind: "pi.tool-result",
        model: [
          {
            role: "toolResult",
            toolCallId: "tc-1",
            toolName: "read",
            content: [{ type: "text", text: "export const ok = true;" }],
            isError: false,
            timestamp: 102,
          },
        ],
      },
      {
        id: "e4",
        kind: "pi.assistant",
        model: [
          {
            role: "assistant",
            content: [{ type: "text", text: "Fixed the auth race and verified tests." }],
            timestamp: 103,
          },
        ],
      },
    ];

    const sanitized = sanitizeMessagesForStopHook(entries);
    assert.equal(sanitized.messages.length, 4);
    assert.equal(sanitized.lastAssistantMessage, "Fixed the auth race and verified tests.");
    assert.equal(sanitized.messages[0]?.role, "user");
    assert.equal(sanitized.messages[0]?.content, "Fix the auth race");
  });
});

describe("plugins/pi-roam FireclickRoamBridge (ExecutionEnv + MachineProcesses)", () => {
  it("dispatches real SessionStart + before_agent_start on Turn 1, memoizes turns for KV-cache stability, and resets cleanly on compaction", async () => {
    const calls: RecordedProcessCall[] = [];
    let currentEnv = createMockEnv(
      "ssh:remote-box",
      "/srv/work/app",
      "/remote/.agents/fireclick/bin/fireclick",
    );

    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (env, options: RoamMachineProcessOptions) => {
        let stdinBuf = "";
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write(data) {
            stdinBuf += typeof data === "string" ? data : new TextDecoder().decode(data);
          },
          closeStdin() {
            calls.push({ envId: env.id, cwd: env.cwd, argv: options.argv, stdin: stdinBuf });
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            let reply: Record<string, unknown> = {};
            if (parsed["hook_event_name"] === "SessionStart") {
              reply = { hookSpecificOutput: { additionalContext: "[SESSION-BRIEF-1]" } };
            } else if (parsed["source"] === "compact") {
              reply = { hookSpecificOutput: { additionalContext: "[RESUMED AFTER COMPACT]" } };
            } else if (parsed["prompt"] === "Start task 1") {
              reply = { hookSpecificOutput: { additionalContext: "[TURN-1-SKILLS]" } };
            } else if (parsed["prompt"] === "Follow-up task 2") {
              reply = { hookSpecificOutput: { additionalContext: "[TURN-2-DELTA]" } };
            }
            options.onStdout(new TextEncoder().encode(JSON.stringify(reply)));
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };

    const bridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-1",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => currentEnv,
      getStarter: () => starter,
    });

    const userTurn1: RoamMessage = { role: "user", content: "Start task 1", timestamp: 1000 };
    const apiRun1 = createMockHookApi("gen-1", "conv-main");

    const r1 = await bridge.beforeRequest({ messages: [userTurn1] }, apiRun1, undefined);
    assert.equal(calls.length, 2);
    assert.deepEqual(calls[0]?.argv, [
      "/remote/.agents/fireclick/bin/fireclick",
      "--cwd",
      "/srv/work/app",
      "hook",
      "pi",
    ]);
    const startPayload = JSON.parse(calls[0]?.stdin ?? "{}") as Record<string, unknown>;
    const turnPayload = JSON.parse(calls[1]?.stdin ?? "{}") as Record<string, unknown>;
    assert.equal(startPayload["hook_event_name"], "SessionStart");
    assert.equal(startPayload["session_id"], formatRoamSessionId("sess-1", "conv-main"));
    assert.equal(startPayload["model"], "anthropic/claude-sonnet-5");
    assert.equal(turnPayload["hook_event_name"], "before_agent_start");
    assert.equal(turnPayload["prompt"], "Start task 1");
    assert.equal(r1?.messages[0]?.content, "Start task 1\n\n[SESSION-BRIEF-1]\n\n[TURN-1-SKILLS]");

    // Round 2 of Turn 1 reuses Durable memo with 0 extra subprocess calls.
    const r1Round2 = await bridge.beforeRequest(
      {
        messages: [
          userTurn1,
          { role: "assistant", content: [{ type: "text", text: "running tool" }], timestamp: 1001 },
        ],
      },
      apiRun1,
      undefined,
    );
    assert.equal(calls.length, 2);
    assert.equal(
      r1Round2?.messages[0]?.content,
      "Start task 1\n\n[SESSION-BRIEF-1]\n\n[TURN-1-SKILLS]",
    );

    // Turn 2 (no compaction): only before_agent_start fires, Turn 1 prefix stays identical.
    const userTurn2: RoamMessage = { role: "user", content: "Follow-up task 2", timestamp: 1500 };
    const apiRun2 = createMockHookApi("gen-2", "conv-main");
    const r2 = await bridge.beforeRequest({ messages: [userTurn1, userTurn2] }, apiRun2, undefined);
    assert.equal(calls.length, 3);
    assert.equal(r2?.messages[0]?.content, "Start task 1\n\n[SESSION-BRIEF-1]\n\n[TURN-1-SKILLS]");
    assert.equal(r2?.messages[1]?.content, "Follow-up task 2\n\n[TURN-2-DELTA]");

    // Switch env without installed binary + trigger compaction -> falls back to PATH `fireclick`.
    currentEnv = createMockEnv("local:mac", "/tmp/local-repo", null);
    bridge.beforeCompact("conv-main");

    const userTurn3: RoamMessage = {
      role: "user",
      content: "Continue after compact",
      timestamp: 2000,
    };
    const apiRun3 = createMockHookApi("gen-3", "conv-main");
    const r3 = await bridge.beforeRequest({ messages: [userTurn3] }, apiRun3, undefined);
    assert.equal(calls.length, 4);
    assert.deepEqual(calls[3]?.argv, ["fireclick", "--cwd", "/tmp/local-repo", "hook", "pi"]);
    const payload3 = JSON.parse(calls[3]?.stdin ?? "{}") as Record<string, unknown>;
    assert.equal(payload3["source"], "compact");
    assert.equal(r3?.messages[0]?.content, "Continue after compact\n\n[RESUMED AFTER COMPACT]");
  });

  it("handles asymmetric Turn-1 handshake failures, preserves compaction resets on transient failures, and invalidates memo on epoch bump", async () => {
    let failSessionStart = false;
    let failTurnStart = true;
    const seenPayloads: Array<Record<string, unknown>> = [];
    const env = createMockEnv("local:retry", "/tmp/ws", "/bin/fireclick-mock");

    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        let stdinBuf = "";
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write(data) {
            stdinBuf += typeof data === "string" ? data : new TextDecoder().decode(data);
          },
          closeStdin() {
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            seenPayloads.push(parsed);
            const ev = parsed["hook_event_name"];
            if (ev === "SessionStart" && failSessionStart) {
              resolveExit(1);
              return;
            }
            if (ev === "before_agent_start" && failTurnStart) {
              resolveExit(1);
              return;
            }
            const tag =
              ev === "SessionStart"
                ? "[S1-BRIEF]"
                : parsed["source"] === "compact"
                  ? "[COMPACT-RECOVERED]"
                  : "[TURN-OK]";
            options.onStdout(
              new TextEncoder().encode(
                JSON.stringify({ hookSpecificOutput: { additionalContext: tag } }),
              ),
            );
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };

    const bridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-retry",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => starter,
    });

    // Asymmetric case A: SessionStart succeeds, TurnStart fails -> retry preserves [S1-BRIEF] + merges [TURN-OK]!
    const apiA = createMockHookApi("gen-asym-a", "conv-asym-a");
    const msgA: RoamMessage = { role: "user", content: "Start A", timestamp: 3000 };
    const partialA = await bridge.beforeRequest({ messages: [msgA] }, apiA, undefined);
    assert.equal(partialA?.messages[0]?.content, "Start A\n\n[S1-BRIEF]");

    failTurnStart = false;
    const recoveredA = await bridge.beforeRequest({ messages: [msgA] }, apiA, undefined);
    assert.equal(
      recoveredA?.messages[0]?.content,
      "Start A\n\n[S1-BRIEF]\n\n[TURN-OK]",
      "retry after partial Turn-1 failure must preserve pending SessionStart brief",
    );

    // Asymmetric case A2: TurnStart succeeds, but durable api.memo() rejects -> pending SessionStart
    // context MUST still survive until a retry commits api.memo() cleanly!
    let rejectMemoOnce = true;
    const memosA2 = new Map<string, unknown>();
    const flakyMemoApi: RoamHookApiLike<undefined> = {
      taskId: "gen-flaky-memo",
      conversationId: "conv-flaky-memo",
      agent: async () => ({ model: { provider: "anthropic", modelId: "claude-sonnet-5" } }),
      memo: async (name: string, candidateOrCtx?: unknown, maybeCtx?: unknown) => {
        if (maybeCtx !== undefined || candidateOrCtx !== undefined) {
          if (rejectMemoOnce) {
            rejectMemoOnce = false;
            throw new Error("transient memo store unavailable");
          }
          if (!memosA2.has(name)) {
            memosA2.set(name, candidateOrCtx);
          }
        }
        return memosA2.get(name);
      },
    };
    const msgFlaky: RoamMessage = { role: "user", content: "Start flaky", timestamp: 3005 };
    const failOpenFlaky = await bridge.beforeRequest(
      { messages: [msgFlaky] },
      flakyMemoApi,
      undefined,
    );
    assert.equal(
      failOpenFlaky?.messages[0]?.content,
      "Start flaky\n\n[S1-BRIEF]\n\n[TURN-OK]",
      "api.memo write failure must fail open without breaking the turn",
    );
    const recoveredFlaky = await bridge.beforeRequest(
      { messages: [msgFlaky] },
      flakyMemoApi,
      undefined,
    );
    assert.equal(
      recoveredFlaky?.messages[0]?.content,
      "Start flaky\n\n[S1-BRIEF]\n\n[TURN-OK]",
      "pending SessionStart context must survive failed api.memo write",
    );

    // Asymmetric case B: SessionStart fails, TurnStart succeeds -> Turn 1 still delivers [TURN-OK]!
    failSessionStart = true;
    failTurnStart = false;
    const apiB = createMockHookApi("gen-asym-b", "conv-asym-b");
    const msgB: RoamMessage = { role: "user", content: "Start B", timestamp: 3001 };
    const resB = await bridge.beforeRequest({ messages: [msgB] }, apiB, undefined);
    assert.equal(resB?.messages[0]?.content, "Start B\n\n[TURN-OK]");

    // Compaction reset durability across transient failure + epoch bump.
    failSessionStart = false;
    failTurnStart = true;
    const apiC = createMockHookApi("gen-compact", "conv-asym-a");
    const msgC: RoamMessage = { role: "user", content: "Resume work", timestamp: 3002 };
    bridge.beforeCompact("conv-asym-a");
    const failedCompact = await bridge.beforeRequest({ messages: [msgC] }, apiC, undefined);
    assert.equal(failedCompact, undefined);

    failTurnStart = false;
    const recoveredCompact = await bridge.beforeRequest({ messages: [msgC] }, apiC, undefined);
    const recContent = recoveredCompact?.messages[0]?.content;
    assert.equal(typeof recContent, "string");
    assert.match(typeof recContent === "string" ? recContent : "", /\[COMPACT-RECOVERED\]/);

    const countBeforeBump = seenPayloads.length;
    bridge.beforeCompact("conv-asym-a");
    const afterSecondCompact = await bridge.beforeRequest({ messages: [msgC] }, apiC, undefined);
    assert.ok(seenPayloads.length > countBeforeBump, "epoch bump must bypass stale epoch memo");
    const secondContent = afterSecondCompact?.messages[0]?.content;
    assert.equal(typeof secondContent, "string");
    assert.match(typeof secondContent === "string" ? secondContent : "", /\[COMPACT-RECOVERED\]/);
  });

  it("expires positive binary cache after TTL and invalidates/retries once when cached binary fails to launch", async () => {
    let fakeNow = 10_000;
    let fileInfoCalls = 0;
    let currentInstalledPath: string | null = "/opt/v1/fireclick";
    let failV1Start = false;
    const launchedBins: string[] = [];

    const env: RoamExecutionEnv<undefined> = {
      id: "ssh:ttl-box",
      cwd: "/srv/repo",
      absolutePath: async () => ({
        ok: true,
        value: currentInstalledPath ?? "/opt/missing/fireclick",
      }),
      fileInfo: async (path) => {
        fileInfoCalls += 1;
        if (currentInstalledPath !== null && path === currentInstalledPath) {
          return { ok: true, value: { kind: "file" } };
        }
        return { ok: false, error: new Error("ENOENT") };
      },
    };

    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        const bin = options.argv[0] ?? "";
        launchedBins.push(bin);
        if (failV1Start && bin === "/opt/v1/fireclick") {
          throw new Error("ENOENT: binary moved");
        }
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write() {},
          closeStdin() {
            options.onStdout(new TextEncoder().encode(JSON.stringify({ ok: true })));
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };

    const bridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-ttl",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => starter,
      now: () => fakeNow,
    });

    assert.deepEqual(
      await bridge.invokeHook("c1", { hook_event_name: "tool_call" }, 500, undefined),
      { ok: true },
    );
    assert.deepEqual(
      await bridge.invokeHook("c1", { hook_event_name: "tool_call" }, 500, undefined),
      { ok: true },
    );
    assert.equal(fileInfoCalls, 1);

    fakeNow += 60_000 + 1;
    assert.deepEqual(
      await bridge.invokeHook("c1", { hook_event_name: "tool_call" }, 500, undefined),
      { ok: true },
    );
    assert.equal(fileInfoCalls, 2);

    failV1Start = true;
    currentInstalledPath = null;
    const recovered = await bridge.invokeHook(
      "c1",
      { hook_event_name: "tool_call" },
      500,
      undefined,
    );
    assert.deepEqual(recovered, { ok: true });
    assert.deepEqual(launchedBins.slice(-2), ["/opt/v1/fireclick", "fireclick"]);
  });

  it("enforces one end-to-end deadline with withCancel across stalled resolveEnv, fileInfo, and late-resolving start()", async () => {
    let cancelCount = 0;
    const stalledResolveBridge = new FireclickRoamBridge<{ aborted: boolean }>({
      sessionId: "sess-to-1",
      memoKey: "fireclick.harness.turn-brief",
      withCancel: (ctx) => ({
        context: ctx,
        cancel: () => {
          cancelCount += 1;
          ctx.aborted = true;
        },
      }),
      resolveEnv: async () => new Promise(() => {}),
      getStarter: () => ({
        start: async () => {
          throw new Error("should not reach start");
        },
      }),
    });
    const ctx1 = { aborted: false };
    const res1 = await stalledResolveBridge.invokeHook("c1", {}, 40, ctx1);
    assert.equal(res1, null);
    assert.equal(ctx1.aborted, true);
    assert.equal(cancelCount, 1);

    const stalledFileInfoEnv: RoamExecutionEnv<{ aborted: boolean }> = {
      id: "ssh:stall-stat",
      cwd: "/tmp/ws",
      absolutePath: async () => ({ ok: true, value: "/bin/fc" }),
      fileInfo: async () => new Promise(() => {}),
    };
    const stalledFileInfoBridge = new FireclickRoamBridge<{ aborted: boolean }>({
      sessionId: "sess-to-2",
      memoKey: "fireclick.harness.turn-brief",
      withCancel: (ctx) => ({
        context: ctx,
        cancel: () => {
          ctx.aborted = true;
        },
      }),
      resolveEnv: async () => stalledFileInfoEnv,
      getStarter: () => ({
        start: async () => {
          throw new Error("should not reach start");
        },
      }),
    });
    const ctx2 = { aborted: false };
    const res2 = await stalledFileInfoBridge.invokeHook("c1", {}, 40, ctx2);
    assert.equal(res2, null);
    assert.equal(ctx2.aborted, true);

    let resolveLateStart!: (proc: RoamMachineProcess) => void;
    let lateProcClosed = false;
    const stalledStartBridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-to-3",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => createMockEnv("local:late-start", "/tmp/ws", "/bin/fc"),
      getStarter: () => ({
        start: () =>
          new Promise<RoamMachineProcess>((res) => {
            resolveLateStart = res;
          }),
      }),
    });
    const res3 = await stalledStartBridge.invokeHook("c1", {}, 40, undefined);
    assert.equal(res3, null);
    resolveLateStart({
      write() {},
      closeStdin() {},
      close() {
        lateProcClosed = true;
      },
      exited: new Promise(() => {}),
    });
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(lateProcClosed, true);
  });

  it("paginates onRunEnd with strict durable archive acknowledgment, handles empty continuation pages, and never finalizes prematurely", async () => {
    const dispatched: Array<Record<string, unknown>> = [];
    let failEventId: string | null = null;
    let ackOverrideEventId: string | null = null;
    let ackOverrideBody: Record<string, unknown> = {};
    const env = createMockEnv("local:pages", "/tmp/ws", "/bin/fc");
    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        let stdinBuf = "";
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write(data) {
            stdinBuf += typeof data === "string" ? data : new TextDecoder().decode(data);
          },
          closeStdin() {
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            dispatched.push(parsed);
            if (parsed["event_id"] === failEventId) {
              resolveExit(1);
              return;
            }
            const reply =
              parsed["event_id"] === ackOverrideEventId
                ? ackOverrideBody
                : { fireclick_archive_ack: "committed" };
            options.onStdout(new TextEncoder().encode(JSON.stringify(reply)));
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };

    const bridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-pages",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => starter,
    });

    const allEntries: RoamEntryRecord[] = [];
    for (let i = 1; i <= 250; i += 1) {
      allEntries.push(
        i % 2 === 1
          ? {
              id: `e${String(i)}`,
              kind: "pi.user",
              model: [{ role: "user", content: `prompt-${String(i)}`, timestamp: i }],
            }
          : {
              id: `e${String(i)}`,
              kind: "pi.assistant",
              model: [
                {
                  role: "assistant",
                  content: [{ type: "text", text: `answer-${String(i)}` }],
                  timestamp: i,
                },
              ],
            },
      );
    }

    let throwOnPage3 = false;
    let insertEmptyContinuationPage = false;
    const runEndApi: RoamRunEndApiLike<undefined, string, RoamId, string> = {
      conversationId: "conv-pages",
      entries: async (_query, limit, cursor) => {
        if (insertEmptyContinuationPage && cursor === "100") {
          return { items: [], next: "100-real" };
        }
        const start = cursor === "100-real" ? 100 : cursor !== undefined ? Number(cursor) : 0;
        if (throwOnPage3 && start >= 200) {
          throw new Error("transient storage failure");
        }
        const slice = allEntries.slice(start, start + limit);
        const nextIdx = start + slice.length;
        return {
          items: slice,
          next: nextIdx < allEntries.length ? String(nextIdx) : undefined,
        };
      },
    };

    // 1. Complete 250-entry run (even with an empty continuation page in the middle!) -> 3 batches,
    //    intermediate pages marked `archive_only: true`, final page carries `answer-250`.
    insertEmptyContinuationPage = true;
    await bridge.onRunEnd(
      { kind: "answered", taskId: "gen-250", first: "e1", last: "e250" },
      runEndApi,
      undefined,
    );
    insertEmptyContinuationPage = false;
    assert.equal(dispatched.length, 3);
    assert.equal(dispatched[0]?.["generation_id"], "gen-250");
    assert.equal(dispatched[0]?.["event_id"], "pi-roam-run-end-gen-250");
    assert.equal(dispatched[0]?.["archive_only"], true);
    assert.equal(dispatched[0]?.["require_archive_ack"], true);
    assert.equal(dispatched[0]?.["last_assistant_message"], "");
    assert.equal(dispatched[1]?.["generation_id"], "gen-250");
    assert.equal(dispatched[1]?.["event_id"], "pi-roam-run-end-gen-250-p1");
    assert.equal(dispatched[1]?.["archive_only"], true);
    assert.equal(dispatched[1]?.["last_assistant_message"], "");
    assert.equal(dispatched[2]?.["generation_id"], "gen-250");
    assert.equal(dispatched[2]?.["event_id"], "pi-roam-run-end-gen-250-p2");
    assert.equal(dispatched[2]?.["archive_only"], undefined);
    assert.equal(dispatched[2]?.["last_assistant_message"], "answer-250");

    // 2. If batch 2 returns exit 0 with `{ fireclick_archive_ack: "failed" }` (or missing ack `{}`),
    //    batch 3 MUST NOT be dispatched!
    dispatched.length = 0;
    ackOverrideEventId = "pi-roam-run-end-gen-db-fail-p1";
    ackOverrideBody = { fireclick_archive_ack: "failed" };
    await bridge.onRunEnd(
      { kind: "answered", taskId: "gen-db-fail", first: "e1", last: "e250" },
      runEndApi,
      undefined,
    );
    assert.deepEqual(
      dispatched.map((b) => b["event_id"]),
      ["pi-roam-run-end-gen-db-fail", "pi-roam-run-end-gen-db-fail-p1"],
      "must halt immediately on fireclick_archive_ack=failed even with exit code 0",
    );

    dispatched.length = 0;
    ackOverrideEventId = "pi-roam-run-end-gen-no-ack-p1";
    ackOverrideBody = {};
    await bridge.onRunEnd(
      { kind: "answered", taskId: "gen-no-ack", first: "e1", last: "e250" },
      runEndApi,
      undefined,
    );
    assert.deepEqual(
      dispatched.map((b) => b["event_id"]),
      ["pi-roam-run-end-gen-no-ack", "pi-roam-run-end-gen-no-ack-p1"],
      "must halt immediately when exit 0 lacks explicit durable archive ack",
    );
    ackOverrideEventId = null;

    // 3. Transport failure (exit 1) also halts immediately.
    dispatched.length = 0;
    failEventId = "pi-roam-run-end-gen-fail-p1";
    await bridge.onRunEnd(
      { kind: "answered", taskId: "gen-fail", first: "e1", last: "e250" },
      runEndApi,
      undefined,
    );
    assert.deepEqual(
      dispatched.map((b) => b["event_id"]),
      ["pi-roam-run-end-gen-fail", "pi-roam-run-end-gen-fail-p1"],
    );

    // 4. If pagination throws on page 3, fetched prefix is flushed with archive_only=true and empty last_assistant_message!
    dispatched.length = 0;
    failEventId = null;
    throwOnPage3 = true;
    await bridge.onRunEnd(
      { kind: "answered", taskId: "gen-throw", first: "e1", last: "e250" },
      runEndApi,
      undefined,
    );
    assert.equal(dispatched.length, 2);
    assert.equal(dispatched[1]?.["archive_only"], true);
    assert.equal(
      dispatched[1]?.["last_assistant_message"],
      "",
      "incomplete pagination must never finalize last_assistant_message prematurely",
    );
  });

  it("enforces PreToolUse blocks, bubbles & deduplicates/caps nested Code Mode notices, skips aborts, and cleans up timeouts", async () => {
    const calls: RecordedProcessCall[] = [];
    let closedTimedOut = false;
    const env = createMockEnv("local:test", "/tmp/ws", "/bin/fireclick-mock");

    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (targetEnv, options) => {
        let stdinBuf = "";
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write(data) {
            stdinBuf += typeof data === "string" ? data : new TextDecoder().decode(data);
          },
          closeStdin() {
            calls.push({
              envId: targetEnv.id,
              cwd: targetEnv.cwd,
              argv: options.argv,
              stdin: stdinBuf,
            });
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            const toolInput = (parsed["tool_input"] ?? {}) as Record<string, unknown>;
            if (toolInput["path"] === "hang.ts") {
              return;
            }
            if (parsed["hookEventName"] === "PreToolUse" && toolInput["path"] === "frozen.ts") {
              options.onStdout(
                new TextEncoder().encode(
                  JSON.stringify({
                    hookSpecificOutput: {
                      permissionDecision: "deny",
                      permissionDecisionReason: "frozen.ts is locked by human rule",
                    },
                  }),
                ),
              );
              resolveExit(0);
              return;
            }
            if (parsed["hookEventName"] === "PostToolUse" && toolInput["path"] === "inner.rs") {
              options.onStdout(
                new TextEncoder().encode(
                  JSON.stringify({
                    hookSpecificOutput: {
                      additionalContext:
                        '<skill_context name="rust-stack">use Result</skill_context>',
                    },
                  }),
                ),
              );
              resolveExit(0);
              return;
            }
            if (
              parsed["hookEventName"] === "PostToolUse" &&
              typeof toolInput["noticeTag"] === "string"
            ) {
              options.onStdout(
                new TextEncoder().encode(
                  JSON.stringify({
                    hookSpecificOutput: {
                      additionalContext: `[notice-${toolInput["noticeTag"]}]`,
                    },
                  }),
                ),
              );
              resolveExit(0);
              return;
            }
            resolveExit(0);
          },
          close() {
            closedTimedOut = true;
            resolveExit(-1);
          },
          exited,
        };
      },
    };

    const bridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-tools",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => starter,
      timeouts: { beforeToolMs: 60 },
    });
    const api = createMockHookApi("tool-1", "conv-1");

    assert.equal(
      await bridge.beforeTool(
        { id: "c0", name: "read", arguments: { path: "a.ts" } },
        api,
        undefined,
      ),
      undefined,
    );
    assert.equal(
      await bridge.beforeTool({ id: "c1", name: "fc_batch", arguments: {} }, api, undefined),
      undefined,
    );
    assert.equal(calls.length, 0);

    const blocked = await bridge.beforeTool(
      { id: "c2", name: "edit", arguments: { path: "frozen.ts" } },
      api,
      undefined,
    );
    assert.deepEqual(blocked, { block: "frozen.ts is locked by human rule" });

    for (let i = 0; i < 2; i += 1) {
      const innerRes = await bridge.afterTool(
        {
          id: `inner-dup-${String(i)}`,
          name: "edit",
          arguments: { path: "inner.rs" },
          parent: { taskId: "cm-task", callId: "cm-outer" },
        },
        { output: [{ type: "text", text: "ok" }] },
        api,
        undefined,
      );
      assert.equal(innerRes, undefined);
    }
    for (let i = 0; i < 20; i += 1) {
      await bridge.afterTool(
        {
          id: `inner-many-${String(i)}`,
          name: "edit",
          arguments: { noticeTag: String(i) },
          parent: { taskId: "cm-task", callId: "cm-outer" },
        },
        { output: [{ type: "text", text: "ok" }] },
        api,
        undefined,
      );
    }

    const outerRes = await bridge.afterTool(
      { id: "cm-outer", name: "codemode", arguments: {} },
      { output: [{ type: "text", text: "script finished" }] } satisfies RoamToolExecutionResult,
      api,
      undefined,
    );
    assert.ok(outerRes !== undefined);
    const outerTexts = (outerRes.output ?? [])
      .filter((b): b is { readonly type: "text"; readonly text: string } => b.type === "text")
      .map((b) => b.text)
      .join("\n");
    const rustMatches = outerTexts.match(/rust-stack/g) ?? [];
    assert.equal(rustMatches.length, 1);
    assert.doesNotMatch(outerTexts, /\[notice-19\]/);
    assert.ok(outerTexts.length <= 32 * 1024 + 64);

    const callsBeforeAbort = calls.length;
    const abortedRes = await bridge.afterTool(
      { id: "c-abort", name: "bash", arguments: { command: "sleep 10" } },
      {
        isError: true,
        diagnostics: [{ severity: "error", message: "aborted", code: "aborted" }],
      },
      api,
      undefined,
    );
    assert.equal(abortedRes, undefined);
    assert.equal(calls.length, callsBeforeAbort);

    const timedOutRes = await bridge.beforeTool(
      { id: "c-hang", name: "edit", arguments: { path: "hang.ts" } },
      api,
      undefined,
    );
    assert.equal(timedOutRes, undefined);
    assert.equal(closedTimedOut, true);
  });

  it("evicts truly least-recently-used conversations once >64 are tracked", async () => {
    const eventsByConv = new Map<string, string[]>();
    const env = createMockEnv("local:lru", "/tmp/ws", "/bin/fc");
    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        let stdinBuf = "";
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write(data) {
            stdinBuf += typeof data === "string" ? data : new TextDecoder().decode(data);
          },
          closeStdin() {
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            const sid = typeof parsed["session_id"] === "string" ? parsed["session_id"] : "";
            const ev =
              typeof parsed["hook_event_name"] === "string" ? parsed["hook_event_name"] : "";
            const list = eventsByConv.get(sid) ?? [];
            list.push(ev);
            eventsByConv.set(sid, list);
            options.onStdout(
              new TextEncoder().encode(
                JSON.stringify({ hookSpecificOutput: { additionalContext: `[brief-${sid}]` } }),
              ),
            );
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };
    const bridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-lru",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => starter,
    });

    // Insert conv-0..conv-63, then refresh conv-0 via a read/follow-up turn so conv-1 is oldest!
    for (let i = 0; i < 64; i += 1) {
      await bridge.beforeRequest(
        { messages: [{ role: "user", content: `msg-${String(i)}`, timestamp: i }] },
        createMockHookApi(`gen-${String(i)}`, `conv-${String(i)}`),
        undefined,
      );
    }
    await bridge.beforeRequest(
      { messages: [{ role: "user", content: "touch-0", timestamp: 500 }] },
      createMockHookApi("gen-touch-0", "conv-0"),
      undefined,
    );
    // Insert conv-64 -> should evict conv-1 (least recently used), NOT conv-0!
    await bridge.beforeRequest(
      { messages: [{ role: "user", content: "msg-64", timestamp: 501 }] },
      createMockHookApi("gen-64", "conv-64"),
      undefined,
    );

    const sid0 = formatRoamSessionId("sess-lru", "conv-0");
    const sid1 = formatRoamSessionId("sess-lru", "conv-1");
    const before0 = (eventsByConv.get(sid0) ?? []).length;
    const before1 = (eventsByConv.get(sid1) ?? []).length;

    await bridge.beforeRequest(
      { messages: [{ role: "user", content: "check-0", timestamp: 900 }] },
      createMockHookApi("gen-check-0", "conv-0"),
      undefined,
    );
    await bridge.beforeRequest(
      { messages: [{ role: "user", content: "check-1", timestamp: 901 }] },
      createMockHookApi("gen-check-1", "conv-1"),
      undefined,
    );

    assert.deepEqual(
      (eventsByConv.get(sid0) ?? []).slice(before0),
      ["before_agent_start"],
      "recently accessed conv-0 must stay warm in LRU",
    );
    assert.deepEqual(
      (eventsByConv.get(sid1) ?? []).slice(before1),
      ["SessionStart", "before_agent_start"],
      "least-recently-used conv-1 must be evicted",
    );
  });

  it("executes end-to-end against real compiled fireclick binary & SQLite (SessionStart fingerprint, split UTF-8, nested lone-surrogate wire safety, exact boundary, L2 read-back, and 3-page failure/replay ordering)", async () => {
    const fcBin = resolveCompiledFireclickBinary();
    const tmp = mkdtempSync(join(tmpdir(), "fc-pi-roam-e2e-"));
    try {
      const repo = join(tmp, "repo");
      const fcHome = join(tmp, "fc-home");
      mkdirSync(join(repo, "src"), { recursive: true });
      mkdirSync(fcHome, { recursive: true });
      writeFileSync(
        join(repo, "Cargo.toml"),
        '[package]\nname = "roam-demo"\nversion = "0.1.0"\nedition = "2024"\n',
      );
      writeFileSync(join(repo, "src/locked.ts"), "export const secret = 1;\n");
      writeFileSync(join(repo, "src/open.ts"), "export const ok = 1;\n");

      const gitInit = spawnSync("git", ["init", "-q"], { cwd: repo, encoding: "utf8" });
      assert.equal(gitInit.status, 0, gitInit.stderr);
      spawnSync("git", ["config", "user.email", "test@example.com"], { cwd: repo });
      spawnSync("git", ["config", "user.name", "Test"], { cwd: repo });
      spawnSync("git", ["add", "."], { cwd: repo });
      spawnSync("git", ["commit", "-q", "-m", "init"], { cwd: repo });

      const envVars: NodeJS.ProcessEnv = {
        ...process.env,
        FIRECLICK_HOME: fcHome,
        FIRECLICK_NO_BG_WORKERS: "1",
      };
      for (const k of [
        "FIRECLICK_SUBPROCESS",
        "FIRECLICK_HARNESS",
        "CLAUDECODE",
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_SANDBOX",
        "CODEX_THREAD_ID",
        "GROK_SESSION_ID",
        "PI_SESSION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
      ]) {
        delete envVars[k];
      }

      // Include multi-byte UTF-8 (emoji + CJK + em-dash) in the rule title to prove split-chunk stdout decoding!
      const multibyteRuleTitle = "Do not modify locked config — 保護 🚀";
      const seedRes = spawnSync(
        fcBin,
        [
          "--cwd",
          repo,
          "kb",
          "record",
          "--kind",
          "rule",
          "--title",
          multibyteRuleTitle,
          "--body",
          "Never edit src/locked.ts without explicit release approval.",
          "--authority",
          "human_decided",
          "--rule-effect",
          "block",
          "--freeze-paths",
          "--anchor",
          "file:src/locked.ts",
          "--source-quote",
          "Never edit src/locked.ts",
        ],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(seedRes.status, 0, `seed failed: ${seedRes.stderr}`);

      const observedLiveRuns: Array<{
        readonly stdin: string;
        readonly stdout: string;
        readonly exitCode: number;
      }> = [];
      const liveStarter: RoamMachineProcessStarter<undefined> = {
        start: async (env, options) => {
          const [cmd, ...args] = options.argv;
          assert.ok(cmd !== undefined);
          let stdinRec = "";
          const stdoutRecChunks: Buffer[] = [];
          const child = spawn(cmd, args, {
            cwd: env.cwd,
            env: { ...envVars, ...options.env },
            stdio: ["pipe", "pipe", "pipe"],
          });
          child.stdout.on("data", (chunk: Buffer) => {
            stdoutRecChunks.push(Buffer.from(chunk));
            // Emit 2-byte slices to split 3-byte CJK & 4-byte emoji UTF-8 sequences across chunks!
            for (let i = 0; i < chunk.length; i += 2) {
              options.onStdout(new Uint8Array(chunk.subarray(i, Math.min(i + 2, chunk.length))));
            }
          });
          child.stderr.on("data", (chunk: Buffer) => options.onStderr?.(new Uint8Array(chunk)));
          const exited = new Promise<number>((res, rej) => {
            child.once("error", rej);
            child.once("close", (code) => {
              const exitCode = code ?? -1;
              observedLiveRuns.push({
                stdin: stdinRec,
                stdout: Buffer.concat(stdoutRecChunks).toString("utf8").trim(),
                exitCode,
              });
              res(exitCode);
            });
          });
          return {
            write(data) {
              stdinRec += typeof data === "string" ? data : new TextDecoder().decode(data);
              child.stdin.write(data);
            },
            closeStdin() {
              child.stdin.end();
            },
            close() {
              child.kill("SIGTERM");
            },
            exited,
          };
        },
      };

      const env = createMockEnv("local:live-test", repo, fcBin);
      const bridge = new FireclickRoamBridge<undefined>({
        sessionId: "roam-live-1",
        memoKey: "fireclick.harness.turn-brief",
        resolveEnv: async () => env,
        getStarter: () => liveStarter,
      });
      const api = createMockHookApi("gen-live-1", "conv-live");

      // 1. Turn 1 beforeRequest runs SessionStart + before_agent_start; split 2-byte UTF-8 stdout
      //    must decode multi-byte `— 保護 🚀` intact!
      const req = await bridge.beforeRequest(
        { messages: [{ role: "user", content: "Inspect src/locked.ts 🚀", timestamp: 5000 }] },
        api,
        undefined,
      );
      assert.ok(req !== undefined, "expected real L0 brief injection");
      const reqContent = req.messages[0]?.content;
      assert.equal(typeof reqContent, "string");
      assert.ok(
        typeof reqContent === "string" && reqContent.includes(multibyteRuleTitle),
        `expected intact multi-byte UTF-8 rule title after 2-byte chunked stdout: ${String(reqContent)}`,
      );

      // Verify real Rust `SessionStart` persisted `workspace_stack_fingerprint`.
      const readHookStates = (): string[] => {
        const storesDir = join(fcHome, "stores");
        const out: string[] = [];
        for (const projEntry of readdirSync(storesDir)) {
          const projDir = join(storesDir, projEntry);
          for (const f of readdirSync(projDir)) {
            if (f.startsWith("hook-state-") && f.endsWith(".json")) {
              out.push(readFileSync(join(projDir, f), "utf8"));
            }
          }
        }
        return out;
      };
      assert.ok(
        readHookStates().some(
          (raw) => raw.includes("workspace_stack_fingerprint") && raw.includes("rust"),
        ),
        "Turn 1 SessionStart must persist workspace_stack_fingerprint in Rust hook state",
      );

      // 2. PreToolUse with a LONE SURROGATE inside nested `tool_input` MUST still parse cleanly in
      //    compiled Rust and enforce the real block on `src/locked.ts` (and return intact UTF-8)!
      const blocked = await bridge.beforeTool(
        {
          id: "tc-lock",
          name: "edit",
          arguments: { path: "src/locked.ts", note: `bad\uD83Darg` },
        },
        api,
        undefined,
      );
      assert.ok(blocked?.block !== undefined, "lone surrogate in tool_input must not bypass block");
      assert.ok(
        blocked.block.includes("保護 🚀") || blocked.block.includes("locked"),
        `expected intact multi-byte block reason: ${blocked.block}`,
      );

      // 3. PostToolUse with exact 16,383+emoji boundary AND lone surrogate in `tool_input` MUST
      //    parse cleanly in compiled Rust and record `src/open.ts` in persisted `edited_files`!
      const exactBoundary = `${"a".repeat(16_368)}🚀${"after".repeat(10)}`;
      await bridge.afterTool(
        { id: "tc-open", name: "edit", arguments: { path: "src/open.ts", bad: `x\uD83Dy` } },
        { output: [{ type: "text", text: exactBoundary }] },
        api,
        undefined,
      );
      assert.ok(
        readHookStates().some((raw) => raw.includes("src/open.ts")),
        "PostToolUse with lone surrogate & boundary emoji must parse in Rust and persist edited_files",
      );

      // 4. Positive control BEFORE onRunEnd: `sessions search` must return count === 0.
      const preSearch = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "sessions", "search", "unique-roam-l2-marker"],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(preSearch.status, 0, preSearch.stderr);
      const preParsed = JSON.parse(preSearch.stdout) as { count: number; hits: unknown[] };
      assert.equal(preParsed.count, 0);
      assert.equal(preParsed.hits.length, 0);

      // 5. onRunEnd with exact 16,383+emoji user boundary + nested lone surrogate inside toolCall.arguments!
      const runEndApi: RoamRunEndApiLike<undefined> = {
        conversationId: "conv-live",
        entries: async () => ({
          items: [
            {
              id: "e1",
              kind: "pi.user",
              model: [{ role: "user", content: exactBoundary, timestamp: 5000 }],
            },
            {
              id: "e2",
              kind: "pi.assistant",
              model: [
                {
                  role: "assistant",
                  content: [
                    {
                      type: "toolCall",
                      id: "tc-surrogate",
                      name: "edit",
                      arguments: { path: "src/open.ts", raw: `lone\uD83Dsurrogate` },
                    },
                    {
                      type: "text",
                      text: "Verified unique-roam-l2-marker locked config rule is enforced.",
                    },
                  ],
                  timestamp: 5001,
                },
              ],
            },
          ],
        }),
      };
      await bridge.onRunEnd(
        { kind: "answered", taskId: "gen-live-1", first: "e1", last: "e2" },
        runEndApi,
        undefined,
      );

      const expectedSessionId = formatRoamSessionId("roam-live-1", "conv-live");
      const postSearch = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "sessions", "search", "unique-roam-l2-marker"],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(postSearch.status, 0, postSearch.stderr);
      const postParsed = JSON.parse(postSearch.stdout) as {
        count: number;
        hits: Array<{ session_id?: string }>;
      };
      assert.ok(postParsed.count >= 1);
      assert.ok(postParsed.hits.some((h) => h.session_id === expectedSessionId));

      const readTurns = (sid: string): Array<{ role: string; content: string }> => {
        const res = spawnSync(fcBin, ["--cwd", repo, "--json", "sessions", "read", sid], {
          cwd: repo,
          env: envVars,
          encoding: "utf8",
        });
        assert.equal(res.status, 0, res.stderr);
        const parsed = JSON.parse(res.stdout) as {
          turns: Array<{ role: string; content: string }>;
        };
        return parsed.turns;
      };

      const turns1 = readTurns(expectedSessionId);
      assert.equal(turns1.length, 2);
      assert.match(turns1[0]?.content ?? "", /\.\.\.\[truncated\]$/);
      assert.match(turns1[1]?.content ?? "", /unique-roam-l2-marker/);

      // Idempotent replay with same taskId -> still 2 turns.
      await bridge.onRunEnd(
        { kind: "answered", taskId: "gen-live-1", first: "e1", last: "e2" },
        runEndApi,
        undefined,
      );
      assert.equal(readTurns(expectedSessionId).length, 2);

      // 6. Real SQLite write-failure + replay ordering proof (NOT a forced exit code — actual
      //    read-only SQLite DB inside the compiled Rust binary returning exit 0 + `fireclick_archive_ack: "failed"`!).
      const findSessionsDb = (): string => {
        const storesDir = join(fcHome, "stores");
        for (const projEntry of readdirSync(storesDir)) {
          const candidate = join(storesDir, projEntry, "sessions.db");
          try {
            statSync(candidate);
            return candidate;
          } catch {
            // continue
          }
        }
        throw new Error("sessions.db not found under FIRECLICK_HOME/stores");
      };

      const orderedEntries: RoamEntryRecord[] = [
        { id: "p1", kind: "pi.user", model: [{ role: "user", content: "turn-01", timestamp: 1 }] },
        {
          id: "p2",
          kind: "pi.assistant",
          model: [
            { role: "assistant", content: [{ type: "text", text: "turn-02" }], timestamp: 2 },
          ],
        },
        { id: "p3", kind: "pi.user", model: [{ role: "user", content: "turn-03", timestamp: 3 }] },
      ];
      const sessionsDbPath = findSessionsDb();
      const origModes = new Map<string, number>();
      for (const suffix of ["", "-wal", "-shm"]) {
        try {
          origModes.set(suffix, statSync(`${sessionsDbPath}${suffix}`).mode);
        } catch (err) {
          if ((err as NodeJS.ErrnoException).code !== "ENOENT") throw err;
        }
      }
      const fallbackMode = origModes.get("") ?? 0o644;
      const setSessionsDbReadOnly = (readOnly: boolean): void => {
        for (const suffix of ["", "-wal", "-shm"]) {
          const mode = readOnly ? 0o444 : (origModes.get(suffix) ?? fallbackMode);
          try {
            chmodSync(`${sessionsDbPath}${suffix}`, mode);
          } catch (err) {
            if ((err as NodeJS.ErrnoException).code !== "ENOENT") throw err;
          }
        }
      };
      let toggleReadOnlyBeforePage2 = true;
      const threePageApi: RoamRunEndApiLike<undefined, string, RoamId, string> = {
        conversationId: "conv-ordered",
        entries: async (_query, _limit, cursor) => {
          const idx = cursor !== undefined ? Number(cursor) : 0;
          // After page 1 has been committed, make `sessions.db` (+ WAL sidecars) read-only right before page 2 flushes!
          if (toggleReadOnlyBeforePage2 && idx === 2) {
            setSessionsDbReadOnly(true);
          }
          return {
            items: orderedEntries.slice(idx, idx + 1),
            next: idx + 1 < orderedEntries.length ? String(idx + 1) : undefined,
          };
        },
      };
      const orderedSessionId = formatRoamSessionId("roam-live-1", "conv-ordered");

      const runsBeforeDbFail = observedLiveRuns.length;
      try {
        await bridge.onRunEnd(
          { kind: "answered", taskId: "gen-ord", first: "p1", last: "p3" },
          threePageApi,
          undefined,
        );
      } finally {
        setSessionsDbReadOnly(false);
      }
      const failPhaseRuns = observedLiveRuns.slice(runsBeforeDbFail);
      assert.equal(
        failPhaseRuns.length,
        2,
        `expected exactly 2 subprocess calls (p0 committed, p1 failed -> p2 never spawned): ${JSON.stringify(failPhaseRuns)}`,
      );
      assert.equal(failPhaseRuns[0]?.exitCode, 0);
      assert.deepEqual(JSON.parse(failPhaseRuns[0]?.stdout ?? "{}"), {
        fireclick_archive_ack: "committed",
      });
      assert.equal(
        failPhaseRuns[1]?.exitCode,
        0,
        "degraded SQLite failure must prove exit-0 handling via fireclick_archive_ack=failed",
      );
      assert.deepEqual(JSON.parse(failPhaseRuns[1]?.stdout ?? "{}"), {
        fireclick_archive_ack: "failed",
      });
      const afterDbFail = readTurns(orderedSessionId);
      assert.deepEqual(
        afterDbFail.map((t) => t.content),
        ["turn-01"],
        "real SQLite write failure on page 2 must return fireclick_archive_ack=failed and halt before page 3",
      );

      // Replay with sessions.db writable -> all 3 pages commit in exact chronological order!
      toggleReadOnlyBeforePage2 = false;
      const runsBeforeReplay = observedLiveRuns.length;
      await bridge.onRunEnd(
        { kind: "answered", taskId: "gen-ord", first: "p1", last: "p3" },
        threePageApi,
        undefined,
      );
      const replayRuns = observedLiveRuns.slice(runsBeforeReplay);
      assert.equal(
        replayRuns.length,
        3,
        `expected exactly 3 subprocess calls during replay: ${JSON.stringify(replayRuns)}`,
      );
      assert.deepEqual(JSON.parse(replayRuns[0]?.stdout ?? "{}"), {
        fireclick_archive_ack: "already_committed",
      });
      assert.deepEqual(JSON.parse(replayRuns[1]?.stdout ?? "{}"), {
        fireclick_archive_ack: "committed",
      });
      assert.deepEqual(JSON.parse(replayRuns[2]?.stdout ?? "{}"), {
        fireclick_archive_ack: "committed",
      });
      const afterReplay = readTurns(orderedSessionId);
      assert.deepEqual(
        afterReplay.map((t) => t.content),
        ["turn-01", "turn-02", "turn-03"],
        "replay must commit remaining pages in strict chronological order without duplicates",
      );

      // 7. Real Gen A -> Gen B (unanswered Needs you) -> Gen A replay proof:
      //    replaying older Gen A MUST NOT retire Gen B's open decision!
      const genBApi: RoamRunEndApiLike<undefined> = {
        conversationId: "conv-live",
        entries: async () => ({
          items: [
            {
              id: "b1",
              kind: "pi.user",
              model: [{ role: "user", content: "Prepare release B", timestamp: 6000 }],
            },
            {
              id: "b2",
              kind: "pi.assistant",
              model: [
                {
                  role: "assistant",
                  content: [
                    {
                      type: "text",
                      text: "### Needs you\n1. **Approve live release cutover B?**\n   - A. Ship now.\n   - B. Hold.",
                    },
                  ],
                  timestamp: 6001,
                },
              ],
            },
          ],
        }),
      };
      await bridge.onRunEnd(
        { kind: "answered", taskId: "gen-live-2", first: "b1", last: "b2" },
        genBApi,
        undefined,
      );
      // Replay older Gen A (`gen-live-1`, which had no Needs you).
      await bridge.onRunEnd(
        { kind: "answered", taskId: "gen-live-1", first: "e1", last: "e2" },
        runEndApi,
        undefined,
      );
      const openDecSearch = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "kb", "query", "Approve live release cutover B"],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(openDecSearch.status, 0, openDecSearch.stderr);
      const decHits = JSON.parse(openDecSearch.stdout) as {
        entries: Array<{ title: string; open_decision: boolean; status: string }>;
      };
      assert.ok(
        decHits.entries.some(
          (e) =>
            e.title.includes("Approve live release cutover B") &&
            e.status === "active" &&
            e.open_decision === true,
        ),
        `replaying older Gen A Stop must preserve Gen B's open decision: ${openDecSearch.stdout}`,
      );

      // 8. R6-H3 + R7-H3 live control (both fresh AND cached-prompt sessions!):
      //    - `trimRustWhitespace` matches ALL 25 Unicode `White_Space` code points (including
      //      U+0085 NEXT LINE which ECMAScript `String.prototype.trim()` omits) plus U+FEFF;
      //    - Leading-whitespace + boundary emoji (`" ".repeat(16_383) + "🚀"`) stays preserved as `"🚀"`
      //      rather than clipping into whitespace-only empty text;
      //    - Thinking-only assistant, image-only user, ordinary whitespace toolResult, U+0085
      //      assistant text, and U+0085 toolResult (no toolName) on Page 1 spawn 0 subprocesses
      //      (never producing noop or fabricated cached-prompt turns!).
      const allRustWhitespace =
        "\t\n\v\f\r \u0085\u00A0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200A\u2028\u2029\u202F\u205F\u3000\uFEFF";
      assert.equal(trimRustWhitespace(allRustWhitespace), "");
      assert.equal(trimRustWhitespace("\u0085  ok  \u0085"), "ok");

      const whitespaceEmojiSanitized = sanitizeMessagesForStopHook([
        {
          id: "ws-1",
          kind: "pi.assistant",
          model: [
            {
              role: "assistant",
              content: [{ type: "text", text: `${" ".repeat(16_383)}🚀` }],
              timestamp: 6999,
            },
          ],
        },
        {
          id: "ws-2",
          kind: "pi.tool-result",
          model: [
            {
              role: "toolResult",
              content: [{ type: "text", text: "   \n\t\u0085  " }],
              timestamp: 6999,
            },
          ],
        },
        {
          id: "ws-3",
          kind: "pi.assistant",
          model: [
            {
              role: "assistant",
              content: [{ type: "text", text: "\u0085" }],
              timestamp: 6999,
            },
          ],
        },
      ]);
      assert.equal(whitespaceEmojiSanitized.messages.length, 1);
      assert.equal(whitespaceEmojiSanitized.lastAssistantMessage, "🚀");

      const thinkingPages: RoamEntryRecord[][] = [
        [
          {
            id: "th-1",
            kind: "pi.assistant",
            model: [
              {
                role: "assistant",
                content: [{ type: "thinking", thinking: "private chain of thought only" }],
                timestamp: 7000,
              },
            ],
          },
          {
            id: "th-nel-asst",
            kind: "pi.assistant",
            model: [
              {
                role: "assistant",
                content: [{ type: "text", text: "\u0085" }],
                timestamp: 7000,
              },
            ],
          },
          {
            id: "th-img",
            kind: "pi.user",
            model: [
              {
                role: "user",
                content: [{ type: "image", data: "AAAA", mimeType: "image/png" }],
                timestamp: 7001,
              },
            ],
          },
          {
            id: "th-ws-tr",
            kind: "pi.tool-result",
            model: [
              {
                role: "toolResult",
                content: [{ type: "text", text: "   \n   " }],
                timestamp: 7001,
              },
            ],
          },
          {
            id: "th-nel-tr",
            kind: "pi.tool-result",
            model: [
              {
                role: "toolResult",
                content: [{ type: "text", text: "\u0085" }],
                timestamp: 7001,
              },
            ],
          },
        ],
        [
          {
            id: "th-2",
            kind: "pi.user",
            model: [
              {
                role: "user",
                content: `${" ".repeat(16_383)}🚀 Real user turn after empty page`,
                timestamp: 7002,
              },
            ],
          },
        ],
        [
          {
            id: "th-3",
            kind: "pi.assistant",
            model: [
              {
                role: "assistant",
                content: [
                  {
                    type: "text",
                    text: "### Needs you\n1. **Approve thinking-page rollout?**\n   - A. Ship.",
                  },
                ],
                timestamp: 7003,
              },
            ],
          },
        ],
      ];
      // Prime a cached-prompt session via `beforeRequest` first to prove no synthetic fallback turn is fabricated!
      const cachedThinkingApi = createMockHookApi("gen-thinking-pre", "conv-thinking-cached");
      await bridge.beforeRequest(
        { messages: [{ role: "user", content: "Cached prompt sentinel", timestamp: 6900 }] },
        cachedThinkingApi,
        undefined,
      );
      for (const convId of ["conv-thinking-fresh", "conv-thinking-cached"]) {
        const thinkingApi: RoamRunEndApiLike<undefined, string, RoamId, string> = {
          conversationId: convId,
          entries: async (_query, _limit, cursor) => {
            const idx = cursor !== undefined ? Number(cursor) : 0;
            return {
              items: thinkingPages[idx] ?? [],
              next: idx + 1 < thinkingPages.length ? String(idx + 1) : undefined,
            };
          },
        };
        const runsBeforeThinking = observedLiveRuns.length;
        await bridge.onRunEnd(
          { kind: "answered", taskId: `gen-thinking-${convId}`, first: "th-1", last: "th-3" },
          thinkingApi,
          undefined,
        );
        const thinkingRuns = observedLiveRuns.slice(runsBeforeThinking);
        assert.equal(
          thinkingRuns.length,
          2,
          `empty page 1 (${convId}) must be skipped before batching (expected 2 subprocesses, got ${String(thinkingRuns.length)})`,
        );
        assert.deepEqual(JSON.parse(thinkingRuns[0]?.stdout ?? "{}"), {
          fireclick_archive_ack: "committed",
        });
        assert.deepEqual(JSON.parse(thinkingRuns[1]?.stdout ?? "{}"), {
          fireclick_archive_ack: "committed",
        });
        const thinkingSid = formatRoamSessionId("roam-live-1", convId);
        const thinkingTurns = readTurns(thinkingSid);
        assert.deepEqual(
          thinkingTurns.map((t) => t.content),
          [
            "🚀 Real user turn after empty page",
            "### Needs you\n1. **Approve thinking-page rollout?**\n   - A. Ship.",
          ],
          `empty page (${convId}) must not block subsequent pages or fabricate fallback turns`,
        );
      }
      const thinkingDecSearch = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "kb", "query", "Approve thinking-page rollout"],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(thinkingDecSearch.status, 0, thinkingDecSearch.stderr);
      const thinkingDecHits = JSON.parse(thinkingDecSearch.stdout) as {
        entries: Array<{ title: string; open_decision: boolean; status: string }>;
      };
      assert.equal(
        thinkingDecHits.entries.filter(
          (e) =>
            e.title.includes("Approve thinking-page rollout") &&
            e.status === "active" &&
            e.open_decision === true,
        ).length,
        1,
        `expected final Needs you decision captured cleanly without duplicates: ${thinkingDecSearch.stdout}`,
      );
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("classifies Pi Roam subagent roles and intersects Pareto candidates against live authenticated models", () => {
    // 1. Role classification precedence.
    assert.equal(
      classifyRoamSubagentRole({
        name: "impl-worker",
        task: "Implement OAuth refresh and check security edge cases",
      }),
      "executor",
    );
    assert.equal(
      classifyRoamSubagentRole({
        name: "check-diff",
        task: "Security audit of token validation",
        tools: ["read", "grep", "find"],
      }),
      "critic",
    );
    assert.equal(
      classifyRoamSubagentRole({
        name: "locate-callers",
        task: "Find every call site of loadConfig",
        tools: ["read", "grep", "find"],
      }),
      "scout",
    );
    assert.equal(
      classifyRoamSubagentRole({
        name: "live-verifier",
        task: "Run end-to-end tests against dev server",
      }),
      "verifier",
    );
    assert.equal(
      classifyRoamSubagentRole({
        name: "system-architect",
        task: "Design distributed storage schema",
      }),
      null,
    );
    assert.equal(
      classifyRoamSubagentRole({
        name: "fix-auth",
        task: "Patch retry jitter",
      }),
      "executor",
    );
    // Token-boundary regressions: incidental substrings MUST NOT misclassify workers.
    assert.equal(
      classifyRoamSubagentRole({
        name: "preview-worker",
        task: "Render preview pane",
      }),
      "executor",
    );
    assert.equal(
      classifyRoamSubagentRole({
        name: "implement-critical-fix",
        task: "Fix critical timeout",
      }),
      "executor",
    );
    assert.equal(
      classifyRoamSubagentRole({
        name: "leaderboard-ui",
        task: "Build leaderboard table",
      }),
      "executor",
    );

    // 2. Normalization & family inference helpers (3-way parity with Rust `normalize_model_key`).
    assert.equal(normalizeRoamModelKey("google/gemini-4-hydrogen:free"), "gemini-4-hydrogen");
    assert.equal(normalizeRoamModelKey("Gemini Helium (XHigh)"), "gemini-helium");
    for (const [raw, expected] of [
      ["Qwen 3.8 Max", "qwen3-8-max"],
      ["qwen/qwen3-8-27b", "qwen3-8-27b"],
      ["Qwen 3.8 27B", "qwen3-8-27b"],
      ["Mistral 5.0 Flash", "mistral-5-flash"],
      ["mistralai/mistral-5-flash", "mistral-5-flash"],
      ["Mistral 5.0 Nano", "mistral-5-nano"],
      ["mistralai/mistral-large-4.0", "mistral-large-4"],
      ["Tencent Hy4", "hy4"],
      ["tencent/hy4-flash", "hy4-flash"],
      ["Amazon Ergo", "ergo"],
      ["amazon/ergo-1.0", "ergo"],
    ] as const) {
      assert.equal(normalizeRoamModelKey(raw), expected, `Roam key mismatch for ${raw}`);
      assert.equal(normalizePiModelKey(raw), expected, `Pi key mismatch for ${raw}`);
    }
    assert.equal(normalizeRoamThinkingLevel("ultra"), "max");
    assert.equal(normalizeRoamThinkingLevel("none"), "off");
    assert.equal(inferRoamModelFamily("google-ai-ultra", "gemini-4-neon"), "google");
    assert.equal(inferRoamModelFamily("openrouter", "openai/gpt-6.3-astra"), "openai");
    assert.equal(isAutoRouteDisabledEnv({}), false);
    assert.equal(isAutoRouteDisabledEnv({ FIRECLICK_PI_ROAM_AUTOROUTE: "0" }), true);
    assert.equal(isAutoRouteDisabledEnv({ FIRECLICK_PI_ROAM_AUTOROUTE: "false" }), true);
    assert.equal(isAutoRouteDisabledEnv({ FIRECLICK_PI_ROAM_AUTOROUTE: "1" }), false);

    const available: RoamAvailableModel[] = [
      {
        provider: "google-ai-ultra",
        id: "gemini-4-neon",
        reasoning: true,
        cost: { input: 3.0, output: 15.0, cacheRead: 0.15 },
      },
      {
        provider: "openrouter",
        id: "google/gemini-helium",
        reasoning: true,
        cost: { input: 1.5, output: 7.5, cacheRead: 0.075 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-helium",
        reasoning: true,
        cost: { input: 1.5, output: 7.5, cacheRead: 0.075 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-3-8-flash",
        reasoning: false,
        cost: { input: 0.25, output: 1.5, cacheRead: 0.025 },
      },
      {
        provider: "openrouter",
        id: "openai/gpt-6.3-astra",
        reasoning: true,
        cost: { input: 8.0, output: 40.0, cacheRead: 0.4 },
      },
      {
        provider: "openai",
        id: "gpt-6.3-astra",
        reasoning: true,
        cost: { input: 8.0, output: 40.0, cacheRead: 0.4 },
      },
    ];

    // 3. Falls through unavailable recommended candidate to Pareto alternative, preferring parent provider.
    const openPolicy = { allowed_models: [], denied_models: [], allowed_families: [] };
    const execChoice = selectRoamModelChoiceFromRoute(
      {
        policy: openPolicy,
        recommended: {
          canonical_key: "gemini-4-hydrogen",
          family: "google",
          effort: "xhigh",
          sources: ["openrouter"],
        },
        alternatives: [
          {
            canonical_key: "gemini-helium",
            family: "google",
            effort: "xhigh",
            sources: ["openrouter"],
          },
        ],
      },
      "executor",
      available,
      { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
    );
    assert.deepEqual(execChoice, {
      provider: "google-ai-ultra",
      model: "gemini-helium",
      thinking: "xhigh",
    });

    // 4. Non-reasoning model clamps thinking to "off" (and honors custom clampThinkingLevel).
    const scoutChoice = selectRoamModelChoiceFromRoute(
      {
        policy: openPolicy,
        recommended: {
          canonical_key: "gemini-3-8-flash",
          family: "google",
          effort: "low",
          sources: ["openrouter"],
        },
        alternatives: [],
      },
      "scout",
      available,
      { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
    );
    assert.deepEqual(scoutChoice, {
      provider: "google-ai-ultra",
      model: "gemini-3-8-flash",
      thinking: "off",
    });

    // 5. Critic enforces cross-family separation and prefers direct provider over openrouter.
    const criticChoice = selectRoamModelChoiceFromRoute(
      {
        policy: openPolicy,
        recommended: {
          canonical_key: "gemini-4-neon",
          family: "google",
          effort: "high",
          sources: ["openrouter"],
        },
        alternatives: [
          {
            canonical_key: "gpt-6-3-astra",
            family: "openai",
            effort: "max",
            sources: ["openrouter"],
          },
        ],
      },
      "critic",
      available,
      { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      {
        clampThinkingLevel: (_m, lvl) => (lvl === "max" ? "high" : lvl),
      },
    );
    assert.deepEqual(criticChoice, {
      provider: "openai",
      model: "gpt-6.3-astra",
      thinking: "high",
    });

    // 6. Never upgrades a cheaper parent (`gemini-3-8-flash`) to a costlier executor (`gemini-helium`).
    const noUpgrade = selectRoamModelChoiceFromRoute(
      {
        policy: openPolicy,
        recommended: {
          canonical_key: "gemini-helium",
          family: "google",
          effort: "xhigh",
          sources: ["openrouter"],
        },
        alternatives: [],
      },
      "executor",
      available,
      { provider: "google-ai-ultra", modelId: "gemini-3-8-flash" },
    );
    assert.equal(noUpgrade, null);

    // 7. Skips models not offered by `getModel`.
    const filteredOut = selectRoamModelChoiceFromRoute(
      {
        policy: openPolicy,
        recommended: {
          canonical_key: "gemini-helium",
          family: "google",
          effort: "high",
          sources: ["openrouter"],
        },
        alternatives: [],
      },
      "executor",
      available,
      { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      {
        getModel: (p, id) =>
          p === "openrouter" && id === "google/gemini-helium"
            ? available.find((m) => m.provider === p && m.id === id)
            : undefined,
      },
    );
    assert.deepEqual(filteredOut, {
      provider: "openrouter",
      model: "google/gemini-helium",
      thinking: "high",
    });

    // 8. Mandatory validated policy: missing or malformed `policy` MUST fail closed (`null`),
    //    and concrete denials (`*preview*`, `openrouter/*`) reject matching concrete models!
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          recommended: {
            canonical_key: "gemini-helium",
            family: "google",
            effort: "xhigh",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "executor",
        available,
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "missing policy must fail closed",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: { denied_models: "openrouter/*", allowed_models: [], allowed_families: [] },
          recommended: {
            canonical_key: "gemini-helium",
            family: "google",
            effort: "xhigh",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "executor",
        available,
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "malformed non-array policy field must fail closed",
    );
    const previewOnlyPool: RoamAvailableModel[] = [
      {
        provider: "google-ai-ultra",
        id: "gemini-4-neon",
        reasoning: true,
        cost: { input: 3.0, output: 15.0, cacheRead: 0.15 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-helium-preview",
        reasoning: true,
        cost: { input: 1.5, output: 7.5, cacheRead: 0.075 },
      },
    ];
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          recommended: {
            canonical_key: "gemini-helium",
            family: "google",
            effort: "xhigh",
            sources: ["openrouter"],
          },
          alternatives: [],
          policy: { denied_models: ["*preview*"], allowed_models: [], allowed_families: [] },
        },
        "executor",
        previewOnlyPool,
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "policy denied_models=*preview* must reject concrete gemini-helium-preview",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          recommended: {
            canonical_key: "gemini-helium",
            family: "google",
            effort: "xhigh",
            sources: ["openrouter"],
          },
          alternatives: [],
          policy: { denied_models: ["openrouter/*"], allowed_models: [], allowed_families: [] },
        },
        "executor",
        [
          {
            provider: "openrouter",
            id: "google/gemini-helium",
            reasoning: true,
            cost: { input: 1.5, output: 7.5, cacheRead: 0.075 },
          },
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "provider-qualified denial openrouter/* must reject openrouter/google/gemini-helium",
    );

    // 9. Critic fails closed on missing/unknown parent AND 3-way family inference conformance
    //    between Pi Roam (`inferRoamModelFamily`) and Pi CLI (`inferPiModelFamily`) holds across
    //    Vertex, Bedrock prefixed IDs, nested OpenRouter conflicts, and direct-provider conflicts!
    const familyConformanceCases: ReadonlyArray<
      readonly [provider: string, modelId: string, expected: string]
    > = [
      ["anthropic", "claude-opus-5-6", "anthropic"],
      ["google-vertex", "claude-opus-5-6", "anthropic"],
      ["google-vertex", "gemini-4-neon", "google"],
      ["google-vertex", "publishers/anthropic/models/claude-opus-5-6", "anthropic"],
      ["amazon-bedrock", "us.anthropic.claude-sonnet-4-5-v1:0", "anthropic"],
      ["amazon-bedrock", "eu.meta.llama3-3-70b-instruct-v1:0", "meta"],
      ["amazon-bedrock", "us.amazon.nova-pro-v1:0", "other"],
      ["google", "claude-opus-5-6", "other"],
      ["deepseek", "claude-opus-5-6", "other"],
      ["anthropic", "gpt-6.3-astra", "other"],
      ["openai", "gemini-4-neon", "other"],
      ["openrouter", "deepseek/claude-opus-5-6", "other"],
      ["openrouter", "anthropic/claude-opus-5-6", "anthropic"],
      ["openrouter", "openai/gpt-6.3-astra", "openai"],
      ["openrouter", "google/gemini-helium", "google"],
      ["google-ai-ultra", "gemini-4-neon", "google"],
      ["google-ai-ultra", "custom-google-model", "google"],
      ["deepseek", "deepseek-r1", "deepseek"],
      ["x-ai", "grok-4", "xai"],
      ["agy", "Gemini Helium (XHigh)", "google"],
      ["agy", "Orchestrator (Neon)", "google"],
      ["agy", "pro (high)", "google"],
      ["google-vertex", "pro (xhigh)", "google"],
      ["deepseek", "flash_low", "other"],
      ["deepseek", "flash-lite_medium", "other"],
      ["anthropic", "flash (low)", "other"],
      ["agy", "claude-opus-5-6", "anthropic"],
      ["agy", "antigravity-claude-opus-5-6", "anthropic"],
      ["custom", "mystery-model", "other"],
      ["google-vertex", "mystery-model", "other"],
      ["qwen", "qwen3-coder", "qwen"],
      ["mistral", "codestral-latest", "mistral"],
      ["zhipu", "glm-5", "zhipu"],
      ["moonshot", "kimi-k2", "moonshot"],
      ["openai-codex", "gpt-6.3-astra", "openai"],
      ["google", "gemini-3-8-flash", "google"],
    ];
    for (const [prov, modelId, expected] of familyConformanceCases) {
      assert.equal(
        inferRoamModelFamily(prov, modelId),
        expected,
        `Roam family mismatch for ${prov}/${modelId}`,
      );
      assert.equal(
        inferPiModelFamily(prov, modelId),
        expected,
        `Pi CLI family mismatch for ${prov}/${modelId}`,
      );
    }
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "claude-fable-5",
            family: "anthropic",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "critic",
        [
          {
            provider: "anthropic",
            id: "claude-fable-5",
            reasoning: true,
            cost: { input: 5, output: 25, cacheRead: 0.5 },
          },
        ],
        { provider: "google-vertex", modelId: "claude-opus-5-6" },
      ),
      null,
      "Vertex-hosted Claude parent must NEVER receive an Anthropic Claude critic",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "gpt-6-3-astra",
            family: "openai",
            effort: "max",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "critic",
        available,
        undefined,
      ),
      null,
      "critic must fail closed when parent model is undefined",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "gpt-6-3-astra",
            family: "openai",
            effort: "max",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "critic",
        available,
        { provider: "custom", modelId: "mystery-model" },
      ),
      null,
      "critic must fail closed when parent family is unknown",
    );

    // 10. Strict zero-billing proof & unknown-parent billing guard:
    //     Rejects cacheWrite-only charges, incomplete `{ input: 0 }`, negative output rates,
    //     and metered switches when parent metadata is absent!
    const zeroSubParent: RoamAvailableModel = {
      provider: "google-ai-ultra",
      id: "gemini-4-neon",
      reasoning: true,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    };
    const hazardousCandidates: RoamAvailableModel[] = [
      {
        provider: "openrouter",
        id: "google/gemini-helium",
        reasoning: true,
        cost: { input: 15.0, output: 60.0, cacheRead: 1.5 },
      },
      {
        provider: "google",
        id: "gemini-helium",
        reasoning: true,
        cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 5.0 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-helium",
        reasoning: true,
        cost: { input: 0 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-helium",
        reasoning: true,
        cost: { input: 0, output: 0 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-helium",
        reasoning: true,
        cost: { input: 0, output: 0, cacheRead: 0 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-helium",
        reasoning: true,
        cost: { input: 0, output: 0, cacheWrite: 0 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-helium",
        reasoning: true,
        cost: { input: 0, output: -1 },
      },
      {
        provider: "google-ai-ultra",
        id: "gemini-helium",
        reasoning: true,
        cost: { input: Number.POSITIVE_INFINITY, output: 0, cacheRead: 0, cacheWrite: 0 },
      },
    ];
    for (const badCand of hazardousCandidates) {
      assert.equal(
        selectRoamModelChoiceFromRoute(
          {
            policy: openPolicy,
            recommended: {
              canonical_key: "gemini-helium",
              family: "google",
              effort: "xhigh",
              sources: ["openrouter"],
            },
            alternatives: [],
          },
          "executor",
          [zeroSubParent, badCand],
          { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
        ),
        null,
        `zero-cost parent must reject unsafe pricing candidate ${JSON.stringify(badCand.cost)}`,
      );
    }
    // Absent OR unpriced parent metadata must NEVER allow switching onto ANY metered model (even
    // same-provider!), permitting ONLY strictly proven all-4-zero candidates!
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "gemini-helium",
            family: "google",
            effort: "xhigh",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "executor",
        [
          {
            provider: "openrouter",
            id: "google/gemini-helium",
            reasoning: true,
            cost: { input: 1.5, output: 7.5, cacheRead: 0.075 },
          },
        ],
        undefined,
      ),
      null,
      "missing parent metadata must never auto-switch bounded worker onto metered OpenRouter",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "gemini-helium",
            family: "google",
            effort: "xhigh",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "executor",
        [
          {
            provider: "google-ai-ultra",
            id: "gemini-4-neon",
            reasoning: true,
          },
          {
            provider: "google-ai-ultra",
            id: "gemini-helium",
            reasoning: true,
            cost: { input: 1.5, output: 7.5, cacheRead: 0.075, cacheWrite: 0 },
          },
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "unknown parent pricing must reject paid same-provider upgrade",
    );
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "gemini-helium",
            family: "google",
            effort: "xhigh",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "executor",
        [
          {
            provider: "google-ai-ultra",
            id: "gemini-helium",
            reasoning: true,
            cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
          },
        ],
        undefined,
      ),
      {
        provider: "google-ai-ultra",
        model: "gemini-helium",
        thinking: "xhigh",
      },
      "unknown parent permits strictly proven all-4-zero candidate",
    );
    const zeroSubWithZeroHelium = selectRoamModelChoiceFromRoute(
      {
        policy: openPolicy,
        recommended: {
          canonical_key: "gemini-helium",
          family: "google",
          effort: "xhigh",
          sources: ["openrouter"],
        },
        alternatives: [],
      },
      "executor",
      [
        zeroSubParent,
        {
          provider: "google-ai-ultra",
          id: "gemini-helium",
          reasoning: true,
          cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
        },
      ],
      { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
    );
    assert.deepEqual(zeroSubWithZeroHelium, {
      provider: "google-ai-ultra",
      model: "gemini-helium",
      thinking: "xhigh",
    });

    // 11. `openrouter_alternatives` fallback: paid parent seamlessly falls back to top OpenRouter
    //     scout (`openrouter/deepseek/deepseek-v4.1-flash`) when in-family candidates aren't
    //     authenticated, while zero-cost subscription parent STILL refuses paid OpenRouter switches!
    const deepseekOr: RoamAvailableModel = {
      provider: "openrouter",
      id: "deepseek/deepseek-v4.1-flash",
      reasoning: true,
      cost: { input: 0.1, output: 0.4, cacheRead: 0.01, cacheWrite: 0.05 },
    };
    const routeWithOrAlts = {
      policy: openPolicy,
      recommended: {
        canonical_key: "gemini-3-8-flash",
        family: "google",
        effort: "low",
        sources: ["openrouter"],
      },
      alternatives: [],
      openrouter_alternatives: [
        {
          canonical_key: "deepseek-v4-1-flash",
          openrouter_id: "deepseek/deepseek-v4.1-flash",
          family: "deepseek",
          effort: "high",
          sources: ["openrouter"],
        },
      ],
    };
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        routeWithOrAlts,
        "scout",
        [
          {
            provider: "google-ai-ultra",
            id: "gemini-4-neon",
            reasoning: true,
            cost: { input: 3.0, output: 15.0, cacheRead: 0.15, cacheWrite: 0.5 },
          },
          deepseekOr,
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      {
        provider: "openrouter",
        model: "deepseek/deepseek-v4.1-flash",
        thinking: "high",
      },
      "paid parent falls back to openrouter_alternatives when in-family scout is absent",
    );
    // Under explicit `auto_cheap_cap_per_1m: 0.25`, a $0-marginal subscription parent
    // automatically allows authenticated ultra-cheap openrouter_alternatives (`deepseek-v4.1-flash`),
    // while still refusing expensive metered models (> $0.25/1M) AND refusing all paid models when
    // `auto_cheap_cap_per_1m` is 0 or omitted!
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        {
          ...routeWithOrAlts,
          policy: { ...openPolicy, auto_cheap_cap_per_1m: 0.25 },
        },
        "scout",
        [zeroSubParent, deepseekOr],
        {
          provider: "google-ai-ultra",
          modelId: "gemini-4-neon",
        },
      ),
      {
        provider: "openrouter",
        model: "deepseek/deepseek-v4.1-flash",
        thinking: "high",
      },
      "zero-cost subscription parent auto-allows authenticated ultra-cheap openrouter_alternatives without opt-in",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(routeWithOrAlts, "scout", [zeroSubParent, deepseekOr], {
        provider: "google-ai-ultra",
        modelId: "gemini-4-neon",
      }),
      null,
      "omitted auto_cheap_cap_per_1m must default to 0 (strict fail-closed under $0 parent)",
    );
    const expensiveOrAlt: RoamAvailableModel = {
      provider: "openrouter",
      id: "deepseek/deepseek-v4.1-flash",
      reasoning: true,
      cost: { input: 2.0, output: 10.0, cacheRead: 0.2, cacheWrite: 0.5 },
    };
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          ...routeWithOrAlts,
          policy: { ...openPolicy, auto_cheap_cap_per_1m: 0.25 },
        },
        "scout",
        [zeroSubParent, expensiveOrAlt],
        {
          provider: "google-ai-ultra",
          modelId: "gemini-4-neon",
        },
      ),
      null,
      "zero-cost subscription parent must still refuse expensive metered openrouter_alternatives (> cap)",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          ...routeWithOrAlts,
          policy: { ...openPolicy, auto_cheap_cap_per_1m: 0 },
        },
        "scout",
        [zeroSubParent, deepseekOr],
        {
          provider: "google-ai-ultra",
          modelId: "gemini-4-neon",
        },
      ),
      null,
      "auto_cheap_cap_per_1m=0 must refuse even ultra-cheap paid openrouter_alternatives under zero-cost parent",
    );

    // 12. Round 1 validator regression guards (H1, M1, M4, L3, L4):
    //     - M4: GA `mistral-large-4-0` beats preview `mistral-large-4-0-preview` for canonical `mistral-large-4`.
    const mistralRoute = {
      policy: openPolicy,
      recommended: {
        canonical_key: "mistral-large-4",
        openrouter_id: "mistralai/mistral-large-4.0",
        family: "mistral",
        effort: "high",
        sources: ["openrouter"],
      },
      alternatives: [],
    };
    const mistralGaVsPreview = selectRoamModelChoiceFromRoute(
      mistralRoute,
      "executor",
      [
        {
          provider: "google-ai-ultra",
          id: "gemini-4-neon",
          reasoning: true,
          cost: { input: 3.0, output: 15.0, cacheRead: 0.15, cacheWrite: 0.5 },
        },
        {
          provider: "mistral",
          id: "mistral-large-4-0-preview",
          reasoning: true,
          cost: { input: 0.5, output: 1.5, cacheRead: 0.05, cacheWrite: 0.1 },
        },
        {
          provider: "openrouter",
          id: "mistralai/mistral-large-4.0",
          reasoning: true,
          cost: { input: 0.5, output: 1.5, cacheRead: 0.05, cacheWrite: 0.1 },
        },
      ],
      { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
    );
    assert.deepEqual(
      mistralGaVsPreview,
      {
        provider: "openrouter",
        model: "mistralai/mistral-large-4.0",
        thinking: "high",
      },
      "M4: GA mistralai/mistral-large-4.0 must beat mistral-large-4-0-preview",
    );

    //     - M1: Pre-alias denial `denied_models = ["ergo-1-0"]` rejects `openrouter/amazon/ergo-1.0`.
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: { allowed_models: [], denied_models: ["ergo-1-0"], allowed_families: [] },
          recommended: {
            canonical_key: "ergo",
            openrouter_id: "amazon/ergo-1.0",
            family: "other",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "scout",
        [
          {
            provider: "google-ai-ultra",
            id: "gemini-4-neon",
            reasoning: true,
            cost: { input: 3.0, output: 15.0, cacheRead: 0.15, cacheWrite: 0.5 },
          },
          {
            provider: "openrouter",
            id: "amazon/ergo-1.0",
            reasoning: true,
            cost: { input: 0.1, output: 0.4, cacheRead: 0.01, cacheWrite: 0.05 },
          },
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "M1: pre-alias denied_models=[ergo-1-0] must reject openrouter/amazon/ergo-1.0",
    );

    //     - H1 + L4: Enterprise Copilot outranks metered OpenRouter when both are allowed, AND
    //       `allowed_models = ["openrouter/*"]` cleanly selects OpenRouter while rejecting direct models.
    const paidSonnetCost = { input: 1.0, output: 5.0, cacheRead: 0.1, cacheWrite: 0.2 };
    const sonnetCopilotAndOr: RoamAvailableModel[] = [
      {
        provider: "google-ai-ultra",
        id: "gemini-4-neon",
        reasoning: true,
        cost: { input: 3.0, output: 15.0, cacheRead: 0.15, cacheWrite: 0.5 },
      },
      {
        provider: "openrouter",
        id: "anthropic/claude-sonnet-5.6",
        reasoning: true,
        cost: paidSonnetCost,
      },
      {
        provider: "github-copilot",
        id: "claude-sonnet-5.6",
        reasoning: true,
        cost: paidSonnetCost,
      },
    ];
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "claude-sonnet-5-6",
            openrouter_id: "anthropic/claude-sonnet-5.6",
            family: "anthropic",
            effort: "high",
            sources: ["openrouter"],
            available_via: [{ cli: "pi", model_arg: "openrouter/anthropic/claude-sonnet-5.6" }],
          },
          alternatives: [],
        },
        "critic",
        sonnetCopilotAndOr,
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      {
        provider: "github-copilot",
        model: "claude-sonnet-5.6",
        thinking: "high",
      },
      "H1: enterprise github-copilot must outrank metered openrouter in Pi Roam",
    );
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        {
          policy: { allowed_models: ["openrouter/*"], denied_models: [], allowed_families: [] },
          recommended: {
            canonical_key: "claude-sonnet-5-6",
            openrouter_id: "anthropic/claude-sonnet-5.6",
            family: "anthropic",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "critic",
        sonnetCopilotAndOr,
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      {
        provider: "openrouter",
        model: "anthropic/claude-sonnet-5.6",
        thinking: "high",
      },
      "L4: allowed_models=[openrouter/*] must allow openrouter/anthropic/claude-sonnet-5.6",
    );

    //     - L3: `supports_tools: false` skips OpenRouter while still allowing direct `xai` provider.
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "grok-4-20-multi-agent",
            openrouter_id: "x-ai/grok-4.20-multi-agent",
            family: "xai",
            effort: "high",
            supports_tools: false,
            sources: ["openrouter", "epoch-cursorbench"],
          },
          alternatives: [],
        },
        "critic",
        [
          {
            provider: "openrouter",
            id: "x-ai/grok-4.20-multi-agent",
            reasoning: true,
            cost: paidSonnetCost,
          },
          {
            provider: "xai",
            id: "grok-4.20-multi-agent",
            reasoning: true,
            cost: paidSonnetCost,
          },
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      {
        provider: "xai",
        model: "grok-4.20-multi-agent",
        thinking: "high",
      },
      "L3: supports_tools=false skips openrouter while preserving direct xai provider",
    );

    // 13. Round 2 regression guards (N2, N3, N4):
    //     - N2: Real Bedrock & Vertex `@date` IDs normalize cleanly and beat metered OpenRouter.
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "claude-sonnet-5-5",
            openrouter_id: "anthropic/claude-sonnet-5.5",
            family: "anthropic",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "executor",
        [
          {
            provider: "amazon-bedrock",
            id: "global.anthropic.claude-opus-5-6",
            reasoning: true,
            cost: { input: 5.0, output: 25.0, cacheRead: 0.5, cacheWrite: 1.0 },
          },
          {
            provider: "openrouter",
            id: "anthropic/claude-sonnet-5.5",
            reasoning: true,
            cost: paidSonnetCost,
          },
          {
            provider: "amazon-bedrock",
            id: "us.anthropic.claude-sonnet-5-5-20260115-v1:0",
            reasoning: true,
            cost: paidSonnetCost,
          },
        ],
        { provider: "amazon-bedrock", modelId: "global.anthropic.claude-opus-5-6" },
      ),
      {
        provider: "amazon-bedrock",
        model: "us.anthropic.claude-sonnet-5-5-20260115-v1:0",
        thinking: "high",
      },
      "N2: real Bedrock ID normalizes and beats metered OpenRouter",
    );

    //     - N3: Alias deny spellings (`mistral-5-0-flash`, `qwen-3-8-max`, `tencent-hy4`, `gemini-3-1-pro-preview`) block targets.
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: {
            allowed_models: [],
            denied_models: [
              "mistral-5-0-flash",
              "qwen-3-8-max",
              "tencent-hy4",
              "gemini-3-1-pro-preview",
            ],
            allowed_families: [],
          },
          recommended: {
            canonical_key: "mistral-5-flash",
            openrouter_id: "mistralai/mistral-5-flash",
            family: "mistral",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [
            {
              canonical_key: "qwen3-8-max",
              openrouter_id: "qwen/qwen3.8-max",
              family: "qwen",
              effort: "high",
              sources: ["openrouter"],
            },
            {
              canonical_key: "hy4",
              openrouter_id: "tencent/hy4",
              family: "other",
              effort: "high",
              sources: ["openrouter"],
            },
            {
              canonical_key: "gemini-3-1-pro",
              openrouter_id: "google/gemini-3.1-pro-preview",
              family: "google",
              effort: "high",
              sources: ["openrouter"],
            },
          ],
        },
        "executor",
        [
          {
            provider: "google-ai-ultra",
            id: "gemini-4-neon",
            reasoning: true,
            cost: { input: 3.0, output: 15.0, cacheRead: 0.15, cacheWrite: 0.5 },
          },
          {
            provider: "openrouter",
            id: "mistralai/mistral-5-flash",
            reasoning: true,
            cost: paidSonnetCost,
          },
          {
            provider: "openrouter",
            id: "qwen/qwen3.8-max",
            reasoning: true,
            cost: paidSonnetCost,
          },
          {
            provider: "openrouter",
            id: "tencent/hy4",
            reasoning: true,
            cost: paidSonnetCost,
          },
          {
            provider: "openrouter",
            id: "google/gemini-3.1-pro-preview",
            reasoning: true,
            cost: paidSonnetCost,
          },
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "N3: alias deny spellings and dashed preview denials must reject all matching targets",
    );

    //     - N4: Excluded OpenRouter variants (`:batch`, `~latest`, `openrouter/auto-beta`) are
    //       never selected in Pi Roam even when half-price `:batch` passes the billing guard!
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: openPolicy,
          recommended: {
            canonical_key: "gemini-helium",
            openrouter_id: "google/gemini-helium",
            family: "google",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "executor",
        [
          {
            provider: "openrouter",
            id: "google/gemini-3.8-flash",
            reasoning: true,
            cost: { input: 0.25, output: 1.5, cacheRead: 0.025, cacheWrite: 0.05 },
          },
          {
            provider: "openrouter",
            id: "google/gemini-helium:batch",
            reasoning: true,
            cost: { input: 0.2, output: 1.0, cacheRead: 0.02, cacheWrite: 0.04 },
          },
          {
            provider: "openrouter",
            id: "~google/gemini-helium-latest",
            reasoning: true,
            cost: { input: 0.2, output: 1.0, cacheRead: 0.02, cacheWrite: 0.04 },
          },
        ],
        { provider: "openrouter", modelId: "google/gemini-3.8-flash" },
      ),
      null,
      "N4: Pi Roam must exclude :batch and ~latest OpenRouter variants from selection",
    );

    // 14. Round 3 regression guards (R3-1..R3-4):
    //     - R3-1: Bare Bedrock/Vertex allowlist entries must NOT admit OpenRouter.
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          policy: {
            allowed_models: [
              "us.anthropic.claude-sonnet-5-5-20260115-v1:0",
              "claude-sonnet-5-5@20260115",
            ],
            denied_models: [],
            allowed_families: [],
          },
          recommended: {
            canonical_key: "claude-sonnet-5-5",
            openrouter_id: "anthropic/claude-sonnet-5.5",
            family: "anthropic",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "critic",
        [
          {
            provider: "openrouter",
            id: "anthropic/claude-sonnet-5.5",
            reasoning: true,
            cost: paidSonnetCost,
          },
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "R3-1: bare Bedrock/Vertex allowlist entries must NOT admit OpenRouter",
    );
    //     - R3-2: Qualified `:free` / `_low` deny entries must NOT block the paid base model.
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        {
          policy: {
            allowed_models: [],
            denied_models: ["claude-sonnet-5.5:free", "claude-sonnet-5-5_low"],
            allowed_families: [],
          },
          recommended: {
            canonical_key: "claude-sonnet-5-5",
            openrouter_id: "anthropic/claude-sonnet-5.5",
            family: "anthropic",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "critic",
        [
          {
            provider: "anthropic",
            id: "claude-sonnet-5.5",
            reasoning: true,
            cost: paidSonnetCost,
          },
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      {
        provider: "anthropic",
        model: "claude-sonnet-5.5",
        thinking: "high",
      },
      "R3-2: :free / _low deny entries must NOT block base model",
    );
    //     - R3-3 + R3-4: Bedrock vendor prefixes preserve family for DeepSeek R1 / Ministral / Mixtral
    //       and cover jp. / us-gov. / moonshotai. prefixes.
    assert.equal(inferRoamModelFamily("amazon-bedrock", "us.deepseek.r1-v1:0"), "deepseek");
    assert.equal(
      inferRoamModelFamily("amazon-bedrock", "mistral.ministral-3-8b-instruct"),
      "mistral",
    );
    assert.equal(
      inferRoamModelFamily("amazon-bedrock", "mistral.mixtral-8x7b-instruct-v0:1"),
      "mistral",
    );
    assert.equal(
      normalizeRoamModelKey("jp.anthropic.claude-sonnet-5-5-20260115-v1:0"),
      "claude-sonnet-5-5",
    );
    assert.equal(
      normalizeRoamModelKey("us-gov.anthropic.claude-sonnet-5-5-20260115-v1:0"),
      "claude-sonnet-5-5",
    );
    assert.equal(normalizeRoamModelKey("moonshotai.kimi-k3-2-flash-v1:0"), "kimi-k3-2-flash");
    assert.equal(normalizeRoamModelKey("mistralai/mistral-5.0.1"), "mistral-5-0-1");
    assert.equal(normalizeRoamModelKey("mistralai/mistral-5.1"), "mistral-5-1");

    // v0.13.0: Ultra-cheap authenticated open models (<= $0.25/1M eff AND <= $2/1M max dimension)
    // auto-route WITHOUT opt-in even under a $0-marginal subscription parent, while setting
    // `auto_cheap_cap_per_1m: 0` restores strict zero-only mode and strict `family_mode: "in-family"`
    // never crosses families onto `openrouter_alternatives`!
    const ultraCheapDs: RoamAvailableModel = {
      provider: "openrouter",
      id: "deepseek/deepseek-v4.1-flash-1214",
      reasoning: true,
      cost: { input: 0.15, output: 0.4, cacheRead: 0.015, cacheWrite: 0 },
    };
    const subParent: RoamAvailableModel = {
      provider: "google-ai-ultra",
      id: "gemini-4-neon",
      reasoning: true,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    };
    const autoCheapPick = selectRoamModelChoiceFromRoute(
      {
        family_mode: "open-frontier",
        policy: {
          allowed_models: [],
          denied_models: [],
          allowed_families: [],
          auto_cheap_cap_per_1m: 0.25,
        },
        recommended: {
          canonical_key: "deepseek-v4-1-flash-1214",
          openrouter_id: "deepseek/deepseek-v4.1-flash-1214",
          family: "deepseek",
          effort: "high",
          sources: ["openrouter"],
        },
        alternatives: [],
      },
      "scout",
      [subParent, ultraCheapDs],
      { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
    );
    assert.deepEqual(
      autoCheapPick,
      { provider: "openrouter", model: "deepseek/deepseek-v4.1-flash-1214", thinking: "high" },
      "v0.13.0: authenticated ultra-cheap open model must auto-route under $0 subscription parent without opt-in",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          family_mode: "open-frontier",
          policy: {
            allowed_models: [],
            denied_models: [],
            allowed_families: [],
            auto_cheap_cap_per_1m: 0,
          },
          recommended: {
            canonical_key: "deepseek-v4-1-flash-1214",
            openrouter_id: "deepseek/deepseek-v4.1-flash-1214",
            family: "deepseek",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "scout",
        [subParent, ultraCheapDs],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "v0.13.0: auto_cheap_cap_per_1m=0 must strictly disable paid switches under $0 parent",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          family_mode: "in-family",
          policy: {
            allowed_models: [],
            denied_models: [],
            allowed_families: [],
            auto_cheap_cap_per_1m: 0.25,
          },
          recommended: {
            canonical_key: "gemini-3-8-flash",
            family: "google",
            effort: "low",
            sources: ["openrouter"],
          },
          alternatives: [],
          openrouter_alternatives: [
            {
              canonical_key: "deepseek-v4-1-flash-1214",
              openrouter_id: "deepseek/deepseek-v4.1-flash-1214",
              family: "deepseek",
              effort: "high",
              sources: ["openrouter"],
            },
          ],
        },
        "scout",
        [subParent, ultraCheapDs],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "v0.13.0: strict in-family route must never cross families onto openrouter_alternatives",
    );

    // Round-1 hardening guards:
    // - Unknown/absent parent metadata must reject even an ultra-cheap paid candidate under cap=0.25.
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          family_mode: "open-frontier",
          policy: {
            allowed_models: [],
            denied_models: [],
            allowed_families: [],
            auto_cheap_cap_per_1m: 0.25,
          },
          recommended: {
            canonical_key: "deepseek-v4-1-flash-1214",
            openrouter_id: "deepseek/deepseek-v4.1-flash-1214",
            family: "deepseek",
            effort: "high",
            sources: ["openrouter"],
          },
          alternatives: [],
        },
        "scout",
        [ultraCheapDs],
        undefined,
      ),
      null,
      "v0.13.0 R1: absent parent metadata must fail closed even for ultra-cheap paid models",
    );
    // - `cooled_providers: ["openrouter"]` blocks canonical-key fallback to openrouter/...
    //   while still permitting direct `deepseek` provider, and `x-ai` canonicalizes to `xai`.
    const directDs: RoamAvailableModel = {
      provider: "deepseek",
      id: "deepseek-v4.1-flash-1214",
      reasoning: true,
      cost: { input: 0.15, output: 0.4, cacheRead: 0.015, cacheWrite: 0 },
    };
    assert.deepEqual(
      selectRoamModelChoiceFromRoute(
        {
          family_mode: "open-frontier",
          cooled_providers: ["openrouter"],
          policy: {
            allowed_models: [],
            denied_models: [],
            allowed_families: [],
            auto_cheap_cap_per_1m: 0.25,
          },
          recommended: {
            canonical_key: "deepseek-v4-1-flash-1214",
            family: "deepseek",
            effort: "high",
            sources: ["openrouter", "artificial-analysis"],
          },
          alternatives: [],
        },
        "scout",
        [subParent, ultraCheapDs, directDs],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      { provider: "deepseek", model: "deepseek-v4.1-flash-1214", thinking: "high" },
      "v0.13.0 R1: cooled_providers=['openrouter'] must block canonical openrouter fallback and keep direct deepseek",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          family_mode: "open-frontier",
          cooled_providers: ["openrouter"],
          policy: {
            allowed_models: [],
            denied_models: [],
            allowed_families: [],
            auto_cheap_cap_per_1m: 0.25,
          },
          recommended: {
            canonical_key: "deepseek-v4-1-flash-1214",
            family: "deepseek",
            effort: "high",
            sources: ["openrouter", "artificial-analysis"],
          },
          alternatives: [],
        },
        "scout",
        [subParent, ultraCheapDs],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "v0.13.0 R1: cooled_providers=['openrouter'] must block canonical openrouter match when no direct provider exists",
    );
    assert.equal(
      selectRoamModelChoiceFromRoute(
        {
          family_mode: "open-frontier",
          cooled_providers: ["x-ai"],
          policy: {
            allowed_models: [],
            denied_models: [],
            allowed_families: [],
            auto_cheap_cap_per_1m: 0.25,
          },
          recommended: {
            canonical_key: "grok-4-20",
            family: "xai",
            effort: "high",
            sources: ["artificial-analysis"],
          },
          alternatives: [],
        },
        "critic",
        [
          subParent,
          {
            provider: "xai",
            id: "grok-4.20",
            reasoning: true,
            cost: { input: 2.0, output: 10.0, cacheRead: 0.2, cacheWrite: 0 },
          },
        ],
        { provider: "google-ai-ultra", modelId: "gemini-4-neon" },
      ),
      null,
      "v0.13.0 R1: cooled_providers=['x-ai'] must canonicalize and block xai provider",
    );
  });

  it("auto-routes pi__subagents__tools__spawn end-to-end via REAL compiled fireclick binary without local CLIs", async () => {
    const fcBin = resolveCompiledFireclickBinary();
    const tmp = mkdtempSync(join(tmpdir(), "fireclick-roam-autoroute-"));
    try {
      const repo = join(tmp, "repo");
      const fcHome = join(tmp, "fc-home");
      mkdirSync(join(repo, ".git"), { recursive: true });
      mkdirSync(join(fcHome, "cache"), { recursive: true });

      const nowS = Math.floor(Date.now() / 1000);
      // Seed `model-bands.json` with ZERO detected local CLIs to prove `--catalog-pool` routes
      // cleanly on Pi Roam hosts that authenticate via Roam's own `models.json`.
      writeFileSync(
        join(fcHome, "cache", "model-bands.json"),
        JSON.stringify(
          {
            schema_version: 3,
            fetched_at_epoch_s: nowS,
            cache_ttl_secs: 14400,
            config_fingerprint: "roam-autoroute-test",
            sources_status: { openrouter: "ok (4 models)" },
            detected_clis: [],
            variants: [
              {
                canonical_key: "gpt-6-3-astra",
                display_name: "GPT-6.3 Astra",
                family: "openai",
                effort: "max",
                scores: { coding: 95.0, general: 95.0, autonomy: 95.0, writing: 92.0 },
                speed_tok_s: 65.0,
                input_per_1m: 8.0,
                output_per_1m: 40.0,
                cache_read_per_1m: 0.4,
                effective_cost_per_1m: 9.92,
                context_length: 1050000,
                created_epoch_s: nowS - 86400 * 10,
                supported_efforts: ["high", "max"],
                sources: ["openrouter"],
              },
              {
                canonical_key: "gemini-4-neon",
                display_name: "Gemini 4 Neon",
                family: "google",
                effort: "high",
                scores: { coding: 93.0, general: 93.0, autonomy: 92.0, writing: 90.0 },
                speed_tok_s: 120.0,
                input_per_1m: 3.0,
                output_per_1m: 15.0,
                cache_read_per_1m: 0.15,
                effective_cost_per_1m: 2.445,
                context_length: 1048576,
                created_epoch_s: nowS - 86400 * 10,
                supported_efforts: ["high"],
                sources: ["openrouter"],
              },
              {
                canonical_key: "gemini-helium",
                display_name: "Gemini Helium",
                family: "google",
                effort: "xhigh",
                scores: { coding: 85.0, general: 85.0, autonomy: 84.0, writing: 84.0 },
                speed_tok_s: 218.0,
                input_per_1m: 1.5,
                output_per_1m: 7.5,
                cache_read_per_1m: 0.075,
                effective_cost_per_1m: 1.523,
                context_length: 1048576,
                created_epoch_s: nowS - 86400 * 10,
                supported_efforts: ["high", "xhigh"],
                sources: ["openrouter"],
              },
              {
                canonical_key: "gemini-3-8-flash",
                display_name: "Gemini 3.8 Flash",
                family: "google",
                effort: "low",
                scores: { coding: 72.0, general: 72.0, autonomy: 72.0, writing: 72.0 },
                speed_tok_s: 340.0,
                input_per_1m: 0.25,
                output_per_1m: 1.5,
                cache_read_per_1m: 0.025,
                effective_cost_per_1m: 0.165,
                context_length: 1048576,
                created_epoch_s: nowS - 86400 * 10,
                supported_efforts: ["low"],
                sources: ["openrouter"],
                openrouter_id: "google/gemini-3.8-flash",
                supports_tools: true,
              },
              {
                canonical_key: "deepseek-v4-1-flash",
                display_name: "DeepSeek V4.1 Flash",
                family: "deepseek",
                effort: "high",
                scores: { coding: 76.0, general: 76.0, autonomy: 76.0, writing: 76.0 },
                speed_tok_s: 218.0,
                input_per_1m: 0.1,
                output_per_1m: 0.4,
                cache_read_per_1m: 0.01,
                effective_cost_per_1m: 0.057,
                context_length: 1048576,
                created_epoch_s: nowS - 86400 * 10,
                supported_efforts: ["high"],
                sources: ["openrouter"],
                openrouter_id: "deepseek/deepseek-v4.1-flash",
                supports_tools: true,
              },
            ],
          },
          null,
          2,
        ),
      );

      const envVars: NodeJS.ProcessEnv = {
        ...process.env,
        FIRECLICK_HOME: fcHome,
        FIRECLICK_NO_BG_WORKERS: "1",
      };
      for (const k of [
        "FIRECLICK_SUBPROCESS",
        "FIRECLICK_HARNESS",
        "CLAUDECODE",
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_SANDBOX",
        "CODEX_THREAD_ID",
        "GROK_SESSION_ID",
        "PI_SESSION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
      ]) {
        delete envVars[k];
      }

      const seenArgvs: Array<readonly string[]> = [];
      const liveStarter: RoamMachineProcessStarter<undefined> = {
        start: async (env, options) => {
          seenArgvs.push(options.argv);
          const [cmd, ...args] = options.argv;
          assert.ok(cmd !== undefined);
          const child = spawn(cmd, args, {
            cwd: env.cwd,
            env: { ...envVars, ...options.env },
            stdio: ["pipe", "pipe", "pipe"],
          });
          child.stdout.on("data", (chunk: Buffer) => options.onStdout(new Uint8Array(chunk)));
          child.stderr.on("data", (chunk: Buffer) => options.onStderr?.(new Uint8Array(chunk)));
          const exited = new Promise<number>((res, rej) => {
            child.once("error", rej);
            child.once("close", (code) => res(code ?? -1));
          });
          return {
            write(data) {
              child.stdin.write(data);
            },
            closeStdin() {
              child.stdin.end();
            },
            close() {
              child.kill("SIGTERM");
            },
            exited,
          };
        },
      };

      const availableModels: RoamAvailableModel[] = [
        {
          provider: "google-ai-ultra",
          id: "gemini-4-neon",
          reasoning: true,
          cost: { input: 3.0, output: 15.0, cacheRead: 0.15 },
        },
        {
          provider: "openrouter",
          id: "google/gemini-helium",
          reasoning: true,
          cost: { input: 1.5, output: 7.5, cacheRead: 0.075 },
        },
        {
          provider: "google-ai-ultra",
          id: "gemini-helium",
          reasoning: true,
          cost: { input: 1.5, output: 7.5, cacheRead: 0.075 },
        },
        {
          provider: "google-ai-ultra",
          id: "gemini-3-8-flash",
          reasoning: true,
          cost: { input: 0.25, output: 1.5, cacheRead: 0.025 },
        },
        {
          provider: "openrouter",
          id: "openai/gpt-6.3-astra",
          reasoning: true,
          cost: { input: 8.0, output: 40.0, cacheRead: 0.4 },
        },
        {
          provider: "openai",
          id: "gpt-6.3-astra",
          reasoning: true,
          cost: { input: 8.0, output: 40.0, cacheRead: 0.4 },
        },
      ];

      const env = createMockEnv("local:roam-route", repo, fcBin);
      const bridge = new FireclickRoamBridge<undefined>({
        sessionId: "roam-route-live",
        memoKey: "fireclick.harness.turn-brief",
        resolveEnv: async () => env,
        getStarter: () => liveStarter,
        autoRoute: true,
      });

      const api: RoamHookApiLike<undefined> = {
        ...createMockHookApi("task-route-1", "conv-route-1", {
          provider: "google-ai-ultra",
          modelId: "gemini-4-neon",
        }),
        models: {
          getAvailable: async () => availableModels,
          getModel: (p, id) => availableModels.find((m) => m.provider === p && m.id === id),
        },
      };

      // 1. Bounded worker (`model: null`) -> rewritten to Band-1 `google-ai-ultra/gemini-helium` (xhigh).
      const execRewrite = await bridge.beforeTool(
        {
          id: "spawn-exec",
          name: "pi__subagents__tools__spawn",
          arguments: {
            name: "fix-auth",
            task: "Fix retry jitter in token refresh",
            model: null,
          },
        },
        api,
        undefined,
      );
      assert.deepEqual(execRewrite, {
        arguments: {
          name: "fix-auth",
          task: "Fix retry jitter in token refresh",
          model: {
            provider: "google-ai-ultra",
            model: "gemini-helium",
            thinking: "xhigh",
          },
        },
      });
      // Because `PreToolUse` receives the already-routed affordable model, zero Band-0 nag is staged!
      const execAfter = await bridge.afterTool(
        {
          id: "spawn-exec",
          name: "pi__subagents__tools__spawn",
          arguments: execRewrite.arguments ?? {},
        },
        { output: [{ type: "text", text: "spawned" }] },
        api,
        undefined,
      );
      assert.equal(execAfter, undefined);

      // 2. Read-only scout (`tools: ["read", "grep"]`, nested inside Code Mode) -> rewritten to Band-2 Flash!
      const scoutRewrite = await bridge.beforeTool(
        {
          id: "spawn-scout",
          name: "pi__subagents__tools__spawn",
          arguments: {
            name: "find-callers",
            task: "List all callers of loadConfig",
            tools: ["read", "grep"],
          },
          parent: { taskId: "cm-1", callId: "cm-outer-1" },
        },
        api,
        undefined,
      );
      assert.deepEqual(scoutRewrite, {
        arguments: {
          name: "find-callers",
          task: "List all callers of loadConfig",
          tools: ["read", "grep"],
          model: {
            provider: "google-ai-ultra",
            model: "gemini-3-8-flash",
            thinking: "low",
          },
        },
      });

      // 3. Cross-family critic -> rewritten to direct `openai/gpt-6.3-astra` (not google, not openrouter).
      const criticRewrite = await bridge.beforeTool(
        {
          id: "spawn-critic",
          name: "pi__subagents__tools__spawn",
          arguments: {
            name: "review-diff",
            task: "Security review of auth diff",
            tools: ["read", "grep"],
          },
        },
        api,
        undefined,
      );
      assert.deepEqual(criticRewrite, {
        arguments: {
          name: "review-diff",
          task: "Security review of auth diff",
          tools: ["read", "grep"],
          model: {
            provider: "openai",
            model: "gpt-6.3-astra",
            thinking: "max",
          },
        },
      });

      // 4. Explicit caller model is NEVER overridden (and makes zero `models route` calls).
      const argvsBeforeExplicit = seenArgvs.length;
      const explicitRes = await bridge.beforeTool(
        {
          id: "spawn-explicit",
          name: "pi__subagents__tools__spawn",
          arguments: {
            name: "fix-auth-explicit",
            task: "Fix retry jitter",
            model: { provider: "google-ai-ultra", model: "gemini-4-neon", thinking: "high" },
          },
        },
        api,
        undefined,
      );
      assert.equal(explicitRes, undefined);
      assert.equal(
        seenArgvs.slice(argvsBeforeExplicit).some((a) => a.includes("route")),
        false,
        "explicit non-null model must skip models route subprocess",
      );

      // 5. Architect role inherits Band-0 untouched (zero `models route` calls).
      const argvsBeforeArch = seenArgvs.length;
      const archRes = await bridge.beforeTool(
        {
          id: "spawn-arch",
          name: "pi__subagents__tools__spawn",
          arguments: {
            name: "architecture-planner",
            task: "Design storage layout",
          },
        },
        api,
        undefined,
      );
      assert.equal(archRes, undefined);
      assert.equal(
        seenArgvs.slice(argvsBeforeArch).some((a) => a.includes("route")),
        false,
      );

      // 6. `autoRoute: false` disables rewriting while still invoking PreToolUse cleanly.
      const disabledBridge = new FireclickRoamBridge<undefined>({
        sessionId: "roam-route-disabled",
        memoKey: "fireclick.harness.turn-brief",
        resolveEnv: async () => env,
        getStarter: () => liveStarter,
        autoRoute: false,
      });
      const disabledRes = await disabledBridge.beforeTool(
        {
          id: "spawn-disabled",
          name: "pi__subagents__tools__spawn",
          arguments: {
            name: "fix-auth-disabled",
            task: "Fix retry jitter",
            model: null,
          },
        },
        api,
        undefined,
      );
      assert.equal(disabledRes, undefined);

      // 7. Missing parent metadata fails closed for critic (no rewrite, zero `models route` call).
      const argvsBeforeMissingParent = seenArgvs.length;
      const missingParentApi: RoamHookApiLike<undefined> = {
        ...createMockHookApi("task-missing-parent", "conv-missing-parent"),
        agent: async () => ({ model: undefined }),
        models: {
          getAvailable: async () => availableModels,
          getModel: (p, id) => availableModels.find((m) => m.provider === p && m.id === id),
        },
      };
      const missingParentCritic = await bridge.beforeTool(
        {
          id: "spawn-critic-no-parent",
          name: "pi__subagents__tools__spawn",
          arguments: {
            name: "review-diff",
            task: "Security review of diff",
            model: null,
          },
        },
        missingParentApi,
        undefined,
      );
      assert.equal(missingParentCritic, undefined);
      assert.equal(
        seenArgvs.slice(argvsBeforeMissingParent).some((a) => a.includes("route")),
        false,
        "critic with missing parent model must fail closed before invoking models route",
      );

      // 8. Stalled `getAvailable` respects `autoRouteMs` deadline AND throwing `getModel` is
      //    isolated so `PreToolUse` still executes cleanly!
      let hookRanAfterThrow = false;
      const guardStarter: RoamMachineProcessStarter<undefined> = {
        start: async (_env, options) => {
          let resolveExit!: (code: number) => void;
          const exited = new Promise<number>((res) => {
            resolveExit = res;
          });
          return {
            write(_data) {},
            closeStdin() {
              if (options.argv.includes("hook")) {
                hookRanAfterThrow = true;
                options.onStdout(
                  new TextEncoder().encode(
                    JSON.stringify({
                      hookSpecificOutput: {
                        permissionDecision: "deny",
                        permissionDecisionReason: "blocked by policy after registry failure",
                      },
                    }),
                  ),
                );
              } else {
                options.onStdout(
                  new TextEncoder().encode(
                    JSON.stringify({
                      policy: { allowed_models: [], denied_models: [], allowed_families: [] },
                      recommended: {
                        canonical_key: "gemini-helium",
                        family: "google",
                        effort: "high",
                        sources: ["openrouter"],
                      },
                      alternatives: [],
                    }),
                  ),
                );
              }
              resolveExit(0);
            },
            close() {
              resolveExit(-1);
            },
            exited,
          };
        },
      };
      const boundedBridge = new FireclickRoamBridge<undefined>({
        sessionId: "roam-bounded",
        memoKey: "fireclick.harness.turn-brief",
        resolveEnv: async () => env,
        getStarter: () => guardStarter,
        timeouts: { autoRouteMs: 40, beforeToolMs: 500 },
        autoRoute: true,
      });
      const stalledRegistryApi: RoamHookApiLike<undefined> = {
        ...createMockHookApi("task-stall", "conv-stall", {
          provider: "google-ai-ultra",
          modelId: "gemini-4-neon",
        }),
        models: {
          getAvailable: () => new Promise<readonly RoamAvailableModel[]>(() => {}),
        },
      };
      const t0 = Date.now();
      const stallRes = await boundedBridge.beforeTool(
        {
          id: "spawn-stalled-reg",
          name: "pi__subagents__tools__spawn",
          arguments: { name: "fix-auth", task: "Fix bug", model: null },
        },
        stalledRegistryApi,
        undefined,
      );
      const stallElapsedMs = Date.now() - t0;
      assert.ok(
        stallElapsedMs < 400,
        `stalled getAvailable must respect autoRouteMs deadline, took ${String(stallElapsedMs)}ms`,
      );
      assert.deepEqual(stallRes, { block: "blocked by policy after registry failure" });
      assert.equal(hookRanAfterThrow, true);

      hookRanAfterThrow = false;
      const throwingGetModelApi: RoamHookApiLike<undefined> = {
        ...createMockHookApi("task-throw", "conv-throw", {
          provider: "google-ai-ultra",
          modelId: "gemini-4-neon",
        }),
        models: {
          getAvailable: async () => availableModels,
          getModel: () => {
            throw new Error("registry boom");
          },
        },
      };
      const throwRes = await boundedBridge.beforeTool(
        {
          id: "spawn-throw-reg",
          name: "pi__subagents__tools__spawn",
          arguments: { name: "fix-auth", task: "Fix bug", model: null },
        },
        throwingGetModelApi,
        undefined,
      );
      assert.deepEqual(throwRes, { block: "blocked by policy after registry failure" });
      assert.equal(hookRanAfterThrow, true);

      // 8b. Synchronous selection exceeding `autoRouteMs` deadline MUST NOT commit a rewrite.
      let fakeNow = 1_000;
      const slowSyncStarter: RoamMachineProcessStarter<undefined> = {
        start: async (_env, options) => {
          let resolveExit!: (code: number) => void;
          const exited = new Promise<number>((res) => {
            resolveExit = res;
          });
          return {
            write(_data) {},
            closeStdin() {
              if (options.argv.includes("hook")) {
                options.onStdout(new TextEncoder().encode("{}"));
              } else {
                options.onStdout(
                  new TextEncoder().encode(
                    JSON.stringify({
                      policy: { allowed_models: [], denied_models: [], allowed_families: [] },
                      recommended: {
                        canonical_key: "gemini-helium",
                        family: "google",
                        effort: "high",
                        sources: ["openrouter"],
                      },
                      alternatives: [],
                    }),
                  ),
                );
              }
              resolveExit(0);
            },
            close() {
              resolveExit(-1);
            },
            exited,
          };
        },
      };
      const slowSyncBridge = new FireclickRoamBridge<undefined>({
        sessionId: "roam-slow-sync",
        memoKey: "fireclick.harness.turn-brief",
        resolveEnv: async () => env,
        getStarter: () => slowSyncStarter,
        now: () => fakeNow,
        timeouts: { autoRouteMs: 40, beforeToolMs: 500 },
        autoRoute: true,
      });
      const slowSyncApi: RoamHookApiLike<undefined> = {
        ...createMockHookApi("task-slow-sync", "conv-slow-sync", {
          provider: "google-ai-ultra",
          modelId: "gemini-4-neon",
        }),
        models: {
          getAvailable: async () => availableModels,
          getModel: (p, id) => {
            fakeNow += 50; // exceeds 40ms budget during synchronous selection!
            return availableModels.find((m) => m.provider === p && m.id === id);
          },
        },
      };
      const slowSyncRes = await slowSyncBridge.beforeTool(
        {
          id: "spawn-slow-sync",
          name: "pi__subagents__tools__spawn",
          arguments: { name: "fix-auth", task: "Fix bug", model: null },
        },
        slowSyncApi,
        undefined,
      );
      assert.equal(
        slowSyncRes,
        undefined,
        "expired synchronous selection must not commit argument rewrite",
      );

      // 9. Real compiled CLI `--cache-only` rejects `--prompt` (even empty) and `--prompt-file`
      //    (even nonexistent, before filesystem reads), and empty PATH marks `cache_hit: false`.
      for (const badArgs of [
        ["--cwd", repo, "models", "route", "--cache-only", "--prompt", "debug race", "--json"],
        ["--cwd", repo, "models", "route", "--cache-only", "--prompt", "   ", "--json"],
        [
          "--cwd",
          repo,
          "models",
          "route",
          "--cache-only",
          "--prompt-file",
          join(tmp, "does-not-exist.txt"),
          "--json",
        ],
      ]) {
        const res = spawnSync(fcBin, badArgs, { cwd: repo, env: envVars, encoding: "utf8" });
        assert.notEqual(res.status, 0, `${badArgs.join(" ")} must be rejected`);
        assert.match(res.stderr, /--cache-only/);
      }

      const cacheOnlyEmptyPath = spawnSync(
        fcBin,
        ["--cwd", repo, "models", "route", "--role", "executor", "--cache-only", "--json"],
        { cwd: repo, env: { ...envVars, PATH: "" }, encoding: "utf8" },
      );
      assert.equal(cacheOnlyEmptyPath.status, 0, cacheOnlyEmptyPath.stderr);
      const emptyPathJson = JSON.parse(cacheOnlyEmptyPath.stdout) as Record<string, unknown>;
      assert.equal(emptyPathJson["cache_hit"], false);
      assert.equal(emptyPathJson["stale_fallback"], true);

      // 10. Live 3-way conformance check against REAL compiled Rust binary (`current_family`):
      //     Resolved families serialize as their string; `"other"` (unknown/contradictory)
      //     serializes as omitted/`undefined` and fails closed under `--need-alt`.
      for (const [modelStr, expectedFam] of [
        ["google-vertex/claude-opus-5-6", "anthropic"],
        ["amazon-bedrock/us.anthropic.claude-sonnet-4-5-v1:0", "anthropic"],
        ["agy/pro (high)", "google"],
        ["deepseek/claude-opus-5-6", undefined],
        ["deepseek/flash_low", undefined],
        ["openrouter/deepseek/claude-opus-5-6", undefined],
      ] as const) {
        const famRes = spawnSync(
          fcBin,
          [
            "--cwd",
            repo,
            "models",
            "route",
            "--role",
            "critic",
            "--need-alt",
            "--cache-only",
            "--catalog-pool",
            "--current-model",
            modelStr,
            "--json",
          ],
          { cwd: repo, env: envVars, encoding: "utf8" },
        );
        assert.equal(famRes.status, 0, famRes.stderr);
        const famJson = JSON.parse(famRes.stdout) as Record<string, unknown>;
        assert.equal(
          famJson["current_family"],
          expectedFam,
          `compiled CLI family mismatch for ${modelStr}`,
        );
        if (expectedFam === undefined) {
          assert.equal(
            famJson["recommended"],
            undefined,
            `contradictory/unknown family ${modelStr} must fail closed under --need-alt`,
          );
        }
      }

      // 11. Live compiled CLI empty-cache Antigravity critic fallback emits `band0-apex` (never
      //     `band2-scout` or `band3-micro`) even for `--task lookup` and `--task extraction`.
      const emptyFcHome = join(tmp, "fc-home-empty");
      mkdirSync(emptyFcHome, { recursive: true });
      for (const taskName of ["lookup", "extraction"]) {
        const agyRes = spawnSync(
          fcBin,
          [
            "--cwd",
            repo,
            "models",
            "route",
            "--role",
            "critic",
            "--task",
            taskName,
            "--need-alt",
            "--harness",
            "antigravity",
            "--current-model",
            "anthropic/claude-opus-5-6",
            "--cache-only",
            "--json",
          ],
          {
            cwd: repo,
            env: { ...envVars, FIRECLICK_HOME: emptyFcHome, PATH: "" },
            encoding: "utf8",
          },
        );
        assert.equal(agyRes.status, 0, agyRes.stderr);
        const agyJson = JSON.parse(agyRes.stdout) as Record<string, unknown>;
        const rec = agyJson["recommended"] as Record<string, unknown> | undefined;
        assert.equal(rec?.["canonical_key"], "antigravity-pro");
        assert.equal(
          rec?.["band"],
          "band0-apex",
          `Antigravity pro critic fallback for --task ${taskName} must emit band0-apex`,
        );
      }

      // 12. Live compiled CLI `--provider openrouter` & `--any-family` & `bands --provider openrouter`.
      const orProviderRoute = spawnSync(
        fcBin,
        [
          "--cwd",
          repo,
          "models",
          "route",
          "--role",
          "scout",
          "--provider",
          "openrouter",
          "--cache-only",
          "--catalog-pool",
          "--current-model",
          "google-ai-ultra/gemini-4-neon",
          "--json",
        ],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(orProviderRoute.status, 0, orProviderRoute.stderr);
      const orProviderJson = JSON.parse(orProviderRoute.stdout) as Record<string, unknown>;
      assert.equal(orProviderJson["family_mode"], "provider-frontier");
      assert.equal(
        (orProviderJson["recommended"] as Record<string, unknown> | undefined)?.["openrouter_id"],
        "deepseek/deepseek-v4.1-flash",
      );

      const orBandsRes = spawnSync(
        fcBin,
        ["--cwd", repo, "models", "bands", "--provider", "openrouter", "--all", "--json"],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(orBandsRes.status, 0, orBandsRes.stderr);
      const orBandsJson = JSON.parse(orBandsRes.stdout) as Record<string, unknown>;
      assert.equal(orBandsJson["provider"], "openrouter");
      const orCands = (orBandsJson["candidates"] as Array<Record<string, unknown>>) ?? [];
      assert.ok(orCands.some((c) => c["openrouter_id"] === "deepseek/deepseek-v4.1-flash"));
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it("propagates SSH env, captures stderr excerpts, invalidates missing-command cache, and detects stdout truncation", async () => {
    const seenEnvs: Array<Readonly<Record<string, string>> | undefined> = [];
    let fileInfoCalls = 0;
    let mode: "stderr-missing" | "truncate-stdout" | "ok" = "stderr-missing";
    const env: RoamExecutionEnv<undefined> = {
      id: "ssh:env-diag-box",
      cwd: "/srv/project",
      absolutePath: async () => ({ ok: true, value: "/opt/fc/fireclick" }),
      fileInfo: async () => {
        fileInfoCalls += 1;
        return { ok: true, value: { kind: "file" } };
      },
    };
    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        seenEnvs.push(options.env);
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write() {},
          closeStdin() {
            if (mode === "stderr-missing") {
              options.onStderr?.(new TextEncoder().encode("sh: /opt/fc/fireclick: not found\n"));
              resolveExit(127);
            } else if (mode === "truncate-stdout") {
              const huge = new Uint8Array(600 * 1024);
              huge.fill(0x78);
              options.onStdout(huge);
              resolveExit(0);
            } else {
              options.onStdout(new TextEncoder().encode(JSON.stringify({ ok: true })));
              resolveExit(0);
            }
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };

    const bridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-env-diag",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => starter,
    });

    const missingOut = await bridge.invokeHookDetailed(
      "conv-1",
      { hook_event_name: "tool_call" },
      500,
      undefined,
    );
    assert.equal(missingOut.ok, false);
    assert.match(missingOut.reason, /exit 127/);
    assert.match(missingOut.reason, /not found/);
    assert.equal(seenEnvs[0]?.["FIRECLICK_HARNESS"], "pi-roam");
    assert.equal(seenEnvs[0]?.["FIRECLICK_SESSION_ID"], "pi-roam:sess-env-diag:conv-1");
    assert.equal(fileInfoCalls, 1);

    // Missing-command stderr must have invalidated cached binary path so next call re-stats.
    mode = "truncate-stdout";
    const truncOut = await bridge.invokeHookDetailed(
      "conv-1",
      { hook_event_name: "tool_call" },
      500,
      undefined,
    );
    assert.equal(truncOut.ok, false);
    assert.match(truncOut.reason, /truncated/);
    assert.equal(fileInfoCalls, 2);

    mode = "ok";
    const okOut = await bridge.invokeHookDetailed(
      "conv-1",
      { hook_event_name: "tool_call" },
      500,
      undefined,
    );
    assert.equal(okOut.ok, true);
    assert.deepEqual(okOut.output, { ok: true });
  });

  it("rejects band3-micro and below-floor fallbacks when target_band is band0-apex", () => {
    const picked = selectRoamModelChoiceFromRoute(
      {
        role: "executor",
        target_band: "band0-apex",
        policy: {
          allowed_models: [],
          denied_models: [],
          allowed_families: [],
          auto_cheap_cap_per_1m: 1,
        },
        recommended: {
          canonical_key: "missing-apex",
          band: "band0-apex",
          effort: "high",
        },
        alternatives: [
          { canonical_key: "tiny-micro", band: "band3-micro", effort: "low" },
          { canonical_key: "too-weak", band: "below-floor", effort: "low" },
        ],
      },
      "executor",
      [
        {
          provider: "test",
          id: "tiny-micro",
          cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
        },
        {
          provider: "test",
          id: "too-weak",
          cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
        },
      ],
      { provider: "anthropic", modelId: "claude-opus-4" },
    );
    assert.equal(picked, null, "band0-apex route must never fall back to band3-micro/below-floor");
  });

  it("handles real numeric Durable IDs (ConversationId, TaskId, EntryId) and object Cursors across all lifecycle hooks", async () => {
    assert.equal(normalizeRoamIdKey(1), "1");
    assert.equal(normalizeRoamIdKey(0), "0");
    assert.equal(normalizeRoamIdKey(Number.NaN), "");
    assert.equal(normalizeRoamIdKey("  conv-7  "), "conv-7");
    assert.equal(formatRoamSessionId("sess-num", 1), "pi-roam:sess-num:1");

    const resolvedConvIds: Array<number | string> = [];
    const seenEnvs: Array<Readonly<Record<string, string>> | undefined> = [];
    const recordedPayloads: Array<Record<string, unknown>> = [];
    let blockNextPreTool = false;

    const env = createMockEnv("local:num", "/tmp/ws-num", "/usr/local/bin/fireclick");
    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        seenEnvs.push(options.env);
        let stdinBuf = "";
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write(data) {
            stdinBuf += typeof data === "string" ? data : new TextDecoder().decode(data);
          },
          closeStdin() {
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            recordedPayloads.push(parsed);
            const evName = parsed["hook_event_name"];
            let reply: Record<string, unknown> = {};
            if (evName === "SessionStart") {
              reply = { hookSpecificOutput: { additionalContext: "[session-brief-num]" } };
            } else if (evName === "before_agent_start") {
              reply = { hookSpecificOutput: { additionalContext: "[turn-brief-num]" } };
            } else if (evName === "tool_call") {
              if (blockNextPreTool) {
                blockNextPreTool = false;
                reply = { block: true, reason: "Guardrail blocked destructive edit" };
              } else {
                reply = { hookSpecificOutput: { additionalContext: "[pre-tool-advisory]" } };
              }
            } else if (evName === "tool_result") {
              reply = { hookSpecificOutput: { additionalContext: "[post-tool-advisory]" } };
            } else if (evName === "agent_end") {
              reply = { fireclick_archive_ack: "committed" };
            }
            options.onStdout(new TextEncoder().encode(JSON.stringify(reply)));
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };

    const bridge = new FireclickRoamBridge<undefined, number, number, number>({
      sessionId: "sess-num",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async (conversationId) => {
        resolvedConvIds.push(conversationId);
        return env;
      },
      getStarter: () => starter,
    });

    const api = createMockHookApi<number, number>(42, 1);

    // 1. beforeRequest with numeric conversationId=1 & taskId=42
    const reqOut = await bridge.beforeRequest(
      { messages: [{ role: "user", content: "Run tests", timestamp: 1000 }] },
      api,
      undefined,
    );
    assert.ok(reqOut !== undefined);
    assert.equal(typeof resolvedConvIds[0], "number");
    assert.equal(resolvedConvIds[0], 1);
    assert.equal(seenEnvs[0]?.["FIRECLICK_SESSION_ID"], "pi-roam:sess-num:1");
    assert.equal(recordedPayloads[0]?.["session_id"], "pi-roam:sess-num:1");

    // 2. beforeTool for every non-read-only tool (`bash`, `codemode`, `write`, `edit`) must succeed!
    for (const toolName of ["bash", "codemode", "write", "edit"]) {
      const beforeRes = await bridge.beforeTool(
        {
          id: `call-${toolName}`,
          name: toolName,
          arguments: toolName === "bash" ? { command: "echo ok" } : { path: "src/app.ts" },
          parent: toolName === "edit" ? { taskId: 41, callId: "outer-codemode" } : undefined,
        },
        api,
        undefined,
      );
      assert.equal(
        beforeRes,
        undefined,
        `beforeTool(${toolName}) must not block or throw on numeric conversationId`,
      );
    }

    // 3. Explicit guardrail deny still blocks cleanly with numeric IDs.
    blockNextPreTool = true;
    const blockedRes = await bridge.beforeTool(
      { id: "call-blocked", name: "edit", arguments: { path: "src/danger.ts" } },
      api,
      undefined,
    );
    assert.deepEqual(blockedRes, { block: "Guardrail blocked destructive edit" });

    // 4. afterTool with numeric parent.taskId bubbles staged notices up to outer call!
    const innerAfter = await bridge.afterTool(
      {
        id: "call-edit",
        name: "edit",
        arguments: { path: "src/app.ts" },
        parent: { taskId: 41, callId: "outer-codemode" },
      },
      { output: [{ type: "text", text: "ok" }] },
      api,
      undefined,
    );
    assert.equal(innerAfter, undefined);
    const outerAfter = await bridge.afterTool(
      { id: "outer-codemode", name: "codemode", arguments: {} },
      { output: [{ type: "text", text: "script done" }] },
      api,
      undefined,
    );
    const outerText = (outerAfter?.output ?? [])
      .filter((b): b is { readonly type: "text"; readonly text: string } => b.type === "text")
      .map((b) => b.text)
      .join("\n");
    assert.match(outerText, /\[pre-tool-advisory\]/);
    assert.match(outerText, /\[post-tool-advisory\]/);

    // 5. beforeCompact(1) bumps numeric conversation epoch and triggers source="compact"
    bridge.beforeCompact(1);
    const compactPayloadBefore = recordedPayloads.length;
    await bridge.beforeRequest(
      { messages: [{ role: "user", content: "After compact", timestamp: 2000 }] },
      createMockHookApi<number, number>(43, 1),
      undefined,
    );
    assert.equal(recordedPayloads[compactPayloadBefore]?.["source"], "compact");

    // 6. onRunEnd passes raw numeric minEntryId/maxEntryId and paginates Durable object Cursors via `page.next`!
    const seenQueries: Array<{
      readonly minEntryId?: number | undefined;
      readonly maxEntryId?: number | undefined;
    }> = [];
    const seenCursors: Array<{ readonly afterEntryId: number } | undefined> = [];
    const numericEntries: RoamEntryRecord<number>[] = [
      { id: 100, kind: "pi.user", model: [{ role: "user", content: "u1", timestamp: 1 }] },
      {
        id: 101,
        kind: "pi.assistant",
        model: [{ role: "assistant", content: [{ type: "text", text: "a1" }], timestamp: 2 }],
      },
      {
        id: 102,
        kind: "pi.assistant",
        model: [{ role: "assistant", content: [{ type: "text", text: "a2-final" }], timestamp: 3 }],
      },
    ];
    type ObjCursor = { readonly afterEntryId: number };
    const runEndApi: RoamRunEndApiLike<undefined, number, number, ObjCursor> = {
      conversationId: 1,
      entries: async (query, _limit, cursor) => {
        seenQueries.push({ minEntryId: query.minEntryId, maxEntryId: query.maxEntryId });
        seenCursors.push(cursor);
        if (cursor === undefined) {
          return { items: [numericEntries[0]!], next: { afterEntryId: 100 } };
        }
        if (cursor.afterEntryId === 100) {
          return { items: [numericEntries[1]!], next: { afterEntryId: 101 } };
        }
        return { items: [numericEntries[2]!], next: undefined };
      },
    };
    const payloadsBeforeStop = recordedPayloads.length;
    await bridge.onRunEnd(
      { kind: "answered", taskId: 42, first: 100, last: 102 },
      runEndApi,
      undefined,
    );
    assert.equal(seenQueries.length, 3);
    assert.equal(typeof seenQueries[0]?.minEntryId, "number");
    assert.equal(typeof seenQueries[0]?.maxEntryId, "number");
    assert.equal(seenQueries[0]?.minEntryId, 100);
    assert.equal(seenQueries[0]?.maxEntryId, 102);
    assert.deepEqual(seenCursors, [undefined, { afterEntryId: 100 }, { afterEntryId: 101 }]);
    const stopPayloads = recordedPayloads.slice(payloadsBeforeStop);
    assert.equal(stopPayloads.length, 3);
    assert.equal(stopPayloads[0]?.["generation_id"], "42");
    assert.equal(stopPayloads[0]?.["event_id"], "pi-roam-run-end-42-e100-100");
    assert.equal(stopPayloads[0]?.["archive_only"], true);
    assert.equal(stopPayloads[1]?.["event_id"], "pi-roam-run-end-42-e101-101");
    assert.equal(stopPayloads[1]?.["archive_only"], true);
    assert.equal(stopPayloads[2]?.["event_id"], "pi-roam-run-end-42-e102-102");
    assert.equal(stopPayloads[2]?.["archive_only"], undefined);
    assert.equal(stopPayloads[2]?.["last_assistant_message"], "a2-final");

    // 7. Cycle detection on repeated opaque object cursors terminates cleanly without duplicate archival.
    let loopPages = 0;
    const payloadsBeforeCycle = recordedPayloads.length;
    const cyclicEntry: RoamEntryRecord<number> = {
      id: 200,
      kind: "pi.user",
      model: [{ role: "user", content: "cyclic-only-once", timestamp: 200 }],
    };
    const cyclicApi: RoamRunEndApiLike<undefined, number, number, ObjCursor> = {
      conversationId: 1,
      entries: async () => {
        loopPages += 1;
        return { items: [cyclicEntry], next: { afterEntryId: 999 } };
      },
    };
    await bridge.onRunEnd(
      { kind: "answered", taskId: 44, first: 200, last: 205 },
      cyclicApi,
      undefined,
    );
    assert.equal(loopPages, 2, "repeated object cursor must terminate after first repeat");
    const cyclePayloads = recordedPayloads.slice(payloadsBeforeCycle);
    assert.equal(
      cyclePayloads.length,
      1,
      `cyclic cursor must archive entry 200 exactly once, got ${String(cyclePayloads.length)} batches`,
    );
    assert.equal(cyclePayloads[0]?.["archive_only"], true);
    const cycleMsgs = cyclePayloads[0]?.["messages"] as readonly { readonly content?: unknown }[];
    assert.deepEqual(
      cycleMsgs.map((m) => m.content),
      ["cyclic-only-once"],
    );

    // 8. Continued run under a new taskId overlapping already-committed numeric entries skips duplicates!
    const payloadsBeforeContinue = recordedPayloads.length;
    const continuedEntries: RoamEntryRecord<number>[] = [
      cyclicEntry, // id 200 already committed by taskId 44
      {
        id: 201,
        kind: "pi.assistant",
        model: [
          {
            role: "assistant",
            content: [{ type: "text", text: "continued-answer" }],
            timestamp: 201,
          },
        ],
      },
    ];
    await bridge.onRunEnd(
      { kind: "answered", taskId: 45, first: 200, last: 201 },
      {
        conversationId: 1,
        entries: async () => ({ items: continuedEntries, next: undefined }),
      },
      undefined,
    );
    const contPayloads = recordedPayloads.slice(payloadsBeforeContinue);
    assert.equal(contPayloads.length, 1);
    assert.equal(contPayloads[0]?.["generation_id"], "45");
    assert.equal(contPayloads[0]?.["archive_only"], undefined);
    assert.equal(contPayloads[0]?.["last_assistant_message"], "continued-answer");
    const contMsgs = contPayloads[0]?.["messages"] as readonly { readonly role?: string }[];
    assert.deepEqual(
      contMsgs.map((m) => m.role),
      ["assistant"],
      "continued run must skip entry 200 already committed by earlier task 44",
    );

    // 9. Retrying a continued task after partial batch failure MUST preserve its taskStartFloor
    //    even after >64 other conversations commit in between!
    let failEventOnce: string | null = "pi-roam-run-end-46-e102-102";
    const retryDispatched: Array<Record<string, unknown>> = [];
    const retryStarter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        let stdinBuf = "";
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write(data) {
            stdinBuf += typeof data === "string" ? data : new TextDecoder().decode(data);
          },
          closeStdin() {
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            retryDispatched.push(parsed);
            if (parsed["event_id"] === failEventOnce) {
              failEventOnce = null;
              options.onStdout(
                new TextEncoder().encode(JSON.stringify({ fireclick_archive_ack: "failed" })),
              );
              resolveExit(0);
              return;
            }
            options.onStdout(
              new TextEncoder().encode(JSON.stringify({ fireclick_archive_ack: "committed" })),
            );
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };
    const retryBridge = new FireclickRoamBridge<undefined, number, number, number>({
      sessionId: "sess-cont-retry",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => retryStarter,
    });
    await retryBridge.onRunEnd(
      { kind: "answered", taskId: 45, first: 100, last: 100 },
      {
        conversationId: 1,
        entries: async () => ({
          items: [
            {
              id: 100,
              kind: "pi.user",
              model: [{ role: "user", content: "old-100", timestamp: 1 }],
            },
          ],
        }),
      },
      undefined,
    );
    const contPages: RoamEntryRecord<number>[][] = [
      [{ id: 100, kind: "pi.user", model: [{ role: "user", content: "old-100", timestamp: 1 }] }],
      [{ id: 101, kind: "pi.user", model: [{ role: "user", content: "new-101", timestamp: 2 }] }],
      [
        {
          id: 102,
          kind: "pi.assistant",
          model: [
            { role: "assistant", content: [{ type: "text", text: "new-102" }], timestamp: 3 },
          ],
        },
      ],
    ];
    const contRetryApi: RoamRunEndApiLike<undefined, number, number, { readonly page: number }> = {
      conversationId: 1,
      entries: async (_q, _l, cur) => {
        const idx = cur?.page ?? 0;
        return {
          items: contPages[idx] ?? [],
          next: idx + 1 < contPages.length ? { page: idx + 1 } : undefined,
        };
      },
    };
    retryDispatched.length = 0;
    await retryBridge.onRunEnd(
      { kind: "answered", taskId: 46, first: 100, last: 102 },
      contRetryApi,
      undefined,
    );
    assert.deepEqual(
      retryDispatched.map((b) => [
        b["event_id"],
        (b["messages"] as readonly { content?: unknown }[])[0]?.content,
      ]),
      [
        ["pi-roam-run-end-46-e101-101", "new-101"],
        ["pi-roam-run-end-46-e102-102", [{ type: "text", text: "new-102" }]],
      ],
    );
    // Commit 4,100 other conversations (> MAX_TRACKED_WATERMARKS=4,096) before retrying Task 46
    // to prove `#committedNumericEntryHighWater` eviction cannot drop the pinned incomplete floor!
    for (let otherConv = 100; otherConv < 4_200; otherConv += 1) {
      await retryBridge.onRunEnd(
        { kind: "answered", taskId: 900 + otherConv, first: 1, last: 1 },
        {
          conversationId: otherConv,
          entries: async () => ({
            items: [
              { id: 1, kind: "pi.user", model: [{ role: "user", content: "other", timestamp: 1 }] },
            ],
          }),
        },
        undefined,
      );
    }
    retryDispatched.length = 0;
    await retryBridge.onRunEnd(
      { kind: "answered", taskId: 46, first: 100, last: 102 },
      contRetryApi,
      undefined,
    );
    assert.deepEqual(
      retryDispatched.map((b) => [
        b["event_id"],
        (b["messages"] as readonly { content?: unknown }[])[0]?.content,
      ]),
      [
        ["pi-roam-run-end-46-e101-101", "new-101"],
        ["pi-roam-run-end-46-e102-102", [{ type: "text", text: "new-102" }]],
      ],
      "retrying a continued task must preserve its original taskStartFloor and entry-span event_ids even after >64 other conversations commit",
    );
  });

  it("serializes concurrent onRunEnd notifications per conversation in FIFO order while allowing parallel conversations", async () => {
    const order: string[] = [];
    const env = createMockEnv("local:fifo", "/tmp/ws-fifo", "/bin/fc");
    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        let stdinBuf = "";
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write(data) {
            stdinBuf += typeof data === "string" ? data : new TextDecoder().decode(data);
          },
          closeStdin() {
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            order.push(
              `dispatch:${String(parsed["session_id"])}:${String(parsed["generation_id"])}`,
            );
            options.onStdout(
              new TextEncoder().encode(JSON.stringify({ fireclick_archive_ack: "committed" })),
            );
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };
    const bridge = new FireclickRoamBridge<undefined, number, number, number>({
      sessionId: "sess-fifo",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => starter,
    });

    let releaseRunA!: () => void;
    const runAGate = new Promise<void>((res) => {
      releaseRunA = res;
    });

    const runA = bridge.onRunEnd(
      { kind: "answered", taskId: 10, first: 1, last: 1 },
      {
        conversationId: 1,
        entries: async () => {
          order.push("enter:conv1:10");
          await runAGate;
          return {
            items: [
              { id: 1, kind: "pi.user", model: [{ role: "user", content: "A", timestamp: 1 }] },
            ],
          };
        },
      },
      undefined,
    );
    const runB = bridge.onRunEnd(
      { kind: "answered", taskId: 11, first: 2, last: 2 },
      {
        conversationId: 1,
        entries: async () => {
          order.push("enter:conv1:11");
          return {
            items: [
              { id: 2, kind: "pi.user", model: [{ role: "user", content: "B", timestamp: 2 }] },
            ],
          };
        },
      },
      undefined,
    );
    // Even when >64 other conversations run concurrently while conversation 1 is stalled,
    // conversation 1's active FIFO tail must NEVER be evicted before settling!
    const otherRuns: Promise<void>[] = [];
    for (let conv = 2; conv <= 70; conv += 1) {
      otherRuns.push(
        bridge.onRunEnd(
          { kind: "answered", taskId: 100 + conv, first: 1, last: 1 },
          {
            conversationId: conv,
            entries: async () => {
              order.push(`enter:conv${String(conv)}:${String(100 + conv)}`);
              return {
                items: [
                  {
                    id: 1,
                    kind: "pi.user",
                    model: [{ role: "user", content: `C-${String(conv)}`, timestamp: conv }],
                  },
                ],
              };
            },
          },
          undefined,
        ),
      );
    }

    await Promise.all(otherRuns);
    assert.ok(order.includes("dispatch:pi-roam:sess-fifo:2:102"));
    assert.ok(order.includes("dispatch:pi-roam:sess-fifo:70:170"));
    const runD = bridge.onRunEnd(
      { kind: "answered", taskId: 12, first: 3, last: 3 },
      {
        conversationId: 1,
        entries: async () => {
          order.push("enter:conv1:12");
          return {
            items: [
              { id: 3, kind: "pi.user", model: [{ role: "user", content: "D", timestamp: 3 }] },
            ],
          };
        },
      },
      undefined,
    );
    assert.equal(
      order.includes("enter:conv1:11"),
      false,
      "run B on conversation 1 must wait until run A finishes",
    );
    assert.equal(
      order.includes("enter:conv1:12"),
      false,
      "run D on conversation 1 must stay serialized even after >64 concurrent conversations",
    );

    releaseRunA();
    await Promise.all([runA, runB, runD]);

    const idxA = order.indexOf("dispatch:pi-roam:sess-fifo:1:10");
    const idxB = order.indexOf("dispatch:pi-roam:sess-fifo:1:11");
    const idxD = order.indexOf("dispatch:pi-roam:sess-fifo:1:12");
    assert.ok(
      idxA >= 0 && idxB > idxA && idxD > idxB,
      `expected A < B < D, got: ${JSON.stringify(order)}`,
    );
  });

  it("preserves own __proto__ properties and strips lone surrogates in rewritten spawn args, guards throwing cancel handles, and skips invalid_park", async () => {
    // 1. invalid_park synthetic diagnostic must skip PostToolUse subprocess dispatch.
    assert.equal(
      hasHarnessSynthesisDiagnostic([
        { severity: "error", message: "bad park", code: "invalid_park" },
      ]),
      true,
    );
    let postToolInvoked = 0;
    const env = createMockEnv("local:hardening", "/tmp/ws-h", "/bin/fc");
    const routeReply = {
      role: "scout",
      target_band: "band2-scout",
      family_mode: "open-frontier",
      policy: {
        allowed_models: [],
        denied_models: [],
        allowed_families: [],
        auto_cheap_cap_per_1m: 0.25,
      },
      recommended: {
        canonical_key: "deepseek-v4-1-flash",
        family: "deepseek",
        band: "band1-workhorse",
        effort: "low",
        supports_tools: true,
        openrouter_id: "deepseek/deepseek-v4.1-flash",
      },
      alternatives: [],
    };
    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, options) => {
        if (options.argv.includes("hook")) {
          postToolInvoked += 1;
        }
        let resolveExit!: (code: number) => void;
        const exited = new Promise<number>((res) => {
          resolveExit = res;
        });
        return {
          write() {},
          closeStdin() {
            const payload = options.argv.includes("route") ? routeReply : {};
            options.onStdout(new TextEncoder().encode(JSON.stringify(payload)));
            resolveExit(0);
          },
          close() {
            resolveExit(-1);
          },
          exited,
        };
      },
    };
    const bridge = new FireclickRoamBridge<undefined, number, number, number>({
      sessionId: "sess-hardening",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => env,
      getStarter: () => starter,
    });
    const afterInvalidPark = await bridge.afterTool(
      { id: "park-1", name: "edit", arguments: { path: "a.ts" } },
      {
        isError: true,
        output: [{ type: "text", text: "invalid park" }],
        diagnostics: [{ severity: "error", message: "invalid park", code: "invalid_park" }],
      },
      createMockHookApi<number, number>(1, 1),
      undefined,
    );
    assert.equal(afterInvalidPark, undefined);
    assert.equal(postToolInvoked, 0, "invalid_park diagnostic must skip PostToolUse subprocess");

    // 2. Own __proto__ JSON key in nested spawn schema stays an own data property on a plain Object.prototype object!
    const schemaWithProto = JSON.parse('{"__proto__":{"type":"string"},"ok":"x"}') as Record<
      string,
      unknown
    >;
    const spawnApi: RoamHookApiLike<undefined, number, number> = {
      ...createMockHookApi<number, number>(2, 1, {
        provider: "anthropic",
        modelId: "claude-opus-5-6",
      }),
      models: {
        getAvailable: async () => [
          {
            provider: "anthropic",
            id: "claude-opus-5-6",
            reasoning: true,
            cost: { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6 },
          },
          {
            provider: "openrouter",
            id: "deepseek/deepseek-v4.1-flash",
            reasoning: true,
            cost: { input: 0.05, output: 0.24, cacheRead: 0.024, cacheWrite: 0 },
          },
        ],
      },
    };
    const spawnRes = await bridge.beforeTool(
      {
        id: "spawn-proto",
        name: "pi__subagents__tools__spawn",
        arguments: {
          name: "scout-1",
          task: "inspect schema\uD83D",
          schema: schemaWithProto,
        },
      },
      spawnApi,
      undefined,
    );
    assert.ok(spawnRes?.arguments !== undefined);
    assert.equal(Object.getPrototypeOf(spawnRes.arguments), Object.prototype);
    assert.equal(spawnRes.arguments["task"], "inspect schema\uFFFD");
    const rewrittenSchema = spawnRes.arguments["schema"] as Record<string, unknown>;
    assert.equal(Object.getPrototypeOf(rewrittenSchema), Object.prototype);
    assert.equal(Object.hasOwn(rewrittenSchema, "__proto__"), true);
    assert.deepEqual(Object.getOwnPropertyDescriptor(rewrittenSchema, "__proto__")?.value, {
      type: "string",
    });

    // 3. Throwing cancelHandle.cancel() inside timeout callbacks must never hang or escape!
    const throwingCancelBridge = new FireclickRoamBridge<undefined, number, number, number>({
      sessionId: "sess-cancel-throw",
      memoKey: "fireclick.harness.turn-brief",
      timeouts: { beforeToolMs: 25, autoRouteMs: 25 },
      withCancel: (ctx) => ({
        context: ctx,
        cancel: () => {
          throw new Error("simulated cancel() failure");
        },
      }),
      resolveEnv: async () => new Promise<undefined>(() => {}),
      getStarter: () => starter,
    });
    const stalledToolRes = await throwingCancelBridge.beforeTool(
      { id: "stalled-1", name: "bash", arguments: { command: "echo hi" } },
      createMockHookApi<number, number>(3, 1),
      undefined,
    );
    assert.equal(stalledToolRes, undefined);

    const stalledSpawnApi: RoamHookApiLike<undefined, number, number> = {
      taskId: 4,
      conversationId: 1,
      models: spawnApi.models,
      agent: async () => new Promise(() => {}),
      memo: async () => undefined,
    };
    const stalledSpawnRes = await throwingCancelBridge.beforeTool(
      {
        id: "stalled-spawn",
        name: "pi__subagents__tools__spawn",
        arguments: { name: "scout-2", task: "inspect" },
      },
      stalledSpawnApi,
      undefined,
    );
    assert.equal(stalledSpawnRes, undefined);
  });

  it("fails open on unexpected internal exceptions in beforeTool and all other hooks without blocking tools", async () => {
    const throwingBridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-fail-open",
      memoKey: "fireclick.harness.turn-brief",
      withCancel: () => {
        throw new Error("simulated internal cancel-handle crash");
      },
      resolveEnv: async () => {
        throw new Error("simulated resolveEnv crash");
      },
      getStarter: () => {
        throw new Error("simulated getStarter crash");
      },
    });

    const throwingApi: RoamHookApiLike<undefined> = {
      taskId: 1,
      get conversationId(): number {
        throw new TypeError("simulated unexpected api.conversationId getter throw");
      },
      agent: async () => {
        throw new Error("simulated agent crash");
      },
      memo: async () => {
        throw new Error("simulated memo crash");
      },
    };

    // beforeTool MUST resolve to undefined (never throw, never return { block })!
    const beforeOut = await throwingBridge.beforeTool(
      { id: "c1", name: "bash", arguments: { command: "ls" } },
      throwingApi,
      undefined,
    );
    assert.equal(beforeOut, undefined);

    // Even a throwing call.arguments getter must fail open cleanly!
    const throwingCall = {
      id: "c2",
      name: "write",
      get arguments(): Readonly<Record<string, unknown>> {
        throw new Error("simulated bad arguments getter");
      },
    };
    const beforeBadCall = await throwingBridge.beforeTool(
      throwingCall,
      createMockHookApi(2, 1),
      undefined,
    );
    assert.equal(beforeBadCall, undefined);

    // beforeRequest, afterTool, beforeCompact, and onRunEnd must also fail open cleanly.
    const reqOut = await throwingBridge.beforeRequest(
      { messages: [{ role: "user", content: "hi", timestamp: 1 }] },
      throwingApi,
      undefined,
    );
    assert.equal(reqOut, undefined);

    const afterOut = await throwingBridge.afterTool(
      { id: "c1", name: "bash", arguments: { command: "ls" } },
      { output: [{ type: "text", text: "ok" }] },
      throwingApi,
      undefined,
    );
    assert.equal(afterOut, undefined);

    assert.doesNotThrow(() => {
      throwingBridge.beforeCompact({
        toString() {
          throw new Error("bad id");
        },
      } as unknown as RoamId);
    });

    const throwingRunEndApi: RoamRunEndApiLike<undefined> = {
      get conversationId(): number {
        throw new Error("simulated runEnd conversationId throw");
      },
      entries: async () => {
        throw new Error("simulated entries throw");
      },
    };
    await assert.doesNotReject(async () => {
      await throwingBridge.onRunEnd(
        { kind: "answered", taskId: 10, first: 1, last: 2 },
        throwingRunEndApi,
        undefined,
      );
    });
  });

  it("ignores unexpanded tilde paths from ExecutionEnv.absolutePath and accepts symlink fireclick binaries", async () => {
    let unexpandedFileInfoCalls = 0;
    const nonExpandingEnv: RoamExecutionEnv<undefined> = {
      id: "env-no-tilde",
      cwd: "/tmp/ws",
      absolutePath: async (raw) => ({ ok: true, value: raw }),
      fileInfo: async () => {
        unexpandedFileInfoCalls += 1;
        return { ok: true, value: { kind: "file" } };
      },
    };
    const bridge = new FireclickRoamBridge<undefined>({
      sessionId: "sess-bin",
      memoKey: "fireclick.harness.turn-brief",
      resolveEnv: async () => nonExpandingEnv,
      getStarter: () => undefined,
    });
    const fallbackBin = await bridge.resolveFireclickBinary(nonExpandingEnv, undefined);
    assert.equal(fallbackBin, "fireclick");
    assert.equal(
      unexpandedFileInfoCalls,
      0,
      "must not call fileInfo on an unexpanded leading tilde path",
    );

    const symlinkEnv: RoamExecutionEnv<undefined> = {
      id: "env-symlink",
      cwd: "/tmp/ws",
      absolutePath: async () => ({ ok: true, value: "/opt/dev/.agents/fireclick/bin/fireclick" }),
      fileInfo: async () => ({ ok: true, value: { kind: "symlink" } }),
    };
    const resolvedBin = await bridge.resolveFireclickBinary(symlinkEnv, undefined);
    assert.equal(resolvedBin, "/opt/dev/.agents/fireclick/bin/fireclick");
  });

  it("executes live fireclick binary end-to-end with numeric Durable IDs across beforeRequest, beforeTool, afterTool, beforeCompact, and onRunEnd", async () => {
    const binPath = resolveCompiledFireclickBinary();
    const tmpRoot = mkdtempSync(join(tmpdir(), "fc-pi-roam-num-live-"));
    const homeDir = join(tmpRoot, "fc-home");
    const repoDir = join(tmpRoot, "repo");
    mkdirSync(homeDir, { recursive: true });
    mkdirSync(repoDir, { recursive: true });

    try {
      spawnSync("git", ["init", "-q"], { cwd: repoDir });
      spawnSync("git", ["config", "user.email", "test@example.com"], { cwd: repoDir });
      spawnSync("git", ["config", "user.name", "Test"], { cwd: repoDir });
      writeFileSync(join(repoDir, "README.md"), "# Numeric ID live test\n", "utf8");
      mkdirSync(join(repoDir, "src"), { recursive: true });
      writeFileSync(join(repoDir, "src", "frozen.ts"), "export const v = 1;\n", "utf8");
      spawnSync("git", ["add", "."], { cwd: repoDir });
      spawnSync("git", ["commit", "-q", "-m", "init"], { cwd: repoDir });

      const envVars: NodeJS.ProcessEnv = {
        ...process.env,
        FIRECLICK_HOME: homeDir,
        FIRECLICK_NO_BG_WORKERS: "1",
      };
      for (const k of [
        "FIRECLICK_SUBPROCESS",
        "FIRECLICK_HARNESS",
        "CLAUDECODE",
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_SANDBOX",
        "CODEX_THREAD_ID",
        "GROK_SESSION_ID",
        "PI_SESSION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
      ]) {
        delete envVars[k];
      }
      const seedRes = spawnSync(
        binPath,
        [
          "--cwd",
          repoDir,
          "kb",
          "record",
          "--kind",
          "rule",
          "--title",
          "Freeze src/frozen.ts",
          "--body",
          "Never edit src/frozen.ts",
          "--authority",
          "human_decided",
          "--rule-effect",
          "block",
          "--freeze-paths",
          "--anchor",
          "file:src/frozen.ts",
          "--source-quote",
          "Never edit src/frozen.ts",
        ],
        { cwd: repoDir, env: envVars, encoding: "utf8" },
      );
      assert.equal(seedRes.status, 0, seedRes.stderr);

      const env = createMockEnv("local:num-live", repoDir, binPath);
      const starter: RoamMachineProcessStarter<undefined> = {
        start: async (_env, options) => {
          const [cmd, ...args] = options.argv;
          assert.ok(cmd !== undefined);
          const child = spawn(cmd, args, {
            cwd: repoDir,
            env: {
              ...envVars,
              ...options.env,
            },
            stdio: ["pipe", "pipe", "pipe"],
          });
          child.stdout.on("data", (chunk: Buffer) => {
            options.onStdout(new Uint8Array(chunk));
          });
          child.stderr.on("data", (chunk: Buffer) => {
            options.onStderr?.(new Uint8Array(chunk));
          });
          const exited = new Promise<number>((res, rej) => {
            child.on("error", rej);
            child.on("close", (code) => res(code ?? 1));
          });
          return {
            write(data) {
              child.stdin.write(data);
            },
            closeStdin() {
              child.stdin.end();
            },
            close() {
              child.kill("SIGKILL");
            },
            exited,
          };
        },
      };

      const bridge = new FireclickRoamBridge<undefined, number, number, number>({
        sessionId: "roam-num-live",
        memoKey: "fireclick.harness.turn-brief",
        resolveEnv: async () => env,
        getStarter: () => starter,
      });

      const api = createMockHookApi<number, number>(99, 7);
      await bridge.beforeRequest(
        { messages: [{ role: "user", content: "Numeric live check", timestamp: 5000 }] },
        api,
        undefined,
      );

      // Non-frozen non-read-only tools must all succeed with numeric conversationId=7.
      for (const toolName of ["bash", "codemode", "write", "edit"]) {
        const pre = await bridge.beforeTool(
          {
            id: `live-${toolName}`,
            name: toolName,
            arguments: toolName === "bash" ? { command: "echo live" } : { path: "README.md" },
          },
          api,
          undefined,
        );
        assert.equal(pre, undefined, `live beforeTool(${toolName}) with numeric ID must succeed`);
        await bridge.afterTool(
          {
            id: `live-${toolName}`,
            name: toolName,
            arguments: toolName === "bash" ? { command: "echo live" } : { path: "README.md" },
          },
          { output: [{ type: "text", text: `${toolName} ok` }] },
          api,
          undefined,
        );
      }

      // Positive control: real guardrail block on src/frozen.ts STILL blocks with numeric conversationId=7!
      const blockedFrozen = await bridge.beforeTool(
        {
          id: "live-frozen-edit",
          name: "edit",
          arguments: { path: "src/frozen.ts", oldText: "1", newText: "2" },
        },
        api,
        undefined,
      );
      assert.ok(
        blockedFrozen !== undefined && typeof blockedFrozen.block === "string",
        `expected frozen-path edit to be blocked by real fireclick guardrail, got: ${JSON.stringify(blockedFrozen)}`,
      );

      bridge.beforeCompact(7);
      await bridge.onRunEnd(
        { kind: "answered", taskId: 99, first: 500, last: 501 },
        {
          conversationId: 7,
          entries: async (query) => {
            assert.equal(query.minEntryId, 500);
            assert.equal(query.maxEntryId, 501);
            return {
              items: [
                {
                  id: 500,
                  kind: "pi.user",
                  model: [{ role: "user", content: "numericLiveSentinelTurn", timestamp: 5001 }],
                },
                {
                  id: 501,
                  kind: "pi.assistant",
                  model: [
                    {
                      role: "assistant",
                      content: [{ type: "text", text: "numericLiveReply" }],
                      timestamp: 5002,
                    },
                  ],
                },
              ],
            };
          },
        },
        undefined,
      );

      const searchRes = spawnSync(
        binPath,
        ["--cwd", repoDir, "sessions", "search", "numericLiveSentinelTurn", "--json"],
        {
          env: envVars,
          encoding: "utf8",
        },
      );
      assert.equal(searchRes.status, 0, searchRes.stderr);
      const parsed = JSON.parse(searchRes.stdout) as { readonly hits?: readonly unknown[] };
      assert.ok(
        (parsed.hits?.length ?? 0) >= 1,
        `expected numeric-ID onRunEnd turn in L2 sessions.db, got: ${searchRes.stdout}`,
      );
    } finally {
      rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  it("keeps worker.ts free of unsafe type casts and passes real Pi Roam plugin check + tsc when Pi Roam runtime is installed", () => {
    const workerSrc = readFileSync(join(REPO_ROOT, "plugins/pi-roam/worker.ts"), "utf8");
    assert.equal(
      /\bas\s+unknown\s+as\b/.test(workerSrc),
      false,
      "worker.ts must never hide Durable type mismatches behind `as unknown as` casts",
    );
    assert.equal(
      /\bas\s+[A-Z]/.test(workerSrc),
      false,
      "worker.ts must align structurally with @earendil-works/pi-roam types without unsafe casts",
    );
    for (const hookName of [
      "beforeRequest",
      "onRunEnd",
      "beforeTool",
      "afterTool",
      "beforeCompact",
    ]) {
      assert.ok(workerSrc.includes(hookName), `worker.ts must register ${hookName}`);
    }

    // Discover an installed Pi Roam runtime dynamically (env override or standard user install dirs).
    const candidateNodeModules: Array<{
      readonly nodeModules: string;
      readonly nodeBin?: string;
    }> = [];
    const envNm = process.env["PI_ROAM_NODE_MODULES"];
    if (envNm !== undefined && envNm.trim().length > 0) {
      candidateNodeModules.push({ nodeModules: envNm.trim() });
    }
    const home = homedir();
    const macRuntimeBase = join(home, "Library", "Application Support", "Pi", "runtime");
    try {
      for (const entry of readdirSync(macRuntimeBase)) {
        candidateNodeModules.push({
          nodeModules: join(macRuntimeBase, entry, "pi-roam", "node_modules"),
          nodeBin: join(macRuntimeBase, entry, "node", "bin", "node"),
        });
      }
    } catch {
      // Not installed at macOS runtime path.
    }
    const linuxInstallBase = join(home, ".local", "share", "pi", "install", "pi-roam");
    try {
      for (const entry of readdirSync(linuxInstallBase)) {
        candidateNodeModules.push({
          nodeModules: join(linuxInstallBase, entry, "node_modules"),
          nodeBin: join(linuxInstallBase, entry, "node", "bin", "node"),
        });
      }
    } catch {
      // Not installed at Linux runtime path.
    }

    const parseSemver = (v: string): readonly [number, number, number] => {
      const m = /^(\d+)\.(\d+)\.(\d+)/.exec(v.trim());
      return m !== null ? [Number(m[1]), Number(m[2]), Number(m[3])] : [0, 0, 0];
    };
    const validCandidates = candidateNodeModules
      .map((c) => {
        try {
          const pkgPath = join(c.nodeModules, "@earendil-works", "pi-roam", "package.json");
          const cliPath = join(c.nodeModules, "@earendil-works", "pi-roam", "dist", "pi-roam.js");
          if (!statSync(cliPath).isFile()) return null;
          const pkg = JSON.parse(readFileSync(pkgPath, "utf8")) as { readonly version?: string };
          return { ...c, semver: parseSemver(pkg.version ?? "0.0.0") };
        } catch {
          return null;
        }
      })
      .filter((c): c is NonNullable<typeof c> => c !== null)
      .sort(
        (a, b) =>
          b.semver[0] - a.semver[0] || b.semver[1] - a.semver[1] || b.semver[2] - a.semver[2],
      );

    const found = validCandidates[0];
    if (found === undefined) {
      // Clean-room CI without Pi Roam installed: static checks above still ran.
      return;
    }

    const piRoamJs = join(found.nodeModules, "@earendil-works", "pi-roam", "dist", "pi-roam.js");
    const nodeExe =
      found.nodeBin !== undefined && isExecutable(found.nodeBin) ? found.nodeBin : process.execPath;
    const checkRes = spawnSync(
      nodeExe,
      [piRoamJs, "plugin", "check", join(REPO_ROOT, "plugins/pi-roam")],
      { encoding: "utf8" },
    );
    assert.equal(
      checkRes.status,
      0,
      `pi-roam plugin check failed:\n${checkRes.stdout}\n${checkRes.stderr}`,
    );

    const tscCheck = spawnSync("tsc", ["--version"], { encoding: "utf8" });
    if (tscCheck.status !== 0) {
      return;
    }
    const tcDir = mkdtempSync(join(tmpdir(), "fc-pi-roam-tsc-"));
    try {
      symlinkSync(found.nodeModules, join(tcDir, "node_modules"), "dir");
      symlinkSync(join(REPO_ROOT, "plugins/pi-roam"), join(tcDir, "plugin"), "dir");
      writeFileSync(
        join(tcDir, "tsconfig.json"),
        JSON.stringify(
          {
            extends: "@earendil-works/pi-roam/tsconfig.plugin.json",
            compilerOptions: { noEmit: true },
            include: ["plugin/*.ts"],
          },
          null,
          2,
        ),
        "utf8",
      );
      const tscRes = spawnSync("tsc", ["-p", join(tcDir, "tsconfig.json")], { encoding: "utf8" });
      assert.equal(
        tscRes.status,
        0,
        `tsc against real @earendil-works/pi-roam types failed:\n${tscRes.stdout}\n${tscRes.stderr}`,
      );
    } finally {
      rmSync(tcDir, { recursive: true, force: true });
    }
  });
});
