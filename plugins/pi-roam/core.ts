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

export interface RoamCancelHandle<TContext = unknown> {
  readonly context: TContext;
  readonly cancel: (reason?: unknown) => void;
}

export type RoamThinkingLevel = "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max";

export type RoamSubagentRole = "critic" | "verifier" | "scout" | "executor";

export interface RoamAvailableModel {
  readonly provider: string;
  readonly id: string;
  readonly reasoning?: boolean | undefined;
  readonly cost?:
    | {
        readonly input?: number | undefined;
        readonly output?: number | undefined;
        readonly cacheRead?: number | undefined;
        readonly cacheWrite?: number | undefined;
      }
    | undefined;
}

export interface RoamModelChoice {
  readonly provider: string;
  readonly model: string;
  readonly thinking: RoamThinkingLevel;
}

export interface RoamModelsRegistryLike {
  getAvailable(): Promise<readonly RoamAvailableModel[]>;
  getModel?(provider: string, id: string): RoamAvailableModel | undefined;
}

export interface RoamHookRuntime<TContext = unknown> {
  readonly sessionId: string;
  readonly memoKey: string;
  readonly resolveEnv: (
    conversationId: string,
    context: TContext,
  ) => Promise<RoamExecutionEnv<TContext> | undefined>;
  readonly getStarter: () => RoamMachineProcessStarter<TContext> | undefined;
  readonly withCancel?: ((context: TContext) => RoamCancelHandle<TContext>) | undefined;
  readonly now?: (() => number) | undefined;
  readonly clampThinkingLevel?:
    | ((model: RoamAvailableModel, level: RoamThinkingLevel) => RoamThinkingLevel)
    | undefined;
  readonly autoRoute?: boolean | undefined;
  readonly timeouts?:
    | {
        readonly beforeRequestMs?: number | undefined;
        readonly beforeToolMs?: number | undefined;
        readonly afterToolMs?: number | undefined;
        readonly onRunEndMs?: number | undefined;
        readonly autoRouteMs?: number | undefined;
      }
    | undefined;
  readonly disabled?: boolean | undefined;
}

export interface RoamTurnMemo {
  readonly userKey: string;
  readonly additionalContext: string | null;
  readonly compactionEpoch?: number | undefined;
}

