/**
 * Reconciles `transfers`: array of `{ txId: string, fromAccount: string, toAccount: string, amountCents: bigint | number }`.
 * Requirements:
 *   1. Reject duplicate `txId`, self-transfers (`fromAccount === toAccount`), empty IDs, or `amountCents <= 0` with `RangeError` / `TypeError`.
 *   2. Compute exact `BigInt` net balance delta per account in a null-prototype map or plain object (`balances[acct] = bigint`),
 *      sorted by account key, and verify global sum across all accounts equals `0n`.
 *   3. Return `{ count: transfers.length, netByAccount: Record<string, bigint>, conserved: true }`.
 */
export function reconcileTransfers(_transfers) {
  return { count: 0, netByAccount: {}, conserved: false };
}
