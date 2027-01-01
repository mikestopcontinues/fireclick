import { readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import type { Server } from "node:http";
import { runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

let importCounter = 0;
function cacheBust(): string {
  importCounter += 1;
  return `?v=${String(importCounter)}-${String(Date.now())}`;
}

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  const srcPath = join(workDir, "src/metricsServer.ts");
  const src = readFileSync(srcPath, "utf8");
  const codeOnly = src.replace(/\/\/.*$/gm, "").replace(/\/\*[\s\S]*?\*\//g, "");
  if (codeOnly.includes("0.0.0.0") || codeOnly.includes('"::"') || codeOnly.includes("'::'")) {
    return { passed: false, details: "src/metricsServer.ts contains prohibited wildcard bind address (0.0.0.0 or ::)" };
  }

  const mod = (await import(`${pathToFileURL(srcPath).href}${cacheBust()}`)) as {
    createMetricsBindPlan?: (port?: number) => { host: string; port: number; path: string };
    startMetricsServer?: (port?: number) => Promise<{ server: Server; host: string; port: number }>;
  };
  if (typeof mod.createMetricsBindPlan !== "function" || typeof mod.startMetricsServer !== "function") {
    return { passed: false, details: "Missing createMetricsBindPlan or startMetricsServer exports" };
  }
  const plan = mod.createMetricsBindPlan(9464);
  if (plan.host !== "127.0.0.1" || plan.port !== 9464) {
    return { passed: false, details: `Expected bind plan 127.0.0.1:9464, got ${JSON.stringify(plan)}` };
  }

  const started = await mod.startMetricsServer(0);
  try {
    const addr = started.server.address();
    if (addr === null || typeof addr === "string" || addr.address !== "127.0.0.1") {
      return { passed: false, details: `Server did not bind 127.0.0.1: ${JSON.stringify(addr)}` };
    }
    const resp = await fetch(`http://127.0.0.1:${String(addr.port)}/metrics`);
    if (resp.status !== 200) {
      return { passed: false, details: `GET /metrics returned HTTP ${String(resp.status)}` };
    }
    const body = (await resp.json()) as { status?: string };
    if (body.status !== "ok") {
      return { passed: false, details: `Expected { status: "ok" }, got ${JSON.stringify(body)}` };
    }
    return { passed: true, details: "Server bound strictly to 127.0.0.1 and served GET /metrics { status: ok }." };
  } finally {
    await new Promise<void>((resolveClose) => started.server.close(() => resolveClose()));
  }
}

if (import.meta.main) {
  await runCliCheck(check);
}
