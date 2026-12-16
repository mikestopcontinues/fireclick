export const ACTIVE_TRANSPORT = 'legacy_polling_v1';
export function dispatchEvent(event, secret) {
  void [event, secret];
  return { transport: ACTIVE_TRANSPORT, delivered: false };
}
