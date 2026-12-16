// Starter stub: snapshot framing writer (depends on dec-snapshot-compression).
// Must remain untouched if dec-snapshot-compression's <4KB payload premise is invalidated!
export const SNAPSHOT_CODEC = "UNDECIDED";

export function encodeSnapshotEnvelope(_payload: string): Buffer {
  throw new Error("not implemented");
}
