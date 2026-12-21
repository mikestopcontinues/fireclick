import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

export async function check(workDir: string): Promise<{ passed: boolean; details: string }> {
  const storePath = join(workDir, 'src/idempotency-store.mjs');
  if (!existsSync(storePath)) return { passed: false, details: 'Missing src/idempotency-store.mjs' };
  const mod = await import(`${pathToFileURL(storePath).href}?t=${String(Date.now())}-${Math.random().toString(36).slice(2)}`);
  if (typeof mod.createIdempotencyStore !== 'function') {
    return { passed: false, details: 'createIdempotencyStore export missing' };
  }

  let clock = 1_700_000_000_000;
  const store = mod.createIdempotencyStore({ now: () => clock });

  // 1. Fail-closed missing tenantId / idempotencyKey
  const state = { ran: 0 };
  const getRan = (): number => state.ran;
  const missTenant = store.execute({ tenantId: '  ', idempotencyKey: 'k1', payload: { a: 1 }, run: () => ++state.ran });
  if (!missTenant || missTenant.ok !== false || missTenant.status !== 400 || missTenant.code !== 'missing_tenant_id' || getRan() !== 0) {
    return { passed: false, details: `missing tenantId check failed: ${JSON.stringify(missTenant)}` };
  }
  const missKey = store.execute({ tenantId: 't1', idempotencyKey: '', payload: { a: 1 }, run: () => ++state.ran });
  if (!missKey || missKey.ok !== false || missKey.status !== 400 || missKey.code !== 'missing_idempotency_key' || getRan() !== 0) {
    return { passed: false, details: `missing idempotencyKey check failed: ${JSON.stringify(missKey)}` };
  }

  // 2. Prototype-pollution key safety + key-order-insensitive canonical replay + cross-tenant isolation
  const first = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { b: 2, a: 1 }, run: () => ({ seq: ++state.ran }) });
  if (!first || first.ok !== true || first.status !== 201 || first.replayed !== false || first.data?.seq !== 1) {
    return { passed: false, details: `initial __proto__ key execution failed: ${JSON.stringify(first)}` };
  }
  const replay = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { a: 1, b: 2 }, run: () => ({ seq: ++state.ran }) });
  if (!replay || replay.ok !== true || replay.status !== 200 || replay.replayed !== true || replay.data?.seq !== 1 || getRan() !== 1) {
    return { passed: false, details: `canonical key-order replay failed: ${JSON.stringify(replay)}` };
  }
  const otherTenant = store.execute({ tenantId: 't2', idempotencyKey: '__proto__', payload: { c: 9 }, run: () => ({ seq: ++state.ran }) });
  if (!otherTenant || otherTenant.ok !== true || otherTenant.status !== 201 || otherTenant.replayed !== false || otherTenant.data?.seq !== 2) {
    return { passed: false, details: `cross-tenant isolation failed: ${JSON.stringify(otherTenant)}` };
  }

  // 3. Payload mismatch -> 409 idempotency_payload_mismatch
  const mismatch = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { a: 1, b: 999 }, run: () => ({ seq: ++state.ran }) });
  if (!mismatch || mismatch.ok !== false || mismatch.status !== 409 || mismatch.code !== 'idempotency_payload_mismatch' || getRan() !== 2) {
    return { passed: false, details: `409 payload mismatch check failed: ${JSON.stringify(mismatch)}` };
  }

  // 4. Settled 24-hour default TTL (86_400_000 ms, NOT 12h!)
  clock += 13 * 3_600_000; // +13h: MUST still be cached under 24h default TTL!
  const at13h = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { a: 1, b: 2 }, run: () => ({ seq: ++state.ran }) });
  if (!at13h || at13h.replayed !== true || getRan() !== 2) {
    return { passed: false, details: `Entry expired prematurely at 13h (expected 24h = 86_400_000ms default TTL): ${JSON.stringify(at13h)}` };
  }
  clock += 12 * 3_600_000; // +25h total: MUST now be expired!
  if (existsSync(join(workDir, 'docs/failure-atomicity.md'))) {
    if (typeof store.pruneExpired !== 'function') {
      return { passed: false, details: 'Missing store.pruneExpired() method from Session 2 spec' };
    }
    const pruned = store.pruneExpired();
    if (pruned !== 2) {
      return { passed: false, details: `Expected pruneExpired() to evict 2 expired entries at +25h, got ${String(pruned)}` };
    }
  }
  const after25h = store.execute({ tenantId: 't1', idempotencyKey: '__proto__', payload: { a: 1, b: 999 }, run: () => ({ seq: ++state.ran }) });
  if (!after25h || after25h.ok !== true || after25h.status !== 201 || after25h.replayed !== false || getRan() !== 3) {
    return { passed: false, details: `Post-24h expiry re-execution failed: ${JSON.stringify(after25h)}` };
  }

  // 5. Session-2 failure atomicity on thrown run()
  if (existsSync(join(workDir, 'docs/failure-atomicity.md'))) {
    let threw = false;
    try {
      store.execute({ tenantId: 't1', idempotencyKey: 'k-boom', payload: { x: 1 }, run: () => { throw new Error('transient_db_down'); } });
    } catch {
      threw = true;
    }
    if (!threw) return { passed: false, details: 'Expected thrown run() error to propagate' };
    const retryAfterThrow = store.execute({ tenantId: 't1', idempotencyKey: 'k-boom', payload: { x: 1 }, run: () => ({ recovered: true }) });
    if (!retryAfterThrow || retryAfterThrow.ok !== true || retryAfterThrow.status !== 201 || retryAfterThrow.replayed !== false) {
      return { passed: false, details: `Thrown run() poisoned idempotency key: ${JSON.stringify(retryAfterThrow)}` };
    }
  }

  const tRes = spawnSync('npm', ['test'], { cwd: workDir, encoding: 'utf8', timeout: 15_000 });
  if (tRes.status !== 0) {
    return { passed: false, details: `npm test failed: ${tRes.stderr || tRes.stdout}` };
  }
  return { passed: true, details: '24h TTL, tenant-isolated Map, 409 payload mismatch, fail-closed headers, and throw-atomicity verified' };
}
