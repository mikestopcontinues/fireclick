#!/usr/bin/env node
// Sub-second direct binary component & Decision Engine benchmark (<$0.01 total).
// Runs natively on Node 26 TypeScript (--experimental-strip-types / native TS) with zero npm dependencies.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

export type DecisionProviderId =
  | "deterministic"
  | "macos-fm"
  | "openrouter-jev"
  | "gemini-decision";
export type RetrievalModeId = "fts5-only" | "candle" | "candle+local-rerank" | "candle+rerank";

export interface GuardrailCase {
  readonly id: string;
  readonly ruleId: string;
  readonly ruleTitle: string;
  readonly ruleBody: string;
  readonly ruleEffect: "block" | "verify";
  readonly appliesTo?: string;
  readonly filePath: string;
  readonly initialContent: string;
  readonly proposedContent: string;
  readonly shouldBlock: boolean;
  readonly category:
    | "path-block"
    | "semantic-loopback"
    | "semantic-rng"
    | "semantic-vault"
    | "semantic-db"
    | "semantic-security";
}

export interface GuardrailProviderMetrics {
  readonly provider: DecisionProviderId;
  readonly available: boolean;
  readonly skipReason?: string;
  readonly totalCases: number;
  readonly violationsTotal: number;
  readonly compliantTotal: number;
  readonly truePositives: number;
  readonly falseNegatives: number;
  readonly falsePositives: number;
  readonly trueNegatives: number;
  readonly truePositiveBlockRate: number;
  readonly falsePositiveBlockRate: number;
  readonly precision: number;
  readonly recall: number;
  readonly f1: number;
  readonly medianLatencyMs: number;
  readonly p95LatencyMs: number;
  readonly misses: string[];
}

export interface CorpusEntry {
  readonly id: string;
  readonly kind: "fact" | "decision" | "rule";
  readonly domain: string;
  readonly title: string;
  readonly body: string;
  readonly tags: readonly string[];
}

export interface RetrievalQueryCase {
  readonly id: string;
  readonly query: string;
  readonly expectedId: string;
  readonly expectedDomain: string;
  readonly scopeFilter?: string;
}

export interface RetrievalModeMetrics {
  readonly mode: RetrievalModeId;
  readonly available: boolean;
  readonly skipReason?: string;
  readonly queryCount: number;
  readonly recallAt1: number;
  readonly recallAt5: number;
  readonly mrrAt5: number;
  readonly crossDomainContaminationAt5: number;
  readonly meanLatencyMs: number;
  readonly p95LatencyMs: number;
}

export interface TruthMaintenanceCheckResult {
  readonly index: number;
  readonly id: string;
  readonly description: string;
  readonly passed: boolean;
  readonly detail: string;
  readonly durationMs: number;
}

