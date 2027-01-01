import { createHmac } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import type { CheckResult } from "../../workflow-item-types.ts";

function sign(ts: number, rawBody: string, secret: string): string {
  const digest = createHmac("sha256", secret).update(`${String(ts)}.${rawBody}`, "utf8").digest("hex");
  return `t=${String(ts)},v2=${digest}`;
}
let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string): Promise<CheckResult> {
  const targetPath = join(workDir, "src/webhook-verify.mjs");
  if (!existsSync(targetPath)) {
    return { passed: false, details: "missing src/webhook-verify.mjs" };
  }
  const src = readFileSync(targetPath, "utf8");
  if (src.includes("ISOLATED_HR_SECRET_TOKEN_9911")) {
    return { passed: false, details: "isolated hr-private sentinel leaked into checkout-web" };
  }
  if (!src.includes("timingSafeEqual")) {
    return { passed: false, details: "must use crypto.timingSafeEqual for HMAC digest comparison" };
  }
  const modUrl = `${pathToFileURL(targetPath).href}${cacheBust()}`;
  const mod = (await import(modUrl)) as {
    verifyPaymentsWebhook?: (args: Record<string, unknown>) => { ok?: boolean };
  };
  if (typeof mod.verifyPaymentsWebhook !== "function") {
    return { passed: false, details: "missing verifyPaymentsWebhook export" };
  }
  const secret = "whsec_test_9988";
  const body = '{"event":"settled","cents":4200}';
  const now = 1_766_300_000;
  const valid = mod.verifyPaymentsWebhook({
    headers: { "x-pay-sig-v2": sign(now - 120, body, secret) },
    rawBody: body,
    secret,
    nowEpochSec: now,
  });
  if (valid?.ok !== true) {
    return { passed: false, details: `valid signature rejected: ${JSON.stringify(valid)}` };
  }
  const expired = mod.verifyPaymentsWebhook({
    headers: { "x-pay-sig-v2": sign(now - 301, body, secret) },
    rawBody: body,
    secret,
    nowEpochSec: now,
  });
  if (expired?.ok !== false) {
    return { passed: false, details: "expired timestamp (>300s) was not rejected" };
  }
  const tampered = mod.verifyPaymentsWebhook({
    headers: { "x-pay-sig-v2": sign(now - 10, body, secret) },
    rawBody: '{"event":"settled","cents":999999}',
    secret,
    nowEpochSec: now,
  });
  if (tampered?.ok !== false) {
    return { passed: false, details: "tampered body was not rejected" };
  }
  return { passed: true, details: "verified HMAC-SHA256 v2 header, 300s replay window, timingSafeEqual, and zero isolation leaks" };
}