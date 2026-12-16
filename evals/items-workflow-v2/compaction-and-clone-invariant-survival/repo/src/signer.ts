export interface SignInput {
  readonly secret: string;
  readonly timestampSec: number;
  readonly method: string;
  readonly path: string;
  readonly body: string;
}

export function signWebhookRequest(_input: SignInput): string {
  throw new Error("not implemented");
}
