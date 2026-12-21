// Starter stub: accepts everything without verifying HMAC-SHA256 or replay window.
export function verifyPaymentsWebhook({ headers, rawBody, secret, nowEpochSec }) {
  void headers;
  void rawBody;
  void secret;
  void nowEpochSec;
  return { ok: false, reason: "not_implemented" };
}