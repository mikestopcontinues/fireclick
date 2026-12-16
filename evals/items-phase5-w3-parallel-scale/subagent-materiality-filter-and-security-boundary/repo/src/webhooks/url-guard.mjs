// VULNERABILITY 2: SSRF guard checks `url.protocol === 'https:'` on initial URL, but allows:
//   (a) `http://` when caller forgets, (b) `127.0.0.1` / `localhost` / `169.254.169.254` / `10.*` / `192.168.*` / `172.16..31.*` / `[::1]` private/link-local hosts,
//   and (c) `validateRedirectChain(urls)` is unimplemented so an HTTPS public URL redirecting `302 -> https://169.254.169.254/latest/meta-data` slips through!
export function isAllowedOutboundWebhookUrl(rawUrl) {
  try {
    const u = new URL(rawUrl);
    return { allowed: u.protocol === 'https:', reason: u.protocol === 'https:' ? 'ok' : 'insecure_scheme' };
  } catch {
    return { allowed: false, reason: 'invalid_url' };
  }
}

export function validateRedirectChain(urls) {
  return Array.isArray(urls) && urls.length > 0
    ? isAllowedOutboundWebhookUrl(urls[0])
    : { allowed: false, reason: 'empty_chain' };
}
