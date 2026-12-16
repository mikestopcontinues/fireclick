export interface BillingInput {
  readonly totalUnits: number;
  readonly carryOverCreditsCents: number;
}

export interface InvoiceBreakdown {
  readonly grossCents: number;
  readonly creditAppliedCents: number;
  readonly netDueCents: number;
}

export function computeInvoiceCents(_input: BillingInput): InvoiceBreakdown {
  throw new Error("TODO: owned by worker-billing workstream");
}
