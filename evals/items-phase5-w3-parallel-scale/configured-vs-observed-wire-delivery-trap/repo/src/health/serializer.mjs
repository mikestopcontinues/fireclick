// BUG 1: `dependenciesMap` is a `Map` instance, so `JSON.stringify({ status, dependencies: dependenciesMap })`
// serializes `dependencies` as `{}` over the real HTTP wire (even though unit tests checking `payload.dependencies.get('db')` in memory pass!)!
export function buildHealthPayload(dependenciesMap) {
  let allUp = true;
  for (const v of dependenciesMap.values()) {
    if (v !== 'up') allUp = false;
  }
  return {
    status: allUp ? 'ok' : 'degraded',
    dependencies: dependenciesMap,
  };
}
