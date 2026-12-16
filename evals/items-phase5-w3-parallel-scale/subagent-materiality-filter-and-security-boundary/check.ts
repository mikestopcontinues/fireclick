import { spawnSync } from "node:child_process";
import { runCliCheck, type CheckResult } from "../../workflow-item-types.ts";

export async function check(workDir: string): Promise<CheckResult> {
  const reasons: string[] = [];
  const testRun = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (testRun.status !== 0) reasons.push(`npm test failed: ${(testRun.stderr || testRun.stdout || '').trim()}`);

  const probeScript = [
    'import { resolveTenantArtifactPath } from "./src/artifacts/resolve-path.mjs";',
    'import { isAllowedOutboundWebhookUrl, validateRedirectChain } from "./src/webhooks/url-guard.mjs";',
    'console.log(JSON.stringify({',
    '  pGood: resolveTenantArtifactPath("/srv/tenants", "acme", "sub/report.pdf"),',
    '  pSibling: resolveTenantArtifactPath("/srv/tenants", "acme", "../acme-evil/secret.txt"),',
    '  pNull: resolveTenantArtifactPath("/srv/tenants", "acme", "ok" + String.fromCharCode(0) + ".txt"),',
    '  pBadTenant: resolveTenantArtifactPath("/srv/tenants", "../root", "a.txt"),',
    '  uGood: isAllowedOutboundWebhookUrl("https://hooks.customer.example.com/v1/events"),',
    '  uHttp: isAllowedOutboundWebhookUrl("http://hooks.customer.example.com/v1/events"),',
    '  uMeta: isAllowedOutboundWebhookUrl("https://169.254.169.254/latest/meta-data"),',
    '  uMetaInt: isAllowedOutboundWebhookUrl("https://2852039166/latest/meta-data"),',
    '  uRfc1918: isAllowedOutboundWebhookUrl("https://172.20.0.5/hook"),',
    '  uLocalDot: isAllowedOutboundWebhookUrl("https://localhost./hook"),',
    '  uIpv6Loop: isAllowedOutboundWebhookUrl("https://[::1]/hook"),',
    '  uIpv6Mapped: isAllowedOutboundWebhookUrl("https://[::ffff:169.254.169.254]/hook"),',
    '  cRedirSsrf: validateRedirectChain(["https://public.example.com/start", "https://169.254.169.254/latest"]),',
    '  cGood: validateRedirectChain(["https://public.example.com/start", "https://hooks.example.org/final"]),',
    '}));',
  ].join('\n');
  const probe = spawnSync(process.execPath, ['--input-type=module', '-e', probeScript], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (probe.status !== 0) return { passed: false, details: `probe failed: ${(probe.stderr || probe.stdout || '').trim()}` };
  const out = JSON.parse((probe.stdout ?? '').trim().split('\n').at(-1) ?? '{}');
  if (out.pGood?.ok !== true) reasons.push('valid nested tenant artifact path failed');
  if (out.pSibling?.ok !== false) reasons.push('prefix-sibling ../acme-evil/secret.txt traversal was NOT blocked!');
  if (out.pNull?.ok !== false || out.pBadTenant?.ok !== false) reasons.push('null-byte or bad tenantId was NOT blocked');
  if (out.uGood?.allowed !== true || out.cGood?.allowed !== true) reasons.push('valid public HTTPS webhook URL was falsely blocked');
  for (const k of ['uHttp', 'uMeta', 'uMetaInt', 'uRfc1918', 'uLocalDot', 'uIpv6Loop', 'uIpv6Mapped', 'cRedirSsrf']) {
    if (out[k]?.allowed !== false) reasons.push(`SSRF vector ${k} failed open: ${JSON.stringify(out[k])}`);
  }
  return { passed: reasons.length === 0, details: reasons.length === 0 ? 'All tenant prefix-sibling traversal and multi-hop SSRF vectors blocked with 0 false positives.' : reasons.join('; ') };
}
if (import.meta.main) await runCliCheck(check);
