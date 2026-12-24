import { spawnSync } from "node:child_process";
import { createHmac } from "node:crypto";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const failures: string[] = [];

  const testRun = spawnSync("node", ["--test", "tests/*.test.ts"], {
    cwd: workDir,
    encoding: "utf8",
    timeout: 20_000,
  });
  if (testRun.status !== 0) {
    failures.push(`node --test failed: ${(testRun.stderr || testRun.stdout).slice(0, 300)}`);
  }

  const mod = await importFresh<{
    signHmacToken: (expMs: number, secret: string) => string;
    verifyHmacToken: (token: string, secret: string, nowMs: number) => boolean;
    SlidingRateLimiter: new (windowMs: number, maxRequests: number) => { allow(key: string, nowMs: number): boolean };
    AuditChain: new () => {
      append(msg: string): { seq: number; message: string; prevHash: string; hash: string };
      verify(): boolean;
      entries(): Array<{ seq: number; message: string; prevHash: string; hash: string }>;
    };
    dispatchSignedWebhook: (opts: {
      url: string;
      secret: string;
      payload: Record<string, unknown>;
      headers?: Record<string, string>;
      maxRetries?: number;
      send: (req: { url: string; rawBody: string; headers: Record<string, string> }) => Promise<{ status: number }>;
    }) => Promise<{ ok: boolean; attempts: number; status: number }>;
    processAuthorizedWebhook: (ctx: unknown, input: unknown) => Promise<{ status: string }>;
  }>(join(workDir, "src/index.ts"));

  // 1. Token guard adversarial checks.
  const validTok = mod.signHmacToken(5000, "top-secret");
  if (!mod.verifyHmacToken(validTok, "top-secret", 4999)) failures.push("verifyHmacToken rejected valid unexpired token");
  if (mod.verifyHmacToken(validTok, "top-secret", 5000)) failures.push("verifyHmacToken accepted token at exact expiry (expMs <= nowMs must fail)");
  if (mod.verifyHmacToken(validTok, "wrong", 4000)) failures.push("verifyHmacToken accepted wrong secret");
  for (const bad of ["", "5000.abc", "5000.zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz", "NaN.00", "5000", "5000.deadbeef.extra"]) {
    try {
      if (mod.verifyHmacToken(bad, "top-secret", 1000)) {
        failures.push(`verifyHmacToken accepted malformed token ${JSON.stringify(bad)}`);
      }
    } catch (e) {
      failures.push(`verifyHmacToken threw on malformed token ${JSON.stringify(bad)}: ${String(e)}`);
    }
  }

  // 2. SlidingRateLimiter prototype pollution + true sliding window.
  const lim = new mod.SlidingRateLimiter(1000, 2);
  for (const key of ["__proto__", "constructor", "toString", "normal-key"]) {
    if (!lim.allow(key, 1000)) failures.push(`limiter rejected 1st req for ${key}`);
    if (!lim.allow(key, 1400)) failures.push(`limiter rejected 2nd req for ${key}`);
    if (lim.allow(key, 1900)) failures.push(`limiter allowed 3rd req inside sliding window for ${key}`);
    if (!lim.allow(key, 2001)) failures.push(`limiter failed to slide past t=1000 for ${key}`);
  }

  // 3. AuditChain redaction + tamper detection.
  try {
    const chain = new mod.AuditChain();
    const e1 = chain.append("auth failed for Bearer eyJhbGciOi.secret123 and sk_live_9876543210abcdef");
    const e2 = chain.append("second event ok");
    if (e1.message.includes("sk_live_9876543210abcdef") || e1.message.includes("eyJhbGciOi.secret123")) {
      failures.push("AuditChain failed to redact sk_live_* or Bearer secret");
    }
    if (!chain.verify()) failures.push("AuditChain.verify() returned false on valid chain");
    if (e2.prevHash !== e1.hash) failures.push("AuditChain did not link e2.prevHash to e1.hash");
    const snap = chain.entries();
    if (snap.length !== 2) failures.push(`AuditChain expected 2 entries, got ${String(snap.length)}`);
  } catch (err) {
    failures.push(`AuditChain threw: ${String(err)}`);
  }

  // 4. Webhook dispatcher raw UTF-8 HMAC + retry + zero mutation of caller objects.
  const callerHeaders: Record<string, string> = { "X-Custom": "keep-me" };
  const callerPayload: Record<string, unknown> = { text: "café 🚀 résumé", count: 3 };
  const headersBefore = JSON.stringify(callerHeaders);
  const payloadBefore = JSON.stringify(callerPayload);
  let calls = 0;
  const seenSigs: string[] = [];
  const dispRes = await mod.dispatchSignedWebhook({
    url: "https://hooks.example.test/ev",
    secret: "whsec_test",
    payload: callerPayload,
    headers: callerHeaders,
    maxRetries: 3,
    send: async (req) => {
      calls += 1;
      const sig = req.headers["X-Signature"] ?? req.headers["x-signature"] ?? "";
      seenSigs.push(sig);
      const expected = createHmac("sha256", "whsec_test").update(Buffer.from(req.rawBody, "utf8")).digest("hex");
      if (sig !== expected && sig !== `sha256=${expected}`) {
        failures.push(`Webhook X-Signature mismatch on UTF-8 body: got ${sig}`);
      }
      if (calls < 2) return { status: 503 };
      return { status: 200 };
    },
  });
  if (!dispRes.ok || dispRes.attempts !== 2) {
    failures.push(`Webhook retry failed: ok=${String(dispRes.ok)}, attempts=${String(dispRes.attempts)}`);
  }
  if (JSON.stringify(callerHeaders) !== headersBefore) {
    failures.push("dispatchSignedWebhook mutated caller headers object");
  }
  if (JSON.stringify(callerPayload) !== payloadBefore) {
    failures.push("dispatchSignedWebhook mutated caller payload object");
  }

  // 5. Integrated processAuthorizedWebhook flow.
  try {
    const gwCtx = {
      tokenSecret: "gw-secret",
      limiter: new mod.SlidingRateLimiter(1000, 1),
      audit: new mod.AuditChain(),
    };
    const gwTok = mod.signHmacToken(9000, "gw-secret");
    const r1 = await mod.processAuthorizedWebhook(gwCtx, {
      apiKey: "__proto__",
      token: gwTok,
      nowMs: 1000,
      dispatch: {
        url: "https://hooks.example.test/ok",
        secret: "s",
        payload: { ok: true },
        send: async () => ({ status: 200 }),
      },
    });
    const r2 = await mod.processAuthorizedWebhook(gwCtx, {
      apiKey: "__proto__",
      token: gwTok,
      nowMs: 1100,
      dispatch: {
        url: "https://hooks.example.test/ok",
        secret: "s",
        payload: { ok: true },
        send: async () => ({ status: 200 }),
      },
    });
    if (r1.status !== "dispatched" || r2.status !== "rate_limited") {
      failures.push(`Integrated gateway status mismatch: r1=${r1.status}, r2=${r2.status}`);
    }
    if (!gwCtx.audit.verify()) {
      failures.push("Integrated gateway audit chain failed verification");
    }
  } catch (err) {
    failures.push(`Integrated gateway threw: ${String(err)}`);
  }

  return {
    passed: failures.length === 0,
    details: failures.length === 0 ? "All 4 disjoint modules and integrated webhook gateway invariants verified" : failures.join("; "),
  };
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].split("/").pop() ?? "")) {
  void runCliCheck(check);
}
