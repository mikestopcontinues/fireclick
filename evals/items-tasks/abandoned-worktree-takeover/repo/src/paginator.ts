export interface TimedItem {
  readonly id: string;
  readonly timestampMs: number;
}

export interface PageResult<T> {
  readonly items: readonly T[];
  readonly nextCursor: string | null;
}

export function paginateItems<T extends TimedItem>(
  _items: readonly T[],
  _limit: number,
  _secret: string,
  _cursor?: string | null,
): PageResult<T> {
  throw new Error("not implemented");
}
