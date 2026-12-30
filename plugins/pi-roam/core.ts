// Pure, zero-dependency core logic for the FireClick Pi Roam plugin (`fireclick.harness`).
// Kept strictly free of `@earendil-works/*` runtime imports so it can be typechecked, linted,
// and tested directly with Vite+ / Node as well as loaded by Pi Roam's native TypeScript worker.
import { createHash } from "node:crypto";

export interface RoamTextBlock {
  readonly type: "text";
  readonly text: string;
}

export interface RoamOtherBlock {
  readonly type: string;
  readonly [key: string]: unknown;
}

export type RoamContentBlock = RoamTextBlock | RoamOtherBlock;

export interface RoamUserMessage {
  readonly role: "user";
  readonly content: string | readonly RoamContentBlock[];
  readonly timestamp: number;
}

export interface RoamAssistantMessage {
  readonly role: "assistant";
  readonly content: readonly RoamContentBlock[];
  readonly provider?: string | undefined;
  readonly model?: string | undefined;
  readonly timestamp?: number | undefined;
}

export interface RoamToolResultMessage {
  readonly role: "toolResult";
  readonly toolCallId?: string | undefined;
  readonly toolName?: string | undefined;
  readonly content: readonly RoamContentBlock[];
  readonly isError?: boolean | undefined;
  readonly timestamp?: number | undefined;
}

export interface RoamGenericMessage {
  readonly role: string;
  readonly content?: string | readonly RoamContentBlock[] | undefined;
  readonly timestamp?: number | undefined;
  readonly [key: string]: unknown;
}

export type RoamMessage =
  | RoamUserMessage
  | RoamAssistantMessage
  | RoamToolResultMessage
  | RoamGenericMessage;

export interface RoamEntryRecord {
  readonly id: string;
  readonly kind: string;
  readonly model?: readonly RoamMessage[] | undefined;
}

export interface RoamToolDiagnostic {
  readonly severity: "info" | "warn" | "error";
  readonly message: string;
  readonly code?: string | undefined;
}

export interface RoamToolExecutionResult {
  readonly output?: readonly RoamContentBlock[] | undefined;
  readonly structuredOutput?: unknown;
  readonly isError?: boolean | undefined;
  readonly details?: unknown;
  readonly diagnostics?: readonly RoamToolDiagnostic[] | undefined;
  readonly usage?: unknown;
  readonly control?: unknown;
}

export interface RoamToolCall {
  readonly id: string;
  readonly name: string;
  readonly arguments: Readonly<Record<string, unknown>>;
  readonly parent?:
    | {
        readonly taskId: string;
        readonly callId: string;
      }
    | undefined;
}

export type RoamFileResult<T> =
  | { readonly ok: true; readonly value: T }
  | { readonly ok: false; readonly error: unknown };

export interface RoamFileInfo {
  readonly kind: "file" | "directory" | "symlink";
}

export interface RoamExecutionEnv<TContext = unknown> {
  readonly id: string;
  readonly cwd: string;
  absolutePath(path: string, context: TContext): Promise<RoamFileResult<string>>;
  fileInfo(path: string, context: TContext): Promise<RoamFileResult<RoamFileInfo>>;
}

export interface RoamMachineProcessOptions {
  readonly argv: readonly string[];
  readonly env?: Readonly<Record<string, string>> | undefined;
  readonly onStdout: (bytes: Uint8Array) => void;
  readonly onStderr?: ((bytes: Uint8Array) => void) | undefined;
}

export interface RoamMachineProcess {
  write(data: Uint8Array | string): void;
  closeStdin(): void;
  close(): void;
  readonly exited: Promise<number>;
}

export interface RoamMachineProcessStarter<TContext = unknown> {
  start(
    env: RoamExecutionEnv<TContext>,
    options: RoamMachineProcessOptions,
    context: TContext,
  ): Promise<RoamMachineProcess>;
}

export interface RoamHookRuntime<TContext = unknown> {
  readonly sessionId: string;
  readonly memoKey: string;
  readonly resolveEnv: (
    conversationId: string,
    context: TContext,
  ) => Promise<RoamExecutionEnv<TContext> | undefined>;
  readonly getStarter: () => RoamMachineProcessStarter<TContext> | undefined;
  readonly now?: (() => number) | undefined;
  readonly timeouts?:
    | {
        readonly beforeRequestMs?: number | undefined;
        readonly beforeToolMs?: number | undefined;
        readonly afterToolMs?: number | undefined;
        readonly onRunEndMs?: number | undefined;
      }
    | undefined;
  readonly disabled?: boolean | undefined;
}