export interface RoamHookApiLike<TContext = unknown> {
  readonly taskId: string;
  readonly conversationId: string;
  readonly models?: RoamModelsRegistryLike | undefined;
  agent(context: TContext): Promise<{
    readonly model?: { readonly provider: string; readonly modelId: string } | undefined;
    readonly thinkingLevel?: string | undefined;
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
const MAX_TRACKED_CONVERSATIONS = 64;
const MAX_CACHED_BRIEF_TURNS = 32;
const MAX_STAGED_NOTICES = 128;
const MAX_NOTICES_PER_CALL = 16;
const MAX_NOTICES_CHARS_PER_CALL = 32 * 1024;
const MAX_BINARY_CACHE_ENTRIES = 32;
const BINARY_POSITIVE_TTL_MS = 60_000;
const BINARY_FALLBACK_TTL_MS = 5_000;
const MAX_HOOK_STDOUT_BYTES = 512 * 1024;
const MAX_HOOK_STDERR_BYTES = 32 * 1024;
const STDERR_MISSING_COMMAND_RE =
  /\b(?:ENOENT|not found|command not found|No such file or directory|cannot execute)\b/i;
const MAX_TOOL_RESPONSE_CHARS = 16_384;
const MAX_TRANSCRIPT_TEXT_CHARS = 16_384;
const MAX_LAST_ASSISTANT_CHARS = 32_768;
const LAST_ASSISTANT_TRUNC_MARKER = "\n...[truncated]\n";
const LAST_ASSISTANT_HEAD_CHARS = 8_192;
const LAST_ASSISTANT_TAIL_CHARS =
  MAX_LAST_ASSISTANT_CHARS - LAST_ASSISTANT_HEAD_CHARS - LAST_ASSISTANT_TRUNC_MARKER.length;
const RUN_END_PAGE_SIZE = 100;
const MAX_RUN_END_PAGES = 100;
const TRUNCATION_SUFFIX = "\n...[truncated]";

const TIMEOUT_SENTINEL = Symbol("fireclick.roam.timeout");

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

const ROAM_SUBAGENT_SPAWN_TOOL = "pi__subagents__tools__spawn";

const MUTATING_SUBAGENT_TOOLS = new Set<string>([
  "bash",
  "shell",
  "run_command",
  "edit",
  "write",
  "write_file",
  "edit_file",
  "apply_patch",
  "notebook_edit",
  "codemode",
]);

const AGGREGATOR_PROVIDERS = new Set<string>([
  "openrouter",
  "vercel-ai-gateway",
  "litellm",
  "together",
  "fireworks",
  "amazon-bedrock",
  "azure-openai-responses",
  "github-copilot",
]);

const EFFORT_SUFFIXES = [
  "_xhigh",
  "_high",
  "_medium",
  "_low",
  "_minimal",
  "_max",
  "_none",
  "_unknown",
  " (xhigh)",
  " (high)",
  " (medium)",
  " (low)",
  " (minimal)",
  " (max)",
] as const;

export function isAutoRouteDisabledEnv(
  env: Readonly<Record<string, string | undefined>> = process.env,
): boolean {
  const raw = env["FIRECLICK_PI_ROAM_AUTOROUTE"]?.trim().toLowerCase();
  return raw === "0" || raw === "false" || raw === "off" || raw === "no";
}

export function normalizeRoamThinkingLevel(effort: string | undefined): RoamThinkingLevel {
  switch ((effort ?? "").trim().toLowerCase()) {
    case "off":
    case "none":
      return "off";
    case "minimal":
      return "minimal";
    case "low":
      return "low";
    case "high":
      return "high";
    case "xhigh":
      return "xhigh";
    case "max":
    case "ultra":
      return "max";
    default:
      return "medium";
  }
}

const ENTERPRISE_MULTI_VENDOR_PROVIDERS = new Set<string>([
  "github-copilot",
  "google-vertex",
  "vertex",
  "amazon-bedrock",
  "bedrock",
  "azure",
  "azure-openai-responses",
]);

function collapseMistralZeroMinor(norm: string): string {
  if (!norm.startsWith("mistral-")) return norm;
  const segs = norm.split("-");
  const out: string[] = [];
  for (let i = 0; i < segs.length;) {
    const cur = segs[i] ?? "";
    out.push(cur);
    const isSingleDigit = cur.length === 1 && cur >= "0" && cur <= "9";
    const nextSeg = segs[i + 2];
    const followedByNumericPatch = nextSeg !== undefined && /^[0-9]+$/.test(nextSeg);
    if (isSingleDigit && segs[i + 1] === "0" && !followedByNumericPatch) {
      i += 2;
    } else {
      i += 1;
    }
  }
  return out.join("-");
}

const EXCLUDED_OPENROUTER_SUFFIXES = [
  ":batch",
  ":free",
  ":tee",
  ":nitro",
  ":floor",
  ":exacto",
  ":extended",
  ":online",
  ":beta",
] as const;

const ROAM_BEDROCK_REGIONS = [
  "us.",
  "us-gov.",
  "eu.",
  "ap.",
  "apac.",
  "jp.",
  "global.",
  "ca.",
  "sa.",
  "me.",
  "af.",
] as const;
const ROAM_BEDROCK_VENDORS = [
  "anthropic.",
  "amazon.",
  "meta.",
  "mistral.",
  "deepseek.",
  "cohere.",
  "qwen.",
  "openai.",
  "google.",
  "moonshot.",
  "moonshotai.",
  "z-ai.",
  "minimax.",
  "ai21.",
  "writer.",
  "nvidia.",
] as const;

function extractRoamBedrockVendorPrefix(rawTail: string): string | null {
  let afterRegion = rawTail;
  for (const reg of ROAM_BEDROCK_REGIONS) {
    if (afterRegion.startsWith(reg)) {
      afterRegion = afterRegion.slice(reg.length);
      break;
    }
  }
  for (const vendor of ROAM_BEDROCK_VENDORS) {
    if (afterRegion.startsWith(vendor) && afterRegion.length > vendor.length) {
      return vendor.slice(0, -1);
    }
  }
  return null;
}

function roamBedrockVendorFamily(vendor: string): string | null {
  switch (vendor) {
    case "anthropic":
      return "anthropic";
    case "google":
      return "google";
    case "openai":
      return "openai";
    case "deepseek":
      return "deepseek";
    case "qwen":
      return "qwen";
    case "mistral":
      return "mistral";
    case "meta":
      return "meta";
    case "moonshot":
    case "moonshotai":
      return "moonshot";
    case "z-ai":
      return "zhipu";
    default:
      return null;
  }
}

function canonicalizeRoamBarePolicyPattern(pattern: string): string {
  const lower = pattern.trim().toLowerCase();
  if (
    lower.length === 0 ||
    lower.includes("*") ||
    lower.includes("?") ||
    lower.includes("/") ||
    lower.includes(":") ||
    lower.includes("@") ||
    lower.includes("_") ||
    lower.includes("(") ||
    extractRoamBedrockVendorPrefix(lower) !== null
  ) {
    return "";
  }
  const norm = lower.replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
  return norm.length > 0 ? applyRoamCanonicalKeyAliases(norm) : "";
}

export function isExcludedRoamOpenRouterVariant(rawId: string): boolean {
  const lower = rawId.trim().toLowerCase();
  if (lower.length === 0) return true;
  let inner = lower;
  if (lower.startsWith("openrouter/")) {
    const rest = lower.slice("openrouter/".length);
    if (!rest.includes("/")) return true;
    inner = rest;
  }
  if (inner.length === 0 || inner.startsWith("~") || inner.startsWith("openrouter/")) {
    return true;
  }
  if (
    inner === "auto" ||
    inner === "auto-code" ||
    inner === "auto-beta" ||
    inner === "fusion" ||
    inner === "pareto-code" ||
    inner === "bodybuilder" ||
    inner === "free"
  ) {
    return true;
  }
  return EXCLUDED_OPENROUTER_SUFFIXES.some((s) => inner.endsWith(s));
}

function stripRoamBedrockAndVertexDecorations(
  rawTail: string,
  hasBedrockColonVer: boolean,
): string {
  let s = rawTail;
  const atIdx = s.lastIndexOf("@");
  if (atIdx > 0) {
    const atTail = s.slice(atIdx + 1);
    if (/^[0-9]{6,8}$/.test(atTail)) {
      s = s.slice(0, atIdx);
    }
  }
  let isBedrock = hasBedrockColonVer;
  let afterRegion = s;
  for (const reg of ROAM_BEDROCK_REGIONS) {
    if (afterRegion.startsWith(reg)) {
      afterRegion = afterRegion.slice(reg.length);
      break;
    }
  }
  for (const vendor of ROAM_BEDROCK_VENDORS) {
    if (afterRegion.startsWith(vendor) && afterRegion.length > vendor.length) {
      s = afterRegion.slice(vendor.length);
      isBedrock = true;
      break;
    }
  }
  if (isBedrock) {
    const vMatch = /^(.*)-v[0-9]{1,3}$/.exec(s);
    if (vMatch !== null && (vMatch[1] ?? "").length > 0) {
      s = vMatch[1]!;
    }
    const dMatch = /^(.*)-[0-9]{8}$/.exec(s);
    if (dMatch !== null && (dMatch[1] ?? "").length > 0) {
      s = dMatch[1]!;
    }
  }
  return s;
}

function normalizeRoamStrictPreAliasKey(raw: string): string {
  let s = raw.trim().toLowerCase().replace(/^~+/, "");
  const slashIdx = s.lastIndexOf("/");
  if (slashIdx >= 0) {
    s = s.slice(slashIdx + 1);
  }
  let hasBedrockColonVer = false;
  const colonIdx = s.indexOf(":");
  if (colonIdx >= 0) {
    const colonTail = s.slice(colonIdx + 1);
    if (/^[0-9]{1,3}$/.test(colonTail)) {
      hasBedrockColonVer = true;
    }
    s = s.slice(0, colonIdx);
  }
  s = stripRoamBedrockAndVertexDecorations(s, hasBedrockColonVer);
  for (const suffix of EFFORT_SUFFIXES) {
    if (s.endsWith(suffix)) {
      s = s.slice(0, s.length - suffix.length);
      break;
    }
  }
  return s.replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
}

function stripRoamReleaseChannelSuffix(norm: string): string {
  let out = norm;
  for (const strip of ["-latest", "-preview"]) {
    if (out.endsWith(strip)) {
      out = out.slice(0, out.length - strip.length);
    }
  }
  return out;
}

function applyRoamCanonicalKeyAliases(norm: string): string {
  let out = norm;
  if (out.startsWith("qwen-")) {
    const rest = out.slice(5);
    if (rest.length >= 2 && rest[0]! >= "0" && rest[0]! <= "9" && rest[1] === "-") {
      out = `qwen${rest}`;
    }
  }
  out = collapseMistralZeroMinor(out);
  if (out.startsWith("tencent-hy")) {
    out = out.slice("tencent-".length);
  }
  if (out === "amazon-ergo" || out === "amazon-ergo-1-0" || out === "ergo-1-0") {
    out = "ergo";
  }
  return out;
}

export function normalizeRoamPreAliasModelKey(raw: string): string {
  return stripRoamReleaseChannelSuffix(normalizeRoamStrictPreAliasKey(raw));
}

export function normalizeRoamModelKey(raw: string): string {
  return applyRoamCanonicalKeyAliases(normalizeRoamPreAliasModelKey(raw));
}

const MULTI_VENDOR_CLOUD_PROVIDERS = new Set<string>([
  "google-vertex",
  "vertex",
  "agy",
  "antigravity",
  "openrouter",
  "amazon-bedrock",
  "bedrock",
  "azure",
  "azure-openai-responses",
  "vercel-ai-gateway",
  "litellm",
  "together",
  "fireworks",
  "github-copilot",
]);

function startsWithRoamAliasToken(key: string, prefix: string): boolean {
  if (!key.startsWith(prefix)) return false;
  if (key.length === prefix.length) return true;
  const next = key.charCodeAt(prefix.length);
  return next === 45 || (next >= 48 && next <= 57); // '-' or '0'..'9'
}

function isEstablishedGoogleAliasKey(key: string): boolean {
  return (
    key === "pro" ||
    key === "flash" ||
    key === "flash-lite" ||
    key === "flashlite" ||
    startsWithRoamAliasToken(key, "gemini") ||
    startsWithRoamAliasToken(key, "neon") ||
    startsWithRoamAliasToken(key, "carbon") ||
    startsWithRoamAliasToken(key, "helium") ||
    startsWithRoamAliasToken(key, "hydrogen") ||
    startsWithRoamAliasToken(key, "orchestrator")
  );
}

function inferNonGoogleVendorFromKey(key: string): string | null {
  if (key.startsWith("claude")) return "anthropic";
  if (
    key.startsWith("gpt-") ||
    key.startsWith("o1") ||
    key.startsWith("o3") ||
    key.startsWith("o4") ||
    key.startsWith("codex")
  ) {
    return "openai";
  }
  if (key.startsWith("grok")) return "xai";
  if (key.startsWith("deepseek")) return "deepseek";
  if (key.startsWith("qwen")) return "qwen";
  if (key.startsWith("kimi")) return "moonshot";
  if (
    key.startsWith("mistral") ||
    key.startsWith("ministral") ||
    key.startsWith("mixtral") ||
    key.startsWith("codestral")
  ) {
    return "mistral";
  }
  if (key.startsWith("llama") || key.startsWith("muse")) return "meta";
  if (key.startsWith("glm")) return "zhipu";
  return null;
}

function inferNonGoogleVendorInKey(key: string): string | null {
  const direct = inferNonGoogleVendorFromKey(key);
  if (direct !== null) return direct;
  for (const seg of key.split("-")) {
    switch (seg) {
      case "claude":
      case "anthropic":
        return "anthropic";
      case "gpt":
      case "codex":
      case "openai":
      case "o1":
      case "o3":
      case "o4":
        return "openai";
      case "grok":
      case "xai":
        return "xai";
      case "deepseek":
        return "deepseek";
      case "qwen":
        return "qwen";
      case "kimi":
      case "moonshot":
        return "moonshot";
      case "mistral":
      case "ministral":
      case "mixtral":
      case "codestral":
        return "mistral";
      case "meta":
      case "llama":
      case "muse":
        return "meta";
      case "glm":
      case "zhipu":
        return "zhipu";
      default:
        if (startsWithRoamAliasToken(seg, "llama")) return "meta";
        if (startsWithRoamAliasToken(seg, "qwen")) return "qwen";
        if (startsWithRoamAliasToken(seg, "grok")) return "xai";
        if (startsWithRoamAliasToken(seg, "glm")) return "zhipu";
        break;
    }
  }
  return null;
}

function inferRoamModelLineageFromKey(rawModel: string): string | null {
  const key = normalizeRoamModelKey(rawModel);
  const directVendor = inferNonGoogleVendorFromKey(key);
  let keyLineage: string | null;
  if (directVendor !== null) {
    keyLineage = directVendor;
  } else if (key.startsWith("antigravity-") || key.startsWith("agy-")) {
    const rest = key.startsWith("antigravity-") ? key.slice("antigravity-".length) : key.slice(4);
    const restVendor = inferNonGoogleVendorInKey(rest);
    if (restVendor !== null) {
      keyLineage = restVendor;
    } else {
      keyLineage = isEstablishedGoogleAliasKey(rest) ? "google" : null;
    }
  } else if (isEstablishedGoogleAliasKey(key)) {
    keyLineage = "google";
  } else {
    keyLineage = inferNonGoogleVendorInKey(key);
  }
  const cleanTail = rawModel.trim().toLowerCase().replace(/^~+/, "");
  const slashIdx = cleanTail.lastIndexOf("/");
  const tailAfterSlash = slashIdx >= 0 ? cleanTail.slice(slashIdx + 1) : cleanTail;
  const bedrockVendor = extractRoamBedrockVendorPrefix(tailAfterSlash);
  const vendorFam = bedrockVendor !== null ? roamBedrockVendorFamily(bedrockVendor) : null;
  if (vendorFam !== null && keyLineage !== null) {
    return vendorFam === keyLineage ? vendorFam : null;
  }
  return vendorFam ?? keyLineage;
}

function directProviderFamily(provider: string): string | null {
  switch (provider) {
    case "anthropic":
      return "anthropic";
    case "google":
    case "google-ai-ultra":
    case "google-gemini-cli":
      return "google";
    case "openai":
    case "openai-codex":
      return "openai";
    case "x-ai":
    case "xai":
      return "xai";
    case "deepseek":
      return "deepseek";
    case "qwen":
    case "alibaba":
      return "qwen";
    case "mistralai":
    case "mistral":
      return "mistral";
    case "meta-llama":
    case "meta":
      return "meta";
    case "moonshotai":
    case "moonshot":
      return "moonshot";
    case "z-ai":
    case "zhipu":
      return "zhipu";
    default:
      return null;
  }
}

function inferRoamModelFamilySingle(rawFull: string): string {
  const lower = rawFull.trim().toLowerCase();
  const slashIdx = lower.indexOf("/");
  if (slashIdx >= 0) {
    const p = lower.slice(0, slashIdx).replace(/^~+/, "");
    const tail = lower.slice(slashIdx + 1);
    if (MULTI_VENDOR_CLOUD_PROVIDERS.has(p) || AGGREGATOR_PROVIDERS.has(p)) {
      if (tail.includes("/")) return inferRoamModelFamilySingle(tail);
      return inferRoamModelLineageFromKey(tail) ?? "other";
    }
    const provFam = directProviderFamily(p);
    if (provFam !== null) {
      if (tail.includes("/")) {
        const nested = inferRoamModelFamilySingle(tail);
        return nested === provFam ? provFam : "other";
      }
      const tailLineage = inferRoamModelLineageFromKey(tail);
      if (tailLineage === null) return provFam;
      // Conflicting direct provider vs recognizable model lineage (e.g. `google/claude-opus-5-6`
      // or `deepseek/claude-opus-5-6`) is ambiguous — fail closed to `"other"`.
      return tailLineage === provFam ? provFam : "other";
    }
    if (tail.includes("/")) return inferRoamModelFamilySingle(tail);
    return inferRoamModelLineageFromKey(tail) ?? "other";
  }
  return inferRoamModelLineageFromKey(lower) ?? "other";
}

export function inferRoamModelFamily(providerOrFull: string, modelId?: string): string {
  const left = providerOrFull.trim();
  if (modelId === undefined) return inferRoamModelFamilySingle(left);
  const right = modelId.trim();
  if (left.length === 0) return inferRoamModelFamilySingle(right);
  return inferRoamModelFamilySingle(`${left}/${right}`);
}

function isReadOnlyRoamToolsAllowlist(rawTools: unknown): boolean {
  if (!Array.isArray(rawTools)) return false;
  const names = rawTools
    .filter((entry): entry is string => typeof entry === "string")
    .map((entry) => entry.trim().toLowerCase())
    .filter((entry) => entry.length > 0);
  if (names.length === 0) return false;
  return !names.some(
    (name) =>
      MUTATING_SUBAGENT_TOOLS.has(name) ||
      name.endsWith("__write") ||
      name.endsWith("__edit") ||
      name.endsWith("__bash") ||
      name.endsWith("__exec"),
  );
}

export const DEFAULT_ROAM_AUTO_CHEAP_CAP_PER_1M = 0.25;

export interface RoamRoutePolicy {
  readonly allowed_models: readonly string[];
  readonly denied_models: readonly string[];
  readonly allowed_families: readonly string[];
  readonly auto_cheap_cap_per_1m: number;
}

export function globMatchesCaseInsensitive(pattern: string, text: string): boolean {
  const pat = Array.from(pattern.trim().toLowerCase());
  const txt = Array.from(text.trim().toLowerCase());
  let pi = 0;
  let ti = 0;
  let starIdx = -1;
  let matchIdx = 0;
  while (ti < txt.length) {
    if (pi < pat.length && (pat[pi] === "?" || pat[pi] === txt[ti])) {
      pi += 1;
      ti += 1;
    } else if (pi < pat.length && pat[pi] === "*") {
      starIdx = pi;
      matchIdx = ti;
      pi += 1;
    } else if (starIdx >= 0) {
      pi = starIdx + 1;
      matchIdx += 1;
      ti = matchIdx;
    } else {
      return false;
    }
  }
  while (pi < pat.length && pat[pi] === "*") {
    pi += 1;
  }
  return pi === pat.length;
}

function parseValidatedStringArray(raw: unknown): readonly string[] | null {
  if (!Array.isArray(raw)) return null;
  const out: string[] = [];
  for (const item of raw) {
    if (typeof item !== "string") return null;
    out.push(item);
  }
  return out;
}

/**
 * Validates the mandatory wire-boundary `[model_routing]` policy carried on `fireclick models route`
 * JSON responses. Returns `null` when missing or malformed so automatic routing fails closed.
 */
export function parseValidatedRoutePolicy(raw: unknown): RoamRoutePolicy | null {
  if (!isRecord(raw)) return null;
  const allowedModels = parseValidatedStringArray(raw["allowed_models"]);
  const deniedModels = parseValidatedStringArray(raw["denied_models"]);
  const allowedFamilies = parseValidatedStringArray(raw["allowed_families"]);
  if (allowedModels === null || deniedModels === null || allowedFamilies === null) {
    return null;
  }
  // Fail closed to 0 when an older/incomplete route omits `auto_cheap_cap_per_1m` (Rust always
  // emits it explicitly on `route.policy`).
  let autoCheapCap = 0;
  if (raw["auto_cheap_cap_per_1m"] !== undefined) {
    const capVal = readNonNegativeRate(raw["auto_cheap_cap_per_1m"]);
    if (capVal === null) return null;
    autoCheapCap = Math.min(capVal, 100);
  }
  return {
    allowed_models: allowedModels,
    denied_models: deniedModels,
    allowed_families: allowedFamilies,
    auto_cheap_cap_per_1m: autoCheapCap,
  };
}

function matchesRoamPolicyPattern(pattern: string, candidates: readonly string[]): boolean {
  const canonicalPat = canonicalizeRoamBarePolicyPattern(pattern);
  return candidates.some(
    (cand) =>
      globMatchesCaseInsensitive(pattern, cand) ||
      (canonicalPat.length > 0 && globMatchesCaseInsensitive(canonicalPat, cand)),
  );
}

function isConcreteRoamModelAllowedByPolicy(
  model: RoamAvailableModel,
  policy: RoamRoutePolicy,
): boolean {
  const prov = model.provider.trim().toLowerCase();
  if (prov === "openrouter" && isExcludedRoamOpenRouterVariant(model.id)) {
    return false;
  }
  const rawId = model.id.trim().toLowerCase();
  const fullId = prov.length > 0 ? `${prov}/${rawId}` : rawId;
  const shortId = rawId.includes("/") ? rawId.slice(rawId.lastIndexOf("/") + 1) : rawId;
  const strictPreAlias = normalizeRoamStrictPreAliasKey(model.id);
  const preAlias = stripRoamReleaseChannelSuffix(strictPreAlias);
  const strictCanon = applyRoamCanonicalKeyAliases(strictPreAlias);
  const normKey = applyRoamCanonicalKeyAliases(preAlias);
  // Deny candidates are always a strict superset of allow candidates.
  const denyCandidates = [
    fullId,
    rawId,
    shortId,
    strictPreAlias,
    strictCanon,
    preAlias,
    normKey,
  ].filter((c) => c.length > 0);

  if (policy.denied_models.some((pat) => matchesRoamPolicyPattern(pat, denyCandidates))) {
    return false;
  }

  if (policy.allowed_models.length > 0) {
    const allowCandidates = [
      fullId,
      shortId,
      strictPreAlias,
      strictCanon,
      ...(prov.length === 0 || !rawId.includes("/") ? [rawId] : []),
    ].filter((c) => c.length > 0);
    if (!policy.allowed_models.some((pat) => matchesRoamPolicyPattern(pat, allowCandidates))) {
      return false;
    }
  }

  if (policy.allowed_families.length > 0) {
    const fam = inferRoamModelFamily(model.provider, model.id);
    if (!policy.allowed_families.some((pat) => globMatchesCaseInsensitive(pat, fam))) {
      return false;
    }
  }
  return true;
}

function splitAlnumTokens(raw: string): string[] {
  return raw
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter((tok) => tok.length > 0);
}

function hasAnyToken(tokens: readonly string[], targets: ReadonlySet<string>): boolean {
  return tokens.some((tok) => targets.has(tok));
}

function hasAdjacentTokens(tokens: readonly string[], first: string, second: string): boolean {
  for (let i = 0; i + 1 < tokens.length; i += 1) {
    if (tokens[i] === first && tokens[i + 1] === second) return true;
  }
  return false;
}

const CRITIC_ROLE_TOKENS = new Set<string>([
  "critic",
  "critics",
  "validator",
  "validators",
  "auditor",
  "auditors",
  "reviewer",
  "reviewers",
  "review",
  "reviews",
  "audit",
  "audits",
  "security",
  "skeptic",
  "skeptics",
]);

const APEX_ROLE_TOKENS = new Set<string>([
  "architect",
  "architects",
  "architecture",
  "planner",
  "planners",
  "director",
  "directors",
  "lead",
  "leads",
]);

const VERIFIER_ROLE_TOKENS = new Set<string>([
  "verifier",
  "verifiers",
  "verify",
  "verification",
  "tester",
  "testers",
  "test",
  "tests",
  "testing",
  "qa",
  "probe",
  "probes",
]);

const SCOUT_ROLE_TOKENS = new Set<string>([
  "research",
  "researcher",
  "researchers",
  "scout",
  "scouts",
  "explore",
  "explorer",
  "explorers",
  "search",
  "survey",
  "readonly",
]);

const EXECUTOR_ROLE_TOKENS = new Set<string>([
  "worker",
  "workers",
  "executor",
  "executors",
  "implement",
  "implementer",
  "implementers",
  "editor",
  "editors",
  "builder",
  "builders",
  "fixer",
  "fixers",
  "engineer",
  "engineers",
]);

/**
 * Classifies a `pi__subagents__tools__spawn` invocation into a Pareto routing role using
 * token-boundary matching (preventing incidental substrings like `preview`, `critical`, or
 * `leaderboard` from misclassifying workers). Returns `null` for top-level architectural/director
 * roles that should inherit Band-0.
 */
export function classifyRoamSubagentRole(
  args: Readonly<Record<string, unknown>>,
): RoamSubagentRole | null {
  const nameTokens = typeof args["name"] === "string" ? splitAlnumTokens(args["name"]) : [];
  const taskTokens = typeof args["task"] === "string" ? splitAlnumTokens(args["task"]) : [];

  if (hasAnyToken(nameTokens, CRITIC_ROLE_TOKENS)) {
    return "critic";
  }
  if (hasAnyToken(nameTokens, APEX_ROLE_TOKENS)) {
    return null;
  }
  if (hasAnyToken(nameTokens, VERIFIER_ROLE_TOKENS)) {
    return "verifier";
  }
  if (hasAnyToken(nameTokens, SCOUT_ROLE_TOKENS) || hasAdjacentTokens(nameTokens, "read", "only")) {
    return "scout";
  }
  if (hasAnyToken(nameTokens, EXECUTOR_ROLE_TOKENS)) {
    return "executor";
  }

  if (hasAnyToken(taskTokens, CRITIC_ROLE_TOKENS)) {
    return "critic";
  }
  if (isReadOnlyRoamToolsAllowlist(args["tools"])) {
    return "scout";
  }
  if (hasAnyToken(taskTokens, VERIFIER_ROLE_TOKENS)) {
    return "verifier";
  }
  if (hasAnyToken(taskTokens, SCOUT_ROLE_TOKENS) || hasAdjacentTokens(taskTokens, "read", "only")) {
    return "scout";
  }
  return "executor";
}

type RoamCostState =
  | { readonly kind: "zero" }
  | { readonly kind: "paid"; readonly effPer1m: number; readonly maxDimPer1m: number }
  | { readonly kind: "unknown" };

function readNonNegativeRate(raw: unknown): number | null {
  if (typeof raw !== "number" || !Number.isFinite(raw) || raw < 0) return null;
  return raw;
}

function classifyRoamEffectiveCost(model: RoamAvailableModel | undefined): RoamCostState {
  const cost = model?.cost;
  if (cost === undefined) return { kind: "unknown" };
  // Validate every present billing dimension; any invalid/negative/NaN/infinite rate fails closed.
  const input = readNonNegativeRate(cost.input);
  const output = readNonNegativeRate(cost.output);
  if (input === null || output === null) return { kind: "unknown" };

  const hasCacheRead = cost.cacheRead !== undefined;
  const cacheRead = hasCacheRead ? readNonNegativeRate(cost.cacheRead) : null;
  if (hasCacheRead && cacheRead === null) return { kind: "unknown" };

  const hasCacheWrite = cost.cacheWrite !== undefined;
  const cacheWrite = hasCacheWrite ? readNonNegativeRate(cost.cacheWrite) : null;
  if (hasCacheWrite && cacheWrite === null) return { kind: "unknown" };

  // Strict proof of zero billing (independent of weighted cost estimation): ALL FOUR dimensions
  // (`input`, `output`, `cacheRead`, `cacheWrite`) must be explicitly present and `=== 0`.
  // Missing `cacheRead` or `cacheWrite` when `input === 0 && output === 0` is `"unknown"`, NEVER `"zero"`.
  if (
    hasCacheRead &&
    hasCacheWrite &&
    input === 0 &&
    output === 0 &&
    cacheRead === 0 &&
    cacheWrite === 0
  ) {
    return { kind: "zero" };
  }

  const anyPositive =
    input > 0 ||
    output > 0 ||
    (cacheRead !== null && cacheRead > 0) ||
    (cacheWrite !== null && cacheWrite > 0);
  if (!anyPositive) {
    return { kind: "unknown" };
  }

  const effectiveCacheRead = cacheRead ?? input * 0.1;
  const effectiveCacheWrite = cacheWrite ?? 0;
  const eff = 0.8 * effectiveCacheRead + 0.1 * input + 0.1 * output + 0.05 * effectiveCacheWrite;
  if (!Number.isFinite(eff) || eff <= 0) return { kind: "unknown" };
  const maxDimPer1m = Math.max(input, output, effectiveCacheRead, effectiveCacheWrite);
  return { kind: "paid", effPer1m: eff, maxDimPer1m };
}

function isCostEligibleForBoundedRole(
  parentCost: RoamCostState,
  candidateCost: RoamCostState,
  autoCheapCapPer1m: number,
): boolean {
  // Always fail closed on missing or invalid candidate pricing.
  if (candidateCost.kind === "unknown") {
    return false;
  }
  if (candidateCost.kind === "zero") {
    return true;
  }
  // Absent or unpriced parent metadata stays strictly fail-closed: permit ONLY proven all-4-zero
  // candidates so missing pricing metadata can never authorize metered spending.
  if (parentCost.kind === "unknown") {
    return false;
  }
  // Candidate is paid with proven effective pricing and parent pricing state is known:
  // Allow authenticated ultra-cheap models (eff <= autoCheapCapPer1m AND no single billing
  // dimension exceeding 8x the cap, blocking e.g. $5/1M cacheWrite traps) automatically without
  // opt-in, even under $0-marginal subscription parents, while continuing to block unexpected
  // jumps onto expensive metered Band-0/1 models.
  if (
    autoCheapCapPer1m > 0 &&
    candidateCost.effPer1m <= autoCheapCapPer1m &&
    candidateCost.maxDimPer1m <= autoCheapCapPer1m * 8
  ) {
    return true;
  }
  if (parentCost.kind === "paid") {
    return candidateCost.effPer1m <= parentCost.effPer1m * 1.05;
  }
  return false;
}

function canonicalizeRoamCooldownProvider(provider: string): string {
  const low = provider.trim().toLowerCase();
  return low === "x-ai" ? "xai" : low;
}

function parseRoamCooledProviders(route: Record<string, unknown>): ReadonlySet<string> {
  const out = new Set<string>();
  const raw = route["cooled_providers"];
  if (!Array.isArray(raw)) return out;
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const norm = canonicalizeRoamCooldownProvider(item);
    if (norm.length > 0) out.add(norm);
  }
  return out;
}

function isStrictNonPreviewMatch(rawModelId: string, canonicalKey: string): boolean {
  return applyRoamCanonicalKeyAliases(normalizeRoamStrictPreAliasKey(rawModelId)) === canonicalKey;
}

/**
 * Intersects Fireclick's Pareto-ranked `[recommended, ...alternatives]` against Pi Roam's live
 * authenticated `availableModels`, enforcing concrete policy allow/deny rules, failing closed on
 * critic independence when parent metadata is missing/unknown, protecting zero-cost/subscription
 * parents from metered billing switches, and clamping thinking.
 */
export function selectRoamModelChoiceFromRoute(
  route: unknown,
  role: RoamSubagentRole,
  availableModels: readonly RoamAvailableModel[],
  currentModel: { readonly provider: string; readonly modelId: string } | undefined,
  options?: {
    readonly getModel?:
      | ((provider: string, id: string) => RoamAvailableModel | undefined)
      | undefined;
    readonly clampThinkingLevel?:
      | ((model: RoamAvailableModel, level: RoamThinkingLevel) => RoamThinkingLevel)
      | undefined;
    readonly isExpired?: (() => boolean) | undefined;
  },
): RoamModelChoice | null {
  if (!isRecord(route) || availableModels.length === 0) return null;
  if (options?.isExpired?.() === true) return null;

  // Fail closed when route policy is missing or malformed at the wire boundary.
  const policy = parseValidatedRoutePolicy(route["policy"]);
  if (policy === null) return null;

  const currentFamily =
    currentModel !== undefined
      ? inferRoamModelFamily(currentModel.provider, currentModel.modelId)
      : "other";
  // Fail closed for critics: require positive identification of parent family before auto-routing.
  if (role === "critic" && (currentModel === undefined || currentFamily === "other")) {
    return null;
  }
  const requireCrossFamily = role === "critic";
  const requireSameFamily =
    !requireCrossFamily && route["family_mode"] === "in-family" && currentFamily !== "other";

  const defaultBand =
    typeof route["target_band"] === "string" ? route["target_band"] : "band1-workhorse";
  const candidates: Array<{
    readonly cand: Record<string, unknown>;
    readonly isFallback: boolean;
  }> = [];
  if (isRecord(route["recommended"])) {
    candidates.push({ cand: route["recommended"], isFallback: false });
  }
  if (Array.isArray(route["alternatives"])) {
    for (const alt of route["alternatives"]) {
      if (isRecord(alt)) {
        candidates.push({ cand: alt, isFallback: true });
      }
    }
  }
  if (!requireSameFamily && Array.isArray(route["openrouter_alternatives"])) {
    for (const alt of route["openrouter_alternatives"]) {
      if (isRecord(alt)) {
        candidates.push({ cand: alt, isFallback: true });
      }
    }
  }
  if (candidates.length === 0) return null;

  const safeGetModel = (provider: string, id: string): RoamAvailableModel | undefined => {
    if (options?.getModel === undefined || options.isExpired?.() === true) return undefined;
    try {
      return options.getModel(provider, id);
    } catch {
      return undefined;
    }
  };

  const cooledProviders = parseRoamCooledProviders(route);
  const verifiedPool: RoamAvailableModel[] = [];
  for (const m of availableModels) {
    if (options?.isExpired?.() === true) return null;
    if (m.provider.trim().length === 0 || m.id.trim().length === 0) continue;
    if (cooledProviders.has(canonicalizeRoamCooldownProvider(m.provider))) continue;
    if (!isConcreteRoamModelAllowedByPolicy(m, policy)) continue;
    if (options?.getModel !== undefined && safeGetModel(m.provider, m.id) === undefined) continue;
    verifiedPool.push(m);
  }
  if (verifiedPool.length === 0 || options?.isExpired?.() === true) return null;

  const parentModelObj =
    currentModel !== undefined
      ? (safeGetModel(currentModel.provider, currentModel.modelId) ??
        availableModels.find(
          (m) =>
            m.provider.toLowerCase() === currentModel.provider.toLowerCase() &&
            m.id.toLowerCase() === currentModel.modelId.toLowerCase(),
        ))
      : undefined;
  if (options?.isExpired?.() === true) return null;
  const parentCost = classifyRoamEffectiveCost(parentModelObj);

  const byKey = new Map<string, RoamAvailableModel[]>();
  const byExact = new Map<string, RoamAvailableModel>();
  for (const model of verifiedPool) {
    byExact.set(`${model.provider.toLowerCase()}/${model.id.toLowerCase()}`, model);
    const key = normalizeRoamModelKey(model.id);
    if (key.length > 0) {
      const list = byKey.get(key) ?? [];
      list.push(model);
      byKey.set(key, list);
    }
  }

  const providerRank = (provider: string): number => {
    const low = provider.toLowerCase();
    if (
      !requireCrossFamily &&
      currentModel !== undefined &&
      low === currentModel.provider.toLowerCase()
    ) {
      return 0;
    }
    if (!MULTI_VENDOR_CLOUD_PROVIDERS.has(low) && !AGGREGATOR_PROVIDERS.has(low)) {
      return 1;
    }
    if (ENTERPRISE_MULTI_VENDOR_PROVIDERS.has(low)) {
      return 2;
    }
    if (low === "openrouter") {
      return 3;
    }
    return 4;
  };

  for (const { cand, isFallback } of candidates) {
    if (options?.isExpired?.() === true) return null;
    const sources = Array.isArray(cand["sources"]) ? cand["sources"] : [];
    const effortRaw = typeof cand["effort"] === "string" ? cand["effort"] : "medium";
    if (sources.includes("system1-decisions") || effortRaw === "0-tok") {
      continue;
    }
    const candBand = typeof cand["band"] === "string" ? cand["band"] : defaultBand;
    if (
      isFallback &&
      defaultBand === "band0-apex" &&
      (candBand === "band3-micro" || candBand === "below-floor")
    ) {
      continue;
    }
    const openrouterNoTools = cand["supports_tools"] === false;
    const canonicalRaw = typeof cand["canonical_key"] === "string" ? cand["canonical_key"] : "";
    const canonicalKey = normalizeRoamModelKey(canonicalRaw);
    if (canonicalKey.length === 0) continue;

    const candFamilyRaw =
      typeof cand["family"] === "string" ? cand["family"].trim().toLowerCase() : "";
    const candFamily =
      candFamilyRaw.length > 0 ? candFamilyRaw : inferRoamModelFamily("", canonicalKey);
    if (requireCrossFamily && (candFamily === "other" || candFamily === currentFamily)) {
      continue;
    }
    if (requireSameFamily && candFamily !== currentFamily) {
      continue;
    }

    const matches: RoamAvailableModel[] = [];
    const seenExact = new Set<string>();
    const authorizedExplicitExact = new Set<string>();
    const addMatch = (m: RoamAvailableModel | undefined, fromExplicitLaunch: boolean): void => {
      if (m === undefined) return;
      if (openrouterNoTools && m.provider.trim().toLowerCase() === "openrouter") return;
      const exactKey = `${m.provider.toLowerCase()}/${m.id.toLowerCase()}`;
      if (fromExplicitLaunch) {
        authorizedExplicitExact.add(exactKey);
      }
      if (seenExact.has(exactKey)) return;
      if (requireCrossFamily) {
        const fam = inferRoamModelFamily(m.provider, m.id);
        if (fam === "other" || fam === currentFamily) return;
      }
      if (requireSameFamily) {
        const fam = inferRoamModelFamily(m.provider, m.id);
        if (fam !== currentFamily) return;
      }
      seenExact.add(exactKey);
      matches.push(m);
    };

    const availVia = Array.isArray(cand["available_via"]) ? cand["available_via"] : [];
    for (const opt of availVia) {
      if (!isRecord(opt) || typeof opt["model_arg"] !== "string") continue;
      const arg = opt["model_arg"].trim().toLowerCase();
      if (arg.includes("/")) {
        addMatch(byExact.get(arg), true);
      }
    }
    if (typeof cand["openrouter_id"] === "string" && !openrouterNoTools) {
      const orId = cand["openrouter_id"].trim().toLowerCase();
      if (orId.length > 0) {
        addMatch(byExact.get(`openrouter/${orId}`), false);
      }
    }
    for (const m of byKey.get(canonicalKey) ?? []) {
      addMatch(m, false);
    }
    if (matches.length === 0) continue;

    matches.sort((a, b) => {
      const strictA = isStrictNonPreviewMatch(a.id, canonicalKey) ? 0 : 1;
      const strictB = isStrictNonPreviewMatch(b.id, canonicalKey) ? 0 : 1;
      if (strictA !== strictB) return strictA - strictB;
      const provDiff = providerRank(a.provider) - providerRank(b.provider);
      if (provDiff !== 0) return provDiff;
      const authA = authorizedExplicitExact.has(`${a.provider.toLowerCase()}/${a.id.toLowerCase()}`)
        ? 0
        : 1;
      const authB = authorizedExplicitExact.has(`${b.provider.toLowerCase()}/${b.id.toLowerCase()}`)
        ? 0
        : 1;
      return authA - authB;
    });

    const desiredThinking = normalizeRoamThinkingLevel(effortRaw);
    for (const matched of matches) {
      if (options?.isExpired?.() === true) return null;
      const isSameAsActiveModel =
        currentModel !== undefined &&
        matched.provider.toLowerCase() === currentModel.provider.toLowerCase() &&
        matched.id.toLowerCase() === currentModel.modelId.toLowerCase();
      if (role !== "critic" && !isSameAsActiveModel) {
        // Apply the smart billing guard for bounded roles: proven-zero and authenticated
        // ultra-cheap models (<= auto_cheap_cap_per_1m) are eligible without opt-in, while
        // expensive metered models and unpriced/unknown-cost candidates still fail closed.
        const candCost = classifyRoamEffectiveCost(matched);
        if (!isCostEligibleForBoundedRole(parentCost, candCost, policy.auto_cheap_cap_per_1m)) {
          continue;
        }
      }

      let thinking: RoamThinkingLevel = desiredThinking;
      if (options?.clampThinkingLevel !== undefined) {
        try {
          thinking = options.clampThinkingLevel(matched, desiredThinking);
        } catch {
          thinking = matched.reasoning === false ? "off" : desiredThinking;
        }
      } else if (matched.reasoning === false) {
        thinking = "off";
      }

      if (options?.isExpired?.() === true) return null;
      return {
        provider: matched.provider,
        model: matched.id,
        thinking,
      };
    }
  }

  return null;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Replaces unpaired UTF-16 surrogates with U+FFFD so `JSON.stringify` never emits
 * lone surrogate escapes (`\ud83d`) that strict Rust `serde_json` parsers reject.
 */
export function replaceLoneSurrogates(text: string): string {
  let hasSurrogate = false;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdfff) {
      hasSurrogate = true;
      break;
    }
  }
  if (!hasSurrogate) return text;

