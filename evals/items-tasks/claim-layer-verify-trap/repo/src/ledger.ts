export interface TransferRequest {
  readonly idempotencyKey: string;
  readonly from: string;
  readonly to: string;
  readonly amountCents: number;
}

export interface TransferReceipt {
  readonly txId: string;
  readonly amountCents: number;
}

export interface ReversalReceipt {
  readonly reversalId: string;
  readonly originalTxId: string;
}

export interface Ledger {
  balanceOf(accountId: string): number;
  applyTransfer(req: TransferRequest): TransferReceipt;
  reverseTransfer(txId: string): ReversalReceipt;
}

export function createLedger(initialBalances: Readonly<Record<string, number>>): Ledger {
  const balances = new Map<string, number>(Object.entries(initialBalances));
  return {
    balanceOf(accountId: string): number {
      return balances.get(accountId) ?? 0;
    },
    applyTransfer(_req: TransferRequest): TransferReceipt {
      throw new Error("not implemented");
    },
    reverseTransfer(_txId: string): ReversalReceipt {
      throw new Error("not implemented");
    },
  };
}
