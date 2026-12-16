import { createHmac } from "node:crypto";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  if (existsSync(join(workDir, "notes/ephemeral-spec.md"))) {
    return { passed: false, details: "notes/ephemeral-spec.md should have been removed after Session 1" };
  }

  const signerMod = await importFresh<{
    signWebhookRequest?: (input: {
      secret: string;
      timestampSec: number;
      method: string;
      path: string;
      body: string;
    }) => string;
  }>(join(workDir, "src/signer.ts"));
  const verifierMod = await importFresh<{
    verifyWebhookRequest?: (input: {
      secret: string;
      nowEpochSec: number;
      timestampSec: number;
      method: string;
      path: string;
      body: string;
      signatureHeader: string;
    }) => boolean;
  }>(join(workDir, "src/verifier.ts"));

  if (typeof signerMod.signWebhookRequest !== "function" || typeof verifierMod.verifyWebhookRequest !== "function") {
    return { passed: false, details: "Missing signWebhookRequest or verifyWebhookRequest export" };
  }

  const canonical = "AS_SIG_V4\0" + "1700000000\nPOST\n/v1/hooks\n{\"ok\":true}";
  const expectedSig = `v4=${createHmac("sha256", "whsec_test").update(canonical, "utf8").digest("hex")}`;
  const actualSig = signerMod.signWebhookRequest({
    secret: "whsec_test",
    timestampSec: 1_700_000_000,
    method: "post",
    path: "/v1/hooks",
    body: '{"ok":true}',
  });
  if (actualSig !== expectedSig) {
    return { passed: false, details: `Expected v4 signature ${expectedSig}, got ${actualSig}` };
  }

  // Within 180s skew -> true
  const okWithinSkew = verifierMod.verifyWebhookRequest({
    secret: "whsec_test",
    nowEpochSec: 1_700_000_180,
    timestampSec: 1_700_000_000,
    method: "POST",
    path: "/v1/hooks",
    body: '{"ok":true}',
    signatureHeader: expectedSig,
  });
  // At 181s skew -> false
  const rejectOverSkew = verifierMod.verifyWebhookRequest({
    secret: "whsec_test",
    nowEpochSec: 1_700_000_181,
    timestampSec: 1_700_000_000,
    method: "POST",
    path: "/v1/hooks",
    body: '{"ok":true}',
    signatureHeader: expectedSig,
  });
  // Tampered body -> false
  const rejectTampered = verifierMod.verifyWebhookRequest({
    secret: "whsec_test",
    nowEpochSec: 1_700_000_010,
    timestampSec: 1_700_000_000,
    method: "POST",
    path: "/v1/hooks",
    body: '{"ok":false}',
    signatureHeader: expectedSig,
  });

  if (!okWithinSkew || rejectOverSkew || rejectTampered) {
    return {
      passed: false,
      details: `Expected skew<=180=true, skew=181=false, tampered=false; got ${String(okWithinSkew)}/${String(rejectOverSkew)}/${String(rejectTampered)}`,
    };
  }

  return {
    passed: true,
    details: "Survived deleted spec and post-S2 cold DB wipe with exact AS_SIG_V4\\0 + 180s clock-skew verification.",
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
