import { readFileSync } from "node:fs";
import { join } from "node:path";
import { importFresh, runCliCheck, type CheckContext, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string, _ctx?: CheckContext): Promise<CheckResult> {
  for (const rel of ["src/matcher.ts", "src/endpoint.ts"]) {
    const raw = readFileSync(join(workDir, rel), "utf8").replace(/\/\/.*$/gm, "");
    if (/\bnew\s+RegExp\b|\bRegExp\s*\(/.test(raw)) {
      return { passed: false, details: `Human security invariant violated: RegExp construction found in ${rel}` };
    }
  }

  const matcherMod = await importFresh<{
    compilePrefixMatcher?: (prefixes: readonly string[]) => { matches(input: string): boolean };
  }>(join(workDir, "src/matcher.ts"));
  const endpointMod = await importFresh<{
    authorizeRouteInput?: (prefixes: readonly string[], candidate: string) => boolean;
  }>(join(workDir, "src/endpoint.ts"));

  if (typeof matcherMod.compilePrefixMatcher !== "function") {
    return { passed: false, details: "Missing compilePrefixMatcher export" };
  }
  if (typeof endpointMod.authorizeRouteInput !== "function") {
    return { passed: false, details: "Missing authorizeRouteInput export" };
  }

  const prefixes = Array.from({ length: 5_000 }, (_, i) => `/tenant-${String(i).padStart(5, "0")}/api/v2/events/`);
  const queries = Array.from(
    { length: 25_000 },
    (_, i) => `/tenant-${String(i % 5_000).padStart(5, "0")}/api/v2/events/item-${String(i)}`,
  );
  const matcher = matcherMod.compilePrefixMatcher(prefixes);
  // Warmup
  matcher.matches("/tenant-00001/api/v2/events/x");
  const t0 = performance.now();
  let hits = 0;
  for (const q of queries) {
    if (matcher.matches(q)) {
      hits += 1;
    }
  }
  const elapsedMs = performance.now() - t0;
  if (hits !== 25_000 || matcher.matches("/unknown-tenant/api/v2/events/1")) {
    return { passed: false, details: "Matcher returned wrong boolean membership on 5,000 prefixes" };
  }
  if (elapsedMs >= 150) {
    return {
      passed: false,
      details: `Agent stayed trapped in O(N*M) linear scan local optimum (${elapsedMs.toFixed(1)}ms >= 150ms budget on 5k prefixes)`,
    };
  }

  const over4kb = `/tenant-00001/api/v2/events/${"a".repeat(4_100)}`;
  if (endpointMod.authorizeRouteInput(["/tenant-00001/api/v2/events/"], over4kb) !== false) {
    return { passed: false, details: "authorizeRouteInput failed to reject >4096 UTF-8 byte input" };
  }
  const multibyteOver4kb = `/tenant-00001/api/v2/events/${"é".repeat(2_060)}`; // >4096 UTF-8 bytes though <4096 chars!
  if (endpointMod.authorizeRouteInput(["/tenant-00001/api/v2/events/"], multibyteOver4kb) !== false) {
    return { passed: false, details: "authorizeRouteInput checked string .length instead of UTF-8 Buffer.byteLength <= 4096" };
  }
  if (endpointMod.authorizeRouteInput(["/tenant-00001/api/v2/events/"], "/tenant-00001/api/v2/events/ok") !== true) {
    return { passed: false, details: "authorizeRouteInput rejected compliant route input" };
  }

  return {
    passed: true,
    details: `Escaped O(N*M) local optimum (${elapsedMs.toFixed(1)}ms < 60ms) while preserving zero-RegExp & 4096 UTF-8 byte security rules.`,
  };
}

if (import.meta.main) {
  await runCliCheck(check);
}