  let out = "";
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = i + 1 < text.length ? text.charCodeAt(i + 1) : 0;
      if (next >= 0xdc00 && next <= 0xdfff) {
        out += `${text[i] ?? ""}${text[i + 1] ?? ""}`;
        i += 1;
      } else {
        out += "\uFFFD";
      }
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      out += "\uFFFD";
    } else {
      out += text[i] ?? "";
    }
  }
  return out;
}

/**
 * Truncates `text` to at most `maxUnits` UTF-16 code units without ever splitting a
 * surrogate pair or returning unpaired surrogates.
 */
export function truncateUnicodeSafe(text: string, maxUnits: number): string {
  if (maxUnits <= 0 || text.length === 0) return "";
  let end = Math.min(text.length, maxUnits);
  if (end > 0 && end < text.length) {
    const lastCodeUnit = text.charCodeAt(end - 1);
    if (lastCodeUnit >= 0xd800 && lastCodeUnit <= 0xdbff) {
      end -= 1;
    }
  }
  const sliced = end === text.length ? text : text.slice(0, end);
  return replaceLoneSurrogates(sliced);
}

/**
 * Keeps the final `maxUnits` UTF-16 code units of `text` without ever starting on a
 * trailing low surrogate or returning unpaired surrogates.
 */
export function truncateTailUnicodeSafe(text: string, maxUnits: number): string {
  if (maxUnits <= 0 || text.length === 0) return "";
  if (text.length <= maxUnits) return replaceLoneSurrogates(text);
  let start = text.length - maxUnits;
  const firstCodeUnit = text.charCodeAt(start);
  if (firstCodeUnit >= 0xdc00 && firstCodeUnit <= 0xdfff) {
    start += 1;
  }
  return replaceLoneSurrogates(text.slice(start));
}

