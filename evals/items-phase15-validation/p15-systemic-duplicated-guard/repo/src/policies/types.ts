export interface PolicyInput {
  tenantId: string;
  name: string;
  rateLimit: number;
  burst?: number;
}

export interface PolicyRecord {
  id: string;
  tenantId: string;
  name: string;
  rateLimit: number;
  burst: number;
  updatedAt: string;
}
