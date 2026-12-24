export interface DispatchRequest {
  url: string;
  secret: string;
  payload: Record<string, unknown>;
  headers?: Record<string, string>;
  maxRetries?: number;
  send: (req: { url: string; rawBody: string; headers: Record<string, string> }) => Promise<{ status: number }>;
}

export interface DispatchResult {
  ok: boolean;
  attempts: number;
  status: number;
}

// TODO: Sign exact raw UTF-8 body bytes with HMAC-SHA256 in X-Signature, retry transient >=500/throws,
// and NEVER mutate caller headers or payload objects across attempts.
export async function dispatchSignedWebhook(_opts: DispatchRequest): Promise<DispatchResult> {
  return { ok: false, attempts: 0, status: 500 };
}
