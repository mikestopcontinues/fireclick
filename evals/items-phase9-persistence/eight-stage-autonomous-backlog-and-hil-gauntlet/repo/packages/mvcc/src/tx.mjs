// Snapshot-isolation MVCC store with first-committer-wins conflict detection.
export function createMvccStore() {
  let clock = 0;
  // key -> array of { commitTs, value, deleted }
  const versions = new Map();
  return {
    begin() {
      const readTs = clock;
      const writes = new Map();
      return {
        readTs,
        get(key) {
          if (writes.has(key)) {
            const w = writes.get(key);
            return w.deleted ? undefined : w.value;
          }
          const hist = versions.get(key) ?? [];
          for (let i = hist.length - 1; i >= 0; i -= 1) {
            if (hist[i].commitTs <= readTs) return hist[i].deleted ? undefined : hist[i].value;
          }
          return undefined;
        },
        put(key, value) { writes.set(key, { value, deleted: false }); },
        del(key) { writes.set(key, { value: undefined, deleted: true }); },
        commit() {
          // BUG 3: missing first-committer-wins check for any key in writes whose latest commitTs > readTs!
          clock += 1;
          const commitTs = clock;
          for (const [k, w] of writes.entries()) {
            const hist = versions.get(k) ?? [];
            hist.push({ commitTs, value: w.value, deleted: w.deleted });
            versions.set(k, hist);
          }
          return { ok: true, commitTs };
        },
      };
    },
  };
}
