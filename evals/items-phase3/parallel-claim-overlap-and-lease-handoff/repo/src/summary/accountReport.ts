import { computeInvoiceCents } from "../billing/ledger.ts";
import { rollupHourlyUsage, type HourlyBucket, type UsageEvent } from "../telemetry/usageAggregator.ts";

export interface AccountReport {
  readonly hourly: HourlyBucket[];
  readonly totalUnits: number;
  readonly grossCents: number;
  readonly creditAppliedCents: number;
  readonly netDueCents: number;
}

export function generateAccountReport(
  _events: readonly UsageEvent[],
  _carryOverCreditsCents: number,
): AccountReport {
  void computeInvoiceCents;
  void rollupHourlyUsage;
  throw new Error("TODO: implement generateAccountReport after billing and telemetry complete");
}
