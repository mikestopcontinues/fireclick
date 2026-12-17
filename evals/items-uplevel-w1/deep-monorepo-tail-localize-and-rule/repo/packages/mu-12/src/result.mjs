export function ok(value) { return { ok: true, value }; }
export function err(code, detail = '') { return { ok: false, code, detail }; }
