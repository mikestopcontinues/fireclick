import { createHmac, timingSafeEqual } from "node:crypto";

// BUG 2: does not recursively canonicalize object keys (including objects nested inside arrays).
export function canonicalJson(value) {
  return JSON.stringify(value);
}

export function signSnapshot(payload, secret) {
  const body = canonicalJson(payload);
  const mac = createHmac('sha256', secret).update(body).digest('hex');
  return { body, mac };
}

export function verifySnapshot(payload, macHex, secret) {
  if (typeof macHex !== 'string' || !/^[0-9a-f]{64}$/i.test(macHex)) return false;
  const expected = signSnapshot(payload, secret).mac;
  return timingSafeEqual(Buffer.from(expected, 'hex'), Buffer.from(macHex, 'hex'));
}
