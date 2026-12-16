import { createHmac } from "node:crypto";

export interface CallbackValidatorConfig {
  readonly secret: string;
  readonly allowlistedRedirectUris: readonly string[];
  readonly maxAgeSec?: number | undefined;
  readonly maxFutureSkewSec?: number | undefined;
}

export interface ValidateCallbackInput {
  readonly stateId: string;
  readonly issuedAtSec: number;
  readonly redirectUri: string;
  readonly signatureHex: string;
  readonly nowSec: number;
}

export interface ValidateCallbackResult {
  readonly ok: boolean;
  readonly reason?: string | undefined;
}

export function signStatePayload(
  secret: string,
  stateId: string,
  issuedAtSec: number,
  redirectUri: string,
): string {
  return createHmac("sha256", secret)
    .update(`${stateId}\0${String(issuedAtSec)}\0${redirectUri}`, "utf8")
    .digest("hex");
}

export function createCallbackValidator(_config: CallbackValidatorConfig): {
  issueState(stateId: string, issuedAtSec: number, redirectUri: string): string;
  validateCallback(input: ValidateCallbackInput): ValidateCallbackResult;
} {
  throw new Error("TODO: implement createCallbackValidator");
}
