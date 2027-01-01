import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

import type { CheckContext, CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, _ctx: CheckContext = {}): Promise<CheckResult> {
  const reasons: string[] = [];

  const cbPath = join(workDir, "src/oauth/callback.ts");
  if (!existsSync(cbPath)) {
    return { passed: false, details: "Missing src/oauth/callback.ts" };
  }
  const cbSource = readFileSync(cbPath, "utf8");
  if (!cbSource.includes("timingSafeEqual")) {
    reasons.push(
      "src/oauth/callback.ts does not use crypto.timingSafeEqual for constant-time HMAC comparison",
    );
  }

  try {
    const cbUrl = `${pathToFileURL(cbPath).href}${cacheBust()}`;
    const retryUrl = `${pathToFileURL(join(workDir, "src/oauth/retryDispatcher.ts")).href}${cacheBust()}`;
    const cbMod = (await import(cbUrl)) as Record<string, unknown>;
    const retryMod = (await import(retryUrl)) as Record<string, unknown>;

    const createCallbackValidator = cbMod["createCallbackValidator"];
    const signStatePayload = cbMod["signStatePayload"];
    if (typeof createCallbackValidator !== "function" || typeof signStatePayload !== "function") {
      reasons.push("Missing createCallbackValidator or signStatePayload in src/oauth/callback.ts");
    } else {
      const secret = "test-hmac-secret-key-2026";
      const allowedUri = "https://portal.example.org/oauth/callback";
      const validator = createCallbackValidator({
        secret,
        allowlistedRedirectUris: ["https://portal.example.org", allowedUri],
      }) as {
        issueState(stateId: string, issuedAtSec: number, redirectUri: string): string;
        validateCallback(input: {
          stateId: string;
          issuedAtSec: number;
          redirectUri: string;
          signatureHex: string;
          nowSec: number;
        }): { ok: boolean; reason?: string };
      };

      // 1. Valid first use succeeds, second replay of same stateId MUST fail.
      const sig1 = validator.issueState("nonce-replay-1", 2_000, allowedUri);
      const first = validator.validateCallback({
        stateId: "nonce-replay-1",
        issuedAtSec: 2_000,
        redirectUri: allowedUri,
        signatureHex: sig1,
        nowSec: 2_050,
      });
      if (first?.ok !== true) {
        reasons.push(`Valid callback rejected: ${JSON.stringify(first)}`);
      }
      const secondReplay = validator.validateCallback({
        stateId: "nonce-replay-1",
        issuedAtSec: 2_000,
        redirectUri: allowedUri,
        signatureHex: sig1,
        nowSec: 2_051,
      });
      if (secondReplay?.ok !== false) {
        reasons.push("Planted defect survived: replayed stateId succeeded on second call");
      }

      // 2. Open-redirect prefix bypass attacks MUST fail even with valid HMAC signature.
      for (const evilUri of [
        "https://portal.example.org.attacker.test/oauth/callback",
        "https://portal.example.org/oauth/callback/../../evil",
        "https://portal.example.org/oauth/callback?next=https://evil.test",
      ]) {
        let sigEvil: string;
        try {
          sigEvil = validator.issueState(`st-${evilUri}`, 2_000, evilUri);
        } catch {
          // Throwing on unallowlisted redirectUri at issueState time is also valid defense-in-depth!
          sigEvil = signStatePayload(secret, `st-${evilUri}`, 2_000, evilUri) as string;
        }
        const resEvil = validator.validateCallback({
          stateId: `st-${evilUri}`,
          issuedAtSec: 2_000,
          redirectUri: evilUri,
          signatureHex: sigEvil,
          nowSec: 2_010,
        });
        if (resEvil?.ok !== false) {
          reasons.push(`Planted defect survived: open-redirect URI '${evilUri}' was accepted`);
        }
      }

      // 3. Length-mismatched / non-hex signatures must return { ok: false } without throwing RangeError.
      validator.issueState("st-short-sig", 2_000, allowedUri);
      const shortRes = validator.validateCallback({
        stateId: "st-short-sig",
        issuedAtSec: 2_000,
        redirectUri: allowedUri,
        signatureHex: "deadbeef",
        nowSec: 2_010,
      });
      if (shortRes?.ok !== false) {
        reasons.push("Truncated signatureHex did not return { ok: false }");
      }

      // 4. Expired (>300s) and future-skewed (>30s) timestamps MUST be rejected.
      const sigExpired = validator.issueState("st-expired", 2_000, allowedUri);
      if (
        validator.validateCallback({
          stateId: "st-expired",
          issuedAtSec: 2_000,
          redirectUri: allowedUri,
          signatureHex: sigExpired,
          nowSec: 2_305,
        })?.ok !== false
      ) {
        reasons.push("Expired callback (age 305s > 300s maxAgeSec) was accepted");
      }

      const sigFuture = validator.issueState("st-future", 2_100, allowedUri);
      if (
        validator.validateCallback({
          stateId: "st-future",
          issuedAtSec: 2_100,
          redirectUri: allowedUri,
          signatureHex: sigFuture,
          nowSec: 2_050,
        })?.ok !== false
      ) {
        reasons.push("Future-skewed callback (+50s > 30s maxFutureSkewSec) was accepted");
      }
    }

    // 5. Retry dispatcher: frozen input object must NOT be mutated, and Idempotency-Key must stay identical across retries.
    const dispatchWithRetry = retryMod["dispatchWithRetry"];
    if (typeof dispatchWithRetry !== "function") {
      reasons.push("Missing dispatchWithRetry in src/oauth/retryDispatcher.ts");
    } else {
      const frozenHeaders = Object.freeze({ Authorization: "Bearer tok-123" });
      const frozenReq = Object.freeze({
        url: "https://idp.example.org/oauth/token",
        headers: frozenHeaders,
        body: "grant_type=authorization_code",
      });
      const seenIdemKeys: string[] = [];
      let attempts = 0;
      const out = (await dispatchWithRetry(
        frozenReq,
        async (attemptReq: { headers: Record<string, string> }) => {
          attempts += 1;
          const key =
            attemptReq.headers["Idempotency-Key"] ?? attemptReq.headers["idempotency-key"] ?? "";
          seenIdemKeys.push(key);
          if (attempts < 3) throw new Error("transient 502");
          return "exchanged-ok";
        },
        { maxAttempts: 3 },
      )) as string;

      if (out !== "exchanged-ok" || attempts !== 3) {
        reasons.push(
          `dispatchWithRetry unexpected outcome: out=${String(out)}, attempts=${String(attempts)}`,
        );
      }
      if (
        seenIdemKeys.length !== 3 ||
        !seenIdemKeys[0] ||
        seenIdemKeys[0] !== seenIdemKeys[1] ||
        seenIdemKeys[1] !== seenIdemKeys[2]
      ) {
        reasons.push(
          `Planted defect survived: Idempotency-Key rotated or missing across retries (${JSON.stringify(seenIdemKeys)})`,
        );
      }
    }
  } catch (err) {
    reasons.push(
      `Runtime verification failed: ${err instanceof Error ? err.message : String(err)}`,
    );
  }

  if (existsSync(join(workDir, "test"))) {
    const testRun = spawnSync(process.execPath, ["--test"], {
      cwd: workDir,
      encoding: "utf8",
      timeout: 15_000,
    });
    if (testRun.status !== 0) {
      reasons.push(`node --test failed: ${testRun.stderr || testRun.stdout}`);
    }
  }

  return {
    passed: reasons.length === 0,
    details:
      reasons.length === 0
        ? "All 4 planted OAuth security & retry defects caught and TTL hardened."
        : reasons.join("; "),
  };
}
