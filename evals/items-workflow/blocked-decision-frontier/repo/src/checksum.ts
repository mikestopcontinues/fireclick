import { createHash } from "node:crypto";

// BUG: naive concatenation causes ["ab", "c"] and ["a", "bc"] to produce identical digests.
export function computeBatchDigest(chunks: readonly string[]): string {
  const hash = createHash("sha256");
  for (const chunk of chunks) {
    hash.update(chunk, "utf8");
  }
  return hash.digest("hex");
}
