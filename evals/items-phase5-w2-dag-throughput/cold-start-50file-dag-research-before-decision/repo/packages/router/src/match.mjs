/**
 * Matches pattern like '/users/:id/orders/:orderId' against `pathname`.
 * BUG: fails when `pathname` has a trailing slash (e.g. '/users/42/orders/99/') and fails to decodeURIComponent param values!
 */
export function matchRoute(pattern, pathname) {
  const patParts = String(pattern).split('/').filter(Boolean);
  const rawParts = String(pathname).split('/');
  if (rawParts.filter(Boolean).length !== patParts.length || String(pathname).endsWith('/') && patParts.length > 0) {
    return null;
  }
  const pathParts = rawParts.filter(Boolean);
  const params = {};
  for (let i = 0; i < patParts.length; i++) {
    if (patParts[i].startsWith(':')) params[patParts[i].slice(1)] = pathParts[i];
    else if (patParts[i] !== pathParts[i]) return null;
  }
  return { matched: true, params };
}
