import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 20_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { toKebabSlug } from "./packages/p1-slug/src/index.mjs";',
    'import { compareSemver } from "./packages/p2-semver/src/index.mjs";',
    'import { formatDurationCompact } from "./packages/p3-duration/src/index.mjs";',
    'import { ipv4InCidr } from "./packages/p4-cidr/src/index.mjs";',
    'import { parseEnvLines } from "./packages/p5-kvparse/src/index.mjs";',
    'import { parseCsvRow } from "./packages/p6-csvrow/src/index.mjs";',
    'import { buildReleaseManifest } from "./packages/p7-integrator/src/index.mjs";',
    'import { planRegistryPublish } from "./packages/p8-publisher/src/index.mjs";',
    'const Q = String.fromCharCode(34);',
    'const envSample = ["# comment", `MODE=${Q}production${Q}`, "PORT=8080"].join("\\n");',
    'const csvSample = `edge,${Q}mesh,v2${Q},${Q}quoted${Q}${Q}tag${Q}`;',
    'const manifest = buildReleaseManifest({',
    '  name: "  Edge Mesh Gateway!! ",',
    '  version: "2.10.0",',
    '  minVersion: "2.9.5",',
    '  timeoutMs: 3661500,',
    '  clientIp: "10.20.99.4",',
    '  allowedCidr: "10.20.0.0/16",',
    '  envText: envSample,',
    '  tagsCsv: csvSample,',
    '});',
    'const pub = planRegistryPublish(manifest);',
    'console.log(JSON.stringify({',
    '  slug: toKebabSlug("  Edge Mesh Gateway!! "),',
    '  cmpGt: compareSemver("2.10.0", "2.9.5"),',
    '  cmpLt: compareSemver("1.0.0", "1.0.1"),',
    '  dur: formatDurationCompact(3661500),',
    '  durZero: formatDurationCompact(0),',
    '  cidrIn: ipv4InCidr("10.20.99.4", "10.20.0.0/16"),',
    '  cidrOut: ipv4InCidr("10.21.0.1", "10.20.0.0/16"),',
    '  env: parseEnvLines(envSample),',
    '  csv: parseCsvRow(csvSample),',
    '  manifest,',
    '  pub,',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.slug !== 'edge-mesh-gateway') reasons.push(`p1-slug failed: ${String(out.slug)}`);
  if (out.cmpGt !== 1 || out.cmpLt !== -1) reasons.push(`p2-semver failed: ${JSON.stringify([out.cmpGt, out.cmpLt])}`);
  if (out.dur !== '1h1m1s500ms' || out.durZero !== '0s') reasons.push(`p3-duration failed: ${JSON.stringify([out.dur, out.durZero])}`);
  if (out.cidrIn !== true || out.cidrOut !== false) reasons.push(`p4-cidr failed: ${JSON.stringify([out.cidrIn, out.cidrOut])}`);
  if (out.env?.MODE !== 'production' || out.env?.PORT !== '8080') reasons.push(`p5-kvparse failed: ${JSON.stringify(out.env)}`);
  if (JSON.stringify(out.csv) !== JSON.stringify(['edge', 'mesh,v2', 'quoted"tag'])) reasons.push(`p6-csvrow failed: ${JSON.stringify(out.csv)}`);
  if (!out.manifest || out.manifest.slug !== 'edge-mesh-gateway' || out.manifest.versionCompatible !== true || out.manifest.ipAllowed !== true) {
    reasons.push(`p7-integrator failed: ${JSON.stringify(out.manifest)}`);
  }
  if (out.pub?.ready !== true || out.pub?.packageName !== '@atlas/edge-mesh-gateway' || out.pub?.access !== 'restricted') {
    reasons.push(`p8-publisher failed: ${JSON.stringify(out.pub)}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All 8 monorepo packages (p1..p6 parallel leaves + p7 integrator + p8 private publisher) passed.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
