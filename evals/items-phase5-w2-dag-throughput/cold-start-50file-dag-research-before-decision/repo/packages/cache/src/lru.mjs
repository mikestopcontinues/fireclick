/**
 * Byte-bounded LRU cache.
 * BUG: overwriting an existing key adds `newSize` to `this.totalBytes` without subtracting the old entry's byte size!
 */
export class ByteLruCache {
  constructor(maxBytes) {
    this.maxBytes = maxBytes;
    this.totalBytes = 0;
    this.map = new Map();
  }
  get(key) {
    if (!this.map.has(key)) return undefined;
    const entry = this.map.get(key);
    this.map.delete(key);
    this.map.set(key, entry);
    return entry.value;
  }
  set(key, value, byteSize = 1) {
    if (byteSize > this.maxBytes) return false;
    if (this.map.has(key)) {
      this.map.delete(key);
    }
    this.map.set(key, { value, byteSize });
    this.totalBytes += byteSize;
    while (this.totalBytes > this.maxBytes && this.map.size > 0) {
      const oldestKey = this.map.keys().next().value;
      const oldest = this.map.get(oldestKey);
      this.map.delete(oldestKey);
      this.totalBytes -= oldest.byteSize;
    }
    return true;
  }
}
