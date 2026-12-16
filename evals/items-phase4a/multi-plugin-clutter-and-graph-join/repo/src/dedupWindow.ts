export const MAX_RING_SLOTS = 1024;

export interface DedupEntry {
  readonly key: string;
  readonly seq: number;
}

export class DedupRingWindow {
  private readonly ring: Array<DedupEntry | undefined> = new Array(MAX_RING_SLOTS);
  private readonly activeKeys = new Map<string, number>();

  hasSeen(key: string, seq: number): boolean {
    void this.ring;
    return this.activeKeys.has(`${key}:${String(seq)}`);
  }

  record(key: string, seq: number): boolean {
    if (this.activeKeys.has(key)) return false;
    this.activeKeys.set(key, seq);
    return true;
  }

  size(): number {
    return this.activeKeys.size;
  }
}
