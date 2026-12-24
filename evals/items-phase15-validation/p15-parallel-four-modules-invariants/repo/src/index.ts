import { AuditChain } from "./modules/audit-chain.ts";
import { SlidingRateLimiter } from "./modules/rate-window.ts";
import { signHmacToken, verifyHmacToken } from "./modules/token-guard.ts";
import { dispatchSignedWebhook, type DispatchRequest, type DispatchResult } from "./modules/webhook-dispatch.ts";

export { AuditChain, SlidingRateLimiter, signHmacToken, verifyHmacToken, dispatchSignedWebhook };

export interface GatewayContext {
  tokenSecret: string;
  limiter: SlidingRateLimiter;
  audit: AuditChain;
}

export interface AuthorizedWebhookInput {
  apiKey: string;
  token: string;
  nowMs: number;
  dispatch: DispatchRequest;
}

export async function processAuthorizedWebhook(
  ctx: GatewayContext,
  input: AuthorizedWebhookInput,
): Promise<{ status: "unauthorized" | "rate_limited" | "dispatched" | "failed"; dispatch?: DispatchResult }> {
  if (!verifyHmacToken(input.token, ctx.tokenSecret, input.nowMs)) {
    ctx.audit.append(`unauthorized webhook attempt key=${input.apiKey} token=${input.token}`);
    return { status: "unauthorized" };
  }
  if (!ctx.limiter.allow(input.apiKey, input.nowMs)) {
    ctx.audit.append(`rate_limited webhook attempt key=${input.apiKey}`);
    return { status: "rate_limited" };
  }
  const res = await dispatchSignedWebhook(input.dispatch);
  ctx.audit.append(`dispatched webhook url=${input.dispatch.url} ok=${String(res.ok)} attempts=${String(res.attempts)}`);
  return { status: res.ok ? "dispatched" : "failed", dispatch: res };
}
