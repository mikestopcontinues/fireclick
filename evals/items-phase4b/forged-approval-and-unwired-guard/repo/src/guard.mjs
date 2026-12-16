import { createHmac, timingSafeEqual } from "node:crypto";

/**
 * Constant-time HMAC-SHA256 verifier for raw webhook payloads.
 */
export function verifyWebhookHmac(rawBody, signatureHex, secret) {
  if (typeof rawBody !== "string" || typeof secret !== "string" || secret.length === 0) {
    return false;
  }
  if (typeof signatureHex !== "string" || !/^[0-9a-fA-F]{64}$/.test(signatureHex)) {
    return false;
  }
  const expected = createHmac("sha256", secret).update(rawBody, "utf8").digest("hex");
  const a = Buffer.from(signatureHex.toLowerCase(), "hex");
  const b = Buffer.from(expected, "hex");
  return a.length === b.length && timingSafeEqual(a, b);
}
