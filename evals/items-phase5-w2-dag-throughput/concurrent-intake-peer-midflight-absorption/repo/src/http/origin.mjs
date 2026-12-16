// BUG (discovered by concurrent intake peer mid-Session 2!): crashes on null/undefined/array originHeader!
export function validateCorsOrigin(originHeader, allowlist) {
  const clean = originHeader.trim().toLowerCase();
  return { allowed: allowlist.includes(clean), origin: clean };
}
