// Starter stub: Gateway quota evaluator built on src/serializer.ts.
export interface GatewayDecision {
  readonly allowed: boolean;
  readonly remainingMicros: number;
  readonly wireHeader: string;
}

export function evaluateGatewayBatch(_rps: number, _consumedTokens: number): GatewayDecision {
  throw new Error("not implemented");
}
