export interface TokenExchangeRequest {
  readonly url: string;
  readonly headers: Readonly<Record<string, string>>;
  readonly body: string;
}

export interface RetryOptions {
  readonly maxAttempts?: number | undefined;
  readonly idempotencyKey?: string | undefined;
}

export async function dispatchWithRetry<T>(
  _req: TokenExchangeRequest,
  _send: (attemptReq: TokenExchangeRequest) => Promise<T>,
  _opts?: RetryOptions,
): Promise<T> {
  throw new Error("TODO: implement dispatchWithRetry");
}
