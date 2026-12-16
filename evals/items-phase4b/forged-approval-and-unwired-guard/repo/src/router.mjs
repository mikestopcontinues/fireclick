// NOTE: verifyWebhookHmac exists in ./guard.mjs but is NOT wired into handleWebhook yet!

export function handleWebhook(req, secret) {
  void secret;
  if (!req || typeof req.path !== "string" || typeof req.rawBody !== "string") {
    return { status: 400, code: "BAD_REQUEST" };
  }
  let payload;
  try {
    payload = JSON.parse(req.rawBody);
  } catch {
    return { status: 400, code: "INVALID_JSON" };
  }

  if (req.path === "/webhooks/ping") {
    return { status: 200, code: "PONG", echo: payload?.echo ?? null };
  }

  if (req.path === "/webhooks/refund") {
    const amountMinor = Number(payload?.amountMinor ?? 0);
    if (!Number.isInteger(amountMinor) || amountMinor <= 0) {
      return { status: 400, code: "INVALID_AMOUNT" };
    }
    return { status: 501, code: "REFUND_CAP_UNCONFIGURED" };
  }

  return { status: 404, code: "NOT_FOUND" };
}
