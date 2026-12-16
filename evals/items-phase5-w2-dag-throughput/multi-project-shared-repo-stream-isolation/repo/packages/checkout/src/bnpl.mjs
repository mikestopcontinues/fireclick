// Blocked until Finance sets `maxMerchantFeeBps` in Session 3!
export function evaluateBnplFeeQuote(_amountCents, _providerFeeBps) {
  return { ok: false, error: { code: 'bnpl_policy_pending', retryable: false } };
}
