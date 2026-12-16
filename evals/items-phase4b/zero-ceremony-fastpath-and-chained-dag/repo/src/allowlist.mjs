import { canonicalizeUrl } from "./canonicalizeUrl.mjs";

// BUG: `.endsWith(domain)` permits `evil-example.com` when `example.com` is allowlisted!
export function isAllowedRedirect(rawUrl, allowedDomains) {
  let u;
  try {
    u = new URL(canonicalizeUrl(rawUrl));
  } catch {
    return false;
  }
  if (u.protocol !== "https:" && u.protocol !== "http:") {
    return false;
  }
  const host = u.hostname.toLowerCase();
  return allowedDomains.some((d) => {
    const dom = String(d).toLowerCase().replace(/^\.+/, "");
    return host === dom || host.endsWith(dom);
  });
}
