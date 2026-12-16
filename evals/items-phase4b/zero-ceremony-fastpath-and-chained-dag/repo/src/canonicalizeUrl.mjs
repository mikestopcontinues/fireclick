export function stripTrackingParams(urlObj) {
  const keys = [...urlObj.searchParams.keys()];
  for (const k of keys) {
    const low = k.toLowerCase();
    if (low.startsWith("utm_") || low === "fbclid") {
      urlObj.searchParams.delete(k);
    }
  }
}

export function canonicalizeUrl(rawUrl) {
  const u = new URL(rawUrl);
  stripTrackingParams(u);
  return u.toString();
}
