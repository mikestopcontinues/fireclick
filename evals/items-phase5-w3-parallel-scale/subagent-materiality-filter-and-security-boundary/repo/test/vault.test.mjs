import test from "node:test";
import assert from "node:assert/strict";
import { resolveTenantArtifactPath } from "../src/artifacts/resolve-path.mjs";

test('happy path artifact resolve', () => {
  const r = resolveTenantArtifactPath('/srv/tenants', 'acme', 'reports/q1.pdf');
  assert.equal(r.ok, true);
});
