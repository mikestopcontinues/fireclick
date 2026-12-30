#!/usr/bin/env node
// Comprehensive unit + live end-to-end verification suite for `plugins/pi-roam` (`fireclick.harness`).
// Exercises:
//   1. Classifiers, surrogate-safe Unicode truncation, and lone-surrogate sanitization
//   2. `resolveFireclickBinary` per-env.id caching, positive TTL expiry, and start-failure invalidation
//   3. `beforeRequest` real `SessionStart` + `before_agent_start` Turn-1 handshake, Durable memo KV-cache
//      stability, transient-failure non-memoization, and durable compaction-epoch resets
//   4. `beforeTool` guardrail blocking, read-only / self-tool / recursive-bash skip, and nested advisory bubbling
//   5. `afterTool` staged+post notice injection, deduplication/caps, nested Code Mode bubbling, and abort skip
//   6. `onRunEnd` full multi-page pagination (>200 entries) with deterministic per-batch `event_id`s
//   7. End-to-end deadline + `withCancel` propagation across stalled `resolveEnv`, `fileInfo`, and `start()`
//      (including late-resolving `proc.close()` cleanup) and LRU conversation map bounds
//   8. Live end-to-end integration against the REAL compiled `fireclick` binary (SessionStart fingerprint,
//      L0 brief, PreToolUse block, Unicode boundary hook payloads, split UTF-8 stdout, and real L2 Stop
//      archival with JSON-parsed 0-hit pre-check, exact `session_id` match, `sessions read`, and replay idempotency)
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import {
  accessSync,
  constants,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import {
  FireclickRoamBridge,
  formatRoamSessionId,
  hasHarnessSynthesisDiagnostic,
  isFireclickSelfTool,
  isPureReadOnlyPreTool,
  isRecursiveFireclickShellCommand,
  replaceLoneSurrogates,
  sanitizeMessagesForStopHook,
  summarizeToolOutputForHook,
  truncateUnicodeSafe,
  type RoamEntryRecord,
  type RoamExecutionEnv,
  type RoamHookApiLike,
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

function createMockHookApi(
  taskId: string,
  conversationId: string,
  model: { readonly provider: string; readonly modelId: string } = {
    provider: "anthropic",
    modelId: "claude-sonnet-5",
  },
): RoamHookApiLike<undefined> {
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

  it("truncates supplementary Unicode safely without splitting UTF-16 surrogate pairs", () => {
    // Emoji `🚀` is 2 UTF-16 code units (\uD83D\uDE80).
    assert.equal(truncateUnicodeSafe("a🚀b", 2), "a");
    assert.equal(truncateUnicodeSafe("a🚀b", 3), "a🚀");
    assert.equal(truncateUnicodeSafe("🚀", 1), "");
    assert.equal(replaceLoneSurrogates(`ok\uD83Dmid\uDE80end`), "ok\uFFFDmid\uFFFDend");

    // Place a 2-unit emoji right across the 16,384 code-unit truncation boundary.
    const boundaryStr = `${"x".repeat(16_383)}🚀tail`;
    const toolOut = summarizeToolOutputForHook([{ type: "text", text: boundaryStr }]);
    assert.equal(toolOut.length, 1);
    const firstOut = toolOut[0];
    const clippedText =
      firstOut !== undefined && typeof firstOut["text"] === "string" ? firstOut["text"] : "";
    assert.equal(
      hasLoneSurrogate(clippedText),
      false,
      "tool output must have zero lone surrogates",
    );
    assert.match(clippedText, /\.\.\.\[truncated\]$/);

    const stopSanitized = sanitizeMessagesForStopHook([
      {
        id: "u1",
        kind: "pi.user",
        model: [{ role: "user", content: boundaryStr, timestamp: 1 }],
      },
      {
        id: "a1",
        kind: "pi.assistant",
        model: [
          { role: "assistant", content: [{ type: "text", text: boundaryStr }], timestamp: 2 },
        ],
      },
    ]);
    const stopUserContent = stopSanitized.messages[0]?.content;
    assert.equal(typeof stopUserContent, "string");
    assert.equal(
      hasLoneSurrogate(typeof stopUserContent === "string" ? stopUserContent : ""),
      false,
    );
    assert.equal(hasLoneSurrogate(stopSanitized.lastAssistantMessage), false);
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

    // Round 1 of Turn 1: invokes SessionStart then before_agent_start on SSH env.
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
    assert.equal(startPayload["hookEventName"], "SessionStart");
    assert.equal(startPayload["session_id"], formatRoamSessionId("sess-1", "conv-main"));
    assert.equal(startPayload["model"], "anthropic/claude-sonnet-5");
    assert.equal(turnPayload["hook_event_name"], "before_agent_start");
    assert.equal(turnPayload["hookEventName"], "UserPromptSubmit");
    assert.equal(turnPayload["prompt"], "Start task 1");
    assert.equal(r1?.messages[0]?.content, "Start task 1\n\n[SESSION-BRIEF-1]\n\n[TURN-1-SKILLS]");

    // Round 2 of Turn 1 (same GenerationTask after tool call): 0 extra subprocesses, identical prefix!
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
    assert.equal(calls.length, 2, "Round 2 of the same generation must reuse Durable memo");
    assert.equal(
      r1Round2?.messages[0]?.content,
      "Start task 1\n\n[SESSION-BRIEF-1]\n\n[TURN-1-SKILLS]",
    );

    // Turn 2 (no compaction): only before_agent_start fires (1 call), Turn 1 prefix stays identical!
    const userTurn2: RoamMessage = { role: "user", content: "Follow-up task 2", timestamp: 1500 };
    const apiRun2 = createMockHookApi("gen-2", "conv-main");
    const r2 = await bridge.beforeRequest({ messages: [userTurn1, userTurn2] }, apiRun2, undefined);
    assert.equal(calls.length, 3);
    assert.equal(r2?.messages[0]?.content, "Start task 1\n\n[SESSION-BRIEF-1]\n\n[TURN-1-SKILLS]");
    assert.equal(r2?.messages[1]?.content, "Follow-up task 2\n\n[TURN-2-DELTA]");

    // Switch conversation to a different machine env without installed binary -> falls back to PATH `fireclick`.
    // Trigger compaction -> pre-compaction briefs are cleared and Turn 3 sends `source: "compact"`.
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
    assert.equal(payload3["hook_event_name"], "before_agent_start");
    assert.equal(payload3["source"], "compact");
    assert.equal(r3?.messages[0]?.content, "Continue after compact\n\n[RESUMED AFTER COMPACT]");
  });

  it("preserves compaction reset and avoids memoizing null on transient failures, and invalidates memo on epoch bump", async () => {
    let shouldFail = true;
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
            if (shouldFail) {
              resolveExit(1);
              return;
            }
            const tag = parsed["source"] === "compact" ? "[COMPACT-RECOVERED]" : "[OK]";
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

    const api = createMockHookApi("gen-retry", "conv-retry");
    const msg: RoamMessage = { role: "user", content: "Resume work", timestamp: 3000 };

    bridge.beforeCompact("conv-retry");
    // Attempt 1 fails transiently -> must NOT consume compaction reset or memoize `null`.
    const failed = await bridge.beforeRequest({ messages: [msg] }, api, undefined);
    assert.equal(failed, undefined);

    // Attempt 2 succeeds on the SAME GenerationTask API -> still carries `source: "compact"`!
    shouldFail = false;
    const recovered = await bridge.beforeRequest({ messages: [msg] }, api, undefined);
    assert.ok(recovered !== undefined);
    const recoveredContent = recovered.messages[0]?.content;
    assert.equal(typeof recoveredContent, "string");
    assert.match(
      typeof recoveredContent === "string" ? recoveredContent : "",
      /\[COMPACT-RECOVERED\]/,
    );
    const recoveryPayloads = seenPayloads.slice(-2);
    assert.ok(
      recoveryPayloads.some((p) => p["source"] === "compact"),
      "retry after transient failure must still transmit source='compact'",
    );

    // Bump compaction epoch again even on the same API -> invalidates prior epoch memo!
    const countBeforeBump = seenPayloads.length;
    bridge.beforeCompact("conv-retry");
    const afterSecondCompact = await bridge.beforeRequest({ messages: [msg] }, api, undefined);
    assert.ok(seenPayloads.length > countBeforeBump, "epoch bump must bypass stale epoch memo");
    const secondCompactContent = afterSecondCompact?.messages[0]?.content;
    assert.equal(typeof secondCompactContent, "string");
    assert.match(
      typeof secondCompactContent === "string" ? secondCompactContent : "",
      /\[COMPACT-RECOVERED\]/,
    );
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

    // 1. Initial call populates positive cache; immediate second call hits cache (0 extra fileInfo).
    assert.deepEqual(
      await bridge.invokeHook("c1", { hook_event_name: "tool_call" }, 500, undefined),
      {
        ok: true,
      },
    );
    assert.deepEqual(
      await bridge.invokeHook("c1", { hook_event_name: "tool_call" }, 500, undefined),
      {
        ok: true,
      },
    );
    assert.equal(fileInfoCalls, 1);

    // 2. Advance past 5-minute positive TTL -> re-stats binary path.
    fakeNow += 5 * 60_000 + 1;
    assert.deepEqual(
      await bridge.invokeHook("c1", { hook_event_name: "tool_call" }, 500, undefined),
      {
        ok: true,
      },
    );
    assert.equal(fileInfoCalls, 2);

    // 3. Cached `/opt/v1/fireclick` disappears before TTL expires -> start throws -> invalidates cache
    //    and retries once using PATH fallback `fireclick`!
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
    // 1. Stalled resolveEnv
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
    const t0 = Date.now();
    const res1 = await stalledResolveBridge.invokeHook("c1", {}, 40, ctx1);
    assert.equal(res1, null);
    assert.equal(ctx1.aborted, true, "withCancel must be invoked on resolveEnv timeout");
    assert.equal(cancelCount, 1);
    assert.ok(Date.now() - t0 < 1000);

    // 2. Stalled fileInfo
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
    assert.equal(ctx2.aborted, true, "withCancel must be invoked on fileInfo timeout");

    // 3. Stalled starter.start() that resolves AFTER timeout -> late process MUST be closed!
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
    assert.equal(lateProcClosed, true, "late-resolving process after timeout must be closed");
  });

  it("paginates onRunEnd across >200 entries without dropping tail entries or final lastAssistantMessage", async () => {
    const dispatched: Array<Record<string, unknown>> = [];
    const env = createMockEnv("local:pages", "/tmp/ws", "/bin/fc");
    const starter: RoamMachineProcessStarter<undefined> = {
      start: async (_env, _options) => {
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
            dispatched.push(JSON.parse(stdinBuf) as Record<string, unknown>);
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

    // Build 250 entries across 3 pages (100 + 100 + 50), with the true final answer at entry #250.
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

    const runEndApi: RoamRunEndApiLike<undefined> = {
      conversationId: "conv-pages",
      entries: async (_query, limit, cursor) => {
        const start = cursor !== undefined ? Number(cursor) : 0;
        const slice = allEntries.slice(start, start + limit);
        const nextIdx = start + slice.length;
        return {
          items: slice,
          nextCursor: nextIdx < allEntries.length ? String(nextIdx) : undefined,
        };
      },
    };

    await bridge.onRunEnd(
      { kind: "answered", taskId: "gen-250", first: "e1", last: "e250" },
      runEndApi,
      undefined,
    );

    assert.equal(dispatched.length, 3, "expected 3 paginated Stop batches for 250 entries");
    assert.equal(dispatched[0]?.["event_id"], "pi-roam-run-end-gen-250");
    assert.equal(dispatched[1]?.["event_id"], "pi-roam-run-end-gen-250-p1");
    assert.equal(dispatched[2]?.["event_id"], "pi-roam-run-end-gen-250-p2");
    assert.equal(dispatched[0]?.["last_assistant_message"], "");
    assert.equal(dispatched[1]?.["last_assistant_message"], "");
    assert.equal(dispatched[2]?.["last_assistant_message"], "answer-250");

    const totalArchivedMessages = dispatched.reduce((sum, batch) => {
      const msgs = Array.isArray(batch["messages"]) ? batch["messages"] : [];
      return sum + msgs.length;
    }, 0);
    assert.equal(totalArchivedMessages, 250, "all 250 entries must be archived without truncation");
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

    // 1. Read-only and self tools bypass PreToolUse with 0 subprocess calls.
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

    // 2. Blocked edit returns `{ block: reason }`.
    const blocked = await bridge.beforeTool(
      { id: "c2", name: "edit", arguments: { path: "frozen.ts" } },
      api,
      undefined,
    );
    assert.deepEqual(blocked, { block: "frozen.ts is locked by human rule" });

    // 3. Nested Code Mode tool calls bubble notices to outer `codemode` call output, deduplicated & capped at 16.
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
    assert.equal(rustMatches.length, 1, "duplicate nested notices must be deduplicated");
    assert.doesNotMatch(
      outerTexts,
      /\[notice-19\]/,
      "per-parent staged notices must be capped at 16",
    );

    // 4. Aborted/synthetic tool results skip PostToolUse with 0 subprocess calls.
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
    assert.equal(calls.length, callsBeforeAbort, "aborted tool must not invoke subprocess");

    // 5. Hung subprocess times out cleanly, closes the process, and fails open.
    const timedOutRes = await bridge.beforeTool(
      { id: "c-hang", name: "edit", arguments: { path: "hang.ts" } },
      api,
      undefined,
    );
    assert.equal(timedOutRes, undefined);
    assert.equal(closedTimedOut, true);
  });

  it("evicts oldest conversation state via LRU once >64 conversations are tracked", async () => {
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

    // Touch 66 distinct conversations (exceeds MAX_TRACKED_CONVERSATIONS = 64).
    for (let i = 0; i < 66; i += 1) {
      const convId = `conv-${String(i)}`;
      await bridge.beforeRequest(
        { messages: [{ role: "user", content: `msg-${String(i)}`, timestamp: i }] },
        createMockHookApi(`gen-${String(i)}`, convId),
        undefined,
      );
    }

    // conv-0 was evicted from `#seenConversations`, so a new turn on conv-0 re-runs SessionStart;
    // conv-65 is still tracked, so a new turn on conv-65 skips SessionStart!
    const sid0 = formatRoamSessionId("sess-lru", "conv-0");
    const sid65 = formatRoamSessionId("sess-lru", "conv-65");
    const before0 = (eventsByConv.get(sid0) ?? []).length;
    const before65 = (eventsByConv.get(sid65) ?? []).length;

    await bridge.beforeRequest(
      { messages: [{ role: "user", content: "follow-up-0", timestamp: 900 }] },
      createMockHookApi("gen-follow-0", "conv-0"),
      undefined,
    );
    await bridge.beforeRequest(
      { messages: [{ role: "user", content: "follow-up-65", timestamp: 901 }] },
      createMockHookApi("gen-follow-65", "conv-65"),
      undefined,
    );

    assert.deepEqual(
      (eventsByConv.get(sid0) ?? []).slice(before0),
      ["SessionStart", "before_agent_start"],
      "evicted oldest conversation should re-initialize cleanly",
    );
    assert.deepEqual(
      (eventsByConv.get(sid65) ?? []).slice(before65),
      ["before_agent_start"],
      "recently active conversation should remain tracked within LRU cap",
    );
  });

  it("executes end-to-end against the real compiled fireclick binary (SessionStart fingerprint, L0 brief, PreToolUse block, Unicode boundary, and verified L2 Stop archival)", async () => {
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

      const envVars = {
        ...process.env,
        FIRECLICK_HOME: fcHome,
        FIRECLICK_NO_BG_WORKERS: "1",
      };

      // Seed a real human_decided blocking rule anchored to src/locked.ts.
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
          "Do not modify locked config",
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

      // Real Node-backed MachineProcessStarter invoking the compiled fireclick binary directly
      // and feeding stdout in 1-byte chunks to prove split multi-byte UTF-8 reassembly.
      const liveStarter: RoamMachineProcessStarter<undefined> = {
        start: async (env, options) => {
          const [cmd, ...args] = options.argv;
          assert.ok(cmd !== undefined);
          const child = spawn(cmd, args, {
            cwd: env.cwd,
            env: { ...envVars, ...options.env },
            stdio: ["pipe", "pipe", "pipe"],
          });
          child.stdout.on("data", (chunk: Buffer) => {
            // Emit split byte chunks (2 bytes at a time) to exercise multi-byte UTF-8 decoding.
            for (let i = 0; i < chunk.length; i += 2) {
              options.onStdout(new Uint8Array(chunk.subarray(i, Math.min(i + 2, chunk.length))));
            }
          });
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

      const env = createMockEnv("local:live-test", repo, fcBin);
      const bridge = new FireclickRoamBridge<undefined>({
        sessionId: "roam-live-1",
        memoKey: "fireclick.harness.turn-brief",
        resolveEnv: async () => env,
        getStarter: () => liveStarter,
      });
      const api = createMockHookApi("gen-live-1", "conv-live");

      // 1. Turn 1 beforeRequest runs real SessionStart (persisting workspace_stack_fingerprint)
      //    + before_agent_start (injecting the real L0 Knowledge Brief).
      const req = await bridge.beforeRequest(
        { messages: [{ role: "user", content: "Inspect src/locked.ts 🚀", timestamp: 5000 }] },
        api,
        undefined,
      );
      assert.ok(req !== undefined, "expected real L0 brief injection");
      assert.match(String(req.messages[0]?.content), /Do not modify locked config/);

      // Verify real Rust `SessionStart` persisted `workspace_stack_fingerprint` in hook state!
      const storesDir = join(fcHome, "stores");
      assert.ok(existsSync(storesDir), "expected project store under FIRECLICK_HOME");
      let foundRustFingerprint = false;
      for (const projEntry of readdirSync(storesDir)) {
        const projDir = join(storesDir, projEntry);
        for (const f of readdirSync(projDir)) {
          if (f.startsWith("hook-state-") && f.endsWith(".json")) {
            const raw = readFileSync(join(projDir, f), "utf8");
            if (raw.includes("workspace_stack_fingerprint") && raw.includes("rust")) {
              foundRustFingerprint = true;
            }
          }
        }
      }
      assert.equal(
        foundRustFingerprint,
        true,
        "Turn 1 SessionStart must persist workspace_stack_fingerprint in Rust hook state",
      );

      // 2. beforeTool enforces the real Rust PreToolUse block on src/locked.ts.
      const blocked = await bridge.beforeTool(
        { id: "tc-lock", name: "edit", arguments: { path: "src/locked.ts", new_text: "bad" } },
        api,
        undefined,
      );
      assert.ok(
        blocked?.block !== undefined,
        "expected real Rust PreToolUse block on src/locked.ts",
      );
      assert.match(blocked.block, /Do not modify locked config|locked|block/i);

      // 3. beforeTool allows edits to unguarded src/open.ts, and afterTool accepts supplementary Unicode
      //    straddling the 16,384 code-unit truncation boundary without Rust serde_json rejection.
      const allowed = await bridge.beforeTool(
        { id: "tc-open", name: "edit", arguments: { path: "src/open.ts", new_text: "good" } },
        api,
        undefined,
      );
      assert.equal(allowed, undefined);
      const unicodeBoundary = `${"a".repeat(16_383)}🚀after`;
      await bridge.afterTool(
        { id: "tc-open", name: "edit", arguments: { path: "src/open.ts" } },
        { output: [{ type: "text", text: unicodeBoundary }] },
        api,
        undefined,
      );

      // 4. Positive control BEFORE onRunEnd: `sessions search` must return count === 0 and hits === [].
      const preSearch = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "sessions", "search", "unique-roam-l2-marker"],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(preSearch.status, 0, `pre-stop sessions search failed: ${preSearch.stderr}`);
      const preParsed = JSON.parse(preSearch.stdout) as {
        count: number;
        hits: Array<{ session_id?: string }>;
      };
      assert.equal(preParsed.count, 0, "expected 0 hits before onRunEnd archives turns");
      assert.equal(preParsed.hits.length, 0);

      // 5. onRunEnd archives the real L2 session (including boundary Unicode) into SQLite `sessions.db`.
      const runEndApi: RoamRunEndApiLike<undefined> = {
        conversationId: "conv-live",
        entries: async () => ({
          items: [
            {
              id: "e1",
              kind: "pi.user",
              model: [
                {
                  role: "user",
                  content: `Check locked config policy ${"z".repeat(16_383)}🚀tail`,
                  timestamp: 5000,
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

      // 6. Prove L2 archiving succeeded via parsed JSON search + exact session_id + sessions read!
      const expectedSessionId = formatRoamSessionId("roam-live-1", "conv-live");
      const postSearch = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "sessions", "search", "unique-roam-l2-marker"],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(postSearch.status, 0, `sessions search failed: ${postSearch.stderr}`);
      const postParsed = JSON.parse(postSearch.stdout) as {
        count: number;
        hits: Array<{ session_id?: string }>;
      };
      assert.ok(postParsed.count >= 1, `expected >=1 L2 hit after onRunEnd: ${postSearch.stdout}`);
      assert.ok(
        postParsed.hits.some((h) => h.session_id === expectedSessionId),
        `expected hit for ${expectedSessionId}: ${postSearch.stdout}`,
      );

      const readRes = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "sessions", "read", expectedSessionId],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(readRes.status, 0, `sessions read failed: ${readRes.stderr}`);
      const readParsed = JSON.parse(readRes.stdout) as {
        session_id: string;
        count: number;
        turns: Array<{ role: string; content: string }>;
      };
      assert.equal(readParsed.session_id, expectedSessionId);
      assert.equal(readParsed.count, 2, `expected 2 archived turns: ${readRes.stdout}`);
      assert.match(readParsed.turns[0]?.content ?? "", /Check locked config policy/);
      assert.match(readParsed.turns[1]?.content ?? "", /unique-roam-l2-marker/);

      // 7. Replaying onRunEnd with the identical taskId must be strictly idempotent (still 2 turns).
      await bridge.onRunEnd(
        { kind: "answered", taskId: "gen-live-1", first: "e1", last: "e2" },
        runEndApi,
        undefined,
      );
      const replayRead = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "sessions", "read", expectedSessionId],
        { cwd: repo, env: envVars, encoding: "utf8" },
      );
      assert.equal(replayRead.status, 0, `replay sessions read failed: ${replayRead.stderr}`);
      const replayParsed = JSON.parse(replayRead.stdout) as { count: number };
      assert.equal(
        replayParsed.count,
        2,
        "idempotent replay of onRunEnd with same taskId must not duplicate archived turns",
      );
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
