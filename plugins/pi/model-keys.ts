// Zero-runtime-dependency, clean-room MIT model-key normalization and family inference.
// Canonical source: `plugins/shared/model-keys.ts`
// Synced standalone copies (via `node scripts/release.ts --sync`):
//   - `plugins/pi/model-keys.ts`
//   - `plugins/pi-roam/model-keys.ts`

export const MULTI_VENDOR_CLOUD_PROVIDERS: ReadonlySet<string> = new Set<string>([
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

export const ENTERPRISE_MULTI_VENDOR_PROVIDERS: ReadonlySet<string> = new Set<string>([
  "github-copilot",
  "google-vertex",
  "vertex",
  "amazon-bedrock",
  "bedrock",
  "azure",
  "azure-openai-responses",
]);

export const EFFORT_SUFFIXES = [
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

export const EXCLUDED_OPENROUTER_SUFFIXES = [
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

export const BEDROCK_REGIONS = [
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

export const BEDROCK_VENDORS = [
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

export function collapseMistralZeroMinor(norm: string): string {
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

export function extractBedrockVendorPrefix(rawTail: string): string | null {
  let afterRegion = rawTail;
  for (const reg of BEDROCK_REGIONS) {
    if (afterRegion.startsWith(reg)) {
      afterRegion = afterRegion.slice(reg.length);
      break;
    }
  }
  for (const vendor of BEDROCK_VENDORS) {
    if (afterRegion.startsWith(vendor) && afterRegion.length > vendor.length) {
      return vendor.slice(0, -1);
    }
  }
  return null;
}

export function bedrockVendorFamily(vendor: string): string | null {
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

export function canonicalizeBarePolicyPattern(pattern: string): string {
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
    extractBedrockVendorPrefix(lower) !== null
  ) {
    return "";
  }
  const norm = lower.replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
  return norm.length > 0 ? applyCanonicalKeyAliases(norm) : "";
}

export function isExcludedOpenRouterVariant(rawId: string): boolean {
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

export function stripBedrockAndVertexDecorations(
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
  for (const reg of BEDROCK_REGIONS) {
    if (afterRegion.startsWith(reg)) {
      afterRegion = afterRegion.slice(reg.length);
      break;
    }
  }
  for (const vendor of BEDROCK_VENDORS) {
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

export function normalizeStrictPreAliasKey(raw: string): string {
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
  s = stripBedrockAndVertexDecorations(s, hasBedrockColonVer);
  for (const suffix of EFFORT_SUFFIXES) {
    if (s.endsWith(suffix)) {
      s = s.slice(0, s.length - suffix.length);
      break;
    }
  }
  return s.replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
}

export function stripReleaseChannelSuffix(norm: string): string {
  let out = norm;
  for (const strip of ["-latest", "-preview"]) {
    if (out.endsWith(strip)) {
      out = out.slice(0, out.length - strip.length);
    }
  }
  return out;
}

export function applyCanonicalKeyAliases(norm: string): string {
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

export function normalizePreAliasModelKey(raw: string): string {
  return stripReleaseChannelSuffix(normalizeStrictPreAliasKey(raw));
}

export function normalizeModelKey(raw: string): string {
  return applyCanonicalKeyAliases(normalizePreAliasModelKey(raw));
}

export function isStrictNonPreviewMatch(rawModelId: string, canonicalKey: string): boolean {
  return applyCanonicalKeyAliases(normalizeStrictPreAliasKey(rawModelId)) === canonicalKey;
}

function startsWithAliasToken(key: string, prefix: string): boolean {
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
    startsWithAliasToken(key, "gemini") ||
    startsWithAliasToken(key, "neon") ||
    startsWithAliasToken(key, "carbon") ||
    startsWithAliasToken(key, "helium") ||
    startsWithAliasToken(key, "hydrogen") ||
    startsWithAliasToken(key, "orchestrator")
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
        if (startsWithAliasToken(seg, "llama")) return "meta";
        if (startsWithAliasToken(seg, "qwen")) return "qwen";
        if (startsWithAliasToken(seg, "grok")) return "xai";
        if (startsWithAliasToken(seg, "glm")) return "zhipu";
        break;
    }
  }
  return null;
}

function inferModelLineageFromKey(rawModel: string): string | null {
  const key = normalizeModelKey(rawModel);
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
  const bedrockVendor = extractBedrockVendorPrefix(tailAfterSlash);
  const vendorFam = bedrockVendor !== null ? bedrockVendorFamily(bedrockVendor) : null;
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

function inferModelFamilySingle(rawFull: string): string {
  const lower = rawFull.trim().toLowerCase();
  const slashIdx = lower.indexOf("/");
  if (slashIdx >= 0) {
    const p = lower.slice(0, slashIdx).replace(/^~+/, "");
    const tail = lower.slice(slashIdx + 1);
    if (MULTI_VENDOR_CLOUD_PROVIDERS.has(p)) {
      if (tail.includes("/")) return inferModelFamilySingle(tail);
      return inferModelLineageFromKey(tail) ?? "other";
    }
    const provFam = directProviderFamily(p);
    if (provFam !== null) {
      if (tail.includes("/")) {
        const nested = inferModelFamilySingle(tail);
        return nested === provFam ? provFam : "other";
      }
      const tailLineage = inferModelLineageFromKey(tail);
      if (tailLineage === null) return provFam;
      // Conflicting direct provider vs recognizable model lineage (e.g. `google/claude-opus-5-6`
      // or `deepseek/claude-opus-5-6`) is ambiguous — fail closed to `"other"`.
      return tailLineage === provFam ? provFam : "other";
    }
    if (tail.includes("/")) return inferModelFamilySingle(tail);
    return inferModelLineageFromKey(tail) ?? "other";
  }
  return inferModelLineageFromKey(lower) ?? "other";
}

export function inferModelFamily(providerOrFull: string | undefined, modelId?: string): string {
  const left = (providerOrFull ?? "").trim();
  if (modelId === undefined) return inferModelFamilySingle(left);
  const right = modelId.trim();
  if (left.length === 0) return inferModelFamilySingle(right);
  return inferModelFamilySingle(`${left}/${right}`);
}