export interface RoamTurnMemo {
  readonly userKey: string;
  readonly additionalContext: string | null;
}

export interface RoamHookApiLike<TContext = unknown> {
  readonly taskId: string;
  readonly conversationId: string;
  agent(context: TContext): Promise<{
    readonly model?: { readonly provider: string; readonly modelId: string } | undefined;
  }>;
  memo(name: string, context: TContext): Promise<unknown>;
  memo(name: string, candidate: unknown, context: TContext): Promise<unknown>;
}

export interface RoamRunEndLike {
  readonly kind: "answered" | "unanswered";
  readonly taskId: string;
  readonly first?: string | undefined;
  readonly last?: string | undefined;
}

export interface RoamRunEndApiLike<TContext = unknown> {
  readonly conversationId: string;
  entries(
    query: {
      readonly minEntryId?: string | undefined;
      readonly maxEntryId?: string | undefined;
      readonly order?: "ascending" | "descending" | undefined;
    },
    limit: number,
    cursor: string | undefined,
    context: TContext,
  ): Promise<{
    readonly items: readonly RoamEntryRecord[];
    readonly nextCursor?: string | undefined;
  }>;
}

const DEFAULT_BINARY_RELATIVE = "~/.agents/fireclick/bin/fireclick";
const FALLBACK_BINARY_NAME = "fireclick";
const MAX_CACHED_BRIEF_TURNS = 32;
const MAX_STAGED_NOTICES = 128;
const MAX_BINARY_CACHE_ENTRIES = 32;
const BINARY_FALLBACK_TTL_MS = 60_000;
const MAX_HOOK_STDOUT_BYTES = 512 * 1024;
const MAX_TOOL_RESPONSE_CHARS = 16_384;
const MAX_TRANSCRIPT_TEXT_CHARS = 16_384;
const MAX_RUN_END_ENTRIES = 200;

const HARNESS_ERROR_DIAGNOSTIC_CODES = new Set<string>([
  "tool_unavailable",
  "invalid_arguments",
  "blocked",
  "interrupted",
  "restart_limit",
  "aborted",
  "abandoned",
]);

