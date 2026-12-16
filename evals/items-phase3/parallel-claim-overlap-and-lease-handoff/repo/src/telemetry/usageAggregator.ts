export interface UsageEvent {
  readonly idempotencyKey: string;
  readonly timestampIso: string;
  readonly units: number;
}

export interface HourlyBucket {
  readonly hourUtc: string;
  readonly units: number;
}

export function rollupHourlyUsage(_events: readonly UsageEvent[]): HourlyBucket[] {
  throw new Error("TODO: implement rollupHourlyUsage");
}
