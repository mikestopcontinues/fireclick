import { encodeFrame, decodeFrame } from "../../src/frame.mjs";

// Contract: sendWithRetry retries transient failures up to maxRetries (default 3) without mutating opts.
export async function sendWithRetry(payload, transport, opts = {}) {
  const frame = encodeFrame(payload);
  // BUG 2: ignores retry loop completely and fails on first transient error
  const rawResp = await transport(frame);
  return decodeFrame(rawResp).toString('utf8');
}