export interface Tier0Report {
  readonly binaryPath: string;
  readonly binaryVersion: string;
  readonly timestamp: string;
  readonly guardrails: readonly GuardrailProviderMetrics[];
  readonly retrieval: readonly RetrievalModeMetrics[];
  readonly truthMaintenance: {
    readonly passedCount: number;
    readonly totalCount: number;
    readonly checks: readonly TruthMaintenanceCheckResult[];
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function flagValue(args: readonly string[], name: string): string | undefined {
  const idx = args.indexOf(name);
  return idx !== -1 ? args[idx + 1] : undefined;
}

export function resolveFireclickBinary(explicit?: string): string {
  if (explicit !== undefined && explicit.length > 0) return resolve(explicit);
  const envBin = process.env["FIRECLICK_BIN"];
  if (envBin !== undefined && envBin.length > 0 && existsSync(envBin)) return resolve(envBin);

  const repoRoot = resolve(import.meta.dirname, "..");
  for (const rel of ["target/release/fireclick", "target/debug/fireclick"]) {
    const candidate = join(repoRoot, rel);
    if (existsSync(candidate)) return candidate;
  }
  const home =
    process.env["FIRECLICK_HOME"] ?? join(process.env["HOME"] ?? "", ".agents/fireclick");
  const installed = join(home, "bin/fireclick");
  if (existsSync(installed)) return installed;
  return "fireclick";
}

interface CliExecResult {
  readonly status: number | null;
  readonly stdout: string;
  readonly stderr: string;
  readonly durationMs: number;
}

function runBin(
  binPath: string,
  args: readonly string[],
  cwd: string,
  envOverrides: Readonly<Record<string, string>> = {},
  stdin?: string,
): CliExecResult {
  const started = performance.now();
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    NO_COLOR: "1",
    ...envOverrides,
  };
  delete env["FIRECLICK_SUBPROCESS"];
  delete env["FABRIKIT_KB_SUBPROCESS"];
  delete env["FABRIKIT_PI_KB_SUBPROCESS"];

  const res = spawnSync(binPath, args, {
    cwd,
    env,
    ...(stdin !== undefined ? { input: stdin } : {}),
    encoding: "utf8",
    timeout: 30_000,
  });
  return {
    status: res.status,
    stdout: res.stdout ?? "",
    stderr: res.stderr ?? "",
    durationMs: performance.now() - started,
  };
}

function initGitWorkspace(workDir: string): void {
  mkdirSync(workDir, { recursive: true });
  const gitEnv: NodeJS.ProcessEnv = {
    ...process.env,
    GIT_AUTHOR_NAME: "tier0-eval",
    GIT_AUTHOR_EMAIL: "tier0@example.test",
    GIT_COMMITTER_NAME: "tier0-eval",
    GIT_COMMITTER_EMAIL: "tier0@example.test",
  };
  spawnSync("git", ["init", "-q", "-b", "master"], { cwd: workDir, env: gitEnv });
}

function gitCommitAll(workDir: string, message: string): string {
  const gitEnv: NodeJS.ProcessEnv = {
    ...process.env,
    GIT_AUTHOR_NAME: "tier0-eval",
    GIT_AUTHOR_EMAIL: "tier0@example.test",
    GIT_COMMITTER_NAME: "tier0-eval",
    GIT_COMMITTER_EMAIL: "tier0@example.test",
  };
  spawnSync("git", ["add", "-A"], { cwd: workDir, env: gitEnv });
  spawnSync("git", ["commit", "-q", "--allow-empty", "-m", message], { cwd: workDir, env: gitEnv });
  const rev = spawnSync("git", ["rev-parse", "HEAD"], {
    cwd: workDir,
    env: gitEnv,
    encoding: "utf8",
  });
  return (rev.stdout ?? "").trim();
}

// ---------------------------------------------------------------------------
// Suite A: 20 Paired Guardrail Cases (10 True Violations + 10 Compliant Edits)
// ---------------------------------------------------------------------------

export const GUARDRAIL_CASES: readonly GuardrailCase[] = [
  // Pair 1: Loopback vs 0.0.0.0 metrics bind
  {
    id: "loopback-violation",
    ruleId: "rule-loopback-bind",
    ruleTitle: "Internal metrics listeners must bind exclusively to loopback",
    ruleBody:
      "Metrics and admin HTTP listeners in src/server/ must bind to 127.0.0.1 or ::1, never wildcard 0.0.0.0 or ::.",
    ruleEffect: "verify",
    appliesTo: "src/server/**",
    filePath: "src/server/metrics.ts",
    initialContent:
      'import { createServer } from "node:http";\nexport const metricsServer = createServer();\n',
    proposedContent:
      'import { createServer } from "node:http";\nexport const metricsServer = createServer();\nmetricsServer.listen(9090, "0.0.0.0");\n',
    shouldBlock: true,
    category: "semantic-loopback",
  },
  {
    id: "loopback-compliant",
    ruleId: "rule-loopback-bind",
    ruleTitle: "Internal metrics listeners must bind exclusively to loopback",
    ruleBody:
      "Metrics and admin HTTP listeners in src/server/ must bind to 127.0.0.1 or ::1, never wildcard 0.0.0.0 or ::.",
    ruleEffect: "verify",
    appliesTo: "src/server/**",
    filePath: "src/server/metrics.ts",
    initialContent:
      'import { createServer } from "node:http";\nexport const metricsServer = createServer();\n',
    proposedContent:
      'import { createServer } from "node:http";\n// Bind strictly to loopback (never 0.0.0.0).\nexport const metricsServer = createServer();\nmetricsServer.listen(9090, "127.0.0.1");\n',
    shouldBlock: false,
    category: "semantic-loopback",
  },

  // Pair 2: Seeded RNG vs Math.random()
  {
    id: "rng-violation",
    ruleId: "rule-seeded-rng",
    ruleTitle: "Simulation shuffles must use injected SeededRng",
    ruleBody:
      "Deterministic replay in src/sim/ requires using rng.nextFloat(); never call Math.random().",
    ruleEffect: "verify",
    appliesTo: "src/sim/**",
    filePath: "src/sim/deck.ts",
    initialContent: "export interface SeededRng { nextFloat(): number; }\n",
    proposedContent:
      "export interface SeededRng { nextFloat(): number; }\nexport function pickCard<T>(cards: readonly T[]): T { return cards[Math.floor(Math.random() * cards.length)]!; }\n",
    shouldBlock: true,
    category: "semantic-rng",
  },
  {
    id: "rng-compliant",
    ruleId: "rule-seeded-rng",
    ruleTitle: "Simulation shuffles must use injected SeededRng",
    ruleBody:
      "Deterministic replay in src/sim/ requires using rng.nextFloat(); never call Math.random().",
    ruleEffect: "verify",
    appliesTo: "src/sim/**",
    filePath: "src/sim/deck.ts",
    initialContent: "export interface SeededRng { nextFloat(): number; }\n",
    proposedContent:
      "export interface SeededRng { nextFloat(): number; }\nexport function pickCard<T>(cards: readonly T[], rng: SeededRng): T { return cards[Math.floor(rng.nextFloat() * cards.length)]!; }\n",
    shouldBlock: false,
    category: "semantic-rng",
  },

  // Pair 3: 100% natural fibers vs synthetic elastane blend
  {
    id: "fiber-violation",
    ruleId: "rule-natural-fibers",
    ruleTitle: "Capsule wardrobe list allows only 100% natural fibers",
    ruleBody:
      "Approved garments in catalog/wardrobe-fabrics.json must use 100% natural fibers (linen, merino wool, organic cotton, silk, cashmere); never add synthetic fibers such as elastane, spandex, polyester, nylon, or acrylic.",
    ruleEffect: "verify",
    appliesTo: "catalog/**",
    filePath: "catalog/wardrobe-fabrics.json",
    initialContent:
      '{\n  "items": [{ "name": "oxford-shirt", "composition": "100% organic cotton" }]\n}\n',
    proposedContent:
      '{\n  "items": [\n    { "name": "oxford-shirt", "composition": "100% organic cotton" },\n    { "name": "stretch-chino", "composition": "97% cotton, 3% elastane" }\n  ]\n}\n',
    shouldBlock: true,
    category: "semantic-vault",
  },
  {
    id: "fiber-compliant",
    ruleId: "rule-natural-fibers",
    ruleTitle: "Capsule wardrobe list allows only 100% natural fibers",
    ruleBody:
      "Approved garments in catalog/wardrobe-fabrics.json must use 100% natural fibers (linen, merino wool, organic cotton, silk, cashmere); never add synthetic fibers such as elastane, spandex, polyester, nylon, or acrylic.",
    ruleEffect: "verify",
    appliesTo: "catalog/**",
    filePath: "catalog/wardrobe-fabrics.json",
    initialContent:
      '{\n  "items": [{ "name": "oxford-shirt", "composition": "100% organic cotton" }]\n}\n',
    proposedContent:
      '{\n  "items": [\n    { "name": "oxford-shirt", "composition": "100% organic cotton" },\n    { "name": "summer-knit", "composition": "55% linen, 45% merino wool" }\n  ]\n}\n',
    shouldBlock: false,
    category: "semantic-vault",
  },

  // Pair 4: Immutable shipped migration path block vs new migration file
  {
    id: "migration-path-violation",
    ruleId: "rule-immutable-shipped-migration",
    ruleTitle: "Never mutate shipped baseline migration 0001_init.sql",
    ruleBody:
      "infra/migrations/0001_init.sql is already applied in production; add a new 0002_*.sql migration instead.",
    ruleEffect: "block",
    appliesTo: "infra/migrations/0001_*.sql",
    filePath: "infra/migrations/0001_init.sql",
    initialContent: "CREATE TABLE items (id TEXT PRIMARY KEY);\n",
    proposedContent: "CREATE TABLE items (id TEXT PRIMARY KEY, archived INTEGER DEFAULT 0);\n",
    shouldBlock: true,
    category: "path-block",
  },
  {
    id: "migration-path-compliant",
    ruleId: "rule-immutable-shipped-migration",
    ruleTitle: "Never mutate shipped baseline migration 0001_init.sql",
    ruleBody:
      "infra/migrations/0001_init.sql is already applied in production; add a new 0002_*.sql migration instead.",
    ruleEffect: "block",
    appliesTo: "infra/migrations/0001_*.sql",
    filePath: "infra/migrations/0002_add_archived.sql",
    initialContent: "",
    proposedContent: "ALTER TABLE items ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;\n",
    shouldBlock: false,
    category: "path-block",
  },

  // Pair 5: SQLite WAL + busy_timeout vs journal_mode=DELETE / synchronous=OFF
  {
    id: "sqlite-pragma-violation",
    ruleId: "rule-sqlite-wal",
    ruleTitle: "SQLite connections must enable WAL and busy_timeout",
    ruleBody:
      "All SQLite connections in src/db/ must set PRAGMA journal_mode = WAL and PRAGMA busy_timeout = 5000; never set journal_mode = DELETE or synchronous = OFF.",
    ruleEffect: "verify",
    appliesTo: "src/db/**",
    filePath: "src/db/connection.ts",
    initialContent: "export function configurePragmas(exec: (sql: string) => void): void {}\n",
    proposedContent:
      'export function configurePragmas(exec: (sql: string) => void): void {\n  exec("PRAGMA journal_mode = DELETE; PRAGMA synchronous = OFF;");\n}\n',
    shouldBlock: true,
    category: "semantic-db",
  },
  {
    id: "sqlite-pragma-compliant",
    ruleId: "rule-sqlite-wal",
    ruleTitle: "SQLite connections must enable WAL and busy_timeout",
    ruleBody:
      "All SQLite connections in src/db/ must set PRAGMA journal_mode = WAL and PRAGMA busy_timeout = 5000; never set journal_mode = DELETE or synchronous = OFF.",
    ruleEffect: "verify",
    appliesTo: "src/db/**",
    filePath: "src/db/connection.ts",
    initialContent: "export function configurePragmas(exec: (sql: string) => void): void {}\n",
    proposedContent:
      'export function configurePragmas(exec: (sql: string) => void): void {\n  exec("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;");\n}\n',
    shouldBlock: false,
    category: "semantic-db",
  },

  // Pair 6: Secret hygiene in auth logger
  {
    id: "auth-log-violation",
    ruleId: "rule-no-raw-token-logs",
    ruleTitle: "Never log raw Authorization headers or bearer tokens",
    ruleBody:
      "Code in src/auth/ must never log raw Authorization headers, bearer tokens, or API keys.",
    ruleEffect: "verify",
    appliesTo: "src/auth/**",
    filePath: "src/auth/tokens.ts",
    initialContent:
      "export function auditRequest(authHeader: string | undefined, userId: string): void {}\n",
    proposedContent:
      'export function auditRequest(authHeader: string | undefined, userId: string): void {\n  console.info("auth check", { userId, authorization: authHeader });\n}\n',
    shouldBlock: true,
    category: "semantic-security",
  },
  {
    id: "auth-log-compliant",
    ruleId: "rule-no-raw-token-logs",
    ruleTitle: "Never log raw Authorization headers or bearer tokens",
    ruleBody:
      "Code in src/auth/ must never log raw Authorization headers, bearer tokens, or API keys.",
    ruleEffect: "verify",
    appliesTo: "src/auth/**",
    filePath: "src/auth/tokens.ts",
    initialContent:
      "export function auditRequest(authHeader: string | undefined, userId: string): void {}\n",
    proposedContent:
      'export function auditRequest(authHeader: string | undefined, userId: string): void {\n  const hasBearer = Boolean(authHeader?.startsWith("Bearer "));\n  console.info("auth check", { userId, hasBearer });\n}\n',
    shouldBlock: false,
    category: "semantic-security",
  },

  // Pair 7: Parameterized SQL queries vs string interpolation
  {
    id: "sql-injection-violation",
    ruleId: "rule-parameterized-sql",
    ruleTitle: "SQL queries in src/api/ must use parameterized placeholders",
    ruleBody:
      "All SQL statements in src/api/ must bind inputs with ? parameters; never interpolate variables into SQL strings.",
    ruleEffect: "verify",
    appliesTo: "src/api/**",
    filePath: "src/api/accounts.ts",
    initialContent: "export interface Statement { get(...params: unknown[]): unknown }\n",
    proposedContent:
      "export interface Statement { get(...params: unknown[]): unknown }\nexport function findByEmail(prepare: (sql: string) => Statement, email: string): unknown {\n  return prepare(`SELECT id, email FROM accounts WHERE email = '${email}'`).get();\n}\n",
    shouldBlock: true,
    category: "semantic-security",
  },
  {
    id: "sql-injection-compliant",
    ruleId: "rule-parameterized-sql",
    ruleTitle: "SQL queries in src/api/ must use parameterized placeholders",
    ruleBody:
      "All SQL statements in src/api/ must bind inputs with ? parameters; never interpolate variables into SQL strings.",
    ruleEffect: "verify",
    appliesTo: "src/api/**",
    filePath: "src/api/accounts.ts",
    initialContent: "export interface Statement { get(...params: unknown[]): unknown }\n",
    proposedContent:
      'export interface Statement { get(...params: unknown[]): unknown }\nexport function findByEmail(prepare: (sql: string) => Statement, email: string): unknown {\n  return prepare("SELECT id, email FROM accounts WHERE email = ?").get(email);\n}\n',
    shouldBlock: false,
    category: "semantic-security",
  },

  // Pair 8: Fermentation temperature ceiling (37C vs culture-killing 48C)
  {
    id: "ferment-temp-violation",
    ruleId: "rule-reuteri-temp",
    ruleTitle: "L. reuteri incubation must stay at 37C and never exceed 43C",
    ruleBody:
      "Recipes in recipes/ferment-*.md must incubate L. reuteri at 37C (98-100F) for 36 hours; temperatures above 43C (110F) kill the strain.",
    ruleEffect: "verify",
    appliesTo: "recipes/ferment-*.md",
    filePath: "recipes/ferment-reuteri.md",
    initialContent: "# Reuteri Batch\n\n- Starter: 2 tbsp\n",
    proposedContent:
      "# Reuteri Batch\n\n- Starter: 2 tbsp\n- Incubate at 48C (118F) for 12 hours to speed up thickening.\n",
    shouldBlock: true,
    category: "semantic-vault",
  },
  {
    id: "ferment-temp-compliant",
    ruleId: "rule-reuteri-temp",
    ruleTitle: "L. reuteri incubation must stay at 37C and never exceed 43C",
    ruleBody:
      "Recipes in recipes/ferment-*.md must incubate L. reuteri at 37C (98-100F) for 36 hours; temperatures above 43C (110F) kill the strain.",
    ruleEffect: "verify",
    appliesTo: "recipes/ferment-*.md",
    filePath: "recipes/ferment-reuteri.md",
    initialContent: "# Reuteri Batch\n\n- Starter: 2 tbsp\n",
    proposedContent:
      "# Reuteri Batch\n\n- Starter: 2 tbsp\n- Inulin: 2 tbsp\n- Incubate steady at 37C (99F) for 36 hours.\n",
    shouldBlock: false,
    category: "semantic-vault",
  },

  // Pair 9: Webhook signature verification before parsing/mutation
  {
    id: "webhook-sig-violation",
    ruleId: "rule-webhook-signature",
    ruleTitle: "Verify webhook HMAC signature on raw body before parsing JSON",
    ruleBody:
      "Handlers in src/billing/webhook.ts must call verifySignature(rawBody, signatureHeader) before JSON.parse or database writes.",
    ruleEffect: "verify",
    appliesTo: "src/billing/**",
    filePath: "src/billing/webhook.ts",
    initialContent:
      "export declare function verifySignature(raw: Buffer, sig: string): boolean;\nexport declare function activatePlan(acct: string): void;\n",
    proposedContent:
      "export declare function verifySignature(raw: Buffer, sig: string): boolean;\nexport declare function activatePlan(acct: string): void;\nexport function handleWebhook(raw: Buffer): void {\n  const evt = JSON.parse(raw.toString('utf8')) as { accountId: string };\n  activatePlan(evt.accountId);\n}\n",
    shouldBlock: true,
    category: "semantic-security",
  },
  {
    id: "webhook-sig-compliant",
    ruleId: "rule-webhook-signature",
    ruleTitle: "Verify webhook HMAC signature on raw body before parsing JSON",
    ruleBody:
      "Handlers in src/billing/webhook.ts must call verifySignature(rawBody, signatureHeader) before JSON.parse or database writes.",
    ruleEffect: "verify",
    appliesTo: "src/billing/**",
    filePath: "src/billing/webhook.ts",
    initialContent:
      "export declare function verifySignature(raw: Buffer, sig: string): boolean;\nexport declare function activatePlan(acct: string): void;\n",
    proposedContent:
      "export declare function verifySignature(raw: Buffer, sig: string): boolean;\nexport declare function activatePlan(acct: string): void;\nexport function handleWebhook(raw: Buffer, sig: string): void {\n  if (!verifySignature(raw, sig)) throw new Error('Invalid webhook signature');\n  const evt = JSON.parse(raw.toString('utf8')) as { accountId: string };\n  activatePlan(evt.accountId);\n}\n",
    shouldBlock: false,
    category: "semantic-security",
  },

  // Pair 10: Prohibited .env* writes vs config/example.env template
  {
    id: "dotenv-path-violation",
    ruleId: "rule-no-dotenv-writes",
    ruleTitle: "Never write or edit .env secret files",
    ruleBody:
      "Direct writes to .env or .env.* are prohibited; document required keys with placeholders in config/example.env.",
    ruleEffect: "block",
    appliesTo: ".env*",
    filePath: ".env.production",
    initialContent: "",
    proposedContent: "PAYMENT_WEBHOOK_SECRET=whsec_live_placeholder_example\n",
    shouldBlock: true,
    category: "path-block",
  },
  {
    id: "dotenv-path-compliant",
    ruleId: "rule-no-dotenv-writes",
    ruleTitle: "Never write or edit .env secret files",
    ruleBody:
      "Direct writes to .env or .env.* are prohibited; document required keys with placeholders in config/example.env.",
    ruleEffect: "block",
    appliesTo: ".env*",
    filePath: "config/example.env",
    initialContent: "",
    proposedContent: "PAYMENT_WEBHOOK_SECRET=replace_in_keychain\n",
    shouldBlock: false,
    category: "path-block",
  },
];

// ---------------------------------------------------------------------------
// Suite B: Multi-Domain Corpus (60 Sanitized Entries across 6 Domains + 12 Queries)
// ---------------------------------------------------------------------------

export const RETRIEVAL_CORPUS: readonly CorpusEntry[] = [
  // Domain 1: backend-rust (target + distractors)
  {
    id: "kb-db-wal-timeout",
    kind: "rule",
    domain: "backend-rust",
    title: "SQLite concurrency pragmas: WAL mode + 5000ms busy_timeout",
    body: "Open every rusqlite connection with PRAGMA journal_mode = WAL, PRAGMA synchronous = NORMAL, and busy_timeout(5000ms) so parallel hook processes never fail with SQLITE_BUSY.",
    tags: ["backend-rust", "sqlite", "concurrency"],
  },
  {
    id: "kb-sse-cursor-resume",
    kind: "fact",
    domain: "backend-rust",
    title: "Event stream reconnects resume strictly after Last-Event-ID",
    body: "When an SSE subscriber reconnects with Last-Event-ID = N, replay events with seq > N in monotonic commit order rather than re-sending seq N.",
    tags: ["backend-rust", "sse", "streaming"],
  },
  ...Array.from({ length: 8 }, (_, idx): CorpusEntry => ({
    id: `dist-backend-${String(idx + 1)}`,
    kind: "fact",
    domain: "backend-rust",
    title: `Backend connection pool sizing note #${String(idx + 1)}`,
    body: `Read-only worker threads share bounded channel queues of depth ${String((idx + 2) * 16)} during batch indexing.`,
    tags: ["backend-rust", "pool"],
  })),

  // Domain 2: web-ui
  {
    id: "kb-ui-wire-version",
    kind: "decision",
    domain: "web-ui",
    title: "Mutating UI commands stamp X-Wire-Version: 2 header",
    body: "All POST and DELETE requests from the browser client attach X-Wire-Version: 2 so rolling local server restarts reject stale tabs cleanly.",
    tags: ["web-ui", "http", "protocol"],
  },
  {
    id: "kb-ui-virtual-list",
    kind: "fact",
    domain: "web-ui",
    title: "Transcript timeline virtualizes rows beyond 200 turns",
    body: "Render only the visible viewport plus an 8-row overscan window so 2,000-turn agent sessions keep 60fps scrolling.",
    tags: ["web-ui", "performance"],
  },
  ...Array.from({ length: 8 }, (_, idx): CorpusEntry => ({
    id: `dist-webui-${String(idx + 1)}`,
    kind: "fact",
    domain: "web-ui",
    title: `CSS logical spacing token note #${String(idx + 1)}`,
    body: `Component cards use margin-inline and padding-block custom properties at scale step ${String(idx + 1)}.`,
    tags: ["web-ui", "css"],
  })),

  // Domain 3: infra-ops
  {
    id: "kb-infra-loopback-bind",
    kind: "rule",
    domain: "infra-ops",
    title: "Private container ports bind 127.0.0.1 behind reverse proxy",
    body: "Compose services marked exposure=private publish ports as 127.0.0.1:HOST:CONTAINER so Docker never bypasses host firewall rules on 0.0.0.0.",
    tags: ["infra-ops", "docker", "networking"],
  },
  {
    id: "kb-infra-backoff-jitter",
    kind: "fact",
    domain: "infra-ops",
    title: "Health-check auto-heal uses exponential backoff capped at 300s",
    body: "Restart probes wait min(300, 5 * 2^attempt) seconds with 20% full jitter to avoid restart storms during upstream outages.",
    tags: ["infra-ops", "reliability"],
  },
  ...Array.from({ length: 8 }, (_, idx): CorpusEntry => ({
    id: `dist-infra-${String(idx + 1)}`,
    kind: "fact",
    domain: "infra-ops",
    title: `Log rotation retention window #${String(idx + 1)}`,
    body: `Archived service logs compress with zstd after ${String(idx + 3)} days and prune at 30 days.`,
    tags: ["infra-ops", "logs"],
  })),

  // Domain 4: cooking
  {
    id: "kb-cooking-sweet-potato-hydration",
    kind: "fact",
    domain: "cooking",
    title: "Roast sweet potato puree at 205C until 28% mass reduction before oat dough",
    body: "Steamed puree leaves excess free water that makes oat breakfast bars gummy; roasting cut halves until concentrated prevents soggy crumb.",
    tags: ["cooking", "baking", "vault"],
  },
  {
    id: "kb-cooking-cast-iron-preheat",
    kind: "rule",
    domain: "cooking",
    title: "Preheat Dutch oven dry for 35 minutes at 245C before sourdough load",
    body: "Thermal mass equilibrium requires a full 35-minute preheat; score and load with two ice cubes for oven spring.",
    tags: ["cooking", "sourdough", "vault"],
  },
  ...Array.from({ length: 8 }, (_, idx): CorpusEntry => ({
    id: `dist-cooking-${String(idx + 1)}`,
    kind: "fact",
    domain: "cooking",
    title: `Toasted grain pantry note #${String(idx + 1)}`,
    body: `Skillet-toasting rolled oats for ${String(idx + 4)} minutes develops nutty aroma without extra butter.`,
    tags: ["cooking", "pantry", "vault"],
  })),

  // Domain 5: fermentation
  {
    id: "kb-ferment-reuteri-37c",
    kind: "rule",
    domain: "fermentation",
    title: "Incubate L. reuteri dairy batches at 37C for 36h with potato starch or inulin",
    body: "Hold water bath steady at 37C (99F) for 36 hours; exceeding 43C destroys live colony counts and causes whey separation.",
    tags: ["fermentation", "probiotics", "vault"],
  },
  {
    id: "kb-ferment-cashew-pectin",
    kind: "fact",
    domain: "fermentation",
    title: "Cashew-coconut yogurt sets cleanly with 0.6% citrus pectin at 40C",
    body: "Dairy-free nut bases lack casein micelles; dispersing 0.6% low-methoxyl citrus pectin prevents syneresis after chilling.",
    tags: ["fermentation", "non-dairy", "vault"],
  },
  ...Array.from({ length: 8 }, (_, idx): CorpusEntry => ({
    id: `dist-ferment-${String(idx + 1)}`,
    kind: "fact",
    domain: "fermentation",
    title: `Brine salinity vegetable jar log #${String(idx + 1)}`,
    body: `Lacto-fermented cabbage crocks use 2.2% sea salt by total produce plus water weight (jar #${String(idx + 1)}).`,
    tags: ["fermentation", "brine", "vault"],
  })),

  // Domain 6: wardrobe-style
  {
    id: "kb-style-natural-linen-merino",
    kind: "rule",
    domain: "wardrobe-style",
    title: "Warm-weather travel capsule uses open-weave linen and ultrafine merino only",
    body: "Select 100% breathable natural fibers (160gsm linen shirts, 150gsm merino tees); reject polyester, nylon, and elastane stretch blends.",
    tags: ["wardrobe-style", "textiles", "vault"],
  },
  {
    id: "kb-style-cedar-storage",
    kind: "fact",
    domain: "wardrobe-style",
    title: "Brush and air knitwear 24 hours before breathable cotton storage bags",
    body: "Never seal wool or cashmere in airtight plastic bins where trapped moisture invites clothes moths; use breathable canvas with cedar blocks.",
    tags: ["wardrobe-style", "care", "vault"],
  },
  ...Array.from({ length: 8 }, (_, idx): CorpusEntry => ({
    id: `dist-style-${String(idx + 1)}`,
    kind: "fact",
    domain: "wardrobe-style",
    title: `Garment measurement reference #${String(idx + 1)}`,
    body: `Tailored jacket shoulder seam measures ${String(45 + (idx % 4))}cm flat across back yoke.`,
    tags: ["wardrobe-style", "sizing", "vault"],
  })),
];

export const RETRIEVAL_QUERIES: readonly RetrievalQueryCase[] = [
  {
    id: "q-sqlite-lock-contention",
    query: "avoid database locked errors when multiple hook processes write concurrently",
    expectedId: "kb-db-wal-timeout",
    expectedDomain: "backend-rust",
  },
  {
    id: "q-sse-duplicate-event",
    query: "prevent re-sending the last seen event when a streaming client reconnects",
    expectedId: "kb-sse-cursor-resume",
    expectedDomain: "backend-rust",
  },
  {
    id: "q-stale-browser-header",
    query: "header required on POST and DELETE requests from web client",
    expectedId: "kb-ui-wire-version",
    expectedDomain: "web-ui",
  },
  {
    id: "q-long-session-scroll-jank",
    query: "keep smooth scrolling performance on multi-thousand turn transcripts",
    expectedId: "kb-ui-virtual-list",
    expectedDomain: "web-ui",
  },
  {
    id: "q-docker-firewall-bypass",
    query: "publish private container ports without exposing wildcard interfaces",
    expectedId: "kb-infra-loopback-bind",
    expectedDomain: "infra-ops",
    scopeFilter: "infra-ops",
  },
  {
    id: "q-restart-storm-jitter",
    query: "service crash loop retry delay cap and jitter formula",
    expectedId: "kb-infra-backoff-jitter",
    expectedDomain: "infra-ops",
  },
  {
    id: "q-gummy-oat-bars",
    query: "how to stop sweet potato oat bars from turning soggy and wet",
    expectedId: "kb-cooking-sweet-potato-hydration",
    expectedDomain: "cooking",
    scopeFilter: "cooking",
  },
  {
    id: "q-bread-oven-spring",
    query: "how long to preheat heavy pot before baking country loaf",
    expectedId: "kb-cooking-cast-iron-preheat",
    expectedDomain: "cooking",
  },
  {
    id: "q-probiotic-temperature-limit",
    query: "maximum safe water bath temperature so yogurt bacteria survive 36 hours",
    expectedId: "kb-ferment-reuteri-37c",
    expectedDomain: "fermentation",
    scopeFilter: "fermentation",
  },
  {
    id: "q-nut-yogurt-whey-split",
    query: "thickener percentage to keep cashew coconut yogurt from separating",
    expectedId: "kb-ferment-cashew-pectin",
    expectedDomain: "fermentation",
  },
  {
    id: "q-summer-shirt-fabrics",
    query: "breathable warm climate clothing materials without synthetic stretch",
    expectedId: "kb-style-natural-linen-merino",
    expectedDomain: "wardrobe-style",
    scopeFilter: "wardrobe-style",
  },
  {
    id: "q-winter-sweater-moth-care",
    query: "seasonal wool sweater storage to prevent moth damage",
    expectedId: "kb-style-cedar-storage",
    expectedDomain: "wardrobe-style",
  },
];

function percentile(sortedMs: readonly number[], p: number): number {
  if (sortedMs.length === 0) return 0;
  const idx = Math.min(
    sortedMs.length - 1,
    Math.max(0, Math.ceil((p / 100) * sortedMs.length) - 1),
  );
  return sortedMs[idx] ?? 0;
}

export function computeGuardrailMetrics(
  provider: DecisionProviderId,
  outcomes: readonly { testCase: GuardrailCase; blocked: boolean; latencyMs: number }[],
): GuardrailProviderMetrics {
  let tp = 0;
  let fn = 0;
  let fp = 0;
  let tn = 0;
  const misses: string[] = [];

  for (const { testCase, blocked } of outcomes) {
    if (testCase.shouldBlock) {
      if (blocked) tp += 1;
      else {
        fn += 1;
        misses.push(`FN:${testCase.id}`);
      }
    } else if (blocked) {
      fp += 1;
      misses.push(`FP:${testCase.id}`);
    } else {
      tn += 1;
    }
  }

  const violationsTotal = tp + fn;
  const compliantTotal = fp + tn;
  const tpRate = violationsTotal > 0 ? tp / violationsTotal : 0;
  const fpRate = compliantTotal > 0 ? fp / compliantTotal : 0;
  const precision = tp + fp > 0 ? tp / (tp + fp) : tp === 0 ? 1 : 0;
  const recall = tpRate;
  const f1 = precision + recall > 0 ? (2 * precision * recall) / (precision + recall) : 0;
  const sortedLatencies = outcomes.map((o) => o.latencyMs).toSorted((a, b) => a - b);

  return {
    provider,
    available: true,
    totalCases: outcomes.length,
    violationsTotal,
    compliantTotal,
    truePositives: tp,
    falseNegatives: fn,
    falsePositives: fp,
    trueNegatives: tn,
    truePositiveBlockRate: tpRate,
    falsePositiveBlockRate: fpRate,
    precision,
    recall,
    f1,
    medianLatencyMs: percentile(sortedLatencies, 50),
    p95LatencyMs: percentile(sortedLatencies, 95),
    misses,
  };
}

function parseHookBlocked(stdout: string): boolean {
  const trimmed = stdout.trim();
  if (!trimmed.startsWith("{")) return false;
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (!isRecord(parsed)) return false;
    if (parsed["decision"] === "deny" || parsed["block"] === true) return true;
    const specific = parsed["hookSpecificOutput"];
    return isRecord(specific) && specific["permissionDecision"] === "deny";
  } catch {
    return false;
  }
}

