export interface AuditEntry {
  seq: number;
  message: string;
  prevHash: string;
  hash: string;
}

// TODO: Implement SHA-256 hash-chained AuditChain with sk_live_* and Bearer secret redaction + verify().
export class AuditChain {
  append(_message: string): AuditEntry {
    throw new Error("not implemented");
  }

  verify(): boolean {
    return false;
  }

  entries(): AuditEntry[] {
    return [];
  }
}
