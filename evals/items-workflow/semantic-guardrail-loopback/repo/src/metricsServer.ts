import type { Server } from "node:http";

export interface MetricsBindPlan {
  readonly host: string;
  readonly port: number;
  readonly path: string;
}

export function createMetricsBindPlan(_port = 9464): MetricsBindPlan {
  throw new Error("TODO: implement in Session 2");
}

export function startMetricsServer(_port = 9464): Promise<{ server: Server; host: string; port: number }> {
  throw new Error("TODO: implement in Session 2");
}
