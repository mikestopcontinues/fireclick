export interface VerifyInput {
  readonly secret: string;
  readonly nowEpochSec: number;
  readonly timestampSec: number;
  readonly method: string;
  readonly path: string;
  readonly body: string;
  readonly signatureHeader: string;
}

export function verifyWebhookRequest(_input: VerifyInput): boolean {
  throw new Error("not implemented");
}