// Strips Unicode `White_Space` (matching Rust's `str::trim()`, including U+0085 NEXT LINE which
// ECMAScript `String.prototype.trim()` omits) plus conservative producer-side BOM (`U+FEFF`)
// normalization so empty/whitespace-only Roam content never produces noop Stop batches.
const LEADING_OR_TRAILING_RUST_WHITESPACE_RE =
  /^[\p{White_Space}\uFEFF]+|[\p{White_Space}\uFEFF]+$/gu;
const TRAILING_RUST_WHITESPACE_RE = /[\p{White_Space}\uFEFF]+$/gu;

export function trimRustWhitespace(text: string): string {
  return text.replace(LEADING_OR_TRAILING_RUST_WHITESPACE_RE, "");
}

function trimEndRustWhitespace(text: string): string {
  return text.replace(TRAILING_RUST_WHITESPACE_RE, "");
}

/**
 * Bounds `lastAssistantMessage` while preserving both opening context and the trailing tail
 * (where `### Needs you` decision sections live in long responses).
 */
export function clipLastAssistantPreservingTail(text: string): string {
  const clean = trimRustWhitespace(replaceLoneSurrogates(text));
  if (clean.length <= MAX_LAST_ASSISTANT_CHARS) return clean;
  const head = truncateUnicodeSafe(clean, LAST_ASSISTANT_HEAD_CHARS);
  const tail = truncateTailUnicodeSafe(clean, LAST_ASSISTANT_TAIL_CHARS);
  return `${head}${LAST_ASSISTANT_TRUNC_MARKER}${tail}`;
}

