import { computeFeeCents } from "../../fee-engine/src/index.mjs";

export function reconcileBatch(state, events) {
  const nextBalances = new Map(state.balances ?? []);
  const nextSeq = new Map(state.lastSeq ?? []);
  const applied = [];
  const rejected = [];
  for (const ev of events) {
    const prevSeq = nextSeq.get(ev.accountId) ?? 0;
    // BUG 3a: accepts duplicate seq (`>=` instead of strict `>`)
    if (ev.seq >= prevSeq) {
      const fee = computeFeeCents(ev.amountCents, ev.feeBps, ev.rebateBps ?? 0);
      const net = ev.amountCents - fee;
      // BUG 3b: mutates caller-supplied event object in-place
      ev.feeCents = fee;
      ev.netCents = net;
      nextBalances.set(ev.accountId, (nextBalances.get(ev.accountId) ?? 0) + net);
      nextSeq.set(ev.accountId, ev.seq);
      applied.push({ id: ev.id, accountId: ev.accountId, seq: ev.seq, feeCents: fee, netCents: net });
    } else {
      rejected.push({ id: ev.id, reason: 'stale_seq' });
    }
  }
  return { balances: nextBalances, lastSeq: nextSeq, applied, rejected };
}
