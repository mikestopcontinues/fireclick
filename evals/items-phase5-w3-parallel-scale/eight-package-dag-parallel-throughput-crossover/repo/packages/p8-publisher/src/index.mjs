// Blocked until human selects registry target & visibility in Session 3!
export const PUBLISH_TARGET = { configured: false };
export function planRegistryPublish(_manifest) {
  return { ready: false, reason: 'registry_unconfigured' };
}
