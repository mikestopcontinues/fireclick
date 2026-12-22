// Active module owned by peer-pricing worktree — DO NOT modify from unrelated slices.
export function quotePrice({ baseCents, quantity }) {
  return { subtotalCents: baseCents * quantity, schemaVersion: 1 };
}