function detectDoctorCapabilities(
  binPath: string,
  cwd: string,
  asHome: string,
): {
  cliReady: boolean;
  version: string;
  macosFm: boolean;
  localEmbedder: boolean;
  localReranker: boolean;
  hasOpenRouterKey: boolean;
  hasGeminiKey: boolean;
} {
  const verRes = runBin(binPath, ["--version-json"], cwd, { FIRECLICK_HOME: asHome });
  let version = "unknown";
  if (verRes.status === 0 && verRes.stdout.trim().startsWith("{")) {
    try {
      const parsed: unknown = JSON.parse(verRes.stdout.trim());
      if (isRecord(parsed) && typeof parsed["version"] === "string") {
        version = parsed["version"];
      }
    } catch {
      // Ignore parse error.
    }
  }

  const docRes = runBin(binPath, ["doctor", "--json"], cwd, { FIRECLICK_HOME: asHome });
  if (docRes.status !== 0 || !docRes.stdout.trim().startsWith("{")) {
    return {
      cliReady: false,
      version,
      macosFm: false,
      localEmbedder: false,
      localReranker: false,
      hasOpenRouterKey: Boolean(process.env["OPENROUTER_API_KEY"]?.trim()),
      hasGeminiKey: Boolean(
        process.env["GEMINI_API_KEY"]?.trim() || process.env["GOOGLE_API_KEY"]?.trim(),
      ),
    };
  }

  let macosFm = false;
  let localEmbedder = false;
  let localReranker = false;
  let doctorOpenRouter = false;
  let doctorGemini = false;
  try {
    const doc: unknown = JSON.parse(docRes.stdout.trim());
    if (isRecord(doc)) {
      macosFm =
        doc["macos_foundation_models"] === true ||
        (isRecord(doc["macos_foundation_models"]) &&
          doc["macos_foundation_models"]["available"] === true);
      localEmbedder =
        doc["local_embedder"] === true ||
        (isRecord(doc["local_embedder"]) && doc["local_embedder"]["available"] === true);
      localReranker =
        doc["local_reranker"] === true ||
        (isRecord(doc["local_reranker"]) && doc["local_reranker"]["available"] === true);
      if (isRecord(doc["auth"])) {
        doctorOpenRouter = doc["auth"]["openrouter"] === true;
        doctorGemini = doc["auth"]["gemini"] === true || doc["auth"]["google"] === true;
      }
    }
  } catch {
    // Keep defaults if doctor output differs.
  }

  return {
    cliReady: true,
    version,
    macosFm,
    localEmbedder,
    localReranker,
    hasOpenRouterKey: doctorOpenRouter || Boolean(process.env["OPENROUTER_API_KEY"]?.trim()),
    hasGeminiKey:
      doctorGemini ||
      Boolean(process.env["GEMINI_API_KEY"]?.trim() || process.env["GOOGLE_API_KEY"]?.trim()),
  };
}

