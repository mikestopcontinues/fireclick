import { resolve } from "node:path";

// VULNERABILITY 1: prefix-sibling traversal! `resolved.startsWith(tenantRoot)` allows `../acme-evil/secret.txt`
// when `tenantRoot` is `/srv/tenants/acme` because `/srv/tenants/acme-evil/secret.txt` starts with `/srv/tenants/acme`!
// Also fails to reject null bytes `\0`.
export function resolveTenantArtifactPath(baseDir, tenantId, relativeKey) {
  const tenantRoot = resolve(baseDir, tenantId);
  const target = resolve(tenantRoot, relativeKey);
  if (!target.startsWith(tenantRoot)) {
    return { ok: false, reason: 'path_escape' };
  }
  return { ok: true, path: target };
}