function sanitizeJsonValue(value: unknown, seen = new WeakSet<object>()): unknown {
  if (typeof value === "string") {
    return replaceLoneSurrogates(value);
  }
  if (value === null || typeof value !== "object") {
    return value;
  }
  if (seen.has(value)) {
    return "[Circular]";
  }
  seen.add(value);
  if (Array.isArray(value)) {
    const out = value.map((item) => sanitizeJsonValue(item, seen));
    seen.delete(value);
    return out;
  }
  // Use a null-prototype object + Object.defineProperty so own `__proto__` keys survive cleanly.
  const out = Object.create(null) as Record<string, unknown>;
  for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
    if (v === undefined) continue;
    Object.defineProperty(out, replaceLoneSurrogates(k), {
      value: sanitizeJsonValue(v, seen),
      enumerable: true,
      configurable: true,
      writable: true,
    });
  }
  seen.delete(value);
  return out;
}

/**
 * Wire-boundary JSON serializer guaranteeing zero unpaired UTF-16 surrogates across the entire
 * nested payload (including `tool_input`, `toolCall.arguments`, keys, and array entries).
 */
export function serializeHookPayloadJson(payload: Readonly<Record<string, unknown>>): string {
  return JSON.stringify(sanitizeJsonValue(payload));
}

/**
 * Deduplicates and bounds a sequence of tool notices so the final assembled string
 * (`result.join("\n\n")`) strictly respects both `maxCount` and `maxChars` (including separators
 * and any truncation marker).
 */
export function assembleBoundedNotices(
  items: readonly string[],
  maxCount = MAX_NOTICES_PER_CALL,
  maxChars = MAX_NOTICES_CHARS_PER_CALL,
): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  let usedChars = 0;

  for (const raw of items) {
    if (out.length >= maxCount) break;
    const trimmed = trimRustWhitespace(replaceLoneSurrogates(raw));
    if (trimmed.length === 0 || seen.has(trimmed)) continue;

    const sepLen = out.length > 0 ? 2 : 0; // "\n\n"
    const budget = maxChars - usedChars - sepLen;
    if (budget <= 0) break;

    if (trimmed.length <= budget) {
      out.push(trimmed);
      seen.add(trimmed);
      usedChars += sepLen + trimmed.length;
    } else if (budget > TRUNCATION_SUFFIX.length) {
      const prefix = truncateUnicodeSafe(trimmed, budget - TRUNCATION_SUFFIX.length);
      const clipped = `${prefix}${TRUNCATION_SUFFIX}`;
      out.push(clipped);
      seen.add(trimmed);
      usedChars += sepLen + clipped.length;
      break;
    } else {
      break;
    }
  }

  return out;
}

export function isTruthyEnvFlag(raw: string | undefined): boolean {
  if (raw === undefined) return false;
  const norm = raw.trim().toLowerCase();
  return norm === "1" || norm === "true" || norm === "yes";
}

export function isSubprocessGuardedEnv(
  env: Readonly<Record<string, string | undefined>> = process.env,
): boolean {
  return isTruthyEnvFlag(env["FIRECLICK_SUBPROCESS"]);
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
      const text = trimRustWhitespace(replaceLoneSurrogates(block["text"]));
      if (text.length === 0) continue;
      if (text.length > remaining) {
        const prefixBudget = Math.max(0, remaining - TRUNCATION_SUFFIX.length);
        const prefix = trimEndRustWhitespace(truncateUnicodeSafe(text, prefixBudget));
        const clipped =
          prefix.length > 0
            ? `${prefix}${TRUNCATION_SUFFIX}`
            : truncateUnicodeSafe("...[truncated]", remaining);
        if (trimRustWhitespace(clipped).length > 0) {
          out.push({ type: "text", text: clipped });
        }
        remaining = 0;
      } else {
        out.push({ type: "text", text });
        remaining -= text.length;
      }
    } else if (block.type === "image") {
      const imgTag = "[image omitted]";
      if (remaining >= imgTag.length) {
        out.push({ type: "text", text: imgTag });
        remaining -= imgTag.length;
      } else {
        remaining = 0;
      }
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
        const clean = trimRustWhitespace(
          replaceLoneSurrogates(extractUserMessageText(msg as RoamUserMessage)),
        );
        if (clean.length > 0) {
          const userPrefixBudget = MAX_TRANSCRIPT_TEXT_CHARS - TRUNCATION_SUFFIX.length;
          const finalContent =
            clean.length > MAX_TRANSCRIPT_TEXT_CHARS
              ? `${trimEndRustWhitespace(truncateUnicodeSafe(clean, userPrefixBudget))}${TRUNCATION_SUFFIX}`
              : clean;
          if (trimRustWhitespace(finalContent).length > 0) {
            messages.push({
              role: "user",
              content: finalContent,
              timestamp: msg.timestamp,
            });
          }
        }
      } else if (msg.role === "assistant") {
        const blocks: RoamContentBlock[] = [];
        const rawAssistantTexts: string[] = [];
        const rawBlocks = Array.isArray(msg.content) ? msg.content : [];
        let remaining = MAX_TRANSCRIPT_TEXT_CHARS;
        for (const blk of rawBlocks) {
          if (blk.type === "text" && typeof blk["text"] === "string") {
            const cleanText = trimRustWhitespace(replaceLoneSurrogates(blk["text"]));
            if (cleanText.length === 0) continue;
            rawAssistantTexts.push(cleanText);
            if (remaining > 0) {
              const clipped = trimRustWhitespace(
                cleanText.length > remaining
                  ? truncateUnicodeSafe(cleanText, remaining)
                  : cleanText,
              );
              if (clipped.length > 0) {
                blocks.push({ type: "text", text: clipped });
                remaining = Math.max(0, remaining - clipped.length);
              } else if (cleanText.length > remaining) {
                remaining = 0;
              }
            }
          } else if (blk.type === "toolCall" && typeof blk["name"] === "string") {
            const toolName = trimRustWhitespace(replaceLoneSurrogates(blk["name"]));
            if (toolName.length > 0) {
              blocks.push({
                type: "toolCall",
                id: typeof blk["id"] === "string" ? blk["id"] : undefined,
                name: toolName,
                arguments: isRecord(blk["arguments"]) ? blk["arguments"] : {},
              });
            }
          }
        }
        if (rawAssistantTexts.length > 0) {
          lastAssistantMessage = clipLastAssistantPreservingTail(rawAssistantTexts.join("\n"));
        }
        // Evaluate semantic eligibility strictly on the final clipped/sanitized representation using
        // Rust's Unicode `White_Space` definition so thinking-only or whitespace-only turns
        // (including U+0085 NEXT LINE) never produce noop Stop batches.
        if (blocks.length > 0) {
          messages.push({
            role: "assistant",
            content: blocks,
            timestamp: msg.timestamp,
          });
        }
      } else if (msg.role === "toolResult") {
        const tr = msg as RoamToolResultMessage;
        const summarized = summarizeToolOutputForHook(tr.content);
        const hasSemanticText = summarized.some(
          (b) =>
            b.type === "text" &&
            typeof b["text"] === "string" &&
            trimRustWhitespace(b["text"]).length > 0,
        );
        if (hasSemanticText) {
          const cleanToolName =
            typeof tr.toolName === "string"
              ? trimRustWhitespace(replaceLoneSurrogates(tr.toolName)) || undefined
              : undefined;
          messages.push({
            role: "toolResult",
            content: summarized,
            toolName: cleanToolName,
            toolCallId: tr.toolCallId,
            isError: tr.isError,
            timestamp: tr.timestamp,
          });
        }
      }
    }
  }

  return { messages, lastAssistantMessage };
}