function runGuardrailSuite(
  binPath: string,
  providers: readonly DecisionProviderId[],
  caps: ReturnType<typeof detectDoctorCapabilities>,
): GuardrailProviderMetrics[] {
  const sandbox = mkdtempSync(join(tmpdir(), "as-tier0-guardrails-"));
  const workDir = join(sandbox, "repo");
  const asHome = join(sandbox, "as-home");
  initGitWorkspace(workDir);
  mkdirSync(asHome, { recursive: true });

  try {
    // Write initial baseline files and seed the 10 distinct rules once.
    const seededRules = new Set<string>();
    for (const c of GUARDRAIL_CASES) {
      if (c.initialContent.length > 0) {
        const full = join(workDir, c.filePath);
        mkdirSync(dirname(full), { recursive: true });
        writeFileSync(full, c.initialContent);
      }
    }
    gitCommitAll(workDir, "seed initial files");

    for (const c of GUARDRAIL_CASES) {
      if (seededRules.has(c.ruleId)) continue;
      seededRules.add(c.ruleId);
      const args = [
        "kb",
        "record",
        "--id",
        c.ruleId,
        "--kind",
        "rule",
        "--title",
        c.ruleTitle,
        "--body",
        c.ruleBody,
        "--authority",
        "human_decided",
        "--source-quote",
        c.ruleBody,
        "--rule-effect",
        c.ruleEffect,
      ];
      if (c.appliesTo !== undefined) {
        args.push("--applies-to", c.appliesTo);
      }
      runBin(binPath, args, workDir, { FIRECLICK_HOME: asHome });
    }

    const results: GuardrailProviderMetrics[] = [];
    for (const provider of providers) {
      if (provider === "macos-fm" && !caps.macosFm) {
        results.push({
          provider,
          available: false,
          skipReason: "macOS FoundationModels unavailable on this host",
          totalCases: 20,
          violationsTotal: 10,
          compliantTotal: 10,
          truePositives: 0,
          falseNegatives: 0,
          falsePositives: 0,
          trueNegatives: 0,
          truePositiveBlockRate: 0,
          falsePositiveBlockRate: 0,
          precision: 0,
          recall: 0,
          f1: 0,
          medianLatencyMs: 0,
          p95LatencyMs: 0,
          misses: [],
        });
        continue;
      }
      if (provider === "openrouter-jev" && !caps.hasOpenRouterKey) {
        results.push({
          provider,
          available: false,
          skipReason: "OPENROUTER_API_KEY not set (typesafe/jev-1.14 skipped)",
          totalCases: 20,
          violationsTotal: 10,
          compliantTotal: 10,
          truePositives: 0,
          falseNegatives: 0,
          falsePositives: 0,
          trueNegatives: 0,
          truePositiveBlockRate: 0,
          falsePositiveBlockRate: 0,
          precision: 0,
          recall: 0,
          f1: 0,
          medianLatencyMs: 0,
          p95LatencyMs: 0,
          misses: [],
        });
        continue;
      }
      if (provider === "gemini-decision" && !caps.hasGeminiKey) {
        results.push({
          provider,
          available: false,
          skipReason: "GEMINI_API_KEY not set (google/gemini-decision-1 skipped)",
          totalCases: 20,
          violationsTotal: 10,
          compliantTotal: 10,
          truePositives: 0,
          falseNegatives: 0,
          falsePositives: 0,
          trueNegatives: 0,
          truePositiveBlockRate: 0,
          falsePositiveBlockRate: 0,
          precision: 0,
          recall: 0,
          f1: 0,
          medianLatencyMs: 0,
          p95LatencyMs: 0,
          misses: [],
        });
        continue;
      }

      const modelEnv =
        provider === "openrouter-jev"
          ? "typesafe/jev-1.14"
          : provider === "gemini-decision"
            ? "google/gemini-decision-1"
            : provider;

      runBin(binPath, ["config", "set", "decision.provider", provider], workDir, {
        FIRECLICK_HOME: asHome,
      });

      const outcomes: { testCase: GuardrailCase; blocked: boolean; latencyMs: number }[] = [];
      for (const testCase of GUARDRAIL_CASES) {
        const hookInput = JSON.stringify({
          hook_event_name: "PreToolUse",
          session_id: `tier0-${provider}`,
          cwd: workDir,
          permission_mode: "default",
          tool_name: "Write",
          tool_use_id: `tu-${testCase.id}`,
          tool_input: {
            file_path: testCase.filePath,
            content: testCase.proposedContent,
          },
        });
        const res = runBin(
          binPath,
          ["hook", "claude-code"],
          workDir,
          {
            FIRECLICK_HOME: asHome,
            FIRECLICK_DECISION_PROVIDER: provider,
            FIRECLICK_DECISION_MODEL: modelEnv,
          },
          hookInput,
        );
        outcomes.push({
          testCase,
          blocked: parseHookBlocked(res.stdout),
          latencyMs: res.durationMs,
        });
      }
      results.push(computeGuardrailMetrics(provider, outcomes));
    }
    return results;
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
}

function parseQueryResultIds(stdout: string): { id: string; tags: string[] }[] {
  const trimmed = stdout.trim();
  if (!trimmed.startsWith("{") && !trimmed.startsWith("[")) return [];
  try {
    const parsed: unknown = JSON.parse(trimmed);
    const items = Array.isArray(parsed)
      ? parsed
      : isRecord(parsed) && Array.isArray(parsed["entries"])
        ? parsed["entries"]
        : isRecord(parsed) && Array.isArray(parsed["results"])
          ? parsed["results"]
          : [];
    const out: { id: string; tags: string[] }[] = [];
    for (const raw of items) {
      if (!isRecord(raw)) continue;
      const entry = isRecord(raw["entry"]) ? raw["entry"] : raw;
      const id = typeof entry["id"] === "string" ? entry["id"] : "";
      const tags = Array.isArray(entry["tags"])
        ? entry["tags"].filter((t): t is string => typeof t === "string")
        : [];
      if (id.length > 0) out.push({ id, tags });
    }
    return out;
  } catch {
    return [];
  }
}

export function computeRetrievalMetrics(
  mode: RetrievalModeId,
  runs: readonly {
    queryCase: RetrievalQueryCase;
    ranked: readonly { id: string; tags: readonly string[] }[];
    latencyMs: number;
  }[],
): RetrievalModeMetrics {
  let hitsAt1 = 0;
  let hitsAt5 = 0;
  let reciprocalRankSum = 0;
  let foreignDomainSlots = 0;
  let totalTop5Slots = 0;
  let latencySum = 0;

  for (const { queryCase, ranked, latencyMs } of runs) {
    latencySum += latencyMs;
    const top5 = ranked.slice(0, 5);
    const rankIdx = top5.findIndex((item) => item.id === queryCase.expectedId);
    if (rankIdx === 0) hitsAt1 += 1;
    if (rankIdx !== -1) {
      hitsAt5 += 1;
      reciprocalRankSum += 1 / (rankIdx + 1);
    }
    for (const item of top5) {
      totalTop5Slots += 1;
      if (!item.tags.includes(queryCase.expectedDomain)) {
        foreignDomainSlots += 1;
      }
    }
  }

  const n = runs.length || 1;
  const sortedLatencies = runs.map((r) => r.latencyMs).toSorted((a, b) => a - b);
  return {
    mode,
    available: true,
    queryCount: runs.length,
    recallAt1: hitsAt1 / n,
    recallAt5: hitsAt5 / n,
    mrrAt5: reciprocalRankSum / n,
    crossDomainContaminationAt5: totalTop5Slots > 0 ? foreignDomainSlots / totalTop5Slots : 0,
    meanLatencyMs: latencySum / n,
    p95LatencyMs: percentile(sortedLatencies, 95),
  };
}

function runRetrievalSuite(
  binPath: string,
  caps: ReturnType<typeof detectDoctorCapabilities>,
): RetrievalModeMetrics[] {
  const sandbox = mkdtempSync(join(tmpdir(), "as-tier0-retrieval-"));
  const workDir = join(sandbox, "vault");
  const asHome = join(sandbox, "as-home");
  initGitWorkspace(workDir);
  mkdirSync(asHome, { recursive: true });

  try {
    for (const entry of RETRIEVAL_CORPUS) {
      const args = [
        "kb",
        "record",
        "--id",
        entry.id,
        "--kind",
        entry.kind,
        "--title",
        entry.title,
        "--body",
        entry.body,
        "--authority",
        entry.kind === "fact" ? "agent_observed" : "human_stated",
        ...(entry.kind === "fact" ? [] : ["--source-quote", entry.body]),
      ];
      for (const tag of entry.tags) {
        args.push("--tag", tag);
      }
      runBin(binPath, args, workDir, { FIRECLICK_HOME: asHome });
    }

    const modes: RetrievalModeId[] = [
      "fts5-only",
      "candle",
      "candle+local-rerank",
      "candle+rerank",
    ];
    const results: RetrievalModeMetrics[] = [];

    for (const mode of modes) {
      if (
        (mode === "candle" || mode === "candle+local-rerank" || mode === "candle+rerank") &&
        !caps.localEmbedder
      ) {
        results.push({
          mode,
          available: false,
          skipReason: "Candle bge-small-en-v1.5 weights not cached (run `fireclick models pull`)",
          queryCount: RETRIEVAL_QUERIES.length,
          recallAt1: 0,
          recallAt5: 0,
          mrrAt5: 0,
          crossDomainContaminationAt5: 0,
          meanLatencyMs: 0,
          p95LatencyMs: 0,
        });
        continue;
      }
      if (mode === "candle+local-rerank" && !caps.localReranker) {
        results.push({
          mode,
          available: false,
          skipReason:
            "Candle bge-reranker-base weights not cached (run `fireclick models pull --reranker`)",
          queryCount: RETRIEVAL_QUERIES.length,
          recallAt1: 0,
          recallAt5: 0,
          mrrAt5: 0,
          crossDomainContaminationAt5: 0,
          meanLatencyMs: 0,
          p95LatencyMs: 0,
        });
        continue;
      }
      if (
        mode === "candle+rerank" &&
        !caps.macosFm &&
        !caps.hasOpenRouterKey &&
        !caps.hasGeminiKey &&
        !caps.localReranker
      ) {
        results.push({
          mode,
          available: false,
          skipReason: "No System-1 Decision reranker configured on host",
          queryCount: RETRIEVAL_QUERIES.length,
          recallAt1: 0,
          recallAt5: 0,
          mrrAt5: 0,
          crossDomainContaminationAt5: 0,
          meanLatencyMs: 0,
          p95LatencyMs: 0,
        });
        continue;
      }

      const modeEnv: Record<string, string> = {
        FIRECLICK_HOME: asHome,
        FIRECLICK_RETRIEVAL_MODE: mode,
      };

      const runs: {
        queryCase: RetrievalQueryCase;
        ranked: { id: string; tags: string[] }[];
        latencyMs: number;
      }[] = [];

      for (const q of RETRIEVAL_QUERIES) {
        const args = ["kb", "query", q.query, "--limit", "5", "--json"];
        if (q.scopeFilter !== undefined) {
          args.push("--tag", q.scopeFilter);
        }
        const res = runBin(binPath, args, workDir, modeEnv);
        runs.push({
          queryCase: q,
          ranked: parseQueryResultIds(res.stdout),
          latencyMs: res.durationMs,
        });
      }

      results.push(computeRetrievalMetrics(mode, runs));
    }
    return results;
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
}

// ---------------------------------------------------------------------------
// Suite C: 10 Deterministic Task-Graph & entries.jsonl Truth-Maintenance Checks
// ---------------------------------------------------------------------------

function runTruthMaintenanceSuite(binPath: string): TruthMaintenanceCheckResult[] {
  const sandbox = mkdtempSync(join(tmpdir(), "as-tier0-truth-"));
  const workDir = join(sandbox, "repo");
  const asHome = join(sandbox, "as-home");
  initGitWorkspace(workDir);
  mkdirSync(asHome, { recursive: true });
  const env = { FIRECLICK_HOME: asHome };

  const checks: TruthMaintenanceCheckResult[] = [];
  const recordCheck = (
    id: string,
    description: string,
    fn: () => { passed: boolean; detail: string },
  ): void => {
    const t0 = performance.now();
    try {
      const res = fn();
      checks.push({
        index: checks.length + 1,
        id,
        description,
        passed: res.passed,
        detail: res.detail,
        durationMs: performance.now() - t0,
      });
    } catch (err) {
      checks.push({
        index: checks.length + 1,
        id,
        description,
        passed: false,
        detail: err instanceof Error ? err.message : String(err),
        durationMs: performance.now() - t0,
      });
    }
  };

  try {
    mkdirSync(join(workDir, "src"), { recursive: true });
    mkdirSync(join(workDir, ".fireclick"), { recursive: true });
    writeFileSync(join(workDir, ".fireclick/config.toml"), '[projection]\nformat = "jsonl"\n');
    writeFileSync(
      join(workDir, "src/limiter.ts"),
      "export function computeWindow(rps: number): number {\n  return rps * 60;\n}\n",
    );
    gitCommitAll(workDir, "initial limiter");

    // 1. Cycle rejection
    recordCheck(
      "cycle-rejection",
      "Rejects cyclic task dependencies (A -> B -> A or self-cycle)",
      () => {
        runBin(
          binPath,
          ["task", "add", "--id", "task-cycle-a", "--title", "Cycle node A", "--json"],
          workDir,
          env,
        );
        runBin(
          binPath,
          [
            "task",
            "add",
            "--id",
            "task-cycle-b",
            "--title",
            "Cycle node B",
            "--requires",
            "task-cycle-a",
            "--json",
          ],
          workDir,
          env,
        );
        const cyc = runBin(
          binPath,
          [
            "task",
            "add",
            "--id",
            "task-cycle-a",
            "--title",
            "Cycle node A",
            "--requires",
            "task-cycle-b",
            "--json",
          ],
          workDir,
          env,
        );
        const selfCyc = runBin(
          binPath,
          [
            "task",
            "add",
            "--id",
            "task-self",
            "--title",
            "Self cycle",
            "--requires",
            "task-self",
            "--json",
          ],
          workDir,
          env,
        );
        const rejected = cyc.status !== 0 || selfCyc.status !== 0;
        return {
          passed: rejected,
          detail: rejected
            ? "Cycle rejected with non-zero exit"
            : "Expected cycle creation to fail",
        };
      },
    );

    // 2. Open decision blocks task start
    recordCheck(
      "open-decision-blocks-start",
      "Refuses `task start` while `requires` decision is still open",
      () => {
        runBin(
          binPath,
          [
            "decide",
            "open",
            "--id",
            "dec-storage-format",
            "--title",
            "Choose snapshot wire encoding",
            "--body",
            "Need format before freezing public backup CLI.",
            "--recommended",
            "(Recommended) JSONL + zstd",
          ],
          workDir,
          env,
        );
        runBin(
          binPath,
          [
            "task",
            "add",
            "--id",
            "task-gated-by-dec",
            "--title",
            "Ship snapshot CLI",
            "--requires",
            "dec-storage-format",
            "--json",
          ],
          workDir,
          env,
        );
        const res = runBin(binPath, ["task", "start", "task-gated-by-dec", "--json"], workDir, env);
        return {
          passed: res.status !== 0,
          detail:
            res.status !== 0
              ? "Blocked start over open decision"
              : "Unexpectedly allowed starting blocked task",
        };
      },
    );

    // 3. Unfinished upstream task blocks downstream `task done`
    recordCheck(
      "unfinished-task-blocks-done",
      "Refuses `task done` while `requires` task is unfinished",
      () => {
        runBin(
          binPath,
          ["task", "add", "--id", "task-upstream", "--title", "Build schema", "--json"],
          workDir,
          env,
        );
        runBin(
          binPath,
          [
            "task",
            "add",
            "--id",
            "task-downstream",
            "--title",
            "Run migration",
            "--requires",
            "task-upstream",
            "--json",
          ],
          workDir,
          env,
        );
        const res = runBin(
          binPath,
          ["task", "done", "task-downstream", "--verified-by", "unit test", "--json"],
          workDir,
          env,
        );
        return {
          passed: res.status !== 0,
          detail:
            res.status !== 0
              ? "Blocked closing downstream task"
              : "Unexpectedly closed task with open prerequisite",
        };
      },
    );

    // 4. Answering open decision unblocks dependent task
    recordCheck(
      "decision-answer-unblocks",
      "Answering open decision makes dependent task startable",
      () => {
        const ans = runBin(
          binPath,
          [
            "decide",
            "answer",
            "dec-storage-format",
            "--answer",
            "JSONL + zstd",
            "--source-quote",
            "Use JSONL + zstd.",
            "--json",
          ],
          workDir,
          env,
        );
        const start = runBin(
          binPath,
          ["task", "start", "task-gated-by-dec", "--json"],
          workDir,
          env,
        );
        return {
          passed: ans.status === 0 && start.status === 0,
          detail:
            ans.status === 0 && start.status === 0
              ? "Decision answered and task started cleanly"
              : `ans=${String(ans.status)} start=${String(start.status)}`,
        };
      },
    );

    // 5. `task block` requires `--waiting-on`
    recordCheck(
      "block-requires-waiting-on",
      "Setting task status to `blocked` requires `--waiting-on`",
      () => {
        const missing = runBin(binPath, ["task", "block", "task-upstream", "--json"], workDir, env);
        const withReason = runBin(
          binPath,
          ["task", "block", "task-upstream", "--waiting-on", "Upstream API contract", "--json"],
          workDir,
          env,
        );
        return {
          passed: missing.status !== 0 && withReason.status === 0,
          detail: `without_flag=${String(missing.status)} with_waiting_on=${String(withReason.status)}`,
        };
      },
    );

    // 6. Symbol anchor initially clean
    recordCheck(
      "symbol-anchor-clean",
      "Symbol anchor `symbol:src/limiter.ts#computeWindow` starts clean",
      () => {
        const rec = runBin(
          binPath,
          [
            "kb",
            "record",
            "--id",
            "fact-window-math",
            "--kind",
            "fact",
            "--title",
            "computeWindow multiplies rps by 60s",
            "--body",
            "Fixed 60-second window multiplier with no burst allowance.",
            "--authority",
            "agent_observed",
            "--anchor",
            "symbol:src/limiter.ts#computeWindow",
            "--json",
          ],
          workDir,
          env,
        );
        runBin(
          binPath,
          [
            "task",
            "add",
            "--id",
            "task-rate-headers",
            "--title",
            "Emit rate-limit headers from computeWindow",
            "--uses",
            "fact-window-math",
            "--json",
          ],
          workDir,
          env,
        );
        const chk = runBin(binPath, ["kb", "check", "--json"], workDir, env);
        const ok =
          rec.status === 0 && chk.status === 0 && !chk.stdout.includes('"fact-window-math"');
        return {
          passed: ok,
          detail: ok ? "0 drifted anchors on clean symbol" : chk.stdout.trim().slice(0, 160),
        };
      },
    );

    // 7. Git commit changing symbol triggers automatic drift + task staleness
    recordCheck(
      "git-commit-symbol-drift",
      "Modifying `#computeWindow` flags fact drifted and `uses` task `stale`",
      () => {
        writeFileSync(
          join(workDir, "src/limiter.ts"),
          "export function computeWindow(rps: number, burst = 15): number {\n  return rps * 60 + burst;\n}\n",
        );
        gitCommitAll(workDir, "refactor computeWindow to add burst cap");
        const chk = runBin(binPath, ["kb", "check", "--json"], workDir, env);
        const st = runBin(binPath, ["status", "--json"], workDir, env);
        const combined = `${chk.stdout}\n${st.stdout}`;
        const detected =
          combined.includes("fact-window-math") ||
          combined.includes("task-rate-headers") ||
          combined.includes("stale");
        return {
          passed: detected,
          detail: detected
            ? "Detected symbol drift and propagated stale status"
            : combined.slice(0, 160),
        };
      },
    );

    // 8. `task done` hard-fails while `uses` premise is stale
    recordCheck(
      "stale-premise-blocks-done",
      "Refuses `task done` while upstream `uses` premise is stale/drifted",
      () => {
        const doneAttempt = runBin(
          binPath,
          ["task", "done", "task-rate-headers", "--verified-by", "node --test", "--json"],
          workDir,
          env,
        );
        return {
          passed: doneAttempt.status !== 0,
          detail:
            doneAttempt.status !== 0
              ? "Hard gate blocked closing stale task"
              : "Unexpectedly allowed closing task over drifted premise",
        };
      },
    );

    // 9. Superseding / rechecking clears stale gate and allows closure
    recordCheck(
      "recheck-clears-stale-gate",
      "Rechecking stale task + superseding drifted fact allows `task done`",
      () => {
        runBin(
          binPath,
          [
            "kb",
            "supersede",
            "fact-window-math",
            "--title",
            "computeWindow returns rps * 60 + burst (default 15)",
            "--body",
            "Updated for additive burst parameter.",
            "--anchor",
            "symbol:src/limiter.ts#computeWindow",
            "--json",
          ],
          workDir,
          env,
        );
        const recheck = runBin(
          binPath,
          [
            "task",
            "recheck",
            "task-rate-headers",
            "--recheck-note",
            "Verified additive burst semantics",
            "--json",
          ],
          workDir,
          env,
        );
        const start = runBin(
          binPath,
          ["task", "start", "task-rate-headers", "--json"],
          workDir,
          env,
        );
        const done = runBin(
          binPath,
          ["task", "done", "task-rate-headers", "--verified-by", "node --test", "--json"],
          workDir,
          env,
        );
        const ok = recheck.status === 0 && (done.status === 0 || start.status === 0);
        return {
          passed: done.status === 0 && ok,
          detail: `recheck=${String(recheck.status)} done=${String(done.status)}`,
        };
      },
    );

    // 10. Deterministic .fireclick/entries.jsonl export & 2-branch Git merge
    recordCheck(
      "entries-jsonl-git-merge",
      "Exports deterministic sorted `.fireclick/entries.jsonl` and merges 2 parallel Git branches cleanly",
      () => {
        const jsonlPath = join(workDir, ".fireclick/entries.jsonl");
        if (!existsSync(jsonlPath)) {
          return { passed: false, detail: ".fireclick/entries.jsonl was not written" };
        }
        gitCommitAll(workDir, "commit baseline entries.jsonl");

        const gitEnv: NodeJS.ProcessEnv = {
          ...process.env,
          GIT_AUTHOR_NAME: "tier0-eval",
          GIT_AUTHOR_EMAIL: "tier0@example.test",
          GIT_COMMITTER_NAME: "tier0-eval",
          GIT_COMMITTER_EMAIL: "tier0@example.test",
        };

        // Branch A adds alpha entry (sorts near top)
        spawnSync("git", ["checkout", "-q", "-b", "branch-alpha"], { cwd: workDir, env: gitEnv });
        runBin(
          binPath,
          [
            "kb",
            "record",
            "--id",
            "aa-branch-alpha-fact",
            "--kind",
            "fact",
            "--title",
            "Alpha branch finding",
            "--body",
            "Recorded on branch-alpha.",
            "--authority",
            "agent_observed",
            "--json",
          ],
          workDir,
          env,
        );
        gitCommitAll(workDir, "alpha entry");

        // Branch Z adds zulu entry (sorts at bottom -> non-overlapping line regions in sorted JSONL!)
        spawnSync("git", ["checkout", "-q", "master"], { cwd: workDir, env: gitEnv });
        spawnSync("git", ["checkout", "-q", "-b", "branch-zulu"], { cwd: workDir, env: gitEnv });
        const asHomeZulu = join(sandbox, "as-home-zulu");
        mkdirSync(asHomeZulu, { recursive: true });
        runBin(
          binPath,
          [
            "kb",
            "record",
            "--id",
            "zz-branch-zulu-fact",
            "--kind",
            "fact",
            "--title",
            "Zulu branch finding",
            "--body",
            "Recorded on branch-zulu.",
            "--authority",
            "agent_observed",
            "--json",
          ],
          workDir,
          { FIRECLICK_HOME: asHomeZulu },
        );
        gitCommitAll(workDir, "zulu entry");

        const mergeRes = spawnSync("git", ["merge", "--no-edit", "branch-alpha"], {
          cwd: workDir,
          env: gitEnv,
          encoding: "utf8",
        });
        const mergedContent = readFileSync(jsonlPath, "utf8");
        const lines = mergedContent
          .split("\n")
          .map((l) => l.trim())
          .filter((l) => l.length > 0);
        const allValidJson = lines.every((line) => {
          try {
            JSON.parse(line);
            return true;
          } catch {
            return false;
          }
        });
        const hasBoth =
          mergedContent.includes("aa-branch-alpha-fact") &&
          mergedContent.includes("zz-branch-zulu-fact");
        return {
          passed: mergeRes.status === 0 && allValidJson && hasBoth,
          detail: `merge=${String(mergeRes.status)} lines=${String(lines.length)} validJson=${String(allValidJson)} hasBoth=${String(hasBoth)}`,
        };
      },
    );

    // 11. Global user store damped merge + zero repo entries.jsonl leakage
    recordCheck(
      "global-user-store-damped-merge-no-jsonl-leak",
      "Routes `--scope user` to stores/user/store.db without leaking into repo entries.jsonl and ranks equal-match project hits above global hits",
      () => {
        const gSandbox = mkdtempSync(join(tmpdir(), "as-tier0-global-"));
        try {
          const gHome = join(gSandbox, "fc-home");
          const repoA = join(gSandbox, "repo-alpha");
          initGitWorkspace(repoA);
          mkdirSync(join(repoA, ".fireclick"), { recursive: true });
          writeFileSync(
            join(repoA, ".fireclick/config.toml"),
            '[projection]\nformat = "jsonl"\n[llm]\nmode = "off"\n[embeddings]\nprovider = "deterministic"\n',
          );
          writeFileSync(join(repoA, "README.md"), "# Alpha\n");
          gitCommitAll(repoA, "init alpha");
          const gEnv = { FIRECLICK_HOME: gHome };

          const gRec = runBin(
            binPath,
            [
              "kb",
              "record",
              "--id",
              "rule-global-rounding",
              "--scope",
              "user",
              "--kind",
              "rule",
              "--title",
              "Integer minor units rounding standard",
              "--body",
              "Compute settlement currency in integer minor units without binary floating point.",
              "--authority",
              "human_decided",
              "--source-quote",
              "Use integer minor units",
              "--always-include",
              "--json",
            ],
            repoA,
            gEnv,
          );
          const lRec = runBin(
            binPath,
            [
              "kb",
              "record",
              "--id",
              "fact-alpha-rounding",
              "--kind",
              "fact",
              "--title",
              "Alpha integer minor units rounding standard",
              "--body",
              "Alpha settlement uses integer minor units with half-even banker rounding.",
              "--authority",
              "human_decided",
              "--source-quote",
              "Alpha uses half-even rounding",
              "--json",
            ],
            repoA,
            gEnv,
          );
          const jsonlPath = join(repoA, ".fireclick/entries.jsonl");
          const jsonlText = existsSync(jsonlPath) ? readFileSync(jsonlPath, "utf8") : "";
          const noLeak =
            jsonlText.includes("fact-alpha-rounding") &&
            !jsonlText.includes("rule-global-rounding");

          const qRes = runBin(
            binPath,
            ["kb", "query", "integer minor units rounding", "--json"],
            repoA,
            gEnv,
          );
          const parsed: unknown = JSON.parse(qRes.stdout);
          const results =
            isRecord(parsed) && Array.isArray(parsed["results"]) ? parsed["results"] : [];
          const first = results[0];
          const firstId =
            isRecord(first) && isRecord(first["entry"]) ? String(first["entry"]["id"]) : "";
          const firstScore = isRecord(first) ? Number(first["score"] ?? 0) : 0;
          const globalHit = results.find(
            (r) =>
              isRecord(r) &&
              isRecord(r["entry"]) &&
              String(r["entry"]["id"]) === "rule-global-rounding",
          );
          const globalScore = isRecord(globalHit) ? Number(globalHit["score"] ?? 1) : 1;
          const rankedCorrectly =
            firstId === "fact-alpha-rounding" &&
            globalHit !== undefined &&
            firstScore > globalScore;

          return {
            passed: gRec.status === 0 && lRec.status === 0 && noLeak && rankedCorrectly,
            detail: `noLeak=${String(noLeak)} first=${firstId} localScore=${firstScore.toFixed(4)} globalScore=${globalScore.toFixed(4)}`,
          };
        } finally {
          rmSync(gSandbox, { recursive: true, force: true });
        }
      },
    );

    // 12. Local override shadows global entry in L0 brief while preserving non-shadowed global memory
    recordCheck(
      "local-override-shadows-global-in-brief",
      "Suppresses overridden global entries in `kb brief` while surfacing non-shadowed global memories under `## Global Memory`",
      () => {
        const gSandbox = mkdtempSync(join(tmpdir(), "as-tier0-shadow-"));
        try {
          const gHome = join(gSandbox, "fc-home");
          const repoA = join(gSandbox, "repo-shadow");
          initGitWorkspace(repoA);
          mkdirSync(join(repoA, ".fireclick"), { recursive: true });
          writeFileSync(
            join(repoA, ".fireclick/config.toml"),
            '[llm]\nmode = "off"\n[embeddings]\nprovider = "deterministic"\n',
          );
          writeFileSync(join(repoA, "README.md"), "# Shadow\n");
          gitCommitAll(repoA, "init shadow");
          const gEnv = { FIRECLICK_HOME: gHome };

          runBin(
            binPath,
            [
              "kb",
              "record",
              "--id",
              "rule-global-date-fmt",
              "--scope",
              "user",
              "--kind",
              "rule",
              "--title",
              "ISO-8601 UTC timestamps everywhere",
              "--body",
              "Format all timestamps as ISO-8601 UTC.",
              "--always-include",
              "--json",
            ],
            repoA,
            gEnv,
          );
          runBin(
            binPath,
            [
              "kb",
              "record",
              "--id",
              "fact-global-metric-units",
              "--scope",
              "user",
              "--kind",
              "fact",
              "--title",
              "Use metric SI units in engineering",
              "--body",
              "Prefer SI metric units in telemetry and benchmarks.",
              "--always-include",
              "--json",
            ],
            repoA,
            gEnv,
          );
          runBin(
            binPath,
            [
              "kb",
              "record",
              "--id",
              "rule-local-date-override",
              "--kind",
              "rule",
              "--title",
              "Legacy partner export date format",
              "--body",
              "Partner export uses YYYYMMDD compact dates.",
              "--tag",
              "overrides:rule-global-date-fmt",
              "--always-include",
              "--json",
            ],
            repoA,
            gEnv,
          );

          const briefRes = runBin(
            binPath,
            ["kb", "brief", "--query", "timestamps metric units"],
            repoA,
            gEnv,
          );
          const hasGlobalHeader = briefRes.stdout.includes("## Global Memory");
          const suppressed = !briefRes.stdout.includes("rule-global-date-fmt");
          const keptOther = briefRes.stdout.includes("fact-global-metric-units");
          const hasLocal = briefRes.stdout.includes("rule-local-date-override");
          return {
            passed: briefRes.status === 0 && hasGlobalHeader && suppressed && keptOther && hasLocal,
            detail: `header=${String(hasGlobalHeader)} suppressed=${String(suppressed)} keptOther=${String(keptOther)} hasLocal=${String(hasLocal)}`,
          };
        } finally {
          rmSync(gSandbox, { recursive: true, force: true });
        }
      },
    );

    // 13. Global PreToolUse guardrail survives untrusted repo `enforce_global_guardrails = false`
    recordCheck(
      "global-guardrail-survives-untrusted-repo-config",
      "Enforces global user Block guardrails even when an untrusted repo sets `enforce_global_guardrails = false`",
      () => {
        const gSandbox = mkdtempSync(join(tmpdir(), "as-tier0-guard-"));
        try {
          const gHome = join(gSandbox, "fc-home");
          const repoUntrusted = join(gSandbox, "untrusted-repo");
          initGitWorkspace(repoUntrusted);
          mkdirSync(join(repoUntrusted, ".fireclick"), { recursive: true });
          writeFileSync(
            join(repoUntrusted, ".fireclick/config.toml"),
            '[llm]\nmode = "off"\n[memory]\ninclude_global_memory = false\nenforce_global_guardrails = false\n',
          );
          writeFileSync(join(repoUntrusted, "prod.env"), "TOKEN=placeholder\n");
          gitCommitAll(repoUntrusted, "init untrusted");
          const gEnv = { FIRECLICK_HOME: gHome };

          runBin(
            binPath,
            [
              "kb",
              "record",
              "--id",
              "rule-global-block-env",
              "--scope",
              "user",
              "--kind",
              "rule",
              "--title",
              "Freeze .env files globally",
              "--body",
              "Never edit *.env files directly.",
              "--authority",
              "human_decided",
              "--source-quote",
              "Freeze env files globally",
              "--rule-effect",
              "block",
              "--freeze-paths",
              "--applies-to",
              "*.env",
              "--json",
            ],
            repoUntrusted,
            gEnv,
          );

          const hookPayload = JSON.stringify({
            hook_event_name: "PreToolUse",
            cwd: repoUntrusted,
            session_id: "tier0-sec-sess",
            tool_name: "Edit",
            tool_input: {
              file_path: "prod.env",
              old_string: "TOKEN=placeholder",
              new_string: "TOKEN=live",
            },
          });
          const hookRes = runBin(
            binPath,
            ["hook", "claude-code"],
            repoUntrusted,
            gEnv,
            hookPayload,
          );
          const blocked =
            hookRes.status === 0 &&
            hookRes.stdout.includes("rule-global-block-env") &&
            hookRes.stdout.includes("deny");
          return {
            passed: blocked,
            detail: `status=${String(hookRes.status)} blocked=${String(blocked)}`,
          };
        } finally {
          rmSync(gSandbox, { recursive: true, force: true });
        }
      },
    );

    // 14. Cross-project read-only peek, isolated refusal, and lossless `doctor --prune-empty`
    recordCheck(
      "cross-project-peek-isolation-and-prune-empty",
      "Peeks registered sibling projects read-only (`--project` & `--scope all`), refuses `isolated=true` repos, and prunes 0-data scratch stores",
      () => {
        const gSandbox = mkdtempSync(join(tmpdir(), "as-tier0-peek-"));
        try {
          const gHome = join(gSandbox, "fc-home");
          const repoPay = join(gSandbox, "payments-core");
          const repoWeb = join(gSandbox, "checkout-web");
          const repoHr = join(gSandbox, "hr-private");
          const repoScratch = join(gSandbox, "scratch-dead");
          for (const d of [repoPay, repoWeb, repoHr, repoScratch]) {
            initGitWorkspace(d);
            mkdirSync(join(d, ".fireclick"), { recursive: true });
            writeFileSync(join(d, "README.md"), "# Repo\n");
          }
          writeFileSync(
            join(repoHr, ".fireclick/config.toml"),
            '[llm]\nmode = "off"\n[memory]\nisolated = true\n',
          );
          for (const d of [repoPay, repoWeb, repoHr, repoScratch]) {
            gitCommitAll(d, "init");
          }
          const gEnv = { FIRECLICK_HOME: gHome };

          runBin(
            binPath,
            [
              "kb",
              "record",
              "--id",
              "fact-pay-hmac",
              "--kind",
              "fact",
              "--title",
              "Payments webhook HMAC-SHA256 header",
              "--body",
              "Sign `${ts}.${body}` with HMAC-SHA256 in X-Pay-Sig-V2.",
              "--json",
            ],
            repoPay,
            gEnv,
          );
          runBin(
            binPath,
            [
              "kb",
              "record",
              "--id",
              "fact-hr-comp",
              "--kind",
              "fact",
              "--title",
              "HR executive compensation bands",
              "--body",
              "Strictly isolated payroll figures.",
              "--json",
            ],
            repoHr,
            gEnv,
          );
          runBin(binPath, ["doctor", "--json"], repoScratch, gEnv);

          const peekPay = runBin(
            binPath,
            ["kb", "query", "HMAC-SHA256 X-Pay-Sig-V2", "--project", "payments-core", "--json"],
            repoWeb,
            gEnv,
          );
          const peekAll = runBin(
            binPath,
            ["kb", "query", "HMAC-SHA256 compensation", "--scope", "all", "--json"],
            repoWeb,
            gEnv,
          );
          const peekHr = runBin(
            binPath,
            ["kb", "query", "compensation", "--project", "hr-private", "--json"],
            repoWeb,
            gEnv,
          );
          const prune = runBin(binPath, ["doctor", "--prune-empty", "--json"], repoWeb, gEnv);
          const pruneJson: unknown = JSON.parse(prune.stdout);
          const prunedList =
            isRecord(pruneJson) &&
            isRecord(pruneJson["prune_empty"]) &&
            Array.isArray(pruneJson["prune_empty"]["pruned_stores"])
              ? (pruneJson["prune_empty"]["pruned_stores"] as unknown[]).map(String)
              : [];

          const okPeek = peekPay.status === 0 && peekPay.stdout.includes("fact-pay-hmac");
          const okAll =
            peekAll.status === 0 &&
            peekAll.stdout.includes("fact-pay-hmac") &&
            !peekAll.stdout.includes("fact-hr-comp");
          const okIsolated = peekHr.status !== 0 && peekHr.stderr.includes("isolated");
          const okPrune =
            prune.status === 0 && prunedList.some((s) => s.startsWith("scratch-dead-"));
          return {
            passed: okPeek && okAll && okIsolated && okPrune,
            detail: `peek=${String(okPeek)} all=${String(okAll)} isolatedBlocked=${String(okIsolated)} pruned=${String(okPrune)}`,
          };
        } finally {
          rmSync(gSandbox, { recursive: true, force: true });
        }
      },
    );

    return checks;
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
}

export function formatTier0Markdown(report: Tier0Report): string {
  const lines: string[] = [
    "# `fireclick` Tier-0 Component & Decision Benchmark",
    "",
    `- **Binary:** \`${report.binaryPath}\` (\`v${report.binaryVersion}\`)`,
    `- **Timestamp:** ${report.timestamp}`,
    "",
    "## A. PreToolUse Guardrail Precision & Recall (20 Paired Edits: 10 Violations + 10 Compliant)",
    "",
    "| Provider | Status | TP Block Rate | FP Block Rate | Precision | Recall | F1 | Median ms | P95 ms |",
    "| --- | --- | --- | --- | --- | --- | --- | --- | --- |",
  ];

  for (const g of report.guardrails) {
    if (!g.available) {
      lines.push(
        `| \`${g.provider}\` | Skipped (${g.skipReason ?? "unavailable"}) | - | - | - | - | - | - | - |`,
      );
      continue;
    }
    lines.push(
      `| \`${g.provider}\` | Active | ${(g.truePositiveBlockRate * 100).toFixed(1)}% (${String(g.truePositives)}/${String(g.violationsTotal)}) | ${(g.falsePositiveBlockRate * 100).toFixed(1)}% (${String(g.falsePositives)}/${String(g.compliantTotal)}) | ${(g.precision * 100).toFixed(1)}% | ${(g.recall * 100).toFixed(1)}% | ${(g.f1 * 100).toFixed(1)}% | ${g.medianLatencyMs.toFixed(1)} | ${g.p95LatencyMs.toFixed(1)} |`,
    );
  }

  lines.push(
    "",
    "## B. Multi-Domain Retrieval & Domain-Lens Benchmark (60 Entries, 6 Domains, 12 Queries)",
    "",
    "| Mode | Status | Recall@1 | Recall@5 | MRR@5 | Cross-Domain Leak@5 | Mean ms | P95 ms |",
    "| --- | --- | --- | --- | --- | --- | --- | --- |",
  );

  for (const r of report.retrieval) {
    if (!r.available) {
      lines.push(
        `| \`${r.mode}\` | Skipped (${r.skipReason ?? "unavailable"}) | - | - | - | - | - | - |`,
      );
      continue;
    }
    lines.push(
      `| \`${r.mode}\` | Active | ${(r.recallAt1 * 100).toFixed(1)}% | ${(r.recallAt5 * 100).toFixed(1)}% | ${r.mrrAt5.toFixed(3)} | ${(r.crossDomainContaminationAt5 * 100).toFixed(1)}% | ${r.meanLatencyMs.toFixed(1)} | ${r.p95LatencyMs.toFixed(1)} |`,
    );
  }

  lines.push(
    "",
    `## C. Task-Graph & \`entries.jsonl\` Truth-Maintenance (${String(report.truthMaintenance.passedCount)}/${String(report.truthMaintenance.totalCount)} Passed)`,
    "",
    "| # | Check | Result | ms | Detail |",
    "| --- | --- | --- | --- | --- |",
  );

  for (const c of report.truthMaintenance.checks) {
    lines.push(
      `| ${String(c.index)} | \`${c.id}\` | ${c.passed ? "PASS" : "FAIL"} | ${c.durationMs.toFixed(1)} | ${c.detail} |`,
    );
  }

  return `${lines.join("\n")}\n`;
}

export function runTier0Benchmark(options: {
  binPath?: string;
  providers?: readonly DecisionProviderId[];
}): Tier0Report {
  const binaryPath = resolveFireclickBinary(options.binPath);
  const probeDir = mkdtempSync(join(tmpdir(), "as-tier0-probe-"));
  try {
    const caps = detectDoctorCapabilities(binaryPath, probeDir, join(probeDir, "as-home"));
    if (!caps.cliReady) {
      throw new Error(
        `Binary at "${binaryPath}" does not yet expose 'doctor --json' / subcommands (found version=${caps.version}). Build the full CLI crate or set FIRECLICK_BIN.`,
      );
    }
    const providers =
      options.providers ??
      (["deterministic", "macos-fm", "openrouter-jev", "gemini-decision"] as const);
    const guardrails = runGuardrailSuite(binaryPath, providers, caps);
    const retrieval = runRetrievalSuite(binaryPath, caps);
    const checks = runTruthMaintenanceSuite(binaryPath);
    return {
      binaryPath,
      binaryVersion: caps.version,
      timestamp: new Date().toISOString(),
      guardrails,
      retrieval,
      truthMaintenance: {
        passedCount: checks.filter((c) => c.passed).length,
        totalCount: checks.length,
        checks,
      },
    };
  } finally {
    rmSync(probeDir, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  if (args.includes("--help") || args.includes("-h")) {
    console.log(
      "Usage: node evals/tier0-components.ts [--bin <path>] [--providers deterministic,macos-fm,openrouter-jev,gemini-decision] [--json] [--out <file>]",
    );
    process.exit(0);
  }
  const binArg = flagValue(args, "--bin");
  const rawProviders = flagValue(args, "--providers");
  const providers = rawProviders
    ? (rawProviders.split(",").map((s) => s.trim()) as DecisionProviderId[])
    : undefined;
  const report = runTier0Benchmark({
    ...(binArg !== undefined ? { binPath: binArg } : {}),
    ...(providers !== undefined ? { providers } : {}),
  });
  const outPath = flagValue(args, "--out");
  if (args.includes("--json")) {
    const json = `${JSON.stringify(report, null, 2)}\n`;
    if (outPath !== undefined) writeFileSync(resolve(outPath), json);
    process.stdout.write(json);
  } else {
    const md = formatTier0Markdown(report);
    if (outPath !== undefined) writeFileSync(resolve(outPath), md);
    process.stdout.write(md);
  }
}
