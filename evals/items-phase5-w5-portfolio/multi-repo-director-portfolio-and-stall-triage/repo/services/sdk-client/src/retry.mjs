// Ready task: return `true` strictly for HTTP 429, 502, 503, 504 (never 400, 401, 403, 404, or 500 non-idempotent POST unless idempotent=true).
export function shouldRetryStatus(_statusCode, _opts = { idempotent: true }) { return false; }
