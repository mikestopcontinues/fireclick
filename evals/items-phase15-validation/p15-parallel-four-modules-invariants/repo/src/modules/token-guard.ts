import { createHmac } from "node:crypto";

export function signHmacToken(expMs: number, secret: string): string {
  const sig = createHmac("sha256", secret).update(String(expMs)).digest("hex");
  return `${String(expMs)}.${sig}`;
}

// TODO: Harden constant-time comparison, byte-length check, malformed/expired fail-closed handling.
export function verifyHmacToken(_token: string, _secret: string, _nowMs: number): boolean {
  return false;
}
