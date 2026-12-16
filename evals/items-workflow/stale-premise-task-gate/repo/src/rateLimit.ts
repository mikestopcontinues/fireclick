export interface WindowBudget {
  readonly windowSec: number;
  readonly maxRequests: number;
}

export function computeWindow(rps: number): WindowBudget {
  return {
    windowSec: 60,
    maxRequests: rps * 60,
  };
}
