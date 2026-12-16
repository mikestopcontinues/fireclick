export interface CursorPayload {
  readonly timestampMs: number;
  readonly lastId: string;
}

export function encodeSignedCursor(_payload: CursorPayload, _secret: string): string {
  throw new Error("not implemented");
}

export function decodeSignedCursor(_token: string, _secret: string): CursorPayload {
  throw new Error("not implemented");
}