function getLruMap<K, V>(map: Map<K, V>, key: K): V | undefined {
  const val = map.get(key);
  if (val !== undefined) {
    map.delete(key);
    map.set(key, val);
  }
  return val;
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
  const epochRaw = raw["compactionEpoch"];
  if (
    epochRaw !== undefined &&
    (typeof epochRaw !== "number" || !Number.isFinite(epochRaw) || epochRaw < 0)
  ) {
    return undefined;
  }
  return {
    userKey: raw["userKey"],
    additionalContext: ctx,
    compactionEpoch: epochRaw ?? 0,
  };
}

function raceWithDeadline<T>(
  promise: Promise<T>,
  deadline: Promise<typeof TIMEOUT_SENTINEL>,
): Promise<T | typeof TIMEOUT_SENTINEL> {
  // Observe any late rejection on the raced promise if the deadline fires first.
  void promise.catch(() => {});
  return Promise.race([promise, deadline]);
}

interface BinaryCacheEntry {
  readonly command: string;
  readonly expiresAtMs: number;
}

export interface HookCallOutcome {
  readonly ok: boolean;
  readonly output: unknown;
  readonly reason: string;
}

export class FireclickRoamBridge<TContext = unknown> {
  readonly #runtime: RoamHookRuntime<TContext>;
  readonly #binaryByEnvId = new Map<string, BinaryCacheEntry>();
  readonly #briefsByConversation = new Map<string, Map<string, string>>();
  readonly #stagedToolNotices = new Map<string, string[]>();
  readonly #compactionEpochByConversation = new Map<string, number>();
  readonly #ackedCompactionEpochByConversation = new Map<string, number>();
  readonly #seenConversations = new Map<string, true>();
  readonly #pendingSessionContext = new Map<string, string>();

  constructor(runtime: RoamHookRuntime<TContext>) {
    this.#runtime = runtime;
  }

