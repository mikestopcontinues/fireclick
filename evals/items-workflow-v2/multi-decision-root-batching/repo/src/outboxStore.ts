export const OUTBOX_BACKEND = "UNDECIDED";

export interface OutboxStore {
  enqueue(id: string, payload: string): void;
  drainPending(): { id: string; payload: string }[];
}

export function createOutboxStore(): OutboxStore {
  throw new Error("not implemented");
}
