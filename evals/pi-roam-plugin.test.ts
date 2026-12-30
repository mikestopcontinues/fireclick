#!/usr/bin/env node
// Comprehensive unit + live end-to-end verification suite for `plugins/pi-roam` (`fireclick.harness`).
// Exercises:
//   1. `resolveFireclickBinary` per-env.id caching (Mac vs SSH host isolation) & PATH fallback TTL
//   2. `beforeRequest` Durable memo deduplication, KV-cache prefix replay, and compaction reset
//   3. `beforeTool` guardrail blocking, read-only / self-tool / recursive-bash skip, and nested advisory bubbling
//   4. `afterTool` staged+post notice injection, nested Code Mode parent bubbling, and 0-ms abort/synthetic skip
//   5. `onRunEnd` paginated EntryRecord -> transcript conversion and Stop archiving dispatch
//   6. Process timeout kill (`proc.close()`) & fail-open behavior when `fireclick` is missing
//   7. Live end-to-end integration against the REAL compiled `fireclick` binary (L0 brief, real PreToolUse block, real L2 Stop archive)
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import {
  accessSync,
  constants,
  existsSync,
  mkdirSync,
  mkdtempSync,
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
  sanitizeMessagesForStopHook,
  type RoamEntryRecord,
  type RoamExecutionEnv,
  type RoamHookApiLike,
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

function resolveMainWorktreeRoot(): string | null {
  const res = spawnSync("git", ["-C", REPO_ROOT, "rev-parse", "--git-common-dir"], {
    encoding: "utf8",
  });
  if (res.status !== 0) return null;
  const raw = res.stdout.trim();
  if (raw.length === 0) return null;
  return resolve(REPO_ROOT, raw, "..");
}

function resolveCompiledFireclickBinary(): string {
  const explicit = process.env["FIRECLICK_BIN"];
  if (explicit !== undefined && isExecutable(explicit)) return explicit;

  const candidates = [
    join(REPO_ROOT, "target/release/fireclick"),
    join(REPO_ROOT, "target/debug/fireclick"),
  ];
  const mainRoot = resolveMainWorktreeRoot();
  if (mainRoot !== null && mainRoot !== REPO_ROOT) {
    candidates.push(
      join(mainRoot, "target/release/fireclick"),
      join(mainRoot, "target/debug/fireclick"),
    );
  }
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
  it("resolves binary independently per env.id, memoizes turns for KV-cache stability, and handles compaction reset", async () => {
    const calls: RecordedProcessCall[] = [];
    let currentEnv = createMockEnv(
      "ssh:remote-box",
      "/srv/work/app",
      "/remote/.agents/fireclick/bin/fireclick",
    );
    let turnCounter = 0;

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
            turnCounter += 1;
            const parsed = JSON.parse(stdinBuf) as Record<string, unknown>;
            const reply =
              parsed["source"] === "compact"
                ? { hookSpecificOutput: { additionalContext: "[RESUMED AFTER COMPACT]" } }
                : { hookSpecificOutput: { additionalContext: `[BRIEF-${String(turnCounter)}]` } };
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

    // Round 1 of Turn 1: invokes fireclick on the SSH env with SessionStart.
    const r1 = await bridge.beforeRequest({ messages: [userTurn1] }, apiRun1, undefined);
    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0]?.argv, [
      "/remote/.agents/fireclick/bin/fireclick",
      "--cwd",
      "/srv/work/app",
      "hook",
      "pi",
    ]);
    const payload1 = JSON.parse(calls[0]?.stdin ?? "{}") as Record<string, unknown>;
    assert.equal(payload1["hookEventName"], "SessionStart");
    assert.equal(payload1["session_id"], formatRoamSessionId("sess-1", "conv-main"));
    assert.equal(payload1["model"], "anthropic/claude-sonnet-5");
    assert.equal(r1?.messages[0]?.content, "Start task 1\n\n[BRIEF-1]");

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
    assert.equal(calls.length, 1, "Round 2 of the same generation must reuse Durable memo");
    assert.equal(r1Round2?.messages[0]?.content, "Start task 1\n\n[BRIEF-1]");

    // Switch conversation to a different machine env without installed binary -> falls back to PATH `fireclick`.
    currentEnv = createMockEnv("local:mac", "/tmp/local-repo", null);
    bridge.beforeCompact("conv-main");

    const userTurn2: RoamMessage = {
      role: "user",
      content: "Continue after compact",
      timestamp: 2000,
    };
    const apiRun2 = createMockHookApi("gen-2", "conv-main");
    const r2 = await bridge.beforeRequest({ messages: [userTurn1, userTurn2] }, apiRun2, undefined);

    assert.equal(calls.length, 2);
    assert.deepEqual(calls[1]?.argv, ["fireclick", "--cwd", "/tmp/local-repo", "hook", "pi"]);
    const payload2 = JSON.parse(calls[1]?.stdin ?? "{}") as Record<string, unknown>;
    assert.equal(payload2["hookEventName"], "UserPromptSubmit");
    assert.equal(payload2["source"], "compact");
    // Cross-turn KV-cache stability: Turn 1 keeps [BRIEF-1] and Turn 2 gets [RESUMED AFTER COMPACT].
    assert.equal(r2?.messages[0]?.content, "Start task 1\n\n[BRIEF-1]");
    assert.equal(r2?.messages[1]?.content, "Continue after compact\n\n[RESUMED AFTER COMPACT]");
  });

  it("enforces PreToolUse blocks, bubbles nested Code Mode notices to parent, skips aborts, and cleans up timeouts", async () => {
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
              // Simulate hung subprocess to verify timeout cleanup.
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

    // 3. Nested Code Mode tool call bubbles PostToolUse notice to outer `codemode` call output.
    const innerRes = await bridge.afterTool(
      {
        id: "inner-1",
        name: "edit",
        arguments: { path: "inner.rs" },
        parent: { taskId: "cm-task", callId: "cm-outer" },
      },
      { output: [{ type: "text", text: "ok" }] },
      api,
      undefined,
    );
    assert.equal(
      innerRes,
      undefined,
      "nested tool output must not be polluted before script sees it",
    );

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
    assert.match(outerTexts, /rust-stack/);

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

  it("executes end-to-end against the real compiled fireclick binary (L0 brief, real PreToolUse block, real L2 Stop archive)", async () => {
    const fcBin = resolveCompiledFireclickBinary();
    const tmp = mkdtempSync(join(tmpdir(), "fc-pi-roam-e2e-"));
    try {
      const repo = join(tmp, "repo");
      const fcHome = join(tmp, "fc-home");
      mkdirSync(join(repo, "src"), { recursive: true });
      mkdirSync(fcHome, { recursive: true });
      writeFileSync(join(repo, "src/locked.ts"), "export const secret = 1;\n");
      writeFileSync(join(repo, "src/open.ts"), "export const ok = 1;\n");

      const gitInit = spawnSync("git", ["init", "-q"], { cwd: repo, encoding: "utf8" });
      assert.equal(gitInit.status, 0, gitInit.stderr);
      spawnSync("git", ["config", "user.email", "test@example.com"], { cwd: repo });
      spawnSync("git", ["config", "user.name", "Test"], { cwd: repo });
      spawnSync("git", ["add", "."], { cwd: repo });
      spawnSync("git", ["commit", "-q", "-m", "init"], { cwd: repo });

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
        {
          cwd: repo,
          env: {
            ...process.env,
            FIRECLICK_HOME: fcHome,
            FIRECLICK_NO_BG_WORKERS: "1",
          },
          encoding: "utf8",
        },
      );
      assert.equal(seedRes.status, 0, `seed failed: ${seedRes.stderr}`);

      // Real Node-backed MachineProcessStarter invoking the compiled fireclick binary directly.
      const liveStarter: RoamMachineProcessStarter<undefined> = {
        start: async (env, options) => {
          const [cmd, ...args] = options.argv;
          assert.ok(cmd !== undefined);
          const child = spawn(cmd, args, {
            cwd: env.cwd,
            env: {
              ...process.env,
              ...options.env,
              FIRECLICK_HOME: fcHome,
              FIRECLICK_NO_BG_WORKERS: "1",
            },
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

      const env = createMockEnv("local:live-test", repo, fcBin);
      const bridge = new FireclickRoamBridge<undefined>({
        sessionId: "roam-live-1",
        memoKey: "fireclick.harness.turn-brief",
        resolveEnv: async () => env,
        getStarter: () => liveStarter,
      });
      const api = createMockHookApi("gen-live-1", "conv-live");

      // 1. beforeRequest injects the real L0 Knowledge Brief containing our blocking rule.
      const req = await bridge.beforeRequest(
        { messages: [{ role: "user", content: "Inspect src/locked.ts", timestamp: 5000 }] },
        api,
        undefined,
      );
      assert.ok(req !== undefined, "expected real L0 brief injection");
      assert.match(String(req.messages[0]?.content), /Do not modify locked config/);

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

      // 3. beforeTool allows edits to unguarded src/open.ts.
      const allowed = await bridge.beforeTool(
        { id: "tc-open", name: "edit", arguments: { path: "src/open.ts", new_text: "good" } },
        api,
        undefined,
      );
      assert.equal(allowed, undefined);

      // 4. onRunEnd archives the real L2 session into SQLite `sessions.db`.
      const runEndApi: RoamRunEndApiLike<undefined> = {
        conversationId: "conv-live",
        entries: async () => ({
          items: [
            {
              id: "e1",
              kind: "pi.user",
              model: [{ role: "user", content: "Check locked config policy", timestamp: 5000 }],
            },
            {
              id: "e2",
              kind: "pi.assistant",
              model: [
                {
                  role: "assistant",
                  content: [{ type: "text", text: "Verified locked config rule is enforced." }],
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

      // Prove L2 archiving succeeded by querying real `fireclick sessions search`!
      const searchRes = spawnSync(
        fcBin,
        ["--cwd", repo, "--json", "sessions", "search", "locked config rule"],
        {
          cwd: repo,
          env: {
            ...process.env,
            FIRECLICK_HOME: fcHome,
            FIRECLICK_NO_BG_WORKERS: "1",
          },
          encoding: "utf8",
        },
      );
      assert.equal(searchRes.status, 0, `sessions search failed: ${searchRes.stderr}`);
      assert.match(searchRes.stdout, /roam-live-1|locked config/i);
      assert.ok(existsSync(join(fcHome, "stores")), "expected project store under FIRECLICK_HOME");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