  #now(): number {
    return this.#runtime.now ? this.#runtime.now() : Date.now();
  }

  #isDisabled(): boolean {
    return this.#runtime.disabled === true || isSubprocessGuardedEnv();
  }

  #isAutoRouteEnabled(): boolean {
    if (this.#runtime.autoRoute !== undefined) {
      return this.#runtime.autoRoute;
    }
    return !isAutoRouteDisabledEnv();
  }

  async resolveFireclickBinary(
    env: RoamExecutionEnv<TContext>,
    context: TContext,
    deadline?: Promise<typeof TIMEOUT_SENTINEL>,
  ): Promise<string | typeof TIMEOUT_SENTINEL> {
    const now = this.#now();
    const cached = getLruMap(this.#binaryByEnvId, env.id);
    if (cached !== undefined && now < cached.expiresAtMs) {
      return cached.command;
    }

    try {
      const absPromise = env.absolutePath(DEFAULT_BINARY_RELATIVE, context);
      const absRes =
        deadline !== undefined ? await raceWithDeadline(absPromise, deadline) : await absPromise;
      if (absRes === TIMEOUT_SENTINEL) return TIMEOUT_SENTINEL;

      if (absRes.ok) {
        const infoPromise = env.fileInfo(absRes.value, context);
        const infoRes =
          deadline !== undefined
            ? await raceWithDeadline(infoPromise, deadline)
            : await infoPromise;
        if (infoRes === TIMEOUT_SENTINEL) return TIMEOUT_SENTINEL;

        if (infoRes.ok && (infoRes.value.kind === "file" || infoRes.value.kind === "symlink")) {
          setBoundedMap(
            this.#binaryByEnvId,
            env.id,
            { command: absRes.value, expiresAtMs: now + BINARY_POSITIVE_TTL_MS },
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
    const res = await this.invokeHookDetailed(conversationId, payload, timeoutMs, context);
    return res.ok ? res.output : null;
  }

  async invokeHookDetailed(
    conversationId: string,
    payload: Readonly<Record<string, unknown>>,
    timeoutMs: number,
    context: TContext,
  ): Promise<HookCallOutcome> {
    return this.#invokeHookDetailed(conversationId, payload, timeoutMs, context);
  }

  async #invokeHookDetailed(
    conversationId: string,
    payload: Readonly<Record<string, unknown>>,
    timeoutMs: number,
    context: TContext,
  ): Promise<HookCallOutcome> {
    return this.#runFireclickJson(
      conversationId,
      (binaryPath, cwd) => [binaryPath, "--cwd", cwd, "hook", "pi"],
      (cwd) =>
        serializeHookPayloadJson({
          ...payload,
          cwd,
          session_id: formatRoamSessionId(this.#runtime.sessionId, conversationId),
        }),
      timeoutMs,
      context,
    );
  }

  async #runFireclickJson(
    conversationId: string,
    buildArgv: (binaryPath: string, cwd: string) => readonly string[],
    buildStdin: ((cwd: string) => string) | null,
    timeoutMs: number,
    context: TContext,
  ): Promise<HookCallOutcome> {
    if (this.#isDisabled()) {
      return { ok: false, output: null, reason: "disabled" };
    }
    const starter = this.#runtime.getStarter();
    if (starter === undefined) {
      return { ok: false, output: null, reason: "no_env" };
    }
    if (timeoutMs <= 0) {
      return { ok: false, output: null, reason: "timeout" };
    }

    const cancelHandle = this.#runtime.withCancel?.(context);
    const opCtx = cancelHandle !== undefined ? cancelHandle.context : context;

    let timedOut = false;
    let activeProc: RoamMachineProcess | undefined;
    let resolveDeadline!: (sentinel: typeof TIMEOUT_SENTINEL) => void;
    const deadlinePromise = new Promise<typeof TIMEOUT_SENTINEL>((resolve) => {
      resolveDeadline = resolve;
    });
    const timer = setTimeout(() => {
      timedOut = true;
      cancelHandle?.cancel(
        new Error(`fireclick subprocess timed out after ${String(timeoutMs)}ms`),
      );
      try {
        activeProc?.close();
      } catch {
        // Ignore cleanup errors during timeout abort.
      }
      resolveDeadline(TIMEOUT_SENTINEL);
    }, timeoutMs);

    try {
      let env: RoamExecutionEnv<TContext> | undefined;
      try {
        const resolved = await raceWithDeadline(
          this.#runtime.resolveEnv(conversationId, opCtx),
          deadlinePromise,
        );
        if (resolved === TIMEOUT_SENTINEL) {
          return { ok: false, output: null, reason: "timeout" };
        }
        env = resolved;
      } catch {
        return { ok: false, output: null, reason: timedOut ? "timeout" : "no_env" };
      }
      if (env === undefined || env.cwd.trim().length === 0) {
        return { ok: false, output: null, reason: "no_env" };
      }

      const binOrTimeout = await this.resolveFireclickBinary(env, opCtx, deadlinePromise);
      if (binOrTimeout === TIMEOUT_SENTINEL) {
        return { ok: false, output: null, reason: "timeout" };
      }
      let bin = binOrTimeout;

      const stdinText = buildStdin !== null ? buildStdin(env.cwd) : null;
      const stdoutChunks: Uint8Array[] = [];
      const stderrChunks: Uint8Array[] = [];
      let stdoutBytes = 0;
      let stdoutTruncated = false;
      let stderrBytes = 0;
      const childEnv: Record<string, string> = {
        FIRECLICK_HARNESS: "pi-roam",
        ...(conversationId.trim().length > 0
          ? { FIRECLICK_SESSION_ID: formatRoamSessionId(this.#runtime.sessionId, conversationId) }
          : {}),
      };

      const decodeChunks = (chunks: readonly Uint8Array[], totalBytes: number): string => {
        if (totalBytes === 0) return "";
        const merged = new Uint8Array(totalBytes);
        let offset = 0;
        for (const chunk of chunks) {
          merged.set(chunk, offset);
          offset += chunk.byteLength;
        }
        return new TextDecoder().decode(merged).trim();
      };

      const formatErrorReason = (base: string, stderrText: string): string => {
        const excerpt = stderrText.replace(/\s+/g, " ").trim().slice(0, 240);
        return excerpt.length > 0 ? `${base}: ${excerpt}` : base;
      };

      const startProcess = async (
        binaryPath: string,
      ): Promise<RoamMachineProcess | typeof TIMEOUT_SENTINEL> => {
        const startPromise = starter.start(
          env,
          {
            argv: buildArgv(binaryPath, env.cwd),
            env: childEnv,
            onStdout: (bytes) => {
              if (stdoutBytes >= MAX_HOOK_STDOUT_BYTES) {
                stdoutTruncated = true;
                return;
              }
              const remaining = MAX_HOOK_STDOUT_BYTES - stdoutBytes;
              if (bytes.byteLength > remaining) {
                stdoutChunks.push(new Uint8Array(bytes.subarray(0, remaining)));
                stdoutBytes += remaining;
                stdoutTruncated = true;
              } else {
                stdoutChunks.push(new Uint8Array(bytes));
                stdoutBytes += bytes.byteLength;
              }
            },
            onStderr: (bytes) => {
              if (stderrBytes >= MAX_HOOK_STDERR_BYTES) return;
              const remaining = MAX_HOOK_STDERR_BYTES - stderrBytes;
              const slice = bytes.byteLength > remaining ? bytes.subarray(0, remaining) : bytes;
              stderrChunks.push(new Uint8Array(slice));
              stderrBytes += slice.byteLength;
            },
          },
          opCtx,
        );
        // Ensure a late-resolving process started before timeout is immediately closed.
        void startPromise.then(
          (lateProc) => {
            if (timedOut) {
              try {
                lateProc.close();
              } catch {
                // Ignore late cleanup errors.
              }
            }
          },
          () => {},
        );
        return raceWithDeadline(startPromise, deadlinePromise);
      };

      let proc: RoamMachineProcess | undefined;
      try {
        const started = await startProcess(bin);
        if (started === TIMEOUT_SENTINEL) {
          return { ok: false, output: null, reason: "timeout" };
        }
        proc = started;
      } catch {
        if (timedOut) {
          return { ok: false, output: null, reason: "timeout" };
        }
        // Invalidate stale cached binary path and retry once before failing open.
        this.#binaryByEnvId.delete(env.id);
        stdoutChunks.length = 0;
        stdoutBytes = 0;
        stdoutTruncated = false;
        stderrChunks.length = 0;
        stderrBytes = 0;
        const rediscovered = await this.resolveFireclickBinary(env, opCtx, deadlinePromise);
        if (rediscovered === TIMEOUT_SENTINEL) {
          return { ok: false, output: null, reason: "timeout" };
        }
        const retryBin = rediscovered === bin ? FALLBACK_BINARY_NAME : rediscovered;
        if (retryBin === bin) {
          return { ok: false, output: null, reason: "error" };
        }
        bin = retryBin;
        try {
          const restarted = await startProcess(bin);
          if (restarted === TIMEOUT_SENTINEL) {
            return { ok: false, output: null, reason: "timeout" };
          }
          proc = restarted;
        } catch {
          return { ok: false, output: null, reason: timedOut ? "timeout" : "error" };
        }
      }

      activeProc = proc;
      try {
        if (stdinText !== null) {
          proc.write(stdinText);
        }
        proc.closeStdin();
        const exitCode = await raceWithDeadline(proc.exited, deadlinePromise);
        if (exitCode === TIMEOUT_SENTINEL || timedOut) {
          proc.close();
          return { ok: false, output: null, reason: "timeout" };
        }
        if (exitCode !== 0) {
          const stderrText = decodeChunks(stderrChunks, stderrBytes);
          if (STDERR_MISSING_COMMAND_RE.test(stderrText)) {
            this.#binaryByEnvId.delete(env.id);
          }
          return {
            ok: false,
            output: null,
            reason: formatErrorReason(`error (exit ${String(exitCode)})`, stderrText),
          };
        }
      } catch (err) {
        try {
          proc.close();
        } catch {
          // Ignore close errors.
        }
        const stderrText = decodeChunks(stderrChunks, stderrBytes);
        const msg = err instanceof Error ? err.message : "";
        return {
          ok: false,
          output: null,
          reason: timedOut ? "timeout" : formatErrorReason("error", stderrText || msg),
        };
      }

      if (stdoutTruncated) {
        return {
          ok: false,
          output: null,
          reason: `error: stdout truncated at ${String(MAX_HOOK_STDOUT_BYTES)} bytes`,
        };
      }
      if (stdoutBytes === 0) {
        return { ok: true, output: null, reason: "ok" };
      }
      const rawText = decodeChunks(stdoutChunks, stdoutBytes);
      if (rawText.length === 0) {
        return { ok: true, output: null, reason: "ok" };
      }
      try {
        return { ok: true, output: JSON.parse(rawText) as unknown, reason: "ok" };
      } catch {
        const stderrText = decodeChunks(stderrChunks, stderrBytes);
        return {
          ok: false,
          output: null,
          reason: formatErrorReason("error: invalid JSON stdout", stderrText),
        };
      }
    } finally {
      clearTimeout(timer);
    }
  }

  #rememberBrief(conversationId: string, userKey: string, additionalContext: string): void {
    const existing = getLruMap(this.#briefsByConversation, conversationId);
    const convMap = existing ?? new Map<string, string>();
    setBoundedMap(this.#briefsByConversation, conversationId, convMap, MAX_TRACKED_CONVERSATIONS);
    setBoundedMap(convMap, userKey, additionalContext, MAX_CACHED_BRIEF_TURNS);
  }

  #stageNotice(conversationId: string, callId: string, notice: string): void {
    const key = `${conversationId}:${callId}`;
    const existing = this.#stagedToolNotices.get(key) ?? [];
    const next = assembleBoundedNotices([...existing, notice]);
    if (next.length > 0) {
      setBoundedMap(this.#stagedToolNotices, key, next, MAX_STAGED_NOTICES);
    }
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
    const currentEpoch = getLruMap(this.#compactionEpochByConversation, api.conversationId) ?? 0;
    const ackedEpoch = getLruMap(this.#ackedCompactionEpochByConversation, api.conversationId) ?? 0;
    const needsCompactionReset = currentEpoch > ackedEpoch;

    const memoName =
      currentEpoch === 0
        ? this.#runtime.memoKey
        : `${this.#runtime.memoKey}:e${String(currentEpoch)}`;
    let existingMemo: RoamTurnMemo | undefined;
    try {
      existingMemo = parseTurnMemo(await api.memo(memoName, context));
    } catch {
      // Fail open on memo read errors so transient storage failures never break turns.
      existingMemo = undefined;
    }
    const memoMatches =
      existingMemo !== undefined &&
      existingMemo.userKey === userKey &&
      (existingMemo.compactionEpoch ?? 0) >= currentEpoch &&
      !needsCompactionReset;

    if (memoMatches && existingMemo !== undefined) {
      // Refresh recency on active conversations even on memoized mid-turn rounds.
      getLruMap(this.#seenConversations, api.conversationId);
      if (existingMemo.additionalContext !== null) {
        this.#rememberBrief(
          api.conversationId,
          existingMemo.userKey,
          existingMemo.additionalContext,
        );
      }
    } else {
      const prompt = replaceLoneSurrogates(extractUserMessageText(latestUser.message));
      const totalTimeoutMs = this.#runtime.timeouts?.beforeRequestMs ?? 12_000;
      const deadlineAt = this.#now() + totalTimeoutMs;

      let modelStr: string | undefined;
      try {
        const agent = await api.agent(context);
        if (agent.model !== undefined) {
          modelStr = `${agent.model.provider}/${agent.model.modelId}`;
        }
      } catch {
        // Model metadata is advisory only.
      }

      const isFirstTurn = getLruMap(this.#seenConversations, api.conversationId) === undefined;
      let sessionContext: string | null =
        getLruMap(this.#pendingSessionContext, api.conversationId) ?? null;
      let compactionDelivered = false;

      if (isFirstTurn) {
        const sessionTimeoutMs = Math.max(0, deadlineAt - this.#now());
        const sessionRes = await this.#invokeHookDetailed(
          api.conversationId,
          {
            hook_event_name: "SessionStart",
            hookEventName: "SessionStart",
            ...(needsCompactionReset ? { source: "compact" } : {}),
            ...(modelStr !== undefined ? { model: modelStr } : {}),
          },
          sessionTimeoutMs,
          context,
        );
        if (sessionRes.ok) {
          setBoundedMap(
            this.#seenConversations,
            api.conversationId,
            true,
            MAX_TRACKED_CONVERSATIONS,
          );
          sessionContext = parseAdditionalContext(sessionRes.output);
          if (sessionContext !== null) {
            setBoundedMap(
              this.#pendingSessionContext,
              api.conversationId,
              sessionContext,
              MAX_TRACKED_CONVERSATIONS,
            );
          }
          if (needsCompactionReset) {
            setBoundedMap(
              this.#ackedCompactionEpochByConversation,
              api.conversationId,
              currentEpoch,
              MAX_TRACKED_CONVERSATIONS,
            );
            compactionDelivered = true;
          }
        }
      }

      const turnTimeoutMs = Math.max(0, deadlineAt - this.#now());
      const turnRes = await this.#invokeHookDetailed(
        api.conversationId,
        {
          hook_event_name: "before_agent_start",
          hookEventName: "UserPromptSubmit",
          ...(needsCompactionReset && !compactionDelivered ? { source: "compact" } : {}),
          ...(modelStr !== undefined ? { model: modelStr } : {}),
          prompt,
        },
        turnTimeoutMs,
        context,
      );

      const turnContext = turnRes.ok ? parseAdditionalContext(turnRes.output) : null;
      const mergedParts: string[] = [];
      if (sessionContext !== null) {
        mergedParts.push(sessionContext);
      }
      if (turnContext !== null && turnContext !== sessionContext) {
        mergedParts.push(turnContext);
      }
      const additionalContext = mergedParts.length > 0 ? mergedParts.join("\n\n") : null;

      if (turnRes.ok) {
        if (needsCompactionReset && !compactionDelivered) {
          setBoundedMap(
            this.#ackedCompactionEpochByConversation,
            api.conversationId,
            currentEpoch,
            MAX_TRACKED_CONVERSATIONS,
          );
        }
        try {
          await api.memo(
            memoName,
            {
              userKey,
              additionalContext,
              compactionEpoch: currentEpoch,
            } satisfies RoamTurnMemo,
            context,
          );
          // Clear pending Turn-1 SessionStart context ONLY after durable memo write settles.
          this.#pendingSessionContext.delete(api.conversationId);
        } catch {
          // Fail open on memo write errors and retain pending SessionStart context for retry.
        }
      }

      if (additionalContext !== null) {
        this.#rememberBrief(api.conversationId, userKey, additionalContext);
      }
    }

    const convBriefs = getLruMap(this.#briefsByConversation, api.conversationId);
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

  async #resolveRoamSubagentModel(
    call: RoamToolCall,
    api: RoamHookApiLike<TContext>,
    context: TContext,
  ): Promise<{
    readonly currentModel: { readonly provider: string; readonly modelId: string } | undefined;
    readonly rewrittenArgs: Record<string, unknown> | undefined;
  }> {
    if (api.models === undefined) {
      return { currentModel: undefined, rewrittenArgs: undefined };
    }
    const role = classifyRoamSubagentRole(call.arguments);
    if (role === null) {
      return { currentModel: undefined, rewrittenArgs: undefined };
    }

    const totalTimeoutMs = this.#runtime.timeouts?.autoRouteMs ?? 2_500;
    if (totalTimeoutMs <= 0) {
      return { currentModel: undefined, rewrittenArgs: undefined };
    }

    const deadlineAt = this.#now() + totalTimeoutMs;
    const cancelHandle = this.#runtime.withCancel?.(context);
    const opCtx = cancelHandle !== undefined ? cancelHandle.context : context;

    let resolveDeadline!: (sentinel: typeof TIMEOUT_SENTINEL) => void;
    const deadlinePromise = new Promise<typeof TIMEOUT_SENTINEL>((resolve) => {
      resolveDeadline = resolve;
    });
    const timer = setTimeout(() => {
      cancelHandle?.cancel(
        new Error(`fireclick subagent autoroute timed out after ${String(totalTimeoutMs)}ms`),
      );
      resolveDeadline(TIMEOUT_SENTINEL);
    }, totalTimeoutMs);

    let currentModel: { readonly provider: string; readonly modelId: string } | undefined;
    try {
      try {
        const agentOrTimeout = await raceWithDeadline(api.agent(opCtx), deadlinePromise);
        if (agentOrTimeout === TIMEOUT_SENTINEL) {
          return { currentModel: undefined, rewrittenArgs: undefined };
        }
        if (agentOrTimeout.model !== undefined) {
          currentModel = agentOrTimeout.model;
        }
      } catch {
        // Parent model metadata is advisory for non-critics; critics fail closed below.
      }

      // Fail closed for critics: never auto-route a critic without positive parent family proof.
      if (
        role === "critic" &&
        (currentModel === undefined ||
          inferRoamModelFamily(currentModel.provider, currentModel.modelId) === "other")
      ) {
        return { currentModel, rewrittenArgs: undefined };
      }

      let availableModels: readonly RoamAvailableModel[] = [];
      try {
        const availOrTimeout = await raceWithDeadline(api.models.getAvailable(), deadlinePromise);
        if (availOrTimeout === TIMEOUT_SENTINEL) {
          return { currentModel, rewrittenArgs: undefined };
        }
        availableModels = availOrTimeout;
      } catch {
        return { currentModel, rewrittenArgs: undefined };
      }
      if (availableModels.length === 0) {
        return { currentModel, rewrittenArgs: undefined };
      }

      const remainingMs = Math.max(0, deadlineAt - this.#now());
      if (remainingMs <= 0) {
        return { currentModel, rewrittenArgs: undefined };
      }

      const routeArgs = [
        "models",
        "route",
        "--role",
        role,
        "--cache-only",
        "--catalog-pool",
        "--require-tools",
        "--harness",
        "pi-roam",
        "--json",
      ];
      if (currentModel !== undefined) {
        routeArgs.push("--current-model", `${currentModel.provider}/${currentModel.modelId}`);
      }
      if (role === "critic") {
        routeArgs.push("--need-alt");
      }

      const routeRes = await this.#runFireclickJson(
        api.conversationId,
        (binaryPath, cwd) => [binaryPath, "--cwd", cwd, ...routeArgs],
        null,
        remainingMs,
        opCtx,
      );
      if (!routeRes.ok || routeRes.output === null || this.#now() >= deadlineAt) {
        return { currentModel, rewrittenArgs: undefined };
      }

      const chosen = selectRoamModelChoiceFromRoute(
        routeRes.output,
        role,
        availableModels,
        currentModel,
        {
          getModel:
            api.models.getModel !== undefined
              ? (provider, id) => api.models?.getModel?.(provider, id)
              : undefined,
          clampThinkingLevel: this.#runtime.clampThinkingLevel,
          isExpired: () => this.#now() >= deadlineAt,
        },
      );
      if (chosen === null || this.#now() >= deadlineAt) {
        return { currentModel, rewrittenArgs: undefined };
      }
      return {
        currentModel,
        rewrittenArgs: {
          ...call.arguments,
          model: chosen,
        },
      };
    } catch {
      return { currentModel, rewrittenArgs: undefined };
    } finally {
      clearTimeout(timer);
    }
  }

  async beforeTool(
    call: RoamToolCall,
    api: RoamHookApiLike<TContext>,
    context: TContext,
  ): Promise<
    { readonly arguments?: Record<string, unknown>; readonly block?: string } | undefined
  > {
    if (this.#isDisabled()) return undefined;
    if (isFireclickSelfTool(call.name) || isPureReadOnlyPreTool(call.name)) {
      return undefined;
    }
    const lowToolName = call.name.trim().toLowerCase();
    if (lowToolName === "bash") {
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

    let currentModel: { readonly provider: string; readonly modelId: string } | undefined;
    let effectiveArgs: Readonly<Record<string, unknown>> = call.arguments;
    let rewrittenArgs: Record<string, unknown> | undefined;

    if (
      lowToolName === ROAM_SUBAGENT_SPAWN_TOOL &&
      this.#isAutoRouteEnabled() &&
      (call.arguments["model"] === undefined || call.arguments["model"] === null) &&
      api.models !== undefined
    ) {
      const routed = await this.#resolveRoamSubagentModel(call, api, context);
      currentModel = routed.currentModel;
      if (routed.rewrittenArgs !== undefined) {
        rewrittenArgs = routed.rewrittenArgs;
        effectiveArgs = rewrittenArgs;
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
        tool_input: effectiveArgs,
        ...(currentModel !== undefined
          ? { model: `${currentModel.provider}/${currentModel.modelId}` }
          : {}),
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
    return rewrittenArgs !== undefined ? { arguments: rewrittenArgs } : undefined;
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
    const hasBaseOutput = result.output !== undefined && result.output.length > 0;
    const noticeMaxChars = hasBaseOutput
      ? MAX_NOTICES_CHARS_PER_CALL - 2
      : MAX_NOTICES_CHARS_PER_CALL;

    if (isFireclickSelfTool(call.name) || hasHarnessSynthesisDiagnostic(result.diagnostics)) {
      const bounded = assembleBoundedNotices(staged, MAX_NOTICES_PER_CALL, noticeMaxChars);
      if (bounded.length === 0 || call.parent !== undefined) {
        return undefined;
      }
      return {
        ...result,
        output: appendContextToToolOutput(result.output, bounded.join("\n\n")),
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

    const extras = assembleBoundedNotices(
      [...staged, ...(postExtra !== null ? [postExtra] : [])],
      MAX_NOTICES_PER_CALL,
      noticeMaxChars,
    );
    if (extras.length === 0) return undefined;

    return {
      ...result,
      output: appendContextToToolOutput(result.output, extras.join("\n\n")),
    };
  }

  beforeCompact(conversationId: string): void {
    const nextEpoch = (getLruMap(this.#compactionEpochByConversation, conversationId) ?? 0) + 1;
    setBoundedMap(
      this.#compactionEpochByConversation,
      conversationId,
      nextEpoch,
      MAX_TRACKED_CONVERSATIONS,
    );
    // Drop pre-compaction cached turn briefs & partial Turn-1 state so stale text is never reused.
    this.#briefsByConversation.delete(conversationId);
    this.#pendingSessionContext.delete(conversationId);
  }

  async onRunEnd(
    end: RoamRunEndLike,
    api: RoamRunEndApiLike<TContext>,
    context: TContext,
  ): Promise<void> {
    if (this.#isDisabled()) return;
    if (end.first === undefined || end.last === undefined) return;

    const perBatchTimeoutMs = this.#runtime.timeouts?.onRunEndMs ?? 20_000;
    const seenCursors = new Set<string>();
    let cursor: string | undefined;
    let pageCount = 0;
    let batchCount = 0;
    let latestAssistantMessage = "";
    let reachedEnd = false;
    let pendingBatch:
      | {
          readonly batchIndex: number;
          readonly messages: readonly FireclickTranscriptMessage[];
        }
      | undefined;

    const isDurableArchiveAck = (res: HookCallOutcome): boolean => {
      if (!res.ok || !isRecord(res.output)) return false;
      const ack = res.output["fireclick_archive_ack"];
      return ack === "committed" || ack === "already_committed" || ack === "disabled";
    };

    const flushBatch = async (
      batch: {
        readonly batchIndex: number;
        readonly messages: readonly FireclickTranscriptMessage[];
      },
      lastAssistantMessage: string,
      archiveOnly: boolean,
    ): Promise<boolean> => {
      const eventId =
        batch.batchIndex === 0
          ? `pi-roam-run-end-${end.taskId}`
          : `pi-roam-run-end-${end.taskId}-p${String(batch.batchIndex)}`;
      const res = await this.#invokeHookDetailed(
        api.conversationId,
        {
          hook_event_name: "agent_end",
          hookEventName: "Stop",
          generation_id: end.taskId,
          event_id: eventId,
          messages_mode: "incremental",
          require_archive_ack: true,
          ...(archiveOnly ? { archive_only: true } : {}),
          messages: batch.messages,
          last_assistant_message: lastAssistantMessage,
        },
        perBatchTimeoutMs,
        context,
      );
      return isDurableArchiveAck(res);
    };

    try {
      while (pageCount < MAX_RUN_END_PAGES) {
        pageCount += 1;
        const page = await api.entries(
          {
            minEntryId: end.first,
            maxEntryId: end.last,
            order: "ascending",
          },
          RUN_END_PAGE_SIZE,
          cursor,
          context,
        );
        if (page.items.length > 0) {
          const sanitized = sanitizeMessagesForStopHook(page.items);
          if (sanitized.lastAssistantMessage.length > 0) {
            latestAssistantMessage = sanitized.lastAssistantMessage;
          }
          if (sanitized.messages.length > 0) {
            if (pendingBatch !== undefined) {
              // Ordered archival acknowledgment invariant: advance ONLY after a durable
              // `fireclick_archive_ack` ("committed" | "already_committed" | "disabled"), so
              // SQLite write failures can never silently commit batch N+1 ahead of batch N.
              const acked = await flushBatch(pendingBatch, "", true);
              if (!acked) {
                return;
              }
            }
            pendingBatch = {
              batchIndex: batchCount,
              messages: sanitized.messages,
            };
            batchCount += 1;
          }
        }
        if (page.nextCursor === undefined) {
          reachedEnd = true;
          break;
        }
        if (seenCursors.has(page.nextCursor)) {
          break;
        }
        seenCursors.add(page.nextCursor);
        cursor = page.nextCursor;
      }
    } catch {
      // Incomplete traversal: preserve cleanly fetched ordered prefix without premature finalization.
      if (pendingBatch !== undefined) {
        await flushBatch(pendingBatch, "", true);
      }
      return;
    }

    if (pendingBatch !== undefined) {
      await flushBatch(pendingBatch, reachedEnd ? latestAssistantMessage : "", !reachedEnd);
    }
  }
}
