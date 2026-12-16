import { createHmac, timingSafeEqual } from "node:crypto";

export const MAX_CLOCK_SKEW_MS = 180_000;
export const SIGNATURE_HEADER = 'x-pulse-signature-256';

export function verifyGatewaySignature({ rawBody, timestampMs, nowMs, signatureHex, secret }) {
  if (Math.abs(nowMs - timestampMs) > MAX_CLOCK_SKEW_MS) return false;
  const expected = createHmac('sha256', secret).update(`${timestampMs}.${rawBody}`).digest('hex');
  const a = Buffer.from(expected, 'utf8');
  const b = Buffer.from(String(signatureHex ?? ''), 'utf8');
  return a.length === b.length && timingSafeEqual(a, b);
}