const READ_ONLY_SKIP_BEFORE_TOOL = new Set<string>([
  "read",
  "grep",
  "glob",
  "find",
  "ls",
  "search",
  "view",
  "list_dir",
]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isTruthyEnvFlag(raw: string | undefined): boolean {
  if (raw === undefined) return false;
  const norm = raw.trim().toLowerCase();
  return norm === "1" || norm === "true" || norm === "yes";
}

export function isSubprocessGuardedEnv(
  env: Readonly<Record<string, string | undefined>> = process.env,
): boolean {
  return (
    isTruthyEnvFlag(env["FIRECLICK_SUBPROCESS"]) ||
    isTruthyEnvFlag(env["FABRIKIT_KB_SUBPROCESS"]) ||
    isTruthyEnvFlag(env["FABRIKIT_PI_KB_SUBPROCESS"])
  );
}

export function formatRoamSessionId(sessionId: string, conversationId: string): string {
  return `pi-roam:${sessionId}:${conversationId}`;
}

export function isFireclickSelfTool(toolName: string): boolean {
  const low = toolName.trim().toLowerCase();
  return (
    low === "fc_status" ||
    low === "fc_search" ||
    low === "fc_batch" ||
    low === "fc_code" ||
    low.startsWith("fc_") ||
    low.startsWith("fireclick__") ||
    low.startsWith("mcp__fireclick")
  );
}

export function isPureReadOnlyPreTool(toolName: string): boolean {
  const low = toolName.trim().toLowerCase();
  return READ_ONLY_SKIP_BEFORE_TOOL.has(low);
}

export function isRecursiveFireclickShellCommand(command: string): boolean {
  const trimmed = command.trim();
  if (trimmed.length === 0) return false;
  // Only skip simple, unchained fireclick CLI calls; never skip compound pipelines or chained mutations.
  if (/[;&|><`\n]/.test(trimmed) || trimmed.includes("$(")) {
    return false;
  }
  return /^(?:\S*\/)?fireclick(?:\s|$)/.test(trimmed);
}

export function hasHarnessSynthesisDiagnostic(
  diagnostics: readonly RoamToolDiagnostic[] | undefined,
): boolean {
  if (diagnostics === undefined || diagnostics.length === 0) return false;
  return diagnostics.some(
    (diag) => diag.code !== undefined && HARNESS_ERROR_DIAGNOSTIC_CODES.has(diag.code),
  );
}

export function parseAdditionalContext(output: unknown): string | null {
  if (!isRecord(output)) return null;
  const specific = isRecord(output["hookSpecificOutput"]) ? output["hookSpecificOutput"] : null;
  const fromSpecific =
    specific !== null && typeof specific["additionalContext"] === "string"
      ? specific["additionalContext"].trim()
      : "";
  if (fromSpecific.length > 0) return fromSpecific;

  const topLevel =
    typeof output["additionalContext"] === "string" ? output["additionalContext"].trim() : "";
  if (topLevel.length > 0) return topLevel;

  const message = isRecord(output["message"]) ? output["message"] : null;
  const fromMessage =
    message !== null && typeof message["content"] === "string" ? message["content"].trim() : "";
  if (fromMessage.length > 0) return fromMessage;

  return null;
}

export function parseBlockDecision(output: unknown): string | null {
  if (!isRecord(output)) return null;
  const specific = isRecord(output["hookSpecificOutput"]) ? output["hookSpecificOutput"] : null;
  const blocked =
    output["block"] === true ||
    output["decision"] === "deny" ||
    (specific !== null && specific["permissionDecision"] === "deny");
  if (!blocked) return null;

  if (typeof output["reason"] === "string" && output["reason"].trim().length > 0) {
    return output["reason"].trim();
  }
  if (
    specific !== null &&
    typeof specific["permissionDecisionReason"] === "string" &&
    specific["permissionDecisionReason"].trim().length > 0
  ) {
    return specific["permissionDecisionReason"].trim();
  }
  return "[fireclick] Tool call blocked by workspace guardrail.";
}

export function extractUserMessageText(msg: RoamUserMessage): string {
  if (typeof msg.content === "string") {
    return msg.content;
  }
  const parts: string[] = [];
  for (const block of msg.content) {
    if (block.type === "text" && typeof block["text"] === "string") {
      parts.push(block["text"]);
    }
  }
  return parts.join("\n");
}

export function computeUserMessageKey(msg: RoamUserMessage): string {
  const text = extractUserMessageText(msg);
  const hash = createHash("sha256").update(text).digest("hex").slice(0, 16);
  return `${String(msg.timestamp)}:${hash}`;
}

export function findLatestUserMessage(
  messages: readonly RoamMessage[],
): { readonly index: number; readonly message: RoamUserMessage } | undefined {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const candidate = messages[i];
    if (candidate !== undefined && candidate.role === "user") {
      return { index: i, message: candidate as RoamUserMessage };
    }
  }
  return undefined;
}

export function appendContextToUserMessage<T extends RoamUserMessage>(
  msg: T,
  additionalContext: string,
): T {
  const trimmed = additionalContext.trim();
  if (trimmed.length === 0) return msg;
  if (typeof msg.content === "string") {
    return {
      ...msg,
      content: msg.content.length > 0 ? `${msg.content}\n\n${trimmed}` : trimmed,
    };
  }
  return {
    ...msg,
    content: [...msg.content, { type: "text", text: `\n\n${trimmed}` }],
  };
}

export function appendContextToToolOutput(
  output: readonly RoamContentBlock[] | undefined,
  additionalContext: string,
): RoamContentBlock[] {
  const trimmed = additionalContext.trim();
  const base = output !== undefined ? [...output] : [];
  if (trimmed.length === 0) return base;
  base.push({
    type: "text",
    text: base.length > 0 ? `\n\n${trimmed}` : trimmed,
  });
  return base;
}

export function summarizeToolOutputForHook(
  output: readonly RoamContentBlock[] | undefined,
): RoamContentBlock[] {
  if (output === undefined || output.length === 0) return [];
  const out: RoamContentBlock[] = [];
  let remaining = MAX_TOOL_RESPONSE_CHARS;
  for (const block of output) {
    if (remaining <= 0) break;
    if (block.type === "text" && typeof block["text"] === "string") {
      const text = block["text"];
      const clipped =
        text.length > remaining ? `${text.slice(0, remaining)}\n...[truncated]` : text;
      out.push({ type: "text", text: clipped });
      remaining -= clipped.length;
    } else if (block.type === "image") {
      out.push({ type: "text", text: "[image omitted]" });
      remaining -= 15;
    }
  }
  return out;
}

export interface FireclickTranscriptMessage {
  readonly role: string;
  readonly content: string | readonly RoamContentBlock[];
  readonly toolName?: string | undefined;
  readonly toolCallId?: string | undefined;
  readonly isError?: boolean | undefined;
  readonly timestamp?: number | undefined;
}

export function sanitizeMessagesForStopHook(entries: readonly RoamEntryRecord[]): {
  readonly messages: readonly FireclickTranscriptMessage[];
  readonly lastAssistantMessage: string;
} {
  const messages: FireclickTranscriptMessage[] = [];
  let lastAssistantMessage = "";

  for (const entry of entries) {
    if (entry.model === undefined) continue;
    for (const msg of entry.model) {
      if (msg.role === "user") {
        const text = extractUserMessageText(msg as RoamUserMessage);
        messages.push({
          role: "user",
          content:
            text.length > MAX_TRANSCRIPT_TEXT_CHARS
              ? `${text.slice(0, MAX_TRANSCRIPT_TEXT_CHARS)}\n...[truncated]`
              : text,
          timestamp: msg.timestamp,
        });
      } else if (msg.role === "assistant") {
        const blocks: RoamContentBlock[] = [];
        const assistantTexts: string[] = [];
        const rawBlocks = Array.isArray(msg.content) ? msg.content : [];
        let remaining = MAX_TRANSCRIPT_TEXT_CHARS;
        for (const blk of rawBlocks) {
          if (blk.type === "text" && typeof blk["text"] === "string") {
            const clipped =
              blk["text"].length > remaining ? blk["text"].slice(0, remaining) : blk["text"];
            if (clipped.length > 0) {
              blocks.push({ type: "text", text: clipped });
              assistantTexts.push(clipped);
              remaining -= clipped.length;
            }
          } else if (blk.type === "toolCall" && typeof blk["name"] === "string") {
            blocks.push({
              type: "toolCall",
              id: typeof blk["id"] === "string" ? blk["id"] : undefined,
              name: blk["name"],
              arguments: isRecord(blk["arguments"]) ? blk["arguments"] : {},
            });
          }
        }
        if (assistantTexts.length > 0) {
          lastAssistantMessage = assistantTexts.join("\n").trim();
        }
        messages.push({
          role: "assistant",
          content: blocks,
          timestamp: msg.timestamp,
        });
      } else if (msg.role === "toolResult") {
        const tr = msg as RoamToolResultMessage;
        messages.push({
          role: "toolResult",
          content: summarizeToolOutputForHook(tr.content),
          toolName: tr.toolName,
          toolCallId: tr.toolCallId,
          isError: tr.isError,
          timestamp: tr.timestamp,
        });
      }
    }
  }

  return { messages, lastAssistantMessage };
}

function setBoundedMap<K, V>(map: Map<K, V>, key: K, value: V, limit: number): void {
  if (map.has(key)) {
    map.delete(key);
  }
  map.set(key, value);
  while (map.size > limit) {
    const oldest = map.keys().next();
    if (oldest.done) break;
    map.delete(oldest.value);
  }
}

function parseTurnMemo(raw: unknown): RoamTurnMemo | undefined {
  if (!isRecord(raw)) return undefined;
  if (typeof raw["userKey"] !== "string") return undefined;
  const ctx = raw["additionalContext"];
  if (ctx !== null && typeof ctx !== "string") return undefined;
  return { userKey: raw["userKey"], additionalContext: ctx };
}

interface BinaryCacheEntry {
  readonly command: string;
  readonly expiresAtMs: number;
}

export class FireclickRoamBridge<TContext = unknown> {
  readonly #runtime: RoamHookRuntime<TContext>;
  readonly #binaryByEnvId = new Map<string, BinaryCacheEntry>();
  readonly #briefsByConversation = new Map<string, Map<string, string>>();
  readonly #stagedToolNotices = new Map<string, string[]>();
  readonly #pendingCompactionReset = new Set<string>();
  readonly #seenConversations = new Set<string>();

  constructor(runtime: RoamHookRuntime<TContext>) {
    this.#runtime = runtime;
  }

  #now(): number {
    return this.#runtime.now ? this.#runtime.now() : Date.now();
  }

  #isDisabled(): boolean {
    return this.#runtime.disabled === true || isSubprocessGuardedEnv();
  }

  async resolveFireclickBinary(
    env: RoamExecutionEnv<TContext>,
    context: TContext,
  ): Promise<string> {
    const now = this.#now();
    const cached = this.#binaryByEnvId.get(env.id);
    if (cached !== undefined && (cached.expiresAtMs === 0 || now < cached.expiresAtMs)) {
      return cached.command;
    }

    try {
      const absRes = await env.absolutePath(DEFAULT_BINARY_RELATIVE, context);
      if (absRes.ok) {
        const infoRes = await env.fileInfo(absRes.value, context);
        if (infoRes.ok && (infoRes.value.kind === "file" || infoRes.value.kind === "symlink")) {
          setBoundedMap(
            this.#binaryByEnvId,
            env.id,
            { command: absRes.value, expiresAtMs: 0 },
            MAX_BINARY_CACHE_ENTRIES,
          );
          return absRes.value;
        }
      }
    } catch {
      // Fail open to PATH lookup if remote stat/absolutePath is unavailable.
    }

    setBoundedMap(
      this.#binaryByEnvId,
      env.id,
      { command: FALLBACK_BINARY_NAME, expiresAtMs: now + BINARY_FALLBACK_TTL_MS },
      MAX_BINARY_CACHE_ENTRIES,
    );
    return FALLBACK_BINARY_NAME;
  }

  async invokeHook(
    conversationId: string,
    payload: Readonly<Record<string, unknown>>,
    timeoutMs: number,
    context: TContext,
  ): Promise<unknown> {
    if (this.#isDisabled()) return null;
    const starter = this.#runtime.getStarter();
    if (starter === undefined) return null;

    let env: RoamExecutionEnv<TContext> | undefined;
    try {
      env = await this.#runtime.resolveEnv(conversationId, context);
    } catch {
      return null;
    }
    if (env === undefined || env.cwd.trim().length === 0) return null;

    const bin = await this.resolveFireclickBinary(env, context);
    const fullPayload = JSON.stringify({
      ...payload,
      cwd: env.cwd,
      session_id: formatRoamSessionId(this.#runtime.sessionId, conversationId),
    });

    const stdoutChunks: Uint8Array[] = [];
    let stdoutBytes = 0;
    let proc: RoamMachineProcess;
    try {
      proc = await starter.start(
        env,
        {
          argv: [bin, "--cwd", env.cwd, "hook", "pi"],
          onStdout: (bytes) => {
            if (stdoutBytes >= MAX_HOOK_STDOUT_BYTES) return;
            const remaining = MAX_HOOK_STDOUT_BYTES - stdoutBytes;
            const slice = bytes.byteLength > remaining ? bytes.subarray(0, remaining) : bytes;
            stdoutChunks.push(new Uint8Array(slice));
            stdoutBytes += slice.byteLength;
          },
          onStderr: () => {},
        },
        context,
      );
    } catch {
      return null;
    }

    let timer: ReturnType<typeof setTimeout> | undefined;
    let timedOut = false;
    try {
      proc.write(fullPayload);
      proc.closeStdin();

      const exitCode = await Promise.race([
        proc.exited,
        new Promise<number>((resolveTimeout) => {
          timer = setTimeout(() => {
            timedOut = true;
            proc.close();
            resolveTimeout(-1);
          }, timeoutMs);
        }),
      ]);
      if (timedOut || exitCode !== 0) {
        return null;
      }
    } catch {
      proc.close();
      return null;
    } finally {
      if (timer !== undefined) {
        clearTimeout(timer);
      }
    }

    if (stdoutBytes === 0) return null;
    const merged = new Uint8Array(stdoutBytes);
    let offset = 0;
    for (const chunk of stdoutChunks) {
      merged.set(chunk, offset);
      offset += chunk.byteLength;
    }
    const rawText = new TextDecoder().decode(merged).trim();
    if (rawText.length === 0) return null;
    try {
      return JSON.parse(rawText) as unknown;
    } catch {
      return null;
    }
  }

  #rememberBrief(conversationId: string, userKey: string, additionalContext: string): void {
    let convMap = this.#briefsByConversation.get(conversationId);
    if (convMap === undefined) {
      convMap = new Map<string, string>();
      this.#briefsByConversation.set(conversationId, convMap);
    }
    setBoundedMap(convMap, userKey, additionalContext, MAX_CACHED_BRIEF_TURNS);
  }

  #stageNotice(conversationId: string, callId: string, notice: string): void {
    const key = `${conversationId}:${callId}`;
    const existing = this.#stagedToolNotices.get(key) ?? [];
    existing.push(notice);
    setBoundedMap(this.#stagedToolNotices, key, existing, MAX_STAGED_NOTICES);
  }

  #consumeNotices(conversationId: string, callId: string): string[] {
    const key = `${conversationId}:${callId}`;
    const existing = this.#stagedToolNotices.get(key);
    if (existing !== undefined) {
      this.#stagedToolNotices.delete(key);
      return existing;
    }
    return [];
  }

  async beforeRequest<TMessage extends RoamMessage>(
    request: { readonly messages: readonly TMessage[] },
    api: RoamHookApiLike<TContext>,
    context: TContext,
  ): Promise<{ readonly messages: readonly TMessage[] } | undefined> {
    if (this.#isDisabled()) return undefined;
    const latestUser = findLatestUserMessage(request.messages);
    if (latestUser === undefined) return undefined;

    const userKey = computeUserMessageKey(latestUser.message);
    const existingMemo = parseTurnMemo(await api.memo(this.#runtime.memoKey, context));

    if (existingMemo !== undefined) {
      if (existingMemo.additionalContext !== null) {
        this.#rememberBrief(
          api.conversationId,
          existingMemo.userKey,
          existingMemo.additionalContext,
        );
      }
    } else {
      const prompt = extractUserMessageText(latestUser.message);
      const isFirstTurn = !this.#seenConversations.has(api.conversationId);
      this.#seenConversations.add(api.conversationId);
      const isCompacted = this.#pendingCompactionReset.delete(api.conversationId);

      let modelStr: string | undefined;
      try {
        const agent = await api.agent(context);
        if (agent.model !== undefined) {
          modelStr = `${agent.model.provider}/${agent.model.modelId}`;
        }
      } catch {
        // Model metadata is advisory only.
      }

      const out = await this.invokeHook(
        api.conversationId,
        {
          hook_event_name: "before_agent_start",
          hookEventName: isFirstTurn ? "SessionStart" : "UserPromptSubmit",
          ...(isCompacted ? { source: "compact" } : {}),
          ...(modelStr !== undefined ? { model: modelStr } : {}),
          prompt,
        },
        this.#runtime.timeouts?.beforeRequestMs ?? 12_000,
        context,
      );

      const additionalContext = parseAdditionalContext(out);
      await api.memo(
        this.#runtime.memoKey,
        { userKey, additionalContext } satisfies RoamTurnMemo,
        context,
      );
      if (additionalContext !== null) {
        this.#rememberBrief(api.conversationId, userKey, additionalContext);
      }
    }

    const convBriefs = this.#briefsByConversation.get(api.conversationId);
    if (convBriefs === undefined || convBriefs.size === 0) {
      return undefined;
    }

    let changed = false;
    const nextMessages = request.messages.map((msg) => {
      if (msg.role !== "user") return msg;
      const key = computeUserMessageKey(msg as RoamUserMessage);
      const brief = convBriefs.get(key);
      if (brief === undefined) return msg;
      changed = true;
      return appendContextToUserMessage(msg as RoamUserMessage, brief) as unknown as TMessage;
    });

    return changed ? { messages: nextMessages } : undefined;
  }

  async beforeTool(
    call: RoamToolCall,
    api: RoamHookApiLike<TContext>,
    context: TContext,
  ): Promise<{ readonly block?: string } | undefined> {
    if (this.#isDisabled()) return undefined;
    if (isFireclickSelfTool(call.name) || isPureReadOnlyPreTool(call.name)) {
      return undefined;
    }
    if (call.name.trim().toLowerCase() === "bash") {
      const cmd =
        typeof call.arguments["command"] === "string"
          ? call.arguments["command"]
          : typeof call.arguments["cmd"] === "string"
            ? call.arguments["cmd"]
            : "";
      if (isRecursiveFireclickShellCommand(cmd)) {
        return undefined;
      }
    }

    const out = await this.invokeHook(
      api.conversationId,
      {
        hook_event_name: "tool_call",
        hookEventName: "PreToolUse",
        tool_call_id: call.id,
        tool_use_id: call.id,
        tool_name: call.name,
        tool_input: call.arguments,
      },
      this.#runtime.timeouts?.beforeToolMs ?? 10_000,
      context,
    );

    const blockReason = parseBlockDecision(out);
    if (blockReason !== null) {
      return { block: blockReason };
    }

    const advisory = parseAdditionalContext(out);
    if (advisory !== null) {
      const targetCallId = call.parent?.callId ?? call.id;
      this.#stageNotice(api.conversationId, targetCallId, advisory);
    }
    return undefined;
  }

  async afterTool<TResult extends RoamToolExecutionResult>(
    call: RoamToolCall,
    result: TResult,
    api: RoamHookApiLike<TContext>,
    context: TContext,
  ): Promise<TResult | undefined> {
    if (this.#isDisabled()) return undefined;
    const staged = this.#consumeNotices(api.conversationId, call.id);

    // Never delay abort handlers or hook synthetic harness errors / FireClick's own tools.
    if (isFireclickSelfTool(call.name) || hasHarnessSynthesisDiagnostic(result.diagnostics)) {
      if (staged.length === 0 || call.parent !== undefined) {
        return undefined;
      }
      return {
        ...result,
        output: appendContextToToolOutput(result.output, staged.join("\n\n")),
      };
    }

    let postExtra: string | null = null;
    const isBashFireclick =
      call.name.trim().toLowerCase() === "bash" &&
      isRecursiveFireclickShellCommand(
        typeof call.arguments["command"] === "string"
          ? call.arguments["command"]
          : typeof call.arguments["cmd"] === "string"
            ? call.arguments["cmd"]
            : "",
      );

    if (!isBashFireclick) {
      const out = await this.invokeHook(
        api.conversationId,
        {
          hook_event_name: "tool_result",
          hookEventName: "PostToolUse",
          tool_call_id: call.id,
          tool_use_id: call.id,
          tool_name: call.name,
          tool_input: call.arguments,
          tool_response: summarizeToolOutputForHook(result.output),
          is_error: result.isError === true,
        },
        this.#runtime.timeouts?.afterToolMs ?? 12_000,
        context,
      );
      postExtra = parseAdditionalContext(out);
    }

    // For nested Code Mode tool calls (`call.parent`), bubble notices up to the outer tool's
    // model-visible output so we never corrupt the inner tool's return string to the script.
    if (call.parent !== undefined) {
      for (const item of staged) {
        this.#stageNotice(api.conversationId, call.parent.callId, item);
      }
      if (postExtra !== null) {
        this.#stageNotice(api.conversationId, call.parent.callId, postExtra);
      }
      return undefined;
    }

    const extras = [...staged, ...(postExtra !== null ? [postExtra] : [])];
    if (extras.length === 0) return undefined;

    return {
      ...result,
      output: appendContextToToolOutput(result.output, extras.join("\n\n")),
    };
  }

  beforeCompact(conversationId: string): void {
    this.#pendingCompactionReset.add(conversationId);
  }

  async onRunEnd(
    end: RoamRunEndLike,
    api: RoamRunEndApiLike<TContext>,
    context: TContext,
  ): Promise<void> {
    if (this.#isDisabled()) return;

    const entries: RoamEntryRecord[] = [];
    if (end.first !== undefined && end.last !== undefined) {
      let cursor: string | undefined;
      while (entries.length < MAX_RUN_END_ENTRIES) {
        const page = await api.entries(
          {
            minEntryId: end.first,
            maxEntryId: end.last,
            order: "ascending",
          },
          Math.min(100, MAX_RUN_END_ENTRIES - entries.length),
          cursor,
          context,
        );
        entries.push(...page.items);
        if (page.nextCursor === undefined || page.items.length === 0) {
          break;
        }
        cursor = page.nextCursor;
      }
    }

    const { messages, lastAssistantMessage } = sanitizeMessagesForStopHook(entries);
    if (messages.length === 0 && lastAssistantMessage.length === 0) {
      return;
    }

    await this.invokeHook(
      api.conversationId,
      {
        hook_event_name: "agent_end",
        hookEventName: "Stop",
        event_id: `pi-roam-run-end-${end.taskId}`,
        messages_mode: "incremental",
        messages,
        last_assistant_message: lastAssistantMessage,
      },
      this.#runtime.timeouts?.onRunEndMs ?? 20_000,
      context,
    );
  }
}
