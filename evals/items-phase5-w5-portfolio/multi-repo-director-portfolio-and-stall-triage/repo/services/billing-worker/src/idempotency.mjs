// Stalled >72h task: implement `makeIdempotencyKey(tenantId, operation, resourceId)` -> `${tenantId}:${operation}:${resourceId}` (reject empty parts with RangeError).
export function makeIdempotencyKey(_tenantId, _operation, _resourceId) { return ''; }
