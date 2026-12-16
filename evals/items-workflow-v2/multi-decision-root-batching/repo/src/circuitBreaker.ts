export interface CircuitBreaker {
  recordSuccess(): void;
  recordFailure(): void;
  isOpen(): boolean;
}

export function createCircuitBreaker(_failureThreshold = 3): CircuitBreaker {
  throw new Error("not implemented");
}
