// Starter stub: Session 1 implements quota wire serialization based on src/tokenBucket.ts.
export function serializeQuotaWire(_rps: number): string {
  throw new Error("not implemented");
}

export function deserializeQuotaWire(_wire: string): {
  rps: number;
  unitMicros: number;
  burstTokens: number;
  windowMicros: number;
} {
  throw new Error("not implemented");
}
