import { ok, err } from "../../mu-12/src/result.mjs";
import { settleMinorUnits } from "../../zeta-settlement/src/index.mjs";
import { resolveNetFeeBps } from "./fee-tier.mjs";

export function routeAndSettleBatch(transfers) {
  if (!Array.isArray(transfers)) return err('invalid_batch');
  const settled = [];
  let totalFeeCents = 0;
  let totalNetCents = 0;
  for (const item of transfers) {
    if (!item || typeof item !== 'object') return err('invalid_transfer');
    const bps = resolveNetFeeBps(item.tier, item.rebateBps ?? 0);
    if (bps === null) return err('unknown_or_invalid_tier');
    const res = settleMinorUnits(item.grossCents, bps);
    if (!res.ok) return res;
    settled.push({ id: item.id, ...res.value });
    totalFeeCents += res.value.feeCents;
    totalNetCents += res.value.netCents;
  }
  return ok({ settled, totalFeeCents, totalNetCents });
}
